//! Ogg (Vorbis, Opus) and WebM/Matroska audio that AVFoundation or Media Foundation can't read:
//! decoded in Rust via `rune-audio` to 16-bit PCM in a temporary WAV file the platform plays.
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

/// A decoded clip on disk for the platform player, removed (with its private dir) when dropped.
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

fn is_lower_hex_16(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_generated_dir_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(DIR_PREFIX) else {
        return false;
    };
    let Some((pid, hex)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && pid.parse::<u32>().is_ok()
        && is_lower_hex_16(hex)
}

fn is_generated_wav_name(name: &str) -> bool {
    name.strip_suffix(".wav").is_some_and(is_lower_hex_16)
}

/// Removes stale generated `<16-hex>.wav` files left by a process that didn't exit cleanly a day
/// or more ago. Refuses to enter symlinks, non-directories, or non-owner-only directories on Unix.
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
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !is_generated_wav_name(name_str) {
            continue;
        }
        let path = entry.path();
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

/// Sweeps stale per-clip `rune-audio-<pid>-<16-hex>` directories under `base` left by crashed
/// processes. Never follows symlinks and never enters directories that are not owner-only on Unix.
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
        if !is_generated_dir_name(name_str) {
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
#[path = "foreign_tests.rs"]
mod tests;
