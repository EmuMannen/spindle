// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to read tags from {path}: {source}")]
    TagRead {
        path: PathBuf,
        #[source]
        source: lofty::error::FileParseError,
    },
}

pub type Result<T> = std::result::Result<T, Error>;
