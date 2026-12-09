//! `Loader` rotation pacing (`.fps`), period (`.period`), and pause (`.paused`): defaults pace at
//! 30 fps / 900 ms, paced loaders sleep on their own timer, and paused / offscreen /
//! reduced-motion loaders cost no frames.

use rune::render::KIND_GLYPH;
use rune::{Cycle, Cx, El, Env, Runtime, col, el};
use rune_kit::{Kit, Loader};

#[derive(Clone, Copy)]
struct S {
    fps: Option<f32>,
    period: Option<f64>,
    paused: bool,
    outer_scale: Option<f32>,
    y: f32,
    reduced: bool,
}

impl S {
    fn base() -> Self {
        Self { fps: None, period: None, paused: false, outer_scale: None, y: 0.0, reduced: false }
    }
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    cx.reduced_motion(s.reduced);
    let k = Kit::neutral(true);
    let mut loader = Loader::new().paused(s.paused);
    if let Some(fps) = s.fps {
        loader = loader.fps(fps);
    }
    if let Some(period) = s.period {
        loader = loader.period(period);
    }
    let mut built = loader.build(&k).key("loader");
    if let Some(scale) = s.outer_scale {
        built = built.time_scale(scale);
    }
    col().key("root").size(100.0, 100.0).clip_soft(0.0).child(
        el().absolute(0.0, s.y).size(40.0, 40.0).child(built),
    )
}

fn arc_turn(rt: &Runtime<S>) -> f32 {
    let glyphs: Vec<_> = rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
    assert_eq!(glyphs.len(), 2, "loader draws ring and rotating arc");
    assert_eq!(glyphs[0].params[0], 0.0, "background ring never rotates");
    glyphs[1].params[0]
}

fn angle_diff(a: f32, b: f32) -> f32 {
    let d = (a - b).abs() % std::f32::consts::TAU;
    d.min(std::f32::consts::TAU - d)
}

#[test]
fn default_loader_runs_at_30fps_with_900ms_period() {
    let expected_dt = 1.0 / 30.0;
    let mut rt = Runtime::new(S::base(), view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "default 30 fps Loader sleeps between timer wakes");
    assert!((rt.wake_deadline().expect("30 Hz wake armed") - expected_dt).abs() < 1e-9);
    assert!((rt.ambient.expect("ambient interval") - expected_dt as f32).abs() < 1e-6);
    assert_eq!(arc_turn(&rt), 0.0);

    // Step via the 30 Hz timer wakes over 1 s: 30 wakes, zero view rebuilds, exact 0.9 s period.
    let commits = rt.stats.commits;
    let mut frames = 0usize;
    let mut prev = arc_turn(&rt);
    while let Some(due) = rt.wake_deadline() {
        if due > 1.0 + 1e-9 {
            break;
        }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt), "default Loader stays timer-driven on wake {frames}");
        frames += 1;
        let turn = arc_turn(&rt);
        let expected = ((due / 0.9) % 1.0) as f32 * std::f32::consts::TAU;
        assert!(
            angle_diff(turn, expected) < 1e-3,
            "wake {frames} at {due:.4}s: turn {turn} != expected {expected}"
        );
        assert_ne!(turn, prev, "arc angle advances on each 30 fps wake");
        prev = turn;
    }
    assert_eq!(frames, 30, "default 30 fps Loader draws 30 timer wakes over 1 second");
    assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");

    for (label, state) in [
        ("offscreen", S { y: 200.0, ..S::base() }),
        ("reduced", S { reduced: true, ..S::base() }),
    ] {
        let mut r = Runtime::new(state, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label}: asks for no frames");
        assert_eq!(r.wake_deadline(), None, "{label}: arms no wake");
    }
}

