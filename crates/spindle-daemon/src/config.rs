// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! The single TOML config file DESIGN.md's systemd section calls for —
//! everything `spindle run` needs, so a systemd unit can point at one fixed
//! path instead of a long argument list.
//!
//! ```toml
//! [library]
//! roots = ["/home/user/Music"]
//! db_path = "/var/lib/spindle/library.sqlite3"
//! art_cache_dir = "/var/lib/spindle/art-cache"
//!
//! [playback]
//! device = "default"
//! volume_percent = 50
//!
//! [api]
//! bind = "0.0.0.0:7878"  # see ApiConfig::default()'s doc comment
//! ```
//! Every field outside `library.roots` has a default matching
//! DESIGN.md's stated conservative defaults, so a minimal config only
//! needs to list where the music actually is — `[api] bind` is the one
//! field worth setting explicitly in most real deployments; see
//! `ApiConfig::default()` below for why it isn't the default itself.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub library: LibraryConfig,
    #[serde(default)]
    pub playback: PlaybackConfig,
    #[serde(default)]
    pub api: ApiConfig,
}

#[derive(Debug, Deserialize)]
pub struct LibraryConfig {
    /// Directories scanned (recursively) for FLAC/MP3 files on startup.
    pub roots: Vec<PathBuf>,
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    #[serde(default = "default_art_cache_dir")]
    pub art_cache_dir: PathBuf,
}

fn default_db_path() -> PathBuf {
    PathBuf::from("/var/lib/spindle/library.sqlite3")
}

fn default_art_cache_dir() -> PathBuf {
    PathBuf::from("/var/lib/spindle/art-cache")
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub device: String,
    pub volume_enabled: bool,
    pub volume_percent: u8,
    pub normalization_enabled: bool,
    pub allow_duplicate_albums: bool,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        let defaults = spindle_player::PlayerConfig::default();
        Self {
            device: defaults.device,
            volume_enabled: defaults.volume_enabled,
            volume_percent: defaults.volume_percent,
            normalization_enabled: defaults.normalization_enabled,
            allow_duplicate_albums: defaults.allow_duplicate_albums,
        }
    }
}

impl From<PlaybackConfig> for spindle_player::PlayerConfig {
    fn from(config: PlaybackConfig) -> Self {
        Self {
            device: config.device,
            volume_enabled: config.volume_enabled,
            volume_percent: config.volume_percent,
            normalization_enabled: config.normalization_enabled,
            allow_duplicate_albums: config.allow_duplicate_albums,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct ApiConfig {
    pub bind: SocketAddr,
}

impl Default for ApiConfig {
    /// Loopback-only. Deliberate, not an oversight: there's no
    /// authentication on this API yet, so listening on every interface
    /// out of the box felt like the wrong thing to do silently (see
    /// spindle-api's `CorsLayer::permissive()` for the same reasoning).
    ///
    /// In practice this means most real deployments *do* need to set
    /// `[api] bind` explicitly — a frontend like Sleeves has no backend
    /// of its own to proxy through, so whatever browser has it open
    /// talks to this address directly. If that browser isn't on the
    /// same machine as spindle (the normal case), loopback won't reach
    /// it; set this to `0.0.0.0:<port>` or spindle's specific LAN IP.
    fn default() -> Self {
        Self { bind: "127.0.0.1:7878".parse().unwrap() }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing config file {}", path.display()))
    }
}
