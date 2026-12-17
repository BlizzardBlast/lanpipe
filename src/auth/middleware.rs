use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::auth::PeerInfo;
use crate::error::AppError;
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct AuthenticatedPeer(pub PeerInfo);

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
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let cookie_header = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok());

    let Some(peer) = cookie_header.and_then(|hdr| state.auth.verify_cookie_header(hdr)) else {
        return AppError::Unauthorized("Valid session cookie required.".to_owned()).into_response();
    };

    state.lifecycle.touch_activity();
    request.extensions_mut().insert(AuthenticatedPeer(peer));
    next.run(request).await
}

pub async fn validate_origin_middleware(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(origin_hdr) = request.headers().get(header::ORIGIN) {
        let Ok(origin_str) = origin_hdr.to_str() else {
            return AppError::ForbiddenOrigin("Malformed Origin header.".to_owned())
                .into_response();
        };

        if !state.is_origin_allowed(origin_str) {
            return AppError::ForbiddenOrigin(
                "Cross-origin request blocked by session Origin policy.".to_owned(),
            )
            .into_response();
        }
    }

    next.run(request).await
}

pub async fn enforce_read_only_middleware(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if state.config.read_only && is_mutating_method(request.method()) {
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
