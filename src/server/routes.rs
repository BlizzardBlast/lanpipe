use std::sync::Arc;

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;

use crate::auth::AuthenticatedPeer;
use crate::cli::{Capabilities, ConflictPolicy, MAX_SCRATCHPAD_ITEM_BYTES, PrimaryTab};
use crate::error::{AppError, unauthorized_html_response};
use crate::state::{AppState, ProxyStatus};

#[derive(Debug, Deserialize)]
pub struct JoinQuery {
    pub t: Option<String>,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Debug, Serialize)]
struct SessionLimits {
    max_upload_bytes: u64,
    remaining_upload_bytes: u64,
    max_scratchpad_item_bytes: usize,
    on_conflict: ConflictPolicy,
}

#[derive(Debug, Serialize)]
struct SessionResponse {
    session_id: String,
    peer_id: String,
    peer_label: String,
    read_only: bool,
    tls: bool,
    primary_tab: PrimaryTab,
    expires_at: Option<String>,
    capabilities: Capabilities,
    limits: SessionLimits,
    proxies: Vec<ProxyStatus>,
}

pub async fn healthz() -> Response {
    json_ok(&HealthResponse { status: "ok" })
}

pub async fn join(
    State(state): State<Arc<AppState>>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = query.t.as_deref() else {
        return unauthorized_html_response(
            "Invalid or expired join link. Scan the QR code shown in the host terminal.",
        );
    };

    if !state.auth.verify_capability_token(token) {
        return unauthorized_html_response(
            "Invalid or expired join link. Scan the QR code shown in the host terminal.",
        );
    }

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (peer, set_cookie) = state.auth.register_peer(user_agent, state.config.tls);
    state.lifecycle.touch_activity();

    tracing::info!(
        peer_id = %peer.peer_id,
        peer_label = %peer.peer_label,
        "peer joined session"
    );

    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(cookie_val) = HeaderValue::from_str(&set_cookie) {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie_val);
    }
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn root_placeholder(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let cookie_header = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let Some(peer) = cookie_header.and_then(|hdr| state.auth.verify_cookie_header(hdr)) else {
        return unauthorized_html_response(
            "Scan the QR code shown in the host terminal to join this session.",
        );
    };

    state.lifecycle.touch_activity();

    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>lanpipe</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:36rem;margin:3rem auto;padding:0 1rem\">\
         <h1>lanpipe</h1><p>Connected as {} ({}).</p>\
         <p>Session API available at <code>/api/session</code>.</p></body></html>",
        escape_html(&peer.peer_label),
        escape_html(&peer.peer_id)
    );

    let mut response = (StatusCode::OK, html).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

pub async fn get_session(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
) -> Response {
    let expires_at = state
        .config
        .expires_at
        .and_then(|dt| dt.format(&Rfc3339).ok());
    let proxies = state.proxies.read().clone();

    let payload = SessionResponse {
        session_id: state.session_id.to_string(),
        peer_id: peer.peer_id,
        peer_label: peer.peer_label,
        read_only: state.config.read_only,
        tls: state.config.tls,
        primary_tab: state.config.capabilities.primary_tab(),
        expires_at,
        capabilities: state.config.capabilities,
        limits: SessionLimits {
            max_upload_bytes: state.config.max_upload_bytes,
            remaining_upload_bytes: state.remaining_upload_bytes(),
            max_scratchpad_item_bytes: MAX_SCRATCHPAD_ITEM_BYTES,
            on_conflict: state.config.on_conflict,
        },
        proxies,
    };

    json_ok(&payload)
}

pub async fn api_not_found() -> AppError {
    AppError::NotFound("API endpoint not found.".to_owned())
}

fn json_ok<T: Serialize>(value: &T) -> Response {
    match serde_json::to_string(value) {
        Ok(body) => {
            let mut response = (StatusCode::OK, body).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            response
        }
        Err(err) => {
            AppError::Internal(format!("failed to serialize JSON response: {err}")).into_response()
        }
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}
