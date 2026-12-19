use std::any::Any;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRef, Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum_reverse_proxy::{
    HostBehaviour, ProxyPolicy, ReverseProxy, TunnelCancellation, XForwardedFor,
};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use futures_util::future::join_all;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;

use crate::auth::middleware::{require_proxy_auth_middleware, validate_origin_middleware};
use crate::auth::{AuthMiddlewareState, COOKIE_NAME, OriginPolicy};
use crate::cli::ProxySpec;
use crate::error::AppError;
use crate::server::{HTTP_HEADER_READ_TIMEOUT, bind_tcp_listener};
use crate::state::{AppState, ProxyStatus, ServerEvent};

pub const PROXY_HEALTH_POLL_INTERVAL: Duration = Duration::from_secs(3);
pub const PROXY_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
pub const PROXY_STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

static HEADER_X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
static HEADER_X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
static HEADER_X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
static HEADER_FORWARDED: HeaderName = HeaderName::from_static("forwarded");

#[derive(Clone)]
struct ProxyRewriteState {
    upstream_host_header: HeaderValue,
    public_scheme: HeaderValue,
    cancel: CancellationToken,
}

#[must_use]
pub fn format_upstream_base_url(spec: &ProxySpec) -> String {
    if spec.upstream_host.parse::<Ipv6Addr>().is_ok() {
        format!("http://[{}]:{}", spec.upstream_host, spec.upstream_port)
    } else {
        format!("http://{}:{}", spec.upstream_host, spec.upstream_port)
    }
}

#[must_use]
pub fn format_upstream_host_header(spec: &ProxySpec) -> String {
    let is_loopback = spec.upstream_host.eq_ignore_ascii_case("localhost")
        || spec
            .upstream_host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());

    if is_loopback {
        format!("localhost:{}", spec.upstream_port)
    } else if spec.upstream_host.parse::<Ipv6Addr>().is_ok() {
        format!("[{}]:{}", spec.upstream_host, spec.upstream_port)
    } else {
        format!("{}:{}", spec.upstream_host, spec.upstream_port)
    }
}

/// Removes `lanpipe_sid` from incoming `Cookie` headers so the session HMAC cookie is never
/// leaked to proxied upstream dev servers, while preserving all upstream app cookies.
#[must_use]
pub fn strip_lanpipe_cookie(cookie_header: &str) -> Option<String> {
    let kept: Vec<&str> = cookie_header
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let name = pair.split_once('=').map_or(*pair, |(k, _)| k.trim());
            name != COOKIE_NAME
        })
        .collect();

    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

async fn rewrite_proxy_headers_middleware(
    State(rewrite): State<ProxyRewriteState>,
    mut request: Request,
    next: Next,
) -> Response {
    let client_host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| request.uri().authority().map(|a| a.as_str().to_owned()));

    // Strip peer-supplied forwarding headers so upstream apps never trust spoofed values
    // on an untrusted LAN (`CR-P1-001`, `docs/05-SECURITY-THREAT-MODEL.md` §1).
    let headers = request.headers_mut();
    headers.remove(&HEADER_X_FORWARDED_HOST);
    headers.remove(&HEADER_X_FORWARDED_PROTO);
    headers.remove(&HEADER_X_FORWARDED_FOR);
    headers.remove(&HEADER_FORWARDED);

    if let Some(host) = client_host
        && let Ok(val) = HeaderValue::from_str(&host)
    {
        headers.insert(HEADER_X_FORWARDED_HOST.clone(), val);
    }

    headers.insert(HEADER_X_FORWARDED_PROTO.clone(), rewrite.public_scheme);
    headers.insert(header::HOST, rewrite.upstream_host_header);

    let sanitized_cookies: Vec<String> = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(strip_lanpipe_cookie)
        .collect();
    request.headers_mut().remove(header::COOKIE);
    if !sanitized_cookies.is_empty() {
        let joined = sanitized_cookies.join("; ");
        if let Ok(val) = HeaderValue::from_str(&joined) {
            request.headers_mut().insert(header::COOKIE, val);
        }
    }

    request
        .extensions_mut()
        .insert(TunnelCancellation(rewrite.cancel));

    next.run(request).await
}

