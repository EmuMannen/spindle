// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::Picture;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};

use spindle_types::{AlbumId, ArtSource};

use crate::db::{LibraryDb, NewAlbum, NewTrack};
use crate::error::{Error, Result};

const AUDIO_EXTENSIONS: &[&str] = &["flac", "mp3"];
const FOLDER_ART_NAMES: &[&str] = &[
    "cover.jpg", "cover.jpeg", "cover.png",
    "folder.jpg", "folder.jpeg", "folder.png",
    "front.jpg", "front.jpeg", "front.png",
];

#[derive(Debug, Default)]
pub struct ScanSummary {
    pub tracks_scanned: usize,
    pub tracks_unchanged: usize,
    pub albums_touched: usize,
    /// Tracks removed because their file is no longer present under
    /// `root` (deleted, moved, or renamed since the last scan).
    pub tracks_removed: usize,
    /// Albums removed because every one of their tracks was removed.
    pub albums_removed: usize,
    pub errors: Vec<(PathBuf, String)>,
}

/// One audio file's extracted tags/properties, prior to being grouped
/// into an album and written to the database.
struct ParsedTrack {
    album_title: String,
    album_artist: String,
    genre: Option<String>,
    year: Option<i32>,
    musicbrainz_album_id: Option<String>,
    disc_no: u32,
    track_no: u32,
    title: String,
    artist: Option<String>,
    duration_ms: u64,
    codec: String,
    sample_rate: u32,
    bits_per_sample: u16,
    channels: u16,
    replaygain_track_gain_db: Option<f32>,
    replaygain_track_peak: Option<f32>,
    replaygain_album_gain_db: Option<f32>,
    replaygain_album_peak: Option<f32>,
    picture: Option<Picture>,
}

