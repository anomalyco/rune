//! Single-threaded browser event loop, concrete active loop, microtask proxy, and runner state machine.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, WebDisplayHandle};
use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use web_sys::{Document, PageTransitionEvent, Window};

use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend,
};
use crate::dpi::PhysicalSize;
use crate::event::{DeviceEvent, DeviceEvents, DeviceId, StartCause, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError,
    EventLoopProxy, NotSupportedError, OsError, OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::platform::web::{
    PollStrategy, WaitUntilStrategy, WebEventLoopConfig, next_web_raw_handle_id,
    next_web_window_id,
};
use crate::window::{Theme, WindowAttributes, WindowId};

use super::canvas::{CanvasState, EventListenerHandle, dispatch_scale_change};
use super::detach::{DetachGuard, current_detach_epoch};
use super::input;
use super::observers::{IntersectionObserverHandle, ResizeScaleObserver, theme_observer};
use super::schedule::{AnimationFrameRequest, TimeoutRequest, schedule_microtask};
use super::turn_queue::{
    DrainSchedule, MicrotaskDrainBudget, TurnQueue, external_turn_depth, register_external_turn_wake_hook, should_defer_sync_wake,
};
use super::window::{WebWindow, web_monitor_handle};
use super::{is_dark_mode, is_visible};

thread_local! {
    static NEXT_LOOP_ID: Cell<u64> = const { Cell::new(1) };
    static LOOP_REGISTRY: RefCell<Vec<(u64, Box<dyn Any>)>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_RUNNERS: RefCell<Vec<(u64, Box<dyn Any>)>> = const { RefCell::new(Vec::new()) };
}

fn register_loop<T: 'static>(id: u64, runner: Weak<RunnerInner<T>>) {
    LOOP_REGISTRY.with(|reg| reg.borrow_mut().push((id, Box::new(runner))));
}

fn unregister_loop(id: u64) {
    LOOP_REGISTRY
        .try_with(|reg| {
            if let Ok(mut reg) = reg.try_borrow_mut() {
                reg.retain(|(entry_id, _)| *entry_id != id);
            }
        })
        .ok();
}

fn pin_active_runner<T: 'static>(id: u64, runner: Rc<RunnerInner<T>>) {
    ACTIVE_RUNNERS.with(|reg| reg.borrow_mut().push((id, Box::new(runner))));
}

fn unpin_active_runner(id: u64) {
    let removed = ACTIVE_RUNNERS
        .try_with(|reg| {
            let Ok(mut reg) = reg.try_borrow_mut() else {
                return None;
            };
            let pos = reg.iter().position(|(entry_id, _)| *entry_id == id)?;
            Some(reg.swap_remove(pos).1)
        })
        .ok()
        .flatten();
    drop(removed);
}

fn lookup_loop<T: 'static>(id: u64) -> Option<Rc<RunnerInner<T>>> {
    LOOP_REGISTRY.with(|reg| {
        reg.borrow()
            .iter()
            .find(|(entry_id, _)| *entry_id == id)
            .and_then(|(_, any)| any.downcast_ref::<Weak<RunnerInner<T>>>())
            .and_then(Weak::upgrade)
    })
}

/// Zero-sized concrete Web display handle.
#[derive(Clone, Copy, Default)]
pub(crate) struct WebDisplayHandleImpl;

