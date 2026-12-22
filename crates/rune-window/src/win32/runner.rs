//! Single-threaded Win32 event dispatcher with re-entrant buffering, deferred paint wakes,
//! and panic capture.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem;
use std::panic;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::time::{Instant, now};
use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::Graphics::Gdi::{RDW_INTERNALPAINT, RedrawWindow};

use crate::dpi::PhysicalSize;
use crate::event::{DeviceEvent, DeviceId, StartCause, Touch, WindowEvent};
use crate::event_loop::ControlFlow;
use crate::platform::windows::Win32PointerSample;
use crate::window::WindowId;

use super::hooks::PointerSampleScope;
use super::ignore;
use super::state::WindowState;

pub(crate) type PanicError = Box<dyn Any + Send + 'static>;

/// Internal event dispatched through [`EventLoopRunner`] to [`crate::event_loop::ApplicationHandler`].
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
    Touch {
        window_id: WindowId,
        touch: Touch,
        sample: Option<(Option<u32>, Win32PointerSample)>,
    },
    ScaleFactorChanged {
        window_id: WindowId,
        scale_factor: f64,
        initial_size: PhysicalSize<u32>,
        cell: Arc<Mutex<PhysicalSize<u32>>>,
        window_state: Arc<Mutex<WindowState>>,
        destroyed: Arc<AtomicBool>,
    },
}

struct PendingRedraw {
    window: HWND,
    window_state: Weak<Mutex<WindowState>>,
    destroyed: Weak<AtomicBool>,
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
    pending_redraws: RefCell<Vec<PendingRedraw>>,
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
            pending_redraws: RefCell::new(Vec::new()),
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
        self.pending_redraws.borrow_mut().clear();
    }

    pub(crate) fn take_panic_error(&self) -> Result<(), PanicError> {
        self.panic_error.take().map_or(Ok(()), Err)
    }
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

    /// Records a deferred `RDW_INTERNALPAINT` wake for `window` when `WM_PAINT` arrives while
    /// buffering so `DefWindowProcW` can validate the region without busy-spinning.
    pub(crate) fn queue_pending_redraw(
        &self,
        window: HWND,
        window_state: &Arc<Mutex<WindowState>>,
        destroyed: &Arc<AtomicBool>,
    ) {
        if self.runner_state.get() == RunnerState::Destroyed || destroyed.load(Ordering::Acquire) {
            return;
        }
        let mut pending = self.pending_redraws.borrow_mut();
        if let Some(existing) = pending.iter_mut().find(|entry| entry.window == window) {
            existing.window_state = Arc::downgrade(window_state);
            existing.destroyed = Arc::downgrade(destroyed);
            return;
        }
        pending.push(PendingRedraw {
            window,
            window_state: Arc::downgrade(window_state),
            destroyed: Arc::downgrade(destroyed),
        });
    }

    pub(crate) fn catch_unwind<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        if let Some(prior) = self.panic_error.take() {
            self.panic_error.set(Some(prior));
            return None;
        }
        let res = panic::catch_unwind(panic::AssertUnwindSafe(f));
        match self.panic_error.take() {
            None => res.map_err(|err| self.panic_error.set(Some(err))).ok(),
            Some(inner) => {
                self.panic_error.set(Some(inner));
                None
            }
        }
    }

    pub(crate) fn prepare_wait(&self) { self.move_state_to(RunnerState::Idle); }
    pub(crate) fn wakeup(&self) { self.move_state_to(RunnerState::HandlingMainEvents); }
    pub(crate) fn loop_destroyed(&self) { self.move_state_to(RunnerState::Destroyed); }

    /// Dispatches or buffers a `WindowEvent::Touch` alongside its captured Win32 pointer sample
    /// so buffered events (e.g. a pen cancel arriving during a finger event) retain their own
    /// `pointer_id` and telemetry instead of inheriting an outer thread-local slot.
    pub(crate) fn send_touch_event(
        &self,
        window_id: WindowId,
        touch: Touch,
        sample: Option<(Option<u32>, Win32PointerSample)>,
    ) {
        self.send_touch_event_scoped(window_id, touch, sample, || ());
    }

    /// Like [`Self::send_touch_event`], but runs `enter_guard` strictly around the immediate
    /// callback invocation for `touch` — skipped when `touch` is buffered and dropped before
    /// `dispatch_buffered_events` drains queued re-entrant events.
    pub(crate) fn send_touch_event_scoped<G>(
        &self,
        window_id: WindowId,
        touch: Touch,
        sample: Option<(Option<u32>, Win32PointerSample)>,
        enter_guard: impl FnOnce() -> G,
    ) {
        if self.should_buffer() {
            self.event_buffer.borrow_mut().push_back(BufferedEvent::Touch {
                window_id,
                touch,
                sample,
            });
        } else {
            {
                let _scope = PointerSampleScope::enter(sample);
                let _guard = enter_guard();
                self.call_event_handler(InternalEvent::WindowEvent {
                    window_id,
                    event: WindowEvent::Touch(touch),
                });
            }
            self.dispatch_buffered_events();
        }
    }

    pub(crate) fn send_event(&self, event: InternalEvent) {
        if matches!(event, InternalEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. }) {
            if !self.should_buffer() {
                self.call_event_handler(event);
                self.dispatch_buffered_events();
            }
        } else if self.should_buffer() {
            let buffered = match event {
                InternalEvent::ScaleFactorChanged {
                    window_id,
                    scale_factor,
                    new_inner_size,
                    window_state,
                    destroyed,
                } => {
                    let initial_size = *new_inner_size.lock().unwrap_or_else(|e| e.into_inner());
                    BufferedEvent::ScaleFactorChanged {
                        window_id,
                        scale_factor,
                        initial_size,
                        cell: new_inner_size,
                        window_state,
                        destroyed,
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
                BufferedEvent::Touch { window_id, touch, sample } => {
                    let _scope = PointerSampleScope::enter(sample);
                    self.call_event_handler(InternalEvent::WindowEvent {
                        window_id,
                        event: WindowEvent::Touch(touch),
                    });
                }
                BufferedEvent::ScaleFactorChanged {
                    window_id,
                    scale_factor,
                    initial_size,
                    cell,
                    window_state,
                    destroyed,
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
                        let flags =
                            window_state.lock().unwrap_or_else(|e| e.into_inner()).window_flags;
                        if !destroyed.load(Ordering::Acquire) {
                            let hwnd = ptr::with_exposed_provenance_mut::<c_void>(window_id.0 as usize);
                            flags.set_size(hwnd, chosen);
                        }
                    }
                }
            }
        }
        self.flush_pending_redraws();
    }

    fn flush_pending_redraws(&self) {
        while !self.should_buffer() && self.runner_state.get() != RunnerState::Destroyed {
            // Pop outside any borrow or lock so OS calls never collide with re-entrant `WM_PAINT`.
            let next = self.pending_redraws.borrow_mut().pop();
            let Some(pending) = next else { break };
            let (Some(destroyed), Some(window_state)) =
                (pending.destroyed.upgrade(), pending.window_state.upgrade())
            else {
                continue;
            };
            if destroyed.load(Ordering::Acquire) {
                continue;
            }
            let should_redraw = {
                let mut state = window_state.lock().unwrap_or_else(|e| e.into_inner());
                mem::take(&mut state.redraw_requested)
            };
            if should_redraw && !destroyed.load(Ordering::Acquire) {
                // SAFETY: `pending.window` is a live HWND owned by this UI thread and no locks or
                // `RefCell` borrows are held while requesting the deferred internal paint wake.
                ignore(unsafe {
                    RedrawWindow(pending.window, ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT)
                });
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
