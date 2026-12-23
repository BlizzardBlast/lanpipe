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

    ctx.lifecycle.touch_activity();
    request.extensions_mut().insert(AuthenticatedPeer(peer));
    next.run(request).await
}

/// Enforces `lanpipe_sid` cookie auth on reverse-proxy listeners (`SEC-5`), returning static
/// HTML when `Accept` includes `text/html` and JSON `UNAUTHORIZED` otherwise.
pub async fn require_proxy_auth_middleware(
    State(ctx): State<AuthMiddlewareState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(peer) = ctx.auth.verify_cookie_headers(request.headers()) else {
        let wants_html = request
            .headers()
            .get_all(header::ACCEPT)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| {
                v.split(',')
                    .map(|part| part.split(';').next().unwrap_or("").trim())
                    .any(|mime| mime.eq_ignore_ascii_case("text/html"))
            });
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

    ctx.lifecycle.touch_activity();
    request.extensions_mut().insert(AuthenticatedPeer(peer));
    next.run(request).await
}

pub async fn validate_origin_middleware(
    State(origin_policy): State<OriginPolicy>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(origin_hdr) = request.headers().get(header::ORIGIN) {
        let Ok(origin_str) = origin_hdr.to_str() else {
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
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"));

    if (is_mutating_method(request.method()) || is_ws_upgrade)
        && request
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
    {
        return AppError::ForbiddenOrigin(
            "Cross-site request blocked by Fetch Metadata policy.".to_owned(),
        )
        .into_response();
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
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
