use std::sync::Arc;
use std::time::Duration;

use rune_core::diagnostic::{
    Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity, DiagnosticSubsystem,
    tap_diagnostics,
};
use rune_core::sync::{Condvar, Mutex};
use rune_runtime::runtime::watchdog::{self as rt_watchdog, UiPhase};

use super::{StallWatchdog, enter_present, enter_turn, enter_window, spawn_count};
use crate::app::{App, AppSpec};
use crate::el::el;

/// Serializes watchdog tests because the runtime slot tracks one active UI thread per process.
static WATCHDOG_TEST_LOCK: Mutex<()> = Mutex::new(());

fn collect_runtime_diagnostics() -> (Arc<(Mutex<Vec<Diagnostic>>, Condvar)>, DiagnosticGuard) {
    let state = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let sink = Arc::clone(&state);
    let guard = tap_diagnostics(move |diag| {
        if diag.subsystem() == DiagnosticSubsystem::Runtime
            && matches!(
                diag.code(),
                DiagnosticCode::UiStalled | DiagnosticCode::UiResumed | DiagnosticCode::DiagnosticsMuted
            )
        {
            let (lock, cv) = &*sink;
            lock.lock().push(diag.clone());
            cv.notify_all();
        }
    });
    (state, guard)
}

fn wait_for_len(
    state: &(Mutex<Vec<Diagnostic>>, Condvar),
    expected: usize,
    limit: Duration,
) -> bool {
    let (lock, cv) = state;
    let start = rune_core::time::now();
    let mut list = lock.lock();
    while list.len() < expected {
        let Some(remaining) = limit.checked_sub(start.elapsed()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (guard, _) = cv.wait_timeout(list, remaining);
        list = guard;
    }
    true
}

fn wait_until_sleeping(wd: &StallWatchdog, limit: Duration) -> bool {
    let start = rune_core::time::now();
    while !wd.is_sleeping() {
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(2));
    wd.is_sleeping()
}

#[test]
fn disabled_does_not_spawn_thread() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let before = spawn_count();
    let spec = AppSpec::new("watchdog", (320.0, 240.0), || (), |_, _| el());
    let default_app = App::new(spec);
    assert_eq!(default_app.stall_watchdog, None);

    let zero_app = default_app
        .stall_watchdog(Duration::from_millis(25))
        .stall_watchdog(Duration::ZERO);
    assert_eq!(zero_app.stall_watchdog, None);

    let enabled_app = zero_app.stall_watchdog(Duration::from_millis(40));
    assert_eq!(enabled_app.stall_watchdog, Some(Duration::from_millis(40)));

    assert!(StallWatchdog::start(Duration::ZERO).is_none());
    assert_eq!(rt_watchdog::active_gen(), 0);
    let turn = enter_turn();
    let phase = rt_watchdog::enter_phase(UiPhase::Handler);
    let win = enter_window("main");
    drop(win);
    drop(phase);
    drop(turn);
    assert_eq!(spawn_count(), before, "disabled watchdog must not spawn threads");
}

#[test]
fn idle_parked_emits_no_stall_and_does_not_poll() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (events, _tap) = collect_runtime_diagnostics();
    let wd = StallWatchdog::start(Duration::from_millis(15)).expect("watchdog starts");
    assert!(wait_until_sleeping(&wd, Duration::from_secs(2)));

    let timeouts_0 = wd.timeout_wakes();
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        wd.timeout_wakes(),
        timeouts_0,
        "idle watchdog must park on Condvar::wait instead of polling"
    );
    assert!(events.0.lock().is_empty(), "idle watchdog must not emit false stalls");

    // Arm and disarm one short turn, then verify the watchdog returns to an idle park.
    {
        let _turn = enter_turn();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(wait_until_sleeping(&wd, Duration::from_secs(2)));
    let timeouts_1 = wd.timeout_wakes();
    let parks_1 = wd.park_wakes();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(wd.timeout_wakes(), timeouts_1);
    assert!(
        wd.park_wakes() <= parks_1 + 2,
        "unexpected wakeups while idle parked: {} -> {}",
        parks_1,
        wd.park_wakes()
    );
    assert!(events.0.lock().is_empty());
    drop(wd);
}

