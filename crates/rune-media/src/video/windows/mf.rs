//! Media Foundation: the source reader that opens and decodes a clip, and its library, loaded
//! with `LoadLibraryExW` the first time a clip opens so no MF DLL is in the import table.
//! Windows N editions without the Media Feature Pack have no `mfplat.dll`: every clip then
//! fails with a message saying so, and nothing else changes.

#![allow(unsafe_code)]

use super::super::Kind;
pub(super) use super::target::Target;
use crate::native_surface::{ByteFrame, ColorInfo, Format, Orient};
use std::sync::OnceLock;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR};

/// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION`.
const MF_VERSION: u32 = 0x0002_0070;
/// 100 ns units per second, Media Foundation's clock.
pub(super) const TICKS: f64 = 10_000_000.0;
/// Software decoder worker-thread cap (`CODECAPI_AVDecNumWorkerThreads`). Left at its default
/// (`-1`), Microsoft's H.264 decoder (`msmpeg2vdec.dll`) spawns up to 16 threads per reader and
/// can deadlock inside `IMFSourceReader::ReadSample` after `SetCurrentPosition` when multiple
/// readers seek concurrently in the same process.
const DECODER_WORKER_THREADS: u32 = 2;

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type CreateAttributes = unsafe extern "system" fn(*mut *mut core::ffi::c_void, u32) -> HRESULT;
type CreateMediaType = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateDeviceManager = unsafe extern "system" fn(*mut u32, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateFile = unsafe extern "system" fn(MF_FILE_ACCESSMODE, MF_FILE_OPENMODE, MF_FILE_FLAGS, PCWSTR, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateResolver = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateReaderFromSource = unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateAsyncResult = unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;
type InvokeCallback = unsafe extern "system" fn(*mut core::ffi::c_void) -> HRESULT;

/// The attribute key an async byte-stream read stores its byte count under.
pub(super) const ASYNC_BYTES: GUID = GUID::from_u128(0x6d3b_29a4_57c1_4f0e_8c2a_9c6e_5f0a_1d43);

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
        // MFSTARTUP_FULL: the network source needs sockets.
        startup(MF_VERSION, 0).ok().map_err(|e| format!("Media Foundation didn't start: {}", e.message()))?;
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
    let f = unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) }?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&f));
    // SAFETY: the caller vouches for `F`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

