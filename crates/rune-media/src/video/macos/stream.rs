//! In-memory media on AVFoundation: an `AVAssetResourceLoader` delegate serves
//! [`MediaSource::Stream`] bytes to a synthetic `rune-stream://` URL, so a container held in
//! memory plays with no temporary file.

#![allow(unsafe_code)]

use crate::video::source::{ByteStream, MediaStream};
use objc2::rc::Retained;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
#[cfg(target_os = "macos")]
use objc2_av_foundation::AVURLAssetShouldSupportAliasDataReferencesKey;
use objc2_av_foundation::{
    AVAssetReferenceRestrictions, AVAssetResourceLoader, AVAssetResourceLoaderDelegate,
    AVAssetResourceLoadingContentInformationRequest, AVAssetResourceLoadingDataRequest,
    AVAssetResourceLoadingRequest, AVURLAsset, AVURLAssetReferenceRestrictionsKey,
};
use objc2_foundation::{NSData, NSDictionary, NSError, NSLocalizedDescriptionKey, NSNumber, NSString, NSURL};
use std::borrow::Cow;
use std::sync::Arc;

/// Bytes handed to one `respondWithData:` call.
const CHUNK: usize = 128 * 1024;

/// The scheme AVFoundation routes to our loader delegate.
const SCHEME: &str = "rune-stream";

pub(super) struct LoaderIvars {
    stream: Arc<dyn ByteStream>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the ivars hold only `Send + Sync`
    // bytes. `AnyThread` (the default) matches AVFoundation calling back on the serial queue.
    #[unsafe(super(NSObject))]
    #[name = "RuneMediaStreamLoader"]
    #[ivars = LoaderIvars]
    pub(super) struct StreamLoader;

    // SAFETY: `StreamLoader` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for StreamLoader {}

    // SAFETY: Selector matches `-[AVAssetResourceLoaderDelegate resourceLoader:shouldWaitForLoadingOfRequestedResource:]`.
    unsafe impl AVAssetResourceLoaderDelegate for StreamLoader {
        #[unsafe(method(resourceLoader:shouldWaitForLoadingOfRequestedResource:))]
        fn should_wait(&self, _loader: &AVAssetResourceLoader, request: &AVAssetResourceLoadingRequest) -> bool {
            serve(self.ivars().stream.as_ref(), request);
            true
        }
    }
);

/// Serves one loading request: its content information (when asked), then its byte range.
fn serve(stream: &dyn ByteStream, request: &AVAssetResourceLoadingRequest) {
    // SAFETY: `request` is the live loading request AVFoundation passed to the delegate.
    unsafe {
        if let Some(info) = request.contentInformationRequest() {
            let uti = content_type(&info, stream);
            info.setContentType(Some(&NSString::from_str(&uti)));
            info.setContentLength(i64::try_from(stream.len()).unwrap_or(i64::MAX));
            info.setByteRangeAccessSupported(true);
            info.setEntireLengthAvailableOnDemand(true);
        }
    }
    // SAFETY: as above; the data request may be absent for a metadata-only request.
    let data = unsafe { request.dataRequest() };
    let result = match &data {
        Some(data) => respond(stream, data),
        None => Ok(()),
    };
    match result {
        // SAFETY: `request` is not yet finished, and is live.
        Ok(()) => unsafe { request.finishLoading() },
        Err(error) => {
            let message = NSString::from_str(&error.to_string());
            let user_info: &AnyObject = &message;
            // SAFETY: `NSLocalizedDescriptionKey` is an immutable static Foundation string, the
            // value is a live `NSString`, and the dictionary outlives the error creation call.
            let info = unsafe {
                NSDictionary::<NSString, AnyObject>::from_slices(&[NSLocalizedDescriptionKey], &[user_info])
            };
            // SAFETY: the domain is a live `NSString` and `info` is a live user-info dictionary.
            let error = unsafe {
                NSError::errorWithDomain_code_userInfo(&NSString::from_str("RuneMediaStream"), -1, Some(&info))
            };
            // SAFETY: `request` is not yet finished, and is live; `error` outlives this call.
            unsafe { request.finishLoadingWithError(Some(&error)) };
        }
    }
}