#[test]
fn armed_stall_fires_once_before_unblock_then_resumed_on_unblock() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (events, _tap) = collect_runtime_diagnostics();
    let wd = StallWatchdog::start(Duration::from_millis(20)).expect("watchdog starts");
    let ui_tid = format!("{:?}", std::thread::current().id());

    let win = enter_window("main-stall");
    let phase = rt_watchdog::enter_phase(UiPhase::Handler);

    assert!(
        wait_for_len(&events, 1, Duration::from_secs(2)),
        "expected UiStalled while the UI turn is still blocked"
    );
    // Keep holding the turn past several more thresholds to confirm single emission per stall.
    std::thread::sleep(Duration::from_millis(70));
    {
        let list = events.0.lock();
        assert_eq!(list.len(), 1, "expected exactly one UiStalled per continuous stall: {list:?}");
        let stalled = &list[0];
        assert_eq!(stalled.subsystem(), DiagnosticSubsystem::Runtime);
        assert_eq!(stalled.severity(), DiagnosticSeverity::Error);
        assert_eq!(stalled.code(), DiagnosticCode::UiStalled);
        assert_eq!(stalled.window(), Some("main-stall"));
        assert!(stalled.message().contains("handler"), "{}", stalled.message());
        assert!(stalled.message().contains("main-stall"), "{}", stalled.message());
        assert!(stalled.message().contains(&ui_tid), "{}", stalled.message());
        assert!(stalled.message().contains("ms"), "{}", stalled.message());
    }

    drop(phase);
    drop(win);

    assert!(
        wait_for_len(&events, 2, Duration::from_secs(2)),
        "expected UiResumed after unblock"
    );
    let list = events.0.lock();
    assert_eq!(list.len(), 2, "expected exactly UiStalled then UiResumed: {list:?}");
    let resumed = &list[1];
    assert_eq!(resumed.subsystem(), DiagnosticSubsystem::Runtime);
    assert_eq!(resumed.severity(), DiagnosticSeverity::Degraded);
    assert_eq!(resumed.code(), DiagnosticCode::UiResumed);
    assert_eq!(resumed.window(), Some("main-stall"));
    assert!(resumed.message().contains("resumed"), "{}", resumed.message());
    assert!(resumed.message().contains("handler"), "{}", resumed.message());
    assert!(resumed.message().contains("ms"), "{}", resumed.message());
    drop(list);
    drop(wd);
}

#[test]
fn consecutive_stall_episodes_all_report_after_resume() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (events, _tap) = collect_runtime_diagnostics();
    let wd = StallWatchdog::start(Duration::from_millis(15)).expect("watchdog starts");

    for episode in 0..3 {
        let win = enter_window("main");
        let phase = rt_watchdog::enter_phase(UiPhase::View);
        assert!(
            wait_for_len(&events, episode * 2 + 1, Duration::from_secs(2)),
            "episode {episode} did not emit UiStalled"
        );
        drop(phase);
        drop(win);
        assert!(
            wait_for_len(&events, episode * 2 + 2, Duration::from_secs(2)),
            "episode {episode} did not emit UiResumed"
        );
    }

    let list = events.0.lock();
    for episode in 0..3 {
        assert_eq!(list[episode * 2].code(), DiagnosticCode::UiStalled);
        assert_eq!(list[episode * 2 + 1].code(), DiagnosticCode::UiResumed);
    }
    drop(list);
    drop(wd);
}

