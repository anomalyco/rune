//! macOS `SCStream` live capture session and `SCStreamOutput` / `SCStreamDelegate` bridge
//! pushing zero-copy `CVPixelBuffer` frames into [`NativeSurface`](crate::NativeSurface).

#![allow(unsafe_code)]

use super::imp::{
    content_array, error_description, fetch_shareable_content, find_display, find_window,
    instances_respond_to, load_sck, lookup_sck_symbol, make_display_filter,
    make_display_filter_excluding_app, make_stream_config, make_window_filter, permission,
    read_window, responds_to_obj, sck_class,
};
use super::{
    ParsedSourceId, classify_sck_error_code, is_complete_frame_status, parse_source_id,
    scaled_capture_size, should_exclude_window,
};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use crate::native_surface::macos::PixelBuffer;
use crate::screen::{
    ActiveBackend, CaptureState, MediaPermission, ScreenCaptureConfig, ScreenCaptureError,
    ScreenTarget,
};
use rune_objc::core_media::CMSampleBuffer;
use rune_objc::foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Id, Imp, NSInteger, RcBlock, Retained, Sel, autoreleasepool, class,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, register_once, sel,
};
use std::ffi::{CStr, c_char, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const IVAR_NAME: &CStr = c"_rune_ivars";
const SC_STREAM_OUTPUT_TYPE_SCREEN: NSInteger = 0;

static STREAM_OUTPUT_CLS: OnceLock<&'static Class> = OnceLock::new();

#[link(name = "System", kind = "dylib")]
// SAFETY: `dispatch_queue_create` and `dispatch_release` are standard libdispatch functions.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

fn frame_info_status_key() -> Option<NSString> {
    static KEY_PTR: OnceLock<usize> = OnceLock::new();
    let raw = *KEY_PTR.get_or_init(|| {
        let sym = lookup_sck_symbol(c"SCStreamFrameInfoStatus");
        if sym.is_null() {
            return 0;
        }
        // SAFETY: `SCStreamFrameInfoStatus` is an immutable `NSString * const` global exported
        // by `ScreenCaptureKit.framework`.
        let ns_ptr = unsafe { *sym.cast::<*const AnyObject>() };
        ns_ptr as usize
    });
    if raw == 0 {
        return None;
    }
    // SAFETY: `raw` is the immutable process-lifetime `SCStreamFrameInfoStatus` `NSString *`.
    unsafe { NSString::retain_ptr(raw as *const AnyObject) }
}

fn sample_status_is_complete(sample: &CMSampleBuffer) -> bool {
    let Some(status_key) = frame_info_status_key() else {
        return true;
    };
    let Some(arr) = sample.sample_attachments_array(false) else {
        return true;
    };
    // SAFETY: `CFArray` is toll-free bridged to `NSArray`.
    let ns_arr = unsafe { &*arr.as_type_ref().cast::<NSArray>() };
    let Some(first) = ns_arr.object_at_index(0) else {
        return true;
    };
    let Some(dict_cls) = lookup_class(c"NSDictionary") else {
        return true;
    };
    // SAFETY: `first` is a live array element and `dict_cls` is `NSDictionary`.
    let is_dict: BOOL = unsafe { msg_send![&*first, isKindOfClass: dict_cls] };
    if !from_objc_bool(is_dict) {
        return true;
    }
    // SAFETY: Verified `first` is an `NSDictionary`.
    let dict = unsafe { first.cast::<NSDictionary>() };
    let Some(val) = dict.object_for_str_key(&status_key) else {
        return true;
    };
    let Some(num_cls) = lookup_class(c"NSNumber") else {
        return true;
    };
    // SAFETY: `val` is a live dictionary entry and `num_cls` is `NSNumber`.
    let is_num: BOOL = unsafe { msg_send![&*val, isKindOfClass: num_cls] };
    if !from_objc_bool(is_num) {
        return true;
    }
    // SAFETY: Verified `val` is an `NSNumber`.
    let num = unsafe { val.cast::<NSNumber>() };
    is_complete_frame_status(num.integer_value())
}

fn find_application_by_pid(content: &AnyObject, pid: u32) -> Option<Retained<AnyObject>> {
    let target_pid = i32::try_from(pid).ok()?;
    let apps = content_array(content, sel!(applications))?;
    for idx in 0..apps.count() {
        let Some(app) = apps.object_at_index(idx) else {
            continue;
        };
        if !responds_to_obj(app.as_ptr(), sel!(processID)) {
            continue;
        }
        // SAFETY: Verified `app` is a live `SCRunningApplication` responding to `processID`.
        let app_pid: i32 = unsafe { msg_send![app.as_ptr(), processID] };
        if app_pid == target_pid {
            return Some(app);
        }
    }
    None
}

fn collect_excluded_windows(
    content: &AnyObject,
    current_pid: u32,
    exclude_self: bool,
    excluded_ids: &[u32],
) -> (Vec<Retained<AnyObject>>, bool) {
    if !exclude_self && excluded_ids.is_empty() {
        return (Vec::new(), false);
    }
    let Some(windows) = content_array(content, sel!(windows)) else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut has_foreign = false;
    for idx in 0..windows.count() {
        let Some(win_obj) = windows.object_at_index(idx) else {
            continue;
        };
        let win = read_window(win_obj);
        if should_exclude_window(
            win.window_id,
            win.owner_pid,
            current_pid,
            exclude_self,
            excluded_ids,
        ) {
            if win.owner_pid <= 0 || win.owner_pid as u32 != current_pid {
                has_foreign = true;
            }
            out.push(win.obj);
        }
    }
    (out, has_foreign)
}

fn filter_point_pixel_scale(filter: &Retained<AnyObject>) -> f32 {
    if responds_to_obj(filter.as_ptr(), sel!(pointPixelScale)) {
        // SAFETY: Verified `filter` responds to `pointPixelScale` (macOS 14+, returns `f32`).
        unsafe { msg_send![filter.as_ptr(), pointPixelScale] }
    } else {
        1.0
    }
}

struct SerialQueue(NonNull<c_void>);

// SAFETY: libdispatch queues are thread-safe to transfer and release from any thread.
unsafe impl Send for SerialQueue {}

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

// SAFETY: `SCStream` and `RuneScreenStreamOutput` (whose ivar stores only `Arc`-backed atomic
// and mutex state) are safe to retain, stop, and release across threads.
unsafe impl Send for SendObjc {}

struct OutputIvars {
    surface: NativeSurface,
    capture_state: Arc<CaptureState>,
    stream_ended: Arc<AtomicBool>,
    frame_seq: AtomicU64,
}

// SAFETY: Registered as `-[RuneScreenStreamOutput dealloc]` (`v@:`); invoked once by the
// Objective-C runtime with a live, uniquely owned `this` pointer during deallocation.
unsafe extern "C-unwind" fn stream_output_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a `RuneScreenStreamOutput` being deallocated; `_rune_ivars` holds
    // null or a uniquely owned `Box<OutputIvars>` stored by `new_stream_output`.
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
/// `this` must be a live `RuneScreenStreamOutput` instance that outlives the returned reference.
unsafe fn load_output_ivars<'a>(this: *mut AnyObject) -> Option<&'a OutputIvars> {
    if this.is_null() {
        return None;
    }
    // SAFETY: `_rune_ivars` is registered on `RuneScreenStreamOutput` as `*mut c_void`.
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

// SAFETY: Registered as `SCStreamOutput`'s `stream:didOutputSampleBuffer:ofType:` (`v@:@@q`);
// ScreenCaptureKit supplies a live `this` and a null or live `sample` pointer for this call.
unsafe extern "C-unwind" fn stream_did_output_sample_buffer(
    this: *mut AnyObject,
    _cmd: Sel,
    _stream: *mut AnyObject,
    sample: *mut CMSampleBuffer,
    output_type: NSInteger,
) {
    if output_type != SC_STREAM_OUTPUT_TYPE_SCREEN || sample.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneScreenStreamOutput` for the duration of the callback.
        let Some(ivars) = (unsafe { load_output_ivars(this) }) else {
            return;
        };
        if ivars.capture_state.is_stopped() {
            return;
        }
        // SAFETY: `sample` is a non-null live `CMSampleBuffer` during the delegate callback.
        let sample_ref = unsafe { &*sample };
        if !sample_ref.is_valid()
            || !sample_ref.data_is_ready()
            || !sample_status_is_complete(sample_ref)
        {
            return;
        }
        let Some(cv) = sample_ref.pixel_buffer() else {
            return;
        };
        let Ok(pb) = PixelBuffer::new(cv) else {
            return;
        };
        let seq = ivars.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
        ivars.surface.push(pb, seq).ok();
    }))
    .ok();
}

// SAFETY: Registered as `SCStreamDelegate`'s `stream:didStopWithError:` (`v@:@@`);
// ScreenCaptureKit supplies a live `this` and a null or live `error` pointer for this call.
unsafe extern "C-unwind" fn stream_did_stop_with_error(
    this: *mut AnyObject,
    _cmd: Sel,
    _stream: *mut AnyObject,
    error: *mut NSError,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneScreenStreamOutput` for the duration of the callback.
        let Some(ivars) = (unsafe { load_output_ivars(this) }) else {
            return;
        };
        ivars.stream_ended.store(true, Ordering::Release);
        // SAFETY: `error` is null or a live `NSError *` for the duration of this callback.
        if let Some(err_ref) = unsafe { error.as_ref() } {
            let msg = error_description(err_ref, "screen capture stopped");
            ivars
                .capture_state
                .fail(classify_sck_error_code(err_ref.code(), msg));
        } else {
            ivars.capture_state.mark_stopped();
        }
    }))
    .ok();
}

