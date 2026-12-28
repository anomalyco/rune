//! macOS `CFRunLoop` observers, timer waker, `EventLoopProxy`, `ActiveEventLoop`, and `EventLoop`.

#![allow(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fmt;
use std::mem;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind, resume_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use raw_window_handle::{AppKitDisplayHandle, DisplayHandle, HandleError, RawDisplayHandle};
use rune_core::time::{self, Instant};
use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy};
use rune_objc::cf::{
    CFIndex, CFOptionFlags, CFRunLoop, CfRef, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use rune_objc::{
    BOOL, RcBlock, Retained, autoreleasepool, class, from_objc_bool, msg_send, objc_bool, sel,
};

use super::app::{RuneApplicationDelegate, override_send_event};
use super::fullscreen::appearance_to_theme;
use super::keyboard::dummy_event;
use super::monitor;
use super::window::MacOsWindow;
use super::{MainThreadMarker, ffi};
use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend,
};
use crate::event::{DeviceEvents, Event};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError,
    EventLoopProxy, OsError, OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::platform::macos::{ActivationPolicy, MacOSEventLoopConfig};
use crate::window::{Theme, WindowAttributes};

static EVENT_LOOP_CREATED: AtomicBool = AtomicBool::new(false);
static APP_RUN_STATE: AtomicU8 = AtomicU8::new(0); // 0 idle, 1 in run(), 2 stop: sent

/// Claims single-instance ownership of a process-wide event-loop slot, returning
/// [`EventLoopError::RecreationAttempt`] if already claimed.
pub(crate) fn try_claim_event_loop(slot: &AtomicBool) -> Result<(), EventLoopError> {
    if slot.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        Err(EventLoopError::RecreationAttempt)
    } else {
        Ok(())
    }
}

/// Captures a Rust panic across `CFRunLoop` / AppKit FFI callbacks so it unwinds cleanly once
/// `-[NSApplication run]` returns.
#[derive(Default)]
pub(crate) struct PanicInfo {
    inner: Cell<Option<Box<dyn Any + Send + 'static>>>,
}

impl fmt::Debug for PanicInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PanicInfo").field("panicking", &self.is_panicking()).finish()
    }
}

impl UnwindSafe for PanicInfo {}
impl RefUnwindSafe for PanicInfo {}

impl PanicInfo {
    pub(crate) fn is_panicking(&self) -> bool {
        let inner = self.inner.take();
        let is_some = inner.is_some();
        self.inner.set(inner);
        is_some
    }

    pub(crate) fn set_panic(&self, payload: Box<dyn Any + Send + 'static>) {
        if !self.is_panicking() {
            self.inner.set(Some(payload));
        }
    }

    pub(crate) fn take(&self) -> Option<Box<dyn Any + Send + 'static>> {
        self.inner.take()
    }
}

pub(crate) fn stop_app_immediately(app: &NSApplication) {
    // Defer `stop:` until `applicationDidFinishLaunching:` and `isRunning` (on macOS 27,
    // `isRunning` is already true in `willFinishLaunching`, where stopping throws). Once `stop:`
    // runs, `isRunning` flips to false; keep posting a wake event until `run()` returns.
    let state = APP_RUN_STATE.load(Ordering::Relaxed);
    if state == 0 || (state == 1 && !app.is_running()) { return; }
    if MainThreadMarker::new().and_then(RuneApplicationDelegate::get).is_some_and(|d| !d.is_launched()) { return; }
    APP_RUN_STATE.store(2, Ordering::Relaxed);
    autoreleasepool(|| {
        if app.is_running() { app.stop(None); }
        if let Some(ev) = dummy_event() { app.post_event(&ev, true); }
    });
}

#[inline]
pub(crate) fn stop_app_on_panic<F: FnOnce() -> R + UnwindSafe, R>(
    _mtm: MainThreadMarker,
    panic_info: Weak<PanicInfo>,
    f: F,
) -> Option<R> {
    match catch_unwind(f) {
        Ok(res) => Some(res),
        Err(payload) => {
            if let Some(info) = panic_info.upgrade() {
                info.set_panic(payload);
            }
            // SAFETY: `_mtm` proves main-thread execution.
            let app = unsafe { NSApplication::shared_application() };
            stop_app_immediately(&app);
            None
        }
    }
}