#[test]
fn rapid_short_frames_emit_no_stall() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (events, _tap) = collect_runtime_diagnostics();
    let wd = StallWatchdog::start(Duration::from_millis(100)).expect("watchdog starts");

    for i in 0..200 {
        let win = enter_window("main");
        {
            let _view = rt_watchdog::enter_phase(UiPhase::View);
            let _layout = rt_watchdog::enter_phase(UiPhase::Layout);
        }
        {
            let _paint = rt_watchdog::enter_phase(UiPhase::Paint);
        }
        {
            let _present = enter_present();
        }
        drop(win);
        if i % 25 == 0 {
            std::thread::yield_now();
        }
    }

    assert!(events.0.lock().is_empty(), "short frames must not trigger stalls: {:?}", events.0.lock());
    drop(wd);
}

#[test]
fn nested_phases_restore_and_other_thread_is_ignored() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let wd = StallWatchdog::start(Duration::from_secs(60)).expect("watchdog starts");

    let turn = enter_turn();
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Turn);
    let view = rt_watchdog::enter_phase(UiPhase::View);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::View);
    let layout = rt_watchdog::enter_phase(UiPhase::Layout);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Layout);

    let other = std::thread::spawn(|| {
        let _t = enter_turn();
        let _w = enter_window("worker");
        let _p = rt_watchdog::enter_phase(UiPhase::Paint);
        rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1
    })
    .join()
    .expect("worker thread completes");
    assert_eq!(other, UiPhase::Layout, "background thread must not overwrite watched UI phase");

    drop(layout);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::View);
    drop(view);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Turn);
    drop(turn);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);
    drop(wd);
}

#[test]
fn drop_shuts_down_promptly_while_waiting_on_long_threshold() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (events, _tap) = collect_runtime_diagnostics();
    let wd = StallWatchdog::start(Duration::from_secs(60)).expect("watchdog starts");

    let turn = enter_turn();
    std::thread::sleep(Duration::from_millis(10));
    let started_drop = rune_core::time::now();
    drop(wd);
    assert!(
        started_drop.elapsed() < Duration::from_secs(2),
        "dropping watchdog must wake and join without waiting for threshold"
    );
    assert_eq!(rt_watchdog::active_gen(), 0);
    drop(turn);
    assert!(events.0.lock().is_empty());
}

#[derive(Default)]
struct CallbackGate {
    entered: bool,
    release: bool,
    finished: bool,
}

