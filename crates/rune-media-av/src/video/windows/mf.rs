//! Media Foundation: the source reader that opens and decodes a clip, and its library, loaded
//! with `LoadLibraryExW` the first time a clip opens so no MF DLL is in the import table.
//! Windows N editions without the Media Feature Pack have no `mfplat.dll`: every clip then
//! fails with a message saying so, and nothing else changes.

#![allow(unsafe_code)]

use super::super::Kind;
pub(super) use super::target::Target;
use crate::native_surface::ByteFrame;
use crate::win_com::mf::*;
use crate::win_com::{ComUnknown, DxWrapper, Guid, HResult, PropVariant, hr_message, wide_nul};
use std::sync::OnceLock;
use rune_win32::Win32::Foundation::HMODULE;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use rune_win32::Win32::System::Variant::VT_UI8;
use rune_win32::core::PCWSTR;

mod audio_tracks;
mod error;
mod foreign;

mod video_streams;

pub(super) use audio_tracks::{list_audio_tracks, list_audio_tracks_raw, select_audio_stream};
pub(super) use video_streams::{list_video_streams, list_video_streams_raw};
mod format;
mod reader_state;

pub(super) use error::no_decoder;
pub(super) use foreign::{open_audio, open_audio_with_cancel};
use error::{mf_message, open_error};
#[cfg(test)]
pub(super) use format::is_ten_bit_native_profile;
pub(super) use format::{Picture, Sound, sample_bytes};
pub(super) use reader_state::{ReaderEvent, ReaderState, SeekAction, step_reader};

/// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION`.
const MF_VERSION: u32 = 0x0002_0070;
/// 100 ns units per second, Media Foundation's clock.
pub(super) const TICKS: f64 = 10_000_000.0;
/// Software decoder worker-thread cap (`CODECAPI_AVDecNumWorkerThreads`). Left at its default
/// (`-1`), Microsoft's H.264 decoder (`msmpeg2vdec.dll`) spawns up to 16 threads per reader and
/// can deadlock inside `IMFSourceReader::ReadSample` after `SetCurrentPosition` when multiple
/// readers seek concurrently in the same process.
const DECODER_WORKER_THREADS: u32 = 2;

type Startup = unsafe extern "system" fn(u32, u32) -> HResult;
type CreateAttributes = unsafe extern "system" fn(*mut *mut core::ffi::c_void, u32) -> HResult;
type CreateMediaType = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HResult;
type CreateDeviceManager = unsafe extern "system" fn(*mut u32, *mut *mut core::ffi::c_void) -> HResult;
type CreateFile = unsafe extern "system" fn(MF_FILE_ACCESSMODE, MF_FILE_OPENMODE, MF_FILE_FLAGS, PCWSTR, *mut *mut core::ffi::c_void) -> HResult;
type CreateResolver = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HResult;
type CreateReaderFromSource = unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult;
type CreateAsyncResult = unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HResult;
type InvokeCallback = unsafe extern "system" fn(*mut core::ffi::c_void) -> HResult;

/// The attribute key an async byte-stream read stores its byte count under.
pub(super) const ASYNC_BYTES: Guid = Guid::from_u128(0x6d3b_29a4_57c1_4f0e_8c2a_9c6e_5f0a_1d43);

/// The few flat Media Foundation entry points; everything else is COM.
pub(super) struct Library {
    create_attributes: CreateAttributes,
    create_media_type: CreateMediaType,
    create_device_manager: CreateDeviceManager,
    create_file: CreateFile,
    create_resolver: CreateResolver,
    create_reader: CreateReaderFromSource,
    create_async_result: CreateAsyncResult,
    invoke_callback: InvokeCallback,
}

static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();

/// The byte count stored in an `IMFAsyncResult` by `async_read_result`.
pub(super) fn async_read_bytes(result: &IMFAsyncResult) -> u32 {
    // SAFETY: `result` is live and, for a stream read, its object is the attribute store made by
    // `async_read_result`. Its state is Media Foundation's own object, handed to `BeginRead`,
    // which belongs to the caller ending the read: never ours to touch.
    unsafe {
        result
            .GetObject()
            .ok()
            .and_then(|object| object.cast::<IMFAttributes>().ok())
            .and_then(|attributes| attributes.GetUINT32(&ASYNC_BYTES).ok())
            .unwrap_or(0)
    }
}

