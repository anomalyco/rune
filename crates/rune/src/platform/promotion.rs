//! macOS 14+ unified `NSView` `CADisplayLink` adapter and ProMotion `CAFrameRateRange` policy.
//!
//! On macOS 14+ (runtime-checked via `-[NSView respondsToSelector:@selector(displayLinkWithTarget:selector:)]`),
//! [`CaDisplayLink`] attaches a single `CADisplayLink` on `NSRunLoop.mainRunLoop` in
//! `NSRunLoopCommonModes` to drive BOTH frame pacing (via `timestamp` / `targetTimestamp` /
//! `duration` on the `CACurrentMediaTime` clock) AND ProMotion `preferredFrameRateRange` votes,
//! eliminating the background `CVDisplayLink` thread and duplicate second link on 120 Hz panels.
//!
//! When an active unified link's effective rate drops to `<= 60.5 Hz` (60 Hz panels, Low Power
//! Mode, thermal pressure, or ambient/unfocused caps), `preferredFrameRateRange` resets to
//! `CAFrameRateRangeDefault` (`{0, 0, 0}`) while the link stays unpaused to pace frames; pausing
//! (`paused = true`) stops ticks and votes at rest, and `invalidate()` detaches from the run loop
//! and releases `CADisplayLink`'s strong retain on its target so no retain cycle can form.
//!
//! On macOS 12–13 (or headless views without `NSView`), `DisplayLink` falls back to
//! `CVDisplayLink` paired with [`PromotionHint`].

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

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

impl FrameRateRange {
    /// Matches QuartzCore's `CAFrameRateRangeDefault` (`{0.0, 0.0, 0.0}`), instructing Core
    /// Animation to use the system default rate with no high-refresh ProMotion vote.
    pub(crate) const DEFAULT: Self = Self { minimum: 0.0, maximum: 0.0, preferred: 0.0 };
}

/// Resolves an optional high-refresh ProMotion vote into the concrete `CAFrameRateRange` applied
/// to a unified `CADisplayLink`: `Some(range)` votes that ProMotion range, while `None` resets to
/// [`FrameRateRange::DEFAULT`] so 60 Hz panels, Low Power Mode, thermal pressure, and ambient or
/// unfocused caps release any prior high-refresh vote without pausing frame pacing.
pub(crate) fn resolved_frame_rate_range(desired: Option<FrameRateRange>) -> FrameRateRange {
    desired.unwrap_or(FrameRateRange::DEFAULT)
}

