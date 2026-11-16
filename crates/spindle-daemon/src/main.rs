// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! Entry point for the spindle daemon. Covers all five build-order
//! steps: library scanning (spindle-library), album-queue playback (the
//! transport/queue actor in spindle-player), the REST/WebSocket API
//! (spindle-api), and — here — systemd integration: `run` is the actual
//! production entry point (config file, `sd_notify` readiness, journald
//! logging), wrapping the same pieces `scan`/`albums`/`play`/`serve`
//! exercise individually as dev/debug commands.

mod config;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::{Parser, Subcommand};
use spindle_types::{AlbumId, Command, Event};

#[derive(Parser)]
#[command(name = "spindle", about = "Album-oriented local music playback daemon")]
struct Cli {
    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Subcommand)]
enum CliCommand {
    /// Scan a directory for audio files and index them into the library database.
    Scan {
        /// Directory to scan recursively for FLAC/MP3 files.
        root: PathBuf,

        #[command(flatten)]
        db: DbArgs,

        /// Directory to cache extracted album art in.
        #[arg(long, default_value = "art-cache")]
        art_cache: PathBuf,
    },

    /// List albums in the library database, with their id (for `play`).
    Albums {
        #[command(flatten)]
        db: DbArgs,

        /// Directory where extracted album art is cached — must match
        /// whatever `scan` was given, if it was overridden.
        #[arg(long, default_value = "art-cache")]
        art_cache: PathBuf,
    },

    /// Queue one or more albums and play them through the transport +
    /// queue actor, gaplessly within each album, auto-advancing between
    /// them — a CLI proof of DESIGN.md's "Transport & queue state
    /// machine" (build order step 3), not a real control surface (that's
    /// the REST/WebSocket API, step 4).
    Play {
        /// Album ids, in queue order, as shown by `spindle albums`.
        #[arg(required = true)]
        album_ids: Vec<i64>,

        #[command(flatten)]
        db: DbArgs,

        #[command(flatten)]
        playback: PlaybackArgs,

        /// Directory where extracted album art is cached — must match
        /// whatever `scan` was given, if it was overridden.
        #[arg(long, default_value = "art-cache")]
        art_cache: PathBuf,
    },

    /// Run the REST + WebSocket control API (DESIGN.md build order step
    /// 4) over a live Player actor, driven by CLI flags rather than a
    /// config file. Prefer `run` for anything resembling real
    /// deployment (config file, library scan on startup, `sd_notify`);
    /// this is the dev/debug path for exercising the API directly.
    Serve {
        #[command(flatten)]
        db: DbArgs,

        /// Address to listen on.
        #[arg(long, default_value = "127.0.0.1:7878")]
        bind: SocketAddr,

        #[command(flatten)]
        playback: PlaybackArgs,

        /// Directory where extracted album art is cached — must match
        /// whatever `scan` was given, if it was overridden.
        #[arg(long, default_value = "art-cache")]
        art_cache: PathBuf,
    },

    /// Run as the actual service: load a config file, scan the
    /// configured library roots, serve the REST/WebSocket API, and
    /// notify systemd (`sd_notify`) once ready. See DESIGN.md's
    /// "systemd integration" section — this is what the unit file runs.
    Run {
        /// Path to the TOML config file — see `spindle-daemon/src/config.rs`
        /// for the full schema and defaults.
        #[arg(long, default_value = "/etc/spindle/config.toml")]
        config: PathBuf,
    },
}

#[derive(clap::Args)]
struct DbArgs {
    /// Path to the SQLite library database.
    #[arg(long, default_value = "library.sqlite3")]
    db: PathBuf,
}

#[derive(clap::Args)]
struct PlaybackArgs {
    /// ALSA device name (see `aplay -L` for choices on this machine).
    #[arg(long, default_value = "default")]
    device: String,

    /// Output volume, 0-100. Conservative default per DESIGN.md: a
    /// service restart should never surprise-blast connected hardware.
    #[arg(long, default_value_t = 50)]
    volume: u8,