/// Loads Media Foundation and starts it, once per process.
pub(super) fn library() -> Result<&'static Library, String> {
    LIBRARY.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn load() -> Result<Library, String> {
    let missing = || "Media Foundation isn't installed (a Windows N edition without the Media Feature Pack)".to_string();
    let plat = system_library("mfplat.dll").ok_or_else(missing)?;
    let rw = system_library("mfreadwrite.dll").ok_or_else(missing)?;
    // SAFETY: each symbol is looked up by its documented name and cast to its documented signature.
    unsafe {
        let startup: Startup = symbol(plat, c"MFStartup").ok_or_else(missing)?;
        let library = Library {
            create_attributes: symbol(plat, c"MFCreateAttributes").ok_or_else(missing)?,
            create_media_type: symbol(plat, c"MFCreateMediaType").ok_or_else(missing)?,
            create_device_manager: symbol(plat, c"MFCreateDXGIDeviceManager").ok_or_else(missing)?,
            create_file: symbol(plat, c"MFCreateFile").ok_or_else(missing)?,
            create_resolver: symbol(plat, c"MFCreateSourceResolver").ok_or_else(missing)?,
            create_reader: symbol(rw, c"MFCreateSourceReaderFromMediaSource").ok_or_else(missing)?,
            create_async_result: symbol(plat, c"MFCreateAsyncResult").ok_or_else(missing)?,
            invoke_callback: symbol(plat, c"MFInvokeCallback").ok_or_else(missing)?,
        };
        // MFSTARTUP_FULL: the network source needs sockets. Held process-wide in `LIBRARY`'s
        // `OnceLock` with no matching `MFShutdown` so teardown never deadlocks under loader lock
        // during DLL unload or process exit.
        startup(MF_VERSION, 0).ok().map_err(|e| format!("Media Foundation didn't start: {}", hr_message(e)))?;
        Ok(library)
    }
}

/// A DLL from System32 only, never the app's folder or the current directory, cached process-wide.
pub(super) fn system_library(name: &str) -> Option<HMODULE> {
    rune_gpu::d3d11_interop::load_system_dll(name)
}

/// `name` from `module` as a function of type `F`.
///
/// # Safety
/// `F` must be the symbol's true signature.
pub(super) unsafe fn symbol<F: Copy>(module: HMODULE, name: &std::ffi::CStr) -> Option<F> {
    // SAFETY: a lookup by name on a loaded module.
    let f = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&f));
    // SAFETY: the caller vouches for `F`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

