//! Win32 event loop, cloaked thread-event-target helper HWND, high-res waitable timer, and runner.

use std::cell::Cell;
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
use rune_core::time::now;
use rune_win32::Win32::Foundation::{GetLastError, HWND, WAIT_FAILED};
use rune_win32::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use rune_win32::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThreadId, INFINITE,
    SetWaitableTimer, TIMER_ALL_ACCESS,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GWL_STYLE, GWL_USERDATA, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW,
    QS_ALLINPUT, RegisterClassExW, RegisterWindowMessageA, TranslateMessage, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPED, WS_POPUP,
    WS_VISIBLE,
};
use rune_win32::core::BOOL;

use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend,
};
use crate::event::{InnerSizeWriter, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, DeviceEvents, EventLoop, EventLoopBuilder,
    EventLoopClosed, EventLoopError, EventLoopProxy, NotSupportedError, OsError,
    OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::window::{Theme, WindowAttributes};

use super::dark_mode::should_use_dark_mode;
use super::dpi::become_dpi_aware;
use super::monitor::{available_monitors, primary_monitor};
use super::raw_input;
pub(crate) use super::runner::{EventLoopRunner, InternalEvent};
use super::window::Win32Window;
use super::wndproc::{ThreadMsgTargetData, thread_event_target_callback};
use super::{SendHwnd, encode_wide, get_instance_handle, ignore, set_window_long};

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
        let id = unsafe { RegisterWindowMessageA(self.name.as_ptr()) };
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
pub(crate) static TASKBAR_BUTTON_CREATED_MSG_ID: LazyMessageId =
    LazyMessageId::new(b"TaskbarButtonCreated\0");
pub(crate) static DEFERRED_ACTION_MSG_ID: LazyMessageId =
    LazyMessageId::new(b"Rune::DeferredAction\0");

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
            PostMessageW(self.target_window.raw(), EXEC_MSG_ID.get(), 0, 0)
        };
        if posted == 0 {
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

/// Win32 display handle implementation.
#[derive(Clone, Copy, Default)]
pub(crate) struct Win32DisplayHandle;

impl DisplayBackend for Win32DisplayHandle {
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

impl<T: Send + 'static> Clone for Win32EventLoopProxy<T> {
    fn clone(&self) -> Self {
        Self {
            target_window: self.target_window,
            queue: Arc::clone(&self.queue),
            next_id: Arc::clone(&self.next_id),
            closed: Arc::clone(&self.closed),
        }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for Win32EventLoopProxy<T> {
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
            PostMessageW(self.target_window.raw(), USER_EVENT_MSG_ID.get(), 0, 0)
        };
        if posted == 0 {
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

impl ActiveLoopBackend for Win32ActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Win32Window, OsError> {
        Win32Window::new(self, attrs)
    }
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
    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::from_inner(Win32DisplayHandle) }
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

    Ok(EventLoop::from_inner(Win32EventLoop {
        user_events: Arc::new(Mutex::new(VecDeque::new())),
        next_event_id: Arc::new(AtomicU64::new(1)),
        closed: Arc::new(AtomicBool::new(false)),
        active: Win32ActiveLoop { thread_id, thread_msg_target, runner_shared, exec_tasks },
        high_resolution_timer: None,
    }))
}

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) { self.0.clear_event_handler(); }
}

impl<T: Send + 'static> EventLoopBackend<T> for Win32EventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::from_inner(Win32EventLoopProxy {
            target_window: SendHwnd(self.active.thread_msg_target),
            queue: Arc::clone(&self.user_events),
            next_id: Arc::clone(&self.next_event_id),
            closed: Arc::clone(&self.closed),
        })
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::from_inner(Win32DisplayHandle) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { self.active.display_handle() }
    fn listen_device_events(&self, allowed: DeviceEvents) { self.active.listen_device_events(allowed); }
    fn set_control_flow(&self, cf: ControlFlow) { self.active.set_control_flow(cf); }

    fn run_app(
        mut self,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let active_loop = ActiveEventLoop::from_inner(self.active.clone());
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
            if PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) == 0 { break; }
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
        hInstance: hinstance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    // SAFETY: registers the thread-event-target window class (idempotent if already registered).
    unsafe { RegisterClassExW(&wc) };

    let title = encode_wide("Rune Event Target");
    // SAFETY: creates the hidden layered helper window owned by this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            class_name.as_ptr(), title.as_ptr(), WS_OVERLAPPED,
            0, 0, 0, 0, ptr::null_mut(), ptr::null_mut(), hinstance, ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "CreateWindowExW failed for Rune thread event target");

    let cloak: BOOL = 1;
    // SAFETY: cloaks the helper window BEFORE setting `WS_VISIBLE` so UIA and pickers ignore it.
    ignore(unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK as u32, (&raw const cloak).cast::<c_void>(), mem::size_of::<BOOL>() as u32) });
    // SAFETY: sets `WS_VISIBLE | WS_POPUP` so `WM_PAINT` still fires during modal loops.
    unsafe { set_window_long(hwnd, GWL_STYLE, (WS_VISIBLE | WS_POPUP) as isize) };
    hwnd
}

