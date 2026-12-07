use std::time::Duration;

use crate::machine::{Attempt, Seq};
use crate::platform::wayland::activation::{StartFlush, Wire, begin_token_request};
use crate::quit::After;
use crate::{App, AppSpec, WindowSpec, el};

use super::{
    CloseDefer, DeferFacts, Effect, Event, Latch, QuitDefer, RegistryWire, State, SyncWire,
    activate_and_sync, begin_registry_discovery, compute_deadline, normalize_wait,
    should_defer_programmatic_close, should_defer_programmatic_quit, step,
};

fn test_spec() -> AppSpec<()> {
    AppSpec::new("FlashTest", (320.0, 200.0), || (), |_, _| el())
}

fn collect(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    step(seq, state, event).into_iter().collect()
}

fn live_defer_facts() -> DeferFacts {
    DeferFacts {
        wayland: true,
        has_blocking_flash: true,
        shown: true,
        finished: false,
        gpu_loss_failed: false,
        loop_exiting: false,
        quitting: false,
        quit_cleanup_active: false,
        session_end: false,
        display_error: false,
    }
}

#[derive(Default)]
struct RecordingTokenWire {
    ops: Vec<String>,
    flush_result: Option<StartFlush>,
}

impl Wire for RecordingTokenWire {
    fn get_activation_token(&mut self) { self.ops.push("get_activation_token".into()); }
    fn set_serial(&mut self, serial: u32) { self.ops.push(format!("set_serial({serial})")); }
    fn set_surface(&mut self) { self.ops.push("set_surface".into()); }
    fn set_app_id(&mut self, app_id: &str) { self.ops.push(format!("set_app_id({app_id})")); }
    fn commit(&mut self) { self.ops.push("commit".into()); }
    fn flush_start(&mut self) -> StartFlush {
        self.ops.push("flush_start".into());
        self.flush_result.unwrap_or(StartFlush::Sent)
    }
    fn destroy_token(&mut self) { self.ops.push("destroy_token".into()); }
    fn drain_pending(&mut self) { self.ops.push("drain_pending".into()); }
    fn flush(&mut self) { self.ops.push("flush".into()); }
}

#[derive(Default)]
struct RecordingSyncWire {
    ops: Vec<String>,
    flush_result: Option<StartFlush>,
}

impl SyncWire for RecordingSyncWire {
    fn activate(&mut self, token: String) { self.ops.push(format!("activate({token})")); }
    fn display_sync(&mut self) { self.ops.push("display_sync".into()); }
    fn flush_sync(&mut self) -> StartFlush {
        self.ops.push("flush_sync".into());
        self.flush_result.unwrap_or(StartFlush::Sent)
    }
    fn destroy_sync(&mut self) { self.ops.push("destroy_sync".into()); }
    fn drain_pending(&mut self) { self.ops.push("drain_pending".into()); }
    fn flush(&mut self) { self.ops.push("flush".into()); }
}

#[test]
fn app_and_window_spec_default_to_none_and_normalize_zero() {
    let default_app = App::new(test_spec());
    assert_eq!(default_app.flash_wait, None, "default must be None (no wait)");

    let zero_app = App::new(test_spec()).flash_wait(Some(Duration::ZERO));
    assert_eq!(zero_app.flash_wait, None, "Some(Duration::ZERO) behaves like None");

    let opted_in = App::new(test_spec()).flash_wait(Some(Duration::from_secs(5)));
    assert_eq!(opted_in.flash_wait, Some(Duration::from_secs(5)));

    let cleared = opted_in.flash_wait(None);
    assert_eq!(cleared.flash_wait, None);

    let default_ws = WindowSpec::new("main", test_spec());
    assert_eq!(default_ws.app.flash_wait, None);

    let ws_zero = WindowSpec::new("main", test_spec()).flash_wait(Some(Duration::ZERO));
    assert_eq!(ws_zero.app.flash_wait, None);

    let ws_five = WindowSpec::new("main", test_spec()).flash_wait(Some(Duration::from_secs(5)));
    assert_eq!(ws_five.app.flash_wait, Some(Duration::from_secs(5)));

    assert_eq!(normalize_wait(None), None);
    assert_eq!(normalize_wait(Some(Duration::ZERO)), None);
    assert_eq!(normalize_wait(Some(Duration::from_millis(1))), Some(Duration::from_millis(1)));
    assert_eq!(normalize_wait(Some(Duration::MAX)), Some(Duration::MAX));
}

