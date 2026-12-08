//! macOS 14+ ProMotion high-refresh-rate hint policy and `NSView` `CADisplayLink` adapter.
//!
//! When a macOS `CAMetalLayer` presents asynchronously (`presentsWithTransaction = NO`,
//! `displaySyncEnabled = YES`), Core Animation / WindowServer can keep a 120 Hz ProMotion panel
//! locked at 60 Hz (16.67 ms) when frames are driven only by deprecated `CVDisplayLink`, which
//! exposes no `CAFrameRateRange` hint.
//!
//! Attaching a lightweight `CADisplayLink` via `-[NSView displayLinkWithTarget:selector:]`
//! (macOS 14+, runtime-guarded with `respondsToSelector:`) to `NSRunLoop.mainRunLoop` in
//! `NSRunLoopCommonModes` and setting `preferredFrameRateRange` casts a high-refresh vote without
//! touching `CAMetalDisplayLink`, `nextDrawable`, or `maximumDrawableCount`. The link is lazily
//! created only on `> 60 Hz` displays, kept steady while the pacing link is running (`Active` or
//! the ~150 ms `Coasting` tail), paused as soon as the window stops or an effective cap drops the
//! target rate to `<= 60 Hz` (Low Power Mode, thermal pressure, ambient/unfocused caps, or moving
//! to a 60 Hz monitor), and invalidated on drop with a stateless Objective-C target so no retain
//! cycle can form.

use std::time::Duration;

use crate::machine::Effects;

/// Refresh-rate threshold above which a ProMotion `CAFrameRateRange` vote is requested.
///
/// Sits half a hertz above 60 Hz so exact 60 Hz panels, 59.94 Hz NTSC outputs, slight EDID pixel
/// clock drift, and nanosecond integer truncation from `LOW_POWER_FRAME`
/// (`1_000_000_000 / 60 = 16_666_666 ns`, ~`60.0000024 Hz`) all evaluate to `None`.
pub(crate) const HIGH_REFRESH_THRESHOLD_HZ: f64 = 60.5;

/// Default minimum rate in `CAFrameRateRange` for active high-refresh motion on ProMotion panels.
/// Clamped down to `maximum` for displays between 60.5 Hz and 80 Hz (e.g. 72 Hz / 75 Hz) so
/// `minimum <= preferred <= maximum` always holds.
pub(crate) const PROMOTION_MIN_HZ: f32 = 80.0;

/// Defensive upper bound in Hz so extreme finite inputs cannot overflow `f32` to infinity.
pub(crate) const MAX_PROMOTION_HZ: f64 = 1000.0;

/// ABI-compatible layout matching QuartzCore's `CAFrameRateRange` (`{CAFrameRateRange=fff}`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameRateRange {
    pub(crate) minimum: f32,
    pub(crate) maximum: f32,
    pub(crate) preferred: f32,
}

/// Computes the desired ProMotion `CAFrameRateRange` for an effective display refresh rate.
///
/// Returns `None` when idle (`!active`), when `refresh_hz` is non-finite/zero/negative, or when
/// the effective rate is at or below 60 Hz (including 60 Hz displays and Low Power Mode fallback).
pub(crate) fn compute_promotion_range(refresh_hz: f64, active: bool) -> Option<FrameRateRange> {
    if !active || !refresh_hz.is_finite() || refresh_hz <= HIGH_REFRESH_THRESHOLD_HZ {
        return None;
    }
    let max_hz = refresh_hz.min(MAX_PROMOTION_HZ).round() as f32;
    let min_hz = PROMOTION_MIN_HZ.min(max_hz);
    Some(FrameRateRange {
        minimum: min_hz,
        maximum: max_hz,
        preferred: max_hz,
    })
}

/// Resolves the effective target refresh rate (in Hz) by starting from the display's hardware
/// maximum (`screen_max_hz` from `NSScreen.maximumFramesPerSecond` when available, falling back
/// to `hw_period`) and applying the active pacing cap (`cap_period` from Low Power Mode, thermal
/// pressure, `ambient_period`, or `unfocused_period`).
///
/// Using `screen_max_hz` when valid ensures a ProMotion panel that temporarily throttled its
/// `CVDisplayLink` period to 16.67 ms can still vote to ramp back up to 120 Hz, while a window
/// moved onto a 60 Hz external monitor drops its vote immediately.
pub(crate) fn effective_refresh_hz(
    hw_period: Duration,
    cap_period: Option<Duration>,
    screen_max_hz: Option<f64>,
) -> f64 {
    let panel_hz = screen_max_hz
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .unwrap_or_else(|| {
            if hw_period.is_zero() {
                0.0
            } else {
                1.0 / hw_period.as_secs_f64()
            }
        });
    if panel_hz <= 0.0 || !panel_hz.is_finite() {
        return 0.0;
    }
    match cap_period.filter(|p| !p.is_zero()) {
        Some(cap) => panel_hz.min(1.0 / cap.as_secs_f64()),
        None => panel_hz,
    }
}

