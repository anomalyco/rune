//! macOS active keyboard input source monitor using public Carbon Text Input Sources (TIS) and
//! CoreFoundation distributed notifications (`kTISNotifySelectedKeyboardInputSourceChanged`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::foundation::NSThread;
use winit::event_loop::EventLoopProxy;

use crate::InputSource;
use crate::window::WakeEvent;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY: isize = 4;
const MAX_CF_STRING_BYTES: isize = 4096;

type CfNotificationCallback = unsafe extern "C" fn(
    center: *const c_void,
    observer: *mut c_void,
    name: *const c_void,
    object: *const c_void,
    user_info: *const c_void,
);

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISPropertyInputSourceLanguages: *const c_void;
    static kTISPropertyInputSourceIsASCIICapable: *const c_void;
    static kTISPropertyInputSourceType: *const c_void;
    static kTISTypeKeyboardInputMethodWithoutModes: *const c_void;
    static kTISTypeKeyboardInputMethodModeEnabled: *const c_void;
    static kTISTypeKeyboardInputMode: *const c_void;
    static kTISNotifySelectedKeyboardInputSourceChanged: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFEqual(a: *const c_void, b: *const c_void) -> u8;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetLength(s: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        s: *const c_void,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(b: *const c_void) -> u8;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, idx: isize) -> *const c_void;
    fn CFNotificationCenterGetDistributedCenter() -> *const c_void;
    fn CFNotificationCenterAddObserver(
        center: *const c_void,
        observer: *const c_void,
        callback: CfNotificationCallback,
        name: *const c_void,
        object: *const c_void,
        suspension_behavior: isize,
    );
    fn CFNotificationCenterRemoveObserver(
        center: *const c_void,
        observer: *const c_void,
        name: *const c_void,
        object: *const c_void,
    );
}

struct CfOwned(*const c_void);

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a `+1` retained CoreFoundation reference released once on drop.
            unsafe { CFRelease(self.0) };
        }
    }
}

struct ObserverCtx {
    dirty: Arc<AtomicBool>,
    proxy: EventLoopProxy<WakeEvent>,
}

unsafe extern "C" fn on_selected_input_source_changed(
    _center: *const c_void,
    observer: *mut c_void,
    _name: *const c_void,
    _object: *const c_void,
    _user_info: *const c_void,
) {
    if observer.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `observer` points to the live `ObserverCtx` owned by `MacInputSourceWatch`,
        // which removes this observer from the distributed notification center before freeing it.
        let ctx = unsafe { &*observer.cast::<ObserverCtx>() };
        if !ctx.dirty.swap(true, Ordering::AcqRel) {
            ctx.proxy.send_event(WakeEvent::InputSourceChanged).ok();
        }
    }))
    .ok();
}

pub(super) struct MacInputSourceWatch {
    center: *const c_void,
    observer: *mut ObserverCtx,
    dirty: Arc<AtomicBool>,
}

impl MacInputSourceWatch {
    pub(super) fn new(proxy: EventLoopProxy<WakeEvent>) -> Option<(Self, InputSource)> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let dirty = Arc::new(AtomicBool::new(false));
        // SAFETY: `CFNotificationCenterGetDistributedCenter` returns the process-wide distributed
        // notification center singleton (or null if unavailable).
        let center = unsafe { CFNotificationCenterGetDistributedCenter() };
        // SAFETY: reading the public Carbon `CFStringRef` constant.
        let name = unsafe { kTISNotifySelectedKeyboardInputSourceChanged };
        let observer = if !center.is_null() && !name.is_null() {
            let ctx = Box::into_raw(Box::new(ObserverCtx {
                dirty: Arc::clone(&dirty),
                proxy,
            }));
            // SAFETY: `center` and `name` are live non-null CoreFoundation objects; `ctx` stays
            // alive until `Drop` calls `CFNotificationCenterRemoveObserver` on the main thread.
            unsafe {
                CFNotificationCenterAddObserver(
                    center,
                    ctx.cast::<c_void>(),
                    on_selected_input_source_changed,
                    name,
                    ptr::null(),
                    K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
                );
            }
            ctx
        } else {
            ptr::null_mut()
        };
        // Sample after registering the observer so a switch racing startup is not missed.
        let initial = query();
        Some((Self { center, observer, dirty }, initial))
    }

    pub(super) fn poll(&self) -> Option<InputSource> {
        self.dirty.swap(false, Ordering::AcqRel).then(query)
    }

    pub(super) fn refresh(&self) -> InputSource {
        self.dirty.store(false, Ordering::Release);
        query()
    }
}

