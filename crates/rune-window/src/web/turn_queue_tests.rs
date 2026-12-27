//! Deterministic host-side tests for the Web backend's microtask-staged `TurnQueue`,
//! `WebExternalTurnGuard` deferral, `EventBatchGuard` interaction, and focus-edge deduplication.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use super::enter_web_external_turn;
use super::web_turn_queue::{
    DrainSchedule, MAX_CONSECUTIVE_MICROTASK_DRAINS, MicrotaskDrainBudget, TurnQueue,
    WebFocusAction, WebFocusInput, WebLifecycleInput, WebLifecycleStep, WebOcclusionState,
    dedup_focus_change, external_turn_depth, register_external_turn_wake_hook,
    should_defer_sync_wake, step_web_focus, step_web_lifecycle,
};

type MicrotaskQueue = RefCell<VecDeque<Box<dyn FnOnce()>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimEvent {
    Focused(bool),
    ModifiersCleared,
    Ping(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimWake {
    App,
    ResizeRedraw,
    Order(u8),
}

#[derive(Debug, Default)]
struct AppState {
    log: Vec<String>,
    turns: usize,
}

struct MockRunner {
    loop_id: u64,
    queue: RefCell<TurnQueue<SimEvent, SimWake>>,
    destroy_pending: RefCell<VecDeque<u64>>,
    microtasks: MicrotaskQueue,
    drain_scheduled: Cell<bool>,
    dispatching: Cell<bool>,
    batch_depth: Cell<u32>,
    batch_dirty: Cell<bool>,
    has_focus: Cell<bool>,
    has_shift: Cell<bool>,
    app: Rc<RefCell<AppState>>,
}

struct SimBatchGuard {
    runner: Rc<MockRunner>,
}

impl Drop for SimBatchGuard {
    fn drop(&mut self) {
        let depth = self.runner.batch_depth.get().saturating_sub(1);
        self.runner.batch_depth.set(depth);
        if depth == 0 && self.runner.batch_dirty.replace(false) && !std::thread::panicking() {
            self.runner.wake_or_defer();
        }
    }
}

impl MockRunner {
    fn new(loop_id: u64, initially_focused: bool) -> Rc<Self> {
        Rc::new(Self {
            loop_id,
            queue: RefCell::new(TurnQueue::new()),
            destroy_pending: RefCell::new(VecDeque::new()),
            microtasks: RefCell::new(VecDeque::new()),
            drain_scheduled: Cell::new(false),
            dispatching: Cell::new(false),
            batch_depth: Cell::new(0),
            batch_dirty: Cell::new(false),
            has_focus: Cell::new(initially_focused),
            has_shift: Cell::new(false),
            app: Rc::new(RefCell::new(AppState::default())),
        })
    }

    fn begin_batch(self: &Rc<Self>) -> SimBatchGuard {
        self.batch_depth.set(self.batch_depth.get().saturating_add(1));
        SimBatchGuard { runner: Rc::clone(self) }
    }

    fn has_ready_work(&self) -> bool {
        self.queue.borrow().has_ready_work() || !self.destroy_pending.borrow().is_empty()
    }

    fn has_pending_work(&self) -> bool {
        self.has_ready_work() || self.queue.borrow().has_staged_user_events()
    }

    fn proxy_send(self: &Rc<Self>, wake: SimWake) {
        self.queue.borrow_mut().stage_user_event(wake);
        self.schedule_pending_drain();
    }

    fn push_event(self: &Rc<Self>, event: SimEvent) {
        self.queue.borrow_mut().push_event(event);
        self.wake_or_defer();
    }

    fn notify_destroy_window(self: &Rc<Self>, window_id: u64) {
        self.destroy_pending.borrow_mut().push_back(window_id);
        self.wake_or_defer();
    }

    fn fire_focus_input(self: &Rc<Self>, input: WebFocusInput) {
        match step_web_focus(&self.has_focus, input) {
            WebFocusAction::Unchanged => {}
            WebFocusAction::Gained => self.push_event(SimEvent::Focused(true)),
            WebFocusAction::Lost => {
                if self.has_shift.replace(false) {
                    self.push_event(SimEvent::ModifiersCleared);
                }
                self.push_event(SimEvent::Focused(false));
            }
        }
    }

    fn fire_focus(self: &Rc<Self>) {
        self.fire_focus_input(WebFocusInput::CanvasFocus);
    }

    fn fire_blur(self: &Rc<Self>) {
        self.fire_focus_input(WebFocusInput::CanvasBlur { related_owned: false });
    }

    fn wake_or_defer(self: &Rc<Self>) {
        let dispatching = self.dispatching.get();
        let batch_depth = self.batch_depth.get();
        if should_defer_sync_wake(dispatching, batch_depth, external_turn_depth()) {
            if batch_depth > 0 {
                self.batch_dirty.set(true);
            } else if !dispatching {
                self.schedule_pending_drain();
            }
            return;
        }
        self.run_turn();
    }

    fn schedule_pending_drain(self: &Rc<Self>) {
        if external_turn_depth() > 0 {
            let weak = Rc::downgrade(self);
            register_external_turn_wake_hook(self.loop_id, move || {
                if let Some(runner) = weak.upgrade() {
                    runner.schedule_pending_drain();
                }
            });
            return;
        }
        if self.drain_scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        self.microtasks.borrow_mut().push_back(Box::new(move || {
            let Some(runner) = weak.upgrade() else { return };
            runner.drain_scheduled.set(false);
            if external_turn_depth() > 0 {
                runner.schedule_pending_drain();
                return;
            }
            runner.queue.borrow_mut().promote_staged_user_events();
            if runner.has_ready_work() {
                runner.run_turn();
            }
        }));
    }

    fn run_turn(self: &Rc<Self>) {
        if self.dispatching.replace(true) {
            return;
        }
        self.app.borrow_mut().turns += 1;
        loop {
            let next_ev = self.queue.borrow_mut().pop_event();
            if let Some(ev) = next_ev {
                // `Focused` touches no `app` borrow when ignored, whereas `ModifiersCleared` and
                // `Ping` borrow `app` mutably (matching `Browser::window_event`).
                match ev {
                    SimEvent::Focused(v) => {
                        if let Ok(mut app) = self.app.try_borrow_mut() {
                            app.log.push(format!("Focused({v})"));
                        }
                    }
                    SimEvent::ModifiersCleared => {
                        self.app.borrow_mut().log.push("ModifiersCleared".into());
                    }
                    SimEvent::Ping(n) => {
                        self.app.borrow_mut().log.push(format!("Ping({n})"));
                    }
                }
                continue;
            }
            let next_user = self.queue.borrow_mut().pop_ready_user_event();
            if let Some(wake) = next_user {
                // Matches `Browser::user_event` -> `failed_shader` calling `running.borrow_mut()`.
                self.app.borrow_mut().log.push(format!("Wake({wake:?})"));
                continue;
            }
            break;
        }
        while let Some(id) = self.destroy_pending.borrow_mut().pop_front() {
            self.app.borrow_mut().log.push(format!("Destroyed({id})"));
        }
        self.dispatching.set(false);
        if self.has_pending_work() {
            self.schedule_pending_drain();
        }
    }

    fn pending_microtasks(&self) -> usize {
        self.microtasks.borrow().len()
    }

    fn run_next_microtask(&self) -> bool {
        let next = self.microtasks.borrow_mut().pop_front();
        if let Some(cb) = next {
            cb();
            true
        } else {
            false
        }
    }

    fn flush_microtasks(&self) {
        while self.run_next_microtask() {}
    }

    fn log(&self) -> Vec<String> {
        self.app.borrow().log.clone()
    }
}

#[test]
fn staged_user_events_wait_for_microtask_and_preserve_fifo() {
    assert_eq!(external_turn_depth(), 0);
    let mut q: TurnQueue<SimEvent, SimWake> = TurnQueue::default();
    assert!(!q.has_ready_work());
    assert!(!q.has_staged_user_events());
    assert_eq!(q.promote_staged_user_events(), 0);

    q.push_event(SimEvent::Ping(2));
    q.push_event_front(SimEvent::Ping(1));
    q.stage_user_event(SimWake::Order(1));
    q.stage_user_event(SimWake::Order(2));

    assert!(q.has_ready_work());
    assert!(q.has_staged_user_events());
    assert_eq!(q.pop_ready_user_event(), None);
    assert_eq!(q.pop_event(), Some(SimEvent::Ping(1)));
    assert_eq!(q.pop_event(), Some(SimEvent::Ping(2)));
    assert!(!q.has_ready_work());
    assert!(q.has_staged_user_events());

    assert_eq!(q.promote_staged_user_events(), 2);
    assert!(!q.has_staged_user_events());
    assert!(q.has_ready_work());
    assert_eq!(q.pop_ready_user_event(), Some(SimWake::Order(1)));

    // Promoting while `ready_user_events` is still non-empty appends in FIFO order.
    q.stage_user_event(SimWake::Order(3));
    assert_eq!(q.promote_staged_user_events(), 1);
    assert_eq!(q.pop_ready_user_event(), Some(SimWake::Order(2)));
    assert_eq!(q.pop_ready_user_event(), Some(SimWake::Order(3)));
    assert_eq!(q.pop_ready_user_event(), None);

    // A synchronous DOM turn before the microtask fires must not drain a staged `ResizeRedraw`.
    let runner = MockRunner::new(10, false);
    runner.proxy_send(SimWake::ResizeRedraw);
    assert_eq!(runner.pending_microtasks(), 1);
    runner.push_event(SimEvent::Ping(9));
    assert_eq!(runner.log(), ["Ping(9)"]);
    assert_eq!(runner.pending_microtasks(), 1);
    runner.flush_microtasks();
    assert_eq!(runner.log(), ["Ping(9)", "Wake(ResizeRedraw)"]);
    assert_eq!(runner.app.borrow().turns, 2);
}

#[test]
fn should_defer_sync_wake_truth_table() {
    for dispatching in [false, true] {
        for batch in [0, 1, u32::MAX] {
            for external in [0, 1, u32::MAX] {
                let expected = dispatching || batch > 0 || external > 0;
                assert_eq!(
                    should_defer_sync_wake(dispatching, batch, external),
                    expected,
                    "dispatching={dispatching} batch={batch} external={external}"
                );
            }
        }
    }
}

#[test]
fn dedup_focus_change_suppresses_duplicates_and_respects_initial_focus() {
    let unfocused = Cell::new(false);
    assert!(!dedup_focus_change(&unfocused, false));
    assert!(dedup_focus_change(&unfocused, true));
    assert!(!dedup_focus_change(&unfocused, true));
    assert!(dedup_focus_change(&unfocused, false));
    assert!(!dedup_focus_change(&unfocused, false));
    assert!(dedup_focus_change(&unfocused, true));

    let focused = Cell::new(true);
    assert!(!dedup_focus_change(&focused, true));
    assert!(dedup_focus_change(&focused, false));
    assert!(!dedup_focus_change(&focused, false));
    assert!(dedup_focus_change(&focused, true));
}

#[test]
fn issue_8434_bridge_sync_focus_blur_while_wake_staged_does_not_reenter() {
    assert_eq!(external_turn_depth(), 0);
    let runner = MockRunner::new(1, true);
    {
        // Guard declared before `borrow_mut` so `app` drops before `_web_turn`.
        let _web_turn = enter_web_external_turn();
        let app = runner.app.borrow_mut();

        runner.proxy_send(SimWake::App);
        runner.fire_blur();
        runner.fire_focus();

        assert!(app.log.is_empty());
        assert_eq!(app.turns, 0);
        assert_eq!(runner.pending_microtasks(), 0);
    }

    assert_eq!(external_turn_depth(), 0);
    assert!(runner.log().is_empty(), "guard drop must only schedule a microtask");
    assert_eq!(runner.pending_microtasks(), 1);

    runner.flush_microtasks();
    assert_eq!(runner.log(), ["Focused(false)", "Focused(true)", "Wake(App)"]);
    assert_eq!(runner.app.borrow().turns, 1);
}

#[test]
fn shift_enter_blur_modifiers_changed_and_destroy_deferred_during_external_turn() {
    assert_eq!(external_turn_depth(), 0);
    let runner = MockRunner::new(2, true);
    runner.has_shift.set(true);
    {
        let _web_turn = enter_web_external_turn();
        let _app = runner.app.borrow_mut();

        runner.proxy_send(SimWake::App);
        runner.fire_blur();
        // Duplicate blur must not re-emit `ModifiersCleared` or `Focused(false)`.
        runner.fire_blur();
        runner.notify_destroy_window(77);
        assert_eq!(runner.pending_microtasks(), 0);
    }

    assert_eq!(external_turn_depth(), 0);
    assert_eq!(runner.pending_microtasks(), 1);
    runner.flush_microtasks();
    assert_eq!(
        runner.log(),
        ["ModifiersCleared", "Focused(false)", "Wake(App)", "Destroyed(77)"]
    );
}

#[test]
fn nested_guards_and_batch_defer_until_outermost_exit_and_dedup_hooks() {
    assert_eq!(external_turn_depth(), 0);
    let runner = MockRunner::new(3, false);
    let hook_runs = Rc::new(Cell::new(0usize));

    let outer = enter_web_external_turn();
    assert_eq!(external_turn_depth(), 1);
    {
        let inner = enter_web_external_turn();
        assert_eq!(external_turn_depth(), 2);
        let batch_outer = runner.begin_batch();
        let batch_inner = runner.begin_batch();

        runner.push_event(SimEvent::Ping(1));
        runner.push_event(SimEvent::Ping(2));
        assert!(runner.batch_dirty.get());

        drop(batch_inner);
        assert!(runner.log().is_empty());
        assert_eq!(runner.pending_microtasks(), 0);

        drop(batch_outer);
        assert!(!runner.batch_dirty.get());
        assert!(runner.log().is_empty(), "batch exit inside external turn must not wake synchronously");
        assert_eq!(runner.pending_microtasks(), 0);

        // Duplicate registration for the same key is ignored; a second key registers cleanly.
        let r_dup = Rc::clone(&hook_runs);
        assert!(!register_external_turn_wake_hook(runner.loop_id, move || {
            r_dup.set(r_dup.get() + 1);
        }));
        let r_other = Rc::clone(&hook_runs);
        assert!(register_external_turn_wake_hook(99, move || {
            r_other.set(r_other.get() + 1);
        }));

        drop(inner);
        assert_eq!(external_turn_depth(), 1);
        assert_eq!(hook_runs.get(), 0);
        assert_eq!(runner.pending_microtasks(), 0);
    }

    drop(outer);
    assert_eq!(external_turn_depth(), 0);
    assert_eq!(hook_runs.get(), 1);
    assert!(runner.log().is_empty());
    assert_eq!(runner.pending_microtasks(), 1);

    runner.flush_microtasks();
    assert_eq!(runner.log(), ["Ping(1)", "Ping(2)"]);

    // Hooks are drained out of TLS before invocation, so a hook may re-enter safely.
    let reentrant_runs = Rc::new(Cell::new(0usize));
    {
        let _guard = enter_web_external_turn();
        let rr = Rc::clone(&reentrant_runs);
        assert!(register_external_turn_wake_hook(100, move || {
            let _nested = enter_web_external_turn();
            let rr2 = Rc::clone(&rr);
            assert!(register_external_turn_wake_hook(100, move || {
                rr2.set(rr2.get() + 1);
            }));
        }));
    }
    assert_eq!(external_turn_depth(), 0);
    assert_eq!(reentrant_runs.get(), 1);
}

#[test]
fn microtask_fired_during_external_turn_reschedules_without_losing_events() {
    assert_eq!(external_turn_depth(), 0);
    let runner = MockRunner::new(4, false);
    runner.proxy_send(SimWake::Order(1));
    assert_eq!(runner.pending_microtasks(), 1);

    {
        let _web_turn = enter_web_external_turn();
        let _app = runner.app.borrow_mut();

        assert!(runner.run_next_microtask());
        assert!(!runner.drain_scheduled.get());
        assert_eq!(runner.pending_microtasks(), 0);

        runner.proxy_send(SimWake::Order(2));
    }

    assert_eq!(external_turn_depth(), 0);
    assert_eq!(runner.pending_microtasks(), 1);
    runner.flush_microtasks();
    assert_eq!(runner.log(), ["Wake(Order(1))", "Wake(Order(2))"]);
}

#[test]
fn panic_unwind_resets_depth_skips_wakes_and_allows_subsequent_turn() {
    assert_eq!(external_turn_depth(), 0);
    let runner = MockRunner::new(5, false);
    let hook_runs = Rc::new(Cell::new(0usize));

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let _outer = enter_web_external_turn();
        let _inner = enter_web_external_turn();
        let _batch = runner.begin_batch();
        let _app = runner.app.borrow_mut();

        runner.proxy_send(SimWake::App);
        runner.push_event(SimEvent::Ping(1));
        let counter = Rc::clone(&hook_runs);
        assert!(register_external_turn_wake_hook(555, move || {
            counter.set(counter.get() + 1);
        }));
        panic!("simulated external turn panic");
    }));

    assert!(panicked.is_err());
    assert_eq!(external_turn_depth(), 0);
    assert_eq!(runner.batch_depth.get(), 0);
    assert_eq!(hook_runs.get(), 0, "deferred wake hooks must not execute while unwinding");
    assert_eq!(runner.pending_microtasks(), 0);
    assert!(runner.log().is_empty());

    // Subsequent external turn on the same runner/key still registers, schedules, and delivers.
    let counter = Rc::clone(&hook_runs);
    {
        let _web_turn = enter_web_external_turn();
        let _app = runner.app.borrow_mut();
        runner.push_event(SimEvent::Ping(2));
        assert!(register_external_turn_wake_hook(555, move || {
            counter.set(counter.get() + 1);
        }));
    }

    assert_eq!(external_turn_depth(), 0);
    assert_eq!(hook_runs.get(), 1);
    assert_eq!(runner.pending_microtasks(), 1);
    runner.flush_microtasks();
    assert_eq!(runner.log(), ["Ping(1)", "Ping(2)", "Wake(App)"]);
}

