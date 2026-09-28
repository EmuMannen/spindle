# spindle — design sketch

A lean, modern, MPD-inspired music playback daemon for Linux, written in Rust.
CD-transport playback model (album-oriented, not playlist-oriented), ALSA
output, systemd service. Optimized for stability and playback quality over
breadth of features.

## Goals / non-goals

**In scope**
- Local FLAC library (Vorbis Comments primary; ID3 supported for MP3 as a
  secondary format), indexed into a local database by metadata tags.
- Embedded and folder-based album art.
- Album-oriented playback: load an album, play it front to back — like a CD
  transport, not a track playlist.
- Album queue ("CD changer"): queue albums, not tracks. Current album plays
  out (or is rejected) → next queued album loads and plays automatically.
  Queue empty → transport stops.
- Gapless playback within an album.
- Loudness normalization (ReplayGain / R128 tags) and volume control.
- ALSA output to hardware devices and loopback devices.
- Remote control/status via REST + WebSocket (status, transport control,
  queue control, album art retrieval).
- Deployed as a systemd service.

**Explicitly out of scope (v1)**
- Track-level playlists, saved playlists, dynamic/smart playlists.
- Favourites/ratings, play history, recommendations.
- Streaming platforms, internet radio.
- Broad codec/container support — FLAC first, everything else is a
  stretch goal, not a design constraint.

## High-level architecture

Actor-style design on top of `tokio`: a small number of long-lived tasks,
each owning its own state exclusively, talking over `mpsc`/`watch`/
`broadcast` channels. No shared mutable state behind mutexes across
subsystem boundaries — this is the main lever for the "stability" goal
(a panic or stall in one actor is contained and observable, not a silent
data race).

```
                       ┌─────────────────────┐
                       │   systemd / main     │
                       │ (wiring, config,     │
                       │  sd_notify, tracing) │
                       └──────────┬───────────┘
                                  │ spawns
          ┌───────────────┬──────┴───────┬────────────────┐
          ▼               ▼              ▼                ▼
   ┌─────────────┐ ┌─────────────┐ ┌───────────┐  ┌───────────────┐
   │   Library    │ │   Player     │ │  API      │  │  (fs watcher  │
   │   actor      │ │   actor      │ │  server   │  │   feeds into  │
   │ (scan, tags, │ │ (transport   │ │ (axum:    │  │   Library)    │
   │  DB, art)    │ │  state       │ │  REST +   │  │               │
   │              │ │  machine,    │ │  WS)      │  │               │
   │              │ │  queue,      │ │           │  │               │
   │              │ │  decode,     │ │           │  │               │
   │              │ │  ALSA out)   │ │           │  │               │
   └──────┬───────┘ └──────┬───────┘ └─────┬─────┘  └───────────────┘
          │  album/track queries  commands  │  commands
          │◀───────────────────────────────▶│
          │        events / status (watch + broadcast channel)
          └────────────────────────────────▶│
```

Command flow is unidirectional per hop: API → Player/Library via `mpsc`
command channel; state changes flow back out via a `tokio::sync::watch`
(latest transport status, for polling/REST) and a `broadcast` channel
(discrete events, for the WebSocket feed: track-changed, queue-changed,
error, etc).

## Proposed crate layout (Cargo workspace)

Split into crates from the start along the actor boundaries — it costs
little and keeps the "modular" goal honest (each piece is independently
testable and, later, replaceable — e.g. swapping ALSA for something else
touches only `spindle-player`).

```
spindle/
├── Cargo.toml                 # workspace
├── crates/
│   ├── spindle-types/               # shared DTOs: Album, Track, TransportState,
│   │                           # Command, Event — no logic, no deps on the rest
│   ├── spindle-library/              # tag scanning, DB schema/access, art extraction,
│   │                           # filesystem watch → incremental reindex
│   ├── spindle-player/               # decode pipeline, gapless buffering, ALSA
│   │                           # output, loudness/volume, transport + queue
│   │                           # state machine
│   ├── spindle-api/                  # axum REST + WebSocket server, maps
│   │                           # spindle-types <-> wire DTOs
│   └── spindle-daemon/ (bin)         # wiring, config loading, systemd
│                                 # (sd_notify, journald), main()
```

