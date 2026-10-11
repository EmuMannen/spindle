// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvError, TryRecvError};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::decode::TrackDecoder;
use crate::output::{AlsaOutput, OutputFormat};

/// One track to play. `bits_per_sample` is the source file's own bit
/// depth (from the library), not something decoding tells us — it's
/// what picks the ALSA output format.
#[derive(Debug, Clone)]
pub struct TrackSource {
    pub path: PathBuf,
    pub bits_per_sample: u16,
}

/// Control messages sent from the Player actor to the playback worker
/// thread. Sent over a plain `std::sync::mpsc` channel (not tokio's) —
/// the worker thread is not async, and this direction only ever needs
/// a blocking or non-blocking `recv`, never an `.await`.
pub enum WorkerCommand {
    /// Start playing `tracks` from `start_index`, applying
    /// `gain_multiplier` to every sample. Interrupts whatever the
    /// worker was doing before (there is only ever one job at a time).
    PlayFrom {
        tracks: Vec<TrackSource>,
        start_index: usize,
        gain_multiplier: f32,
    },
    Pause,
    Resume,
    /// Abort the current job. The worker drains and closes the ALSA
    /// device, then goes idle waiting for the next `PlayFrom`.
    Stop,
    /// Jump to a different track within the *current* job's track list.
    SkipTo(usize),
    /// Live-update the gain multiplier (volume/normalization toggled
    /// mid-playback) without restarting decode.
    SetGain(f32),
}

/// Events reported back from the worker to the actor. Sent over a
/// tokio channel since the actor is async and awaits these.
pub enum WorkerEvent {
    TrackStarted {
        index: usize,
    },
    /// Throttled to roughly 2/s — see `POSITION_REPORT_INTERVAL` below.
    Position {
        ms: u64,
    },
    /// The track list ran out naturally (not via `Stop`/`SkipTo` past
    /// the end) — the actor's cue to auto-advance the queue.
    AlbumFinished,
    /// Acknowledges a `Stop`. The actor applies `Stop`'s state
    /// transition optimistically when it sends the command, so this is
    /// informational only.
    Stopped,
    Error(String),
}

const POSITION_REPORT_INTERVAL: Duration = Duration::from_millis(500);

/// Runs on a dedicated OS thread (not a tokio task): ALSA's blocking
/// write API and the need to react to Pause/Stop/Skip mid-write don't
/// fit an async task well, so this is a plain loop with a blocking
/// `recv` when idle and a non-blocking `try_recv` poll between writes
/// while playing.
pub fn run(
    device: String,
    commands: Receiver<WorkerCommand>,
    events: UnboundedSender<WorkerEvent>,
) {
    loop {
        match commands.recv() {
            Ok(WorkerCommand::PlayFrom {
                tracks,
                start_index,
                gain_multiplier,
            }) => {
                // `play_tracks` is the one piece of this daemon doing
                // real hardware/decode I/O (ALSA, symphonia), so it's
                // the most plausible panic site. Catching it here — not
                // wrapping the whole thread from outside — means the
                // `commands`/`events` channels survive the unwind
                // (they're owned by this stack frame, only borrowed
                // inside the closure), so the worker keeps running and
                // is ready for the next `PlayFrom` instead of silently
                // going deaf. This is DESIGN.md's "a panic ... is
                // contained and observable" goal, scoped to the actual
                // highest-risk component.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    play_tracks(&device, &tracks, start_index, gain_multiplier, &commands, &events);
                }));
                if let Err(panic) = result {
                    let message = panic_message(&panic);
                    tracing::error!(%message, "playback worker panicked; recovered, ready for next command");
                    let _ = events.send(WorkerEvent::Error(format!("internal playback error: {message}")));
                }
            }
            Err(RecvError) => return, // last handle dropped: shut down
            Ok(_) => {} // Pause/Resume/Stop/SkipTo/SetGain with nothing playing: ignore.
        }
    }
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

/// Reason the per-track write loop stopped, so `play_tracks` knows
/// whether to keep advancing through the album or to bail out.
enum LoopExit {
    TrackFinished,
    JumpTo(usize),
    Stopped,
    /// Only ever produced by [`wait_while_paused`]: playback should
    /// continue from where it left off.
    Resumed,
}

