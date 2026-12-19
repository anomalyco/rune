//! Pure-Rust audio container framing for WAV (16-bit PCM) and WebM/EBML (`A_OPUS` + RFC 7845
//! `OpusHead`), plus the [`AudioSink`] trait shared by platform PCM recorder backends.

#![cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test)), allow(dead_code))]

use super::RecorderError;
use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::hash::BuildHasher as _;
use std::io::{self, BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Unlinks a uniquely created staged sibling file on drop unless disarmed after commit.
struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(tmp) = self.0.take() {
            std::fs::remove_file(tmp).ok();
        }
    }
}

/// Writable output file, either opened directly at its destination (`private == false`) or staged
/// in a freshly created sibling file and atomically renamed into place on [`finish`](Self::finish)
/// (`private == true`).
///
/// For `private == true`, the staged file is opened with `OpenOptions::create_new(true)` (and mode
/// `0o600` on Unix via `OpenOptionsExt::mode`) under a unique per-process, per-sequence,
/// randomized sibling name in the destination's parent directory. Because the destination is never
/// opened with `create(true).truncate(true)`, existing files are never truncated in place,
/// pre-existing symlinks are never followed (atomic rename replaces the symlink entry itself), and
/// readers already holding an open file descriptor to a prior file continue seeing only the old
/// inode rather than new private audio. Dropping an unfinished private `OutputFile` removes only
/// the temporary sibling file it created, leaving the destination untouched.
pub(crate) struct OutputFile {
    // Declared before `staged` so the OS handle closes before `TempGuard` unlinks `tmp` (required
    // on Windows).
    file: File,
    staged: Option<(TempGuard, PathBuf)>,
}

impl OutputFile {
    /// Opens `path` for writing directly, or allocates a unique staged sibling file when `private`
    /// is `true` (see [`OutputFile`] for the exact privacy and atomicity guarantees).
    pub(crate) fn create(path: &Path, private: bool) -> io::Result<Self> {
        if !private {
            let file = OpenOptions::new().write(true).create(true).truncate(true).open(path)?;
            return Ok(Self { file, staged: None });
        }
        let (tmp, file) = create_unique_private_temp(path)?;
        Ok(Self { file, staged: Some((TempGuard(Some(tmp)), path.to_path_buf())) })
    }

    /// Returns `true` when this output writes to a staged sibling file that is unlinked on drop and
    /// only replaces the destination path in [`finish`](Self::finish).
    pub(crate) const fn is_staged(&self) -> bool {
        self.staged.is_some()
    }

    /// Closes the file handle and, for staged private outputs, atomically renames the sibling file
    /// over the destination path (removing the sibling file if the rename fails). Callers wrapping
    /// `OutputFile` in a [`BufWriter`] must flush and unwrap it via [`BufWriter::into_inner`] first.
    pub(crate) fn finish(self) -> io::Result<()> {
        let Self { file, staged } = self;
        drop(file);
        if let Some((mut guard, dest)) = staged
            && let Some(tmp) = guard.0.take()
            && let Err(err) = rune_core::fs::rename_replace(&tmp, &dest)
        {
            std::fs::remove_file(&tmp).ok();
            return Err(err);
        }
        Ok(())
    }
}

impl Write for OutputFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.file.write_all(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for OutputFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

fn create_unique_private_temp(path: &Path) -> io::Result<(PathBuf, File)> {
    const MAX_ATTEMPTS: usize = 64;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

    let Some(name) = path.file_name() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "output path must name a file"));
    };
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());

    #[cfg(not(target_os = "wasi"))]
    let pid = std::process::id();
    #[cfg(target_os = "wasi")]
    let pid = 0u32;

    let mut opts = OpenOptions::new();
    // `create_new(true)` passes `O_CREAT | O_EXCL` on Unix (never follows symlinks, even dangling)
    // and `CREATE_NEW` on Windows, failing with `AlreadyExists` on any collision.
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }

    for _ in 0..MAX_ATTEMPTS {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().hash_one(seq);
        let mut tmp_name = OsString::from(".");
        tmp_name.push(name);
        let _ = write!(tmp_name, ".{pid}.{seq}.{nonce:016x}.tmp");
        let tmp = match parent {
            Some(dir) => dir.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };
        match opts.open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "couldn't allocate unique private temp file"))
}