impl DisplayBackend for WebDisplayHandleImpl {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::Web(WebDisplayHandle::new());
        // SAFETY: `WebDisplayHandle` carries no raw pointer and borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

enum QueuedEvent {
    Window { window_id: WindowId, event: WindowEvent },
    Device { device_id: DeviceId, event: DeviceEvent },
    ScaleChange { canvas: Weak<RefCell<CanvasState>>, size: PhysicalSize<u32>, scale: f64 },
    Suspended,
    Resumed,
}

enum RunningPhase {
    Init,
    Poll(#[allow(dead_code)] TimeoutRequest),
    Wait { start: Instant },
    WaitUntil { start: Instant, end: Instant, #[allow(dead_code)] timeout: TimeoutRequest },
    Exiting,
}

enum RunnerState {
    Pending,
    Running(RunningPhase),
    Destroyed,
}

/// Non-generic browser runner core shared between [`WebEventLoop<T>`] and [`WebActiveLoop`].
pub(crate) struct RunnerCore {
    loop_id: u64,
    detach_epoch: u64,
    window: Window,
    document: Document,
    control_flow: Cell<ControlFlow>,
    poll_strategy: Cell<PollStrategy>,
    wait_until_strategy: Cell<WaitUntilStrategy>,
    exit: Cell<bool>,
    stopped: Cell<bool>,
    suspended: Cell<bool>,
    dispatching: Cell<bool>,
    device_events: Cell<DeviceEvents>,
    state: RefCell<RunnerState>,
    batch_depth: Cell<u32>,
    batch_dirty: Cell<bool>,
    drain_scheduled: Cell<bool>,
    microtask_budget: MicrotaskDrainBudget,
    drain_timeout: RefCell<Option<TimeoutRequest>>,
    all_canvases: RefCell<Vec<(WindowId, Weak<RefCell<CanvasState>>)>>,
    redraw_pending: RefCell<Vec<WindowId>>,
    destroy_pending: RefCell<VecDeque<WindowId>>,
    global_listeners: RefCell<Vec<Box<dyn Any>>>,
    _pin_detach: RefCell<Option<DetachGuard>>,
    ops: RefCell<Option<Rc<dyn RunnerOps>>>,
}

trait RunnerOps { fn push_event(&self, event: QueuedEvent); fn wake_turn(&self); fn schedule_pending_drain(&self); }
impl<T: 'static> RunnerOps for Weak<RunnerInner<T>> {
    fn push_event(&self, event: QueuedEvent) { if let Some(r) = self.upgrade() { r.queue.borrow_mut().push_event(event); } }
    fn wake_turn(&self) { if let Some(r) = self.upgrade() { r.wake_turn(); } }
    fn schedule_pending_drain(&self) { if let Some(r) = self.upgrade() { r.schedule_pending_drain(); } }
}

/// Unwind-safe RAII guard deferring synchronous wakes until the outermost batch exits.
pub(crate) struct EventBatchGuard { core: Rc<RunnerCore> }

impl Drop for EventBatchGuard {
    fn drop(&mut self) {
        let depth = self.core.batch_depth.get().saturating_sub(1);
        self.core.batch_depth.set(depth);
        if depth == 0 && self.core.batch_dirty.replace(false) && !std::thread::panicking() {
            self.core.wake_or_defer();
        }
    }
}

pub(crate) struct RunnerInner<T: 'static> {
    core: Rc<RunnerCore>,
    app: RefCell<Option<Box<dyn ApplicationHandler<T>>>>,
    queue: RefCell<TurnQueue<QueuedEvent, T>>,
}

/// Thread-safe handle waking a [`WebEventLoop`] with custom user events `T` via `queueMicrotask`.
pub struct WebProxy<T: Send + 'static> {
    loop_id: u64,
    _marker: PhantomData<fn(T)>,
}

impl<T: Send + 'static> Clone for WebProxy<T> {
    fn clone(&self) -> Self {
        Self { loop_id: self.loop_id, _marker: PhantomData }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for WebProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        let Some(runner) = lookup_loop::<T>(self.loop_id) else {
            return Err(EventLoopClosed(event));
        };
        if runner.core.is_closed() {
            return Err(EventLoopClosed(event));
        }
        runner.queue.borrow_mut().stage_user_event(event);
        runner.schedule_pending_drain();
        Ok(())
    }
}

/// Concrete active event-loop context passed into [`ApplicationHandler`] callbacks on Web.
pub struct WebActiveLoop {
    core: Rc<RunnerCore>,
}

impl WebActiveLoop {
    pub(crate) fn set_web_poll_strategy(&self, strategy: PollStrategy) {
        self.core.poll_strategy.set(strategy);
    }
    pub(crate) fn web_poll_strategy(&self) -> PollStrategy {
        self.core.poll_strategy.get()
    }
    pub(crate) fn set_web_wait_until_strategy(&self, strategy: WaitUntilStrategy) {
        self.core.wait_until_strategy.set(strategy);
    }
    pub(crate) fn web_wait_until_strategy(&self) -> WaitUntilStrategy {
        self.core.wait_until_strategy.get()
    }
}

impl ActiveLoopBackend for WebActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<WebWindow, OsError> {
        let window_id = next_web_window_id();
        let raw_handle_id = next_web_raw_handle_id()?;

