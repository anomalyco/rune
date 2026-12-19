//! Linux audio recording backend: captures live PCM via [`AudioInputStream`] (runtime-`dlopen`
//! PipeWire/PulseAudio `libpulse-simple.so.0` with ALSA `libasound.so.2` fallback — zero `-dev`
//! build dependencies), writing 16-bit PCM WAV via [`WavFileWriter`] or Opus/WebM via
//! runtime-`dlopen` `libopus.so.0` + pure-Rust [`WebmFileWriter`].

#![allow(unsafe_code)]

use super::container::{
    AudioSink, OPUS_DEFAULT_PRE_SKIP, OPUS_FRAME_SAMPLES, OPUS_SAMPLE_RATE, WavFileWriter,
    WebmFileWriter,
};
use super::control::StopOutcome;
use super::pcm;
use super::{MicPermission, Options, RecordFormat, RecorderError, Shared};
use crate::audio::{AudioInputConfig, AudioInputStream};
use rune_core::machine::Attempt;
use std::ffi::{CStr, c_int, c_void};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub(super) const IS_SUPPORTED: bool = true;
pub(crate) use pcm::Session;
#[cfg(test)]
pub(super) use pcm::idle_session;

/// `OPUS_APPLICATION_AUDIO` from `<opus/opus_defines.h>`.
const OPUS_APPLICATION_AUDIO: c_int = 2049;
/// Maximum encoded Opus packet buffer size in bytes.
const MAX_OPUS_PACKET_BYTES: usize = 4_000;

pub(super) fn permission() -> MicPermission {
    MicPermission::Granted
}

pub(super) fn request_permission(callback: Box<dyn FnOnce(MicPermission) + Send>) {
    callback(MicPermission::Granted);
}

pub(super) fn preflight() -> Result<(), RecorderError> {
    Ok(())
}

pub(super) fn start(
    shared: &Arc<Shared>,
    attempt: Attempt,
    path: Option<&Path>,
    opts: &Options,
) -> Result<Session, RecorderError> {
    let path_owned = path.map(Path::to_path_buf);
    let path_for_pcm = path_owned.clone();
    let opts_owned = opts.clone();
    let max_duration = opts.max_duration;
    pcm::start_with(shared, attempt, path_for_pcm, max_duration, move || {
        open_linux_session(path_owned.as_deref(), &opts_owned)
    })
}

pub(super) fn pause(session: &Session) {
    pcm::pause(session);
}

pub(super) fn resume(session: &Session) {
    pcm::resume(session);
}

pub(super) fn stop(_shared: &Arc<Shared>, _attempt: Attempt, session: Session) -> StopOutcome {
    StopOutcome::Ready(pcm::stop(session))
}

pub(super) fn finish(session: Session) {
    pcm::finish(session);
}

pub(super) fn cancel(session: Session) {
    pcm::cancel(session);
}

fn open_linux_session(
    path: Option<&Path>,
    opts: &Options,
) -> Result<(AudioInputStream, Box<dyn AudioSink>), RecorderError> {
    let capture_rate = match opts.format {
        RecordFormat::Aac => {
            return Err(RecorderError::Unsupported(
                "AAC recording isn't supported on Linux; use RecordFormat::OpusWebM or RecordFormat::Wav".into(),
            ));
        }
        RecordFormat::OpusWebM => {
            linux_opus_fns().map_err(RecorderError::Unsupported)?;
            OPUS_SAMPLE_RATE
        }
        RecordFormat::Wav => opts.sample_rate,
    };
    let channels = opts.channels.clamp(1, 2);
    let mut cfg = AudioInputConfig::new(capture_rate, channels)
        .buffer_duration(Duration::from_millis(500));
    if let Some(id) = opts.device_id.as_deref() {
        cfg = cfg.device_id(id);
    }

    let stream = AudioInputStream::open(cfg)
        .map_err(|err| RecorderError::from_input(err, opts.device_id.as_deref()))?;

    let sink: Box<dyn AudioSink> = match opts.format {
        RecordFormat::Wav => match path {
            Some(p) => Box::new(WavFileWriter::create_with_privacy(p, capture_rate, channels, opts.private_file)?),
            None => Box::new(WavFileWriter::create_memory(capture_rate, channels)),
        },
        RecordFormat::OpusWebM => Box::new(LinuxOpusWebmSink::create(path, channels, opts.private_file)?),
        RecordFormat::Aac => {
            return Err(RecorderError::Unsupported(
                "AAC recording isn't supported on Linux; use RecordFormat::OpusWebM or RecordFormat::Wav".into(),
            ));
        }
    };
    Ok((stream, sink))
}

// ============================================================================
// Runtime-`dlopen` `libopus.so.0` + pure-Rust WebM container muxer
// ============================================================================

type OpusCreateFn = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
type OpusEncodeFloatFn = unsafe extern "C" fn(*mut c_void, *const f32, c_int, *mut u8, i32) -> i32;
type OpusDestroyFn = unsafe extern "C" fn(*mut c_void);

#[derive(Clone, Copy)]
struct OpusFns {
    create: OpusCreateFn,
    encode_float: OpusEncodeFloatFn,
    destroy: OpusDestroyFn,
}

static LINUX_OPUS_FNS: OnceLock<Result<OpusFns, String>> = OnceLock::new();