fn wait_for_gate(
    gate: &(Mutex<CallbackGate>, Condvar),
    pred: impl Fn(&CallbackGate) -> bool,
    limit: Duration,
) -> bool {
    let (lock, cv) = gate;
    let start = rune_core::time::now();
    let mut state = lock.lock();
    while !pred(&state) {
        let Some(remaining) = limit.checked_sub(start.elapsed()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (guard, _) = cv.wait_timeout(state, remaining);
        state = guard;
    }
    true
}

fn parse_resumed_ms(message: &str) -> u128 {
    let after = message
        .split_once("resumed after ")
        .expect("resumed message contains duration")
        .1;
    let digits = after
        .split_once(" ms")
        .expect("resumed message contains ms unit")
        .0;
    digits.parse::<u128>().expect("valid resumed duration ms")
}

#[test]
fn disarm_does_not_block_on_slow_callback_and_preserves_order_and_duration() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let gate = Arc::new((Mutex::new(CallbackGate::default()), Condvar::new()));
    let events = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let gate_cb = Arc::clone(&gate);
    let events_cb = Arc::clone(&events);
    let _tap = tap_diagnostics(move |diag| {
        if diag.subsystem() != DiagnosticSubsystem::Runtime {
            return;
        }
        if diag.code() == DiagnosticCode::UiStalled {
            {
                let mut state = gate_cb.0.lock();
                state.entered = true;
                gate_cb.1.notify_all();
            }
            let _released = wait_for_gate(&gate_cb, |s| s.release, Duration::from_secs(10));
            events_cb.0.lock().push(diag.clone());
            events_cb.1.notify_all();
            let mut state = gate_cb.0.lock();
            state.finished = true;
            gate_cb.1.notify_all();
        } else if diag.code() == DiagnosticCode::UiResumed {
            events_cb.0.lock().push(diag.clone());
            events_cb.1.notify_all();
        }
    });

    let wd = StallWatchdog::start(Duration::from_millis(20)).expect("watchdog starts");
    let turn_start = rune_core::time::now();
    let win = enter_window("main");
    let phase = rt_watchdog::enter_phase(UiPhase::Handler);
    assert!(
        wait_for_gate(&gate, |s| s.entered, Duration::from_secs(2)),
        "watchdog did not enter UiStalled callback"
    );

    // Dropping the turn while `UiStalled` is blocked must enqueue `UiResumed` and return without
    // waiting for the callback (preventing UI <-> callback deadlock).
    drop(phase);
    drop(win);
    let turn_elapsed = turn_start.elapsed();
    assert!(!gate.0.lock().finished, "disarm must return before blocked UiStalled callback exits");

    // Hold the callback open past resume so an un-captured timestamp would inflate `UiResumed`.
    std::thread::sleep(Duration::from_millis(250));
    {
        let mut state = gate.0.lock();
        state.release = true;
        gate.1.notify_all();
    }

    assert!(
        wait_for_len(&events, 2, Duration::from_secs(2)),
        "expected UiStalled followed by UiResumed once callback released"
    );
    let list = events.0.lock();
    assert_eq!(list.len(), 2, "unexpected diagnostics: {list:?}");
    assert_eq!(list[0].code(), DiagnosticCode::UiStalled);
    assert_eq!(list[1].code(), DiagnosticCode::UiResumed);
    let resumed_ms = parse_resumed_ms(list[1].message());
    assert!(
        resumed_ms <= turn_elapsed.as_millis() + 50,
        "UiResumed duration ({resumed_ms} ms) was inflated past turn duration ({} ms): {}",
        turn_elapsed.as_millis(),
        list[1].message(),
    );
    drop(list);
    drop(wd);
}

#[test]
fn drop_detaches_without_deadlocking_when_callback_blocks() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let gate = Arc::new((Mutex::new(CallbackGate::default()), Condvar::new()));
    let gate_cb = Arc::clone(&gate);
    let _tap = tap_diagnostics(move |diag| {
        if diag.subsystem() == DiagnosticSubsystem::Runtime
            && diag.code() == DiagnosticCode::UiStalled
        {
            {
                let mut state = gate_cb.0.lock();
                state.entered = true;
                gate_cb.1.notify_all();
            }
            let _released = wait_for_gate(&gate_cb, |s| s.release, Duration::from_secs(10));
            let mut state = gate_cb.0.lock();
            state.finished = true;
            gate_cb.1.notify_all();
        }
    });

    let wd = StallWatchdog::start(Duration::from_millis(15)).expect("watchdog starts");
    let turn = enter_turn();
    assert!(
        wait_for_gate(&gate, |s| s.entered, Duration::from_secs(2)),
        "watchdog did not enter UiStalled callback"
    );

    let started_drop = rune_core::time::now();
    drop(wd);
    let drop_elapsed = started_drop.elapsed();
    assert!(
        drop_elapsed < Duration::from_secs(3),
        "Drop must detach after bounded timeout instead of deadlocking ({drop_elapsed:?})"
    );
    assert!(!gate.0.lock().finished, "Drop returned only after callback exited");
    assert_eq!(rt_watchdog::active_gen(), 0);

    {
        let mut state = gate.0.lock();
        state.release = true;
        gate.1.notify_all();
    }
    assert!(
        wait_for_gate(&gate, |s| s.finished, Duration::from_secs(2)),
        "detached callback did not finish after release"
    );
    drop(turn);
}