pub(super) fn insert_event_target_window_data(hwnd: HWND, runner: EventLoopRunnerShared, exec_tasks: ThreadExecQueue) {
    let data = Box::into_raw(Box::new(ThreadMsgTargetData {
        event_loop_runner: runner, exec_tasks, userdata_removed: Cell::new(false), recurse_depth: Cell::new(0),
    }));
    // SAFETY: stores owned `ThreadMsgTargetData` pointer reclaimed once after `WM_NCDESTROY`.
    unsafe { set_window_long(hwnd, GWL_USERDATA, data.expose_provenance() as isize) };
}

// Cap below `u32::MAX` (`INFINITE`) so `dur2timeout` never turns a finite wait into a hang.
const MAX_WAIT_UNTIL: Duration = Duration::from_millis((u32::MAX - 1) as u64);
const MIN_WAIT: Duration = Duration::from_nanos(100);

fn dur2timeout(dur: Duration) -> u32 {
    let ms = dur.as_secs().saturating_mul(1_000).saturating_add(u64::from(dur.subsec_millis()));
    let has_sub_ms = dur.subsec_nanos() % 1_000_000 != 0;
    let ms = if has_sub_ms { ms.saturating_add(1) } else { ms };
    ms.min(u64::from(u32::MAX - 1)) as u32
}

fn create_high_resolution_timer() -> Option<OwnedHandle> {
    // SAFETY: creates an unnamed high-resolution waitable timer.
    let handle = unsafe {
        CreateWaitableTimerExW(ptr::null(), ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)
    };
    // SAFETY: `handle` is an owned non-null kernel timer handle.
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

unsafe fn set_high_resolution_timer(timer: RawHandle, timeout: Duration) -> Result<(), u32> {
    const INTERVAL_NS: u32 = MIN_WAIT.subsec_nanos();
    const INTERVALS_PER_SEC: u64 = 1_000_000_000 / INTERVAL_NS as u64;
    let intervals =
        timeout.as_secs() * INTERVALS_PER_SEC + u64::from(timeout.subsec_nanos() / INTERVAL_NS);
    let due_time = -(intervals as i64);
    // SAFETY: `timer` is a valid waitable timer handle and `due_time` is negative relative 100ns ticks.
    if unsafe { SetWaitableTimer(timer, &due_time, 0, None, ptr::null(), 0) } != 0 {
        Ok(())
    } else {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        Err(unsafe { GetLastError() })
    }
}

fn wait_for_messages_impl(high_res_timer: &mut Option<OwnedHandle>, control_flow: ControlFlow) {
    let timeout = match control_flow {
        ControlFlow::Wait => None,
        ControlFlow::Poll => return,
        ControlFlow::WaitUntil(deadline) => {
            let dur = deadline.saturating_duration_since(now());
            if dur.is_zero() { return; }
            Some(dur.min(MAX_WAIT_UNTIL).max(MIN_WAIT))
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
    // Skip arming a redundant kernel thread-wait timer when `handles[0]` is already armed.
    let wait_ms = if use_timer { INFINITE } else { timeout.map_or(INFINITE, dur2timeout) };
    let handles = [raw_timer.unwrap_or(ptr::null_mut())];
    let (count, ptr) = if use_timer { (1, handles.as_ptr()) } else { (0, ptr::null()) };
    // SAFETY: `QS_ALLINPUT` ensures UIA accessibility and posted wake messages unblock the wait.
    let res = unsafe {
        MsgWaitForMultipleObjectsEx(count, ptr, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    if res == WAIT_FAILED {
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code before
        // `diag_log!` can touch environment lookup or stderr I/O.
        let err = unsafe { GetLastError() };
        crate::diag_log!(warn, "MsgWaitForMultipleObjectsEx failed: {err:?}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{INFINITE, MAX_WAIT_UNTIL, MIN_WAIT, dur2timeout};

    #[test]
    fn dur2timeout_rounds_up_and_clamps_below_infinite() {
        let max_finite_ms = u32::MAX - 1;
        let max_finite = Duration::from_millis(u64::from(max_finite_ms));
        let one_ns = Duration::from_nanos(1);

        assert_eq!(dur2timeout(Duration::ZERO), 0);
        assert_eq!(dur2timeout(one_ns), 1);
        assert_eq!(dur2timeout(MIN_WAIT), 1);
        assert_eq!(dur2timeout(Duration::from_millis(1)), 1);
        assert_eq!(dur2timeout(Duration::from_millis(1) + one_ns), 2);
        assert_eq!(dur2timeout(max_finite), max_finite_ms);
        assert_eq!(dur2timeout(max_finite + one_ns), max_finite_ms);
        assert_eq!(dur2timeout(Duration::from_millis(u64::from(u32::MAX))), max_finite_ms);
        assert_eq!(dur2timeout(Duration::from_secs(50 * 24 * 60 * 60)), max_finite_ms);
        assert_eq!(dur2timeout(Duration::MAX), max_finite_ms);
        assert_eq!(MAX_WAIT_UNTIL, max_finite);
        assert_eq!(dur2timeout(MAX_WAIT_UNTIL), max_finite_ms);
        assert_ne!(dur2timeout(MAX_WAIT_UNTIL), INFINITE);
    }
}
