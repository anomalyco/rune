//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` audio decoder, container
//! prober, and Ogg/EBML demuxer.
//!
//! # Capabilities
//!
//! - **Format probing ([`probe`]):** Magic-byte detection for `WAV`/`RF64`, `AIFF`/`AIFC`, native
//!   `FLAC`, `Ogg`, `EBML` (Matroska/WebM), `MP3` (`ID3` or raw MPEG Layer III frame sync), and
//!   ISO BMFF `MP4`/`M4A` (`ftyp`).
//! - **AIFF / AIFF-C ([`aiff`]):** IFF `FORM`/`AIFF` and `AIFC` (`NONE`, `twos`, `sowt`) signed
//!   8/16/24/32-bit PCM, `fl32`/`FL32` 32-bit IEEE 754 float, and 80-bit IEEE 754 extended sample
//!   rates, decoded directly to interleaved `f32` in `[-1.0, 1.0]`.
//! - **EBML / Matroska / WebM ([`ebml`]):** Read-only audio demuxer (`Info`, `Tracks`, `Cluster`,
//!   `SimpleBlock`, and `BlockGroup`/`Block`) with none, Xiph, fixed-size, and EBML lacing.
//! - **WAV / RF64 ([`wav`]):** RIFF `WAVE` and EBU Tech 3306 `RF64` (`ds64`), unsigned 8-bit and
//!   signed 16/24/32-bit PCM, 32/64-bit IEEE 754 float, ITU-T G.711 A-law and µ-law,
//!   `WAVE_FORMAT_EXTENSIBLE`, odd-length chunk pad skipping, and out-of-order `data`/`fmt ` chunks,
//!   decoded directly to interleaved `f32` in `[-1.0, 1.0]`.
//! - **FLAC ([`flac`]):** Native RFC 9639 decoding (`fLaC` magic, `STREAMINFO`, metadata block
//!   skipping, UTF-8 coded frame/sample numbers, CRC-8/CRC-16 checks, `CONSTANT`/`VERBATIM`/
//!   `FIXED` 0–4/`LPC` 1–32 subframes, Rice & Rice2 residual coding, wasted bits, and
//!   `INDEPENDENT`/`LEFT_SIDE`/`RIGHT_SIDE`/`MID_SIDE` stereo decorrelation) in overflow-safe
//!   64-bit integer arithmetic.
//! - **Ogg ([`ogg`]):** RFC 3533 page framing with unreflected `0x04C1_1DB7` CRC-32 verification,
//!   multi-segment and multi-page packet reassembly across single, chained, and multiplexed
//!   streams, and stream identification for Opus, Vorbis, and FLAC-in-Ogg.
//! - **Bounded allocation ([`DecodeLimits`]):** Every decoding and buffering entrypoint checks
//!   `max_frames`, `max_channels`, `max_sample_rate`, and `max_bytes` before allocating via
//!   fallible `try_reserve_exact` reservations (with geometric growth clamped to `max_bytes`).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod aiff;
pub mod ebml;
pub mod error;
pub mod flac;
pub mod ogg;
pub mod probe;
pub mod wav;

pub use aiff::AiffEncoding;
pub use aiff::AiffInfo;
pub use aiff::decode_aiff;
pub use aiff::decode_aiff_into;
pub use aiff::decode_aiff_with_limits;
pub use aiff::parse_extended_f80;
pub use aiff::probe_aiff;
pub use ebml::DEFAULT_TIMESTAMP_SCALE;
pub use ebml::EBML_MAGIC;
pub use ebml::EbmlCodec;
pub use ebml::EbmlInfo;
pub use ebml::EbmlPacket;
pub use ebml::EbmlReader;
pub use ebml::EbmlTrack;
pub use ebml::MAX_EBML_DEPTH;
pub use ebml::MAX_EBML_LACED_FRAMES;
pub use ebml::MAX_EBML_TRACKS;
pub use ebml::parse_xiph_laced_headers;
pub use ebml::probe_ebml;
pub use ebml::probe_ebml_with_limits;
pub use error::AudioError;
pub use error::DEFAULT_MAX_BYTES;
pub use error::DEFAULT_MAX_CHANNELS;
pub use error::DEFAULT_MAX_FRAMES;
pub use error::DEFAULT_MAX_SAMPLE_RATE;
pub use error::DecodeLimits;
pub use error::try_reserve_exact;
pub use flac::FlacStreamInfo;
pub use flac::decode_flac;
pub use flac::decode_flac_into;
pub use flac::decode_flac_with_limits;
pub use flac::probe_flac;
pub use ogg::OggCodec;
pub use ogg::OggPacket;
pub use ogg::OggPacketReader;
pub use ogg::OggPage;
pub use ogg::OggPageIter;
pub use ogg::OggStreamInfo;
pub use ogg::OpusHead;
pub use ogg::VorbisHead;
pub use ogg::crc32 as ogg_crc32;
pub use ogg::identify_packet;
pub use ogg::parse_opus_head;
pub use ogg::parse_page;
pub use ogg::parse_vorbis_head;
pub use ogg::probe_ogg;
pub use ogg::probe_ogg_with_limits;
pub use probe::AudioFormat;
pub use probe::probe;
pub use wav::WavEncoding;
pub use wav::WavInfo;
pub use wav::decode_wav;
pub use wav::decode_wav_into;
pub use wav::decode_wav_with_limits;
pub use wav::probe_wav;

use alloc::vec::Vec;
use core::time::Duration;