// --- CFRunLoop wrapper & owned observers ---

#[derive(Debug)]
pub(crate) struct RunLoop(CfRef<CFRunLoop>);

impl RunLoop {
    pub(crate) fn main(_mtm: MainThreadMarker) -> Self {
        Self(CFRunLoop::main())
    }

    pub(crate) fn wakeup(&self) {
        self.0.wake_up();
    }

    unsafe fn add_observer(
        &self,
        flags: CFOptionFlags,
        priority: CFIndex,
        handler: ffi::CFRunLoopObserverCallBack,
        context: *mut ffi::CFRunLoopObserverContext,
    ) -> CfRef<ffi::CFRunLoopObserver> {
        // SAFETY: Caller supplies valid `handler` and `context` pointers; `CFRunLoopObserverCreate`
        // returns a `+1` object per the Create Rule.
        let raw = unsafe {
            ffi::CFRunLoopObserverCreate(ptr::null(), flags, 1, priority, handler, context)
        };
        // SAFETY: Adopts the `+1` `CFRunLoopObserver` created above.
        let observer = unsafe { CfRef::from_create_rule(raw) }
            .expect("failed to create CFRunLoopObserver");
        // SAFETY: `self.0` and `observer` are live; `kCFRunLoopCommonModes` is a static constant.
        unsafe {
            ffi::CFRunLoopAddObserver(self.0.as_ptr(), observer.as_ptr(), kCFRunLoopCommonModes);
        }
        observer
    }

    /// Queues a closure onto `kCFRunLoopDefaultMode` (avoiding re-entrancy during modals or live
    /// resize tracking modes) while preserving arrival order ahead of external sources.
    pub(crate) fn queue_closure(&self, closure: impl FnOnce() + 'static) {
        // Box the generic closure so `RcBlock::new` stays within Apple's 16-byte block alignment.
        let closure = Box::new(Cell::new(Some(closure)));
        let block = RcBlock::new(move || {
            if let Some(f) = closure.take() {
                f();
            }
        });
        // SAFETY: `self.0` is the live main `CFRunLoop`, `kCFRunLoopDefaultMode` is a static
        // `CFStringRef`, and `CFRunLoopPerformBlock` copies `block`.
        unsafe {
            ffi::CFRunLoopPerformBlock(
                self.0.as_ptr(),
                kCFRunLoopDefaultMode.cast::<c_void>(),
                block.as_raw(),
            );
        }
        self.wakeup();
    }
}

/// Owned main-run-loop observers removed and invalidated on [`Drop`] so neither observers nor
/// their `Weak<PanicInfo>` contexts leak when the event loop exits.
pub(crate) struct RunLoopObservers {
    run_loop: CfRef<CFRunLoop>,
    begin: CfRef<ffi::CFRunLoopObserver>,
    end: CfRef<ffi::CFRunLoopObserver>,
}

impl Drop for RunLoopObservers {
    fn drop(&mut self) {
        // SAFETY: `kCFRunLoopCommonModes` is an immutable CoreFoundation mode constant; both
        // observers were added to `self.run_loop` in `setup_control_flow_observers`.
        unsafe {
            ffi::CFRunLoopRemoveObserver(
                self.run_loop.as_ptr(),
                self.begin.as_ptr(),
                kCFRunLoopCommonModes,
            );
            ffi::CFRunLoopRemoveObserver(
                self.run_loop.as_ptr(),
                self.end.as_ptr(),
                kCFRunLoopCommonModes,
            );
            ffi::CFRunLoopObserverInvalidate(self.begin.as_ptr());
            ffi::CFRunLoopObserverInvalidate(self.end.as_ptr());
        }
    }
}

