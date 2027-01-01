use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::auth::{AuthenticatedPeer, PeerInfo};
use crate::error::AppError;
use crate::lifecycle::GRACEFUL_DRAIN_MS;
use crate::pipe::{PipeBacklog, PipeEvent, PipeHub, SharedPipeFrame};
use crate::scratchpad::{ScratchItem, ScratchpadError};
use crate::state::{AppState, ServerEvent};
use crate::transfer::ReceivedFileRecord;

pub const MAX_WS_INBOUND_FRAME_BYTES: usize = 256 * 1024;
pub const PIPE_BATCH_MAX_FRAMES: usize = 32;
pub const PIPE_BATCH_WINDOW: Duration = Duration::from_millis(25);
pub const WS_INITIAL_SYNC_TIMEOUT: Duration = Duration::from_secs(10);
pub const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
pub const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
pub const WS_PONG_TIMEOUT: Duration = Duration::from_secs(15);

type WsSender = futures_util::stream::SplitSink<WebSocket, Message>;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum ClientMessage {
    ScratchpadAdd { text: String },
    ScratchpadDelete { id: String },
    Ping { ts_ms: i64 },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum DirectServerMessage {
    Hello {
        peer_id: String,
        server_time: String,
    },
    PipeBacklog {
        frames: Vec<SharedPipeFrame>,
        last_seq: u64,
        eof: bool,
    },
    PipeChunk {
        frames: Vec<SharedPipeFrame>,
    },
    PipeLagged {
        skipped_frames: u64,
    },
    PipeEof {
        total_frames: u64,
    },
    ScratchpadSync {
        items: Vec<ScratchItem>,
    },
    FilesSync {
        received: Vec<ReceivedFileRecord>,
    },
    Pong {
        ts_ms: i64,
    },
    Error {
        code: &'static str,
        message: String,
    },
}

struct PipeWsState {
    rx: Option<broadcast::Receiver<PipeEvent>>,
    last_sent_seq: u64,
    eof_sent: bool,
    batch: Vec<SharedPipeFrame>,
    flush_deadline: Option<Instant>,
}

impl PipeWsState {
    fn init(hub: Option<&Arc<PipeHub>>) -> (Option<PipeBacklog>, Self) {
        let Some(hub) = hub else {
            return (
                None,
                Self {
                    rx: None,
                    last_sent_seq: 0,
                    eof_sent: false,
                    batch: Vec::new(),
                    flush_deadline: None,
                },
            );
        };

        let (backlog, rx) = hub.subscribe_with_backlog();
        let last_sent_seq = backlog.last_seq;
        let eof_sent = backlog.eof;
        (
            Some(backlog),
            Self {
                rx: if eof_sent { None } else { Some(rx) },
                last_sent_seq,
                eof_sent,
                batch: if eof_sent {
                    Vec::new()
                } else {
                    Vec::with_capacity(PIPE_BATCH_MAX_FRAMES)
                },
                flush_deadline: None,
            },
        )
    }

    fn push_frame(&mut self, frame: SharedPipeFrame) {
        Self::push_frame_fields(
            &mut self.last_sent_seq,
            &mut self.batch,
            &mut self.flush_deadline,
            frame,
        );
    }

    fn push_frame_fields(
        last_sent_seq: &mut u64,
        batch: &mut Vec<SharedPipeFrame>,
        flush_deadline: &mut Option<Instant>,
        frame: SharedPipeFrame,
    ) {
        if frame.seq <= *last_sent_seq {
            return;
        }
        *last_sent_seq = frame.seq;
        if batch.is_empty() {
            *flush_deadline = Some(Instant::now() + PIPE_BATCH_WINDOW);
        }
        batch.push(frame);
    }

    async fn flush(&mut self, sender: &mut WsSender, timeout: Duration) -> bool {
        self.flush_deadline = None;
        if self.batch.is_empty() {
            return true;
        }
        let frames = std::mem::take(&mut self.batch);
        send_json_timeout(sender, &DirectServerMessage::PipeChunk { frames }, timeout).await
    }

    async fn handle_event(
        &mut self,
        event: Result<PipeEvent, broadcast::error::RecvError>,
        sender: &mut WsSender,
    ) -> bool {
        match event {
            Ok(PipeEvent::Frame(frame)) => {
                self.push_frame(frame);
                self.drain_ready(sender).await
            }
            Ok(PipeEvent::Eof { total_frames }) => {
                if !self.flush(sender, WS_SEND_TIMEOUT).await {
                    return false;
                }
                if !self.send_eof_once(total_frames, sender).await {
                    return false;
                }
                self.rx = None;
                true
            }
            Err(broadcast::error::RecvError::Lagged(skipped_frames)) => {
                if !self.flush(sender, WS_SEND_TIMEOUT).await {
                    return false;
                }
                send_json_timeout(
                    sender,
                    &DirectServerMessage::PipeLagged { skipped_frames },
                    WS_SEND_TIMEOUT,
                )
                .await
            }
            Err(broadcast::error::RecvError::Closed) => {
                if !self.flush(sender, WS_SEND_TIMEOUT).await {
                    return false;
                }
                self.rx = None;
                true
            }
        }
    }

    async fn drain_ready(&mut self, sender: &mut WsSender) -> bool {
        let mut trailing_lagged: Option<u64> = None;
        let mut trailing_eof: Option<u64> = None;
        let mut channel_closed = false;

        if let Some(ref mut rx) = self.rx {
            while self.batch.len() < PIPE_BATCH_MAX_FRAMES {
                match rx.try_recv() {
                    Ok(PipeEvent::Frame(frame)) => Self::push_frame_fields(
                        &mut self.last_sent_seq,
                        &mut self.batch,
                        &mut self.flush_deadline,
                        frame,
                    ),
                    Ok(PipeEvent::Eof { total_frames }) => {
                        trailing_eof = Some(total_frames);
                        break;
                    }
                    Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                        trailing_lagged = Some(skipped);
                        break;
                    }
                    Err(broadcast::error::TryRecvError::Closed) => {
                        channel_closed = true;
                        break;
                    }
                    Err(broadcast::error::TryRecvError::Empty) => break,
                }
            }
        }

        if (self.batch.len() >= PIPE_BATCH_MAX_FRAMES
            || trailing_lagged.is_some()
            || trailing_eof.is_some()
            || channel_closed)
            && !self.flush(sender, WS_SEND_TIMEOUT).await
        {
            return false;
        }

        if let Some(skipped_frames) = trailing_lagged
            && !send_json_timeout(
                sender,
                &DirectServerMessage::PipeLagged { skipped_frames },
                WS_SEND_TIMEOUT,
            )
            .await
        {
            return false;
        }

        if let Some(total_frames) = trailing_eof {
            if !self.send_eof_once(total_frames, sender).await {
                return false;
            }
            self.rx = None;
        } else if channel_closed {
            self.rx = None;
        }

        true
    }

    async fn send_eof_once(&mut self, total_frames: u64, sender: &mut WsSender) -> bool {
        if self.eof_sent {
            return true;
        }
        self.eof_sent = true;
        send_json_timeout(
            sender,
            &DirectServerMessage::PipeEof { total_frames },
            WS_SEND_TIMEOUT,
        )
        .await
    }
}

