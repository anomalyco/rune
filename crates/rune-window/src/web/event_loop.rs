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

use super::canvas::{CanvasState, EventListenerHandle};
use super::detach::{DetachGuard, current_detach_epoch};
use super::input;
use super::observers::{IntersectionObserverHandle, ResizeScaleObserver, theme_observer};
use super::schedule::{AnimationFrameRequest, TimeoutRequest};
use super::turn_queue::{
    MicrotaskDrainBudget, TurnQueue, WebLifecycleInput, external_turn_depth,
    should_defer_sync_wake, step_web_lifecycle,
};
use super::window::{WebWindow, web_monitor_handle};
use super::{is_dark_mode, is_visible};

mod runner;

thread_local! {
    static NEXT_LOOP_ID: Cell<u64> = const { Cell::new(1) };
    static LOOP_REGISTRY: RefCell<Vec<(u64, Box<dyn Any>)>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_RUNNERS: RefCell<Vec<(u64, Box<dyn Any>)>> = const { RefCell::new(Vec::new()) };
}

fn register_loop(id: u64, runner: Box<dyn Any>) {
    LOOP_REGISTRY.with(|reg| reg.borrow_mut().push((id, runner)));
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

fn pin_active_runner(id: u64, runner: Box<dyn Any>) {
    ACTIVE_RUNNERS.with(|reg| reg.borrow_mut().push((id, runner)));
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
    deferred_timer: Cell<Option<StartCause>>,
    microtask_budget: MicrotaskDrainBudget,
    drain_timeout: RefCell<Option<TimeoutRequest>>,
    all_canvases: RefCell<Vec<(WindowId, Weak<RefCell<CanvasState>>)>>,
    redraw_pending: RefCell<Vec<WindowId>>,
    destroy_pending: RefCell<VecDeque<WindowId>>,
    global_listeners: RefCell<Vec<Box<dyn Any>>>,
    _pin_detach: RefCell<Option<DetachGuard>>,
    ops: RefCell<Option<Rc<dyn RunnerOps>>>,
}

trait RunnerOps {
    fn is_alive(&self) -> bool;
    fn push_event(&self, event: QueuedEvent);
    fn promote_staged_user_events(&self);
    fn has_ready_queue(&self) -> bool;
    fn has_pending_queue(&self) -> bool;
    fn schedule_pending_drain(&self);
    fn run_turn(&self, cause: StartCause, initial: Option<QueuedEvent>);
}

impl<T: 'static> RunnerOps for Weak<RunnerInner<T>> {
    fn is_alive(&self) -> bool { self.strong_count() > 0 }
    fn push_event(&self, event: QueuedEvent) { if let Some(r) = self.upgrade() { r.queue.borrow_mut().push_event(event); } }
    fn promote_staged_user_events(&self) { if let Some(r) = self.upgrade() { r.queue.borrow_mut().promote_staged_user_events(); } }
    fn has_ready_queue(&self) -> bool { self.upgrade().is_some_and(|r| r.queue.borrow().has_ready_work()) }
    fn has_pending_queue(&self) -> bool { self.upgrade().is_some_and(|r| r.has_pending_queue()) }
    fn schedule_pending_drain(&self) { if let Some(r) = self.upgrade() { r.core.schedule_pending_drain(); } }
    fn run_turn(&self, cause: StartCause, initial: Option<QueuedEvent>) { if let Some(r) = self.upgrade() { r.run_turn(cause, initial); } }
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

struct ActiveTurn<'a, 'b, T: 'static> {
    queue: &'a RefCell<TurnQueue<QueuedEvent, T>>,
    app: &'a mut (dyn ApplicationHandler<T> + 'b),
}

