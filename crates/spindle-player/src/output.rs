// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use alsa::pcm::{Access, Format, HwParams, PCM, State};
use alsa::{Direction, ValueOr};

use crate::error::{Error, Result};

/// The PCM format a track is decoded to and that ALSA is configured
/// for. Two tracks with matching `OutputFormat`s can be played back to
/// back on the same open `PCM` handle without a stop/start — that's
/// what makes gapless playback within an album possible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputFormat {
    pub sample_rate: u32,
    pub channels: u16,
    /// Source bit depth, used only to pick the ALSA sample format:
    /// 16-bit sources go out as `S16_LE`, anything wider as `S32_LE`
    /// (samples widened to fill it). Not a promise of bit-perfect
    /// output when the gain stage is active — see `AlsaOutput::write`.
    pub bits_per_sample: u16,
}

impl OutputFormat {
    pub(crate) fn alsa_format(self) -> Format {
        if self.bits_per_sample <= 16 {
            Format::S16LE
        } else {
            Format::S32LE
        }
    }
}

/// A period of ~1024 frames at typical sample rates is a reasonable
/// low-latency default; a 4-period buffer gives headroom against
/// scheduling jitter before an underrun.
const PERIOD_SIZE_FRAMES: i64 = 1024;
const BUFFER_SIZE_FRAMES: i64 = PERIOD_SIZE_FRAMES * 4;

/// Caps how many consecutive underrun/suspend recoveries `write_frames`
/// will attempt for one write before giving up: without a cap, sustained
/// hardware trouble (a flaky/throttled USB DAC, a system under heavy
/// load) could spin `write_frames` forever, since `try_recover` keeps
/// "succeeding" (re-preparing the stream) even while `writei` keeps
/// failing right after. The caller's `should_abort` (see `write_frames`)
/// is checked on every failed attempt too, so a pending Stop/SkipTo
/// lands immediately rather than waiting for this cap — it exists for
/// when nothing external ever asks the retry to stop, e.g. a genuinely
/// wedged device during unattended playback.
const MAX_CONSECUTIVE_RECOVERIES: u32 = 50;

/// What `write`/`write_frames` actually did: wrote the whole buffer, or
/// gave up early because `should_abort` said to. `Aborted` isn't an
/// error — it means the caller already has its own reason (a pending
/// Stop/SkipTo) to stop, not that anything went wrong with the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Completed,
    Aborted,
}

pub struct AlsaOutput {
    pcm: PCM,
    format: OutputFormat,
    // Reused across `write` calls instead of allocating a fresh
    // conversion buffer per call — this runs many times per second on
    // the real-time playback path. `RefCell`, not `&mut self`, so
    // `write` can stay `&self` (its callers hold a shared reference).
    conv_i16: std::cell::RefCell<Vec<i16>>,
    conv_i32: std::cell::RefCell<Vec<i32>>,
}

impl AlsaOutput {
    pub fn open(device: &str, format: OutputFormat) -> Result<Self> {
        let pcm =
            PCM::new(device, Direction::Playback, false).map_err(|source| Error::DeviceOpen {
                device: device.to_string(),
                source,
            })?;
        {
            let hwp = HwParams::any(&pcm)?;
            hwp.set_channels(format.channels as u32)?;
            hwp.set_rate(format.sample_rate, ValueOr::Nearest)?;
            hwp.set_format(format.alsa_format())?;
            hwp.set_access(Access::RWInterleaved)?;
            hwp.set_period_size_near(PERIOD_SIZE_FRAMES, ValueOr::Nearest)?;
            hwp.set_buffer_size_near(BUFFER_SIZE_FRAMES)?;
            pcm.hw_params(&hwp)?;
        }
        pcm.prepare()?;
        Ok(Self {
            pcm,
            format,
            conv_i16: std::cell::RefCell::new(Vec::new()),
            conv_i32: std::cell::RefCell::new(Vec::new()),
        })
    }

    pub fn format(&self) -> OutputFormat {
        self.format
    }

    /// Writes interleaved samples already normalized to `[-1.0, 1.0]`.
    /// Converts to the negotiated integer format and retries on underrun
    /// (`recover` + resubmit) rather than propagating a transient
    /// `-EPIPE` as a hard playback failure.
    ///
    /// `should_abort` is polled on every failed write attempt (not the
    /// hot healthy-write path) — see `write_frames`. This is how a
    /// caller stuck behind a device that's failing every write (e.g. an
    /// ALSA Loopback whose reader just disappeared) can still be
    /// responsive to a user-initiated Stop/SkipTo instead of only
    /// finding out after `MAX_CONSECUTIVE_RECOVERIES` gives up.
    pub fn write(&self, samples: &[f32], should_abort: &mut dyn FnMut() -> bool) -> Result<WriteOutcome> {
        if self.format.bits_per_sample <= 16 {
            let mut buf = self.conv_i16.borrow_mut();
            buf.clear();
            buf.extend(samples.iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16));
            self.write_frames(&buf, should_abort)
        } else {
            let mut buf = self.conv_i32.borrow_mut();
            buf.clear();
            buf.extend(samples.iter().map(|s| (s.clamp(-1.0, 1.0) * i32::MAX as f32).round() as i32));
            self.write_frames(&buf, should_abort)
        }
    }

    fn write_frames<S: alsa::pcm::IoFormat + Copy>(
        &self,
        buf: &[S],
        should_abort: &mut dyn FnMut() -> bool,
    ) -> Result<WriteOutcome> {
        let channels = self.format.channels as usize;
        let total_frames = buf.len() / channels;
        let mut written_frames = 0usize;
        let mut consecutive_recoveries = 0u32;

        while written_frames < total_frames {
            let io = self.pcm.io_checked::<S>()?;
            let remaining = &buf[written_frames * channels..];
            match io.writei(remaining) {
                Ok(n) => {
                    written_frames += n;
                    consecutive_recoveries = 0;
                }
                Err(e) => {
                    consecutive_recoveries += 1;
                    if consecutive_recoveries > MAX_CONSECUTIVE_RECOVERIES {
                        return Err(Error::Alsa(e));
                    }
                    if should_abort() {
                        return Ok(WriteOutcome::Aborted);
                    }
                    // Underrun (-EPIPE) or suspend (-ESTRPIPE): recover
                    // and retry the same slice rather than dropping audio.
                    self.pcm.try_recover(e, true)?;
                }
            }
        }
        Ok(WriteOutcome::Completed)
    }

    /// Blocks until all buffered audio has actually been played out.
    /// Called once at the very end of an album (or before switching to
    /// a different `OutputFormat` mid-album), not between every track.
    pub fn drain(&self) -> Result<()> {
        if self.pcm.state() == State::Running || self.pcm.state() == State::Prepared {
            self.pcm.drain()?;
        }
        Ok(())
    }
}
