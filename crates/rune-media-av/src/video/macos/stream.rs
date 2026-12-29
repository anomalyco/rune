//! In-memory media on AVFoundation: an `AVAssetResourceLoader` delegate serves
//! [`MediaSource::Stream`] bytes to a synthetic `rune-stream://` URL, so a container held in
//! memory plays with no temporary file.

#![allow(unsafe_code)]

use crate::video::source::{ByteStream, MediaStream};
#[cfg(target_os = "macos")]
use rune_objc::av_foundation::AVURLAssetShouldSupportAliasDataReferencesKey;
use rune_objc::av_foundation::{
    AVAssetReferenceRestrictions, AVAssetResourceLoadingContentInformationRequest,
    AVAssetResourceLoadingDataRequest, AVAssetResourceLoadingRequest, AVURLAsset,
    AVURLAssetReferenceRestrictionsKey,
};
use rune_objc::foundation::{
    NSData, NSDictionary, NSError, NSLocalizedDescriptionKey, NSNumber, NSString, NSURL,
};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Id, Imp, NO, Retained, Sel, YES, class, ivar_ptr_mut, msg_send,
    msg_send_super, register_once, sel,
};
use std::borrow::Cow;
use std::ffi::{CStr, c_char, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::{Arc, OnceLock};

/// Bytes handed to one `respondWithData:` call.
const CHUNK: usize = 128 * 1024;

/// The scheme AVFoundation routes to our loader delegate.
const SCHEME: &str = "rune-stream";

const IVAR_NAME: &CStr = c"_rune_ivars";

const SHOULD_WAIT_ENC: &CStr = if cfg!(any(
    target_arch = "aarch64",
    all(target_os = "ios", target_pointer_width = "64", not(target_abi = "macabi")),
)) {
    c"B@:@@"
} else {
    c"c@:@@"
};

static STREAM_LOADER_CLS: OnceLock<&'static Class> = OnceLock::new();

struct LoaderIvars {
    stream: Arc<dyn ByteStream>,
}

unsafe extern "C-unwind" fn stream_loader_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a live `RuneMediaStreamLoader` being deallocated; `_rune_ivars` holds
    // null or a uniquely owned `Box<LoaderIvars>` written by `new_stream_loader`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) {
            let raw = slot.replace(ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<LoaderIvars>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

unsafe extern "C-unwind" fn stream_loader_should_wait(
    this: *mut AnyObject,
    _cmd: Sel,
    _loader: *mut AnyObject,
    request: *mut AVAssetResourceLoadingRequest,
) -> BOOL {
    if request.is_null() {
        return NO;
    }
    // SAFETY: `this` is a live `RuneMediaStreamLoader` whose `_rune_ivars` points to an immutable
    // `LoaderIvars` alive until `dealloc`.
    let Some(slot) = (unsafe { ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) }) else {
        return NO;
    };
    // SAFETY: `slot` is an aligned initialized ivar pointer.
    let raw = unsafe { *slot };
    if raw.is_null() {
        return NO;
    }
    // SAFETY: `raw` is the live `Box<LoaderIvars>` owned by `this`, and `request` is a live
    // non-null `AVAssetResourceLoadingRequest` for the duration of this delegate callback.
    let (ivars, req) = unsafe { (&*raw.cast::<LoaderIvars>(), &*request) };
    let completed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve(ivars.stream.as_ref(), req);
    }))
    .is_ok();
    if completed || req.is_finished() { YES } else { NO }
}