#[test]
fn loader_fps_paces_on_timer_and_normalizes_edge_values() {
    let mut rt = Runtime::new(S { fps: Some(10.0), ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "paced Loader sleeps between timer wakes");
    assert!((rt.wake_deadline().expect("wake armed") - 0.1).abs() < 1e-9);
    assert!((rt.ambient.expect("ambient interval") - 0.1).abs() < 1e-6);
    assert_eq!(arc_turn(&rt), 0.0);

    let commits = rt.stats.commits;
    let mut frames = 0usize;
    let mut prev = arc_turn(&rt);
    while let Some(due) = rt.wake_deadline() {
        if due > 1.0 + 1e-9 {
            break;
        }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt), "paced Loader stays timer-driven on wake {frames}");
        frames += 1;
        let turn = arc_turn(&rt);
        let expected = ((due / 0.9) % 1.0) as f32 * std::f32::consts::TAU;
        assert!(
            angle_diff(turn, expected) < 1e-3,
            "wake {frames} at {due:.4}s: turn {turn} != expected {expected}"
        );
        assert_ne!(turn, prev, "arc angle advances on each timer wake");
        prev = turn;
    }
    assert_eq!(frames, 10, "10 fps Loader draws 10 frames over 1 second");
    assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");

    // Positive finite values below 1 Hz clamp to 1 Hz, matching LoopSpec::fps.
    let mut slow = Runtime::new(S { fps: Some(0.25), ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!slow.frame(0.0));
    assert!((slow.wake_deadline().expect("1 Hz wake") - 1.0).abs() < 1e-9);

    // Cycle::DISPLAY_RATE, non-positive, and non-finite values normalize to display rate.
    for raw in [Cycle::DISPLAY_RATE, -0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut r = Runtime::new(S { fps: Some(raw), ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(r.frame(0.0), "fps({raw:?}) normalizes to display rate");
        assert_eq!(r.wake_deadline(), None, "fps({raw:?}) arms no timer wake");
    }

    // Offscreen, reduced motion, and hidden windows sleep with no wake.
    for (label, state) in [
        ("offscreen", S { fps: Some(10.0), y: 200.0, ..S::base() }),
        ("reduced", S { fps: Some(10.0), reduced: true, ..S::base() }),
    ] {
        let mut r = Runtime::new(state, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label}: no continuous frames");
        assert_eq!(r.wake_deadline(), None, "{label}: no timer wake");
    }
    rt.set_live_visible(false);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.wake_deadline(), None, "hidden window arms no wake");
}

#[test]
fn loader_period_sets_turn_duration_and_guards_invalid_inputs() {
    let mut rt = Runtime::new(
        S { fps: Some(10.0), period: Some(1.8), ..S::base() },
        view,
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(0.0));
    // 0.45 s is a quarter turn of a 1.8 s period (pi / 2).
    assert!(!rt.frame(0.45));
    assert!(
        angle_diff(arc_turn(&rt), std::f32::consts::FRAC_PI_2) < 1e-3,
        "1.8 s period should reach pi/2 at 0.45 s, got {}",
        arc_turn(&rt)
    );

    // Non-positive and non-finite periods fall back safely to the 0.9 s default.
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut r = Runtime::new(S { period: Some(bad), ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "period({bad:?}) falls back cleanly without panicking");
        assert!(!r.frame(0.45));
        assert!(
            angle_diff(arc_turn(&r), std::f32::consts::PI) < 1e-3,
            "period({bad:?}) falls back to 0.9 s default: got {}",
            arc_turn(&r)
        );
    }
}

#[test]
fn loader_paused_freezes_in_place_without_wakes_and_resumes_cleanly() {
    // Starting paused (default, display-rate, and custom paced) requests no frames and arms no wakes.
    for (label, fps) in [("default-30fps", None), ("display-rate", Some(Cycle::DISPLAY_RATE)), ("paced", Some(10.0))] {
        let mut r = Runtime::new(S { fps, paused: true, ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label} paused Loader requests no display frames");
        assert_eq!(r.wake_deadline(), None, "{label} paused Loader arms no timer wake");
        assert_eq!(arc_turn(&r), 0.0);
    }

    // Outer El::time_scale on the built Loader must not unpause a paused Loader.
    let mut scaled = Runtime::new(
        S { fps: Some(10.0), paused: true, outer_scale: Some(0.5), ..S::base() },
        view,
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    assert!(!scaled.frame(0.0));
    assert_eq!(scaled.wake_deadline(), None);

    // Pausing mid-spin freezes at the current angle and stops wakes; resuming continues smoothly.
    let mut rt = Runtime::new(S { fps: Some(10.0), ..S::base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert!(!rt.frame(0.1));
    assert!(!rt.frame(0.1));
    let frozen = arc_turn(&rt);
    assert!(frozen > 0.5, "loader rotated before pausing: {frozen}");

    rt.update(|s, _| s.paused = true);
    assert!(!rt.frame(0.0), "pausing stops continuous frames");
    assert_eq!(rt.wake_deadline(), None, "pausing stops timer wakes immediately");
    assert!(angle_diff(arc_turn(&rt), frozen) < 1e-4, "pausing holds current angle");

    // Time elapsing while paused does not advance the arc.
    assert!(!rt.frame(0.5));
    assert_eq!(rt.wake_deadline(), None);
    assert!(angle_diff(arc_turn(&rt), frozen) < 1e-4, "angle stays frozen across idle time");

    // Resuming re-arms the 10 fps timer and advances from the frozen angle.
    rt.update(|s, _| s.paused = false);
    assert!(!rt.frame(0.0));
    let due = rt.wake_deadline().expect("resuming re-arms timer wake");
    assert!(((due - rt.clock) - 0.1).abs() < 1e-9);
    assert!(!rt.frame(0.1));
    let resumed = arc_turn(&rt);
    let expected = (frozen + (0.1 / 0.9) as f32 * std::f32::consts::TAU) % std::f32::consts::TAU;
    assert!(
        angle_diff(resumed, expected) < 1e-3,
        "resuming advances cleanly from frozen angle: got {resumed}, expected {expected}"
    );
}