#[test]
fn stale_guards_and_detach_do_not_erase_new_generation_turn() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let wd1 = StallWatchdog::start(Duration::from_secs(60)).expect("first watchdog starts");
    let gen1 = rt_watchdog::active_gen();
    assert_ne!(gen1, 0);
    let stale_win = enter_window("old-win");
    let stale_nested = enter_turn();
    let stale_phase = rt_watchdog::enter_phase(UiPhase::Paint);
    let (stale_seq, _) = rt_watchdog::unpack(rt_watchdog::read_packed_acquire());
    drop(wd1);
    assert_eq!(rt_watchdog::active_gen(), 0);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);

    let wd2 = StallWatchdog::start(Duration::from_secs(60)).expect("second watchdog starts");
    let gen2 = rt_watchdog::active_gen();
    assert_ne!(gen2, 0);
    assert_ne!(gen1, gen2);
    let active_win = enter_window("new-win");
    let active_phase = rt_watchdog::enter_phase(UiPhase::Layout);
    let active_packed = rt_watchdog::read_packed_acquire();
    let active_start = rt_watchdog::read_start_ns();
    let (active_seq, _) = rt_watchdog::unpack(active_packed);

    drop(stale_phase);
    drop(stale_nested);
    drop(stale_win);
    rt_watchdog::detach_generation(gen1);
    rt_watchdog::disarm_turn(gen1, stale_seq);
    rt_watchdog::disarm_turn(gen2, active_seq.wrapping_add(1));

    assert_eq!(rt_watchdog::active_gen(), gen2);
    assert_eq!(rt_watchdog::read_packed_acquire(), active_packed);
    assert_eq!(rt_watchdog::read_start_ns(), active_start);
    assert_eq!(rt_watchdog::snapshot_window().as_deref(), Some("new-win"));

    // Confirm nested turn depth for `gen2` was untouched by `stale_nested` and mismatched `seq`.
    let inner = enter_turn();
    drop(inner);
    assert_eq!(rt_watchdog::read_packed_acquire(), active_packed);

    drop(active_phase);
    drop(active_win);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);
    drop(wd2);
}

#[test]
fn stale_phase_and_window_guards_do_not_overwrite_next_turn_in_same_generation() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let wd = StallWatchdog::start(Duration::from_secs(60)).expect("watchdog starts");
    let gen_id = rt_watchdog::active_gen();
    assert_ne!(gen_id, 0);

    let turn1 = enter_turn();
    let stale_win_a = rt_watchdog::push_window(gen_id, "turn1-outer");
    let stale_win_b = rt_watchdog::push_window(gen_id, "turn1-inner");
    let stale_phase = rt_watchdog::enter_phase(UiPhase::Paint);
    let (seq1, _) = rt_watchdog::unpack(rt_watchdog::read_packed_acquire());
    drop(turn1);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);

    // Dropping a stale guard while idle must not resurrect turn 1's window key.
    drop(stale_win_b);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);
    assert_eq!(rt_watchdog::snapshot_window(), None);

    let turn2 = enter_window("turn2-win");
    let phase2 = rt_watchdog::enter_phase(UiPhase::Layout);
    let packed2 = rt_watchdog::read_packed_acquire();
    let (seq2, _) = rt_watchdog::unpack(packed2);
    assert_ne!(seq1, seq2);

    // Dropping stale turn 1 guards during turn 2 in the same generation must be ignored.
    drop(stale_phase);
    drop(stale_win_a);
    assert_eq!(rt_watchdog::active_gen(), gen_id);
    assert_eq!(rt_watchdog::read_packed_acquire(), packed2);
    assert_eq!(rt_watchdog::snapshot_window().as_deref(), Some("turn2-win"));

    drop(phase2);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Turn);
    drop(turn2);
    assert_eq!(rt_watchdog::unpack(rt_watchdog::read_packed_acquire()).1, UiPhase::Idle);
    drop(wd);
}

