//! macOS `NSApplicationDelegate` and main-thread event dispatch.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use rune_core::time::{self, Instant};
use rune_objc::app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSMenu, NSRunningApplication, NSWindow,
};
use rune_objc::foundation::{NSNotification, NSObject};
use rune_objc::{
    AnyObject, BOOL, Class, NSUInteger, Retained, Sel, Weak as ObjcWeak, class, from_objc_bool,
    ivar_offset, msg_send, msg_send_super, objc_bool, register_once, sel,
};

use super::event_loop::{
    EventHandler, EventLoopWaker, PanicInfo, RunLoop, make_active_loop, stop_app_immediately,
    stop_app_on_panic,
};
use super::hooks::{
    KeyEventMetadata, RestorationHandlerBlock, invoke_continue_user_activity_handler,
    invoke_did_fail_remote_notifications, invoke_did_receive_remote_notification,
    invoke_did_register_remote_notifications, invoke_dock_menu_provider, invoke_reopen_handler,
    invoke_should_terminate_handler,
};
pub(crate) use super::menu::{initialize_default_menu, install_default_menu_hook};
use super::objc::{
    ENC_BOOL_OBJ_BOOL, ENC_BOOL_OBJ_OBJ_BLK, ENC_OBJ_1, ENC_USIZE_OBJ, ENC_VOID_0, ENC_VOID_1,
    ENC_VOID_2,
    IVAR_NAME, add_ivars_slot, add_m, add_protocol, drop_ivars_on_main, impl_objc_subclass,
    read_ivars, take_ivars, write_ivars,
};
pub(crate) use super::send_event::override_send_event;
use super::send_event::store_device_events_mode;
use super::view::RuneView;
use super::window_delegate::RuneWindowDelegate;
use super::{DEVICE_ID, MainThreadMarker};
use crate::event::{DeviceEvent, Event, StartCause, WindowEvent};
use crate::event_loop::{ActiveEventLoop, ControlFlow, DeviceEvents};
use crate::window::WindowId;

#[derive(Debug)]
pub(crate) struct AppState {
    activation_policy: Option<NSApplicationActivationPolicy>,
    default_menu: bool,
    activate_ignoring_other_apps: bool,
    init_before_finish_launching: bool,
    init_dispatched: Cell<bool>,
    run_loop: RunLoop,
    event_handler: EventHandler,
    is_launched: Cell<bool>,
    is_running: Cell<bool>,
    exit: Cell<bool>,
    loop_exited: Cell<bool>,
    control_flow: Cell<ControlFlow>,
    device_events: Cell<DeviceEvents>,
    waker: RefCell<EventLoopWaker>,
    start_time: Cell<Option<Instant>>,
    pending_redraw: RefCell<Vec<WindowId>>,
    views: RefCell<Vec<(WindowId, ObjcWeak<RuneView>)>>,
    panic_info: Rc<PanicInfo>,
}

impl_objc_subclass!(RuneApplicationDelegate => NSObject);

static RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
static CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

#[inline]
unsafe fn delegate_ref<'a>(this: *mut AnyObject) -> Option<&'a RuneApplicationDelegate> {
    // SAFETY: Caller passes a live `RuneApplicationDelegate` receiver from `objc_msgSend`.
    unsafe { this.cast::<RuneApplicationDelegate>().as_ref() }
}

unsafe extern "C-unwind" fn imp_will_finish(
    this: *mut AnyObject,
    _cmd: Sel,
    _n: *mut NSNotification,
) {
    // SAFETY: Valid `RuneApplicationDelegate` receiver on the main thread.
    let del = unsafe { delegate_ref(this) };
    if let Some(del) = del {
        del.will_finish_launching();
    }
}

unsafe extern "C-unwind" fn imp_did_finish(
    this: *mut AnyObject,
    _cmd: Sel,
    _n: *mut NSNotification,
) {
    // SAFETY: Valid `RuneApplicationDelegate` receiver on the main thread.
    let del = unsafe { delegate_ref(this) };
    if let Some(del) = del {
        del.did_finish_launching();
    }
}

unsafe extern "C-unwind" fn imp_did_resign_active(
    _this: *mut AnyObject,
    _cmd: Sel,
    _n: *mut NSNotification,
) {
    super::quit_key::cancel_active();
}

