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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A WAV's sizes are 32-bit: at most this many 16-bit samples (about 6 hours of 48 kHz stereo).
const MAX_SAMPLES: u64 = (u32::MAX as u64 - 36) / 2;
const TOO_LONG: &str = "too long to decode (a WAV holds about 6 hours of 48 kHz stereo)";
const NS_PER_SEC: u128 = 1_000_000_000;
/// Prefix for per-clip private temporary directories under `std::env::temp_dir()`.
const DIR_PREFIX: &str = "rune-audio-";
const MAX_TEMP_ATTEMPTS: usize = 64;
const STALE_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

#[cfg(unix)]
type OwnerId = u32;
#[cfg(not(unix))]
type OwnerId = ();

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

fn temp_base() -> PathBuf {
    let raw = std::env::temp_dir();
    std::fs::canonicalize(&raw).unwrap_or(raw)
}

fn random_hex(pid: u32, seq: u64, attempt: usize) -> rune_core::blake3::HexString {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher as _;
    use std::time::UNIX_EPOCH;

    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&pid.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&(attempt as u64).to_le_bytes());
    let nanos = rune_core::time::system_now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&RandomState::new().hash_one(seq).to_le_bytes());
    hasher.update(&RandomState::new().hash_one(attempt).to_le_bytes());
    hasher.finalize().to_hex()
}

/// Verifies `meta` (from `symlink_metadata`) describes a real non-symlink directory with
/// owner-only permissions (`mode & 0o077 == 0`) on Unix, returning its owner ID.
fn verified_private_dir_owner(meta: &std::fs::Metadata) -> Option<OwnerId> {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        if meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
        Some(meta.uid())
    }
    #[cfg(not(unix))]
    {
        Some(())
    }
}

fn is_owned_private_dir(meta: &std::fs::Metadata, expected_owner: OwnerId) -> bool {
    verified_private_dir_owner(meta) == Some(expected_owner)
}

fn is_owned_private_file(meta: &std::fs::Metadata, expected_owner: OwnerId) -> bool {
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        meta.permissions().mode() & 0o077 == 0 && meta.uid() == expected_owner
    }
    #[cfg(not(unix))]
    {
        let _ = expected_owner;
        true
    }
}

/// A private (`0o700` on Unix) temporary directory created atomically for one decoded clip,
/// removed on drop once empty.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn create(base: &Path) -> std::io::Result<(Self, OwnerId)> {
        static DIR_SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }

        for attempt in 0..MAX_TEMP_ATTEMPTS {
            let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let hex = random_hex(pid, seq, attempt);
            let candidate = base.join(format!("{DIR_PREFIX}{pid}-{}", &hex.as_str()[..16]));
            match builder.create(&candidate) {
                Ok(()) => {
                    let meta = match std::fs::symlink_metadata(&candidate) {
                        Ok(meta) => meta,
                        Err(err) => {
                            std::fs::remove_dir(&candidate).ok();
                            return Err(err);
                        }
                    };
                    if let Some(owner) = verified_private_dir_owner(&meta) {
                        return Ok((Self(candidate), owner));
                    }
                    if !meta.file_type().is_symlink() && meta.is_dir() {
                        std::fs::remove_dir(&candidate).ok();
                    }
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "temporary audio directory is not private",
                    ));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate unique temporary audio directory",
        ))
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        std::fs::remove_dir(&self.0).ok();
    }
}

fn open_new_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    // `create_new(true)` uses `O_CREAT | O_EXCL` on Unix (never follows symlinks, even dangling)
    // and `CREATE_NEW` on Windows, failing with `AlreadyExists` on any collision.
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn create_wav_file(dir: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    static FILE_SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for attempt in 0..MAX_TEMP_ATTEMPTS {
        let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let hex = random_hex(pid, seq, attempt);
        let path = dir.join(format!("{}.wav", &hex.as_str()[..16]));
        match open_new_private_file(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary audio file",
    ))
}

/// A decoded clip on disk for AVPlayer, removed (along with its private directory) when dropped.
pub(super) struct Wav {
    path: PathBuf,
    _dir: PrivateDir,
}

impl Wav {
    /// Decodes an Ogg or WebM clip into a new WAV file inside a private temporary directory,
    /// streaming its samples to disk.
    pub fn decode(bytes: Vec<u8>) -> Result<Self, String> {
        static SWEPT: AtomicBool = AtomicBool::new(false);
        let base = temp_base();
        Self::decode_in(&base, bytes, Some(&SWEPT))
    }

