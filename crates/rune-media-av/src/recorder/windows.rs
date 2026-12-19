//! Windows audio recording backend: captures live PCM via WASAPI (`AudioInputStream`,
//! `IAudioClient` / `IAudioCaptureClient`), writing 16-bit PCM WAV via [`WavFileWriter`],
//! M4A/AAC via Media Foundation `IMFSinkWriter` (loaded dynamically via `GetProcAddress` so no MF
//! DLL enters the import table), or Opus/WebM via dynamically loaded `opus.dll` / `libopus-0.dll`.

#![allow(unsafe_code)]

use super::container::{
    AudioSink, OPUS_DEFAULT_PRE_SKIP, OPUS_FRAME_SAMPLES, OPUS_SAMPLE_RATE, WavFileWriter,
    WebmFileWriter, f32_to_i16,
};
use super::control::StopOutcome;
use super::pcm;
use super::{MicPermission, Options, RecordFormat, RecorderError, Shared};
use crate::audio::wasapi::ComGuard;
use crate::audio::{AudioInputConfig, AudioInputStream};
use rune_core::machine::Attempt;
use std::ffi::{CStr, c_int, c_void};
use crate::win_com::mf::{
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_TRANSCODE_CONTAINERTYPE, MFAudioFormat_AAC, MFAudioFormat_PCM, MFMediaType_Audio,
    MFTranscodeContainerType_MPEG4,
};
use crate::win_com::{DxWrapper, HResult, hr_message, wide_nul, wide_os_nul};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use rune_win32::Win32::Foundation::HMODULE;
use rune_win32::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LoadLibraryExW,
};
use rune_win32::core::PCWSTR;

pub(super) const IS_SUPPORTED: bool = true;
pub(crate) use pcm::Session;
#[cfg(test)]
pub(super) use pcm::idle_session;

/// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION`.
const MF_VERSION: u32 = 0x0002_0070;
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
        open_windows_session(path_owned.as_deref(), &opts_owned)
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

fn open_windows_session(
    path: Option<&Path>,
    opts: &Options,
) -> Result<(AudioInputStream, Box<dyn AudioSink>), RecorderError> {
    if path.is_none() && opts.format == RecordFormat::Aac {
        return Err(RecorderError::Unsupported(
            "in-memory AAC recording isn't supported on Windows; use RecordFormat::Wav or RecordFormat::OpusWebM".into(),
        ));
    }
    let capture_rate = match opts.format {
        // Media Foundation's built-in AAC encoder accepts 44.1 kHz or 48 kHz.
        RecordFormat::Aac => {
            if opts.sample_rate == 44_100 { 44_100 } else { 48_000 }
        }
        RecordFormat::Wav => opts.sample_rate,
        RecordFormat::OpusWebM => OPUS_SAMPLE_RATE,
    };
    let channels = opts.channels.clamp(1, 2);
    let mut cfg = AudioInputConfig::new(capture_rate, channels)
        .buffer_duration(Duration::from_millis(500));
    if let Some(id) = opts.device_id.as_deref() {
        cfg = cfg.device_id(id);
    }

    match opts.format {
        RecordFormat::Aac => {
            SinkWriterApi::get().map_err(RecorderError::Backend)?;
        }
        RecordFormat::OpusWebM => {
            win_opus_fns().map_err(RecorderError::Unsupported)?;
        }
        RecordFormat::Wav => {}
    }

    // Verify the capture stream opens before creating the output file so a missing microphone or
    // denied permission never leaves an empty file behind.
    let stream = AudioInputStream::open(cfg)
        .map_err(|err| RecorderError::from_input(err, opts.device_id.as_deref()))?;

    let sink: Box<dyn AudioSink> = match opts.format {
        RecordFormat::Wav => match path {
            Some(p) => Box::new(WavFileWriter::create_with_privacy(p, capture_rate, channels, opts.private_file)?),
            None => Box::new(WavFileWriter::create_memory(capture_rate, channels)),
        },
        RecordFormat::Aac => {
            let p = path.ok_or_else(|| {
                RecorderError::Unsupported(
                    "in-memory AAC recording isn't supported on Windows; use RecordFormat::Wav or RecordFormat::OpusWebM".into(),
                )
            })?;
            Box::new(MfAacSink::create(p, capture_rate, channels).map_err(RecorderError::Backend)?)
        }
        RecordFormat::OpusWebM => Box::new(WinOpusWebmSink::create(path, channels, opts.private_file)?),
    };
    Ok((stream, sink))
}

// ============================================================================
// Media Foundation Sink Writer (M4A / AAC)
// ============================================================================

