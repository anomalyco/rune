//! Soft Radar pacing (`Spinner::new` defaults to 30 fps, `Spinner::fps` overrides it): paced
//! spinners sleep on their own timer without rebuilding the view, several stay in phase, and
//! offscreen, hidden, or reduced-motion spinners cost no frames.

use rune::{Cx, Cycle, El, Env, Runtime, col, el};
use rune_kit::{Kit, Spinner};

#[derive(Clone, Copy)]
struct S {
    y: f32,
    reduced: bool,
    fps: Option<f32>,
}

impl S {
    fn base() -> Self {
        Self { y: 0.0, reduced: false, fps: None }
    }
}

fn build_spinner(size: f32, fps: Option<f32>, k: &Kit) -> El {
    let mut spinner = Spinner::new().size(size);
    if let Some(fps) = fps {
        spinner = spinner.fps(fps);
    }
    spinner.build(k)
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    cx.reduced_motion(s.reduced);
    let k = Kit::neutral(true);
    col().key("root").size(200.0, 100.0).clip_soft(0.0).child(
        el().absolute(0.0, s.y).size(200.0, 20.0)
            .child(el().key("a").absolute(0.0, 0.0).child(build_spinner(14.0, s.fps, &k)))
            .child(el().key("b").absolute(40.0, 0.0).child(build_spinner(16.0, s.fps, &k))),
    )
}

/// Each spinner's 25 dot opacities, in paint order (read from rendered dot instances).
fn dots(rt: &Runtime<S>) -> (Vec<f32>, Vec<f32>) {
    let all: Vec<f32> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_RECT && q.fill[3] > 0.0)
        .map(|q| q.params[3])
        .collect();
    assert_eq!(all.len(), 50, "two spinners of 25 dots");
    (all[..25].to_vec(), all[25..].to_vec())
}

#[test]
fn soft_radar_defaults_to_30fps_and_spinners_stay_in_phase() {
    let expected_dt = 1.0 / 30.0;
    let mut rt = Runtime::new(S::base(), view, (200.0, 100.0), Env::new(true, 2.0));
    assert!(!rt.frame(0.0), "default 30 fps spinner sleeps between timer wakes");
    assert!((rt.wake_deadline().expect("30 Hz wake armed") - expected_dt).abs() < 1e-9);
    assert!((rt.ambient.expect("ambient interval") - expected_dt as f32).abs() < 1e-6);

    let commits = rt.stats.commits;
    let mut last = dots(&rt).0;
    let mut frames = 0usize;
    let mut changed = 0usize;
    // `rt.frame()` advances in `f64` via `schedule_loop_wake`, matching `loader_rate.rs`.
    while let Some(due) = rt.wake_deadline() {
        if due > 1.0 + 1e-9 {
            break;
        }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt), "default spinner stays timer-driven on wake {frames}");
        frames += 1;
        let (a, b) = dots(&rt);
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-6, "spinners share one phase: {a:?} vs {b:?}");
        }
        if a != last {
            changed += 1;
        }
        last = a;
    }
    assert_eq!(frames, 30, "30 fps spinner draws 30 timer wakes over 1 second");
    assert_eq!(changed, 30, "the sweep moved on every 30 fps wake ({changed}/30)");
    assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");
}

#[test]
fn soft_radar_fps_builder_overrides_and_normalizes_edge_values() {
    let mut fast = Runtime::new(S { fps: Some(60.0), ..S::base() }, view, (200.0, 100.0), Env::new(true, 2.0));
    assert!(!fast.frame(0.0), "60 fps spinner stays timer-driven");
    assert!((fast.wake_deadline().expect("60 Hz wake") - (1.0 / 60.0)).abs() < 1e-9);

    // Positive finite values below 1 Hz clamp to 1 Hz, matching AnimRate::from_fps.
    let mut slow = Runtime::new(S { fps: Some(0.25), ..S::base() }, view, (200.0, 100.0), Env::new(true, 2.0));
    assert!(!slow.frame(0.0));
    assert!((slow.wake_deadline().expect("1 Hz wake") - 1.0).abs() < 1e-9);

    // Cycle::DISPLAY_RATE, non-positive, and non-finite values sample on every display frame.
    for raw in [Cycle::DISPLAY_RATE, -0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut r = Runtime::new(S { fps: Some(raw), ..S::base() }, view, (200.0, 100.0), Env::new(true, 2.0));
        assert!(r.frame(0.0), "fps({raw:?}) rides the display link");
        assert_eq!(r.wake_deadline(), None, "fps({raw:?}) arms no timer wake");
    }
}

#[test]
fn soft_radar_costs_no_frames_offscreen_hidden_or_under_reduced_motion() {
    for (label, s) in [
        ("offscreen", S { y: 300.0, ..S::base() }),
        ("reduced", S { reduced: true, ..S::base() }),
    ] {
        let mut rt = Runtime::new(s, view, (200.0, 100.0), Env::new(true, 2.0));
        assert!(!rt.frame(0.0), "{label}: asks for no frames");
        assert_eq!(rt.wake_deadline(), None, "{label}: arms no wake");
    }
    let mut rt = Runtime::new(S::base(), view, (200.0, 100.0), Env::new(true, 2.0));
    assert!(!rt.frame(0.0));
    assert!(rt.wake_deadline().is_some());
    rt.set_live_visible(false);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.wake_deadline(), None, "hidden window arms no wake");

    let mut rt = Runtime::new(S { reduced: true, ..S::base() }, view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let held = dots(&rt);
    rt.frame(0.5);
    assert_eq!(dots(&rt), held, "reduced motion holds one pose");
    assert!(held.0.iter().any(|&a| a > 0.5) && held.0.iter().any(|&a| a < 0.3), "the held pose shows the sweep: {:?}", held.0);
}