fn stream_output_class() -> &'static Class {
    register_once(
        &STREAM_OUTPUT_CLS,
        class!(NSObject),
        c"RuneScreenStreamOutput",
        |builder| {
            // SAFETY: `*mut c_void` matches Objective-C type encoding `^v`.
            let added_ivar = unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") };
            assert!(
                added_ivar,
                "failed to add _rune_ivars to RuneScreenStreamOutput"
            );

            // SAFETY: `stream_output_dealloc` matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    stream_output_dealloc,
                )
            };
            // SAFETY: `v@:` matches `-[NSObject dealloc]`.
            assert!(unsafe { builder.add_method(sel!(dealloc), dealloc_imp, c"v@:") });

            // SAFETY: `stream_did_output_sample_buffer` matches `SCStreamOutput`.
            let output_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut CMSampleBuffer,
                        NSInteger,
                    ),
                    Imp,
                >(stream_did_output_sample_buffer)
            };
            // SAFETY: `v@:@@q` matches `void (id, SEL, id, CMSampleBufferRef, NSInteger)` on 64-bit macOS.
            assert!(unsafe {
                builder.add_method(
                    sel!(stream:didOutputSampleBuffer:ofType:),
                    output_imp,
                    c"v@:@@q",
                )
            });

            // SAFETY: `stream_did_stop_with_error` matches `SCStreamDelegate`.
            let stop_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSError),
                    Imp,
                >(stream_did_stop_with_error)
            };
            // SAFETY: `v@:@@` matches `void (id, SEL, id, NSError *)`.
            assert!(unsafe {
                builder.add_method(sel!(stream:didStopWithError:), stop_imp, c"v@:@@")
            });

            for proto_name in [c"SCStreamOutput", c"SCStreamDelegate"] {
                // SAFETY: `proto_name` is a static NUL-terminated protocol name.
                let proto = unsafe { objc_getProtocol(proto_name.as_ptr()) };
                if !proto.is_null() {
                    // SAFETY: `proto` is a live process-global protocol descriptor.
                    builder.add_protocol(unsafe { &*proto });
                }
            }
        },
    )
}

