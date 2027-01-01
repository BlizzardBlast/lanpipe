use std::any::Any;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRef, Request, State};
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

use crate::auth::middleware::{
    apply_security_headers, require_proxy_auth_middleware, touch_activity_middleware,
    validate_origin_middleware,
};
use crate::auth::{AuthMiddlewareState, COOKIE_NAME};
use crate::cli::ProxySpec;
use crate::error::{AppError, panic_payload_detail};
use crate::server::HTTP_HEADER_READ_TIMEOUT;
use crate::state::{AppState, ProxyStatus, ServerEvent};

pub const PROXY_HEALTH_POLL_INTERVAL: Duration = Duration::from_secs(3);
pub const PROXY_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
pub const PROXY_STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);
pub const PROXY_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);

static HEADER_X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
static HEADER_X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
static HEADER_X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
static HEADER_FORWARDED: HeaderName = HeaderName::from_static("forwarded");
static HEADER_KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");
static HEADER_PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");

#[derive(Clone)]
struct ProxyRewriteState {
    upstream_host_header: HeaderValue,
    public_scheme: &'static str,
    public_scheme_header: HeaderValue,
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
    if spec.is_loopback() {
        format!("localhost:{}", spec.upstream_port)
    } else if spec.upstream_host.parse::<Ipv6Addr>().is_ok() {
        format!("[{}]:{}", spec.upstream_host, spec.upstream_port)
    } else {
        format!("{}:{}", spec.upstream_host, spec.upstream_port)
    }
}

/// Byte-safe removal of `lanpipe_sid` from incoming `Cookie` headers so non-ASCII `obs-text`
/// upstream cookies are preserved while the session cookie is never leaked upstream (`SEC-5`).
fn strip_lanpipe_cookie_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    let target_name = COOKIE_NAME.as_bytes();
    let mut kept: Vec<&[u8]> = Vec::new();
    for pair in raw.split(|&b| b == b';') {
        let trimmed = pair.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let name = trimmed
            .split(|&b| b == b'=')
            .next()
            .unwrap_or(trimmed)
            .trim_ascii();
        if name != target_name {
            kept.push(trimmed);
        }
    }
    if kept.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    for (i, part) in kept.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(b"; ");
        }
        out.extend_from_slice(part);
    }
    Some(out)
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
    let peer_ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());

    // Strip client-nominated hop-by-hop headers (retaining only `upgrade`, and never stripping
    // framing/end-to-end-critical headers) BEFORE inserting our authoritative `Host` /
    // `X-Forwarded-*` / `Forwarded` headers so a peer cannot nominate them in `Connection:`.
    let mut nominated_to_remove = Vec::new();
    let mut keep_upgrade = false;
    for conn in request.headers().get_all(header::CONNECTION) {
        if let Ok(conn_str) = conn.to_str() {
            for token in conn_str.split(',') {
                let t = token.trim();
                if t.eq_ignore_ascii_case("upgrade") {
                    keep_upgrade = true;
                } else if is_protected_header(t) {
                    continue;
                } else if let Ok(name) = HeaderName::try_from(t) {
                    nominated_to_remove.push(name);
                }
            }
        }
    }

    let headers = request.headers_mut();
    for name in nominated_to_remove {
        headers.remove(&name);
    }
    // RFC 9110 §7.6.1: unconditionally strip standard hop-by-hop headers.
    headers.remove(&HEADER_KEEP_ALIVE);
    headers.remove(&HEADER_PROXY_CONNECTION);
    if keep_upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    } else {
        headers.remove(header::CONNECTION);
        headers.remove(header::UPGRADE);
    }

    // Strip peer-supplied forwarding and proxy hop auth headers so upstream apps never trust
    // spoofed values on an untrusted LAN (`CR-P1-001`, `docs/05-SECURITY-THREAT-MODEL.md` §1).
    headers.remove(&HEADER_X_FORWARDED_HOST);
    headers.remove(&HEADER_X_FORWARDED_PROTO);
    headers.remove(&HEADER_X_FORWARDED_FOR);
    headers.remove(&HEADER_FORWARDED);
    headers.remove(header::PROXY_AUTHORIZATION);
    headers.remove(header::PROXY_AUTHENTICATE);

    if let Some(ip) = peer_ip {
        let ip = ip.to_canonical();
        let ip_str = ip.to_string();
        if let Ok(val) = HeaderValue::from_str(&ip_str) {
            headers.insert(HEADER_X_FORWARDED_FOR.clone(), val);
        }
        let for_val = match ip {
            IpAddr::V4(v4) => format!("for={v4}"),
            IpAddr::V6(v6) => format!("for=\"[{v6}]\""),
        };
        let mut forwarded = for_val;
        if let Some(ref host) = client_host {
            let escaped = host.replace('\\', "\\\\").replace('"', "\\\"");
            forwarded.push_str(&format!(";host=\"{escaped}\""));
        }
        forwarded.push_str(&format!(";proto={}", rewrite.public_scheme));
        if let Ok(val) = HeaderValue::from_str(&forwarded) {
            headers.insert(HEADER_FORWARDED.clone(), val);
        }
    }

    if let Some(host) = client_host
        && let Ok(val) = HeaderValue::from_str(&host)
    {
        headers.insert(HEADER_X_FORWARDED_HOST.clone(), val);
    }

    headers.insert(
        HEADER_X_FORWARDED_PROTO.clone(),
        rewrite.public_scheme_header,
    );
    headers.insert(header::HOST, rewrite.upstream_host_header);

    let sanitized_cookies: Vec<Vec<u8>> = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| strip_lanpipe_cookie_bytes(v.as_bytes()))
        .collect();
    request.headers_mut().remove(header::COOKIE);
    if !sanitized_cookies.is_empty() {
        let total_len: usize = sanitized_cookies.iter().map(Vec::len).sum::<usize>()
            + sanitized_cookies.len().saturating_sub(1) * 2;
        let mut joined = Vec::with_capacity(total_len);
        for (i, chunk) in sanitized_cookies.iter().enumerate() {
            if i > 0 {
                joined.extend_from_slice(b"; ");
            }
            joined.extend_from_slice(chunk);
        }
        if let Ok(val) = HeaderValue::from_bytes(&joined) {
            request.headers_mut().insert(header::COOKIE, val);
        }
    }

    request
        .extensions_mut()
        .insert(TunnelCancellation(rewrite.cancel));

    let mut response = next.run(request).await;
    strip_lanpipe_set_cookie(response.headers_mut());
    response
}