impl Library {
    pub(super) fn attributes(&self, count: u32) -> Result<IMFAttributes, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: MFCreateAttributes fills `raw` with an owned reference on success.
        unsafe {
            (self.create_attributes)(&mut raw, count).ok().map_err(mf_message)?;
            IMFAttributes::from_raw_opt(raw).ok_or_else(|| "null Media Foundation attributes".into())
        }
    }

    pub(super) fn media_type(&self) -> Result<IMFMediaType, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`.
        unsafe {
            (self.create_media_type)(&mut raw).ok().map_err(mf_message)?;
            IMFMediaType::from_raw_opt(raw).ok_or_else(|| "null Media Foundation media type".into())
        }
    }

    pub(super) fn device_manager(&self) -> Result<(IMFDXGIDeviceManager, u32), String> {
        let (mut token, mut raw) = (0, std::ptr::null_mut());
        // SAFETY: as `attributes`.
        unsafe {
            (self.create_device_manager)(&mut token, &mut raw).ok().map_err(mf_message)?;
            let mgr = IMFDXGIDeviceManager::from_raw_opt(raw)
                .ok_or_else(|| "null DXGI device manager".to_string())?;
            Ok((mgr, token))
        }
    }

    /// An async result for a synchronous `BeginRead`: the attribute store carrying the byte count
    /// is the result's *object* (`GetObject`), and `caller_state` is its *state* (`GetState`).
    ///
    /// The split matters: Media Foundation's byte-stream callers end a read with
    /// `GetState()` and expect the very state object they passed to `BeginRead` back, so ours
    /// can only be found through `GetObject`.
    pub(super) fn async_read_result(&self, callback: &IMFAsyncCallback, caller_state: Option<&ComUnknown>, bytes: u32) -> Result<IMFAsyncResult, String> {
        let attrs = self.attributes(1)?;
        // SAFETY: a plain attribute write on an object this thread owns.
        unsafe { attrs.SetUINT32(&ASYNC_BYTES, bytes).map_err(mf_message)? };
        let state = caller_state.map_or(std::ptr::null_mut(), DxWrapper::as_raw);
        let mut raw = std::ptr::null_mut();
        // SAFETY: `attrs` and `callback` are live, `state` is the caller's own state object for
        // the result's whole life, and the callee writes one owned `IMFAsyncResult` into `raw`.
        unsafe { (self.create_async_result)(attrs.as_raw(), callback.as_raw(), state, &mut raw) }
            .ok()
            .map_err(mf_message)?;
        // SAFETY: `raw` is an owned `IMFAsyncResult` from the call above.
        unsafe { IMFAsyncResult::from_raw_opt(raw) }.ok_or_else(|| "null async result".into())
    }

    /// Invokes the callback an async result was made with.
    pub(super) fn invoke(&self, result: &IMFAsyncResult) -> Result<(), String> {
        // SAFETY: `result` is live; the call only runs the callback it was made with.
        unsafe { (self.invoke_callback)(result.as_raw()) }.ok().map_err(mf_message)
    }

    /// Opens `target` as a media source: a strict local byte stream (bypassing scheme handlers
    /// and wildcard handler sniffing), or a remote URL whose first bytes say what it holds.
    /// It needs no GPU, so it runs while the decoders' device comes up.
    pub(super) fn resolve(&self, target: &Target) -> Result<IMFMediaSource, String> {
        self.resolve_with_cancel(target, crate::video::ReadCancel::new())
    }

    pub(super) fn resolve_with_cancel(&self, target: &Target, cancel: crate::video::ReadCancel) -> Result<IMFMediaSource, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`; then a blocking resolve into an owned `IMFMediaSource`.
        unsafe {
            (self.create_resolver)(&mut raw).ok().map_err(mf_message)?;
            let resolver = IMFSourceResolver::from_raw_opt(raw)
                .ok_or_else(|| "null Media Foundation source resolver".to_string())?;
            let (mut kind, mut object) = (MF_OBJECT_INVALID, None);
            match target {
                Target::Local { path, ext } => {
                    let mut stream_raw = std::ptr::null_mut();
                    (self.create_file)(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_NONE, path.as_ptr(), &mut stream_raw)
                        .ok()
                        .map_err(open_error)?;
                    let stream = IMFByteStream::from_raw_opt(stream_raw)
                        .ok_or_else(|| "null Media Foundation byte stream".to_string())?;
                    // Extension-matched byte-stream handler only: no wildcard handler enumeration
                    // and no process-local plugins; `CreateObjectFromByteStream` skips scheme handlers.
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_READ | MF_RESOLUTION_DISABLE_LOCAL_PLUGINS).0 as u32;
                    let hint = wide_nul(&format!("local.{ext}"));
                    resolver.CreateObjectFromByteStream(&stream, hint.as_ptr(), flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
                Target::Stream { stream, ext } => {
                    let byte_stream = super::stream::ByteStreamCom::create_with_cancel(stream.clone(), cancel);
                    // The same extension-matched, read-only, plugin-free resolution as a local
                    // file, but from the in-memory byte stream instead of the filesystem.
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_READ | MF_RESOLUTION_DISABLE_LOCAL_PLUGINS).0 as u32;
                    let hint = wide_nul(&format!("stream.{ext}"));
                    resolver.CreateObjectFromByteStream(&byte_stream, hint.as_ptr(), flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
                Target::Remote(url) => {
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_CONTENT_DOES_NOT_HAVE_TO_MATCH_EXTENSION_OR_MIME_TYPE).0 as u32;
                    resolver.CreateObjectFromURL(url.as_ptr(), flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
            }
            object.ok_or("no media source")?.cast::<IMFMediaSource>().map_err(mf_message)
        }
    }

    fn reader(&self, source: &IMFMediaSource, attributes: &IMFAttributes) -> Result<IMFSourceReader, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`; the reader takes its own references to the source and the
        // attributes, and shuts the source down when it goes.
        unsafe {
            (self.create_reader)(source.as_raw(), attributes.as_raw(), &mut raw).ok().map_err(open_error)?;
            IMFSourceReader::from_raw_opt(raw).ok_or_else(|| "null Media Foundation source reader".into())
        }
    }
}

/// Shuts down an owned `IMFMediaSource` if dropped before ownership moves into [`open`].
pub(super) struct SourceGuard(Option<IMFMediaSource>);

impl SourceGuard {
    pub(super) fn new(source: IMFMediaSource) -> Self {
        Self(Some(source))
    }

    pub(super) fn take(mut self) -> Result<IMFMediaSource, String> {
        self.0.take().ok_or_else(|| "missing media source".into())
    }
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        if let Some(source) = self.0.take() {
            // SAFETY: `source` is uniquely owned by this guard and was not transferred to `open`.
            unsafe { source.Shutdown() }.ok();
        }
    }
}

/// Owns an `IMFMediaSource` and its active `IMFSourceReader`, disconnected on reader release
/// (`MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN`) so software video seeks can replace
/// the reader on the same open media source without reopening files or network streams.
pub(super) struct Reader {
    lib: &'static Library,
    /// Released before `source` is shut down in `Drop`.
    reader: Option<IMFSourceReader>,
    source: IMFMediaSource,
    manager: Option<IMFDXGIDeviceManager>,
    video: Option<u32>,
    audio: Option<u32>,
    p010: bool,
    d3d12: bool,
    state: ReaderState,
    /// Decoded temporary WAV backing `source` for foreign audio (`ogg-audio`). Declared after
    /// `reader` and `source` so `Reader::drop` shuts down and releases both COM objects before
    /// `Wav::drop` unlinks the file and its private directory.
    #[cfg(feature = "ogg-audio")]
    _decoded: Option<crate::video::foreign::Wav>,
}

impl Reader {
    #[cfg(feature = "ogg-audio")]
    fn keep_decoded(&mut self, wav: crate::video::foreign::Wav) {
        self._decoded = Some(wav);
    }

    #[cfg(all(test, feature = "ogg-audio"))]
    fn decoded_path(&self) -> Option<&std::path::Path> {
        self._decoded.as_ref().map(crate::video::foreign::Wav::path)
    }

    /// Marks this reader as backed by a DXVA hardware video decoder so subsequent seeks stay
    /// in place without recreating the hardware decoder session.
    pub(super) fn confirm_hardware(&mut self) {
        let _ = step_reader(&mut self.state, ReaderEvent::HardwareConfirmed);
    }

    #[cfg(test)]
    pub(super) fn raw(&self) -> &IMFSourceReader {
        self.reader.as_ref().expect("live source reader")
    }

    fn rebuild(&mut self) -> Result<(), String> {
        // Release the old reader (and its `msmpeg2vdec.dll` instance) before creating a new one.
        self.reader = None;
        let decode = self.manager.as_ref().map_or(Decode::Cpu, Decode::Gpu);
        let reader = build_reader(self.lib, &self.source, decode, self.video, self.audio, self.p010)?;
        self.reader = Some(reader);
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() && self.d3d12 {
            // SAFETY: `reader` is live and uniquely owned; flush drains queued D3D12 decoder work.
            unsafe { reader.Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32) }.ok();
        }
        // SAFETY: `MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN` kept `source` alive
        // across reader releases; now that no reader holds it, shut it down cleanly.
        unsafe { self.source.Shutdown() }.ok();
    }
}

pub(super) struct Opened {
    pub reader: Reader,
    /// The video stream's index, which reads from any stream report.
    pub video: Option<u32>,
    pub picture: Option<Picture>,
    /// The audio stream's index; the stream is selected only while sound plays.
    pub audio: Option<u32>,
    pub sound: Option<Sound>,
    /// The clip has an audio stream, decodable when it was set up (`audio`).
    pub has_sound: bool,
    pub duration: f64,
}

/// How the reader decodes.
pub(super) enum Decode<'a> {
    /// Into D3D11 textures on the manager's device, with hardware decoders where the GPU has one.
    Gpu(&'a IMFDXGIDeviceManager),
    /// Into system memory with software decoders.
    Cpu,
}

pub(super) fn create_raw_reader(lib: &Library, source: &IMFMediaSource, decode: Decode<'_>) -> Result<IMFSourceReader, String> {
    let attributes = lib.attributes(5)?;
    // SAFETY: plain attribute writes on an object this thread owns.
    unsafe {
        if let Decode::Gpu(manager) = decode {
            attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager).map_err(mf_message)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(mf_message)?;
        }
        // Converts a decoder's other output (P010, YUY2, interlaced) to progressive NV12.
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(mf_message)?;
        // Keep `source` alive when the reader is released so software seeks can swap in a fresh
        // reader; `Reader::drop` shuts `source` down once done.
        attributes.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1).map_err(mf_message)?;
    }
    lib.reader(source, &attributes)
}

fn build_reader(
    lib: &Library,
    source: &IMFMediaSource,
    decode: Decode<'_>,
    video: Option<u32>,
    audio: Option<u32>,
    allow_p010: bool,
) -> Result<IMFSourceReader, String> {
    let reader = create_raw_reader(lib, source, decode)?;
    // SAFETY: stream selection and type negotiation on the fresh reader this thread owns.
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok();
        if let Some(index) = video {
            reader.SetStreamSelection(index, true).map_err(mf_message)?;
            let _ = format::configure_video_type(lib, &reader, index, || allow_p010)?;
            cap_decoder_threads(&reader, index);
        }
        if let Some(index) = audio {
            let _ = sound(lib, &reader, index)?;
        }
    }
    Ok(reader)
}

/// Reads `source` and sets up the streams `kind` plays: for video the first video stream as
/// P010 (for 10-bit/HDR sources when supported) or NV12, and when `audio`, the first audio stream
/// as float; for audio only the audio stream. Takes ownership of `source` and shuts it down when
/// the returned `Reader` drops (or on error).
pub(super) fn open(lib: &'static Library, source: IMFMediaSource, kind: Kind, decode: Decode<'_>, audio: bool) -> Result<Opened, String> {
    open_with_p010(lib, source, kind, decode, audio, || true)
}

struct Setup {
    raw: IMFSourceReader,
    video: Option<u32>,
    picture: Option<Picture>,
    p010: bool,
    audio: Option<u32>,
    sound: Option<Sound>,
    has_sound: bool,
    duration: f64,
}

fn setup_reader(
    lib: &Library,
    source: &IMFMediaSource,
    kind: Kind,
    decode: Decode<'_>,
    audio: bool,
    allow_p010: impl FnOnce() -> bool,
) -> Result<Setup, String> {
    let reader = create_raw_reader(lib, source, decode)?;
    // SAFETY: stream selection and type negotiation on the reader this thread made.
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok();
        let (video, audio_index) = streams(&reader);
        let (video, picture, p010) = match video.filter(|_| kind == Kind::Video) {
            Some(index) => {
                reader.SetStreamSelection(index, true).map_err(mf_message)?;
                let p010 = format::configure_video_type(lib, &reader, index, allow_p010)?;
                cap_decoder_threads(&reader, index);
                let native = reader.GetNativeMediaType(index, 0).ok();
                let current = reader.GetCurrentMediaType(index).map_err(mf_message)?;
                let pic = format::picture_with_native(&current, native.as_ref())?;
                (Some(index), Some(pic), p010)
            }
            None if kind == Kind::Video => return Err("no playable video track".into()),
            None => (None, None, false),
        };
        let mut has_sound = audio_index.is_some();
        let (audio, sound) = match audio_index.filter(|_| audio || kind == Kind::Audio) {
            Some(index) => match sound(lib, &reader, index) {
                Ok(sound) => (Some(index), Some(sound)),
                Err(e) if kind == Kind::Audio => return Err(e),
                Err(_) => {
                    has_sound = false;
                    (None, None)
                }
            },
            None if kind == Kind::Audio => return Err("no playable audio track".into()),
            None => (None, None),
        };
        let duration = duration(&reader);
        Ok(Setup { raw: reader, video, picture, p010, audio, sound, has_sound, duration })
    }
}

fn finish_open(lib: &'static Library, source: IMFMediaSource, manager: Option<IMFDXGIDeviceManager>, d3d12: bool, setup: Result<Setup, String>) -> Result<Opened, String> {
    match setup {
        Ok(Setup { raw, video, picture, p010, audio, sound, has_sound, duration }) => {
            let reader = Reader {
                lib, reader: Some(raw), source, manager, video, audio, p010, d3d12,
                state: ReaderState::Fresh,
                #[cfg(feature = "ogg-audio")]
                _decoded: None,
            };
            Ok(Opened { reader, video, picture, audio, sound, has_sound, duration })
        }
        Err(e) => {
            // SAFETY: open failed before `Reader` took ownership; shut down `source` now.
            unsafe { source.Shutdown() }.ok();
            Err(e)
        }
    }
}

/// Like [`open`], consulting `allow_p010` lazily only when the native video stream requests
/// 10-bit/HDR `MFVideoFormat_P010` output.
pub(super) fn open_with_p010(
    lib: &'static Library, source: IMFMediaSource, kind: Kind, decode: Decode<'_>, audio: bool,
    allow_p010: impl FnOnce() -> bool,
) -> Result<Opened, String> {
    let manager = match decode { Decode::Gpu(m) => Some(m.clone()), Decode::Cpu => None };
    let setup = setup_reader(lib, &source, kind, decode, audio, allow_p010);
    finish_open(lib, source, manager, false, setup)
}

/// Tries opening `source` on a Windows 11+ D3D12 `IMFDXGIDeviceManager` first, keeping it only
/// when `require_aware` is `false` or the selected video decoder MFT advertises
/// `MF_SA_D3D12_AWARE`; otherwise disconnects and falls back to `d3d11_mgr` on the same open
/// `IMFMediaSource`. Returns `(opened, is_d3d12)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn open_gpu_prefer_d3d12(
    lib: &'static Library, source: IMFMediaSource, kind: Kind,
    d3d12_mgr: Option<&IMFDXGIDeviceManager>, d3d11_mgr: &IMFDXGIDeviceManager,
    require_aware: bool, audio: bool, mut allow_p010: impl FnMut() -> bool,
) -> Result<(Opened, bool), String> {
    if let Some(d12) = d3d12_mgr
        && let Ok(s) = setup_reader(lib, &source, kind, Decode::Gpu(d12), audio, &mut allow_p010)
        // SAFETY: `s.raw` is a live reader owned by this thread.
        && (!require_aware || s.video.is_some_and(|idx| unsafe { format::raw_is_d3d12_aware(&s.raw, idx) }))
    {
        return finish_open(lib, source, Some(d12.clone()), true, Ok(s)).map(|o| (o, true));
    }
    let setup = setup_reader(lib, &source, kind, Decode::Gpu(d3d11_mgr), audio, allow_p010);
    finish_open(lib, source, Some(d3d11_mgr.clone()), false, setup).map(|o| (o, false))
}

/// Rebuilds `reader` on a D3D11 `manager` using the same open `IMFMediaSource`, returning the
/// refreshed video picture metadata if present.
pub(super) fn switch_manager(reader: &mut Reader, manager: IMFDXGIDeviceManager) -> Result<Option<Picture>, String> {
    if let Some(old) = reader.reader.take() && reader.d3d12 {
        // SAFETY: `old` is live and uniquely owned; flush before releasing the D3D12 reader.
        unsafe { old.Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32) }.ok();
    }
    reader.d3d12 = false;
    reader.manager = Some(manager);
    reader.state = ReaderState::Fresh;
    reader.rebuild()?;
    reader.video.map(|i| current_picture(reader, i)).transpose()
}

/// Caps the video decoder MFT's internal worker threads before streaming starts.
pub(super) unsafe fn cap_decoder_threads(reader: &IMFSourceReader, stream: u32) {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else { return };
    for index in 0..4 {
        let mut category = Guid::default();
        let mut transform = None;
        // SAFETY: querying transforms on a live reader this thread owns.
        if unsafe { ex.GetTransformForStream(stream, index, Some(&mut category), &mut transform) }.is_err() {
            break;
        }
        if category == MFT_CATEGORY_VIDEO_DECODER
            && let Some(transform) = transform
            // SAFETY: reading the live transform's attribute store before streaming starts.
            && let Ok(attrs) = unsafe { transform.GetAttributes() }
        {
            // SAFETY: best-effort codec attribute write; unsupported codecs return an error.
            unsafe { attrs.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, DECODER_WORKER_THREADS) }.ok();
            break;
        }
    }
}

