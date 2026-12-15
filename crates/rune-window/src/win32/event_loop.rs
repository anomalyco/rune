//! Win32 event loop, cloaked thread-event-target helper HWND, high-res waitable timer, and runner.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::panic;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, WindowsDisplayHandle};
use rune_core::time::{Instant, now};
use windows::Win32::Foundation::{GetLastError, HANDLE, HWND, LPARAM, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThreadId, INFINITE,
    SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GWL_STYLE, GWL_USERDATA, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW,
    QS_ALLINPUT, RegisterClassExW, RegisterWindowMessageA, TranslateMessage, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPED, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::{BOOL, PCSTR, PCWSTR};

use crate::backend::{
    PlatformActiveLoop, PlatformDisplayHandle, PlatformEventLoop, PlatformEventLoopProxy,
    PlatformWindow,
};
use crate::cursor::{CustomCursor, CustomCursorSource};
use crate::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, DeviceEvents, EventLoop, EventLoopBuilder,
    EventLoopClosed, EventLoopError, EventLoopProxy, OsError, OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::window::{Theme, WindowAttributes, WindowId};

use super::dark_mode::should_use_dark_mode;
use super::dpi::become_dpi_aware;
use super::monitor::{available_monitors, primary_monitor};
use super::raw_input;
use super::window::Win32Window;
use super::wndproc::{ThreadMsgTargetData, thread_event_target_callback};
use super::{SendHwnd, encode_wide, get_instance_handle, set_window_long};

pub(crate) type PanicError = Box<dyn Any + Send + 'static>;
pub(crate) type EventLoopRunnerShared = Rc<EventLoopRunner>;
pub(crate) type ThreadExecFn = Box<Box<dyn FnMut()>>;

/// Lazily registered Win32 custom message identifier.
pub(crate) struct LazyMessageId {
    id: AtomicU32,
    name: &'static [u8],
}

impl LazyMessageId {
    const fn new(name: &'static [u8]) -> Self {
        Self { id: AtomicU32::new(0), name }
    }

    pub(crate) fn get(&self) -> u32 {
        let cached = self.id.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        debug_assert!(self.name.last() == Some(&0));
        // SAFETY: `self.name` is a static NUL-terminated ASCII string.
        let id = unsafe { RegisterWindowMessageA(PCSTR(self.name.as_ptr())) };
        assert_ne!(id, 0, "RegisterWindowMessageA failed");
        self.id.store(id, Ordering::Relaxed);
        id
    }
}

pub(crate) static USER_EVENT_MSG_ID: LazyMessageId = LazyMessageId::new(b"Rune::WakeupMsg\0");
pub(crate) static EXEC_MSG_ID: LazyMessageId = LazyMessageId::new(b"Rune::ExecMsg\0");
pub(crate) static DESTROY_MSG_ID: LazyMessageId = LazyMessageId::new(b"Rune::DestroyMsg\0");
pub(crate) static SET_RETAIN_STATE_ON_SIZE_MSG_ID: LazyMessageId =
    LazyMessageId::new(b"Rune::SetRetainStateOnSize\0");
pub(crate) static TASKBAR_CREATED_MSG_ID: LazyMessageId = LazyMessageId::new(b"TaskbarCreated\0");

/// Internal event dispatched through [`EventLoopRunner`] to [`ApplicationHandler`].
pub(crate) enum InternalEvent {
    NewEvents(StartCause),
    Resumed,
    WindowEvent { window_id: WindowId, event: WindowEvent },
    DeviceEvent { device_id: DeviceId, event: DeviceEvent },
    UserEvent,
    AboutToWait,
    LoopExiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerState {
    Uninitialized,
    Idle,
    HandlingMainEvents,
    Destroyed,
}

type HandlerBox = Box<dyn FnMut(InternalEvent)>;

/// Single-threaded event dispatcher with re-entrant buffering and panic capture.
pub(crate) struct EventLoopRunner {
    control_flow: Cell<ControlFlow>,
    exit: Cell<Option<i32>>,
    runner_state: Cell<RunnerState>,
    last_events_cleared: Cell<Instant>,
    event_handler: Cell<Option<HandlerBox>>,
    event_buffer: RefCell<VecDeque<InternalEvent>>,
    panic_error: Cell<Option<PanicError>>,
}

impl EventLoopRunner {
    pub(crate) fn new() -> Self {
        Self {
            control_flow: Cell::new(ControlFlow::default()),
            exit: Cell::new(None),
            runner_state: Cell::new(RunnerState::Uninitialized),
            last_events_cleared: Cell::new(now()),
            event_handler: Cell::new(None),
            event_buffer: RefCell::new(VecDeque::new()),
            panic_error: Cell::new(None),
        }
    }

    /// Installs the active event handler; caller MUST clear it before the borrowed handler drops.
    pub(crate) unsafe fn set_event_handler<'a, F: FnMut(InternalEvent) + 'a>(&self, f: F) {
        let boxed: Box<dyn FnMut(InternalEvent) + 'a> = Box::new(f);
        // SAFETY: caller guarantees `clear_event_handler` runs before `'a` ends via `HandlerGuard`.
        let erased: HandlerBox = unsafe { mem::transmute(boxed) };
        assert!(self.event_handler.replace(Some(erased)).is_none(), "Win32 handler installed twice");
    }

    pub(crate) fn clear_event_handler(&self) {
        self.event_handler.set(None);
    }

    pub(crate) fn reset_runner(&self) {
        self.runner_state.set(RunnerState::Uninitialized);
        self.panic_error.set(None);
        self.exit.set(None);
        self.event_handler.set(None);
    }

    pub(crate) fn take_panic_error(&self) -> Result<(), PanicError> {
        self.panic_error.take().map_or(Ok(()), Err)
    }

    pub(crate) fn set_control_flow(&self, cf: ControlFlow) {
        self.control_flow.set(cf);
    }

    pub(crate) fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }

    pub(crate) fn set_exit_code(&self, code: i32) {
        self.exit.set(Some(code));
    }

    pub(crate) fn exit_code(&self) -> Option<i32> {
        self.exit.get()
    }

    pub(crate) fn should_buffer(&self) -> bool {
        let handler = self.event_handler.take();
        let none = handler.is_none();
        self.event_handler.set(handler);
        none
    }

    pub(crate) fn catch_unwind<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        if let Some(prior) = self.panic_error.take() {
            self.panic_error.set(Some(prior));
            return None;
        }
        let res = panic::catch_unwind(panic::AssertUnwindSafe(f));
        match self.panic_error.take() {
            None => match res {
                Ok(v) => Some(v),
                Err(err) => {
                    self.panic_error.set(Some(err));
                    None
                }
            },
            Some(inner) => {
                self.panic_error.set(Some(inner));
                None
            }
        }
    }

    pub(crate) fn prepare_wait(&self) {
        self.move_state_to(RunnerState::Idle);
    }

    pub(crate) fn wakeup(&self) {
        self.move_state_to(RunnerState::HandlingMainEvents);
    }

    pub(crate) fn loop_destroyed(&self) {
        self.move_state_to(RunnerState::Destroyed);
    }

    pub(crate) fn send_event(&self, event: InternalEvent) {
        if matches!(event, InternalEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. }) {
            self.call_event_handler(event);
        } else if self.should_buffer() {
            self.event_buffer.borrow_mut().push_back(event);
        } else {
            self.call_event_handler(event);
            self.dispatch_buffered_events();
        }
    }

    fn call_event_handler(&self, event: InternalEvent) {
        self.catch_unwind(|| {
            let mut handler = self
                .event_handler
                .take()
                .expect("Win32 event handler missing or re-entered without buffering");
            handler(event);
            assert!(self.event_handler.replace(Some(handler)).is_none());
        });
    }

    fn dispatch_buffered_events(&self) {
        while let Some(ev) = self.event_buffer.borrow_mut().pop_front() {
            self.call_event_handler(ev);
        }
    }

    fn move_state_to(&self, next: RunnerState) {
        use RunnerState::{Destroyed, HandlingMainEvents, Idle, Uninitialized};
        match (self.runner_state.replace(next), next) {
            (Uninitialized, Uninitialized)
            | (Idle, Idle)
            | (HandlingMainEvents, HandlingMainEvents)
            | (Destroyed, Destroyed) => {}
            (Uninitialized, HandlingMainEvents) => self.call_new_events(true),
            (Uninitialized, Idle) => {
                self.call_new_events(true);
                self.call_event_handler(InternalEvent::AboutToWait);
                self.last_events_cleared.set(now());
            }
            (Uninitialized, Destroyed) => {
                self.call_new_events(true);
                self.call_event_handler(InternalEvent::AboutToWait);
                self.last_events_cleared.set(now());
                self.call_event_handler(InternalEvent::LoopExiting);
            }
            (Idle, HandlingMainEvents) => self.call_new_events(false),
            (Idle, Destroyed) => self.call_event_handler(InternalEvent::LoopExiting),
            (HandlingMainEvents, Idle) => {
                self.call_event_handler(InternalEvent::AboutToWait);
                self.last_events_cleared.set(now());
            }
            (HandlingMainEvents, Destroyed) => {
                self.call_event_handler(InternalEvent::AboutToWait);
                self.last_events_cleared.set(now());
                self.call_event_handler(InternalEvent::LoopExiting);
            }
            (_, Uninitialized) => panic!("cannot move Win32 runner back to Uninitialized"),
            (Destroyed, _) => panic!("cannot move Win32 runner out of Destroyed"),
        }
    }

    fn call_new_events(&self, init: bool) {
        let cause = match (init, self.control_flow(), self.exit.get()) {
            (true, ..) => StartCause::Init,
            (false, ControlFlow::Poll, None) => StartCause::Poll,
            (false, _, Some(_)) | (false, ControlFlow::Wait, None) => StartCause::WaitCancelled {
                requested_resume: None,
                start: self.last_events_cleared.get(),
            },
            (false, ControlFlow::WaitUntil(requested_resume), None) => {
                if now() < requested_resume {
                    StartCause::WaitCancelled {
                        requested_resume: Some(requested_resume),
                        start: self.last_events_cleared.get(),
                    }
                } else {
                    StartCause::ResumeTimeReached {
                        requested_resume,
                        start: self.last_events_cleared.get(),
                    }
                }
            }
        };
        self.call_event_handler(InternalEvent::NewEvents(cause));
        if init {
            self.call_event_handler(InternalEvent::Resumed);
        }
        self.dispatch_buffered_events();
    }
}