impl Library {
    pub(super) fn attributes(&self, count: u32) -> Result<IMFAttributes, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: MFCreateAttributes fills `raw` with an owned reference on success.
        unsafe { (self.create_attributes)(&mut raw, count).ok().map_err(mf_message)?; Ok(IMFAttributes::from_raw(raw)) }
    }

    pub(super) fn media_type(&self) -> Result<IMFMediaType, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`.
        unsafe { (self.create_media_type)(&mut raw).ok().map_err(mf_message)?; Ok(IMFMediaType::from_raw(raw)) }
    }

    pub(super) fn device_manager(&self) -> Result<(IMFDXGIDeviceManager, u32), String> {
        let (mut token, mut raw) = (0, std::ptr::null_mut());
        // SAFETY: as `attributes`.
        unsafe { (self.create_device_manager)(&mut token, &mut raw).ok().map_err(mf_message)?; Ok((IMFDXGIDeviceManager::from_raw(raw), token)) }
    }

    /// An async result for a synchronous `BeginRead`: the attribute store carrying the byte count
    /// is the result's *object* (`GetObject`), and `caller_state` is its *state* (`GetState`).
    ///
    /// The split matters: Media Foundation's byte-stream callers end a read with
    /// `GetState()` and expect the very state object they passed to `BeginRead` back, so ours
    /// can only be found through `GetObject`.
    pub(super) fn async_read_result(&self, callback: &IMFAsyncCallback, caller_state: Option<&IUnknown>, bytes: u32) -> Result<IMFAsyncResult, String> {
        let attrs = self.attributes(1)?;
        // SAFETY: a plain attribute write on an object this thread owns.
        unsafe { attrs.SetUINT32(&ASYNC_BYTES, bytes).map_err(mf_message)? };
        let state = caller_state.map_or(std::ptr::null_mut(), |state| state.as_raw());
        let mut raw = std::ptr::null_mut();
        // SAFETY: `attrs` and `callback` are live, `state` is the caller's own state object for
        // the result's whole life, and the callee writes one owned `IMFAsyncResult` into `raw`.
        unsafe { (self.create_async_result)(attrs.as_raw(), callback.as_raw(), state, &mut raw) }
            .ok()
            .map_err(mf_message)?;
        // SAFETY: `raw` is an owned `IMFAsyncResult` from the call above.
        Ok(unsafe { IMFAsyncResult::from_raw(raw) })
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
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`; then a blocking resolve into an owned `IMFMediaSource`.
        unsafe {
            (self.create_resolver)(&mut raw).ok().map_err(mf_message)?;
            let resolver = IMFSourceResolver::from_raw(raw);
            let (mut kind, mut object) = (MF_OBJECT_INVALID, None);
            match target {
                Target::Local { path, ext } => {
                    let mut stream_raw = std::ptr::null_mut();
                    (self.create_file)(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_NONE, PCWSTR(path.as_ptr()), &mut stream_raw)
                        .ok()
                        .map_err(open_error)?;
                    let stream = IMFByteStream::from_raw(stream_raw);
                    // Extension-matched byte-stream handler only: no wildcard handler enumeration
                    // and no process-local plugins; `CreateObjectFromByteStream` skips scheme handlers.
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_READ | MF_RESOLUTION_DISABLE_LOCAL_PLUGINS).0 as u32;
                    let hint = HSTRING::from(format!("local.{ext}"));
                    resolver.CreateObjectFromByteStream(&stream, &hint, flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
                Target::Stream { stream, ext } => {
                    let byte_stream: IMFByteStream = super::stream::ByteStreamCom::new(stream.clone()).into();
                    // The same extension-matched, read-only, plugin-free resolution as a local
                    // file, but from the in-memory byte stream instead of the filesystem.
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_READ | MF_RESOLUTION_DISABLE_LOCAL_PLUGINS).0 as u32;
                    let hint = HSTRING::from(format!("stream.{ext}"));
                    resolver.CreateObjectFromByteStream(&byte_stream, &hint, flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
                Target::Remote(url) => {
                    let flags = (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_CONTENT_DOES_NOT_HAVE_TO_MATCH_EXTENSION_OR_MIME_TYPE).0 as u32;
                    resolver.CreateObjectFromURL(url, flags, None, &mut kind, &mut object).map_err(open_error)?;
                }
            }
            object.ok_or("no media source")?.cast::<IMFMediaSource>().map_err(mf_message)
        }
    }

    fn reader(&self, source: &IMFMediaSource, attributes: &IMFAttributes) -> Result<IMFSourceReader, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as `attributes`; the reader takes its own references to the source and the
        // attributes, and shuts the source down when it goes.
        unsafe { (self.create_reader)(source.as_raw(), attributes.as_raw(), &mut raw).ok().map_err(open_error)?; Ok(IMFSourceReader::from_raw(raw)) }
    }
}

/// A Media Foundation call's failure as text: outlined so each `map_err` site stays one call.
#[cold]
#[inline(never)]
fn mf_message(e: windows::core::Error) -> String {
    e.message()
}

/// What a failed open means to someone looking at a clip that won't play.
#[cold]
#[inline(never)]
fn open_error(e: windows::core::Error) -> String {
    match e.code().0 as u32 {
        0xC00D_36C4 => "Media Foundation can't read this format".into(),
        0x8007_0002 | 0x8007_0003 | 0xC00D_001A => "the clip wasn't found".into(),
        0x8007_0005 => "access to the clip was denied".into(),
        // NS_E_SERVER_NOT_FOUND is what the network source answers for a refused connection.
        0x8007_2EE7 | 0x8007_2EFD | 0x8007_2EFE | 0xC00D_2EE7 | 0xC00D_0035 => "the clip's server couldn't be reached".into(),
        // MF_E_INVALIDREQUEST from the byte stream: an mp4 cut short, its index never reached.
        0xC00D_36E5 => "the clip is incomplete or damaged".into(),
        _ => format!("Media Foundation couldn't open the clip: {} ({:#010x})", e.message(), e.code().0),
    }
}

