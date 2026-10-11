# spindle — architecture

A lean, modern, MPD-inspired music playback daemon for Linux, written in Rust.
CD-transport playback model (album-oriented, not playlist-oriented), ALSA
output, systemd service. Optimized for stability and playback quality over
breadth of features.

This document explains how spindle is built and why. For installing and
using it, see [MANUAL.md](MANUAL.md); for the REST/WebSocket wire format,
see [API.md](API.md).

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
- Loudness normalization (ReplayGain) and volume control.
- ALSA output to hardware devices and loopback devices.
- Remote control/status via REST + WebSocket (status, transport control,
  queue control, album art retrieval).
- Deployed as a systemd service.

**Explicitly out of scope**
- Track-level playlists, saved playlists, dynamic/smart playlists.
- Favourites/ratings, play history, recommendations.
- Streaming platforms, internet radio.
- Broad codec/container support — FLAC first, everything else is a
  stretch goal, not a design constraint.
- Authentication/access control on the API — spindle is meant for a
  trusted LAN; see [API.md](API.md)'s conventions section.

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
                    ┌─────────────┼─────────────┐
                    ▼             ▼             ▼
             ┌─────────────┐┌─────────────┐┌───────────┐
             │   Library    ││   Player     ││  API      │
             │   actor      ││   actor      ││  server   │
             │ (scan, tags, ││ (transport   ││ (axum:    │
             │  DB, art)    ││  state       ││  REST +   │
             │              ││  machine,    ││  WS)      │
             │              ││  queue,      ││           │
             │              ││  decode,     ││           │
             │              ││  ALSA out)   ││           │
             └──────┬───────┘└──────┬───────┘└─────┬─────┘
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

## Crate layout (Cargo workspace)

Split into crates along the actor boundaries: each piece is independently
testable and, later, replaceable — e.g. swapping ALSA for something else
touches only `spindle-player`.

```
spindle/
├── Cargo.toml                 # workspace
├── crates/
│   ├── spindle-types/         # shared DTOs: Album, Track, TransportState,
│   │                          # Command, Event — no logic, no deps on the rest
│   ├── spindle-library/       # tag scanning, DB schema/access, art extraction
│   ├── spindle-player/        # decode pipeline, gapless buffering, ALSA
│   │                          # output, loudness/volume, transport + queue
│   │                          # state machine
│   ├── spindle-api/           # axum REST + WebSocket server, maps
│   │                          # spindle-types <-> wire DTOs
│   └── spindle-daemon/ (bin)  # wiring, config loading, systemd
│                               # (sd_notify, journald), main()
```

`spindle-types` is the only crate the others share, to keep compile graph and
mental model simple (no cyclic knowledge between library/player/api).

## Data model (SQLite, via `rusqlite`)

SQLite is the right call here: single-writer, embedded, zero ops, and the
library actor is the only writer (single-threaded access, so no need for
an async driver — plain `rusqlite` on the library actor's own thread is
simpler and more predictable than an async SQLite pool).

