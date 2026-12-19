//! The fake microphone headless runs record from, and the WAV files it reads and writes.
use super::{MicPermission, RecorderError};
use crate::audio::clip::MAX_CLIP_SAMPLES;
use crate::audio::scrub::sanitize_sample;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The default fake input's sample rate.
const RATE: u32 = 48_000;
/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

/// A microphone for headless runs and tests: recorders started where no window has run (and
/// any recorder given one with [`Recorder::fake`](super::Recorder::fake)) record from it
/// instead of a device. It never opens a device, never asks for permission and never makes a
/// sound. Elapsed time follows the virtual clock, levels come from its samples, and `stop`
/// writes them to a 16-bit mono WAV that [`Player::audio`](crate::Player::audio) can open.
///
/// Its input loops when the recording outlasts it. With none installed, headless recorders
/// hear [`FakeMicrophone::default`]: a 220 Hz tone that swells and fades every 1.6 s, so a
/// meter in `--frames` output moves.
///
/// ```
/// use rune_media_av::{FakeMicrophone, MicPermission};
/// // Recorders started on this thread now hear a -6 dBFS 1 kHz sine.
/// FakeMicrophone::sine(1000.0, 0.5).install();
/// // Or test the denied path.
/// FakeMicrophone::silence().permission(MicPermission::Denied).install();
/// ```
#[derive(Clone, Debug)]
pub struct FakeMicrophone {
    signal: Signal,
    pub(super) permission: MicPermission,
    pub(super) answer: MicPermission,
    pub(super) unplug: Option<f64>,
}

#[derive(Clone, Debug)]
enum Signal {
    Swell,
    Silence,
    Sine { hz: f32, amplitude: f32 },
    Samples { rate: u32, samples: Arc<[f32]> },
    Wav(PathBuf),
}

impl Default for FakeMicrophone {
    /// A 220 Hz tone whose amplitude swells from silence to 0.3 and back every 1.6 s.
    fn default() -> Self {
        Self::with(Signal::Swell)
    }
}

rune_core::tls::thread_local! {
    static INSTALLED: std::cell::RefCell<Option<FakeMicrophone>> = const { std::cell::RefCell::new(None) };
}

impl FakeMicrophone {
    fn with(signal: Signal) -> Self {
        Self { signal, permission: MicPermission::Granted, answer: MicPermission::Granted, unplug: None }
    }
    /// Digital silence.
    pub fn silence() -> Self {
        Self::with(Signal::Silence)
    }
    /// A steady sine at `hz` with peak `amplitude` (1 is full scale), sampled at 48 kHz.
    pub fn sine(hz: f32, amplitude: f32) -> Self {
        Self::with(Signal::Sine { hz, amplitude })
    }
    /// Mono samples at `rate` Hz (-1 to 1).
    pub fn samples(rate: u32, samples: impl Into<Vec<f32>>) -> Self {
        Self::with(Signal::Samples { rate: rate.max(1), samples: samples.into().into() })
    }
    /// A WAV file (8, 16, 24 or 32-bit PCM, or 32-bit float), mixed to mono, read when a
    /// recording starts. A file that can't be read fails the recording with the reason.
    pub fn wav(path: impl Into<PathBuf>) -> Self {
        Self::with(Signal::Wav(path.into()))
    }
    /// What [`Recorder::permission`](super::Recorder::permission) reports (default
    /// `Granted`). Starting with `Denied` or `Restricted` fails as a real microphone would.
    pub fn permission(mut self, permission: MicPermission) -> Self {
        self.permission = permission;
        self
    }
    /// How a permission request resolves while the permission is `Undetermined` (default
    /// `Granted`). Like the system's answer, it sticks.
    pub fn answers(mut self, answer: MicPermission) -> Self {
        self.answer = answer;
        self
    }
    /// The microphone goes away after `seconds` of recording, as when a headset is unplugged:
    /// the recorder keeps what it captured and reports
    /// [`RecorderState::Interrupted`](super::RecorderState::Interrupted).
    pub fn unplug_after(mut self, seconds: f64) -> Self {
        if seconds.is_finite() {
            self.unplug = Some(seconds.max(0.0));
        }
        self
    }
    /// Recorders started on this thread while no window has run hear this microphone.
    pub fn install(self) {
        INSTALLED.with_borrow_mut(|m| *m = Some(self));
    }
    /// Back to [`FakeMicrophone::default`] on this thread.
    pub fn uninstall() {
        INSTALLED.with_borrow_mut(|m| *m = None);
    }

    pub(super) fn installed() -> Self {
        INSTALLED.with_borrow(|m| m.clone()).unwrap_or_default()
    }
    /// Answers a permission request on the installed microphone, which remembers the answer.
    pub(super) fn request_installed() -> MicPermission {
        INSTALLED.with_borrow_mut(|m| m.get_or_insert_with(Self::default).resolve())
    }
    pub(super) fn resolve(&mut self) -> MicPermission {
        if self.permission == MicPermission::Undetermined {
            self.permission = self.answer;
        }
        self.permission
    }

