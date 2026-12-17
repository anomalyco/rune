//! Ogg (Vorbis, Opus) and WebM/Matroska audio, which AVFoundation can't read: decoded in Rust
//! via `rune-audio` to 16-bit PCM, streamed to a temporary WAV file that AVPlayer then plays.
//! Only the compressed clip is held in memory while it decodes.

use crate::audio::clip::decode::{CodecChannelOrder, reorder_to_smpte};
use rune_audio::{
    AudioError, DecodeLimits, EBML_MAGIC, EbmlCodec, EbmlReader, OggCodec, OggPacketReader,
    OpusDecoder, VorbisDecoder, VorbisError, identify_packet, parse_vorbis_head,
    parse_xiph_laced_headers,
};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A WAV's sizes are 32-bit: at most this many 16-bit samples (about 6 hours of 48 kHz stereo).
const MAX_SAMPLES: u64 = (u32::MAX as u64 - 36) / 2;
const TOO_LONG: &str = "too long to decode (a WAV holds about 6 hours of 48 kHz stereo)";
const NS_PER_SEC: u128 = 1_000_000_000;

/// What a decode produced.
struct Format {
    rate: u32,
    channels: u16,
    /// Interleaved samples to keep, when the container says where the clip ends.
    keep: Option<u64>,
}

enum Decoder {
    Vorbis(Box<VorbisDecoder>),
    Opus(Box<OpusDecoder>),
}

fn fail(err: AudioError) -> String {
    format!("can't decode this audio: {err}")
}

/// An Ogg or EBML (WebM, Matroska) stream, by its first bytes.
pub(super) fn sniff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS") || bytes.starts_with(&EBML_MAGIC)
}

/// Decodes the first Vorbis or Opus track, handing `push` interleaved samples as they come.
fn decode(
    bytes: &[u8],
    push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
) -> Result<Format, String> {
    let limits = DecodeLimits::default();
    if bytes.starts_with(b"OggS") {
        decode_ogg(bytes, limits, push)
    } else if bytes.starts_with(&EBML_MAGIC) {
        decode_ebml(bytes, limits, push)
    } else {
        Err(fail(AudioError::UnsupportedFormat))
    }
}

fn decode_ogg(
    bytes: &[u8],
    limits: DecodeLimits,
    push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
) -> Result<Format, String> {
    let mut reader = OggPacketReader::with_limits(bytes, limits);
    let mut saw_bos = false;
    let mut bos = None;
    while let Some(pkt) = reader.next_packet().map_err(fail)? {
        if !pkt.is_bos {
            if !saw_bos {
                return Err(fail(AudioError::InvalidChunk));
            }
            break;
        }
        saw_bos = true;
        let codec = identify_packet(&pkt.data);
        if matches!(codec, OggCodec::Vorbis | OggCodec::Opus) {
            bos = Some((pkt, codec));
            break;
        }
    }
    let (bos_pkt, codec) = bos.ok_or_else(|| "no Vorbis or Opus audio track".to_string())?;
    if bos_pkt.is_eos {
        return Err(fail(AudioError::MissingData));
    }
    let mut pcm_f32 = Vec::new();
    let mut pcm_i16 = Vec::new();
    match codec {
        OggCodec::Opus => decode_ogg_opus(
            &mut reader,
            bos_pkt.serial,
            &bos_pkt.data,
            limits,
            &mut pcm_f32,
            &mut pcm_i16,
            push,
        ),
        OggCodec::Vorbis => decode_ogg_vorbis(
            &mut reader,
            bos_pkt.serial,
            &bos_pkt.data,
            limits,
            &mut pcm_f32,
            &mut pcm_i16,
            push,
        ),
        OggCodec::Flac | OggCodec::Unknown => Err("no Vorbis or Opus audio track".into()),
    }
}