pub async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
    ws: WebSocketUpgrade,
) -> Response {
    let Ok(permit) = Arc::clone(&state.ws_permits).try_acquire_owned() else {
        return AppError::TooManyRequests(
            "Too many concurrent live connections for this session.".to_owned(),
        )
        .into_response();
    };
    ws.max_message_size(MAX_WS_INBOUND_FRAME_BYTES)
        .max_frame_size(MAX_WS_INBOUND_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            handle_ws_connection(socket, state, peer).await;
        })
}

async fn handle_ws_connection(socket: WebSocket, state: Arc<AppState>, peer: PeerInfo) {
    let cancel = state.lifecycle.cancel_token();
    let (mut sender, mut receiver) = socket.split();

    let server_time = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());

    let init_deadline = Instant::now() + WS_INITIAL_SYNC_TIMEOUT;
    let hello_msg = DirectServerMessage::Hello {
        peer_id: peer.peer_id.clone(),
        server_time,
    };
    let send_init_ok = tokio::select! {
        () = cancel.cancelled() => false,
        ok = send_json_timeout(
            &mut sender,
            &hello_msg,
            init_deadline.saturating_duration_since(Instant::now()),
        ) => ok,
    };
    if !send_init_ok {
        return;
    }

    // Bound concurrent initial backlog/scratchpad serialization to avoid RSS spikes (`F-3`).
    let sync_permit = tokio::select! {
        () = cancel.cancelled() => return,
        res = state.ws_sync_permits.acquire() => match res {
            Ok(permit) => permit,
            Err(_) => return,
        }
    };

    // Subscribe BEFORE snapshotting so no live events are missed between sync and stream.
    let (scratchpad_snapshot, mut events_rx) = if let Some(ref pad) = state.scratchpad {
        let (items, rx) = pad.subscribe_with_snapshot(&state.events);
        (Some(items), rx)
    } else {
        (None, state.events.subscribe())
    };
    let (pipe_backlog, mut pipe_ws) = PipeWsState::init(state.pipe.as_ref());

    if let Some(items) = scratchpad_snapshot {
        let rem = init_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let sync_msg = DirectServerMessage::ScratchpadSync { items };
        let ok = tokio::select! {
            () = cancel.cancelled() => false,
            ok = send_json_timeout(&mut sender, &sync_msg, rem) => ok,
        };
        if !ok {
            return;
        }
    }

    if let Some(backlog) = pipe_backlog {
        let rem = init_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let backlog_msg = DirectServerMessage::PipeBacklog {
            frames: backlog.frames,
            last_seq: backlog.last_seq,
            eof: backlog.eof,
        };
        let ok = tokio::select! {
            () = cancel.cancelled() => false,
            ok = send_json_timeout(&mut sender, &backlog_msg, rem) => ok,
        };
        if !ok {
            return;
        }
    }
    drop(sync_permit);

    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping_interval.tick().await;
    let mut pong_deadline: Option<Instant> = None;

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                if !pipe_ws.flush(&mut sender, WS_CLOSE_TIMEOUT).await {
                    break;
                }
                if let Some(reason) = state.lifecycle.shutdown_reason()
                    && !send_json_timeout(
                        &mut sender,
                        &ServerEvent::SessionClosing {
                            reason: reason.as_str().to_owned(),
                            grace_ms: GRACEFUL_DRAIN_MS,
                        },
                        WS_CLOSE_TIMEOUT,
                    )
                    .await
                {
                    break;
                }
                let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sender.send(Message::Close(None))).await;
                break;
            }
            () = wait_deadline(pong_deadline) => {
                tracing::debug!(peer_id = %peer.peer_id, "ws pong timeout; closing stale socket");
                break;
            }
            _ = ping_interval.tick() => {
                if !send_msg_timeout(&mut sender, Message::Ping(Vec::new().into()), WS_SEND_TIMEOUT).await {
                    break;
                }
                pong_deadline = Some(Instant::now() + WS_PONG_TIMEOUT);
            }
            event = events_rx.recv() => {
                match event {
                    Ok(server_event) => {
                        let is_closing = matches!(server_event, ServerEvent::SessionClosing { .. });
                        let timeout = if is_closing { WS_CLOSE_TIMEOUT } else { WS_SEND_TIMEOUT };
                        if is_closing && !pipe_ws.flush(&mut sender, timeout).await {
                            break;
                        }
                        if !send_json_timeout(&mut sender, &server_event, timeout).await {
                            break;
                        }
                        if is_closing {
                            let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sender.send(Message::Close(None))).await;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(peer_id = %peer.peer_id, skipped, "ws event receiver lagged");
                        // Re-sync scratchpad, received files, and proxy health states cleanly if control events were missed.
                        if let Some(ref pad) = state.scratchpad {
                            let items = pad.snapshot();
                            if !send_json_timeout(
                                &mut sender,
                                &DirectServerMessage::ScratchpadSync { items },
                                WS_SEND_TIMEOUT,
                            )
                            .await
                            {
                                break;
                            }
                        }
                        if state.uploads.is_some() {
                            let received: Vec<ReceivedFileRecord> = state
                                .received_files
                                .read()
                                .iter()
                                .rev()
                                .cloned()
                                .collect();
                            if !send_json_timeout(
                                &mut sender,
                                &DirectServerMessage::FilesSync { received },
                                WS_SEND_TIMEOUT,
                            )
                            .await
                            {
                                break;
                            }
                        }
                        let proxy_snapshots: Vec<ServerEvent> = state
                            .proxies
                            .read()
                            .iter()
                            .map(|p| ServerEvent::ProxyHealth {
                                name: p.name.clone(),
                                lan_port: p.lan_port,
                                online: p.online,
                            })
                            .collect();
                        let mut ok = true;
                        for evt in proxy_snapshots {
                            if !send_json_timeout(&mut sender, &evt, WS_SEND_TIMEOUT).await {
                                ok = false;
                                break;
                            }
                        }
                        if !ok {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = receiver.next() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        pong_deadline = None;
                        if !handle_client_text(&text, &state, &peer, &mut sender).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        // Tungstenite queues an automatic Pong frame; flush without sending a duplicate Pong.
                        pong_deadline = None;
                        state.lifecycle.touch_activity();
                        if !matches!(
                            tokio::time::timeout(WS_SEND_TIMEOUT, sender.flush()).await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        pong_deadline = None;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        pong_deadline = None;
                        if !send_json_timeout(
                            &mut sender,
                            &DirectServerMessage::Error {
                                code: "INVALID_MESSAGE",
                                message: "Binary WebSocket frames are not supported.".to_owned(),
                            },
                            WS_SEND_TIMEOUT,
                        )
                        .await
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sender.send(Message::Close(None))).await;
                        break;
                    }
                    None => break,
                    Some(Err(err)) => {
                        tracing::debug!(peer_id = %peer.peer_id, error = %err, "ws receive error");
                        break;
                    }
                }
            }
            () = wait_deadline(pipe_ws.flush_deadline) => {
                if !pipe_ws.flush(&mut sender, WS_SEND_TIMEOUT).await {
                    break;
                }
            }
            pipe_evt = recv_pipe_event(&mut pipe_ws.rx) => {
                if !pipe_ws.handle_event(pipe_evt, &mut sender).await {
                    break;
                }
            }
        }
    }
}

