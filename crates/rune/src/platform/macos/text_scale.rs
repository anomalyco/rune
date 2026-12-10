//! macOS preferred text-size scale factor (`NSFont.preferredFontForTextStyle:options:` for
//! `NSFontTextStyleBody`, falling back to `NSFont.systemFontSize`), plus live refresh on
//! `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU32, Ordering},
};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{ClassType, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSFont, NSFontTextStyleBody, NSFontTextStyleOptionKey};
use objc2_foundation::{NSDictionary, ns_string};
use winit::window::Window;

use crate::platform::text_scale::{DEFAULT, resolve_macos_scale};

/// Cached scale factor stored as `f32::to_bits()`; `0` means not yet sampled.
static CACHED: AtomicU32 = AtomicU32::new(0);
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

/// Reads AppKit's preferred body font point size via
/// `+[NSFont preferredFontForTextStyle:NSFontTextStyleBody options:@{}]` (macOS 11+).
fn read_preferred_body_points() -> Option<f64> {
    objc2::rc::autoreleasepool(|_| {
        let cls = NSFont::class();
        // `+[NSFont preferredFontForTextStyle:options:]` is macOS 11+; check at runtime so
        // older AppKit builds never raise an unrecognized-selector exception.
        // SAFETY: `NSFont::class()` is a valid AppKit class object and `respondsToSelector:`
        // takes a selector and returns `BOOL`.
        let responds: bool = unsafe {
            msg_send![cls, respondsToSelector: sel!(preferredFontForTextStyle:options:)]
        };
        if !responds {
            return None;
        }
        let options: Retained<NSDictionary<NSFontTextStyleOptionKey, AnyObject>> =
            NSDictionary::new();
        // SAFETY: `NSFontTextStyleBody` is an immutable AppKit `NSFontTextStyle` constant,
        // `options` is an empty `NSDictionary<NSFontTextStyleOptionKey, AnyObject>`, and
        // `NSFont` answered `respondsToSelector:` above.
        let font =
            unsafe { NSFont::preferredFontForTextStyle_options(NSFontTextStyleBody, &options) };
        Some(f64::from(font.pointSize()))
    })
}

/// Reads AppKit's standard system font size (`+[NSFont systemFontSize]`).
fn read_system_font_size() -> f64 {
    f64::from(NSFont::systemFontSize())
}

/// Samples macOS's preferred text-size scale factor (`preferredFontForTextStyle:options:` for
/// `NSFontTextStyleBody`, falling back to `NSFont.systemFontSize` and finally `1.0`).
fn read_scale() -> f32 {
    resolve_macos_scale(read_preferred_body_points(), Some(read_system_font_size()))
}

/// Samples macOS's preferred text-size scale factor freshly and updates the lock-free cache.
pub(crate) fn current() -> f32 {
    let scale = read_scale();
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

/// Reads the cached macOS text-size scale factor without calling into AppKit (safe on redraws).
pub(crate) fn cached() -> f32 {
    let bits = CACHED.load(Ordering::Acquire);
    if bits == 0 { DEFAULT } else { f32::from_bits(bits) }
}

fn store_into(slot: &AtomicU32, scale: f32) -> bool {
    let bits = scale.to_bits();
    let prev = slot.swap(bits, Ordering::AcqRel);
    prev != 0 && prev != bits
}

fn redraw_windows() {
    let live = {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = Vec::with_capacity(windows.len());
        windows.retain(|w| match w.upgrade() {
            Some(win) => {
                live.push(win);
                true
            }
            None => false,
        });
        live
    };
    for window in live {
        window.request_redraw();
    }
}

fn refresh_and_redraw() {
    let scale = read_scale();
    if store_into(&CACHED, scale) {
        redraw_windows();
    }
}

struct TextScaleObserver {
    center: Retained<AnyObject>,
    token: Retained<AnyObject>,
}

impl TextScaleObserver {
    fn register(
        center: Retained<AnyObject>,
        queue: *const AnyObject,
        handler: impl Fn() + 'static,
    ) -> Option<Self> {
        let block = block2::RcBlock::new(move |_: *mut AnyObject| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: macOS text-scale notification callback panicked");
            }
        });
        let name = ns_string!("NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification");
        // SAFETY: `center` is a live `NSNotificationCenter`, `queue` is either null or a live
        // `NSOperationQueue`, `name` is a static `NSString`, and
        // `addObserverForName:object:queue:usingBlock:` copies `block` and returns a retained
        // observer token.
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: name,
                object: std::ptr::null::<AnyObject>(),
                queue: queue,
                usingBlock: &*block
            ]
        };
        token.map(|token| Self { center, token })
    }
}

impl Drop for TextScaleObserver {
    fn drop(&mut self) {
        // SAFETY: `self.token` was returned by `self.center`'s
        // `addObserverForName:object:queue:usingBlock:`.
        unsafe {
            let _: () = msg_send![&*self.center, removeObserver: &*self.token];
        }
    }
}

/// Observes `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` via
/// `NSWorkspace.sharedWorkspace.notificationCenter` once per process on the main thread,
/// dispatching onto `NSOperationQueue.mainQueue` so `Window::request_redraw` always runs on the
/// main thread.
fn watch_text_scale() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if MainThreadMarker::new().is_none() || WATCHING.replace(true) {
        return;
    }
    let workspace_center: Option<Retained<AnyObject>> =
        AnyClass::get(c"NSWorkspace").and_then(|cls| {
            // SAFETY: main thread checked above; `NSWorkspace.sharedWorkspace` and its
            // `notificationCenter` are process-lifetime AppKit singletons.
            unsafe {
                let workspace: *mut AnyObject = msg_send![cls, sharedWorkspace];
                if workspace.is_null() {
                    return None;
                }
                msg_send![workspace, notificationCenter]
            }
        });
    if let Some(center) = workspace_center {
        let main_queue: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSOperationQueue").and_then(|cls| {
                // SAFETY: `mainQueue` is a Foundation singleton `NSOperationQueue`.
                unsafe { msg_send![cls, mainQueue] }
            });
        let queue_ptr = main_queue
            .as_deref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        if let Some(observer) = TextScaleObserver::register(center, queue_ptr, refresh_and_redraw) {
            std::mem::forget(observer);
        }
    }
    // Sample after installing the observer so a change racing startup is never missed.
    refresh_and_redraw();
}

/// Registers `window` to redraw whenever macOS broadcasts
/// `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` with a changed text scale.
pub(crate) fn follow(window: &Arc<Window>) {
    let weak = Arc::downgrade(window);
    {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
    }
    watch_text_scale();
}

#[cfg(test)]
#[path = "text_scale_tests.rs"]
mod tests;