unsafe extern "C-unwind" fn retain_panic_info(info: *const c_void) -> *const c_void {
    if info.is_null() {
        return info;
    }
    // SAFETY: `info` was created via `Weak::into_raw`; increment its weak reference count and
    // return the retained raw pointer to CoreFoundation.
    let weak = unsafe { Weak::from_raw(info.cast::<PanicInfo>()) };
    let cloned = Weak::clone(&weak);
    mem::forget(weak);
    Weak::into_raw(cloned).cast::<c_void>()
}

unsafe extern "C-unwind" fn release_panic_info(info: *const c_void) {
    if !info.is_null() {
        // SAFETY: `info` was produced by `Weak::into_raw` (or `retain_panic_info`) and is dropped
        // once per retain when CoreFoundation releases the observer context.
        drop(unsafe { Weak::from_raw(info.cast::<PanicInfo>()) });
    }
}

unsafe fn control_flow_handler<F>(panic_info: *mut c_void, f: F)
where
    F: FnOnce(Weak<PanicInfo>) + UnwindSafe,
{
    if panic_info.is_null() {
        return;
    }
    // SAFETY: `panic_info` is kept alive by the observer context until `release_panic_info`.
    let info_from_raw = unsafe { Weak::from_raw(panic_info.cast::<PanicInfo>()) };
    let cloned = AssertUnwindSafe(Weak::clone(&info_from_raw));
    mem::forget(info_from_raw);

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    stop_app_on_panic(mtm, Weak::clone(&cloned), move || {
        let weak = cloned;
        f(weak.0);
    });
}

unsafe extern "C-unwind" fn control_flow_begin_handler(
    _: *const ffi::CFRunLoopObserver,
    activity: CFOptionFlags,
    panic_info: *mut c_void,
) {
    // SAFETY: `panic_info` is the `Weak<PanicInfo>` registered in `setup_control_flow_observers`.
    unsafe {
        control_flow_handler(panic_info, |panic_info| {
            if activity == ffi::K_CF_RUN_LOOP_AFTER_WAITING
                && let Some(mtm) = MainThreadMarker::new()
                && let Some(delegate) = RuneApplicationDelegate::get(mtm)
            {
                delegate.wakeup(panic_info);
            }
        });
    }
}

unsafe extern "C-unwind" fn control_flow_end_handler(
    _: *const ffi::CFRunLoopObserver,
    activity: CFOptionFlags,
    panic_info: *mut c_void,
) {
    // SAFETY: `panic_info` is the `Weak<PanicInfo>` registered in `setup_control_flow_observers`.
    unsafe {
        control_flow_handler(panic_info, |panic_info| {
            if activity == ffi::K_CF_RUN_LOOP_BEFORE_WAITING
                && let Some(mtm) = MainThreadMarker::new()
                && let Some(delegate) = RuneApplicationDelegate::get(mtm)
            {
                delegate.cleared(panic_info);
            }
        });
    }
}

fn setup_control_flow_observers(
    mtm: MainThreadMarker,
    panic_info: Weak<PanicInfo>,
) -> RunLoopObservers {
    let run_loop = RunLoop::main(mtm);
    let begin_raw = Weak::into_raw(Weak::clone(&panic_info));
    let end_raw = Weak::into_raw(panic_info);
    let mut begin_ctx = ffi::CFRunLoopObserverContext {
        version: 0,
        info: begin_raw.cast_mut().cast(),
        retain: Some(retain_panic_info),
        release: Some(release_panic_info),
        copyDescription: None,
    };
    let mut end_ctx = ffi::CFRunLoopObserverContext {
        version: 0,
        info: end_raw.cast_mut().cast(),
        retain: Some(retain_panic_info),
        release: Some(release_panic_info),
        copyDescription: None,
    };
    // SAFETY: `CFRunLoopObserverCreate` invokes `retain_panic_info` to take its own weak ref, so
    // we release our initial `into_raw` refs right after creation; `release_panic_info` drops CF's
    // refs when `RunLoopObservers` is dropped and invalidated.
    let (begin, end) = unsafe {
        let begin = run_loop.add_observer(
            ffi::K_CF_RUN_LOOP_AFTER_WAITING,
            CFIndex::MIN,
            Some(control_flow_begin_handler),
            &raw mut begin_ctx,
        );
        let end = run_loop.add_observer(
            ffi::K_CF_RUN_LOOP_EXIT | ffi::K_CF_RUN_LOOP_BEFORE_WAITING,
            CFIndex::MAX,
            Some(control_flow_end_handler),
            &raw mut end_ctx,
        );
        drop(Weak::from_raw(begin_raw));
        drop(Weak::from_raw(end_raw));
        (begin, end)
    };
    RunLoopObservers { run_loop: run_loop.0, begin, end }
}