fn new_stream_output(ivars: OutputIvars) -> Option<Retained<AnyObject>> {
    let cls = stream_output_class();
    // SAFETY: `cls` is a registered `NSObject` subclass supporting `+alloc`/`-init`.
    let raw: Id = unsafe {
        let alloc: Id = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per `alloc`/`init`, or null.
    let obj = unsafe { Retained::from_retained(raw) }?;
    let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
    // SAFETY: `_rune_ivars` is registered on `obj`'s class and no other thread holds `obj`.
    unsafe {
        let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), IVAR_NAME)
            .expect("RuneScreenStreamOutput missing _rune_ivars");
        slot.write(boxed);
    }
    Some(obj)
}

struct LiveStream {
    stream: SendObjc,
    delegate: SendObjc,
    queue: SerialQueue,
}

enum StreamPhase {
    Starting(Option<LiveStream>),
    Running(LiveStream),
    Stopping(Option<LiveStream>),
    Stopped,
}

struct MacStreamShared {
    phase: Mutex<StreamPhase>,
    capture_state: Arc<CaptureState>,
    stream_ended: Arc<AtomicBool>,
}

fn fail_capture(shared: &Arc<MacStreamShared>, err: ScreenCaptureError) {
    shared.stream_ended.store(true, Ordering::Release);
    let prev = mem::replace(&mut *lock(&shared.phase), StreamPhase::Stopped);
    if !matches!(prev, StreamPhase::Stopping(_) | StreamPhase::Stopped)
        && !shared.capture_state.is_stopped()
    {
        shared.capture_state.fail(err);
    }
    drop(prev);
}

