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
        136,
        "Node 64-bit size must remain 136 B",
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
#[test]
fn wants_clock_watch_is_false_by_default_and_tracks_on_clock_change_entry_points() {
    use crate::app::shared_runtime::shared_runtime_for_spec;
    use crate::runtime::SharedState;
    use crate::SharedWindowSpec;

    // Plain Runtime starts with clock watch off and stays off after committing a plain view.
    let mut rt = Runtime::new(0u32, |_, _| el().size(40.0, 20.0), (120.0, 60.0), Env::default());
    assert!(!rt.core().wants_clock_watch());
    rt.frame(0.0);
    assert!(!rt.core().wants_clock_watch());

    // Runtime::on_clock_change / set_on_clock_change toggle wants_clock_watch.
    rt.on_clock_change(|_, _, _| {});
    assert!(rt.core().wants_clock_watch());
    rt.set_on_clock_change(None);
    assert!(!rt.core().wants_clock_watch());
    rt.set_on_clock_change(Some(|_, _, _| {}));
    assert!(rt.core().wants_clock_watch());
    rt.set_on_clock_change(None);
    assert!(!rt.core().wants_clock_watch());

    // AppConfig (App::on_clock_change) defaults false and flips true when installed.
    let plain_spec = AppSpec::new("plain", (120.0, 60.0), || 0u32, |_, _| el().size(20.0, 20.0));
    let mut plain_rt = App::new(plain_spec).headless_runtime((120.0, 60.0), Env::default());
    assert!(!plain_rt.core().wants_clock_watch());
    plain_rt.frame(0.0);
    assert!(!plain_rt.core().wants_clock_watch());

    let hooked_spec = AppSpec::new("hooked", (120.0, 60.0), || 0u32, |_, _| el().size(20.0, 20.0));
    let hooked_rt = App::new(hooked_spec)
        .on_clock_change(|_, _, _| {})
        .headless_runtime((120.0, 60.0), Env::default());
    assert!(hooked_rt.core().wants_clock_watch());

    // SharedWindowSpec defaults false and flips true when on_clock_change is installed.
    let shared = SharedState::new(0u32);
    let plain_shared =
        SharedWindowSpec::new("plain-shared", "Plain", (80.0, 60.0), |_: &u32, _: &mut Cx<u32>| el());
    let plain_shared_rt = shared_runtime_for_spec(
        &plain_shared,
        Rc::clone(&shared),
        (80.0, 60.0),
        Env::default(),
        std::sync::Arc::new(|| {}),
        None,
        true,
    );
    assert!(!plain_shared_rt.core().wants_clock_watch());

    let hooked_shared = SharedWindowSpec::new(
        "hooked-shared",
        "Hooked",
        (80.0, 60.0),
        |_: &u32, _: &mut Cx<u32>| el(),
    )
    .on_clock_change(|_, _, _| {});
    let hooked_shared_rt = shared_runtime_for_spec(
        &hooked_shared,
        shared,
        (80.0, 60.0),
        Env::default(),
        std::sync::Arc::new(|| {}),
        None,
        true,
    );
    assert!(hooked_shared_rt.core().wants_clock_watch());
}