// --- CFRunLoopTimer waker ---

#[derive(Debug)]
pub(crate) struct EventLoopWaker {
    timer: CfRef<ffi::CFRunLoopTimer>,
    start_instant: Instant,
    next_fire_date: Option<Instant>,
}

impl Drop for EventLoopWaker {
    fn drop(&mut self) {
        // SAFETY: `self.timer` is a live `CFRunLoopTimer` owned by `EventLoopWaker`.
        unsafe { ffi::CFRunLoopTimerInvalidate(self.timer.as_ptr()) };
    }
}

impl EventLoopWaker {
    pub(crate) fn new() -> Self {
        unsafe extern "C-unwind" fn wakeup_timer(_: *const ffi::CFRunLoopTimer, _: *mut c_void) {}
        // SAFETY: Creating a repeating `CFRunLoopTimer` initially armed far in the future (`f64::MAX`)
        // and attaching it to the main `CFRunLoop`.
        let timer = unsafe {
            let raw = ffi::CFRunLoopTimerCreate(
                ptr::null(),
                f64::MAX,
                0.000_000_1,
                0,
                0,
                Some(wakeup_timer),
                ptr::null_mut(),
            );
            let timer = CfRef::from_create_rule(raw).expect("failed to create CFRunLoopTimer");
            let main = CFRunLoop::main();
            ffi::CFRunLoopAddTimer(main.as_ptr(), timer.as_ptr(), kCFRunLoopCommonModes);
            timer
        };
        Self { timer, start_instant: time::now(), next_fire_date: None }
    }

    pub(crate) fn stop(&mut self) {
        if self.next_fire_date.is_some() {
            self.next_fire_date = None;
            // SAFETY: `self.timer` is a live `CFRunLoopTimer`.
            unsafe { ffi::CFRunLoopTimerSetNextFireDate(self.timer.as_ptr(), f64::MAX) };
        }
    }

    pub(crate) fn start(&mut self) {
        if self.next_fire_date != Some(self.start_instant) {
            self.next_fire_date = Some(self.start_instant);
            // SAFETY: `self.timer` is a live `CFRunLoopTimer`.
            unsafe { ffi::CFRunLoopTimerSetNextFireDate(self.timer.as_ptr(), f64::MIN) };
        }
    }

    pub(crate) fn start_at(&mut self, instant: Option<Instant>) {
        let now = time::now();
        match instant {
            Some(target) if now >= target => self.start(),
            Some(target) => {
                if self.next_fire_date != Some(target) {
                    self.next_fire_date = Some(target);
                    // SAFETY: Stateless CoreFoundation clock query.
                    let current = unsafe { ffi::CFAbsoluteTimeGetCurrent() };
                    let delta = target.saturating_duration_since(now).as_secs_f64();
                    // SAFETY: `self.timer` is a live `CFRunLoopTimer`.
                    unsafe {
                        ffi::CFRunLoopTimerSetNextFireDate(self.timer.as_ptr(), current + delta);
                    }
                }
            }
            None => self.stop(),
        }
    }
}

// --- Re-entrancy-safe EventHandler ---

type DynHandler = Box<dyn FnMut(Event<()>, &ActiveEventLoop) + 'static>;

pub(crate) struct EventHandler {
    inner: RefCell<Option<DynHandler>>,
}

