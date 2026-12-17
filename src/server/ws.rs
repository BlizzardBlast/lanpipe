use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;

use crate::auth::{AuthenticatedPeer, PeerInfo};
use crate::lifecycle::GRACEFUL_DRAIN_MS;
use crate::scratchpad::{ScratchItem, ScratchpadError};
use crate::state::{AppState, ServerEvent};

pub const MAX_WS_INBOUND_FRAME_BYTES: usize = 128 * 1024;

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

pub async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.max_message_size(MAX_WS_INBOUND_FRAME_BYTES)
        .max_frame_size(MAX_WS_INBOUND_FRAME_BYTES)
        .on_upgrade(move |socket| handle_ws_connection(socket, state, peer))
}

async fn handle_ws_connection(socket: WebSocket, state: Arc<AppState>, peer: PeerInfo) {
    // Subscribe BEFORE snapshotting so no live events are missed between sync and stream.
    let mut events_rx = state.events.subscribe();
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

    let mut synced_ids: HashSet<String> = HashSet::new();
    if let Some(ref pad) = state.scratchpad {
        let items = pad.snapshot();
        synced_ids.extend(items.iter().map(|i| i.id.clone()));
        if send_json(&mut sender, &DirectServerMessage::ScratchpadSync { items })
            .await
            .is_err()
        {
            return;
        }
    }

    loop {
        tokio::select! {
            biased;
            event = events_rx.recv() => {
                match event {
                    Ok(server_event) => {
                        if let ServerEvent::ScratchpadAdded { ref item } = server_event
                            && synced_ids.remove(&item.id)
                        {
                            continue;
                        }
                        let is_closing = matches!(server_event, ServerEvent::SessionClosing { .. });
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
            () = cancel.cancelled() => {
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
        }
    }
}

async fn handle_client_text(
    raw: &str,
    state: &AppState,
    peer: &PeerInfo,
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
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

async fn send_json<T: Serialize>(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    value: &T,
) -> Result<(), axum::Error> {
    let Ok(text) = serde_json::to_string(value) else {
        return Ok(());
    };
    sender.send(Message::Text(text.into())).await
}
