//! The macOS 14+ `NSView` `CADisplayLink` handles: the unified [`CaDisplayLink`] that paces
//! frames and votes ProMotion rates, and the [`PromotionHint`] beside `CVDisplayLink`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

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
    // SAFETY: immutable Foundation extern static for the default run-loop mode
    // (toll-free bridged to `kCFRunLoopDefaultMode`).
    static NSDefaultRunLoopMode: &'static NSString;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRunInMode(
        mode: *const c_void,
        seconds: f64,
        return_after_source_handled: u8,
    ) -> i32;
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut CfRunLoopSourceContext,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopWakeUp(rl: *mut c_void);
}

#[repr(C)]
struct CfRunLoopSourceContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> *const c_void>,
    equal: Option<extern "C" fn(*const c_void, *const c_void) -> u8>,
    hash: Option<extern "C" fn(*const c_void) -> usize>,
    schedule: Option<extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    cancel: Option<extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    perform: Option<extern "C" fn(*mut c_void)>,
}

type BgJob = Box<dyn FnOnce() + Send>;

struct SendObj(Retained<AnyObject>);
// SAFETY: Objective-C retain/release is atomic and thread-safe; callers only transfer
// `CADisplayLink` handles between the main thread and `DisplayLinkThread` for
// `addToRunLoop:forMode:` registration.
unsafe impl Send for SendObj {}
impl SendObj {
    fn into_inner(self) -> Retained<AnyObject> {
        self.0
    }
}

/// Shared, lazily spawned high-priority run-loop thread hosting macOS 14+ `CADisplayLink`
/// callbacks off `NSRunLoop.mainRunLoop`.
///
/// Running `CADisplayLink` on the main run loop under `[NSApp run]` causes AppKit's update cycle
/// to deliver ticks on the primary display's phase, shifting windows on secondary displays by the
/// inter-display phase offset. Hosting the links on a dedicated `NSRunLoop` avoids that shift
/// while sleeping with zero wakeups whenever all attached links are paused or invalidated.
struct DisplayLinkThread {
    run_loop: usize,
    source: usize,
    queue: Arc<Mutex<VecDeque<BgJob>>>,
}

static DISPLAY_LINK_THREAD: OnceLock<Option<DisplayLinkThread>> = OnceLock::new();

extern "C" fn drain_bg_jobs(info: *mut c_void) {
    if info.is_null() {
        return;
    }
    // SAFETY: `info` was produced via `Arc::into_raw` for the process-lifetime `DisplayLinkThread`
    // queue and is never freed.
    let queue = unsafe { &*info.cast::<Mutex<VecDeque<BgJob>>>() };
    loop {
        let next = crate::sync::lock_unpoisoned(queue).pop_front();
        let Some(job) = next else { break };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            objc2::rc::autoreleasepool(|_| job());
        }));
    }
}

