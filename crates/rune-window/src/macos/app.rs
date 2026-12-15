//! macOS `NSApplicationDelegate`, `sendEvent:` override, and default Application menu.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::mem;
use std::panic::AssertUnwindSafe;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};
use rune_core::time::{self, Instant};

use objc2::rc::{Retained, Weak as ObjcWeak};
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSEvent,
    NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSRunningApplication,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSProcessInfo, NSString, NSUInteger, ns_string,
};

use super::DEVICE_ID;
use super::event_loop::{
    EventHandler, EventLoopWaker, PanicInfo, RunLoop, make_active_loop, notify_windows_of_exit,
    stop_app_immediately, stop_app_on_panic,
};
use super::hooks::{
    KeyEventMetadata, RestorationHandlerBlock, invoke_continue_user_activity_handler,
    invoke_dock_menu_provider, invoke_reopen_handler, invoke_should_terminate_handler,
};
use super::view::RuneView;
use super::window_delegate::RuneWindowDelegate;
use crate::event::{DeviceEvent, ElementState, Event, StartCause, WindowEvent};
use crate::event_loop::{ActiveEventLoop, ControlFlow, DeviceEvents};
use crate::window::WindowId;

type SendEventFn = extern "C-unwind" fn(&NSApplication, Sel, &NSEvent);