/// Backing writer for seekable container sinks: either a buffered file or an in-memory buffer.
enum SinkWriter {
    File(BufWriter<OutputFile>),
    Memory(Cursor<Vec<u8>>),
}

impl SinkWriter {
    fn is_staged(&self) -> bool {
        match self {
            Self::File(w) => w.get_ref().is_staged(),
            Self::Memory(_) => false,
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Self::File(w) => w.write_all(buf),
            Self::Memory(c) => c.write_all(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::File(w) => w.flush(),
            Self::Memory(c) => c.flush(),
        }
    }

    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(w) => w.seek(pos),
            Self::Memory(c) => c.seek(pos),
        }
    }

    fn finish(self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::File(w) => {
                w.into_inner().map_err(io::IntoInnerError::into_error)?.finish()?;
                Ok(None)
            }
            Self::Memory(c) => Ok(Some(c.into_inner())),
        }
    }
}

/// Standard Opus native clock rate (48 kHz) used for WebM/Opus streams.
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) const OPUS_SAMPLE_RATE: u32 = 48_000;
/// Opus 20 ms frame length at 48 kHz (960 samples per channel).
#[cfg(any(target_os = "linux", all(target_os = "windows", feature = "windows-media")))]
pub(crate) const OPUS_FRAME_SAMPLES: usize = 960;
/// Standard Opus encoder pre-skip (312 samples = 6.5 ms at 48 kHz).
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) const OPUS_DEFAULT_PRE_SKIP: u16 = 312;
/// Standard Opus seek pre-roll (80 ms in nanoseconds, per the WebM Opus specification).
const OPUS_SEEK_PREROLL_NS: u64 = 80_000_000;
/// Maximum cluster span before starting a fresh WebM Cluster (5 seconds, well within the
/// signed 16-bit relative SimpleBlock timestamp limit of 32 767 ms).
const WEBM_CLUSTER_MAX_SPAN_MS: u64 = 5_000;
/// EBML unknown-size sentinel encoded in 8 bytes.
const EBML_UNKNOWN_SIZE_8: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];

/// Streaming audio encoder/muxer sink driven by the cross-platform PCM recorder loop.
#[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test)), allow(dead_code))]
pub(crate) trait AudioSink {
    /// Returns `true` when the sink writes to a staged sibling file that is unlinked on drop and
    /// only replaces the destination path in [`finish`](Self::finish).
    fn is_staged(&self) -> bool {
        false
    }
    /// Accepts a chunk of interleaved `f32` samples in `-1.0..=1.0`.
    fn write_pcm(&mut self, samples: &[f32]) -> Result<(), RecorderError>;
    /// Flushes remaining buffered audio and finalizes container headers/indices, returning
    /// `Some(bytes)` for in-memory sinks and `None` for file-backed sinks.
    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>, RecorderError>;
}

/// Builds a 44-byte canonical RIFF/WAVE header for 16-bit signed little-endian PCM.
pub(crate) fn wav_header(sample_rate: u32, channels: u16, data_bytes: u32) -> [u8; 44] {
    let channels = channels.max(1);
    let block_align = channels.saturating_mul(2);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let mut h = [0u8; 44];
    let put = |h: &mut [u8; 44], at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
    put(&mut h, 0, b"RIFF");
    put(&mut h, 4, &36u32.saturating_add(data_bytes).to_le_bytes());
    put(&mut h, 8, b"WAVEfmt ");
    put(&mut h, 16, &16u32.to_le_bytes());
    put(&mut h, 20, &1u16.to_le_bytes()); // PCM
    put(&mut h, 22, &channels.to_le_bytes());
    put(&mut h, 24, &sample_rate.to_le_bytes());
    put(&mut h, 28, &byte_rate.to_le_bytes());
    put(&mut h, 32, &block_align.to_le_bytes());
    put(&mut h, 34, &16u16.to_le_bytes());
    put(&mut h, 36, b"data");
    put(&mut h, 40, &data_bytes.to_le_bytes());
    h
}