fn set_interactive_qos() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class to `QOS_CLASS_USER_INTERACTIVE`.
    unsafe {
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

impl DisplayLinkThread {
    fn get() -> Option<&'static Self> {
        DISPLAY_LINK_THREAD.get_or_init(Self::spawn).as_ref()
    }

    fn existing() -> Option<&'static Self> {
        DISPLAY_LINK_THREAD.get().and_then(Option::as_ref)
    }

    fn spawn() -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<Option<Self>>(0);
        let spawned = std::thread::Builder::new()
            .name("rune-display-link".into())
            .spawn(move || {
                set_interactive_qos();
                let queue = Arc::new(Mutex::new(VecDeque::<BgJob>::new()));
                // Keep a live reference for `drain_bg_jobs` for the lifetime of this daemon thread.
                let info = Arc::into_raw(Arc::clone(&queue)).cast_mut().cast::<c_void>();
                let mut ctx = CfRunLoopSourceContext {
                    version: 0,
                    info,
                    retain: None,
                    release: None,
                    copy_description: None,
                    equal: None,
                    hash: None,
                    schedule: None,
                    cancel: None,
                    perform: Some(drain_bg_jobs),
                };
                // SAFETY: `CFRunLoopGetCurrent` returns the current thread's run loop; `source`
                // and `run_loop` are retained and kept alive for the lifetime of this thread.
                // `NSRunLoopCommonModes` and `NSDefaultRunLoopMode` are toll-free bridged to
                // `kCFRunLoopCommonModes` and `kCFRunLoopDefaultMode`.
                let (cf_rl, source) = unsafe {
                    let rl = CFRunLoopGetCurrent();
                    let src = CFRunLoopSourceCreate(std::ptr::null(), 0, &mut ctx);
                    if rl.is_null() || src.is_null() {
                        drop(Arc::from_raw(info.cast::<Mutex<VecDeque<BgJob>>>()));
                        let _ = tx.send(None);
                        return;
                    }
                    let common_s: &NSString = NSRunLoopCommonModes;
                    let common = std::ptr::from_ref(common_s).cast::<c_void>();
                    CFRunLoopAddSource(rl, src, common);
                    // Ensure Foundation initializes `NSRunLoop` on this thread before links attach.
                    if let Some(rl_cls) = AnyClass::get(c"NSRunLoop") {
                        let _: *mut AnyObject = msg_send![rl_cls, currentRunLoop];
                    }
                    CFRetain(rl);
                    (rl, src)
                };
                let handle = Self {
                    run_loop: cf_rl as usize,
                    source: source as usize,
                    queue,
                };
                if tx.send(Some(handle)).is_err() {
                    return;
                }
                const CF_RUN_LOOP_RUN_FINISHED: i32 = 1;
                const LONG_WAIT_SECS: f64 = 1.0e10;
                // SAFETY: `NSDefaultRunLoopMode` is toll-free bridged to `kCFRunLoopDefaultMode`;
                // `CFRunLoopRunInMode` blocks in the kernel with zero wakeups while all links are
                // paused or invalidated, and returns after each handled source to drain the pool.
                loop {
                    let result = objc2::rc::autoreleasepool(|_| unsafe {
                        let mode_s: &NSString = NSDefaultRunLoopMode;
                        let mode = std::ptr::from_ref(mode_s).cast::<c_void>();
                        CFRunLoopRunInMode(mode, LONG_WAIT_SECS, 1)
                    });
                    if result == CF_RUN_LOOP_RUN_FINISHED {
                        break;
                    }
                }
            });
        if spawned.is_err() {
            return None;
        }
        rx.recv().ok().flatten()
    }

    fn run_sync(&self, f: impl FnOnce() + Send + 'static) {
        // SAFETY: `CFRunLoopGetCurrent` is always safe and returns the calling thread's run loop.
        if unsafe { CFRunLoopGetCurrent() } as usize == self.run_loop {
            f();
            return;
        }
        let (tx, rx) = mpsc::sync_channel::<()>(0);
        crate::sync::lock_unpoisoned(&self.queue).push_back(Box::new(move || {
            let _done = tx;
            f();
        }));
        // SAFETY: `source` and `run_loop` are live, retained CoreFoundation objects for the
        // process lifetime, and both `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are thread-safe.
        unsafe {
            CFRunLoopSourceSignal(self.source as *mut c_void);
            CFRunLoopWakeUp(self.run_loop as *mut c_void);
        }
        let _ = rx.recv();
    }

    fn attach_link(&self, link: &Retained<AnyObject>) -> bool {
        let link = SendObj(Retained::clone(link));
        let ok = Arc::new(AtomicBool::new(false));
        let ok_bg = Arc::clone(&ok);
        self.run_sync(move || {
            let link = link.into_inner();
            let Some(rl_cls) = AnyClass::get(c"NSRunLoop") else { return };
            // SAFETY: running on `DisplayLinkThread`; `+[NSRunLoop currentRunLoop]` is safe on its
            // owning thread, and `NSRunLoopCommonModes` is the linked Foundation extern static.
            unsafe {
                let run_loop: *mut AnyObject = msg_send![rl_cls, currentRunLoop];
                if run_loop.is_null() {
                    return;
                }
                let _: () = msg_send![&*link, addToRunLoop: run_loop, forMode: NSRunLoopCommonModes];
            }
            ok_bg.store(true, Ordering::Release);
        });
        ok.load(Ordering::Acquire)
    }

    /// Waits for any currently executing tick or queued job on this thread to finish.
    fn barrier(&self) {
        self.run_sync(|| {});
    }
}

#[cfg(test)]
pub(super) fn run_on_bg_for_test(f: impl FnOnce() + Send + 'static) {
    if let Some(thread) = DisplayLinkThread::get() {
        thread.run_sync(f);
    }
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
    // SAFETY: invalidating detaches `CADisplayLink` from its registered run loop and breaks
    // its strong retain on its target.
    unsafe { let _: () = msg_send![link, invalidate]; }
}

type CaTickFn = Box<dyn Fn(f64, f64, f64) + Send + Sync>;

struct CaTargetIvars {
    alive: Arc<AtomicBool>,
    on_tick: CaTickFn,
}

define_class!(
    /// `CADisplayLink` target (invoked on [`DisplayLinkThread`]) holding only an atomic `alive` gate and lock-free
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
                // SAFETY: `CADisplayLink` passes a live `CADisplayLink *` on `DisplayLinkThread`;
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

/// Unified macOS 14+ `NSView` `CADisplayLink` driving BOTH frame pacing (on the shared
/// `rune-display-link` run-loop thread, off AppKit's main-thread update cycle) AND
/// `CAFrameRateRange` ProMotion voting.
pub(crate) struct CaDisplayLink {
    view: Option<Weak<NSView>>,
    view_ptr: usize,
    link: Option<Retained<AnyObject>>,
    _target: Option<Retained<CaDisplayLinkTarget>>,
    alive: Arc<AtomicBool>,
    attached_to_thread: bool,
    state: CaLinkState,
}

impl CaDisplayLink {
    /// Probes macOS 14+ `-[NSView displayLinkWithTarget:selector:]` on `window`'s content view
    /// and registers a paused `CADisplayLink` on the shared `rune-display-link` thread in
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
        if !ca.attach_to_thread() {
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
            attached_to_thread: false,
            state: CaLinkState::new(supports_range),
        })
    }

    pub(super) fn attach_to_thread(&mut self) -> bool {
        let Some(link) = &self.link else { return false };
        let Some(thread) = DisplayLinkThread::get() else { return false };
        if thread.attach_link(link) {
            self.attached_to_thread = true;
            true
        } else {
            false
        }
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

    /// Disarms the target, detaches the `CADisplayLink`, waits for any in-flight tick on
    /// `DisplayLinkThread` to exit, and releases both handles. Strictly idempotent.
    pub(crate) fn invalidate(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.state.invalidate();
        let link = self.link.take();
        if let Some(link) = &link {
            invalidate_raw_link(link);
        }
        if self.attached_to_thread {
            self.attached_to_thread = false;
            if let Some(thread) = DisplayLinkThread::existing() {
                thread.barrier();
            }
        }
        drop(link);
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
