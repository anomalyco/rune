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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
use crate::dpi::PhysicalSize;
use crate::event::{DeviceEvent, DeviceId, InnerSizeWriter, StartCause, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, DeviceEvents, EventLoop, EventLoopBuilder,
    EventLoopClosed, EventLoopError, EventLoopProxy, NotSupportedError, OsError,
    OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::window::{Theme, WindowAttributes, WindowId};

use super::dark_mode::should_use_dark_mode;
use super::dpi::become_dpi_aware;
use super::monitor::{available_monitors, primary_monitor};
use super::raw_input;
use super::state::WindowState;
use super::window::Win32Window;
use super::wndproc::{ThreadMsgTargetData, thread_event_target_callback};
use super::{SendHwnd, encode_wide, get_instance_handle, ignore, set_window_long};

pub(crate) type PanicError = Box<dyn Any + Send + 'static>;
pub(crate) type EventLoopRunnerShared = Rc<EventLoopRunner>;
pub(crate) type ThreadExecTask = Box<dyn FnOnce() + Send>;
pub(crate) type ThreadExecQueue = Arc<Mutex<Option<VecDeque<(u64, ThreadExecTask)>>>>;

static NEXT_EXEC_TASK_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn new_exec_queue() -> ThreadExecQueue { Arc::new(Mutex::new(Some(VecDeque::new()))) }

#[cfg(test)]
pub(crate) fn closed_exec_queue() -> ThreadExecQueue { Arc::new(Mutex::new(None)) }

/// Closes the UI-thread execution queue and drops pending closures outside the lock.
pub(crate) fn close_exec_queue(tasks: &ThreadExecQueue) {
    let cancelled = tasks.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(cancelled);
}

/// Drains and executes queued UI-thread closures one at a time without holding the queue lock
/// so nested Win32 message pumps preserve strict FIFO order and never strand queued tasks.
pub(crate) fn drain_exec_queue(tasks: &ThreadExecQueue) {
    loop {
        let next = {
            let mut guard = tasks.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_mut().and_then(VecDeque::pop_front)
        };
        let Some((_, task)) = next else { break };
        task();
    }
}

static EVENT_LOOP_CREATED: AtomicBool = AtomicBool::new(false);
static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);

#[used]
#[unsafe(link_section = ".CRT$XCU")]
static INIT_MAIN_THREAD_ID: unsafe extern "C" fn() = {
    unsafe extern "C" fn init() {
        // SAFETY: `GetCurrentThreadId` is safe during CRT startup on the process main thread.
        MAIN_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    }
    init
};

/// Lazily registered Win32 custom message identifier.
pub(crate) struct LazyMessageId {
    id: AtomicU32,
    name: &'static [u8],
}