/// Format-neutral metadata for a probed or decoded audio stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AudioInfo {
    /// Detected container or codec format.
    pub format: AudioFormat,
    /// Sample rate in hertz.
    pub sample_rate: u32,
    /// Number of interleaved audio channels.
    pub channels: u16,
    /// Source bit depth per sample, when defined by the stream.
    pub bits_per_sample: Option<u16>,
    /// Total decoded PCM frames, when known without scanning the entire stream.
    pub total_frames: Option<u64>,
}

impl AudioInfo {
    /// Returns the total interleaved sample count (`total_frames * channels`), if known and within
    /// `u64`.
    #[inline]
    pub const fn total_samples(&self) -> Option<u64> {
        let Some(frames) = self.total_frames else {
            return None;
        };
        frames.checked_mul(self.channels as u64)
    }

    /// Returns the playback duration derived from `total_frames` and `sample_rate`, if known.
    #[inline]
    pub const fn duration(&self) -> Option<Duration> {
        let Some(frames) = self.total_frames else {
            return None;
        };
        if self.sample_rate == 0 {
            return None;
        }
        let total_ns = (frames as u128) * 1_000_000_000 / (self.sample_rate as u128);
        let secs = total_ns / 1_000_000_000;
        if secs > u64::MAX as u128 {
            return None;
        }
        let nanos = (total_ns % 1_000_000_000) as u32;
        Some(Duration::new(secs as u64, nanos))
    }
}

/// Decoded interleaved `f32` PCM audio normalized to `[-1.0, 1.0]`.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAudio {
    /// Stream metadata describing `samples`.
    pub info: AudioInfo,
    /// Interleaved `f32` PCM samples in `[-1.0, 1.0]` (`frame_count * channels`).
    pub samples: Vec<f32>,
}

impl DecodedAudio {
    /// Returns the stream sample rate in hertz.
    #[inline]
    pub const fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }

    /// Returns the interleaved channel count.
    #[inline]
    pub const fn channels(&self) -> u16 {
        self.info.channels
    }

    /// Returns the number of complete interleaved PCM frames in [`Self::samples`].
    #[inline]
    pub fn frame_count(&self) -> usize {
        let channels = usize::from(self.info.channels);
        if channels == 0 {
            0
        } else {
            self.samples.len() / channels
        }
    }

    /// Returns the decoded interleaved `f32` samples as a slice.
    #[inline]
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }
}

/// Probes container metadata for WAV/RF64, AIFF/AIFF-C, FLAC, Ogg (Opus, Vorbis, FLAC), and
/// EBML (Matroska/WebM) streams without decoding sample frames.
pub fn probe_info(bytes: &[u8]) -> Result<AudioInfo, AudioError> {
    match probe(bytes) {
        AudioFormat::Wav => Ok(wav::probe_wav(bytes)?.to_audio_info()),
        AudioFormat::Aiff => Ok(aiff::probe_aiff(bytes)?.to_audio_info()),
        AudioFormat::Flac => Ok(flac::probe_flac(bytes)?.to_audio_info()),
        AudioFormat::Ogg => {
            let ogg = ogg::probe_ogg(bytes)?;
            let sample_rate = ogg.sample_rate.ok_or(AudioError::UnsupportedFormat)?;
            let channels = ogg.channels.ok_or(AudioError::UnsupportedFormat)?;
            let total_frames = ogg
                .flac
                .and_then(|f| (f.total_samples != 0).then_some(f.total_samples));
            Ok(AudioInfo {
                format: AudioFormat::Ogg,
                sample_rate,
                channels,
                bits_per_sample: ogg.bits_per_sample,
                total_frames,
            })
        }
        AudioFormat::Ebml => {
            let ebml = ebml::probe_ebml(bytes)?;
            let track = ebml.default_track().ok_or(AudioError::MissingData)?;
            Ok(AudioInfo {
                format: AudioFormat::Ebml,
                sample_rate: track.sample_rate,
                channels: track.channels,
                bits_per_sample: track.bit_depth,
                total_frames: None,
            })
        }
        AudioFormat::Mp3 | AudioFormat::Mp4 | AudioFormat::Unknown => {
            Err(AudioError::UnsupportedFormat)
        }
    }
}

/// Detects the format and decodes WAV/RF64, AIFF/AIFF-C, or native FLAC audio to interleaved `f32`
/// samples in `[-1.0, 1.0]` using [`DecodeLimits::default`].
pub fn decode(bytes: &[u8]) -> Result<DecodedAudio, AudioError> {
    decode_with_limits(bytes, &DecodeLimits::default())
}

/// Detects the format and decodes WAV/RF64, AIFF/AIFF-C, or native FLAC audio while enforcing
/// `limits`.
pub fn decode_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedAudio, AudioError> {
    let mut samples = Vec::new();
    let info = decode_into(bytes, limits, &mut samples)?;
    Ok(DecodedAudio { info, samples })
}

/// Detects the format and decodes WAV/RF64, AIFF/AIFF-C, or native FLAC audio into `out`,
/// clearing any previous contents and reusing capacity when sufficient.
pub fn decode_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<AudioInfo, AudioError> {
    match probe(bytes) {
        AudioFormat::Wav => Ok(wav::decode_wav_into(bytes, limits, out)?.to_audio_info()),
        AudioFormat::Aiff => Ok(aiff::decode_aiff_into(bytes, limits, out)?.to_audio_info()),
        AudioFormat::Flac => {
            let flac_info = flac::decode_flac_into(bytes, limits, out)?;
            let mut info = flac_info.to_audio_info();
            info.total_frames = Some((out.len() / usize::from(flac_info.channels)) as u64);
            Ok(info)
        }
        AudioFormat::Ebml
        | AudioFormat::Ogg
        | AudioFormat::Mp3
        | AudioFormat::Mp4
        | AudioFormat::Unknown => Err(AudioError::UnsupportedFormat),
    }
}
