//! Soft Radar rides the display link: every frame samples it, several stay in phase, and it costs
//! no frames when it can't be seen or motion is reduced.

use rune::{Cx, El, Env, Runtime, col, el};
use rune_kit::{Kit, Spinner};

#[derive(Clone, Copy)]
struct S {
    y: f32,
    reduced: bool,
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    cx.reduced_motion(s.reduced);
    let k = Kit::neutral(true);
    col().key("root").size(200.0, 100.0).clip_soft(0.0).child(
        el().absolute(0.0, s.y).size(200.0, 20.0)
            .child(el().key("a").absolute(0.0, 0.0).child(Spinner::new().size(14.0).build(&k)))
            .child(el().key("b").absolute(40.0, 0.0).child(Spinner::new().size(16.0).build(&k))),
    )
}

/// Each spinner's 25 dot opacities, in tree order.
fn dots(rt: &Runtime<S>) -> (Vec<f32>, Vec<f32>) {
    let all: Vec<f32> = rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('d'))).map(|e| e.opacity).collect();
    assert_eq!(all.len(), 50, "two spinners of 25 dots");
    (all[..25].to_vec(), all[25..].to_vec())
}

#[test]
fn soft_radar_samples_every_display_frame_and_spinners_stay_in_phase() {
    let mut rt = Runtime::new(S { y: 0.0, reduced: false }, view, (200.0, 100.0), Env::new(true, 2.0));
    assert!(rt.frame(0.0), "a visible spinner asks for display frames");
    assert_eq!(rt.wake_deadline(), None, "no separate timer: the display link drives it");
    let mut last = dots(&rt).0;
    let mut changed = 0;
    // Half a second at 120 Hz: every frame keeps animating, and the sweep moves on most of them.
    for _ in 0..60 {
        assert!(rt.frame(1.0 / 120.0), "the spinner keeps the display link");
        assert_eq!(rt.wake_deadline(), None);
        let (a, b) = dots(&rt);
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-6, "spinners share one phase: {a:?} vs {b:?}");
        }
        if a != last {
            changed += 1;
        }
        last = a;
    }
    assert!(changed >= 58, "the sweep moved on {changed} of 60 display frames");
}

#[test]
fn soft_radar_costs_no_frames_offscreen_or_under_reduced_motion() {
    for (label, s) in [("offscreen", S { y: 300.0, reduced: false }), ("reduced", S { y: 0.0, reduced: true })] {
        let mut rt = Runtime::new(s, view, (200.0, 100.0), Env::new(true, 2.0));
        assert!(!rt.frame(0.0), "{label}: asks for no frames");
        assert_eq!(rt.wake_deadline(), None, "{label}: arms no wake");
    }
    let mut rt = Runtime::new(S { y: 0.0, reduced: true }, view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let held = dots(&rt);
    rt.frame(0.5);
    assert_eq!(dots(&rt), held, "reduced motion holds one pose");
    assert!(held.0.iter().any(|&a| a > 0.5) && held.0.iter().any(|&a| a < 0.3), "the held pose shows the sweep: {:?}", held.0);
}
