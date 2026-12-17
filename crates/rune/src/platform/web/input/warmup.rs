//! Browser idle driver for [`crate::platform::web_math::input_warmup::InputWarmup`].
//!
//! Runs strictly after Frame 1 presentation (`self.drawn && !self.r.presented`), never borrows
//! `Running`'s `RefCell`, guards every step with `!panic_hook::is_panicked()`, cancels pending JS
//! timers on shutdown or last-waiter unregister, and drops `Box<InputWarmupScratch>` as soon as
//! Stage 3 completes (`0 B` retained).

use std::cell::RefCell;
use std::sync::Arc;

use wasm_bindgen::{JsCast, JsValue, prelude::Closure};

use crate::app::SharedCore;
use crate::machine::Attempt;
use crate::platform::web_math::input_warmup::{
    Effect, Event, FALLBACK_DELAY_MS, IDLE_TIMEOUT_MS, InputWarmup, State, WaiterId,
};
use crate::runtime::{InputWarmupScratch, WarmupStage};

struct IdleSlot {
    attempt: Attempt,
    cancel: js_sys::Function,
    _closure: Closure<dyn FnMut()>,
}

impl Drop for IdleSlot {
    fn drop(&mut self) {
        self.cancel.call0(&JsValue::NULL).ok();
    }
}

#[derive(Default)]
struct WarmupHost {
    machine: InputWarmup,
    scratch: Option<Box<InputWarmupScratch>>,
    pending: Option<IdleSlot>,
}

#[derive(Default)]
struct StepPlan {
    cancel_idle: bool,
    run_stage: Option<WarmupStage>,
    drop_scratch: bool,
    schedule_idle: Option<Attempt>,
    mark_warmed: bool,
}

thread_local! {
    static HOST: RefCell<WarmupHost> = RefCell::new(WarmupHost::default());
}

/// Registers a bridge that just presented Frame 1 and schedules idle warmup if needed.
pub(super) fn register_presented(shared: Arc<SharedCore>) -> Option<WaiterId> {
    if super::super::panic_hook::is_panicked() {
        return None;
    }
    let waiter = HOST.with(|cell| {
        let Ok(mut host) = cell.try_borrow_mut() else {
            return None;
        };
        if matches!(host.machine.state(), State::Warmed) {
            return None;
        }
        Some(host.machine.alloc_waiter())
    })?;
    drive(Event::Presented { waiter, shared });
    Some(waiter)
}

/// Unregisters a dropping bridge, cancelling warmup and dropping scratch if no live waiter remains.
pub(super) fn unregister(waiter: WaiterId) {
    drive(Event::Unregister { waiter });
}

/// Cancels any armed idle callback, drops the scratch runtime, and resets warmup state on fatal
/// panic or explicit `rune::web::shutdown()`.
pub(super) fn shutdown() {
    let dropped = HOST.with(|cell| {
        let Ok(mut host) = cell.try_borrow_mut() else {
            return (None, None);
        };
        let _effects = host.machine.step(Event::Shutdown);
        (host.pending.take(), host.scratch.take())
    });
    drop(dropped);
}

fn on_idle_due(attempt: Attempt) {
    if super::super::panic_hook::is_panicked() {
        shutdown();
        return;
    }
    let fired = HOST.with(|cell| {
        let Ok(mut host) = cell.try_borrow_mut() else {
            return None;
        };
        if host.pending.as_ref().is_some_and(|slot| slot.attempt == attempt) {
            host.pending.take()
        } else {
            None
        }
    });
    drive(Event::IdleDue { attempt });
    drop(fired);
}

fn drive(event: Event) {
    let (plan, cleared_pending, mut scratch) = HOST.with(|cell| {
        let Ok(mut host) = cell.try_borrow_mut() else {
            return (StepPlan::default(), None, None);
        };
        let mut plan = StepPlan::default();
        for effect in host.machine.step(event) {
            match effect {
                Effect::CancelIdle => plan.cancel_idle = true,
                Effect::RunStage(stage) => plan.run_stage = Some(stage),
                Effect::DropScratch => plan.drop_scratch = true,
                Effect::ScheduleIdle { attempt } => plan.schedule_idle = Some(attempt),
                Effect::MarkWarmed => plan.mark_warmed = true,
            }
        }
        let cleared_pending = if plan.cancel_idle || plan.schedule_idle.is_some() {
            host.pending.take()
        } else {
            None
        };
        let taken_scratch = if plan.run_stage.is_some() || plan.drop_scratch {
            host.scratch.take()
        } else {
            None
        };
        (plan, cleared_pending, taken_scratch)
    });
    drop(cleared_pending);

    let mut ran_stage = false;
    if let Some(stage) = plan.run_stage && !super::super::panic_hook::is_panicked() {
        let box_scratch = scratch.get_or_insert_with(|| Box::new(InputWarmupScratch::new()));
        let _digest = box_scratch.run_stage(stage);
        ran_stage = true;
    }

    if plan.drop_scratch || !ran_stage || super::super::panic_hook::is_panicked() {
        drop(scratch);
    } else if let Some(s) = scratch {
        let leftover = HOST.with(|cell| {
            let Ok(mut host) = cell.try_borrow_mut() else {
                return Some(s);
            };
            if matches!(host.machine.state(), State::Scheduled { .. }) {
                host.scratch = Some(s);
                None
            } else {
                Some(s)
            }
        });
        drop(leftover);
    }

    if let Some(attempt) = plan.schedule_idle && !super::super::panic_hook::is_panicked() {
        let closure = Closure::new(move || on_idle_due(attempt));
        let cancel = super::super::platform::schedule_idle_task(
            closure.as_ref().unchecked_ref(),
            IDLE_TIMEOUT_MS,
            FALLBACK_DELAY_MS,
        );
        let slot = IdleSlot { attempt, cancel, _closure: closure };
        let replaced = HOST.with(|cell| {
            let Ok(mut host) = cell.try_borrow_mut() else {
                return Some(slot);
            };
            if matches!(host.machine.state(), State::Scheduled { attempt: cur, .. } if cur == attempt) {
                host.pending.replace(slot)
            } else {
                Some(slot)
            }
        });
        drop(replaced);
    }

    if plan.mark_warmed && !super::super::panic_hook::is_panicked() {
        crate::marks::mark("web.input.warmed");
    }
}