/// Reads `data`'s requested range in [`CHUNK`] pieces into `respondWithData:` calls.
fn respond(stream: &dyn ByteStream, data: &AVAssetResourceLoadingDataRequest) -> std::io::Result<()> {
    let len = stream.len();
    // SAFETY: `data` is the live data request from the loading request.
    let (start, all, requested) =
        unsafe { (data.currentOffset(), data.requestsAllDataToEndOfResource(), data.requestedLength()) };
    let start = u64::try_from(start.max(0)).unwrap_or(0).min(len);
    let end = if all {
        len
    } else {
        start.saturating_add(u64::try_from(requested.max(0)).unwrap_or(u64::MAX)).min(len)
    };
    if start >= end {
        return Ok(());
    }
    // Only the bytes this request can use: AVFoundation probes with 2-byte requests, which
    // shouldn't each allocate a whole chunk.
    let mut buf = vec![0u8; usize::try_from((end - start).min(CHUNK as u64)).unwrap_or(CHUNK)];
    let mut offset = start;
    while offset < end {
        let want = usize::try_from((end - offset).min(CHUNK as u64)).unwrap_or(CHUNK).min(buf.len());
        let read = stream.read_at(offset, &mut buf[..want])?;
        if read == 0 {
            break;
        }
        let bytes = NSData::with_bytes(&buf[..read]);
        // SAFETY: `data` is live for the request, and `bytes` outlives this call.
        unsafe { data.respondWithData(&bytes) };
        offset += read as u64;
    }
    Ok(())
}

/// The UTI to announce: the extension's mapping, or a MIME fallback. Only when neither says what
/// the container is (`public.data`) does one of the request's own allowed types win, so a known
/// UTI is never replaced by an unrelated one.
fn content_type(info: &AVAssetResourceLoadingContentInformationRequest, stream: &dyn ByteStream) -> Cow<'static, str> {
    let preferred = uti_for(stream.ext(), stream.mime());
    // SAFETY: `info` is the live content information request from the loading request.
    let allowed = unsafe { info.allowedContentTypes() };
    let Some(allowed) = allowed else { return Cow::Borrowed(preferred) };
    if preferred != "public.data" || allowed.iter().any(|t| t.to_string() == preferred) {
        return Cow::Borrowed(preferred);
    }
    allowed.iter().next().map_or(Cow::Borrowed(preferred), |t| Cow::Owned(t.to_string()))
}

/// The `public.` UTI for a container extension, falling back to the MIME type.
fn uti_for(ext: &str, mime: &str) -> &'static str {
    const EXT_UTIS: &[(&str, &str)] = &[
        ("mp4", "public.mpeg-4"),
        ("m4v", "public.mpeg-4"),
        ("mp4v", "public.mpeg-4"),
        ("mov", "com.apple.quicktime-movie"),
        ("qt", "com.apple.quicktime-movie"),
        ("mp3", "public.mp3"),
        ("mp2", "public.mp3"),
        ("mpga", "public.mp3"),
        ("wav", "com.microsoft.waveform-audio"),
        ("wave", "com.microsoft.waveform-audio"),
        ("m4a", "public.mpeg-4-audio"),
        ("m4b", "public.mpeg-4-audio"),
        ("m4p", "public.mpeg-4-audio"),
        ("aac", "public.aac-audio"),
        ("aif", "public.aiff-audio"),
        ("aiff", "public.aiff-audio"),
        ("aifc", "public.aiff-audio"),
        ("flac", "org.xiph.flac"),
        ("caf", "com.apple.coreaudio-format"),
        ("3gp", "public.3gpp"),
        ("3gpp", "public.3gpp"),
        ("3g2", "public.3gpp2"),
        ("3gp2", "public.3gpp2"),
    ];
    const MIME_UTIS: &[(&str, &str)] = &[
        ("video/mp4", "public.mpeg-4"),
        ("video/quicktime", "com.apple.quicktime-movie"),
        ("audio/mp4", "public.mpeg-4-audio"),
        ("audio/m4a", "public.mpeg-4-audio"),
        ("audio/x-m4a", "public.mpeg-4-audio"),
        ("audio/mpeg", "public.mp3"),
        ("audio/mp3", "public.mp3"),
        ("audio/wav", "com.microsoft.waveform-audio"),
        ("audio/wave", "com.microsoft.waveform-audio"),
        ("audio/x-wav", "com.microsoft.waveform-audio"),
        ("audio/aiff", "public.aiff-audio"),
        ("audio/x-aiff", "public.aiff-audio"),
        ("audio/flac", "org.xiph.flac"),
        ("audio/x-flac", "org.xiph.flac"),
        ("audio/aac", "public.aac-audio"),
    ];
    if let Some(&(_, uti)) = EXT_UTIS.iter().find(|&&(e, _)| ext.eq_ignore_ascii_case(e)) {
        return uti;
    }
    let mime = mime.split(';').next().unwrap_or(mime).trim();
    MIME_UTIS
        .iter()
        .find(|&&(m, _)| mime.eq_ignore_ascii_case(m))
        .map_or("public.data", |&(_, uti)| uti)
}