async fn wait_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn recv_pipe_event(
    rx: &mut Option<broadcast::Receiver<PipeEvent>>,
) -> Result<PipeEvent, broadcast::error::RecvError> {
    match rx {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn handle_client_text(
    raw: &str,
    state: &AppState,
    peer: &PeerInfo,
    sender: &mut WsSender,
) -> bool {
    let parsed: ClientMessage = match serde_json::from_str(raw) {
        Ok(msg) => msg,
        Err(_) => {
            return send_json_timeout(
                sender,
                &DirectServerMessage::Error {
                    code: "INVALID_MESSAGE",
                    message: "Invalid WebSocket message payload.".to_owned(),
                },
                WS_SEND_TIMEOUT,
            )
            .await;
        }
    };

    match parsed {
        ClientMessage::Ping { ts_ms } => {
            state.lifecycle.touch_activity();
            send_json_timeout(
                sender,
                &DirectServerMessage::Pong { ts_ms },
                WS_SEND_TIMEOUT,
            )
            .await
        }
        ClientMessage::ScratchpadAdd { text } => {
            if state.config.read_only {
                return send_json_timeout(
                    sender,
                    &DirectServerMessage::Error {
                        code: "FORBIDDEN_READ_ONLY",
                        message: "Session is in read-only mode; scratchpad writes are disabled."
                            .to_owned(),
                    },
                    WS_SEND_TIMEOUT,
                )
                .await;
            }
            let Some(ref pad) = state.scratchpad else {
                return send_json_timeout(
                    sender,
                    &DirectServerMessage::Error {
                        code: "INVALID_MESSAGE",
                        message: "Scratchpad is not enabled for this session.".to_owned(),
                    },
                    WS_SEND_TIMEOUT,
                )
                .await;
            };

            match pad.add_and_broadcast(&text, &peer.peer_label, &state.events) {
                Ok(_item) => {
                    state.lifecycle.touch_activity();
                    true
                }
                Err(err @ ScratchpadError::PayloadTooLarge(_)) => {
                    send_json_timeout(
                        sender,
                        &DirectServerMessage::Error {
                            code: "PAYLOAD_TOO_LARGE",
                            message: err.to_string(),
                        },
                        WS_SEND_TIMEOUT,
                    )
                    .await
                }
                Err(ScratchpadError::Empty) => {
                    send_json_timeout(
                        sender,
                        &DirectServerMessage::Error {
                            code: "INVALID_MESSAGE",
                            message: ScratchpadError::Empty.to_string(),
                        },
                        WS_SEND_TIMEOUT,
                    )
                    .await
                }
            }
        }
        ClientMessage::ScratchpadDelete { id } => {
            if state.config.read_only {
                return send_json_timeout(
                    sender,
                    &DirectServerMessage::Error {
                        code: "FORBIDDEN_READ_ONLY",
                        message: "Session is in read-only mode; scratchpad deletes are disabled."
                            .to_owned(),
                    },
                    WS_SEND_TIMEOUT,
                )
                .await;
            }
            let Some(ref pad) = state.scratchpad else {
                return send_json_timeout(
                    sender,
                    &DirectServerMessage::Error {
                        code: "INVALID_MESSAGE",
                        message: "Scratchpad is not enabled for this session.".to_owned(),
                    },
                    WS_SEND_TIMEOUT,
                )
                .await;
            };

            if pad.delete_and_broadcast(&id, &state.events) {
                state.lifecycle.touch_activity();
            }
            true
        }
    }
}

async fn send_msg_timeout(sender: &mut WsSender, msg: Message, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, sender.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn send_json_timeout<T: Serialize>(
    sender: &mut WsSender,
    value: &T,
    timeout: Duration,
) -> bool {
    match serde_json::to_string(value) {
        Ok(text) => send_msg_timeout(sender, Message::Text(text.into()), timeout).await,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize WS frame");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_ws_state_init_drops_rx_and_batch_when_backlog_already_eof() {
        let hub = Arc::new(PipeHub::new(16, 1024));
        hub.push_line("first".to_owned());

        let (backlog_active, ws_active) = PipeWsState::init(Some(&hub));
        assert!(!backlog_active.unwrap().eof);
        assert!(ws_active.rx.is_some());
        assert!(ws_active.batch.capacity() >= PIPE_BATCH_MAX_FRAMES);

        hub.mark_eof();
        let (backlog_eof, ws_eof) = PipeWsState::init(Some(&hub));
        assert!(backlog_eof.unwrap().eof);
        assert!(ws_eof.rx.is_none());
        assert_eq!(ws_eof.batch.capacity(), 0);
    }
}