type MfStartupFn = unsafe extern "system" fn(u32, u32) -> HResult;
type MfCreateAttributesFn = unsafe extern "system" fn(*mut *mut c_void, u32) -> HResult;
type MfCreateMediaTypeFn = unsafe extern "system" fn(*mut *mut c_void) -> HResult;
type MfCreateMemoryBufferFn = unsafe extern "system" fn(u32, *mut *mut c_void) -> HResult;
type MfCreateSampleFn = unsafe extern "system" fn(*mut *mut c_void) -> HResult;
type MfCreateSinkWriterFromUrlFn =
    unsafe extern "system" fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void) -> HResult;

struct SinkWriterApi {
    create_attributes: MfCreateAttributesFn,
    create_media_type: MfCreateMediaTypeFn,
    create_memory_buffer: MfCreateMemoryBufferFn,
    create_sample: MfCreateSampleFn,
    create_sink_writer: MfCreateSinkWriterFromUrlFn,
}

static SINK_WRITER_API: OnceLock<Result<SinkWriterApi, String>> = OnceLock::new();

/// Looks up `name` in `module` as a function pointer of type `F`.
///
/// # Safety
/// `F` must match the exact ABI signature of the exported symbol `name`.
unsafe fn lookup_symbol<F: Copy>(module: HMODULE, name: &CStr) -> Option<F> {
    // SAFETY: `module` is a live process-cached HMODULE and `name` is NUL-terminated.
    let proc = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&proc));
    // SAFETY: caller guarantees `F` matches the symbol's signature.
    Some(unsafe { std::mem::transmute_copy(&proc) })
}

impl SinkWriterApi {
    fn get() -> Result<&'static Self, String> {
        SINK_WRITER_API.get_or_init(Self::load).as_ref().map_err(Clone::clone)
    }

    fn load() -> Result<Self, String> {
        let missing = || {
            "Media Foundation isn't installed (a Windows N edition without the Media Feature Pack)"
                .to_string()
        };
        let plat = rune_gpu::d3d11_interop::load_system_dll("mfplat.dll").ok_or_else(missing)?;
        let rw = rune_gpu::d3d11_interop::load_system_dll("mfreadwrite.dll").ok_or_else(missing)?;
        // SAFETY: Every symbol name and function-pointer type matches Microsoft's Media Foundation
        // SDK declarations (`mfapi.h` / `mfreadwrite.h`).
        unsafe {
            let startup: MfStartupFn = lookup_symbol(plat, c"MFStartup").ok_or_else(missing)?;
            let api = Self {
                create_attributes: lookup_symbol(plat, c"MFCreateAttributes").ok_or_else(missing)?,
                create_media_type: lookup_symbol(plat, c"MFCreateMediaType").ok_or_else(missing)?,
                create_memory_buffer: lookup_symbol(plat, c"MFCreateMemoryBuffer")
                    .ok_or_else(missing)?,
                create_sample: lookup_symbol(plat, c"MFCreateSample").ok_or_else(missing)?,
                create_sink_writer: lookup_symbol(rw, c"MFCreateSinkWriterFromURL")
                    .ok_or_else(missing)?,
            };
            // Held process-wide in `SINK_WRITER_API`'s `OnceLock` with no matching `MFShutdown`
            // so process teardown never deadlocks under loader lock during DLL unload.
            startup(MF_VERSION, 0)
                .ok()
                .map_err(|e| format!("Media Foundation didn't start: {}", hr_message(e)))?;
            Ok(api)
        }
    }

    fn attributes(&self, initial_size: u32) -> Result<IMFAttributes, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: `MFCreateAttributes` writes one owned COM reference into `raw` on success.
        unsafe {
            (self.create_attributes)(&mut raw, initial_size)
                .ok()
                .map_err(|e| format!("couldn't create Media Foundation attributes: {}", hr_message(e)))?;
            IMFAttributes::from_raw_opt(raw)
                .ok_or_else(|| "Media Foundation returned null attributes".to_string())
        }
    }

    fn media_type(&self) -> Result<IMFMediaType, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: `MFCreateMediaType` writes one owned COM reference into `raw` on success.
        unsafe {
            (self.create_media_type)(&mut raw)
                .ok()
                .map_err(|e| format!("couldn't create Media Foundation media type: {}", hr_message(e)))?;
            IMFMediaType::from_raw_opt(raw)
                .ok_or_else(|| "Media Foundation returned null media type".to_string())
        }
    }

    fn memory_buffer(&self, max_len: u32) -> Result<IMFMediaBuffer, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: `MFCreateMemoryBuffer` writes one owned COM reference into `raw` on success.
        unsafe {
            (self.create_memory_buffer)(max_len, &mut raw)
                .ok()
                .map_err(|e| format!("couldn't allocate Media Foundation buffer: {}", hr_message(e)))?;
            IMFMediaBuffer::from_raw_opt(raw)
                .ok_or_else(|| "Media Foundation returned null buffer".to_string())
        }
    }

    fn sample(&self) -> Result<IMFSample, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: `MFCreateSample` writes one owned COM reference into `raw` on success.
        unsafe {
            (self.create_sample)(&mut raw)
                .ok()
                .map_err(|e| format!("couldn't create Media Foundation sample: {}", hr_message(e)))?;
            IMFSample::from_raw_opt(raw)
                .ok_or_else(|| "Media Foundation returned null sample".to_string())
        }
    }
}

