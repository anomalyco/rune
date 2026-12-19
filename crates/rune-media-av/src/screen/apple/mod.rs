//! macOS screen-capture permission, source enumeration, lazy thumbnails, and zero-copy
//! `ScreenCaptureKit` streaming into [`NativeSurface`](crate::NativeSurface).
//!
//! Uses only public Apple APIs:
//! - `CGPreflightScreenCaptureAccess` and `CGRequestScreenCaptureAccess` from `CoreGraphics`
//!   (resolved via `dlsym`). Unlike `NSCameraUsageDescription`, macOS does not abort the process
//!   when `NSScreenCaptureUsageDescription` is absent from `Info.plist`.
//! - `ScreenCaptureKit.framework` (macOS 12.3+) loaded lazily at runtime via
//!   `dlopen(..., RTLD_LAZY | RTLD_LOCAL)` with every optional selector checked via
//!   `respondsToSelector:` / `instancesRespondToSelector:`, so macOS < 12.3 and iOS never
//!   hard-link `ScreenCaptureKit`.

use super::{MediaPermission, ScreenCaptureError};

#[cfg(all(target_os = "macos", feature = "macos-media"))]
mod stream;

/// Maximum dimension accepted by `NativeSurface` for zero-copy pixel buffers and thumbnails.
pub(in crate::screen) const MAX_CAPTURE_DIM: u32 = 16_384;

/// Parsed macOS screen-source identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::screen) enum ParsedSourceId {
    Display(u32),
    Window(u32),
}

/// Formats a `CGDirectDisplayID` into its stable [`ScreenSourceInfo::id`](super::ScreenSourceInfo::id).
pub(in crate::screen) fn format_display_id(display_id: u32) -> String {
    format!("display:{display_id}")
}

/// Formats a `CGWindowID` into its stable [`ScreenSourceInfo::id`](super::ScreenSourceInfo::id).
pub(in crate::screen) fn format_window_id(window_id: u32) -> String {
    format!("window:{window_id}")
}

/// Parses a `"display:<u32>"` or `"window:<u32>"` identifier.
pub(in crate::screen) fn parse_source_id(raw: &str) -> Option<ParsedSourceId> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("display:") {
        rest.parse::<u32>().ok().map(ParsedSourceId::Display)
    } else if let Some(rest) = trimmed.strip_prefix("window:") {
        rest.parse::<u32>().ok().map(ParsedSourceId::Window)
    } else {
        None
    }
}

/// Formats a human-readable 1-based display label.
pub(in crate::screen) fn format_display_title(one_based_index: usize, is_main: bool) -> String {
    if is_main {
        format!("Display {one_based_index} (Main)")
    } else {
        format!("Display {one_based_index}")
    }
}

/// Maps `CGPreflightScreenCaptureAccess()`'s boolean result plus whether an earlier
/// `CGRequestScreenCaptureAccess()` returned `false` during this session.
pub(in crate::screen) const fn map_preflight_permission(
    granted: bool,
    denied_in_session: bool,
) -> MediaPermission {
    if granted {
        MediaPermission::Granted
    } else if denied_in_session {
        MediaPermission::Denied
    } else {
        MediaPermission::Undetermined
    }
}

/// Returns `true` if a window should be excluded based on `exclude_self` or explicit window IDs.
pub(in crate::screen) fn should_exclude_window(
    window_id: u32,
    owner_pid: i32,
    current_pid: u32,
    exclude_self: bool,
    excluded_ids: &[u32],
) -> bool {
    if exclude_self && owner_pid > 0 && owner_pid as u32 == current_pid {
        return true;
    }
    excluded_ids.contains(&window_id)
}

/// Returns `true` if a window has positive geometry and a non-blank title or owning app name.
pub(in crate::screen) fn should_keep_window(
    width_pts: f64,
    height_pts: f64,
    title: &str,
    app_name: &str,
) -> bool {
    width_pts.is_finite()
        && height_pts.is_finite()
        && width_pts >= 1.0
        && height_pts >= 1.0
        && (!title.trim().is_empty() || !app_name.trim().is_empty())
}