/// The indexes of the first video and the first audio stream.
pub(super) unsafe fn streams(reader: &IMFSourceReader) -> (Option<u32>, Option<u32>) {
    let (mut video, mut audio) = (None, None);
    // SAFETY: native type reads on a live reader; an index past the last stream fails.
    unsafe {
        for index in 0..64 {
            let Ok(t) = reader.GetNativeMediaType(index, 0) else { break };
            match t.GetMajorType() {
                Ok(major) if major == MFMediaType_Video => video = video.or(Some(index)),
                Ok(major) if major == MFMediaType_Audio => audio = audio.or(Some(index)),
                _ => {}
            }
        }
    }
    (video, audio)
}

/// Reads and validates stream `index`'s current decoded 32-bit float audio format.
unsafe fn current_sound(reader: &IMFSourceReader, index: u32) -> Result<Sound, String> {
    // SAFETY: `reader` is live and owned by this thread; `index` is a configured audio stream.
    unsafe {
        let current = reader.GetCurrentMediaType(index).map_err(mf_message)?;
        if current.GetMajorType().map_err(mf_message)? != MFMediaType_Audio {
            return Err("audio stream major type is not audio".into());
        }
        if current.GetGUID(&MF_MT_SUBTYPE).map_err(mf_message)? != MFAudioFormat_Float {
            return Err("audio stream subtype is not 32-bit float PCM".into());
        }
        let bits = current.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).map_err(mf_message)?;
        if bits != 32 {
            return Err(format!("audio stream uses {bits}-bit samples instead of 32-bit float PCM"));
        }
        let channels = current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).map_err(mf_message)?;
        if !(1..=8).contains(&channels) {
            return Err(format!("audio channel count {channels} outside supported range 1..=8"));
        }
        let rate = current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map_err(mf_message)?;
        super::machine::validate_mf_audio_rate(rate)?;
        Ok(Sound { channels: channels as u16, rate })
    }
}