        let canvas_state = CanvasState::create(
            window_id,
            raw_handle_id,
            self.core.window.clone(),
            self.core.document.clone(),
            &attrs,
        )?;
        let raw_canvas = canvas_state.raw.clone();
        let canvas = Rc::new(RefCell::new(canvas_state));

        self.core.attach_canvas(window_id, &canvas);
        canvas.borrow().sync_initial_focus();
        self.core.all_canvases.borrow_mut().push((window_id, Rc::downgrade(&canvas)));

        let destroy_core = Rc::downgrade(&self.core);
        let destroy_fn = Box::new(move || {
            if let Some(core) = destroy_core.upgrade() {
                core.notify_destroy_window(window_id);
            }
        });
        Ok(WebWindow::new(
            window_id,
            raw_handle_id,
            self.core.window.clone(),
            raw_canvas,
            canvas,
            destroy_fn,
        ))
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        web_monitor_handle(&self.core.window).into_iter().collect()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        web_monitor_handle(&self.core.window)
    }

    fn listen_device_events(&self, allowed: DeviceEvents) { self.core.device_events.set(allowed); }
    fn system_theme(&self) -> Option<Theme> {
        is_dark_mode(&self.core.window).map(|d| if d { Theme::Dark } else { Theme::Light })
    }
    fn set_control_flow(&self, control_flow: ControlFlow) { self.core.control_flow.set(control_flow); }
    fn control_flow(&self) -> ControlFlow { self.core.control_flow.get() }
    fn exit(&self) { self.core.exit.set(true); }
    fn exiting(&self) -> bool { self.core.exit.get() }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(WebDisplayHandleImpl)
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        WebDisplayHandleImpl.display_handle()
    }
}

/// Top-level Web (`wasm32`) event loop.
pub struct WebEventLoop<T: 'static> {
    runner: Rc<RunnerInner<T>>,
    spawned: Cell<bool>,
}

impl<T: 'static> Drop for WebEventLoop<T> {
    fn drop(&mut self) {
        if !self.spawned.get() {
            unregister_loop(self.runner.core.loop_id);
        }
    }
}

impl<T: 'static> WebEventLoop<T> {
    /// Creates a new browser event loop attached to `web_sys::window()`.
    pub fn new(config: WebEventLoopConfig) -> Result<Self, EventLoopError> {
        let window = web_sys::window()
            .ok_or_else(|| EventLoopError::Os(OsError::new("web_sys::window() unavailable")))?;
        let document = window
            .document()
            .ok_or_else(|| EventLoopError::Os(OsError::new("window.document() unavailable")))?;
        let loop_id = NEXT_LOOP_ID.with(|cell| {
            let id = cell.get();
            cell.set(id.wrapping_add(1).max(1));
            id
        });
        let core = Rc::new(RunnerCore {
            loop_id,
            detach_epoch: current_detach_epoch(),
            window,
            document,
            control_flow: Cell::new(ControlFlow::default()),
            poll_strategy: Cell::new(config.poll_strategy),
            wait_until_strategy: Cell::new(config.wait_until_strategy),
            exit: Cell::new(false),
            stopped: Cell::new(false),
            suspended: Cell::new(false),
            dispatching: Cell::new(false),
            device_events: Cell::new(DeviceEvents::default()),
            state: RefCell::new(RunnerState::Pending),
            batch_depth: Cell::new(0),
            batch_dirty: Cell::new(false),
            drain_scheduled: Cell::new(false),
            microtask_budget: MicrotaskDrainBudget::default(),
            drain_timeout: RefCell::new(None),
            all_canvases: RefCell::new(Vec::new()),
            redraw_pending: RefCell::new(Vec::new()),
            destroy_pending: RefCell::new(VecDeque::new()),
            global_listeners: RefCell::new(Vec::new()),
            _pin_detach: RefCell::new(None),
            ops: RefCell::new(None),
        });
        let runner = Rc::new(RunnerInner {
            core: Rc::clone(&core),
            app: RefCell::new(None),
            queue: RefCell::new(TurnQueue::new()),
        });
        *core.ops.borrow_mut() = Some(Rc::new(Rc::downgrade(&runner)) as Rc<dyn RunnerOps>);
        register_loop(loop_id, Rc::downgrade(&runner));
        Ok(Self { runner, spawned: Cell::new(false) })
    }

    pub(crate) fn spawn_app(self, app: Box<dyn ApplicationHandler<T>>) {
        self.spawned.set(true);
        let runner = Rc::clone(&self.runner);
        let loop_id = runner.core.loop_id;
        *runner.app.borrow_mut() = Some(app);
        *runner.core.state.borrow_mut() = RunnerState::Running(RunningPhase::Init);
        pin_active_runner(loop_id, Rc::clone(&runner));
        *runner.core._pin_detach.borrow_mut() = Some(DetachGuard::new(move || {
            unregister_loop(loop_id);
            unpin_active_runner(loop_id);
        }));
        runner.core.install_global_listeners();
        runner.run_turn(StartCause::Init, Some(QueuedEvent::Resumed));
    }

    pub(crate) fn set_web_poll_strategy(&self, strategy: PollStrategy) {
        self.runner.core.poll_strategy.set(strategy);
    }
    pub(crate) fn web_poll_strategy(&self) -> PollStrategy {
        self.runner.core.poll_strategy.get()
    }
    pub(crate) fn set_web_wait_until_strategy(&self, strategy: WaitUntilStrategy) {
        self.runner.core.wait_until_strategy.set(strategy);
    }
    pub(crate) fn web_wait_until_strategy(&self) -> WaitUntilStrategy {
        self.runner.core.wait_until_strategy.get()
    }
}