/// Converts a single normalized `f32` audio sample (`-1.0..=1.0`) to 16-bit signed PCM.
#[inline]
pub(crate) fn f32_to_i16(sample: f32) -> i16 {
    let clamped = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
    (clamped * 32_767.0).round() as i16
}

/// Streaming 16-bit signed little-endian PCM WAV writer (file or in-memory buffer) that patches
/// its RIFF/data sizes on [`AudioSink::finish`].
#[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test)), allow(dead_code))]
pub(crate) struct WavFileWriter {
    writer: SinkWriter,
    sample_rate: u32,
    channels: u16,
    data_bytes: u64,
    scratch: Vec<u8>,
}

#[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test)), allow(dead_code))]
impl WavFileWriter {
    /// Creates `path` with the process default permissions and writes an initial 44-byte WAV header.
    #[cfg(test)]
    pub(crate) fn create(path: &Path, sample_rate: u32, channels: u16) -> Result<Self, RecorderError> {
        Self::create_with_privacy(path, sample_rate, channels, false)
    }

    /// Opens `path` (staging in a unique `create_new` sibling file with mode `0o600` on Unix and
    /// atomically renaming on [`finalize`](Self::finalize) when `private_file` is `true`) and writes
    /// an initial 44-byte WAV header.
    pub(crate) fn create_with_privacy(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        private_file: bool,
    ) -> Result<Self, RecorderError> {
        let fail = |e: io::Error| RecorderError::Io(format!("couldn't write {}: {e}", path.display()));
        let file = OutputFile::create(path, private_file).map_err(fail)?;
        let mut writer = SinkWriter::File(BufWriter::new(file));
        writer.write_all(&wav_header(sample_rate, channels, 0)).map_err(fail)?;
        writer.flush().map_err(fail)?;
        Ok(Self {
            writer,
            sample_rate,
            channels: channels.max(1),
            data_bytes: 0,
            scratch: Vec::new(),
        })
    }

    /// Creates an in-memory WAV writer seeded with a 44-byte header (zero filesystem access).
    pub(crate) fn create_memory(sample_rate: u32, channels: u16) -> Self {
        let mut buf = Vec::with_capacity(44);
        buf.extend_from_slice(&wav_header(sample_rate, channels, 0));
        let mut cursor = Cursor::new(buf);
        cursor.set_position(44);
        Self {
            writer: SinkWriter::Memory(cursor),
            sample_rate,
            channels: channels.max(1),
            data_bytes: 0,
            scratch: Vec::new(),
        }
    }

    /// Finalizes the RIFF and `data` chunk sizes in place.
    pub(crate) fn finalize(mut self) -> Result<Option<Vec<u8>>, RecorderError> {
        let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't finalize WAV recording: {e}"));
        let data_u32 = u32::try_from(self.data_bytes).unwrap_or(u32::MAX - 36);
        self.writer.seek(SeekFrom::Start(0)).map_err(fail)?;
        self.writer.write_all(&wav_header(self.sample_rate, self.channels, data_u32)).map_err(fail)?;
        self.writer.finish().map_err(fail)
    }
}

#[cfg_attr(not(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test)), allow(dead_code))]
impl AudioSink for WavFileWriter {
    fn is_staged(&self) -> bool {
        self.writer.is_staged()
    }

