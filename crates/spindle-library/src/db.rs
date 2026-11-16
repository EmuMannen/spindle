// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use spindle_types::{Album, AlbumId, ArtSource, Track, TrackId};

use crate::error::Result;
use crate::schema::SCHEMA;

/// Fields needed to create or update an album row. Not `spindle_types::Album`
/// directly: `id`, `art_*` and `disc_count` are database-owned/derived,
/// not supplied by the scanner.
#[derive(Debug, Clone)]
pub struct NewAlbum {
    pub title: String,
    pub album_artist: String,
    pub genre: Option<String>,
    pub year: Option<i32>,
    pub musicbrainz_album_id: Option<String>,
    pub directory_path: String,
}

/// Fields needed to create or update a track row, keyed by `file_path`.
#[derive(Debug, Clone)]
pub struct NewTrack {
    pub album_id: AlbumId,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub artist: Option<String>,
    pub duration_ms: u64,
    pub file_path: String,
    pub file_mtime: i64,
    pub file_size: u64,
    pub codec: String,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub channels: u16,
    pub replaygain_track_gain_db: Option<f32>,
    pub replaygain_track_peak: Option<f32>,
    pub replaygain_album_gain_db: Option<f32>,
    pub replaygain_album_peak: Option<f32>,
}

pub struct LibraryDb {
    conn: Connection,
}

fn art_source_to_str(s: ArtSource) -> &'static str {
    match s {
        ArtSource::Embedded => "embedded",
        ArtSource::Folder => "folder",
        ArtSource::None => "none",
    }
}

