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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSWindow};
use objc2_core_foundation::{
    CFAbsoluteTimeGetCurrent, CFIndex, CFOptionFlags, CFRetained, CFRunLoop, CFRunLoopActivity,
    CFRunLoopObserver, CFRunLoopObserverCallBack, CFRunLoopObserverContext, CFRunLoopSource,
    CFRunLoopSourceContext, CFRunLoopTimer, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_foundation::NSObjectProtocol;
use raw_window_handle::{AppKitDisplayHandle, DisplayHandle, HandleError, RawDisplayHandle};
use rune_core::time::{self, Instant};

use super::app::{RuneApplicationDelegate, install_default_menu_hook, override_send_event};
use super::fullscreen::appearance_to_theme;
use super::gestures::current_event_is_first_mouse;
use super::keyboard::dummy_event;
use super::monitor;
use super::window::MacOsWindow;
use crate::backend::{
    PlatformActiveLoop, PlatformDisplayHandle, PlatformEventLoop, PlatformEventLoopProxy,
    PlatformWindow,
};
use crate::cursor::{CustomCursor, CustomCursorSource};
use crate::event::{DeviceEvents, Event};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError,
    EventLoopProxy, OsError, OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::platform::macos::{ActivationPolicy, MacOSEventLoopConfig, hooks};
use crate::window::{Theme, WindowAttributes};

static EVENT_LOOP_CREATED: AtomicBool = AtomicBool::new(false);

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
    autoreleasepool(|_| {
        app.stop(None);
        if let Some(ev) = dummy_event() {
            app.postEvent_atStart(&ev, true);
        }
    });
}

pub(crate) fn notify_windows_of_exit(app: &NSApplication) {
    for window in app.windows() {
        window.close();
    }
}

#[inline]
pub(crate) fn stop_app_on_panic<F: FnOnce() -> R + UnwindSafe, R>(
    mtm: MainThreadMarker,
    panic_info: Weak<PanicInfo>,
    f: F,
) -> Option<R> {
    match catch_unwind(f) {
        Ok(res) => Some(res),
        Err(payload) => {
            if let Some(info) = panic_info.upgrade() {
                info.set_panic(payload);
            }
            stop_app_immediately(&NSApplication::sharedApplication(mtm));
            None
        }
    }
}

// --- CFRunLoop wrapper & owned observers ---

#[derive(Debug)]
pub(crate) struct RunLoop(CFRetained<CFRunLoop>);

impl RunLoop {
    pub(crate) fn main(_mtm: MainThreadMarker) -> Self {
        Self(CFRunLoop::main().expect("main CFRunLoop must exist"))
    }

    pub(crate) fn wakeup(&self) {
        self.0.wake_up();
    }

    unsafe fn add_observer(
        &self,
        flags: CFOptionFlags,
        priority: CFIndex,
        handler: CFRunLoopObserverCallBack,
        context: *mut CFRunLoopObserverContext,
    ) -> CFRetained<CFRunLoopObserver> {
        // SAFETY: Caller supplies valid `handler` and `context` pointers for `CFRunLoopObserver`.
        let observer = unsafe { CFRunLoopObserver::new(None, flags, true, priority, handler, context) }
            .expect("failed to create CFRunLoopObserver");
        // SAFETY: `kCFRunLoopCommonModes` is a valid CoreFoundation mode constant.
        self.0.add_observer(Some(&observer), unsafe { kCFRunLoopCommonModes });
        observer
    }

    /// Queues a closure onto `kCFRunLoopDefaultMode` (avoiding re-entrancy during modals or live
    /// resize tracking modes) while preserving arrival order ahead of external sources.
    pub(crate) fn queue_closure(&self, closure: impl FnOnce() + 'static) {
        let closure = Cell::new(Some(closure));
        let block = RcBlock::new(move || {
            if let Some(f) = closure.take() {
                f();
            }
        });
        // SAFETY: `kCFRunLoopDefaultMode` is a static `CFString`, and `block` is `'static`.
        let mode = unsafe { kCFRunLoopDefaultMode }.map(AsRef::as_ref);
        // SAFETY: `self.0` is the live main `CFRunLoop` and `block` is copied by CoreFoundation.
        unsafe { self.0.perform_block(mode, Some(&*block)) };
    }
}

/// Owned main-run-loop observers removed and invalidated on [`Drop`] so neither observers nor
/// their `Weak<PanicInfo>` contexts leak when the event loop exits.
pub(crate) struct RunLoopObservers {
    run_loop: CFRetained<CFRunLoop>,
    begin: CFRetained<CFRunLoopObserver>,
    end: CFRetained<CFRunLoopObserver>,
}