/// Scans `root` recursively for audio files, groups them into albums by
/// `(album_artist, album)`, and upserts everything into `db`. Cover art
/// is extracted (embedded picture, falling back to a folder image) and
/// cached under `art_cache_dir`. Files whose `(mtime, size)` match what's
/// already stored are skipped without re-parsing tags. Tracks under
/// `root` whose file no longer exists are removed from the database
/// (and any album left with no tracks is removed with them), so a
/// deleted/moved rip doesn't linger forever.
///
/// `on_progress` is called once per audio file considered (whether it
/// turns out to be unchanged, scanned, or errored), with the running
/// count — a scan of a large newly-added library can take minutes on
/// slow hardware, and callers (e.g. the daemon's systemd startup path)
/// use this as a heartbeat rather than going silent for the whole scan.
pub fn scan_directory(
    db: &LibraryDb,
    root: &Path,
    art_cache_dir: &Path,
    mut on_progress: impl FnMut(usize),
) -> Result<ScanSummary> {
    fs::create_dir_all(art_cache_dir).map_err(|e| Error::Io {
        path: art_cache_dir.to_path_buf(),
        source: e,
    })?;

    let mut summary = ScanSummary::default();
    // Album key -> (representative directory, album-level fields, picture)
    let mut album_keys: HashMap<(String, String), AlbumId> = HashMap::new();
    let mut considered: usize = 0;
    // Every file path seen on disk this walk, regardless of whether it
    // turned out unchanged/scanned/errored — anything stored under
    // `root` but NOT in this set by the end is gone from disk.
    let mut seen_paths: HashSet<String> = HashSet::new();

    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        // AppleDouble sidecar files (macOS writes these alongside real
        // files on any filesystem without native resource-fork/xattr
        // support — SMB, NFS, exFAT, ...) keep the original extension,
        // so they pass the check above, but aren't real audio and
        // nothing well-formed should attempt to parse them as such.
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("._")) {
            continue;
        }

        considered += 1;
        on_progress(considered);

        let path_str = path.to_string_lossy().to_string();
        seen_paths.insert(path_str.clone());
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                summary.errors.push((path.to_path_buf(), e.to_string()));
                continue;
            }
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let size = meta.len();

        if let Ok(Some((existing_mtime, existing_size))) = db.track_fingerprint(&path_str)
            && existing_mtime == mtime
            && existing_size == size
        {
            summary.tracks_unchanged += 1;
            continue;
        }

        // catch_unwind, not just `?`: lofty is a third-party parser fed
        // arbitrary (sometimes actively malformed, e.g. a mis-tagged
        // non-audio file) input, and a panic deep inside it would
        // otherwise unwind straight past the `Err` arm below and abort
        // the whole scan over one bad file. Same containment pattern
        // used in spindle-player for the same reason.
        let parsed = match std::panic::catch_unwind(|| parse_track(path)) {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                summary.errors.push((path.to_path_buf(), e.to_string()));
                continue;
            }
            Err(panic) => {
                let message = panic_message(&panic);
                tracing::warn!(path = %path.display(), %message, "tag parser panicked; skipping file");
                summary.errors.push((path.to_path_buf(), format!("tag parser panicked: {message}")));
                continue;
            }
        };

        let album_key = (parsed.album_artist.clone(), parsed.album_title.clone());
        // A DB write failure here (e.g. a transient "database is
        // locked" or disk error) is recorded into `summary.errors` and
        // this file is skipped, same as a tag-parse failure above —
        // not propagated via `?`, which would silently abort the walk
        // over every file later in `root`.
        let album_id = if let Some(id) = album_keys.get(&album_key) {
            *id
        } else {
            let directory_path = path
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let id = match db.upsert_album(&NewAlbum {
                title: parsed.album_title.clone(),
                album_artist: parsed.album_artist.clone(),
                genre: parsed.genre.clone(),
                year: parsed.year,
                musicbrainz_album_id: parsed.musicbrainz_album_id.clone(),
                directory_path: directory_path.clone(),
            }) {
                Ok(id) => id,
                Err(e) => {
                    summary.errors.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            };

            // Art is secondary to the album/track rows themselves — a
            // failure to cache it shouldn't skip indexing the file.
            let art_result = if let Some(art) = extract_album_art(&parsed, path, art_cache_dir, id) {
                db.set_album_art(id, art.0, Some(&art.1), art.2.as_deref())
            } else if let Some((folder_art, mime)) = find_folder_art(path.parent()) {
                db.set_album_art(id, ArtSource::Folder, Some(&folder_art), Some(&mime))
            } else {
                Ok(())
            };
            if let Err(e) = art_result {
                summary.errors.push((path.to_path_buf(), e.to_string()));
            }

            album_keys.insert(album_key, id);
            summary.albums_touched += 1;
            id
        };

        if let Err(e) = db.upsert_track(&NewTrack {
            album_id,
            disc_no: parsed.disc_no,
            track_no: parsed.track_no,
            title: parsed.title,
            artist: parsed.artist,
            duration_ms: parsed.duration_ms,
            file_path: path_str,
            file_mtime: mtime,
            file_size: size,
            codec: parsed.codec,
            sample_rate: parsed.sample_rate,
            bits_per_sample: parsed.bits_per_sample,
            channels: parsed.channels,
            replaygain_track_gain_db: parsed.replaygain_track_gain_db,
            replaygain_track_peak: parsed.replaygain_track_peak,
            replaygain_album_gain_db: parsed.replaygain_album_gain_db,
            replaygain_album_peak: parsed.replaygain_album_peak,
        }) {
            summary.errors.push((path.to_path_buf(), e.to_string()));
            continue;
        }
        summary.tracks_scanned += 1;
    }

    let (tracks_removed, touched_albums) = db.delete_tracks_not_in(root, &seen_paths)?;
    summary.tracks_removed = tracks_removed;
    if !touched_albums.is_empty() {
        let removed_albums = db.delete_albums_without_tracks(&touched_albums)?;
        for album in &removed_albums {
            if let Some(art_path) = &album.art_path {
                let _ = fs::remove_file(art_path);
            }
        }
        summary.albums_removed = removed_albums.len();
    }

    Ok(summary)
}

