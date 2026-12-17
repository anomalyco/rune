//! Audio clip decoding and automatic container priming/padding trimming.
//!
//! - Uncompressed `RIFF`/`WAVE` (`u8`, `i16`, `i24`, `i32` PCM, `f32`/`f64` IEEE float, and
//!   `WAVE_FORMAT_EXTENSIBLE`) is decoded unconditionally in pure Rust with zero external crates.
//! - With the opt-in `audio-decode` feature, compressed containers (MP3, AAC-LC/ADTS, MP4/M4A,
//!   Ogg Vorbis/Opus/FLAC, WebM/Matroska, FLAC, and AIFF) are decoded in pure Rust via
//!   `rune-audio` with automatic container gapless trimming when [`AudioTrim::Auto`] is selected;
//!   unsupported codecs (such as ALAC and HE-AAC) fall back to the host OS decoder on Apple
//!   (`ExtAudioFile`) and Windows (`IMFSourceReader`, when `windows-media` is enabled).
//! - With only `ogg-audio` enabled, compressed decoding is restricted to Ogg and WebM/Matroska
//!   containers via `rune-audio`.

use super::{AudioClipError, AudioTrim, MAX_CLIP_SAMPLES};
use crate::audio::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};

pub(crate) struct DecodedPcm {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) samples: Vec<f32>,
    pub(crate) trimmed_leading_frames: u64,
    pub(crate) trimmed_trailing_frames: u64,
}

/// Top-level byte decoder shared by [`AudioClip::decode`](super::AudioClip::decode) and
/// [`AudioClip::from_file`](super::AudioClip::from_file).
pub(crate) fn decode_bytes(
    bytes: Vec<u8>,
    extension: Option<&str>,
    trim: AudioTrim,
) -> Result<DecodedPcm, AudioClipError> {
    if is_wav(&bytes) {
        return decode_wav(&bytes);
    }
    #[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
    {
        decode_compressed(&bytes, extension, trim)
    }
    #[cfg(not(any(feature = "audio-decode", feature = "ogg-audio")))]
    {
        let _ = (extension, trim);
        Err(AudioClipError::Unsupported(
            "compressed audio decoding requires the `audio-decode` (or `ogg-audio`) feature; \
             uncompressed WAV and raw PCM are always supported"
                .into(),
        ))
    }
}

pub(crate) fn is_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

#[derive(Clone, Copy)]
enum WavEncoding {
    Pcm,
    Float,
}

#[derive(Clone, Copy)]
struct WavFmt {
    encoding: WavEncoding,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    block_align: u16,
}

