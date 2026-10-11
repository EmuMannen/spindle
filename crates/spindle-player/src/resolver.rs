// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use spindle_types::{AlbumId, TrackId};

/// spindle-player never depends on spindle-library directly (see DESIGN.md:
/// "no cyclic knowledge between library/player/api") — this trait is
/// the request/response boundary the Player actor uses to turn an
/// `AlbumId` into playable tracks. The daemon wires a real
/// library-backed implementation in at startup; anything else (tests, a
/// future networked library) just needs to implement this.
pub trait LibrarySource: Send + Sync {
    fn resolve_album(&self, album_id: AlbumId) -> Result<ResolvedAlbum, ResolveError>;
}

pub type ResolveError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone)]
pub struct ResolvedAlbum {
    /// In play order: sorted by `(disc_no, track_no)`.
    pub tracks: Vec<ResolvedTrack>,
    /// Applied uniformly across the whole album — see DESIGN.md's
    /// "Playback engine" section on why album gain, not track gain.
    pub album_gain_db: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct ResolvedTrack {
    pub track_id: TrackId,
    pub path: PathBuf,
    pub bits_per_sample: u16,
    pub duration_ms: u64,
    pub disc_no: u32,
    pub track_no: u32,
}