    fn write_pcm(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        if samples.is_empty() {
            return Ok(());
        }
        let added = (samples.len() as u64).saturating_mul(2);
        if self.data_bytes.saturating_add(added) > u64::from(u32::MAX - 36) {
            return Err(RecorderError::Io("the recording is too long for a WAV file".into()));
        }
        self.scratch.clear();
        self.scratch.reserve(samples.len() * 2);
        for &s in samples {
            self.scratch.extend_from_slice(&f32_to_i16(s).to_le_bytes());
        }
        self.writer
            .write_all(&self.scratch)
            .map_err(|e| RecorderError::Io(format!("couldn't write WAV audio data: {e}")))?;
        self.data_bytes += added;
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>, RecorderError> {
        (*self).finalize()
    }
}

/// Builds a 19-byte RFC 7845 `OpusHead` identification header for WebM `CodecPrivate`.
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) fn opus_head(channels: u8, input_sample_rate: u32, pre_skip: u16) -> [u8; 19] {
    let mut head = [0u8; 19];
    head[0..8].copy_from_slice(b"OpusHead");
    head[8] = 1; // Version 1
    head[9] = channels.clamp(1, 2);
    head[10..12].copy_from_slice(&pre_skip.to_le_bytes());
    head[12..16].copy_from_slice(&input_sample_rate.to_le_bytes());
    head[16..18].copy_from_slice(&0i16.to_le_bytes()); // Output gain (0 dB)
    head[18] = 0; // Channel mapping family 0 (mono / stereo)
    head
}

/// Encodes an EBML variable-length data size (`VINT`), avoiding the reserved all-ones
/// unknown-size value at each width.
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) fn encode_vint(value: u64) -> Vec<u8> {
    for width in 1u32..=8 {
        let data_bits = 7 * width;
        let max_val = (1u64 << data_bits) - 2;
        if value <= max_val {
            let marker = 1u64 << data_bits;
            let encoded = marker | value;
            let bytes = encoded.to_be_bytes();
            return bytes[(8 - width as usize)..].to_vec();
        }
    }
    EBML_UNKNOWN_SIZE_8.to_vec()
}

/// Encodes `value` as a fixed 8-byte EBML VINT suitable for patching container sizes in place.
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) fn encode_vint_fixed_8(value: u64) -> [u8; 8] {
    const MAX_8: u64 = (1u64 << 56) - 2;
    if value > MAX_8 {
        EBML_UNKNOWN_SIZE_8
    } else {
        ((1u64 << 56) | value).to_be_bytes()
    }
}

fn push_ebml_element(out: &mut Vec<u8>, id: &[u8], payload: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&encode_vint(payload.len() as u64));
    out.extend_from_slice(payload);
}

fn push_ebml_uint(out: &mut Vec<u8>, id: &[u8], value: u64) {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    push_ebml_element(out, id, &bytes[first..]);
}

fn push_ebml_f64(out: &mut Vec<u8>, id: &[u8], value: f64) {
    push_ebml_element(out, id, &value.to_be_bytes());
}

fn build_ebml_header() -> Vec<u8> {
    let mut body = Vec::with_capacity(48);
    push_ebml_uint(&mut body, &[0x42, 0x86], 1); // EBMLVersion
    push_ebml_uint(&mut body, &[0x42, 0xF7], 1); // EBMLReadVersion
    push_ebml_uint(&mut body, &[0x42, 0xF2], 4); // EBMLMaxIDLength
    push_ebml_uint(&mut body, &[0x42, 0xF3], 8); // EBMLMaxSizeLength
    push_ebml_element(&mut body, &[0x42, 0x82], b"webm"); // DocType
    push_ebml_uint(&mut body, &[0x42, 0x87], 4); // DocTypeVersion
    push_ebml_uint(&mut body, &[0x42, 0x85], 2); // DocTypeReadVersion
    let mut elem = Vec::with_capacity(body.len() + 8);
    push_ebml_element(&mut elem, &[0x1A, 0x45, 0xDF, 0xA3], &body);
    elem
}