#[test]
fn compute_deadline_handles_normal_and_extreme_durations_without_panic() {
    let t0 = crate::time::now();
    assert_eq!(compute_deadline(t0, Duration::from_secs(5)), t0 + Duration::from_secs(5));
    let huge = compute_deadline(t0, Duration::MAX);
    assert!(huge >= t0, "Duration::MAX deadline must never wrap before now");
}

#[test]
fn happy_path_waits_through_token_done_and_sync_done_with_single_deadline() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);
    let expected_deadline = t0 + wait;

    assert!(!state.is_pending());
    assert!(!state.blocks_close());
    assert_eq!(state.deadline(), None);

    let start = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    assert_eq!(start, vec![Effect::RequestToken { attempt: Attempt(1) }]);
    assert_eq!(
        state,
        State::AwaitingToken { attempt: Attempt(1), deadline: expected_deadline, latch: Latch::Ready }
    );
    assert!(state.is_pending());
    assert!(state.blocks_close());
    assert_eq!(state.deadline(), Some(expected_deadline));

    // Early ticks keep waiting.
    assert!(collect(&mut seq, &mut state, Event::Tick { now: t0 + Duration::from_secs(2) }).is_empty());
    assert!(state.blocks_close());

    // Compositor sends token -> destroy token proxy, activate + wl_display.sync, SAME deadline.
    let token_done = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(1), token: "tok-present".into() },
    );
    assert_eq!(
        token_done,
        vec![
            Effect::DestroyToken { attempt: Attempt(1) },
            Effect::ActivateAndSync { attempt: Attempt(1), token: "tok-present".into() },
        ]
    );
    assert_eq!(
        state,
        State::AwaitingSync { attempt: Attempt(1), deadline: expected_deadline, latch: Latch::Ready }
    );
    assert!(state.is_pending());
    assert!(state.blocks_close());
    assert_eq!(state.deadline(), Some(expected_deadline), "sync phase must share the original deadline");

    // Early tick during sync keeps waiting.
    assert!(
        collect(&mut seq, &mut state, Event::Tick { now: expected_deadline - Duration::from_millis(1) })
            .is_empty()
    );
    assert!(state.blocks_close());

    // Compositor answers wl_callback.done -> drop callback handle (no destroy_object), Idle.
    let sync_done = collect(&mut seq, &mut state, Event::SyncDone { attempt: Attempt(1) });
    assert_eq!(sync_done, vec![Effect::ClearSync { attempt: Attempt(1) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.is_pending());
    assert!(!state.blocks_close());
    assert!(!state.is_timed_out());
    assert_eq!(state.deadline(), None);
}

#[test]
fn wire_protocol_order_omits_serial_and_app_id_and_cleans_up_on_fatal_flush() {
    let mut tok_ok = RecordingTokenWire::default();
    assert!(begin_token_request(&mut tok_ok, None, None));
    assert_eq!(tok_ok.ops, ["get_activation_token", "set_surface", "commit", "flush_start"]);

    let mut tok_fatal = RecordingTokenWire { flush_result: Some(StartFlush::Fatal), ..Default::default() };
    assert!(!begin_token_request(&mut tok_fatal, None, None));
    assert_eq!(
        tok_fatal.ops,
        [
            "get_activation_token",
            "set_surface",
            "commit",
            "flush_start",
            "drain_pending",
            "destroy_token",
            "drain_pending",
            "flush",
        ]
    );

    let mut sync_ok = RecordingSyncWire::default();
    assert!(activate_and_sync(&mut sync_ok, "tok-1".into()));
    assert_eq!(sync_ok.ops, ["activate(tok-1)", "display_sync", "flush_sync"]);

    let mut sync_fatal = RecordingSyncWire { flush_result: Some(StartFlush::Fatal), ..Default::default() };
    assert!(!activate_and_sync(&mut sync_fatal, "tok-2".into()));
    assert_eq!(
        sync_fatal.ops,
        [
            "activate(tok-2)",
            "display_sync",
            "flush_sync",
            "drain_pending",
            "destroy_sync",
            "drain_pending",
            "flush",
        ]
    );
}

#[test]
fn empty_token_unavailable_protocol_zero_wait_and_failure_complete_without_waiting() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    // Absent xdg_activation_v1 / fatal display state.
    assert!(collect(&mut seq, &mut state, Event::Start { can_request: false, wait, now: t0 }).is_empty());
    assert_eq!(state, State::Idle);
    assert!(!state.blocks_close());

    // Zero wait passed directly never arms a wait.
    assert!(
        collect(&mut seq, &mut state, Event::Start { can_request: true, wait: Duration::ZERO, now: t0 })
            .is_empty()
    );
    assert_eq!(state, State::Idle);
    assert!(!state.blocks_close());

    // Empty token completes immediately with no activate/sync.
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    let empty = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(1), token: String::new() },
    );
    assert_eq!(empty, vec![Effect::DestroyToken { attempt: Attempt(1) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.blocks_close());

    // Failure during AwaitingToken destroys token and unblocks immediately without latching timeout.
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    let fail_tok = collect(&mut seq, &mut state, Event::Failed { attempt: Attempt(2) });
    assert_eq!(fail_tok, vec![Effect::DestroyToken { attempt: Attempt(2) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.is_timed_out());

    // Failure during AwaitingSync destroys callback and unblocks immediately without latching timeout.
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    let _ = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(3), token: "tok".into() },
    );
    let fail_sync = collect(&mut seq, &mut state, Event::Failed { attempt: Attempt(3) });
    assert_eq!(fail_sync, vec![Effect::DestroySync { attempt: Attempt(3) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.is_timed_out());
}

#[test]
fn timeout_in_token_or_sync_latches_window_and_later_reply_or_show_clears_latch() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    // 1. Timeout during AwaitingToken destroys token and sets IdleTimedOut.
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    let expired = collect(&mut seq, &mut state, Event::Tick { now: t0 + wait });
    assert_eq!(expired, vec![Effect::DestroyToken { attempt: Attempt(1) }]);
    assert_eq!(state, State::IdleTimedOut);
    assert!(state.is_timed_out());
    assert!(!state.is_pending());
    assert!(!state.blocks_close());
    assert_eq!(state.deadline(), None);

    // 2. While latched, a later flash(true) still sends RequestToken non-blockingly,
    //    but MUST NOT block close/quit.
    let t1 = t0 + Duration::from_secs(6);
    let probe = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t1 });
    assert_eq!(probe, vec![Effect::RequestToken { attempt: Attempt(2) }]);
    assert!(state.is_pending(), "probe stays active so a compositor reply can clear the latch");
    assert!(state.is_timed_out());
    assert!(!state.blocks_close(), "latched window must not hold up later closes/quits");

    // 3. flash(false) (Cancel) destroys the probe proxy but preserves the timeout latch.
    let cancelled = collect(&mut seq, &mut state, Event::Cancel);
    assert_eq!(cancelled, vec![Effect::DestroyToken { attempt: Attempt(2) }]);
    assert_eq!(state, State::IdleTimedOut, "cancel must not clear an existing timeout latch");

    // 4. A subsequent probe that completes (done + wl_callback.done) clears the latch.
    let t2 = t1 + Duration::from_secs(1);
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t2 });
    let _ = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(3), token: "recovered".into() },
    );
    assert!(!state.blocks_close(), "still unblocking until wl_callback.done confirms recovery");
    let recovered = collect(&mut seq, &mut state, Event::SyncDone { attempt: Attempt(3) });
    assert_eq!(recovered, vec![Effect::ClearSync { attempt: Attempt(3) }]);
    assert_eq!(state, State::Idle, "confirmed reply clears the timeout latch");
    assert!(!state.is_timed_out());

    // 5. Next flash(true) waits again, and timing out during AwaitingSync destroys the callback
    //    proxy and re-latches IdleTimedOut.
    let t3 = t2 + Duration::from_secs(1);
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t3 });
    assert!(state.blocks_close());
    let _ = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(4), token: "slow-sync".into() },
    );
    assert!(state.blocks_close());
    let sync_expired = collect(&mut seq, &mut state, Event::Tick { now: t3 + wait });
    assert_eq!(sync_expired, vec![Effect::DestroySync { attempt: Attempt(4) }]);
    assert_eq!(state, State::IdleTimedOut);

    // 6. Re-showing the window clears the timeout latch so the next flash(true) waits again.
    assert!(collect(&mut seq, &mut state, Event::Shown).is_empty());
    assert_eq!(state, State::Idle);
    let t4 = t3 + Duration::from_secs(6);
    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t4 });
    assert!(state.blocks_close());
}