/// Thread-safe closure dispatcher executing work on the Win32 UI thread.
#[derive(Clone)]
pub(crate) struct EventLoopThreadExecutor {
    thread_id: u32,
    target_window: SendHwnd,
}

impl EventLoopThreadExecutor {
    pub(crate) fn new(thread_id: u32, target_window: HWND) -> Self {
        Self { thread_id, target_window: SendHwnd(target_window) }
    }

    #[inline]
    pub(crate) fn in_event_loop_thread(&self) -> bool {
        // SAFETY: `GetCurrentThreadId` takes no arguments.
        self.thread_id == unsafe { GetCurrentThreadId() }
    }

    pub(crate) fn execute_in_thread<F>(&self, mut function: F)
    where
        F: FnMut() + Send + 'static,
    {
        if self.in_event_loop_thread() {
            function();
        } else {
            let boxed: ThreadExecFn = Box::new(Box::new(function));
            let raw = Box::into_raw(boxed).expose_provenance();
            // SAFETY: `thread_event_target_callback` reclaims `raw` via `Box::from_raw`.
            crate::win32::ignore(unsafe {
                PostMessageW(
                    Some(self.target_window.raw()),
                    EXEC_MSG_ID.get(),
                    WPARAM(raw),
                    LPARAM(0),
                )
            });
        }
    }
}