/// Stream `index` set up as float audio. It stays selected; the decoder deselects it if audio fails.
unsafe fn sound(lib: &Library, reader: &IMFSourceReader, index: u32) -> Result<Sound, String> {
    // SAFETY: as in `open`.
    unsafe {
        reader.SetStreamSelection(index, true).map_err(mf_message)?;
        let wanted = lib.media_type()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(mf_message)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).map_err(mf_message)?;
        if let Err(e) = reader.SetCurrentMediaType(index, None, &wanted) {
            reader.SetStreamSelection(index, false).ok();
            return Err(no_decoder(e, "audio"));
        }
        current_sound(reader, index).inspect_err(|_| {
            reader.SetStreamSelection(index, false).ok();
        })
    }
}

/// Reads and validates the reader's active audio stream's current decoded float format, if any.
pub(super) fn current_sound_opt(reader: &Reader) -> Result<Option<Sound>, String> {
    let (Some(raw), Some(index)) = (reader.reader.as_ref(), reader.audio) else {
        return Ok(None);
    };
    // SAFETY: `raw` is live and owned by this thread; `index` is the active audio stream.
    unsafe { current_sound(raw, index) }.map(Some)
}

/// Re-queries stream `index`'s decoded float audio format when `flags` signals a media-type change.
pub(super) fn refresh_sound(reader: &Reader, index: u32, flags: i32) -> Result<Option<Sound>, String> {
    let native = flags & MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0 != 0;
    let current = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0;
    if !native && !current {
        return Ok(None);
    }
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    // SAFETY: `raw` is live and owned by this thread; `index` is the audio stream index.
    unsafe {
        if native { sound(reader.lib, raw, index) } else { current_sound(raw, index) }
    }
    .map(Some)
}

