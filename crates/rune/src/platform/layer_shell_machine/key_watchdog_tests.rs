use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::Duration;

use super::{Effect, Event, InputPoll, InputSource, KeyWatchdog, ReleaseDiagnostic, State, step};
use crate::machine::Effects;
use crate::platform::layer_shell_machine::keyboard::{FocusEffect, FocusEvent, FocusState, step as step_focus};

#[test]
fn state_machine_waits_for_input_then_releases_then_syncs_focus_on_resume() {
    let mut state = State::default();
    assert_eq!(state, State::Disarmed);

    assert_eq!(step(&mut state, Event::Arm { turn: 3 }), Effects::one(Effect::NotifyWatchdog));
    assert_eq!(state, State::Monitoring { turn: 3 });

    // Input arriving after the loop already turned refreshes Monitoring without timing.
    assert_eq!(step(&mut state, Event::InputReadable { turn: 4 }), Effects::none());
    assert_eq!(state, State::Monitoring { turn: 4 });

    // Input arriving with no turn progress enters Timing.
    assert_eq!(step(&mut state, Event::InputReadable { turn: 4 }), Effects::none());
    assert_eq!(state, State::Timing { turn: 4 });

    // Full stall timeout with unread input, no progress, and no secure focus releases once.
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 4,
                timed_out: true,
                input_readable: true,
                secure_focus: false,
            },
        ),
        Effects::one(Effect::ReleaseExclusive)
    );
    assert_eq!(state, State::Released);

    // Further timeouts while Released do nothing (released once).
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 4,
                timed_out: true,
                input_readable: true,
                secure_focus: false,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, State::Released);

    // Resuming turn acknowledges release once and requests focus sync.
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::one(Effect::SyncFocusReleased));
    assert_eq!(state, State::Disarmed);
    assert_eq!(step(&mut state, Event::AcknowledgeRelease), Effects::none());
}

#[test]
fn state_machine_timing_recovers_on_turn_drained_socket_or_secure_focus() {
    // 1. Loop turned during the stall window -> Monitoring with new turn.
    let mut state = State::Timing { turn: 7 };
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 8,
                timed_out: true,
                input_readable: true,
                secure_focus: false,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, State::Monitoring { turn: 8 });

    // 2. Socket is no longer readable when the timer expires -> Monitoring, no release.
    let mut state = State::Timing { turn: 7 };
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 7,
                timed_out: true,
                input_readable: false,
                secure_focus: false,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, State::Monitoring { turn: 7 });

    // 3. Secure field holds focus -> stays Monitoring and never releases.
    let mut state = State::Timing { turn: 7 };
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 7,
                timed_out: true,
                input_readable: true,
                secure_focus: true,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, State::Monitoring { turn: 7 });

    // 4. Non-timeout wake keeps Timing.
    let mut state = State::Timing { turn: 7 };
    assert_eq!(
        step(
            &mut state,
            Event::WaitElapsed {
                turn: 7,
                timed_out: false,
                input_readable: true,
                secure_focus: false,
            },
        ),
        Effects::none()
    );
    assert_eq!(state, State::Timing { turn: 7 });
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
        State::Timing { turn: 1 },
        State::Released,
    ] {
        let mut state = initial;
        assert_eq!(step(&mut state, Event::Stop), Effects::one(Effect::NotifyWatchdog));
        assert_eq!(state, State::Stopped);
        assert_eq!(step(&mut state, Event::Arm { turn: 2 }), Effects::none());
        assert_eq!(step(&mut state, Event::InputReadable { turn: 2 }), Effects::none());
        assert_eq!(
            step(
                &mut state,
                Event::WaitElapsed {
                    turn: 2,
                    timed_out: true,
                    input_readable: true,
                    secure_focus: false,
                },
            ),
            Effects::none()
        );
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

const TEST_STALL: Duration = Duration::from_millis(60);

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

#[derive(Default)]
struct MockState {
    readable: bool,
    woken: bool,
    closed: bool,
}

struct MockInputSource {
    state: Mutex<MockState>,
    changed: Condvar,
}

impl MockInputSource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MockState::default()),
            changed: Condvar::new(),
        })
    }

    fn set_readable(&self, readable: bool) {
        let mut st = self.state.lock().unwrap();
        st.readable = readable;
        self.changed.notify_all();
    }

    fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.closed = true;
        self.changed.notify_all();
    }
}

impl InputSource for MockInputSource {
    fn clear_wake(&self) {
        self.state.lock().unwrap().woken = false;
    }

    fn wake(&self) {
        let mut st = self.state.lock().unwrap();
        st.woken = true;
        self.changed.notify_all();
    }

    fn wait_readable(&self) -> InputPoll {
        let mut st = self.state.lock().unwrap();
        while !st.readable && !st.woken && !st.closed {
            st = self.changed.wait(st).unwrap();
        }
        if st.woken {
            st.woken = false;
            InputPoll::Woken
        } else if st.closed {
            InputPoll::Closed
        } else {
            InputPoll::Readable
        }
    }

    fn is_readable_now(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.readable && !st.closed
    }
}