#[test]
fn stale_attempts_are_ignored_and_replacement_destroys_previous_proxy() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    let _ = collect(&mut seq, &mut state, Event::Start { can_request: true, wait, now: t0 });
    let replaced = collect(
        &mut seq,
        &mut state,
        Event::Start { can_request: true, wait, now: t0 + Duration::from_secs(1) },
    );
    assert_eq!(
        replaced,
        vec![
            Effect::DestroyToken { attempt: Attempt(1) },
            Effect::RequestToken { attempt: Attempt(2) },
        ]
    );
    // Late done/failed for attempt 1 must be ignored.
    assert!(
        collect(
            &mut seq,
            &mut state,
            Event::TokenDone { attempt: Attempt(1), token: "stale".into() }
        )
        .is_empty()
    );
    assert!(collect(&mut seq, &mut state, Event::Failed { attempt: Attempt(1) }).is_empty());
    assert_eq!(state.attempt(), Some(Attempt(2)));

    // Move attempt 2 into AwaitingSync, then replace with attempt 3 -> destroys old sync proxy.
    let _ = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(2), token: "tok2".into() },
    );
    let replaced_sync = collect(
        &mut seq,
        &mut state,
        Event::Start { can_request: true, wait, now: t0 + Duration::from_secs(2) },
    );
    assert_eq!(
        replaced_sync,
        vec![
            Effect::DestroySync { attempt: Attempt(2) },
            Effect::RequestToken { attempt: Attempt(3) },
        ]
    );
    assert!(collect(&mut seq, &mut state, Event::SyncDone { attempt: Attempt(2) }).is_empty());
    assert_eq!(state.attempt(), Some(Attempt(3)));

    // Start with can_request = false cancels any active proxy cleanly.
    let drop_active = collect(
        &mut seq,
        &mut state,
        Event::Start { can_request: false, wait, now: t0 + Duration::from_secs(3) },
    );
    assert_eq!(drop_active, vec![Effect::DestroyToken { attempt: Attempt(3) }]);
    assert_eq!(state, State::Idle);
}

