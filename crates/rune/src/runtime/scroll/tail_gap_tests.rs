use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::el::{col, el};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    TailGapIf,
    TailGap,
    FarFromBottomIf,
}

struct State {
    mode: Mode,
    margin: f32,
    content_h: f32,
    stick_bottom: bool,
    rebuild_on_report: bool,
    show_jump: bool,
    reports: Vec<bool>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            mode: Mode::TailGapIf,
            margin: 120.0,
            content_h: 2400.0,
            stick_bottom: true,
            rebuild_on_report: false,
            show_jump: false,
            reports: Vec::new(),
        }
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let spec = if s.stick_bottom { ScrollSpec::stick_bottom() } else { ScrollSpec::default() };
    let base = col().key("scroll").size(200.0, 800.0).scroll(spec).child(el().key("body").w_full().h(s.content_h));
    match s.mode {
        Mode::TailGapIf => base.on_scroll_tail_gap_if(s.margin, |st: &mut State, far| {
            st.reports.push(far);
            let changed = st.show_jump != far;
            st.show_jump = far;
            st.rebuild_on_report && changed
        }),
        Mode::TailGap => base.on_scroll_tail_gap(s.margin, |st: &mut State, far| {
            st.reports.push(far);
            st.show_jump = far;
        }),
        Mode::FarFromBottomIf => base.on_far_from_bottom_if(s.margin, None, |st: &mut State, far| {
            st.reports.push(far);
            let changed = st.show_jump != far;
            st.show_jump = far;
            st.rebuild_on_report && changed
        }),
    }
}