impl Drop for MacInputSourceWatch {
    fn drop(&mut self) {
        if !self.observer.is_null() {
            // SAFETY: `self.center` is the distributed center singleton and `self.observer` was
            // registered with it in `new`; remove the observer before reclaiming the `Box`.
            unsafe {
                CFNotificationCenterRemoveObserver(
                    self.center,
                    self.observer.cast::<c_void>(),
                    kTISNotifySelectedKeyboardInputSourceChanged,
                    ptr::null(),
                );
                drop(Box::from_raw(self.observer));
            }
            self.observer = ptr::null_mut();
        }
    }
}

fn query() -> InputSource {
    if !NSThread::is_main_thread() {
        return InputSource::UNKNOWN;
    }
    // SAFETY: called on the main thread (checked above); `TISCopyCurrentKeyboardInputSource`
    // returns a `+1` retained `TISInputSourceRef` or null, and `TISGetInputSourceProperty` returns
    // borrowed values valid while `source` stays retained.
    unsafe {
        let raw = TISCopyCurrentKeyboardInputSource();
        if raw.is_null() {
            return InputSource::UNKNOWN;
        }
        let source = CfOwned(raw);
        let source_id = cf_string_to_owned(TISGetInputSourceProperty(
            source.0,
            kTISPropertyInputSourceID,
        ));
        let language = cf_first_string(TISGetInputSourceProperty(
            source.0,
            kTISPropertyInputSourceLanguages,
        ))
        .and_then(|tag| super::normalize_bcp47(&tag));
        let ascii_capable = cf_bool(TISGetInputSourceProperty(
            source.0,
            kTISPropertyInputSourceIsASCIICapable,
        ));
        let uses_ime = is_ime_type(TISGetInputSourceProperty(
            source.0,
            kTISPropertyInputSourceType,
        ));
        let conversion_mode = super::classify_macos_conversion(uses_ime, ascii_capable);
        let mut out = InputSource::new()
            .with_uses_ime(uses_ime)
            .with_conversion_mode(conversion_mode);
        out.source_id = source_id;
        out.language = language;
        out.ascii_capable = ascii_capable;
        out
    }
}

/// # Safety
/// `cf` must be null or a valid live `CFTypeRef`.
unsafe fn cf_string_to_owned(cf: *const c_void) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `cf` is a valid live `CFTypeRef`; type ID is verified before
    // calling `CFString*` accessors.
    unsafe {
        if CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(cf);
        if len <= 0 {
            return None;
        }
        let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8);
        if max <= 0 || max > MAX_CF_STRING_BYTES {
            return None;
        }
        let mut buf = vec![0u8; (max as usize) + 1];
        if CFStringGetCString(
            cf,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        let text = CStr::from_ptr(buf.as_ptr().cast::<c_char>()).to_str().ok()?;
        (!text.is_empty()).then(|| text.to_owned())
    }
}

/// # Safety
/// `cf` must be null or a valid live `CFTypeRef`.
unsafe fn cf_bool(cf: *const c_void) -> Option<bool> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `cf` is a valid live `CFTypeRef`; type ID is verified first.
    unsafe {
        if CFGetTypeID(cf) != CFBooleanGetTypeID() {
            return None;
        }
        Some(CFBooleanGetValue(cf) != 0)
    }
}

/// # Safety
/// `cf` must be null or a valid live `CFTypeRef`.
unsafe fn cf_first_string(cf: *const c_void) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `cf` is a valid live `CFTypeRef`; type ID and bounds are checked.
    unsafe {
        if CFGetTypeID(cf) != CFArrayGetTypeID() || CFArrayGetCount(cf) <= 0 {
            return None;
        }
        cf_string_to_owned(CFArrayGetValueAtIndex(cf, 0))
    }
}

/// # Safety
/// `cf` must be null or a valid live `CFTypeRef`.
unsafe fn is_ime_type(cf: *const c_void) -> bool {
    if cf.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `cf` is a valid live `CFTypeRef`; each Carbon constant is checked
    // for null before calling `CFEqual`.
    unsafe {
        let candidates = [
            kTISTypeKeyboardInputMethodWithoutModes,
            kTISTypeKeyboardInputMethodModeEnabled,
            kTISTypeKeyboardInputMode,
        ];
        candidates.into_iter().any(|kind| !kind.is_null() && CFEqual(cf, kind) != 0)
    }
}