impl LazyMessageId {
    const fn new(name: &'static [u8]) -> Self { Self { id: AtomicU32::new(0), name } }

    pub(crate) fn get(&self) -> u32 {
        let cached = self.id.load(Ordering::Relaxed);
        if cached != 0 { return cached; }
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
    ScaleFactorChanged {
        window_id: WindowId,
        scale_factor: f64,
        new_inner_size: Arc<Mutex<PhysicalSize<u32>>>,
        window_state: Arc<Mutex<WindowState>>,
        destroyed: Arc<AtomicBool>,
    },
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

enum BufferedEvent {
    Immediate(InternalEvent),
    ScaleFactorChanged {
        window_id: WindowId,
        scale_factor: f64,
        initial_size: PhysicalSize<u32>,
        cell: Arc<Mutex<PhysicalSize<u32>>>,
        window_state: Arc<Mutex<WindowState>>,
        destroyed: Arc<AtomicBool>,
    },
}

type HandlerBox = Box<dyn FnMut(InternalEvent)>;

/// Single-threaded event dispatcher with re-entrant buffering and panic capture.
pub(crate) struct EventLoopRunner {
    control_flow: Cell<ControlFlow>,
    exit: Cell<Option<i32>>,
    runner_state: Cell<RunnerState>,
    last_events_cleared: Cell<Instant>,
    event_handler: Cell<Option<HandlerBox>>,
    event_buffer: RefCell<VecDeque<BufferedEvent>>,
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

    pub(crate) fn clear_event_handler(&self) { self.event_handler.set(None); }

    pub(crate) fn reset_runner(&self) {
        self.runner_state.set(RunnerState::Uninitialized);
        self.panic_error.set(None);
        self.exit.set(None);
        self.event_handler.set(None);
    }

    pub(crate) fn take_panic_error(&self) -> Result<(), PanicError> { self.panic_error.take().map_or(Ok(()), Err) }
    pub(crate) fn set_control_flow(&self, cf: ControlFlow) { self.control_flow.set(cf); }
    pub(crate) fn control_flow(&self) -> ControlFlow { self.control_flow.get() }
    pub(crate) fn set_exit_code(&self, code: i32) { self.exit.set(Some(code)); }
    pub(crate) fn exit_code(&self) -> Option<i32> { self.exit.get() }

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
            None => res.map_err(|err| self.panic_error.set(Some(err))).ok(),
            Some(inner) => { self.panic_error.set(Some(inner)); None }
        }
    }

    pub(crate) fn prepare_wait(&self) { self.move_state_to(RunnerState::Idle); }
    pub(crate) fn wakeup(&self) { self.move_state_to(RunnerState::HandlingMainEvents); }
    pub(crate) fn loop_destroyed(&self) { self.move_state_to(RunnerState::Destroyed); }

    pub(crate) fn send_event(&self, event: InternalEvent) {
        if matches!(event, InternalEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. }) {
            if !self.should_buffer() {
                self.call_event_handler(event);
                self.dispatch_buffered_events();
            }
        } else if self.should_buffer() {
            let buffered = match event {
                InternalEvent::ScaleFactorChanged {
                    window_id, scale_factor, new_inner_size, window_state, destroyed,
                } => {
                    let initial_size = *new_inner_size.lock().unwrap_or_else(|e| e.into_inner());
                    BufferedEvent::ScaleFactorChanged {
                        window_id, scale_factor, initial_size, cell: new_inner_size, window_state, destroyed,
                    }
                }
                other => BufferedEvent::Immediate(other),
            };
            self.event_buffer.borrow_mut().push_back(buffered);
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
        while !self.should_buffer() {
            // Release the `RefMut` borrow BEFORE invoking the application handler so nested
            // events pushed during dispatch never trigger a `RefCell` double-borrow panic.
            let next = self.event_buffer.borrow_mut().pop_front();
            let Some(buffered) = next else { break };
            match buffered {
                BufferedEvent::Immediate(ev) => self.call_event_handler(ev),
                BufferedEvent::ScaleFactorChanged {
                    window_id, scale_factor, initial_size, cell, window_state, destroyed,
                } => {
                    self.call_event_handler(InternalEvent::ScaleFactorChanged {
                        window_id,
                        scale_factor,
                        new_inner_size: Arc::clone(&cell),
                        window_state: Arc::clone(&window_state),
                        destroyed: Arc::clone(&destroyed),
                    });
                    let chosen = *cell.lock().unwrap_or_else(|e| e.into_inner());
                    if chosen != initial_size && !destroyed.load(Ordering::Acquire) {
                        let flags = window_state.lock().unwrap_or_else(|e| e.into_inner()).window_flags;
                        if !destroyed.load(Ordering::Acquire) {
                            let hwnd = HWND(std::ptr::with_exposed_provenance_mut::<c_void>(window_id.0 as usize));
                            flags.set_size(hwnd, chosen);
                        }
                    }
                }
            }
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
                self.finish_main_events();
            }
            (Uninitialized, Destroyed) => {
                self.call_new_events(true);
                self.finish_main_events();
                self.dispatch_buffered_events();
                self.call_event_handler(InternalEvent::LoopExiting);
            }
            (Idle, HandlingMainEvents) => self.call_new_events(false),
            (Idle, Destroyed) => {
                self.dispatch_buffered_events();
                self.call_event_handler(InternalEvent::LoopExiting);
            }
            (HandlingMainEvents, Idle) => self.finish_main_events(),
            (HandlingMainEvents, Destroyed) => {
                self.finish_main_events();
                self.dispatch_buffered_events();
                self.call_event_handler(InternalEvent::LoopExiting);
            }
            (_, Uninitialized) => panic!("cannot move Win32 runner back to Uninitialized"),
            (Destroyed, _) => panic!("cannot move Win32 runner out of Destroyed"),
        }
    }

    fn finish_main_events(&self) {
        self.dispatch_buffered_events();
        self.call_event_handler(InternalEvent::AboutToWait);
        self.dispatch_buffered_events();
        self.last_events_cleared.set(now());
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
                let start = self.last_events_cleared.get();
                if now() < requested_resume {
                    StartCause::WaitCancelled { requested_resume: Some(requested_resume), start }
                } else {
                    StartCause::ResumeTimeReached { requested_resume, start }
                }
            }
        };
        self.call_event_handler(InternalEvent::NewEvents(cause));
        self.dispatch_buffered_events();
        if init {
            self.call_event_handler(InternalEvent::Resumed);
            self.dispatch_buffered_events();
        }
    }
}

