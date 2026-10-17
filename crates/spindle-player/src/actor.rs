// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;

use tokio::sync::{broadcast, mpsc, oneshot, watch};

use spindle_types::{AlbumId, Command, Event, PlaybackStatus, QueueEntry, TransportState};

use crate::gain::GainConfig;
use crate::resolver::{LibrarySource, ResolvedTrack};
use crate::worker::{self, TrackSource, WorkerCommand, WorkerEvent, WorkerEventMsg};

/// A CD player skips to the previous track if you're this far or less
/// into the current one; otherwise it restarts the current track. See
/// DESIGN.md's "Transport & queue state machine".
const SKIP_BACKWARD_RESTART_THRESHOLD_MS: u64 = 3_000;

#[derive(Debug, Clone)]
pub struct PlayerConfig {
    pub device: String,
    pub volume_enabled: bool,
    pub volume_percent: u8,
    pub normalization_enabled: bool,
    /// "Disc stacking" — see DESIGN.md's `Enqueue` rules. `false` by
    /// default: enqueuing an album already in the queue is rejected.
    pub allow_duplicate_albums: bool,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            device: "default".to_string(),
            volume_enabled: true,
            volume_percent: 50,
            normalization_enabled: true,
            allow_duplicate_albums: false,
        }
    }
}

/// A command paired with an optional reply channel. The reply is
/// separate from the `Event::Error` broadcast: `Event::Error` is for
/// every subscriber (e.g. WS clients watching the whole session),
/// while the reply is a direct, synchronous answer for whoever actually
/// issued this specific command (e.g. a REST handler deciding a status
/// code) — see `PlayerHandle::send` vs `send_await`.
struct CommandEnvelope {
    command: Command,
    reply: Option<oneshot::Sender<Result<(), String>>>,
}

/// A cheap-to-clone handle to a running Player actor. All state lives
/// in the actor task; this is just the three channels DESIGN.md's
/// architecture diagram describes (commands in, status + events out).
#[derive(Clone)]
pub struct PlayerHandle {
    commands: mpsc::UnboundedSender<CommandEnvelope>,
    status: watch::Receiver<PlaybackStatus>,
    events: broadcast::Sender<Event>,
}

impl PlayerHandle {
    /// Fire-and-forget: the actor applies the command and publishes the
    /// result on the status/event channels rather than acking the call
    /// directly. Prefer this when nothing is waiting on the outcome
    /// (e.g. driving playback from a script).
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(CommandEnvelope {
            command,
            reply: None,
        });
    }

    /// Applies `command` and waits for the actor's direct verdict —
    /// `Err` for things like "already queued" or "nothing to play" that
    /// a synchronous caller (typically a REST handler) needs to turn
    /// into a real status code, as opposed to discovering the failure
    /// later via `Event::Error`. Returns `Err` itself only if the actor
    /// task is gone.
    pub async fn send_await(&self, command: Command) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send(CommandEnvelope {
                command,
                reply: Some(tx),
            })
            .map_err(|_| "player actor is not running".to_string())?;
        rx.await
            .map_err(|_| "player actor dropped the reply".to_string())?
    }

    pub fn status(&self) -> PlaybackStatus {
        self.status.borrow().clone()
    }

    pub fn watch_status(&self) -> watch::Receiver<PlaybackStatus> {
        self.status.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }
}