fn stop_sc_stream(live: LiveStream) {
    let stream = live.stream.clone();
    if !responds_to_obj(stream.0.as_ptr(), sel!(stopCaptureWithCompletionHandler:)) {
        return;
    }
    let keep = Mutex::new(Some(live));
    let block = RcBlock::new(move |_error: *mut NSError| {
        let taken = lock(&keep).take();
        drop(taken);
    });
    // SAFETY: `stream` responds to `stopCaptureWithCompletionHandler:`; `block` keeps
    // `stream`, `delegate`, and `queue` alive until ScreenCaptureKit finishes stopping.
    let (): () =
        unsafe { msg_send![stream.0.as_ptr(), stopCaptureWithCompletionHandler: block.as_ptr()] };
}

fn finish_start_capture(shared: &Arc<MacStreamShared>, err: Option<ScreenCaptureError>) {
    let (report_err, to_stop, to_drop) = {
        let mut phase = lock(&shared.phase);
        match (err, mem::replace(&mut *phase, StreamPhase::Stopped)) {
            (Some(err), StreamPhase::Starting(live)) => (Some(err), None, live),
            (Some(err), StreamPhase::Running(live)) => (Some(err), None, Some(live)),
            (Some(_), StreamPhase::Stopping(live)) => (None, None, live),
            (Some(_), StreamPhase::Stopped) => (None, None, None),
            (None, StreamPhase::Starting(Some(live))) => {
                if shared.stream_ended.load(Ordering::Acquire) {
                    (None, None, Some(live))
                } else {
                    *phase = StreamPhase::Running(live);
                    (None, None, None)
                }
            }
            (None, StreamPhase::Stopping(live)) => (None, live, None),
            (None, StreamPhase::Running(live)) => {
                *phase = StreamPhase::Running(live);
                (None, None, None)
            }
            (None, StreamPhase::Starting(None) | StreamPhase::Stopped) => (None, None, None),
        }
    };
    if let Some(err) = report_err {
        shared.stream_ended.store(true, Ordering::Release);
        if !shared.capture_state.is_stopped() {
            shared.capture_state.fail(err);
        }
    }
    drop(to_drop);
    if let Some(live) = to_stop
        && !shared.stream_ended.swap(true, Ordering::AcqRel)
    {
        stop_sc_stream(live);
    }
}

pub(in crate::screen) struct AppleSession {
    shared: Arc<MacStreamShared>,
}

impl Drop for AppleSession {
    fn drop(&mut self) {
        self.shared.capture_state.mark_stopped();
        let to_stop = {
            let mut phase = lock(&self.shared.phase);
            match mem::replace(&mut *phase, StreamPhase::Stopped) {
                StreamPhase::Starting(live) | StreamPhase::Stopping(live) => {
                    *phase = StreamPhase::Stopping(live);
                    None
                }
                StreamPhase::Running(live) => Some(live),
                StreamPhase::Stopped => None,
            }
        };
        if let Some(live) = to_stop
            && !self.shared.stream_ended.swap(true, Ordering::AcqRel)
        {
            stop_sc_stream(live);
        }
    }
}

