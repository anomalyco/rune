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
use std::ptr::NonNull;
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSWindow, NSWindowDidEndLiveResizeNotification, NSWindowWillStartLiveResizeNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSSize};
use winit::window::Window;

/// Per-window macOS content aspect-ratio guard, dropped before the window so its
/// `NSNotificationCenter` observers never outlive the `NSWindow`.
pub(crate) struct AspectRatio {
    ratio: Rc<Cell<Option<(f32, f32)>>>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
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
        let center = NSNotificationCenter::defaultCenter();
        let object: &AnyObject = window;
        // SAFETY: AppKit exports immutable, process-lifetime notification names.
        let names = unsafe {
            [NSWindowWillStartLiveResizeNotification, NSWindowDidEndLiveResizeNotification]
        };
        for name in names {
            let ratio = self.ratio.clone();
            let weak = Weak::from_retained(window);
            let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| {
                drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let (Some(r), Some(win)) = (ratio.get(), weak.load()) {
                        apply_native(&win, Some(r));
                    }
                })));
            });
            // SAFETY: AppKit posts live-resize notifications synchronously on the main thread;
            // `object` is a live `NSWindow` and each token is removed in `Drop` before close.
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    Some(object),
                    None,
                    &block,
                )
            };
            self.observers.push(token);
        }
    }
}

impl Drop for AspectRatio {
    fn drop(&mut self) {
        if self.observers.is_empty() {
            return;
        }
        let center = NSNotificationCenter::defaultCenter();
        for token in &self.observers {
            // SAFETY: removes an observer token previously returned by `NSNotificationCenter`.
            unsafe { center.removeObserver((**token).as_ref()) };
        }
    }
}

fn apply_native(window: &NSWindow, ratio: Option<(f32, f32)>) {
    // Setting `contentResizeIncrements` to (1, 1) clears `contentAspectRatio` per AppKit's docs.
    match ratio {
        Some((w, h)) => window.setContentAspectRatio(NSSize::new(f64::from(w), f64::from(h))),
        None => window.setContentResizeIncrements(NSSize::new(1.0, 1.0)),
    }
}