fn handle_proxy_panic(err: Box<dyn Any + Send + 'static>) -> Response {
    let detail = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    };

    let mut response =
        AppError::Internal(format!("proxy handler panicked: {detail}")).into_response();
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Builds an authenticated HTTP + WebSocket reverse-proxy router for a single `--proxy`
/// target (`FR-6.1`, `FR-6.2`, `SEC-5`).
pub fn build_proxy_router(spec: &ProxySpec, state: Arc<AppState>) -> Router {
    let upstream_url = format_upstream_base_url(spec);
    let host_header_str = format_upstream_host_header(spec);
    let upstream_host_header = HeaderValue::from_str(&host_header_str)
        .unwrap_or_else(|_| HeaderValue::from_static("localhost"));
    let public_scheme = if state.config.tls { "https" } else { "http" };

    let policy = ProxyPolicy::new()
        .with_host_behaviour(HostBehaviour::Preserve)
        .with_x_forwarded_for(XForwardedFor::Append)
        .with_public_scheme(public_scheme);

    let reverse_proxy = ReverseProxy::new("/", upstream_url).with_policy(policy);
    let router: Router = reverse_proxy.into();

    let rewrite_state = ProxyRewriteState {
        upstream_host_header,
        public_scheme: HeaderValue::from_static(public_scheme),
        cancel: state.lifecycle.cancel_token(),
    };
    let auth_state = AuthMiddlewareState::from_ref(&state);
    let origin_policy = OriginPolicy::from_ref(&state);

    router
        .layer(middleware::from_fn_with_state(
            rewrite_state,
            rewrite_proxy_headers_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            origin_policy,
            validate_origin_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            auth_state,
            require_proxy_auth_middleware,
        ))
        .layer(DefaultBodyLimit::disable())
        .layer(CatchPanicLayer::custom(handle_proxy_panic))
}

async fn probe_upstream_online_with_timeout(host: &str, port: u16, timeout: Duration) -> bool {
    tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host, port)))
        .await
        .is_ok_and(|res| res.is_ok())
}

pub async fn probe_upstream_online(host: &str, port: u16) -> bool {
    probe_upstream_online_with_timeout(host, port, PROXY_HEALTH_PROBE_TIMEOUT).await
}

/// Binds one dedicated ephemeral TCP listener per configured `--proxy` target (`ADR-001`),
/// registers each port in `OriginPolicy` and `LifecycleCoordinator`, and spawns its server loop.
pub async fn spawn_proxy_listeners(
    state: Arc<AppState>,
    tls_config: Option<RustlsConfig>,
) -> io::Result<Vec<JoinHandle<io::Result<()>>>> {
    let specs = state.config.proxies.clone();

    // Bind every listener first so a bind failure returns cleanly without leaking partial tasks.
    let mut bound = Vec::with_capacity(specs.len());
    for spec in specs {
        let (listener, local_addr) = bind_tcp_listener(state.config.bind_ip, 0)?;
        bound.push((spec, listener, local_addr.port()));
    }

    // Probe all upstreams concurrently with a tight startup timeout (`NFR-2`).
    let probe_results = join_all(bound.iter().map(|(spec, _, _)| {
        probe_upstream_online_with_timeout(
            &spec.upstream_host,
            spec.upstream_port,
            PROXY_STARTUP_PROBE_TIMEOUT,
        )
    }))
    .await;

    let mut statuses = Vec::with_capacity(bound.len());
    for ((spec, _, lan_port), online) in bound.iter().zip(probe_results) {
        state.register_bound_port(*lan_port);
        statuses.push(ProxyStatus {
            name: spec.name.clone(),
            upstream_host: spec.upstream_host.clone(),
            upstream_port: spec.upstream_port,
            lan_port: *lan_port,
            online,
        });
    }
    state.proxies.write().extend(statuses);

    let mut handles = Vec::with_capacity(bound.len());
    for (spec, listener, _) in bound {
        let router = build_proxy_router(&spec, Arc::clone(&state));
        let server_handle: Handle<SocketAddr> = Handle::new();
        state
            .lifecycle
            .register_server_handle(server_handle.clone());

        let task = match tls_config.clone() {
            Some(tls) => {
                let mut server = axum_server::from_tcp_rustls(listener, tls)?
                    .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                    .handle(server_handle);
                server
                    .http_builder()
                    .http1()
                    .header_read_timeout(HTTP_HEADER_READ_TIMEOUT);
                tokio::spawn(async move {
                    server
                        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                        .await
                })
            }
            None => {
                let mut server = axum_server::from_tcp(listener)?
                    .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                    .handle(server_handle);
                server
                    .http_builder()
                    .http1()
                    .header_read_timeout(HTTP_HEADER_READ_TIMEOUT);
                tokio::spawn(async move {
                    server
                        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                        .await
                })
            }
        };

        handles.push(task);
    }

    Ok(handles)
}

