// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};

use crate::{AlbumId, TrackId};

/// CD-transport playback state. See DESIGN.md "Transport & queue state
/// machine" for the full rules governing transitions between these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportState {
    Stopped,
    Playing,
    Paused,
}

/// Commands accepted by the Player actor. Sent over its `mpsc` command
/// channel by spindle-api (or any other in-process caller).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    /// Replaces `current` if Stopped; redirected to `Enqueue` if
    /// Playing/Paused (can't swap the disc that's spinning).
    Load { album_id: AlbumId },
    Play,
    Pause,
    Stop,
    /// Eject: clears `current`, auto-advances to the next queued album.
    Reject,
    SkipForward,
    SkipBackward,
    /// Append/insert an album into the queue. Errors with
    /// `already_queued` if `album_id` is already present and
    /// `queue.allow_duplicate_albums` is false.
    Enqueue {
        album_id: AlbumId,
        position: Option<usize>,
    },
    Dequeue {
        index: usize,
    },
    ClearQueue,
    SetVolume {
        enabled: Option<bool>,
        percent: Option<u8>,
    },
    SetNormalization {
        enabled: bool,
    },
}

/// Discrete events broadcast out of the Player actor for the WebSocket
/// status feed. A `PlaybackStatus` snapshot is always available via the
/// `watch` channel; these are the "something changed" push notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    TransportStateChanged { state: TransportState },
    /// `current` album changed (loaded, ejected, or auto-advanced).
    AlbumChanged { album_id: Option<AlbumId> },
    TrackChanged {
        album_id: AlbumId,
        track_id: TrackId,
        disc_no: u32,
        track_no: u32,
    },
    QueueChanged,
    VolumeChanged { enabled: bool, percent: u8 },
    NormalizationChanged { enabled: bool },
    Error { message: String },
}

/// One queued album and its position, as returned by `GET /queue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub position: usize,
    pub album_id: AlbumId,
}

/// Full status snapshot, as returned by `GET /status` and kept current
/// in the Player actor's `watch` channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackStatus {
    pub transport_state: TransportState,
    pub current_album: Option<AlbumId>,
    pub current_track: Option<TrackId>,
    pub disc_no: Option<u32>,
    pub track_no: Option<u32>,
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub volume_enabled: bool,
    pub volume_percent: u8,
    pub normalization_enabled: bool,
    pub queue: Vec<QueueEntry>,
}