`spindle-types` is the only crate the others share, to keep compile graph and
mental model simple (no cyclic knowledge between library/player/api).

## Data model (SQLite, via `rusqlite`)

SQLite is the right call here: single-writer, embedded, zero ops, and the
library actor is the only writer (single-threaded access, so no need for
an async driver — plain `rusqlite` on the library actor's own thread is
simpler and more predictable than `sqlx`'s async SQLite pool).

```sql
albums (
  id, title, album_artist, genre, year,
  musicbrainz_album_id NULL,
  directory_path,                 -- source of truth for rescans
  art_source,                     -- 'embedded' | 'folder' | none
  art_mime, art_path,             -- extracted art cached on disk
  added_at, updated_at
)

tracks (
  id, album_id REFERENCES albums,
  disc_no, track_no, title, artist,
  duration_ms, file_path, file_mtime, file_size,
  codec, sample_rate, bits_per_sample, channels,
  replaygain_track_gain, replaygain_track_peak,
  replaygain_album_gain, replaygain_album_peak
)
```

Grouping key for "what is an album" = `(album_artist, album)` tag tuple
(falling back to directory grouping when tags are missing/inconsistent —
flag those albums rather than silently guessing). `file_mtime`/`file_size`
on tracks let a rescan do a cheap dirty check before re-parsing tags.

Album art: extract once at scan time (embedded picture block in FLAC, or
`cover.jpg`/`folder.jpg`/etc. beside the files), cache to a
content-addressed file under the app's data dir, and serve straight from
disk (`GET /albums/:id/art` = a file response, not a DB blob round-trip).

## Library scanning

- Full scan: walk configured library roots (`ignore` or `walkdir` crate,
  filtered to audio extensions), read tags with `lofty` (single crate,
  good coverage of both Vorbis Comments/FLAC and ID3/MP3, plus picture
  extraction — avoids hand-rolling two tag readers).
- Incremental: `notify` crate watches library roots; filesystem events
  are debounced and diffed against `file_mtime`/`file_size` to decide
  what actually needs re-tagging, rather than blind full rescans on every
  event storm (important since this runs as a long-lived service).
- Scanning happens entirely inside the Library actor; it never touches
  the Player actor directly — Player only ever resolves album/track IDs
  to file paths + gain tags via a request/response channel.

## Playback engine (`spindle-player`)

**Decode**: `symphonia` (pure Rust, no C deps beyond nothing) for FLAC
decode — matches the stability/Rust-native goal and gives sample-accurate
seeking, which gapless transitions depend on.

**Output**: `alsa` (direct bindings), not `cpal`. The requirement to target
named hardware devices and loopback devices explicitly, and to control
buffer/period sizing for gapless playback, needs ALSA's own device and
hw_params API — `cpal`'s cross-platform abstraction would hide exactly
the knobs this needs.

**Gapless playback**: a dedicated decode/output loop per "playback
session" that treats an album as one continuous PCM stream — it starts
decoding track N+1 before track N's last buffer is written, and hands
ALSA a continuous stream with no stop/start of the PCM device between
tracks of the same album. Format changes mid-album (rare, but FLAC allows
different sample rates per file) fall back to a clean re-open of the ALSA
device — gapless is a best-effort guarantee within a consistent format,
not an absolute one.

**Resampling**: only invoked when a track's native rate doesn't match
what the configured output device/path supports; use `rubato` and prefer
"pass native rate through, reconfigure ALSA per-album" over always
resampling to one fixed rate — resampling is a quality cost, avoid it
when not needed.

**Loudness normalization**: tag-based ReplayGain/R128 only for v1 (track
or album gain — for album-oriented playback, apply the *album* gain
uniformly across the album's tracks so there's no audible jump between
tracks), applied as a pre-output digital gain stage. Computing R128 for
files missing tags (via `ebur128`) is a reasonable later addition, not a
v1 blocker — albums with missing gain tags just play at unity gain,
logged so it's visible rather than silently wrong.

Governed by one on/off switch, not a set of modes to choose between:
`normalization.enabled` (bool, config default `true` — normalized
playback is the sane default; disabling it means literally no gain
adjustment from tags is applied, tracks play at their native level).

**Volume**: a separate software gain stage, applied *after*
normalization, with its own independent on/off switch:

- `volume.enabled` (bool, config default `true`).
- `volume.default_percent` — applied on startup; defaults to a
  conservative level (e.g. 50%), never 100%, so a service restart can
  never surprise-blast connected hardware at full level.
- When `volume.enabled = false`, the stage is bypassed entirely —
  decoded (and, if enabled, normalized) samples go to ALSA with no
  further gain applied, i.e. straight passthrough for setups where
  volume is handled downstream (external amp/DAC, ALSA hardware mixer,
  a loopback consumer) and the daemon shouldn't touch levels at all.

Both switches are exposed at runtime through the API (below), not just
config — callers can flip either without a restart. Runtime changes are
in-memory only and revert to the configured default on restart, so
service restarts stay predictable; say if you'd rather they persist.

## Transport & queue state machine (`spindle-player`)

Modeled directly on a CD changer: one "current" disc in the transport,
plus a magazine of queued discs — same mechanics, no fixed slot count.

```
TransportState = Stopped | Playing | Paused
State: current: Option<AlbumId>   -- what's in the transport (cued/playing/paused)
       queue:   Vec<AlbumId>      -- up next, never auto-promoted on its own
```

**Commands and rules**

- `Enqueue(album_id, pos?)` / `Dequeue(index)` / `ClearQueue` — touch
  *only* `queue`. Enqueuing to an empty queue never starts or loads
  anything. This is deliberate: the daemon is meant to be driven by other
  applications, and *they* decide when playback should actually start —
  the daemon never surprises them by auto-playing the moment something
  becomes queueable.

  Duplicate handling: if `album_id` is already present in `queue`,
  `Enqueue` returns an error (`409 album_already_queued`) by default —
  "disc stacking" is off by default, same as a real changer wouldn't
  let you load the same disc into two slots. A config flag,
  `queue.allow_duplicate_albums` (default `false`), permits it when set.
  This check is against `queue` only, not `current` — deliberately, so
  re-queuing the album that's currently playing (to repeat it once it
  finishes) is always allowed.

