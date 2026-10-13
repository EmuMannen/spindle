# Spindle & Sleeves — User Manual

A lean, stable way to play your ripped CD collection — built for people
who care about how it sounds, not how many streaming services it can
talk to.

This manual is for *using* the thing. If you want to know why it's
built the way it is, see [DESIGN.md](DESIGN.md). If you're writing your
own frontend against spindle's API instead of using Sleeves, see
[API.md](API.md).

## Contents

1. [What this is](#1-what-this-is)
2. [Design philosophy](#2-design-philosophy)
3. [Built for Hi-Fi listening](#3-built-for-hi-fi-listening)
4. [Installing & running spindle](#4-installing--running-spindle)
5. [Installing & running Sleeves](#5-installing--running-sleeves)
6. [ALSA output: hardware vs. loopback](#6-alsa-output-hardware-vs-loopback)
7. [Troubleshooting](#7-troubleshooting)
8. [Where to go next](#8-where-to-go-next)

---

## 1. What this is

**Spindle** is a headless playback daemon for a local FLAC (and MP3)
library, organized and played *by album* — more like a CD changer than
a music-library app. It has no screen, no UI, no idea what you look
like; it just indexes your files, plays them when told to, and answers
questions about what it's doing over a small network API.

**Sleeves** is the thing you actually look at: a web app that talks to
spindle over that API. It runs in any browser — desktop, phone, tablet
— and needs no installation beyond pointing it at your spindle.

Put together: point spindle at your music folder, point Sleeves at
spindle, and you have a networked CD player you control from your
phone. That's the whole pitch.

**What it deliberately isn't**: a streaming client, a playlist manager,
a "radio" or recommendation engine, or a universal format player. If
you want Spotify integration or a library of a hundred thousand MP3s
with inconsistent tags, this isn't aimed at you. It's aimed at a ripped
CD collection, played the way a CD plays — front to back, one album at
a time, gaplessly.

## 2. Design philosophy

**Stability first.** Spindle is written in Rust specifically so it
doesn't need babysitting — no garbage-collector pauses mid-playback, no
"restart the app, it froze again." A bad file or a decoder hiccup is
caught and logged, not allowed to take the whole service down; see
[DESIGN.md's crash-containment notes](DESIGN.md#systemd-integration-build-order-step-5--implemented)
if you want the details. It's meant to run as a systemd service for
months, unattended, the same way you'd expect a real CD transport to
just sit there and work.

**Lean, not exhaustive.** Spindle does one job — index and play a local
album library — and tries to do it well rather than doing many jobs
adequately. No plugin system, no scrobbling, no built-in equalizer. If
a feature isn't about *playing your albums correctly*, it's
deliberately out of scope.

**Albums, not playlists.** The central idea borrowed from a real CD
player: you load a disc, it plays start to finish, you can skip
tracks or stop or eject it, and a changer can have more discs queued
up behind it. There's no "shuffle my whole library" or per-track
playlist builder — if that's what you want day to day, this probably
isn't the right tool. If what you want is "play this album, gaplessly,
the way the artist sequenced it," that's exactly what it's built for.

**A thin, replaceable remote.** Sleeves is deliberately *not* baked
into spindle — it's a separate static web app talking to a documented
API ([API.md](API.md)). Spindle stays headless and usable from anything
that speaks HTTP and WebSocket; Sleeves is just the one we built and
think looks nice. Nothing stops you writing your own.

## 3. Built for Hi-Fi listening

### Gapless playback

Albums meant to be heard continuously — live recordings, DJ mixes,
concept albums, classical works that flow from one movement into the
next — sound wrong with even a few milliseconds of silence between
tracks. Spindle keeps the same ALSA audio stream open across an entire
album; it only closes and reopens the output device if the format
actually changes track to track (sample rate, channel count, or bit
depth — rare within one album, and usually means a genuinely different
source). Track boundaries within an album are otherwise inaudible, the
same as a CD player reading a continuous disc.

### Loudness normalization — done the way a mastering engineer would expect

Spindle supports ReplayGain tags, but applies the **album gain**, not
the **track gain**, uniformly across every track on that album. This
matters: per-track normalization — what a lot of players do by default
— flattens the deliberate loud/quiet relationships *within* an album
(the quiet intro track, the loud single, the quiet closer), which is
usually not what the mastering engineer intended. Album-gain
normalization keeps those relationships intact while still leveling
out the difference *between* albums ripped at wildly different
loudnesses.

If an album has no ReplayGain tags at all, spindle doesn't guess — it
plays at unity gain (no adjustment) rather than inventing a number, and
logs that the tag was missing so it's visible, not silent.

Normalization can be switched off entirely (`normalization_enabled =
false`), per album queue, or live via the API/Sleeves.

### Volume control you can turn off

Spindle's volume is a software gain stage, applied after normalization.
If you'd rather hand volume control to your amp or an external DAC —
the more "serious Hi-Fi" setup — you can disable it entirely
(`volume_enabled = false`). With both normalization and volume
disabled, spindle applies no gain computation to the signal at all; the
decoded samples go to ALSA untouched. (The *output word width* still
gets picked based on the source's own bit depth — 16-bit sources go out
as S16_LE, anything wider as S32_LE — see
[DESIGN.md's Playback engine section](DESIGN.md#playback-engine-spindle-player)
if you want the exact mechanics.)

### FLAC-first

The library scanner is built around FLAC and its Vorbis Comment tags
first, with ID3/MP3 as a secondary, supported-but-not-the-focus format.
No lossy transcoding, no "enhance" processing — what's in the file is
what gets decoded and sent to your DAC.

## 4. Installing & running spindle

### Quick install (prebuilt binary)

If you have prebuilt `spindle` binaries staged under
`packaging/target/<arch>/` (built for your target machine's
architecture — `x86_64` or `aarch64`), the installer handles the rest:

```bash
sudo packaging/install.sh
```

This installs the binary to `/usr/local/bin/spindle`, writes a starter
`/etc/spindle/config.toml` (only if one doesn't already exist — it
won't clobber an edited config on a re-run), and registers the systemd
unit. It's safe to re-run any time you've staged a new binary; it just
refreshes the executable and restarts the service if it's running.

### Building from source instead

```bash
cargo build --release --package spindle-daemon
sudo install -Dm755 target/release/spindle /usr/local/bin/spindle
```

then follow the config/systemd steps below manually (or copy
`packaging/config.example.toml` and `packaging/systemd/spindle.service`
into place yourself, same as the installer does).

### The config file

`/etc/spindle/config.toml`. Only `library.roots` is required — every
other field has a sane default:

```toml
[library]
roots = ["/home/you/Music"]
```

That's a complete, valid config. A more fleshed-out one, with every
field shown and commented:

```toml
[library]
roots = ["/home/you/Music", "/srv/music/ripped-cds"]
# Defaults shown; usually fine as-is:
# db_path = "/var/lib/spindle/library.sqlite3"
# art_cache_dir = "/var/lib/spindle/art-cache"

[playback]
device = "default"            # ALSA device -- see section 6 below
volume_enabled = true
volume_percent = 50           # conservative on purpose -- see note below
normalization_enabled = true
allow_duplicate_albums = false

[api]
bind = "0.0.0.0:7878"         # see the warning below -- this is NOT the default
```

Two things worth knowing before you copy this:

- **`volume_percent` defaults to a conservative 50, never 100.** A
  service restart (a power cut, an update, anything) should never
  suddenly blast your speakers at full volume because the config
  happened to say 100. Set it to whatever's safe for your amp.
- **`[api] bind` defaults to `127.0.0.1` — loopback only — and that's
  almost certainly *not* what you want.** There's no authentication on
  spindle's API yet, so listening on every network interface isn't the
  default; you have to opt in. But if you're controlling spindle from
  Sleeves on your phone, or any other device, loopback can't reach it.
  Set `bind = "0.0.0.0:7878"` (every interface) or spindle's specific
  LAN IP. This one trips people up — see
  [Troubleshooting](#7-troubleshooting).

### Running it: a quick look from the command line

Before setting anything up as a service, it's worth proving to
yourself that spindle can see your music and play it. These are plain
CLI commands, no config file or API needed:

```bash
# Index a directory (safe to re-run -- unchanged files are skipped)
spindle scan ~/Music --db library.sqlite3 --art-cache art-cache

# See what it found, with the album IDs `play` wants
spindle albums --db library.sqlite3

#   1  Sade — Lovers Rock (1 disc)
#   2  Sade — Promise (1 disc)

# Actually play something, straight to your default ALSA device
spindle play 1 2 --db library.sqlite3
```

`spindle play` queues the given albums (in the order you list them)
and plays them gaplessly, auto-advancing from one to the next, exactly
like loading discs into a changer — it's a genuine proof that scanning
and playback work, not a toy. It's just not how you'd use spindle
day to day; that's what the API (and Sleeves) is for.

### Running it as a real service

```bash
sudo systemctl enable --now spindle
sudo systemctl status spindle
journalctl -u spindle -f
```

`spindle run` (what the systemd unit actually executes) reads
`/etc/spindle/config.toml`, scans every configured library root,
starts the API, and tells systemd it's ready — `journalctl -u spindle`
is where you'll see scan results and any errors, structured so
`journalctl -o json` shows fields like track counts as real queryable
data, not just log text.

## 5. Installing & running Sleeves

Sleeves has no backend of its own to install — it's a static web page.
The installer just needs somewhere to serve it from:

```bash
sudo packaging/install.sh
```

This deploys `frontend/` to `/opt/sleeves` and registers it as a
systemd service (serving the files with Python's own standard library
— no extra packages, nothing to `pip install`).

**One required edit before it's usable**: tell Sleeves where spindle
is. Edit `/opt/sleeves/frontend/config.js`:

```js
window.SPINDLE_API_BASE = "http://192.168.1.50:7878";
```

Use spindle's real address — the one other devices on your network can
actually reach, not `127.0.0.1` (see the warning in section 4, and
[Troubleshooting](#7-troubleshooting) if the album grid comes up
empty). No rebuild needed; it's a static file, just a browser refresh
after saving it.

```bash
sudo systemctl enable --now sleeves
```

Then open `http://<that-machine>:8080/` from any browser on your
network. You'll see your albums as a grid of covers ("the Crate"), a
Now Playing view with the full tracklist, and a persistent mini-player
with transport controls and a queue strip — add an album and, if
nothing was already playing, it starts right away; queue a second one
behind it and it picks up automatically when the first finishes or you
reject it, same as a changer loading the next disc. It also follows
your system's light/dark theme automatically.

## 6. ALSA output: hardware vs. loopback

`playback.device` in `config.toml` (or `--device` on the CLI) is any
ALSA PCM device name. Run `aplay -L` on the machine spindle runs on to
see what's available:

```
default
    Default ALSA Output (currently PipeWire Media Server)
hw:CARD=SoundCard,DEV=0
    VirtIO SoundCard, VirtIO PCM 0
    Direct hardware device without any conversions
plughw:CARD=SoundCard,DEV=0
    VirtIO SoundCard, VirtIO PCM 0
    Hardware device with all software conversions
```

### Straight to a hardware device (the common case)

For a dedicated streamer/transport box talking directly to a DAC, use
`plughw:` rather than the bare `hw:` device:

```toml
[playback]
device = "plughw:CARD=YourDAC,DEV=0"
```

`plughw:` lets ALSA's own plug layer handle format conversion if a
particular album's sample rate doesn't exactly match what the hardware
is already running — `hw:` requires an exact match and will simply fail
to open otherwise. If you want the hard guarantee of zero software
resampling and know your DAC accepts whatever rates your library has,
`hw:` is the stricter choice; `plughw:` is the safer default.

### Through ALSA Loopback (multi-room, Snapcast, etc.)

If you want to hand spindle's output to something else downstream —
we tested this specifically against
[Snapcast](https://github.com/snapcast/snapcast) for synced multi-room
audio — route spindle into the kernel's ALSA Loopback device instead of
real hardware:

```bash
# Load the loopback module (persist via /etc/modules-load.d/ if you
# want it back after a reboot)
sudo modprobe snd-aloop
```

A loopback card exposes two mirrored PCM devices: whatever's written
to device 0's *playback* side appears on device 1's *capture* side.
Point spindle at the playback side:

```toml
[playback]
device = "plughw:Loopback,0,0"
```

**Use `plughw:`, not `hw:`, here specifically.** Spindle reopens its
ALSA device when an album's format changes (different sample rate
between albums, say), and a bare `hw:` loopback requires both ends to
already agree on one fixed rate — if whatever's reading the capture
side locked in at 44.1kHz and spindle then tries to open the playback
side at 48kHz, that reopen can fail or desync. `plughw:` resamples
everything to one consistent rate before it hits the loopback, which is
actually the *correct* call here even though spindle generally avoids
resampling when it can: a synced downstream consumer needs one fixed
rate, not whatever each album happens to be natively.

Then point the downstream consumer at the matching capture side. For
Snapcast's `snapserver`, that's a native ALSA source — no named pipe
needed:

```ini
# snapserver.conf
stream = alsa://?name=Spindle&device=hw:Loopback,1,0
```

We've run this exact pairing (spindle → `plughw:Loopback,0,0` →
`snapserver` reading `hw:Loopback,1,0`) and confirmed it streams
cleanly to a Snapcast client on the LAN.

## 7. Troubleshooting

**Sleeves loads, but the album grid is empty / status never updates.**
Almost always the address mismatch described in sections 4 and 5:
`config.js`'s `SPINDLE_API_BASE` has to be an address *other devices
can reach* (spindle's LAN IP, not `127.0.0.1`), and spindle's own
`[api] bind` has to be listening on more than loopback. Check both.
A quick way to isolate which half is wrong: from the device Sleeves is
open on, `curl http://<the-address-in-config.js>:7878/status` — if that
fails, it's spindle/network-side, not Sleeves.

**Scanning a library copied from a Mac fails on files named
`._something.flac`.** These are macOS "AppleDouble" sidecar files —
resource-fork/metadata it writes alongside real files on any
filesystem without native support for them (SMB shares, exFAT drives,
etc.), keeping the original extension. Spindle skips these by name
automatically; if you're on an older build that doesn't, the fix is
just to delete them (`find . -name "._*" -type f -delete` on the
share) — they carry no audio.

**Is this safe to expose outside my LAN?** No. There's no
authentication on spindle's API at all right now — anything that can
reach the port can control playback and browse your library. Keep it
on a trusted local network; if you need remote access, put a reverse
proxy with real authentication in front of it rather than exposing the
port directly.

## 8. Where to go next

- **[DESIGN.md](DESIGN.md)** — the architecture and the reasoning
  behind it: why album-oriented rather than playlist-based, the
  transport/queue state machine's exact rules, the crate layout, how
  systemd integration and crash containment work.
- **[API.md](API.md)** — the full REST + WebSocket reference, with
  real captured request/response examples, if you want to build your
  own frontend or script against spindle directly.
