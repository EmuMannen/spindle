# spindle

A lean, modern, MPD-inspired music playback daemon for Linux, written in
Rust. Plays a local FLAC/MP3 library *by album* — more like a CD changer
than a music-library app — with ALSA output, gapless playback, and
ReplayGain-based loudness normalization, controlled remotely over a
REST/WebSocket API.

Built for people who care about how it sounds, not how many streaming
services it can talk to. No screen, no UI of its own, no recommendation
engine — just an album queue and a transport.

See [Sleeves](https://github.com/EmuMannen/sleeves) for the web frontend,
or write your own against the API.

## Documentation

- [MANUAL.md](MANUAL.md) — installing, running, and day-to-day use
- [DESIGN.md](DESIGN.md) — architecture and design rationale
- [API.md](API.md) — the REST/WebSocket wire format

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
