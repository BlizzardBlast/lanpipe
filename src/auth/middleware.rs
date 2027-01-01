use std::sync::Arc;

use axum::extract::{FromRef, Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::auth::{AuthService, OriginPolicy, PeerInfo};
use crate::error::{AppError, unauthorized_html_response};
use crate::lifecycle::LifecycleCoordinator;
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct AuthenticatedPeer(pub PeerInfo);

/// Narrowed state slice for [`require_auth_middleware`] (Interface Segregation Principle).
#[derive(Clone)]
pub struct AuthMiddlewareState {
    pub auth: AuthService,
    pub lifecycle: LifecycleCoordinator,
}

impl FromRef<Arc<AppState>> for AuthMiddlewareState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self {
            auth: state.auth.clone(),
            lifecycle: state.lifecycle.clone(),
        }
    }
}

impl FromRef<Arc<AppState>> for OriginPolicy {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state.origin_policy.clone()
    }
}

/// Narrowed state slice for [`enforce_read_only_middleware`] (Interface Segregation Principle).
#[derive(Debug, Clone, Copy)]
pub struct ReadOnlyGuard(pub bool);

impl FromRef<Arc<AppState>> for ReadOnlyGuard {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self(state.config.read_only)
    }
}

pub const CSP_HEADER_VALUE: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

pub async fn security_headers_middleware(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    apply_security_headers(response.headers_mut());
    response
}

pub fn apply_security_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP_HEADER_VALUE),
    );
}

pub async fn require_auth_middleware(
    State(ctx): State<AuthMiddlewareState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(peer) = ctx.auth.verify_cookie_headers(request.headers()) else {
        return AppError::Unauthorized("Valid session cookie required.".to_owned()).into_response();
    };

    request.extensions_mut().insert(AuthenticatedPeer(peer));
    next.run(request).await
}

pub async fn touch_activity_middleware(
    State(ctx): State<AuthMiddlewareState>,
    request: Request,
    next: Next,
) -> Response {
    ctx.lifecycle.touch_activity();
    next.run(request).await
}

/// Enforces `lanpipe_sid` cookie auth on reverse-proxy listeners (`SEC-5`), returning static
/// HTML when `Accept` includes `text/html` (with non-zero quality) and JSON `UNAUTHORIZED` otherwise.
pub async fn require_proxy_auth_middleware(
    State(ctx): State<AuthMiddlewareState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(peer) = ctx.auth.verify_cookie_headers(request.headers()) else {
        let wants_html = accepts_html(request.headers());
        let mut response = if wants_html {
            unauthorized_html_response(
                "Scan the QR code shown in the host terminal to join this session.",
            )
        } else {
            AppError::Unauthorized("Valid session cookie required.".to_owned()).into_response()
        };
        apply_security_headers(response.headers_mut());
        return response;
    };

    request.extensions_mut().insert(AuthenticatedPeer(peer));
    next.run(request).await
}

fn accepts_html(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',').any(|entry| {
                let mut parts = entry.split(';');
                let mime = parts.next().unwrap_or("").trim();
                if !mime.eq_ignore_ascii_case("text/html") {
                    return false;
                }
                for param in parts {
                    if let Some((k, val)) = param.split_once('=')
                        && k.trim().eq_ignore_ascii_case("q")
                        && val
                            .trim()
                            .parse::<f32>()
                            .ok()
                            .is_none_or(|q| !q.is_finite() || q <= 0.0 || q > 1.0)
                    {
                        return false;
                    }
                }
                true
            })
        })
}

pub async fn validate_origin_middleware(
    State(origin_policy): State<OriginPolicy>,
    request: Request,
    next: Next,
) -> Response {
    let mut origin_iter = request.headers().get_all(header::ORIGIN).iter();
    if let Some(first_origin) = origin_iter.next() {
        if origin_iter.next().is_some() {
            return AppError::ForbiddenOrigin(
                "Multiple Origin headers are not permitted.".to_owned(),
            )
            .into_response();
        }
        let Ok(origin_str) = first_origin.to_str() else {
            return AppError::ForbiddenOrigin("Malformed Origin header.".to_owned())
                .into_response();
        };

        if !origin_policy.is_allowed(origin_str) {
            return AppError::ForbiddenOrigin(
                "Cross-origin request blocked by session Origin policy.".to_owned(),
            )
            .into_response();
        }
    }

    let is_ws_upgrade = request
        .headers()
        .get_all(header::UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("websocket"));

    if is_mutating_method(request.method()) || is_ws_upgrade {
        for raw_site in request.headers().get_all("sec-fetch-site") {
            let Ok(site) = raw_site.to_str() else {
                return AppError::ForbiddenOrigin("Malformed Sec-Fetch-Site header.".to_owned())
                    .into_response();
            };
            let trimmed = site.trim();
            if !trimmed.eq_ignore_ascii_case("same-origin") && !trimmed.eq_ignore_ascii_case("none")
            {
                return AppError::ForbiddenOrigin(
                    "Cross-origin request blocked by Fetch Metadata policy.".to_owned(),
                )
                .into_response();
            }
        }
    }

    next.run(request).await
}

pub async fn enforce_read_only_middleware(
    State(ReadOnlyGuard(read_only)): State<ReadOnlyGuard>,
    request: Request,
    next: Next,
) -> Response {
    if read_only && is_mutating_method(request.method()) {
        return AppError::ForbiddenReadOnly(
            "Session is in read-only mode; mutations are disabled.".to_owned(),
        )
        .into_response();
    }

    next.run(request).await
}

fn is_mutating_method(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::accepts_html;

    #[test]
    fn accepts_html_handles_q_zero_nan_and_multiple_headers() {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT, HeaderValue::from_static("text/html"));
        assert!(accepts_html(&h));

        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("text/html;q=0, */*;q=0.8"),
        );
        assert!(!accepts_html(&h));

        h.insert(header::ACCEPT, HeaderValue::from_static("text/html;q=NaN"));
        assert!(!accepts_html(&h));

        h.insert(header::ACCEPT, HeaderValue::from_static("text/html;q=abc"));
        assert!(!accepts_html(&h));

        h.insert(header::ACCEPT, HeaderValue::from_static("text/html;q=1.5"));
        assert!(!accepts_html(&h));

        h.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        h.append(header::ACCEPT, HeaderValue::from_static("TEXT/HTML; Q=0.5"));
        assert!(accepts_html(&h));
    }
}