impl Drop for RunLoopObservers {
    fn drop(&mut self) {
        // SAFETY: `kCFRunLoopCommonModes` is an immutable CoreFoundation mode constant; both
        // observers were added to `self.run_loop` in `setup_control_flow_observers`.
        let mode = unsafe { kCFRunLoopCommonModes };
        self.run_loop.remove_observer(Some(&self.begin), mode);
        self.run_loop.remove_observer(Some(&self.end), mode);
        self.begin.invalidate();
        self.end.invalidate();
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
    _: *mut CFRunLoopObserver,
    activity: CFRunLoopActivity,
    panic_info: *mut c_void,
) {
    // SAFETY: `panic_info` is the `Weak<PanicInfo>` registered in `setup_control_flow_observers`.
    unsafe {
        control_flow_handler(panic_info, |panic_info| {
            if activity == CFRunLoopActivity::AfterWaiting
                && let Some(mtm) = MainThreadMarker::new()
                && let Some(delegate) = RuneApplicationDelegate::get(mtm)
            {
                delegate.wakeup(panic_info);
            }
        });
    }
}

unsafe extern "C-unwind" fn control_flow_end_handler(
    _: *mut CFRunLoopObserver,
    activity: CFRunLoopActivity,
    panic_info: *mut c_void,
) {
    // SAFETY: `panic_info` is the `Weak<PanicInfo>` registered in `setup_control_flow_observers`.
    unsafe {
        control_flow_handler(panic_info, |panic_info| {
            if activity == CFRunLoopActivity::BeforeWaiting
                && let Some(mtm) = MainThreadMarker::new()
                && let Some(delegate) = RuneApplicationDelegate::get(mtm)
            {
                delegate.cleared(panic_info);
            }
        });
    }
}

fn setup_control_flow_observers(mtm: MainThreadMarker, panic_info: Weak<PanicInfo>) -> RunLoopObservers {
    let run_loop = RunLoop::main(mtm);
    let begin_raw = Weak::into_raw(Weak::clone(&panic_info));
    let end_raw = Weak::into_raw(panic_info);
    let mut begin_ctx = CFRunLoopObserverContext {
        version: 0,
        info: begin_raw.cast_mut().cast(),
        retain: Some(retain_panic_info),
        release: Some(release_panic_info),
        copyDescription: None,
    };
    let mut end_ctx = CFRunLoopObserverContext {
        version: 0,
        info: end_raw.cast_mut().cast(),
        retain: Some(retain_panic_info),
        release: Some(release_panic_info),
        copyDescription: None,
    };
    // SAFETY: `CFRunLoopObserver::new` invokes `retain_panic_info` to take its own weak ref, so we
    // release our initial `into_raw` refs right after creation; `release_panic_info` drops CF's
    // refs when `RunLoopObservers` is dropped and invalidated.
    let (begin, end) = unsafe {
        let begin = run_loop.add_observer(
            CFRunLoopActivity::AfterWaiting.0,
            CFIndex::MIN,
            Some(control_flow_begin_handler),
            &raw mut begin_ctx,
        );
        let end = run_loop.add_observer(
            (CFRunLoopActivity::Exit | CFRunLoopActivity::BeforeWaiting).0,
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
    timer: CFRetained<CFRunLoopTimer>,
    start_instant: Instant,
    next_fire_date: Option<Instant>,
}

impl Drop for EventLoopWaker {
    fn drop(&mut self) {
        self.timer.invalidate();
    }
}

impl EventLoopWaker {
    pub(crate) fn new() -> Self {
        unsafe extern "C-unwind" fn wakeup_timer(_: *mut CFRunLoopTimer, _: *mut c_void) {}
        // SAFETY: Creating a repeating `CFRunLoopTimer` initially armed far in the future (`f64::MAX`)
        // and attaching it to the main `CFRunLoop`.
        let timer = unsafe {
            let timer = CFRunLoopTimer::new(
                None,
                f64::MAX,
                0.000_000_1,
                0,
                0,
                Some(wakeup_timer),
                ptr::null_mut(),
            )
            .expect("failed to create CFRunLoopTimer");
            CFRunLoop::main()
                .expect("main CFRunLoop must exist")
                .add_timer(Some(&timer), kCFRunLoopCommonModes);
            timer
        };
        Self { timer, start_instant: time::now(), next_fire_date: None }
    }

    pub(crate) fn stop(&mut self) {
        if self.next_fire_date.is_some() {
            self.next_fire_date = None;
            self.timer.set_next_fire_date(f64::MAX);
        }
    }

    pub(crate) fn start(&mut self) {
        if self.next_fire_date != Some(self.start_instant) {
            self.next_fire_date = Some(self.start_instant);
            self.timer.set_next_fire_date(f64::MIN);
        }
    }

    pub(crate) fn start_at(&mut self, instant: Option<Instant>) {
        let now = time::now();
        match instant {
            Some(target) if now >= target => self.start(),
            Some(target) => {
                if self.next_fire_date != Some(target) {
                    self.next_fire_date = Some(target);
                    let current = CFAbsoluteTimeGetCurrent();
                    let delta = target.saturating_duration_since(now).as_secs_f64();
                    self.timer.set_next_fire_date(current + delta);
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

#[derive(Clone, Debug)]
pub(crate) struct MacOsDisplayHandle;

impl PlatformDisplayHandle for MacOsDisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        // SAFETY: `AppKitDisplayHandle` holds no borrowed pointer and is valid process-wide.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

/// Non-generic thread-safe wrapper around a `CFRunLoopSource` used to wake the main run loop.
struct WakeSource(CFRetained<CFRunLoopSource>);

// SAFETY: `CFRunLoopSource::signal` and `CFRunLoopSource::invalidate` are documented thread-safe
// by Apple; `WakeSource` holds no non-Send generic payload.
unsafe impl Send for WakeSource {}
// SAFETY: Shared references only call thread-safe `CFRunLoopSource::signal`.
unsafe impl Sync for WakeSource {}

impl Drop for WakeSource {
    fn drop(&mut self) {
        self.0.invalidate();
    }
}

/// Thread-safe proxy waking the macOS main `CFRunLoop`; derives `Send + Sync` automatically iff
/// `T: Send` via `Mutex<mpsc::Sender<T>>` + `WakeSource`.
pub(crate) struct MacOsProxy<T: Send + 'static> {
    sender: Mutex<mpsc::Sender<T>>,
    source: WakeSource,
}

impl<T: Send + 'static> MacOsProxy<T> {
    fn new(sender: mpsc::Sender<T>) -> Self {
        unsafe extern "C-unwind" fn proxy_perform(_: *mut c_void) {}
        let rl = CFRunLoop::main().expect("main CFRunLoop must exist");
        let mut ctx = CFRunLoopSourceContext {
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
        // SAFETY: `ctx` is initialized with a valid perform callback; `CFRunLoopSource::new` copies it.
        let source = unsafe { CFRunLoopSource::new(None, CFIndex::MAX - 1, &raw mut ctx) }
            .expect("failed to create CFRunLoopSource");
        // SAFETY: `kCFRunLoopCommonModes` is a valid CoreFoundation mode constant.
        rl.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        rl.wake_up();
        Self { sender: Mutex::new(sender), source: WakeSource(source) }
    }
}

impl<T: Send + 'static> PlatformEventLoopProxy<T> for MacOsProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        let guard = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        guard.send(event).map_err(|mpsc::SendError(ev)| EventLoopClosed(ev))?;
        drop(guard);
        self.source.0.signal();
        if let Some(rl) = CFRunLoop::main() {
            rl.wake_up();
        }
        Ok(())
    }
}

pub(crate) struct MacOsActiveLoop {
    delegate: Retained<RuneApplicationDelegate>,
    pub(crate) mtm: MainThreadMarker,
}

pub(crate) fn make_active_loop(delegate: Retained<RuneApplicationDelegate>) -> ActiveEventLoop {
    let mtm = MainThreadMarker::from(&*delegate);
    ActiveEventLoop::new(Box::new(MacOsActiveLoop { delegate, mtm }))
}

impl PlatformActiveLoop for MacOsActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Box<dyn PlatformWindow>, OsError> {
        let win = MacOsWindow::new(&self.delegate, attrs, self.mtm)?;
        Ok(Box::new(win))
    }

    fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor {
        CustomCursor::from_source(source)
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
        let app = NSApplication::sharedApplication(self.mtm);
        if app.respondsToSelector(sel!(effectiveAppearance)) {
            Some(appearance_to_theme(&app.effectiveAppearance()))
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
        OwnedDisplayHandle::new(Arc::new(MacOsDisplayHandle))
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        MacOsDisplayHandle.display_handle()
    }

    fn hide_application(&self) {
        NSApplication::sharedApplication(self.mtm).hide(None);
    }

    fn hide_other_applications(&self) {
        NSApplication::sharedApplication(self.mtm).hideOtherApplications(None);
    }

    fn set_allows_automatic_window_tabbing(&self, enabled: bool) {
        NSWindow::setAllowsAutomaticWindowTabbing(enabled, self.mtm);
    }

    fn allows_automatic_window_tabbing(&self) -> bool {
        NSWindow::allowsAutomaticWindowTabbing(self.mtm)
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

        hooks::register_default_menu_installer(install_default_menu_hook);
        hooks::register_first_mouse_query(current_event_is_first_mouse);

        let app = NSApplication::sharedApplication(mtm);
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
        autoreleasepool(|_| {
            app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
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

impl<T: Send + 'static> PlatformEventLoop<T> for MacOsEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::new(Arc::new(MacOsProxy::new(self.sender.clone())))
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::new(Arc::new(MacOsDisplayHandle))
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

    fn run_app_dyn(
        self: Box<Self>,
        app_handler: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let receiver = Rc::clone(&self.receiver);
        let dispatch = move |event: Event<()>, active: &ActiveEventLoop| match event {
            Event::NewEvents(cause) => app_handler.new_events(active, cause),
            Event::Resumed => app_handler.resumed(active),
            Event::UserEvent(()) => {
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
            autoreleasepool(|_| {
                if self.delegate.is_launched() {
                    self.delegate.set_is_running(true);
                    self.delegate.dispatch_init_events();
                }

                self.app.run();

                if let Some(payload) = self.panic_info.take() {
                    resume_unwind(payload);
                }

                self.delegate.internal_exit();
            });
        });

        Ok(())
    }
}