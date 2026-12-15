//! Single-threaded browser event loop, active loop, microtask proxy, and runner state machine.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, WebDisplayHandle};
use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use web_sys::{Document, PageTransitionEvent, Window};

use crate::backend::{
    PlatformActiveLoop, PlatformDisplayHandle, PlatformEventLoop, PlatformEventLoopProxy,
    PlatformWindow,
};
use crate::cursor::{CustomCursor, CustomCursorSource};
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

struct WebDisplayHandleImpl;

impl PlatformDisplayHandle for WebDisplayHandleImpl {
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

pub(crate) struct RunnerInner<T: 'static> {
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
    app: RefCell<Option<Box<dyn ApplicationHandler<T>>>>,
    events: RefCell<VecDeque<QueuedEvent>>,
    user_events: RefCell<VecDeque<T>>,
    user_wake_scheduled: Cell<bool>,
    all_canvases: RefCell<Vec<(WindowId, Weak<RefCell<CanvasState>>)>>,
    redraw_pending: RefCell<Vec<WindowId>>,
    destroy_pending: RefCell<VecDeque<WindowId>>,
    global_listeners: RefCell<Vec<Box<dyn Any>>>,
    _pin_detach: RefCell<Option<DetachGuard>>,
}

/// Thread-safe handle waking a [`WebEventLoop`] with custom user events `T` via `queueMicrotask`.
pub struct WebProxy<T: Send + 'static> {
    loop_id: u64,
    _marker: PhantomData<fn(T)>,
}

impl<T: Send + 'static> PlatformEventLoopProxy<T> for WebProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        let Some(runner) = lookup_loop::<T>(self.loop_id) else {
            return Err(EventLoopClosed(event));
        };
        if runner.is_closed() {
            return Err(EventLoopClosed(event));
        }
        runner.user_events.borrow_mut().push_back(event);
        runner.schedule_pending_drain();
        Ok(())
    }
}

/// Active event-loop context passed into [`ApplicationHandler`] callbacks on Web.
pub struct WebActiveLoop<T: 'static> {
    runner: Rc<RunnerInner<T>>,
}

impl<T: 'static> PlatformActiveLoop for WebActiveLoop<T> {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Box<dyn PlatformWindow>, OsError> {
        let window_id = next_web_window_id();
        let raw_handle_id = next_web_raw_handle_id()?;

        let canvas_state = CanvasState::create(
            window_id,
            raw_handle_id,
            self.runner.window.clone(),
            self.runner.document.clone(),
            &attrs,
        )?;
        let raw_canvas = canvas_state.raw.clone();
        let canvas = Rc::new(RefCell::new(canvas_state));

        self.runner.attach_canvas(window_id, &canvas);
        canvas.borrow().sync_initial_focus();
        self.runner.all_canvases.borrow_mut().push((window_id, Rc::downgrade(&canvas)));

        let destroy_runner = Rc::downgrade(&self.runner);
        let destroy_fn = Box::new(move || {
            if let Some(runner) = destroy_runner.upgrade() {
                runner.notify_destroy_window(window_id);
            }
        });
        Ok(Box::new(WebWindow::new(
            window_id,
            raw_handle_id,
            self.runner.window.clone(),
            raw_canvas,
            canvas,
            destroy_fn,
        )))
    }

    fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor {
        CustomCursor::from_source(source)
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        web_monitor_handle(&self.runner.window).into_iter().collect()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        web_monitor_handle(&self.runner.window)
    }

    fn listen_device_events(&self, allowed: DeviceEvents) { self.runner.device_events.set(allowed); }
    fn system_theme(&self) -> Option<Theme> { is_dark_mode(&self.runner.window).map(|d| if d { Theme::Dark } else { Theme::Light }) }
    fn set_control_flow(&self, control_flow: ControlFlow) { self.runner.control_flow.set(control_flow); }
    fn control_flow(&self) -> ControlFlow { self.runner.control_flow.get() }
    fn exit(&self) { self.runner.exit.set(true); }
    fn exiting(&self) -> bool { self.runner.exit.get() }
    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::new(Arc::new(WebDisplayHandleImpl)) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { WebDisplayHandleImpl.display_handle() }
    fn set_web_poll_strategy(&self, strategy: PollStrategy) { self.runner.poll_strategy.set(strategy); }
    fn web_poll_strategy(&self) -> PollStrategy { self.runner.poll_strategy.get() }
    fn set_web_wait_until_strategy(&self, strategy: WaitUntilStrategy) { self.runner.wait_until_strategy.set(strategy); }
    fn web_wait_until_strategy(&self) -> WaitUntilStrategy { self.runner.wait_until_strategy.get() }
}