#[test]
fn web_occlusion_state_balances_unknown_visibility_and_preserves_offscreen() {
    // Hide then reveal before IntersectionObserver fires: emits Occluded(true) then Occluded(false).
    let mut s = WebOcclusionState::default();
    assert_eq!(s.on_visibility(false), Some(true));
    assert_eq!(s.on_visibility(false), None);
    assert_eq!(s.on_visibility(true), Some(false));
    assert_eq!(s.on_visibility(true), None);
    // Subsequent onscreen intersection does not duplicate Occluded(false); offscreen flips to true.
    assert_eq!(s.on_intersection(true, true), None);
    assert_eq!(s.on_intersection(false, true), Some(true));

    // Reveal without a prior emitted Occluded(true) while intersection is unknown stays silent.
    let mut fresh = WebOcclusionState::default();
    assert_eq!(fresh.on_visibility(true), None);

    // Confirmed offscreen canvas stays occluded across tab hide/reveal until it intersects.
    let mut offscreen = WebOcclusionState::default();
    assert_eq!(offscreen.on_intersection(false, true), Some(true));
    assert_eq!(offscreen.on_visibility(false), None);
    assert_eq!(offscreen.on_visibility(true), None);
    assert_eq!(offscreen.on_intersection(true, true), Some(false));

    // Intersection recorded while hidden is respected on subsequent visibility reveal.
    let mut hidden_off = WebOcclusionState::default();
    assert_eq!(hidden_off.on_visibility(false), Some(true));
    assert_eq!(hidden_off.on_intersection(false, false), None);
    assert_eq!(hidden_off.on_visibility(true), None);

    let mut hidden_on = WebOcclusionState::default();
    assert_eq!(hidden_on.on_intersection(true, false), None);
    assert_eq!(hidden_on.on_visibility(true), Some(false));
    assert_eq!(hidden_on.on_visibility(false), Some(true));
    assert_eq!(hidden_on.on_visibility(true), Some(false));
}

