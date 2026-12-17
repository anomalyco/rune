//! macOS preferred text-size scale factor (`NSFont.preferredFontForTextStyle:options:` for
//! `NSFontTextStyleBody`, falling back to `NSFont.systemFontSize`), plus live refresh on
//! `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU32, Ordering},
};

use std::ptr::NonNull;

use rune_objc::app_kit::{NSFont, NSFontTextStyleBody, NSWorkspace};
use rune_objc::foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSOperationQueue, NSThread,
};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class};
use winit::window::Window;

use crate::platform::text_scale::{DEFAULT, resolve_macos_scale};

/// Cached scale factor stored as `f32::to_bits()`; `0` means not yet sampled.
static CACHED: AtomicU32 = AtomicU32::new(0);
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

/// Reads AppKit's preferred body font point size via
/// `+[NSFont preferredFontForTextStyle:NSFontTextStyleBody options:@{}]` (macOS 11+).
#[doc(hidden)] pub fn read_preferred_body_points() -> Option<f64> {
    autoreleasepool(|| {
        // SAFETY: `NSFontTextStyleBody` is an immutable AppKit `NSString *` constant.
        let style = unsafe { NSString::retain_ptr(NSFontTextStyleBody) }?;
        let options = NSDictionary::new();
        // SAFETY: `style` is a valid `NSFontTextStyle` constant and `options` is an empty
        // `NSDictionary` containing no `NSFontTextStyleOptionKey` entries.
        let font = unsafe { NSFont::preferred_font_for_text_style(&style, &options) }?;
        Some(f64::from(font.point_size()))
    })
}

/// Reads AppKit's standard system font size (`+[NSFont systemFontSize]`).
#[doc(hidden)] pub fn read_system_font_size() -> f64 {
    f64::from(NSFont::system_font_size())
}

/// Samples macOS's preferred text-size scale factor (`preferredFontForTextStyle:options:` for
/// `NSFontTextStyleBody`, falling back to `NSFont.systemFontSize` and finally `1.0`).
#[doc(hidden)] pub fn read_scale() -> f32 {
    resolve_macos_scale(read_preferred_body_points(), Some(read_system_font_size()))
}

/// Samples macOS's preferred text-size scale factor freshly and updates the lock-free cache.
#[doc(hidden)] pub fn current() -> f32 {
    let scale = read_scale();
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

/// Reads the cached macOS text-size scale factor without calling into AppKit (safe on redraws).
#[doc(hidden)] pub fn cached() -> f32 {
    let bits = CACHED.load(Ordering::Acquire);
    if bits == 0 { DEFAULT } else { f32::from_bits(bits) }
}

#[doc(hidden)] pub fn store_into(slot: &AtomicU32, scale: f32) -> bool {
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

#[doc(hidden)] pub struct TextScaleObserver {
    #[doc(hidden)] pub center: Retained<NSNotificationCenter>,
    #[doc(hidden)] pub token: Retained<AnyObject>,
}

impl TextScaleObserver {
    #[doc(hidden)] pub fn register(
        center: Retained<NSNotificationCenter>,
        queue: Option<&NSOperationQueue>,
        handler: impl Fn() + 'static,
    ) -> Self {
        let handler: Box<dyn Fn()> = Box::new(handler);
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: macOS text-scale notification callback panicked");
            }
        });
        let name = NSString::from_str("NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification");
        let token = autoreleasepool(|| {
            // SAFETY: `center` is a live `NSNotificationCenter`, `queue` is `None` or a live
            // `NSOperationQueue`, and `block` boxes the generic handler (align <= 16) and catches
            // panics before returning across Objective-C. `add_observer_for_name` retains the token
            // before the pool drains, and `Drop` removes it.
            unsafe { center.add_observer_for_name(Some(&name), None, queue, &block) }
        });
        Self { center, token }
    }
}

impl Drop for TextScaleObserver {
    fn drop(&mut self) {
        self.center.remove_observer(&self.token);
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
    if !NSThread::is_main_thread() || WATCHING.replace(true) {
        return;
    }
    let workspace_center = autoreleasepool(|| {
        lookup_class(c"NSWorkspace").map(|_| NSWorkspace::shared_workspace().notification_center())
    });
    if let Some(center) = workspace_center {
        let main_queue = autoreleasepool(|| {
            lookup_class(c"NSOperationQueue").map(|_| NSOperationQueue::main_queue())
        });
        let observer = TextScaleObserver::register(center, main_queue.as_deref(), refresh_and_redraw);
        std::mem::forget(observer);
    }
    // Sample after installing the observer so a change racing startup is never missed.
    refresh_and_redraw();
}

/// Registers `window` to redraw whenever macOS broadcasts
/// `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` with a changed text scale.
#[doc(hidden)] pub fn follow(window: &Arc<Window>) {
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