/// Deselects stream `index` (and drops it from future reader rebuilds) so video can stay silent.
pub(super) fn deselect_stream(reader: &mut Reader, index: u32) {
    if reader.audio == Some(index) {
        reader.audio = None;
    }
    if let Some(raw) = reader.reader.as_ref() {
        // SAFETY: `raw` is live and owned by this thread.
        unsafe { raw.SetStreamSelection(index, false) }.ok();
    }
}

/// Facts about the decoded picture from a single media type.
pub(super) unsafe fn picture(t: &IMFMediaType) -> Result<Picture, String> {
    // SAFETY: caller guarantees `t` is a live `IMFMediaType`.
    unsafe { format::picture_with_native(t, None) }
}

/// Re-reads the current video picture metadata for stream `index`, inheriting missing color/HDR
/// attributes from the stream's native media type.
pub(super) fn current_picture(reader: &Reader, index: u32) -> Result<Picture, String> {
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    // SAFETY: `raw` is live and owned by this thread.
    unsafe {
        let native = raw.GetNativeMediaType(index, 0).ok();
        let current = raw.GetCurrentMediaType(index).map_err(mf_message)?;
        format::picture_with_native(&current, native.as_ref())
    }
}

/// The clip's length in seconds, 0 when unknown (a live stream) or out of range.
pub(super) unsafe fn duration(reader: &IMFSourceReader) -> f64 {
    // SAFETY: a presentation attribute read; `PropVariant` clears itself via `PropVariantClear`.
    unsafe {
        let Ok(v) = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) else {
            return 0.0;
        };
        if v.vt() == VT_UI8 {
            super::machine::normalize_mf_duration_ticks(v.as_raw().Anonymous.Anonymous.Anonymous.uhVal)
        } else {
            v.as_i64()
                .and_then(|n| u64::try_from(n).ok())
                .map_or(0.0, super::machine::normalize_mf_duration_ticks)
        }
    }
}