fn resolve_filter(
    content: &AnyObject,
    parsed: ParsedSourceId,
    source_id: &str,
    config: &ScreenCaptureConfig,
    current_pid: u32,
) -> Result<(Retained<AnyObject>, f64, f64), ScreenCaptureError> {
    match parsed {
        ParsedSourceId::Display(did) => {
            let (display, w, h) = find_display(content, did).ok_or_else(|| {
                ScreenCaptureError::SourceNotFound(format!(
                    "screen source '{source_id}' was not found"
                ))
            })?;
            // Use application-level exclusion when `exclude_self` is set and no foreign-process
            // windows are listed, so windows opened later by this process stay excluded.
            // `initWithDisplay:excludingApplications:exceptingWindows:` has no `excludingWindows:`
            // parameter, so fall back to `excludingWindows:` for foreign windows or if unavailable.
            let mut excluded = None;
            let app_filter = if config.exclude_self {
                let has_foreign = if config.exclude_window_numbers.is_empty() {
                    false
                } else {
                    let (wins, foreign) = collect_excluded_windows(
                        content,
                        current_pid,
                        true,
                        &config.exclude_window_numbers,
                    );
                    excluded = Some(wins);
                    foreign
                };
                if has_foreign {
                    None
                } else {
                    find_application_by_pid(content, current_pid)
                        .and_then(|app| make_display_filter_excluding_app(&display, &app))
                }
            } else {
                None
            };
            let filter = match app_filter {
                Some(filter) => filter,
                None => {
                    let wins = excluded.unwrap_or_else(|| {
                        collect_excluded_windows(
                            content,
                            current_pid,
                            config.exclude_self,
                            &config.exclude_window_numbers,
                        )
                        .0
                    });
                    make_display_filter(&display, &wins).ok_or_else(|| {
                        ScreenCaptureError::Backend("failed to create SCContentFilter".into())
                    })?
                }
            };
            Ok((filter, w, h))
        }
        ParsedSourceId::Window(wid) => {
            let (window, w, h) = find_window(content, wid).ok_or_else(|| {
                ScreenCaptureError::SourceNotFound(format!(
                    "screen source '{source_id}' was not found"
                ))
            })?;
            let filter = make_window_filter(&window).ok_or_else(|| {
                ScreenCaptureError::Backend("failed to create SCContentFilter".into())
            })?;
            Ok((filter, w, h))
        }
    }
}