/// An asset opened from memory together with the loader that must outlive it.
///
/// The resource loader holds its delegate weakly, so the handle is kept beside the asset (and by
/// whichever player, generator or decoder holds the asset) for as long as any load can happen.
pub(in crate::video) struct StreamAsset {
    asset: Retained<AVURLAsset>,
    handle: Option<StreamHandle>,
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

/// RAII owner of a serial libdispatch queue created via `dispatch_queue_create`.
struct SerialQueue(NonNull<c_void>);

// SAFETY: libdispatch queues are thread-safe and may be sent or released from any thread.
unsafe impl Send for SerialQueue {}
// SAFETY: serial libdispatch queues synchronize submitted work internally.
unsafe impl Sync for SerialQueue {}

impl SerialQueue {
    fn new(label: &CStr) -> Result<Self, String> {
        // SAFETY: `label` is a NUL-terminated C string and `NULL` (`DISPATCH_QUEUE_SERIAL`)
        // creates a serial queue with a +1 retain count owned by this wrapper.
        let raw = unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) };
        NonNull::new(raw).map(Self).ok_or_else(|| format!("dispatch_queue_create({label:?}) returned null"))
    }

    #[inline]
    fn as_objc_ptr(&self) -> *const AnyObject {
        self.0.as_ptr().cast::<AnyObject>()
    }
}

impl Drop for SerialQueue {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `dispatch_queue_t` with a balanced +1 retain count.
        unsafe { dispatch_release(self.0.as_ptr()) };
    }
}

/// The retained resource-loader delegate and its serial queue.
pub(in crate::video) struct StreamHandle {
    _delegate: Retained<StreamLoader>,
    _queue: SerialQueue,
}

impl StreamAsset {
    /// An asset with no stream loader (files and URLs).
    pub(super) fn plain(asset: Retained<AVURLAsset>) -> Self {
        Self { asset, handle: None }
    }

    /// Takes the loader handle out, for the owner that will keep it alive.
    pub(super) fn take_handle(&mut self) -> Option<StreamHandle> {
        self.handle.take()
    }

    /// Splits the opened asset and its optional resource-loader handle so a caller can own both.
    pub(super) fn into_parts(self) -> (Retained<AVURLAsset>, Option<StreamHandle>) {
        (self.asset, self.handle)
    }
}

impl std::ops::Deref for StreamAsset {
    type Target = AVURLAsset;

    fn deref(&self) -> &Self::Target {
        &self.asset
    }
}

/// Opens `stream` behind a synthetic `rune-stream://<id>.<ext>` URL served by a loader delegate.
pub(super) fn open(stream: &MediaStream) -> Result<StreamAsset, String> {
    let ext = if stream.ext().is_empty() { "bin" } else { stream.ext() };
    let text = format!("{SCHEME}://{}.{ext}", stream.id());
    let url = NSURL::URLWithString(&NSString::from_str(&text)).ok_or_else(|| format!("invalid media stream URL: {text}"))?;
    let restrictions = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.0);
    let restrictions: &AnyObject = &restrictions;
    #[cfg(target_os = "macos")]
    let options = {
        let aliases = NSNumber::new_bool(false);
        let aliases: &AnyObject = &aliases;
        // SAFETY: both `AVURLAsset*Key` constants are immutable static AVFoundation strings and the
        // values are live `NSNumber`s.
        unsafe {
            NSDictionary::<NSString, AnyObject>::from_slices(
                &[AVURLAssetReferenceRestrictionsKey, AVURLAssetShouldSupportAliasDataReferencesKey],
                &[restrictions, aliases],
            )
        }
    };
    #[cfg(target_os = "ios")]
    let options = {
        // SAFETY: `AVURLAssetReferenceRestrictionsKey` is an immutable static AVFoundation string
        // and `restrictions` is a live `NSNumber`.
        unsafe {
            NSDictionary::<NSString, AnyObject>::from_slices(
                &[AVURLAssetReferenceRestrictionsKey],
                &[restrictions],
            )
        }
    };
    // SAFETY: `url` is a live `NSURL` and `options` is a live dictionary of AVURLAsset options.
    let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&url, Some(&options)) };
    let ivars = LoaderIvars { stream: Arc::clone(stream.byte_stream()) };
    // SAFETY: `init` is `NSObject`'s designated initializer on a freshly allocated `StreamLoader`.
    let delegate: Retained<StreamLoader> = unsafe { msg_send![super(StreamLoader::alloc().set_ivars(ivars)), init] };
    let queue = SerialQueue::new(c"rune.media.stream")?;
    // SAFETY: `asset` is live; its resource loader stores the delegate weakly (`setDelegate:queue:`
    // takes `id<AVAssetResourceLoaderDelegate>` and `dispatch_queue_t`, both ObjC `@` pointers),
    // and the returned `StreamHandle` keeps both alive for the asset's whole life.
    unsafe {
        let loader = asset.resourceLoader();
        let delegate_proto: &ProtocolObject<dyn AVAssetResourceLoaderDelegate> = ProtocolObject::from_ref(&*delegate);
        let _: () = msg_send![&loader, setDelegate: delegate_proto, queue: queue.as_objc_ptr()];
    }
    Ok(StreamAsset { asset, handle: Some(StreamHandle { _delegate: delegate, _queue: queue }) })
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;