#[test]
fn defer_policies_skip_non_wayland_non_flash_and_all_bypass_conditions() {
    let base = live_defer_facts();
    assert!(should_defer_programmatic_close(base));
    assert!(!should_defer_programmatic_close(DeferFacts { wayland: false, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { has_blocking_flash: false, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { shown: false, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { finished: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { gpu_loss_failed: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { loop_exiting: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { quitting: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { quit_cleanup_active: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { session_end: true, ..base }));
    assert!(!should_defer_programmatic_close(DeferFacts { display_error: true, ..base }));

    assert!(should_defer_programmatic_quit(true, true, false, false, false, false, false, false));
    assert!(!should_defer_programmatic_quit(false, true, false, false, false, false, false, false));
    assert!(!should_defer_programmatic_quit(true, false, false, false, false, false, false, false));
    assert!(!should_defer_programmatic_quit(true, true, true, false, false, false, false, false));
    assert!(!should_defer_programmatic_quit(true, true, false, true, false, false, false, false));
    assert!(!should_defer_programmatic_quit(true, true, false, false, true, false, false, false));
    assert!(!should_defer_programmatic_quit(true, true, false, false, false, true, false, false));
    assert!(!should_defer_programmatic_quit(true, true, false, false, false, false, true, false));
    assert!(!should_defer_programmatic_quit(true, true, false, false, false, false, false, true));
}

#[test]
fn close_and_quit_defer_wait_until_all_windows_settle_or_timeout() {
    let mut seq_a = Seq::default();
    let mut seq_b = Seq::default();
    let mut win_a = State::Idle;
    let mut win_b = State::Idle;
    let mut close_a = CloseDefer::None;
    let mut quit = QuitDefer::None;
    let t0 = crate::time::now();

    // Non-flash close does not defer.
    assert!(!should_defer_programmatic_close(DeferFacts {
        has_blocking_flash: win_a.blocks_close(),
        ..live_defer_facts()
    }));
    assert!(!close_a.take());

    // Window A flashes with 2s limit, Window B flashes with 5s limit.
    let _ = collect(
        &mut seq_a,
        &mut win_a,
        Event::Start { can_request: true, wait: Duration::from_secs(2), now: t0 },
    );
    let _ = collect(
        &mut seq_b,
        &mut win_b,
        Event::Start { can_request: true, wait: Duration::from_secs(5), now: t0 },
    );

    // Programmatic close on A defers; programmatic quit (Exit then Relaunch) merges to Relaunch.
    assert!(should_defer_programmatic_close(DeferFacts {
        has_blocking_flash: win_a.blocks_close(),
        ..live_defer_facts()
    }));
    close_a.mark_pending();
    quit.record(After::Exit);
    quit.record(After::Relaunch);
    quit.record(After::Exit);
    assert_eq!(quit.take_if_ready(win_a.blocks_close() || win_b.blocks_close()), None);

    // Window A finishes via token + sync at t0 + 10ms -> A's close is ready, quit still waits on B.
    let _ = collect(
        &mut seq_a,
        &mut win_a,
        Event::TokenDone { attempt: Attempt(1), token: "tok-a".into() },
    );
    let _ = collect(&mut seq_a, &mut win_a, Event::SyncDone { attempt: Attempt(1) });
    assert!(!win_a.blocks_close());
    assert!(close_a.take());
    assert!(!close_a.is_pending());
    assert_eq!(quit.take_if_ready(win_a.blocks_close() || win_b.blocks_close()), None);

    // Window B times out at t0 + 5s -> quit proceeds with After::Relaunch and never hangs.
    let _ = collect(&mut seq_b, &mut win_b, Event::Tick { now: t0 + Duration::from_secs(5) });
    assert!(!win_b.blocks_close());
    assert!(win_b.is_timed_out());
    assert_eq!(
        quit.take_if_ready(win_a.blocks_close() || win_b.blocks_close()),
        Some(After::Relaunch)
    );
    assert!(!quit.is_pending());

    // SessionEnd clears deferred quit immediately.
    quit.record(After::Exit);
    quit.clear();
    assert!(!quit.is_pending());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn ui_thread_queue_merges_and_resets_cleanly() {
    use super::{
        any_blocking, has_deferred_quit, has_queued_quit, queue_deferred_quit, reset_thread_state,
        set_any_blocking, set_deferred_quit_active, take_queued_quit,
    };

    reset_thread_state();
    assert!(!any_blocking());
    assert!(!has_deferred_quit());
    assert!(!has_queued_quit());
    assert_eq!(take_queued_quit(), None);

    set_any_blocking(true);
    assert!(any_blocking());

    queue_deferred_quit(After::Exit);
    assert!(has_queued_quit());
    assert!(has_deferred_quit());
    queue_deferred_quit(After::Relaunch);
    assert_eq!(take_queued_quit(), Some(After::Relaunch));
    assert!(!has_queued_quit());
    assert!(!has_deferred_quit());

    set_deferred_quit_active(true);
    assert!(has_deferred_quit());

    reset_thread_state();
    assert!(!any_blocking());
    assert!(!has_deferred_quit());
    assert!(!has_queued_quit());
}

#[derive(Default)]
struct RecordingRegistryWire {
    ops: Vec<String>,
    flush_result: Option<StartFlush>,
}

impl RegistryWire for RecordingRegistryWire {
    fn get_registry(&mut self) { self.ops.push("get_registry".into()); }
    fn display_sync(&mut self) { self.ops.push("display_sync".into()); }
    fn flush_registry(&mut self) -> StartFlush {
        self.ops.push("flush_registry".into());
        self.flush_result.unwrap_or(StartFlush::Sent)
    }
    fn destroy_sync(&mut self) { self.ops.push("destroy_sync".into()); }
    fn destroy_registry(&mut self) { self.ops.push("destroy_registry".into()); }
    fn drain_pending(&mut self) { self.ops.push("drain_pending".into()); }
    fn flush(&mut self) { self.ops.push("flush".into()); }
}

#[test]
fn unbound_to_binding_times_out_strictly_at_flash_wait_and_latches() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let mut close = CloseDefer::None;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 });
    assert_eq!(eff, vec![Effect::BeginRegistry { attempt: Attempt(1) }]);
    assert_eq!(
        state,
        State::AwaitingRegistry { attempt: Attempt(1), deadline: t0 + wait, latch: Latch::Ready }
    );
    assert!(state.is_pending());
    assert!(state.blocks_close());
    assert_eq!(state.deadline(), Some(t0 + wait));

    // Programmatic close defers while waiting for initial registry sync.done.
    let mut facts = live_defer_facts();
    facts.has_blocking_flash = state.blocks_close();
    assert!(should_defer_programmatic_close(facts));
    close.mark_pending();

    // 1 ms before deadline: still waiting, close stays deferred.
    assert!(collect(&mut seq, &mut state, Event::Tick { now: t0 + Duration::from_millis(4999) }).is_empty());
    assert!(state.blocks_close());
    assert!(close.is_pending());

    // Strictly at flash_wait deadline (sync.done never arrives): destroys registry+callback,
    // latches IdleTimedOut, and unblocks deferred close immediately.
    let eff = collect(&mut seq, &mut state, Event::Tick { now: t0 + wait });
    assert_eq!(eff, vec![Effect::DestroyRegistry { attempt: Attempt(1) }]);
    assert_eq!(state, State::IdleTimedOut);
    assert!(!state.is_pending());
    assert!(!state.blocks_close());
    assert!(state.is_timed_out());
    assert_eq!(state.deadline(), None);
    facts.has_blocking_flash = state.blocks_close();
    assert!(!should_defer_programmatic_close(facts));
    assert!(close.take());

    // Follow-up cold flash while latched sends non-blocking probe without blocking close.
    let t1 = t0 + Duration::from_secs(6);
    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t1 });
    assert_eq!(eff, vec![Effect::BeginRegistry { attempt: Attempt(2) }]);
    assert!(state.is_pending());
    assert!(!state.blocks_close());
    assert!(state.is_timed_out());

    // Showing the window again clears the latch even while AwaitingRegistry is in flight.
    assert!(collect(&mut seq, &mut state, Event::Shown).is_empty());
    assert!(state.blocks_close());
    assert!(!state.is_timed_out());
}

#[test]
fn binding_with_activation_global_dispatches_queued_flash_and_resolves_before_deadline() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 });
    assert_eq!(eff, vec![Effect::BeginRegistry { attempt: Attempt(1) }]);

    // sync.done advertises xdg_activation_v1: promotes to AwaitingToken keeping original deadline.
    let eff = collect(
        &mut seq,
        &mut state,
        Event::RegistryDone { supported: true, now: t0 + Duration::from_millis(2) },
    );
    assert_eq!(eff, vec![Effect::RequestToken { attempt: Attempt(1) }]);
    assert_eq!(
        state,
        State::AwaitingToken { attempt: Attempt(1), deadline: t0 + wait, latch: Latch::Ready }
    );
    assert!(state.blocks_close());

    // Token arrives -> destroy token + activate + wl_display.sync under same deadline.
    let eff = collect(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(1), token: "tok-cold".into() },
    );
    assert_eq!(
        eff,
        vec![
            Effect::DestroyToken { attempt: Attempt(1) },
            Effect::ActivateAndSync { attempt: Attempt(1), token: "tok-cold".into() },
        ]
    );
    assert_eq!(state.deadline(), Some(t0 + wait));

    // Barrier sync.done completes before deadline and unblocks close.
    let eff = collect(&mut seq, &mut state, Event::SyncDone { attempt: Attempt(1) });
    assert_eq!(eff, vec![Effect::ClearSync { attempt: Attempt(1) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.blocks_close());
    assert_eq!(state.deadline(), None);

    // If registry sync.done arrives at/past the deadline, time out without sending a doomed token
    // request or destroying the freshly bound registry.
    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 });
    assert_eq!(eff, vec![Effect::BeginRegistry { attempt: Attempt(2) }]);
    let eff = collect(&mut seq, &mut state, Event::RegistryDone { supported: true, now: t0 + wait });
    assert!(eff.is_empty());
    assert_eq!(state, State::IdleTimedOut);
    assert!(!state.blocks_close());
}