/// Moves the reader to `seconds`; it lands on the key frame at or before it.
pub(super) fn seek(reader: &mut Reader, seconds: f64) -> Result<(), String> {
    if step_reader(&mut reader.state, ReaderEvent::Seek { has_video: reader.video.is_some() }) == Some(SeekAction::RebuildThenSeek) {
        reader.rebuild()?;
    }
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    let at = PropVariant::from_i64(super::machine::seconds_to_mf_ticks(seconds));
    // SAFETY: `raw` is live and `at` is a valid `VT_I8` `PropVariant` cleared on drop.
    unsafe { raw.SetCurrentPosition(&Guid::default(), &at) }
        .map_err(|e| format!("seek: {}", hr_message(e)))
}

/// One read: the stream it came from, its flags, its time in seconds and the sample, if any.
pub(super) struct Read {
    pub stream: u32,
    pub flags: i32,
    pub time: f64,
    pub sample: Option<IMFSample>,
}

pub(super) fn read(reader: &mut Reader, stream: u32) -> Result<Read, String> {
    let _ = step_reader(&mut reader.state, ReaderEvent::Read);
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    let (mut index, mut flags, mut time, mut sample) = (0u32, 0u32, 0i64, None);
    // SAFETY: a blocking read into locals.
    unsafe { raw.ReadSample(stream, 0, Some(&mut index), Some(&mut flags), Some(&mut time), Some(&mut sample)) }
        .map_err(|e| format!("decode: {}", hr_message(e)))?;
    Ok(Read { stream: index, flags: flags as i32, time: time as f64 / TICKS, sample })
}