#[test]
fn microtask_drain_budget_yields_on_fifth_and_resets() {
    assert_eq!(MAX_CONSECUTIVE_MICROTASK_DRAINS, 4);
    let budget = MicrotaskDrainBudget::default();
    for _ in 0..4 {
        assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    }
    assert_eq!(budget.next_schedule(), DrainSchedule::Macrotask);
    assert_eq!(budget.next_schedule(), DrainSchedule::Macrotask);

    budget.reset();
    for _ in 0..4 {
        assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    }
    assert_eq!(budget.next_schedule(), DrainSchedule::Macrotask);
}

#[test]
fn self_rewaking_drains_yield_to_macrotask_and_reset_on_macrotask_or_idle() {
    let queue: RefCell<TurnQueue<(), u8>> = RefCell::new(TurnQueue::new());
    let microtasks: RefCell<VecDeque<bool>> = RefCell::new(VecDeque::new());
    let macrotasks: RefCell<VecDeque<bool>> = RefCell::new(VecDeque::new());
    let drain_scheduled = Cell::new(false);
    let budget = MicrotaskDrainBudget::default();
    let schedule = || {
        if drain_scheduled.replace(true) {
            return;
        }
        match budget.next_schedule() {
            DrainSchedule::Microtask => microtasks.borrow_mut().push_back(false),
            DrainSchedule::Macrotask => macrotasks.borrow_mut().push_back(true),
        }
    };
    let run_one = |from_macrotask: bool, remaining: &Cell<u8>, ran: &RefCell<Vec<(u8, bool)>>| {
        if from_macrotask {
            budget.reset();
        }
        drain_scheduled.set(false);
        queue.borrow_mut().promote_staged_user_events();
        loop {
            let next = queue.borrow_mut().pop_ready_user_event();
            let Some(seq) = next else { break };
            ran.borrow_mut().push((seq, from_macrotask));
            let left = remaining.get();
            if left > 0 {
                remaining.set(left - 1);
                // Two wakes in one turn coalesce and consume only one microtask budget slot.
                queue.borrow_mut().stage_user_event(seq + 1);
                schedule();
                schedule();
            }
        }
        if !drain_scheduled.get() {
            budget.reset();
        }
    };
    let drain_micros = |remaining: &Cell<u8>, ran: &RefCell<Vec<(u8, bool)>>| loop {
        let next = microtasks.borrow_mut().pop_front();
        let Some(flag) = next else { break };
        run_one(flag, remaining, ran);
    };

    let ran = RefCell::new(Vec::new());
    let remaining = Cell::new(9);
    queue.borrow_mut().stage_user_event(1);
    schedule();
    drain_micros(&remaining, &ran);
    assert_eq!(ran.borrow().as_slice(), &[(1, false), (2, false), (3, false), (4, false)]);
    assert_eq!(macrotasks.borrow().len(), 1);

    let flag = macrotasks.borrow_mut().pop_front().unwrap();
    run_one(flag, &remaining, &ran);
    assert_eq!(ran.borrow().last().copied(), Some((5, true)));
    drain_micros(&remaining, &ran);
    assert_eq!(ran.borrow().len(), 9);
    assert!(ran.borrow()[5..9].iter().all(|&(_, from_macro)| !from_macro));
    assert_eq!(macrotasks.borrow().len(), 1);

    // Completing the 10th wake with no follow-up resets the counter on idle.
    let flag = macrotasks.borrow_mut().pop_front().unwrap();
    run_one(flag, &remaining, &ran);
    assert!(microtasks.borrow().is_empty() && macrotasks.borrow().is_empty());
    let idle_burst = Cell::new(1);
    queue.borrow_mut().stage_user_event(11);
    schedule();
    drain_micros(&idle_burst, &ran);
    assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    assert_eq!(budget.next_schedule(), DrainSchedule::Microtask);
    assert_eq!(budget.next_schedule(), DrainSchedule::Macrotask);
}