/// Spawns the Player actor as a tokio task plus a dedicated playback
/// worker thread (see worker.rs for why that half isn't async), and
/// returns a handle to control it. Must be called from within a tokio
/// runtime.
pub fn spawn_player(resolver: Arc<dyn LibrarySource>, config: PlayerConfig) -> PlayerHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<CommandEnvelope>();
    let (worker_cmd_tx, worker_cmd_rx) = std::sync::mpsc::channel::<WorkerCommand>();
    let (worker_evt_tx, worker_evt_rx) = mpsc::unbounded_channel::<WorkerEventMsg>();
    let (events_tx, _) = broadcast::channel::<Event>(64);
    let (status_tx, status_rx) = watch::channel(PlaybackStatus {
        transport_state: TransportState::Stopped,
        current_album: None,
        current_track: None,
        disc_no: None,
        track_no: None,
        position_ms: None,
        duration_ms: None,
        volume_enabled: config.volume_enabled,
        volume_percent: config.volume_percent,
        normalization_enabled: config.normalization_enabled,
        queue: Vec::new(),
    });

    let device = config.device.clone();
    std::thread::spawn(move || worker::run(device, worker_cmd_rx, worker_evt_tx));

    let handle = PlayerHandle {
        commands: cmd_tx,
        status: status_rx,
        events: events_tx.clone(),
    };

    tokio::spawn(run_actor(
        PlayerActor {
            resolver,
            allow_duplicate_albums: config.allow_duplicate_albums,
            transport_state: TransportState::Stopped,
            current_album: None,
            current_tracks: Vec::new(),
            current_album_gain_db: None,
            current_track_index: 0,
            position_ms: 0,
            queue: Vec::new(),
            volume_enabled: config.volume_enabled,
            volume_percent: config.volume_percent,
            normalization_enabled: config.normalization_enabled,
            generation: 0,
            worker_cmd: worker_cmd_tx,
            status_tx,
            events_tx,
        },
        cmd_rx,
        worker_evt_rx,
    ));

    handle
}

async fn run_actor(
    mut actor: PlayerActor,
    mut commands: mpsc::UnboundedReceiver<CommandEnvelope>,
    mut worker_events: mpsc::UnboundedReceiver<WorkerEventMsg>,
) {
    loop {
        tokio::select! {
            envelope = commands.recv() => match envelope {
                Some(CommandEnvelope { command, reply }) => {
                    // Catching per-command rather than letting a panic
                    // take the whole select loop (and thus the actor
                    // task) down: the state machine logic here is pure
                    // and shouldn't panic, but if it ever does, dropping
                    // one bad command and staying alive beats losing the
                    // queue and every other in-flight PlayerHandle.
                    let outcome = guarded(|| actor.handle_command(command))
                        .unwrap_or_else(|| Err("player actor panicked handling this command (recovered)".to_string()));
                    actor.publish_status();
                    if let Some(reply) = reply {
                        let _ = reply.send(outcome);
                    }
                }
                None => return, // last handle dropped
            },
            evt = worker_events.recv() => match evt {
                Some(evt) => {
                    guarded(|| actor.handle_worker_event(evt));
                    actor.publish_status();
                }
                None => return, // worker thread gone
            },
        }
    }
}

/// Runs `f`, catching a panic and logging it instead of letting it
/// unwind out of the actor's task (which would silently kill playback
/// for the rest of the process — see DESIGN.md's "a panic ... is
/// contained and observable, not a silent data race").
fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".to_string());
            tracing::error!(%message, "player actor panicked; recovered");
            None
        }
    }
}

/// The transport + queue state machine. Owns all playback state; see
/// DESIGN.md's "Transport & queue state machine" section for the rules
/// implemented here. Not `pub` — only reachable through `spawn_player`
/// and `PlayerHandle`, so the state machine can't be driven from
/// anywhere but the command channel.
struct PlayerActor {
    resolver: Arc<dyn LibrarySource>,
    allow_duplicate_albums: bool,

    transport_state: TransportState,
    current_album: Option<AlbumId>,
    current_tracks: Vec<ResolvedTrack>,
    current_album_gain_db: Option<f32>,
    current_track_index: usize,
    position_ms: u64,
    queue: Vec<AlbumId>,

    volume_enabled: bool,
    volume_percent: u8,
    normalization_enabled: bool,

    /// Identifies the worker job the actor currently considers "live".
    /// Bumped whenever a `Stop` or a new `PlayFrom` is sent to the
    /// worker, so a `WorkerEventMsg` left over from a job that's since
    /// been superseded (still in flight when the switch happened) can
    /// be recognized as stale and ignored — see `handle_worker_event`.
    generation: u64,

    worker_cmd: StdSender<WorkerCommand>,
    status_tx: watch::Sender<PlaybackStatus>,
    events_tx: broadcast::Sender<Event>,
}