    fn decode_in(base: &Path, bytes: Vec<u8>, swept: Option<&AtomicBool>) -> Result<Self, String> {
        let io = |e: std::io::Error| format!("can't write decoded audio: {e}");
        let (dir, owner) = PrivateDir::create(base).map_err(io)?;
        if swept.is_none_or(|flag| !flag.swap(true, Ordering::AcqRel)) {
            sweep_stale_dirs(base, owner, &dir.0, STALE_AGE);
        }
        let (path, file) = create_wav_file(&dir.0).map_err(io)?;
        // Constructed only after both `dir` and `path` were created exclusively; `out` is
        // declared after `wav` so the handle closes before `Wav::drop` unlinks the file and dir.
        let wav = Self { path, _dir: dir };
        let mut out = BufWriter::new(file);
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
        file.flush().map_err(io)?;
        drop(file);
        Ok(wav)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Wav {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

/// Removes stale `.wav` files left by a process that didn't exit cleanly a day or more ago.
/// Refuses to enter symlinks, non-directories, or directories that are not owner-only on Unix.
fn sweep_dir(dir: &Path, expected_owner: OwnerId, max_age: std::time::Duration) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !is_owned_private_dir(&meta, expected_owner) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("wav") {
            continue;
        }
        let Ok(file_meta) = std::fs::symlink_metadata(&path) else { continue };
        if !is_owned_private_file(&file_meta, expected_owner) {
            continue;
        }
        let old = file_meta
            .modified()
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > max_age));
        if old {
            std::fs::remove_file(&path).ok();
        }
    }
}