#[test]
fn idle_exclusive_watchdog_wakes_neither_watchdog_nor_loop() {
    let input = MockInputSource::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_with_source(
        input,
        TEST_STALL,
        false,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        move || {
            r.notify();
            None
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    std::thread::sleep(TEST_STALL * 4);
    assert_eq!(watchdog.poll_returns(), 0, "idle exclusive watchdog must stay blocked without waking");
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "idle exclusive watchdog must never wake the event loop");
    assert_eq!(releases.count(), 0, "idle exclusive watchdog must never release keys");
    assert!(!watchdog.take_released());
}

#[test]
fn stalled_loop_with_unread_input_releases_once_disarms_and_flags_resume() {
    let input = MockInputSource::new();
    let wakes = ReleaseSignal::new();
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_with_source(
        input.clone(),
        TEST_STALL,
        false,
        Arc::new(move || {
            w.notify();
        }),
        move || {
            r.notify();
            None
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    input.set_readable(true);
    assert!(
        releases.wait_for(1, TEST_STALL * 10),
        "stalled loop with unread input should release exclusive keys after stall timeout"
    );
    // Woke the loop once after release (outside the watchdog mutex) so resume reconciles focus.
    assert!(
        wakes.wait_for(1, TEST_STALL * 10),
        "watchdog should wake loop once on release"
    );
    assert_eq!(wakes.count(), 1, "watchdog should wake loop once on release");

    // Watchdog stays disarmed after releasing once even while input remains readable.
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 1, "must release exactly once and disarm");

    // Resuming turn observes the watchdog-released flag once, then clears it.
    assert!(watchdog.is_released_pending(), "pending release flag should be set before resume");
    assert!(watchdog.take_released(), "first turn after stall must see released flag");
    assert!(!watchdog.is_released_pending(), "pending release flag should clear after acknowledge");
    assert!(!watchdog.take_released(), "released flag must be consumed once");

    // Re-arming protects a subsequent stall cleanly.
    watchdog.arm_with(|| {});
    assert!(
        releases.wait_for(2, TEST_STALL * 10),
        "re-armed watchdog should protect a subsequent stall"
    );
    assert_eq!(releases.count(), 2);
    assert!(watchdog.take_released());
}

#[test]
fn secure_focus_suppresses_stall_release_until_focus_leaves() {
    let input = MockInputSource::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_with_source(
        input.clone(),
        TEST_STALL,
        true,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        move || {
            r.notify();
            None
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    input.set_readable(true);

    // Stalled for more than three stall intervals with unread input while a secure field is focused.
    std::thread::sleep(TEST_STALL * 3 + Duration::from_millis(20));
    assert_eq!(releases.count(), 0, "secure field focus must prevent stall release");
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "no release wake while secure field is focused");
    assert!(!watchdog.is_released_pending());

    // Once focus leaves the secure field, a stalled loop releases exclusive keys as usual.
    watchdog.set_secure_focus(false);
    assert!(
        releases.wait_for(1, TEST_STALL * 10),
        "stall release must resume after focus leaves the secure field"
    );
    assert_eq!(releases.count(), 1);
    assert!(watchdog.take_released());
}

#[test]
fn healthy_turning_loop_never_releases_and_drained_input_does_not_false_release() {
    let input = MockInputSource::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_with_source(
        input.clone(),
        TEST_STALL,
        false,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        move || {
            r.notify();
            None
        },
    )
    .expect("spawn watchdog");

    watchdog.arm_with(|| {});
    input.set_readable(true);

    // Continuously turning loop with readable input must keep keys and never need loop wakes.
    let start = crate::time::now();
    let mut last = start;
    watchdog.record_turn();
    while start.elapsed() < TEST_STALL * 3 {
        if last.elapsed() >= TEST_STALL / 6 {
            watchdog.record_turn();
            last = crate::time::now();
        }
        std::thread::yield_now();
    }
    assert_eq!(releases.count(), 0, "actively turning loop must keep keys");
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "healthy turning loop should not be woken");

    // Socket drained before stall expires even without a subsequent turn must not false-release.
    input.set_readable(false);
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 0, "drained input must not trigger a false release");
    assert!(!watchdog.take_released());
}

#[test]
fn disarm_drop_and_closed_source_stop_cleanly_without_releasing() {
    let input = MockInputSource::new();
    let releases = ReleaseSignal::new();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_with_source(input.clone(), TEST_STALL, false, Arc::new(|| {}), move || {
        r.notify();
        None
    })
    .expect("spawn watchdog");

    // Arm with unread input, then disarm before stall elapses.
    watchdog.arm_with(|| {});
    input.set_readable(true);
    watchdog.disarm_with(|| {});
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 0, "disarmed watchdog must never release");
    assert!(!watchdog.take_released());

    // Arm then drop before stall elapses.
    watchdog.arm_with(|| {});
    drop(watchdog);
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases.count(), 0, "dropped watchdog must stop without releasing");

    // Closing the input source exits the watchdog thread cleanly without releasing.
    let input2 = MockInputSource::new();
    let releases2 = ReleaseSignal::new();
    let r2 = releases2.clone();
    let watchdog2 = KeyWatchdog::spawn_with_source(input2.clone(), TEST_STALL, false, Arc::new(|| {}), move || {
        r2.notify();
        None
    })
    .expect("spawn watchdog");
    watchdog2.arm_with(|| {});
    input2.close();
    std::thread::sleep(TEST_STALL * 2);
    assert_eq!(releases2.count(), 0, "closed connection must stop without releasing");
    drop(watchdog2);
}

