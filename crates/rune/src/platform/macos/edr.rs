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

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSScreen,
    NSWindowDidChangeScreenNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSNotificationName, NSObjectProtocol,
};

use crate::EdrHeadroom;
use crate::runtime::Waker;

/// Reads sanitized [`EdrHeadroom`] directly from a live `NSScreen` on the AppKit main thread.
pub(crate) fn screen_edr_headroom(screen: &NSScreen) -> EdrHeadroom {
    let current = screen.maximumExtendedDynamicRangeColorComponentValue();
    // `maximumPotential...` and `maximumReference...` are macOS 10.15+; guard via
    // `respondsToSelector:` so sending them can never raise an unrecognized-selector exception.
    let potential = screen
        .respondsToSelector(sel!(maximumPotentialExtendedDynamicRangeColorComponentValue))
        .then(|| screen.maximumPotentialExtendedDynamicRangeColorComponentValue());
    let reference = screen
        .respondsToSelector(sel!(maximumReferenceExtendedDynamicRangeColorComponentValue))
        .then(|| screen.maximumReferenceExtendedDynamicRangeColorComponentValue());
    EdrHeadroom::from_raw_apple(current, potential, reference)
}

/// Reads the [`EdrHeadroom`] of the `NSScreen` currently hosting `window`, or `None` when called
/// off the main thread or while `window` has no hosting screen (e.g. off-screen).
pub(crate) fn window_edr_headroom(window: &winit::window::Window) -> Option<EdrHeadroom> {
    let _mtm = MainThreadMarker::new()?;
    let ns_win = super::ns_window(window)?;
    let screen = ns_win.screen()?;
    Some(screen_edr_headroom(&screen))
}

/// Reads the [`EdrHeadroom`] of `NSScreen.mainScreen` (falling back to the first entry of
/// `NSScreen.screens`), or `None` off the main thread or when no screen is attached.
pub(crate) fn main_screen_edr_headroom() -> Option<EdrHeadroom> {
    let mtm = MainThreadMarker::new()?;
    let screen = NSScreen::mainScreen(mtm).or_else(|| NSScreen::screens(mtm).iter().next())?;
    Some(screen_edr_headroom(&screen))
}

fn add_observer(
    center: &NSNotificationCenter,
    name: &NSNotificationName,
    object: Option<&AnyObject>,
    queued: &Arc<AtomicBool>,
    wake: &Waker,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let queued_cb = Arc::clone(queued);
    let wake_cb = Arc::clone(wake);
    let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| {
        if !queued_cb.swap(true, Ordering::AcqRel) {
            wake_cb();
        }
    });
    // SAFETY: `object` is `None` or a live Objective-C object valid during registration; `block`
    // captures only `Send + Sync` `Arc` handles; the returned token is removed in `Drop`.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), object, None, &block) }
}

/// Per-window coalesced `NSNotificationCenter` observer for EDR headroom ramps, brightness/preset
/// changes (`NSApplicationDidChangeScreenParametersNotification`), and moves between displays
/// (`NSWindowDidChangeScreenNotification`).
///
/// Burst notifications (macOS emits ~100/s during a ~2.25 s XDR ramp) coalesce through a single
/// atomic flag until the host calls [`Self::clear_queued`]. Unregisters all tokens on [`Drop`].
pub(crate) struct EdrObserver {
    center: Retained<NSNotificationCenter>,
    tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    queued: Arc<AtomicBool>,
}

impl EdrObserver {
    /// Installs screen-parameter and window-screen observers for `window` on the default
    /// `NSNotificationCenter`. Returns `None` off the main thread.
    pub(crate) fn new(window: &winit::window::Window, wake: Waker) -> Option<Self> {
        let _mtm = MainThreadMarker::new()?;
        let center = NSNotificationCenter::defaultCenter();
        let ns_win = super::ns_window(window);
        let window_obj: Option<&AnyObject> = ns_win.as_deref().map(|w| {
            let obj: &AnyObject = w;
            obj
        });
        Self::from_center(center, window_obj, wake)
    }

    /// Registers both observers on an explicit `NSNotificationCenter` (used directly by unit tests
    /// without opening a GUI window).
    pub(super) fn from_center(
        center: Retained<NSNotificationCenter>,
        window_obj: Option<&AnyObject>,
        wake: Waker,
    ) -> Option<Self> {
        let queued = Arc::new(AtomicBool::new(false));
        let mut tokens = Vec::with_capacity(2);
        // SAFETY: AppKit exports immutable, process-lifetime notification names.
        let (screen_params, window_screen) = unsafe {
            (
                NSApplicationDidChangeScreenParametersNotification,
                NSWindowDidChangeScreenNotification,
            )
        };
        tokens.push(add_observer(&center, screen_params, None, &queued, &wake));
        if window_obj.is_some() {
            tokens.push(add_observer(&center, window_screen, window_obj, &queued, &wake));
        }
        Some(Self { center, tokens, queued })
    }

    /// Clears the coalescing latch before sampling headroom so any notification arriving during or
    /// after the sample queues a follow-up wake.
    #[inline]
    pub(crate) fn clear_queued(&self) {
        self.queued.store(false, Ordering::Release);
    }
}

impl Drop for EdrObserver {
    fn drop(&mut self) {
        for token in self.tokens.drain(..) {
            // SAFETY: each `token` was returned by `self.center`'s
            // `addObserverForName:object:queue:usingBlock:` and is removed exactly once here.
            unsafe { self.center.removeObserver((*token).as_ref()) };
        }
    }
}

#[cfg(test)]
#[path = "edr_tests.rs"]
mod tests;
