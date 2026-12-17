//! macOS `NSScreen` Extended Dynamic Range (EDR) headroom queries and coalesced notification
//! observer (`NSApplicationDidChangeScreenParametersNotification` +
//! `NSWindowDidChangeScreenNotification`).
//!
//! Queries AppKit directly on the main thread so live EDR headroom works on both native
//! `GpuBackend::Metal` and `GpuBackend::Wgpu` (as well as the macOS CPU renderer) without
//! acquiring a GPU surface lock.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSScreen,
    NSWindowDidChangeScreenNotification,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool};

use crate::EdrHeadroom;
use crate::runtime::Waker;

/// Reads sanitized [`EdrHeadroom`] directly from a live `NSScreen` on the AppKit main thread.
#[doc(hidden)] pub fn screen_edr_headroom(screen: &NSScreen) -> EdrHeadroom {
    let current = screen.maximum_edr_color_component_value();
    let potential = screen.maximum_potential_edr_color_component_value();
    let reference = screen.maximum_reference_edr_color_component_value();
    EdrHeadroom::from_raw_apple(current, potential, reference)
}

/// Reads the [`EdrHeadroom`] of the `NSScreen` currently hosting `window`, or `None` when called
/// off the main thread or while `window` has no hosting screen (e.g. off-screen).
#[doc(hidden)] pub fn window_edr_headroom(window: &winit::window::Window) -> Option<EdrHeadroom> {
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        let ns_win = super::geometry::rune_ns_window(window)?;
        let screen = ns_win.screen()?;
        Some(screen_edr_headroom(&screen))
    })
}

/// Reads the [`EdrHeadroom`] of `NSScreen.mainScreen` (falling back to the first entry of
/// `NSScreen.screens`), or `None` off the main thread or when no screen is attached.
#[doc(hidden)] pub fn main_screen_edr_headroom() -> Option<EdrHeadroom> {
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        // SAFETY: Main thread verified via `NSThread::is_main_thread` above.
        let screen = unsafe { NSScreen::main_screen() }.or_else(|| {
            // SAFETY: Main thread verified above; elements of `NSScreen.screens` are `NSScreen` instances.
            unsafe {
                NSScreen::screens()
                    .object_at_index(0)
                    .map(|obj| obj.cast::<NSScreen>())
            }
        })?;
        Some(screen_edr_headroom(&screen))
    })
}

fn add_observer(
    center: &NSNotificationCenter,
    name: &NSString,
    object: Option<&AnyObject>,
    queued: &Arc<AtomicBool>,
    wake: &Waker,
) -> Retained<AnyObject> {
    let queued_cb = Arc::clone(queued);
    let wake_cb = Arc::clone(wake);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if !queued_cb.swap(true, Ordering::AcqRel) {
            wake_cb();
        }
    });
    autoreleasepool(|| {
        // SAFETY: `object` is `None` or a live Objective-C object valid during registration; `block`
        // captures only `Send + Sync` `Arc` handles; the returned token is retained and removed in `Drop`.
        unsafe { center.add_observer_for_name(Some(name), object, None, &block) }
    })
}

/// Per-window coalesced `NSNotificationCenter` observer for EDR headroom ramps, brightness/preset
/// changes (`NSApplicationDidChangeScreenParametersNotification`), and moves between displays
/// (`NSWindowDidChangeScreenNotification`).
///
/// Burst notifications (macOS emits ~100/s during a ~2.25 s XDR ramp) coalesce through a single
/// atomic flag until the host calls [`Self::clear_queued`]. Unregisters all tokens on [`Drop`].
#[doc(hidden)] pub struct EdrObserver {
    #[doc(hidden)] pub center: Retained<NSNotificationCenter>,
    #[doc(hidden)] pub tokens: Vec<Retained<AnyObject>>,
    #[doc(hidden)] pub queued: Arc<AtomicBool>,
}

impl EdrObserver {
    /// Installs screen-parameter and window-screen observers for `window` on the default
    /// `NSNotificationCenter`. Returns `None` off the main thread.
    #[doc(hidden)] pub fn new(window: &winit::window::Window, wake: Waker) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let center = NSNotificationCenter::default_center();
        let ns_win = super::geometry::rune_ns_window(window);
        let window_obj = ns_win.as_deref().map(rune_objc::app_kit::NSWindow::as_any_object);
        Self::from_center(center, window_obj, wake)
    }

    /// Registers both observers on an explicit `NSNotificationCenter` (used directly by unit tests
    /// without opening a GUI window).
    #[doc(hidden)] pub fn from_center(
        center: Retained<NSNotificationCenter>,
        window_obj: Option<&AnyObject>,
        wake: Waker,
    ) -> Option<Self> {
        let queued = Arc::new(AtomicBool::new(false));
        let mut tokens = Vec::with_capacity(2);
        // SAFETY: AppKit exports immutable, process-lifetime `NSString *` notification names.
        let (screen_params, window_screen) = unsafe {
            (
                NSString::retain_ptr(NSApplicationDidChangeScreenParametersNotification),
                NSString::retain_ptr(NSWindowDidChangeScreenNotification),
            )
        };
        if let Some(screen_params) = &screen_params {
            tokens.push(add_observer(&center, screen_params, None, &queued, &wake));
        }
        if window_obj.is_some()
            && let Some(window_screen) = &window_screen
        {
            tokens.push(add_observer(&center, window_screen, window_obj, &queued, &wake));
        }
        Some(Self { center, tokens, queued })
    }

    /// Clears the coalescing latch before sampling headroom so any notification arriving during or
    /// after the sample queues a follow-up wake.
    #[inline]
    #[doc(hidden)] pub fn clear_queued(&self) {
        self.queued.store(false, Ordering::Release);
    }
}

impl Drop for EdrObserver {
    fn drop(&mut self) {
        for token in self.tokens.drain(..) {
            self.center.remove_observer(&token);
        }
    }
}
