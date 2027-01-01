use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;

use crate::auth::AuthenticatedPeer;
use crate::cli::{Capabilities, ConflictPolicy, MAX_SCRATCHPAD_ITEM_BYTES, PrimaryTab};
use crate::error::{AppError, too_many_requests_html_response, unauthorized_html_response};
use crate::state::{AppState, ProxyStatus};
use crate::transfer::download::serve_file;
use crate::transfer::zip_stream::serve_directory_zip;
use crate::transfer::{ReceivedFileRecord, ResourceDescriptor, ResourceKind};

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
    pipe_buffer_lines: usize,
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

#[derive(Debug, Serialize)]
struct FilesListResponse {
    shared: Vec<ResourceDescriptor>,
    received: Vec<ReceivedFileRecord>,
}

pub async fn healthz() -> Response {
    let mut resp = json_ok(&HealthResponse { status: "ok" });
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn join(State(state): State<Arc<AppState>>, request: Request) -> Response {
    if request.method() != Method::GET {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return resp;
    }
    let peer_ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_canonical());

    if let Some(ip) = peer_ip
        && let Some(retry_after) = state.join_limiter.retry_after_secs(ip)
    {
        return too_many_requests_html_response(
            "Too many invalid join attempts. Wait a minute, then scan the QR code again.",
            retry_after,
        );
    }

    let query = Query::<JoinQuery>::try_from_uri(request.uri()).ok();
    let Some(token) = query.as_ref().and_then(|q| q.0.t.as_deref()) else {
        if let Some(ip) = peer_ip {
            state.join_limiter.record_failure(ip);
        }
        return unauthorized_html_response(
            "Invalid or expired join link. Scan the QR code shown in the host terminal.",
        );
    };

    if !state.auth.verify_capability_token(token) {
        if let Some(ip) = peer_ip {
            state.join_limiter.record_failure(ip);
        }
        return unauthorized_html_response(
            "Invalid or expired join link. Scan the QR code shown in the host terminal.",
        );
    }

    if let Some(ip) = peer_ip {
        state.join_limiter.clear(ip);
    }

    let (peer, set_cookie) = state
        .auth
        .join_or_refresh_peer(request.headers(), state.config.tls);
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
            pipe_buffer_lines: state.config.pipe_buffer_lines,
            on_conflict: state.config.on_conflict,
        },
        proxies,
    };

    let mut response = json_ok(&payload);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn list_files(State(state): State<Arc<AppState>>) -> Response {
    let shared = state.resources.list_descriptors();
    let received = state.received_files.read().iter().rev().cloned().collect();
    let mut response = json_ok(&FilesListResponse { shared, received });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn download_file(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(entry) = state.resources.get(&id) else {
        return Err(AppError::NotFound(
            "Requested resource not found.".to_owned(),
        ));
    };

    match entry.kind {
        ResourceKind::File => serve_file(&state, &entry, &method, &headers).await,
        ResourceKind::Directory => serve_directory_zip(&state, &entry, &method).await,
    }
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