- `Load(album_id)`:
  - `Stopped` → replaces `current` outright (cued at track 1). Swapping
    the disc when the transport isn't spinning loses nothing.
  - `Playing` / `Paused` → **redirected to `Enqueue(album_id)`** instead
    of pre-empting `current`. You can't swap the disc that's spinning (or
    paused mid-play, since resuming it is still meaningful); the caller
    gets the same end state either way, just via the queue.

- `Play`:
  - `Paused` → resume in place.
  - `Stopped` with `current` set → start playing from track 1.
  - `Stopped` with `current` empty → pop the front of `queue` into
    `current` and start playing; no-op (or error) if `queue` is also
    empty. This is still an *explicit* caller action, so it doesn't
    conflict with "don't autostart on enqueue" above.

- `Pause` — valid only from `Playing`.

- `Stop` — valid from `Playing`/`Paused`: rewinds `current` to track 1
  and returns to `Stopped`. `current` stays loaded — this is "stop the
  disc spinning," not "eject it." No-op if already `Stopped`.

- `Reject` — the eject button: clears `current`; if `queue` is
  non-empty, pops the front album into `current` and starts it playing
  (mirrors a real changer advancing to the next disc); if `queue` is
  empty, transport goes to `Stopped` with nothing loaded. Because this is
  always an explicit caller-issued command (never a side effect of
  something else), auto-playing the next disc here doesn't conflict with
  the "let the caller decide when to start" rule either.

- `SkipForward` / `SkipBackward` — move the track pointer within
  `current` only; no interaction with `queue`. `SkipBackward` restarts
  the current track if more than a few seconds in, else goes to the
  previous track (standard CD-player behavior).