/// Decodes a `RIFF`/`WAVE` stream directly into interleaved `f32` PCM samples.
pub(crate) fn decode_wav(bytes: &[u8]) -> Result<DecodedPcm, AudioClipError> {
    if !is_wav(bytes) {
        return Err(AudioClipError::Decode("not a RIFF/WAVE file".into()));
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let end = riff_size.saturating_add(8).min(bytes.len());
    let mut pos = 12usize;
    let mut fmt: Option<WavFmt> = None;
    let mut data: Option<&[u8]> = None;

    while pos.saturating_add(8) <= end {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let (payload_end, pad) = if id == b"data" {
            // Unfinalized recordings and streaming WAV writers (`0xFFFF_FFFF`) can declare a
            // `data` chunk larger than EOF; clamp without overflowing 32-bit `usize` and decode
            // all complete frames present.
            let readable = size.min(bytes.len().saturating_sub(payload_start));
            (payload_start + readable, readable & 1)
        } else {
            let Some(payload_end) = payload_start.checked_add(size) else {
                return Err(AudioClipError::Decode("WAV chunk size overflow".into()));
            };
            if payload_end > bytes.len() {
                return Err(AudioClipError::Decode("truncated WAV chunk".into()));
            }
            (payload_end, size & 1)
        };
        let payload = &bytes[payload_start..payload_end];
        if id == b"fmt " {
            fmt = Some(parse_wav_fmt(payload)?);
        } else if id == b"data" {
            data = Some(payload);
            if fmt.is_some() {
                break;
            }
        }
        // RIFF chunks are padded to an even byte boundary.
        pos = payload_end.saturating_add(pad);
    }

    let fmt = fmt.ok_or_else(|| AudioClipError::Decode("WAV missing `fmt ` chunk".into()))?;
    let data = data.ok_or_else(|| AudioClipError::Decode("WAV missing `data` chunk".into()))?;

    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&fmt.sample_rate) {
        return Err(AudioClipError::InvalidFormat(format!(
            "WAV sample rate {} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}",
            fmt.sample_rate
        )));
    }
    if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&fmt.channels) {
        return Err(AudioClipError::InvalidFormat(format!(
            "WAV channel count {} outside {MIN_CHANNELS}..={MAX_CHANNELS}",
            fmt.channels
        )));
    }

    let bytes_per_sample = usize::from(fmt.bits_per_sample / 8);
    let expected_align = bytes_per_sample.saturating_mul(usize::from(fmt.channels));
    if bytes_per_sample == 0
        || !fmt.bits_per_sample.is_multiple_of(8)
        || usize::from(fmt.block_align) < expected_align
    {
        return Err(AudioClipError::Decode(format!(
            "invalid WAV block alignment {} for {} channels x {}-bit",
            fmt.block_align, fmt.channels, fmt.bits_per_sample
        )));
    }
    let stride = usize::from(fmt.block_align);
    let frame_count = data.len() / stride;
    if frame_count == 0 {
        return Err(AudioClipError::Decode("WAV `data` chunk contains zero frames".into()));
    }
    let total_samples = frame_count
        .checked_mul(usize::from(fmt.channels))
        .ok_or_else(|| AudioClipError::TooLarge("WAV sample count overflow".into()))?;
    if total_samples > MAX_CLIP_SAMPLES {
        return Err(AudioClipError::TooLarge(format!(
            "WAV has {total_samples} samples, exceeding cap of {MAX_CLIP_SAMPLES} (256 MiB)"
        )));
    }

    let mut samples = Vec::with_capacity(total_samples);
    let ch = usize::from(fmt.channels);
    for frame in data.chunks_exact(stride).take(frame_count) {
        for c in 0..ch {
            let off = c * bytes_per_sample;
            let sample = match (fmt.encoding, fmt.bits_per_sample) {
                (WavEncoding::Pcm, 8) => (f32::from(frame[off]) - 128.0) / 128.0,
                (WavEncoding::Pcm, 16) => {
                    let v = i16::from_le_bytes([frame[off], frame[off + 1]]);
                    f32::from(v) / 32_768.0
                }
                (WavEncoding::Pcm, 24) => {
                    let raw = i32::from_le_bytes([0, frame[off], frame[off + 1], frame[off + 2]]);
                    ((raw >> 8) as f32) / 8_388_608.0
                }
                (WavEncoding::Pcm, 32) => {
                    let v = i32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    (f64::from(v) / 2_147_483_648.0) as f32
                }
                (WavEncoding::Float, 32) => {
                    let v = f32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    if v.is_finite() { v } else { 0.0 }
                }
                (WavEncoding::Float, 64) => {
                    let v = f64::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                        frame[off + 4],
                        frame[off + 5],
                        frame[off + 6],
                        frame[off + 7],
                    ]) as f32;
                    if v.is_finite() { v } else { 0.0 }
                }
                _ => return Err(wav_bit_depth_err_cold(fmt.bits_per_sample)),
            };
            samples.push(sample);
        }
    }

    Ok(DecodedPcm {
        sample_rate: fmt.sample_rate,
        channels: fmt.channels,
        samples,
        trimmed_leading_frames: 0,
        trimmed_trailing_frames: 0,
    })
}

fn parse_wav_fmt(payload: &[u8]) -> Result<WavFmt, AudioClipError> {
    if payload.len() < 16 {
        return Err(AudioClipError::Decode("WAV `fmt ` chunk shorter than 16 bytes".into()));
    }
    let tag = u16::from_le_bytes([payload[0], payload[1]]);
    let channels = u16::from_le_bytes([payload[2], payload[3]]);
    let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let block_align = u16::from_le_bytes([payload[12], payload[13]]);
    let bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);
    let encoding = match tag {
        WAVE_FORMAT_PCM => WavEncoding::Pcm,
        WAVE_FORMAT_IEEE_FLOAT => WavEncoding::Float,
        WAVE_FORMAT_EXTENSIBLE => {
            if payload.len() < 40 {
                return Err(AudioClipError::Decode(
                    "WAV `WAVE_FORMAT_EXTENSIBLE` chunk shorter than 40 bytes".into(),
                ));
            }
            let sub = &payload[24..40];
            if sub == SUBTYPE_PCM {
                WavEncoding::Pcm
            } else if sub == SUBTYPE_IEEE_FLOAT {
                WavEncoding::Float
            } else {
                return Err(AudioClipError::Unsupported(
                    "unsupported `WAVE_FORMAT_EXTENSIBLE` subformat".into(),
                ));
            }
        }
        other => {
            return Err(AudioClipError::Unsupported(format!(
                "unsupported WAV format tag 0x{other:04x}"
            )));
        }
    };
    let supported_bits = match encoding {
        WavEncoding::Pcm => matches!(bits_per_sample, 8 | 16 | 24 | 32),
        WavEncoding::Float => matches!(bits_per_sample, 32 | 64),
    };
    if !supported_bits {
        return Err(wav_bit_depth_err_cold(bits_per_sample));
    }
    Ok(WavFmt { encoding, channels, sample_rate, bits_per_sample, block_align })
}