/// Resolves a function pointer `symbol` from an open `dlopen` handle.
///
/// # Safety
/// `handle` must be non-null and valid for the process lifetime, and `F` must match the exact C
/// ABI of `symbol`.
unsafe fn dlsym_opus<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` is valid for process lifetime and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `F` matches `symbol`'s ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

fn linux_opus_fns() -> Result<OpusFns, String> {
    LINUX_OPUS_FNS
        .get_or_init(|| {
            // SAFETY: Loads `libopus.so.0` locally for the lifetime of the process without
            // requiring libopus development headers at build time.
            let handle = unsafe { libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if handle.is_null() {
                return Err("Opus/WebM recording on Linux requires libopus (libopus.so.0); install libopus or use RecordFormat::Wav".into());
            }
            // SAFETY: Symbol signatures match `<opus/opus.h>` C ABI.
            unsafe {
                let (Some(create), Some(encode_float), Some(destroy)) = (
                    dlsym_opus::<OpusCreateFn>(handle, c"opus_encoder_create"),
                    dlsym_opus::<OpusEncodeFloatFn>(handle, c"opus_encode_float"),
                    dlsym_opus::<OpusDestroyFn>(handle, c"opus_encoder_destroy"),
                ) else {
                    return Err("libopus.so.0 is missing required Opus encoder symbols".into());
                };
                Ok(OpusFns { create, encode_float, destroy })
            }
        })
        .clone()
}

struct LinuxOpusWebmSink {
    api: OpusFns,
    encoder: *mut c_void,
    webm: Option<WebmFileWriter>,
    channels: u16,
    pending: Vec<f32>,
    packet_buf: Vec<u8>,
    frames_encoded: u64,
}

impl Drop for LinuxOpusWebmSink {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            // SAFETY: `self.encoder` came from `opus_encoder_create` and is destroyed once here.
            unsafe { (self.api.destroy)(self.encoder) };
            self.encoder = std::ptr::null_mut();
        }
    }
}

impl LinuxOpusWebmSink {
    fn create(path: Option<&Path>, channels: u16, private_file: bool) -> Result<Self, RecorderError> {
        let api = linux_opus_fns().map_err(RecorderError::Unsupported)?;
        let channels = channels.clamp(1, 2);
        let mut err: c_int = 0;
        // SAFETY: `api.create` is `opus_encoder_create`; `err` is valid writable storage.
        let encoder = unsafe {
            (api.create)(OPUS_SAMPLE_RATE as i32, c_int::from(channels), OPUS_APPLICATION_AUDIO, &mut err)
        };
        if encoder.is_null() || err != 0 {
            return Err(RecorderError::Backend(format!("couldn't initialize Opus encoder (error {err})")));
        }
        let webm_res = match path {
            Some(p) => WebmFileWriter::create_with_privacy(p, OPUS_SAMPLE_RATE, channels, OPUS_DEFAULT_PRE_SKIP, private_file),
            None => WebmFileWriter::create_memory(OPUS_SAMPLE_RATE, channels, OPUS_DEFAULT_PRE_SKIP),
        };
        let webm = match webm_res {
            Ok(w) => w,
            Err(e) => {
                // SAFETY: `encoder` was created above and must be freed on file-creation failure.
                unsafe { (api.destroy)(encoder) };
                return Err(e);
            }
        };
        Ok(Self {
            api,
            encoder,
            webm: Some(webm),
            channels,
            pending: Vec::with_capacity(OPUS_FRAME_SAMPLES * usize::from(channels) * 2),
            packet_buf: vec![0u8; MAX_OPUS_PACKET_BYTES],
            frames_encoded: 0,
        })
    }

    fn encode_frame(&mut self, frame: &[f32]) -> Result<(), RecorderError> {
        // SAFETY: `self.encoder` is live, `frame` holds `OPUS_FRAME_SAMPLES * channels` floats,
        // and `self.packet_buf` holds `MAX_OPUS_PACKET_BYTES` writable bytes.
        let written = unsafe {
            (self.api.encode_float)(
                self.encoder,
                frame.as_ptr(),
                OPUS_FRAME_SAMPLES as c_int,
                self.packet_buf.as_mut_ptr(),
                self.packet_buf.len() as i32,
            )
        };
        if written < 0 {
            return Err(RecorderError::Backend(format!("Opus encoding failed (error {written})")));
        }
        let ts_ms = self.frames_encoded * 1_000 / u64::from(OPUS_SAMPLE_RATE);
        if let Some(webm) = self.webm.as_mut() {
            webm.write_packet(ts_ms, &self.packet_buf[..written as usize])?;
        }
        self.frames_encoded += OPUS_FRAME_SAMPLES as u64;
        Ok(())
    }
}

impl AudioSink for LinuxOpusWebmSink {
    fn is_staged(&self) -> bool {
        self.webm.as_ref().is_some_and(WebmFileWriter::is_staged)
    }

    fn write_pcm(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        self.pending.extend_from_slice(samples);
        let frame_samples = OPUS_FRAME_SAMPLES * usize::from(self.channels);
        let mut consumed = 0usize;
        while self.pending.len() - consumed >= frame_samples {
            let chunk: Vec<f32> = self.pending[consumed..consumed + frame_samples].to_vec();
            self.encode_frame(&chunk)?;
            consumed += frame_samples;
        }
        if consumed > 0 {
            self.pending.drain(..consumed);
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Option<Vec<u8>>, RecorderError> {
        let ch = usize::from(self.channels);
        let frame_samples = OPUS_FRAME_SAMPLES * ch;
        let tail_frames = self.pending.len() / ch;
        let total_frames = self.frames_encoded + tail_frames as u64;
        if tail_frames > 0 {
            let mut padded = vec![0.0f32; frame_samples];
            let copy_len = (tail_frames * ch).min(frame_samples);
            padded[..copy_len].copy_from_slice(&self.pending[..copy_len]);
            self.encode_frame(&padded)?;
        }
        let duration_ms = total_frames as f64 * 1_000.0 / f64::from(OPUS_SAMPLE_RATE);
        match self.webm.take() {
            Some(webm) => webm.finalize(duration_ms),
            None => Ok(None),
        }
    }
}