/// Win32 [`PlatformDisplayHandle`] implementation.
#[derive(Clone, Default)]
pub(crate) struct Win32DisplayHandle;

impl PlatformDisplayHandle for Win32DisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `WindowsDisplayHandle` has no OS resource lifetime requirements.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }
}

/// Win32 [`PlatformEventLoopProxy`] implementation waking the UI thread via `PostMessageW`.
pub(crate) struct Win32EventLoopProxy<T: 'static> {
    target_window: SendHwnd,
    event_send: Mutex<Sender<T>>,
}

// SAFETY: `SendHwnd` is thread-safe and `event_send` is guarded by a `Mutex`.
unsafe impl<T: 'static> Send for Win32EventLoopProxy<T> {}
// SAFETY: `SendHwnd` is thread-safe and `event_send` is guarded by a `Mutex`.
unsafe impl<T: 'static> Sync for Win32EventLoopProxy<T> {}

impl<T: 'static> PlatformEventLoopProxy<T> for Win32EventLoopProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        self.event_send
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(event)
            .map(|()| {
                // SAFETY: `PostMessageW` safely wakes the thread event target window from any thread.
                crate::win32::ignore(unsafe {
                    PostMessageW(
                        Some(self.target_window.raw()),
                        USER_EVENT_MSG_ID.get(),
                        WPARAM(0),
                        LPARAM(0),
                    )
                });
            })
            .map_err(|err| EventLoopClosed(err.0))
    }
}