fn build_tracks_element(channels: u16, sample_rate: u32, pre_skip: u16) -> Vec<u8> {
    let channels_u8 = channels.clamp(1, 2) as u8;
    let codec_delay_ns = u64::from(pre_skip) * 1_000_000_000 / u64::from(OPUS_SAMPLE_RATE);
    let head = opus_head(channels_u8, sample_rate, pre_skip);

    let mut audio = Vec::with_capacity(24);
    push_ebml_f64(&mut audio, &[0xB5], f64::from(OPUS_SAMPLE_RATE)); // SamplingFrequency
    push_ebml_uint(&mut audio, &[0x9F], u64::from(channels_u8)); // Channels

    let mut entry = Vec::with_capacity(96);
    push_ebml_uint(&mut entry, &[0xD7], 1); // TrackNumber
    push_ebml_uint(&mut entry, &[0x73, 0xC5], 1); // TrackUID
    push_ebml_uint(&mut entry, &[0x83], 2); // TrackType: Audio
    push_ebml_element(&mut entry, &[0x86], b"A_OPUS"); // CodecID
    push_ebml_element(&mut entry, &[0x63, 0xA2], &head); // CodecPrivate (OpusHead)
    push_ebml_uint(&mut entry, &[0x56, 0xAA], codec_delay_ns); // CodecDelay
    push_ebml_uint(&mut entry, &[0x56, 0xBB], OPUS_SEEK_PREROLL_NS); // SeekPreRoll
    push_ebml_element(&mut entry, &[0xE1], &audio); // Audio

    let mut tracks_body = Vec::with_capacity(entry.len() + 8);
    push_ebml_element(&mut tracks_body, &[0xAE], &entry); // TrackEntry

    let mut tracks = Vec::with_capacity(tracks_body.len() + 8);
    push_ebml_element(&mut tracks, &[0x16, 0x54, 0xAE, 0x6B], &tracks_body); // Tracks
    tracks
}

/// Pure-Rust WebM/EBML audio container writer (file or in-memory buffer) for Opus packets (`A_OPUS`).
///
/// Writes a valid EBML header, `Segment`, `Info` (with patchable `Duration`), `Tracks`
/// (`A_OPUS` + 19-byte `OpusHead`), and 5-second `Cluster`s of keyframe `SimpleBlock`s.
#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
pub(crate) struct WebmFileWriter {
    writer: SinkWriter,
    segment_size_pos: u64,
    segment_data_start: u64,
    duration_value_pos: u64,
    cluster_size_pos: Option<u64>,
    cluster_data_start: u64,
    cluster_base_ms: u64,
    bytes_written: u64,
    packet_buf: Vec<u8>,
}

#[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test)), allow(dead_code))]
impl WebmFileWriter {
    /// Creates `path` with default permissions and writes the WebM EBML header, `Segment`,
    /// `Info`, and `Tracks`.
    #[cfg(test)]
    pub(crate) fn create(
        path: &Path,
        input_sample_rate: u32,
        channels: u16,
        pre_skip: u16,
    ) -> Result<Self, RecorderError> {
        Self::create_with_privacy(path, input_sample_rate, channels, pre_skip, false)
    }

    /// Opens `path` (staging in a unique `create_new` sibling file with mode `0o600` on Unix and
    /// atomically renaming on [`finalize`](Self::finalize) when `private_file` is `true`) and writes
    /// the WebM EBML header, `Segment`, `Info`, and `Tracks`.
    pub(crate) fn create_with_privacy(
        path: &Path,
        input_sample_rate: u32,
        channels: u16,
        pre_skip: u16,
        private_file: bool,
    ) -> Result<Self, RecorderError> {
        let fail = |e: io::Error| RecorderError::Io(format!("couldn't write {}: {e}", path.display()));
        let file = OutputFile::create(path, private_file).map_err(fail)?;
        Self::init(SinkWriter::File(BufWriter::new(file)), input_sample_rate, channels, pre_skip, fail)
    }

    /// Creates an in-memory WebM container writer (zero filesystem access).
    pub(crate) fn create_memory(
        input_sample_rate: u32,
        channels: u16,
        pre_skip: u16,
    ) -> Result<Self, RecorderError> {
        let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't write WebM buffer: {e}"));
        Self::init(SinkWriter::Memory(Cursor::new(Vec::new())), input_sample_rate, channels, pre_skip, fail)
    }