/// Sweeps stale per-clip `rune-audio-*` directories under `base` left by crashed processes.
/// Never follows symlinks and never enters directories that are not owner-only on Unix.
fn sweep_stale_dirs(
    base: &Path,
    expected_owner: OwnerId,
    skip: &Path,
    max_age: std::time::Duration,
) {
    let Ok(entries) = std::fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !name_str.starts_with(DIR_PREFIX) {
            continue;
        }
        let path = entry.path();
        if path == skip {
            continue;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !is_owned_private_dir(&meta, expected_owner) {
            continue;
        }
        let old = meta
            .modified()
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > max_age));
        if !old {
            continue;
        }
        sweep_dir(&path, expected_owner, max_age);
        std::fs::remove_dir(&path).ok();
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

    struct TestSandbox(PathBuf);

    impl TestSandbox {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "rune-foreign-test-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestSandbox {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn wav_decode_uses_private_random_dir_and_cleans_up_on_drop_and_error() {
        let sandbox = TestSandbox::new("private-dir");
        let bytes = fixture("sine-opus.ogg");

        let wav1 = Wav::decode_in(sandbox.path(), bytes.clone(), None).unwrap();
        let wav2 = Wav::decode_in(sandbox.path(), bytes, None).unwrap();

        let dir1 = wav1.path().parent().unwrap().to_owned();
        let dir2 = wav2.path().parent().unwrap().to_owned();
        let path1 = wav1.path().to_owned();
        let path2 = wav2.path().to_owned();

        assert_ne!(dir1, sandbox.path().join("rune-audio"), "must not use shared rune-audio dir");
        assert_ne!(dir1, dir2, "each clip gets its own private temp dir");
        assert_ne!(path1.file_name(), path2.file_name(), "random wav filenames");

        let dir1_name = dir1.file_name().unwrap().to_str().unwrap();
        assert!(
            dir1_name.starts_with(&format!("{DIR_PREFIX}{}-", std::process::id())),
            "unexpected private dir name: {dir1_name}"
        );
        let file1_name = path1.file_name().unwrap().to_str().unwrap();
        assert!(file1_name.ends_with(".wav"), "{file1_name}");
        assert_ne!(file1_name, format!("{}-0.wav", std::process::id()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_meta = std::fs::symlink_metadata(&dir1).unwrap();
            assert!(!dir_meta.file_type().is_symlink() && dir_meta.is_dir());
            assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);

            let file_meta = std::fs::symlink_metadata(&path1).unwrap();
            assert!(!file_meta.file_type().is_symlink() && file_meta.is_file());
            assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
        }

        drop(wav1);
        drop(wav2);
        assert!(!path1.exists(), "wav1 removed on drop");
        assert!(!dir1.exists(), "private dir1 removed on drop");
        assert!(!path2.exists(), "wav2 removed on drop");
        assert!(!dir2.exists(), "private dir2 removed on drop");

        // A failed decode must not leave either the file or its private directory behind.
        assert!(Wav::decode_in(sandbox.path(), b"OggS but not really".to_vec(), None).is_err());
        assert_eq!(std::fs::read_dir(sandbox.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn wav_decode_ignores_preexisting_symlinks_and_preserves_victim_files() {
        use std::os::unix::fs::symlink;
        use std::time::Duration;

        let sandbox = TestSandbox::new("symlink-safe");
        let victim = sandbox.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        let victim_wav = victim.join("important.wav");
        let victim_txt = victim.join("notes.txt");
        let old_time = rune_core::time::system_now() - Duration::from_secs(48 * 60 * 60);
        for p in [&victim_wav, &victim_txt] {
            let mut f = std::fs::File::create(p).unwrap();
            f.write_all(b"keep-me").unwrap();
            f.set_modified(old_time).unwrap();
        }

        let shared_link = sandbox.path().join("rune-audio");
        let prefixed_link = sandbox.path().join("rune-audio-99999-deadbeef01234567");
        symlink(&victim, &shared_link).unwrap();
        symlink(&victim, &prefixed_link).unwrap();

        let wav = Wav::decode_in(sandbox.path(), fixture("sine-opus.ogg"), None).unwrap();
        assert_ne!(wav.path().parent().unwrap(), shared_link.as_path());
        assert_ne!(wav.path().parent().unwrap(), prefixed_link.as_path());
        assert!(std::fs::symlink_metadata(&shared_link).unwrap().file_type().is_symlink());
        assert!(std::fs::symlink_metadata(&prefixed_link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&victim_wav).unwrap(), b"keep-me");
        assert_eq!(std::fs::read(&victim_txt).unwrap(), b"keep-me");
    }

    #[cfg(unix)]
    #[test]
    fn open_new_private_file_refuses_symlinks_and_existing_files_without_truncating() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let sandbox = TestSandbox::new("open-new");
        let victim = sandbox.path().join("victim.txt");
        std::fs::write(&victim, b"do-not-overwrite").unwrap();

        let live_link = sandbox.path().join("live.wav");
        symlink(&victim, &live_link).unwrap();
        let err = open_new_private_file(&live_link).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-overwrite");
        assert!(std::fs::symlink_metadata(&live_link).unwrap().file_type().is_symlink());

        let missing = sandbox.path().join("missing.txt");
        let dangling_link = sandbox.path().join("dangling.wav");
        symlink(&missing, &dangling_link).unwrap();
        let err = open_new_private_file(&dangling_link).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!missing.exists(), "dangling symlink target must not be created");
        assert!(std::fs::symlink_metadata(&dangling_link).unwrap().file_type().is_symlink());

        let err = open_new_private_file(&victim).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-overwrite");

        let fresh = sandbox.path().join("fresh.wav");
        let _file = open_new_private_file(&fresh).unwrap();
        let mode = std::fs::symlink_metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn sweep_dir_rejects_symlinks_non_private_modes_and_wrong_owner() {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _, symlink};
        use std::time::Duration;

        let sandbox = TestSandbox::new("sweep-dir");
        let old_time = rune_core::time::system_now() - Duration::from_secs(48 * 60 * 60);

        let make_aged_file = |path: &Path, mode: u32| {
            let mut f = open_new_private_file(path).unwrap();
            f.write_all(b"data").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            f.set_modified(old_time).unwrap();
        };

        let victim_dir = sandbox.path().join("victim-dir");
        std::fs::DirBuilder::new().mode(0o700).create(&victim_dir).unwrap();
        let owner = std::fs::symlink_metadata(&victim_dir).unwrap().uid();
        let victim_wav = victim_dir.join("aged.wav");
        make_aged_file(&victim_wav, 0o600);

        // 1. Symlink directory must never be followed.
        let dir_link = sandbox.path().join("link-dir");
        symlink(&victim_dir, &dir_link).unwrap();
        sweep_dir(&dir_link, owner, STALE_AGE);
        assert!(victim_wav.exists(), "symlink target file must not be deleted");

        // 2. Wrong expected owner must be rejected.
        sweep_dir(&victim_dir, owner.wrapping_add(1), STALE_AGE);
        assert!(victim_wav.exists(), "dir with mismatched owner must not be swept");

        // 3. Non-private (0o755) directory must be rejected.
        let wide_dir = sandbox.path().join("wide-dir");
        std::fs::DirBuilder::new().mode(0o755).create(&wide_dir).unwrap();
        std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let wide_wav = wide_dir.join("aged.wav");
        make_aged_file(&wide_wav, 0o600);
        sweep_dir(&wide_dir, owner, STALE_AGE);
        assert!(wide_wav.exists(), "non-0700 directory must not be swept");

        // 4. Legitimate 0o700 owned directory: delete only aged 0o600 regular .wav files.
        let private_dir = sandbox.path().join("private-dir");
        std::fs::DirBuilder::new().mode(0o700).create(&private_dir).unwrap();
        let stale_wav = private_dir.join("stale.wav");
        let fresh_wav = private_dir.join("fresh.wav");
        let world_wav = private_dir.join("world.wav");
        let stale_txt = private_dir.join("note.txt");
        let link_wav = private_dir.join("link.wav");
        make_aged_file(&stale_wav, 0o600);
        open_new_private_file(&fresh_wav).unwrap().write_all(b"new").unwrap();
        make_aged_file(&world_wav, 0o644);
        make_aged_file(&stale_txt, 0o600);
        symlink(&victim_wav, &link_wav).unwrap();

        sweep_dir(&private_dir, owner, STALE_AGE);
        assert!(!stale_wav.exists(), "aged private .wav should be swept");
        assert!(fresh_wav.exists(), "fresh .wav must remain");
        assert!(world_wav.exists(), "non-0600 .wav must not be swept");
        assert!(stale_txt.exists(), "non-.wav file must not be swept");
        assert!(std::fs::symlink_metadata(&link_wav).unwrap().file_type().is_symlink());
        assert!(victim_wav.exists(), "symlinked .wav target must not be deleted");
    }

    #[cfg(unix)]
    #[test]
    fn sweep_stale_dirs_removes_only_aged_owned_private_prefixed_dirs() {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _, symlink};
        use std::time::Duration;

        let sandbox = TestSandbox::new("sweep-stale");

        let stale_dir = sandbox.path().join("rune-audio-1-stale");
        std::fs::DirBuilder::new().mode(0o700).create(&stale_dir).unwrap();
        let owner = std::fs::symlink_metadata(&stale_dir).unwrap().uid();
        open_new_private_file(&stale_dir.join("clip.wav")).unwrap().write_all(b"old").unwrap();

        let wide_dir = sandbox.path().join("rune-audio-2-wide");
        std::fs::DirBuilder::new().mode(0o755).create(&wide_dir).unwrap();
        std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let wide_wav = wide_dir.join("clip.wav");
        open_new_private_file(&wide_wav).unwrap().write_all(b"keep").unwrap();

        let victim_dir = sandbox.path().join("victim");
        std::fs::DirBuilder::new().mode(0o700).create(&victim_dir).unwrap();
        let victim_wav = victim_dir.join("clip.wav");
        open_new_private_file(&victim_wav).unwrap().write_all(b"keep").unwrap();
        let link_dir = sandbox.path().join("rune-audio-3-link");
        symlink(&victim_dir, &link_dir).unwrap();

        let active_dir = sandbox.path().join("rune-audio-4-active");
        std::fs::DirBuilder::new().mode(0o700).create(&active_dir).unwrap();
        let active_wav = active_dir.join("clip.wav");
        open_new_private_file(&active_wav).unwrap().write_all(b"active").unwrap();

        let unrelated_dir = sandbox.path().join("other-dir");
        std::fs::DirBuilder::new().mode(0o700).create(&unrelated_dir).unwrap();
        let unrelated_wav = unrelated_dir.join("clip.wav");
        open_new_private_file(&unrelated_wav).unwrap().write_all(b"other").unwrap();

        std::thread::sleep(Duration::from_millis(15));
        sweep_stale_dirs(sandbox.path(), owner, &active_dir, Duration::from_millis(1));

        assert!(!stale_dir.exists(), "aged private rune-audio-* dir should be removed");
        assert!(wide_wav.exists(), "non-private dir must not be swept");
        assert!(std::fs::symlink_metadata(&link_dir).unwrap().file_type().is_symlink());
        assert!(victim_wav.exists(), "symlinked dir target must not be swept");
        assert!(active_wav.exists(), "skip dir must not be swept");
        assert!(unrelated_wav.exists(), "unrelated dir must not be swept");
    }

    #[test]
    fn wav_decode_default_uses_private_non_shared_dir_and_cleans_up() {
        let wav = Wav::decode(fixture("sine-opus.ogg")).unwrap();
        let path = wav.path().to_owned();
        let parent = path.parent().unwrap().to_owned();
        assert_ne!(parent.file_name().and_then(|n| n.to_str()), Some("rune-audio"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::symlink_metadata(&parent).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        drop(wav);
        assert!(!path.exists(), "wav removed on drop");
        assert!(!parent.exists(), "private parent dir removed on drop");
    }
}