/// Concrete Win32 [`PlatformActiveLoop`] passed into [`ApplicationHandler`] callbacks.
#[derive(Clone)]
pub(crate) struct Win32ActiveLoop {
    pub(crate) thread_id: u32,
    pub(crate) thread_msg_target: HWND,
    pub(crate) runner_shared: EventLoopRunnerShared,
}

impl Win32ActiveLoop {
    pub(crate) fn create_thread_executor(&self) -> EventLoopThreadExecutor {
        EventLoopThreadExecutor::new(self.thread_id, self.thread_msg_target)
    }
}

impl PlatformActiveLoop for Win32ActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Box<dyn PlatformWindow>, OsError> {
        Win32Window::new(self, attrs).map(|w| Box::new(w) as Box<dyn PlatformWindow>)
    }
    fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor {
        CustomCursor::from_source(source)
    }
    fn available_monitors(&self) -> Vec<MonitorHandle> {
        available_monitors()
    }
    fn primary_monitor(&self) -> Option<MonitorHandle> {
        Some(primary_monitor())
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        let _ = raw_input::register_all_mice_and_keyboards(self.thread_msg_target, allowed);
    }
    fn system_theme(&self) -> Option<Theme> {
        Some(if should_use_dark_mode() { Theme::Dark } else { Theme::Light })
    }
    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.runner_shared.set_control_flow(control_flow);
    }
    fn control_flow(&self) -> ControlFlow {
        self.runner_shared.control_flow()
    }
    fn exit(&self) {
        self.runner_shared.set_exit_code(0);
    }
    fn exiting(&self) -> bool {
        self.runner_shared.exit_code().is_some()
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::new(Arc::new(Win32DisplayHandle))
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `WindowsDisplayHandle` has no OS resource lifetime requirements.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }
}

/// Top-level Win32 [`PlatformEventLoop`] implementation.
pub(crate) struct Win32EventLoop<T: 'static> {
    user_event_sender: Sender<T>,
    user_event_receiver: Receiver<T>,
    active: Win32ActiveLoop,
    high_resolution_timer: Option<OwnedHandle>,
}

/// Builds a native Win32 [`EventLoop<T>`] from [`EventLoopBuilder<T>`].
pub(crate) fn build_event_loop<T: 'static>(
    builder: &mut EventLoopBuilder<T>,
) -> Result<EventLoop<T>, EventLoopError> {
    // SAFETY: `GetCurrentThreadId` takes no arguments.
    let thread_id = unsafe { GetCurrentThreadId() };
    if builder.windows.dpi_aware {
        become_dpi_aware();
    }
    let thread_msg_target = create_event_target_window();
    let runner_shared = Rc::new(EventLoopRunner::new());
    let (user_event_sender, user_event_receiver) = mpsc::channel();
    insert_event_target_window_data(thread_msg_target, Rc::clone(&runner_shared));
    let _ = raw_input::register_all_mice_and_keyboards(thread_msg_target, DeviceEvents::default());

    Ok(EventLoop::from_platform(Box::new(Win32EventLoop {
        user_event_sender,
        user_event_receiver,
        active: Win32ActiveLoop { thread_id, thread_msg_target, runner_shared },
        high_resolution_timer: None,
    })))
}

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_event_handler();
    }
}