    /// The samples to record from, read once per recording.
    pub(super) fn open(&self) -> Result<Input, RecorderError> {
        Ok(match &self.signal {
            Signal::Swell => Input { rate: RATE, kind: Kind::Swell },
            Signal::Silence => Input { rate: RATE, kind: Kind::Silence },
            Signal::Sine { hz, amplitude } => Input { rate: RATE, kind: Kind::Sine { hz: *hz as f64, amplitude: *amplitude as f64 } },
            Signal::Samples { rate, samples } => Input { rate: *rate, kind: Kind::Samples(samples.clone()) },
            Signal::Wav(path) => {
                let (rate, samples) = read_wav(path).map_err(RecorderError::Io)?;
                Input { rate, kind: Kind::Samples(samples.into()) }
            }
        })
    }
}

pub(super) struct Input {
    pub rate: u32,
    kind: Kind,
}

enum Kind {
    Swell,
    Silence,
    Sine { hz: f64, amplitude: f64 },
    Samples(Arc<[f32]>),
}

impl Input {
    /// Sample `i`, looping a finite input.
    pub fn sample(&self, i: u64) -> f32 {
        let t = i as f64 / self.rate as f64;
        let tau = std::f64::consts::TAU;
        let raw = match &self.kind {
            Kind::Silence => 0.0,
            Kind::Sine { hz, amplitude } => {
                if !hz.is_finite() || !amplitude.is_finite() {
                    return 0.0;
                }
                (amplitude * (tau * hz * t).sin()) as f32
            }
            Kind::Swell => (0.3 * (0.5 - 0.5 * (tau * t / 1.6).cos()) * (tau * 220.0 * t).sin()) as f32,
            Kind::Samples(s) if s.is_empty() => 0.0,
            Kind::Samples(s) => s[(i % s.len() as u64) as usize],
        };
        sanitize_sample(raw)
    }
}

fn wav_data_bytes(frames: u64) -> Result<u32, RecorderError> {
    let bytes = frames
        .checked_mul(2)
        .filter(|b| *b <= u32::MAX as u64 - 36)
        .ok_or_else(|| RecorderError::Io("the recording is too long for a WAV file".to_string()))?;
    Ok(bytes as u32)
}

fn encode_wav_into<W: Write>(mut out: W, input: &Input, frames: u64, data_bytes: u32) -> std::io::Result<()> {
    out.write_all(&wav_header(input.rate, data_bytes))?;
    for i in 0..frames {
        let clamped = sanitize_sample(input.sample(i)).clamp(-1.0, 1.0);
        let s = (clamped * 32767.0).round() as i16;
        out.write_all(&s.to_le_bytes())?;
    }
    out.flush()
}

/// Opens a uniquely named staged sibling file (`create_new(true)`, mode `0o600` on Unix) for
/// `path`, deferring atomic replacement of `path` until [`write_wav_file`] completes.
pub(super) fn stage_wav(path: &Path) -> Result<super::container::OutputFile, RecorderError> {
    super::container::OutputFile::create(path, true)
        .map_err(|e| RecorderError::Io(format!("couldn't write {}: {e}", path.display())))
}

/// Writes the first `frames` samples of `input` into an already-opened
/// [`OutputFile`](super::container::OutputFile) for `path`, finalizing (and atomically renaming
/// into place if staged) once flushed.
pub(super) fn write_wav_file(
    path: &Path,
    file: super::container::OutputFile,
    input: &Input,
    frames: u64,
) -> Result<(), RecorderError> {
    let fail = |e: std::io::Error| RecorderError::Io(format!("couldn't write {}: {e}", path.display()));
    let data_bytes = wav_data_bytes(frames)?;
    let mut writer = BufWriter::new(file);
    encode_wav_into(&mut writer, input, frames, data_bytes).map_err(fail)?;
    writer
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)
        .and_then(super::container::OutputFile::finish)
        .map_err(fail)
}

/// Writes the first `frames` samples of `input` to a 16-bit mono WAV file. When `private_file`
/// is `true`, stages into a unique sibling file (`create_new(true)`, mode `0o600` on Unix) and
/// atomically renames it into place once flushed.
pub(super) fn write_wav(path: &Path, input: &Input, frames: u64, private_file: bool) -> Result<(), RecorderError> {
    wav_data_bytes(frames)?;
    let file = super::container::OutputFile::create(path, private_file)
        .map_err(|e| RecorderError::Io(format!("couldn't write {}: {e}", path.display())))?;
    write_wav_file(path, file, input, frames)
}

