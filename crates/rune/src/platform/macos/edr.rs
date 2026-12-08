//! macOS `NSScreen` Extended Dynamic Range (EDR) headroom queries and coalesced notification
//! observer (`NSApplicationDidChangeScreenParametersNotification` +
//! `NSWindowDidChangeScreenNotification`).
//!
//! Queries AppKit directly on the main thread so live EDR headroom works on both native
//! `GpuBackend::Metal` and `GpuBackend::Wgpu` (as well as the macOS CPU renderer) without
//! acquiring a GPU surface lock.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::NSScreen;
use objc2_foundation::NSString;

use crate::EdrHeadroom;
use crate::runtime::Waker;

/// Reads sanitized [`EdrHeadroom`] directly from a live `NSScreen` on the AppKit main thread.
pub(crate) fn screen_edr_headroom(screen: &NSScreen) -> EdrHeadroom {
    // SAFETY: `screen` is a live `NSScreen` on the main thread;
    // `maximumExtendedDynamicRangeColorComponentValue` is available since macOS 10.11 and returns
    // `CGFloat` (`f64` on 64-bit macOS).
    let current: f64 = unsafe { msg_send![screen, maximumExtendedDynamicRangeColorComponentValue] };

    // `maximumPotential...` and `maximumReference...` are macOS 10.15+; guard via
    // `respondsToSelector:` so sending them can never raise an unrecognized-selector exception.
    // SAFETY: `NSScreen` inherits from `NSObject` and implements `respondsToSelector:`.
    let has_potential: bool = unsafe {
        msg_send![
            screen,
            respondsToSelector: sel!(maximumPotentialExtendedDynamicRangeColorComponentValue)
        ]
    };
    let potential: Option<f64> = has_potential.then(|| {
        // SAFETY: `screen` just confirmed it responds to this selector on the main thread.
        let v: f64 = unsafe {
            msg_send![screen, maximumPotentialExtendedDynamicRangeColorComponentValue]
        };
        v
    });

    // SAFETY: `NSScreen` inherits from `NSObject` and implements `respondsToSelector:`.
    let has_reference: bool = unsafe {
        msg_send![
            screen,
            respondsToSelector: sel!(maximumReferenceExtendedDynamicRangeColorComponentValue)
        ]
    };
    let reference: Option<f64> = has_reference.then(|| {
        // SAFETY: `screen` just confirmed it responds to this selector on the main thread.
        let v: f64 = unsafe {
            msg_send![screen, maximumReferenceExtendedDynamicRangeColorComponentValue]
        };
        v
    });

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
    center: &AnyObject,
    name: &str,
    object: *const AnyObject,
    queued: &Arc<AtomicBool>,
    wake: &Waker,
) -> Option<Retained<AnyObject>> {
    let queued_cb = Arc::clone(queued);
    let wake_cb = Arc::clone(wake);
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        if !queued_cb.swap(true, Ordering::AcqRel) {
            wake_cb();
        }
    });
    let ns_name = NSString::from_str(name);
    // SAFETY: `center` is a live `NSNotificationCenter`; `object` is either null or a live
    // `NSWindow`/`NSObject` pointer outliving registration; `addObserverForName:object:queue:usingBlock:`
    // copies the block and returns a retained opaque observer token removed in `Drop`.
    unsafe {
        msg_send![
            center,
            addObserverForName: &*ns_name,
            object: object,
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ]
    }
}

/// Per-window coalesced `NSNotificationCenter` observer for EDR headroom ramps, brightness/preset
/// changes (`NSApplicationDidChangeScreenParametersNotification`), and moves between displays
/// (`NSWindowDidChangeScreenNotification`).
///
/// Burst notifications (macOS emits ~100/s during a ~2.25 s XDR ramp) coalesce through a single
/// atomic flag until the host calls [`Self::clear_queued`]. Unregisters all tokens on [`Drop`].
pub(crate) struct EdrObserver {
    center: Retained<AnyObject>,
    tokens: Vec<Retained<AnyObject>>,
    queued: Arc<AtomicBool>,
}

impl EdrObserver {
    /// Installs screen-parameter and window-screen observers for `window` on the default
    /// `NSNotificationCenter`. Returns `None` off the main thread or if registration fails.
    pub(crate) fn new(window: &winit::window::Window, wake: Waker) -> Option<Self> {
        let _mtm = MainThreadMarker::new()?;
        let cls = AnyClass::get(c"NSNotificationCenter")?;
        // SAFETY: `+[NSNotificationCenter defaultCenter]` returns the live Foundation singleton.
        let center: Retained<AnyObject> = unsafe { msg_send![cls, defaultCenter] };
        let ns_win = super::ns_window(window);
        let window_obj = ns_win
            .as_deref()
            .map_or(std::ptr::null::<AnyObject>(), |w| (w as *const objc2_app_kit::NSWindow).cast());
        // SAFETY: `window_obj` is either null or borrowed from `ns_win` while registering on the
        // main thread; `Win::native` drops `EdrObserver` before the `NSWindow` closes.
        unsafe { Self::from_center(center, window_obj, wake) }
    }

    /// Registers both observers on an explicit `NSNotificationCenter` (used directly by unit tests
    /// without opening a GUI window).
    ///
    /// # Safety
    /// `window_obj` must be null or point to a live Objective-C object valid during registration.
    pub(super) unsafe fn from_center(
        center: Retained<AnyObject>,
        window_obj: *const AnyObject,
        wake: Waker,
    ) -> Option<Self> {
        let queued = Arc::new(AtomicBool::new(false));
        let mut tokens = Vec::with_capacity(2);
        if let Some(token) = add_observer(
            &center,
            "NSApplicationDidChangeScreenParametersNotification",
            std::ptr::null(),
            &queued,
            &wake,
        ) {
            tokens.push(token);
        }
        if !window_obj.is_null()
            && let Some(token) = add_observer(
                &center,
                "NSWindowDidChangeScreenNotification",
                window_obj,
                &queued,
                &wake,
            )
        {
            tokens.push(token);
        }
        if tokens.is_empty() {
            return None;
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
            unsafe {
                let _: () = msg_send![&*self.center, removeObserver: &*token];
            }
        }
    }
}

#[cfg(test)]
#[path = "edr_tests.rs"]
mod tests;