fn stream_loader_class() -> &'static Class {
    register_once(
        &STREAM_LOADER_CLS,
        class!(NSObject),
        c"RuneMediaStreamLoader",
        |builder| {
            // SAFETY: `*mut c_void` matches Objective-C type encoding `^v`.
            let added_ivar = unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") };
            assert!(added_ivar, "failed to add _rune_ivars to RuneMediaStreamLoader");
            // SAFETY: `stream_loader_dealloc` matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    stream_loader_dealloc,
                )
            };
            // SAFETY: `v@:` matches `-[NSObject dealloc]`.
            let added_dealloc = unsafe { builder.add_method(sel!(dealloc), dealloc_imp, c"v@:") };
            assert!(added_dealloc, "failed to add dealloc to RuneMediaStreamLoader");
            // SAFETY: `stream_loader_should_wait` matches `BOOL (*)(id, SEL, id, id)`.
            let should_wait_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AVAssetResourceLoadingRequest,
                    ) -> BOOL,
                    Imp,
                >(stream_loader_should_wait)
            };
            // SAFETY: `SHOULD_WAIT_ENC` matches `AVAssetResourceLoaderDelegate`.
            let added_sw = unsafe {
                builder.add_method(
                    sel!(resourceLoader:shouldWaitForLoadingOfRequestedResource:),
                    should_wait_imp,
                    SHOULD_WAIT_ENC,
                )
            };
            assert!(added_sw, "failed to add resourceLoader delegate method");
            // SAFETY: NUL-terminated protocol name; `objc_getProtocol` returns null if absent.
            let proto = unsafe { objc_getProtocol(c"AVAssetResourceLoaderDelegate".as_ptr()) };
            if !proto.is_null() {
                // SAFETY: `proto` is a live process-global protocol descriptor.
                let _added = builder.add_protocol(unsafe { &*proto });
            }
        },
    )
}

fn new_stream_loader(ivars: LoaderIvars) -> Retained<AnyObject> {
    let cls = stream_loader_class();
    // SAFETY: `cls` is a registered `NSObject` subclass responding to `+alloc`/`-init`.
    let raw: Id = unsafe {
        let alloc: Id = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is a `+1` retained instance returned by `alloc`/`init`.
    let obj = unsafe { Retained::from_retained(raw) }
        .expect("RuneMediaStreamLoader alloc/init returned nil");
    let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
    // SAFETY: `_rune_ivars` was registered as `*mut c_void` on `RuneMediaStreamLoader`, and no
    // other thread can observe `obj` until we finish storing `boxed` and return it.
    unsafe {
        let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), IVAR_NAME)
            .expect("RuneMediaStreamLoader missing _rune_ivars");
        slot.write(boxed);
    }
    obj
}

fn finish_with_error(request: &AVAssetResourceLoadingRequest, message: &str) {
    let message = NSString::from_str(message);
    // SAFETY: `NSLocalizedDescriptionKey` is an immutable static Foundation `NSString *`,
    // `message` is a live `NSString`, and the dictionary outlives error creation.
    let info =
        unsafe { NSDictionary::from_pairs(&[NSLocalizedDescriptionKey], &[message.as_objc_ptr()]) };
    // SAFETY: the domain is a live `NSString` and `info` maps `NSLocalizedDescriptionKey` to an `NSString`.
    let error = unsafe {
        NSError::with_domain_code_user_info(&NSString::from_str("RuneMediaStream"), -1, Some(&info))
    };
    request.finish_loading_with_error(Some(&error));
}

/// Serves one loading request: its content information (when asked), then its byte range.
fn serve(stream: &dyn ByteStream, request: &AVAssetResourceLoadingRequest) {
    if let Some(info) = request.content_information_request() {
        let uti = match content_type(&info, stream) {
            Ok(uti) => uti,
            Err(message) => {
                finish_with_error(request, &message);
                return;
            }
        };
        info.set_content_type(Some(&NSString::from_str(&uti)));
        info.set_content_length(i64::try_from(stream.len()).unwrap_or(i64::MAX));
        info.set_byte_range_access_supported(true);
        info.set_entire_length_available_on_demand(true);
    }
    let data = request.data_request();
    let result = match &data {
        Some(data) => respond(stream, data),
        None => Ok(()),
    };
    match result {
        // SAFETY: `request` is live and not yet finished; when `content_information_request()`
        // was present, `content_type` validated the assigned UTI against any non-empty
        // `allowed_content_types()` list above.
        Ok(()) => unsafe { request.finish_loading() },
        Err(error) => finish_with_error(request, &error.to_string()),
    }
}

/// Reads `data`'s requested range in [`CHUNK`] pieces into `respondWithData:` calls.
fn respond(stream: &dyn ByteStream, data: &AVAssetResourceLoadingDataRequest) -> std::io::Result<()> {
    let len = stream.len();
    let (start, all, requested) = (
        data.current_offset(),
        data.requests_all_data_to_end_of_resource(),
        data.requested_length(),
    );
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
        data.respond_with_data(&bytes);
        offset += read as u64;
    }
    Ok(())
}