#[test]
fn on_stall_unset_never_creates_sampler_or_samples() {
    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (diags, _guard) = collect_runtime_diagnostics();
    let spec = AppSpec::new("watchdog", (320.0, 240.0), || (), |_, _| el());
    let app = App::new(spec);
    assert!(app.on_stall.is_none());
    let app = app.on_stall(|_| {});
    assert!(app.on_stall.is_some());

    let wd = StallWatchdog::start(Duration::from_millis(15)).expect("watchdog starts");
    assert!(!wd.has_sampler());
    let turn = enter_window("main");
    let phase = rt_watchdog::enter_phase(UiPhase::Update);
    assert!(
        wait_for_len(&diags, 1, Duration::from_secs(2)),
        "expected UiStalled without on_stall"
    );
    assert_eq!(wd.sample_attempts(), 0);
    drop(phase);
    drop(turn);
    assert!(wait_for_len(&diags, 2, Duration::from_secs(2)));
    drop(wd);
}

#[inline(never)]
fn stall_test_rebuild_index(done: &std::sync::atomic::AtomicBool, limit: Duration) -> u64 {
    let start = rune_core::time::now();
    let mut spins = 0u64;
    while !done.load(std::sync::atomic::Ordering::Acquire) && start.elapsed() < limit {
        spins = spins.wrapping_add(1);
        std::hint::spin_loop();
    }
    std::hint::black_box(spins)
}

#[inline(never)]
fn stall_test_read_settings(mutex: &std::sync::Mutex<u32>) -> u32 {
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let val = *guard;
    drop(guard);
    std::hint::black_box(val)
}

#[test]
fn on_stall_captures_busy_stack_before_freeze_ends() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (diags, _guard) = collect_runtime_diagnostics();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    let reports_sink = Arc::clone(&reports);
    let done_sink = Arc::clone(&done);
    let hook: super::OnStall = Arc::new(move |report| {
        reports_sink.lock().push(report.clone());
        done_sink.store(true, Ordering::Release);
    });

    let threshold = Duration::from_millis(30);
    let wd = StallWatchdog::start_with_hook(threshold, Some(hook)).expect("watchdog starts");
    let turn = enter_window("main");
    let phase = rt_watchdog::enter_phase(UiPhase::Update);
    let _spins = stall_test_rebuild_index(&done, Duration::from_secs(5));
    let arrived_during_stall = done.load(Ordering::Acquire);
    drop(phase);
    drop(turn);

    assert!(arrived_during_stall, "expected on_stall before busy freeze ended");
    assert!(wait_for_len(&diags, 2, Duration::from_secs(2)));
    let captured = reports.lock().clone();
    assert_eq!(captured.len(), 1);
    let report = &captured[0];
    assert_eq!(report.phase, "update");
    assert_eq!(report.window.as_deref(), Some("main"));
    assert!(report.elapsed >= threshold);
    assert_eq!(report.threshold, threshold);
    assert_eq!(report.thread_id, std::thread::current().id());
    let details = report.details();
    assert!(details.contains("phase update"), "details: {details}");
    assert!(details.contains("window \"main\""), "details: {details}");

    #[cfg(any(
        all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
        all(target_os = "windows", target_arch = "x86_64"),
    ))]
    {
        assert!(!report.frames.is_empty(), "expected sampled frames: {details}");
        let target = stall_test_rebuild_index as *const () as usize;
        assert!(
            report
                .frames
                .iter()
                .any(|f| crate::watchdog_stack::frame_matches_fn(f, target)),
            "expected stall_test_rebuild_index in sampled frames:\n{details}"
        );
        assert!(details.contains("#0 "), "details: {details}");
    }
    drop(wd);
}

