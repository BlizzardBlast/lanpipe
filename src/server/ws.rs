use std::collections::HashSet;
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

pub const MAX_WS_INBOUND_FRAME_BYTES: usize = 128 * 1024;
pub const PIPE_BATCH_MAX_FRAMES: usize = 32;
pub const PIPE_BATCH_WINDOW: Duration = Duration::from_millis(25);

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

    async fn flush(&mut self, sender: &mut WsSender) -> Result<(), axum::Error> {
        self.flush_deadline = None;
        if self.batch.is_empty() {
            return Ok(());
        }
        let frames = std::mem::take(&mut self.batch);
        send_json(sender, &DirectServerMessage::PipeChunk { frames }).await
    }

    async fn handle_event(
        &mut self,
        event: Result<PipeEvent, broadcast::error::RecvError>,
        sender: &mut WsSender,
    ) -> Result<(), axum::Error> {
        match event {
            Ok(PipeEvent::Frame(frame)) => {
                self.push_frame(frame);
                self.drain_ready(sender).await
            }
            Ok(PipeEvent::Eof { total_frames }) => {
                self.flush(sender).await?;
                self.send_eof_once(total_frames, sender).await?;
                self.rx = None;
                Ok(())
            }
            Err(broadcast::error::RecvError::Lagged(skipped_frames)) => {
                self.flush(sender).await?;
                send_json(sender, &DirectServerMessage::PipeLagged { skipped_frames }).await
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.flush(sender).await?;
                self.rx = None;
                Ok(())
            }
        }
    }

    async fn drain_ready(&mut self, sender: &mut WsSender) -> Result<(), axum::Error> {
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

        if self.batch.len() >= PIPE_BATCH_MAX_FRAMES
            || trailing_lagged.is_some()
            || trailing_eof.is_some()
            || channel_closed
        {
            self.flush(sender).await?;
        }

        if let Some(skipped_frames) = trailing_lagged {
            send_json(sender, &DirectServerMessage::PipeLagged { skipped_frames }).await?;
        }

        if let Some(total_frames) = trailing_eof {
            self.send_eof_once(total_frames, sender).await?;
            self.rx = None;
        } else if channel_closed {
            self.rx = None;
        }

        Ok(())
    }

    async fn send_eof_once(
        &mut self,
        total_frames: u64,
        sender: &mut WsSender,
    ) -> Result<(), axum::Error> {
        if self.eof_sent {
            return Ok(());
        }
        self.eof_sent = true;
        send_json(sender, &DirectServerMessage::PipeEof { total_frames }).await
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

    if send_json(
        &mut sender,
        &DirectServerMessage::Hello {
            peer_id: peer.peer_id.clone(),
            server_time,
        },
    )
    .await
    .is_err()
    {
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
    let mut events_rx = state.events.subscribe();
    let (pipe_backlog, mut pipe_ws) = PipeWsState::init(state.pipe.as_ref());

    let sync_timeout = state.config.body_read_timeout;
    let mut synced_ids: HashSet<String> = HashSet::new();
    if let Some(ref pad) = state.scratchpad {
        let items = pad.snapshot();
        synced_ids.extend(items.iter().map(|i| i.id.clone()));
        let send_res = tokio::time::timeout(
            sync_timeout,
            send_json(&mut sender, &DirectServerMessage::ScratchpadSync { items }),
        )
        .await;
        if !matches!(send_res, Ok(Ok(()))) {
            return;
        }
    }

    if let Some(backlog) = pipe_backlog {
        let send_res = tokio::time::timeout(
            sync_timeout,
            send_json(
                &mut sender,
                &DirectServerMessage::PipeBacklog {
                    frames: backlog.frames,
                    last_seq: backlog.last_seq,
                    eof: backlog.eof,
                },
            ),
        )
        .await;
        if !matches!(send_res, Ok(Ok(()))) {
            return;
        }
    }
    drop(sync_permit);

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = pipe_ws.flush(&mut sender).await;
                if let Some(reason) = state.lifecycle.shutdown_reason() {
                    let _ = send_json(
                        &mut sender,
                        &ServerEvent::SessionClosing {
                            reason: reason.as_str().to_owned(),
                            grace_ms: GRACEFUL_DRAIN_MS,
                        },
                    )
                    .await;
                }
                let _ = sender.send(Message::Close(None)).await;
                break;
            }
            event = events_rx.recv() => {
                match event {
                    Ok(server_event) => {
                        if let ServerEvent::ScratchpadAdded { ref item } = server_event
                            && synced_ids.remove(&item.id)
                        {
                            continue;
                        }
                        let is_closing = matches!(server_event, ServerEvent::SessionClosing { .. });
                        if is_closing && pipe_ws.flush(&mut sender).await.is_err() {
                            break;
                        }
                        if send_json(&mut sender, &server_event).await.is_err() {
                            break;
                        }
                        if is_closing {
                            let _ = sender.send(Message::Close(None)).await;
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(peer_id = %peer.peer_id, skipped, "ws event receiver lagged");
                        // Re-sync scratchpad state cleanly if any control events were missed.
                        if let Some(ref pad) = state.scratchpad {
                            let items = pad.snapshot();
                            synced_ids.clear();
                            synced_ids.extend(items.iter().map(|i| i.id.clone()));
                            if send_json(&mut sender, &DirectServerMessage::ScratchpadSync { items })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = receiver.next() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        if handle_client_text(&text, &state, &peer, &mut sender).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        state.lifecycle.touch_activity();
                        if sender.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Pong(_) | Message::Binary(_))) => {}
                    Some(Err(err)) => {
                        tracing::debug!(peer_id = %peer.peer_id, error = %err, "ws receive error");
                        break;
                    }
                }
            }
            () = wait_pipe_deadline(pipe_ws.flush_deadline) => {
                if pipe_ws.flush(&mut sender).await.is_err() {
                    break;
                }
            }
            pipe_evt = recv_pipe_event(&mut pipe_ws.rx) => {
                if pipe_ws.handle_event(pipe_evt, &mut sender).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn wait_pipe_deadline(deadline: Option<Instant>) {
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
) -> Result<(), axum::Error> {
    let parsed: ClientMessage = match serde_json::from_str(raw) {
        Ok(msg) => msg,
        Err(_) => {
            return send_json(
                sender,
                &DirectServerMessage::Error {
                    code: "INVALID_MESSAGE",
                    message: "Invalid WebSocket message payload.".to_owned(),
                },
            )
            .await;
        }
    };

    match parsed {
        ClientMessage::Ping { ts_ms } => {
            state.lifecycle.touch_activity();
            send_json(sender, &DirectServerMessage::Pong { ts_ms }).await
        }
        ClientMessage::ScratchpadAdd { text } => {
            if state.config.read_only {
                return send_json(
                    sender,
                    &DirectServerMessage::Error {
                        code: "FORBIDDEN_READ_ONLY",
                        message: "Session is in read-only mode; scratchpad writes are disabled."
                            .to_owned(),
                    },
                )
                .await;
            }
            let Some(ref pad) = state.scratchpad else {
                return send_json(
                    sender,
                    &DirectServerMessage::Error {
                        code: "INVALID_MESSAGE",
                        message: "Scratchpad is not enabled for this session.".to_owned(),
                    },
                )
                .await;
            };

            match pad.add(&text, &peer.peer_label) {
                Ok(item) => {
                    state.lifecycle.touch_activity();
                    let _ = state.events.send(ServerEvent::ScratchpadAdded { item });
                    Ok(())
                }
                Err(ScratchpadError::PayloadTooLarge) => {
                    send_json(
                        sender,
                        &DirectServerMessage::Error {
                            code: "PAYLOAD_TOO_LARGE",
                            message: ScratchpadError::PayloadTooLarge.to_string(),
                        },
                    )
                    .await
                }
                Err(ScratchpadError::Empty) => {
                    send_json(
                        sender,
                        &DirectServerMessage::Error {
                            code: "INVALID_MESSAGE",
                            message: ScratchpadError::Empty.to_string(),
                        },
                    )
                    .await
                }
            }
        }
        ClientMessage::ScratchpadDelete { id } => {
            if state.config.read_only {
                return send_json(
                    sender,
                    &DirectServerMessage::Error {
                        code: "FORBIDDEN_READ_ONLY",
                        message: "Session is in read-only mode; scratchpad deletes are disabled."
                            .to_owned(),
                    },
                )
                .await;
            }
            let Some(ref pad) = state.scratchpad else {
                return send_json(
                    sender,
                    &DirectServerMessage::Error {
                        code: "INVALID_MESSAGE",
                        message: "Scratchpad is not enabled for this session.".to_owned(),
                    },
                )
                .await;
            };

            if pad.delete(&id) {
                state.lifecycle.touch_activity();
                let _ = state.events.send(ServerEvent::ScratchpadDeleted { id });
            }
            Ok(())
        }
    }
}

async fn send_json<T: Serialize>(sender: &mut WsSender, value: &T) -> Result<(), axum::Error> {
    let Ok(text) = serde_json::to_string(value) else {
        return Ok(());
    };
    sender.send(Message::Text(text.into())).await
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