/// Polls each upstream target's TCP reachability every `poll_interval` (`FR-6.3`) and emits
/// `ServerEvent::ProxyHealth` whenever status flips.
pub fn spawn_proxy_health_poller(state: Arc<AppState>, poll_interval: Duration) {
    let cancel = state.lifecycle.cancel_token();
    let tracker = state.lifecycle.tracker().clone();
    tracker.spawn(async move {
        let mut interval = tokio::time::interval(poll_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // First tick fires immediately; skip it because `spawn_proxy_listeners` already probed.
        interval.tick().await;

        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = interval.tick() => {
                    let targets: Vec<(String, u16, u16)> = {
                        let guard = state.proxies.read();
                        guard
                            .iter()
                            .map(|p| (p.upstream_host.clone(), p.upstream_port, p.lan_port))
                            .collect()
                    };

                    if targets.is_empty() {
                        continue;
                    }

                    let probe_results = join_all(
                        targets
                            .iter()
                            .map(|(host, port, _)| probe_upstream_online(host, *port)),
                    )
                    .await;
                    let results: Vec<(u16, bool)> = targets
                        .into_iter()
                        .zip(probe_results)
                        .map(|((_, _, lan_port), online)| (lan_port, online))
                        .collect();

                    let mut changes = Vec::new();
                    {
                        let mut guard = state.proxies.write();
                        for (lan_port, online) in results {
                            if let Some(entry) = guard.iter_mut().find(|p| p.lan_port == lan_port)
                                && entry.online != online
                            {
                                entry.online = online;
                                changes.push(ServerEvent::ProxyHealth {
                                    name: entry.name.clone(),
                                    lan_port: entry.lan_port,
                                    online,
                                });
                            }
                        }
                    }

                    for evt in changes {
                        let _ = state.events.send(evt);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_upstream_base_url_and_host_header() {
        let ipv4 = ProxySpec {
            name: "web".to_owned(),
            upstream_host: "127.0.0.1".to_owned(),
            upstream_port: 5173,
        };
        assert_eq!(format_upstream_base_url(&ipv4), "http://127.0.0.1:5173");
        assert_eq!(format_upstream_host_header(&ipv4), "localhost:5173");

        let ipv6_loopback = ProxySpec {
            name: "v6".to_owned(),
            upstream_host: "::1".to_owned(),
            upstream_port: 3000,
        };
        assert_eq!(
            format_upstream_base_url(&ipv6_loopback),
            "http://[::1]:3000"
        );
        assert_eq!(
            format_upstream_host_header(&ipv6_loopback),
            "localhost:3000"
        );

        let lan_remote = ProxySpec {
            name: "api".to_owned(),
            upstream_host: "10.0.0.5".to_owned(),
            upstream_port: 8080,
        };
        assert_eq!(
            format_upstream_base_url(&lan_remote),
            "http://10.0.0.5:8080"
        );
        assert_eq!(format_upstream_host_header(&lan_remote), "10.0.0.5:8080");
    }

    #[test]
    fn strips_only_lanpipe_sid_cookie() {
        assert_eq!(strip_lanpipe_cookie("lanpipe_sid=abc.123.sig"), None);
        assert_eq!(
            strip_lanpipe_cookie("foo=1; lanpipe_sid=abc.123.sig; bar=2"),
            Some("foo=1; bar=2".to_owned())
        );
        assert_eq!(
            strip_lanpipe_cookie("  theme=dark ;  csrftoken=xyz "),
            Some("theme=dark; csrftoken=xyz".to_owned())
        );
        assert_eq!(strip_lanpipe_cookie("   "), None);
    }
}