impl<T: Send + 'static> EventLoopBackend<T> for WebEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::from_inner(WebProxy {
            loop_id: self.runner.core.loop_id,
            _marker: PhantomData,
        })
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(WebDisplayHandleImpl)
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        WebDisplayHandleImpl.display_handle()
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.runner.core.device_events.set(allowed);
    }
    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.runner.core.control_flow.set(control_flow);
    }

    fn run_app(self, _app: &mut dyn ApplicationHandler<T>) -> Result<(), EventLoopError> {
        Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "use EventLoopExtWebSys::spawn_app on Web",
        )))
    }
}

impl RunnerCore {
    fn is_closed(&self) -> bool {
        self.stopped.get()
            || self.detach_epoch != current_detach_epoch()
            || matches!(
                *self.state.borrow(),
                RunnerState::Destroyed | RunnerState::Running(RunningPhase::Exiting)
            )
    }

    fn ops(&self) -> Option<Rc<dyn RunnerOps>> { self.ops.borrow().clone() }

    fn wake_or_defer(&self) {
        let (dispatching, batch) = (self.dispatching.get(), self.batch_depth.get());
        if should_defer_sync_wake(dispatching, batch, external_turn_depth()) {
            if batch > 0 { self.batch_dirty.set(true); }
            else if !dispatching && let Some(ops) = self.ops() { ops.schedule_pending_drain(); }
        } else if let Some(ops) = self.ops() {
            ops.wake_turn();
        }
    }

    fn device_events_active(&self) -> bool {
        match self.device_events.get() {
            DeviceEvents::Always => true,
            DeviceEvents::Never => false,
            DeviceEvents::WhenFocused => self.all_canvases.borrow().iter().any(|(_, c)| {
                c.upgrade().is_some_and(|c| c.borrow().has_focus.get())
            }),
        }
    }

    fn notify_destroy_window(&self, id: WindowId) {
        self.destroy_pending.borrow_mut().push_back(id);
        self.wake_or_defer();
    }

    pub(crate) fn begin_batch(self: &Rc<Self>) -> EventBatchGuard {
        self.batch_depth.set(self.batch_depth.get().saturating_add(1));
        EventBatchGuard { core: Rc::clone(self) }
    }

    fn push_event(&self, event: QueuedEvent) {
        if self.is_closed() { return; }
        let Some(ops) = self.ops() else { return };
        ops.push_event(event);
        self.wake_or_defer();
    }

