//! The macOS 14+ `NSView` `CADisplayLink` handles: the unified [`CaDisplayLink`] that paces
//! frames and votes ProMotion rates, and the [`PromotionHint`] beside `CVDisplayLink`.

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
    ///
    /// Never mutates `preferredFrameRateRange` while `paused == false`: live mutations on an
    /// unpaused macOS 14+ `NSView` `CADisplayLink` can wedge QuartzCore's ProMotion scheduler
    /// until a Space switch or link rebuild, so active writes are bracketed with `setPaused: true`
    /// and `setPaused: false`.
    pub(crate) fn set_desired_range(&mut self, desired: Option<FrameRateRange>) {
        let Some((range, pause_bracket)) = self.state.plan_range_update(desired) else { return };
        if let Some(link) = &self.link {
            // SAFETY: `link` is a live `CADisplayLink` verified to respond to
            // `setPreferredFrameRateRange:` when attached; `CADisplayLink.paused` is a standard
            // main-thread boolean property; `FrameRateRange` matches QuartzCore's
            // `{CAFrameRateRange=fff}` C ABI.
            unsafe {
                if pause_bracket {
                    let _: () = msg_send![&**link, setPaused: true];
                }
                let _: () = msg_send![&**link, setPreferredFrameRateRange: range];
                if pause_bracket {
                    let _: () = msg_send![&**link, setPaused: false];
                }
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