/// Thread-safe closure dispatcher executing work on the Win32 UI thread.
#[derive(Clone)]
pub(crate) struct EventLoopThreadExecutor {
    thread_id: u32,
    target_window: SendHwnd,
    tasks: ThreadExecQueue,
}

impl EventLoopThreadExecutor {
    pub(crate) fn new(thread_id: u32, target_window: HWND, tasks: ThreadExecQueue) -> Self {
        Self { thread_id, target_window: SendHwnd(target_window), tasks }
    }

    #[inline]
    pub(crate) fn in_event_loop_thread(&self) -> bool {
        // SAFETY: `GetCurrentThreadId` takes no arguments.
        self.thread_id == unsafe { GetCurrentThreadId() }
    }

    /// Runs `function` inline on the UI thread or queues it while the loop is open.
    /// Returns `false` if rejected after loop close or `PostMessageW` failure, dropping `function`
    /// outside the queue lock so channel senders never hang callers or leak.
    pub(crate) fn execute_in_thread_checked<F: FnOnce() + Send + 'static>(&self, function: F) -> bool {
        if self.in_event_loop_thread() {
            function();
            return true;
        }
        let task_id = NEXT_EXEC_TASK_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let Some(queue) = guard.as_mut() else { return false };
            queue.push_back((task_id, Box::new(function)));
        }
        // SAFETY: posts a payload-free wake signal (`WPARAM(0)`) to the helper HWND.
        let posted = unsafe {
            PostMessageW(Some(self.target_window.raw()), EXEC_MSG_ID.get(), WPARAM(0), LPARAM(0))
        };
        if posted.is_err() {
            let mut cancelled: Option<ThreadExecTask> = None;
            let rejected = {
                let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    Some(q) => q.iter().rposition(|(id, _)| *id == task_id).is_some_and(|pos| {
                        cancelled = q.remove(pos).map(|(_, task)| task);
                        true
                    }),
                    None => true,
                }
            };
            drop(cancelled);
            if rejected { return false; }
        }
        true
    }

    pub(crate) fn execute_in_thread<F: FnOnce() + Send + 'static>(&self, function: F) {
        ignore(self.execute_in_thread_checked(function));
    }
}

/// Win32 [`PlatformDisplayHandle`] implementation.
#[derive(Clone, Default)]
pub(crate) struct Win32DisplayHandle;

impl PlatformDisplayHandle for Win32DisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `WindowsDisplayHandle` has no OS resource lifetime requirements.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new())) })
    }
}

/// Win32 [`PlatformEventLoopProxy`] waking the UI thread via `PostMessageW`.
///
/// Automatically `Send + Sync` when `T: Send + 'static` (zero `unsafe impl`).
pub(crate) struct Win32EventLoopProxy<T: Send + 'static> {
    target_window: SendHwnd,
    queue: Arc<Mutex<VecDeque<(u64, T)>>>,
    next_id: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
}

impl<T: Send + 'static> PlatformEventLoopProxy<T> for Win32EventLoopProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(EventLoopClosed(event));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if self.closed.load(Ordering::Acquire) {
                return Err(EventLoopClosed(event));
            }
            q.push_back((id, event));
        }
        // SAFETY: `PostMessageW` safely wakes the thread event target window from any thread.
        let posted = unsafe {
            PostMessageW(Some(self.target_window.raw()), USER_EVENT_MSG_ID.get(), WPARAM(0), LPARAM(0))
        };
        if posted.is_err() {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = q.iter().rposition(|(entry_id, _)| *entry_id == id) {
                if let Some((_, ev)) = q.remove(pos) {
                    return Err(EventLoopClosed(ev));
                }
            }
        }
        Ok(())
    }
}

/// Concrete Win32 [`PlatformActiveLoop`] passed into [`ApplicationHandler`] callbacks.
#[derive(Clone)]
pub(crate) struct Win32ActiveLoop {
    pub(crate) thread_id: u32,
    pub(crate) thread_msg_target: HWND,
    pub(crate) runner_shared: EventLoopRunnerShared,
    pub(crate) exec_tasks: ThreadExecQueue,
}

impl Win32ActiveLoop {
    pub(crate) fn create_thread_executor(&self) -> EventLoopThreadExecutor {
        EventLoopThreadExecutor::new(self.thread_id, self.thread_msg_target, Arc::clone(&self.exec_tasks))
    }
}