struct MfAacSink {
    api: &'static SinkWriterApi,
    writer: IMFSinkWriter,
    stream_index: u32,
    sample_rate: u32,
    channels: u16,
    frames_written: u64,
    pcm_bytes: Vec<u8>,
    /// Declared last so `IMFSinkWriter` releases before `CoUninitialize`.
    _com: ComGuard,
}

impl MfAacSink {
    fn create(path: &Path, sample_rate: u32, channels: u16) -> Result<Self, String> {
        let com = ComGuard::init()?;
        let api = SinkWriterApi::get()?;
        let channels = channels.clamp(1, 2);

        let attrs = api.attributes(1)?;
        // SAFETY: `attrs` is a live thread-local `IMFAttributes`.
        unsafe {
            attrs
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                .map_err(|e| format!("couldn't configure MP4 container: {}", hr_message(e)))?;
        }

        let wide = wide_os_nul(path.as_os_str());
        let mut writer_raw = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16, `attrs` is valid, and `MFCreateSinkWriterFromURL`
        // returns one owned `IMFSinkWriter` pointer in `writer_raw` on success.
        let writer = unsafe {
            (api.create_sink_writer)(
                wide.as_ptr(),
                std::ptr::null_mut(),
                attrs.as_raw(),
                &mut writer_raw,
            )
            .ok()
            .map_err(|e| format!("couldn't create {}: {}", path.display(), hr_message(e)))?;
            IMFSinkWriter::from_raw_opt(writer_raw)
                .ok_or_else(|| format!("couldn't create {}: null sink writer", path.display()))?
        };

        let out_type = api.media_type()?;
        let avg_bytes_per_sec = if channels == 1 { 12_000 } else { 16_000 };
        // SAFETY: `out_type` is a live `IMFMediaType` configured for MPEG-4 AAC-LC audio.
        unsafe {
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|()| out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels)))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes_per_sec))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0))
                .and_then(|()| out_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29))
                .map_err(|e| format!("couldn't configure AAC output type: {}", hr_message(e)))?;
        }

        // SAFETY: `writer` and `out_type` are valid COM objects on this COM-initialized thread.
        let stream_index = unsafe { writer.AddStream(&out_type) }
            .map_err(|e| format!("couldn't add AAC stream to sink writer: {}", hr_message(e)))?;

        let in_type = api.media_type()?;
        let block_align = u32::from(channels) * 2;
        let pcm_byte_rate = sample_rate.saturating_mul(block_align);
        // SAFETY: `in_type` is a live `IMFMediaType` configured for 16-bit interleaved PCM.
        unsafe {
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|()| in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM))
                .and_then(|()| in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
                .and_then(|()| in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate))
                .and_then(|()| in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels)))
                .and_then(|()| in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align))
                .and_then(|()| in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, pcm_byte_rate))
                .map_err(|e| format!("couldn't configure PCM input type: {}", hr_message(e)))?;
            writer
                .SetInputMediaType(stream_index, &in_type, None::<&IMFAttributes>)
                .map_err(|e| format!("couldn't set PCM input type on sink writer: {}", hr_message(e)))?;
            writer
                .BeginWriting()
                .map_err(|e| format!("couldn't begin writing AAC recording: {}", hr_message(e)))?;
        }

        Ok(Self {
            api,
            writer,
            stream_index,
            sample_rate,
            channels,
            frames_written: 0,
            pcm_bytes: Vec::new(),
            _com: com,
        })
    }
}