unsafe extern "C-unwind" fn imp_will_terminate(
    this: *mut AnyObject,
    _cmd: Sel,
    _n: *mut NSNotification,
) {
    // SAFETY: Valid `RuneApplicationDelegate` receiver on the main thread.
    let del = unsafe { delegate_ref(this) };
    if let Some(del) = del {
        del.will_terminate();
    }
}

unsafe extern "C-unwind" fn imp_dock_menu(
    _this: *mut AnyObject,
    _cmd: Sel,
    _app: *mut NSApplication,
) -> *mut NSMenu {
    invoke_dock_menu_provider().map_or_else(ptr::null_mut, Retained::autorelease)
}

unsafe extern "C-unwind" fn imp_should_reopen(
    _this: *mut AnyObject,
    _cmd: Sel,
    _app: *mut NSApplication,
    has_visible: BOOL,
) -> BOOL {
    objc_bool(invoke_reopen_handler(from_objc_bool(has_visible)))
}

unsafe extern "C-unwind" fn imp_should_terminate(
    _this: *mut AnyObject,
    _cmd: Sel,
    _app: *mut NSApplication,
) -> NSUInteger {
    invoke_should_terminate_handler()
}

unsafe extern "C-unwind" fn imp_continue_user_activity(
    _this: *mut AnyObject,
    _cmd: Sel,
    _app: *mut NSApplication,
    user_activity: *const AnyObject,
    _restoration_handler: *const RestorationHandlerBlock,
) -> BOOL {
    // SAFETY: `user_activity` is null or a live `NSUserActivity *` passed by AppKit.
    let activity = unsafe { user_activity.as_ref() };
    objc_bool(activity.is_some_and(invoke_continue_user_activity_handler))
}

unsafe extern "C-unwind" fn imp_did_register_remote_notifications(
    _this: *mut AnyObject, _cmd: Sel, _app: *mut NSApplication, device_token: *mut AnyObject,
) {
    // SAFETY: `device_token` is null or a live `NSData *` passed by AppKit on the main thread.
    invoke_did_register_remote_notifications(unsafe { device_token.as_ref() });
}

unsafe extern "C-unwind" fn imp_did_fail_remote_notifications(
    _this: *mut AnyObject, _cmd: Sel, _app: *mut NSApplication, error: *mut AnyObject,
) {
    // SAFETY: `error` is null or a live `NSError *` passed by AppKit on the main thread.
    invoke_did_fail_remote_notifications(unsafe { error.as_ref() });
}

unsafe extern "C-unwind" fn imp_did_receive_remote_notification(
    _this: *mut AnyObject, _cmd: Sel, _app: *mut NSApplication, user_info: *mut AnyObject,
) {
    // SAFETY: `user_info` is null or a live `NSDictionary *` passed by AppKit on the main thread.
    invoke_did_receive_remote_notification(unsafe { user_info.as_ref() });
}