```sql
albums (
  id, title, album_artist, genre, year,
  musicbrainz_album_id NULL,
  directory_path,                 -- source of truth for rescans
  art_source,                     -- 'embedded' | 'folder' | 'none'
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
`cover.jpg`/`folder.jpg`/etc. beside the files), cache to a file under the
app's data directory, and serve straight from disk (`GET /albums/:id/art`
is a file response, not a database blob round-trip).

## Library scanning

A scan walks one or more configured root directories (recursively,
filtered to audio extensions), reads tags with `lofty` (one crate covering
both Vorbis Comments/FLAC and ID3/MP3, plus picture extraction), and
upserts the result into the database. A scan runs when explicitly
triggered — the `spindle scan` command, or once automatically at startup
for every configured root when running as the service (`spindle run`).

Rescans are cheap to run repeatedly: each file's stored `(file_mtime,
file_size)` is checked before re-parsing tags, so an unchanged library
scans quickly even with thousands of tracks. There is currently no live
filesystem watching — picking up a newly added album means triggering
another scan (restarting the service, which always rescans on startup, or
running `spindle scan` directly). Watching library roots for changes and
scanning incrementally as files appear is a reasonable future addition,
not something currently implemented.

Known-irrelevant files are skipped before any tag-parsing is attempted —
for example, the `._`-prefixed sidecar files macOS writes alongside real
files on filesystems without native resource-fork support (SMB shares,
exFAT drives). Tag parsing of a single file is also isolated from the
rest of the scan: a parser failure (including an outright crash in the
underlying tag-parsing library on a malformed file) is caught and
recorded against that one file rather than aborting the whole scan.

## Playback engine (`spindle-player`)

**Decode**: `symphonia` (pure Rust) for FLAC decode — matches the
Rust-native goal and gives sample-accurate seeking, which gapless
transitions depend on.

**Output**: `alsa` (direct bindings), not a cross-platform audio
abstraction. Targeting named hardware devices and loopback devices
explicitly, and controlling buffer/period sizing for gapless playback,
needs ALSA's own device and `hw_params` API directly.

**Gapless playback**: a dedicated decode/output loop per "playback
session" that treats an album as one continuous PCM stream — it starts
decoding the next track before the current one's last buffer is written,
and hands ALSA a continuous stream with no stop/start of the PCM device
between tracks of the same album. A format change mid-album (rare, but
possible — a different sample rate, channel count, or bit depth between
files) falls back to a clean re-open of the ALSA device — gapless is a
best-effort guarantee within a consistent format, not an absolute one.

**Resampling**: only invoked when a track's native rate doesn't match
what the configured output device currently supports; the engine prefers
passing the native rate through and reconfiguring ALSA per format change
over always resampling to one fixed rate — resampling is a quality cost,
avoided when not needed. (The one deliberate exception: routing through
ALSA Loopback for a downstream consumer that needs one fixed rate — see
[MANUAL.md](MANUAL.md#6-alsa-output-hardware-vs-loopback).)

**Loudness normalization**: tag-based ReplayGain. For album-oriented
playback, the *album* gain (not the track gain) is applied uniformly
across all of an album's tracks, so there's no audible jump in level
between tracks — see [MANUAL.md](MANUAL.md#3-built-for-hi-fi-listening)
for why that matters. Albums with no gain tag at all play at unity gain
(no adjustment), logged so the missing tag is visible rather than
silently guessed around.

Governed by one on/off switch, not a set of modes to choose between:
`[playback] normalization_enabled` in `config.toml` (default `true`).
Disabling it means no gain adjustment from tags is applied at all; tracks
play at their native level.

**Volume**: a separate software gain stage, applied *after*
normalization, with its own independent on/off switch:

- `[playback] volume_enabled` (default `true`).
- `[playback] volume_percent` — applied on startup; defaults to a
  conservative level (50%), never 100%, so a service restart can
  never surprise-blast connected hardware at full level.
- When `volume_enabled = false`, the stage is bypassed entirely —
  decoded (and, if enabled, normalized) samples go to ALSA with no
  further gain applied: a passthrough for setups where volume is handled
  downstream (external amp/DAC, ALSA hardware mixer, a loopback
  consumer) and the daemon shouldn't touch levels at all.

Both switches are also exposed at runtime through the API (`GET`/`PUT
/volume`, `GET`/`PUT /normalization`), not just the config file — callers
can flip either without a restart. Runtime changes are in-memory only and
revert to the configured default on restart; see
[Persistence model](#persistence-model) below.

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
  anything: the daemon is meant to be driven by other applications, and
  *they* decide when playback should actually start — the daemon never
  surprises them by auto-playing the moment something becomes queueable.

  Duplicate handling: if `album_id` is already present in `queue`,
  `Enqueue` is rejected by default — "disc stacking" is off by default,
  same as a real changer wouldn't let you load the same disc into two
  slots. A config flag, `[playback] allow_duplicate_albums` (default
  `false`), permits it when set. This check is against `queue` only, not
  `current` — deliberately, so re-queuing the album that's currently
  playing (to repeat it once it finishes) is always allowed.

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
A format change between discs of the same album falls back to the same
clean ALSA-reopen path as any other format change (see
[Playback engine](#playback-engine-spindle-player) above) — gapless is
best-effort there too, not just between distinct albums.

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
don't have to poll for smooth UI. Full reference with real examples:
[API.md](API.md). Summary:

```
GET  /status                    -- current transport state, album, track,
                                    position, volume, queue