/// Outlined so the per-sample WAV conversion loop carries no formatting machinery.
#[cold]
#[inline(never)]
fn wav_bit_depth_err_cold(bits_per_sample: u16) -> AudioClipError {
    AudioClipError::Unsupported(format!("unsupported WAV bit depth {bits_per_sample}"))
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
fn decode_compressed(
    bytes: &[u8],
    extension: Option<&str>,
    trim: AudioTrim,
) -> Result<DecodedPcm, AudioClipError> {
    #[cfg(not(feature = "audio-decode"))]
    {
        let _ = extension;
        if !matches!(
            rune_audio::probe(bytes),
            rune_audio::AudioFormat::Ogg | rune_audio::AudioFormat::Ebml
        ) {
            return Err(AudioClipError::Unsupported(
                "compressed audio format requires the `audio-decode` feature; \
                 `ogg-audio` only enables Ogg and WebM/Matroska"
                    .into(),
            ));
        }
    }

    let limits = rune_audio::DecodeLimits {
        max_frames: MAX_CLIP_SAMPLES as u64,
        max_channels: MAX_CHANNELS,
        max_sample_rate: MAX_SAMPLE_RATE,
        max_bytes: MAX_CLIP_SAMPLES.saturating_mul(std::mem::size_of::<f32>()),
    };

    let options = rune_audio::DecodeOptions {
        limits,
        apply_trim: trim == AudioTrim::Auto,
        skip_corrupt_packets: true,
    };
    let trimmed = match rune_audio::decode_with_options(bytes, &options) {
        Ok(trimmed) => trimmed,
        Err(err) => {
            #[cfg(feature = "audio-decode")]
            if err == rune_audio::AudioError::UnsupportedFormat
                && let Some(native) = super::native_decode::decode_native(bytes, extension)
            {
                return match native {
                    // `ExtAudioFile` (Apple) and `IMFSourceReader` (Windows) handle container
                    // edit lists internally, so keep their decoded PCM without double-trimming.
                    Ok(pcm) => Ok(DecodedPcm {
                        sample_rate: pcm.sample_rate,
                        channels: pcm.channels,
                        samples: pcm.samples,
                        trimmed_leading_frames: 0,
                        trimmed_trailing_frames: 0,
                    }),
                    Err(msg) => Err(map_native_err(msg)),
                };
            }
            return Err(map_audio_err(err));
        }
    };

    let format = trimmed.audio.info.format;
    let sample_rate = trimmed.audio.sample_rate();
    let channels = trimmed.audio.channels();
    let mut samples = trimmed.audio.samples;
    if samples.is_empty() || channels == 0 || sample_rate == 0 {
        return Err(AudioClipError::Decode("no audio frames decoded".into()));
    }
    if channels >= 3
        && let Some(order) = codec_channel_order(format, bytes, &limits)
    {
        reorder_to_smpte(&mut samples, usize::from(channels), order);
    }
    sanitize_and_clamp_pcm(&mut samples);

    Ok(DecodedPcm {
        sample_rate,
        channels,
        samples,
        trimmed_leading_frames: trimmed.leading_trimmed,
        trimmed_trailing_frames: trimmed.trailing_trimmed,
    })
}

/// Native codec channel ordering that differs from canonical SMPTE/WAVE order above stereo.
#[cfg(any(feature = "audio-decode", feature = "ogg-audio", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodecChannelOrder {
    /// Vorbis I §4.3.9 channel ordering (e.g. 5.1 is `FL, FC, FR, BL, BR, LFE`).
    Vorbis,
    /// ISO/IEC 14496-3 Table 1.19 AAC element ordering (e.g. 5.1 is `FC, FL, FR, BL, BR, LFE`).
    Aac,
}