fn play_tracks(
    device: &str,
    tracks: &[TrackSource],
    start_index: usize,
    mut gain_multiplier: f32,
    commands: &Receiver<WorkerCommand>,
    events: &UnboundedSender<WorkerEvent>,
) {
    let mut output: Option<AlsaOutput> = None;
    let mut index = start_index;

    while index < tracks.len() {
        let _ = events.send(WorkerEvent::TrackStarted { index });

        let mut decoder = match TrackDecoder::open(&tracks[index].path) {
            Ok(d) => d,
            Err(e) => {
                let _ = events.send(WorkerEvent::Error(e.to_string()));
                index += 1;
                continue;
            }
        };
        let format = OutputFormat {
            sample_rate: decoder.sample_rate,
            channels: decoder.channels,
            bits_per_sample: tracks[index].bits_per_sample,
        };

        if output.as_ref().is_none_or(|out| out.format() != format) {
            if let Some(out) = output.take() {
                let _ = out.drain();
            }
            match AlsaOutput::open(device, format) {
                Ok(out) => output = Some(out),
                Err(e) => {
                    let _ = events.send(WorkerEvent::Error(e.to_string()));
                    return;
                }
            }
        }
        let out = output.as_ref().expect("just opened or already open");

        match write_track(
            out,
            &mut decoder,
            format,
            &mut gain_multiplier,
            commands,
            events,
        ) {
            LoopExit::TrackFinished => index += 1,
            LoopExit::JumpTo(next) => index = next,
            LoopExit::Stopped => {
                let _ = out.drain();
                let _ = events.send(WorkerEvent::Stopped);
                return;
            }
            LoopExit::Resumed => unreachable!("write_track never returns Resumed"),
        }
    }

    if let Some(out) = output {
        let _ = out.drain();
    }
    let _ = events.send(WorkerEvent::AlbumFinished);
}

/// Decodes and writes one track, polling for control messages between
/// writes so Pause/Stop/Skip land within roughly one decoded chunk's
/// worth of latency instead of only at track boundaries.
fn write_track(
    out: &AlsaOutput,
    decoder: &mut TrackDecoder,
    format: OutputFormat,
    gain_multiplier: &mut f32,
    commands: &Receiver<WorkerCommand>,
    events: &UnboundedSender<WorkerEvent>,
) -> LoopExit {
    let mut frames_written: u64 = 0;
    let mut last_position_report = Instant::now();

    loop {
        match commands.try_recv() {
            Ok(WorkerCommand::Stop) => return LoopExit::Stopped,
            Ok(WorkerCommand::SkipTo(next)) => return LoopExit::JumpTo(next),
            Ok(WorkerCommand::SetGain(g)) => *gain_multiplier = g,
            Ok(WorkerCommand::Pause) => match wait_while_paused(commands) {
                LoopExit::Resumed => {} // fall through and keep writing
                exit => return exit,
            },
            Ok(WorkerCommand::PlayFrom { .. } | WorkerCommand::Resume) => {}
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return LoopExit::Stopped,
        }

        match decoder.next_chunk() {
            Ok(Some(mut samples)) => {
                apply_gain(&mut samples, *gain_multiplier);
                if let Err(e) = out.write(&samples) {
                    let _ = events.send(WorkerEvent::Error(e.to_string()));
                    return LoopExit::Stopped;
                }
                frames_written += (samples.len() / format.channels as usize) as u64;
                if last_position_report.elapsed() >= POSITION_REPORT_INTERVAL {
                    let ms = frames_written * 1000 / format.sample_rate as u64;
                    let _ = events.send(WorkerEvent::Position { ms });
                    last_position_report = Instant::now();
                }
            }
            Ok(None) => return LoopExit::TrackFinished,
            Err(e) => {
                let _ = events.send(WorkerEvent::Error(e.to_string()));
                return LoopExit::TrackFinished;
            }
        }
    }
}

/// Blocks (no polling — there's nothing to poll for while paused: we've
/// stopped writing, so there's no per-chunk cadence to hang a check
/// off) until a command resolves the pause one way or another.
fn wait_while_paused(commands: &Receiver<WorkerCommand>) -> LoopExit {
    loop {
        match commands.recv() {
            Ok(WorkerCommand::Resume) => return LoopExit::Resumed,
            Ok(WorkerCommand::Stop) | Err(RecvError) => return LoopExit::Stopped,
            Ok(WorkerCommand::SkipTo(next)) => return LoopExit::JumpTo(next),
            Ok(
                WorkerCommand::Pause | WorkerCommand::PlayFrom { .. } | WorkerCommand::SetGain(_),
            ) => {}
        }
    }
}

fn apply_gain(samples: &mut [f32], multiplier: f32) {
    if (multiplier - 1.0).abs() > f32::EPSILON {
        for s in samples.iter_mut() {
            *s = (*s * multiplier).clamp(-1.0, 1.0);
        }
    }
}