impl PlayerActor {
    /// `Err` here is specifically "this command, right now, could not be
    /// applied" (nothing to play, already queued, bad index, unresolvable
    /// album) — for a synchronous caller via `PlayerHandle::send_await`.
    /// It's independent of the `Event::Error` broadcast, which every
    /// subscriber (not just the caller who issued the command) sees.
    fn handle_command(&mut self, cmd: Command) -> Result<(), String> {
        match cmd {
            Command::Load { album_id } => self.cmd_load(album_id),
            Command::Play => self.cmd_play(),
            Command::Pause => {
                self.cmd_pause();
                Ok(())
            }
            Command::Stop => {
                self.cmd_stop();
                Ok(())
            }
            Command::Reject => {
                self.cmd_reject();
                Ok(())
            }
            Command::SkipForward => {
                self.cmd_skip_forward();
                Ok(())
            }
            Command::SkipBackward => {
                self.cmd_skip_backward();
                Ok(())
            }
            Command::Enqueue { album_id, position } => self.cmd_enqueue(album_id, position),
            Command::Dequeue { index } => self.cmd_dequeue(index),
            Command::ClearQueue => {
                self.cmd_clear_queue();
                Ok(())
            }
            Command::SetVolume { enabled, percent } => {
                self.cmd_set_volume(enabled, percent);
                Ok(())
            }
            Command::SetNormalization { enabled } => {
                self.cmd_set_normalization(enabled);
                Ok(())
            }
        }
    }

    fn handle_worker_event(&mut self, msg: WorkerEventMsg) {
        if msg.generation != self.generation {
            // Stale: this event was produced by a job that's since been
            // superseded by a Stop or a new PlayFrom. Applying it now
            // would corrupt state belonging to whatever's current.
            tracing::debug!(
                event_generation = msg.generation,
                current_generation = self.generation,
                "dropping stale worker event"
            );
            return;
        }
        match msg.event {
            WorkerEvent::TrackStarted { index } => {
                self.current_track_index = index;
                self.position_ms = 0;
                self.emit_track_changed(index);
            }
            WorkerEvent::Position { ms } => self.position_ms = ms,
            WorkerEvent::AlbumFinished => {
                self.clear_current();
                self.advance_queue_or_stop();
            }
            // Stop's transition is applied optimistically in cmd_stop;
            // this just confirms the worker caught up.
            WorkerEvent::Stopped => {}
            WorkerEvent::Error(message) => self.emit(Event::Error { message }),
        }
    }

    // -- Load / Play / Pause / Stop / Reject --------------------------

    fn cmd_load(&mut self, album_id: AlbumId) -> Result<(), String> {
        match self.transport_state {
            // Nothing spinning: swap the disc outright.
            TransportState::Stopped => self.set_current(album_id),
            // Can't swap a disc that's playing or paused mid-play —
            // queue it instead, same end state for the caller.
            TransportState::Playing | TransportState::Paused => self.cmd_enqueue(album_id, None),
        }
    }

    fn cmd_play(&mut self) -> Result<(), String> {
        match self.transport_state {
            TransportState::Playing => {}
            TransportState::Paused => {
                self.transport_state = TransportState::Playing;
                let _ = self.worker_cmd.send(WorkerCommand::Resume);
                self.emit(Event::TransportStateChanged {
                    state: TransportState::Playing,
                });
            }
            TransportState::Stopped => {
                if self.current_album.is_none() {
                    if self.queue.is_empty() {
                        let message =
                            "nothing to play: no current album and an empty queue".to_string();
                        self.emit(Event::Error {
                            message: message.clone(),
                        });
                        return Err(message);
                    }
                    if !self.pop_next_playable() {
                        let message =
                            "nothing to play: no queued album could be resolved".to_string();
                        self.emit(Event::Error {
                            message: message.clone(),
                        });
                        return Err(message);
                    }
                }
                self.start_playback_from(self.current_track_index);
            }
        }
        Ok(())
    }

    fn cmd_pause(&mut self) {
        if self.transport_state == TransportState::Playing {
            self.transport_state = TransportState::Paused;
            let _ = self.worker_cmd.send(WorkerCommand::Pause);
            self.emit(Event::TransportStateChanged {
                state: TransportState::Paused,
            });
        }
    }