/// Removes upstream `Set-Cookie` headers targeting `lanpipe_sid` so a proxied dev server
/// cannot clobber the host-only Workspace session cookie across ports (`SEC-5`).
/// Parses raw bytes so non-ASCII `obs-text` bytes cannot bypass filtering.
fn strip_lanpipe_set_cookie(headers: &mut axum::http::HeaderMap) {
    if !headers.contains_key(header::SET_COOKIE) {
        return;
    }
    let target_name = COOKIE_NAME.as_bytes();
    let kept: Vec<HeaderValue> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|val| {
            let raw = val.as_bytes();
            let first = raw.split(|&b| b == b';').next().unwrap_or(raw);
            let name = first.split(|&b| b == b'=').next().unwrap_or(first);
            !name.trim_ascii().eq_ignore_ascii_case(target_name)
        })
        .cloned()
        .collect();
    headers.remove(header::SET_COOKIE);
    for val in kept {
        headers.append(header::SET_COOKIE, val);
    }
}

fn is_protected_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("te")
        || name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("content-type")
}

fn handle_proxy_panic(err: Box<dyn Any + Send + 'static>) -> Response {
    let detail = panic_payload_detail(err.as_ref());

    let mut response =
        AppError::Internal(format!("proxy handler panicked: {detail}")).into_response();
    apply_security_headers(response.headers_mut());
    response
}

/// Builds an authenticated HTTP + WebSocket reverse-proxy router for a single `--proxy`
/// target (`FR-6.1`, `FR-6.2`, `SEC-5`).
///
/// Note: `--read-only` intentionally does not apply to proxied apps; the upstream dev server
/// owns its own mutation semantics.
pub fn build_proxy_router(spec: &ProxySpec, lan_port: u16, state: Arc<AppState>) -> Router {
    let upstream_url = format_upstream_base_url(spec);
    let host_header_str = format_upstream_host_header(spec);
    let upstream_host_header = HeaderValue::from_str(&host_header_str)
        .unwrap_or_else(|_| HeaderValue::from_static("localhost"));
    let public_scheme = if state.config.tls { "https" } else { "http" };

    // Use `XForwardedFor::Preserve` because `rewrite_proxy_headers_middleware` builds
    // authoritative `X-Forwarded-*` and RFC 7239 `Forwarded` headers from the original
    // client `Host` before rewriting `Host` to `localhost:<port>`.
    let policy = ProxyPolicy::new()
        .with_host_behaviour(HostBehaviour::Preserve)
        .with_x_forwarded_for(XForwardedFor::Preserve)
        .with_public_scheme(public_scheme)
        .with_upstream_timeout(PROXY_UPSTREAM_TIMEOUT);

    let reverse_proxy = ReverseProxy::new("/", upstream_url).with_policy(policy);
    let router: Router = reverse_proxy.into();

    let rewrite_state = ProxyRewriteState {
        upstream_host_header,
        public_scheme,
        public_scheme_header: HeaderValue::from_static(public_scheme),
        cancel: state.lifecycle.cancel_token(),
    };
    let auth_state = AuthMiddlewareState::from_ref(&state);
    let origin_policy = state.origin_policy.for_port(lan_port);

    router
        .layer(middleware::from_fn_with_state(
            rewrite_state,
            rewrite_proxy_headers_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            auth_state.clone(),
            touch_activity_middleware,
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
    if host.eq_ignore_ascii_case("localhost") {
        // Race IPv4 and IPv6 loopback concurrently so Windows IPv6 refusal delay (~1-2s)
        // never falsely marks an IPv4-only localhost dev server as offline.
        let v4 = tokio::net::TcpStream::connect(("127.0.0.1", port));
        let v6 = tokio::net::TcpStream::connect(("::1", port));
        let race = async {
            tokio::pin!(v4);
            tokio::pin!(v6);
            tokio::select! {
                r4 = &mut v4 => {
                    if r4.is_ok() {
                        true
                    } else {
                        v6.await.is_ok()
                    }
                }
                r6 = &mut v6 => {
                    if r6.is_ok() {
                        true
                    } else {
                        v4.await.is_ok()
                    }
                }
            }
        };
        return tokio::time::timeout(timeout, race).await.unwrap_or(false);
    }

    tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host, port)))
        .await
        .is_ok_and(|res| res.is_ok())
}