impl MfAacSink {
    fn write_pcm_inner(&mut self, samples: &[f32]) -> Result<(), String> {
        let ch = usize::from(self.channels);
        let frames = samples.len() / ch;
        if frames == 0 {
            return Ok(());
        }
        let aligned = &samples[..frames * ch];
        self.pcm_bytes.clear();
        self.pcm_bytes.reserve(aligned.len() * 2);
        for &s in aligned {
            self.pcm_bytes.extend_from_slice(&f32_to_i16(s).to_le_bytes());
        }
        let byte_len = u32::try_from(self.pcm_bytes.len())
            .map_err(|_| "audio sample buffer exceeded 4 GiB".to_string())?;

        let buffer = self.api.memory_buffer(byte_len)?;
        let mut dst = std::ptr::null_mut();
        let mut max_len = 0u32;
        // SAFETY: Locks `buffer` for writing, copies `pcm_bytes` into the verified extent, and
        // unlocks unconditionally before returning or submitting the buffer.
        unsafe {
            buffer
                .Lock(&mut dst, Some(&mut max_len), None)
                .map_err(|e| format!("couldn't lock Media Foundation buffer: {}", hr_message(e)))?;
            if dst.is_null() || max_len < byte_len {
                buffer.Unlock().ok();
                return Err("Media Foundation returned an undersized audio buffer".into());
            }
            std::ptr::copy_nonoverlapping(self.pcm_bytes.as_ptr(), dst, self.pcm_bytes.len());
            buffer
                .Unlock()
                .map_err(|e| format!("couldn't unlock Media Foundation buffer: {}", hr_message(e)))?;
            buffer
                .SetCurrentLength(byte_len)
                .map_err(|e| format!("couldn't set Media Foundation buffer length: {}", hr_message(e)))?;
        }

        let sample = self.api.sample()?;
        let pts_hns =
            (u128::from(self.frames_written) * 10_000_000 / u128::from(self.sample_rate)) as i64;
        let dur_hns = (frames as u128 * 10_000_000 / u128::from(self.sample_rate)) as i64;
        // SAFETY: `sample`, `buffer`, and `self.writer` are live COM objects on this thread.
        unsafe {
            sample
                .AddBuffer(&buffer)
                .and_then(|()| sample.SetSampleTime(pts_hns))
                .and_then(|()| sample.SetSampleDuration(dur_hns))
                .and_then(|()| self.writer.WriteSample(self.stream_index, &sample))
                .map_err(|e| format!("couldn't write AAC audio sample: {}", hr_message(e)))?;
        }
        self.frames_written += frames as u64;
        Ok(())
    }

}

impl AudioSink for MfAacSink {
    fn write_pcm(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        self.write_pcm_inner(samples).map_err(RecorderError::Backend)
    }

    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>, RecorderError> {
        // SAFETY: `self.writer` is live and `BeginWriting` succeeded; `Finalize` flushes the AAC
        // encoder and writes the MP4 `moov` atom.
        unsafe { self.writer.Finalize() }
            .map(|()| None)
            .map_err(|e| RecorderError::Backend(format!("couldn't finalize AAC recording: {}", hr_message(e))))
    }
}

// ============================================================================
// Dynamic Opus/WebM encoder (`opus.dll` / `libopus-0.dll` + pure-Rust WebM mux)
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

static WIN_OPUS_FNS: OnceLock<Result<OpusFns, String>> = OnceLock::new();

fn win_opus_fns() -> Result<OpusFns, String> {
    WIN_OPUS_FNS
        .get_or_init(|| {
            for dll in ["opus.dll", "libopus-0.dll"] {
                let wide = wide_nul(dll);
                // SAFETY: Loads an optional runtime Opus DLL using safe default search directories
                // (never the current working directory). Kept loaded for process lifetime.
                let module = unsafe {
                    LoadLibraryExW(
                        wide.as_ptr(),
                        std::ptr::null_mut(),
                        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                    )
                };
                if module.is_null() {
                    continue;
                }
                // SAFETY: Symbol signatures match `<opus/opus.h>` C ABI.
                unsafe {
                    if let (Some(create), Some(encode_float), Some(destroy)) = (
                        lookup_symbol::<OpusCreateFn>(module, c"opus_encoder_create"),
                        lookup_symbol::<OpusEncodeFloatFn>(module, c"opus_encode_float"),
                        lookup_symbol::<OpusDestroyFn>(module, c"opus_encoder_destroy"),
                    ) {
                        return Ok(OpusFns { create, encode_float, destroy });
                    }
                }
            }
            Err("Opus/WebM recording on Windows requires opus.dll or libopus-0.dll; use RecordFormat::Aac or RecordFormat::Wav".into())
        })
        .clone()
}

struct WinOpusWebmSink {
    api: OpusFns,
    encoder: *mut c_void,
    webm: Option<WebmFileWriter>,
    channels: u16,
    pending: Vec<f32>,
    packet_buf: Vec<u8>,
    frames_encoded: u64,
}

impl Drop for WinOpusWebmSink {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            // SAFETY: `self.encoder` was created by `opus_encoder_create` and is destroyed once.
            unsafe { (self.api.destroy)(self.encoder) };
            self.encoder = std::ptr::null_mut();
        }
    }
}

impl WinOpusWebmSink {
    fn create(path: Option<&Path>, channels: u16, private_file: bool) -> Result<Self, RecorderError> {
        let api = win_opus_fns().map_err(RecorderError::Unsupported)?;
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

impl AudioSink for WinOpusWebmSink {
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