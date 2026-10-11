// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS albums (
    id                    INTEGER PRIMARY KEY,
    title                 TEXT NOT NULL,
    album_artist          TEXT NOT NULL,
    genre                 TEXT,
    year                  INTEGER,
    musicbrainz_album_id  TEXT,
    directory_path        TEXT NOT NULL,
    art_source            TEXT NOT NULL DEFAULT 'none',
    art_path              TEXT,
    art_mime              TEXT,
    added_at              INTEGER NOT NULL,
    updated_at            INTEGER NOT NULL,
    UNIQUE (album_artist, title)
);

CREATE TABLE IF NOT EXISTS tracks (
    id                       INTEGER PRIMARY KEY,
    album_id                 INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    disc_no                  INTEGER NOT NULL DEFAULT 1,
    track_no                 INTEGER NOT NULL DEFAULT 0,
    title                    TEXT NOT NULL,
    artist                   TEXT,
    duration_ms              INTEGER NOT NULL,
    file_path                TEXT NOT NULL UNIQUE,
    file_mtime                INTEGER NOT NULL,
    file_size                 INTEGER NOT NULL,
    codec                    TEXT NOT NULL,
    sample_rate               INTEGER NOT NULL,
    bits_per_sample            INTEGER NOT NULL,
    channels                  INTEGER NOT NULL,
    replaygain_track_gain_db   REAL,
    replaygain_track_peak      REAL,
    replaygain_album_gain_db   REAL,
    replaygain_album_peak      REAL
);

CREATE INDEX IF NOT EXISTS idx_tracks_album_id ON tracks(album_id);
CREATE INDEX IF NOT EXISTS idx_tracks_disc_track ON tracks(album_id, disc_no, track_no);
"#;