#[test]
fn wants_clock_watch_tracks_cx_clock_generation_across_memo_relayout_retained_and_remount() {
    use std::borrow::Cow;
    use crate::{GrowthSpec, RetainedRegion, ScrollSpec, col, row};

    // 1. Direct view read + memo reuse + resize-only Relayout + unmount.
    struct MemoState {
        mode: u8, // 0 = none, 1 = direct, 2 = memo
        unrelated: u32,
        views: Cell<u32>,
        memo_builds: Rc<Cell<u32>>,
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        MemoState {
            mode: 0,
            unrelated: 0,
            views: Cell::new(0),
            memo_builds: Rc::clone(&memo_builds),
        },
        |s: &MemoState, cx: &mut Cx<MemoState>| {
            s.views.set(s.views.get() + 1);
            match s.mode {
                0 => text(format!("off:{}", s.unrelated)).key("body").transition(crate::Transition::none()),
                1 => text(format!("direct:{}:{}", cx.clock_generation(), s.unrelated)).key("body").transition(crate::Transition::none()),
                _ => col()
                    .w_full()
                    .h_full()
                    .child(text(format!("u:{}", s.unrelated)).key("u"))
                    .child(memo("clock-memo", 0u8, || {
                        s.memo_builds.set(s.memo_builds.get() + 1);
                        text(format!("gen:{}", cx.clock_generation()))
                    })),
            }
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert!(!rt.core().wants_clock_watch());

    // Direct read enables clock watch; clearing it turns it back off.
    rt.update(|s, _| s.mode = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().wants_clock_watch());

    rt.update(|s, _| s.mode = 0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().wants_clock_watch());

    // Memo read enables clock watch and survives memo reuse across an unrelated state change.
    rt.update(|s, _| s.mode = 2);
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), 1);
    assert!(rt.core().wants_clock_watch());

    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), 1, "memo must be reused on unrelated state change");
    assert!(
        rt.core().wants_clock_watch(),
        "reused memo must replay Read::ClockGeneration to preserve wants_clock_watch",
    );

    // Resize-only Relayout preserves clock_generation_read without re-running view.
    let views_before = rt.state.views.get();
    let relayouts_before = rt.stats.relayouts;
    rt.set_viewport((240.0, 96.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), views_before, "resize must take Relayout");
    assert_eq!(rt.stats.relayouts, relayouts_before + 1);
    assert!(rt.core().wants_clock_watch(), "Relayout must preserve clock_generation_read");

    // Unmounting the memo clears wants_clock_watch.
    rt.update(|s, _| s.mode = 0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().wants_clock_watch());

    // 2. RetainedRegion initial build and CommitKind::Retained splice preserve/latch clock_generation_read.
    struct RetainedState {
        region: RetainedRegion,
        read_clock: bool,
        phase: u32,
        views: Cell<u32>,
        panel_builds: Cell<u32>,
    }

    let mut ret_rt = Runtime::new(
        RetainedState {
            region: RetainedRegion::new(),
            read_clock: false,
            phase: 0,
            views: Cell::new(0),
            panel_builds: Cell::new(0),
        },
        |s: &RetainedState, _cx: &mut Cx<RetainedState>| {
            s.views.set(s.views.get() + 1);
            let panel = s
                .region
                .view("panel", |s: &RetainedState, cx: &mut Cx<RetainedState>| {
                    s.panel_builds.set(s.panel_builds.get() + 1);
                    let label = if s.read_clock {
                        format!("p{}-g{}", s.phase, cx.clock_generation())
                    } else {
                        format!("p{}", s.phase)
                    };
                    el().key("panel-body").w_full().h_full().child(text(label).key("lbl"))
                })
                .size(160.0, 40.0);
            col().key("root").w_full().h_full().child(panel)
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    ret_rt.frame(0.0);
    assert!(!ret_rt.core().wants_clock_watch());

    // Retained splice flips read_clock on inside the region without rebuilding the outer view.
    ret_rt.update_retained(|s, tx| {
        s.read_clock = true;
        s.phase = 1;
        tx.instant();
        s.region.invalidate();
    });
    ret_rt.frame(1.0 / 60.0);
    assert_eq!(ret_rt.state.views.get(), 1, "retained splice must not re-run outer view");
    assert_eq!(ret_rt.state.panel_builds.get(), 2);
    assert_eq!(ret_rt.retained_stats().splices, 1);
    assert!(
        ret_rt.core().wants_clock_watch(),
        "RetainedRegion splice reading Cx::clock_generation must latch wants_clock_watch",
    );

    // 3. Virtual list CommitKind::Remount preserves clock_generation_read.
    struct RemountState {
        views: Cell<u32>,
    }

    let mut remount_rt = Runtime::new(
        RemountState { views: Cell::new(0) },
        |s: &RemountState, cx: &mut Cx<RemountState>| {
            s.views.set(s.views.get() + 1);
            col()
                .w_full()
                .h_full()
                .child(memo("hdr-clock", 0u8, || {
                    text(format!("g:{}", cx.clock_generation())).key("hdr")
                }))
                .child(
                    col()
                        .key("vp")
                        .w(200.0)
                        .h(160.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .key("rows")
                                .w(200.0)
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.5, 0.25)
                                .virtual_rows(
                                    100,
                                    24.0,
                                    |_: &RemountState, i| Cow::Owned(format!("r{i}")),
                                    |_: &RemountState, i| {
                                        row().w(200.0).h(24.0).child(text(format!("row-{i}")))
                                    },
                                ),
                        ),
                )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    remount_rt.frame(0.0);
    for _ in 0..80 {
        if !remount_rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(remount_rt.core().wants_clock_watch());

    let views0 = remount_rt.state.views.get();
    let rebuilds0 = remount_rt.stats.rebuilds;
    let remounts0 = remount_rt.stats.remounts;
    for _ in 0..8 {
        remount_rt.wheel(100.0, 100.0, -160.0);
        remount_rt.frame(1.0 / 60.0);
    }
    for _ in 0..80 {
        if !remount_rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(remount_rt.state.views.get(), views0, "scroll must not rebuild root view");
    assert_eq!(remount_rt.stats.rebuilds, rebuilds0);
    assert!(remount_rt.stats.remounts > remounts0, "scroll must take CommitKind::Remount");
    assert!(
        remount_rt.core().wants_clock_watch(),
        "CommitKind::Remount must preserve clock_generation_read",
    );
}

#[test]
fn wants_clock_watch_tracks_tx_and_cx_wall_wakes_and_clears_when_drained() {
    const KEY: WakeKey = WakeKey::new(77);
    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let base_ms = 1_768_435_200_000_i64;

    // 1. Tx unkeyed and keyed wall-clock wakes (`wake_at_wall_time*` / `wake_at_unix*`).
    let mut rt = Runtime::new(0u32, |_, _| el().size(40.0, 20.0), (100.0, 40.0), Env::default());
    rt.set_wall_time(base);
    rt.frame(0.0);
    assert!(!rt.core().wants_clock_watch());

    rt.update(|_, tx| tx.wake_at_wall_time(base + Duration::from_secs(30)));
    rt.frame(0.0);
    assert!(rt.core().wants_clock_watch());
    rt.frame(30.0);
    assert!(!rt.core().wants_clock_watch(), "fired Tx::wake_at_wall_time must clear watch");

    rt.update(|_, tx| tx.wake_at_unix(base_ms + 45_000));
    rt.frame(0.0);
    assert!(rt.core().wants_clock_watch());
    rt.frame(15.0);
    assert!(!rt.core().wants_clock_watch(), "fired Tx::wake_at_unix must clear watch");

    rt.update(|_, tx| tx.wake_at_wall_time_key(KEY, base + Duration::from_secs(120)));
    rt.frame(0.0);
    assert!(rt.core().wants_clock_watch());
    rt.update(|_, tx| tx.wake_at_unix_key(KEY, base_ms + 90_000));
    rt.frame(0.0);
    assert!(rt.core().wants_clock_watch());
    rt.update(|_, tx| tx.cancel_wake(KEY));
    rt.frame(0.0);
    assert!(!rt.core().wants_clock_watch(), "cancelled keyed wall wake must clear watch");

    // 2. Cx::wake_at_wall_time and Cx::wake_at_unix (including memo reuse + unmount).
    struct ViewWakeState {
        mode: u8, // 0 = none, 1 = wall_time, 2 = unix_ms
        unrelated: u32,
        target: SystemTime,
        target_ms: i64,
    }

    let mut cx_rt = Runtime::new(
        ViewWakeState {
            mode: 0,
            unrelated: 0,
            target: base + Duration::from_secs(60),
            target_ms: base_ms + 60_000,
        },
        |s: &ViewWakeState, cx: &mut Cx<ViewWakeState>| match s.mode {
            0 => text(format!("off:{}", s.unrelated)),
            1 => memo("cx-wall", 0u8, || {
                cx.wake_at_wall_time(s.target);
                text("wall")
            }),
            _ => memo("cx-unix", 0u8, || {
                cx.wake_at_unix(s.target_ms);
                text("unix")
            }),
        },
        (120.0, 40.0),
        Env::default(),
    );
    cx_rt.set_wall_time(base);
    cx_rt.frame(0.0);
    assert!(!cx_rt.core().wants_clock_watch());

    cx_rt.update(|s, _| s.mode = 1);
    cx_rt.frame(0.0);
    assert!(cx_rt.core().wants_clock_watch());

    // Memo reuse keeps Cx::wake_at_wall_time armed.
    cx_rt.update(|s, _| s.unrelated += 1);
    cx_rt.frame(10.0);
    assert!(cx_rt.core().wants_clock_watch());

    // Switching to Cx::wake_at_unix keeps it armed; unmounting clears it.
    cx_rt.update(|s, _| s.mode = 2);
    cx_rt.frame(0.0);
    assert!(cx_rt.core().wants_clock_watch());

    cx_rt.update(|s, _| s.mode = 0);
    cx_rt.frame(0.0);
    assert!(!cx_rt.core().wants_clock_watch(), "unmounting Cx wall wake must clear watch");
}
#[test]
fn retained_region_splice_latches_and_releases_clock_generation_and_wall_wakes() {
    use crate::{RetainedRegion, col};

    let base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);

    struct State {
        region_a: RetainedRegion,
        region_b: RetainedRegion,
        a_clock_gen: bool,
        a_wake: Option<SystemTime>,
        b_wake: Option<SystemTime>,
        phase: u32,
        views: Cell<u32>,
    }

    let mut rt = Runtime::new(
        State {
            region_a: RetainedRegion::new(),
            region_b: RetainedRegion::new(),
            a_clock_gen: false,
            a_wake: None,
            b_wake: None,
            phase: 0,
            views: Cell::new(0),
        },
        |s: &State, _cx: &mut Cx<State>| {
            s.views.set(s.views.get() + 1);
            let panel_a = s
                .region_a
                .view("panel-a", |s: &State, cx: &mut Cx<State>| {
                    let body = if s.a_clock_gen {
                        memo("ret-a-clock", 0u8, || {
                            text(format!("a-g{}", cx.clock_generation())).key("a-lbl")
                        })
                    } else {
                        text(format!("a-p{}", s.phase)).key("a-lbl")
                    };
                    if let Some(at) = s.a_wake {
                        cx.wake_at_wall_time(at);
                    }
                    el().key("panel-a-body").w_full().h_full().child(body)
                })
                .size(160.0, 40.0);
            let panel_b = s
                .region_b
                .view("panel-b", |s: &State, cx: &mut Cx<State>| {
                    if let Some(at) = s.b_wake {
                        cx.wake_at_wall_time(at);
                    }
                    el().key("panel-b-body")
                        .w_full()
                        .h_full()
                        .child(text(format!("b-p{}", s.phase)).key("b-lbl"))
                })
                .size(160.0, 40.0);
            col().key("root").w_full().h_full().child(panel_a).child(panel_b)
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_wall_time(base);

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(!rt.core().wants_clock_watch());
    assert_eq!(rt.wake_deadline(), None);

    // Retained-only splice enables `Cx::clock_generation()` inside a memo -> latches watch.
    rt.update_retained(|s, tx| {
        s.a_clock_gen = true;
        s.phase = 1;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "must take CommitKind::Retained");
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(rt.core().wants_clock_watch());

    // Retained-only splice removes the last `Cx::clock_generation()` reader -> releases watch immediately.
    rt.update_retained(|s, tx| {
        s.a_clock_gen = false;
        s.phase = 2;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "must stay on CommitKind::Retained");
    assert_eq!(rt.retained_stats().splices, 2);
    assert!(
        !rt.core().wants_clock_watch(),
        "removing last clock_generation reader in a retained region must release wants_clock_watch",
    );

    // Retained-only splices arm wall wakes in both regions; earliest wins (+30s).
    rt.update_retained(|s, tx| {
        s.a_wake = Some(base + Duration::from_secs(30));
        s.b_wake = Some(base + Duration::from_secs(60));
        s.phase = 3;
        tx.instant();
        s.region_a.invalidate();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.core().wants_clock_watch());
    assert_eq!(rt.wake_deadline(), Some(30.0));

    // Removing region A's wake falls back to region B's +60s wake without a full rebuild.
    rt.update_retained(|s, tx| {
        s.a_wake = None;
        s.phase = 4;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.core().wants_clock_watch());
    assert_eq!(rt.wake_deadline(), Some(60.0));

    // Removing region B's wake releases both wake_deadline and wants_clock_watch immediately.
    rt.update_retained(|s, tx| {
        s.b_wake = None;
        s.phase = 5;
        tx.instant();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "must never fall back to full rebuild");
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(rt.wake_deadline(), None);
    assert!(
        !rt.core().wants_clock_watch(),
        "removing last wall wake in a retained region must release wants_clock_watch immediately",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dormant_clock_generation_memo_invalidates_across_watcher_stop_gap_without_firing_hook() {
    struct State {
        show: bool,
        tz_offset_min: Rc<Cell<i32>>,
        memo_builds: Rc<Cell<u32>>,
        seen_labels: Rc<std::cell::RefCell<Vec<String>>>,
        hook_fires: u32,
    }

    let tz_offset_min = Rc::new(Cell::new(0));
    let memo_builds = Rc::new(Cell::new(0));
    let seen_labels = Rc::new(std::cell::RefCell::new(Vec::new()));

    let mut rt = Runtime::new(
        State {
            show: true,
            tz_offset_min: Rc::clone(&tz_offset_min),
            memo_builds: Rc::clone(&memo_builds),
            seen_labels: Rc::clone(&seen_labels),
            hook_fires: 0,
        },
        |s: &State, cx: &mut Cx<State>| {
            if !s.show {
                return text("hidden").key("hidden");
            }
            memo("tz-clock", 0u8, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                let _gen = cx.clock_generation();
                let label = format!("tz:{}", s.tz_offset_min.get());
                s.seen_labels.borrow_mut().push(label.clone());
                text(label).key("tz-label")
            })
        },
        (160.0, 40.0),
        Env::default(),
    );

    rt.on_clock_change(|s, _, _| s.hook_fires += 1);

    // Frame 0: memo builds and reads Cx::clock_generation() at gen 0, opting into clock watch.
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert_eq!(*seen_labels.borrow(), ["tz:0"]);
    assert!(rt.core().wants_clock_watch());
    assert_eq!(rt.clock_generation(), 0);

    // Frame 1: memo unmounts and hook is cleared; host no longer wants clock watch.
    rt.set_on_clock_change(None);
    rt.update(|s, _| s.show = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().wants_clock_watch());

    // Simulate ClockWatch stopping while dormant: quietly invalidates dormant clock memos once,
    // without dirtying the active view or firing any user on_clock_change callback.
    rt.core_mut().invalidate_dormant_clock_memos();
    assert_eq!(rt.clock_generation(), 1);
    assert!(!rt.needs_commit());
    assert_eq!(rt.state.hook_fires, 0);

    // Repeated stop-sync calls while dormant must not keep incrementing clock_generation.
    rt.core_mut().invalidate_dormant_clock_memos();
    assert_eq!(rt.clock_generation(), 1);

    // Simulate an unobserved system timezone change while monitoring was stopped.
    tz_offset_min.set(600);

    // Frame 2: view returns to the cached memo; it must invalidate and rebuild with fresh local
    // time rather than restoring the stale pre-gap "tz:0" entry.
    rt.update(|s, _| s.show = true);
    rt.frame(2.0 / 60.0);
    assert_eq!(
        memo_builds.get(),
        2,
        "dormant clock-dependent memo must rebuild after watcher stop/restart gap",
    );
    assert_eq!(*seen_labels.borrow(), ["tz:0", "tz:600"]);
    assert!(rt.core().wants_clock_watch());
    assert_eq!(rt.state.hook_fires, 0);
}