fn apply_lifecycle_sim(
    suspended: &Cell<bool>,
    occlusion: &mut WebOcclusionState,
    input: WebLifecycleInput,
) -> (WebLifecycleStep, Option<bool>) {
    let step = step_web_lifecycle(suspended, input);
    let edge = step.sync_visibility.and_then(|v| occlusion.on_visibility(v));
    (step, edge)
}

#[test]
fn web_lifecycle_resume_without_visibilitychange_unoccludes_once() {
    // Android Chrome sequence: visibilitychange(hidden) -> freeze -> resume(visible) with no
    // trailing visibilitychange emits Occluded(true) then Occluded(false).
    let suspended = Cell::new(false);
    let mut occ = WebOcclusionState::default();
    let (_, e1) = apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: false });
    let (_, e2) = apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::Freeze);
    let (s3, e3) = apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::Resume { doc_visible: true });
    assert_eq!((e1, e2, e3), (Some(true), None, Some(false)));
    assert_eq!((s3.app_suspended, s3.exit), (None, false));

    // A trailing visibilitychange(visible) does not emit a duplicate Occluded(false).
    let (_, e4) = apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: true });
    assert_eq!(e4, None);

    // Reverse order: visibilitychange(visible) before resume(visible) also emits Occluded(false) once.
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: false }).1, Some(true));
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: true }).1, Some(false));
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::Resume { doc_visible: true }).1, None);
}

