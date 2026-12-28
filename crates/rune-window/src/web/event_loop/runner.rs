//! Non-generic browser event-loop initialization, scheduling, turn execution, and teardown shared
//! across all [`super::WebEventLoop`] instantiations.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use crate::event_loop::{ActiveEventLoop, ControlFlow, EventLoopError, OsError};
use crate::platform::web::WebEventLoopConfig;
use crate::window::WindowId;

use super::super::canvas::dispatch_scale_change;
use super::super::detach::{DetachGuard, current_detach_epoch};
use super::super::schedule::{TimeoutRequest, schedule_microtask};
use super::super::turn_queue::{
    DrainSchedule, MicrotaskDrainBudget, external_turn_depth, register_external_turn_wake_hook,
};
use super::{
    NEXT_LOOP_ID, QueuedEvent, RunnerCore, RunnerOps, RunnerState, RunningPhase, WebActiveLoop,
    pin_active_runner, unpin_active_runner, unregister_loop,
};

pub(super) trait TurnHost {
    fn pop_event(&mut self) -> Option<QueuedEvent>;
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause);
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent);
    fn device_event(&mut self, active: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent);
    fn suspended(&mut self, active: &ActiveEventLoop);
    fn resumed(&mut self, active: &ActiveEventLoop);
    fn dispatch_user_event(&mut self, active: &ActiveEventLoop) -> bool;
    fn about_to_wait(&mut self, active: &ActiveEventLoop);
    fn exiting(&mut self, active: &ActiveEventLoop);
}

const _: Option<&dyn TurnHost> = None;

impl RunnerCore {
    #[inline(never)]
    pub(super) fn new(config: WebEventLoopConfig) -> Result<Rc<Self>, EventLoopError> {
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
        Ok(Rc::new(Self {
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
            device_events: Cell::new(crate::event::DeviceEvents::default()),
            state: RefCell::new(RunnerState::Pending),
            batch_depth: Cell::new(0),
            batch_dirty: Cell::new(false),
            drain_scheduled: Cell::new(false),
            deferred_timer: Cell::new(None),
            microtask_budget: MicrotaskDrainBudget::default(),
            drain_timeout: RefCell::new(None),
            all_canvases: RefCell::new(Vec::new()),
            redraw_pending: RefCell::new(Vec::new()),
            destroy_pending: RefCell::new(VecDeque::new()),
            global_listeners: RefCell::new(Vec::new()),
            _pin_detach: RefCell::new(None),
            ops: RefCell::new(None),
        }))
    }

    #[inline(never)]
    pub(super) fn begin_spawn(self: &Rc<Self>, pinned: Box<dyn Any>) {
        let loop_id = self.loop_id;
        *self.state.borrow_mut() = RunnerState::Running(RunningPhase::Init);
        pin_active_runner(loop_id, pinned);
        *self._pin_detach.borrow_mut() = Some(DetachGuard::new(move || {
            unregister_loop(loop_id);
            unpin_active_runner(loop_id);
        }));
        self.install_global_listeners();
    }

    fn active_loop(self: &Rc<Self>) -> ActiveEventLoop {
        ActiveEventLoop::from_inner(WebActiveLoop { core: Rc::clone(self) })
    }

    fn has_core_ready_work(&self) -> bool {
        !self.destroy_pending.borrow().is_empty()
            || !self.redraw_pending.borrow().is_empty()
            || self.deferred_timer.get().is_some()
            || self.exit.get()
    }

    fn has_ready_work(&self, ops: &dyn RunnerOps) -> bool {
        ops.has_ready_queue() || self.has_core_ready_work()
    }

    #[inline(never)]
    pub(super) fn schedule_pending_drain(self: &Rc<Self>) {
        if self.is_closed() {
            return;
        }
        if external_turn_depth() > 0 {
            let weak = Rc::downgrade(self);
            register_external_turn_wake_hook(self.loop_id, move || {
                if let Some(core) = weak.upgrade() {
                    core.schedule_pending_drain();
                }
            });
            return;
        }
        if self.drain_scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        let run = move |from_macrotask: bool| {
            let Some(core) = weak.upgrade() else { return };
            let Some(ops) = core.ops() else { return };
            if !ops.is_alive() {
                return;
            }
            if from_macrotask {
                let prev = core.drain_timeout.borrow_mut().take();
                drop(prev);
                core.microtask_budget.reset();
            }
            core.drain_scheduled.set(false);
            if core.is_closed() {
                return;
            }
            if external_turn_depth() > 0 {
                core.schedule_pending_drain();
                return;
            }
            ops.promote_staged_user_events();
            if core.has_ready_work(ops.as_ref()) {
                core.wake_turn();
            }
            if !core.drain_scheduled.get() {
                core.microtask_budget.reset();
            }
        };
        if self.microtask_budget.next_schedule() == DrainSchedule::Microtask {
            schedule_microtask(&self.window, move || run(false));
        } else {
            let timeout = TimeoutRequest::new(self.timer_window(), 0, move || run(true));
            let prev = self.drain_timeout.borrow_mut().replace(timeout);
            drop(prev);
        }
    }

