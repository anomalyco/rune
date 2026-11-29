//! Keeps a macOS window's content area at a requested aspect ratio during live resize.
//!
//! AppKit exposes `NSWindow.contentAspectRatio`, which is mutually exclusive with
//! `NSWindow.contentResizeIncrements`. winit's `WindowDelegate` calls
//! `setContentResizeIncrements:` inside `windowWillStartLiveResize:` and
//! `windowDidEndLiveResize:`, which clears `contentAspectRatio`. Observing
//! `NSWindowWillStartLiveResizeNotification` and `NSWindowDidEndLiveResizeNotification`
//! (registered after winit sets its delegate) restores `contentAspectRatio` immediately after
//! winit runs, before AppKit processes the live-resize drag.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use objc2::msg_send;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSObject, NSSize, NSString};
use winit::window::Window;

/// Per-window macOS content aspect-ratio guard, dropped before the window so its
/// `NSNotificationCenter` observers never outlive the `NSWindow`.
pub(crate) struct AspectRatio {
    ratio: Rc<Cell<Option<(f32, f32)>>>,
    observers: Vec<Retained<NSObject>>,
}

impl AspectRatio {
    /// Attaches aspect-ratio tracking to `window`, applying `initial` when set.
    /// Does zero AppKit work when `initial` is `None`.
    pub(crate) fn new(window: &Window, initial: Option<(f32, f32)>) -> Self {
        let mut this = Self {
            ratio: Rc::new(Cell::new(None)),
            observers: Vec::new(),
        };
        if initial.is_some() {
            this.set(window, initial);
        }
        this
    }

    /// Sets or clears `window`'s content aspect ratio.
    pub(crate) fn set(&mut self, window: &Window, ratio: Option<(f32, f32)>) {
        self.ratio.set(ratio);
        let Some(win) = super::ns_window(window) else { return };
        if ratio.is_some() && self.observers.is_empty() {
            self.install_observers(&win);
        }
        apply_native(&win, ratio);
    }

    fn install_observers(&mut self, window: &Retained<NSWindow>) {
        let Some(center_class) = AnyClass::get(c"NSNotificationCenter") else { return };
        let object: &AnyObject = &**window;
        for name in [
            "NSWindowWillStartLiveResizeNotification",
            "NSWindowDidEndLiveResizeNotification",
        ] {
            let ratio = self.ratio.clone();
            let weak = Weak::from_retained(window);
            let block = block2::RcBlock::new(move |_: *mut AnyObject| {
                drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let (Some(r), Some(win)) = (ratio.get(), weak.load()) {
                        apply_native(&win, Some(r));
                    }
                })));
            });
            // SAFETY: called on the AppKit main thread; `window` is a live `NSWindow` and each
            // returned observer token is removed in `Drop` before the window is destroyed.
            let token: Option<Retained<NSObject>> = unsafe {
                let center: Retained<AnyObject> = msg_send![center_class, defaultCenter];
                let name = NSString::from_str(name);
                msg_send![
                    &*center,
                    addObserverForName: &*name,
                    object: object,
                    queue: std::ptr::null::<AnyObject>(),
                    usingBlock: &*block
                ]
            };
            if let Some(token) = token {
                self.observers.push(token);
            }
        }
    }
}

impl Drop for AspectRatio {
    fn drop(&mut self) {
        if self.observers.is_empty() {
            return;
        }
        let Some(center_class) = AnyClass::get(c"NSNotificationCenter") else { return };
        for token in &self.observers {
            // SAFETY: removes an observer token previously returned by `NSNotificationCenter`.
            unsafe {
                let center: Retained<AnyObject> = msg_send![center_class, defaultCenter];
                let _: () = msg_send![&*center, removeObserver: &**token];
            }
        }
    }
}

fn apply_native(window: &NSWindow, ratio: Option<(f32, f32)>) {
    // SAFETY: called on the AppKit main thread on a live `NSWindow`. Setting
    // `contentResizeIncrements` to (1, 1) clears `contentAspectRatio` per AppKit's docs.
    unsafe {
        match ratio {
            Some((w, h)) => {
                let size = NSSize::new(f64::from(w), f64::from(h));
                let _: () = msg_send![window, setContentAspectRatio: size];
            }
            None => {
                let unit = NSSize::new(1.0, 1.0);
                let _: () = msg_send![window, setContentResizeIncrements: unit];
            }
        }
    }
}