/// Explicit lifecycle phase of the macOS 14+ ProMotion `CADisplayLink` rate-hint handle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PromotionState {
    /// No `CADisplayLink` exists yet (zero overhead on 60 Hz displays and before first `> 60 Hz`
    /// activity).
    #[default]
    Uninitialized,
    /// Runtime selector check determined the OS lacks macOS 14+ `NSView` `CADisplayLink` or
    /// `setPreferredFrameRateRange:`; never re-probed.
    Unsupported,
    /// A `CADisplayLink` is registered on `NSRunLoop.mainRunLoop` (`NSRunLoopCommonModes`) and
    /// currently paused (`paused = true`), retaining the last applied range to skip redundant
    /// range writes on resume.
    Paused { last_range: Option<FrameRateRange> },
    /// A `CADisplayLink` is unpaused (`paused = false`) casting `range` as its frame-rate vote.
    Active { range: FrameRateRange },
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PromotionEvent {
    /// Reconcile the link with the desired rate range (`None` means paused / no vote).
    Sync(Option<FrameRateRange>),
    /// Host created, registered, configured, and unpaused the `CADisplayLink` with `range`.
    Attached { range: FrameRateRange },
    /// Host discovered the required macOS 14+ Objective-C selector is unavailable.
    MarkUnsupported,
    /// Tear down any live `CADisplayLink` (view changed or `DisplayLink` dropped).
    Invalidate,
}

/// Imperative QuartzCore actions returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PromotionEffect {
    /// Lazily create `NSView.displayLinkWithTarget:selector:`, add to `NSRunLoop.mainRunLoop` in
    /// `NSRunLoopCommonModes`, set `range`, and unpause.
    Create { range: FrameRateRange },
    /// Update `CADisplayLink.preferredFrameRateRange`.
    SetRange(FrameRateRange),
    /// Update `CADisplayLink.paused`.
    SetPaused(bool),
    /// Call `CADisplayLink.invalidate` and release the link and stateless target.
    Invalidate,
}

