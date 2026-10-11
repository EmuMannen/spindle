// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Mutex;

use spindle_player::PlayerHandle;

/// `rusqlite::Connection` isn't `Sync` (see spindle-daemon's `DaemonLibrary`
/// for the same rationale), so reads from HTTP handlers go through a
/// mutex. Calls are short, local SQLite queries — not a bottleneck for
/// a single-listener home service.
pub struct AppState {
    pub library: Mutex<spindle_library::Library>,
    pub player: PlayerHandle,
}
