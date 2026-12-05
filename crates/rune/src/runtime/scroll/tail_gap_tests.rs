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
