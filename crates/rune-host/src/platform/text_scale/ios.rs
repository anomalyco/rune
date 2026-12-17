//! iOS Dynamic Type notifications and cached text scale.

use std::ffi::{CStr, c_char};
use std::ptr::NonNull;
use std::sync::{Mutex, atomic::{AtomicU32, Ordering}};

use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, CGFloat, NSString, RcBlock, lookup_class, msg_send};

use super::{DEFAULT, from_ios_body_points, from_ios_category};

static CACHED: AtomicU32 = AtomicU32::new(0);
static WAKERS: Mutex<Vec<crate::Waker>> = Mutex::new(Vec::new());

fn read_dynamic_type() -> Option<f32> {
    if !NSThread::is_main_thread() { return None; }
    // Prefer UIFont's live body point size (follows Apple's Dynamic Type curve automatically),
    // falling back to UIApplication.preferredContentSizeCategory.
    // SAFETY: main thread checked above; runtime class lookup returns None if UIKit is not
    // loaded; selectors match UIKit's public Objective-C API.
    unsafe {
        if let Some(font_cls) = lookup_class(c"UIFont") {
            let style = NSString::from_str("UICTFontTextStyleBody");
            let font: *mut AnyObject =
                msg_send![font_cls, preferredFontForTextStyle: style.as_objc_ptr()];
            if !font.is_null() {
                let pt: CGFloat = msg_send![font, pointSize];
                if let Some(scale) = from_ios_body_points(pt as f64) {
                    return Some(scale);
                }
            }
        }
        if let Some(app_cls) = lookup_class(c"UIApplication") {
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

#[doc(hidden)] pub fn current() -> f32 {
    let scale = read_dynamic_type().unwrap_or(DEFAULT);
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

#[doc(hidden)] pub fn cached() -> f32 {
    let bits = CACHED.load(Ordering::Acquire);
    if bits == 0 { DEFAULT } else { f32::from_bits(bits) }
}

fn notify_all() {
    let wakers: Vec<_> = WAKERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for wake in wakers {
        wake();
    }
}

fn ensure_observer() {
    std::thread_local! {
        static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !NSThread::is_main_thread() || WATCHING.with(|c| c.replace(true)) { return; }
    let _ = current();
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        let scale = read_dynamic_type().unwrap_or(DEFAULT);
        let bits = scale.to_bits();
        let prev = CACHED.swap(bits, Ordering::AcqRel);
        if prev != bits {
            notify_all();
        }
    });
    if lookup_class(c"NSNotificationCenter").is_none() { return; }
    let center = NSNotificationCenter::default_center();
    let name = NSString::from_str("UIContentSizeCategoryDidChangeNotification");
    // SAFETY: main thread checked above; `NSNotificationCenter.defaultCenter` lives for the
    // process, `block` captures no state, and the process-lifetime observer token is
    // intentionally leaked like `accent.rs`.
    let token = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
    std::mem::forget(token);
}

#[doc(hidden)] pub fn follow_waker(waker: crate::Waker) {
    WAKERS.lock().unwrap_or_else(|e| e.into_inner()).push(waker);
    ensure_observer();
}