    fn cmd_stop(&mut self) {
        if matches!(
            self.transport_state,
            TransportState::Playing | TransportState::Paused
        ) {
            self.next_generation();
            let _ = self.worker_cmd.send(WorkerCommand::Stop);
            self.transport_state = TransportState::Stopped;
            self.current_track_index = 0;
            self.position_ms = 0;
            self.emit(Event::TransportStateChanged {
                state: TransportState::Stopped,
            });
        }
    }

    fn cmd_reject(&mut self) {
        if matches!(
            self.transport_state,
            TransportState::Playing | TransportState::Paused
        ) {
            self.next_generation();
            let _ = self.worker_cmd.send(WorkerCommand::Stop);
        }
        self.clear_current();
        self.advance_queue_or_stop();
    }

    /// Shared by `Reject` and the worker's natural end-of-album signal:
    /// pull the next *playable* queued album and play it, or settle on
    /// `Stopped` once the queue has nothing left that resolves. Neither
    /// caller has a synchronous reply to give (`Reject` always succeeds
    /// as far as its own caller is concerned — ejecting isn't
    /// conditional; the worker-event path has no caller at all) so a
    /// resolve failure here is only ever reported via `Event::Error`
    /// (already emitted inside `set_current`), not returned.
    fn advance_queue_or_stop(&mut self) {
        if self.pop_next_playable() {
            self.start_playback_from(0);
        } else {
            self.transport_state = TransportState::Stopped;
            self.emit(Event::TransportStateChanged {
                state: TransportState::Stopped,
            });
        }
    }

    /// Pops albums off the front of the queue until one resolves
    /// successfully (becoming `current`) or the queue runs out —
    /// instead of giving up after the first pop that fails to resolve
    /// (e.g. a transient DB error) and leaving later, perfectly playable
    /// entries stuck behind it. Returns whether an album became current.
    fn pop_next_playable(&mut self) -> bool {
        while !self.queue.is_empty() {
            let next = self.queue.remove(0);
            self.emit(Event::QueueChanged);
            if self.set_current(next).is_ok() {
                return true;
            }
        }
        false
    }

    // -- Skip -----------------------------------------------------------

    fn cmd_skip_forward(&mut self) {
        if self.current_album.is_none() {
            return;
        }
        let next = self.current_track_index + 1;
        if next < self.current_tracks.len() {
            self.skip_to(next);
        }
    }

    fn cmd_skip_backward(&mut self) {
        if self.current_album.is_none() {
            return;
        }
        let target = if self.current_track_index == 0
            || self.position_ms > SKIP_BACKWARD_RESTART_THRESHOLD_MS
        {
            self.current_track_index
        } else {
            self.current_track_index - 1
        };
        self.skip_to(target);
    }

    /// Skipping while playing redirects the worker in place. Skipping
    /// while paused stops playback instead of staying paused: the
    /// worker's paused position and the actor's new cue point would
    /// otherwise disagree about which track "paused" refers to. Press
    /// Play again to resume from the newly cued track.
    fn skip_to(&mut self, index: usize) {
        self.current_track_index = index;
        self.position_ms = 0;
        match self.transport_state {
            // The worker will emit `TrackStarted` for `index` once it
            // processes the skip, which drives `TrackChanged` from
            // `handle_worker_event` — emitting it here too would double up.
            TransportState::Playing => {
                let _ = self.worker_cmd.send(WorkerCommand::SkipTo(index));
            }
            TransportState::Paused => {
                self.next_generation();
                let _ = self.worker_cmd.send(WorkerCommand::Stop);
                self.transport_state = TransportState::Stopped;
                self.emit(Event::TransportStateChanged {
                    state: TransportState::Stopped,
                });
                self.emit_track_changed(index);
            }
            TransportState::Stopped => self.emit_track_changed(index),
        }
    }

    // -- Queue ------------------------------------------------------------

    fn cmd_enqueue(&mut self, album_id: AlbumId, position: Option<usize>) -> Result<(), String> {
        if !self.allow_duplicate_albums && self.queue.contains(&album_id) {
            let message = format!("album {} is already queued", album_id.0);
            self.emit(Event::Error {
                message: message.clone(),
            });
            return Err(message);
        }
        let index = position.unwrap_or(self.queue.len()).min(self.queue.len());
        self.queue.insert(index, album_id);
        self.emit(Event::QueueChanged);
        Ok(())
    }

