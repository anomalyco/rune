//! `Skeleton` loading placeholders: geometry, multi-line layout, synced wall-clock pulse,
//! offscreen / reduced-motion idle behaviour, and assistive-technology hiding.

use rune::{Color, Cx, Cycle, Direction, El, Env, Runtime, col, el};
use rune_kit::{Kit, Skeleton};

#[derive(Clone, Copy)]
struct PulseState {
    y: f32,
    reduced: bool,
    fps: Option<f32>,
}

impl PulseState {
    fn base() -> Self {
        Self { y: 0.0, reduced: false, fps: None }
    }
}

fn with_fps(sk: Skeleton, fps: Option<f32>) -> Skeleton {
    match fps {
        Some(fps) => sk.fps(fps),
        None => sk,
    }
}

fn pulse_view(s: &PulseState, cx: &mut Cx<PulseState>) -> El {
    cx.reduced_motion(s.reduced);
    let k = Kit::neutral(true);
    col()
        .key("root")
        .size(300.0, 200.0)
        .clip_soft(0.0)
        .child(
            col()
                .absolute(0.0, s.y)
                .w(240.0)
                .gap(8.0)
                .child(with_fps(Skeleton::new().size(120.0, 24.0), s.fps).build(&k).key("block"))
                .child(with_fps(Skeleton::new().circle(32.0), s.fps).build(&k).key("avatar"))
                .child(with_fps(Skeleton::new().lines(3), s.fps).build(&k).key("para")),
        )
}

fn bar_opacities(rt: &Runtime<PulseState>) -> Vec<(String, f32)> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.path.ends_with("/block")
                || e.path.ends_with("/avatar")
                || e.key.as_deref().is_some_and(|k| k.starts_with("line-"))
        })
        .map(|e| (e.path, e.opacity))
        .collect()
}