/// The first video stream's picture, as it comes out of the reader.
#[derive(Clone, Copy, Debug)]
pub(super) struct Picture {
    /// The decoder's surface, which may be taller than the picture (1920 x 1088 for 1080p).
    pub coded: (u32, u32),
    /// The picture inside it: x, y, width, height, all even.
    pub crop: (u32, u32, u32, u32),
    /// Display size in pixels (pixel aspect and rotation applied).
    pub natural: (u32, u32),
    pub format: Format,
    pub color: ColorInfo,
    pub orient: Orient,
    /// Nominal seconds per frame from `MF_MT_FRAME_RATE`, when the stream reports a positive rate.
    pub frame_duration: Option<f64>,
}

impl Picture {
    /// Nominal seconds per frame, falling back to 30 fps for internal scheduling when unknown.
    pub(super) fn frame(&self) -> f64 {
        self.frame_duration.unwrap_or(super::super::DEFAULT_FRAME)
    }
}

/// The first audio stream's samples: 32-bit float, interleaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sound {
    pub channels: u16,
    pub rate: u32,
}

/// Streaming lifecycle of one `IMFSourceReader` for seek-time reset decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReaderState {
    /// Fresh `IMFSourceReader` before any `ReadSample`; seeking repositions in place.
    Fresh,
    /// `ReadSample` has started the decoder MFT's streaming pipeline.
    Streaming { hardware_video: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReaderEvent {
    Read,
    HardwareConfirmed,
    Seek { has_video: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeekAction {
    /// Call `IMFSourceReader::SetCurrentPosition` on the current reader.
    InPlace,
    /// Release and recreate `IMFSourceReader` on the same `IMFMediaSource` before seeking so
    /// `msmpeg2vdec.dll`'s `ThreadedDecode` worker never races flush/drain in
    /// `CMFSampleList::WaitForMoreData`.
    RebuildThenSeek,
}

pub(super) fn step_reader(state: &mut ReaderState, event: ReaderEvent) -> Option<SeekAction> {
    match (*state, event) {
        (ReaderState::Fresh, ReaderEvent::Read) => {
            *state = ReaderState::Streaming { hardware_video: false };
            None
        }
        (ReaderState::Streaming { .. }, ReaderEvent::Read) => None,
        (ReaderState::Fresh | ReaderState::Streaming { .. }, ReaderEvent::HardwareConfirmed) => {
            *state = ReaderState::Streaming { hardware_video: true };
            None
        }
        (ReaderState::Fresh, ReaderEvent::Seek { .. })
        | (ReaderState::Streaming { hardware_video: true }, ReaderEvent::Seek { .. })
        | (ReaderState::Streaming { hardware_video: false }, ReaderEvent::Seek { has_video: false }) => Some(SeekAction::InPlace),
        (ReaderState::Streaming { hardware_video: false }, ReaderEvent::Seek { has_video: true }) => {
            *state = ReaderState::Fresh;
            Some(SeekAction::RebuildThenSeek)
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
    state: ReaderState,
}

impl Reader {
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
        let reader = build_reader(self.lib, &self.source, decode, self.video, self.audio)?;
        self.reader = Some(reader);
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.reader = None;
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
) -> Result<IMFSourceReader, String> {
    let reader = create_raw_reader(lib, source, decode)?;
    // SAFETY: stream selection and type negotiation on the fresh reader this thread owns.
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok();
        if let Some(index) = video {
            reader.SetStreamSelection(index, true).map_err(mf_message)?;
            let wanted = lib.media_type()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_message)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(mf_message)?;
            reader.SetCurrentMediaType(index, None, &wanted).map_err(|e| no_decoder(e, "video"))?;
            cap_decoder_threads(&reader, index);
        }
        if let Some(index) = audio {
            let _ = sound(lib, &reader, index)?;
        }
    }
    Ok(reader)
}

/// Reads `source` and sets up the streams `kind` plays: for video the first video stream as
/// NV12 and, when `audio`, the first audio stream as float; for audio only the audio stream.
/// Takes ownership of `source` and shuts it down when the returned `Reader` drops (or on error).
pub(super) fn open(lib: &'static Library, source: IMFMediaSource, kind: Kind, decode: Decode<'_>, audio: bool) -> Result<Opened, String> {
    let manager = match decode {
        Decode::Gpu(m) => Some(m.clone()),
        Decode::Cpu => None,
    };
    struct Setup {
        raw: IMFSourceReader,
        video: Option<u32>,
        picture: Option<Picture>,
        audio: Option<u32>,
        sound: Option<Sound>,
        has_sound: bool,
        duration: f64,
    }
    let setup = (|| -> Result<Setup, String> {
        let reader = create_raw_reader(lib, &source, decode)?;
        // SAFETY: stream selection and type negotiation on the reader this thread made.
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok();
            let (video, audio_index) = streams(&reader);
            let (video, picture) = match video.filter(|_| kind == Kind::Video) {
                Some(index) => {
                    reader.SetStreamSelection(index, true).map_err(mf_message)?;
                    let wanted = lib.media_type()?;
                    wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_message)?;
                    wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(mf_message)?;
                    reader.SetCurrentMediaType(index, None, &wanted).map_err(|e| no_decoder(e, "video"))?;
                    cap_decoder_threads(&reader, index);
                    (Some(index), Some(picture(&reader.GetCurrentMediaType(index).map_err(mf_message)?)?))
                }
                None if kind == Kind::Video => return Err("no playable video track".into()),
                None => (None, None),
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
            Ok(Setup { raw: reader, video, picture, audio, sound, has_sound, duration })
        }
    })();
    match setup {
        Ok(Setup { raw, video, picture, audio, sound, has_sound, duration }) => {
            let reader = Reader { lib, reader: Some(raw), source, manager, video, audio, state: ReaderState::Fresh };
            Ok(Opened { reader, video, picture, audio, sound, has_sound, duration })
        }
        Err(e) => {
            // SAFETY: open failed before `Reader` took ownership; shut down `source` now.
            unsafe { source.Shutdown() }.ok();
            Err(e)
        }
    }
}

/// Caps the video decoder MFT's internal worker threads before streaming starts.
pub(super) unsafe fn cap_decoder_threads(reader: &IMFSourceReader, stream: u32) {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else { return };
    for index in 0..4 {
        let mut category = GUID::zeroed();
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

/// Stream `index` set up as float audio. It stays selected; the decoder deselects it while muted.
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
        let current = reader.GetCurrentMediaType(index).map_err(mf_message)?;
        let channels = current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2).clamp(1, 8) as u16;
        let rate = current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(48_000);
        Ok(Sound { channels, rate })
    }
}

#[cold]
#[inline(never)]
pub(super) fn no_decoder(e: windows::core::Error, what: &str) -> String {
    match e.code().0 as u32 {
        // MF_E_TOPO_CODEC_NOT_FOUND, MF_E_INVALIDMEDIATYPE
        0xC00D_5212 | 0xC00D_36B4 => format!("no {what} decoder for this codec (Media Foundation has none installed)"),
        _ => format!("can't decode the {what}: {}", e.message()),
    }
}

/// Facts about the decoded picture from the reader's NV12 type.
pub(super) unsafe fn picture(t: &IMFMediaType) -> Result<Picture, String> {
    // SAFETY: attribute reads on a live media type.
    unsafe {
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|_| "video track has no size".to_string())?;
        let coded = ((size >> 32) as u32, size as u32);
        if coded.0 < 2 || coded.1 < 2 {
            return Err("video track has no size".into());
        }
        let mut area = MFVideoArea::default();
        let bytes = std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>());
        let crop = match t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) {
            Ok(()) => super::machine::clamp_aperture(coded, area.OffsetX.value, area.OffsetY.value, area.Area.cx, area.Area.cy),
            Err(_) => (0, 0, coded.0 & !1, coded.1 & !1),
        };
        const _: () = {
            assert!(MFNominalRange_0_255.0 == 1);
            assert!(MFVideoTransferMatrix_BT709.0 == 1);
            assert!(MFVideoTransferMatrix_BT601.0 == 2);
        };
        let (format, color) = super::machine::mf_picture_color(
            t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok(),
            t.GetUINT32(&MF_MT_YUV_MATRIX).ok().map(|m| m as i32),
            crop.3,
        );
        let par = t.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok().map(|p| ((p >> 32) as f64, (p as u32) as f64)).filter(|(n, d)| *n > 0.0 && *d > 0.0);
        let width = par.map_or(crop.2 as f64, |(n, d)| crop.2 as f64 * n / d).round() as u32;
        let orient = rotation(t.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0));
        let natural = orient.upright([width, crop.3]);
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).ok().map(|r| ((r >> 32) as f64, (r as u32) as f64)).filter(|(n, d)| *n > 0.0 && *d > 0.0);
        Ok(Picture {
            coded,
            crop,
            natural: (natural[0], natural[1]),
            format,
            color,
            orient,
            frame_duration: rate.map(|(n, d)| d / n),
        })
    }
}

