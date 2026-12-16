//! Opt-in local file drops on macOS tray items (`TraySpec::accept_file_drops`).
//!
//! Validates strictly local `file://` URLs without activating the app, opening a window, or
//! reading file contents, and emits one [`TrayEvent::FilesDropped`] per accepted drop.

#![cfg_attr(target_os = "macos", allow(unsafe_code))]

use std::{collections::HashSet, path::PathBuf};

use super::TrayEvent;

/// Returns whether a `file://` URL host refers to the local machine (absent, empty, or
/// `"localhost"` ASCII case-insensitively). Rejects remote hosts such as `file://host/share`.
pub(super) fn is_local_file_host(host: Option<&str>) -> bool {
    matches!(host, None | Some("")) || host.is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
}

/// Validates and normalizes a decoded POSIX local file path, rejecting empty paths, relative
/// paths, interior NUL bytes, and unresolved macOS `/.file/id=...` file-reference paths.
pub(super) fn validate_local_path(path: &str) -> Option<PathBuf> {
    if path.is_empty()
        || !path.starts_with('/')
        || path.bytes().any(|b| b == 0)
        || path.starts_with("/.file/id=")
    {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    let normalized = if trimmed.is_empty() { "/" } else { trimmed };
    Some(PathBuf::from(normalized))
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parses a strictly local `file://` URL into a normalized local [`PathBuf`].
///
/// Accepts `file:///...` and `file://localhost/...` (ASCII case-insensitive scheme and host),
/// percent-decoding UTF-8 path segments. Rejects remote schemes (`http://`, `https://`, etc.),
/// remote hosts, userinfo/ports, malformed percent escapes, NUL bytes, invalid UTF-8, and
/// unresolved file-reference paths.
pub(super) fn parse_local_file_url(raw: &str) -> Option<PathBuf> {
    if raw.len() < 7
        || raw.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n'))
        || !raw.as_bytes()[..7].eq_ignore_ascii_case(b"file://")
    {
        return None;
    }
    let rest = &raw[7..];
    let slash = rest.find('/')?;
    let authority = &rest[..slash];
    if !is_local_file_host(Some(authority)) {
        return None;
    }
    let raw_path = &rest[slash..];
    let path_end = raw_path.find(['?', '#']).unwrap_or(raw_path.len());
    let bytes = &raw_path.as_bytes()[..path_end];
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            let value = (hi << 4) | lo;
            if value == 0 {
                return None;
            }
            decoded.push(value);
            i += 3;
        } else {
            decoded.push(b);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?;
    validate_local_path(&path)
}

/// Deduplicates `paths` in place while preserving first-seen order.
pub(super) fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::with_capacity(paths.len());
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// Filters candidate URL strings down to unique, strictly local file paths in first-seen order.
pub(super) fn filter_local_file_urls<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<PathBuf> {
    dedup_paths(urls.into_iter().filter_map(parse_local_file_url).collect())
}

/// Selects the non-destructive AppKit drag operation (`NSDragOperationCopy` = 1, else
/// `NSDragOperationGeneric` = 4, else `NSDragOperationNone` = 0) offered by `source_mask`.
pub(super) fn drag_operation_for_mask(source_mask: usize) -> usize {
    const COPY: usize = 1;
    const GENERIC: usize = 4;
    if source_mask & COPY != 0 {
        COPY
    } else if source_mask & GENERIC != 0 {
        GENERIC
    } else {
        0
    }
}

/// Delivers one [`TrayEvent::FilesDropped`] event for non-empty `paths`, catching panics so a
/// callback failure never unwinds across an Objective-C FFI boundary.
pub(super) fn dispatch_file_drop(
    on_event: &(dyn Fn(TrayEvent) + Send + Sync),
    paths: Vec<PathBuf>,
) {
    if paths.is_empty() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        on_event(TrayEvent::FilesDropped(paths));
    }))
    .is_err()
    {
        eprintln!("rune: tray callback panicked");
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        ffi::{CStr, CString},
        mem,
        path::PathBuf,
        ptr,
        sync::OnceLock,
    };

    use rune_objc::app_kit::{
        NSAutoresizingMaskOptions, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSView,
    };
    use rune_objc::foundation::{NSArray, NSURL};
    use rune_objc::runtime::{class_getName, object_getClass};
    use rune_objc::{
        AnyObject, BOOL, CGPoint, Class, ClassBuilder, Imp, NO, NSString, Retained, Sel,
        autoreleasepool, class, from_objc_bool, lookup_class, msg_send, objc_bool, register_once,
        sel,
    };

    use super::super::Handler;
    use super::{
        dispatch_file_drop, drag_operation_for_mask, filter_local_file_urls, is_local_file_host,
    };
    use crate::platform::macos::{has_subclass, kvo_observed};

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn object_setClass(obj: *mut AnyObject, cls: *const Class) -> *const Class;
    }

    #[cfg(target_arch = "aarch64")]
    const BOOL_METHOD_0: &CStr = c"B@:";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_METHOD_0: &CStr = c"c@:";

    #[cfg(target_arch = "aarch64")]
    const BOOL_METHOD_1: &CStr = c"B@:@";
    #[cfg(not(target_arch = "aarch64"))]
    const BOOL_METHOD_1: &CStr = c"c@:@";

    const DROP_CLASS_PREFIX: &[u8] = b"RuneTrayDrop_";
    const AUTORESIZE_WIDTH_HEIGHT: NSAutoresizingMaskOptions = NSAutoresizingMaskOptions(
        NSAutoresizingMaskOptions::ViewWidthSizable.0
            | NSAutoresizingMaskOptions::ViewHeightSizable.0,
    );

    struct DropEntry {
        token: u64,
        on_event: Handler,
    }

    thread_local! {
        static DROP_TARGETS: RefCell<HashMap<usize, DropEntry>> = RefCell::new(HashMap::new());
        static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
    }

    fn register_target(key: usize, on_event: Handler) -> u64 {
        let token = NEXT_TOKEN.with(|next| {
            let value = next.get();
            next.set(value.wrapping_add(1).max(1));
            value
        });
        DROP_TARGETS.with(|map| {
            map.borrow_mut().insert(key, DropEntry { token, on_event });
        });
        token
    }

    fn unregister_target(key: usize, token: u64) {
        DROP_TARGETS
            .try_with(|map| {
                let mut map = map.borrow_mut();
                if map.get(&key).is_some_and(|entry| entry.token == token) {
                    map.remove(&key);
                }
            })
            .ok();
    }

    #[cfg(test)]
    pub(super) fn registered_target_count() -> usize {
        DROP_TARGETS.try_with(|map| map.borrow().len()).unwrap_or(0)
    }

    fn registered_handler(key: usize) -> Option<Handler> {
        DROP_TARGETS
            .try_with(|map| map.borrow().get(&key).map(|entry| entry.on_event.clone()))
            .ok()
            .flatten()
    }

    fn file_url_drag_types() -> Retained<NSArray> {
        // SAFETY: `NSPasteboardTypeFileURL` is an immutable, non-null AppKit `NSString *` constant.
        unsafe { NSArray::from_ptrs(&[NSPasteboardTypeFileURL]) }
    }

    /// Resolves a single `NSPasteboardTypeFileURL` string via `NSURL`, rejecting remote schemes
    /// and hosts and resolving macOS `file:///.file/id=...` file-reference URLs to path URLs
    /// without opening or reading file contents.
    pub(super) fn ns_resolve_local_file_url(raw: &NSString) -> Option<String> {
        let raw_str = raw.to_string();
        if raw_str.is_empty() || raw_str.bytes().any(|b| b == 0) {
            return None;
        }
        let url = NSURL::with_string(raw)?;
        if !url.is_file_url() {
            return None;
        }
        let host = url.host().map(|h| h.to_string());
        if !is_local_file_host(host.as_deref()) {
            return None;
        }
        let resolved;
        let url = if url.is_file_reference_url() {
            resolved = url.file_path_url()?;
            if !resolved.is_file_url() {
                return None;
            }
            let resolved_host = resolved.host().map(|h| h.to_string());
            if !is_local_file_host(resolved_host.as_deref()) {
                return None;
            }
            &*resolved
        } else {
            &*url
        };
        url.absolute_string().map(|s| s.to_string())
    }

    /// Extracts unique, strictly local file paths from `pb` (`NSPasteboardTypeFileURL` only).
    pub(super) fn extract_local_file_paths(pb: &NSPasteboard) -> Vec<PathBuf> {
        autoreleasepool(|| {
            // SAFETY: `NSPasteboardTypeFileURL` is an immutable AppKit `NSString *` constant.
            let Some(file_url_type) = (unsafe { NSString::retain_ptr(NSPasteboardTypeFileURL) })
            else {
                return Vec::new();
            };
            let mut resolved = Vec::new();
            if let Some(items) = pb.pasteboard_items() {
                let count = items.count();
                resolved.reserve(count.min(1024));
                for i in 0..count {
                    let Some(obj) = items.object_at_index(i) else { continue };
                    // SAFETY: verify element class before casting to `NSPasteboardItem`.
                    let is_item: BOOL = unsafe {
                        msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSPasteboardItem))]
                    };
                    if !from_objc_bool(is_item) {
                        continue;
                    }
                    // SAFETY: verified `NSPasteboardItem` via `isKindOfClass:`.
                    let item: Retained<NSPasteboardItem> = unsafe { obj.cast() };
                    if let Some(raw) = item.string_for_type(&file_url_type)
                        && let Some(url) = ns_resolve_local_file_url(&raw)
                    {
                        resolved.push(url);
                    }
                }
            }
            if resolved.is_empty()
                && let Some(raw) = pb.string_for_type(&file_url_type)
                && let Some(url) = ns_resolve_local_file_url(&raw)
            {
                resolved.push(url);
            }
            filter_local_file_urls(resolved.iter().map(String::as_str))
        })
    }

    fn contained<T>(refused: T, body: impl FnOnce() -> T) -> T {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or_else(|_| {
            eprintln!("rune: tray file drop callback panicked");
            refused
        })
    }

    unsafe fn dragging_source_mask(info: *mut AnyObject) -> usize {
        // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread;
        // `-draggingSourceOperationMask` returns `NSDragOperation` (`usize`).
        unsafe { msg_send![info, draggingSourceOperationMask] }
    }

    unsafe fn dragging_pasteboard(info: *mut AnyObject) -> Option<Retained<NSPasteboard>> {
        // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread;
        // `-draggingPasteboard` returns a nullable `+0` `NSPasteboard *`.
        let raw: *mut NSPasteboard = unsafe { msg_send![info, draggingPasteboard] };
        // SAFETY: `raw` is null or a live `NSPasteboard *`.
        unsafe { Retained::retain_raw(raw) }
    }

    unsafe fn handle_drag_hover(key: usize, info: *mut AnyObject) -> usize {
        autoreleasepool(|| {
            if registered_handler(key).is_none() {
                return 0;
            }
            // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread.
            let op = drag_operation_for_mask(unsafe { dragging_source_mask(info) });
            if op == 0 {
                return 0;
            }
            // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread.
            let Some(pb) = (unsafe { dragging_pasteboard(info) }) else {
                return 0;
            };
            if extract_local_file_paths(&pb).is_empty() { 0 } else { op }
        })
    }

    unsafe fn handle_prepare(key: usize, info: *mut AnyObject) -> BOOL {
        // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread.
        objc_bool(unsafe { handle_drag_hover(key, info) } != 0)
    }

    unsafe fn handle_perform(key: usize, info: *mut AnyObject) -> BOOL {
        // Clone the handler and release the `DROP_TARGETS` borrow before invoking user code so
        // dropping `Tray` inside `TrayEvent::FilesDropped` cannot collide with a live borrow.
        let Some(on_event) = registered_handler(key) else {
            return NO;
        };
        let paths = autoreleasepool(|| {
            // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread.
            if drag_operation_for_mask(unsafe { dragging_source_mask(info) }) == 0 {
                return Vec::new();
            }
            // SAFETY: caller guarantees `info` is a live `NSDraggingInfo` on the main thread.
            let Some(pb) = (unsafe { dragging_pasteboard(info) }) else {
                return Vec::new();
            };
            extract_local_file_paths(&pb)
        });
        if paths.is_empty() {
            return NO;
        }
        dispatch_file_drop(&*on_event, paths);
        objc_bool(true)
    }

    unsafe extern "C-unwind" fn entered(
        this: *mut AnyObject,
        _: Sel,
        info: *mut AnyObject,
    ) -> usize {
        if this.is_null() || info.is_null() {
            return 0;
        }
        // SAFETY: AppKit invokes `-draggingEntered:` on the main thread with a live `NSDraggingInfo`.
        contained(0, || unsafe { handle_drag_hover(this.addr(), info) })
    }

    unsafe extern "C-unwind" fn updated(
        this: *mut AnyObject,
        _: Sel,
        info: *mut AnyObject,
    ) -> usize {
        if this.is_null() || info.is_null() {
            return 0;
        }
        // SAFETY: AppKit invokes `-draggingUpdated:` on the main thread with a live `NSDraggingInfo`.
        contained(0, || unsafe { handle_drag_hover(this.addr(), info) })
    }

    unsafe extern "C-unwind" fn prepare(
        this: *mut AnyObject,
        _: Sel,
        info: *mut AnyObject,
    ) -> BOOL {
        if this.is_null() || info.is_null() {
            return NO;
        }
        // SAFETY: AppKit invokes `-prepareForDragOperation:` on the main thread with a live `NSDraggingInfo`.
        contained(NO, || unsafe { handle_prepare(this.addr(), info) })
    }

    unsafe extern "C-unwind" fn perform(
        this: *mut AnyObject,
        _: Sel,
        info: *mut AnyObject,
    ) -> BOOL {
        if this.is_null() || info.is_null() {
            return NO;
        }
        // SAFETY: AppKit invokes `-performDragOperation:` on the main thread with a live `NSDraggingInfo`.
        contained(NO, || unsafe { handle_perform(this.addr(), info) })
    }

    unsafe extern "C-unwind" fn wants_periodic(_: *mut AnyObject, _: Sel) -> BOOL {
        NO
    }

    unsafe extern "C-unwind" fn hit_test(
        _: *mut AnyObject,
        _: Sel,
        _point: CGPoint,
    ) -> *mut AnyObject {
        ptr::null_mut()
    }

    unsafe extern "C-unwind" fn is_accessibility_element(_: *mut AnyObject, _: Sel) -> BOOL {
        NO
    }

    unsafe fn add_drag_methods(b: &mut ClassBuilder) {
        // SAFETY: each signature matches AppKit's `NSDraggingDestination` ABI on `NSView`.
        unsafe {
            let entered_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(entered);
            let updated_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(updated);
            let prepare_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                Imp,
            >(prepare);
            let perform_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                Imp,
            >(perform);
            let periodic_imp =
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                    wants_periodic,
                );
            let _ = b.add_method(sel!(draggingEntered:), entered_imp, c"Q@:@");
            let _ = b.add_method(sel!(draggingUpdated:), updated_imp, c"Q@:@");
            let _ = b.add_method(sel!(prepareForDragOperation:), prepare_imp, BOOL_METHOD_1);
            let _ = b.add_method(sel!(performDragOperation:), perform_imp, BOOL_METHOD_1);
            let _ = b.add_method(sel!(wantsPeriodicDraggingUpdates), periodic_imp, BOOL_METHOD_0);
        }
    }

    /// Installs a per-class `RuneTrayDrop_<Base>` subclass directly on `view` so AppKit routes
    /// `NSDraggingDestination` callbacks to the status bar button without adding subviews or
    /// altering click/menu handling. Returns `false` if `view` is already KVO-observed.
    unsafe fn subclass_button_view(view: &AnyObject) -> bool {
        // TODO(rune-objc): remove bridge once platform::macos migrates
        // SAFETY: `view` is a live ObjC instance borrowed for this call (`+0`).
        let objc_view = unsafe { &*ptr::from_ref(view).cast::<objc2::runtime::AnyObject>() };
        if has_subclass(objc_view, DROP_CLASS_PREFIX) {
            return true;
        }
        // SAFETY: caller guarantees `view` is a live ObjC view on the main thread.
        if unsafe { kvo_observed(objc_view) } {
            return false;
        }
        // SAFETY: `view` is a live non-null Objective-C instance.
        let base_ptr = unsafe { object_getClass(ptr::from_ref(view)) };
        // SAFETY: `object_getClass` returns null or a registered process-global `Class`.
        let Some(base) = (unsafe { base_ptr.as_ref() }) else {
            return false;
        };
        // SAFETY: `base_ptr` is a valid registered `Class`; `class_getName` returns a NUL-terminated string.
        let base_name = unsafe { CStr::from_ptr(class_getName(base_ptr)) }.to_bytes();
        let mut bytes = Vec::with_capacity(DROP_CLASS_PREFIX.len() + base_name.len() + 1);
        bytes.extend_from_slice(DROP_CLASS_PREFIX);
        bytes.extend_from_slice(base_name);
        let Ok(name) = CString::new(bytes) else {
            return false;
        };
        let class = match ClassBuilder::new(base, &name) {
            Some(mut b) => {
                // SAFETY: `b` is a freshly allocated unregistered `NSView` subclass.
                unsafe { add_drag_methods(&mut b) };
                b.register()
            }
            None => match lookup_class(&name) {
                Some(c) => c,
                None => return false,
            },
        };
        // SAFETY: only this instance's class changes, to a subclass without ivars.
        unsafe {
            let _ = object_setClass(ptr::from_ref(view).cast_mut(), ptr::from_ref(class));
        }
        true
    }

    /// Hit-test- and accessibility-transparent fallback drop destination subview class used only
    /// when AppKit already KVO-observes `NSStatusBarButton`.
    fn overlay_view_class() -> &'static Class {
        static CLS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLS, class!(NSView), c"RuneTrayDropView", |b| {
            // SAFETY: function pointer signatures match `NSView` / `NSDraggingDestination` ABIs.
            unsafe {
                let hit_imp = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
                    Imp,
                >(hit_test);
                let a11y_imp = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL,
                    Imp,
                >(is_accessibility_element);
                assert!(b.add_method(sel!(hitTest:), hit_imp, c"@@:{CGPoint=dd}"));
                assert!(b.add_method(sel!(isAccessibilityElement), a11y_imp, BOOL_METHOD_0));
                add_drag_methods(b);
            }
        })
    }

    /// Owns native `NSPasteboardTypeFileURL` drag registration for one macOS status item button.
    /// Dropping it unregisters dragged types, prunes the thread-local target table, and removes
    /// any fallback overlay subview.
    pub(in crate::tray) struct TrayDropRegistration {
        target_view: Retained<NSView>,
        key: usize,
        token: u64,
        is_overlay_subview: bool,
    }

    impl TrayDropRegistration {
        pub(in crate::tray) fn install(button_view: &NSView, on_event: Handler) -> Self {
            // SAFETY: caller guarantees main-thread execution on a live `NSView`.
            if unsafe { subclass_button_view(button_view.as_any_object()) } {
                // SAFETY: `button_view` is a live `NSView`.
                let target_view =
                    unsafe { Retained::retain_raw(button_view.as_ptr()) }.expect("retain NSView");
                let key = target_view.as_ptr().addr();
                let token = register_target(key, on_event);
                // SAFETY: `file_url_drag_types` contains only valid `NSPasteboardType` strings.
                unsafe { target_view.register_for_dragged_types(&file_url_drag_types()) };
                return Self { target_view, key, token, is_overlay_subview: false };
            }
            let bounds = button_view.bounds();
            let cls = overlay_view_class();
            // SAFETY: main-thread execution; `alloc` + `initWithFrame:` on `RuneTrayDropView`
            // (subclass of `NSView`, no ivars) returns a `+1` owned `NSView` instance.
            let overlay: Retained<NSView> = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                let raw: *mut NSView = msg_send![alloc, initWithFrame: bounds];
                Retained::from_retained(raw)
            }
            .expect("RuneTrayDropView initWithFrame: returned NULL");
            overlay.set_autoresizing_mask(AUTORESIZE_WIDTH_HEIGHT);
            button_view.add_subview(&overlay);
            let key = overlay.as_ptr().addr();
            let token = register_target(key, on_event);
            // SAFETY: `file_url_drag_types` contains only valid `NSPasteboardType` strings.
            unsafe { overlay.register_for_dragged_types(&file_url_drag_types()) };
            Self { target_view: overlay, key, token, is_overlay_subview: true }
        }

        #[cfg(test)]
        pub(super) fn target_view(&self) -> &NSView {
            &self.target_view
        }

        #[cfg(test)]
        pub(super) fn is_overlay_subview(&self) -> bool {
            self.is_overlay_subview
        }
    }

    impl Drop for TrayDropRegistration {
        fn drop(&mut self) {
            unregister_target(self.key, self.token);
            self.target_view.unregister_dragged_types();
            if self.is_overlay_subview {
                self.target_view.remove_from_superview();
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) use macos::TrayDropRegistration;

#[cfg(test)]
#[path = "file_drop_tests.rs"]
mod tests;