static ORIG_SEND_EVENT: AtomicUsize = AtomicUsize::new(0);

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
    control_flow: Cell<ControlFlow>,
    device_events: Cell<DeviceEvents>,
    waker: RefCell<EventLoopWaker>,
    start_time: Cell<Option<Instant>>,
    pending_redraw: RefCell<Vec<WindowId>>,
    views: RefCell<Vec<(WindowId, ObjcWeak<RuneView>)>>,
    panic_info: Rc<PanicInfo>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneApplicationDelegate"]
    #[ivars = AppState]
    #[derive(Debug)]
    pub(crate) struct RuneApplicationDelegate;

    unsafe impl NSObjectProtocol for RuneApplicationDelegate {}

    unsafe impl NSApplicationDelegate for RuneApplicationDelegate {
        #[unsafe(method(applicationWillFinishLaunching:))]
        fn app_will_finish_launching(&self, _notification: &NSNotification) {
            self.will_finish_launching();
        }

        #[unsafe(method(applicationDidFinishLaunching:))]
        fn app_did_finish_launching(&self, _notification: &NSNotification) {
            self.did_finish_launching();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn app_will_terminate(&self, _notification: &NSNotification) {
            self.will_terminate();
        }
    }

    impl RuneApplicationDelegate {
        #[unsafe(method_id(applicationDockMenu:))]
        fn app_dock_menu(&self, _app: &NSApplication) -> Option<Retained<NSMenu>> {
            invoke_dock_menu_provider(MainThreadMarker::from(self))
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn app_should_handle_reopen(
            &self,
            _app: &NSApplication,
            has_visible_windows: bool,
        ) -> bool {
            invoke_reopen_handler(has_visible_windows)
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn app_should_terminate(&self, _app: &NSApplication) -> NSUInteger {
            invoke_should_terminate_handler()
        }

        #[unsafe(method(application:continueUserActivity:restorationHandler:))]
        fn app_continue_user_activity(
            &self,
            _app: &NSApplication,
            user_activity: Option<&AnyObject>,
            _restoration_handler: Option<&RestorationHandlerBlock>,
        ) -> bool {
            user_activity.is_some_and(invoke_continue_user_activity_handler)
        }
    }
);

impl RuneApplicationDelegate {
    pub(crate) fn new(
        mtm: MainThreadMarker,
        activation_policy: Option<NSApplicationActivationPolicy>,
        default_menu: bool,
        activate_ignoring_other_apps: bool,
        init_before_finish_launching: bool,
        panic_info: Rc<PanicInfo>,
    ) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(AppState {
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
            control_flow: Cell::new(ControlFlow::default()),
            device_events: Cell::new(DeviceEvents::default()),
            waker: RefCell::new(EventLoopWaker::new()),
            start_time: Cell::new(None),
            pending_redraw: RefCell::new(Vec::new()),
            views: RefCell::new(Vec::new()),
            panic_info,
        });
        // SAFETY: Designated `-[NSObject init]` on freshly allocated `RuneApplicationDelegate`.
        unsafe { msg_send![super(this), init] }
    }

    pub(crate) fn get(mtm: MainThreadMarker) -> Option<Retained<Self>> {
        let app = NSApplication::sharedApplication(mtm);
        let delegate = app.delegate()?;
        if delegate.isKindOfClass(Self::class()) {
            // SAFETY: Verified `isKindOfClass(RuneApplicationDelegate::class())` above.
            Some(unsafe { Retained::cast_unchecked(delegate) })
        } else {
            None
        }
    }

    fn will_finish_launching(&self) {
        if !self.ivars().init_before_finish_launching || self.ivars().activation_policy.is_some() {
            return;
        }
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);
        let is_bundled = NSRunningApplication::currentApplication().bundleIdentifier().is_some();
        if !is_bundled && !app.setActivationPolicy(NSApplicationActivationPolicy::Regular) {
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
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);

        if let Some(policy) = self.ivars().activation_policy {
            app.setActivationPolicy(policy);
        } else if !self.ivars().init_dispatched.get() {
            let is_bundled =
                NSRunningApplication::currentApplication().bundleIdentifier().is_some();
            if !is_bundled {
                app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
            }
        }

        if self.ivars().activate_ignoring_other_apps {
            window_activation_hack(&app);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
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
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);
        notify_windows_of_exit(&app);
        self.internal_exit();
    }

    pub(crate) fn set_event_handler<'h, R>(
        &self,
        handler: impl FnMut(Event<()>, &ActiveEventLoop) + 'h,
        closure: impl FnOnce() -> R,
    ) -> R {
        self.ivars().event_handler.set(handler, closure)
    }

    pub(crate) fn internal_exit(&self) {
        if !self.ivars().panic_info.is_panicking() {
            self.handle_event(Event::LoopExiting);
        }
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
    }

    pub(crate) fn allows_device_events(&self) -> bool {
        device_events_allowed(self.ivars().device_events.get(), || {
            let mtm = MainThreadMarker::from(self);
            NSApplication::sharedApplication(mtm).keyWindow().is_some()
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

    fn maybe_queue_event(&self, event: Event<()>) {
        if !self.ivars().event_handler.in_use() {
            self.handle_event(event);
        } else {
            let this = self.retain();
            self.ivars().run_loop.queue_closure(move || this.handle_event(event));
        }
    }

    fn handle_event(&self, event: Event<()>) {
        if self.ivars().panic_info.is_panicking() {
            return;
        }
        let mtm = MainThreadMarker::from(self);
        let active = make_active_loop(self.retain());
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
        if panic_info.is_panicking() || !self.ivars().event_handler.ready() || !self.is_running() {
            return;
        }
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
        let mtm = MainThreadMarker::from(self);
        let Some(panic_info) = panic_info.upgrade() else {
            return;
        };
        if panic_info.is_panicking() || !self.ivars().event_handler.ready() || !self.is_running() {
            return;
        }

        self.handle_event(Event::UserEvent(()));

        let redraws = mem::take(&mut *self.ivars().pending_redraw.borrow_mut());
        for window_id in redraws {
            self.handle_event(Event::WindowEvent {
                window_id,
                event: WindowEvent::RedrawRequested,
            });
        }

        self.handle_event(Event::AboutToWait);

        if self.exiting() {
            let app = NSApplication::sharedApplication(mtm);
            stop_app_immediately(&app);
            notify_windows_of_exit(&app);
        }

        let now = time::now();
        self.ivars().start_time.set(Some(now));
        let deadline = match self.control_flow() {
            ControlFlow::Wait => None,
            ControlFlow::Poll => Some(now),
            ControlFlow::WaitUntil(instant) => Some(instant),
        };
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

/// Hook registered for [`crate::platform::macos::install_default_menu`].
pub(crate) fn install_default_menu_hook() {
    if let Some(mtm) = MainThreadMarker::new() {
        initialize_default_menu(&NSApplication::sharedApplication(mtm));
    }
}

/// Installs the standard 8-item macOS Application menu (`About`, `Services`, `Hide`, `Hide Others`,
/// `Show All`, `Quit`) on `app`.
pub(crate) fn initialize_default_menu(app: &NSApplication) {
    let mtm = MainThreadMarker::from(app);
    let menubar = NSMenu::new(mtm);
    let app_menu_item = NSMenuItem::new(mtm);
    menubar.addItem(&app_menu_item);

    let app_menu = NSMenu::new(mtm);
    let process_name = NSProcessInfo::processInfo().processName();

    let about_title = ns_string!("About ").stringByAppendingString(&process_name);
    let about_item =
        make_menu_item(mtm, &about_title, Some(sel!(orderFrontStandardAboutPanel:)), "", None);

    let services_menu = NSMenu::new(mtm);
    let services_item = make_menu_item(mtm, ns_string!("Services"), None, "", None);
    services_item.setSubmenu(Some(&services_menu));

    let sep_first = NSMenuItem::separatorItem(mtm);

    let hide_title = ns_string!("Hide ").stringByAppendingString(&process_name);
    let hide_item = make_menu_item(mtm, &hide_title, Some(sel!(hide:)), "h", None);

    let hide_others_item = make_menu_item(
        mtm,
        ns_string!("Hide Others"),
        Some(sel!(hideOtherApplications:)),
        "h",
        Some(NSEventModifierFlags::Option | NSEventModifierFlags::Command),
    );

    let show_all_item =
        make_menu_item(mtm, ns_string!("Show All"), Some(sel!(unhideAllApplications:)), "", None);

    let sep_second = NSMenuItem::separatorItem(mtm);

    let quit_title = ns_string!("Quit ").stringByAppendingString(&process_name);
    let quit_item = make_menu_item(mtm, &quit_title, Some(sel!(terminate:)), "q", None);

    app_menu.addItem(&about_item);
    app_menu.addItem(&sep_first);
    app_menu.addItem(&services_item);
    app_menu.addItem(&hide_item);
    app_menu.addItem(&hide_others_item);
    app_menu.addItem(&show_all_item);
    app_menu.addItem(&sep_second);
    app_menu.addItem(&quit_item);
    app_menu_item.setSubmenu(Some(&app_menu));

    app.setServicesMenu(Some(&services_menu));
    app.setMainMenu(Some(&menubar));
}

fn make_menu_item(
    mtm: MainThreadMarker,
    title: &NSString,
    selector: Option<Sel>,
    key: &str,
    masks: Option<NSEventModifierFlags>,
) -> Retained<NSMenuItem> {
    let key_ns = NSString::from_str(key);
    // SAFETY: `NSMenuItem` designated initializer on the main thread with valid title/key strings.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), title, selector, &key_ns)
    };
    if let Some(masks) = masks {
        item.setKeyEquivalentModifierMask(masks);
    }
    item
}

extern "C-unwind" fn send_event(app: &NSApplication, sel: Sel, event: &NSEvent) {
    let mtm = MainThreadMarker::from(app);
    // Track Fn (Globe) key transitions at app dispatch so hosted native first responders
    // cannot swallow `flagsChanged:` before `RuneView` sees it.
    if event.r#type() == NSEventType::FlagsChanged
        && event.keyCode() == 0x3f
        && let Some(target_window) = event.window(mtm).or_else(|| app.keyWindow())
        && let Some(content_view) = target_window.contentView()
        && let Some(rune_view) = content_view.downcast_ref::<RuneView>()
    {
        rune_view.record_fn_flags_changed(event);
    }

    // Hardware media keys (`NSEventType::SystemDefined`) route to the active RuneView when armed.
    if event.r#type() == NSEventType::SystemDefined
        && let Some(key_window) = app.keyWindow()
        && let Some(content_view) = key_window.contentView()
        && let Some(rune_view) = content_view.downcast_ref::<RuneView>()
        && rune_view.handle_system_defined_event(event)
    {
        return;
    }

    // AppKit suppresses `keyUp:` while Cmd is held; forward directly to the key window.
    if event.r#type() == NSEventType::KeyUp
        && event.modifierFlags().contains(NSEventModifierFlags::Command)
    {
        if let Some(key_window) = app.keyWindow() {
            key_window.sendEvent(event);
        }
        return;
    }

    if let Some(delegate) = RuneApplicationDelegate::get(mtm) {
        maybe_dispatch_device_event(&delegate, event);
    }

    let orig_addr = ORIG_SEND_EVENT.load(Ordering::Acquire);
    if orig_addr != 0 {
        // SAFETY: `ORIG_SEND_EVENT` was populated from `NSApplication`'s `sendEvent:` IMP before
        // installing `send_event`, sharing the exact `SendEventFn` ABI.
        let original: SendEventFn = unsafe { mem::transmute(orig_addr) };
        original(app, sel, event);
    }
}

/// Overrides `-[NSApplication sendEvent:]` once per process to fix Cmd+`keyUp:` and emit device
/// events without replacing the user's `NSApplication` class.
pub(crate) fn override_send_event(global_app: &NSApplication) {
    if ORIG_SEND_EVENT.load(Ordering::Acquire) != 0 {
        return;
    }
    let class = global_app.class();
    let Some(method) = class.instance_method(sel!(sendEvent:)) else {
        return;
    };
    // SAFETY: `send_event` matches `-[NSApplication sendEvent:]` ABI (`void (*)(id, SEL, id)`).
    let overridden = unsafe { mem::transmute::<SendEventFn, Imp>(send_event) };
    // SAFETY: Swapping `sendEvent:` on the main thread and recording the previous IMP atomically.
    let original = unsafe { method.set_implementation(overridden) };
    ORIG_SEND_EVENT.store(original as usize, Ordering::Release);
}

fn maybe_dispatch_device_event(delegate: &RuneApplicationDelegate, event: &NSEvent) {
    if !delegate.allows_device_events() {
        return;
    }
    match event.r#type() {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::OtherMouseDragged
        | NSEventType::RightMouseDragged => {
            let delta_x = event.deltaX();
            let delta_y = event.deltaY();
            if delta_x != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::Motion { axis: 0, value: delta_x });
            }
            if delta_y != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::Motion { axis: 1, value: delta_y });
            }
            if delta_x != 0.0 || delta_y != 0.0 {
                delegate.maybe_queue_device_event(DeviceEvent::MouseMotion {
                    delta: (delta_x, delta_y),
                });
            }
        }
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            delegate.maybe_queue_device_event(DeviceEvent::Button {
                button: event.buttonNumber() as u32,
                state: ElementState::Pressed,
            });
        }
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            delegate.maybe_queue_device_event(DeviceEvent::Button {
                button: event.buttonNumber() as u32,
                state: ElementState::Released,
            });
        }
        _ => {}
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
    for window in app.windows() {
        let visible = window.isVisible();
        let already_key = visible && window.isKeyWindow();
        let can_become_key = visible && !already_key && window.canBecomeKeyWindow();
        if !can_become_key {
            continue;
        }
        let wants_initial_activation = window.delegate().is_none_or(|delegate| {
            if delegate.isKindOfClass(RuneWindowDelegate::class()) {
                // SAFETY: Verified `isKindOfClass(RuneWindowDelegate::class())` above.
                let delegate: Retained<RuneWindowDelegate> =
                    unsafe { Retained::cast_unchecked(delegate) };
                delegate.wants_initial_activation()
            } else {
                true
            }
        });
        if should_activate_window_on_launch(
            visible,
            already_key,
            can_become_key,
            wants_initial_activation,
        ) {
            window.makeKeyAndOrderFront(None);
        }
    }
}