fn decode_ogg_opus(
    reader: &mut OggPacketReader<'_>,
    serial: u32,
    head_bytes: &[u8],
    limits: DecodeLimits,
    pcm_f32: &mut Vec<f32>,
    pcm_i16: &mut Vec<i16>,
    push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
) -> Result<Format, String> {
    let mut decoder = Box::new(new_opus(head_bytes, limits)?);
    let rate = decoder.sample_rate();
    let channels = u16::from(decoder.channels());
    limits.validate_stream(rate, channels).map_err(fail)?;
    let mut saw_tags = false;
    let mut decoded_frames = 0u64;
    let mut initial_offset: Option<u64> = None;
    let mut last_granule: Option<u64> = None;

    while let Some(pkt) = reader.next_packet().map_err(fail)? {
        if pkt.serial != serial {
            continue;
        }
        if !saw_tags {
            if !pkt.data.starts_with(b"OpusTags") {
                return Err(fail(AudioError::InvalidHeader));
            }
            saw_tags = true;
            if pkt.is_eos {
                break;
            }
            continue;
        }
        pcm_f32.clear();
        let mut decoded_ok = false;
        match decoder.decode_packet_with_skip(&pkt.data, pcm_f32) {
            Ok((written, skipped)) => {
                decoded_ok = true;
                decoded_frames = decoded_frames.saturating_add((written + skipped) as u64);
                if !pcm_f32.is_empty() {
                    f32_to_i16(pcm_f32, pcm_i16);
                    push(pcm_i16)?;
                }
            }
            // A damaged packet is skipped, as a player would.
            Err(AudioError::InvalidData | AudioError::UnexpectedEof) => {}
            Err(e) => return Err(format!("Opus: {e}")),
        }
        if let Some(granule) = pkt.granule_position {
            if decoded_ok && initial_offset.is_none() {
                // RFC 7845 §4.5: account for streams starting at a nonzero granule offset.
                initial_offset = Some(granule.saturating_sub(decoded_frames));
            }
            last_granule = Some(granule);
        }
        if pkt.is_eos {
            break;
        }
    }
    if !saw_tags {
        return Err(fail(AudioError::MissingData));
    }
    // Ogg Opus ends at its last granule position, which counts the pre-skip (RFC 7845 §4).
    let keep = last_granule.map(|end| {
        let start = initial_offset.unwrap_or(0);
        end.saturating_sub(start)
            .saturating_sub(u64::from(decoder.pre_skip()))
            .saturating_mul(u64::from(channels))
    });
    Ok(Format { rate, channels, keep })
}

fn decode_ogg_vorbis(
    reader: &mut OggPacketReader<'_>,
    serial: u32,
    ident: &[u8],
    limits: DecodeLimits,
    pcm_f32: &mut Vec<f32>,
    pcm_i16: &mut Vec<i16>,
    push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
) -> Result<Format, String> {
    let head = parse_vorbis_head(ident).map_err(fail)?;
    limits.validate_stream(head.sample_rate, u16::from(head.channels)).map_err(fail)?;
    let mut comment: Option<Vec<u8>> = None;
    let mut setup: Option<Vec<u8>> = None;
    let mut headers_ended = false;
    while let Some(pkt) = reader.next_packet().map_err(fail)? {
        if pkt.serial != serial {
            continue;
        }
        if comment.is_none() {
            if pkt.is_eos {
                return Err(fail(AudioError::MissingData));
            }
            comment = Some(pkt.data);
        } else {
            headers_ended = pkt.is_eos;
            setup = Some(pkt.data);
            break;
        }
    }
    let (Some(comment), Some(setup)) = (comment, setup) else {
        return Err(fail(AudioError::MissingData));
    };
    let mut decoder = VorbisDecoder::from_headers(ident, &comment, &setup)
        .map_err(|e| fail(AudioError::from(e)))?;
    let rate = decoder.sample_rate();
    let channels = u16::from(decoder.channels());
    let mut last_granule: Option<u64> = None;

    if !headers_ended {
        while let Some(pkt) = reader.next_packet().map_err(fail)? {
            if pkt.serial != serial {
                continue;
            }
            pcm_f32.clear();
            match decoder.decode_packet(&pkt.data, pcm_f32) {
                Ok(_) => {
                    if !pcm_f32.is_empty() {
                        reorder_to_smpte(pcm_f32, usize::from(channels), CodecChannelOrder::Vorbis);
                        f32_to_i16(pcm_f32, pcm_i16);
                        push(pcm_i16)?;
                    }
                }
                // A damaged packet is skipped, as a player would.
                Err(VorbisError::InvalidPacket | VorbisError::UnexpectedEof) => {}
                Err(e) => return Err(fail(AudioError::from(e))),
            }
            if pkt.granule_position.is_some() {
                last_granule = pkt.granule_position;
            }
            if pkt.is_eos {
                break;
            }
        }
    }
    let keep = last_granule.filter(|&g| g > 0).map(|g| g.saturating_mul(u64::from(channels)));
    Ok(Format { rate, channels, keep })
}