#[test]
fn web_lifecycle_background_thaw_and_direct_freeze() {
    // Background thaw (resume while hidden) keeps the canvas occluded until visibilitychange(visible).
    let suspended = Cell::new(false);
    let mut occ = WebOcclusionState::default();
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: false }).1, Some(true));
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::Freeze).1, None);
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::Resume { doc_visible: false }).1, None);
    assert_eq!(apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::VisibilityChange { doc_visible: true }).1, Some(false));

    // Direct freeze without a prior visibilitychange(hidden) emits Occluded(true), balanced by resume(visible).
    let mut direct = WebOcclusionState::default();
    assert_eq!(apply_lifecycle_sim(&suspended, &mut direct, WebLifecycleInput::Freeze).1, Some(true));
    assert_eq!(apply_lifecycle_sim(&suspended, &mut direct, WebLifecycleInput::Resume { doc_visible: true }).1, Some(false));
}

#[test]
fn web_lifecycle_bfcache_round_trip_offscreen_and_initial_pageshow() {
    let suspended = Cell::new(false);
    let mut fresh = WebOcclusionState::default();
    // Initial non-persisted pageshow stays silent while intersection is unknown.
    let (init_step, init_edge) = apply_lifecycle_sim(
        &suspended,
        &mut fresh,
        WebLifecycleInput::PageShow { persisted: false, doc_visible: true },
    );
    assert_eq!(init_step, WebLifecycleStep { sync_visibility: Some(true), app_suspended: None, exit: false });
    assert_eq!(init_edge, None);

    // Persisted pagehide marks suspended and occludes once; a duplicate persisted pagehide preserves
    // Suspended while skipping redundant visibility sync.
    let (hide_step, hide_edge) = apply_lifecycle_sim(&suspended, &mut fresh, WebLifecycleInput::PageHide { persisted: true });
    assert!(suspended.get());
    assert_eq!(hide_step, WebLifecycleStep { sync_visibility: Some(false), app_suspended: Some(true), exit: false });
    assert_eq!(hide_edge, Some(true));

    let dup_hide = step_web_lifecycle(&suspended, WebLifecycleInput::PageHide { persisted: true });
    assert_eq!(dup_hide, WebLifecycleStep { sync_visibility: None, app_suspended: Some(true), exit: false });

    // Visibility and resume/freeze updates while BFCache-suspended are ignored.
    assert_eq!(
        step_web_lifecycle(&suspended, WebLifecycleInput::VisibilityChange { doc_visible: true }),
        WebLifecycleStep::default(),
    );
    assert_eq!(
        step_web_lifecycle(&suspended, WebLifecycleInput::Resume { doc_visible: true }),
        WebLifecycleStep::default(),
    );
    assert_eq!(step_web_lifecycle(&suspended, WebLifecycleInput::Freeze), WebLifecycleStep::default());
    assert_eq!(
        step_web_lifecycle(&suspended, WebLifecycleInput::PageShow { persisted: false, doc_visible: true }),
        WebLifecycleStep::default(),
    );

    // Persisted pageshow clears suspended, emits Resumed, and unoccludes.
    let (show_step, show_edge) = apply_lifecycle_sim(
        &suspended,
        &mut fresh,
        WebLifecycleInput::PageShow { persisted: true, doc_visible: true },
    );
    assert!(!suspended.get());
    assert_eq!(show_step, WebLifecycleStep { sync_visibility: Some(true), app_suspended: Some(false), exit: false });
    assert_eq!(show_edge, Some(false));

    // Persisted pageshow while hidden clears suspended without unoccluding until visible.
    assert_eq!(apply_lifecycle_sim(&suspended, &mut fresh, WebLifecycleInput::PageHide { persisted: true }).1, Some(true));
    assert_eq!(
        apply_lifecycle_sim(&suspended, &mut fresh, WebLifecycleInput::PageShow { persisted: true, doc_visible: false }),
        (WebLifecycleStep { sync_visibility: Some(false), app_suspended: Some(false), exit: false }, None),
    );
    assert!(!suspended.get());
    assert_eq!(apply_lifecycle_sim(&suspended, &mut fresh, WebLifecycleInput::VisibilityChange { doc_visible: true }).1, Some(false));

    // Confirmed offscreen canvas stays occluded across resume and persisted pageshow.
    let mut offscreen = WebOcclusionState::default();
    assert_eq!(offscreen.on_intersection(false, true), Some(true));
    assert_eq!(apply_lifecycle_sim(&suspended, &mut offscreen, WebLifecycleInput::Freeze).1, None);
    assert_eq!(apply_lifecycle_sim(&suspended, &mut offscreen, WebLifecycleInput::Resume { doc_visible: true }).1, None);
    assert_eq!(apply_lifecycle_sim(&suspended, &mut offscreen, WebLifecycleInput::PageHide { persisted: true }).1, None);
    assert_eq!(apply_lifecycle_sim(&suspended, &mut offscreen, WebLifecycleInput::PageShow { persisted: true, doc_visible: true }).1, None);
    assert!(!suspended.get());
}

