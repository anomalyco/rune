use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::Duration;

use super::{Effect, Event, KeyWatchdog, State, step};
use crate::machine::Effects;
use crate::platform::layer_shell_machine::keyboard::{FocusEffect, FocusEvent, FocusState, step as step_focus};

#[test]
fn state_machine_probes_then_releases_then_syncs_focus_on_resume() {
    let mut state = State::default();
    assert_eq!(state, State::Disarmed);

    assert_eq!(step(&mut state, Event::Arm { turn: 3 }), Effects::one(Effect::NotifyWatchdog));
    assert_eq!(state, State::Monitoring { turn: 3 });

    // Heartbeat progress refreshes monitoring without probing.
    assert_eq!(
        step(&mut state, Event::WaitElapsed { turn: 4, timed_out: true }),
        Effects::none()
    );
    assert_eq!(state, State::Monitoring { turn: 4 });

    // Half-interval timeout with no progress probes the event loop.
    assert_eq!(
        step(&mut state, Event::WaitElapsed { turn: 4, timed_out: true }),
        Effects::one(Effect::ProbeLoop)
    );
    assert_eq!(state, State::Probing { turn: 4 });

    // Full stall timeout with still no progress releases exclusive keys and disarms into Released.
    assert_eq!(
        step(&mut state, Event::WaitElapsed { turn: 4, timed_out: true }),
        Effects::one(Effect::ReleaseExclusive)
    );
    assert_eq!(state, State::Released);

    // Further timeouts while Released do nothing (released once).
    assert_eq!(
        step(&mut state, Event::WaitElapsed { turn: 4, timed_out: true }),
        Effects::none()
    );
    assert_eq!(state, State::Released);

    // Resuming turn acknowledges release once and requests focus sync.
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::one(Effect::SyncFocusReleased));
    assert_eq!(state, State::Disarmed);
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::none());
}

#[test]
fn state_machine_probe_turn_recovers_to_monitoring() {
    let mut state = State::Probing { turn: 7 };
    assert_eq!(
        step(&mut state, Event::WaitElapsed { turn: 8, timed_out: true }),
        Effects::none()
    );
    assert_eq!(state, State::Monitoring { turn: 8 });
}

#[test]
fn state_machine_rearm_or_disarm_clears_released_without_stale_blur() {
    let mut state = State::Released;
    assert_eq!(step(&mut state, Event::Arm { turn: 10 }), Effects::one(Effect::NotifyWatchdog));
    assert_eq!(state, State::Monitoring { turn: 10 });
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::none());

    state = State::Released;
    assert_eq!(step(&mut state, Event::Disarm), Effects::one(Effect::NotifyWatchdog));
    assert_eq!(state, State::Disarmed);
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::none());
}

#[test]
fn state_machine_stop_is_terminal_from_every_state() {
    for initial in [
        State::Disarmed,
        State::Monitoring { turn: 1 },
        State::Probing { turn: 1 },
        State::Released,
    ] {
        let mut state = initial;
        assert_eq!(step(&mut state, Event::Stop), Effects::one(Effect::NotifyWatchdog));
        assert_eq!(state, State::Stopped);
        assert_eq!(step(&mut state, Event::Arm { turn: 2 }), Effects::none());
        assert_eq!(step(&mut state, Event::WaitElapsed { turn: 2, timed_out: true }), Effects::none());
        assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::none());
        assert_eq!(state, State::Stopped);
    }
}