impl<T: 'static> PlatformEventLoop<T> for Win32EventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::new(Arc::new(Win32EventLoopProxy {
            target_window: SendHwnd(self.active.thread_msg_target),
            event_send: Mutex::new(self.user_event_sender.clone()),
        }))
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::new(Arc::new(Win32DisplayHandle))
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.active.display_handle()
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.active.listen_device_events(allowed);
    }
    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.active.set_control_flow(control_flow);
    }

    fn run_app_dyn(
        mut self: Box<Self>,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let active_loop = ActiveEventLoop::new(Box::new(self.active.clone()));
        let runner = Rc::clone(&self.active.runner_shared);
        let receiver = &self.user_event_receiver;
        let _guard = HandlerGuard(&runner);

        // SAFETY: `_guard` clears the handler before `app`, `active_loop`, and `receiver` end.
        unsafe {
            runner.set_event_handler(move |event| match event {
                InternalEvent::NewEvents(cause) => app.new_events(&active_loop, cause),
                InternalEvent::Resumed => app.resumed(&active_loop),
                InternalEvent::WindowEvent { window_id, event } => {
                    app.window_event(&active_loop, window_id, event);
                }
                InternalEvent::DeviceEvent { device_id, event } => {
                    app.device_event(&active_loop, device_id, event);
                }
                InternalEvent::UserEvent => {
                    if let Ok(user_event) = receiver.try_recv() {
                        app.user_event(&active_loop, user_event);
                    }
                }
                InternalEvent::AboutToWait => app.about_to_wait(&active_loop),
                InternalEvent::LoopExiting => app.exiting(&active_loop),
            });
        }

        let exit_code = loop {
            runner.prepare_wait();
            wait_for_messages_impl(&mut self.high_resolution_timer, runner.control_flow());
            runner.wakeup();
            if let Some(code) = runner.exit_code() {
                break code;
            }
            dispatch_peeked_messages(&runner);
            if let Some(code) = runner.exit_code() {
                break code;
            }
        };

        runner.loop_destroyed();
        runner.reset_runner();
        if exit_code == 0 { Ok(()) } else { Err(EventLoopError::ExitFailure(exit_code)) }
    }
}

impl<T: 'static> Drop for Win32EventLoop<T> {
    fn drop(&mut self) {
        // SAFETY: destroys the event-loop's private helper HWND on loop teardown.
        crate::win32::ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
    }
}

fn dispatch_peeked_messages(runner: &EventLoopRunner) {
    let mut msg = MSG::default();
    loop {
        // SAFETY: standard Win32 message pump on the event loop thread.
        unsafe {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            crate::win32::ignore(TranslateMessage(&msg));
            DispatchMessageW(&msg);
        }
        if let Err(payload) = runner.take_panic_error() {
            runner.reset_runner();
            panic::resume_unwind(payload);
        }
        if runner.exit_code().is_some() {
            break;
        }
    }
}

/// Creates the hidden, DWM-cloaked thread-event-target helper window (`DWMWA_CLOAK = TRUE`).
fn create_event_target_window() -> HWND {
    let class_name = encode_wide("Rune Thread Event Target");
    let hinstance = get_instance_handle();
    let wc = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(thread_event_target_callback),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: registers the thread-event-target window class (idempotent if already registered).
    unsafe { RegisterClassExW(&wc) };

    let title = encode_wide("Rune Event Target");
    // SAFETY: creates the hidden layered helper window owned by this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .expect("CreateWindowExW failed for Rune thread event target");

    let cloak = BOOL(1);
    // SAFETY: cloaks the helper window BEFORE setting `WS_VISIBLE` so UIA and pickers ignore it.
    crate::win32::ignore(unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const cloak).cast::<c_void>(),
            mem::size_of::<BOOL>() as u32,
        )
    });
    // SAFETY: sets `WS_VISIBLE | WS_POPUP` so `WM_PAINT` still fires during modal loops.
    unsafe { set_window_long(hwnd, GWL_STYLE, (WS_VISIBLE | WS_POPUP).0 as isize) };
    hwnd
}

