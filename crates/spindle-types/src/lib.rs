// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared types used across the spindle crates: library metadata,
//! transport/queue state, and the command/event vocabulary the Player
//! actor speaks. No logic lives here — just data, so spindle-library, spindle-player
//! and spindle-api can all depend on it without depending on each other.

mod ids;
mod library;
mod player;

pub use ids::{AlbumId, TrackId};
pub use library::{Album, ArtSource, Track};
pub use player::{Command, Event, PlaybackStatus, QueueEntry, TransportState};