fn decode_ebml(
    bytes: &[u8],
    limits: DecodeLimits,
    push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
) -> Result<Format, String> {
    let mut reader = EbmlReader::with_limits(bytes, limits).map_err(fail)?;
    let is_supported = |codec: EbmlCodec| matches!(codec, EbmlCodec::Vorbis | EbmlCodec::Opus);
    let track = reader
        .tracks()
        .iter()
        .find(|t| t.is_default && is_supported(t.codec))
        .or_else(|| reader.tracks().iter().find(|t| is_supported(t.codec)))
        .copied()
        .ok_or_else(|| "no Vorbis or Opus audio track".to_string())?;
    let (mut decoder, rate, channels, leading_skip) = match track.codec {
        EbmlCodec::Opus => {
            let dec = new_opus(track.codec_private, limits)?;
            let rate = dec.sample_rate();
            let channels = u16::from(dec.channels());
            limits.validate_stream(rate, channels).map_err(fail)?;
            let skip = if track.codec_delay > 0 {
                ns_to_frames(track.codec_delay, rate)
            } else {
                u64::from(dec.pre_skip())
            };
            (Decoder::Opus(Box::new(dec)), rate, channels, skip)
        }
        EbmlCodec::Vorbis => {
            let headers = parse_xiph_laced_headers(track.codec_private).map_err(fail)?;
            if headers.len() != 3 {
                return Err(fail(AudioError::InvalidHeader));
            }
            let dec = VorbisDecoder::from_headers(headers[0], headers[1], headers[2])
                .map_err(|e| fail(AudioError::from(e)))?;
            let rate = dec.sample_rate();
            let channels = u16::from(dec.channels());
            limits.validate_stream(rate, channels).map_err(fail)?;
            (Decoder::Vorbis(Box::new(dec)), rate, channels, ns_to_frames(track.codec_delay, rate))
        }
        EbmlCodec::Flac
        | EbmlCodec::PcmIntLit
        | EbmlCodec::PcmFloatIeee
        | EbmlCodec::Unknown => return Err("no Vorbis or Opus audio track".into()),
    };
    let is_vorbis = matches!(decoder, Decoder::Vorbis(_));
    let mut pcm_f32 = Vec::new();
    let mut block = EbmlBlockBuffer::new(usize::from(channels), is_vorbis, leading_skip);
    while let Some(pkt) = reader.next_packet().map_err(fail)? {
        if pkt.track_number != track.track_number {
            continue;
        }
        let block_id = reader.current_block_id();
        block.begin_block(block_id, push)?;
        pcm_f32.clear();
        let frames = match &mut decoder {
            Decoder::Opus(d) => match d.decode_packet(pkt.data, &mut pcm_f32) {
                Ok(n) => n,
                // A damaged packet is skipped, as a player would.
                Err(AudioError::InvalidData | AudioError::UnexpectedEof) => continue,
                Err(e) => return Err(format!("Opus: {e}")),
            },
            Decoder::Vorbis(d) => match d.decode_packet(pkt.data, &mut pcm_f32) {
                Ok(n) => n,
                // A damaged packet is skipped, as a player would.
                Err(VorbisError::InvalidPacket | VorbisError::UnexpectedEof) => continue,
                Err(e) => return Err(fail(AudioError::from(e))),
            },
        };
        block.push_packet(&pcm_f32, frames, pkt.discard_padding, rate);
    }
    block.flush(push)?;
    Ok(Format { rate, channels, keep: None })
}

/// Buffers one EBML block's decoded PCM so leading (`< 0`) and trailing (`> 0`) `DiscardPadding`
/// can span laced frames of the same block without leaking across block boundaries.
struct EbmlBlockBuffer {
    channels: usize,
    vorbis: bool,
    block_id: Option<u64>,
    leading_skip: u64,
    block_leading: u64,
    block_f32: Vec<f32>,
    pcm_i16: Vec<i16>,
}

impl EbmlBlockBuffer {
    fn new(channels: usize, vorbis: bool, leading_skip: u64) -> Self {
        Self {
            channels,
            vorbis,
            block_id: None,
            leading_skip,
            block_leading: 0,
            block_f32: Vec::new(),
            pcm_i16: Vec::new(),
        }
    }