impl<T: 'static> runner::TurnHost for ActiveTurn<'_, '_, T> {
    fn pop_event(&mut self) -> Option<QueuedEvent> { self.queue.borrow_mut().pop_event() }
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause) { self.app.new_events(active, cause); }
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) { self.app.window_event(active, window_id, event); }
    fn device_event(&mut self, active: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent) { self.app.device_event(active, device_id, event); }
    fn suspended(&mut self, active: &ActiveEventLoop) { self.app.suspended(active); }
    fn resumed(&mut self, active: &ActiveEventLoop) { self.app.resumed(active); }
    fn dispatch_user_event(&mut self, active: &ActiveEventLoop) -> bool {
        let next = self.queue.borrow_mut().pop_ready_user_event();
        let Some(ev) = next else { return false };
        self.app.user_event(active, ev);
        true
    }
    fn about_to_wait(&mut self, active: &ActiveEventLoop) { self.app.about_to_wait(active); }
    fn exiting(&mut self, active: &ActiveEventLoop) { self.app.exiting(active); }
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
        runner.core.schedule_pending_drain();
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
        let canvas_window = canvas_state.window.clone();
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
            canvas_window,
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
        let core = RunnerCore::new(config)?;
        let runner = Rc::new(RunnerInner {
            core: Rc::clone(&core),
            app: RefCell::new(None),
            queue: RefCell::new(TurnQueue::new()),
        });
        *core.ops.borrow_mut() = Some(Rc::new(Rc::downgrade(&runner)) as Rc<dyn RunnerOps>);
        register_loop(core.loop_id, Box::new(Rc::downgrade(&runner)));
        Ok(Self { runner, spawned: Cell::new(false) })
    }

    pub(crate) fn spawn_app(self, app: Box<dyn ApplicationHandler<T>>) {
        self.spawned.set(true);
        *self.runner.app.borrow_mut() = Some(app);
        self.runner.core.begin_spawn(Box::new(Rc::clone(&self.runner)));
        self.runner.run_turn(StartCause::Init, Some(QueuedEvent::Resumed));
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
        } else {
            self.wake_turn();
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
        let win = c.window.clone();
        let doc = c.document.clone();
        let raw = c.raw.clone();
        let has_focus = Rc::clone(&c.has_focus);
        let owned_focus_target = Rc::clone(&c.owned_focus_target);
        let prevent_default = Rc::clone(&c.prevent_default);
        c.listeners.attach(
            win.clone(),
            doc.clone(),
            raw,
            has_focus,
            owned_focus_target,
            prevent_default,
            weak_core.clone(),
            emit,
        );

        let weak_canvas = Rc::downgrade(canvas);
        c.resize_scale = ResizeScaleObserver::new(
            win.clone(), doc.clone(), c.raw.clone(), c.style.clone(),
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

        c.intersection = IntersectionObserverHandle::new(&win, c.raw.as_ref(), {
            let (core, weak_canvas) = (weak_core.clone(), weak_canvas.clone());
            move |intersecting| {
                let Some(core) = core.upgrade() else { return };
                if let Some(occluded) = weak_canvas.upgrade().and_then(|canvas| {
                    let mut c = canvas.borrow_mut();
                    let visible = is_visible(&c.document);
                    c.occlusion.on_intersection(intersecting, visible)
                }) {
                    core.push_event(QueuedEvent::Window { window_id, event: WindowEvent::Occluded(occluded) });
                }
            }
        });

        c.dark_mode = theme_observer(&win, {
            let core = weak_core.clone();
            move |theme| {
                if let Some(core) = core.upgrade() {
                    core.push_event(QueuedEvent::Window {
                        window_id, event: WindowEvent::ThemeChanged(theme),
                    });
                }
            }
        });

        if doc != self.document {
            let push_vis = {
                let (core, weak_canvas) = (weak_core.clone(), weak_canvas.clone());
                Rc::new(move |visible: bool| {
                    let Some(core) = core.upgrade() else { return };
                    if let Some(occluded) = weak_canvas
                        .upgrade()
                        .and_then(|canvas| canvas.borrow_mut().occlusion.on_visibility(visible))
                    {
                        core.push_event(QueuedEvent::Window {
                            window_id,
                            event: WindowEvent::Occluded(occluded),
                        });
                    }
                })
            };
            let vis_doc = doc.clone();
            let on_vis = Rc::clone(&push_vis);
            c.lifecycle_listeners.push(Box::new(EventListenerHandle::new(
                doc.clone(),
                "visibilitychange",
                Closure::<dyn FnMut(web_sys::Event)>::new(move |_| on_vis(is_visible(&vis_doc))),
            )));
            let show_doc = doc;
            let on_show = Rc::clone(&push_vis);
            c.lifecycle_listeners.push(Box::new(EventListenerHandle::new(
                win.clone(),
                "pageshow",
                Closure::<dyn FnMut(PageTransitionEvent)>::new(move |_| on_show(is_visible(&show_doc))),
            )));
            c.lifecycle_listeners.push(Box::new(EventListenerHandle::new(
                win.clone(),
                "pagehide",
                Closure::<dyn FnMut(PageTransitionEvent)>::new(move |_| push_vis(false)),
            )));
        }

        c.animation_frame = Some(AnimationFrameRequest::new(win, {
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

    /// Picks a visible `Window` for `setTimeout` scheduling so a hidden opener tab does not
    /// throttle timers for a visible same-origin popup window.
    pub(super) fn timer_window(&self) -> Window {
        if is_visible(&self.document) {
            return self.window.clone();
        }
        for (_, weak) in self.all_canvases.borrow().iter() {
            if let Some(canvas) = weak.upgrade()
                && let Ok(c) = canvas.try_borrow()
                && is_visible(&c.document)
            {
                return c.window.clone();
            }
        }
        self.window.clone()
    }

    fn apply_lifecycle(self: &Rc<Self>, input: WebLifecycleInput) {
        if self.is_closed() { return; }
        let step = step_web_lifecycle(&self.suspended, input);
        let _batch = self.begin_batch();
        if step.app_suspended == Some(false) {
            self.push_event(QueuedEvent::Resumed);
        }
        if let Some(visible) = step.sync_visibility {
            let canvases: Vec<_> = self.all_canvases.borrow().clone();
            for (window_id, weak) in canvases {
                let Some(canvas) = weak.upgrade() else { continue };
                let occluded = {
                    let mut c = canvas.borrow_mut();
                    // Foreign same-origin documents (popups) track their own visibility.
                    if c.document != self.document {
                        None
                    } else {
                        c.occlusion.on_visibility(visible)
                    }
                };
                drop(canvas);
                if let Some(occluded) = occluded {
                    self.push_event(QueuedEvent::Window { window_id, event: WindowEvent::Occluded(occluded) });
                }
            }
        }
        if step.app_suspended == Some(true) {
            self.push_event(QueuedEvent::Suspended);
        }
        if step.exit {
            self.exit.set(true);
            self.wake_or_defer();
        }
    }

    fn install_global_listeners(self: &Rc<Self>) {
        let mut list = self.global_listeners.borrow_mut();
        let weak_core = Rc::downgrade(self);

        for name in ["visibilitychange", "resume", "freeze"] {
            list.push(Box::new(EventListenerHandle::new(
                self.document.clone(), name,
                Closure::<dyn FnMut(web_sys::Event)>::new({
                    let core = weak_core.clone();
                    move |_| {
                        let Some(core) = core.upgrade() else { return };
                        let input = match name {
                            "freeze" => WebLifecycleInput::Freeze,
                            "resume" => WebLifecycleInput::Resume { doc_visible: is_visible(&core.document) },
                            _ => WebLifecycleInput::VisibilityChange { doc_visible: is_visible(&core.document) },
                        };
                        core.apply_lifecycle(input);
                    }
                }),
            )));
        }

        for (name, is_show) in [("pageshow", true), ("pagehide", false)] {
            list.push(Box::new(EventListenerHandle::new(
                self.window.clone(), name,
                Closure::<dyn FnMut(PageTransitionEvent)>::new({
                    let core = weak_core.clone();
                    move |e: PageTransitionEvent| {
                        let Some(core) = core.upgrade() else { return };
                        let persisted = e.persisted();
                        let input = if is_show {
                            WebLifecycleInput::PageShow { persisted, doc_visible: is_visible(&core.document) }
                        } else {
                            WebLifecycleInput::PageHide { persisted }
                        };
                        core.apply_lifecycle(input);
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
}

impl<T: 'static> RunnerInner<T> {
    fn has_pending_queue(&self) -> bool {
        let queue = self.queue.borrow();
        queue.has_ready_work() || queue.has_staged_user_events()
    }

    fn run_turn(&self, cause: StartCause, initial: Option<QueuedEvent>) {
        if self.core.is_closed() { return; }
        if self.core.dispatching.replace(true) {
            if let Some(ev) = initial { self.queue.borrow_mut().push_event(ev); }
            return;
        }
        if let Some(ev) = initial { self.queue.borrow_mut().push_event_front(ev); }
        let _turn_clock = rune_core::time::enter_turn_clock();
        let taken_app = self.app.borrow_mut().take();
        if let Some(mut app) = taken_app {
            let exiting = {
                let mut host = ActiveTurn { queue: &self.queue, app: app.as_mut() };
                runner::run_turn_body(&self.core, cause, &mut host)
            };
            if exiting {
                drop(app);
                self.core.finish_destroyed();
            } else {
                *self.app.borrow_mut() = Some(app);
                self.core.apply_control_flow();
            }
        }
        self.core.finish_turn();
    }
}