    fn cmd_dequeue(&mut self, index: usize) -> Result<(), String> {
        if index < self.queue.len() {
            self.queue.remove(index);
            self.emit(Event::QueueChanged);
            Ok(())
        } else {
            let message = format!("no queued album at index {index}");
            self.emit(Event::Error {
                message: message.clone(),
            });
            Err(message)
        }
    }

    fn cmd_clear_queue(&mut self) {
        if !self.queue.is_empty() {
            self.queue.clear();
            self.emit(Event::QueueChanged);
        }
    }

    // -- Volume / normalization ------------------------------------------

    fn cmd_set_volume(&mut self, enabled: Option<bool>, percent: Option<u8>) {
        if let Some(enabled) = enabled {
            self.volume_enabled = enabled;
        }
        if let Some(percent) = percent {
            self.volume_percent = percent.min(100);
        }
        self.emit(Event::VolumeChanged {
            enabled: self.volume_enabled,
            percent: self.volume_percent,
        });
        self.push_live_gain();
    }

    fn cmd_set_normalization(&mut self, enabled: bool) {
        self.normalization_enabled = enabled;
        self.emit(Event::NormalizationChanged { enabled });
        self.push_live_gain();
    }

    /// Re-sends the combined gain multiplier to the worker without
    /// restarting decode, so toggling volume/normalization takes effect
    /// immediately instead of at the next track boundary.
    fn push_live_gain(&self) {
        if matches!(
            self.transport_state,
            TransportState::Playing | TransportState::Paused
        ) {
            let _ = self
                .worker_cmd
                .send(WorkerCommand::SetGain(self.gain_multiplier()));
        }
    }

    // -- Shared helpers ---------------------------------------------------

    /// Starts a new "live" generation and returns it — call this
    /// whenever sending `WorkerCommand::Stop` or a new `PlayFrom`, so
    /// any event already in flight from the job being superseded is
    /// recognized as stale by `handle_worker_event`.
    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    fn gain_multiplier(&self) -> f32 {
        GainConfig {
            normalization_enabled: self.normalization_enabled,
            volume_enabled: self.volume_enabled,
            volume_percent: self.volume_percent,
        }
        .multiplier(self.current_album_gain_db)
    }

    /// Resolves `album_id` and makes it `current`, cued at track 1.
    /// Does not change transport state or touch the worker — callers
    /// decide separately whether to actually start playback.
    fn set_current(&mut self, album_id: AlbumId) -> Result<(), String> {
        // `resolve_album` is synchronous, blocking SQLite I/O (see
        // spindle-daemon's `DaemonLibrary`), and this runs on a tokio
        // task shared with other async work (the API server, the WS
        // push loop) — `block_in_place` hands this task's worker thread
        // off to the blocking pool for the call's duration instead of
        // stalling whatever else that thread would otherwise run.
        match tokio::task::block_in_place(|| self.resolver.resolve_album(album_id)) {
            Ok(resolved) => {
                self.current_album = Some(album_id);
                self.current_tracks = resolved.tracks;
                self.current_album_gain_db = resolved.album_gain_db;
                self.current_track_index = 0;
                self.position_ms = 0;
                self.emit(Event::AlbumChanged {
                    album_id: Some(album_id),
                });
                Ok(())
            }
            Err(source) => {
                let message = format!("failed to load album {}: {source}", album_id.0);
                self.emit(Event::Error {
                    message: message.clone(),
                });
                Err(message)
            }
        }
    }

    fn clear_current(&mut self) {
        self.current_album = None;
        self.current_tracks.clear();
        self.current_album_gain_db = None;
        self.current_track_index = 0;
        self.position_ms = 0;
        self.emit(Event::AlbumChanged { album_id: None });
    }

    fn start_playback_from(&mut self, index: usize) {
        self.current_track_index = index;
        self.position_ms = 0;
        let tracks: Vec<TrackSource> = self
            .current_tracks
            .iter()
            .map(|t| TrackSource {
                path: t.path.clone(),
                bits_per_sample: t.bits_per_sample,
            })
            .collect();
        let generation = self.next_generation();
        let _ = self.worker_cmd.send(WorkerCommand::PlayFrom {
            tracks,
            start_index: index,
            gain_multiplier: self.gain_multiplier(),
            generation,
        });
        self.transport_state = TransportState::Playing;
        self.emit(Event::TransportStateChanged {
            state: TransportState::Playing,
        });
        // Not emit_track_changed(index) here: the worker's TrackStarted
        // for start_index arrives right away and drives TrackChanged via
        // handle_worker_event — emitting it here too would double up.
    }