    fn begin_block(
        &mut self,
        block_id: u64,
        push: &mut dyn FnMut(&[i16]) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.block_id != Some(block_id) {
            self.flush(push)?;
            self.block_id = Some(block_id);
            self.block_leading = 0;
        }
        Ok(())
    }

    fn push_packet(
        &mut self,
        pcm: &[f32],
        frames: usize,
        discard_padding: Option<i64>,
        rate: u32,
    ) {
        if let Some(dp) = discard_padding
            && dp < 0
        {
            self.block_leading = ns_to_frames(dp.unsigned_abs(), rate);
        }
        let (mut start, mut end) = (0usize, frames);
        let skip_codec = usize::try_from(self.leading_skip).unwrap_or(usize::MAX).min(end - start);
        start += skip_codec;
        self.leading_skip -= skip_codec as u64;
        let skip_block = usize::try_from(self.block_leading).unwrap_or(usize::MAX).min(end - start);
        start += skip_block;
        self.block_leading -= skip_block as u64;
        if let Some(dp) = discard_padding
            && dp > 0
        {
            let mut drop_trail =
                usize::try_from(ns_to_frames(dp as u64, rate)).unwrap_or(usize::MAX);
            let from_pkt = drop_trail.min(end - start);
            end -= from_pkt;
            drop_trail -= from_pkt;
            if drop_trail > 0 {
                let prev_frames = self.block_f32.len() / self.channels;
                let from_prev = drop_trail.min(prev_frames);
                self.block_f32.truncate((prev_frames - from_prev) * self.channels);
            }
        }
        if start < end {
            self.block_f32.extend_from_slice(&pcm[start * self.channels..end * self.channels]);
        }
    }

    fn flush(&mut self, push: &mut dyn FnMut(&[i16]) -> Result<(), String>) -> Result<(), String> {
        if self.block_f32.is_empty() {
            return Ok(());
        }
        if self.vorbis {
            reorder_to_smpte(&mut self.block_f32, self.channels, CodecChannelOrder::Vorbis);
        }
        f32_to_i16(&self.block_f32, &mut self.pcm_i16);
        self.block_f32.clear();
        push(&self.pcm_i16)
    }
}

/// Initializes a 48 kHz mono or stereo Opus decoder from an `OpusHead` header (RFC 7845 §5.1).
fn new_opus(head_bytes: &[u8], limits: DecodeLimits) -> Result<OpusDecoder, String> {
    if head_bytes.len() < 19 || &head_bytes[..8] != b"OpusHead" {
        return Err("Opus track without an OpusHead header".into());
    }
    let channels = head_bytes[9];
    if head_bytes[18] != 0 || !(1..=2).contains(&channels) {
        return Err(format!("Opus with {channels} channels isn't supported (mono and stereo are)"));
    }
    limits.check_bytes(OpusDecoder::scratch_bytes(channels)).map_err(fail)?;
    OpusDecoder::from_opus_head(head_bytes).map_err(|e| format!("Opus: {e}"))
}

fn f32_to_i16(src: &[f32], dst: &mut Vec<i16>) {
    dst.clear();
    dst.extend(src.iter().map(|&s| {
        let clamped = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
        (clamped * 32_767.0) as i16
    }));
}

fn ns_to_frames(ns: u64, rate: u32) -> u64 {
    let num = u128::from(ns) * u128::from(rate) + NS_PER_SEC / 2;
    (num / NS_PER_SEC).min(u128::from(u64::MAX)) as u64
}

/// The 44-byte header of a 16-bit PCM WAV holding `samples` interleaved samples.
fn header(rate: u32, channels: u16, samples: u64) -> Result<[u8; 44], String> {
    let too_long = || TOO_LONG.to_string();
    let data = u32::try_from(samples.checked_mul(2).ok_or_else(too_long)?).map_err(|_| too_long())?;
    let riff = data.checked_add(36).ok_or_else(too_long)?;
    let block = channels.checked_mul(2).ok_or("too many channels")?;
    let byte_rate = rate.checked_mul(block as u32).ok_or("sample rate too high")?;
    let mut h = [0u8; 44];
    let fields: [&[u8]; 12] = [
        b"RIFF",
        &riff.to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &channels.to_le_bytes(),
        &rate.to_le_bytes(),
        &byte_rate.to_le_bytes(),
        &block.to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &data.to_le_bytes(),
    ];
    let mut at = 0;
    for field in fields {
        h[at..at + field.len()].copy_from_slice(field);
        at += field.len();
    }
    Ok(h)
}

