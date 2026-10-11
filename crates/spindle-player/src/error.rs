// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to open audio device {device}: {source}")]
    DeviceOpen {
        device: String,
        #[source]
        source: alsa::Error,
    },

    #[error("ALSA error: {0}")]
    Alsa(#[from] alsa::Error),

    #[error("failed to decode {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: symphonia::core::errors::Error,
    },

    #[error("{path} has no supported audio track")]
    NoAudioTrack { path: PathBuf },
}

pub type Result<T> = std::result::Result<T, Error>;