#[test]
fn skeleton_geometry_defaults_overrides_and_lines() {
    const CUSTOM: Color = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        el().child(
            col()
                .w(200.0)
                .gap(8.0)
                .child(Skeleton::new().build(&k).key("default"))
                .child(Skeleton::new().width(120.0).height(20.0).radius(8.0).color(CUSTOM).build(&k).key("custom"))
                .child(Skeleton::new().size(80.0, 40.0).build(&k).key("sized"))
                .child(Skeleton::new().circle(36.0).build(&k).key("circle"))
                .child(Skeleton::new().lines(3).build(&k).key("three"))
                .child(Skeleton::new().width(150.0).height(10.0).lines(1).build(&k).key("one"))
                .child(Skeleton::new().size(-10.0, f32::NAN).radius(f32::INFINITY).build(&k).key("bad")),
        )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let els = rt.elements();
    let by_end = |suffix: &str| {
        els.iter()
            .find(|e| e.path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing element ending with {suffix}"))
    };

    let def = by_end("/default");
    assert_eq!(def.rect[2], 200.0, "default width fills parent");
    assert_eq!(def.rect[3], 14.0, "default height");
    assert_eq!(def.radius, k.radius.sm, "default radius is k.radius.sm");
    assert_eq!(def.fill, k.c.surface_base, "default fill is k.c.surface_base");

    let cus = by_end("/custom");
    assert_eq!((cus.rect[2], cus.rect[3]), (120.0, 20.0));
    assert_eq!(cus.radius, 8.0);
    assert_eq!(cus.fill, CUSTOM);

    let sized = by_end("/sized");
    assert_eq!((sized.rect[2], sized.rect[3]), (80.0, 40.0));
    assert_eq!(sized.radius, k.radius.sm);

    let circ = by_end("/circle");
    assert_eq!((circ.rect[2], circ.rect[3]), (36.0, 36.0));
    assert_eq!(circ.radius, 18.0, "circle radius is half its diameter");

    let l0 = by_end("/three/line-0");
    let l1 = by_end("/three/line-1");
    let l2 = by_end("/three/line-2");
    assert_eq!(l0.rect[2], 200.0);
    assert_eq!(l1.rect[2], 200.0);
    assert!((l2.rect[2] - 120.0).abs() < 0.5, "last line of paragraph is 60% wide, got {}", l2.rect[2]);
    assert_eq!(l0.rect[3], 14.0);
    assert_eq!(l1.rect[1] - (l0.rect[1] + l0.rect[3]), 8.0, "line gap is 8pt");
    assert_eq!(l2.rect[1] - (l1.rect[1] + l1.rect[3]), 8.0, "line gap is 8pt");

    let one = by_end("/one/line-0");
    assert_eq!((one.rect[2], one.rect[3]), (150.0, 10.0), "single-line skeleton stays full width");

    let bad = by_end("/bad");
    assert_eq!((bad.rect[2], bad.rect[3], bad.radius), (0.0, 0.0, 0.0), "negative and non-finite inputs clamp to 0");
}

#[test]
fn skeleton_lines_follow_rtl_start_edge_and_zero_lines_is_idle() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        el().dir(Direction::Rtl)
            .child(col().w(200.0).child(Skeleton::new().lines(2).build(&k).key("rtl")))
    }
    let mut rt = Runtime::new((), view, (240.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let l0 = els.iter().find(|e| e.path.ends_with("/rtl/line-0")).unwrap();
    let l1 = els.iter().find(|e| e.path.ends_with("/rtl/line-1")).unwrap();
    assert!((l1.rect[2] - 120.0).abs() < 0.5);
    assert!(
        ((l1.rect[0] + l1.rect[2]) - (l0.rect[0] + l0.rect[2])).abs() < 0.5,
        "in RTL, the trailing 60% line aligns to the right (start) edge: l0={:?} l1={:?}",
        l0.rect,
        l1.rect
    );

    let zero_view = |_: &(), _: &mut Cx<()>| {
        let k = Kit::neutral(true);
        col().w(200.0).child(Skeleton::new().lines(0).build(&k).key("empty"))
    };
    let mut zrt = Runtime::new((), zero_view, (240.0, 100.0), Env::new(true, 1.0));
    assert!(!zrt.frame(0.0), "zero lines costs no animation frames");
    assert_eq!(zrt.wake_deadline(), None);
}

#[test]
fn skeletons_pulse_in_phase_at_30fps_and_share_2s_curve() {
    let expected_dt = 1.0 / 30.0;
    let mut rt = Runtime::new(PulseState::base(), pulse_view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!rt.frame(0.0), "default 30 fps skeletons sleep between timer wakes");
    assert!((rt.wake_deadline().expect("30 Hz wake armed") - expected_dt).abs() < 1e-9);
    assert!((rt.ambient.expect("ambient interval") - expected_dt as f32).abs() < 1e-6);

    let at0 = bar_opacities(&rt);
    assert_eq!(at0.len(), 5, "block + avatar + 3 paragraph bars");
    for (path, op) in &at0 {
        assert!((*op - 1.0).abs() < 1e-4, "{path}: starts at opacity 1.0, got {op}");
    }

    // Halfway through the 2 s cycle (t = 1.0 s) all five bars hit 0.5 together over 30 wakes.
    let commits = rt.stats.commits;
    let mut frames = 0usize;
    while let Some(due) = rt.wake_deadline() {
        if due > 1.0 + 1e-9 {
            break;
        }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt), "default skeletons stay timer-driven on wake {frames}");
        frames += 1;
        let ops = bar_opacities(&rt);
        let first = ops[0].1;
        for (path, op) in &ops[1..] {
            assert!((op - first).abs() < 1e-6, "all skeletons stay in phase: {first} vs {path}={op}");
        }
    }
    assert_eq!(frames, 30, "30 fps skeletons draw 30 timer wakes over 1 second");
    assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");
    let at_mid = bar_opacities(&rt);
    for (path, op) in &at_mid {
        assert!((*op - 0.5).abs() < 1e-3, "{path}: reaches opacity 0.5 at t=1s, got {op}");
    }

    // Complete the 2 s period (t = 2.0 s) back to 1.0.
    while let Some(due) = rt.wake_deadline() {
        if due > 2.0 + 1e-9 {
            break;
        }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt));
    }
    let at_end = bar_opacities(&rt);
    for (path, op) in &at_end {
        assert!((*op - 1.0).abs() < 1e-3, "{path}: returns to opacity 1.0 at t=2s, got {op}");
    }
}

