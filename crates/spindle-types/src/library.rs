// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};

use crate::AlbumId;

/// Where an album's cover art was found, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtSource {
    /// Picture block embedded in the audio file(s).
    Embedded,
    /// A cover/folder image file found alongside the tracks.
    Folder,
    /// No art found for this album.
    None,
}

/// An album: the grouping unit for both the library and playback.
/// Grouped from track tags by `(album_artist, album)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: AlbumId,
    pub title: String,
    pub album_artist: String,
    pub genre: Option<String>,
    pub year: Option<i32>,
    pub musicbrainz_album_id: Option<String>,
    /// Source-of-truth directory this album was scanned from.
    pub directory_path: String,
    pub art_source: ArtSource,
    /// Path to the cached, extracted art file (if `art_source != None`).
    pub art_path: Option<String>,
    pub art_mime: Option<String>,
    /// Number of distinct `disc_no` values among this album's tracks.
    pub disc_count: u32,
}

/// A single track, always associated with exactly one [`Album`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: crate::TrackId,
    pub album_id: AlbumId,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub artist: Option<String>,
    pub duration_ms: u64,
    pub file_path: String,
    pub file_mtime: i64,
    pub file_size: u64,
    /// Codec, e.g. "flac", "mp3" — informational, decoder picks by content.
    pub codec: String,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub channels: u16,
    pub replaygain_track_gain_db: Option<f32>,
    pub replaygain_track_peak: Option<f32>,
    pub replaygain_album_gain_db: Option<f32>,
    pub replaygain_album_peak: Option<f32>,
}