fn setup(state: State) -> Runtime<State> {
    let mut rt = Runtime::new(state, view, (200.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn scroll_above_bottom(rt: &mut Runtime<State>, gap: f32) {
    let max = (rt.state.content_h - 800.0).max(0.0);
    let target = (max - gap).max(0.0);
    rt.update_if(|_, tx| {
        tx.scroll_to_y("scroll", target);
        false
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn tail_gap_if_fires_below_viewport_height_without_rebuilding_when_false() {
    let mut rt = setup(State::default());
    assert_eq!(rt.state.reports, [false], "initial report arrives once at bottom");
    let commits_after_mount = rt.stats.commits;
    assert_eq!(commits_after_mount, 1, "initial false return causes zero extra view rebuilds");

    // 100 pt and exact boundary 120 pt remain false on an 800 pt viewport.
    scroll_above_bottom(&mut rt, 100.0);
    assert_eq!(rt.state.reports, [false]);
    scroll_above_bottom(&mut rt, 120.0);
    assert_eq!(rt.state.reports, [false], "comparison is strictly greater than margin");

    // 121 pt above bottom flips true even though 121 < 800 (viewport height).
    scroll_above_bottom(&mut rt, 121.0);
    assert_eq!(rt.state.reports, [false, true]);
    assert!(rt.state.show_jump);
    assert_eq!(rt.stats.commits, commits_after_mount, "returning false suppresses view rebuilds");

    // Resting frames emit neither callbacks nor commits.
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.reports, [false, true]);
    assert_eq!(rt.stats.commits, commits_after_mount);

    // Moving back within 120 pt flips false again.
    scroll_above_bottom(&mut rt, 80.0);
    assert_eq!(rt.state.reports, [false, true, false]);
    assert!(!rt.state.show_jump);
    assert_eq!(rt.stats.commits, commits_after_mount);
}

#[test]
fn far_from_bottom_if_keeps_viewport_height_clamp() {
    let mut rt = setup(State { mode: Mode::FarFromBottomIf, margin: 120.0, ..State::default() });
    assert_eq!(rt.state.reports, [false]);

    scroll_above_bottom(&mut rt, 150.0);
    assert_eq!(rt.state.reports, [false], "150 pt is still within the 800 pt viewport height");
    scroll_above_bottom(&mut rt, 700.0);
    assert_eq!(rt.state.reports, [false], "700 pt is still within the 800 pt viewport height");
    scroll_above_bottom(&mut rt, 850.0);
    assert_eq!(rt.state.reports, [false, true], "past 800 pt flips true");
}

#[test]
fn tail_gap_unconditional_rebuilds_only_on_transitions() {
    let mut rt = setup(State { mode: Mode::TailGap, margin: 100.0, ..State::default() });
    assert_eq!(rt.state.reports, [false]);
    let commits_at_rest = rt.stats.commits;

    scroll_above_bottom(&mut rt, 50.0);
    assert_eq!(rt.state.reports, [false]);
    assert_eq!(rt.stats.commits, commits_at_rest, "no transition means no rebuild");

    scroll_above_bottom(&mut rt, 150.0);
    assert_eq!(rt.state.reports, [false, true]);
    assert_eq!(rt.stats.commits, commits_at_rest + 1, "transition triggers one rebuild");

    scroll_above_bottom(&mut rt, 300.0);
    assert_eq!(rt.state.reports, [false, true]);
    assert_eq!(rt.stats.commits, commits_at_rest + 1, "staying past margin triggers no rebuild");

    scroll_above_bottom(&mut rt, 40.0);
    assert_eq!(rt.state.reports, [false, true, false]);
    assert_eq!(rt.stats.commits, commits_at_rest + 2);
}

#[test]
fn switching_basis_between_viewport_and_fixed_reevaluates_threshold() {
    let mut rt = setup(State { mode: Mode::FarFromBottomIf, margin: 120.0, rebuild_on_report: true, ..State::default() });
    scroll_above_bottom(&mut rt, 200.0);
    assert_eq!(rt.state.reports, [false], "viewport-clamped: 200 <= 800");

    // Switch to fixed 120 pt at the same scroll offset -> immediately flips true.
    rt.update(|s, _| s.mode = Mode::TailGapIf);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.reports, [false, true], "fixed: 200 > 120");

    // Raise fixed margin past 200 pt -> flips false again.
    rt.update(|s, _| s.margin = 250.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.reports, [false, true, false], "fixed: 200 <= 250");
}

#[test]
fn non_overflowing_and_clamped_margins_stay_false_until_scrolled_up() {
    for margin in [0.0, -25.0, f32::NAN] {
        let rt = setup(State { margin, content_h: 400.0, ..State::default() });
        assert_eq!(rt.state.reports, [false], "fitting content with margin {margin:?} is never far");
    }

    let mut rt = setup(State { margin: -10.0, content_h: 1200.0, ..State::default() });
    assert_eq!(rt.state.reports, [false], "at bottom with clamped 0 margin is false");
    scroll_above_bottom(&mut rt, 1.0);
    assert_eq!(rt.state.reports, [false, true], "1 pt above bottom exceeds clamped 0 margin");
}

#[test]
fn content_growth_past_fixed_margin_while_stationary_reports_true() {
    let mut rt = setup(State {
        margin: 120.0,
        content_h: 1600.0,
        stick_bottom: false,
        ..State::default()
    });
    // Scroll to the bottom (max = 800).
    scroll_above_bottom(&mut rt, 0.0);
    assert_eq!(rt.state.reports.last(), Some(&false));
    let before = rt.state.reports.len();

    // Grow content by 200 pt while unpinned offset stays at 800 -> tail gap becomes 200 > 120.
    rt.update(|s, tx| {
        s.content_h = 1800.0;
        tx.instant();
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(&rt.state.reports[before..], &[true]);
}

#[test]
fn slack_held_arms_deadline_wake_with_zero_idle_frames_and_virtual_instant_preserves_it() {
    #[derive(Default)]
    struct DockState {
        rows: usize,
        dock: f32,
    }
    fn dock_view(s: &DockState, _: &mut Cx<DockState>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth({
                let mut g = crate::el::GrowthSpec::default();
                g.spring = crate::Spring::new(0.08, 0.0);
                g.edge.mask_max = 0.0;
                g.edge.floor = 0.0;
                g
            })
            .virtual_rows(
                s.rows,
                48.0,
                |_: &DockState, i| std::borrow::Cow::Owned(format!("r{i}")),
                |_: &DockState, i| el().w_full().h(if i >= 30 { 12.0 } else { 48.0 }),
            );
        col()
            .size(320.0, 400.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("dock").w_full().h(s.dock))
    }

    let mut rt = crate::runtime::Runtime::new(
        DockState { rows: 30, dock: 120.0 },
        dock_view,
        (320.0, 400.0),
        crate::runtime::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..8 {
        if !rt.animating {
            break;
        }
        rt.frame(1.0 / 120.0);
    }

    // Shrink the dock by 84 pt on a fast 25 ms tween while a small 12 pt row grows in (~20 ms):
    // once both the dock resize and row growth land, ~72 pt of freed room sits in `SlackPhase::Held`
    // waiting out `SLACK_WAIT` (120 ms) with zero active scene/growth tracks.
    rt.update(|s, tx| {
        s.dock = 36.0;
        s.rows = 31;
        tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
    });
    let scroll_idx = rt.core().scroll_viewport("scroll").unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    let mut animating_at_hold = true;
    for _ in 0..48 {
        animating_at_hold = rt.frame(1.0 / 120.0);
        if !animating_at_hold {
            break;
        }
    }
    let held_h = rt.scroll.scrolls[&scroll_id].slack.height();
    assert!(
        held_h > 20.0 && matches!(rt.scroll.scrolls[&scroll_id].slack.phase, SlackPhase::Held { .. }),
        "expected >20 pt Held slack, got {:?}",
        rt.scroll.scrolls[&scroll_id].slack
    );
    assert!(
        !animating_at_hold && !rt.animating,
        "SlackPhase::Held must not keep continuous 120 Hz frames alive"
    );
    let wake = rt.wake_deadline().expect("SlackPhase::Held must arm a deadline wake");
    assert!(
        wake > rt.clock + 0.02 && wake <= rt.clock + SLACK_WAIT + 1e-4,
        "wake deadline {wake} should lie within (clock, clock + SLACK_WAIT] (clock={})",
        rt.clock
    );
    assert!(
        rt.paint.fast.or_init().idle_stamp.is_some(),
        "SlackPhase::Held wake must remain idle_paint_eligible"
    );
    assert!(!rt.frame(0.01));

    // Internal virtual-scroll `Commit::Instant` pass preserves active `Slack` instead of landing it.
    {
        let (core, mut app) = rt.split_mut();
        core.commit_virtual_scroll(
            &mut app,
            &crate::el::Tx { commit: crate::el::Commit::Instant, ..crate::el::Tx::default() },
        );
    }
    assert!(
        (rt.scroll.scrolls[&scroll_id].slack.height() - held_h).abs() < 0.5,
        "internal virtual-scroll instant commit must preserve active Slack ({held_h} -> {})",
        rt.scroll.scrolls[&scroll_id].slack.height()
    );

    // Waking at exact `wake - rt.clock` (no extra +1/120 margin) exits `SlackPhase::Held` into
    // `SlackPhase::Closing` (`animating == true`) and glides shut.
    let wait_rem = wake - rt.clock;
    assert!(rt.frame(wait_rem), "exact wake_deadline() must exit Held into Closing");
    assert!(matches!(rt.scroll.scrolls[&scroll_id].slack.phase, SlackPhase::Closing));
    let mut guard = 0;
    while (rt.animating || rt.wake_deadline().is_some()) && guard < 240 {
        rt.frame(1.0 / 120.0);
        guard += 1;
    }
    assert!(
        rt.scroll.scrolls[&scroll_id].slack.height().abs() < 0.05,
        "slack closed smoothly to zero: {}",
        rt.scroll.scrolls[&scroll_id].slack.height()
    );

    // Exact IEEE-754 deadline across 120 Hz timestamps including `grew_at = 8.0 / 120.0`
    // (`(8/120 + 0.12) - 8/120 < 0.12`), under both `PassiveShapeMode::Live` and `Hold` (`QuietTimer`).
    for passive_mode in [crate::el::PassiveShapeMode::Live, crate::el::PassiveShapeMode::Hold] {
        let mut saw_ulp_shortage = false;
        for tick in [1_u32, 5, 7, 8, 9, 10, 12, 16, 20, 24] {
            let mut sub_rt = crate::runtime::Runtime::new(
                DockState { rows: 30, dock: 120.0 },
                dock_view,
                (320.0, 400.0),
                crate::runtime::Env::new(true, 1.0),
            );
            sub_rt.core_mut().paint.passive_shape_mode = passive_mode;
            sub_rt.frame(0.0);
            sub_rt.frame(1.0 / 120.0);
            let sid = sub_rt.tree.nodes[sub_rt.core().scroll_viewport("scroll").unwrap()].id;
            sub_rt.update(|s, tx| {
                s.dock = 36.0;
                s.rows = 31;
                tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
            });
            for _ in 0..48 {
                if !sub_rt.frame(1.0 / 120.0) {
                    break;
                }
            }
            assert!(
                sub_rt.scroll.scrolls[&sid].slack.height() > 20.0,
                "tick={tick}: expected active Held slack, got {:?}",
                sub_rt.scroll.scrolls[&sid].slack
            );
            let target_grew_at = f64::from(tick) / 120.0;
            sub_rt.core_mut().motion.clear_loop_wake();
            if let Some(fast) = sub_rt.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
            sub_rt.core_mut().t = target_grew_at;
            sub_rt.core_mut().clock = target_grew_at;
            sub_rt.core_mut().scene.set_time(target_grew_at);
            if let Some(st) = sub_rt.core_mut().scroll.scrolls.get_mut(&sid) {
                st.slack.phase = SlackPhase::Held { grew_at: target_grew_at };
            }
            // First `frame(0.0)` runs `build()` at exact `clock == t == target_grew_at`, arming `loop_wake`
            // and caching `idle_stamp`; second `frame(0.0)` exercises `try_skip_idle_paint` under `Hold`.
            assert!(!sub_rt.frame(0.0));
            assert!(!sub_rt.frame(0.0));
            assert_eq!(
                sub_rt.scroll.scrolls[&sid].slack.phase,
                SlackPhase::Held { grew_at: target_grew_at },
                "tick={tick} mode={passive_mode:?}: expected Held at grew_at={target_grew_at}"
            );
            let due = sub_rt.wake_deadline().expect("Held must arm wake_deadline");
            let rem = due - sub_rt.clock;
            saw_ulp_shortage |= rem < SLACK_WAIT;
            assert!(
                due > sub_rt.clock,
                "tick={tick} mode={passive_mode:?}: due {due} must be > clock {}",
                sub_rt.clock
            );
            assert!(
                sub_rt.frame(rem),
                "tick={tick} mode={passive_mode:?}: exact due-clock wake must exit Held without stranding"
            );
            assert!(
                matches!(sub_rt.scroll.scrolls[&sid].slack.phase, SlackPhase::Closing),
                "tick={tick} mode={passive_mode:?}: expected Closing at exact due"
            );
        }
        assert!(saw_ulp_shortage, "matrix must exercise IEEE-754 (grew_at + SLACK_WAIT) - grew_at < SLACK_WAIT");
    }

    // Hidden scroll containers and zero-dt unstepped Held entries must never spin `wake == rt.clock`.
    #[derive(Default)]
    struct HideDock {
        rows: usize,
        dock: f32,
        hide: bool,
    }
    fn hide_view(s: &HideDock, _: &mut Cx<HideDock>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth({
                let mut g = crate::el::GrowthSpec::default();
                g.spring = crate::Spring::new(0.08, 0.0);
                g.edge.mask_max = 0.0;
                g.edge.floor = 0.0;
                g
            })
            .virtual_rows(
                s.rows,
                48.0,
                |_: &HideDock, i| std::borrow::Cow::Owned(format!("r{i}")),
                |_: &HideDock, i| el().w_full().h(if i >= 30 { 12.0 } else { 48.0 }),
            );
        col()
            .size(320.0, 400.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .hidden(s.hide)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("dock").w_full().h(s.dock))
    }
    let mut hrt = crate::runtime::Runtime::new(
        HideDock { rows: 30, dock: 120.0, hide: false },
        hide_view,
        (320.0, 400.0),
        crate::runtime::Env::new(true, 1.0),
    );
    hrt.frame(0.0);
    hrt.frame(1.0 / 120.0);
    hrt.update(|s, tx| {
        s.dock = 36.0;
        s.rows = 31;
        tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
    });
    for _ in 0..48 {
        if !hrt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert!(hrt.wake_deadline().is_some());
    hrt.update(|s, _| s.hide = true);
    hrt.frame(0.25);
    assert_eq!(hrt.wake_deadline(), None, "hidden scroll container with Held slack must not arm or spin wakes");

    // Explicit user `tx.instant()` still lands `Slack` immediately.
    rt.update(|s, tx| {
        s.dock = 120.0;
        tx.settle();
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| {
        s.dock = 36.0;
        s.rows = 32;
        tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
    });
    for _ in 0..8 {
        rt.frame(1.0 / 120.0);
    }
    assert!(rt.scroll.scrolls[&scroll_id].slack.height() > 20.0);
    rt.update(|_, tx| {
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.scroll.scrolls[&scroll_id].slack.height(),
        0.0,
        "explicit user tx.instant() must land Slack"
    );
}

#[test]
fn explicit_scroll_to_and_scroll_into_view_away_from_max_drop_pinned_slack() {
    #[derive(Default)]
    struct JumpDock {
        rows: usize,
        dock: f32,
    }
    fn jump_view(s: &JumpDock, _: &mut Cx<JumpDock>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth({
                let mut g = crate::el::GrowthSpec::default();
                g.spring = crate::Spring::new(0.08, 0.0);
                g.edge.mask_max = 0.0;
                g.edge.floor = 0.0;
                g
            })
            .virtual_rows(
                s.rows,
                48.0,
                |_: &JumpDock, i| std::borrow::Cow::Owned(format!("r{i}")),
                |_: &JumpDock, i| el().w_full().h(if i >= 30 { 12.0 } else { 48.0 }),
            );
        col()
            .size(320.0, 400.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("dock").w_full().h(s.dock))
    }

    let arm_held_slack = || {
        let mut rt = crate::runtime::Runtime::new(
            JumpDock { rows: 30, dock: 120.0 },
            jump_view,
            (320.0, 400.0),
            crate::runtime::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        rt.update(|s, tx| {
            s.dock = 36.0;
            s.rows = 31;
            tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
        });
        for _ in 0..48 {
            if !rt.frame(1.0 / 120.0) {
                break;
            }
        }
        let sid = rt.tree.nodes[rt.core().scroll_viewport("scroll").unwrap()].id;
        assert!(
            rt.scroll.scrolls[&sid].slack.height() > 20.0,
            "expected active positive slack, got {:?}",
            rt.scroll.scrolls[&sid].slack
        );
        (rt, sid)
    };

    // 1. Explicit instant `scroll_to_y("scroll", 0.0)` lands on exact y = 0.0 (not 0.0 + slack).
    let (mut rt_jump, sid_jump) = arm_held_slack();
    rt_jump.update_if(|_, tx| {
        tx.scroll_to_y("scroll", 0.0);
        false
    });
    rt_jump.frame(1.0 / 120.0);
    rt_jump.frame(1.0 / 120.0);
    assert_eq!(rt_jump.scroll.scrolls[&sid_jump].slack.height(), 0.0);
    assert!(
        rt_jump.scroll.scrolls[&sid_jump].offset.abs() < 1e-6,
        "scroll_to_y(0.0) must land on exact 0.0, got {}",
        rt_jump.scroll.scrolls[&sid_jump].offset
    );

    // 2. Explicit `scroll_into_view("r0")` lands on exact y = 0.0 (not 0.0 + slack).
    let (mut rt_rev, sid_rev) = arm_held_slack();
    rt_rev.update_if(|_, tx| {
        tx.scroll_into_view("r0");
        false
    });
    rt_rev.frame(1.0 / 120.0);
    rt_rev.frame(1.0 / 120.0);
    assert_eq!(rt_rev.scroll.scrolls[&sid_rev].slack.height(), 0.0);
    assert!(
        rt_rev.scroll.scrolls[&sid_rev].offset.abs() < 1e-6,
        "scroll_into_view(r0) must land on exact 0.0, got {}",
        rt_rev.scroll.scrolls[&sid_rev].offset
    );

    // 3. Explicit animated `scroll_to_y_animated` glides cleanly to exact destination y = 96.0.
    let (mut rt_glide, sid_glide) = arm_held_slack();
    rt_glide.update_if(|_, tx| {
        tx.scroll_to_with("scroll", 0.0, 96.0, crate::tok::motion::GLIDE);
        false
    });
    for _ in 0..180 {
        if !rt_glide.frame(1.0 / 120.0) {
            break;
        }
    }
    assert_eq!(rt_glide.scroll.scrolls[&sid_glide].slack.height(), 0.0);
    assert!(
        (rt_glide.scroll.scrolls[&sid_glide].offset - 96.0).abs() < 0.05,
        "animated scroll_to_y_with(96.0) must land on 96.0, got {}",
        rt_glide.scroll.scrolls[&sid_glide].offset
    );
}

#[test]
fn slack_zero_dt_frames_unhide_due_boundary_growth_land_and_closing_never_strand() {
    #[derive(Default)]
    struct HideDock {
        rows: usize,
        dock: f32,
        hide: bool,
    }
    fn hide_view(s: &HideDock, _: &mut Cx<HideDock>) -> El {
        let stack = col()
            .key("stack")
            .w_full()
            .growth({
                let mut g = crate::el::GrowthSpec::default();
                g.spring = crate::Spring::new(0.08, 0.0);
                g.edge.mask_max = 0.0;
                g.edge.floor = 0.0;
                g
            })
            .virtual_rows(
                s.rows,
                48.0,
                |_: &HideDock, i| std::borrow::Cow::Owned(format!("r{i}")),
                |_: &HideDock, i| el().w_full().h(if i >= 30 { 12.0 } else { 48.0 }),
            );
        col()
            .size(320.0, 400.0)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .hidden(s.hide)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
            .child(el().key("dock").w_full().h(s.dock))
    }

    let make_rt = || {
        let mut rt = crate::runtime::Runtime::new(
            HideDock { rows: 30, dock: 120.0, hide: false },
            hide_view,
            (320.0, 400.0),
            crate::runtime::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);
        rt.update(|s, tx| {
            s.dock = 36.0;
            s.rows = 31;
            tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
        });
        rt
    };

    // 1a. Window unhide (`set_visible(false)` -> past `SLACK_WAIT` -> `set_visible(true)`)
    //     followed immediately by `frame(0.0)` (`at < self.t`) transitions directly to `Closing`.
    let mut wrt = make_rt();
    for _ in 0..48 {
        if !wrt.frame(1.0 / 120.0) {
            break;
        }
    }
    let w_sid = wrt.tree.nodes[wrt.core().scroll_viewport("scroll").unwrap()].id;
    assert!(wrt.wake_deadline().is_some());
    wrt.core_mut().frame.live.set_visible(false);
    wrt.core_mut().motion.clear_loop_wake();
    assert_eq!(wrt.core().slack_hold_wake_at(), None);
    let next_t = wrt.core().t + 0.25;
    wrt.core_mut().t = next_t;
    wrt.core_mut().clock += 0.25;
    wrt.core_mut().scene.set_time(next_t);
    assert!(
        wrt.scroll.scrolls[&w_sid].slack.hold_wake_at().unwrap() < wrt.core().t
            && matches!(wrt.scroll.scrolls[&w_sid].slack.phase, SlackPhase::Held { .. })
    );
    wrt.core_mut().frame.live.set_visible(true);
    assert!(
        wrt.frame(0.0) && wrt.animating,
        "window unhide after SLACK_WAIT followed by frame(0.0) must transition Held -> Closing"
    );
    assert!(matches!(wrt.scroll.scrolls[&w_sid].slack.phase, SlackPhase::Closing));
    for _ in 0..240 {
        if !wrt.animating && wrt.wake_deadline().is_none() {
            break;
        }
        wrt.frame(1.0 / 120.0);
    }
    assert!(wrt.scroll.scrolls[&w_sid].slack.height().abs() < 0.05);

    // 1b. Element `.hidden(true)` -> 250 ms elapsed while hidden -> `.hidden(false)` + `frame(0.0)`
    //     never strands `Held` slack: driving only requested frames and `frame(0.0)` deadline wakes
    //     transitions through `Closing` (when slack remains) and settles cleanly to `0.0`.
    for full_collapse_while_hidden in [false, true] {
        let mut hrt = make_rt();
        for _ in 0..48 {
            if !hrt.frame(1.0 / 120.0) {
                break;
            }
        }
        let h_sid = hrt.tree.nodes[hrt.core().scroll_viewport("scroll").unwrap()].id;
        assert!(hrt.wake_deadline().is_some());
        hrt.update(|s, _| s.hide = true);
        if full_collapse_while_hidden {
            hrt.frame(0.25);
        } else {
            hrt.frame(0.0);
            let t1 = hrt.core().t + 0.25;
            hrt.core_mut().t = t1;
            hrt.core_mut().clock += 0.25;
            hrt.core_mut().scene.set_time(t1);
        }
        assert_eq!(hrt.wake_deadline(), None);
        assert!(matches!(hrt.scroll.scrolls[&h_sid].slack.phase, SlackPhase::Held { .. }));
        hrt.update(|s, _| s.hide = false);
        assert!(hrt.frame(0.0) || hrt.wake_deadline().is_some());
        let mut saw_closing = matches!(hrt.scroll.scrolls[&h_sid].slack.phase, SlackPhase::Closing);
        for _ in 0..240 {
            if hrt.animating {
                hrt.frame(1.0 / 120.0);
            } else if let Some(due) = hrt.wake_deadline() {
                hrt.core_mut().clock = due;
                assert!(hrt.frame(0.0), "deadline wake after unhide must start Closing");
            } else {
                break;
            }
            saw_closing |= matches!(hrt.scroll.scrolls[&h_sid].slack.phase, SlackPhase::Closing);
        }
        if !full_collapse_while_hidden {
            assert!(saw_closing, "unhidden container with remaining slack must enter Closing");
        }
        assert!(
            hrt.scroll.scrolls[&h_sid].slack.height().abs() < 0.05,
            "full_collapse={full_collapse_while_hidden}: unhidden slack must close cleanly to zero, got {}",
            hrt.scroll.scrolls[&h_sid].slack.height()
        );
    }

    // 2. Due-boundary `frame(0.0)` at exact `wake_deadline()` (both native-shell `clock = due`
    //    idle wake under Live/Hold and raw `t == clock == hold_wake_at()` boundary).
    for passive_mode in [crate::el::PassiveShapeMode::Live, crate::el::PassiveShapeMode::Hold] {
        let mut due_rt = make_rt();
        due_rt.core_mut().paint.passive_shape_mode = passive_mode;
        for _ in 0..48 {
            if !due_rt.frame(1.0 / 120.0) {
                break;
            }
        }
        let sid = due_rt.tree.nodes[due_rt.core().scroll_viewport("scroll").unwrap()].id;
        let due = due_rt.wake_deadline().expect("Held slack must arm wake_deadline");
        due_rt.core_mut().clock = due;
        assert!(
            due_rt.frame(0.0) && due_rt.animating,
            "mode={passive_mode:?}: frame(0.0) at exact wake_deadline must exit Held into Closing"
        );
        assert!(matches!(due_rt.scroll.scrolls[&sid].slack.phase, SlackPhase::Closing));
        for _ in 0..240 {
            if !due_rt.animating && due_rt.wake_deadline().is_none() {
                break;
            }
            due_rt.frame(1.0 / 120.0);
        }
        assert!(due_rt.scroll.scrolls[&sid].slack.height().abs() < 0.05);
    }
    {
        let mut exact_rt = make_rt();
        for _ in 0..48 {
            if !exact_rt.frame(1.0 / 120.0) {
                break;
            }
        }
        let sid = exact_rt.tree.nodes[exact_rt.core().scroll_viewport("scroll").unwrap()].id;
        let at = exact_rt.scroll.scrolls[&sid].slack.hold_wake_at().expect("expected Held wake instant");
        exact_rt.core_mut().motion.clear_loop_wake();
        exact_rt.core_mut().t = at;
        exact_rt.core_mut().clock = at;
        exact_rt.core_mut().scene.set_time(at);
        assert!(
            exact_rt.frame(0.0) && exact_rt.animating,
            "frame(0.0) at exact t == hold_wake_at() must transition Held -> Closing with zero dead zone"
        );
        assert!(matches!(exact_rt.scroll.scrolls[&sid].slack.phase, SlackPhase::Closing));
    }

    // 3. `frame(0.0)` right after a growth-land frame (`s.stepped == true`, all scene/growth tracks
    //    at rest) clears stale `stepped` and arms `wake_deadline()`, and `frame(0.0)` mid-`Closing`
    //    keeps `animating == true`.
    let mut step_rt = crate::runtime::Runtime::new(
        HideDock { rows: 30, dock: 120.0, hide: false },
        hide_view,
        (320.0, 400.0),
        crate::runtime::Env::new(true, 1.0),
    );
    step_rt.frame(0.0);
    step_rt.frame(1.0 / 120.0);
    step_rt.update(|s, tx| {
        s.dock = 36.0;
        tx.motion_curve(rune_motion::Curve::tween(0.025, rune_motion::Easing::EASE_OUT));
    });
    step_rt.frame(1.0 / 120.0);
    step_rt.update(|s, tx| {
        s.rows = 31;
        tx.grow_visible_tail("stack");
    });
    let mut sid_opt = None;
    let mut caught_landed_step = false;
    for _ in 0..48 {
        step_rt.frame(1.0 / 120.0);
        let id = step_rt.tree.nodes[step_rt.core().scroll_viewport("scroll").unwrap()].id;
        sid_opt = Some(id);
        let st = &step_rt.scroll.scrolls[&id];
        if !step_rt.core().scene.store().running()
            && !step_rt.core().motion.grows.values().any(|g| g.moving())
            && st.slack.stepped
            && matches!(st.slack.phase, SlackPhase::Held { .. })
        {
            caught_landed_step = true;
            break;
        }
    }
    let sid = sid_opt.unwrap();
    assert!(
        caught_landed_step,
        "expected growth-land frame with Held slack and s.stepped == true, got {:?}",
        step_rt.scroll.scrolls[&sid].slack
    );
    assert!(step_rt.animating);
    assert!(!step_rt.frame(0.0), "frame(0.0) after growth-land clears s.stepped and sleeps until wake");
    assert!(!step_rt.scroll.scrolls[&sid].slack.stepped, "frame(0.0) must clear stale s.stepped");
    let due = step_rt
        .wake_deadline()
        .expect("frame(0.0) after growth-land must arm wake_deadline once s.stepped clears");
    step_rt.core_mut().clock = due;
    assert!(step_rt.frame(0.0) && step_rt.animating);
    step_rt.frame(1.0 / 120.0);
    assert!(
        step_rt.scroll.scrolls[&sid].slack.height() > 10.0
            && matches!(step_rt.scroll.scrolls[&sid].slack.phase, SlackPhase::Closing)
    );
    assert!(
        step_rt.frame(0.0) && step_rt.animating,
        "frame(0.0) mid-Closing must never drop animating"
    );
    assert!(matches!(step_rt.scroll.scrolls[&sid].slack.phase, SlackPhase::Closing));
    for _ in 0..240 {
        if !step_rt.animating && step_rt.wake_deadline().is_none() {
            break;
        }
        step_rt.frame(1.0 / 120.0);
    }
    assert!(step_rt.scroll.scrolls[&sid].slack.height().abs() < 0.05);

    // Touch-coast settle (`!active && touch_scroll().is_none()`) on `frame(0.0)` also steps slack.
    let mut coast_rt = make_rt();
    for _ in 0..48 {
        if !coast_rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let c_sid = coast_rt.tree.nodes[coast_rt.core().scroll_viewport("scroll").unwrap()].id;
    let at = coast_rt.scroll.scrolls[&c_sid].slack.hold_wake_at().unwrap();
    *coast_rt.core_mut().pointer.touch_scroll_mut() = Some(
        crate::runtime::scroll_touch::TouchScroll::Coasting { id: c_sid, horizontal: false, touch_origin: true, curve: crate::runtime::scroll_touch::StretchCurve::Touch },
    );
    coast_rt.core_mut().motion.clear_loop_wake();
    coast_rt.core_mut().t = at;
    coast_rt.core_mut().clock = at;
    coast_rt.core_mut().scene.set_time(at);
    assert!(
        coast_rt.frame(0.0) && coast_rt.animating,
        "settling touch coast on frame(0.0) at due slack deadline must step slack into Closing"
    );
    assert!(coast_rt.core().pointer.touch_scroll().is_none());
    assert!(matches!(coast_rt.scroll.scrolls[&c_sid].slack.phase, SlackPhase::Closing));
}