unsafe extern "C-unwind" fn imp_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let (_, offset) = RuneApplicationDelegate::class_and_offset();
    // SAFETY: `_rune_ivars` holds a null or `Box<AppState>` pointer; swapping to null before
    // `super dealloc` prevents use-after-free, and `drop_ivars_on_main` hops off-thread drops to
    // the main queue because `AppState` holds non-atomic `Rc`/`RefCell` state.
    unsafe {
        let raw = take_ivars::<AppState>(this, offset);
        if !raw.is_null() {
            store_device_events_mode(DeviceEvents::default());
            drop_ivars_on_main(raw);
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

impl RuneApplicationDelegate {
    fn class_and_offset() -> (&'static Class, isize) {
        *CLASS_AND_OFFSET.get_or_init(|| {
            let cls =
                register_once(&RAW_CLASS, class!(NSObject), c"RuneApplicationDelegate", |b| {
                    add_ivars_slot(b);
                    add_protocol(b, c"NSApplicationDelegate");
                    // SAFETY: Every IMP signature matches its `NSApplicationDelegate` selector ABI
                    // and type encoding (including `@?` for `restorationHandler:`).
                    unsafe {
                        add_m!(
                            b,
                            sel!(applicationWillFinishLaunching:),
                            imp_will_finish,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification),
                            ENC_VOID_1
                        );
                        add_m!(
                            b,
                            sel!(applicationDidFinishLaunching:),
                            imp_did_finish,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification),
                            ENC_VOID_1
                        );
                        add_m!(
                            b,
                            sel!(applicationDidResignActive:),
                            imp_did_resign_active,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification),
                            ENC_VOID_1
                        );
                        add_m!(
                            b,
                            sel!(applicationWillTerminate:),
                            imp_will_terminate,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSNotification),
                            ENC_VOID_1
                        );
                        add_m!(
                            b,
                            sel!(applicationDockMenu:),
                            imp_dock_menu,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication) -> *mut NSMenu,
                            ENC_OBJ_1
                        );
                        add_m!(
                            b,
                            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                            imp_should_reopen,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication, BOOL) -> BOOL,
                            ENC_BOOL_OBJ_BOOL
                        );
                        add_m!(
                            b,
                            sel!(applicationShouldTerminate:),
                            imp_should_terminate,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication) -> NSUInteger,
                            ENC_USIZE_OBJ
                        );
                        add_m!(
                            b,
                            sel!(application:continueUserActivity:restorationHandler:),
                            imp_continue_user_activity,
                            unsafe extern "C-unwind" fn(
                                *mut AnyObject,
                                Sel,
                                *mut NSApplication,
                                *const AnyObject,
                                *const RestorationHandlerBlock,
                            ) -> BOOL,
                            ENC_BOOL_OBJ_OBJ_BLK
                        );
                        type RemoteNotificationImp =
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication, *mut AnyObject);
                        add_m!(b, sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:), imp_did_register_remote_notifications, RemoteNotificationImp, ENC_VOID_2);
                        add_m!(b, sel!(application:didFailToRegisterForRemoteNotificationsWithError:), imp_did_fail_remote_notifications, RemoteNotificationImp, ENC_VOID_2);
                        add_m!(b, sel!(application:didReceiveRemoteNotification:), imp_did_receive_remote_notification, RemoteNotificationImp, ENC_VOID_2);
                        add_m!(
                            b,
                            sel!(dealloc),
                            imp_dealloc,
                            unsafe extern "C-unwind" fn(*mut AnyObject, Sel),
                            ENC_VOID_0
                        );
                    }
                });
            let offset = ivar_offset(cls, IVAR_NAME).expect("RuneApplicationDelegate _rune_ivars");
            (cls, offset)
        })
    }

    pub(crate) fn class() -> &'static Class {
        Self::class_and_offset().0
    }

    #[inline]
    fn ivars(&self) -> &AppState {
        let (_, offset) = Self::class_and_offset();
        // SAFETY: `RuneApplicationDelegate` is initialized with `AppState` in `new` and cleared
        // only in `-dealloc`.
        unsafe { read_ivars::<AppState>(self.as_objc_ptr(), offset) }
            .expect("RuneApplicationDelegate ivars missing")
    }

    #[inline]
    fn mtm(&self) -> MainThreadMarker {
        // SAFETY: `RuneApplicationDelegate` methods are invoked exclusively on the main thread.
        unsafe { MainThreadMarker::new_unchecked() }
    }

    pub(crate) fn new(
        mtm: MainThreadMarker,
        activation_policy: Option<NSApplicationActivationPolicy>,
        default_menu: bool,
        activate_ignoring_other_apps: bool,
        init_before_finish_launching: bool,
        panic_info: Rc<PanicInfo>,
    ) -> Retained<Self> {
        let (cls, offset) = Self::class_and_offset();
        store_device_events_mode(DeviceEvents::default());
        let state = AppState {
            activation_policy,
            default_menu,
            activate_ignoring_other_apps,
            init_before_finish_launching,
            init_dispatched: Cell::new(false),
            run_loop: RunLoop::main(mtm),
            event_handler: EventHandler::new(),
            is_launched: Cell::new(false),
            is_running: Cell::new(false),
            exit: Cell::new(false),
            loop_exited: Cell::new(false),
            control_flow: Cell::new(ControlFlow::default()),
            device_events: Cell::new(DeviceEvents::default()),
            waker: RefCell::new(EventLoopWaker::new()),
            start_time: Cell::new(None),
            pending_redraw: RefCell::new(Vec::new()),
            views: RefCell::new(Vec::new()),
            panic_info,
        };
        // SAFETY: `alloc` + writing `_rune_ivars` + designated `-[NSObject init]` returns a `+1`
        // `RuneApplicationDelegate` (or releases `raw` on failure, firing `imp_dealloc`).
        let inited: *mut Self = unsafe {
            let raw: *mut AnyObject = msg_send![cls, alloc];
            assert!(!raw.is_null(), "RuneApplicationDelegate alloc returned NULL");
            write_ivars(raw, offset, state);
            let obj: *mut AnyObject = msg_send![raw, init];
            obj.cast::<Self>()
        };
        // SAFETY: `inited` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(inited) }.expect("RuneApplicationDelegate init failed")
    }

    pub(crate) fn get(_mtm: MainThreadMarker) -> Option<Retained<Self>> {
        // SAFETY: `_mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        let delegate = app.delegate()?;
        Self::downcast_ref(&delegate).map(Self::retain)
    }

    fn will_finish_launching(&self) {
        if !self.ivars().init_before_finish_launching || self.ivars().activation_policy.is_some() {
            return;
        }
        // SAFETY: AppKit invokes `applicationWillFinishLaunching:` on the main thread.
        let app = unsafe { NSApplication::shared_application() };
        let is_bundled =
            NSRunningApplication::current_application().bundle_identifier().is_some();
        if !is_bundled && !app.set_activation_policy(NSApplicationActivationPolicy::Regular) {
            return;
        }
        if self.ivars().default_menu {
            initialize_default_menu(&app);
        }
        self.ivars().waker.borrow_mut().start();
        self.set_is_running(true);
        self.ivars().init_dispatched.set(true);
        self.dispatch_init_events();
    }

    fn did_finish_launching(&self) {
        self.ivars().is_launched.set(true);
        // SAFETY: AppKit invokes `applicationDidFinishLaunching:` on the main thread.
        let app = unsafe { NSApplication::shared_application() };
        if self.ivars().panic_info.is_panicking() { stop_app_immediately(&app); return; }

        if let Some(policy) = self.ivars().activation_policy {
            let _ = app.set_activation_policy(policy);
        } else if !self.ivars().init_dispatched.get() {
            let is_bundled =
                NSRunningApplication::current_application().bundle_identifier().is_some();
            if !is_bundled {
                let _ = app.set_activation_policy(NSApplicationActivationPolicy::Regular);
            }
        }

        if self.ivars().activate_ignoring_other_apps {
            window_activation_hack(&app);
            app.activate();
        }

        if !self.ivars().init_dispatched.get() {
            if self.ivars().default_menu {
                initialize_default_menu(&app);
            }
            self.ivars().waker.borrow_mut().start();
            self.set_is_running(true);
            self.dispatch_init_events();
        }
    }

    fn will_terminate(&self) {
        if super::hooks::should_defer_will_terminate() {
            return;
        }
        self.internal_exit();
        if let Some(payload) = self.ivars().panic_info.take() {
            if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
                // A panicking `Drop` on a caught `panic_any` payload must never unwind into AppKit.
                mem::forget(nested);
            }
            std::process::exit(101);
        }
    }

    pub(crate) fn set_event_handler<'h, R>(
        &self,
        handler: impl FnMut(Event<()>, &ActiveEventLoop) + 'h,
        closure: impl FnOnce() -> R,
    ) -> R {
        self.ivars().event_handler.set(handler, closure)
    }

    pub(crate) fn internal_exit(&self) {
        if self.ivars().loop_exited.replace(true) {
            return;
        }
        if !self.ivars().panic_info.is_panicking() {
            self.handle_event(Event::LoopExiting);
        }
        super::quit_key::teardown();
        store_device_events_mode(DeviceEvents::default());
        self.set_is_running(false);
    }

    pub(crate) fn is_launched(&self) -> bool {
        self.ivars().is_launched.get()
    }

    pub(crate) fn set_is_running(&self, value: bool) {
        self.ivars().is_running.set(value);
    }

    pub(crate) fn is_running(&self) -> bool {
        self.ivars().is_running.get()
    }

    pub(crate) fn exit(&self) {
        self.ivars().exit.set(true);
    }

    pub(crate) fn exiting(&self) -> bool {
        self.ivars().exit.get()
    }

    pub(crate) fn set_control_flow(&self, value: ControlFlow) {
        self.ivars().control_flow.set(value);
    }

    pub(crate) fn control_flow(&self) -> ControlFlow {
        self.ivars().control_flow.get()
    }

    pub(crate) fn set_device_events(&self, allowed: DeviceEvents) {
        self.ivars().device_events.set(allowed);
        store_device_events_mode(allowed);
    }

    pub(crate) fn allows_device_events(&self) -> bool {
        device_events_allowed(self.ivars().device_events.get(), || {
            // SAFETY: `RuneApplicationDelegate` runs on the main thread.
            let app = unsafe { NSApplication::shared_application() };
            app.key_window().is_some()
        })
    }

    pub(crate) fn maybe_queue_window_event(&self, window_id: WindowId, event: WindowEvent) {
        self.maybe_queue_event(Event::WindowEvent { window_id, event });
    }

    /// Dispatches a keyboard press event paired 1:1 with its per-key `KeyEventMetadata`,
    /// preserving strict FIFO ordering even when reentrantly deferred onto the main run loop.
    pub(crate) fn dispatch_keyboard_event(
        &self,
        view: &RuneView,
        window_id: WindowId,
        event: WindowEvent,
        meta: KeyEventMetadata,
    ) {
        if self.ivars().loop_exited.get() {
            return;
        }
        struct ActiveMetaGuard<'a>(&'a RuneView, KeyEventMetadata);
        impl Drop for ActiveMetaGuard<'_> {
            fn drop(&mut self) {
                let prev = std::mem::take(&mut self.1);
                self.0.view_state().key_meta.borrow_mut().restore(prev);
            }
        }

        if !self.ivars().event_handler.in_use() {
            let prev = view.view_state().key_meta.borrow_mut().activate_immediate(meta);
            let _guard = ActiveMetaGuard(view, prev);
            self.handle_event(Event::WindowEvent { window_id, event });
        } else {
            view.view_state().key_meta.borrow_mut().push_deferred(meta);
            let this = self.retain();
            let view = view.retain();
            self.ivars().run_loop.queue_closure(move || {
                let prev = view.view_state().key_meta.borrow_mut().activate_deferred();
                let _guard = ActiveMetaGuard(&view, prev);
                this.handle_event(Event::WindowEvent { window_id, event });
            });
        }
    }

    pub(crate) fn handle_window_event(&self, window_id: WindowId, event: WindowEvent) {
        self.handle_event(Event::WindowEvent { window_id, event });
    }

    pub(crate) fn maybe_queue_device_event(&self, event: DeviceEvent) {
        self.maybe_queue_event(Event::DeviceEvent { device_id: DEVICE_ID, event });
    }

    pub(crate) fn handle_redraw(&self, window_id: WindowId) {
        if !self.ivars().event_handler.in_use() {
            self.handle_event(Event::WindowEvent {
                window_id,
                event: WindowEvent::RedrawRequested,
            });
        }
    }

    pub(crate) fn register_view(&self, window_id: WindowId, view: &RuneView) {
        let mut views = self.ivars().views.borrow_mut();
        views.retain(|(id, weak)| *id != window_id && weak.load().is_some());
        views.push((window_id, ObjcWeak::new(view)));
    }

    pub(crate) fn view_by_id(&self, window_id: WindowId) -> Option<Retained<RuneView>> {
        self.ivars()
            .views
            .borrow()
            .iter()
            .find_map(|(id, weak)| (*id == window_id).then(|| weak.load()).flatten())
    }

    pub(crate) fn queue_redraw(&self, window_id: WindowId) {
        let mut pending = self.ivars().pending_redraw.borrow_mut();
        if !pending.contains(&window_id) {
            pending.push(window_id);
        }
        self.ivars().run_loop.wakeup();
    }

    pub(crate) fn event_handler_in_use(&self) -> bool {
        self.ivars().event_handler.in_use()
    }

    pub(crate) fn maybe_queue_event(&self, event: Event<()>) {
        if self.ivars().loop_exited.get() {
            return;
        }
        if !self.ivars().event_handler.in_use() {
            self.handle_event(event);
        } else {
            let this = self.retain();
            self.ivars().run_loop.queue_closure(move || this.handle_event(event));
        }
    }

    pub(crate) fn handle_event(&self, event: Event<()>) {
        if self.ivars().panic_info.is_panicking() {
            return;
        }
        let mtm = self.mtm();
        let active = make_active_loop(self.retain(), mtm);
        let panic_info = Rc::downgrade(&self.ivars().panic_info);
        let event_handler = &self.ivars().event_handler;
        stop_app_on_panic(mtm, panic_info, AssertUnwindSafe(|| {
            event_handler.handle_event(event, &active);
        }));
    }

    pub(crate) fn dispatch_init_events(&self) {
        self.handle_event(Event::NewEvents(StartCause::Init));
        self.handle_event(Event::Resumed);
    }

    pub(crate) fn wakeup(&self, panic_info: Weak<PanicInfo>) {
        let Some(panic_info) = panic_info.upgrade() else {
            return;
        };
        if panic_info.is_panicking() {
            // SAFETY: `wakeup` runs on the main thread from the main `CFRunLoop` observer.
            let app = unsafe { NSApplication::shared_application() };
            stop_app_immediately(&app);
            return;
        }
        if !self.ivars().event_handler.ready() || !self.is_running() { return; }
        let Some(start) = self.ivars().start_time.get() else {
            return;
        };
        let cause = match self.control_flow() {
            ControlFlow::Poll => StartCause::Poll,
            ControlFlow::Wait => StartCause::WaitCancelled { start, requested_resume: None },
            ControlFlow::WaitUntil(requested_resume) => {
                if time::now() >= requested_resume {
                    StartCause::ResumeTimeReached { start, requested_resume }
                } else {
                    StartCause::WaitCancelled { start, requested_resume: Some(requested_resume) }
                }
            }
        };
        self.handle_event(Event::NewEvents(cause));
    }

    pub(crate) fn cleared(&self, panic_info: Weak<PanicInfo>) {
        let Some(panic_info) = panic_info.upgrade() else {
            return;
        };
        if panic_info.is_panicking() {
            // SAFETY: `cleared` runs on the main thread from the main `CFRunLoop` observer.
            // Retry stopping once `NSApplication.isRunning` is true or a nested mode exits.
            let app = unsafe { NSApplication::shared_application() };
            stop_app_immediately(&app);
            return;
        }
        if !self.ivars().event_handler.ready() || !self.is_running() {
            return;
        }

        self.handle_event(Event::UserEvent(()));

        drain_pending_redraw(&self.ivars().pending_redraw, |window_id| {
            self.handle_event(Event::WindowEvent {
                window_id,
                event: WindowEvent::RedrawRequested,
            });
        });

        self.handle_event(Event::AboutToWait);

        if self.exiting() {
            // SAFETY: `cleared` runs on the main thread from the main `CFRunLoop` observer.
            let app = unsafe { NSApplication::shared_application() };
            stop_app_immediately(&app);
        }

        let now = time::now();
        self.ivars().start_time.set(Some(now));
        let has_pending_redraw = !self.exiting()
            && !panic_info.is_panicking()
            && !self.ivars().pending_redraw.borrow().is_empty();
        let deadline = cleared_wake_deadline(self.control_flow(), now, has_pending_redraw);
        self.ivars().waker.borrow_mut().start_at(deadline);
    }
}