impl PlatformActiveLoop for Win32ActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Box<dyn PlatformWindow>, OsError> {
        Win32Window::new(self, attrs).map(|w| Box::new(w) as Box<dyn PlatformWindow>)
    }
    fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor { CustomCursor::from_source(source) }
    fn available_monitors(&self) -> Vec<MonitorHandle> { available_monitors() }
    fn primary_monitor(&self) -> Option<MonitorHandle> { Some(primary_monitor()) }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        let _ = raw_input::register_all_mice_and_keyboards(self.thread_msg_target, allowed);
    }
    fn system_theme(&self) -> Option<Theme> {
        Some(if should_use_dark_mode() { Theme::Dark } else { Theme::Light })
    }
    fn set_control_flow(&self, cf: ControlFlow) { self.runner_shared.set_control_flow(cf); }
    fn control_flow(&self) -> ControlFlow { self.runner_shared.control_flow() }
    fn exit(&self) { self.runner_shared.set_exit_code(0); }
    fn exiting(&self) -> bool { self.runner_shared.exit_code().is_some() }
    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::new(Arc::new(Win32DisplayHandle)) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `WindowsDisplayHandle` has no OS resource lifetime requirements.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new())) })
    }
}

/// Top-level Win32 [`PlatformEventLoop`] implementation.
pub(crate) struct Win32EventLoop<T: Send + 'static> {
    user_events: Arc<Mutex<VecDeque<(u64, T)>>>,
    next_event_id: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    active: Win32ActiveLoop,
    high_resolution_timer: Option<OwnedHandle>,
}

impl<T: Send + 'static> Win32EventLoop<T> {
    fn drain_pending_user_events(&self) {
        // Drain under lock and drop payloads outside lock to avoid re-entrant deadlocks.
        let drained: Vec<(u64, T)> = {
            let mut q = self.user_events.lock().unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };
        drop(drained);
    }
}

/// Builds a native Win32 [`EventLoop<T>`] from [`EventLoopBuilder<T>`].
pub(crate) fn build_event_loop<T: Send + 'static>(
    builder: &mut EventLoopBuilder<T>,
) -> Result<EventLoop<T>, EventLoopError> {
    // SAFETY: `GetCurrentThreadId` takes no arguments.
    let thread_id = unsafe { GetCurrentThreadId() };
    let main_id = MAIN_THREAD_ID.load(Ordering::Relaxed);
    if !builder.windows.any_thread && main_id != 0 && thread_id != main_id {
        return Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "Win32 EventLoop must be created on the main thread unless EventLoopBuilderExtWindows::with_any_thread(true) is set",
        )));
    }
    if EVENT_LOOP_CREATED.swap(true, Ordering::AcqRel) {
        return Err(EventLoopError::RecreationAttempt);
    }
    if builder.windows.dpi_aware { become_dpi_aware(); }
    let thread_msg_target = create_event_target_window();
    let runner_shared = Rc::new(EventLoopRunner::new());
    let exec_tasks = new_exec_queue();
    insert_event_target_window_data(thread_msg_target, Rc::clone(&runner_shared), Arc::clone(&exec_tasks));
    let _ = raw_input::register_all_mice_and_keyboards(thread_msg_target, DeviceEvents::default());

    Ok(EventLoop::from_platform(Box::new(Win32EventLoop {
        user_events: Arc::new(Mutex::new(VecDeque::new())),
        next_event_id: Arc::new(AtomicU64::new(1)),
        closed: Arc::new(AtomicBool::new(false)),
        active: Win32ActiveLoop { thread_id, thread_msg_target, runner_shared, exec_tasks },
        high_resolution_timer: None,
    })))
}

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) { self.0.clear_event_handler(); }
}