#[test]
fn watchdog_release_reconciles_keyboard_focus_with_and_without_compositor_leave() {
    // Compositor emits no wl_keyboard.leave: watchdog release still blurs on resume,
    // a late leave does not double-blur, and a later request_keys refocuses cleanly.
    let mut watchdog_state = State::Released;
    let mut focus = FocusState::Focused;
    assert_eq!(
        step(&mut watchdog_state, Event::AcknowledgeRelease),
        Effects::one(Effect::SyncFocusReleased)
    );
    assert_eq!(step_focus(&mut focus, FocusEvent::Released), Effects::one(FocusEffect::Focus(false)));
    assert_eq!(focus, FocusState::Released);
    assert_eq!(step_focus(&mut focus, FocusEvent::LeaveOurs), Effects::none());
    assert_eq!(focus, FocusState::Unfocused);

    // Without any late leave, requesting keys again from FocusState::Released refocuses immediately.
    let mut focus_no_leave = FocusState::Focused;
    assert_eq!(
        step_focus(&mut focus_no_leave, FocusEvent::Released),
        Effects::one(FocusEffect::Focus(false))
    );
    assert_eq!(
        step_focus(&mut focus_no_leave, FocusEvent::Requested),
        Effects::one(FocusEffect::Focus(true))
    );
    assert_eq!(focus_no_leave, FocusState::Focused);

    // Compositor already delivered wl_keyboard.leave before watchdog release is acknowledged:
    // stepping Released on Unfocused emits no duplicate blur.
    let mut focus_left = FocusState::Focused;
    assert_eq!(step_focus(&mut focus_left, FocusEvent::LeaveOurs), Effects::one(FocusEffect::Focus(false)));
    assert_eq!(focus_left, FocusState::Unfocused);
    assert_eq!(step_focus(&mut focus_left, FocusEvent::Released), Effects::none());
}

const TEST_STALL: Duration = Duration::from_millis(80);

struct ReleaseSignal {
    count: Mutex<usize>,
    changed: Condvar,
}

impl ReleaseSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self { count: Mutex::new(0), changed: Condvar::new() })
    }

    fn notify(&self) {
        let mut count = self.count.lock().unwrap();
        *count += 1;
        self.changed.notify_all();
    }

    fn count(&self) -> usize {
        *self.count.lock().unwrap()
    }

    fn wait_for(&self, target: usize, timeout: Duration) -> bool {
        let guard = self.count.lock().unwrap();
        let (guard, _) = self.changed.wait_timeout_while(guard, timeout, |c| *c < target).unwrap();
        *guard >= target
    }
}

#[test]
fn stalled_loop_probes_then_releases_once_disarms_and_flags_resume() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn(
        TEST_STALL,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        move || {
            r.notify();
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    assert!(
        releases.wait_for(1, TEST_STALL * 10),
        "stalled loop should release exclusive keys after stall timeout"
    );
    // Probe fired before release.
    assert!(wakes.load(Ordering::Relaxed) >= 1, "watchdog should wake idle loop before releasing");

    // Watchdog stays disarmed after releasing once.
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 1, "must release exactly once and disarm");

    // Resuming turn observes the watchdog-released flag once, then clears it.
    assert!(watchdog.is_released_pending(), "pending release flag should be set before resume");
    assert!(watchdog.take_released(), "first turn after stall must see released flag");
    assert!(!watchdog.is_released_pending(), "pending release flag should clear after acknowledge");
    assert!(!watchdog.take_released(), "released flag must be consumed once");

    // Re-arming arms a fresh stall cycle cleanly.
    watchdog.arm_with(|| {});
    assert!(
        releases.wait_for(2, TEST_STALL * 10),
        "re-armed watchdog should protect a subsequent stall"
    );
    assert_eq!(releases.count(), 2);
    assert!(watchdog.take_released());
}

#[test]
fn healthy_turning_loop_never_releases() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn(
        TEST_STALL,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        move || {
            r.notify();
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    // Turn every sixth of the stall for four stall intervals, both by the clock, yielding while
    // waiting: a sleep of a sixth of the stall can return after more than half of it where the OS
    // coalesces timers (macOS for a process not in front), which is a real stall the watchdog
    // rightly probes.
    let start = crate::time::now();
    let mut last = start;
    watchdog.record_turn();
    while start.elapsed() < TEST_STALL * 4 {
        if last.elapsed() >= TEST_STALL / 6 {
            watchdog.record_turn();
            last = crate::time::now();
        }
        std::thread::yield_now();
    }
    assert_eq!(releases.count(), 0, "actively turning loop must keep keys");
    assert!(!watchdog.take_released());
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "actively turning loop should not even need probing");
}

