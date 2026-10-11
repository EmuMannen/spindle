// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use spindle_types::{Event, PlaybackStatus};
use serde::Serialize;
use tokio::sync::broadcast;

use crate::state::AppState;

/// Tagged so a client can dispatch on `type` without guessing: a
/// `status` message is a full snapshot (safe to just replace local
/// state with), an `event` message is one discrete thing that happened
/// (track changed, queue changed, ...) per DESIGN.md's Event vocabulary.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsMessage {
    Status(PlaybackStatus),
    Event(Event),
}

pub async fn upgrade(State(state): State<Arc<AppState>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| session(socket, state))
}

/// One connected client: pushes the current status immediately, then
/// every subsequent status change and every discrete event, until the
/// client disconnects. Read-only for v1 — DESIGN.md's REST endpoints are
/// the control surface, this is the push feed.
async fn session(mut socket: WebSocket, state: Arc<AppState>) {
    let mut status_rx = state.player.watch_status();
    let mut events_rx = state.player.subscribe();

    let initial = status_rx.borrow().clone();
    if send(&mut socket, &WsMessage::Status(initial)).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            changed = status_rx.changed() => {
                if changed.is_err() {
                    return; // actor gone
                }
                let status = status_rx.borrow().clone();
                if send(&mut socket, &WsMessage::Status(status)).await.is_err() {
                    return;
                }
            }
            event = events_rx.recv() => match event {
                Ok(event) => {
                    if send(&mut socket, &WsMessage::Event(event)).await.is_err() {
                        return;
                    }
                }
                // A slow client missed some events; the next status
                // snapshot still reflects current reality, so just
                // keep going rather than disconnecting it.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                // No client->server protocol for v1; anything else is ignored.
                Some(Ok(_)) => {}
            },
        }
    }
}

async fn send(socket: &mut WebSocket, message: &WsMessage) -> Result<(), axum::Error> {
    let text = serde_json::to_string(message).expect("WsMessage always serializes");
    socket.send(Message::Text(text.into())).await
}