/// RAII guard that releases an active `IMF2DBuffer2` or `IMFMediaBuffer` lock on drop or unwind.
///
/// Callers must construct a variant only immediately after a matching `Lock2DSize` or `Lock`
/// succeeded on the referenced buffer, and must not unlock it via any other path while held.
pub(super) enum MfBufferLockGuard<'a> {
    TwoD(&'a IMF2DBuffer2),
    OneD(&'a IMFMediaBuffer),
}

impl Drop for MfBufferLockGuard<'_> {
    fn drop(&mut self) {
        match self {
            Self::TwoD(buf) => {
                // SAFETY: `TwoD` is constructed only while `buf` holds a live `Lock2DSize` lock.
                unsafe { buf.Unlock2D() }.ok();
            }
            Self::OneD(buf) => {
                // SAFETY: `OneD` is constructed only while `buf` holds a live `Lock` lock.
                unsafe { buf.Unlock() }.ok();
            }
        }
    }
}

/// A system-memory NV12 or P010 sample as packed planes of `picture.crop`'s size.
pub(super) fn nv12_bytes(sample: &IMFSample, picture: &Picture) -> Result<ByteFrame, String> {
    let bpc = sample_bytes(picture.format).ok_or("unsupported decoded video format")?;
    // SAFETY: the buffer is locked for the copy, bounds-checked against `avail`, and unlocked
    // unconditionally by `MfBufferLockGuard` on return or unwind.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(mf_message)?;
        let (mut base, mut start, mut pitch, mut len) = (std::ptr::null_mut(), std::ptr::null_mut(), 0i32, 0u32);
        let two_d = buffer.cast::<IMF2DBuffer2>().ok();
        let lock = match two_d.as_ref() {
            Some(b) if b.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut base, &mut pitch, &mut start, &mut len).is_ok() => {
                MfBufferLockGuard::TwoD(b)
            }
            _ => {
                buffer.Lock(&mut base, None, Some(&mut len)).map_err(mf_message)?;
                pitch = i32::try_from((picture.coded.0 as usize).saturating_mul(bpc)).unwrap_or(0);
                MfBufferLockGuard::OneD(&buffer)
            }
        };
        let avail = if matches!(lock, MfBufferLockGuard::TwoD(_)) && !start.is_null() {
            (base as usize).checked_sub(start as usize).and_then(|off| (len as usize).checked_sub(off))
        } else {
            Some(len as usize)
        };
        let Some(rows) = avail
            .filter(|_| !base.is_null())
            .and_then(|a| super::machine::biplanar_luma_rows(pitch, a, picture.coded.1, picture.crop, bpc))
        else {
            return Err("decoded video buffer is smaller than picture".into());
        };
        let (pitch, (x, y, w, h)) = (
            pitch as usize,
            (picture.crop.0 as usize, picture.crop.1 as usize, picture.crop.2 as usize, picture.crop.3 as usize),
        );
        let (x_bytes, w_bytes) = (x * bpc, w * bpc);
        let alloc_err = || "decoded video frame allocation failed".to_string();
        let luma_len = w_bytes.checked_mul(h).ok_or_else(alloc_err)?;
        let chroma_len = luma_len / 2;
        let mut luma = Vec::new();
        luma.try_reserve_exact(luma_len).map_err(|_| alloc_err())?;
        let mut chroma = Vec::new();
        chroma.try_reserve_exact(chroma_len).map_err(|_| alloc_err())?;
        for row in y..y + h {
            luma.extend_from_slice(std::slice::from_raw_parts(base.add(row * pitch + x_bytes), w_bytes));
        }
        let uv = base.add(rows * pitch);
        for row in y / 2..(y + h) / 2 {
            chroma.extend_from_slice(std::slice::from_raw_parts(uv.add(row * pitch + x_bytes), w_bytes));
        }
        drop(lock);
        Ok(ByteFrame { width: w as u32, height: h as u32, format: picture.format, color: picture.color, planes: [luma, chroma] })
    }
}