/// Converts a positive finite refresh rate in Hz into a non-zero frame period in nanoseconds.
pub(crate) fn hz_period_ns(hz: f64) -> Option<u64> {
    if !hz.is_finite() || hz <= 0.0 { return None; }
    let period = Duration::try_from_secs_f64(1.0 / hz).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

/// Computes a display refresh period in nanoseconds from `CADisplayLink` `CFTimeInterval`
/// properties (`duration`, falling back to `target_timestamp - timestamp`).
///
/// Prefers `duration` so a single dropped/stalled frame stretching `target_timestamp - timestamp`
/// does not corrupt `DisplayLinkCore`'s hardware refresh period, and rejects non-finite, zero,
/// negative, or `> 1.0 s` readings.
pub(crate) fn ca_period_ns(timestamp: f64, target_timestamp: f64, duration: f64) -> Option<u64> {
    let secs = if duration.is_finite() && duration > 0.0 && duration <= 1.0 {
        duration
    } else if timestamp.is_finite()
        && timestamp > 0.0
        && target_timestamp.is_finite()
        && target_timestamp > timestamp
    {
        let delta = target_timestamp - timestamp;
        if delta.is_finite() && delta > 0.0 && delta <= 1.0 { delta } else { return None }
    } else {
        return None;
    };
    let period = Duration::try_from_secs_f64(secs).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

/// Resolves the upcoming presentation timestamp in `CACurrentMediaTime` seconds (`CFTimeInterval`)
/// from a `CADisplayLink` callback, preferring `target_timestamp`, falling back to
/// `timestamp + duration`, and finally `media_now + fallback_period_ns`.
pub(crate) fn resolve_ca_target_secs(
    target_timestamp: f64,
    timestamp: f64,
    duration: f64,
    media_now: f64,
    fallback_period_ns: u64,
) -> f64 {
    if target_timestamp.is_finite() && target_timestamp > 0.0 {
        return target_timestamp;
    }
    if timestamp.is_finite() && timestamp > 0.0 && duration.is_finite() && duration > 0.0 {
        let sum = timestamp + duration;
        if sum.is_finite() && sum > 0.0 {
            return sum;
        }
    }
    if media_now.is_finite() && media_now > 0.0 {
        let fallback = media_now + (fallback_period_ns as f64 * 1e-9);
        if fallback.is_finite() && fallback > 0.0 {
            return fallback;
        }
    }
    0.0
}

/// Converts a `CADisplayLink` target timestamp (`media_target`, in `CACurrentMediaTime` seconds)
/// into a monotonic [`Instant`] anchored at `(now, media_now)`.
pub(crate) fn media_target_time(now: Instant, media_now: f64, media_target: f64) -> Instant {
    if !media_now.is_finite() || !media_target.is_finite() {
        return now;
    }
    let Ok(delta) = Duration::try_from_secs_f64((media_target - media_now).abs()) else {
        return now;
    };
    if media_target >= media_now {
        now.checked_add(delta).unwrap_or(now)
    } else {
        now.checked_sub(delta).unwrap_or(now)
    }
}

/// Elapsed time since a `CADisplayLink` callback fired at `media_fired` (`CACurrentMediaTime`
/// seconds), clamped to `Duration::ZERO` on missing/skewed timestamps.
pub(crate) fn media_tick_age(media_now: f64, media_fired: f64) -> Duration {
    if media_fired > 0.0
        && media_fired.is_finite()
        && media_now.is_finite()
        && media_now >= media_fired
    {
        Duration::try_from_secs_f64(media_now - media_fired).unwrap_or(Duration::ZERO)
    } else {
        Duration::ZERO
    }
}

/// Pure deduplication and lifecycle tracker for a unified macOS 14+ `CADisplayLink`.
///
/// Starts paused with [`FrameRateRange::DEFAULT`] so 60 Hz panels emit zero
/// `setPreferredFrameRateRange:` writes, active 120 Hz ProMotion streams emit only on real range
/// changes, and post-invalidation calls are strict no-ops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CaLinkState {
    paused: bool,
    supports_range: bool,
    applied_range: FrameRateRange,
    invalidated: bool,
}

impl CaLinkState {
    pub(crate) const fn new(supports_range: bool) -> Self {
        Self {
            paused: true,
            supports_range,
            applied_range: FrameRateRange::DEFAULT,
            invalidated: false,
        }
    }

    /// Returns `Some(range)` iff `setPreferredFrameRateRange:` should be sent to `CADisplayLink`.
    pub(crate) fn set_desired_range(
        &mut self,
        desired: Option<FrameRateRange>,
    ) -> Option<FrameRateRange> {
        if self.invalidated || !self.supports_range {
            return None;
        }
        let next = resolved_frame_rate_range(desired);
        if next != self.applied_range {
            self.applied_range = next;
            Some(next)
        } else {
            None
        }
    }

    /// Returns `true` iff `setPaused:` should be sent to `CADisplayLink`.
    pub(crate) fn set_paused(&mut self, paused: bool) -> bool {
        if self.invalidated || self.paused == paused { return false; }
        self.paused = paused;
        true
    }

    /// Marks the link invalidated; returns `true` once on the live -> invalidated transition.
    pub(crate) fn invalidate(&mut self) -> bool {
        if self.invalidated { return false; }
        self.invalidated = true;
        self.paused = true;
        true
    }

    #[cfg(test)]
    pub(crate) const fn is_paused(&self) -> bool { self.paused }

    #[cfg(test)]
    pub(crate) const fn is_invalidated(&self) -> bool { self.invalidated }

    #[cfg(test)]
    pub(crate) const fn applied_range(&self) -> FrameRateRange { self.applied_range }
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSObjectProtocol, NSString};
    use winit::window::Window;

    use super::{
        CaLinkState, FrameRateRange, PromotionEffect, PromotionEvent, PromotionState, step,
    };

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
    unsafe extern "C" {
        fn CACurrentMediaTime() -> f64;
    }

    /// Reads QuartzCore's monotonic media clock (`CACurrentMediaTime()`, in seconds), the exact
    /// clock domain of `CADisplayLink.timestamp` and `CADisplayLink.targetTimestamp`.
    #[inline]
    pub(crate) fn current_media_time() -> f64 {
        // SAFETY: `CACurrentMediaTime` is a thread-safe QuartzCore C function with no preconditions.
        unsafe { CACurrentMediaTime() }
    }

    fn add_link_to_main_run_loop(link: &AnyObject) -> bool {
        let Some(rl_cls) = AnyClass::get(c"NSRunLoop") else { return false };
        // SAFETY: `+[NSRunLoop mainRunLoop]` is a Foundation getter on the main thread;
        // `NSRunLoopCommonModes` is the linked Foundation extern static whose pointer identity
        // `CFRunLoop` requires.
        unsafe {
            let run_loop: *mut AnyObject = msg_send![rl_cls, mainRunLoop];
            if run_loop.is_null() { return false; }
            let _: () = msg_send![link, addToRunLoop: run_loop, forMode: NSRunLoopCommonModes];
        }
        true
    }

    fn invalidate_raw_link(link: &AnyObject) {
        // SAFETY: invalidating detaches `CADisplayLink` from `NSRunLoop.mainRunLoop` and breaks
        // its strong retain on its target.
        unsafe { let _: () = msg_send![link, invalidate]; }
    }

    type CaTickFn = Box<dyn Fn(f64, f64, f64) + Send + Sync>;

    struct CaTargetIvars {
        alive: Arc<AtomicBool>,
        on_tick: CaTickFn,
    }

    define_class!(
        /// Main-run-loop `CADisplayLink` target holding only an atomic `alive` gate and lock-free
        /// tick callback (zero references to `NSView`, `NSWindow`, `CADisplayLink`, or
        /// `DisplayLink`) so `CADisplayLink`'s strong retain on its target cannot form a retain
        /// cycle and callbacks remain strictly lock-free with no re-entrant borrows.
        #[unsafe(super(NSObject))]
        #[name = "RuneMacDisplayLinkTarget"]
        #[ivars = CaTargetIvars]
        struct CaDisplayLinkTarget;

        impl CaDisplayLinkTarget {
            #[unsafe(method(onDisplayLink:))]
            fn on_display_link(&self, link: *mut AnyObject) {
                if !self.ivars().alive.load(Ordering::Acquire) {
                    return;
                }
                let (timestamp, target_timestamp, duration) = if link.is_null() {
                    (0.0, 0.0, 0.0)
                } else {
                    // SAFETY: `CADisplayLink` passes a live `CADisplayLink *` on the main thread;
                    // `timestamp`, `targetTimestamp`, and `duration` are `CFTimeInterval` (`f64`)
                    // readonly properties on macOS 14+ QuartzCore `CADisplayLink`.
                    unsafe {
                        let timestamp: f64 = msg_send![&*link, timestamp];
                        let target_timestamp: f64 = msg_send![&*link, targetTimestamp];
                        let duration: f64 = msg_send![&*link, duration];
                        (timestamp, target_timestamp, duration)
                    }
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (self.ivars().on_tick)(timestamp, target_timestamp, duration);
                }))
                .is_err()
                {
                    eprintln!("rune: CADisplayLink callback panicked");
                }
            }
        }
    );

    impl CaDisplayLinkTarget {
        fn new(alive: Arc<AtomicBool>, on_tick: CaTickFn) -> Retained<Self> {
            let this = Self::alloc().set_ivars(CaTargetIvars { alive, on_tick });
            // SAFETY: `NSObject`'s `-init` initializes a freshly allocated instance whose ivars
            // were just populated with `set_ivars`.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// Unified macOS 14+ `NSView` `CADisplayLink` driving BOTH main-run-loop frame pacing AND
    /// `CAFrameRateRange` ProMotion voting without creating a background `CVDisplayLink` thread.
    pub(crate) struct CaDisplayLink {
        view: Option<Weak<NSView>>,
        view_ptr: usize,
        link: Option<Retained<AnyObject>>,
        _target: Option<Retained<CaDisplayLinkTarget>>,
        alive: Arc<AtomicBool>,
        state: CaLinkState,
    }

    impl CaDisplayLink {
        /// Probes macOS 14+ `-[NSView displayLinkWithTarget:selector:]` on `window`'s content view
        /// and registers a paused `CADisplayLink` on `NSRunLoop.mainRunLoop` in
        /// `NSRunLoopCommonModes`. Returns `None` on macOS < 14, off the main thread, when no
        /// `NSView` exists, or if AppKit/Foundation cannot attach the link so `DisplayLink` falls
        /// back cleanly to `CVDisplayLink`.
        pub(crate) fn new(
            window: &Window,
            on_tick: impl Fn(f64, f64, f64) + Send + Sync + 'static,
        ) -> Option<Self> {
            MainThreadMarker::new()?;
            let view = crate::platform::macos::content_view(window)?;
            if !view.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
                return None;
            }
            let view_ptr = Retained::as_ptr(&view) as usize;
            let weak_view = Weak::from_retained(&view);
            let view_obj: &AnyObject = &view;
            // SAFETY: `view` is a live main-thread `NSView` verified to respond to
            // `displayLinkWithTarget:selector:` above.
            let mut ca = unsafe { Self::attach_to_object(view_obj, Some(weak_view), view_ptr, on_tick)? };
            if !ca.add_to_main_run_loop() {
                ca.invalidate();
                return None;
            }
            Some(ca)
        }

        /// Creates a paused `CADisplayLink` from any Objective-C object responding to
        /// `displayLinkWithTarget:selector:` (`NSView` in production; mock view in tests).
        ///
        /// # Safety
        /// `view_obj` must be a live Objective-C object safe to message on the current thread.
        pub(super) unsafe fn attach_to_object(
            view_obj: &AnyObject,
            view: Option<Weak<NSView>>,
            view_ptr: usize,
            on_tick: impl Fn(f64, f64, f64) + Send + Sync + 'static,
        ) -> Option<Self> {
            // SAFETY: caller guarantees `view_obj` is a live Objective-C object.
            let responds: bool = unsafe {
                msg_send![view_obj, respondsToSelector: sel!(displayLinkWithTarget:selector:)]
            };
            if !responds {
                return None;
            }
            let alive = Arc::new(AtomicBool::new(true));
            let target = CaDisplayLinkTarget::new(Arc::clone(&alive), Box::new(on_tick));
            // SAFETY: `view_obj` answered `respondsToSelector:` for
            // `displayLinkWithTarget:selector:`; `target` implements `onDisplayLink:` and the
            // selector returns an autoreleased `CADisplayLink`.
            let link: Option<Retained<AnyObject>> = unsafe {
                msg_send![view_obj, displayLinkWithTarget: &*target, selector: sel!(onDisplayLink:)]
            };
            let link = link?;
            // SAFETY: `link` is a live `CADisplayLink`; probe `setPreferredFrameRateRange:` with
            // `respondsToSelector:` and start paused before run-loop registration.
            let supports_range: bool = unsafe {
                let has_range: bool =
                    msg_send![&*link, respondsToSelector: sel!(setPreferredFrameRateRange:)];
                let _: () = msg_send![&*link, setPaused: true];
                has_range
            };
            Some(Self {
                view,
                view_ptr,
                link: Some(link),
                _target: Some(target),
                alive,
                state: CaLinkState::new(supports_range),
            })
        }

        fn add_to_main_run_loop(&self) -> bool {
            self.link.as_deref().is_some_and(|link| add_link_to_main_run_loop(link))
        }

        /// Whether `window`'s current content view is still the same live `NSView` this link was
        /// created from.
        pub(crate) fn matches_view(&self, window: &Window) -> bool {
            let Some(view) = crate::platform::macos::content_view(window) else {
                return false;
            };
            let ptr = Retained::as_ptr(&view) as usize;
            ptr == self.view_ptr
                && self
                    .view
                    .as_ref()
                    .and_then(Weak::load)
                    .is_some_and(|prev| Retained::as_ptr(&prev) as usize == ptr)
        }

        /// Reconciles `CADisplayLink.preferredFrameRateRange` with `desired` (`None` resets to
        /// `CAFrameRateRangeDefault` so caps / Low Power Mode / 60 Hz panels cast no ProMotion
        /// vote while staying unpaused to pace frames).
        pub(crate) fn set_desired_range(&mut self, desired: Option<FrameRateRange>) {
            let Some(range) = self.state.set_desired_range(desired) else { return };
            if let Some(link) = &self.link {
                // SAFETY: `link` is a live `CADisplayLink` verified to respond to
                // `setPreferredFrameRateRange:` when attached; `FrameRateRange` matches
                // QuartzCore's `{CAFrameRateRange=fff}` C ABI.
                unsafe {
                    let _: () = msg_send![&**link, setPreferredFrameRateRange: range];
                }
            }
        }

        /// Updates `CADisplayLink.paused` when the requested state changed.
        pub(crate) fn set_paused(&mut self, paused: bool) {
            if !self.state.set_paused(paused) { return; }
            if let Some(link) = &self.link {
                // SAFETY: `CADisplayLink.paused` is a standard main-thread boolean property.
                unsafe { let _: () = msg_send![&**link, setPaused: paused]; }
            }
        }

        /// Disarms the target, calls `-[CADisplayLink invalidate]` to detach from
        /// `NSRunLoop.mainRunLoop` and break `CADisplayLink`'s strong retain on its target, and
        /// releases both handles. Strictly idempotent.
        pub(crate) fn invalidate(&mut self) {
            self.alive.store(false, Ordering::Release);
            let _ = self.state.invalidate();
            if let Some(link) = self.link.take() { invalidate_raw_link(&link); }
            self._target = None;
        }

        #[cfg(test)]
        pub(super) fn fire_test_tick(&self) {
            if let (Some(link), Some(target)) = (&self.link, &self._target) {
                let link_ptr: *const AnyObject = &**link;
                // SAFETY: both `target` and `link` are live Objective-C instances owned by `self`.
                unsafe { let _: () = msg_send![&**target, onDisplayLink: link_ptr.cast_mut()]; }
            }
        }
    }

    impl Drop for CaDisplayLink { fn drop(&mut self) { self.invalidate(); } }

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
                invalidate_raw_link(&link);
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
                invalidate_raw_link(&link);
                return Some(PromotionEvent::MarkUnsupported);
            }
            // SAFETY: `link` is a freshly created main-thread `CADisplayLink`; start paused before
            // registering on `NSRunLoop.mainRunLoop` (`NSRunLoopCommonModes`).
            unsafe { let _: () = msg_send![&*link, setPaused: true]; }
            if !add_link_to_main_run_loop(&link) {
                invalidate_raw_link(&link);
                return None;
            }
            // SAFETY: `range` matches `CAFrameRateRange` and `setPreferredFrameRateRange:` passed
            // `respondsToSelector:` above.
            unsafe {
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
pub(crate) use native::{CaDisplayLink, PromotionHint, current_media_time, screen_max_refresh_hz};

#[cfg(test)]
#[path = "promotion_tests.rs"]
mod tests;
