use std::collections::HashMap;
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
/// already stored are skipped without re-parsing tags.
pub fn scan_directory(
    db: &LibraryDb,
    root: &Path,
    art_cache_dir: &Path,
) -> Result<ScanSummary> {
    fs::create_dir_all(art_cache_dir).map_err(|e| Error::Io {
        path: art_cache_dir.to_path_buf(),
        source: e,
    })?;

    let mut summary = ScanSummary::default();
    // Album key -> (representative directory, album-level fields, picture)
    let mut album_keys: HashMap<(String, String), AlbumId> = HashMap::new();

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

        let path_str = path.to_string_lossy().to_string();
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

        let parsed = match parse_track(path) {
            Ok(p) => p,
            Err(e) => {
                summary.errors.push((path.to_path_buf(), e.to_string()));
                continue;
            }
        };

        let album_key = (parsed.album_artist.clone(), parsed.album_title.clone());
        let album_id = if let Some(id) = album_keys.get(&album_key) {
            *id
        } else {
            let directory_path = path
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let id = db.upsert_album(&NewAlbum {
                title: parsed.album_title.clone(),
                album_artist: parsed.album_artist.clone(),
                genre: parsed.genre.clone(),
                year: parsed.year,
                musicbrainz_album_id: parsed.musicbrainz_album_id.clone(),
                directory_path: directory_path.clone(),
            })?;

            if let Some(art) = extract_album_art(&parsed, path, art_cache_dir, id) {
                db.set_album_art(id, art.0, Some(&art.1), art.2.as_deref())?;
            } else if let Some((folder_art, mime)) = find_folder_art(path.parent()) {
                db.set_album_art(id, ArtSource::Folder, Some(&folder_art), Some(&mime))?;
            }

            album_keys.insert(album_key, id);
            summary.albums_touched += 1;
            id
        };

        db.upsert_track(&NewTrack {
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
        })?;
        summary.tracks_scanned += 1;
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
