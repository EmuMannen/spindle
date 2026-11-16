// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library indexing: scans local FLAC/MP3 files for metadata (Vorbis
//! Comments / ID3) and album art, grouping tracks into albums, and keeps
//! the result in a SQLite database. Pure data-layer — no playback, no
//! transport state; see spindle-player for that.

mod db;
mod error;
mod schema;
mod scan;

pub use db::{LibraryDb, NewAlbum, NewTrack};
pub use error::{Error, Result};
pub use scan::{scan_directory, ScanSummary};

use std::path::{Path, PathBuf};

/// Top-level handle: the database plus where extracted album art is cached.
pub struct Library {
    pub db: LibraryDb,
    art_cache_dir: PathBuf,
}

impl Library {
    pub fn open(db_path: impl AsRef<Path>, art_cache_dir: impl Into<PathBuf>) -> Result<Self> {
        Ok(Self {
            db: LibraryDb::open(db_path)?,
            art_cache_dir: art_cache_dir.into(),
        })
    }

    /// Scans a library root directory, upserting albums/tracks/art into
    /// the database. Safe to call repeatedly (e.g. on a timer, or from a
    /// filesystem-watch handler) — unchanged files are skipped cheaply.
    pub fn scan(&self, root: impl AsRef<Path>) -> Result<ScanSummary> {
        self.scan_with_progress(root, |_| {})
    }

    /// Same as `scan`, but calls `on_progress` with a running count of
    /// audio files considered — see `scan_directory`'s doc comment.
    pub fn scan_with_progress(&self, root: impl AsRef<Path>, on_progress: impl FnMut(usize)) -> Result<ScanSummary> {
        scan_directory(&self.db, root.as_ref(), &self.art_cache_dir, on_progress)
    }
}