/// A decoded clip on disk for AVPlayer, removed when dropped.
pub(super) struct Wav(PathBuf);

impl Wav {
    /// Decodes an Ogg or WebM clip into a new WAV file, streaming its samples to disk.
    pub fn decode(bytes: Vec<u8>) -> Result<Self, String> {
        let io = |e: std::io::Error| format!("can't write decoded audio: {e}");
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("rune-audio");
        if NEXT.load(Ordering::Relaxed) == 0 {
            sweep(&dir);
        }
        std::fs::create_dir_all(&dir).map_err(io)?;
        // Removes the file again on any failure below.
        let wav = Self(dir.join(format!("{}-{}.wav", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        let mut out = BufWriter::new(std::fs::File::create(&wav.0).map_err(io)?);
        out.write_all(&[0; 44]).map_err(io)?;
        let (mut samples, mut bytes_out) = (0u64, Vec::new());
        let format = decode(&bytes, &mut |chunk| {
            samples += chunk.len() as u64;
            if samples > MAX_SAMPLES {
                return Err(TOO_LONG.into());
            }
            bytes_out.clear();
            bytes_out.extend(chunk.iter().flat_map(|s| s.to_le_bytes()));
            out.write_all(&bytes_out).map_err(io)
        })?;
        let samples = format.keep.map_or(samples, |keep| keep.min(samples));
        if samples == 0 || format.channels == 0 {
            return Err("no audio decoded".into());
        }
        let header = header(format.rate, format.channels, samples)?;
        let mut file = out.into_inner().map_err(|e| io(e.into_error()))?;
        file.set_len(44 + samples * 2).map_err(io)?;
        file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(&header)).map_err(io)?;
        Ok(wav)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Wav {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// Removes files a process that didn't exit cleanly left a day or more ago.
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > day));
        if old {
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name)).unwrap()
    }

