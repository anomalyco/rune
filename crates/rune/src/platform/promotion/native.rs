//! The macOS 14+ `NSView` `CADisplayLink` handles: the unified [`CaDisplayLink`] that paces
//! frames and votes ProMotion rates, and the [`PromotionHint`] beside `CVDisplayLink`.

use std::ffi::CStr;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::app_kit::{NSView, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, Retained, Sel, Weak, YES, class, from_objc_bool, ivar_ptr_mut,
    lookup_class, msg_send, msg_send_super, objc_bool, register_once, sel,
};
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
    static NSRunLoopCommonModes: *const AnyObject;
}

// TODO(rune-objc): return `Option<Retained<NSView>>` directly once
// `platform::macos::content_view` migrates off `objc2`.
fn content_view(window: &Window) -> Option<Retained<NSView>> {
    let view = crate::platform::macos::content_view(window)?;
    let raw = objc2::rc::Retained::into_raw(view).cast::<NSView>();
    // SAFETY: `into_raw` transfers the owned `+1` `NSView` pointer to `rune_objc::Retained`
    // without changing its retain count.
    unsafe { Retained::from_retained(raw) }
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
    let Some(rl_cls) = lookup_class(c"NSRunLoop") else { return false };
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

const CA_TARGET_IVAR: &CStr = c"_rune_ca_target_ivars";
static CA_TARGET_CLASS: OnceLock<&'static Class> = OnceLock::new();

unsafe extern "C-unwind" fn ca_target_on_display_link(
    this: *mut AnyObject,
    _cmd: Sel,
    link: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneMacDisplayLinkTarget` whose pointer ivar is null until
    // populated by `new_ca_target` and valid until `ca_target_dealloc`.
    let ivars_ptr = unsafe { ivar_ptr_mut::<*mut CaTargetIvars>(this, CA_TARGET_IVAR).map(|p| *p) };
    let Some(ivars_ptr) = ivars_ptr.filter(|p| !p.is_null()) else {
        return;
    };
    // SAFETY: `ivars_ptr` stays alive while `this` has a non-zero retain count.
    let ivars = unsafe { &*ivars_ptr };
    if !ivars.alive.load(Ordering::Acquire) {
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
        (ivars.on_tick)(timestamp, target_timestamp, duration);
    }))
    .is_err()
    {
        eprintln!("rune: CADisplayLink callback panicked");
    }
}

unsafe extern "C-unwind" fn ca_target_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is being deallocated with no remaining live references; clear and reclaim
    // the boxed `CaTargetIvars` before chaining to `-[NSObject dealloc]`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<*mut CaTargetIvars>(this, CA_TARGET_IVAR) } {
        // SAFETY: `slot` points to the aligned pointer ivar inside `this`.
        let raw = unsafe { ptr::replace(slot, ptr::null_mut()) };
        if !raw.is_null() {
            // SAFETY: `raw` was allocated via `Box::into_raw` in `new_ca_target`.
            drop(unsafe { Box::from_raw(raw) });
        }
    }
    // SAFETY: `this` is an instance of `RuneMacDisplayLinkTarget` subclassing `NSObject`.
    unsafe {
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

/// Allocates a main-run-loop `CADisplayLink` target holding only an atomic `alive` gate and
/// lock-free tick callback (zero references to `NSView`, `NSWindow`, `CADisplayLink`, or
/// `DisplayLink`) so `CADisplayLink`'s strong retain on its target cannot form a retain cycle.
fn new_ca_target(alive: Arc<AtomicBool>, on_tick: CaTickFn) -> Retained<AnyObject> {
    let cls = register_once(
        &CA_TARGET_CLASS,
        class!(NSObject),
        c"RuneMacDisplayLinkTarget",
        |builder| {
            // SAFETY: `^v` encodes a raw pointer managed in `new_ca_target` and `dealloc`.
            assert!(unsafe { builder.add_ivar::<*mut CaTargetIvars>(CA_TARGET_IVAR, c"^v") });
            // SAFETY: matches `void (*)(id, SEL, id)`.
            let tick_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject), Imp>(
                    ca_target_on_display_link,
                )
            };
            // SAFETY: matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    ca_target_dealloc,
                )
            };
            // SAFETY: type encodings match the registered function pointers.
            unsafe {
                assert!(builder.add_method(sel!(onDisplayLink:), tick_imp, c"v@:@"));
                assert!(builder.add_method(sel!(dealloc), dealloc_imp, c"v@:"));
            }
        },
    );
    // SAFETY: `cls` is a registered `NSObject` subclass; `alloc` zero-initializes ivars so
    // `ca_target_dealloc` is safe even if `init` fails.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family.
    let target = unsafe { Retained::from_retained(raw) }
        .expect("RuneMacDisplayLinkTarget alloc/init returned nil");
    let boxed = Box::into_raw(Box::new(CaTargetIvars { alive, on_tick }));
    // SAFETY: `target` owns the newly initialized ivar slot with exclusive visibility until return.
    unsafe {
        let slot = ivar_ptr_mut::<*mut CaTargetIvars>(target.as_ptr(), CA_TARGET_IVAR)
            .expect("RuneMacDisplayLinkTarget ivar missing");
        ptr::write(slot, boxed);
    }
    target
}

/// Unified macOS 14+ `NSView` `CADisplayLink` driving BOTH main-run-loop frame pacing AND
/// `CAFrameRateRange` ProMotion voting without creating a background `CVDisplayLink` thread.
pub(crate) struct CaDisplayLink {
    view: Option<Weak<NSView>>,
    view_ptr: usize,
    link: Option<Retained<AnyObject>>,
    _target: Option<Retained<AnyObject>>,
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
        if !NSThread::is_main_thread() {
            return None;
        }
        let view = content_view(window)?;
        if !view.responds_to_selector(sel!(displayLinkWithTarget:selector:)) {
            return None;
        }
        let view_ptr = Retained::as_ptr(&view) as usize;
        let weak_view = Weak::from_retained(&view);
        let view_obj: &AnyObject = view.as_any_object();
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
        let responds: BOOL = unsafe {
            msg_send![view_obj, respondsToSelector: sel!(displayLinkWithTarget:selector:)]
        };
        if !from_objc_bool(responds) {
            return None;
        }
        let alive = Arc::new(AtomicBool::new(true));
        let target = new_ca_target(Arc::clone(&alive), Box::new(on_tick));
        // SAFETY: `view_obj` answered `respondsToSelector:` for
        // `displayLinkWithTarget:selector:`; `target` implements `onDisplayLink:` and the
        // selector returns a `+0` autoreleased `CADisplayLink`.
        let link_raw: *mut AnyObject = unsafe {
            msg_send![view_obj, displayLinkWithTarget: target.as_ptr(), selector: sel!(onDisplayLink:)]
        };
        // SAFETY: `link_raw` is null or a valid `CADisplayLink` returned above.
        let link = unsafe { Retained::retain_raw(link_raw) }?;
        // SAFETY: `link` is a live `CADisplayLink`; probe `setPreferredFrameRateRange:` with
        // `respondsToSelector:` and start paused before run-loop registration.
        let supports_range = unsafe {
            let has_range: BOOL =
                msg_send![&*link, respondsToSelector: sel!(setPreferredFrameRateRange:)];
            let (): () = msg_send![&*link, setPaused: YES];
            from_objc_bool(has_range)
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
        let Some(view) = content_view(window) else {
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
                    let (): () = msg_send![&**link, setPaused: YES];
                }
                let (): () = msg_send![&**link, setPreferredFrameRateRange: range];
                if pause_bracket {
                    let (): () = msg_send![&**link, setPaused: NO];
                }
            }
        }
    }

    /// Updates `CADisplayLink.paused` when the requested state changed.
    pub(crate) fn set_paused(&mut self, paused: bool) {
        if !self.state.set_paused(paused) { return; }
        if let Some(link) = &self.link {
            // SAFETY: `CADisplayLink.paused` is a standard main-thread boolean property.
            unsafe { let (): () = msg_send![&**link, setPaused: objc_bool(paused)]; }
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

static PROMOTION_TARGET_CLASS: OnceLock<&'static Class> = OnceLock::new();

unsafe extern "C-unwind" fn promotion_target_on_display_link(
    _this: *mut AnyObject,
    _cmd: Sel,
    _link: *mut AnyObject,
) {
}

/// Allocates a stateless no-op `CADisplayLink` callback target holding zero back-references so
/// `CADisplayLink`'s strong retain on its target can never form a retain cycle.
fn new_promotion_target() -> Retained<AnyObject> {
    let cls = register_once(
        &PROMOTION_TARGET_CLASS,
        class!(NSObject),
        c"RuneMacPromotionTarget",
        |builder| {
            // SAFETY: matches `void (*)(id, SEL, id)`.
            let imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject), Imp>(
                    promotion_target_on_display_link,
                )
            };
            // SAFETY: `v@:@` matches the registered function pointer.
            unsafe {
                assert!(builder.add_method(sel!(onDisplayLink:), imp, c"v@:@"));
            }
        },
    );
    // SAFETY: `RuneMacPromotionTarget` inherits directly from `NSObject` with no ivars; `+new`
    // allocates and initializes a fresh `+1` retained instance.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }.expect("RuneMacPromotionTarget +new returned nil")
}

/// Reads `NSScreen.maximumFramesPerSecond` (macOS 12+) for `window`'s current screen.
pub(crate) fn screen_max_refresh_hz(window: &Window) -> Option<f64> {
    // TODO(rune-objc): use `platform::macos::ns_window` directly once it migrates off `objc2`.
    let ns_window = crate::platform::macos::ns_window(window)?;
    let win_ptr = objc2::rc::Retained::as_ptr(&ns_window).cast::<NSWindow>();
    // SAFETY: `ns_window` is a live `NSWindow` kept alive across this borrow.
    let screen = unsafe { &*win_ptr }.screen()?;
    let fps = screen.maximum_frames_per_second()?;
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
    _target: Option<Retained<AnyObject>>,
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
        let Some(view) = content_view(window) else {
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
                            let (): () = msg_send![&**link, setPaused: objc_bool(paused)];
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
        if !NSThread::is_main_thread() {
            return None;
        }
        let view = self.view.as_ref().and_then(Weak::load)?;
        if !view.responds_to_selector(sel!(displayLinkWithTarget:selector:)) {
            return Some(PromotionEvent::MarkUnsupported);
        }
        let target = new_promotion_target();
        // SAFETY: verified main thread above and guarded with `respondsToSelector:` for
        // macOS 14+ `-[NSView displayLinkWithTarget:selector:]`; `target` implements
        // `onDisplayLink:` and the selector returns a `+0` autoreleased `CADisplayLink`.
        let link_raw: *mut AnyObject = unsafe {
            msg_send![&*view, displayLinkWithTarget: target.as_ptr(), selector: sel!(onDisplayLink:)]
        };
        // SAFETY: `link_raw` is null or a valid `CADisplayLink` returned above.
        let link = unsafe { Retained::retain_raw(link_raw) }?;
        // SAFETY: `link` is a live `CADisplayLink` on the main thread; guard
        // `setPreferredFrameRateRange:` with `respondsToSelector:` before sending.
        let has_range: BOOL = unsafe {
            msg_send![&*link, respondsToSelector: sel!(setPreferredFrameRateRange:)]
        };
        if !from_objc_bool(has_range) {
            invalidate_raw_link(&link);
            return Some(PromotionEvent::MarkUnsupported);
        }
        // SAFETY: `link` is a freshly created main-thread `CADisplayLink`; start paused before
        // registering on `NSRunLoop.mainRunLoop` (`NSRunLoopCommonModes`).
        unsafe { let (): () = msg_send![&*link, setPaused: YES]; }
        if !add_link_to_main_run_loop(&link) {
            invalidate_raw_link(&link);
            return None;
        }
        // SAFETY: `range` matches `CAFrameRateRange` and `setPreferredFrameRateRange:` passed
        // `respondsToSelector:` above.
        unsafe {
            let (): () = msg_send![&*link, setPreferredFrameRateRange: range];
            let (): () = msg_send![&*link, setPaused: NO];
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
    let target = new_promotion_target();
    // SAFETY: `respondsToSelector:` and `onDisplayLink:` are standard Objective-C sends on
    // the freshly allocated `RuneMacPromotionTarget` instance.
    unsafe {
        let responds: BOOL = msg_send![&*target, respondsToSelector: sel!(onDisplayLink:)];
        let responds = from_objc_bool(responds);
        if responds {
            let nil: *mut AnyObject = ptr::null_mut();
            let (): () = msg_send![&*target, onDisplayLink: nil];
        }
        responds
    }
}