/// Reorders interleaved PCM frames in place from `layout` into SMPTE/WAVE order.
///
/// Mono, stereo, 4-channel Vorbis quad, and other channel counts are left untouched.
#[cfg(any(feature = "audio-decode", feature = "ogg-audio", test))]
pub(crate) fn reorder_to_smpte(samples: &mut [f32], channels: usize, layout: CodecChannelOrder) {
    let map: &[usize] = match (layout, channels) {
        (CodecChannelOrder::Vorbis, 3) => &[0, 2, 1],
        (CodecChannelOrder::Vorbis, 5) => &[0, 2, 1, 3, 4],
        (CodecChannelOrder::Vorbis, 6) => &[0, 2, 1, 5, 3, 4],
        (CodecChannelOrder::Vorbis, 7) => &[0, 2, 1, 6, 5, 3, 4],
        (CodecChannelOrder::Vorbis, 8) => &[0, 2, 1, 7, 5, 6, 3, 4],
        (CodecChannelOrder::Aac, 3) => &[1, 2, 0],
        (CodecChannelOrder::Aac, 4) => &[1, 2, 0, 3],
        (CodecChannelOrder::Aac, 5) => &[1, 2, 0, 3, 4],
        (CodecChannelOrder::Aac, 6) => &[1, 2, 0, 5, 3, 4],
        (CodecChannelOrder::Aac, 8) => &[1, 2, 0, 7, 5, 6, 3, 4],
        _ => return,
    };
    let mut tmp = [0.0f32; 8];
    for frame in samples.chunks_exact_mut(channels) {
        tmp[..channels].copy_from_slice(frame);
        for (dst, &src) in map.iter().enumerate() {
            frame[dst] = tmp[src];
        }
    }
}

/// Replaces non-finite samples with `0.0` and clamps finite samples into `[-1.0, 1.0]`.
#[cfg(any(feature = "audio-decode", feature = "ogg-audio", test))]
pub(crate) fn sanitize_and_clamp_pcm(samples: &mut [f32]) {
    for sample in samples {
        *sample = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
    }
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
fn codec_channel_order(
    format: rune_audio::AudioFormat,
    bytes: &[u8],
    limits: &rune_audio::DecodeLimits,
) -> Option<CodecChannelOrder> {
    use rune_audio::{AudioFormat, EbmlCodec, Mp4Codec, OggCodec};
    match format {
        AudioFormat::Ogg => {
            let info = rune_audio::probe_ogg_with_limits(bytes, limits).ok()?;
            (info.codec == OggCodec::Vorbis).then_some(CodecChannelOrder::Vorbis)
        }
        AudioFormat::Ebml => {
            let info = rune_audio::probe_ebml_with_limits(bytes, limits).ok()?;
            (info.default_track()?.codec == EbmlCodec::Vorbis).then_some(CodecChannelOrder::Vorbis)
        }
        AudioFormat::Aac => Some(CodecChannelOrder::Aac),
        AudioFormat::Mp4 => {
            let info = rune_audio::probe_mp4(bytes).ok()?;
            matches!(info.codec, Mp4Codec::Aac { .. }).then_some(CodecChannelOrder::Aac)
        }
        AudioFormat::Wav
        | AudioFormat::Aiff
        | AudioFormat::Flac
        | AudioFormat::Mp3
        | AudioFormat::Unknown => None,
    }
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
#[cold]
#[inline(never)]
fn map_audio_err(err: rune_audio::AudioError) -> AudioClipError {
    use rune_audio::AudioError;
    match err {
        AudioError::SampleRateExceeded { .. } | AudioError::ChannelsExceeded { .. } => {
            AudioClipError::InvalidFormat(err.to_string())
        }
        AudioError::FramesExceeded { .. }
        | AudioError::MemoryLimitExceeded { .. }
        | AudioError::OutOfMemory => AudioClipError::TooLarge(err.to_string()),
        AudioError::UnsupportedFormat => AudioClipError::Unsupported(err.to_string()),
        AudioError::UnexpectedEof
        | AudioError::InvalidSignature
        | AudioError::InvalidHeader
        | AudioError::InvalidChunk
        | AudioError::InvalidData
        | AudioError::MissingData
        | AudioError::ChecksumMismatch => AudioClipError::Decode(err.to_string()),
    }
}

#[cfg(feature = "audio-decode")]
#[cold]
#[inline(never)]
fn map_native_err(msg: String) -> AudioClipError {
    if msg == "exceeds 256 MiB cap" || msg == "OOM" {
        AudioClipError::TooLarge(msg)
    } else if msg == "invalid audio format" {
        AudioClipError::InvalidFormat(msg)
    } else {
        AudioClipError::Decode(msg)
    }
}