impl fmt::Debug for EventHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventHandler").finish_non_exhaustive()
    }
}

impl EventHandler {
    pub(crate) const fn new() -> Self {
        Self { inner: RefCell::new(None) }
    }

    pub(crate) fn set<'h, R>(
        &self,
        handler: impl FnMut(Event<()>, &ActiveEventLoop) + 'h,
        closure: impl FnOnce() -> R,
    ) -> R {
        let boxed: Box<dyn FnMut(Event<()>, &ActiveEventLoop) + 'h> = Box::new(handler);
        // SAFETY: `ClearOnDrop` guarantees the handler is removed before `set` returns or unwinds,
        // so the `'h` lifetime is never outlived.
        let handler: DynHandler = unsafe { mem::transmute(boxed) };

        match self.inner.try_borrow_mut().as_deref_mut() {
            Ok(slot @ None) => *slot = Some(handler),
            Ok(Some(_)) => panic!("tried to set event handler while another was already active"),
            Err(_) => panic!("tried to set event handler while currently executing"),
        }

        struct ClearOnDrop<'a>(&'a EventHandler);
        impl Drop for ClearOnDrop<'_> {
            fn drop(&mut self) {
                match self.0.inner.try_borrow_mut().as_deref_mut() {
                    Ok(slot) => *slot = None,
                    Err(_) => std::process::abort(),
                }
            }
        }
        let _guard = ClearOnDrop(self);
        closure()
    }

    pub(crate) fn in_use(&self) -> bool {
        self.inner.try_borrow().is_err()
    }

    pub(crate) fn ready(&self) -> bool {
        matches!(self.inner.try_borrow().as_deref(), Ok(Some(_)))
    }

    pub(crate) fn handle_event(&self, event: Event<()>, active: &ActiveEventLoop) {
        if let Ok(mut borrow) = self.inner.try_borrow_mut()
            && let Some(handler) = borrow.as_mut()
        {
            handler(event, active);
        }
    }
}

// --- Display handle, Proxy, ActiveEventLoop, EventLoop ---

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MacOsDisplayHandle;

impl DisplayBackend for MacOsDisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        // SAFETY: `AppKitDisplayHandle` holds no borrowed pointer and is valid process-wide.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

/// Non-generic thread-safe wrapper around a `CFRunLoopSource` used to wake the main run loop.
struct WakeSource(CfRef<ffi::CFRunLoopSource>);

// SAFETY: `CFRunLoopSourceSignal` and `CFRunLoopSourceInvalidate` are documented thread-safe by
// Apple; `WakeSource` holds no non-Send generic payload.
unsafe impl Send for WakeSource {}
// SAFETY: Shared references only call thread-safe `CFRunLoopSourceSignal`.
unsafe impl Sync for WakeSource {}

impl Drop for WakeSource {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live `CFRunLoopSource`; invalidation is thread-safe.
        unsafe { ffi::CFRunLoopSourceInvalidate(self.0.as_ptr()) };
    }
}

struct MacOsProxyInner<T: Send + 'static> {
    sender: Mutex<mpsc::Sender<T>>,
    source: WakeSource,
}

/// Thread-safe proxy waking the macOS main `CFRunLoop`; derives `Send + Sync` automatically iff
/// `T: Send` via `Arc<MacOsProxyInner<T>>`.
pub(crate) struct MacOsProxy<T: Send + 'static> {
    inner: Arc<MacOsProxyInner<T>>,
}

