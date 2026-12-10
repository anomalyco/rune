//! Audio clip decoding and automatic container priming/padding trimming.
//!
//! - Uncompressed `RIFF`/`WAVE` (`u8`, `i16`, `i24`, `i32` PCM, `f32`/`f64` IEEE float, and
//!   `WAVE_FORMAT_EXTENSIBLE`) is decoded unconditionally in pure Rust with zero external crates.
//! - With the opt-in `audio-decode` or `ogg-audio` feature, compressed containers are decoded in pure Rust
//!   via `symphonia` (`enable_gapless: true` for MP3 LAME/Xing/Info and Ogg Vorbis) and `opuscule`
//!   (Ogg/WebM Opus with `OpusHead` `pre_skip` and Ogg end-granule trimming).
//! - For ISO BMFF (`m4a`/`mp4` AAC), `iTunSMPB` freeform tags (preferred) and single-entry audio
//!   `elst` edit lists are parsed so leading encoder priming delay and trailing padding are trimmed
//!   automatically when [`AudioTrim::Auto`] is selected.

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
        decode_symphonia(bytes, extension, trim)
    }
    #[cfg(not(any(feature = "audio-decode", feature = "ogg-audio")))]
    {
        let _ = (bytes, extension, trim);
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
        let Some(payload_end) = payload_start.checked_add(size) else {
            return Err(AudioClipError::Decode("WAV chunk size overflow".into()));
        };
        if payload_end > bytes.len() {
            return Err(AudioClipError::Decode("truncated WAV chunk".into()));
        }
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
        pos = payload_end.saturating_add(size & 1);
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

/// `{what}: {err}` decode failures, outlined off the per-packet demux/decode loops.
#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
#[cold]
#[inline(never)]
fn decode_err_cold(what: &str, err: &dyn std::fmt::Display) -> AudioClipError {
    AudioClipError::Decode(format!("{what}: {err}"))
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
use super::trim::{ContainerTrim, apply_container_trim, parse_itunsmpb, parse_mp4_raw_trim};

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
fn decode_symphonia(
    bytes: Vec<u8>,
    extension: Option<&str>,
    trim: AudioTrim,
) -> Result<DecodedPcm, AudioClipError> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{CODEC_TYPE_NULL, CODEC_TYPE_OPUS, DecoderOptions};
    use symphonia::core::errors::Error;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::{MetadataOptions, MetadataRevision, Value};
    use symphonia::core::probe::Hint;

    fn find_itunsmpb_tag(rev: &MetadataRevision) -> Option<ContainerTrim> {
        const SUFFIX: &[u8] = b":itunsmpb";
        for tag in rev.tags() {
            let key_bytes = tag.key.as_bytes();
            let matches_key = tag.key.eq_ignore_ascii_case("iTunSMPB")
                || (key_bytes.len() >= SUFFIX.len()
                    && key_bytes[key_bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX));
            if matches_key
                && let Value::String(ref s) = tag.value
                && let Some(parsed) = parse_itunsmpb(s)
            {
                return Some(parsed);
            }
        }
        None
    }

    let is_ogg = bytes.starts_with(b"OggS");
    let mp4_raw_trim = (trim == AudioTrim::Auto).then(|| parse_mp4_raw_trim(&bytes)).flatten();
    let enable_gapless = trim == AudioTrim::Auto;

    let mut hint = Hint::new();
    if let Some(ext) = extension {
        let cleaned = ext.trim().trim_start_matches('.');
        if !cleaned.is_empty() {
            hint.with_extension(cleaned);
        }
    }

    let stream = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let format_opts = FormatOptions { enable_gapless, ..Default::default() };
    let mut probed = symphonia::default::get_probe()
        .format(&hint, stream, &format_opts, &MetadataOptions::default())
        .map_err(|e| match e {
            Error::Unsupported(msg) => AudioClipError::Unsupported(msg.to_string()),
            other => AudioClipError::Decode(format!("can't probe audio container: {other}")),
        })?;

    let probed_itun =
        probed.metadata.get().and_then(|m| m.current().and_then(find_itunsmpb_tag));
    let mut format = probed.format;
    let format_itun = format.metadata().current().and_then(find_itunsmpb_tag);

    let track = format
        .default_track()
        .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL))
        .ok_or_else(|| AudioClipError::Decode("no supported audio track found".into()))?;
    let (track_id, params) = (track.id, track.codec_params.clone());

    let mut samples = Vec::<f32>::new();
    let mut sample_rate = params.sample_rate.unwrap_or(0);
    let mut channels = params.channels.map_or(0u16, |c| c.count() as u16);
    let mut trimmed_leading = 0u64;
    let mut trimmed_trailing = 0u64;

    if params.codec == CODEC_TYPE_OPUS {
        let mut opus = OpusDecoder::new(
            params.extra_data.as_deref().unwrap_or_default(),
            enable_gapless,
        )?;
        sample_rate = 48_000;
        channels = opus.channels as u16;
        loop {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(decode_err_cold("audio demux error", &e)),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let (chunk, dropped) = opus.decode(&packet.data)?;
            trimmed_leading = trimmed_leading.saturating_add(dropped as u64);
            append_samples(&mut samples, chunk)?;
        }
        // Ogg Opus ends at its last granule position, which includes `pre_skip` (RFC 7845 §4).
        if enable_gapless && is_ogg && let Some(end_granule) = params.n_frames {
            let keep_frames = end_granule.saturating_sub(opus.pre_skip as u64);
            let ch = opus.channels;
            let decoded_frames = (samples.len() / ch) as u64;
            if keep_frames > 0 && keep_frames < decoded_frames {
                trimmed_trailing = decoded_frames - keep_frames;
                samples.truncate((keep_frames as usize) * ch);
            }
        }
    } else {
        let mut decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| match e {
                Error::Unsupported(msg) => AudioClipError::Unsupported(msg.to_string()),
                other => AudioClipError::Decode(format!("can't initialize audio decoder: {other}")),
            })?;
        let mut sample_buf: Option<SampleBuffer<f32>> = None;

        loop {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(decode_err_cold("audio demux error", &e)),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let pkt_trim_start = u64::from(packet.trim_start());
            let pkt_trim_end = u64::from(packet.trim_end());
            match decoder.decode(&packet) {
                Ok(audio) => {
                    let spec = *audio.spec();
                    sample_rate = spec.rate;
                    channels = spec.channels.count() as u16;
                    if enable_gapless {
                        trimmed_leading = trimmed_leading.saturating_add(pkt_trim_start);
                        trimmed_trailing = trimmed_trailing.saturating_add(pkt_trim_end);
                    }
                    let buf = sample_buf
                        .get_or_insert_with(|| SampleBuffer::new(audio.capacity() as u64, spec));
                    if buf.capacity() < audio.capacity() * spec.channels.count() {
                        *buf = SampleBuffer::new(audio.capacity() as u64, spec);
                    }
                    buf.copy_interleaved_ref(audio);
                    append_samples(&mut samples, buf.samples())?;
                }
                // Skip damaged packets cleanly, matching `video::foreign`.
                Err(Error::DecodeError(_)) => {}
                Err(Error::ResetRequired) => decoder.reset(),
                Err(e) => return Err(decode_err_cold("audio decode error", &e)),
            }
        }

        // Apply container-level `iTunSMPB` or ISO BMFF `elst` priming/padding trim when symphonia
        // itself did not already perform packet-level gapless trimming (avoid double-trimming).
        if enable_gapless && trimmed_leading == 0 && trimmed_trailing == 0 && channels > 0 {
            let container_trim = mp4_raw_trim
                .and_then(|raw| raw.resolve(sample_rate))
                .or(format_itun)
                .or(probed_itun);
            if let Some(ct) = container_trim {
                let (lead, trail) = apply_container_trim(&mut samples, usize::from(channels), ct);
                trimmed_leading = lead;
                trimmed_trailing = trail;
            }
        }
    }

    if samples.is_empty() || channels == 0 || sample_rate == 0 {
        return Err(AudioClipError::Decode("no audio frames decoded".into()));
    }

    Ok(DecodedPcm {
        sample_rate,
        channels,
        samples,
        trimmed_leading_frames: trimmed_leading,
        trimmed_trailing_frames: trimmed_trailing,
    })
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
fn append_samples(dst: &mut Vec<f32>, src: &[f32]) -> Result<(), AudioClipError> {
    let next_len = dst
        .len()
        .checked_add(src.len())
        .ok_or_else(|| AudioClipError::TooLarge("decoded sample count overflow".into()))?;
    if next_len > MAX_CLIP_SAMPLES {
        return Err(decoded_too_large_err_cold());
    }
    dst.extend(src.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
    Ok(())
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
#[cold]
#[inline(never)]
fn decoded_too_large_err_cold() -> AudioClipError {
    AudioClipError::TooLarge(format!(
        "decoded audio exceeds cap of {MAX_CLIP_SAMPLES} samples (256 MiB)"
    ))
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
struct OpusDecoder {
    decoder: opuscule::Decoder,
    channels: usize,
    pre_skip: usize,
    skip_remaining: usize,
    gain: f32,
    buffer: Vec<f32>,
    out: Vec<f32>,
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
impl OpusDecoder {
    /// Initializes an Opus decoder from an RFC 7845 §5.1 `OpusHead` header.
    fn new(head: &[u8], apply_pre_skip: bool) -> Result<Self, AudioClipError> {
        if head.len() < 19 || &head[..8] != b"OpusHead" {
            return Err(AudioClipError::Decode("Opus track missing OpusHead header".into()));
        }
        let channels = usize::from(head[9]);
        if head[18] != 0 || !(1..=2).contains(&channels) {
            return Err(AudioClipError::Unsupported(format!(
                "Opus with {channels} channels isn't supported (mono and stereo are)"
            )));
        }
        let pre_skip = usize::from(u16::from_le_bytes([head[10], head[11]]));
        let gain_db = f32::from(i16::from_le_bytes([head[16], head[17]])) / 256.0;
        let layout = if channels == 1 {
            opuscule::Channels::Mono
        } else {
            opuscule::Channels::Stereo
        };
        let decoder = opuscule::Decoder::new(opuscule::SampleRate::Hz48000, layout);
        // 120 ms at 48 kHz: maximum Opus packet duration.
        let buffer = vec![0.0f32; 5_760 * channels];
        Ok(Self {
            decoder,
            channels,
            pre_skip,
            skip_remaining: if apply_pre_skip { pre_skip } else { 0 },
            gain: 10.0f32.powf(gain_db / 20.0),
            buffer,
            out: Vec::new(),
        })
    }

    fn decode(&mut self, packet: &[u8]) -> Result<(&[f32], usize), AudioClipError> {
        self.out.clear();
        let frames = match self.decoder.decode(Some(packet), &mut self.buffer, false) {
            Ok(frames) => frames,
            Err(opuscule::Error::InvalidPacket) => return Ok((&self.out, 0)),
            Err(e) => return Err(decode_err_cold("Opus decode error", &e)),
        };
        let dropped = self.skip_remaining.min(frames);
        self.skip_remaining -= dropped;
        let gain = self.gain;
        let active = &self.buffer[dropped * self.channels..frames * self.channels];
        self.out.extend(active.iter().map(|&s| {
            let scaled = s * gain;
            if scaled.is_finite() { scaled.clamp(-1.0, 1.0) } else { 0.0 }
        }));
        Ok((&self.out, dropped))
    }
}