- End-of-album (last track of `current` finishes naturally) behaves
  exactly like `Reject`: advance to the next queued album and keep
  playing, or stop if the queue is empty.

Queue and `current` are owned solely by the Player actor (not the
Library actor) — they're playback state, not library state.

**Multi-disc albums**: a single album entry spanning discs (`disc_no` on
each track), not one album per physical disc. `current`'s track sequence
is simply every track sorted by `(disc_no, track_no)` — disc 1 runs
straight into disc 2 with no queue involvement and no special-cased
transport logic; a disc boundary is just a point in that sequence,
reported to clients via status (e.g. "disc 2 of 2") but otherwise
transparent. `Enqueue`ing a multi-disc album queues it as one unit; when
it becomes `current` all of its discs play through in order before
end-of-album triggers the normal auto-advance-to-next-queued-album rule.
A format/sample-rate change between discs of the same album falls back
to the same clean ALSA-reopen path as any other format change (see
Playback engine above) — gapless is best-effort there too, not just
between distinct albums.

## Persistence model

Only the **library** (albums, tracks, cached art) is persisted, to
SQLite and the art cache on disk. Playback state — `current`, `queue`,
transport state, the runtime volume level/enabled flag, and the
normalization enabled flag — lives entirely in the Player actor's
memory and is never written anywhere. A daemon restart always comes up
with an empty queue, nothing loaded, `Stopped`, and volume/normalization
reset to their configured defaults. This is a deliberate simplicity
trade-off: no state file to get out of sync with the library, no write
access needed outside the library DB/cache, and restart behavior is
always the same regardless of what was happening before the restart —
callers integrating against the daemon should expect to re-establish
queue state themselves after a restart, which fits the "other
applications decide playback" model anyway.

## Remote control API (`spindle-api`, `axum`)

REST for imperative control + resource fetch, one WebSocket for push
status (position updates, track/album/queue-changed, errors) so clients
don't have to poll for smooth UI.

```
GET  /status                    -- current transport state, album, track,
                                    position, volume, queue
GET  /albums                    -- list (paginated, filterable by genre/
                                    artist)
GET  /albums/:id
GET  /albums/:id/art            -- image bytes, correct content-type

POST /transport/load     { album_id }
POST /transport/play
POST /transport/pause
POST /transport/stop
POST /transport/reject
POST /transport/skip-forward
POST /transport/skip-backward

GET  /queue
POST /queue               { album_id, position? }
DELETE /queue/:index
DELETE /queue

GET  /volume                    -- { enabled, percent }
PUT  /volume               { enabled?, percent? }     -- partial update

GET  /normalization              -- { enabled }
PUT  /normalization         { enabled }

GET  /ws                        -- upgrade; server pushes status/events
```

**Implementation notes (build order step 4, `spindle-api`)**

- Command endpoints (`/transport/*`, `/queue` POST/DELETE, `PUT /volume`,
  `PUT /normalization`) wait for the Player actor's direct verdict
  (`PlayerHandle::send_await`, backed by a `oneshot` reply alongside the
  existing command channel) rather than returning `202` blind — that's
  how "already queued" actually becomes an HTTP `409` instead of a
  same-looking-as-success response the caller has to go find out about
  via the WebSocket. All command failures currently map to `409`; a
  precise 404-vs-409 split needs the actor's errors to be typed instead
  of `String`, which the current `LibrarySource` boundary
  (`Box<dyn Error>`) doesn't support yet — a reasonable follow-up, not
  done for v1.
- `GET /albums` supports `?artist=`/`?genre=` exact-match filters, no
  pagination — a home library is hundreds of albums, not the scale
  pagination exists for.