fn parse_track(path: &Path) -> Result<ParsedTrack> {
    let tagged_file = Probe::open(path)
        .map_err(|e| Error::TagRead {
            path: path.to_path_buf(),
            source: e,
        })?
        .read()
        .map_err(|e| Error::TagRead {
            path: path.to_path_buf(),
            source: e,
        })?;

    let properties = tagged_file.properties();
    let tag: Option<&Tag> = tagged_file.primary_tag().or_else(|| tagged_file.first_tag());

    let fallback_title = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Unknown Title".to_string());

    let (
        album_title,
        album_artist,
        genre,
        year,
        musicbrainz_album_id,
        disc_no,
        track_no,
        title,
        artist,
        replaygain_track_gain_db,
        replaygain_track_peak,
        replaygain_album_gain_db,
        replaygain_album_peak,
        picture,
    ) = match tag {
        Some(tag) => (
            tag.get_string(ItemKey::AlbumTitle)
                .map(str::to_string)
                .unwrap_or_else(|| "Unknown Album".to_string()),
            tag.get_string(ItemKey::AlbumArtist)
                .or_else(|| tag.get_string(ItemKey::TrackArtist))
                .map(str::to_string)
                .unwrap_or_else(|| "Unknown Artist".to_string()),
            tag.genre().map(|s| s.to_string()),
            tag.date().map(|t| t.year as i32),
            tag.get_string(ItemKey::MusicBrainzReleaseId).map(str::to_string),
            tag.get_string(ItemKey::DiscNumber)
                .and_then(parse_leading_number)
                .unwrap_or(1),
            tag.track().unwrap_or(0),
            tag.title().map(|s| s.to_string()).unwrap_or(fallback_title),
            tag.get_string(ItemKey::TrackArtist).map(str::to_string),
            tag.get_string(ItemKey::ReplayGainTrackGain).and_then(parse_gain_db),
            tag.get_string(ItemKey::ReplayGainTrackPeak).and_then(parse_float),
            tag.get_string(ItemKey::ReplayGainAlbumGain).and_then(parse_gain_db),
            tag.get_string(ItemKey::ReplayGainAlbumPeak).and_then(parse_float),
            tag.pictures().first().cloned(),
        ),
        None => (
            "Unknown Album".to_string(),
            "Unknown Artist".to_string(),
            None,
            None,
            None,
            1,
            0,
            fallback_title,
            None,
            None,
            None,
            None,
            None,
            None,
        ),
    };

    Ok(ParsedTrack {
        album_title,
        album_artist,
        genre,
        year,
        musicbrainz_album_id,
        disc_no,
        track_no,
        title,
        artist,
        duration_ms: properties.duration().as_millis() as u64,
        codec: path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("unknown")
            .to_ascii_lowercase(),
        sample_rate: properties.sample_rate().unwrap_or(0),
        bits_per_sample: properties.bit_depth().unwrap_or(0) as u16,
        channels: properties.channels().unwrap_or(2) as u16,
        replaygain_track_gain_db,
        replaygain_track_peak,
        replaygain_album_gain_db,
        replaygain_album_peak,
        picture,
    })
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn parse_leading_number(s: &str) -> Option<u32> {
    s.split(['/', ' ']).next()?.trim().parse().ok()
}

fn parse_float(s: &str) -> Option<f32> {
    s.trim().parse().ok()
}

fn parse_gain_db(s: &str) -> Option<f32> {
    s.trim().trim_end_matches("dB").trim().parse().ok()
}

/// Writes an embedded picture to the art cache, returning
/// `(source, path, mime)`. Returns `None` if the track had no picture.
fn extract_album_art(
    parsed: &ParsedTrack,
    _source_path: &Path,
    art_cache_dir: &Path,
    album_id: AlbumId,
) -> Option<(ArtSource, String, Option<String>)> {
    let picture = parsed.picture.as_ref()?;
    let mime = picture.mime_type().map(|m| m.to_string());
    let ext = mime
        .as_deref()
        .and_then(|m| m.split('/').next_back())
        .unwrap_or("bin");
    let out_path = art_cache_dir.join(format!("album_{}.{}", album_id.0, ext));
    if fs::write(&out_path, picture.data()).is_err() {
        return None;
    }
    Some((
        ArtSource::Embedded,
        out_path.to_string_lossy().to_string(),
        mime,
    ))
}

fn find_folder_art(dir: Option<&Path>) -> Option<(String, String)> {
    let dir = dir?;
    for name in FOLDER_ART_NAMES {
        let candidate = dir.join(name);
        if candidate.is_file() {
            let mime = if name.ends_with(".png") {
                "image/png"
            } else {
                "image/jpeg"
            };
            return Some((candidate.to_string_lossy().to_string(), mime.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty scratch directory for one test, removed on the way
    /// out. No `tempfile` dependency for this -- a unique path under the
    /// OS temp dir is enough for one-off scan-directory tests.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spindle-library-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn appledouble_sidecar_files_are_skipped_without_being_parsed() {
        let root = temp_dir("appledouble");
        // Deliberately not valid FLAC data. If the `._` skip regressed
        // and this were handed to the tag parser, it would show up in
        // `errors` (or worse — see the panic-containment comment on the
        // scan loop's parse_track call) instead of being silently
        // ignored, which is exactly what this test guards against.
        fs::write(root.join("._track.flac"), b"not a real flac file").unwrap();

        let db = LibraryDb::open_in_memory().unwrap();
        let summary = scan_directory(&db, &root, &root.join("art"), |_| {}).unwrap();

        assert_eq!(summary.tracks_scanned, 0);
        assert!(summary.errors.is_empty(), "expected no errors, got {:?}", summary.errors);

        let _ = fs::remove_dir_all(&root);
    }
}
