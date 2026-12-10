//! iOS Dynamic Type notifications and cached text scale.

use std::ffi::{CStr, c_char};
use std::sync::{Arc, Mutex, Weak, atomic::{AtomicU32, Ordering}};

use objc2::{MainThreadMarker, msg_send, rc::Retained, runtime::{AnyClass, AnyObject}};
use objc2_foundation::NSString;

#[cfg(target_pointer_width = "64")]
type CgFloat = f64;
#[cfg(not(target_pointer_width = "64"))]
type CgFloat = f32;
use winit::window::Window;

use super::{DEFAULT, from_ios_body_points, from_ios_category};

static CACHED: AtomicU32 = AtomicU32::new(0);
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
static WAKERS: Mutex<Vec<crate::Waker>> = Mutex::new(Vec::new());

fn read_dynamic_type() -> Option<f32> {
    if MainThreadMarker::new().is_none() { return None; }
    // Prefer UIFont's live body point size (follows Apple's Dynamic Type curve automatically),
    // falling back to UIApplication.preferredContentSizeCategory.
    // SAFETY: main thread checked above; runtime class lookup returns None if UIKit is not
    // loaded; selectors match UIKit's public Objective-C API.
    unsafe {
        if let Some(font_cls) = AnyClass::get(c"UIFont") {
            let style = NSString::from_str("UICTFontTextStyleBody");
            let font: *mut AnyObject = msg_send![font_cls, preferredFontForTextStyle: &*style];
            if !font.is_null() {
                let pt: CgFloat = msg_send![font, pointSize];
                if let Some(scale) = from_ios_body_points(pt as f64) {
                    return Some(scale);
                }
            }
        }
        if let Some(app_cls) = AnyClass::get(c"UIApplication") {
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if !app.is_null() {
                let cat: *mut AnyObject = msg_send![app, preferredContentSizeCategory];
                if !cat.is_null() {
                    let utf8: *const c_char = msg_send![cat, UTF8String];
                    if !utf8.is_null()
                        && let Ok(s) = CStr::from_ptr(utf8).to_str()
                        && let Some(scale) = from_ios_category(s)
                    {
                        return Some(scale);
                    }
                }
            }
        }
    }
    None
}

pub(super) fn current() -> f32 {
    let scale = read_dynamic_type().unwrap_or(DEFAULT);
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

pub(super) fn cached() -> f32 {
    let bits = CACHED.load(Ordering::Acquire);
    if bits == 0 { DEFAULT } else { f32::from_bits(bits) }
}

fn notify_all() {
    let live_windows: Vec<_> = {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.iter().filter_map(Weak::upgrade).collect()
    };
    for window in live_windows {
        window.request_redraw();
    }
    let wakers: Vec<_> = WAKERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for wake in wakers {
        wake();
    }
}

fn ensure_observer() {
    std::thread_local! {
        static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if MainThreadMarker::new().is_none() || WATCHING.with(|c| c.replace(true)) { return; }
    let _ = current();
    let block = block2::RcBlock::new(|_: *mut AnyObject| {
        let scale = read_dynamic_type().unwrap_or(DEFAULT);
        let bits = scale.to_bits();
        let prev = CACHED.swap(bits, Ordering::AcqRel);
        if prev != bits {
            notify_all();
        }
    });
    // SAFETY: main thread checked above; NSNotificationCenter.defaultCenter lives for the
    // process, and the process-lifetime observer token is intentionally leaked like accent.rs.
    unsafe {
        let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else { return };
        let center: Retained<AnyObject> = msg_send![center_cls, defaultCenter];
        let name = NSString::from_str("UIContentSizeCategoryDidChangeNotification");
        let token: Option<Retained<AnyObject>> = msg_send![&*center, addObserverForName: &*name,
            object: std::ptr::null::<AnyObject>(), queue: std::ptr::null::<AnyObject>(), usingBlock: &*block];
        std::mem::forget(token);
    }
}

pub(super) fn follow(window: &Arc<Window>) {
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    windows.push(Arc::downgrade(window));
    drop(windows);
    ensure_observer();
}

pub(super) fn follow_waker(waker: crate::Waker) {
    WAKERS.lock().unwrap_or_else(|e| e.into_inner()).push(waker);
    ensure_observer();
}
