// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// Maps to an HTTP response. Deliberately coarse for v1 — see
/// DESIGN.md's REST section: the one structured case (`Conflict`)
/// covers everything the Player actor's `send_await` can currently
/// report (already queued, nothing to play, unresolvable album), all
/// of which are "this command can't be applied to the current state"
/// rather than a request-shape problem. Worth splitting out a real
/// 404-vs-409 distinction once the actor's errors are typed rather than
/// strings — noted as a known simplification, not an oversight.
pub enum ApiError {
    NotFound,
    /// The Player actor rejected the command; message is its own.
    Conflict(String),
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            ApiError::Conflict(message) => (StatusCode::CONFLICT, message),
            ApiError::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

impl From<spindle_library::Error> for ApiError {
    fn from(e: spindle_library::Error) -> Self {
        ApiError::Internal(e.to_string())
    }
}
