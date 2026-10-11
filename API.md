# spindle API reference

REST + WebSocket control surface exposed by `spindle-api` (served by
`spindle run`/`spindle serve`). This is the interface a frontend like
Sleeves talks to — spindle itself is headless.

See [DESIGN.md](DESIGN.md) for the design rationale (why the queue is
album-oriented, the transport state machine's rules, etc.) — this
document is a practical reference for the wire format, not the "why".

## Conventions

- **Base URL**: wherever `[api] bind` points (`config.toml`), e.g.
  `http://192.168.1.50:7878`. There's no path prefix — `/status`, not
  `/api/status`.
- **No authentication.** Anything that can reach the port can control
  playback and read your library. Don't expose this past a trusted LAN
  without putting something else (a reverse proxy with auth, a VPN) in
  front of it.
- **CORS is wide open** (any origin) for the same reason — there's
  nothing to protect with an origin check that a direct `curl` wouldn't
  already bypass.
- **Content type**: JSON in, JSON out. `POST`/`PUT` bodies are
  `application/json`; GETs that return data return `application/json`
  except `/albums/:id/art`, which returns the raw image bytes with a
  matching `Content-Type`.
- **Command endpoints** (`/transport/*`, `POST`/`DELETE /queue*`,
  `PUT /volume`, `PUT /normalization`) return **`202 Accepted`** with an
  empty body on success. They're synchronous in the sense that the
  response only comes back after the Player actor has actually applied
  (or rejected) the command — but there's no response payload beyond
  the status code; poll `GET /status` or watch `/ws` for the resulting
  state.
- **Errors** are a JSON object with one field:
  ```json
  { "error": "album 1 is already queued" }
  ```
  - `404` — the thing referenced (an album id, generally) doesn't exist.
  - `409` — the request shape was fine, but the
    Player actor couldn't apply it right now (already queued, nothing
    to play, bad queue index, unresolvable album). This is deliberately
    coarse — one code for "the actor said no", not a precise taxonomy
    per failure mode; the `error` message is where the specific reason
    lives.
  - `500` — something lower-level failed (a library/DB error).

## Status

### `GET /status`

The full current snapshot — transport state, what's loaded, position,
volume/normalization, and the queue. The same shape is pushed over
`/ws` on every change; this is just the pull/poll form of it.

```json
{
  "transport_state": "playing",
  "current_album": 1,
  "current_track": 4,
  "disc_no": 1,
  "track_no": 1,
  "position_ms": 626,
  "duration_ms": 274933,
  "volume_enabled": true,
  "volume_percent": 50,
  "normalization_enabled": true,
  "queue": []
}
```

`transport_state` is one of `"stopped"`, `"playing"`, `"paused"`.
`current_album`/`current_track`/`disc_no`/`track_no`/`position_ms`/
`duration_ms` are all `null` together whenever nothing is loaded.
`queue` is upcoming albums only — **not** including whatever's
currently playing; see DESIGN.md's transport section for why `current`
and `queue` are separate concepts.

## Albums

### `GET /albums`

Lists every album in the library, sorted by artist/title.

Query params (both optional, case-insensitive exact match, combinable):
`?artist=Sade`, `?genre=Funk%20%2F%20Soul`. No pagination — a home
library runs to hundreds of albums, not the scale pagination exists for.

```json
[
  {
    "id": 1,
    "title": "Lovers Rock",
    "album_artist": "Sade",
    "genre": "Funk / Soul",
    "year": 2000,
    "musicbrainz_album_id": "5386e7b7-f4a1-3e5d-ad03-7608f3696bd9",
    "directory_path": "/home/user/Music/Sade/Lovers Rock",
    "art_source": "embedded",
    "art_path": "/var/lib/spindle/art-cache/album_1.jpeg",
    "art_mime": "image/jpeg",
    "disc_count": 1
  }
]
```

`art_source` is `"embedded"`, `"folder"`, or `"none"`. `art_path` is a
server-local filesystem path — not meaningful to a client directly, use
`GET /albums/:id/art` instead of reading it.

### `GET /albums/:id`

One album plus its full track list, in play order
(`disc_no`/`track_no`). `404` if the id doesn't exist.

```json
{
  "id": 1,
  "title": "Lovers Rock",
  "album_artist": "Sade",
  "genre": "Funk / Soul",
  "year": 2000,
  "musicbrainz_album_id": "5386e7b7-f4a1-3e5d-ad03-7608f3696bd9",
  "directory_path": "/home/user/Music/Sade/Lovers Rock",
  "art_source": "embedded",
  "art_path": "/var/lib/spindle/art-cache/album_1.jpeg",
  "art_mime": "image/jpeg",
  "disc_count": 1,
  "tracks": [
    {
      "id": 4,
      "album_id": 1,
      "disc_no": 1,
      "track_no": 1,
      "title": "By Your Side",
      "artist": "Sade",
      "duration_ms": 274933,
      "file_path": "/home/user/Music/Sade/Lovers Rock/01 By Your Side.flac",
      "file_mtime": 1785170424,
      "file_size": 30754778,
      "codec": "flac",
      "sample_rate": 44100,
      "bits_per_sample": 16,
      "channels": 2,
      "replaygain_track_gain_db": null,
      "replaygain_track_peak": null,
      "replaygain_album_gain_db": null,
      "replaygain_album_peak": null
    }
  ]
}
```