    fn emit_track_changed(&self, index: usize) {
        if let (Some(album_id), Some(track)) = (self.current_album, self.current_tracks.get(index))
        {
            self.emit(Event::TrackChanged {
                album_id,
                track_id: track.track_id,
                disc_no: track.disc_no,
                track_no: track.track_no,
            });
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events_tx.send(event);
    }

    fn publish_status(&self) {
        let current = self.current_tracks.get(self.current_track_index);
        let status = PlaybackStatus {
            transport_state: self.transport_state,
            current_album: self.current_album,
            current_track: current.map(|t| t.track_id),
            disc_no: current.map(|t| t.disc_no),
            track_no: current.map(|t| t.track_no),
            position_ms: self.current_album.map(|_| self.position_ms),
            duration_ms: current.map(|t| t.duration_ms),
            volume_enabled: self.volume_enabled,
            volume_percent: self.volume_percent,
            normalization_enabled: self.normalization_enabled,
            queue: self
                .queue
                .iter()
                .enumerate()
                .map(|(position, &album_id)| QueueEntry { position, album_id })
                .collect(),
        };
        let _ = self.status_tx.send(status);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::mpsc::TryRecvError;

    use spindle_types::TrackId;

    use super::*;
    use crate::resolver::ResolvedAlbum;

    struct FakeLibrary(HashMap<i64, ResolvedAlbum>);

    impl LibrarySource for FakeLibrary {
        fn resolve_album(
            &self,
            album_id: AlbumId,
        ) -> Result<ResolvedAlbum, crate::resolver::ResolveError> {
            self.0
                .get(&album_id.0)
                .cloned()
                .ok_or_else(|| "no such album".into())
        }
    }

    fn fake_album(track_count: u32) -> ResolvedAlbum {
        ResolvedAlbum {
            album_gain_db: Some(-6.0),
            tracks: (1..=track_count)
                .map(|n| ResolvedTrack {
                    track_id: TrackId(n as i64),
                    path: PathBuf::from(format!("/fake/track{n}.flac")),
                    bits_per_sample: 16,
                    duration_ms: 200_000,
                    disc_no: 1,
                    track_no: n,
                })
                .collect(),
        }
    }

    /// A `PlayerActor` wired to channels the test can inspect directly,
    /// with no real worker thread or ALSA device behind it — commands
    /// sent to `worker_cmd` just sit in the channel for assertions.
    struct Harness {
        actor: PlayerActor,
        worker_cmd: std::sync::mpsc::Receiver<WorkerCommand>,
        events: broadcast::Receiver<Event>,
    }

    impl Harness {
        fn new(albums: &[(i64, u32)]) -> Self {
            Self::with_config(albums, PlayerConfig::default())
        }

        fn with_config(albums: &[(i64, u32)], config: PlayerConfig) -> Self {
            let library = FakeLibrary(albums.iter().map(|&(id, n)| (id, fake_album(n))).collect());
            let (worker_cmd_tx, worker_cmd_rx) = std::sync::mpsc::channel();
            let (events_tx, events_rx) = broadcast::channel(64);
            let (status_tx, _status_rx) = watch::channel(PlaybackStatus {
                transport_state: TransportState::Stopped,
                current_album: None,
                current_track: None,
                disc_no: None,
                track_no: None,
                position_ms: None,
                duration_ms: None,
                volume_enabled: config.volume_enabled,
                volume_percent: config.volume_percent,
                normalization_enabled: config.normalization_enabled,
                queue: Vec::new(),
            });
            let actor = PlayerActor {
                resolver: Arc::new(library),
                allow_duplicate_albums: config.allow_duplicate_albums,
                transport_state: TransportState::Stopped,
                current_album: None,
                current_tracks: Vec::new(),
                current_album_gain_db: None,
                current_track_index: 0,
                position_ms: 0,
                queue: Vec::new(),
                volume_enabled: config.volume_enabled,
                volume_percent: config.volume_percent,
                normalization_enabled: config.normalization_enabled,
                generation: 0,
                worker_cmd: worker_cmd_tx,
                status_tx,
                events_tx,
            };
            Harness {
                actor,
                worker_cmd: worker_cmd_rx,
                events: events_rx,
            }
        }

        fn cmd(&mut self, command: Command) {
            let _ = self.actor.handle_command(command);
        }

        fn drain_worker_cmds(&self) -> Vec<&'static str> {
            let mut out = Vec::new();
            loop {
                match self.worker_cmd.try_recv() {
                    Ok(WorkerCommand::PlayFrom { .. }) => out.push("PlayFrom"),
                    Ok(WorkerCommand::Pause) => out.push("Pause"),
                    Ok(WorkerCommand::Resume) => out.push("Resume"),
                    Ok(WorkerCommand::Stop) => out.push("Stop"),
                    Ok(WorkerCommand::SkipTo(_)) => out.push("SkipTo"),
                    Ok(WorkerCommand::SetGain(_)) => out.push("SetGain"),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            out
        }

        fn drain_events(&mut self) -> Vec<Event> {
            let mut out = Vec::new();
            while let Ok(e) = self.events.try_recv() {
                out.push(e);
            }
            out
        }
    }

    #[test]
    fn enqueue_then_play_pops_queue_and_starts_playing() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Enqueue {
            album_id: AlbumId(1),
            position: None,
        });
        h.cmd(Command::Play);

        assert_eq!(h.actor.transport_state, TransportState::Playing);
        assert_eq!(h.actor.current_album, Some(AlbumId(1)));
        assert!(h.actor.queue.is_empty());
        assert_eq!(h.drain_worker_cmds(), vec!["PlayFrom"]);
    }

    #[test]
    fn enqueue_duplicate_rejected_by_default() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Enqueue {
            album_id: AlbumId(1),
            position: None,
        });
        h.cmd(Command::Enqueue {
            album_id: AlbumId(1),
            position: None,
        });

