//! Apple (macOS and iOS) `AVCaptureSession` live camera capture and
//! `AVCaptureVideoDataOutputSampleBufferDelegate` bridge pushing zero-copy `CVPixelBuffer` frames
//! into [`NativeSurface`](crate::NativeSurface).

#![allow(unsafe_code)]

use super::device::{
    alloc_init, configure_device_fps, configure_session, create_device_input, resolve_device,
};
use super::imp::{
    error_description, has_usage_description, lookup_nsstring_symbol, permission, responds_to_obj,
    video_media_type,
};
use super::{classify_av_error_code, select_supported_pixel_format};
use crate::camera::{CameraConfig, CameraError, CaptureState, MediaPermission};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use crate::native_surface::macos::PixelBuffer;
use rune_objc::core_media::CMSampleBuffer;
use rune_objc::core_video::{
    OSType, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
    kCVPixelFormatType_64RGBAHalf, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use rune_objc::foundation::{
    NSArray, NSDictionary, NSError, NSNotification, NSNotificationCenter, NSNumber,
};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, RcBlock, Retained, Sel, autoreleasepool, class, from_objc_bool,
    ivar_ptr_mut, lookup_class, msg_send, msg_send_super, objc_bool, register_once, sel,
};
use std::ffi::{CStr, c_char, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const IVAR_NAME: &CStr = c"_rune_ivars";
const MAX_CONSECUTIVE_FRAME_FAILURES: u32 = 8;

/// Preferred CoreVideo pixel formats accepted by `PixelBuffer::new`, ordered from most widely
/// supported 8-bit NV12 to BGRA and 10-bit/half-float fallbacks.
const PREFERRED_PIXEL_FORMATS: [OSType; 6] = [
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_32BGRA,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_64RGBAHalf,
];

static SAMPLE_DELEGATE_CLS: OnceLock<&'static Class> = OnceLock::new();

#[link(name = "System", kind = "dylib")]
// SAFETY: `dispatch_queue_create`, `dispatch_async_f`, and `dispatch_release` are standard
// libdispatch C ABI functions provided by Darwin `libSystem` on macOS and iOS.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
    fn dispatch_release(object: *mut c_void);
}

struct SerialQueue(NonNull<c_void>);

// SAFETY: libdispatch queues are thread-safe to transfer, submit to, and release from any thread.
unsafe impl Send for SerialQueue {}
// SAFETY: libdispatch queues are internally synchronized across concurrent callers.
unsafe impl Sync for SerialQueue {}

impl SerialQueue {
    fn new(label: &CStr) -> Option<Self> {
        // SAFETY: `label` is a static NUL-terminated C string; `NULL` requests a serial queue.
        let raw = unsafe { dispatch_queue_create(label.as_ptr(), ptr::null()) };
        NonNull::new(raw).map(Self)
    }