/// Top-level Web (`wasm32`) event loop implementing [`PlatformEventLoop`].
pub struct WebEventLoop<T: 'static> {
    runner: Rc<RunnerInner<T>>,
    spawned: Cell<bool>,
}

impl<T: 'static> Drop for WebEventLoop<T> {
    fn drop(&mut self) {
        if !self.spawned.get() {
            unregister_loop(self.runner.loop_id);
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
        let runner = Rc::new(RunnerInner {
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
            app: RefCell::new(None),
            events: RefCell::new(VecDeque::new()),
            user_events: RefCell::new(VecDeque::new()),
            user_wake_scheduled: Cell::new(false),
            all_canvases: RefCell::new(Vec::new()),
            redraw_pending: RefCell::new(Vec::new()),
            destroy_pending: RefCell::new(VecDeque::new()),
            global_listeners: RefCell::new(Vec::new()),
            _pin_detach: RefCell::new(None),
        });
        register_loop(loop_id, Rc::downgrade(&runner));
        Ok(Self { runner, spawned: Cell::new(false) })
    }
}

impl<T: Send + 'static> PlatformEventLoop<T> for WebEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::new(Arc::new(WebProxy { loop_id: self.runner.loop_id, _marker: PhantomData }))
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle { OwnedDisplayHandle::new(Arc::new(WebDisplayHandleImpl)) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { WebDisplayHandleImpl.display_handle() }
    fn listen_device_events(&self, allowed: DeviceEvents) { self.runner.device_events.set(allowed); }
    fn set_control_flow(&self, control_flow: ControlFlow) { self.runner.control_flow.set(control_flow); }

    fn run_app_dyn(self: Box<Self>, _app: &mut dyn ApplicationHandler<T>) -> Result<(), EventLoopError> {
        Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "use EventLoopExtWebSys::spawn_app on Web",
        )))
    }

    fn spawn_app_dyn(self: Box<Self>, app: Box<dyn ApplicationHandler<T>>) {
        self.spawned.set(true);
        let runner = Rc::clone(&self.runner);
        let loop_id = runner.loop_id;
        *runner.app.borrow_mut() = Some(app);
        *runner.state.borrow_mut() = RunnerState::Running(RunningPhase::Init);
        pin_active_runner(loop_id, Rc::clone(&runner));
        *runner._pin_detach.borrow_mut() = Some(DetachGuard::new(move || {
            unregister_loop(loop_id);
            unpin_active_runner(loop_id);
        }));
        runner.install_global_listeners();
        runner.run_turn(StartCause::Init, Some(QueuedEvent::Resumed));
    }

    fn set_web_poll_strategy(&self, strategy: PollStrategy) { self.runner.poll_strategy.set(strategy); }
    fn web_poll_strategy(&self) -> PollStrategy { self.runner.poll_strategy.get() }
    fn set_web_wait_until_strategy(&self, strategy: WaitUntilStrategy) { self.runner.wait_until_strategy.set(strategy); }
    fn web_wait_until_strategy(&self) -> WaitUntilStrategy { self.runner.wait_until_strategy.get() }
}