pub async fn probe_upstream_online(host: &str, port: u16) -> bool {
    probe_upstream_online_with_timeout(host, port, PROXY_HEALTH_PROBE_TIMEOUT).await
}

/// Binds one dedicated ephemeral TCP listener per configured `--proxy` target (`ADR-001`),
/// constructs per-port `OriginPolicy::for_port(lan_port)` scopes, registers handles in
/// `LifecycleCoordinator`, and spawns each server loop atomically (no partial task leaks).
pub async fn spawn_proxy_listeners(
    state: Arc<AppState>,
    tls_config: Option<RustlsConfig>,
) -> io::Result<Vec<JoinHandle<io::Result<()>>>> {
    let specs = state.config.proxies.clone();

    // Bind every listener asynchronously via tokio so worker threads never block.
    let mut bound = Vec::with_capacity(specs.len());
    for spec in specs {
        let tokio_listener =
            tokio::net::TcpListener::bind(SocketAddr::new(state.config.bind_ip, 0)).await?;
        let listener = tokio_listener.into_std()?;
        let local_addr = listener.local_addr()?;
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
        statuses.push(ProxyStatus {
            name: spec.name.clone(),
            upstream_host: spec.upstream_host.clone(),
            upstream_port: spec.upstream_port,
            lan_port: *lan_port,
            online,
        });
    }

    enum PreparedProxy {
        Plain(
            axum_server::Server<SocketAddr, axum_server::accept::DefaultAcceptor>,
            Router,
            Handle<SocketAddr>,
        ),
        Tls(
            axum_server::Server<SocketAddr, axum_server::tls_rustls::RustlsAcceptor>,
            Router,
            Handle<SocketAddr>,
        ),
    }

    // Construct every `axum_server` before mutating shared state or spawning tasks so errors never leak partial state.
    let mut prepared = Vec::with_capacity(bound.len());
    for (spec, listener, lan_port) in bound {
        let router = build_proxy_router(&spec, lan_port, Arc::clone(&state));
        let server_handle: Handle<SocketAddr> = Handle::new();
        match tls_config.clone() {
            Some(tls) => {
                let mut server = axum_server::from_tcp_rustls(listener, tls)?
                    .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                    .handle(server_handle.clone());
                crate::server::configure_http_builder!(server.http_builder());
                prepared.push(PreparedProxy::Tls(server, router, server_handle));
            }
            None => {
                let mut server = axum_server::from_tcp(listener)?
                    .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                    .handle(server_handle.clone());
                crate::server::configure_http_builder!(server.http_builder());
                prepared.push(PreparedProxy::Plain(server, router, server_handle));
            }
        }
    }

    state.proxies.write().extend(statuses);

    let mut handles = Vec::with_capacity(prepared.len());
    for item in prepared {
        match item {
            PreparedProxy::Plain(server, router, server_handle) => {
                state.lifecycle.register_server_handle(server_handle);
                handles.push(tokio::spawn(async move {
                    server
                        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                        .await
                }));
            }
            PreparedProxy::Tls(server, router, server_handle) => {
                state.lifecycle.register_server_handle(server_handle);
                handles.push(tokio::spawn(async move {
                    server
                        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                        .await
                }));
            }
        }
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

                    let probes = join_all(
                        targets
                            .iter()
                            .map(|(host, port, _)| probe_upstream_online(host, *port)),
                    );
                    let probe_results = tokio::select! {
                        () = cancel.cancelled() => break,
                        res = probes => res,
                    };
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

        let ipv4_mapped_v6 = ProxySpec {
            name: "mapped".to_owned(),
            upstream_host: "::ffff:127.0.0.1".to_owned(),
            upstream_port: 4000,
        };
        assert_eq!(
            format_upstream_host_header(&ipv4_mapped_v6),
            "localhost:4000"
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