GET  /albums                    -- list, filterable by genre/artist
GET  /albums/:id                -- one album plus its full track list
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

Implementation notes:

- Command endpoints (`/transport/*`, `/queue` POST/DELETE, `PUT /volume`,
  `PUT /normalization`) wait for the Player actor's direct verdict before
  responding, rather than returning `202` blind — that's how "already
  queued" becomes an HTTP `409` instead of a same-looking-as-success
  response the caller has to go discover was actually rejected. All
  command failures currently map to one `409` response rather than a
  precise code per failure mode (a bad queue index and an unresolvable
  album both read the same way at the HTTP layer); splitting that out
  further is a reasonable follow-up, not something the current design
  needs.
- `GET /albums` supports `?artist=`/`?genre=` exact-match filters and has
  no pagination — a home library is hundreds of albums, not the scale
  pagination exists for.
- `/ws` pushes a tagged envelope, `{"type":"status",...}` (a full status
  snapshot, sent immediately on connect and again on every change) or
  `{"type":"event",...}` (one discrete event, as they're broadcast).
  Read-only: there's no client-to-server protocol; control is REST-only.

## systemd integration

- `Type=notify`: `spindle run` calls `sd_notify(READY=1)` only after the
  library scan finishes, the Player actor is spawned, and the API
  listener is bound — this gives systemd (and anything ordered after the
  service) an accurate "actually ready" signal rather than just "the
  process exists". The call is a no-op when there's no systemd socket to
  notify, so it's safe to make unconditionally from every entry point,
  not just the one systemd actually invokes.
- **User/permissions**: the shipped unit
  ([packaging/systemd/spindle.service](packaging/systemd/spindle.service))
  uses `DynamicUser=yes` + `SupplementaryGroups=audio` rather than a
  manually provisioned system user — no `useradd` step needed, and
  `StateDirectory=spindle` gets systemd to create and own
  `/var/lib/spindle` (the database + art cache) for that ephemeral user
  automatically. `ProtectSystem=strict`/`ProtectHome=read-only` (implied
  by `DynamicUser`, spelled out explicitly in the unit for visibility)
  cover read-only library access for anything under `/home`; a library
  outside `/home` needs an explicit `ReadOnlyPaths=` drop-in, documented
  in the unit file's own comments.
- **Config**: a single TOML file, default path `/etc/spindle/config.toml`
  (see [MANUAL.md](MANUAL.md#the-config-file) for a worked example),
  covering library roots/DB path/art cache, ALSA device and
  volume/normalization defaults, and the API bind address. Every field
  outside `library.roots` has a default.
- **Logging**: `tracing` routes to `tracing-journald` when a journal
  socket is reachable, falling back to plain stderr output otherwise (so
  it still logs sensibly run interactively, outside systemd).
  `journalctl -o json` surfaces structured fields (`F_TRACKS_SCANNED`,
  `F_BIND`, ...) as separate, queryable journal fields rather than
  flattened into the message text.
- **Crash containment**: a panic anywhere in the playback worker (the
  highest-risk code — ALSA, the decoder, real I/O) is caught around that
  one job, so the worker thread and its channels survive and are ready
  for the next command instead of going silently deaf. A panic in the
  Player actor's own command/event handling is caught per-command, so
  the state machine (including the queue) keeps running rather than
  needing a full restart. `systemd Restart=on-failure` remains the outer
  safety net if the process exits entirely.