/// Finds a live [`RuneView`] by its [`WindowId`] on the AppKit main thread.
pub(crate) fn find_view(window_id: WindowId) -> Option<Retained<RuneView>> {
    let mtm = MainThreadMarker::new()?;
    RuneApplicationDelegate::get(mtm)?.view_by_id(window_id)
}

pub(crate) fn take_key_commands(window_id: WindowId) -> Vec<String> {
    find_view(window_id).map_or_else(Vec::new, |v| v.take_key_commands())
}

pub(crate) fn take_quick_look(window_id: WindowId) -> Option<(f64, f64)> {
    find_view(window_id).and_then(|v| v.take_quick_look())
}

pub(crate) fn set_fn_key_tracking(window_id: WindowId, enabled: bool) {
    if let Some(view) = find_view(window_id) {
        view.set_fn_key_tracking(enabled);
    }
}

pub(crate) fn take_fn_key_transitions(window_id: WindowId) -> Vec<bool> {
    find_view(window_id).map_or_else(Vec::new, |v| v.take_fn_key_transitions())
}

pub(crate) fn clear_media_key_tracking(window_id: WindowId) {
    if let Some(view) = find_view(window_id) {
        view.set_media_key_tracking(None);
    }
}

/// Drains queued redraws without holding a borrow across `f`, recycling the cleared buffer.
pub(super) fn drain_pending_redraw(slot: &RefCell<Vec<WindowId>>, mut f: impl FnMut(WindowId)) {
    struct RestoreGuard<'a>(&'a RefCell<Vec<WindowId>>, Vec<WindowId>);
    impl Drop for RestoreGuard<'_> {
        fn drop(&mut self) { restore_pending_redraw(self.0, mem::take(&mut self.1)); }
    }
    if slot.borrow().is_empty() {
        return;
    }
    let taken = mem::take(&mut *slot.borrow_mut());
    let guard = RestoreGuard(slot, taken);
    for &window_id in &guard.1 { f(window_id); }
}

