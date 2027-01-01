use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use parking_lot::Mutex as SyncMutex;
use percent_encoding::percent_decode_str;
use serde::Serialize;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::sync::Mutex;

use crate::auth::AuthenticatedPeer;
use crate::error::AppError;
use crate::lifecycle::{LifecycleCoordinator, ShutdownReason};
use crate::net::tty::{sanitize_terminal_label, write_stderr_line};
use crate::state::AppState;

const RECV_BUF_CAPACITY: usize = 64 * 1024;
const HEADER_X_FILENAME: &str = "x-filename";

#[derive(Debug, Serialize)]
struct ReceiveResponse {
    bytes_written: u64,
}

/// Single-claim bridge streaming `POST /api/receive` directly into `stdout` (`FR-4.4`).
pub struct RecvGate {
    claimed: AtomicBool,
    sink: Mutex<Option<Box<dyn AsyncWrite + Unpin + Send>>>,
    fatal_error: SyncMutex<Option<String>>,
}

impl RecvGate {
    #[must_use]
    pub fn new_stdout() -> Self {
        Self::with_writer(tokio::io::stdout())
    }

    #[must_use]
    pub fn with_writer<W: AsyncWrite + Unpin + Send + 'static>(writer: W) -> Self {
        Self {
            claimed: AtomicBool::new(false),
            sink: Mutex::new(Some(Box::new(writer))),
            fatal_error: SyncMutex::new(None),
        }
    }

    pub fn try_claim(&self) -> bool {
        self.claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn record_fatal_error(&self, message: String) {
        let mut slot = self.fatal_error.lock();
        if slot.is_none() {
            *slot = Some(message);
        }
    }

    #[must_use]
    pub fn take_fatal_error(&self) -> Option<String> {
        self.fatal_error.lock().take()
    }
}

/// Ensures that if the `receive_payload` future is cancelled/dropped mid-transfer
/// (e.g. HTTP/2 `RST_STREAM` or client disconnect), `lanpipe recv` records a fatal error
/// and shuts down instead of hanging permanently in `409 RECV_ALREADY_CLAIMED`.
struct RecvAbortGuard {
    recv: Arc<RecvGate>,
    lifecycle: LifecycleCoordinator,
    completed: bool,
}

impl Drop for RecvAbortGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.recv
                .record_fatal_error("receive stream aborted before completion".to_owned());
            self.lifecycle.initiate_shutdown(ShutdownReason::RecvError);
        }
    }
}

/// `POST /api/receive` (Reverse Pipe — streams raw body to `stdout` and exits cleanly).
pub async fn receive_payload(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, AppError> {
    let Some(ref recv) = state.recv else {
        return Err(AppError::NotFound(
            "Reverse pipe (`recv`) is not active in this session.".to_owned(),
        ));
    };

    if !recv.try_claim() {
        return Err(AppError::RecvAlreadyClaimed(
            "Another peer has already sent data to this session.".to_owned(),
        ));
    }

    let mut abort_guard = RecvAbortGuard {
        recv: Arc::clone(recv),
        lifecycle: state.lifecycle.clone(),
        completed: false,
    };

    let _permit = Arc::clone(&state.transfer_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("transfer semaphore closed".to_owned()))?;
    let _transfer_guard = state.lifecycle.begin_transfer();

    let sink = {
        let mut guard = recv.sink.lock().await;
        guard.take().ok_or_else(|| {
            AppError::RecvAlreadyClaimed(
                "Another peer has already sent data to this session.".to_owned(),
            )
        })?
    };

    let filename_hint = headers
        .get(HEADER_X_FILENAME)
        .and_then(|v| v.to_str().ok())
        .map(|raw| sanitize_terminal_label(&percent_decode_str(raw).decode_utf8_lossy()))
        .filter(|s| !s.is_empty());

    let mut writer = BufWriter::with_capacity(RECV_BUF_CAPACITY, sink);
    let mut data_stream = body.into_data_stream();
    let mut bytes_written: u64 = 0;

    // Deliberately exempt from the tus body stall timeout: recv is single-claim
    // (`RecvGate::try_claim`) and holds at most one of 8 permits, so it cannot starve
    // other transfers. Streaming producers (`slow_cmd | curl -T -`) may legitimately go
    // idle for long periods, and the session remains bounded by `--ttl` and host Ctrl+C.
    while let Some(chunk_res) = data_stream.next().await {
        let chunk = match chunk_res {
            Ok(bytes) => bytes,
            Err(err) => {
                recv.record_fatal_error(format!("receive stream read error: {err}"));
                state.lifecycle.initiate_shutdown(ShutdownReason::RecvError);
                return Err(AppError::BadRequest(format!(
                    "Receive stream interrupted: {err}"
                )));
            }
        };

        if chunk.is_empty() {
            continue;
        }

        if let Err(err) = writer.write_all(&chunk).await {
            let msg = format!("failed writing received payload to stdout: {err}");
            recv.record_fatal_error(msg.clone());
            state.lifecycle.initiate_shutdown(ShutdownReason::RecvError);
            return Err(AppError::Internal(msg));
        }

        bytes_written = bytes_written.saturating_add(chunk.len() as u64);
        state.lifecycle.touch_activity();
    }

    if let Err(err) = writer.flush().await {
        let msg = format!("failed flushing received payload to stdout: {err}");
        recv.record_fatal_error(msg.clone());
        state.lifecycle.initiate_shutdown(ShutdownReason::RecvError);
        return Err(AppError::Internal(msg));
    }

    drop(writer);

    if !state.config.quiet && !crate::tui::is_tui_active() {
        let safe_peer = sanitize_terminal_label(&peer.peer_label);
        emit_recv_complete_stderr(bytes_written, filename_hint.as_deref(), &safe_peer);
    }

    let json = serde_json::to_vec(&ReceiveResponse { bytes_written }).map_err(|err| {
        AppError::Internal(format!("failed to serialize receive response: {err}"))
    })?;
    let json_len = json.len();

    abort_guard.completed = true;

    let stream = ShutdownAfterResponseStream {
        payload: Some(Bytes::from(json)),
        lifecycle: state.lifecycle.clone(),
        triggered: false,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(len_val) = HeaderValue::from_str(&json_len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, len_val);
    }
    Ok(resp)
}

struct ShutdownAfterResponseStream {
    payload: Option<Bytes>,
    lifecycle: LifecycleCoordinator,
    triggered: bool,
}

impl ShutdownAfterResponseStream {
    fn trigger_shutdown(&mut self) {
        if !self.triggered {
            self.triggered = true;
            self.lifecycle
                .initiate_shutdown(ShutdownReason::RecvComplete);
        }
    }
}

impl Drop for ShutdownAfterResponseStream {
    fn drop(&mut self) {
        self.trigger_shutdown();
    }
}

impl Stream for ShutdownAfterResponseStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if let Some(bytes) = this.payload.take() {
            Poll::Ready(Some(Ok(bytes)))
        } else {
            this.trigger_shutdown();
            Poll::Ready(None)
        }
    }
}

fn emit_recv_complete_stderr(bytes_written: u64, filename: Option<&str>, peer_label: &str) {
    match filename {
        Some(name) => write_stderr_line(&format!(
            "Received '{name}' ({bytes_written} bytes) to stdout from {peer_label}"
        )),
        None => write_stderr_line(&format!(
            "Received {bytes_written} bytes to stdout from {peer_label}"
        )),
    }
}