    fn as_raw(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for SerialQueue {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `dispatch_queue_t` with a `+1` retain count.
        unsafe { dispatch_release(self.0.as_ptr()) };
    }
}

#[derive(Clone)]
struct SendObjc(Retained<AnyObject>);

// SAFETY: Stored `AVCaptureSession`, `AVCaptureVideoDataOutput`, `RuneCameraSampleDelegate`
// (whose ivar holds only `Arc`-backed atomic state), and `NSNotificationCenter` observer tokens
// are mutated only on the dedicated serial `session_queue` or via thread-safe retain/release.
unsafe impl Send for SendObjc {}

struct OutputIvars {
    surface: NativeSurface,
    capture_state: Arc<CaptureState>,
    shared: Weak<AppleStreamShared>,
    frame_seq: AtomicU64,
    consecutive_failures: AtomicU32,
}

// SAFETY: Registered as `-[RuneCameraSampleDelegate dealloc]` (`v@:`); invoked once by the
// Objective-C runtime with a live, uniquely owned `this` pointer during deallocation.
unsafe extern "C-unwind" fn sample_delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a `RuneCameraSampleDelegate` being deallocated; `_rune_ivars` holds
    // null or a uniquely owned `Box<OutputIvars>` stored by `new_sample_delegate`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) {
            let raw = slot.replace(ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<OutputIvars>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

/// # Safety
///
/// `this` must be a live `RuneCameraSampleDelegate` instance outliving the returned reference.
unsafe fn load_output_ivars<'a>(this: *mut AnyObject) -> Option<&'a OutputIvars> {
    if this.is_null() {
        return None;
    }
    // SAFETY: `_rune_ivars` is registered on `RuneCameraSampleDelegate` as `*mut c_void`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) }?;
    // SAFETY: `slot` is aligned and initialized to null or `Box<OutputIvars>`.
    let raw = unsafe { *slot };
    if raw.is_null() {
        None
    } else {
        // SAFETY: `raw` remains live and immutably shared until `dealloc`.
        Some(unsafe { &*raw.cast::<OutputIvars>() })
    }
}

// SAFETY: Registered as `AVCaptureVideoDataOutputSampleBufferDelegate`'s
// `captureOutput:didOutputSampleBuffer:fromConnection:` (`v@:@@@`); AVFoundation supplies a live
// `this` and a null or live `sample` pointer for the duration of this callback.
unsafe extern "C-unwind" fn capture_did_output_sample_buffer(
    this: *mut AnyObject,
    _cmd: Sel,
    _output: *mut AnyObject,
    sample: *mut CMSampleBuffer,
    _connection: *mut AnyObject,
) {
    if sample.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneCameraSampleDelegate` for the duration of the callback.
        let Some(ivars) = (unsafe { load_output_ivars(this) }) else {
            return;
        };
        if ivars.capture_state.is_stopped() {
            return;
        }
        // SAFETY: `sample` is a non-null live `CMSampleBuffer` during the delegate callback.
        let sample_ref = unsafe { &*sample };
        if !sample_ref.is_valid() || !sample_ref.data_is_ready() {
            return;
        }
        let Some(cv) = sample_ref.pixel_buffer() else {
            return;
        };
        let reason = match PixelBuffer::new(cv) {
            Ok(pb) => {
                let seq = ivars.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
                match ivars.surface.push(pb, seq) {
                    Ok(()) => {
                        ivars.consecutive_failures.store(0, Ordering::Relaxed);
                        return;
                    }
                    Err(err) => err,
                }
            }
            Err(err) => err,
        };
        let failures = ivars.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= MAX_CONSECUTIVE_FRAME_FAILURES {
            let detail = reason.trim();
            let msg = if detail.is_empty() {
                format!("failed to import camera frame after {failures} consecutive attempts")
            } else {
                format!(
                    "failed to import camera frame after {failures} consecutive attempts: {detail}"
                )
            };
            let err = CameraError::Backend(msg);
            if let Some(shared) = ivars.shared.upgrade() {
                request_stop(&shared, Some(err));
            } else {
                ivars.capture_state.fail(err);
            }
        }
    }))
    .ok();
}

fn sample_delegate_class() -> &'static Class {
    register_once(
        &SAMPLE_DELEGATE_CLS,
        class!(NSObject),
        c"RuneCameraSampleDelegate",
        |builder| {
            // SAFETY: `*mut c_void` matches Objective-C type encoding `^v`.
            let added_ivar = unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") };
            assert!(
                added_ivar,
                "failed to add _rune_ivars to RuneCameraSampleDelegate"
            );

            // SAFETY: `sample_delegate_dealloc` matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    sample_delegate_dealloc,
                )
            };
            // SAFETY: `v@:` matches `-[NSObject dealloc]`.
            assert!(unsafe { builder.add_method(sel!(dealloc), dealloc_imp, c"v@:") });

            // SAFETY: `capture_did_output_sample_buffer` matches
            // `captureOutput:didOutputSampleBuffer:fromConnection:`.
            let output_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut CMSampleBuffer,
                        *mut AnyObject,
                    ),
                    Imp,
                >(capture_did_output_sample_buffer)
            };
            // SAFETY: `v@:@@@` matches `void (id, SEL, id, CMSampleBufferRef, id)` on 64-bit Apple.
            assert!(unsafe {
                builder.add_method(
                    sel!(captureOutput:didOutputSampleBuffer:fromConnection:),
                    output_imp,
                    c"v@:@@@",
                )
            });

            // SAFETY: Static NUL-terminated protocol name.
            let proto = unsafe {
                objc_getProtocol(c"AVCaptureVideoDataOutputSampleBufferDelegate".as_ptr())
            };
            if !proto.is_null() {
                // SAFETY: `proto` is a live process-global protocol descriptor.
                builder.add_protocol(unsafe { &*proto });
            }
        },
    )
}

fn new_sample_delegate(ivars: OutputIvars) -> Option<Retained<AnyObject>> {
    let obj = alloc_init(sample_delegate_class())?;
    let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
    // SAFETY: `_rune_ivars` is registered on `obj`'s class and no other thread holds `obj`.
    unsafe {
        let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), IVAR_NAME)
            .expect("RuneCameraSampleDelegate missing _rune_ivars");
        slot.write(boxed);
    }
    Some(obj)
}

struct LiveCamera {
    session: SendObjc,
    output: SendObjc,
    // `AVCaptureVideoDataOutput.sampleBufferDelegate` is weak; keep it alive until teardown.
    _delegate: SendObjc,
    observer: Option<SendObjc>,
    _sample_queue: SerialQueue,
    session_queue: Arc<SerialQueue>,
    // Set before invoking `startRunning` so teardown always calls `stopRunning`, even when
    // `isRunning` returns `false` (iOS preserves interrupted background start requests).
    start_attempted: bool,
}

enum StreamPhase {
    Starting(Option<LiveCamera>),
    Running(LiveCamera),
    Stopping(Option<LiveCamera>),
    Stopped,
}

struct AppleStreamShared {
    phase: Mutex<StreamPhase>,
    capture_state: Arc<CaptureState>,
}

fn teardown_live(mut live: LiveCamera) {
    if let Some(token) = live.observer.take()
        && lookup_class(c"NSNotificationCenter").is_some()
    {
        NSNotificationCenter::default_center().remove_observer(&token.0);
    }
    // SAFETY: `output` is a live `AVCaptureVideoDataOutput`; clearing delegate and queue stops
    // AVFoundation from scheduling further sample callbacks.
    let (): () = unsafe {
        msg_send![
            live.output.0.as_ptr(),
            setSampleBufferDelegate: ptr::null::<AnyObject>(),
            queue: ptr::null::<c_void>()
        ]
    };
    if live.start_attempted {
        // SAFETY: `session` is a live `AVCaptureSession` on the dedicated serial `session_queue`.
        let (): () = unsafe { msg_send![live.session.0.as_ptr(), stopRunning] };
    }
    drop(live);
}

// SAFETY: Invoked once by libdispatch on `session_queue` with a uniquely owned
// `Box<LiveCamera>` pointer allocated by `dispatch_teardown`.
unsafe extern "C" fn teardown_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: Ownership of `LiveCamera` was transferred via `Box::into_raw`.
    let live = unsafe { *Box::from_raw(ctx.cast::<LiveCamera>()) };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        autoreleasepool(|| teardown_live(live));
    }))
    .ok();
}

fn dispatch_teardown(live: LiveCamera) {
    let queue = Arc::clone(&live.session_queue);
    let ctx = Box::into_raw(Box::new(live)).cast::<c_void>();
    // SAFETY: `queue` remains retained across `dispatch_async_f` via the local `Arc`, and `ctx`
    // transfers a uniquely owned `Box<LiveCamera>` consumed once by `teardown_trampoline`.
    unsafe { dispatch_async_f(queue.as_raw(), ctx, teardown_trampoline) };
}

fn run_start_on_queue(shared: &Arc<AppleStreamShared>) {
    let (session, abort_live) = {
        let mut phase = lock(&shared.phase);
        match mem::replace(&mut *phase, StreamPhase::Stopped) {
            StreamPhase::Starting(Some(mut live)) if !shared.capture_state.is_stopped() => {
                live.start_attempted = true;
                let session = live.session.clone();
                *phase = StreamPhase::Starting(Some(live));
                (Some(session), None)
            }
            StreamPhase::Starting(live) | StreamPhase::Stopping(live) => (None, live),
            StreamPhase::Running(live) => {
                *phase = StreamPhase::Running(live);
                (None, None)
            }
            StreamPhase::Stopped => (None, None),
        }
    };
    if let Some(live) = abort_live {
        teardown_live(live);
        return;
    }
    let Some(session) = session else {
        return;
    };

    // SAFETY: `session` is a live `AVCaptureSession` running on the dedicated serial
    // `session_queue` with no Rust mutexes held so concurrent `stop()` never deadlocks.
    let (): () = unsafe { msg_send![session.0.as_ptr(), startRunning] };
    // SAFETY: `session` is a live `AVCaptureSession`; `isRunning` returns `BOOL`.
    let running_raw: BOOL = unsafe { msg_send![session.0.as_ptr(), isRunning] };
    let is_running = from_objc_bool(running_raw);
    drop(session);

    let (report_err, to_teardown) = {
        let mut phase = lock(&shared.phase);
        match (is_running, mem::replace(&mut *phase, StreamPhase::Stopped)) {
            (true, StreamPhase::Starting(Some(live))) if !shared.capture_state.is_stopped() => {
                *phase = StreamPhase::Running(live);
                (None, None)
            }
            (true, StreamPhase::Starting(live) | StreamPhase::Stopping(live)) => (None, live),
            (true, StreamPhase::Running(live)) => {
                *phase = StreamPhase::Running(live);
                (None, None)
            }
            (true, StreamPhase::Stopped) | (false, StreamPhase::Stopped) => (None, None),
            (false, StreamPhase::Starting(live)) => {
                let err = (!shared.capture_state.is_stopped())
                    .then(|| CameraError::Backend("camera capture session failed to start".into()));
                (err, live)
            }
            (false, StreamPhase::Stopping(live)) => (None, live),
            (false, StreamPhase::Running(live)) => (
                Some(CameraError::Backend(
                    "camera capture session stopped unexpectedly".into(),
                )),
                Some(live),
            ),
        }
    };

    if let Some(err) = report_err {
        shared.capture_state.fail(err);
    }
    if let Some(live) = to_teardown {
        teardown_live(live);
    }
}

// SAFETY: Invoked once by libdispatch on `session_queue` with one strong
// `Arc<AppleStreamShared>` count transferred by `dispatch_start`.
unsafe extern "C" fn start_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: Ownership of one strong `Arc` count was transferred via `Arc::into_raw`.
    let shared = unsafe { Arc::from_raw(ctx.cast_const().cast::<AppleStreamShared>()) };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        autoreleasepool(|| run_start_on_queue(&shared));
    }))
    .ok();
}

fn dispatch_start(queue: &SerialQueue, shared: Arc<AppleStreamShared>) {
    let ctx = Arc::into_raw(shared).cast_mut().cast::<c_void>();
    // SAFETY: `queue` is a live serial `dispatch_queue_t`, and `ctx` transfers one strong
    // `Arc<AppleStreamShared>` count consumed once by `start_trampoline`.
    unsafe { dispatch_async_f(queue.as_raw(), ctx, start_trampoline) };
}

fn request_stop(shared: &Arc<AppleStreamShared>, err: Option<CameraError>) {
    if let Some(err) = err {
        shared.capture_state.fail(err);
    } else {
        shared.capture_state.mark_stopped();
    }
    let to_stop = {
        let mut phase = lock(&shared.phase);
        match mem::replace(&mut *phase, StreamPhase::Stopped) {
            StreamPhase::Starting(live) | StreamPhase::Stopping(live) => {
                *phase = StreamPhase::Stopping(live);
                None
            }
            StreamPhase::Running(live) => Some(live),
            StreamPhase::Stopped => None,
        }
    };
    if let Some(live) = to_stop {
        dispatch_teardown(live);
    }
}

pub(in crate::camera) struct AppleSession {
    shared: Arc<AppleStreamShared>,
}

impl Drop for AppleSession {
    fn drop(&mut self) {
        request_stop(&self.shared, None);
    }
}

fn extract_notification_error(note: NonNull<NSNotification>) -> CameraError {
    let fallback = "camera capture session failed";
    // SAFETY: Foundation guarantees `note` is a live `NSNotification` for the callback.
    let Some(info) = unsafe { note.as_ref() }.user_info() else {
        return CameraError::Backend(fallback.into());
    };
    let Some(key) = lookup_nsstring_symbol(c"AVCaptureSessionErrorKey") else {
        return CameraError::Backend(fallback.into());
    };
    let Some(val) = info.object_for_str_key(&key) else {
        return CameraError::Backend(fallback.into());
    };
    let Some(err_cls) = lookup_class(c"NSError") else {
        return CameraError::Backend(fallback.into());
    };
    // SAFETY: `val` is a live dictionary entry and `err_cls` is `NSError`.
    let is_err: BOOL = unsafe { msg_send![&*val, isKindOfClass: err_cls] };
    if !from_objc_bool(is_err) {
        return CameraError::Backend(fallback.into());
    }
    // SAFETY: Verified `val` is an `NSError` via `isKindOfClass:`.
    let err = unsafe { val.cast::<NSError>() };
    classify_av_error_code(err.code(), error_description(&err, fallback))
}

fn observe_runtime_error(
    session: &AnyObject,
    weak_shared: Weak<AppleStreamShared>,
) -> Option<SendObjc> {
    lookup_class(c"NSNotificationCenter")?;
    let name = lookup_nsstring_symbol(c"AVCaptureSessionRuntimeErrorNotification")?;
    let center = NSNotificationCenter::default_center();
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            autoreleasepool(|| {
                if let Some(shared) = weak_shared.upgrade() {
                    let err = extract_notification_error(note);
                    request_stop(&shared, Some(err));
                }
            });
        }))
        .ok();
    });
    // SAFETY: `center` is `NSNotificationCenter.defaultCenter`, `name` and `session` are live,
    // `block` captures only `'static` `Send + Sync` `Weak<AppleStreamShared>`, and the returned
    // token is removed via `remove_observer` during `teardown_live`.
    let token = unsafe { center.add_observer_for_name(Some(&name), Some(session), None, &block) };
    Some(SendObjc(token))
}

fn select_output_pixel_format(output: *mut AnyObject) -> Result<OSType, CameraError> {
    if !responds_to_obj(output, sel!(availableVideoCVPixelFormatTypes)) {
        return Err(CameraError::Unsupported(
            "AVCaptureVideoDataOutput selectors are unavailable".into(),
        ));
    }
    let Some(num_cls) = lookup_class(c"NSNumber") else {
        return Err(CameraError::Unsupported("NSNumber is unavailable".into()));
    };
    // SAFETY: Verified `output` responds to `availableVideoCVPixelFormatTypes`
    // (`NSArray<NSNumber *>`).
    let raw: *mut NSArray = unsafe { msg_send![output, availableVideoCVPixelFormatTypes] };
    // SAFETY: `raw` is null or a live autoreleased `NSArray *`.
    let Some(list) = (unsafe { Retained::retain_raw(raw) }) else {
        return Err(CameraError::Unsupported(
            "camera output does not report any supported pixel formats".into(),
        ));
    };
    let count = list.count();
    let mut available = Vec::with_capacity(count);
    for idx in 0..count {
        let Some(item) = list.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `item` is a live array entry and `num_cls` is `NSNumber`.
        let is_num: BOOL = unsafe { msg_send![&*item, isKindOfClass: num_cls] };
        if !from_objc_bool(is_num) {
            continue;
        }
        // SAFETY: Verified `item` is an `NSNumber` via `isKindOfClass:`.
        let num = unsafe { item.cast::<NSNumber>() };
        available.push(num.unsigned_int_value());
    }
    select_supported_pixel_format(&PREFERRED_PIXEL_FORMATS, &available).ok_or_else(|| {
        CameraError::Unsupported(
            "camera output does not support a compatible CoreVideo pixel format".into(),
        )
    })
}

pub(in crate::camera) fn start(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<AppleSession, CameraError> {
    if !has_usage_description() {
        if cfg!(debug_assertions) {
            eprintln!(
                "rune: Info.plist is missing a non-empty NSCameraUsageDescription; \
                 refusing to start camera capture"
            );
        }
        return Err(CameraError::PermissionDenied(
            "missing NSCameraUsageDescription in Info.plist".into(),
        ));
    }
    match permission() {
        MediaPermission::Granted => {}
        MediaPermission::Denied | MediaPermission::Restricted => {
            return Err(CameraError::PermissionDenied(
                "camera permission is denied".into(),
            ));
        }
        MediaPermission::Undetermined => {
            return Err(CameraError::PermissionDenied(
                "camera permission has not been granted".into(),
            ));
        }
    }

    autoreleasepool(|| {
        let Some(session_cls) = lookup_class(c"AVCaptureSession") else {
            return Err(CameraError::Unsupported(
                "AVCaptureSession is unavailable".into(),
            ));
        };
        let Some(input_cls) = lookup_class(c"AVCaptureDeviceInput") else {
            return Err(CameraError::Unsupported(
                "AVCaptureDeviceInput is unavailable".into(),
            ));
        };
        let Some(output_cls) = lookup_class(c"AVCaptureVideoDataOutput") else {
            return Err(CameraError::Unsupported(
                "AVCaptureVideoDataOutput is unavailable".into(),
            ));
        };
        let Some(video) = video_media_type() else {
            return Err(CameraError::Unsupported(
                "AVMediaTypeVideo is unavailable".into(),
            ));
        };

        let device = resolve_device(config, &video)?;
        let input = create_device_input(input_cls, &device)?;
        let session = alloc_init(session_cls)
            .ok_or_else(|| CameraError::Backend("failed to initialize AVCaptureSession".into()))?;
        let output = alloc_init(output_cls).ok_or_else(|| {
            CameraError::Backend("failed to initialize AVCaptureVideoDataOutput".into())
        })?;
        if !responds_to_obj(output.as_ptr(), sel!(availableVideoCVPixelFormatTypes))
            || !responds_to_obj(output.as_ptr(), sel!(setVideoSettings:))
            || !responds_to_obj(output.as_ptr(), sel!(setAlwaysDiscardsLateVideoFrames:))
            || !responds_to_obj(output.as_ptr(), sel!(setSampleBufferDelegate:queue:))
        {
            return Err(CameraError::Unsupported(
                "AVCaptureVideoDataOutput selectors are unavailable".into(),
            ));
        }

        configure_session(session.as_ptr(), input.as_ptr(), output.as_ptr(), config)?;
        let pixel_format = select_output_pixel_format(output.as_ptr())?;
        // Only `kCVPixelBufferPixelFormatTypeKey` is set here because iOS forbids other keys in
        // `AVCaptureVideoDataOutput.videoSettings`.
        let fmt_num = NSNumber::new_u32(pixel_format);
        // SAFETY: `kCVPixelBufferPixelFormatTypeKey` is an immutable static `CFStringRef`
        // toll-free bridged to `NSString` (conforming to `NSCopying`), and `fmt_num` is live.
        let settings = unsafe {
            NSDictionary::from_pairs(
                &[kCVPixelBufferPixelFormatTypeKey.cast::<AnyObject>()],
                &[fmt_num.as_objc_ptr().cast_const()],
            )
        };
        // SAFETY: Verified `output` responds to both setters; `settings` is a live `NSDictionary`
        // selecting a pixel format reported by `availableVideoCVPixelFormatTypes`.
        unsafe {
            let (): () = msg_send![output.as_ptr(), setVideoSettings: settings.as_ptr()];
            let (): () =
                msg_send![output.as_ptr(), setAlwaysDiscardsLateVideoFrames: objc_bool(true)];
        }

        if let Some(fps) = config.fps {
            configure_device_fps(&device, fps);
        }

        let sample_queue = SerialQueue::new(c"dev.rune.camera-sample").ok_or_else(|| {
            CameraError::Backend("failed to create camera sample dispatch queue".into())
        })?;
        let session_queue =
            Arc::new(SerialQueue::new(c"dev.rune.camera-session").ok_or_else(|| {
                CameraError::Backend("failed to create camera session dispatch queue".into())
            })?);
        let shared = Arc::new(AppleStreamShared {
            phase: Mutex::new(StreamPhase::Starting(None)),
            capture_state: state,
        });
        let delegate = new_sample_delegate(OutputIvars {
            surface: surface.clone(),
            capture_state: Arc::clone(&shared.capture_state),
            shared: Arc::downgrade(&shared),
            frame_seq: AtomicU64::new(0),
            consecutive_failures: AtomicU32::new(0),
        })
        .ok_or_else(|| CameraError::Backend("failed to allocate camera sample delegate".into()))?;

        // SAFETY: Verified `output` responds to `setSampleBufferDelegate:queue:`; `delegate` and
        // `sample_queue` are live and kept alive until `teardown_live` clears them.
        let (): () = unsafe {
            msg_send![
                output.as_ptr(),
                setSampleBufferDelegate: delegate.as_ptr(),
                queue: sample_queue.as_raw()
            ]
        };

        let observer = observe_runtime_error(&session, Arc::downgrade(&shared));
        let mut pending = Some(LiveCamera {
            session: SendObjc(session),
            output: SendObjc(output),
            _delegate: SendObjc(delegate),
            observer,
            _sample_queue: sample_queue,
            session_queue: Arc::clone(&session_queue),
            start_attempted: false,
        });
        {
            let mut phase = lock(&shared.phase);
            if shared.capture_state.is_stopped() || !matches!(*phase, StreamPhase::Starting(None)) {
                *phase = StreamPhase::Stopped;
            } else {
                *phase = StreamPhase::Starting(pending.take());
            }
        }
        if let Some(live) = pending {
            teardown_live(live);
        } else {
            dispatch_start(&session_queue, Arc::clone(&shared));
        }
        Ok(AppleSession { shared })
    })
}