impl<T: Send + 'static> Clone for MacOsProxy<T> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<T: Send + 'static> MacOsProxy<T> {
    fn new(sender: mpsc::Sender<T>) -> Self {
        unsafe extern "C-unwind" fn proxy_perform(_: *mut c_void) {}
        let rl = CFRunLoop::main();
        let mut ctx = ffi::CFRunLoopSourceContext {
            version: 0,
            info: ptr::null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(proxy_perform),
        };
        // SAFETY: `ctx` is initialized with a valid perform callback; `CFRunLoopSourceCreate`
        // copies it and returns a `+1` source attached to `rl` in `kCFRunLoopCommonModes`.
        let source = unsafe {
            let raw = ffi::CFRunLoopSourceCreate(ptr::null(), CFIndex::MAX - 1, &raw mut ctx);
            let source = CfRef::from_create_rule(raw).expect("failed to create CFRunLoopSource");
            ffi::CFRunLoopAddSource(rl.as_ptr(), source.as_ptr(), kCFRunLoopCommonModes);
            source
        };
        rl.wake_up();
        Self {
            inner: Arc::new(MacOsProxyInner { sender: Mutex::new(sender), source: WakeSource(source) }),
        }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for MacOsProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        let guard = self.inner.sender.lock().unwrap_or_else(|e| e.into_inner());
        guard.send(event).map_err(|mpsc::SendError(ev)| EventLoopClosed(ev))?;
        drop(guard);
        // SAFETY: `CFRunLoopSourceSignal` is thread-safe and `self.inner.source` is live.
        unsafe { ffi::CFRunLoopSourceSignal(self.inner.source.0.as_ptr()) };
        CFRunLoop::main().wake_up();
        Ok(())
    }
}

pub(crate) struct MacOsActiveLoop {
    delegate: Retained<RuneApplicationDelegate>,
    pub(crate) mtm: MainThreadMarker,
}

pub(crate) fn make_active_loop(
    delegate: Retained<RuneApplicationDelegate>,
    mtm: MainThreadMarker,
) -> ActiveEventLoop {
    ActiveEventLoop::from_inner(MacOsActiveLoop { delegate, mtm })
}

impl MacOsActiveLoop {
    pub(crate) fn hide_application(&self) {
        // SAFETY: `self.mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        app.hide(None);
    }

    pub(crate) fn hide_other_applications(&self) {
        // SAFETY: `self.mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        app.hide_other_applications(None);
    }

    pub(crate) fn set_allows_automatic_window_tabbing(&self, enabled: bool) {
        // SAFETY: `self.mtm` proves main-thread execution; setter takes `BOOL`.
        unsafe {
            let (): () =
                msg_send![class!(NSWindow), setAllowsAutomaticWindowTabbing: objc_bool(enabled)];
        }
    }

    pub(crate) fn allows_automatic_window_tabbing(&self) -> bool {
        // SAFETY: `self.mtm` proves main-thread execution; getter returns `BOOL`.
        let ok: BOOL = unsafe { msg_send![class!(NSWindow), allowsAutomaticWindowTabbing] };
        from_objc_bool(ok)
    }
}

impl ActiveLoopBackend for MacOsActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<MacOsWindow, OsError> {
        MacOsWindow::new(&self.delegate, attrs, self.mtm)
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        monitor::available_monitors()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        monitor::primary_monitor()
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.delegate.set_device_events(allowed);
    }

    fn system_theme(&self) -> Option<Theme> {
        // SAFETY: `self.mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        if app.responds_to_selector(sel!(effectiveAppearance)) {
            Some(appearance_to_theme(&app.effective_appearance()))
        } else {
            Some(Theme::Light)
        }
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.delegate.set_control_flow(control_flow);
    }

    fn control_flow(&self) -> ControlFlow {
        self.delegate.control_flow()
    }

    fn exit(&self) {
        self.delegate.exit();
    }

    fn exiting(&self) -> bool {
        self.delegate.exiting()
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(MacOsDisplayHandle)
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        MacOsDisplayHandle.display_handle()
    }
}

pub(crate) struct MacOsEventLoop<T: Send + 'static> {
    app: Retained<NSApplication>,
    delegate: Retained<RuneApplicationDelegate>,
    sender: mpsc::Sender<T>,
    receiver: Rc<mpsc::Receiver<T>>,
    panic_info: Rc<PanicInfo>,
    _observers: RunLoopObservers,
}

