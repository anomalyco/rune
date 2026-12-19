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

    let list = events.0.lock();
    assert_eq!(list.len(), 2, "expected UiResumed immediately on unblock: {list:?}");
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
        assert_eq!(events.0.lock().len(), episode * 2 + 2);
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