/// Returns a drained redraw buffer to `slot` when empty, trimming oversized allocations.
pub(super) fn restore_pending_redraw(slot: &RefCell<Vec<WindowId>>, mut buf: Vec<WindowId>) {
    const PENDING_REDRAW_MAX_CAP: usize = 64;
    const PENDING_REDRAW_SHRINK_CAP: usize = 16;
    buf.clear();
    if buf.capacity() > PENDING_REDRAW_MAX_CAP { buf.shrink_to(PENDING_REDRAW_SHRINK_CAP); }
    if let Ok(mut pending) = slot.try_borrow_mut()
        && pending.is_empty()
        && buf.capacity() > pending.capacity()
    {
        *pending = buf;
    }
}

/// Computes the `EventLoopWaker` deadline at the end of a `kCFRunLoopBeforeWaiting` turn.
///
/// When a redraw was queued after `pending_redraw` was drained (for example during
/// `Event::AboutToWait` or `WindowEvent::RedrawRequested`), `CFRunLoopWakeUp` alone is a no-op
/// because Core Foundation has not marked the run loop sleeping yet; arming the timer for `now`
/// ensures the loop wakes immediately on the next turn instead of sleeping in `mach_msg`.
#[inline]
pub(crate) fn cleared_wake_deadline(
    control_flow: ControlFlow,
    now: Instant,
    has_pending_redraw: bool,
) -> Option<Instant> {
    if has_pending_redraw {
        return Some(now);
    }
    match control_flow {
        ControlFlow::Wait => None,
        ControlFlow::Poll => Some(now),
        ControlFlow::WaitUntil(instant) => Some(instant),
    }
}