#[test]
fn on_stall_captures_lock_wait_stack_before_freeze_ends() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (diags, _guard) = collect_runtime_diagnostics();
    let settings = Arc::new(std::sync::Mutex::new(42u32));
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_holder = Arc::clone(&release);
    let settings_holder = Arc::clone(&settings);
    let holder = std::thread::spawn(move || {
        let _guard = settings_holder.lock().unwrap_or_else(|e| e.into_inner());
        held_tx.send(()).ok();
        let (lock, cv) = &*release_holder;
        let start = rune_core::time::now();
        let mut ready = lock.lock();
        while !*ready {
            let Some(rem) = Duration::from_secs(5).checked_sub(start.elapsed()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (g, _) = cv.wait_timeout(ready, rem);
            ready = g;
        }
    });
    held_rx.recv_timeout(Duration::from_secs(2)).expect("holder acquired mutex");

    let reports = Arc::new(Mutex::new(Vec::new()));
    let fired = Arc::new(AtomicBool::new(false));
    let reports_sink = Arc::clone(&reports);
    let fired_sink = Arc::clone(&fired);
    let release_sink = Arc::clone(&release);
    let hook: super::OnStall = Arc::new(move |report| {
        reports_sink.lock().push(report.clone());
        fired_sink.store(true, Ordering::Release);
        let (lock, cv) = &*release_sink;
        *lock.lock() = true;
        cv.notify_all();
    });

    let threshold = Duration::from_millis(40);
    let wd = StallWatchdog::start_with_hook(threshold, Some(hook)).expect("watchdog starts");
    let turn = enter_window("main");
    let phase = rt_watchdog::enter_phase(UiPhase::Update);
    let val = stall_test_read_settings(&settings);
    assert_eq!(val, 42);
    let arrived_during_stall = fired.load(Ordering::Acquire);
    drop(phase);
    drop(turn);
    holder.join().expect("holder joins");

    assert!(arrived_during_stall, "expected on_stall before mutex was released");
    assert!(wait_for_len(&diags, 2, Duration::from_secs(2)));
    let captured = reports.lock().clone();
    assert_eq!(captured.len(), 1);
    let report = &captured[0];
    assert_eq!(report.phase, "update");

    #[cfg(any(
        all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
        all(target_os = "windows", target_arch = "x86_64"),
    ))]
    {
        let details = report.details();
        let target = stall_test_read_settings as *const () as usize;
        assert!(
            report
                .frames
                .iter()
                .any(|f| crate::watchdog_stack::frame_matches_fn(f, target)),
            "expected stall_test_read_settings in sampled frames:\n{details}"
        );
    }
    drop(wd);
}

#[test]
fn on_stall_panic_is_swallowed_and_resumed_still_emits() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _lock = WATCHDOG_TEST_LOCK.lock();
    let (diags, _guard) = collect_runtime_diagnostics();
    let called = Arc::new(AtomicBool::new(false));
    let called_sink = Arc::clone(&called);
    let hook: super::OnStall = Arc::new(move |_| {
        called_sink.store(true, Ordering::Release);
        panic!("intentional on_stall panic");
    });

    let wd = StallWatchdog::start_with_hook(Duration::from_millis(15), Some(hook))
        .expect("watchdog starts");
    let turn = enter_window("main");
    let start = rune_core::time::now();
    while !called.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(called.load(Ordering::Acquire), "expected on_stall to run");
    drop(turn);
    assert!(
        wait_for_len(&diags, 2, Duration::from_secs(2)),
        "expected UiStalled and UiResumed after on_stall panic"
    );
    let list = diags.0.lock();
    assert_eq!(list[0].code(), DiagnosticCode::UiStalled);
    assert_eq!(list[1].code(), DiagnosticCode::UiResumed);
    drop(list);
    drop(wd);
}

#[test]
fn sample_target_skips_self_and_stale_turn() {
    let Some(target) = crate::watchdog_stack::SampleTarget::current() else {
        return;
    };
    assert!(target.sample_frames(|| true).is_empty(), "must never suspend calling thread");
    let target = Arc::new(target);
    let other = Arc::clone(&target);
    let frames = std::thread::spawn(move || other.sample_frames(|| false))
        .join()
        .expect("sampler thread joins");
    assert!(frames.is_empty(), "must return empty when still() is false");
}
