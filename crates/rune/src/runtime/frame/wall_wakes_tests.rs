use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::time::{SystemTime, UNIX_EPOCH};
use crate::{App, AppSpec, ClockChangeKind, Cx, El, Env, Runtime, WakeKey, el, memo, text};

#[cfg(target_pointer_width = "64")]
#[test]
fn el_and_node_64bit_sizes_remain_untouched() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El 64-bit size must remain 160 B");
    assert_eq!(
        std::mem::size_of::<crate::runtime::Node>(),
        144,
        "Node 64-bit size must remain 144 B",
    );
}

#[test]
fn tx_wall_clock_deadline_fires_on_time_without_leaking() {
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let target = base + Duration::from_secs(60);

    struct State {
        target: SystemTime,
        armed: bool,
        fires: u32,
        seen_wall: Option<SystemTime>,
    }

    let mut rt = Runtime::new(
        State { target, armed: false, fires: 0, seen_wall: None },
        |_, _| el(),
        (100.0, 40.0),
        Env::default(),
    );
    rt.set_wall_time(base);
    rt.poll = Some(|s, _clock, tx| {
        if !s.armed {
            s.armed = true;
            tx.wake_at_wall_time(s.target);
            return false;
        }
        if tx.wall_time() >= s.target {
            s.fires += 1;
            s.seen_wall = Some(tx.wall_time());
            return true;
        }
        false
    });

    rt.frame(0.0);
    assert_eq!(rt.state.fires, 0);
    assert_eq!(rt.wake_deadline(), Some(60.0));
    assert_eq!(rt.next_wake(), Some(Duration::from_secs(60)));

    rt.frame(30.0);
    assert_eq!(rt.state.fires, 0);
    assert_eq!(rt.wake_deadline(), Some(60.0));

    rt.frame(30.0);
    assert_eq!(rt.state.fires, 1);
    assert_eq!(rt.state.seen_wall, Some(target));
    assert_eq!(rt.wake_deadline(), None, "fired wall-clock deadline must not leak");
    assert!(!rt.core().frame.has_wall_wakes());
    assert!(rt.core().frame.wake_deadlines().is_empty());
}

#[test]
fn tx_wall_clock_deadline_reevaluates_immediately_on_clock_jump_without_stale_timers() {
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let target = base + Duration::from_secs(60);

    struct State {
        target: SystemTime,
        armed: bool,
        fires: u32,
        changes: Vec<ClockChangeKind>,
    }

    let mut rt = Runtime::new(
        State { target, armed: false, fires: 0, changes: Vec::new() },
        |_, _| el(),
        (100.0, 40.0),
        Env::default(),
    );
    rt.set_wall_time(base);
    rt.on_clock_change(|s, kind, _tx| {
        s.changes.push(kind);
    });
    rt.poll = Some(|s, _clock, tx| {
        if !s.armed {
            s.armed = true;
            tx.wake_at_wall_time(s.target);
            return false;
        }
        if tx.wall_time() >= s.target {
            s.fires += 1;
            return true;
        }
        false
    });

    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(60.0));
    assert_eq!(rt.state.fires, 0);

    // Simulate system sleep / forward NTP jump past `target` without advancing logical clock.
    rt.advance_wall_time(Duration::from_secs(120));
    rt.notify_clock_change(ClockChangeKind::SystemClockAdjusted);

    assert_eq!(rt.state.changes, [ClockChangeKind::SystemClockAdjusted]);
    assert_eq!(rt.clock_generation(), 1);
    assert_eq!(
        rt.wake_deadline(),
        Some(0.0),
        "wall-clock deadline must re-evaluate to immediate wake after clock advances past it",
    );
    assert_eq!(rt.next_wake(), Some(Duration::ZERO));

    rt.frame(0.0);
    assert_eq!(rt.state.fires, 1, "deadline must fire immediately on the wake frame");
    assert_eq!(rt.wake_deadline(), None, "no stale monotonic or wall timer may remain");
    assert!(!rt.core().frame.has_wall_wakes());
    assert!(rt.core().frame.wake_deadlines().is_empty());
}

#[test]
fn tx_wall_clock_deadline_steps_back_without_firing_early() {
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let target = base + Duration::from_secs(60);

    struct State {
        target: SystemTime,
        armed: bool,
        fires: u32,
    }

    let mut rt = Runtime::new(
        State { target, armed: false, fires: 0 },
        |_, _| el(),
        (100.0, 40.0),
        Env::default(),
    );
    rt.set_wall_time(base);
    rt.poll = Some(|s, _clock, tx| {
        if !s.armed {
            s.armed = true;
            tx.wake_at_wall_time(s.target);
            return false;
        }
        if tx.wall_time() >= s.target {
            s.fires += 1;
            return true;
        }
        false
    });

    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(60.0));

    // Step wall clock backwards by 5 minutes; remaining wait becomes 360 s.
    rt.set_wall_time(base - Duration::from_secs(300));
    rt.notify_clock_change(ClockChangeKind::SystemClockAdjusted);
    assert_eq!(rt.wake_deadline(), Some(360.0));

    // Advancing 60 s must NOT fire early at the old monotonic projection.
    rt.frame(60.0);
    assert_eq!(rt.state.fires, 0);
    assert_eq!(rt.wake_deadline(), Some(360.0));

    // Advancing the remaining 300 s reaches `target` and fires once.
    rt.frame(300.0);
    assert_eq!(rt.state.fires, 1);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn keyed_wall_clock_wakes_replace_monotonic_and_cancel_cleanly() {
    const KEY: WakeKey = WakeKey::new(42);
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let base_ms = 1_768_435_200_000_i64;

    let mut rt = Runtime::new(0u32, |_, _| el(), (100.0, 40.0), Env::default());
    rt.set_wall_time(base);
    rt.frame(0.0);

    // Arm monotonic wake at 10 s under KEY.
    rt.update(|_, tx| tx.wake_at_key(KEY, 10.0));
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(10.0));

    // Replacing KEY with a wall-clock wake at +40 s removes the stale 10 s monotonic entry.
    rt.update(|_, tx| tx.wake_at_wall_time_key(KEY, base + Duration::from_secs(40)));
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(40.0));
    assert!(rt.core().frame.keyed_wakes().is_empty());

    // Replacing KEY via unix_ms moves the deadline to +25 s.
    rt.update(|_, tx| tx.wake_at_unix_key(KEY, base_ms + 25_000));
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(25.0));

    // Cancelling KEY clears the wall-clock deadline completely.
    rt.update(|_, tx| tx.cancel_wake(KEY));
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None);
    assert!(!rt.core().frame.has_wall_wakes());
}

