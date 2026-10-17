// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::path::{Path, PathBuf};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::error::{Error, Result};

/// Decodes one audio file, packet by packet, into interleaved f32 PCM
/// chunks normalized to `[-1.0, 1.0]`. One `TrackDecoder` per track; the
/// caller (engine.rs) is responsible for stitching tracks of an album
/// together onto a single ALSA output for gapless playback.
pub struct TrackDecoder {
    path: PathBuf,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    pub sample_rate: u32,
    pub channels: u16,
    /// Reused across `next_chunk` calls instead of allocating a fresh
    /// buffer per decoded packet — this runs many times per second on
    /// the real-time playback path.
    scratch: Vec<f32>,
}

impl TrackDecoder {
    pub fn open(path: &Path) -> Result<Self> {
        let to_decode_err = |source| Error::Decode {
            path: path.to_path_buf(),
            source,
        };

        let file = File::open(path).map_err(|e| to_decode_err(SymphoniaError::IoError(e)))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(to_decode_err)?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| Error::NoAudioTrack {
                path: path.to_path_buf(),
            })?;
        let track_id = track.id;

        let audio_params = match &track.codec_params {
            Some(CodecParameters::Audio(params)) => params.clone(),
            _ => {
                return Err(Error::NoAudioTrack {
                    path: path.to_path_buf(),
                });
            }
        };
        let sample_rate = audio_params.sample_rate.unwrap_or(44_100);
        let channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count() as u16)
            .unwrap_or(2);

        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(to_decode_err)?;

        Ok(Self {
            path: path.to_path_buf(),
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            scratch: Vec::new(),
        })
    }

    /// Decodes the next packet belonging to this track, returning
    /// interleaved f32 samples, or `None` once the stream is exhausted.
    /// Packets that fail to decode are logged and skipped rather than
    /// aborting the whole track — a single corrupt frame shouldn't kill
    /// playback of the rest of the album.
    pub fn next_chunk(&mut self) -> Result<Option<&mut [f32]>> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(e) => {
                    return Err(Error::Decode {
                        path: self.path.clone(),
                        source: e,
                    });
                }
            };
            if packet.track_id != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    self.scratch.clear();
                    decoded.copy_to_vec_interleaved(&mut self.scratch);
                    return Ok(Some(&mut self.scratch));
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    tracing::warn!(path = %self.path.display(), %msg, "skipping undecodable packet");
                    continue;
                }
                Err(e) => {
                    return Err(Error::Decode {
                        path: self.path.clone(),
                        source: e,
                    });
                }
            }
        }
    }
}