    fn attach_canvas(self: &Rc<Self>, window_id: WindowId, canvas: &Rc<RefCell<CanvasState>>) {
        let mut c = canvas.borrow_mut();
        let weak_core = Rc::downgrade(self);
        let emit: Rc<dyn Fn(WindowEvent)> = Rc::new({
            let core = weak_core.clone();
            move |event| {
                if let Some(core) = core.upgrade() {
                    core.push_event(QueuedEvent::Window { window_id, event });
                }
            }
        });
        let raw = c.raw.clone();
        let has_focus = Rc::clone(&c.has_focus);
        let prevent_default = Rc::clone(&c.prevent_default);
        c.listeners.attach(self.window.clone(), raw, has_focus, prevent_default, weak_core.clone(), emit);

        let weak_canvas = Rc::downgrade(canvas);
        c.resize_scale = ResizeScaleObserver::new(
            self.window.clone(), self.document.clone(), c.raw.clone(), c.style.clone(),
            {
                let (core, weak_canvas) = (weak_core.clone(), weak_canvas.clone());
                move |size, scale| {
                    if let Some(core) = core.upgrade() {
                        core.push_event(QueuedEvent::ScaleChange {
                            canvas: weak_canvas.clone(), size, scale,
                        });
                    }
                }
            },
            {
                let (core, weak_canvas) = (weak_core.clone(), weak_canvas.clone());
                move |size| {
                    let changed = weak_canvas.upgrade().is_some_and(|canvas| {
                        let canvas = canvas.borrow();
                        canvas.current_size.set(size);
                        canvas.old_size.replace(size) != size
                    });
                    if changed && let Some(core) = core.upgrade() {
                        core.push_event(QueuedEvent::Window {
                            window_id, event: WindowEvent::Resized(size),
                        });
                    }
                }
            },
        );

        c.intersection = IntersectionObserverHandle::new(c.raw.as_ref(), {
            let (core, weak_canvas) = (weak_core.clone(), weak_canvas.clone());
            move |intersecting| {
                let Some(core) = core.upgrade() else { return };
                if let Some(occluded) = weak_canvas.upgrade().and_then(|canvas| {
                    canvas.borrow_mut().occlusion.on_intersection(intersecting, is_visible(&core.document))
                }) {
                    core.push_event(QueuedEvent::Window { window_id, event: WindowEvent::Occluded(occluded) });
                }
            }
        });

        c.dark_mode = theme_observer(&self.window, {
            let core = weak_core.clone();
            move |theme| {
                if let Some(core) = core.upgrade() {
                    core.push_event(QueuedEvent::Window {
                        window_id, event: WindowEvent::ThemeChanged(theme),
                    });
                }
            }
        });

        c.animation_frame = Some(AnimationFrameRequest::new(self.window.clone(), {
            let core = weak_core;
            move || {
                let Some(core) = core.upgrade() else { return };
                let mut pending = core.redraw_pending.borrow_mut();
                if !pending.contains(&window_id) { pending.push(window_id); }
                drop(pending);
                core.wake_or_defer();
            }
        }));
    }

    fn install_global_listeners(self: &Rc<Self>) {
        let mut list = self.global_listeners.borrow_mut();
        let weak_core = Rc::downgrade(self);

        list.push(Box::new(EventListenerHandle::new(
            self.document.clone(), "visibilitychange",
            Closure::<dyn FnMut(web_sys::Event)>::new({
                let core = weak_core.clone();
                move |_| {
                    let Some(core) = core.upgrade() else { return };
                    if core.suspended.get() { return; }
                    let canvases: Vec<_> = core.all_canvases.borrow().clone();
                    let visible = is_visible(&core.document);
                    for (window_id, weak) in canvases {
                        let Some(canvas) = weak.upgrade() else { continue };
                        let occluded = canvas.borrow_mut().occlusion.on_visibility(visible);
                        drop(canvas);
                        if let Some(occluded) = occluded {
                            core.push_event(QueuedEvent::Window { window_id, event: WindowEvent::Occluded(occluded) });
                        }
                    }
                }
            }),
        )));

        for (name, is_show) in [("pageshow", true), ("pagehide", false)] {
            list.push(Box::new(EventListenerHandle::new(
                self.window.clone(), name,
                Closure::<dyn FnMut(PageTransitionEvent)>::new({
                    let core = weak_core.clone();
                    move |e: PageTransitionEvent| {
                        let Some(core) = core.upgrade() else { return };
                        if e.persisted() {
                            core.suspended.set(!is_show);
                            core.push_event(if is_show { QueuedEvent::Resumed } else { QueuedEvent::Suspended });
                        } else if !is_show {
                            core.exit.set(true);
                            core.wake_or_defer();
                        }
                    }
                }),
            )));
        }

        input::attach_global_device_listeners(
            &self.window,
            &mut list,
            weak_core.clone(),
            Rc::new({
                let core = weak_core.clone();
                move || core.upgrade().is_some_and(|c| c.device_events_active())
            }),
            Rc::new({
                let core = weak_core;
                move |device_id, event| {
                    if let Some(core) = core.upgrade() {
                        core.push_event(QueuedEvent::Device { device_id, event });
                    }
                }
            }),
        );
    }