    /// Disable the volume stage entirely (bit-perfect passthrough
    /// aside from normalization, if that's still enabled).
    #[arg(long)]
    no_volume: bool,

    /// Disable ReplayGain album-gain normalization.
    #[arg(long)]
    no_normalization: bool,

    /// Allow queuing the same album more than once ("disc stacking").
    #[arg(long)]
    allow_duplicate_albums: bool,
}

impl PlaybackArgs {
    fn into_config(self) -> spindle_player::PlayerConfig {
        spindle_player::PlayerConfig {
            device: self.device,
            volume_enabled: !self.no_volume,
            volume_percent: self.volume,
            normalization_enabled: !self.no_normalization,
            allow_duplicate_albums: self.allow_duplicate_albums,
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Only `run` is meant to execute under systemd; the other commands
    // are interactive dev/debug tools where plain stderr output (not
    // also duplicated into the journal) is what you actually want.
    init_tracing(matches!(cli.command, CliCommand::Run { .. }));

    match cli.command {
        CliCommand::Scan { root, db, art_cache } => scan(root, db.db, art_cache),
        CliCommand::Albums { db, art_cache } => albums(db.db, art_cache),
        CliCommand::Play { album_ids, db, playback, art_cache } => {
            play(db.db, album_ids, playback, art_cache).await
        }
        CliCommand::Serve { db, bind, playback, art_cache } => {
            serve(db.db, bind, playback, art_cache).await
        }
        CliCommand::Run { config } => run(config).await,
    }
}

/// DESIGN.md: "Logging via `tracing` → `tracing-journald`, so
/// `journalctl -u spindle` is the operational story — no separate log files
/// to manage." `tracing_journald::layer()` fails when there's no
/// journal socket to connect to (not running on a systemd system) —
/// falls back to the same stderr formatter the other commands use
/// rather than losing logs entirely.
fn init_tracing(prefer_journald: bool) {
    use tracing_subscriber::prelude::*;

    if prefer_journald {
        match tracing_journald::layer() {
            Ok(layer) => {
                tracing_subscriber::registry()
                    .with(tracing_subscriber::EnvFilter::from_default_env())
                    .with(layer)
                    .init();
                return;
            }
            Err(error) => {
                eprintln!("journald logging unavailable ({error}), falling back to stderr");
            }
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
}

fn scan(root: PathBuf, db: PathBuf, art_cache: PathBuf) -> anyhow::Result<()> {
    let library = spindle_library::Library::open(&db, &art_cache)
        .with_context(|| format!("opening library database at {}", db.display()))?;
    let summary = library
        .scan(&root)
        .with_context(|| format!("scanning {}", root.display()))?;

    println!(
        "scanned {} track(s), {} unchanged, {} album(s) touched, {} track(s) and {} album(s) removed",
        summary.tracks_scanned,
        summary.tracks_unchanged,
        summary.albums_touched,
        summary.tracks_removed,
        summary.albums_removed,
    );
    if !summary.errors.is_empty() {
        println!("{} file(s) failed to parse:", summary.errors.len());
        for (path, err) in &summary.errors {
            println!("  {}: {err}", path.display());
        }
    }
    Ok(())
}

fn albums(db: PathBuf, art_cache: PathBuf) -> anyhow::Result<()> {
    let library = spindle_library::Library::open(&db, &art_cache)
        .with_context(|| format!("opening library database at {}", db.display()))?;
    for album in library.db.list_albums()? {
        println!(
            "{:>4}  {} — {} ({} disc{})",
            album.id.0,
            album.album_artist,
            album.title,
            album.disc_count,
            if album.disc_count == 1 { "" } else { "s" }
        );
    }
    Ok(())
}

/// Adapts spindle-library to the `LibrarySource` trait spindle-player depends
/// on. This is the concrete instance of the "Player only ever resolves
/// album/track IDs via a request/response boundary" rule from
/// DESIGN.md's crate layout notes — synchronous for now since this is
/// still a single-process CLI; step 5's real daemon wiring may turn
/// this into an actual actor-to-actor channel instead.
///
/// `rusqlite::Connection` isn't `Sync` (it has an internal statement
/// cache), but `LibrarySource` needs to be — it's called from the
/// Player actor's task via `Arc<dyn LibrarySource>`. A mutex is
/// overkill in the sense that calls are never actually concurrent
/// (the actor resolves one album at a time), but it's the simplest way
/// to satisfy the bound without restructuring spindle-library.
struct DaemonLibrary(std::sync::Mutex<spindle_library::Library>);

impl spindle_player::LibrarySource for DaemonLibrary {
    fn resolve_album(&self, album_id: AlbumId) -> Result<spindle_player::ResolvedAlbum, spindle_player::ResolveError> {
        let library = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let tracks = library.db.list_tracks_for_album(album_id)?;
        if tracks.is_empty() {
            return Err(format!("album {} has no tracks", album_id.0).into());
        }
        // Per DESIGN.md: album gain (not per-track gain) is applied
        // uniformly across the album. Missing tags fall back to unity
        // gain inside spindle-player's GainConfig.
        let album_gain_db = tracks.iter().find_map(|t| t.replaygain_album_gain_db);
        let tracks = tracks
            .into_iter()
            .map(|t| spindle_player::ResolvedTrack {
                track_id: t.id,
                path: PathBuf::from(t.file_path),
                bits_per_sample: t.bits_per_sample,
                duration_ms: t.duration_ms,
                disc_no: t.disc_no,
                track_no: t.track_no,
            })
            .collect();
        Ok(spindle_player::ResolvedAlbum { tracks, album_gain_db })
    }
}

async fn play(
    db: PathBuf,
    album_ids: Vec<i64>,
    playback: PlaybackArgs,
    art_cache: PathBuf,
) -> anyhow::Result<()> {
    let library = spindle_library::Library::open(&db, &art_cache)
        .with_context(|| format!("opening library database at {}", db.display()))?;

    // Fail fast on a typo'd album id rather than discovering it only
    // as an Event::Error once the actor tries to load it.
    for &id in &album_ids {
        library
            .db
            .get_album(AlbumId(id))?
            .with_context(|| format!("no album with id {id}"))?;
    }

    let handle = spindle_player::spawn_player(
        Arc::new(DaemonLibrary(std::sync::Mutex::new(library))),
        playback.into_config(),
    );

    let mut events = handle.subscribe();
    for &id in &album_ids {
        handle.send(Command::Enqueue { album_id: AlbumId(id), position: None });
    }
    handle.send(Command::Play);

    let mut started = false;
    loop {
        let event = events.recv().await?;
        println!("{event:?}");
        match event {
            Event::TransportStateChanged { state: spindle_types::TransportState::Playing } => {
                started = true;
            }
            Event::TransportStateChanged { state: spindle_types::TransportState::Stopped } if started => {
                break;
            }
            _ => {}
        }
    }

    Ok(())
}

async fn serve(
    db: PathBuf,
    bind: SocketAddr,
    playback: PlaybackArgs,
    art_cache: PathBuf,
) -> anyhow::Result<()> {
    // Two separate connections to the same database (both opened in
    // WAL mode by spindle-library) rather than sharing one behind an extra
    // layer of indirection: the Player actor's resolver and the API's
    // album-browsing endpoints have no reason to coordinate, and SQLite
    // handles concurrent readers/writer across connections natively.
    let player_library = spindle_library::Library::open(&db, &art_cache)
        .with_context(|| format!("opening library database at {}", db.display()))?;
    let api_library = spindle_library::Library::open(&db, &art_cache)
        .with_context(|| format!("opening library database at {}", db.display()))?;

    let handle = spindle_player::spawn_player(
        Arc::new(DaemonLibrary(std::sync::Mutex::new(player_library))),
        playback.into_config(),
    );

    let app = spindle_api::router(spindle_api::AppState {
        library: std::sync::Mutex::new(api_library),
        player: handle,
    });

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(%bind, "listening");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The real service entry point — what the systemd unit actually runs.
/// Loads `config`, scans every configured library root (idempotent:
/// unchanged files are skipped, so a restart is cheap and picks up new
/// rips), spawns the Player actor, binds the API, and only then tells
/// systemd it's ready — `Type=notify` in the unit means systemd (and
/// anything ordered after this service) waits for exactly that signal
/// instead of "the process exists", per DESIGN.md.
async fn run(config_path: PathBuf) -> anyhow::Result<()> {
    let config = config::Config::load(&config_path)?;

    // Two connections to the same DB for the same reason as `serve`:
    // the resolver and the API's browsing endpoints don't need to
    // coordinate, and SQLite's WAL mode (already on, see spindle-library)
    // handles concurrent readers/writer across connections natively.
    let scan_library = spindle_library::Library::open(&config.library.db_path, &config.library.art_cache_dir)
        .with_context(|| format!("opening library database at {}", config.library.db_path.display()))?;
    let roots = config.library.roots.clone();
    // Scanning a freshly-added batch of rips (tag parsing + art
    // extraction per file) can take minutes on slow hardware (e.g. an
    // RPi Zero 2 W) — easily past systemd's default 90s
    // TimeoutStartSec, which kills and restarts the unit mid-scan
    // (restart only "succeeds" because the next attempt skips what the
    // killed one already upserted). Running the scan in a blocking task
    // keeps it off the async executor thread, and EXTEND_TIMEOUT_USEC
    // tells systemd we're still making progress so it extends the start
    // timeout instead of killing us.
    tokio::task::spawn_blocking(move || {
        for root in &roots {
            let mut last_notified = 0usize;
            let result = scan_library.scan_with_progress(root, |considered| {
                if considered - last_notified >= 25 {
                    last_notified = considered;
                    tracing::info!(root = %root.display(), files_considered = considered, "scan in progress");
                    let _ = sd_notify::notify(&[sd_notify::NotifyState::ExtendTimeoutUsec(60_000_000)]);
                }
            });
            match result {
                Ok(summary) => tracing::info!(
                    root = %root.display(),
                    tracks_scanned = summary.tracks_scanned,
                    tracks_unchanged = summary.tracks_unchanged,
                    albums_touched = summary.albums_touched,
                    tracks_removed = summary.tracks_removed,
                    albums_removed = summary.albums_removed,
                    errors = summary.errors.len(),
                    "scan complete"
                ),
                // One bad root (e.g. a removable drive that isn't mounted
                // this boot) shouldn't stop the rest of the library, or the
                // service, from coming up.
                Err(error) => tracing::warn!(root = %root.display(), %error, "scan failed, continuing"),
            }
        }
    })
    .await
    .context("library scan task panicked")?;

    let player_library = spindle_library::Library::open(&config.library.db_path, &config.library.art_cache_dir)
        .with_context(|| format!("opening library database at {}", config.library.db_path.display()))?;
    let api_library = spindle_library::Library::open(&config.library.db_path, &config.library.art_cache_dir)
        .with_context(|| format!("opening library database at {}", config.library.db_path.display()))?;

    let handle = spindle_player::spawn_player(
        Arc::new(DaemonLibrary(std::sync::Mutex::new(player_library))),
        config.playback.into(),
    );

    let app = spindle_api::router(spindle_api::AppState {
        library: std::sync::Mutex::new(api_library),
        player: handle,
    });

    let listener = tokio::net::TcpListener::bind(config.api.bind)
        .await
        .with_context(|| format!("binding {}", config.api.bind))?;

    let _ = sd_notify::notify(&[sd_notify::NotifyState::Ready]);
    tracing::info!(bind = %config.api.bind, "ready");

    axum::serve(listener, app).await?;
    Ok(())
}