#[test]
fn binding_without_activation_global_fails_fast_and_reuses_inflight_registry() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let mut close = CloseDefer::None;
    let t0 = crate::time::now();
    let wait = Duration::from_secs(5);

    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 });
    assert_eq!(eff, vec![Effect::BeginRegistry { attempt: Attempt(1) }]);
    close.mark_pending();

    // Repeated flash(true) while still Binding refreshes the deadline without opening a 2nd registry.
    let t1 = t0 + Duration::from_millis(50);
    let eff = collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t1 });
    assert!(eff.is_empty());
    assert_eq!(
        state,
        State::AwaitingRegistry { attempt: Attempt(2), deadline: t1 + wait, latch: Latch::Ready }
    );

    // sync.done with NO xdg_activation_v1 global fails fast without latching or waiting for timeout.
    let eff = collect(
        &mut seq,
        &mut state,
        Event::RegistryDone { supported: false, now: t1 + Duration::from_millis(1) },
    );
    assert_eq!(eff, vec![Effect::DestroyRegistry { attempt: Attempt(2) }]);
    assert_eq!(state, State::Idle);
    assert!(!state.is_timed_out());
    assert!(!state.blocks_close());
    assert_eq!(state.deadline(), None);
    assert!(close.take());

    // Zero wait, Cancel, and Failed while AwaitingRegistry all emit DestroyRegistry and preserve latch.
    assert_eq!(
        collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 }),
        vec![Effect::BeginRegistry { attempt: Attempt(3) }]
    );
    assert_eq!(
        collect(&mut seq, &mut state, Event::StartWhileBinding { wait: Duration::ZERO, now: t0 }),
        vec![Effect::DestroyRegistry { attempt: Attempt(3) }]
    );
    assert_eq!(state, State::Idle);

    state = State::IdleTimedOut;
    assert_eq!(
        collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 }),
        vec![Effect::BeginRegistry { attempt: Attempt(4) }]
    );
    assert_eq!(
        collect(&mut seq, &mut state, Event::Cancel),
        vec![Effect::DestroyRegistry { attempt: Attempt(4) }]
    );
    assert_eq!(state, State::IdleTimedOut);

    assert_eq!(
        collect(&mut seq, &mut state, Event::StartWhileBinding { wait, now: t0 }),
        vec![Effect::BeginRegistry { attempt: Attempt(5) }]
    );
    assert_eq!(
        collect(&mut seq, &mut state, Event::Failed { attempt: Attempt(5) }),
        vec![Effect::DestroyRegistry { attempt: Attempt(5) }]
    );
    assert_eq!(state, State::IdleTimedOut);
}

#[test]
fn begin_registry_discovery_wire_order_and_fatal_flush_cleanup() {
    let mut ok_wire = RecordingRegistryWire { ops: Vec::new(), flush_result: Some(StartFlush::Sent) };
    assert!(begin_registry_discovery(&mut ok_wire));
    assert_eq!(ok_wire.ops, vec!["get_registry", "display_sync", "flush_registry"]);

    let mut fatal_wire =
        RecordingRegistryWire { ops: Vec::new(), flush_result: Some(StartFlush::Fatal) };
    assert!(!begin_registry_discovery(&mut fatal_wire));
    assert_eq!(
        fatal_wire.ops,
        vec![
            "get_registry",
            "display_sync",
            "flush_registry",
            "drain_pending",
            "destroy_sync",
            "destroy_registry",
            "drain_pending",
            "flush",
        ]
    );
}