/// Converts a source size in points plus `SCContentFilter.pointPixelScale` into clamped pixel
/// dimensions within `1..=16384`.
pub(in crate::screen) fn scaled_capture_size(
    width_pts: f64,
    height_pts: f64,
    scale: f32,
) -> [u32; 2] {
    let factor = if scale.is_finite() && scale > 0.0 {
        f64::from(scale)
    } else {
        1.0
    };
    let to_px = |pts: f64| -> u32 {
        if !pts.is_finite() || pts <= 0.0 {
            1
        } else {
            (pts * factor)
                .round()
                .clamp(1.0, f64::from(MAX_CAPTURE_DIM)) as u32
        }
    };
    [to_px(width_pts), to_px(height_pts)]
}

/// Maps public `SCStreamError` codes to [`ScreenCaptureError`].
pub(in crate::screen) fn classify_sck_error_code(
    code: isize,
    message: String,
) -> ScreenCaptureError {
    match code {
        // `SCStreamErrorUserDeclined` (-3801) and `SCStreamErrorMissingEntitlements` (-3803).
        -3801 | -3803 => ScreenCaptureError::PermissionDenied(message),
        // `SCStreamErrorUserStopped` (-3817).
        -3817 => ScreenCaptureError::Cancelled(message),
        _ => ScreenCaptureError::Backend(message),
    }
}

