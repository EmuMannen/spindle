// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback engine: symphonia decode + ALSA output with gapless
//! buffering within an album, ReplayGain/volume as a combined gain
//! stage, and — as of build-order step 3 — the CD-transport + queue
//! state machine from DESIGN.md, running as a `spawn_player` actor task
//! plus a dedicated playback worker thread.
//!
//! No API yet (REST/WebSocket is step 4): callers drive the actor
//! directly through [`PlayerHandle`].

mod actor;
mod decode;
mod error;
mod gain;
mod output;
mod resolver;
mod worker;

pub use actor::{PlayerConfig, PlayerHandle, spawn_player};
pub use error::{Error, Result};
pub use gain::GainConfig;
pub use output::{AlsaOutput, OutputFormat, WriteOutcome};
pub use resolver::{LibrarySource, ResolveError, ResolvedAlbum, ResolvedTrack};
