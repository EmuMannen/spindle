// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use spindle_types::{AlbumId, Command};
use serde::Deserialize;

use crate::error::ApiError;
use crate::state::AppState;

/// Every transport/queue/settings endpoint below is the same shape:
/// build a `Command`, hand it to the actor, wait for its verdict. This
/// is the one place that waits and maps `Err` to a status code.
async fn apply(state: &AppState, command: Command) -> Result<StatusCode, ApiError> {
    state.player.send_await(command).await.map_err(classify_command_error)?;
    Ok(StatusCode::ACCEPTED)
}

/// `PlayerHandle::send_await` only reports failures as a `String` (see
/// `error.rs`'s "deliberately coarse for v1" note), but a couple of
/// shapes are distinguishable without a typed error: the actor task
/// being gone entirely is an infrastructure failure, not a normal
/// command rejection, and an out-of-range queue index is "not found"
/// rather than "conflict". Everything else (already queued, nothing to
/// play, an unresolvable album) stays a 409 as before.
fn classify_command_error(message: String) -> ApiError {
    if message == "player actor is not running" || message == "player actor dropped the reply" {
        ApiError::Internal(message)
    } else if message.starts_with("no queued album at index") {
        ApiError::NotFound
    } else {
        ApiError::Conflict(message)
    }
}

#[derive(Deserialize)]
pub struct LoadBody {
    album_id: i64,
}

pub async fn load(
    State(state): State<Arc<AppState>>,
    Json(body): Json<LoadBody>,
) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Load { album_id: AlbumId(body.album_id) }).await
}

pub async fn play(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Play).await
}

pub async fn pause(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Pause).await
}

pub async fn stop(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Stop).await
}

pub async fn reject(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Reject).await
}

pub async fn skip_forward(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::SkipForward).await
}

pub async fn skip_backward(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::SkipBackward).await
}

#[derive(Deserialize)]
pub struct EnqueueBody {
    album_id: i64,
    position: Option<usize>,
}

pub async fn enqueue(
    State(state): State<Arc<AppState>>,
    Json(body): Json<EnqueueBody>,
) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Enqueue { album_id: AlbumId(body.album_id), position: body.position }).await
}

pub async fn dequeue(
    State(state): State<Arc<AppState>>,
    Path(index): Path<usize>,
) -> Result<StatusCode, ApiError> {
    apply(&state, Command::Dequeue { index }).await
}

pub async fn clear_queue(State(state): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    apply(&state, Command::ClearQueue).await
}

pub async fn get_queue(State(state): State<Arc<AppState>>) -> Json<Vec<spindle_types::QueueEntry>> {
    Json(state.player.status().queue)
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> Json<spindle_types::PlaybackStatus> {
    Json(state.player.status())
}

#[derive(serde::Serialize)]
pub struct VolumeView {
    enabled: bool,
    percent: u8,
}

pub async fn get_volume(State(state): State<Arc<AppState>>) -> Json<VolumeView> {
    let status = state.player.status();
    Json(VolumeView { enabled: status.volume_enabled, percent: status.volume_percent })
}

#[derive(Deserialize)]
pub struct SetVolumeBody {
    enabled: Option<bool>,
    percent: Option<u8>,
}

pub async fn put_volume(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SetVolumeBody>,
) -> Result<StatusCode, ApiError> {
    apply(&state, Command::SetVolume { enabled: body.enabled, percent: body.percent }).await
}

#[derive(serde::Serialize)]
pub struct NormalizationView {
    enabled: bool,
}

pub async fn get_normalization(State(state): State<Arc<AppState>>) -> Json<NormalizationView> {
    Json(NormalizationView { enabled: state.player.status().normalization_enabled })
}

#[derive(Deserialize)]
pub struct SetNormalizationBody {
    enabled: bool,
}

pub async fn put_normalization(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SetNormalizationBody>,
) -> Result<StatusCode, ApiError> {
    apply(&state, Command::SetNormalization { enabled: body.enabled }).await
}
