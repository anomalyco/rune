//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` audio decoder and container
//! demuxer.
//!
//! # Capabilities
//!
//! - **Format probing ([`probe`]):** Magic-byte detection for `WAV`/`RF64`, `AIFF`/`AIFC`, native
//!   `FLAC`, `Ogg`, `EBML` (Matroska/WebM), `MP3` (`ID3` or raw MPEG Layer III frame sync),
//!   ISO BMFF `MP4`/`M4A` (`ftyp`), and ADTS `AAC`.
//! - **WAV / RF64 ([`wav`]):** RIFF `WAVE` and EBU Tech 3306 `RF64` (`ds64`), unsigned 8-bit and
//!   signed 16/24/32-bit PCM, 32/64-bit IEEE 754 float, ITU-T G.711 A-law and µ-law, and
//!   `WAVE_FORMAT_EXTENSIBLE`, decoded directly to interleaved `f32` in `[-1.0, 1.0]`.
//! - **AIFF / AIFF-C ([`aiff`]):** IFF `FORM`/`AIFF` and `AIFC` (`NONE`, `twos`, `sowt`) signed
//!   8/16/24/32-bit PCM, `fl32`/`FL32` 32-bit IEEE 754 float, and 80-bit extended sample rates.
//! - **FLAC ([`flac`]):** Native RFC 9639 streams (`fLaC`) plus packet-level frame decoding for
//!   Ogg-FLAC, Matroska `A_FLAC`, and ISO BMFF `fLaC`/`dfLa`.
//! - **Ogg ([`ogg`]):** RFC 3533 page framing with CRC-32 verification, multi-page packet
//!   reassembly, and Opus, Vorbis, and FLAC stream identification.
//! - **EBML / Matroska / WebM ([`ebml`]):** Read-only audio demuxer with none, Xiph, fixed-size,
//!   and EBML lacing, plus `A_PCM/INT/LIT` and `A_PCM/FLOAT/IEEE` packet decoding.
//! - **MP4 / M4A ([`mp4`]):** ISO BMFF audio demuxer (`mp4a`/`esds`, `Opus`/`dOps`, `fLaC`/`dfLa`,
//!   `alac`, `elst`, and `iTunSMPB` gapless trim metadata).
//! - **AAC-LC / ADTS ([`aac`]):** MPEG-4 AAC-LC (`audioObjectType == 2`, accepting `0x2b7`
//!   SBR-absent sync extensions) and 7/9-byte ADTS framing.
//! - **MP3 ([`mp3`]):** MPEG-1/2/2.5 Layer III decoder with ID3v2/ID3v1 skipping and `Xing` /
//!   `Info` / LAME / `VBRI` gapless metadata (including the 529-sample Layer III decoder delay).
//! - **Vorbis I ([`vorbis`]):** Full Vorbis I decoder (Floor 1, Residue 0/1/2, polar coupling).
//! - **Opus ([`opus`]):** RFC 6716 SILK, CELT, and Hybrid decoder with 5 ms redundant transition
//!   crossfading, `OpusHead` and `dOps` parsing, and `pre_skip` / `output_gain` handling.
//! - **Bounded allocation ([`DecodeLimits`]):** Every decoding and buffering entrypoint checks
//!   `max_frames`, `max_channels`, `max_sample_rate`, and `max_bytes` before allocating via
//!   fallible `try_reserve_exact` reservations (with geometric growth clamped to `max_bytes`).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod aac;
pub mod aiff;
mod container;
pub mod ebml;
pub mod error;
pub mod flac;
pub mod mp3;
pub mod mp4;
pub mod ogg;
pub mod opus;
pub mod probe;
pub mod stream;
pub mod vorbis;
pub mod wav;

pub use aac::AacDecoder;
pub use aac::AacError;
pub use aac::AdtsFrame;
pub use aac::AdtsFrameIter;
pub use aac::AdtsHeader;
pub use aac::AudioSpecificConfig;
pub use aac::find_adts_sync;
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
pub use ebml::decode_pcm_packet;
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
pub use flac::decode_flac_frame;
pub use flac::decode_flac_into;
pub use flac::decode_flac_packets;
pub use flac::decode_flac_with_limits;
pub use flac::probe_flac;
pub use mp3::ChannelMode;
pub use mp3::LAYER3_DECODER_DELAY;
pub use mp3::Mp3Decoder;
pub use mp3::Mp3Error;
pub use mp3::Mp3Gapless;
pub use mp3::Mp3Info;
pub use mp3::Mp3Limits;
pub use mp3::MpegVersion;
pub use mp3::decode_mp3_into;
pub use mp3::probe_mp3;
pub use mp4::Mp4AudioInfo;
pub use mp4::Mp4AudioReader;
pub use mp4::Mp4Codec;
pub use mp4::Mp4Error;
pub use mp4::Mp4Sample;
pub use mp4::Mp4Trim;
pub use mp4::probe_mp4;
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
pub use opus::CeltDecoder;
pub use opus::CeltError;
pub use opus::FramePacking;
pub use opus::OpusBandwidth;
pub use opus::OpusDecoder;
pub use opus::OpusError;
pub use opus::OpusFrameSize;
pub use opus::OpusMode;
pub use opus::OpusPacket;
pub use opus::RangeDecoder;
pub use opus::SilkBandwidth;
pub use opus::SilkDecoder;
pub use opus::SilkError;
pub use opus::SilkFrameInfo;
pub use opus::Toc;
pub use opus::parse_packet as parse_opus_packet;
pub use probe::AudioFormat;
pub use probe::probe;
pub use stream::AudioSource;
pub use stream::StreamDecoder;
pub use stream::StreamError;
pub use vorbis::VorbisDecoder;
pub use vorbis::VorbisError;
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