- `/ws` pushes a tagged envelope, `{"type":"status",...}` (a full
  `PlaybackStatus`, sent immediately on connect and again on every
  change) or `{"type":"event",...}` (one `Event`, as they're broadcast).
  Read-only for v1 — no client-to-server protocol; control is REST-only.

## systemd integration (build order step 5 — implemented)

- `Type=notify`: `spindle run` calls `sd_notify(READY=1)` (via the
  `sd-notify` crate, which is a graceful no-op off a systemd system —
  safe to call unconditionally from every entry point) only after the
  library scan finishes, the Player actor is spawned, and the API
  listener is bound. Verified against the real `journald` socket on
  this machine: `journalctl` shows the daemon's own `ready` line with
  structured fields, not just flattened text (see below).
- **User/permissions**: `DynamicUser=yes` + `SupplementaryGroups=audio`
  in the shipped unit ([packaging/systemd/spindle.service](packaging/systemd/spindle.service))
  rather than a manually provisioned system user — no `useradd` step,
  and `StateDirectory=spindle` gets systemd to create and own
  `/var/lib/spindle` (the DB + art cache) for that ephemeral user
  automatically. `ProtectSystem=strict`/`ProtectHome=read-only` (implied
  by `DynamicUser`, spelled out explicitly) cover "library paths
  read-only if practical" for anything under `/home`; a library outside
  `/home` needs an explicit `ReadOnlyPaths=` drop-in, documented in the
  unit file's comments.
- **Config**: single TOML file (`spindle-daemon/src/config.rs`), default
  path `/etc/spindle/config.toml`, covering library roots/DB path/art cache,
  ALSA device + volume/normalization defaults, and the API bind address
  — see [packaging/config.example.toml](packaging/config.example.toml).
  Every field outside `library.roots` has a default, verified by
  actually parsing the shipped example.
- **Logging**: `tracing` → `tracing-journald` when a journal socket is
  reachable (checked once at startup; falls back to the same stderr
  formatter the interactive dev commands use if not) — confirmed
  end-to-end: `journalctl -o json` shows scan/ready log lines with their
  `tracing` fields (`tracks_scanned`, `bind`, ...) as separate,
  queryable journal fields (`F_TRACKS_SCANNED`, `F_BIND`, ...), not
  just interpolated into the message text.
- **Crash containment**: implemented as per-job/per-command
  `catch_unwind`, not the whole-actor-restart originally sketched here.
  A panic in `spindle-player`'s playback worker (the actual highest-risk
  code — ALSA, symphonia, real I/O) is caught around that one job, so
  the worker thread and its channels survive and are ready for the next
  command instead of going silently deaf; a panic in the Player actor's
  command/event handling is caught per-command, so the state machine
  (including the queue) keeps running rather than needing a full
  restart. Restarting the whole actor was the original idea but needs a
  swappable `PlayerHandle` (every `PlayerHandle` clone — including
  inside `spindle-api`'s `AppState` — would need to point at a *new* actor
  after a restart), which is a real chunk of added indirection for a
  scenario ordinary logic bugs are unlikely to hit; the per-job/per-command
  approach gets the actual goal (no silent, unrecoverable failure) without
  it. `systemd Restart=on-failure` remains the outer safety net if the
  process exits entirely.

**Deployment**

```bash
cargo build --release --package spindle-daemon
sudo install -Dm755 target/release/spindle /usr/local/bin/spindle
sudo mkdir -p /etc/spindle
sudo cp packaging/config.example.toml /etc/spindle/config.toml
sudo "$EDITOR" /etc/spindle/config.toml   # at minimum, set library.roots
sudo install -Dm644 packaging/systemd/spindle.service /etc/systemd/system/spindle.service
sudo systemctl daemon-reload
sudo systemctl enable --now spindle
journalctl -u spindle -f
```

## Suggested build order

1. `spindle-types` + `spindle-library`: schema, tag scanning with `lofty`, art
   extraction — gives you something inspectable (`sqlite3` CLI) before
   any audio code exists.
2. `spindle-player` decode+ALSA output for a single album, no queue, no API —
   prove gapless playback and ALSA device handling work standalone
   (e.g. driven by a throwaway CLI/test harness).
3. Transport + queue state machine around that engine.
4. `spindle-api` REST + WebSocket wrapping the above.
5. `spindle-daemon` wiring, config, systemd unit file, journald logging.

## Open questions worth pinning down early

None outstanding right now — everything raised so far is resolved above.
Flag anything that doesn't match your mental model as it comes up.