#[test]
fn idle_loop_woken_by_heartbeat_probe_keeps_keys() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();
    let slot: Arc<Mutex<Option<Arc<KeyWatchdog>>>> = Arc::new(Mutex::new(None));

    let w = wakes.clone();
    let r = releases.clone();
    let slot_bg = slot.clone();
    let watchdog = Arc::new(
        KeyWatchdog::spawn(
            TEST_STALL,
            Arc::new(move || {
                w.fetch_add(1, Ordering::Relaxed);
                // Simulate a healthy idle event loop waking up and turning once.
                if let Some(wd) = slot_bg.lock().unwrap().as_ref() {
                    wd.record_turn();
                }
            }),
            move || {
                r.notify();
            },
        )
        .expect("spawn watchdog"),
    );
    *slot.lock().unwrap() = Some(watchdog.clone());

    watchdog.arm_with(|| {});
    std::thread::sleep(TEST_STALL * 4);
    assert!(wakes.load(Ordering::Relaxed) >= 1, "idle loop should be woken by heartbeat probe");
    assert_eq!(releases.count(), 0, "idle loop that turns when woken must keep keys");
    assert!(!watchdog.take_released());

    *slot.lock().unwrap() = None;
}

#[test]
fn disarm_and_drop_stop_cleanly_without_releasing() {
    let releases = ReleaseSignal::new();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn(TEST_STALL, Arc::new(|| {}), move || r.notify())
        .expect("spawn watchdog");

    // Arm then immediately disarm before stall elapses.
    watchdog.arm_with(|| {});
    watchdog.disarm_with(|| {});
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 0, "disarmed watchdog must never release");
    assert!(!watchdog.take_released());

    // Arm then drop before stall elapses.
    watchdog.arm_with(|| {});
    drop(watchdog);
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 0, "dropped watchdog must stop without releasing");
}

#[test]
fn request_keys_and_drop_serialize_after_in_progress_release() {
    let entered_release = Arc::new(Barrier::new(2));
    let allow_release_finish = Arc::new(AtomicBool::new(false));
    let release_finished = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let entered = entered_release.clone();
    let finish_flag = allow_release_finish.clone();
    let done_flag = release_finished.clone();
    let log = events.clone();

    let watchdog = Arc::new(
        KeyWatchdog::spawn(
            Duration::from_millis(20),
            Arc::new(|| {}),
            move || {
                log.lock().unwrap().push("release_start");
                entered.wait();
                while !finish_flag.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                log.lock().unwrap().push("release_end");
                done_flag.store(true, Ordering::Release);
            },
        )
        .expect("spawn watchdog"),
    );

    watchdog.arm_with(|| {});
    // Wait until the watchdog thread is inside `release()` holding the watchdog mutex.
    entered_release.wait();

    // Start a fresh `arm_with` on another thread; it must block until `release()` finishes.
    let wd_arm = watchdog.clone();
    let log_arm = events.clone();
    let done_check = release_finished.clone();
    let armer = std::thread::spawn(move || {
        wd_arm.arm_with(|| {
            assert!(
                done_check.load(Ordering::Acquire),
                "request_keys must not run before an in-progress watchdog release finishes"
            );
            log_arm.lock().unwrap().push("rearm");
        });
    });

    std::thread::sleep(Duration::from_millis(15));
    allow_release_finish.store(true, Ordering::Release);
    armer.join().unwrap();

    // Because re-arming succeeded after release, `take_released` must be cleared.
    assert!(!watchdog.take_released(), "re-arming after release must clear pending blur flag");
    assert_eq!(*events.lock().unwrap(), vec!["release_start", "release_end", "rearm"]);

    // Dropping the watchdog disarms/joins cleanly without another release.
    let watchdog = Arc::try_unwrap(watchdog).ok().expect("sole owner");
    watchdog.disarm_with(|| {});
    drop(watchdog);
}