#[test]
fn web_lifecycle_non_persisted_pagehide_exits_without_occlusion_or_suspend() {
    let suspended = Cell::new(false);
    let mut occ = WebOcclusionState::default();
    let (step, edge) = apply_lifecycle_sim(&suspended, &mut occ, WebLifecycleInput::PageHide { persisted: false });
    assert!(!suspended.get());
    assert_eq!(step, WebLifecycleStep { sync_visibility: None, app_suspended: None, exit: true });
    assert_eq!(edge, None);
}

#[test]
fn step_web_focus_preserves_focus_for_owned_companion_targets_and_blurs_on_exit() {
    let has_focus = Cell::new(false);

    // Canvas gains focus once; duplicate focus is a no-op.
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::CanvasFocus), WebFocusAction::Gained);
    assert!(has_focus.get());
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::CanvasFocus), WebFocusAction::Unchanged);

    // Focus moving canvas -> owned hidden text input (or a11y mirror / popup menu / clipboard)
    // keeps window focus active with zero blur or refocus events.
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::CanvasBlur { related_owned: true }),
        WebFocusAction::Unchanged,
    );
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusOut { target_owned: true, related_owned: true }),
        WebFocusAction::Unchanged,
    );
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusIn { target_owned: true }),
        WebFocusAction::Unchanged,
    );
    assert!(has_focus.get());

    // Focus returning from owned input back to canvas stays focused with no duplicate Gained.
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusOut { target_owned: true, related_owned: true }),
        WebFocusAction::Unchanged,
    );
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::CanvasFocus), WebFocusAction::Unchanged);
    assert!(has_focus.get());

    // Focus leaving an owned companion input to a host element or sibling island blurs once.
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusOut { target_owned: true, related_owned: false }),
        WebFocusAction::Lost,
    );
    assert!(!has_focus.get());
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusIn { target_owned: false }),
        WebFocusAction::Unchanged,
    );

    // Unrelated host-to-host focus churn while unfocused does nothing.
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusOut { target_owned: false, related_owned: false }),
        WebFocusAction::Unchanged,
    );

    // Direct focus into an owned companion element gains focus, and window blur clears it once.
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusIn { target_owned: true }),
        WebFocusAction::Gained,
    );
    assert!(has_focus.get());
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::WindowBlur), WebFocusAction::Lost);
    assert!(!has_focus.get());
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::WindowBlur), WebFocusAction::Unchanged);

    // Fallback: if a focused owned node is removed without focusout and an unowned element gains
    // focus, RootFocusIn { target_owned: false } still clears focus.
    assert_eq!(step_web_focus(&has_focus, WebFocusInput::CanvasFocus), WebFocusAction::Gained);
    assert_eq!(
        step_web_focus(&has_focus, WebFocusInput::RootFocusIn { target_owned: false }),
        WebFocusAction::Lost,
    );
    assert!(!has_focus.get());
}