        assert_eq!(h.actor.queue, vec![AlbumId(1)]);
        assert!(matches!(
            h.drain_events().as_slice(),
            [Event::QueueChanged, Event::Error { .. }]
        ));
    }

    #[test]
    fn enqueue_duplicate_allowed_when_disc_stacking_enabled() {
        let config = PlayerConfig {
            allow_duplicate_albums: true,
            ..Default::default()
        };
        let mut h = Harness::with_config(&[(1, 3)], config);
        h.cmd(Command::Enqueue {
            album_id: AlbumId(1),
            position: None,
        });
        h.cmd(Command::Enqueue {
            album_id: AlbumId(1),
            position: None,
        });

        assert_eq!(h.actor.queue, vec![AlbumId(1), AlbumId(1)]);
    }

    #[test]
    fn reject_while_playing_advances_to_next_queued_album() {
        let mut h = Harness::new(&[(1, 3), (2, 2)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::Enqueue {
            album_id: AlbumId(2),
            position: None,
        });
        h.drain_worker_cmds();

        h.cmd(Command::Reject);

        assert_eq!(h.actor.transport_state, TransportState::Playing);
        assert_eq!(h.actor.current_album, Some(AlbumId(2)));
        assert!(h.actor.queue.is_empty());
        assert_eq!(h.drain_worker_cmds(), vec!["Stop", "PlayFrom"]);
    }

    #[test]
    fn reject_with_empty_queue_stops() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);

        h.cmd(Command::Reject);

        assert_eq!(h.actor.transport_state, TransportState::Stopped);
        assert_eq!(h.actor.current_album, None);
    }

    #[test]
    fn stop_rewinds_without_ejecting() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::SkipForward);
        assert_eq!(h.actor.current_track_index, 1);

        h.cmd(Command::Stop);

        assert_eq!(h.actor.transport_state, TransportState::Stopped);
        assert_eq!(
            h.actor.current_album,
            Some(AlbumId(1)),
            "Stop must not eject, unlike Reject"
        );
        assert_eq!(h.actor.current_track_index, 0);
    }

    #[test]
    fn load_while_playing_enqueues_instead_of_swapping() {
        let mut h = Harness::new(&[(1, 3), (2, 2)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);

        h.cmd(Command::Load {
            album_id: AlbumId(2),
        });

        assert_eq!(
            h.actor.current_album,
            Some(AlbumId(1)),
            "can't swap a disc that's spinning"
        );
        assert_eq!(h.actor.queue, vec![AlbumId(2)]);
    }

    #[test]
    fn skip_forward_is_noop_past_last_track() {
        let mut h = Harness::new(&[(1, 2)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::SkipForward); // -> index 1 (last)
        h.drain_worker_cmds();

        h.cmd(Command::SkipForward); // no-op: already last

        assert_eq!(h.actor.current_track_index, 1);
        assert!(h.drain_worker_cmds().is_empty());
    }

    #[test]
    fn skip_backward_restarts_track_when_past_threshold() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::SkipForward); // index 1
        h.actor.position_ms = SKIP_BACKWARD_RESTART_THRESHOLD_MS + 1;

        h.cmd(Command::SkipBackward);

        assert_eq!(
            h.actor.current_track_index, 1,
            "restarts current track, doesn't go back"
        );
    }

    #[test]
    fn skip_backward_goes_to_previous_track_within_threshold() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::SkipForward); // index 1
        h.actor.position_ms = SKIP_BACKWARD_RESTART_THRESHOLD_MS - 1;

        h.cmd(Command::SkipBackward);

        assert_eq!(h.actor.current_track_index, 0);
    }

    #[test]
    fn skip_while_paused_stops_instead_of_staying_paused() {
        let mut h = Harness::new(&[(1, 3)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::Pause);
        h.drain_worker_cmds();

        h.cmd(Command::SkipForward);

        assert_eq!(h.actor.transport_state, TransportState::Stopped);
        assert_eq!(h.actor.current_track_index, 1);
    }

    #[test]
    fn album_finished_event_advances_queue() {
        let mut h = Harness::new(&[(1, 1), (2, 2)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.cmd(Command::Enqueue {
            album_id: AlbumId(2),
            position: None,
        });
        h.drain_worker_cmds();

        h.actor.handle_worker_event(WorkerEventMsg {
            generation: h.actor.generation,
            event: WorkerEvent::AlbumFinished,
        });

        assert_eq!(h.actor.current_album, Some(AlbumId(2)));
        assert_eq!(h.actor.transport_state, TransportState::Playing);
        assert_eq!(h.drain_worker_cmds(), vec!["PlayFrom"]);
    }

    #[test]
    fn album_finished_with_empty_queue_stops() {
        let mut h = Harness::new(&[(1, 1)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);

        h.actor.handle_worker_event(WorkerEventMsg {
            generation: h.actor.generation,
            event: WorkerEvent::AlbumFinished,
        });

        assert_eq!(h.actor.current_album, None);
        assert_eq!(h.actor.transport_state, TransportState::Stopped);
    }

    #[test]
    fn play_with_nothing_loaded_and_empty_queue_errors() {
        let mut h = Harness::new(&[(1, 1)]);

        h.cmd(Command::Play);

        assert_eq!(h.actor.transport_state, TransportState::Stopped);
        assert!(matches!(h.drain_events().as_slice(), [Event::Error { .. }]));
    }

    #[test]
    fn set_volume_while_playing_pushes_live_gain_to_worker() {
        let mut h = Harness::new(&[(1, 1)]);
        h.cmd(Command::Load {
            album_id: AlbumId(1),
        });
        h.cmd(Command::Play);
        h.drain_worker_cmds();

        h.cmd(Command::SetVolume {
            enabled: Some(true),
            percent: Some(20),
        });

        assert_eq!(h.drain_worker_cmds(), vec!["SetGain"]);
        assert_eq!(h.actor.volume_percent, 20);
    }

    // These print a panic backtrace to stderr — that's the default
    // panic hook running before `catch_unwind` gets the payload, not a
    // test failure.
    #[test]
    fn guarded_catches_panics() {
        let result = guarded(|| -> i32 { panic!("boom") });
        assert_eq!(result, None);
    }

    #[test]
    fn guarded_passes_through_normal_results() {
        assert_eq!(guarded(|| 42), Some(42));
    }
}