fn insert_event_target_window_data(hwnd: HWND, runner: EventLoopRunnerShared) {
    let data = Box::into_raw(Box::new(ThreadMsgTargetData { event_loop_runner: runner }));
    // SAFETY: stores owned `ThreadMsgTargetData` pointer reclaimed in `WM_NCDESTROY`.
    unsafe { set_window_long(hwnd, GWL_USERDATA, data.expose_provenance() as isize) };
}

const FIFTY_DAYS: Duration = Duration::from_secs(50 * 24 * 60 * 60);
const MIN_WAIT: Duration = Duration::from_nanos(100);

fn dur2timeout(dur: Duration) -> u32 {
    dur.as_secs()
        .checked_mul(1000)
        .and_then(|ms| ms.checked_add(u64::from(dur.subsec_millis())))
        .and_then(|ms| if dur.subsec_nanos() % 1_000_000 > 0 { ms.checked_add(1) } else { Some(ms) })
        .map(|ms| if ms > u64::from(u32::MAX) { INFINITE } else { ms as u32 })
        .unwrap_or(INFINITE)
}

fn create_high_resolution_timer() -> Option<OwnedHandle> {
    // SAFETY: creates an unnamed high-resolution waitable timer.
    let handle = unsafe {
        CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
    }
    .ok()?;
    // SAFETY: `handle` is an owned non-null kernel timer handle.
    (!handle.0.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

unsafe fn set_high_resolution_timer(timer: RawHandle, timeout: Duration) -> Result<(), u32> {
    const INTERVAL_NS: u32 = MIN_WAIT.subsec_nanos();
    const INTERVALS_PER_SEC: u64 = 1_000_000_000 / INTERVAL_NS as u64;
    let intervals =
        timeout.as_secs() * INTERVALS_PER_SEC + u64::from(timeout.subsec_nanos() / INTERVAL_NS);
    let due_time = -(intervals as i64);
    // SAFETY: `timer` is a valid waitable timer handle and `due_time` is negative relative 100ns ticks.
    unsafe { SetWaitableTimer(HANDLE(timer), &due_time, 0, None, None, false) }.map_err(|_| {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        unsafe { GetLastError().0 }
    })
}

fn wait_for_messages_impl(high_res_timer: &mut Option<OwnedHandle>, control_flow: ControlFlow) {
    let timeout = match control_flow {
        ControlFlow::Wait => None,
        ControlFlow::Poll => return,
        ControlFlow::WaitUntil(deadline) => {
            let dur = deadline.saturating_duration_since(now());
            if dur.is_zero() {
                return;
            }
            Some(dur.min(FIFTY_DAYS).max(MIN_WAIT))
        }
    };
    if timeout.is_some() && high_res_timer.is_none() {
        *high_res_timer = create_high_resolution_timer();
    }
    let raw_timer = high_res_timer.as_ref().map(OwnedHandle::as_raw_handle);
    let use_timer = match (raw_timer, timeout) {
        // SAFETY: `handle` came from `create_high_resolution_timer` and `dur` is clamped.
        (Some(handle), Some(dur)) => unsafe { set_high_resolution_timer(handle, dur) }.is_ok(),
        _ => false,
    };
    let wait_ms = timeout.map_or(INFINITE, dur2timeout);
    let handles = [HANDLE(raw_timer.unwrap_or(ptr::null_mut()))];
    let slice = if use_timer { &handles[..1] } else { &handles[..0] };
    // SAFETY: `QS_ALLINPUT` ensures UIA accessibility and posted wake messages unblock the wait.
    let res = unsafe {
        MsgWaitForMultipleObjectsEx(Some(slice), wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    if res == WAIT_FAILED {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        log::warn!("MsgWaitForMultipleObjectsEx failed: {:?}", unsafe { GetLastError() });
    }
}