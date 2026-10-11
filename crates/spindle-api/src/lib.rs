// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! REST + WebSocket remote-control surface (axum), per DESIGN.md's
//! "Remote control API" section — build-order step 4. Wraps a
//! `spindle_player::PlayerHandle` (transport/queue/volume/normalization
//! control, status) and an `spindle_library::Library` (album browsing +
//! art), composing the two crates that must otherwise stay decoupled
//! from each other.
//!
//! This crate only builds the `axum::Router`; binding a socket and
//! actually serving it is the daemon's job (build-order step 5).

mod albums;
mod error;
mod state;
mod transport;
mod ws;

use std::sync::Arc;

use axum::routing::{get, post};
use axum::Router;
use tower_http::cors::CorsLayer;

pub use error::ApiError;
pub use state::AppState;

pub fn router(state: AppState) -> Router {
    let state = Arc::new(state);
    Router::new()
        .route("/status", get(transport::get_status))
        .route("/albums", get(albums::list_albums))
        .route("/albums/{id}", get(albums::get_album))
        .route("/albums/{id}/art", get(albums::get_album_art))
        .route("/transport/load", post(transport::load))
        .route("/transport/play", post(transport::play))
        .route("/transport/pause", post(transport::pause))
        .route("/transport/stop", post(transport::stop))
        .route("/transport/reject", post(transport::reject))
        .route("/transport/skip-forward", post(transport::skip_forward))
        .route("/transport/skip-backward", post(transport::skip_backward))
        .route("/queue", get(transport::get_queue).post(transport::enqueue).delete(transport::clear_queue))
        .route("/queue/{index}", axum::routing::delete(transport::dequeue))
        .route("/volume", get(transport::get_volume).put(transport::put_volume))
        .route("/normalization", get(transport::get_normalization).put(transport::put_normalization))
        .route("/ws", get(ws::upgrade))
        // Permissive by design, not an oversight: there's no auth on this
        // API at all yet (anything that can reach the port can already
        // issue commands via curl), so restricting *browser* origins would
        // block legitimate frontends like Sleeves — served from any host/
        // port, or straight off disk — without stopping anything a
        // same-origin restriction would actually be protecting against.
        // Revisit together with adding real auth, not before it.
        .layer(CorsLayer::permissive())
        .with_state(state)
}