#[test]
fn held_modifiers_survive_canvas_to_owned_input_handoff_and_clear_on_real_blur() {
    let runner = MockRunner::new(42, true);
    runner.has_shift.set(true);

    // Holding a modifier on canvas and focusing the app's hidden text input emits nothing.
    runner.fire_focus_input(WebFocusInput::CanvasBlur { related_owned: true });
    runner.fire_focus_input(WebFocusInput::RootFocusOut { target_owned: true, related_owned: true });
    runner.fire_focus_input(WebFocusInput::RootFocusIn { target_owned: true });
    assert!(runner.has_focus.get());
    assert!(runner.has_shift.get(), "held modifier must survive canvas -> owned input focus move");
    assert!(runner.log().is_empty());

    // Returning focus to the canvas keeps the modifier held with no duplicate Focused(true).
    runner.fire_focus_input(WebFocusInput::RootFocusOut { target_owned: true, related_owned: true });
    runner.fire_focus();
    assert!(runner.has_focus.get());
    assert!(runner.has_shift.get());
    assert!(runner.log().is_empty());

    // Moving to an owned input and then leaving to an external element clears modifiers once.
    runner.fire_focus_input(WebFocusInput::CanvasBlur { related_owned: true });
    runner.fire_focus_input(WebFocusInput::RootFocusOut { target_owned: true, related_owned: false });
    runner.fire_focus_input(WebFocusInput::WindowBlur);
    assert!(!runner.has_focus.get());
    assert!(!runner.has_shift.get());
    assert_eq!(runner.log(), ["ModifiersCleared", "Focused(false)"]);
}