/// Encodes the first `frames` samples of `input` into an in-memory 16-bit mono WAV container.
pub(super) fn write_wav_bytes(input: &Input, frames: u64) -> Result<Vec<u8>, RecorderError> {
    let data_bytes = wav_data_bytes(frames)?;
    let total = usize::try_from(44 + u64::from(data_bytes))
        .map_err(|_| RecorderError::Io("the recording is too long for an in-memory WAV buffer".to_string()))?;
    let mut buf = Vec::with_capacity(total);
    encode_wav_into(&mut buf, input, frames, data_bytes)
        .map_err(|e| RecorderError::Io(format!("couldn't encode WAV buffer: {e}")))?;
    Ok(buf)
}

fn wav_header(rate: u32, data: u32) -> [u8; 44] {
    super::container::wav_header(rate, 1, data)
}

/// Reads a PCM or float WAV, mixed to mono: (sample rate, samples).
pub(crate) fn read_wav(path: &Path) -> Result<(u32, Vec<f32>), String> {
    // `fs::read` sizes the buffer from the file's metadata, so the WAV lands in one allocation.
    let bytes = std::fs::read(path).map_err(|e| wav_err("couldn't read ", path, &e))?;
    parse_wav(&bytes).map_err(|e| wav_err("", path, &e))
}

/// Formats a WAV read failure for `path` (`<prefix><path>: <e>`); outlined off the read path.
#[cold]
#[inline(never)]
fn wav_err(prefix: &str, path: &Path, e: &dyn std::fmt::Display) -> String {
    format!("{prefix}{}: {e}", path.display())
}

pub(super) fn parse_wav(b: &[u8]) -> Result<(u32, Vec<f32>), &'static str> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a WAV file");
    }
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (mut fmt, mut data) = (None, None);
    let mut at = 12usize;
    while at.saturating_add(8) <= b.len() {
        let len = u32_at(at + 4) as usize;
        let start = at + 8;
        let Some(end) = start.checked_add(len).filter(|&end| end <= b.len()) else {
            return Err("truncated WAV chunk");
        };
        match &b[at..at + 4] {
            b"fmt " if end - start >= 16 => fmt = Some(start..end),
            b"data" => data = Some(start..end),
            _ => {}
        }
        at = end.saturating_add(len & 1);
    }
    let (Some(fmt), Some(data)) = (fmt, data) else { return Err("no fmt or data chunk") };
    let fmt_slice = &b[fmt];
    let fmt_u16 = |i: usize| u16::from_le_bytes([fmt_slice[i], fmt_slice[i + 1]]);
    let fmt_u32 = |i: usize| u32::from_le_bytes([fmt_slice[i], fmt_slice[i + 1], fmt_slice[i + 2], fmt_slice[i + 3]]);
    let format = match fmt_u16(0) {
        0xFFFE => {
            if fmt_slice.len() < 40 {
                return Err("invalid fmt chunk");
            }
            let subformat = &fmt_slice[24..40];
            if subformat == SUBTYPE_PCM {
                1
            } else if subformat == SUBTYPE_IEEE_FLOAT {
                3
            } else {
                return Err("unsupported WAV sample format (use PCM or 32-bit float)");
            }
        }
        other => other,
    };
    let channels = fmt_u16(2) as usize;
    let rate = fmt_u32(4);
    let block_align = fmt_u16(12) as usize;
    let bits = fmt_u16(14);
    if channels == 0 || channels > 64 || rate == 0 || rate > 768_000 || bits == 0 || !bits.is_multiple_of(8) {
        return Err("invalid fmt chunk");
    }
    let width = (bits / 8) as usize;
    let Some(frame_bytes) = width.checked_mul(channels) else {
        return Err("invalid fmt chunk");
    };
    if block_align < frame_bytes {
        return Err("invalid fmt chunk");
    }
    let sample: fn(&[u8]) -> f32 = match (format, bits) {
        (1, 8) => |s| (s[0] as f32 - 128.0) / 128.0,
        (1, 16) => |s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
        (1, 24) => |s| (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |s| sanitize_sample(f32::from_le_bytes([s[0], s[1], s[2], s[3]])),
        _ => return Err("unsupported WAV sample format (use PCM or 32-bit float)"),
    };
    let data_slice = &b[data];
    if data_slice.len() / block_align > MAX_CLIP_SAMPLES {
        return Err("WAV file exceeds maximum sample count");
    }
    let samples = data_slice
        .chunks_exact(block_align)
        .map(|frame| {
            let sum = frame[..frame_bytes].chunks_exact(width).map(sample).sum::<f32>();
            sanitize_sample(sum / channels as f32)
        })
        .collect();
    Ok((rate, samples))
}

#[cfg(test)]
#[path = "fake_tests.rs"]
mod tests;