#[test]
fn skeleton_fps_builder_overrides_and_normalizes_edge_values() {
    let mut fast = Runtime::new(PulseState { fps: Some(60.0), ..PulseState::base() }, pulse_view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!fast.frame(0.0), "60 fps skeleton stays timer-driven");
    assert!((fast.wake_deadline().expect("60 Hz wake") - (1.0 / 60.0)).abs() < 1e-9);

    let mut slow = Runtime::new(PulseState { fps: Some(0.25), ..PulseState::base() }, pulse_view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!slow.frame(0.0));
    assert!((slow.wake_deadline().expect("1 Hz wake") - 1.0).abs() < 1e-9);

    for raw in [Cycle::DISPLAY_RATE, -0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut r = Runtime::new(PulseState { fps: Some(raw), ..PulseState::base() }, pulse_view, (300.0, 200.0), Env::new(true, 2.0));
        assert!(r.frame(0.0), "fps({raw:?}) rides the display link");
        assert_eq!(r.wake_deadline(), None, "fps({raw:?}) arms no timer wake");
    }
}

#[test]
fn skeleton_costs_no_frames_offscreen_hidden_or_under_reduced_motion_and_hides_from_a11y() {
    for (label, s) in [
        ("offscreen", PulseState { y: 400.0, ..PulseState::base() }),
        ("reduced", PulseState { reduced: true, ..PulseState::base() }),
    ] {
        let mut rt = Runtime::new(s, pulse_view, (300.0, 200.0), Env::new(true, 2.0));
        assert!(!rt.frame(0.0), "{label}: asks for no frames");
        assert_eq!(rt.wake_deadline(), None, "{label}: arms no wake");
    }

    let mut hidden = Runtime::new(PulseState::base(), pulse_view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!hidden.frame(0.0));
    assert!(hidden.wake_deadline().is_some());
    hidden.set_live_visible(false);
    assert!(!hidden.frame(0.0));
    assert_eq!(hidden.wake_deadline(), None, "hidden window arms no wake");

    let mut rt = Runtime::new(PulseState { reduced: true, ..PulseState::base() }, pulse_view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let held0 = bar_opacities(&rt);
    assert_eq!(held0.len(), 5);
    for (path, op) in &held0 {
        assert!((*op - 1.0).abs() < 1e-6, "{path}: reduced motion holds still=1.0, got {op}");
    }
    rt.frame(1.0);
    assert_eq!(bar_opacities(&rt), held0, "reduced motion stays steady at 1.0");

    // Accessibility tree omits every skeleton (block, circle, and paragraph stack).
    let a11y_view = |_: &(), _: &mut Cx<()>| {
        let k = Kit::neutral(true);
        col()
            .size(300.0, 200.0)
            .child(el().role("group").label("Container").key("host"))
            .child(Skeleton::new().size(100.0, 20.0).build(&k).key("sk-block"))
            .child(Skeleton::new().circle(24.0).build(&k).key("sk-circle"))
            .child(Skeleton::new().lines(3).build(&k).key("sk-lines"))
    };
    let mut art = Runtime::new((), a11y_view, (300.0, 200.0), Env::new(true, 1.0));
    art.frame(0.0);
    let tree = art.accessibility_json();
    let serialized = tree.to_string();
    assert!(serialized.contains("Container"), "non-skeleton sibling remains accessible: {serialized}");
    for hidden in ["sk-block", "sk-circle", "sk-lines", "line-0", "line-1", "line-2"] {
        assert!(!serialized.contains(hidden), "skeleton node {hidden} must be hidden from a11y: {serialized}");
    }
}