### `GET /albums/:id/art`

The cover image, as-is (`Content-Type` set to whatever was embedded/
found — usually `image/jpeg` or `image/png`). `404` if the album has no
art (`art_source: "none"`) or the id doesn't exist.

## Transport

All `POST`, all return `202` (or `409`/`404` — see Conventions).
Mirrors DESIGN.md's CD-transport rules exactly; this is just the wire
form of `Command`.

| Endpoint | Body | Notes |
|---|---|---|
| `POST /transport/load` | `{"album_id": 1}` | Swaps the current album if stopped; **enqueues instead** if playing/paused (can't swap a spinning disc) |
| `POST /transport/play` | — | Resumes if paused; if stopped with nothing current, pops the queue; `409` if stopped with nothing current *and* an empty queue |
| `POST /transport/pause` | — | No-op if not playing |
| `POST /transport/stop` | — | Rewinds to track 1, stays loaded (does **not** eject — see `reject`) |
| `POST /transport/reject` | — | Ejects current album, auto-advances to the next queued one (or stops if the queue's empty) |
| `POST /transport/skip-forward` | — | No-op past the last track |
| `POST /transport/skip-backward` | — | Restarts the current track if >3s in, else goes to the previous track |

## Queue

### `GET /queue`

```json
[{ "position": 0, "album_id": 2 }]
```

### `POST /queue`

```json
{ "album_id": 2, "position": null }
```
`position` is optional (omit or `null` to append). `409
album_already_queued`-style error if that album is already in the
queue — queueing the same album twice ("disc stacking") is off by
default; see `[playback] allow_duplicate_albums` in `config.toml`.

### `DELETE /queue/:index`

Removes the queue entry at that position. `409` if the index is out of
range.

### `DELETE /queue`

Clears the whole queue. Does not touch whatever's currently playing —
pair with `POST /transport/reject` if you want to stop playback too.

## Volume

### `GET /volume` / `PUT /volume`

```json
{ "enabled": true, "percent": 50 }
```
`PUT` body fields are both optional — send only what you want to
change: `{"percent": 35}` leaves `enabled` as-is. `enabled: false`
bypasses the software gain stage entirely (passthrough, aside from
normalization if that's still on) rather than just setting volume to 0.

## Normalization

### `GET /normalization` / `PUT /normalization`

```json
{ "enabled": true }
```
Toggles ReplayGain album-gain application. `PUT` takes `{"enabled":
bool}` (required, no partial-update here since there's only one field).

## WebSocket: `GET /ws`

Upgrade to a WebSocket for a live push feed — no need to poll
`/status`. Read-only: there's no client-to-server protocol, use the
REST endpoints above to actually control anything.

On connect, you immediately get a `status` message with the current
snapshot, then a new one on every subsequent change, interleaved with
`event` messages for discrete things that happened. Both share one
`type`-tagged envelope:

```json
{ "type": "status", "transport_state": "stopped", "current_album": null, "...": "...same shape as GET /status" }
{ "type": "event", "event": "queue_changed" }
```

Event payloads (the `event` field selects the shape, same tagging
style as `type`):

| `event` | Extra fields | Fires on |
|---|---|---|
| `transport_state_changed` | `state` | Play/pause/stop/reject, or an album finishing |
| `album_changed` | `album_id` (nullable) | `current` album changed — loaded, ejected, or auto-advanced |
| `track_changed` | `album_id`, `track_id`, `disc_no`, `track_no` | Playback moved to a different track |
| `queue_changed` | — | Any enqueue/dequeue/clear |
| `volume_changed` | `enabled`, `percent` | — |
| `normalization_changed` | `enabled` | — |
| `error` | `message` | A command couldn't be applied — the same text a REST caller would get in the `409` body, broadcast to every connected client regardless of who issued it |

A slow client that falls behind the event broadcast just misses some
events rather than getting disconnected — the next `status` push still
reflects current reality either way, so polling `/status` is always a
safe fallback if you're unsure you've seen everything.

## Data types reference

For anything not spelled out above, these are the authoritative
definitions (`spindle-types`):

- **`TransportState`**: `"stopped" | "playing" | "paused"`
- **`ArtSource`**: `"embedded" | "folder" | "none"`
- **Album ids / track ids** are plain JSON numbers (e.g. `"current_album": 1`,
  not `{"id": 1}`) — they're newtype wrappers around an integer row id,
  serialized transparently.