#[test]
fn request_keys_and_drop_serialize_after_in_progress_release() {
    let input = MockInputSource::new();
    let entered_release = Arc::new(Barrier::new(2));
    let allow_release_finish = Arc::new(AtomicBool::new(false));
    let release_finished = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let entered = entered_release.clone();
    let finish_flag = allow_release_finish.clone();
    let done_flag = release_finished.clone();
    let log = events.clone();

    let watchdog = Arc::new(
        KeyWatchdog::spawn_with_source(
            input.clone(),
            Duration::from_millis(20),
            false,
            Arc::new(|| {}),
            move || {
                log.lock().unwrap().push("release_start");
                entered.wait();
                while !finish_flag.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                log.lock().unwrap().push("release_end");
                done_flag.store(true, Ordering::Release);
                None
            },
        )
        .expect("spawn watchdog"),
    );

    watchdog.arm_with(|| {});
    input.set_readable(true);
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

#[cfg(unix)]
#[test]
fn unix_fd_watchdog_stays_idle_without_bytes_and_releases_without_reading_socket() -> std::io::Result<()> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let (mut client, mut server) = UnixStream::pair()?;
    let wakes = ReleaseSignal::new();
    let releases = ReleaseSignal::new();

    let w = wakes.clone();
    let r = releases.clone();
    let watchdog = KeyWatchdog::spawn_fd(
        client.as_raw_fd(),
        TEST_STALL,
        false,
        Arc::new(move || {
            w.notify();
        }),
        move || {
            r.notify();
            None
        },
    )
    .expect("spawn fd watchdog");

    // 1. Idle socket: zero poll returns, zero loop wakes, zero releases over 3x stall.
    watchdog.arm_with(|| {});
    std::thread::sleep(TEST_STALL * 3);
    assert_eq!(watchdog.poll_returns(), 0, "idle fd watchdog must block in poll(2) with zero wakeups");
    assert_eq!(wakes.count(), 0);
    assert_eq!(releases.count(), 0);

    // 2. Writing a byte without reading it triggers release after stall, without consuming the byte.
    server.write_all(&[0x5a])?;
    assert!(
        releases.wait_for(1, TEST_STALL * 10),
        "unread bytes on fd must trigger stall release"
    );
    assert!(wakes.wait_for(1, TEST_STALL * 10), "watchdog should wake loop once on release");
    assert_eq!(wakes.count(), 1);

    let mut byte = [0u8; 1];
    client.read_exact(&mut byte)?;
    assert_eq!(byte, [0x5a], "watchdog must poll without reading from the connection fd");

    drop(watchdog);
    drop(server);
    Ok(())
}

#[test]
fn release_diagnostic_emits_after_dropping_watchdog_mutex() {
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};

    let input = MockInputSource::new();
    let wakes = ReleaseSignal::new();
    let wd_slot: Arc<std::sync::OnceLock<std::sync::Weak<KeyWatchdog>>> = Arc::new(std::sync::OnceLock::new());
    let seen = Arc::new(Mutex::new(Vec::new()));

    let slot_for_hook = Arc::clone(&wd_slot);
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if diag.window() != Some("wd-lock-order") {
            return;
        }
        // Calling `take_released` locks the watchdog mutex; succeeding here proves `emit` runs
        // strictly after the watchdog mutex is dropped.
        let released = slot_for_hook
            .get()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|wd| wd.take_released());
        sink.lock().unwrap().push((diag.clone(), released));
    });

    let w = wakes.clone();
    let watchdog = Arc::new(
        KeyWatchdog::spawn_with_source(
            input.clone(),
            TEST_STALL,
            false,
            Arc::new(move || w.notify()),
            move || {
                Some(ReleaseDiagnostic {
                    window: Some("wd-lock-order".into()),
                    message: "overlay event loop stalled; released keys".into(),
                })
            },
        )
        .expect("spawn watchdog"),
    );
    wd_slot.set(Arc::downgrade(&watchdog)).ok().expect("set watchdog weak ref");

    watchdog.arm_with(|| {});
    input.set_readable(true);
    assert!(wakes.wait_for(1, TEST_STALL * 10), "watchdog should wake after emitting diagnostic");

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0.subsystem(), DiagnosticSubsystem::Overlay);
    assert_eq!(list[0].0.severity(), DiagnosticSeverity::Error);
    assert_eq!(list[0].0.code(), DiagnosticCode::OverlayKeyboardWatchdogReleased);
    assert_eq!(list[0].0.window(), Some("wd-lock-order"));
    assert!(list[0].1, "take_released must acquire watchdog mutex without deadlocking");
}