/// Returns `true` when `SCStreamFrameInfoStatus` is `SCStreamFrameStatusComplete` (`0`).
pub(in crate::screen) const fn is_complete_frame_status(status: isize) -> bool {
    status == 0
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[allow(unsafe_code)]
pub(super) mod imp {
    use super::{
        MAX_CAPTURE_DIM, ParsedSourceId, format_display_id, format_display_title, format_window_id,
        map_preflight_permission, parse_source_id, scaled_capture_size, should_exclude_window,
        should_keep_window,
    };
    use crate::lock::lock;
    use crate::screen::{
        ListCallback, MediaPermission, PermissionCallback, ScreenListOptions, ScreenPickerKind,
        ScreenSourceInfo, ScreenSourceKind, ThumbnailCallback, fit_thumbnail_size,
        normalize_sources,
    };
    use rune_image::Pixels;
    use rune_objc::cf::CfRef;
    use rune_objc::core_graphics::{
        CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGImageRef,
        CGMainDisplayID,
    };
    use rune_objc::core_media::CMTime;
    use rune_objc::core_video::kCVPixelFormatType_32BGRA;
    use rune_objc::foundation::{NSArray, NSError, NSString};
    use rune_objc::runtime::__send_msg;
    use rune_objc::{
        AnyObject, BOOL, CGPoint, CGRect, CGSize, Class, NSInteger, RcBlock, Retained, Sel,
        autoreleasepool, from_objc_bool, lookup_class, msg_send, objc_bool, sel,
    };
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::{mem, ptr};

    pub(in crate::screen) const IS_SUPPORTED: bool = true;
    pub(in crate::screen) const PICKER_KIND: ScreenPickerKind = ScreenPickerKind::InApp;

    const SCK_FRAMEWORK_PATH: &CStr =
        c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";
    const RTLD_LAZY: c_int = 0x1;
    const RTLD_LOCAL: c_int = 0x4;
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

    static DENIED_IN_SESSION: AtomicBool = AtomicBool::new(false);

    // SAFETY: `dlopen` and `dlsym` are standard Darwin `<dlfcn.h>` functions in `libSystem`.
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    pub(super) fn sck_handle() -> Option<*mut c_void> {
        static HANDLE: OnceLock<usize> = OnceLock::new();
        let raw = *HANDLE.get_or_init(|| {
            // SAFETY: `SCK_FRAMEWORK_PATH` is a static NUL-terminated path to Apple's public
            // `ScreenCaptureKit.framework` (macOS 12.3+). `RTLD_LAZY | RTLD_LOCAL` loads it
            // without polluting the global symbol namespace, and the handle stays open for the
            // process lifetime because Objective-C classes cannot be unloaded.
            let handle = unsafe { dlopen(SCK_FRAMEWORK_PATH.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
            handle as usize
        });
        (raw != 0).then_some(raw as *mut c_void)
    }

    pub(super) fn load_sck() -> bool {
        sck_handle().is_some() && lookup_class(c"SCShareableContent").is_some()
    }

    pub(super) fn sck_class(name: &CStr) -> Option<&'static Class> {
        if !load_sck() {
            return None;
        }
        lookup_class(name)
    }

    pub(super) fn lookup_sck_symbol(symbol: &CStr) -> *mut c_void {
        let Some(handle) = sck_handle() else {
            return ptr::null_mut();
        };
        // SAFETY: `handle` is a live `dlopen` handle for `ScreenCaptureKit.framework` and
        // `symbol` is a static NUL-terminated C string.
        unsafe { dlsym(handle, symbol.as_ptr()) }
    }

    fn lookup_cg_bool_fn(symbol: &CStr) -> Option<unsafe extern "C" fn() -> bool> {
        // SAFETY: `RTLD_DEFAULT` searches already-linked frameworks (including `CoreGraphics`)
        // and `symbol` is a static NUL-terminated C string.
        let ptr = unsafe { dlsym(RTLD_DEFAULT, symbol.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Callers pass only `CGPreflightScreenCaptureAccess` or
        // `CGRequestScreenCaptureAccess`, both `bool fn(void)` in `<CoreGraphics/CGWindow.h>`.
        Some(unsafe { mem::transmute::<*mut c_void, unsafe extern "C" fn() -> bool>(ptr) })
    }

    fn responds_to_cls(cls: &Class, selector: Sel) -> bool {
        // SAFETY: `cls` is a live Objective-C class; `+respondsToSelector:` is standard.
        let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
        from_objc_bool(ok)
    }

    pub(super) fn instances_respond_to(cls: &Class, selector: Sel) -> bool {
        // SAFETY: `cls` is a live Objective-C class; `+instancesRespondToSelector:` is standard.
        let ok: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: selector] };
        from_objc_bool(ok)
    }

    pub(super) fn responds_to_obj(obj: *mut AnyObject, selector: Sel) -> bool {
        if obj.is_null() {
            return false;
        }
        // SAFETY: Caller passes a valid non-null Objective-C instance pointer.
        let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: selector] };
        from_objc_bool(ok)
    }

    /// # Safety
    ///
    /// `ptr` must be null or a valid `NSString *` alive for this call.
    unsafe fn read_nullable_nsstring(ptr: *const AnyObject) -> String {
        if ptr.is_null() {
            String::new()
        } else {
            // SAFETY: Forwarded from caller.
            unsafe { NSString::read_ptr(ptr) }
        }
    }

    pub(super) fn error_description(error: &NSError, fallback: &str) -> String {
        let text = error.localized_description().to_string_utf8();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    pub(super) fn content_array(content: &AnyObject, selector: Sel) -> Option<Retained<NSArray>> {
        let ptr = ptr::from_ref(content).cast_mut();
        if !responds_to_obj(ptr, selector) {
            return None;
        }
        // SAFETY: Verified `content` responds to `selector`, returning a nullable `+0` `NSArray *`.
        let raw: *mut NSArray = unsafe { __send_msg(ptr, selector, ()) };
        // SAFETY: `raw` is null or a live `NSArray *` inside the active autorelease pool.
        unsafe { Retained::retain_raw(raw) }
    }

    pub(super) fn fetch_shareable_content(
        exclude_desktop: bool,
        on_screen_only: bool,
        callback: impl FnOnce(Option<&AnyObject>, Option<&NSError>) + Send + 'static,
    ) {
        let Some(cls) = sck_class(c"SCShareableContent") else {
            callback(None, None);
            return;
        };
        if !responds_to_cls(
            cls,
            sel!(getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:),
        ) {
            callback(None, None);
            return;
        }
        type ShareableCb = Box<dyn FnOnce(Option<&AnyObject>, Option<&NSError>) + Send>;
        let slot: Mutex<Option<ShareableCb>> = Mutex::new(Some(Box::new(callback)));
        let block = RcBlock::new(move |content: *mut AnyObject, error: *mut NSError| {
            if let Some(cb) = lock(&slot).take() {
                autoreleasepool(|| {
                    // SAFETY: ScreenCaptureKit passes null or live `SCShareableContent *` /
                    // `NSError *` pointers valid for the duration of the completion handler.
                    let content_ref = unsafe { content.as_ref() };
                    // SAFETY: Same lifetime guarantee for `error`.
                    let error_ref = unsafe { error.as_ref() };
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        cb(content_ref, error_ref);
                    }))
                    .ok();
                });
            }
        });
        // SAFETY: `cls` responds to `getShareableContentExcludingDesktopWindows:...`; `block`
        // captures only `'static` `Send + Sync` state and is copied by ScreenCaptureKit.
        let (): () = unsafe {
            msg_send![
                cls,
                getShareableContentExcludingDesktopWindows: objc_bool(exclude_desktop),
                onScreenWindowsOnly: objc_bool(on_screen_only),
                completionHandler: block.as_ptr()
            ]
        };
    }

    pub(super) struct RawWindow {
        pub(super) obj: Retained<AnyObject>,
        pub(super) window_id: u32,
        pub(super) owner_pid: i32,
        pub(super) title: String,
        pub(super) app_name: String,
        pub(super) width_pts: f64,
        pub(super) height_pts: f64,
    }

    pub(super) fn read_window(obj: Retained<AnyObject>) -> RawWindow {
        let ptr = obj.as_ptr();
        // SAFETY: `ptr` is a live `SCWindow` from `SCShareableContent.windows`.
        let window_id: u32 = unsafe { msg_send![ptr, windowID] };
        // SAFETY: `frame` returns `CGRect` (dispatched via `_stret` on x86_64 automatically).
        let frame: CGRect = unsafe { msg_send![ptr, frame] };
        // SAFETY: `title` returns a nullable `+0` `NSString *`.
        let title_ptr: *const AnyObject = unsafe { msg_send![ptr, title] };
        // SAFETY: `title_ptr` is null or a live `NSString *` within `autoreleasepool`.
        let title = unsafe { read_nullable_nsstring(title_ptr) };
        // SAFETY: `owningApplication` returns a nullable `+0` `SCRunningApplication *`.
        let app_ptr: *mut AnyObject = unsafe { msg_send![ptr, owningApplication] };
        let (owner_pid, app_name) = if app_ptr.is_null() {
            (0i32, String::new())
        } else {
            // SAFETY: `app_ptr` is a live `SCRunningApplication`.
            let pid: i32 = unsafe { msg_send![app_ptr, processID] };
            // SAFETY: `applicationName` returns a nullable `+0` `NSString *`.
            let name_ptr: *const AnyObject = unsafe { msg_send![app_ptr, applicationName] };
            // SAFETY: `name_ptr` is null or a live `NSString *` within `autoreleasepool`.
            let name = unsafe { read_nullable_nsstring(name_ptr) };
            (pid, name)
        };
        RawWindow {
            obj,
            window_id,
            owner_pid,
            title,
            app_name,
            width_pts: frame.size.width,
            height_pts: frame.size.height,
        }
    }

    pub(super) fn find_display(
        content: &AnyObject,
        target_id: u32,
    ) -> Option<(Retained<AnyObject>, f64, f64)> {
        let displays = content_array(content, sel!(displays))?;
        for idx in 0..displays.count() {
            let Some(disp) = displays.object_at_index(idx) else {
                continue;
            };
            // SAFETY: `disp` is a live `SCDisplay` from `SCShareableContent.displays`.
            let did: u32 = unsafe { msg_send![disp.as_ptr(), displayID] };
            if did == target_id {
                // SAFETY: `width` and `height` return `NSInteger` dimensions in points.
                let w: NSInteger = unsafe { msg_send![disp.as_ptr(), width] };
                // SAFETY: Same receiver and selector contract for `height`.
                let h: NSInteger = unsafe { msg_send![disp.as_ptr(), height] };
                return Some((disp, w.max(0) as f64, h.max(0) as f64));
            }
        }
        None
    }

    pub(super) fn find_window(
        content: &AnyObject,
        target_id: u32,
    ) -> Option<(Retained<AnyObject>, f64, f64)> {
        let windows = content_array(content, sel!(windows))?;
        for idx in 0..windows.count() {
            let Some(win_obj) = windows.object_at_index(idx) else {
                continue;
            };
            let win = read_window(win_obj);
            if win.window_id == target_id {
                return Some((win.obj, win.width_pts, win.height_pts));
            }
        }
        None
    }

    pub(super) fn make_display_filter(
        display: &Retained<AnyObject>,
        excluded: &[Retained<AnyObject>],
    ) -> Option<Retained<AnyObject>> {
        let cls = sck_class(c"SCContentFilter")?;
        if !instances_respond_to(cls, sel!(initWithDisplay:excludingWindows:)) {
            return None;
        }
        let ptrs: Vec<*const AnyObject> =
            excluded.iter().map(|w| w.as_ptr().cast_const()).collect();
        // SAFETY: Every pointer in `ptrs` references a live retained `SCWindow` in `excluded`.
        let arr = unsafe { NSArray::from_ptrs(&ptrs) };
        // SAFETY: `cls` instances respond to `initWithDisplay:excludingWindows:`; `display` is a
        // live `SCDisplay` and `arr` is a live `NSArray<SCWindow *>`.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithDisplay: display.as_ptr(), excludingWindows: arr.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family, or null.
        unsafe { Retained::from_retained(raw) }
    }

    pub(super) fn make_display_filter_excluding_app(
        display: &Retained<AnyObject>,
        app: &Retained<AnyObject>,
    ) -> Option<Retained<AnyObject>> {
        let cls = sck_class(c"SCContentFilter")?;
        if !instances_respond_to(
            cls,
            sel!(initWithDisplay:excludingApplications:exceptingWindows:),
        ) {
            return None;
        }
        let app_ptrs = [app.as_ptr().cast_const()];
        // SAFETY: `app_ptrs` holds one live retained `SCRunningApplication` pointer.
        let apps = unsafe { NSArray::from_ptrs(&app_ptrs) };
        // SAFETY: An empty slice produces a valid empty `NSArray<SCWindow *>`.
        let empty = unsafe { NSArray::from_ptrs(&[]) };
        // SAFETY: `cls` instances respond to
        // `initWithDisplay:excludingApplications:exceptingWindows:`; `display`, `apps`, and
        // `empty` are live Objective-C objects.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithDisplay: display.as_ptr(),
                excludingApplications: apps.as_ptr(),
                exceptingWindows: empty.as_ptr()
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family, or null.
        unsafe { Retained::from_retained(raw) }
    }

    pub(super) fn make_window_filter(window: &Retained<AnyObject>) -> Option<Retained<AnyObject>> {
        let cls = sck_class(c"SCContentFilter")?;
        if !instances_respond_to(cls, sel!(initWithDesktopIndependentWindow:)) {
            return None;
        }
        // SAFETY: `cls` instances respond to `initWithDesktopIndependentWindow:` and `window` is a
        // live `SCWindow`.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithDesktopIndependentWindow: window.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family, or null.
        unsafe { Retained::from_retained(raw) }
    }

    pub(super) fn make_stream_config(
        width: u32,
        height: u32,
        fps: Option<u32>,
        show_cursor: bool,
    ) -> Option<Retained<AnyObject>> {
        let cls = sck_class(c"SCStreamConfiguration")?;
        // SAFETY: `SCStreamConfiguration` supports `+alloc`/`-init` on macOS 12.3+.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family, or null.
        let cfg = unsafe { Retained::from_retained(raw) }?;
        // SAFETY: `cfg` is a live `SCStreamConfiguration`; setter types match `<ScreenCaptureKit/SCStream.h>`.
        unsafe {
            let (): () = msg_send![cfg.as_ptr(), setWidth: width as usize];
            let (): () = msg_send![cfg.as_ptr(), setHeight: height as usize];
            let (): () = msg_send![cfg.as_ptr(), setPixelFormat: kCVPixelFormatType_32BGRA];
            let (): () = msg_send![cfg.as_ptr(), setShowsCursor: objc_bool(show_cursor)];
            if let Some(fps) = fps {
                let interval = CMTime::make(1, fps as i32);
                let (): () = msg_send![cfg.as_ptr(), setMinimumFrameInterval: interval];
                let (): () = msg_send![cfg.as_ptr(), setQueueDepth: 3isize];
            }
        }
        Some(cfg)
    }

    fn cgimage_to_pixels(image: &CGImage) -> Option<Pixels> {
        let (w, h) = (image.width(), image.height());
        if w == 0 || h == 0 || w > MAX_CAPTURE_DIM as usize || h > MAX_CAPTURE_DIM as usize {
            return None;
        }
        let row_bytes = w.checked_mul(4)?;
        let len = row_bytes.checked_mul(h)?;
        let mut bytes = vec![0u8; len];
        let space = CGColorSpace::srgb()?;
        let info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
        // SAFETY: `bytes` holds `row_bytes * h` bytes matching 8-bpc 32-bpp RGBA `info` and
        // outlives `context`, which is dropped before reading `bytes`.
        let context = unsafe {
            CGContext::new_bitmap(
                bytes.as_mut_ptr().cast(),
                w,
                h,
                8,
                row_bytes,
                Some(&space),
                info,
            )
        }?;
        context.draw_image(
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)),
            Some(image),
        );
        drop(context);
        for px in bytes.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some(Pixels::from_rgba(w as u32, h as u32, bytes))
    }

    fn invoke_thumb_once(slot: &Mutex<Option<ThumbnailCallback>>, value: Option<Pixels>) {
        if let Some(cb) = lock(slot).take() {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || cb(value))).ok();
        }
    }

    pub(in crate::screen) fn permission() -> MediaPermission {
        if !load_sck() {
            return MediaPermission::Restricted;
        }
        let Some(preflight) = lookup_cg_bool_fn(c"CGPreflightScreenCaptureAccess") else {
            return MediaPermission::Restricted;
        };
        // SAFETY: `CGPreflightScreenCaptureAccess` is a stateless public CoreGraphics query.
        let granted = unsafe { preflight() };
        if granted {
            DENIED_IN_SESSION.store(false, Ordering::Relaxed);
        }
        map_preflight_permission(granted, DENIED_IN_SESSION.load(Ordering::Relaxed))
    }

    pub(in crate::screen) fn request_permission(callback: PermissionCallback) {
        if !load_sck() {
            callback(MediaPermission::Restricted);
            return;
        }
        if permission() == MediaPermission::Granted {
            callback(MediaPermission::Granted);
            return;
        }
        let Some(request) = lookup_cg_bool_fn(c"CGRequestScreenCaptureAccess") else {
            callback(MediaPermission::Restricted);
            return;
        };
        // SAFETY: `CGRequestScreenCaptureAccess` is a public CoreGraphics function that never
        // terminates the process when `NSScreenCaptureUsageDescription` is absent.
        let granted = unsafe { request() };
        DENIED_IN_SESSION.store(!granted, Ordering::Relaxed);
        callback(if granted {
            MediaPermission::Granted
        } else {
            MediaPermission::Denied
        });
    }

    pub(in crate::screen) fn list(options: ScreenListOptions, callback: ListCallback) {
        let exclude_desktop = options.exclude_desktop_windows;
        let on_screen_only = options.on_screen_only;
        let current_pid = std::process::id();
        fetch_shareable_content(exclude_desktop, on_screen_only, move |content, _error| {
            let Some(content) = content else {
                callback(Vec::new());
                return;
            };
            let mut out = Vec::new();
            if options.include_displays
                && let Some(displays) = content_array(content, sel!(displays))
            {
                // SAFETY: `CGMainDisplayID` is a stateless CoreGraphics query.
                let main_id = unsafe { CGMainDisplayID() };
                for idx in 0..displays.count() {
                    let Some(disp) = displays.object_at_index(idx) else {
                        continue;
                    };
                    // SAFETY: `disp` is a live `SCDisplay`.
                    let did: u32 = unsafe { msg_send![disp.as_ptr(), displayID] };
                    // SAFETY: `width` returns `NSInteger`.
                    let w: NSInteger = unsafe { msg_send![disp.as_ptr(), width] };
                    // SAFETY: `height` returns `NSInteger`.
                    let h: NSInteger = unsafe { msg_send![disp.as_ptr(), height] };
                    out.push(ScreenSourceInfo::new(
                        format_display_id(did),
                        ScreenSourceKind::Display,
                        format_display_title(idx + 1, did == main_id),
                        None,
                        [w.max(0) as u32, h.max(0) as u32],
                    ));
                }
            }
            if options.include_windows
                && let Some(windows) = content_array(content, sel!(windows))
            {
                for idx in 0..windows.count() {
                    let Some(win_obj) = windows.object_at_index(idx) else {
                        continue;
                    };
                    let win = read_window(win_obj);
                    if should_exclude_window(
                        win.window_id,
                        win.owner_pid,
                        current_pid,
                        options.exclude_self,
                        &options.exclude_window_numbers,
                    ) || !should_keep_window(
                        win.width_pts,
                        win.height_pts,
                        &win.title,
                        &win.app_name,
                    ) {
                        continue;
                    }
                    let size = scaled_capture_size(win.width_pts, win.height_pts, 1.0);
                    let app_name = (!win.app_name.trim().is_empty()).then_some(win.app_name);
                    out.push(
                        ScreenSourceInfo::new(
                            format_window_id(win.window_id),
                            ScreenSourceKind::Window,
                            win.title,
                            app_name,
                            size,
                        )
                        .with_window_number(win.window_id),
                    );
                }
            }
            callback(normalize_sources(out, Some(&options)));
        });
    }

    pub(in crate::screen) fn thumbnail(
        source_id: &str,
        max_size: u32,
        callback: ThumbnailCallback,
    ) {
        let Some(parsed) = parse_source_id(source_id) else {
            callback(None);
            return;
        };
        let Some(shot_cls) = sck_class(c"SCScreenshotManager") else {
            callback(None);
            return;
        };
        if !responds_to_cls(
            shot_cls,
            sel!(captureImageWithFilter:configuration:completionHandler:),
        ) {
            callback(None);
            return;
        }
        let slot = Arc::new(Mutex::new(Some(callback)));
        let slot_outer = Arc::clone(&slot);
        fetch_shareable_content(true, false, move |content, _error| {
            let Some(content) = content else {
                invoke_thumb_once(&slot_outer, None);
                return;
            };
            let found = match parsed {
                ParsedSourceId::Display(did) => find_display(content, did)
                    .and_then(|(d, w, h)| make_display_filter(&d, &[]).map(|f| (f, w, h))),
                ParsedSourceId::Window(wid) => find_window(content, wid)
                    .and_then(|(win, w, h)| make_window_filter(&win).map(|f| (f, w, h))),
            };
            let Some((filter, w_pts, h_pts)) = found else {
                invoke_thumb_once(&slot_outer, None);
                return;
            };
            let [src_w, src_h] = scaled_capture_size(w_pts, h_pts, 1.0);
            let [tw, th] = fit_thumbnail_size(src_w, src_h, max_size);
            let Some(cfg) = make_stream_config(tw, th, None, false) else {
                invoke_thumb_once(&slot_outer, None);
                return;
            };
            let slot_inner = Arc::clone(&slot_outer);
            let block = RcBlock::new(move |image_ptr: CGImageRef, _err: *mut NSError| {
                let pixels = autoreleasepool(|| {
                    // SAFETY: `SCScreenshotManager` passes null or a borrowed `CGImageRef` valid
                    // for this completion handler; `from_get_rule` retains it via `CFRetain`.
                    let image = unsafe { CfRef::from_get_rule(image_ptr) }?;
                    cgimage_to_pixels(&image)
                });
                invoke_thumb_once(&slot_inner, pixels);
            });
            // SAFETY: `shot_cls` responds to `captureImageWithFilter:configuration:completionHandler:`;
            // `filter` and `cfg` are live ScreenCaptureKit objects and `block` is copied by the framework.
            let (): () = unsafe {
                msg_send![
                    shot_cls,
                    captureImageWithFilter: filter.as_ptr(),
                    configuration: cfg.as_ptr(),
                    completionHandler: block.as_ptr()
                ]
            };
        });
    }
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
pub(in crate::screen) use imp::{
    IS_SUPPORTED, PICKER_KIND, list, permission, request_permission, thumbnail,
};
#[cfg(all(target_os = "macos", feature = "macos-media"))]
pub(in crate::screen) use stream::{AppleSession, start};