/// `MF_MT_VIDEO_ROTATION`: the picture must turn this many degrees counter-clockwise to stand
/// upright. As `Orient`, which maps upright coordinates (y down) to buffer coordinates.
fn rotation(degrees: u32) -> Orient {
    match degrees {
        90 => Orient([0, 1, -1, 0]),
        180 => Orient([-1, 0, 0, -1]),
        270 => Orient([0, -1, 1, 0]),
        _ => Orient::UP,
    }
}

/// The clip's length in seconds, 0 when it doesn't say (a live stream).
pub(super) unsafe fn duration(reader: &IMFSourceReader) -> f64 {
    // SAFETY: a presentation attribute read; the PROPVARIANT holds a plain integer.
    unsafe {
        match reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) {
            Ok(v) => v.Anonymous.Anonymous.Anonymous.uhVal as f64 / TICKS,
            Err(_) => 0.0,
        }
    }
}

/// Moves the reader to `seconds`; it lands on the key frame at or before it.
pub(super) fn seek(reader: &mut Reader, seconds: f64) -> Result<(), String> {
    if step_reader(&mut reader.state, ReaderEvent::Seek { has_video: reader.video.is_some() }) == Some(SeekAction::RebuildThenSeek) {
        reader.rebuild()?;
    }
    let raw = reader.reader.as_ref().ok_or("no active source reader")?;
    let mut at = PROPVARIANT::default();
    // SAFETY: a VT_I8 PROPVARIANT owns nothing, so it needs no clearing.
    unsafe {
        (*at.Anonymous.Anonymous).vt = VT_I8;
        (*at.Anonymous.Anonymous).Anonymous.hVal = (seconds.max(0.0) * TICKS) as i64;
        raw.SetCurrentPosition(&GUID::zeroed(), &at).map_err(|e| format!("seek: {}", e.message()))
    }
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
        .map_err(|e| format!("decode: {}", e.message()))?;
    Ok(Read { stream: index, flags: flags as i32, time: time as f64 / TICKS, sample })
}