    fn init(
        mut writer: SinkWriter,
        input_sample_rate: u32,
        channels: u16,
        pre_skip: u16,
        fail: impl Fn(std::io::Error) -> RecorderError + Copy,
    ) -> Result<Self, RecorderError> {

        let ebml = build_ebml_header();
        writer.write_all(&ebml).map_err(fail)?;
        let mut cursor = ebml.len() as u64;

        // Segment header with patchable 8-byte VINT size.
        writer.write_all(&[0x18, 0x53, 0x80, 0x67]).map_err(fail)?;
        cursor += 4;
        let segment_size_pos = cursor;
        writer.write_all(&EBML_UNKNOWN_SIZE_8).map_err(fail)?;
        cursor += 8;
        let segment_data_start = cursor;

        // Info element: TimestampScale = 1 ms, MuxingApp, WritingApp, patchable f64 Duration.
        let mut info_body = Vec::with_capacity(64);
        push_ebml_uint(&mut info_body, &[0x2A, 0xD7, 0xB1], 1_000_000);
        push_ebml_element(&mut info_body, &[0x4D, 0x80], b"rune-media");
        push_ebml_element(&mut info_body, &[0x57, 0x41], b"rune-media");
        info_body.extend_from_slice(&[0x44, 0x89, 0x88]); // Duration ID (2B) + 8-byte VINT size
        let duration_rel_offset = info_body.len() as u64;
        info_body.extend_from_slice(&0.0f64.to_be_bytes());

        let info_size = encode_vint(info_body.len() as u64);
        let duration_value_pos = cursor + 4 + info_size.len() as u64 + duration_rel_offset;
        writer.write_all(&[0x15, 0x49, 0xA9, 0x66]).map_err(fail)?;
        writer.write_all(&info_size).map_err(fail)?;
        writer.write_all(&info_body).map_err(fail)?;
        cursor += 4 + info_size.len() as u64 + info_body.len() as u64;

        let tracks = build_tracks_element(channels, input_sample_rate, pre_skip);
        writer.write_all(&tracks).map_err(fail)?;
        cursor += tracks.len() as u64;
        writer.flush().map_err(fail)?;

        Ok(Self {
            writer,
            segment_size_pos,
            segment_data_start,
            duration_value_pos,
            cluster_size_pos: None,
            cluster_data_start: 0,
            cluster_base_ms: 0,
            bytes_written: cursor,
            packet_buf: Vec::new(),
        })
    }

    /// Appends one encoded Opus packet at presentation timestamp `timestamp_ms` (in milliseconds).
    pub(crate) fn write_packet(&mut self, timestamp_ms: u64, packet: &[u8]) -> Result<(), RecorderError> {
        if packet.is_empty() {
            return Ok(());
        }
        let need_new_cluster = match self.cluster_size_pos {
            None => true,
            Some(_) => timestamp_ms < self.cluster_base_ms
                || timestamp_ms.saturating_sub(self.cluster_base_ms) >= WEBM_CLUSTER_MAX_SPAN_MS,
        };
        if need_new_cluster {
            self.close_cluster()?;
            self.open_cluster(timestamp_ms)?;
        }
        let rel_ms = i16::try_from(timestamp_ms.saturating_sub(self.cluster_base_ms)).unwrap_or(0);
        let block_len = 4usize.saturating_add(packet.len());
        self.packet_buf.clear();
        self.packet_buf.reserve(block_len + 10);
        self.packet_buf.push(0xA3); // SimpleBlock
        self.packet_buf.extend_from_slice(&encode_vint(block_len as u64));
        self.packet_buf.push(0x81); // Track 1 (VINT)
        self.packet_buf.extend_from_slice(&rel_ms.to_be_bytes());
        self.packet_buf.push(0x80); // Keyframe flag
        self.packet_buf.extend_from_slice(packet);

        self.writer
            .write_all(&self.packet_buf)
            .map_err(|e| RecorderError::Io(format!("couldn't write WebM packet: {e}")))?;
        self.bytes_written += self.packet_buf.len() as u64;
        Ok(())
    }