/// Decoded interleaved `f32` PCM audio.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAudio {
    /// Stream metadata describing `samples`.
    pub info: AudioInfo,
    /// Interleaved `f32` PCM samples (`frame_count * channels`).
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

/// Decoded interleaved `f32` PCM audio paired with gapless container trim counts.
#[derive(Clone, Debug, PartialEq)]
pub struct TrimmedAudio {
    /// Decoded audio after removing leading priming delay and trailing encoder padding.
    pub audio: DecodedAudio,
    /// Leading priming/encoder-delay frames discarded from the start of the stream.
    pub leading_trimmed: u64,
    /// Trailing encoder-padding frames discarded from the end of the stream.
    pub trailing_trimmed: u64,
}

/// Options controlling [`decode_with_options`] and [`decode_with_options_into`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Resource limits enforced before allocating decoded sample or packet buffers.
    pub limits: DecodeLimits,
    /// Whether to strip container-level leading priming delay and trailing encoder padding.
    pub apply_trim: bool,
    /// Whether to skip individual corrupt framed audio packets or frames (and, for MP3 and ADTS
    /// AAC only, treat a truncated trailing frame as end-of-stream once at least one audio frame
    /// has decoded) while still failing on container/header errors, truncated EOF in zero-frame
    /// streams and all other formats (including native FLAC and container formats), resource
    /// limits, out-of-memory, and [`AudioError::UnsupportedFormat`].
    pub skip_corrupt_packets: bool,
}

/// Probes container metadata for WAV/RF64, AIFF/AIFF-C, FLAC, Ogg, EBML, MP3, ADTS AAC-LC, and
/// MP4/M4A streams without decoding sample frames.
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
        AudioFormat::Mp3 => container::probe_mp3_info(bytes),
        AudioFormat::Aac => container::probe_aac_info(bytes),
        AudioFormat::Mp4 => container::probe_mp4_info(bytes),
        AudioFormat::Unknown => Err(AudioError::UnsupportedFormat),
    }
}

/// Detects the format and decodes any supported audio stream without applying container gapless
/// trimming, using [`DecodeLimits::default`].
pub fn decode(bytes: &[u8]) -> Result<DecodedAudio, AudioError> {
    decode_with_limits(bytes, &DecodeLimits::default())
}

/// Detects the format and decodes any supported audio stream without applying container gapless
/// trimming, enforcing `limits`.
pub fn decode_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedAudio, AudioError> {
    let mut samples = Vec::new();
    let info = decode_into(bytes, limits, &mut samples)?;
    Ok(DecodedAudio { info, samples })
}

/// Detects the format and decodes any supported audio stream into `out` without applying container
/// gapless trimming, clearing any previous contents and reusing capacity when sufficient.
pub fn decode_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<AudioInfo, AudioError> {
    let (info, _, _) = container::decode_container(probe(bytes), bytes, limits, false, false, out)?;
    Ok(info)
}

/// Detects the format, decodes any supported audio stream, and applies container gapless trimming
/// (Ogg Opus `pre_skip` and end granule, Ogg Vorbis end granule, EBML `CodecDelay` and
/// `DiscardPadding`, MP3 LAME delay/padding with the 529-sample decoder delay, and MP4 `iTunSMPB`
/// / `elst` / Opus `dOps` `pre_skip`) using [`DecodeLimits::default`].
pub fn decode_trimmed(bytes: &[u8]) -> Result<TrimmedAudio, AudioError> {
    decode_trimmed_with_limits(bytes, &DecodeLimits::default())
}

/// Detects the format, decodes any supported audio stream with container gapless trimming, and
/// enforces `limits`.
pub fn decode_trimmed_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<TrimmedAudio, AudioError> {
    let mut samples = Vec::new();
    let (info, leading_trimmed, trailing_trimmed) =
        decode_trimmed_into(bytes, limits, &mut samples)?;
    Ok(TrimmedAudio {
        audio: DecodedAudio { info, samples },
        leading_trimmed,
        trailing_trimmed,
    })
}

/// Detects the format, decodes any supported audio stream into `out` with container gapless
/// trimming, and returns `(info, leading_trimmed, trailing_trimmed)`.
pub fn decode_trimmed_into(
    bytes: &[u8],
    limits: &DecodeLimits,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    container::decode_container(probe(bytes), bytes, limits, true, false, out)
}

/// Detects the format and decodes any supported audio stream according to `options`.
pub fn decode_with_options(
    bytes: &[u8],
    options: &DecodeOptions,
) -> Result<TrimmedAudio, AudioError> {
    let mut samples = Vec::new();
    let (info, leading_trimmed, trailing_trimmed) =
        decode_with_options_into(bytes, options, &mut samples)?;
    Ok(TrimmedAudio {
        audio: DecodedAudio { info, samples },
        leading_trimmed,
        trailing_trimmed,
    })
}

/// Detects the format and decodes any supported audio stream into `out` according to `options`,
/// returning `(info, leading_trimmed, trailing_trimmed)`.
pub fn decode_with_options_into(
    bytes: &[u8],
    options: &DecodeOptions,
    out: &mut Vec<f32>,
) -> Result<(AudioInfo, u64, u64), AudioError> {
    container::decode_container(
        probe(bytes),
        bytes,
        &options.limits,
        options.apply_trim,
        options.skip_corrupt_packets,
        out,
    )
}