/// A system-memory NV12 sample as packed planes of `picture.crop`'s size.
pub(super) fn nv12_bytes(sample: &IMFSample, picture: &Picture) -> Result<ByteFrame, String> {
    // SAFETY: the buffer is locked for the copy, bounds-checked against `avail`, and unlocked after.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(mf_message)?;
        let (mut base, mut start, mut pitch, mut len) = (std::ptr::null_mut(), std::ptr::null_mut(), 0i32, 0u32);
        let two_d = buffer.cast::<IMF2DBuffer2>().ok();
        let locked = two_d.as_ref().is_some_and(|b| {
            b.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut base, &mut pitch, &mut start, &mut len).is_ok()
        });
        if !locked {
            buffer.Lock(&mut base, None, Some(&mut len)).map_err(mf_message)?;
            pitch = i32::try_from(picture.coded.0).unwrap_or(0);
        }
        let avail = if locked && !start.is_null() {
            (base as usize).checked_sub(start as usize).and_then(|off| (len as usize).checked_sub(off))
        } else {
            Some(len as usize)
        };
        let res = match avail.filter(|_| !base.is_null()).and_then(|a| super::machine::nv12_luma_rows(pitch, a, picture.coded.1, picture.crop)) {
            Some(rows) => {
                let (pitch, (x, y, w, h)) = (pitch as usize, (picture.crop.0 as usize, picture.crop.1 as usize, picture.crop.2 as usize, picture.crop.3 as usize));
                let (mut luma, mut chroma) = (Vec::with_capacity(w * h), Vec::with_capacity(w * h / 2));
                for row in y..y + h {
                    luma.extend_from_slice(std::slice::from_raw_parts(base.add(row * pitch + x), w));
                }
                let uv = base.add(rows * pitch);
                for row in y / 2..(y + h) / 2 {
                    chroma.extend_from_slice(std::slice::from_raw_parts(uv.add(row * pitch + x), w));
                }
                Ok(ByteFrame { width: w as u32, height: h as u32, format: picture.format, color: picture.color, planes: [luma, chroma] })
            }
            None => Err("decoded NV12 buffer is smaller than picture".into()),
        };
        match &two_d {
            Some(b) if locked => { b.Unlock2D().ok(); }
            _ => { buffer.Unlock().ok(); }
        }
        res
    }
}