    fn open_cluster(&mut self, base_ms: u64) -> Result<(), RecorderError> {
        let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't write WebM cluster: {e}"));
        self.writer.write_all(&[0x1F, 0x43, 0xB6, 0x75]).map_err(fail)?;
        self.bytes_written += 4;
        let size_pos = self.bytes_written;
        self.writer.write_all(&EBML_UNKNOWN_SIZE_8).map_err(fail)?;
        self.bytes_written += 8;
        let data_start = self.bytes_written;

        let mut ts_elem = Vec::with_capacity(12);
        push_ebml_uint(&mut ts_elem, &[0xE7], base_ms);
        self.writer.write_all(&ts_elem).map_err(fail)?;
        self.bytes_written += ts_elem.len() as u64;

        self.cluster_size_pos = Some(size_pos);
        self.cluster_data_start = data_start;
        self.cluster_base_ms = base_ms;
        Ok(())
    }

    fn close_cluster(&mut self) -> Result<(), RecorderError> {
        let Some(size_pos) = self.cluster_size_pos.take() else {
            return Ok(());
        };
        let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't patch WebM cluster size: {e}"));
        let cluster_bytes = self.bytes_written.saturating_sub(self.cluster_data_start);
        self.writer.flush().map_err(fail)?;
        self.writer.seek(SeekFrom::Start(size_pos)).map_err(fail)?;
        self.writer.write_all(&encode_vint_fixed_8(cluster_bytes)).map_err(fail)?;
        self.writer.seek(SeekFrom::Start(self.bytes_written)).map_err(fail)?;
        Ok(())
    }

    /// Returns `true` when this writer stages into a private sibling file until
    /// [`finalize`](Self::finalize).
    #[cfg_attr(not(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"))), allow(dead_code))]
    pub(crate) fn is_staged(&self) -> bool {
        self.writer.is_staged()
    }

    /// Closes the active cluster and patches the WebM `Duration` and `Segment` byte length.
    pub(crate) fn finalize(mut self, duration_ms: f64) -> Result<Option<Vec<u8>>, RecorderError> {
        self.close_cluster()?;
        let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't finalize WebM recording: {e}"));
        self.writer.flush().map_err(fail)?;

        let duration_ms = if duration_ms.is_finite() && duration_ms >= 0.0 { duration_ms } else { 0.0 };
        self.writer.seek(SeekFrom::Start(self.duration_value_pos)).map_err(fail)?;
        self.writer.write_all(&duration_ms.to_be_bytes()).map_err(fail)?;

        let segment_bytes = self.bytes_written.saturating_sub(self.segment_data_start);
        self.writer.seek(SeekFrom::Start(self.segment_size_pos)).map_err(fail)?;
        self.writer.write_all(&encode_vint_fixed_8(segment_bytes)).map_err(fail)?;
        self.writer.finish().map_err(fail)
    }
}

/// Linearly resamples interleaved `f32` PCM from `src_rate` to `dst_rate`.
#[cfg(test)]
pub(crate) fn resample_interleaved(
    input: &[f32],
    channels: usize,
    src_rate: u32,
    dst_rate: u32,
) -> Vec<f32> {
    if input.is_empty() || channels == 0 || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    let in_frames = input.len() / channels;
    if in_frames == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return input[..in_frames * channels].to_vec();
    }
    let out_frames = ((in_frames as u64).saturating_mul(u64::from(dst_rate)) / u64::from(src_rate)).max(1) as usize;
    let ratio = f64::from(src_rate) / f64::from(dst_rate);
    let mut out = Vec::with_capacity(out_frames * channels);
    for out_idx in 0..out_frames {
        let src_pos = out_idx as f64 * ratio;
        let idx0 = (src_pos.floor() as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (src_pos - idx0 as f64) as f32;
        for ch in 0..channels {
            let s0 = input[idx0 * channels + ch];
            let s1 = input[idx1 * channels + ch];
            out.push(s0 + (s1 - s0) * frac);
        }
    }
    out
}