/// The UTI to announce: the extension's mapping, or a MIME fallback. Only when neither says what
/// the container is (`public.data`) does one of the request's own allowed types win, so a known
/// UTI is never replaced by an unrelated one. When `allowed_content_types()` is present and
/// non-empty, returns `Err` if a known UTI is not listed so `finish_loading()` cannot raise an
/// Objective-C exception.
fn content_type(
    info: &AVAssetResourceLoadingContentInformationRequest,
    stream: &dyn ByteStream,
) -> Result<Cow<'static, str>, String> {
    let preferred = uti_for(stream.ext(), stream.mime());
    let Some(allowed) = info.allowed_content_types() else {
        return Ok(Cow::Borrowed(preferred));
    };
    let count = allowed.count();
    if count == 0 {
        return Ok(Cow::Borrowed(preferred));
    }
    let mut first = None;
    for i in 0..count {
        let Some(obj) = allowed.object_at_index(i) else {
            continue;
        };
        // SAFETY: `allowedContentTypes` contains `NSString` UTI objects.
        let s = unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) };
        if s == preferred {
            return Ok(Cow::Borrowed(preferred));
        }
        if first.is_none() {
            first = Some(s);
        }
    }
    if preferred == "public.data" {
        return first
            .map(Cow::Owned)
            .ok_or_else(|| format!("content type '{preferred}' is not in allowedContentTypes"));
    }
    Err(format!("content type '{preferred}' is not in allowedContentTypes"))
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
    fn as_raw(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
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
    _delegate: Retained<AnyObject>,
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
pub(super) const LIVE_UNSUPPORTED_ERROR: &str = if cfg!(target_os = "ios") {
    "raw live byte streams aren't supported on iOS (AVFoundation requires a known-length random-access stream or an HLS .m3u8 URL); use Player::url with HLS or a finite MediaStream"
} else {
    "raw live byte streams aren't supported on macOS (AVFoundation requires a known-length random-access stream or an HLS .m3u8 URL); use Player::url with HLS or a finite MediaStream"
};

pub(super) fn open(stream: &MediaStream) -> Result<StreamAsset, String> {
    if stream.is_live() {
        return Err(LIVE_UNSUPPORTED_ERROR.to_owned());
    }
    let ext = if stream.ext().is_empty() { "bin" } else { stream.ext() };
    let text = format!("{SCHEME}://{}.{ext}", stream.id());
    let url = NSURL::with_string(&NSString::from_str(&text)).ok_or_else(|| format!("invalid media stream URL: {text}"))?;
    let restrictions = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.0);
    #[cfg(target_os = "macos")]
    let options = {
        let aliases = NSNumber::new_bool(false);
        // SAFETY: both `AVURLAsset*Key` constants are immutable static AVFoundation `NSString *`
        // pointers and the values are live `NSNumber`s.
        unsafe {
            NSDictionary::from_pairs(
                &[AVURLAssetReferenceRestrictionsKey, AVURLAssetShouldSupportAliasDataReferencesKey],
                &[restrictions.as_objc_ptr().cast_const(), aliases.as_objc_ptr().cast_const()],
            )
        }
    };
    #[cfg(target_os = "ios")]
    let options = {
        // SAFETY: `AVURLAssetReferenceRestrictionsKey` is an immutable static AVFoundation
        // `NSString *` pointer and `restrictions` is a live `NSNumber`.
        unsafe {
            NSDictionary::from_pairs(
                &[AVURLAssetReferenceRestrictionsKey],
                &[restrictions.as_objc_ptr().cast_const()],
            )
        }
    };
    // SAFETY: `url` is a live `NSURL` and `options` is a live dictionary of AVURLAsset options.
    let asset = unsafe { AVURLAsset::with_url_options(&url, Some(&options)) };
    let delegate = new_stream_loader(LoaderIvars { stream: Arc::clone(stream.byte_stream()) });
    let queue = SerialQueue::new(c"rune.media.stream")?;
    let loader = asset.resource_loader();
    // SAFETY: `delegate` implements `AVAssetResourceLoaderDelegate`, `queue` is a valid serial
    // `dispatch_queue_t`, `LoaderIvars` holds only `Arc<dyn ByteStream>` (`'static + Send + Sync`),
    // and the returned `StreamHandle` keeps both alive for the asset's whole life.
    unsafe { loader.set_delegate_queue(Some(&delegate), queue.as_raw()) };
    Ok(StreamAsset { asset, handle: Some(StreamHandle { _delegate: delegate, _queue: queue }) })
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;