    fn finish_destroyed(&self) {
        self.stopped.set(true);
        unregister_loop(self.loop_id);
        unpin_active_runner(self.loop_id);
        *self._pin_detach.borrow_mut() = None;
        *self.drain_timeout.borrow_mut() = None;
        *self.ops.borrow_mut() = None;
        self.global_listeners.borrow_mut().clear();
        let canvases = std::mem::take(&mut *self.all_canvases.borrow_mut());
        *self.state.borrow_mut() = RunnerState::Destroyed;
        for (_, weak) in canvases {
            if let Some(canvas) = weak.upgrade()
                && let Ok(mut c) = canvas.try_borrow_mut()
            {
                c.remove_listeners();
            }
        }
    }
}

impl<T: 'static> RunnerInner<T> {
    fn active_loop(&self) -> ActiveEventLoop {
        ActiveEventLoop::from_inner(WebActiveLoop { core: Rc::clone(&self.core) })
    }

    fn has_ready_work(&self) -> bool {
        self.queue.borrow().has_ready_work()
            || !self.core.destroy_pending.borrow().is_empty()
            || !self.core.redraw_pending.borrow().is_empty()
            || self.core.exit.get()
    }

    fn has_pending_work(&self) -> bool {
        self.has_ready_work() || self.queue.borrow().has_staged_user_events()
    }

    fn schedule_pending_drain(self: &Rc<Self>) {
        if self.core.is_closed() { return; }
        if external_turn_depth() > 0 {
            let weak = Rc::downgrade(self);
            register_external_turn_wake_hook(self.core.loop_id, move || {
                if let Some(r) = weak.upgrade() { r.schedule_pending_drain(); }
            });
            return;
        }
        if self.core.drain_scheduled.replace(true) { return; }
        let weak = Rc::downgrade(self);
        let run = move |from_macrotask: bool| {
            let Some(r) = weak.upgrade() else { return };
            if from_macrotask { let prev = r.core.drain_timeout.borrow_mut().take(); drop(prev); r.core.microtask_budget.reset(); }
            r.core.drain_scheduled.set(false);
            if r.core.is_closed() { return; }
            if external_turn_depth() > 0 { r.schedule_pending_drain(); return; }
            r.queue.borrow_mut().promote_staged_user_events();
            if r.has_ready_work() { r.wake_turn(); }
            if !r.core.drain_scheduled.get() { r.core.microtask_budget.reset(); }
        };
        if self.core.microtask_budget.next_schedule() == DrainSchedule::Microtask {
            schedule_microtask(&self.core.window, move || run(false));
        } else {
            let prev = self.core.drain_timeout.borrow_mut().replace(TimeoutRequest::new(self.core.window.clone(), 0, move || run(true)));
            drop(prev);
        }
    }

    fn wake_turn(self: &Rc<Self>) {
        if self.core.is_closed() || self.core.dispatching.get() { return; }
        let cause = {
            let state = self.core.state.borrow();
            match &*state {
                RunnerState::Running(RunningPhase::Init) => StartCause::Init,
                RunnerState::Running(RunningPhase::Poll(_)) => return,
                RunnerState::Running(RunningPhase::Wait { start }) => {
                    StartCause::WaitCancelled { start: *start, requested_resume: None }
                }
                RunnerState::Running(RunningPhase::WaitUntil { start, end, .. }) => {
                    StartCause::WaitCancelled { start: *start, requested_resume: Some(*end) }
                }
                RunnerState::Pending | RunnerState::Destroyed | RunnerState::Running(RunningPhase::Exiting) => return,
            }
        };
        self.run_turn(cause, None);
    }

    fn drain_destroyed_windows(&self, app: &mut dyn ApplicationHandler<T>, active: &ActiveEventLoop) {
        loop {
            let next_id = self.core.destroy_pending.borrow_mut().pop_front();
            let Some(id) = next_id else { break };
            let mut removed = Vec::new();
            let mut canvases = self.core.all_canvases.borrow_mut();
            let mut i = 0;
            while i < canvases.len() {
                if canvases[i].0 == id { removed.push(canvases.swap_remove(i)); } else { i += 1; }
            }
            drop(canvases);
            drop(removed);
            self.core.redraw_pending.borrow_mut().retain(|&wid| wid != id);
            app.window_event(active, id, WindowEvent::Destroyed);
        }
    }

    fn drain_queued(&self, app: &mut dyn ApplicationHandler<T>, active: &ActiveEventLoop) {
        loop {
            let next_ev = self.queue.borrow_mut().pop_event();
            if let Some(ev) = next_ev {
                match ev {
                    QueuedEvent::Window { window_id, event } => app.window_event(active, window_id, event),
                    QueuedEvent::Device { device_id, event } => app.device_event(active, device_id, event),
                    QueuedEvent::ScaleChange { canvas, size, scale } => {
                        if let Some(canvas) = canvas.upgrade() {
                            let wid = canvas.borrow().id;
                            dispatch_scale_change(&canvas, size, scale, |ev| {
                                app.window_event(active, wid, ev);
                            });
                        }
                    }
                    QueuedEvent::Suspended => app.suspended(active),
                    QueuedEvent::Resumed => app.resumed(active),
                }
                continue;
            }
            let next_user = self.queue.borrow_mut().pop_ready_user_event();
            if let Some(user_ev) = next_user {
                app.user_event(active, user_ev);
                continue;
            }
            break;
        }
    }

    fn run_turn(self: &Rc<Self>, cause: StartCause, initial: Option<QueuedEvent>) {
        if self.core.is_closed() { return; }
        if self.core.dispatching.replace(true) {
            if let Some(ev) = initial { self.queue.borrow_mut().push_event(ev); }
            return;
        }
        if let Some(ev) = initial { self.queue.borrow_mut().push_event_front(ev); }
        let active = self.active_loop();
        let _turn_clock = rune_core::time::enter_turn_clock();
        let taken_app = self.app.borrow_mut().take();
        if let Some(mut app) = taken_app {
            app.new_events(&active, cause);
            self.drain_queued(app.as_mut(), &active);
            self.drain_destroyed_windows(app.as_mut(), &active);

            let redraws = std::mem::take(&mut *self.core.redraw_pending.borrow_mut());
            if !redraws.is_empty() {
                rune_core::time::refresh_turn_clock();
                for window_id in redraws {
                    app.window_event(&active, window_id, WindowEvent::RedrawRequested);
                    self.drain_queued(app.as_mut(), &active);
                }
                rune_core::time::refresh_turn_clock();
            }
            self.drain_destroyed_windows(app.as_mut(), &active);

            app.about_to_wait(&active);
            self.drain_destroyed_windows(app.as_mut(), &active);

            if self.core.exit.get() {
                *self.core.state.borrow_mut() = RunnerState::Running(RunningPhase::Exiting);
                app.exiting(&active);
                drop(app);
                self.core.finish_destroyed();
            } else {
                *self.app.borrow_mut() = Some(app);
                self.apply_control_flow();
            }
        }
        self.core.dispatching.set(false);
        if !self.core.is_closed() && self.has_pending_work() {
            self.schedule_pending_drain();
        }
    }

    fn apply_control_flow(self: &Rc<Self>) {
        let phase = if self.core.exit.get() {
            RunningPhase::Exiting
        } else {
            match self.core.control_flow.get() {
                ControlFlow::Poll => {
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.core.window.clone(), 0, move || {
                        if let Some(runner) = weak.upgrade() { runner.run_turn(StartCause::Poll, None); }
                    });
                    RunningPhase::Poll(timeout)
                }
                ControlFlow::Wait => RunningPhase::Wait { start: rune_core::time::turn_now() },
                ControlFlow::WaitUntil(end) => {
                    let start = rune_core::time::refresh_turn_clock();
                    let delay_ms = end.checked_duration_since(start).map_or(0, |d| d.as_millis().min(i32::MAX as u128) as i32);
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.core.window.clone(), delay_ms, move || {
                        if let Some(runner) = weak.upgrade() {
                            runner.run_turn(StartCause::ResumeTimeReached { start, requested_resume: end }, None);
                        }
                    });
                    RunningPhase::WaitUntil { start, end, timeout }
                }
            }
        };
        *self.core.state.borrow_mut() = RunnerState::Running(phase);
    }
}