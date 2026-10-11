// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

/// Resolves the ReplayGain + volume config for one album into a single
/// linear multiplier applied to every decoded sample. Combining these
/// into one number (rather than two separate stages) means silent
/// playback (`volume_enabled = false` *and* `normalization_enabled =
/// false`) costs nothing — the multiplier is exactly `1.0` and the
/// per-sample multiply can be skipped entirely for bit-perfect output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainConfig {
    pub normalization_enabled: bool,
    pub volume_enabled: bool,
    /// 0-100.
    pub volume_percent: u8,
}

impl GainConfig {
    /// `album_gain_db` is the album's ReplayGain album gain, if the
    /// library has one — per DESIGN.md, album gain (not track gain) is
    /// applied uniformly across an album's tracks so there's no audible
    /// jump between tracks. Missing tags fall back to unity gain.
    pub fn multiplier(&self, album_gain_db: Option<f32>) -> f32 {
        let replaygain = if self.normalization_enabled {
            album_gain_db.map(db_to_linear).unwrap_or(1.0)
        } else {
            1.0
        };
        let volume = if self.volume_enabled {
            self.volume_percent as f32 / 100.0
        } else {
            1.0
        };
        replaygain * volume
    }

    /// `true` when this config can never change a sample value, so the
    /// caller can skip the gain stage and copy PCM through untouched.
    pub fn is_passthrough(&self, album_gain_db: Option<f32>) -> bool {
        (self.multiplier(album_gain_db) - 1.0).abs() < f32::EPSILON
    }
}

fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_when_both_stages_disabled() {
        let cfg = GainConfig {
            normalization_enabled: false,
            volume_enabled: false,
            volume_percent: 50,
        };
        assert_eq!(cfg.multiplier(Some(-6.0)), 1.0);
        assert!(cfg.is_passthrough(Some(-6.0)));
    }

    #[test]
    fn missing_gain_tag_falls_back_to_unity() {
        let cfg = GainConfig {
            normalization_enabled: true,
            volume_enabled: false,
            volume_percent: 100,
        };
        assert_eq!(cfg.multiplier(None), 1.0);
    }

    #[test]
    fn volume_and_normalization_combine() {
        let cfg = GainConfig {
            normalization_enabled: true,
            volume_enabled: true,
            volume_percent: 50,
        };
        let m = cfg.multiplier(Some(-6.0));
        // -6dB ≈ 0.501, times 50% volume ≈ 0.251
        assert!((m - 0.2512).abs() < 0.001, "got {m}");
    }
}