fn art_source_from_str(s: &str) -> ArtSource {
    match s {
        "embedded" => ArtSource::Embedded,
        "folder" => ArtSource::Folder,
        _ => ArtSource::None,
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl LibraryDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    /// Insert or update an album, keyed on `(album_artist, title)`.
    /// Art fields are untouched here — set separately via
    /// [`LibraryDb::set_album_art`] once the scanner has extracted it.
    pub fn upsert_album(&self, album: &NewAlbum) -> Result<AlbumId> {
        let now = now_unix();
        let id: i64 = self.conn.query_row(
            "INSERT INTO albums
                (title, album_artist, genre, year, musicbrainz_album_id,
                 directory_path, added_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT (album_artist, title) DO UPDATE SET
                genre = excluded.genre,
                year = excluded.year,
                musicbrainz_album_id = excluded.musicbrainz_album_id,
                directory_path = excluded.directory_path,
                updated_at = excluded.updated_at
             RETURNING id",
            params![
                album.title,
                album.album_artist,
                album.genre,
                album.year,
                album.musicbrainz_album_id,
                album.directory_path,
                now,
            ],
            |row| row.get(0),
        )?;
        Ok(AlbumId(id))
    }

    pub fn set_album_art(
        &self,
        album_id: AlbumId,
        source: ArtSource,
        path: Option<&str>,
        mime: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE albums SET art_source = ?1, art_path = ?2, art_mime = ?3 WHERE id = ?4",
            params![art_source_to_str(source), path, mime, album_id.0],
        )?;
        Ok(())
    }

    /// Insert or update a track, keyed on `file_path`.
    pub fn upsert_track(&self, track: &NewTrack) -> Result<TrackId> {
        let id: i64 = self.conn.query_row(
            "INSERT INTO tracks
                (album_id, disc_no, track_no, title, artist, duration_ms,
                 file_path, file_mtime, file_size, codec, sample_rate,
                 bits_per_sample, channels,
                 replaygain_track_gain_db, replaygain_track_peak,
                 replaygain_album_gain_db, replaygain_album_peak)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17)
             ON CONFLICT (file_path) DO UPDATE SET
                album_id = excluded.album_id,
                disc_no = excluded.disc_no,
                track_no = excluded.track_no,
                title = excluded.title,
                artist = excluded.artist,
                duration_ms = excluded.duration_ms,
                file_mtime = excluded.file_mtime,
                file_size = excluded.file_size,
                codec = excluded.codec,
                sample_rate = excluded.sample_rate,
                bits_per_sample = excluded.bits_per_sample,
                channels = excluded.channels,
                replaygain_track_gain_db = excluded.replaygain_track_gain_db,
                replaygain_track_peak = excluded.replaygain_track_peak,
                replaygain_album_gain_db = excluded.replaygain_album_gain_db,
                replaygain_album_peak = excluded.replaygain_album_peak
             RETURNING id",
            params![
                track.album_id.0,
                track.disc_no,
                track.track_no,
                track.title,
                track.artist,
                track.duration_ms as i64,
                track.file_path,
                track.file_mtime,
                track.file_size as i64,
                track.codec,
                track.sample_rate,
                track.bits_per_sample,
                track.channels,
                track.replaygain_track_gain_db,
                track.replaygain_track_peak,
                track.replaygain_album_gain_db,
                track.replaygain_album_peak,
            ],
            |row| row.get(0),
        )?;
        Ok(TrackId(id))
    }

    /// The stored `(file_mtime, file_size)` for a track at `file_path`,
    /// if one exists — used by the scanner to skip re-parsing tags for
    /// files that haven't changed since the last scan.
    pub fn track_fingerprint(&self, file_path: &str) -> Result<Option<(i64, u64)>> {
        let row = self
            .conn
            .query_row(
                "SELECT file_mtime, file_size FROM tracks WHERE file_path = ?1",
                params![file_path],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? as u64)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_album(&self, id: AlbumId) -> Result<Option<Album>> {
        self.conn
            .query_row(
                "SELECT a.id, a.title, a.album_artist, a.genre, a.year,
                        a.musicbrainz_album_id, a.directory_path,
                        a.art_source, a.art_path, a.art_mime,
                        (SELECT COUNT(DISTINCT disc_no) FROM tracks WHERE album_id = a.id)
                 FROM albums a WHERE a.id = ?1",
                params![id.0],
                row_to_album,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_albums(&self) -> Result<Vec<Album>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.title, a.album_artist, a.genre, a.year,
                    a.musicbrainz_album_id, a.directory_path,
                    a.art_source, a.art_path, a.art_mime,
                    (SELECT COUNT(DISTINCT disc_no) FROM tracks WHERE album_id = a.id)
             FROM albums a ORDER BY a.album_artist, a.title",
        )?;
        let rows = stmt.query_map([], row_to_album)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn list_tracks_for_album(&self, album_id: AlbumId) -> Result<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, album_id, disc_no, track_no, title, artist, duration_ms,
                    file_path, file_mtime, file_size, codec, sample_rate,
                    bits_per_sample, channels,
                    replaygain_track_gain_db, replaygain_track_peak,
                    replaygain_album_gain_db, replaygain_album_peak
             FROM tracks WHERE album_id = ?1 ORDER BY disc_no, track_no",
        )?;
        let rows = stmt.query_map(params![album_id.0], row_to_track)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Deletes every track whose `file_path` lies under `root` but isn't
    /// in `keep` (the set of paths this scan actually saw on disk) —
    /// otherwise a file removed since the last scan lingers in the
    /// database, and in Sleeves' library view, forever. Returns the
    /// number of tracks removed and the distinct albums they belonged
    /// to, so the caller can then drop any album left with zero tracks.
    pub fn delete_tracks_not_in(&self, root: &Path, keep: &HashSet<String>) -> Result<(usize, Vec<AlbumId>)> {
        let mut stmt = self.conn.prepare("SELECT id, album_id, file_path FROM tracks")?;
        let rows: Vec<(i64, i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;

        let mut removed = 0usize;
        let mut touched_albums = Vec::new();
        for (track_id, album_id, file_path) in rows {
            if Path::new(&file_path).starts_with(root) && !keep.contains(&file_path) {
                self.conn.execute("DELETE FROM tracks WHERE id = ?1", params![track_id])?;
                removed += 1;
                touched_albums.push(AlbumId(album_id));
            }
        }
        touched_albums.sort_by_key(|id| id.0);
        touched_albums.dedup();
        Ok((removed, touched_albums))
    }

    /// Deletes every album in `album_ids` that no longer has any tracks,
    /// returning the deleted rows so the caller can also remove their
    /// cached art file from disk.
    pub fn delete_albums_without_tracks(&self, album_ids: &[AlbumId]) -> Result<Vec<Album>> {
        let mut deleted = Vec::new();
        for &album_id in album_ids {
            let track_count: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM tracks WHERE album_id = ?1",
                params![album_id.0],
                |row| row.get(0),
            )?;
            if track_count == 0 {
                if let Some(album) = self.get_album(album_id)? {
                    deleted.push(album);
                }
                self.conn.execute("DELETE FROM albums WHERE id = ?1", params![album_id.0])?;
            }
        }
        Ok(deleted)
    }
}

fn row_to_album(row: &rusqlite::Row) -> rusqlite::Result<Album> {
    Ok(Album {
        id: AlbumId(row.get(0)?),
        title: row.get(1)?,
        album_artist: row.get(2)?,
        genre: row.get(3)?,
        year: row.get(4)?,
        musicbrainz_album_id: row.get(5)?,
        directory_path: row.get(6)?,
        art_source: art_source_from_str(&row.get::<_, String>(7)?),
        art_path: row.get(8)?,
        art_mime: row.get(9)?,
        disc_count: row.get::<_, i64>(10)? as u32,
    })
}

fn row_to_track(row: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: TrackId(row.get(0)?),
        album_id: AlbumId(row.get(1)?),
        disc_no: row.get(2)?,
        track_no: row.get(3)?,
        title: row.get(4)?,
        artist: row.get(5)?,
        duration_ms: row.get::<_, i64>(6)? as u64,
        file_path: row.get(7)?,
        file_mtime: row.get(8)?,
        file_size: row.get::<_, i64>(9)? as u64,
        codec: row.get(10)?,
        sample_rate: row.get(11)?,
        bits_per_sample: row.get(12)?,
        channels: row.get(13)?,
        replaygain_track_gain_db: row.get(14)?,
        replaygain_track_peak: row.get(15)?,
        replaygain_album_gain_db: row.get(16)?,
        replaygain_album_peak: row.get(17)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_album() -> NewAlbum {
        NewAlbum {
            title: "Discovery".to_string(),
            album_artist: "Daft Punk".to_string(),
            genre: Some("Electronic".to_string()),
            year: Some(2001),
            musicbrainz_album_id: None,
            directory_path: "/music/Daft Punk/Discovery".to_string(),
        }
    }

    fn sample_track(album_id: AlbumId, disc_no: u32, track_no: u32, file: &str) -> NewTrack {
        NewTrack {
            album_id,
            disc_no,
            track_no,
            title: format!("Track {track_no}"),
            artist: Some("Daft Punk".to_string()),
            duration_ms: 200_000,
            file_path: file.to_string(),
            file_mtime: 1_700_000_000,
            file_size: 30_000_000,
            codec: "flac".to_string(),
            sample_rate: 44_100,
            bits_per_sample: 16,
            channels: 2,
            replaygain_track_gain_db: Some(-6.2),
            replaygain_track_peak: Some(0.98),
            replaygain_album_gain_db: Some(-6.0),
            replaygain_album_peak: Some(0.99),
        }
    }

    #[test]
    fn upsert_album_is_idempotent_on_artist_title() {
        let db = LibraryDb::open_in_memory().unwrap();
        let id1 = db.upsert_album(&sample_album()).unwrap();
        let id2 = db.upsert_album(&sample_album()).unwrap();
        assert_eq!(id1, id2, "same (album_artist, title) must resolve to one row");
        assert_eq!(db.list_albums().unwrap().len(), 1);
    }

    #[test]
    fn upsert_track_is_idempotent_on_file_path_and_updates_fields() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        let mut track = sample_track(album_id, 1, 1, "/music/Discovery/01.flac");
        let id1 = db.upsert_track(&track).unwrap();

        track.title = "One More Time".to_string();
        let id2 = db.upsert_track(&track).unwrap();
        assert_eq!(id1, id2);

        let tracks = db.list_tracks_for_album(album_id).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "One More Time");
    }

    #[test]
    fn track_fingerprint_detects_unchanged_files() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        let track = sample_track(album_id, 1, 1, "/music/Discovery/01.flac");
        db.upsert_track(&track).unwrap();

        let fp = db.track_fingerprint(&track.file_path).unwrap();
        assert_eq!(fp, Some((track.file_mtime, track.file_size)));
        assert_eq!(db.track_fingerprint("/does/not/exist.flac").unwrap(), None);
    }

    #[test]
    fn multi_disc_album_orders_tracks_and_reports_disc_count() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        db.upsert_track(&sample_track(album_id, 2, 1, "/music/Discovery/d2/01.flac"))
            .unwrap();
        db.upsert_track(&sample_track(album_id, 1, 2, "/music/Discovery/d1/02.flac"))
            .unwrap();
        db.upsert_track(&sample_track(album_id, 1, 1, "/music/Discovery/d1/01.flac"))
            .unwrap();

        let tracks = db.list_tracks_for_album(album_id).unwrap();
        let order: Vec<(u32, u32)> = tracks.iter().map(|t| (t.disc_no, t.track_no)).collect();
        assert_eq!(order, vec![(1, 1), (1, 2), (2, 1)]);

        let album = db.get_album(album_id).unwrap().unwrap();
        assert_eq!(album.disc_count, 2);
    }

    #[test]
    fn set_album_art_round_trips() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        db.set_album_art(
            album_id,
            ArtSource::Embedded,
            Some("/var/lib/spindle/art/album_1.jpg"),
            Some("image/jpeg"),
        )
        .unwrap();

        let album = db.get_album(album_id).unwrap().unwrap();
        assert_eq!(album.art_source, ArtSource::Embedded);
        assert_eq!(
            album.art_path.as_deref(),
            Some("/var/lib/spindle/art/album_1.jpg")
        );
        assert_eq!(album.art_mime.as_deref(), Some("image/jpeg"));
    }

    #[test]
    fn get_album_returns_none_for_missing_id() {
        let db = LibraryDb::open_in_memory().unwrap();
        assert!(db.get_album(AlbumId(999)).unwrap().is_none());
    }

    #[test]
    fn delete_tracks_not_in_removes_only_missing_files_under_root() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        db.upsert_track(&sample_track(album_id, 1, 1, "/music/Discovery/01.flac")).unwrap();
        db.upsert_track(&sample_track(album_id, 1, 2, "/music/Discovery/02.flac")).unwrap();

        // Only 02.flac was seen on this scan - 01.flac was deleted from disk.
        let keep: HashSet<String> = ["/music/Discovery/02.flac".to_string()].into_iter().collect();
        let (removed, touched) = db.delete_tracks_not_in(Path::new("/music"), &keep).unwrap();

        assert_eq!(removed, 1);
        assert_eq!(touched, vec![album_id]);
        let remaining = db.list_tracks_for_album(album_id).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].file_path, "/music/Discovery/02.flac");
    }

    #[test]
    fn delete_tracks_not_in_ignores_files_outside_root() {
        let db = LibraryDb::open_in_memory().unwrap();
        let album_id = db.upsert_album(&sample_album()).unwrap();
        db.upsert_track(&sample_track(album_id, 1, 1, "/other-drive/Discovery/01.flac")).unwrap();

        // A scan of /music must not touch tracks that live under a
        // different, unrelated root - they simply weren't visited.
        let (removed, touched) = db.delete_tracks_not_in(Path::new("/music"), &HashSet::new()).unwrap();

        assert_eq!(removed, 0);
        assert!(touched.is_empty());
        assert_eq!(db.list_tracks_for_album(album_id).unwrap().len(), 1);
    }

    #[test]
    fn delete_albums_without_tracks_removes_only_empty_albums() {
        let db = LibraryDb::open_in_memory().unwrap();
        let emptied_album = db.upsert_album(&sample_album()).unwrap();
        let mut still_has_tracks = sample_album();
        still_has_tracks.title = "Random Access Memories".to_string();
        let kept_album = db.upsert_album(&still_has_tracks).unwrap();
        db.upsert_track(&sample_track(kept_album, 1, 1, "/music/RAM/01.flac")).unwrap();

        let deleted = db.delete_albums_without_tracks(&[emptied_album, kept_album]).unwrap();

        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].id, emptied_album);
        assert!(db.get_album(emptied_album).unwrap().is_none());
        assert!(db.get_album(kept_album).unwrap().is_some());
    }
}