/// Pure transition for [`PromotionState`].
pub(crate) fn step(state: &mut PromotionState, event: PromotionEvent) -> Effects<PromotionEffect> {
    match (*state, event) {
        (PromotionState::Unsupported, _) => Effects::none(),
        (_, PromotionEvent::MarkUnsupported) => {
            *state = PromotionState::Unsupported;
            Effects::none()
        }
        (PromotionState::Uninitialized, PromotionEvent::Sync(Some(range))) => {
            Effects::one(PromotionEffect::Create { range })
        }
        (PromotionState::Uninitialized, PromotionEvent::Attached { range }) => {
            *state = PromotionState::Active { range };
            Effects::none()
        }
        (PromotionState::Uninitialized, PromotionEvent::Sync(None) | PromotionEvent::Invalidate) => {
            Effects::none()
        }
        (PromotionState::Paused { .. }, PromotionEvent::Sync(None)) => Effects::none(),
        (PromotionState::Paused { last_range }, PromotionEvent::Sync(Some(range))) => {
            *state = PromotionState::Active { range };
            if last_range == Some(range) {
                Effects::one(PromotionEffect::SetPaused(false))
            } else {
                Effects::two(PromotionEffect::SetRange(range), PromotionEffect::SetPaused(false))
            }
        }
        (PromotionState::Active { range: current }, PromotionEvent::Sync(Some(next))) => {
            if current == next {
                Effects::none()
            } else {
                *state = PromotionState::Active { range: next };
                Effects::one(PromotionEffect::SetRange(next))
            }
        }
        (PromotionState::Active { range }, PromotionEvent::Sync(None)) => {
            *state = PromotionState::Paused { last_range: Some(range) };
            Effects::one(PromotionEffect::SetPaused(true))
        }
        (PromotionState::Paused { .. } | PromotionState::Active { .. }, PromotionEvent::Invalidate) => {
            *state = PromotionState::Uninitialized;
            Effects::one(PromotionEffect::Invalidate)
        }
        (PromotionState::Paused { .. } | PromotionState::Active { .. }, PromotionEvent::Attached { .. }) => {
            Effects::none()
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{ClassType, MainThreadMarker, define_class, msg_send, sel};
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSObjectProtocol, NSString};
    use winit::window::Window;

    use super::{FrameRateRange, PromotionEffect, PromotionEvent, PromotionState, step};

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {
        // SAFETY: `NSRunLoopCommonModes` is an immutable, non-null global `NSString * const`
        // exported by Foundation (macOS 10.5+, toll-free bridged to `kCFRunLoopCommonModes`).
        // `CFRunLoop` checks pointer identity rather than string value to recognize the
        // common-modes pseudo-mode; a freshly allocated `NSString` with the same text is treated
        // as an ordinary mode name and never ticks.
        static NSRunLoopCommonModes: &'static NSString;
    }

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    // SAFETY: matches QuartzCore's `CAFrameRateRange` struct encoding (`{CAFrameRateRange=fff}`),
    // with three contiguous `c_float` (`f32`) fields in `(minimum, maximum, preferred)` order.
    unsafe impl Encode for FrameRateRange {
        const ENCODING: Encoding =
            Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
    }

    define_class!(
        /// Stateless no-op `CADisplayLink` callback target holding zero back-references so
        /// `CADisplayLink`'s strong retain on its target can never form a retain cycle.
        #[unsafe(super(NSObject))]
        #[name = "RuneMacPromotionTarget"]
        struct PromotionTarget;

        impl PromotionTarget {
            #[unsafe(method(onDisplayLink:))]
            fn on_display_link(&self, _link: *mut AnyObject) {}
        }
    );

    impl PromotionTarget {
        fn new() -> Retained<Self> {
            // SAFETY: `PromotionTarget` inherits directly from `NSObject` with no ivars; `+new`
            // allocates and initializes a fresh +1 retained instance.
            unsafe { msg_send![Self::class(), new] }
        }
    }

    /// Reads `NSScreen.maximumFramesPerSecond` (macOS 12+) for `window`'s current screen.
    pub(crate) fn screen_max_refresh_hz(window: &Window) -> Option<f64> {
        let screen = crate::platform::macos::ns_window(window)?.screen()?;
        if !screen.respondsToSelector(sel!(maximumFramesPerSecond)) {
            return None;
        }
        let fps = screen.maximumFramesPerSecond();
        (fps > 0).then_some(fps as f64)
    }

    /// Owns an optional, lazily allocated `NSView` `CADisplayLink` that casts a macOS 14+
    /// ProMotion `preferredFrameRateRange` vote alongside `CVDisplayLink`.
    #[derive(Default)]
    pub(crate) struct PromotionHint {
        state: PromotionState,
        view: Option<Weak<NSView>>,
        view_ptr: usize,
        link: Option<Retained<AnyObject>>,
        _target: Option<Retained<PromotionTarget>>,
    }

    impl PromotionHint {
        pub(crate) fn new(window: &Window) -> Self {
            let mut hint = Self::default();
            hint.set_view(window);
            hint
        }

        /// Re-binds the weak `NSView` pointer; if the window's content view ever changes,
        /// invalidates the old `CADisplayLink` so the next active `sync` attaches to the new view.
        pub(crate) fn set_view(&mut self, window: &Window) {
            let Some(view) = crate::platform::macos::content_view(window) else {
                if self.view_ptr != 0 {
                    self.invalidate();
                    self.view = None;
                    self.view_ptr = 0;
                }
                return;
            };
            let ptr = Retained::as_ptr(&view) as usize;
            let same_live = ptr == self.view_ptr
                && self
                    .view
                    .as_ref()
                    .and_then(Weak::load)
                    .is_some_and(|prev| Retained::as_ptr(&prev) as usize == ptr);
            if !same_live {
                self.invalidate();
                self.view = Some(Weak::from_retained(&view));
                self.view_ptr = ptr;
            }
        }

        /// Reconciles the native `CADisplayLink` with `desired`, emitting zero Objective-C calls
        /// when the state is unchanged (including every frame on 60 Hz displays and macOS < 14).
        pub(crate) fn sync(&mut self, desired: Option<FrameRateRange>) {
            for effect in step(&mut self.state, PromotionEvent::Sync(desired)) {
                match effect {
                    PromotionEffect::Create { range } => {
                        if let Some(follow_up) = self.create_link(range) {
                            let effects = step(&mut self.state, follow_up);
                            debug_assert!(effects.is_empty());
                        }
                    }
                    PromotionEffect::SetRange(range) => {
                        if let Some(link) = &self.link {
                            // SAFETY: `link` is a live `CADisplayLink` verified to respond to
                            // `setPreferredFrameRateRange:` when created on the main thread.
                            unsafe {
                                let _: () = msg_send![&**link, setPreferredFrameRateRange: range];
                            }
                        }
                    }
                    PromotionEffect::SetPaused(paused) => {
                        if let Some(link) = &self.link {
                            // SAFETY: `CADisplayLink.paused` is a standard main-thread boolean
                            // property.
                            unsafe {
                                let _: () = msg_send![&**link, setPaused: paused];
                            }
                        }
                    }
                    PromotionEffect::Invalidate => self.detach_link(),
                }
            }
        }

        /// Detaches the `CADisplayLink` from `NSRunLoop.mainRunLoop` and drops its target.
        pub(crate) fn invalidate(&mut self) {
            for effect in step(&mut self.state, PromotionEvent::Invalidate) {
                if effect == PromotionEffect::Invalidate {
                    self.detach_link();
                }
            }
        }

        fn detach_link(&mut self) {
            if let Some(link) = self.link.take() {
                // SAFETY: invalidating removes `CADisplayLink` from `NSRunLoop.mainRunLoop` and
                // releases its strong retain on `RuneMacPromotionTarget`.
                unsafe {
                    let _: () = msg_send![&*link, invalidate];
                }
            }
            self._target = None;
        }

        fn create_link(&mut self, range: FrameRateRange) -> Option<PromotionEvent> {
            MainThreadMarker::new()?;
            let view = self.view.as_ref().and_then(Weak::load)?;
            if !view.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
                return Some(PromotionEvent::MarkUnsupported);
            }
            let target = PromotionTarget::new();
            // SAFETY: verified main thread above and guarded with `respondsToSelector:` for
            // macOS 14+ `-[NSView displayLinkWithTarget:selector:]`; `target` implements
            // `onDisplayLink:` and the selector returns an autoreleased `CADisplayLink`.
            let link: Option<Retained<AnyObject>> = unsafe {
                msg_send![&*view, displayLinkWithTarget: &*target, selector: sel!(onDisplayLink:)]
            };
            let link = link?;
            // SAFETY: `link` is a live `CADisplayLink` on the main thread; guard
            // `setPreferredFrameRateRange:` with `respondsToSelector:` before sending.
            let has_range: bool = unsafe {
                msg_send![&*link, respondsToSelector: sel!(setPreferredFrameRateRange:)]
            };
            if !has_range {
                // SAFETY: `link` is a freshly created `CADisplayLink` on the main thread.
                unsafe {
                    let _: () = msg_send![&*link, invalidate];
                }
                return Some(PromotionEvent::MarkUnsupported);
            }
            let Some(rl_cls) = AnyClass::get(c"NSRunLoop") else {
                // SAFETY: `link` is a freshly created `CADisplayLink` on the main thread.
                unsafe {
                    let _: () = msg_send![&*link, invalidate];
                }
                return None;
            };
            // SAFETY: `+[NSRunLoop mainRunLoop]` is a standard Foundation getter on the main thread.
            let run_loop: *mut AnyObject = unsafe { msg_send![rl_cls, mainRunLoop] };
            if run_loop.is_null() {
                // SAFETY: `link` is a freshly created `CADisplayLink` on the main thread.
                unsafe {
                    let _: () = msg_send![&*link, invalidate];
                }
                return None;
            }
            // SAFETY: `link` and `run_loop` are live main-thread Objective-C objects;
            // `NSRunLoopCommonModes` is the linked Foundation extern static whose pointer identity
            // `CFRunLoop` requires; `range` is an ABI-compatible `CAFrameRateRange` and
            // `setPreferredFrameRateRange:` passed `respondsToSelector:` above.
            unsafe {
                let _: () = msg_send![&*link, setPaused: true];
                let _: () = msg_send![&*link, addToRunLoop: run_loop, forMode: NSRunLoopCommonModes];
                let _: () = msg_send![&*link, setPreferredFrameRateRange: range];
                let _: () = msg_send![&*link, setPaused: false];
            }
            self.link = Some(link);
            self._target = Some(target);
            Some(PromotionEvent::Attached { range })
        }
    }

    impl Drop for PromotionHint {
        fn drop(&mut self) {
            self.invalidate();
            self.detach_link();
        }
    }

    #[cfg(test)]
    pub(super) fn smoke_test_target() -> bool {
        let target = PromotionTarget::new();
        // SAFETY: `respondsToSelector:` and `onDisplayLink:` are standard Objective-C sends on
        // the freshly allocated `RuneMacPromotionTarget` instance.
        unsafe {
            let responds: bool = msg_send![&*target, respondsToSelector: sel!(onDisplayLink:)];
            if responds {
                let nil: *mut AnyObject = std::ptr::null_mut();
                let _: () = msg_send![&*target, onDisplayLink: nil];
            }
            responds
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{PromotionHint, screen_max_refresh_hz};

#[cfg(test)]
#[path = "promotion_tests.rs"]
mod tests;
