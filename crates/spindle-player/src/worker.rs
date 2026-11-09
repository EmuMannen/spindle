// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvError, TryRecvError};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::decode::TrackDecoder;
use crate::output::{AlsaOutput, OutputFormat, WriteOutcome};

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
        /// Echoed back on every `WorkerEvent` this job produces — see
        /// `WorkerEventMsg`.
        generation: u64,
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

/// A `WorkerEvent` tagged with the generation of the job (`PlayFrom`)
/// that produced it. The actor tracks which generation it currently
/// considers "live" and ignores any event tagged with an older one —
/// see `PlayerActor::handle_worker_event` — so a message already
/// in flight when a Stop/Reject/new Play supersedes the job it came
/// from can't be misapplied to whatever's current now.
pub struct WorkerEventMsg {
    pub generation: u64,
    pub event: WorkerEvent,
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
    events: UnboundedSender<WorkerEventMsg>,
) {
    loop {
        match commands.recv() {
            Ok(WorkerCommand::PlayFrom {
                tracks,
                start_index,
                gain_multiplier,
                generation,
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
                    play_tracks(&device, &tracks, start_index, gain_multiplier, generation, &commands, &events);
                }));
                if let Err(panic) = result {
                    let message = panic_message(&panic);
                    tracing::error!(%message, "playback worker panicked; recovered, ready for next command");
                    let _ = events.send(WorkerEventMsg {
                        generation,
                        event: WorkerEvent::Error(format!("internal playback error: {message}")),
                    });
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
    generation: u64,
    commands: &Receiver<WorkerCommand>,
    events: &UnboundedSender<WorkerEventMsg>,
) {
    let mut output: Option<AlsaOutput> = None;
    let mut index = start_index;

    while index < tracks.len() {
        let _ = events.send(WorkerEventMsg {
            generation,
            event: WorkerEvent::TrackStarted { index },
        });

        let mut decoder = match TrackDecoder::open(&tracks[index].path) {
            Ok(d) => d,
            Err(e) => {
                let _ = events.send(WorkerEventMsg {
                    generation,
                    event: WorkerEvent::Error(e.to_string()),
                });
                index += 1;
                continue;
            }
        };
        let format = OutputFormat {
            sample_rate: decoder.sample_rate,
            channels: decoder.channels,
            bits_per_sample: tracks[index].bits_per_sample,
        };

        // Compare sample_rate/channels plus the ALSA format actually
        // negotiated with the device, not bits_per_sample itself: two
        // tracks with different bits_per_sample (e.g. 24 vs 20) can
        // still map to the same ALSA sample format (`alsa_format()`
        // collapses anything over 16 bits to S32LE), and reopening the
        // device for a difference that doesn't actually change what's
        // sent to hardware breaks gapless playback for no reason.
        let needs_reopen = output.as_ref().is_none_or(|out| {
            let current = out.format();
            current.sample_rate != format.sample_rate
                || current.channels != format.channels
                || current.alsa_format() != format.alsa_format()
        });
        if needs_reopen {
            if let Some(out) = output.take() {
                let _ = out.drain();
            }
            match AlsaOutput::open(device, format) {
                Ok(out) => output = Some(out),
                Err(e) => {
                    let _ = events.send(WorkerEventMsg {
                        generation,
                        event: WorkerEvent::Error(e.to_string()),
                    });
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
            generation,
            commands,
            events,
        ) {
            LoopExit::TrackFinished => index += 1,
            LoopExit::JumpTo(next) => index = next,
            LoopExit::Stopped => {
                let _ = out.drain();
                let _ = events.send(WorkerEventMsg {
                    generation,
                    event: WorkerEvent::Stopped,
                });
                return;
            }
            LoopExit::Resumed => unreachable!("write_track never returns Resumed"),
        }
    }

    if let Some(out) = output {
        let _ = out.drain();
    }
    let _ = events.send(WorkerEventMsg {
        generation,
        event: WorkerEvent::AlbumFinished,
    });
}

/// Non-blocking check for a pending command, applying the ones that
/// don't need to unwind the write loop (`SetGain` in place, `Pause` by
/// blocking in `wait_while_paused` until it resolves) and reporting only
/// the ones that do (`Stop`, `SkipTo`, a disconnected channel, or a
/// `Pause` that resolved to one of those) as a `LoopExit` the caller
/// must act on.
///
/// Shared between `write_track`'s normal per-chunk poll and the
/// `should_abort` closure handed to `AlsaOutput::write` (see below) —
/// both need identical command handling, just at different points in
/// the write path, so a command observed while deep in an ALSA recovery
/// retry is handled exactly the same way it would be between chunks.
fn poll_commands(commands: &Receiver<WorkerCommand>, gain_multiplier: &mut f32) -> Option<LoopExit> {
    match commands.try_recv() {
        Ok(WorkerCommand::Stop) => Some(LoopExit::Stopped),
        Ok(WorkerCommand::SkipTo(next)) => Some(LoopExit::JumpTo(next)),
        Ok(WorkerCommand::SetGain(g)) => {
            *gain_multiplier = g;
            None
        }
        Ok(WorkerCommand::Pause) => match wait_while_paused(commands) {
            LoopExit::Resumed => None, // fall through and keep writing
            exit => Some(exit),
        },
        Ok(WorkerCommand::PlayFrom { .. } | WorkerCommand::Resume) => None,
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(LoopExit::Stopped),
    }
}

/// Decodes and writes one track, polling for control messages between
/// writes so Pause/Stop/Skip land within roughly one decoded chunk's
/// worth of latency instead of only at track boundaries — and, via the
/// `should_abort` closure handed to `out.write`, within a stuck ALSA
/// recovery retry too (see `output.rs`'s `MAX_CONSECUTIVE_RECOVERIES`):
/// without that, a device that's failing every write (e.g. an ALSA
/// Loopback whose reader just went away) would make the worker deaf to
/// Stop/SkipTo for as long as the retry loop keeps running.
fn write_track(
    out: &AlsaOutput,
    decoder: &mut TrackDecoder,
    format: OutputFormat,
    gain_multiplier: &mut f32,
    generation: u64,
    commands: &Receiver<WorkerCommand>,
    events: &UnboundedSender<WorkerEventMsg>,
) -> LoopExit {
    let mut frames_written: u64 = 0;
    let mut last_position_report = Instant::now();

    loop {
        if let Some(exit) = poll_commands(commands, gain_multiplier) {
            return exit;
        }

        match decoder.next_chunk() {
            Ok(Some(samples)) => {
                apply_gain(samples, *gain_multiplier);
                let mut abort_exit: Option<LoopExit> = None;
                let mut should_abort = || {
                    abort_exit = poll_commands(commands, gain_multiplier);
                    abort_exit.is_some()
                };
                match out.write(samples, &mut should_abort) {
                    Ok(WriteOutcome::Completed) => {}
                    Ok(WriteOutcome::Aborted) => {
                        return abort_exit.expect("Aborted is only returned when poll_commands found an exit");
                    }
                    Err(e) => {
                        let _ = events.send(WorkerEventMsg {
                            generation,
                            event: WorkerEvent::Error(e.to_string()),
                        });
                        return LoopExit::Stopped;
                    }
                }
                frames_written += (samples.len() / format.channels as usize) as u64;
                if last_position_report.elapsed() >= POSITION_REPORT_INTERVAL {
                    let ms = frames_written * 1000 / format.sample_rate as u64;
                    let _ = events.send(WorkerEventMsg {
                        generation,
                        event: WorkerEvent::Position { ms },
                    });
                    last_position_report = Instant::now();
                }
            }
            Ok(None) => return LoopExit::TrackFinished,
            Err(e) => {
                let _ = events.send(WorkerEventMsg {
                    generation,
                    event: WorkerEvent::Error(e.to_string()),
                });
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