pub(in crate::screen) fn start(
    target: &ScreenTarget,
    config: &ScreenCaptureConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, ScreenCaptureError> {
    let source_id = match target {
        ScreenTarget::Source(id) => id.clone(),
        ScreenTarget::SystemPicker => {
            return Err(ScreenCaptureError::Unsupported(
                "macOS screen capture requires ScreenTarget::Source from ScreenSource::list".into(),
            ));
        }
    };
    let Some(parsed) = parse_source_id(&source_id) else {
        return Err(ScreenCaptureError::SourceNotFound(format!(
            "screen source '{source_id}' was not found"
        )));
    };
    if !load_sck() {
        return Err(ScreenCaptureError::Unsupported(
            "ScreenCaptureKit requires macOS 12.3 or later".into(),
        ));
    }
    if permission() != MediaPermission::Granted {
        return Err(ScreenCaptureError::PermissionDenied(
            "screen recording permission is not granted".into(),
        ));
    }

    let shared = Arc::new(MacStreamShared {
        phase: Mutex::new(StreamPhase::Starting(None)),
        capture_state: state,
        stream_ended: Arc::new(AtomicBool::new(false)),
    });
    let shared_cb = Arc::clone(&shared);
    let surface = surface.clone();
    let config = config.clone();
    let current_pid = std::process::id();

    fetch_shareable_content(true, false, move |content, error| {
        {
            let mut phase = lock(&shared_cb.phase);
            if shared_cb.capture_state.is_stopped()
                || !matches!(*phase, StreamPhase::Starting(None))
            {
                if matches!(*phase, StreamPhase::Stopping(None)) {
                    *phase = StreamPhase::Stopped;
                }
                return;
            }
        }
        if let Some(err_ref) = error {
            let msg = error_description(err_ref, "failed to query shareable screen content");
            fail_capture(&shared_cb, classify_sck_error_code(err_ref.code(), msg));
            return;
        }
        let Some(content) = content else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Backend("ScreenCaptureKit returned no content".into()),
            );
            return;
        };
        let (filter, base_w, base_h) =
            match resolve_filter(content, parsed, &source_id, &config, current_pid) {
                Ok(found) => found,
                Err(err) => {
                    fail_capture(&shared_cb, err);
                    return;
                }
            };

        let scale = filter_point_pixel_scale(&filter);
        let [out_w, out_h] = scaled_capture_size(base_w, base_h, scale);
        let Some(cfg) = make_stream_config(out_w, out_h, Some(config.fps), config.show_cursor)
        else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Backend("failed to create SCStreamConfiguration".into()),
            );
            return;
        };
        let Some(stream_cls) = sck_class(c"SCStream") else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Unsupported("SCStream class is unavailable".into()),
            );
            return;
        };
        if !instances_respond_to(stream_cls, sel!(initWithFilter:configuration:delegate:)) {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Unsupported("SCStream initializer is unavailable".into()),
            );
            return;
        }
        let Some(delegate) = new_stream_output(OutputIvars {
            surface,
            capture_state: Arc::clone(&shared_cb.capture_state),
            stream_ended: Arc::clone(&shared_cb.stream_ended),
            frame_seq: AtomicU64::new(0),
        }) else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Backend("failed to allocate SCStream delegate".into()),
            );
            return;
        };
        let Some(queue) = SerialQueue::new(c"dev.rune.screen-capture") else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Backend("failed to create screen capture queue".into()),
            );
            return;
        };
        // SAFETY: Verified `SCStream` instances respond to `initWithFilter:configuration:delegate:`;
        // all three arguments are live Objective-C objects.
        let stream_raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![stream_cls, alloc];
            msg_send![
                alloc,
                initWithFilter: filter.as_ptr(),
                configuration: cfg.as_ptr(),
                delegate: delegate.as_ptr()
            ]
        };
        // SAFETY: `stream_raw` is `+1` retained per `init`, or null.
        let Some(stream) = (unsafe { Retained::from_retained(stream_raw) }) else {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Backend("failed to initialize SCStream".into()),
            );
            return;
        };
        if !responds_to_obj(
            stream.as_ptr(),
            sel!(addStreamOutput:type:sampleHandlerQueue:error:),
        ) || !responds_to_obj(stream.as_ptr(), sel!(startCaptureWithCompletionHandler:))
        {
            fail_capture(
                &shared_cb,
                ScreenCaptureError::Unsupported(
                    "SCStream capture selectors are unavailable".into(),
                ),
            );
            return;
        }
        let mut out_err: *mut NSError = ptr::null_mut();
        // SAFETY: Verified `stream` responds to `addStreamOutput:type:sampleHandlerQueue:error:`;
        // `delegate` and `queue` are live, and `out_err` is a valid out-pointer.
        let added: BOOL = unsafe {
            msg_send![
                stream.as_ptr(),
                addStreamOutput: delegate.as_ptr(),
                type: SC_STREAM_OUTPUT_TYPE_SCREEN,
                sampleHandlerQueue: queue.as_raw(),
                error: &raw mut out_err
            ]
        };
        if !from_objc_bool(added) {
            // SAFETY: When `addStreamOutput:...` fails, `out_err` is null or a live `NSError *`.
            let msg = unsafe { out_err.as_ref() }.map_or_else(
                || "failed to add screen stream output".to_owned(),
                |e| error_description(e, "failed to add screen stream output"),
            );
            fail_capture(&shared_cb, ScreenCaptureError::Backend(msg));
            return;
        }

        let stream_for_start = stream.clone();
        let mut live = Some(LiveStream {
            stream: SendObjc(stream),
            delegate: SendObjc(delegate),
            queue,
        });
        let start_now = {
            let mut phase = lock(&shared_cb.phase);
            if shared_cb.capture_state.is_stopped()
                || !matches!(*phase, StreamPhase::Starting(None))
            {
                *phase = StreamPhase::Stopped;
                false
            } else {
                *phase = StreamPhase::Starting(live.take());
                true
            }
        };
        drop(live);
        if !start_now {
            return;
        }

        let shared_start = Arc::clone(&shared_cb);
        let start_block = RcBlock::new(move |error: *mut NSError| {
            autoreleasepool(|| {
                // SAFETY: `error` is null or a live `NSError *` during the completion handler.
                let err = unsafe { error.as_ref() }.map(|err_ref| {
                    let msg = error_description(err_ref, "failed to start screen capture");
                    classify_sck_error_code(err_ref.code(), msg)
                });
                finish_start_capture(&shared_start, err);
            });
        });
        // SAFETY: Verified `stream_for_start` responds to `startCaptureWithCompletionHandler:`;
        // `start_block` is copied by ScreenCaptureKit.
        let (): () = unsafe {
            msg_send![
                stream_for_start.as_ptr(),
                startCaptureWithCompletionHandler: start_block.as_ptr()
            ]
        };
    });

    Ok(ActiveBackend::Apple(AppleSession { shared }))
}