#[test]
fn cx_wake_at_wall_time_rebuilds_view_and_memo_on_boundary_and_clears_on_unmount() {
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let minute1 = base + Duration::from_secs(60);
    let minute2 = base + Duration::from_secs(120);

    struct State {
        show_clock: bool,
        unrelated: u32,
        minute1: SystemTime,
        minute2: SystemTime,
        memo_builds: Rc<Cell<u32>>,
        seen_wall: Rc<Cell<i64>>,
    }

    let memo_builds = Rc::new(Cell::new(0));
    let seen_wall = Rc::new(Cell::new(0));

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if !s.show_clock {
            return text(format!("off:{}", s.unrelated));
        }
        memo("wall-clock", 0u8, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let now = cx.wall_time();
            s.seen_wall.set(cx.unix_ms());
            let next = if now < s.minute1 { s.minute1 } else { s.minute2 };
            cx.wake_at_wall_time(next);
            text(format!("now:{}", cx.unix_ms()))
        })
    }

    let mut rt = Runtime::new(
        State {
            show_clock: true,
            unrelated: 0,
            minute1,
            minute2,
            memo_builds: Rc::clone(&memo_builds),
            seen_wall: Rc::clone(&seen_wall),
        },
        view,
        (200.0, 60.0),
        Env::default(),
    );
    rt.set_wall_time(base);

    // Frame 0 builds the memo and arms `minute1` (+60 s) with zero `poll` hook.
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert_eq!(rt.wake_deadline(), Some(60.0));

    // Unrelated state change at +20 s reuses the memo AND preserves the +60 s wall wake!
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(20.0);
    assert_eq!(memo_builds.get(), 1, "memo stays cached before wall deadline");
    assert_eq!(rt.wake_deadline(), Some(60.0), "reused memo replays Cx::wake_at_wall_time");

    // Reaching +60 s automatically invalidates the memo and rebuilds with `minute2` (+120 s).
    rt.frame(40.0);
    assert_eq!(memo_builds.get(), 2, "memo rebuilds at wall-clock boundary");
    assert_eq!(seen_wall.get(), 1_768_435_260_000);
    assert_eq!(rt.wake_deadline(), Some(120.0));

    // Unmounting the clock clears the view's wall-clock wake automatically.
    rt.update(|s, _| s.show_clock = false);
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None, "unmounted view clears Cx::wake_at_wall_time");
    assert!(!rt.core().frame.has_wall_wakes());
}

#[test]
fn notify_clock_change_bumps_generation_invalidates_memos_and_invokes_app_hook() {
    #[derive(Default)]
    struct State {
        changes: Vec<ClockChangeKind>,
        seen_gens: std::cell::RefCell<Vec<u64>>,
    }

    let spec = AppSpec::new(
        "clock-gen",
        (200.0, 80.0),
        State::default,
        |s: &State, cx: &mut Cx<State>| {
            memo("clock-gen-memo", 0u8, || {
                let g = cx.clock_generation();
                s.seen_gens.borrow_mut().push(g);
                text(format!("gen:{g}"))
            })
        },
    );
    let mut rt = App::new(spec)
        .on_clock_change(|s, kind, _tx| s.changes.push(kind))
        .headless_runtime((200.0, 80.0), Env::default());

    rt.frame(0.0);
    assert_eq!(rt.clock_generation(), 0);
    assert_eq!(*rt.state.seen_gens.borrow(), [0]);

    for (idx, kind) in [
        ClockChangeKind::TimeZoneChanged,
        ClockChangeKind::SignificantTimeChange,
        ClockChangeKind::SystemClockAdjusted,
    ]
    .into_iter()
    .enumerate()
    {
        rt.notify_clock_change(kind);
        assert_eq!(rt.clock_generation(), (idx as u64) + 1);
        assert!(rt.needs_commit());
        rt.frame(0.0);
    }

    assert_eq!(
        rt.state.changes,
        [
            ClockChangeKind::TimeZoneChanged,
            ClockChangeKind::SignificantTimeChange,
            ClockChangeKind::SystemClockAdjusted,
        ],
    );
    assert_eq!(*rt.state.seen_gens.borrow(), [0, 1, 2, 3]);
}