    #[inline(never)]
    pub(super) fn wake_turn(&self) {
        if self.is_closed() || self.dispatching.get() {
            return;
        }
        let deferred = self.deferred_timer.take();
        let cause = {
            let state = self.state.borrow();
            match &*state {
                RunnerState::Running(RunningPhase::Init) => StartCause::Init,
                RunnerState::Running(RunningPhase::Poll(_)) => match deferred {
                    Some(cause) => cause,
                    None => return,
                },
                RunnerState::Running(RunningPhase::Wait { start }) => {
                    StartCause::WaitCancelled { start: *start, requested_resume: None }
                }
                RunnerState::Running(RunningPhase::WaitUntil { start, end, .. }) => match deferred {
                    Some(cause) => cause,
                    None => StartCause::WaitCancelled { start: *start, requested_resume: Some(*end) },
                },
                RunnerState::Pending
                | RunnerState::Destroyed
                | RunnerState::Running(RunningPhase::Exiting) => return,
            }
        };
        if let Some(ops) = self.ops() {
            ops.run_turn(cause, None);
        }
    }

    #[inline(never)]
    pub(super) fn finish_turn(self: &Rc<Self>) {
        self.dispatching.set(false);
        if !self.is_closed()
            && (self.has_core_ready_work() || self.ops().is_some_and(|ops| ops.has_pending_queue()))
        {
            self.schedule_pending_drain();
        }
    }

    #[inline(never)]
    fn on_timer_fired(self: &Rc<Self>, cause: StartCause) {
        if self.is_closed() || self.dispatching.get() {
            return;
        }
        if external_turn_depth() > 0 {
            self.deferred_timer.set(Some(cause));
            self.schedule_pending_drain();
            return;
        }
        if let Some(ops) = self.ops() {
            ops.run_turn(cause, None);
        }
    }

    #[inline(never)]
    pub(super) fn apply_control_flow(self: &Rc<Self>) {
        self.deferred_timer.set(None);
        let phase = if self.exit.get() {
            RunningPhase::Exiting
        } else {
            match self.control_flow.get() {
                ControlFlow::Poll => {
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.timer_window(), 0, move || {
                        if let Some(core) = weak.upgrade() {
                            core.on_timer_fired(StartCause::Poll);
                        }
                    });
                    RunningPhase::Poll(timeout)
                }
                ControlFlow::Wait => RunningPhase::Wait { start: rune_core::time::turn_now() },
                ControlFlow::WaitUntil(end) => {
                    let start = rune_core::time::refresh_turn_clock();
                    let delay_ms = end
                        .checked_duration_since(start)
                        .map_or(0, |d| d.as_millis().min(i32::MAX as u128) as i32);
                    let weak = Rc::downgrade(self);
                    let timeout = TimeoutRequest::new(self.timer_window(), delay_ms, move || {
                        if let Some(core) = weak.upgrade() {
                            core.on_timer_fired(StartCause::ResumeTimeReached { start, requested_resume: end });
                        }
                    });
                    RunningPhase::WaitUntil { start, end, timeout }
                }
            }
        };
        *self.state.borrow_mut() = RunnerState::Running(phase);
    }

    #[inline(never)]
    pub(super) fn finish_destroyed(&self) {
        self.stopped.set(true);
        self.deferred_timer.set(None);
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

#[inline(never)]
fn drain_destroyed_windows(core: &RunnerCore, host: &mut dyn TurnHost, active: &ActiveEventLoop) {
    loop {
        let next_id = core.destroy_pending.borrow_mut().pop_front();
        let Some(id) = next_id else { break };
        let mut removed = Vec::new();
        let mut canvases = core.all_canvases.borrow_mut();
        let mut i = 0;
        while i < canvases.len() {
            if canvases[i].0 == id {
                removed.push(canvases.swap_remove(i));
            } else {
                i += 1;
            }
        }
        drop(canvases);
        drop(removed);
        core.redraw_pending.borrow_mut().retain(|&wid| wid != id);
        host.window_event(active, id, WindowEvent::Destroyed);
    }
}

#[inline(never)]
fn drain_queued(host: &mut dyn TurnHost, active: &ActiveEventLoop) {
    loop {
        if let Some(ev) = host.pop_event() {
            match ev {
                QueuedEvent::Window { window_id, event } => host.window_event(active, window_id, event),
                QueuedEvent::Device { device_id, event } => host.device_event(active, device_id, event),
                QueuedEvent::ScaleChange { canvas, size, scale } => {
                    if let Some(canvas) = canvas.upgrade() {
                        let wid = canvas.borrow().id;
                        dispatch_scale_change(&canvas, size, scale, |ev| {
                            host.window_event(active, wid, ev);
                        });
                    }
                }
                QueuedEvent::Suspended => host.suspended(active),
                QueuedEvent::Resumed => host.resumed(active),
            }
            continue;
        }
        if host.dispatch_user_event(active) {
            continue;
        }
        break;
    }
}

#[inline(never)]
pub(super) fn run_turn_body(
    core: &Rc<RunnerCore>,
    cause: StartCause,
    host: &mut dyn TurnHost,
) -> bool {
    let active = core.active_loop();
    host.new_events(&active, cause);
    drain_queued(host, &active);
    drain_destroyed_windows(core, host, &active);

    let redraws = std::mem::take(&mut *core.redraw_pending.borrow_mut());
    if !redraws.is_empty() {
        rune_core::time::refresh_turn_clock();
        for window_id in redraws {
            host.window_event(&active, window_id, WindowEvent::RedrawRequested);
            drain_queued(host, &active);
        }
        rune_core::time::refresh_turn_clock();
    }
    drain_destroyed_windows(core, host, &active);

    host.about_to_wait(&active);
    drain_destroyed_windows(core, host, &active);

    if core.exit.get() {
        *core.state.borrow_mut() = RunnerState::Running(RunningPhase::Exiting);
        host.exiting(&active);
        true
    } else {
        false
    }
}