impl<T: Send + 'static> PlatformEventLoop<T> for Win32EventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::new(Arc::new(Win32EventLoopProxy {
            target_window: SendHwnd(self.active.thread_msg_target),
            queue: Arc::clone(&self.user_events),
            next_id: Arc::clone(&self.next_event_id),
            closed: Arc::clone(&self.closed),
        }))
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::new(Arc::new(Win32DisplayHandle)) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { self.active.display_handle() }
    fn listen_device_events(&self, allowed: DeviceEvents) { self.active.listen_device_events(allowed); }
    fn set_control_flow(&self, cf: ControlFlow) { self.active.set_control_flow(cf); }

    fn run_app_dyn(
        mut self: Box<Self>,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let active_loop = ActiveEventLoop::new(Box::new(self.active.clone()));
        let runner = Rc::clone(&self.active.runner_shared);
        let queue = Arc::clone(&self.user_events);
        let _guard = HandlerGuard(&runner);

        // SAFETY: `_guard` clears the handler before `app`, `active_loop`, and `queue` end.
        unsafe {
            runner.set_event_handler(move |event| match event {
                InternalEvent::NewEvents(cause) => app.new_events(&active_loop, cause),
                InternalEvent::Resumed => app.resumed(&active_loop),
                InternalEvent::WindowEvent { window_id, event } => {
                    app.window_event(&active_loop, window_id, event);
                }
                InternalEvent::ScaleFactorChanged { window_id, scale_factor, new_inner_size, .. } => {
                    let inner_size_writer = InnerSizeWriter::new(Arc::downgrade(&new_inner_size));
                    app.window_event(
                        &active_loop,
                        window_id,
                        WindowEvent::ScaleFactorChanged { scale_factor, inner_size_writer },
                    );
                }
                InternalEvent::DeviceEvent { device_id, event } => {
                    app.device_event(&active_loop, device_id, event);
                }
                InternalEvent::UserEvent => {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front().map(|(_, ev)| ev);
                    if let Some(user_event) = next { app.user_event(&active_loop, user_event); }
                }
                InternalEvent::AboutToWait => app.about_to_wait(&active_loop),
                InternalEvent::LoopExiting => app.exiting(&active_loop),
            });
        }

        let check_stop = |r: &EventLoopRunner| -> Option<i32> {
            if let Err(payload) = r.take_panic_error() {
                r.reset_runner();
                panic::resume_unwind(payload);
            }
            r.exit_code()
        };
        let exit_code = loop {
            runner.prepare_wait();
            if let Some(code) = check_stop(&runner) { break code; }
            wait_for_messages_impl(&mut self.high_resolution_timer, runner.control_flow());
            runner.wakeup();
            if let Some(code) = check_stop(&runner) { break code; }
            dispatch_peeked_messages(&runner);
            if let Some(code) = check_stop(&runner) { break code; }
        };

        self.closed.store(true, Ordering::Release);
        // Close and cancel pending cross-thread tasks BEFORE `loop_destroyed()` exit callbacks.
        close_exec_queue(&self.active.exec_tasks);
        runner.loop_destroyed();
        self.drain_pending_user_events();
        let exit_panic = runner.take_panic_error();
        runner.reset_runner();
        if let Err(payload) = exit_panic { panic::resume_unwind(payload); }
        if exit_code == 0 { Ok(()) } else { Err(EventLoopError::ExitFailure(exit_code)) }
    }
}

impl<T: Send + 'static> Drop for Win32EventLoop<T> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        close_exec_queue(&self.active.exec_tasks);
        self.drain_pending_user_events();
        // SAFETY: destroys the event-loop's private helper HWND on loop teardown.
        ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
    }
}

fn dispatch_peeked_messages(runner: &EventLoopRunner) {
    let mut msg = MSG::default();
    loop {
        // SAFETY: standard Win32 message pump on the event loop thread.
        unsafe {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() { break; }
            ignore(TranslateMessage(&msg));
            DispatchMessageW(&msg);
        }
        if runner.exit_code().is_some() { break; }
        if let Err(payload) = runner.take_panic_error() {
            runner.reset_runner();
            panic::resume_unwind(payload);
        }
    }
}

/// Creates the hidden, DWM-cloaked thread-event-target helper window (`DWMWA_CLOAK = TRUE`).
pub(super) fn create_event_target_window() -> HWND {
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
            PCWSTR(class_name.as_ptr()), PCWSTR(title.as_ptr()), WS_OVERLAPPED,
            0, 0, 0, 0, None, None, Some(hinstance.into()), None,
        )
    }
    .expect("CreateWindowExW failed for Rune thread event target");

    let cloak = BOOL(1);
    // SAFETY: cloaks the helper window BEFORE setting `WS_VISIBLE` so UIA and pickers ignore it.
    ignore(unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const cloak).cast::<c_void>(), mem::size_of::<BOOL>() as u32) });
    // SAFETY: sets `WS_VISIBLE | WS_POPUP` so `WM_PAINT` still fires during modal loops.
    unsafe { set_window_long(hwnd, GWL_STYLE, (WS_VISIBLE | WS_POPUP).0 as isize) };
    hwnd
}

pub(super) fn insert_event_target_window_data(hwnd: HWND, runner: EventLoopRunnerShared, exec_tasks: ThreadExecQueue) {
    let data = Box::into_raw(Box::new(ThreadMsgTargetData {
        event_loop_runner: runner, exec_tasks, userdata_removed: Cell::new(false), recurse_depth: Cell::new(0),
    }));
    // SAFETY: stores owned `ThreadMsgTargetData` pointer reclaimed once after `WM_NCDESTROY`.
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
        CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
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
            if dur.is_zero() { return; }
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