    /// A WAV's rate, channels and samples, checking its sizes agree with the file.
    fn read(path: &Path) -> (u32, u16, Vec<i16>) {
        let b = std::fs::read(path).unwrap();
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        assert_eq!((&b[..4], &b[8..16], &b[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!((u32_at(4) as usize, u32_at(40) as usize), (b.len() - 8, b.len() - 44));
        let samples = b[44..].chunks(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect();
        (u32_at(24), u16::from_le_bytes([b[22], b[23]]), samples)
    }

    /// Each fixture is 0.5 s of a 440 Hz sine.
    #[test]
    fn decodes_ogg_vorbis_ogg_opus_and_webm_opus() {
        for (name, rate, channels) in [("sine-vorbis.ogg", 22_050, 2), ("sine-opus.ogg", 48_000, 1), ("sine-opus.webm", 48_000, 1)] {
            let bytes = fixture(name);
            assert!(sniff(&bytes), "{name}");
            let wav = Wav::decode(bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            let (got_rate, got_channels, samples) = read(wav.path());
            assert_eq!((got_rate, got_channels), (rate, channels), "{name}");
            let duration = samples.len() as f64 / channels as f64 / rate as f64;
            assert!((duration - 0.5).abs() < 0.03, "{name}: {duration}");
            if name == "sine-opus.ogg" {
                assert_eq!(samples.len(), 24_000, "Ogg's pre-skip and end trim, each applied once");
            }
            // A sine, not silence: 1/8 amplitude (lavfi's default), RMS ~0.09.
            let mid = &samples[samples.len() / 4..samples.len() * 3 / 4];
            let rms = (mid.iter().map(|&s| { let x = s as f64 / 32768.0; x * x }).sum::<f64>() / mid.len() as f64).sqrt();
            assert!((0.05..0.6).contains(&rms), "{name}: rms {rms}");
            let path = wav.path().to_owned();
            drop(wav);
            assert!(!path.exists(), "{name}: removed on drop");
        }
    }

    #[test]
    fn a_clip_too_long_for_a_wav_fails_clearly() {
        assert!(header(48_000, 2, MAX_SAMPLES).is_ok());
        let e = header(48_000, 2, MAX_SAMPLES + 1).unwrap_err();
        assert!(e.contains("too long"), "{e}");
        assert!(header(48_000, 2, u64::MAX).is_err());
    }

    #[test]
    fn rejects_what_isnt_ogg_or_webm() {
        assert!(!sniff(b"RIFF\0\0\0\0WAVE"));
        assert!(Wav::decode(b"OggS but not really".to_vec()).is_err());
    }

    fn ebml_elem(id: &[u8], body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 0x3FFF);
        let mut out = Vec::with_capacity(id.len() + 2 + body.len());
        out.extend_from_slice(id);
        if body.len() < 0x7F {
            out.push(0x80 | body.len() as u8);
        } else {
            out.extend_from_slice(&(0x4000 | body.len() as u16).to_be_bytes());
        }
        out.extend_from_slice(body);
        out
    }

    fn build_opus_ebml(head: &[u8], blocks: &[u8]) -> Vec<u8> {
        let mut hdr = Vec::new();
        for (id, body) in [
            (&[0x42, 0x86][..], &[1u8][..]),
            (&[0x42, 0xF7], &[1]),
            (&[0x42, 0xF2], &[4]),
            (&[0x42, 0xF3], &[8]),
            (&[0x42, 0x82], b"matroska"),
        ] {
            hdr.extend_from_slice(&ebml_elem(id, body));
        }
        let info = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
        let mut audio = ebml_elem(&[0xB5], &48_000.0f64.to_be_bytes());
        audio.extend_from_slice(&ebml_elem(&[0x9F], &[1]));
        audio.extend_from_slice(&ebml_elem(&[0x62, 0x64], &[16]));
        let mut track = ebml_elem(&[0xD7], &[1]);
        track.extend_from_slice(&ebml_elem(&[0x83], &[2]));
        track.extend_from_slice(&ebml_elem(&[0x86], b"A_OPUS"));
        track.extend_from_slice(&ebml_elem(&[0x63, 0xA2], head));
        track.extend_from_slice(&ebml_elem(&[0xE1], &audio));
        let mut cluster = ebml_elem(&[0xE7], &[0]);
        cluster.extend_from_slice(blocks);
        let mut seg = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info);
        seg.extend_from_slice(&ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track)));
        seg.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
        let mut file = ebml_elem(&EBML_MAGIC, &hdr);
        file.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg));
        file
    }

    #[test]
    fn ebml_multilace_discard_padding_spans_laces_without_leaking() {
        let ogg = fixture("sine-opus.ogg");
        let mut reader = OggPacketReader::new(&ogg);
        let mut pkts = Vec::new();
        while let Some(pkt) = reader.next_packet().unwrap() {
            pkts.push(pkt.data);
        }
        // Fixed-laced 2 x 960-frame Opus block (pre_skip = 312 -> 1,608 frames); DiscardPadding =
        // +25 ms (1,200 frames) trims all of lace 1 and 240 frames of lace 0, leaving 408 frames.
        let mut laced = vec![1u8];
        laced.extend_from_slice(&pkts[2]);
        laced.extend_from_slice(&pkts[2]);
        let mut blk = vec![0x81, 0x00, 0x00, 0x04];
        blk.extend_from_slice(&laced);
        let mut bg = ebml_elem(&[0xA1], &blk);
        bg.extend_from_slice(&ebml_elem(&[0x75, 0xA2], &25_000_000i32.to_be_bytes()));
        let wav = Wav::decode(build_opus_ebml(&pkts[0], &ebml_elem(&[0xA0], &bg))).unwrap();
        let (rate, channels, samples) = read(wav.path());
        assert_eq!((rate, channels, samples.len()), (48_000, 1, 408));

        // Negative DiscardPadding exceeding a 2-lace block must not leak into the following block.
        let mut buf = EbmlBlockBuffer::new(1, false, 0);
        let mut emitted = Vec::new();
        let mut sink = |chunk: &[i16]| {
            emitted.extend_from_slice(chunk);
            Ok(())
        };
        let lace = vec![0.5f32; 960];
        buf.begin_block(1, &mut sink).unwrap();
        buf.push_packet(&lace, 960, Some(-50_000_000), 48_000);
        buf.begin_block(1, &mut sink).unwrap();
        buf.push_packet(&lace, 960, None, 48_000);
        buf.begin_block(2, &mut sink).unwrap();
        buf.push_packet(&lace, 960, None, 48_000);
        buf.flush(&mut sink).unwrap();
        assert_eq!(emitted.len(), 960);
    }
}