impl<T: 'static> RunnerInner<T> {
    fn is_closed(&self) -> bool {
        self.stopped.get()
            || self.detach_epoch != current_detach_epoch()
            || matches!(
                *self.state.borrow(),
                RunnerState::Destroyed | RunnerState::Running(RunningPhase::Exiting)
            )
    }

    fn active_loop(self: &Rc<Self>) -> ActiveEventLoop {
        ActiveEventLoop::new(Box::new(WebActiveLoop { runner: Rc::clone(self) }))
    }

    fn has_pending_work(&self) -> bool {
        !self.events.borrow().is_empty()
            || !self.user_events.borrow().is_empty()
            || !self.destroy_pending.borrow().is_empty()
            || !self.redraw_pending.borrow().is_empty()
    }

    fn schedule_pending_drain(self: &Rc<Self>) {
        if self.is_closed() || self.user_wake_scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        schedule_microtask(&self.window, move || {
            let Some(runner) = weak.upgrade() else { return };
            runner.user_wake_scheduled.set(false);
            if !runner.is_closed() && runner.has_pending_work() {
                runner.wake_turn();
            }
        });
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

    fn attach_canvas(self: &Rc<Self>, window_id: WindowId, canvas: &Rc<RefCell<CanvasState>>) {
        let mut c = canvas.borrow_mut();
        let weak_runner = Rc::downgrade(self);
        let emit: Rc<dyn Fn(WindowEvent)> = Rc::new({
            let runner = weak_runner.clone();
            move |event| {
                if let Some(runner) = runner.upgrade() {
                    runner.push_event(QueuedEvent::Window { window_id, event });
                }
            }
        });
        let raw = c.raw.clone();
        let has_focus = Rc::clone(&c.has_focus);
        let prevent_default = Rc::clone(&c.prevent_default);
        c.listeners.attach(self.window.clone(), raw, has_focus, prevent_default, emit);

        let weak_canvas = Rc::downgrade(canvas);
        c.resize_scale = ResizeScaleObserver::new(
            self.window.clone(), self.document.clone(), c.raw.clone(), c.style.clone(),
            {
                let (runner, weak_canvas) = (weak_runner.clone(), weak_canvas.clone());
                move |size, scale| {
                    if let Some(runner) = runner.upgrade() {
                        runner.push_event(QueuedEvent::ScaleChange {
                            canvas: weak_canvas.clone(), size, scale,
                        });
                    }
                }
            },
            {
                let (runner, weak_canvas) = (weak_runner.clone(), weak_canvas.clone());
                move |size| {
                    let changed = weak_canvas.upgrade().is_some_and(|canvas| {
                        let canvas = canvas.borrow();
                        canvas.current_size.set(size);
                        canvas.old_size.replace(size) != size
                    });
                    if changed && let Some(runner) = runner.upgrade() {
                        runner.push_event(QueuedEvent::Window {
                            window_id, event: WindowEvent::Resized(size),
                        });
                    }
                }
            },
        );

        c.intersection = IntersectionObserverHandle::new(c.raw.as_ref(), {
            let (runner, weak_canvas) = (weak_runner.clone(), weak_canvas.clone());
            move |intersecting| {
                let Some(runner) = runner.upgrade() else { return };
                let fire = weak_canvas.upgrade().is_some_and(|canvas| {
                    let prev = canvas.borrow_mut().is_intersecting.replace(intersecting);
                    is_visible(&runner.document) && (prev != Some(intersecting) || (!intersecting && prev.is_none()))
                });
                if fire {
                    runner.push_event(QueuedEvent::Window {
                        window_id, event: WindowEvent::Occluded(!intersecting),
                    });
                }
            }
        });

        c.dark_mode = theme_observer(&self.window, {
            let runner = weak_runner.clone();
            move |theme| {
                if let Some(runner) = runner.upgrade() {
                    runner.push_event(QueuedEvent::Window {
                        window_id, event: WindowEvent::ThemeChanged(theme),
                    });
                }
            }
        });

        c.animation_frame = Some(AnimationFrameRequest::new(self.window.clone(), {
            let runner = weak_runner;
            move || {
                let Some(runner) = runner.upgrade() else { return };
                let mut pending = runner.redraw_pending.borrow_mut();
                if !pending.contains(&window_id) { pending.push(window_id); }
                drop(pending);
                runner.wake_turn();
            }
        }));
    }

    fn install_global_listeners(self: &Rc<Self>) {
        let mut list = self.global_listeners.borrow_mut();
        let weak_runner = Rc::downgrade(self);

        // visibilitychange: snapshot `(id, Weak<CanvasState>)` before emitting `Occluded`
        list.push(Box::new(EventListenerHandle::new(
            self.document.clone(), "visibilitychange",
            Closure::<dyn FnMut(web_sys::Event)>::new({
                let runner = weak_runner.clone();
                move |_| {
                    let Some(runner) = runner.upgrade() else { return };
                    if runner.suspended.get() { return; }
                    let canvases: Vec<_> = runner.all_canvases.borrow().clone();
                    let visible = is_visible(&runner.document);
                    for (window_id, weak) in canvases {
                        let Some(canvas) = weak.upgrade() else { continue };
                        let fire = matches!(
                            (visible, canvas.borrow().is_intersecting),
                            (false, Some(true) | None) | (true, Some(true))
                        );
                        drop(canvas);
                        if fire {
                            runner.push_event(QueuedEvent::Window {
                                window_id, event: WindowEvent::Occluded(!visible),
                            });
                        }
                    }
                }
            }),
        )));

        for (name, is_show) in [("pageshow", true), ("pagehide", false)] {
            list.push(Box::new(EventListenerHandle::new(
                self.window.clone(), name,
                Closure::<dyn FnMut(PageTransitionEvent)>::new({
                    let runner = weak_runner.clone();
                    move |e: PageTransitionEvent| {
                        let Some(runner) = runner.upgrade() else { return };
                        if e.persisted() {
                            runner.suspended.set(!is_show);
                            runner.push_event(if is_show { QueuedEvent::Resumed } else { QueuedEvent::Suspended });
                        } else if !is_show {
                            runner.exit.set(true);
                            runner.wake_turn();
                        }
                    }
                }),
            )));
        }

        input::attach_global_device_listeners(
            &self.window,
            &mut list,
            Rc::new({
                let runner = weak_runner.clone();
                move || runner.upgrade().is_some_and(|r| r.device_events_active())
            }),
            Rc::new({
                let runner = weak_runner;
                move |device_id, event| {
                    if let Some(runner) = runner.upgrade() {
                        runner.push_event(QueuedEvent::Device { device_id, event });
                    }
                }
            }),
        );
    }

    pub(crate) fn notify_destroy_window(self: &Rc<Self>, id: WindowId) {
        self.destroy_pending.borrow_mut().push_back(id);
        self.wake_turn();
    }

    fn push_event(self: &Rc<Self>, event: QueuedEvent) {
        if self.is_closed() { return; }
        self.events.borrow_mut().push_back(event);
        self.wake_turn();
    }

    fn wake_turn(self: &Rc<Self>) {
        if self.is_closed() || self.dispatching.get() { return; }
        let cause = {
            let state = self.state.borrow();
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

    fn drain_destroyed_windows(self: &Rc<Self>, app: &mut dyn ApplicationHandler<T>, active: &ActiveEventLoop) {
        loop {
            let next_id = self.destroy_pending.borrow_mut().pop_front();
            let Some(id) = next_id else { break };
            let mut removed = Vec::new();
            let mut canvases = self.all_canvases.borrow_mut();
            let mut i = 0;
            while i < canvases.len() {
                if canvases[i].0 == id { removed.push(canvases.swap_remove(i)); } else { i += 1; }
            }
            drop(canvases);
            drop(removed);
            self.redraw_pending.borrow_mut().retain(|&wid| wid != id);
            app.window_event(active, id, WindowEvent::Destroyed);
        }
    }

    fn drain_queued(self: &Rc<Self>, app: &mut dyn ApplicationHandler<T>, active: &ActiveEventLoop) {
        loop {
            let next_ev = self.events.borrow_mut().pop_front();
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
            let next_user = self.user_events.borrow_mut().pop_front();
            if let Some(user_ev) = next_user {
                app.user_event(active, user_ev);
                continue;
            }
            break;
        }
    }

    fn run_turn(self: &Rc<Self>, cause: StartCause, initial: Option<QueuedEvent>) {
        if self.is_closed() { return; }
        if self.dispatching.replace(true) {
            if let Some(ev) = initial { self.events.borrow_mut().push_back(ev); }
            return;
        }
        if let Some(ev) = initial { self.events.borrow_mut().push_front(ev); }
        let active = self.active_loop();
        let taken_app = self.app.borrow_mut().take();
        if let Some(mut app) = taken_app {
            app.new_events(&active, cause);
            self.drain_queued(app.as_mut(), &active);
            self.drain_destroyed_windows(app.as_mut(), &active);

            let redraws = std::mem::take(&mut *self.redraw_pending.borrow_mut());
            for window_id in redraws {
                app.window_event(&active, window_id, WindowEvent::RedrawRequested);
                self.drain_queued(app.as_mut(), &active);
            }
            self.drain_destroyed_windows(app.as_mut(), &active);

            app.about_to_wait(&active);
            self.drain_destroyed_windows(app.as_mut(), &active);

            if self.exit.get() {
                *self.state.borrow_mut() = RunnerState::Running(RunningPhase::Exiting);
                app.exiting(&active);
                drop(app);
                self.finish_destroyed();
            } else {
                *self.app.borrow_mut() = Some(app);
                self.apply_control_flow();
            }
        }
        self.dispatching.set(false);
        if !self.is_closed() && self.has_pending_work() {
            self.schedule_pending_drain();
        }
    }

    fn apply_control_flow(self: &Rc<Self>) {
        let phase = if self.exit.get() {
            RunningPhase::Exiting
        } else {
            match self.control_flow.get() {
                ControlFlow::Poll => {
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.window.clone(), 0, move || {
                        if let Some(runner) = weak.upgrade() { runner.run_turn(StartCause::Poll, None); }
                    });
                    RunningPhase::Poll(timeout)
                }
                ControlFlow::Wait => RunningPhase::Wait { start: rune_core::time::now() },
                ControlFlow::WaitUntil(end) => {
                    let start = rune_core::time::now();
                    let delay_ms = end.checked_duration_since(start).map_or(0, |d| d.as_millis().min(i32::MAX as u128) as i32);
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.window.clone(), delay_ms, move || {
                        if let Some(runner) = weak.upgrade() {
                            runner.run_turn(StartCause::ResumeTimeReached { start, requested_resume: end }, None);
                        }
                    });
                    RunningPhase::WaitUntil { start, end, timeout }
                }
            }
        };
        *self.state.borrow_mut() = RunnerState::Running(phase);
    }

    fn finish_destroyed(&self) {
        self.stopped.set(true);
        unregister_loop(self.loop_id);
        unpin_active_runner(self.loop_id);
        *self._pin_detach.borrow_mut() = None;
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