impl<T: Send + 'static> MacOsEventLoop<T> {
    pub(crate) fn new(config: &MacOSEventLoopConfig) -> Result<Self, EventLoopError> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            EventLoopError::Os(OsError::new("on macOS, EventLoop must be created on the main thread"))
        })?;
        try_claim_event_loop(&EVENT_LOOP_CREATED)?;
        super::view_ime::disable_default_quoted_keystroke_binding();

        // SAFETY: `mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        let policy = if config.activation_policy_explicit {
            Some(match config.activation_policy {
                ActivationPolicy::Regular => NSApplicationActivationPolicy::Regular,
                ActivationPolicy::Accessory => NSApplicationActivationPolicy::Accessory,
                ActivationPolicy::Prohibited => NSApplicationActivationPolicy::Prohibited,
            })
        } else {
            None
        };

        let panic_info = Rc::new(PanicInfo::default());
        let delegate = RuneApplicationDelegate::new(
            mtm,
            policy,
            config.default_menu,
            config.activate_ignoring_other_apps,
            config.init_before_finish_launching,
            Rc::clone(&panic_info),
        );
        autoreleasepool(|| {
            // SAFETY: `delegate` conforms to `NSApplicationDelegate` and is retained by `Self`.
            unsafe { app.set_delegate(Some(delegate.as_any_object())) };
        });
        override_send_event(&app);

        let observers = setup_control_flow_observers(mtm, Rc::downgrade(&panic_info));

        let (sender, receiver) = mpsc::channel();
        Ok(Self {
            app,
            delegate,
            sender,
            receiver: Rc::new(receiver),
            panic_info,
            _observers: observers,
        })
    }
}

impl<T: Send + 'static> EventLoopBackend<T> for MacOsEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::from_inner(MacOsProxy::new(self.sender.clone()))
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(MacOsDisplayHandle)
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        MacOsDisplayHandle.display_handle()
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.delegate.set_device_events(allowed);
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.delegate.set_control_flow(control_flow);
    }

    fn run_app(
        self,
        app_handler: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let receiver = Rc::clone(&self.receiver);
        let dispatch = move |event: Event<()>, active: &ActiveEventLoop| match event {
            Event::NewEvents(cause) => app_handler.new_events(active, cause),
            Event::Resumed => app_handler.resumed(active),
            Event::UserEvent(()) => {
                if let Some((window_id, phase)) = super::quit_key::pop_pending() {
                    let mut next = Some((window_id, phase));
                    while let Some((wid, ph)) = next {
                        let consumed = app_handler.macos_quit_key(active, wid, ph);
                        if ph == crate::platform::macos::QuitKeyPhase::Pressed {
                            super::quit_key::set_consumed(consumed);
                        }
                        next = super::quit_key::pop_pending();
                    }
                    return;
                }
                for user_ev in receiver.try_iter() {
                    app_handler.user_event(active, user_ev);
                }
            }
            Event::WindowEvent { window_id, event } => {
                app_handler.window_event(active, window_id, event);
            }
            Event::DeviceEvent { device_id, event } => {
                app_handler.device_event(active, device_id, event);
            }
            Event::AboutToWait => app_handler.about_to_wait(active),
            Event::Suspended => app_handler.suspended(active),
            Event::LoopExiting => app_handler.exiting(active),
            Event::MemoryWarning => app_handler.memory_warning(active),
        };

        self.delegate.set_event_handler(dispatch, || {
            autoreleasepool(|| {
                if self.delegate.is_launched() {
                    self.delegate.set_is_running(true);
                    self.delegate.dispatch_init_events();
                }

                if !self.panic_info.is_panicking() {
                    struct ClearInRunOnDrop;
                    impl Drop for ClearInRunOnDrop {
                        fn drop(&mut self) { APP_RUN_STATE.store(0, Ordering::Relaxed); }
                    }
                    APP_RUN_STATE.store(1, Ordering::Relaxed);
                    let _in_run = ClearInRunOnDrop;
                    self.app.run();
                }

                self.delegate.internal_exit();
            });
        });

        if let Some(payload) = self.panic_info.take() {
            resume_unwind(payload);
        }

        Ok(())
    }
}