#[inline]
pub(crate) fn device_events_allowed(policy: DeviceEvents, is_active: impl FnOnce() -> bool) -> bool {
    match policy {
        DeviceEvents::Never => false,
        DeviceEvents::Always => true,
        DeviceEvents::WhenFocused => is_active(),
    }
}

#[inline]
pub(crate) fn should_activate_window_on_launch(
    visible: bool,
    already_key: bool,
    can_become_key: bool,
    wants_initial_activation: bool,
) -> bool {
    visible && !already_key && can_become_key && wants_initial_activation
}

fn window_activation_hack(app: &NSApplication) {
    for obj in app.windows().to_vec() {
        // SAFETY: Every element of `NSApplication.windows` is an `NSWindow`.
        let window = unsafe { obj.cast::<NSWindow>() };
        let visible = window.is_visible();
        let already_key = visible && window.is_key_window();
        let can_become_key = if visible && !already_key {
            // SAFETY: `window` is a live `NSWindow`; `canBecomeKeyWindow` returns `BOOL`.
            let ok: BOOL = unsafe { msg_send![&*window, canBecomeKeyWindow] };
            from_objc_bool(ok)
        } else {
            false
        };
        if !can_become_key {
            continue;
        }
        let wants_initial_activation = window.delegate().is_none_or(|delegate| {
            RuneWindowDelegate::downcast_ref(&delegate)
                .is_none_or(RuneWindowDelegate::wants_initial_activation)
        });
        if should_activate_window_on_launch(
            visible,
            already_key,
            can_become_key,
            wants_initial_activation,
        ) {
            window.make_key_and_order_front(None);
        }
    }
}
