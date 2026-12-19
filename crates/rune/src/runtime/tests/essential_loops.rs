//! Essential loops (`LoopSpec::essential`, `DotCycle::essential`): indicators of ongoing work
//! that keep running while the window reduces motion, on the same loop-only steps they take
//! without it. Every other loop stays held, and a held loop beside one costs it nothing.

use std::time::Duration;

use super::*;
use crate::el::icon;
use crate::motion_gate::AllowRow;
use crate::{Color, Cycle, DotCycle, DotCycleDot, Easing, LoopSpec};

const STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
const CHECKED: &str = "checked against an ordinary frame";
const DT: f64 = 1.0 / 30.0;

const fn sweep(phase: f32) -> Option<Cycle> {
    Some(Cycle { period: 1.2, phase, stops: STOPS, still: 0.4, fps: 30.0 })
}

static DOTS: [DotCycleDot; 3] = [
    DotCycleDot { x: 1.0, y: 6.0, size: 4.0, radius: 1.0, still: 0.4, cycle: sweep(0.0) },
    DotCycleDot { x: 6.0, y: 6.0, size: 4.0, radius: 1.0, still: 0.64, cycle: None },
    DotCycleDot { x: 11.0, y: 6.0, size: 4.0, radius: 1.0, still: 0.4, cycle: sweep(0.5) },
];

static ARC: crate::Icon = crate::Icon {
    name: "essential-loops-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn spinner(essential: bool) -> El {
    el().key("spinner").size(16.0, 16.0).pixel_snap(false)
        .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: &DOTS, essential })
}

fn set_wall_clock<S: 'static>(rt: &mut Runtime<S>, secs: f64) {
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(secs));
}

/// One loop-only step as `RUNE_LOOP_CHECK=1` runs it: the step says what it would draw, an
/// ordinary frame draws instead, and the two must agree instance for instance.
#[track_caller]
fn checked_step<S: 'static>(rt: &mut Runtime<S>, dt: f64, label: &str) {
    assert_eq!(rt.core_mut().loop_step_checked(dt), Err(CHECKED), "{label}: the step refused");
    rt.frame(dt);
    assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "{label}: the step and the ordinary frame differ");
}

/// The next paced wake, as seconds from now.
#[track_caller]
fn until_wake<S: 'static>(rt: &Runtime<S>) -> f64 {
    rt.wake_deadline().expect("a paced loop arms a wake") - rt.clock
}

fn dot_alphas<S: 'static>(rt: &Runtime<S>) -> Vec<f32> {
    rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] <= 5.0).map(|q| q.params[3]).collect()
}

fn el_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no element {key}")).rect
}

#[test]
fn essential_dot_cycle_animates_wakes_and_steps_under_reduced_motion() {
    type S = (bool, bool);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.0);
        el().size(80.0, 80.0).child(spinner(s.1))
    }
    let make = |reduced, essential| Runtime::new((reduced, essential), view, (80.0, 80.0), Env::new(true, 1.0));

    // Not essential: reduced motion holds the dots, arms no wake, and leaves a step no loop.
    let mut held = make(true, false);
    assert!(!held.frame(0.0));
    assert_eq!(held.wake_deadline(), None);
    assert_eq!(dot_alphas(&held), vec![0.4, 0.64, 0.4], "each dot holds its still opacity");
    assert_eq!(held.core_mut().loop_step_checked(DT), Err("no loop"));
    held.frame(0.5);
    assert_eq!(dot_alphas(&held), vec![0.4, 0.64, 0.4]);

    // Essential: the same wakes, steps and pictures as a window that doesn't reduce motion.
    let (mut kept, mut free) = (make(true, true), make(false, false));
    assert!(!kept.frame(0.0) && !free.frame(0.0), "a paced cycle sleeps between timer wakes");
    assert!(kept.reduced_motion() && !free.reduced_motion());
    assert!((until_wake(&kept) - DT).abs() < 1e-9, "it runs at its own 30 Hz");
    assert!((kept.ambient.expect("ambient interval") - DT as f32).abs() < 1e-6);
    let mut last = dot_alphas(&kept);
    for step in 0..12 {
        let dt = until_wake(&kept);
        checked_step(&mut kept, dt, &format!("essential dot cycle step {step}"));
        free.frame(dt);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&kept.instances), bytemuck::cast_slice::<_, u8>(&free.instances), "step {step}: reduced motion changes nothing an essential cycle draws");
        let now = dot_alphas(&kept);
        assert_ne!(now, last, "step {step}: the sweep moved");
        assert_eq!(now[1], 0.64, "the steady dot holds");
        last = now;
    }

    // On the wall clock the step runs for real: three dots patched, no paint.
    let mut live = make(true, true);
    set_wall_clock(&mut live, 0.0);
    assert!(!live.frame(0.0));
    let (paint0, before) = (live.core().paint_count(), dot_alphas(&live));
    for step in 0..4 {
        let due = live.wake_deadline().expect("wake re-armed");
        set_wall_clock(&mut live, due + 0.001);
        let patched = live.core_mut().loop_step(DT).unwrap_or_else(|why| panic!("step {step} refused: {why}"));
        assert_eq!(patched.len(), 3, "step {step}: only the dots are patched");
    }
    assert_eq!(live.core().paint_count(), paint0, "loop-only steps skip the paint walk");
    assert_ne!(dot_alphas(&live), before);
    assert!(live.wake_deadline().is_some_and(|w| w > live.clock), "the next wake is armed");

    // The web's tick (`paint_cycle_tick`) takes it too, and leaves a held cycle alone.
    for (essential, ticks) in [(true, true), (false, false)] {
        let mut web = make(true, essential);
        set_wall_clock(&mut web, 0.0);
        web.frame(0.0);
        set_wall_clock(&mut web, DT + 0.001);
        assert_eq!(web.core_mut().paint_cycle_tick(), ticks, "essential={essential}");
    }
}

#[test]
fn essential_cycle_and_rotation_step_under_reduced_motion() {
    fn view(essential: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(true);
        let dot = el().key("dot").size(8.0, 8.0).fill(Color::WHITE).a11y_hidden()
            .looping(LoopSpec::cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }).essential(*essential));
        let spin = icon(&ARC, 16.0).key("spin").color(Color::WHITE)
            .looping(LoopSpec::rotation(0.9).fps(30.0).essential(*essential));
        col().w_full().h_full().gap(8.0).padding(12.0).fill(Color::BLACK).child(dot).child(spin)
    }
    let glyph_turn = |rt: &Runtime<bool>| rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Glyph)).expect("the arc").params[0];
    let phase = |rt: &Runtime<bool>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().loop_phase;

    let mut held = Runtime::new(false, view, (160.0, 120.0), Env::new(true, 1.0));
    assert!(!held.frame(0.0));
    assert_eq!(held.wake_deadline(), None, "held loops arm no wake");
    assert_eq!(glyph_turn(&held), 0.0);
    assert_eq!((phase(&held, "dot"), phase(&held, "spin")), (Some(0.0), Some(0.0)), "held loops report their calm pose");
    assert_eq!(held.core_mut().loop_step_checked(DT), Err("no loop"), "held loops are not loops a step waits on");

    let mut kept = Runtime::new(true, view, (160.0, 120.0), Env::new(true, 1.0));
    assert!(!kept.frame(0.0));
    assert!((until_wake(&kept) - DT).abs() < 1e-9);
    let mut turned = false;
    for step in 0..12 {
        let dt = until_wake(&kept);
        checked_step(&mut kept, dt, &format!("essential cycle + rotation step {step}"));
        turned |= glyph_turn(&kept) > 0.0;
    }
    assert!(turned, "the arc turned");
    assert!(phase(&kept, "spin").is_some_and(|p| p > 0.0), "an essential loop reports its running phase");

    let mut live = Runtime::new(true, view, (160.0, 120.0), Env::new(true, 1.0));
    set_wall_clock(&mut live, 0.0);
    assert!(!live.frame(0.0));
    let paint0 = live.core().paint_count();
    let due = live.wake_deadline().expect("wake armed");
    set_wall_clock(&mut live, due + 0.001);
    let patched = live.core_mut().loop_step(DT).expect("essential cycle and rotation step loop-only under reduced motion");
    assert_eq!(patched.len(), 2, "the cycle's box and the arc's glyph");
    assert_eq!(live.core().paint_count(), paint0);
    assert!(glyph_turn(&live) > 0.0);
}

/// An essential spinner among loops reduced motion holds: a skeleton's cycle, a loader's
/// rotation, a pulsing scale and an indeterminate bar's slide.
#[derive(Clone, Copy)]
struct Mixed {
    pulse: bool,
    slide: bool,
}

fn mixed_view(s: &Mixed, cx: &mut Cx<Mixed>) -> El {
    cx.reduced_motion(true);
    let skeleton = el().key("skeleton").size(60.0, 8.0).fill(Color::WHITE).a11y_hidden()
        .cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 });
    let loader = icon(&ARC, 16.0).key("loader").color(Color::WHITE).looping(LoopSpec::rotation(0.9).fps(30.0));
    let mut pulse = el().key("pulse").size(20.0, 20.0).fill(Color::WHITE);
    if s.pulse { pulse = pulse.looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.0)); }
    let mut bar = el().key("bar").size(20.0, 8.0).fill(Color::WHITE);
    if s.slide { bar = bar.looping(LoopSpec::slide(1.4, [0.0, 0.0], [2.0, 0.0])); }
    col().size(200.0, 160.0).gap(8.0).padding(12.0).fill(Color::BLACK)
        .child(spinner(true)).child(skeleton).child(loader).child(pulse)
        .child(el().key("track").size(100.0, 8.0).clip_soft(0.0).child(bar))
}

#[test]
fn held_loops_beside_an_essential_spinner_leave_it_stepping_loop_only() {
    let mut rt = Runtime::new(Mixed { pulse: true, slide: true }, mixed_view, (200.0, 160.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "only the essential spinner asks for frames, on its timer");
    assert!((until_wake(&rt) - DT).abs() < 1e-9);
    let held = (el_rect(&rt, "pulse"), el_rect(&rt, "bar"));
    assert!((held.0[2] - 10.0).abs() < 0.01, "the scale holds its low pose: {:?}", held.0);
    for step in 0..10 {
        let dt = until_wake(&rt);
        checked_step(&mut rt, dt, &format!("mixed step {step}"));
    }
    assert_eq!((el_rect(&rt, "pulse"), el_rect(&rt, "bar")), held, "held loops hold still");

    let mut live = Runtime::new(Mixed { pulse: true, slide: true }, mixed_view, (200.0, 160.0), Env::new(true, 1.0));
    set_wall_clock(&mut live, 0.0);
    assert!(!live.frame(0.0));
    let paint0 = live.core().paint_count();
    set_wall_clock(&mut live, DT + 0.001);
    let patched = live.core_mut().loop_step(DT).expect("held loops must not refuse the spinner's step");
    assert_eq!(patched.len(), 3, "only the spinner's dots");
    assert_eq!(live.core().paint_count(), paint0);
}

#[test]
fn a_held_loop_its_element_drops_lands_at_rest_and_leaves_the_spinner_stepping() {
    for (label, key, drop_loop) in [
        ("scale", "pulse", (|s: &mut Mixed| s.pulse = false) as fn(&mut Mixed)),
        ("slide", "bar", |s: &mut Mixed| s.slide = false),
    ] {
        let mut rt = Runtime::new(Mixed { pulse: true, slide: true }, mixed_view, (200.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for step in 0..3 {
            let dt = until_wake(&rt);
            checked_step(&mut rt, dt, &format!("{label}: before the loop is dropped, step {step}"));
        }
        let held = el_rect(&rt, key);

        // The node stays and drops its loop. Reduced motion lands a held track's envelope in the
        // commit, so the commit's frame draws it at rest and the next wake steps loop-only again.
        rt.update(move |s, _| drop_loop(s));
        let dt = until_wake(&rt);
        rt.frame(dt);
        let rest = el_rect(&rt, key);
        assert_ne!(rest, held, "{label}: it left its held pose in the commit's frame");
        for step in 0..8 {
            let dt = until_wake(&rt);
            checked_step(&mut rt, dt, &format!("{label}: after the drop, step {step}"));
            assert_eq!(el_rect(&rt, key), rest, "{label}: at rest it holds");
        }
    }
}

#[test]
fn a_slide_pair_glides_only_when_both_halves_run() {
    type S = (bool, bool);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(true);
        let spec = |to: f32, essential: bool| LoopSpec::slide(1.2, [0.0, 0.0], [to, 0.0]).easing(Easing::LINEAR).essential(essential);
        let counter = el().key("counter").size(80.0, 24.0).looping(spec(-1.0, s.1))
            .child(el().key("label").size(80.0, 24.0).fill(Color::WHITE));
        el().size(200.0, 80.0).fill(Color::BLACK).child(
            el().key("window").absolute(10.0, 10.0).size(80.0, 24.0).clip_fade(12.0, 0.0, 12.0, 0.0).looping(spec(1.0, s.0)).child(counter),
        )
    }
    let make = |s: S| Runtime::new(s, view, (200.0, 80.0), Env::new(true, 1.0));
    let frame = 1.0 / 60.0;

    // Both essential: the shimmer runs, and steps loop-only, as it does without reduced motion.
    let mut both = make((true, true));
    assert!(both.frame(0.0), "an essential display-rate slide asks for frames");
    assert!(both.frame(frame));
    let (label0, window0) = (el_rect(&both, "label"), el_rect(&both, "window"));
    let mut checked = 0;
    for step in 0..12 {
        let res = both.core_mut().loop_step_checked(frame);
        assert_ne!(res, Err("a loop that isn't a cycle, a rotation or a window"), "step {step}: the pair must record its window");
        both.frame(frame);
        if let Some(diff) = both.core_mut().loop_checked() {
            assert_eq!(diff, (0, 0.0), "step {step}: the step and the ordinary frame differ");
            checked += 1;
        }
    }
    assert!(checked >= 10, "an essential pair steps loop-only under reduced motion ({checked}/12)");
    assert!(el_rect(&both, "window")[0] > window0[0] + 1.0, "the window swept");
    assert!((el_rect(&both, "label")[0] - label0[0]).abs() < 0.01, "the copy stays put under it");

    // One essential half: that half moves alone, drawn by ordinary frames only.
    for (s, moving, still) in [((true, false), "window", "counter"), ((false, true), "counter", "window")] {
        let mut mixed = make(s);
        assert!(mixed.frame(0.0), "{s:?}: the essential half asks for frames");
        mixed.frame(frame);
        // The held half sits at its sweep's midpoint, relative to what carries it.
        let own = |rt: &Runtime<S>, key: &str| el_rect(rt, key)[0] - if key == "counter" { el_rect(rt, "window")[0] } else { 0.0 };
        let (moved0, still0) = (own(&mixed, moving), own(&mixed, still));
        for step in 0..12 {
            assert_eq!(mixed.core_mut().loop_step_checked(frame), Err("a loop that isn't a cycle, a rotation or a window"), "{s:?} step {step}");
            assert!(mixed.frame(frame));
            assert_eq!(mixed.core_mut().loop_checked(), None);
        }
        assert!((own(&mixed, moving) - moved0).abs() > 1.0, "{s:?}: the essential half sweeps");
        assert_eq!(own(&mixed, still), still0, "{s:?}: the held half holds its midpoint");
    }

    // Neither: the pair holds its midpoints and sleeps.
    let mut neither = make((false, false));
    assert!(!neither.frame(0.0));
    assert_eq!(neither.wake_deadline(), None);
    assert_eq!(neither.core_mut().loop_step_checked(frame), Err("no loop"));
}

#[test]
fn settle_lands_an_essential_finite_track_and_reduced_motion_does_not() {
    type S = (bool, u32);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(true);
        let spec = LoopSpec::slide(0.5, [-1.0, 0.0], [3.0, 0.0]).easing(Easing::LINEAR).essential(s.0);
        let bar = el().key("bar").w(25.0).h(8.0).fill(Color::WHITE).looping(spec).loop_times(2);
        col().size(120.0, 40.0).child(el().size(100.0, 8.0).clip_soft(0.0).child(bar))
            .child(el().key("other").size(4.0 + s.1 as f32, 4.0))
    }
    let bar = |rt: &Runtime<S>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("bar")).unwrap();
    let at = |rt: &Runtime<S>, x: f32| (bar(rt).rect[0] - x).abs() < 0.05;

    // Not essential: reduced motion lands it at its end pose at once.
    let mut held = Runtime::new((false, 0), view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(!held.frame(0.0));
    assert!(at(&held, 75.0) && bar(&held).loop_phase == Some(1.0));

    // Essential: it plays its two sweeps out under reduced motion, through commits that land nothing.
    let mut kept = Runtime::new((true, 0), view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(kept.frame(0.0));
    assert!(at(&kept, -25.0));
    assert!(kept.frame(0.25));
    assert!(at(&kept, 25.0), "midway through sweep 1: {:?}", bar(&kept).rect);
    kept.update(|s, _| s.1 += 1);
    assert!(kept.frame(0.25));
    assert!(at(&kept, -25.0), "an ordinary commit under reduced motion doesn't land it: {:?}", bar(&kept).rect);
    assert!(kept.frame(0.25));
    assert!(!kept.frame(0.25), "it plays out and rests");
    assert!(at(&kept, 75.0) && bar(&kept).loop_phase == Some(1.0));

    // `tx.settle()` lands every finite track, essential or not.
    let mut settled = Runtime::new((true, 0), view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(settled.frame(0.0));
    assert!(settled.frame(0.25));
    assert!(at(&settled, 25.0));
    settled.update(|s, tx| { s.1 += 1; tx.settle(); });
    assert!(!settled.frame(0.0), "a settle finishes the essential finite slide");
    assert!(at(&settled, 75.0) && bar(&settled).loop_phase == Some(1.0), "{:?}", bar(&settled).rect);
    assert_eq!(settled.wake_deadline(), None);
}

#[test]
fn essential_marquee_steps_loop_only_under_reduced_motion_and_a_held_one_holds_still() {
    // What an indeterminate progress bar builds: one sideways slide under a clipped track.
    fn view(essential: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(true);
        let spec = LoopSpec::slide(1.4, [-1.0, 0.0], [4.0, 0.0]).essential(*essential);
        el().size(200.0, 40.0).fill(Color::BLACK).child(
            el().key("track").absolute(20.0, 16.0).size(160.0, 8.0).clip_soft(0.0)
                .child(el().key("fill").size(40.0, 8.0).fill(Color::WHITE).looping(spec)),
        )
    }
    let frame = 1.0 / 60.0;

    let mut held = Runtime::new(false, view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(!held.frame(0.0));
    assert_eq!(held.wake_deadline(), None);
    let rest = el_rect(&held, "fill");
    assert!((rest[0] - 80.0).abs() < 0.01, "a held slide rests at its sweep's midpoint: {rest:?}");
    assert_eq!(held.core_mut().loop_step_checked(frame), Err("no loop"));
    held.frame(0.5);
    assert_eq!(el_rect(&held, "fill"), rest);

    let mut kept = Runtime::new(true, view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(kept.frame(0.0), "an essential display-rate slide asks for frames");
    assert!(kept.frame(frame));
    let start = el_rect(&kept, "fill");
    let mut checked = 0;
    for step in 0..30 {
        let res = kept.core_mut().loop_step_checked(frame);
        assert!(kept.frame(frame));
        match kept.core_mut().loop_checked() {
            Some(diff) => {
                assert_eq!(diff, (0, 0.0), "step {step}: the step and the ordinary frame differ");
                checked += 1;
            }
            None => assert_ne!(res, Err("not live"), "step {step}: reduced motion must not refuse an essential marquee"),
        }
    }
    assert!(checked >= 24, "an essential marquee steps loop-only under reduced motion ({checked}/30)");
    assert!(el_rect(&kept, "fill")[0] > start[0] + 1.0, "the segment swept");
}

#[test]
fn an_animated_icon_holds_still_under_reduced_motion_and_leaves_an_essential_spinner_stepping() {
    static TURN: crate::Icon = crate::Icon {
        name: "essential-loops-turn",
        view: 24.0,
        body: r#"<rect x="10" y="2" width="4" height="10" rx="2" fill="currentColor"><animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="0.5s" repeatCount="indefinite"/></rect>"#,
    };
    type S = (bool, Option<crate::AnimPlayback>);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.0);
        let mut ic = icon(&TURN, 24.0).key("ic").color(Color::WHITE);
        if let Some(playback) = s.1 { ic = ic.icon_playback(playback); }
        col().size(120.0, 80.0).gap(8.0).padding(8.0).fill(Color::BLACK).child(spinner(true)).child(ic)
    }

    // Reduced motion never advances an icon's clip: left to itself it rests, asked to play it is
    // paused, and an explicit seek shows one still pose. None is anything for a step to draw, so
    // the essential spinner beside it steps, and the step draws what the frame draws.
    for (label, playback) in [("auto", None), ("play", Some(crate::AnimPlayback::play().looping())), ("seek", Some(crate::AnimPlayback::progress(0.75)))] {
        let mut rt = Runtime::new((true, playback), view, (120.0, 80.0), Env::new(true, 1.0));
        assert!(!rt.frame(0.0), "{label}: only the spinner's timer asks for frames");
        assert!(rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)), "{label}: the icon draws");
        let step_dt = f64::from(DT as f32);
        for step in 0..8 {
            let dt = until_wake(&rt);
            let matches_step = step > 0 && (dt - step_dt).abs() < 1e-9;
            assert!((dt - DT).abs() < 1e-9 || matches_step, "{label} step {step}: the icon arms no wake of its own (dt={dt})");
            checked_step(&mut rt, dt, &format!("{label} step {step}"));
        }
    }
}

#[test]
fn essential_changes_nothing_while_motion_is_not_reduced() {
    type S = (u8, bool);
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let e = s.1;
        let body = match s.0 {
            // A dot cycle, a cycle and a rotation, all paced.
            0 => col().gap(8.0)
                .child(spinner(e))
                .child(el().key("dot").size(8.0, 8.0).fill(Color::WHITE).a11y_hidden()
                    .looping(LoopSpec::cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }).essential(e)))
                .child(icon(&ARC, 16.0).key("spin").color(Color::WHITE).looping(LoopSpec::rotation(0.9).fps(30.0).essential(e))),
            // A counter-sliding pair.
            1 => {
                let spec = |to: f32| LoopSpec::slide(1.2, [0.0, 0.0], [to, 0.0]).easing(Easing::LINEAR).essential(e);
                el().key("window").size(80.0, 24.0).clip_fade(12.0, 0.0, 12.0, 0.0).looping(spec(1.0))
                    .child(el().key("counter").size(80.0, 24.0).looping(spec(-1.0)).child(el().size(80.0, 24.0).fill(Color::WHITE)))
            }
            // A marquee, a pulsing scale and a finite slide.
            _ => col().gap(8.0)
                .child(el().size(160.0, 8.0).clip_soft(0.0)
                    .child(el().size(40.0, 8.0).fill(Color::WHITE).looping(LoopSpec::slide(1.4, [-1.0, 0.0], [4.0, 0.0]).essential(e))))
                .child(el().size(20.0, 20.0).fill(Color::WHITE).looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.0).essential(e)))
                .child(el().size(100.0, 8.0).clip_soft(0.0).child(el().w(25.0).h(8.0).fill(Color::WHITE)
                    .looping(LoopSpec::slide(0.5, [-1.0, 0.0], [3.0, 0.0]).essential(e)).loop_times(2))),
        };
        el().size(200.0, 120.0).padding(12.0).fill(Color::BLACK).child(body)
    }
    for kind in 0..3u8 {
        let make = |e| Runtime::new((kind, e), view, (200.0, 120.0), Env::new(true, 1.0));
        let (mut on, mut off) = (make(true), make(false));
        assert_eq!(on.frame(0.0), off.frame(0.0), "kind {kind}");
        let mut checked = 0;
        for step in 0..40 {
            assert_eq!(on.wake_deadline(), off.wake_deadline(), "kind {kind} step {step}: the same wake");
            let dt = on.wake_deadline().map_or(1.0 / 60.0, |due| due - on.clock);
            let asked = on.core_mut().loop_step_checked(dt);
            assert_eq!(asked, off.core_mut().loop_step_checked(dt), "kind {kind} step {step}: the same answer from a step");
            assert_eq!(on.frame(dt), off.frame(dt), "kind {kind} step {step}");
            let found = on.core_mut().loop_checked();
            assert_eq!(found, off.core_mut().loop_checked(), "kind {kind} step {step}: the same parity");
            if let Some((differ, worst)) = found {
                assert!(differ == 0 && worst < 1e-6, "kind {kind} step {step}: {differ} instances differ, by {worst} at most");
                checked += 1;
            }
            assert_eq!(bytemuck::cast_slice::<_, u8>(&on.instances), bytemuck::cast_slice::<_, u8>(&off.instances), "kind {kind} step {step}: the same picture");
        }
        if kind < 2 {
            assert!(checked >= 30, "kind {kind}: both took loop-only steps ({checked}/40)");
        }
    }
}

#[test]
fn the_web_tick_carries_on_beside_held_loops_and_after_one_is_dropped() {
    let mut rt = Runtime::new(Mixed { pulse: true, slide: true }, mixed_view, (200.0, 160.0), Env::new(true, 1.0));
    rt.core_mut().frame.set_test_clock(crate::ManualClock::new(120.0));
    let seek = |rt: &mut Runtime<Mixed>, to: f64| rt.core_mut().frame.test_clock_mut().unwrap().seek(to);
    assert!(!rt.frame(0.0));
    // Resting beside held loops, each wake is a tick: no ordinary frame, the dots resampled.
    let paint0 = rt.core().paint_count();
    let before = dot_alphas(&rt);
    for tick in 0..4 {
        let due = rt.wake_deadline().expect("a wake is armed");
        seek(&mut rt, due + 0.001);
        assert!(rt.core_mut().paint_cycle_tick(), "tick {tick}: held-still loops must not refuse the tick");
    }
    assert_eq!(rt.core().paint_count(), paint0);
    assert_ne!(dot_alphas(&rt), before);

    // The pulse drops its loop: the commit's ordinary frame draws it at rest, and ticks carry on.
    let held = el_rect(&rt, "pulse");
    rt.update(|s, _| s.pulse = false);
    let due = rt.wake_deadline().expect("a wake is armed");
    seek(&mut rt, due + 0.001);
    rt.frame(DT);
    let rested = el_rect(&rt, "pulse");
    assert_ne!(rested, held, "the dropped loop left its held pose in the commit's frame");
    let paint1 = rt.core().paint_count();
    for tick in 0..4 {
        let due = rt.wake_deadline().expect("a wake is armed");
        seek(&mut rt, due + 0.001);
        assert!(rt.core_mut().paint_cycle_tick(), "tick {tick} after the drop");
    }
    assert_eq!(rt.core().paint_count(), paint1);
    assert_eq!(el_rect(&rt, "pulse"), rested);
}

#[test]
fn reduced_motion_without_an_essential_loop_refuses_steps_while_anything_else_moves() {
    fn view(lit: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(true);
        let skeleton = el().key("skeleton").size(60.0, 8.0).fill(Color::WHITE).a11y_hidden()
            .cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 });
        let loader = icon(&ARC, 16.0).key("loader").color(Color::WHITE).looping(LoopSpec::rotation(0.9).fps(30.0));
        let fade = el().key("fade").size(40.0, 40.0).fill(Color::WHITE).opacity(if *lit { 1.0 } else { 0.3 });
        col().size(200.0, 120.0).gap(8.0).padding(12.0).fill(Color::BLACK).child(skeleton).child(loader).child(fade)
    }
    let frame = 1.0 / 60.0;
    let mut rt = Runtime::new(false, view, (200.0, 120.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert_eq!(rt.core_mut().loop_step_checked(frame), Err("no loop"), "at rest, held loops are no loops");
    assert!(!rt.core_mut().paint_cycle_tick());

    // Reduced motion keeps opacity's short fade. While it runs nothing may step.
    rt.update(|lit, _| *lit = true);
    assert!(rt.frame(frame), "the fade runs");
    let mut refused = Vec::new();
    while rt.animating {
        refused.push(rt.core_mut().loop_step_checked(frame));
        assert!(!rt.core_mut().paint_cycle_tick());
        rt.frame(frame);
        assert_eq!(rt.core_mut().loop_checked(), None, "no step was compared");
        assert!(refused.len() < 120, "the fade never ended");
    }
    assert!(refused.len() >= 3, "the fade spans several frames ({})", refused.len());
    assert!(refused.iter().all(|r| *r == Err("not live")), "a window that didn't opt in refuses as it always did: {refused:?}");
    assert_eq!(rt.core_mut().loop_step_checked(frame), Err("no loop"));
}

/// A loop reduced motion holds, in a clipped track, with or without an essential spinner.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeldKind {
    Scale,
    Slide,
    /// Played out: reduced motion lands it at its end pose.
    FiniteSlide,
    /// Held at its sweep's midpoint, which is outside the track's clip; at rest it is inside.
    ClippedSlide,
}

#[derive(Clone, Copy)]
struct Settle {
    kind: HeldKind,
    looping: bool,
    essential: bool,
    spinner: bool,
    fade: bool,
}

fn settle_view(s: &Settle, cx: &mut Cx<Settle>) -> El {
    cx.reduced_motion(true);
    let mut held = el().key("held").size(20.0, 8.0).fill(Color::WHITE);
    if s.looping {
        held = match s.kind {
            HeldKind::Scale => held.looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.0).essential(s.essential)),
            HeldKind::Slide => held.looping(LoopSpec::slide(1.4, [0.0, 0.0], [2.0, 0.0]).essential(s.essential)),
            HeldKind::FiniteSlide => held.looping(LoopSpec::slide(0.5, [0.0, 0.0], [3.0, 0.0])).loop_times(2),
            HeldKind::ClippedSlide => held.looping(LoopSpec::slide(1.4, [2.0, 0.0], [10.0, 0.0])),
        };
    }
    let mut root = col().size(200.0, 120.0).gap(8.0).padding(12.0).fill(Color::BLACK);
    if s.spinner { root = root.child(spinner(true)); }
    root.child(el().key("track").size(100.0, 8.0).clip_soft(0.0).child(held))
        .child(el().key("fade").size(20.0, 20.0).fill(Color::WHITE).opacity(if s.fade { 1.0 } else { 0.3 }))
}

fn near(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.01)
}

#[test]
fn a_held_loop_its_element_drops_lands_at_rest_and_an_essential_one_eases_there() {
    for kind in [HeldKind::Scale, HeldKind::Slide, HeldKind::FiniteSlide, HeldKind::ClippedSlide] {
        // No spinner; a spinner Rune paints and wakes for; a spinner Core Animation draws, which
        // arms no wake at all. Coming to rest may lean on none of them.
        for (spinner, native) in [(false, false), (true, false), (true, true)] {
            let label = format!("{kind:?} spinner={spinner} native={native}");
            let make = |looping: bool, essential: bool| {
                let mut rt = Runtime::new(Settle { kind, looping, essential, spinner, fade: false }, settle_view, (200.0, 120.0), Env::new(true, 1.0));
                rt.core_mut().paint.set_native_dot_cycles(native);
                rt
            };
            let mut rested = make(false, false);
            rested.frame(0.0);
            let rest = el_rect(&rested, "held");
            let quiet = !spinner || native;

            // Held: the commit that drops the loop lands it, and its frame draws it at rest.
            let mut rt = make(true, false);
            assert!(!rt.frame(0.0), "{label}: held, nothing asks for display frames");
            if native { assert_eq!(rt.core().paint.host_dot_cycles().len(), 1, "{label}: the spinner is offloaded"); }
            if quiet { assert_eq!(rt.wake_deadline(), None, "{label}: nothing wakes the window"); }
            let held = el_rect(&rt, "held");
            assert!(!near(held, rest), "{label}: the held pose is not the resting one: {held:?}");
            rt.update(|s, _| s.looping = false);
            let mut frames = 0;
            let mut asked = rt.frame(1.0 / 60.0);
            assert!(near(el_rect(&rt, "held"), rest), "{label}: at rest in the commit's frame: {:?}", el_rect(&rt, "held"));
            assert!(rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && near(q.rect, rest)), "{label}: and drawn there");
            while asked {
                asked = rt.frame(1.0 / 60.0);
                frames += 1;
                assert!(frames < 60, "{label}: it never stopped asking for frames");
            }
            if quiet { assert_eq!(rt.wake_deadline(), None, "{label}: rested, nothing wakes the window"); }
            assert!(near(el_rect(&rt, "held"), rest), "{label}: it stays at rest");

            // Essential: reduced motion doesn't hold it, so dropped it eases to rest as it does
            // without reduced motion, on frames it asks for.
            if kind == HeldKind::Scale || kind == HeldKind::Slide {
                let mut rt = make(true, true);
                assert!(rt.frame(0.0), "{label}: essential, it runs");
                rt.frame(0.25);
                rt.update(|s, _| s.looping = false);
                let mut poses = vec![el_rect(&rt, "held")];
                while rt.frame(1.0 / 60.0) {
                    poses.push(el_rect(&rt, "held"));
                    assert!(poses.len() < 120, "{label}: the essential loop never rested: {poses:?}");
                }
                poses.push(el_rect(&rt, "held"));
                let moved = poses.windows(2).filter(|w| !near(w[0], w[1])).count();
                assert!(moved >= 5, "{label}: an essential loop eases to rest ({moved} moves): {poses:?}");
                let last = *poses.last().unwrap();
                assert!(last.iter().zip(&rest).all(|(a, b)| (a - b).abs() < 0.05), "{label}: and ends at rest: {last:?}");
            }
        }
    }
}

#[test]
fn an_essential_spinner_waits_out_an_opacity_fade_under_reduced_motion() {
    let start = Settle { kind: HeldKind::Scale, looping: false, essential: false, spinner: true, fade: false };
    let mut rt = Runtime::new(start, settle_view, (200.0, 120.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    for step in 0..3 {
        let dt = until_wake(&rt);
        checked_step(&mut rt, dt, &format!("before the fade, step {step}"));
    }
    // Reduced motion keeps opacity's short fade. Its track records no slot under reduced motion,
    // so the spinner's step refuses for as long as it runs, and ordinary frames draw both.
    rt.update(|s, _| s.fade = true);
    assert!(rt.frame(1.0 / 60.0), "the fade runs");
    let mut refused = Vec::new();
    while rt.animating {
        refused.push(rt.core_mut().loop_step_checked(1.0 / 60.0));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core_mut().loop_checked(), None, "a refused step is never compared");
        assert!(refused.len() < 120, "the fade never ended");
    }
    assert!(refused.len() >= 3, "the fade spans several frames ({})", refused.len());
    assert!(refused.iter().all(|r| *r == Err("motion: a track")), "{refused:?}");
    for step in 0..6 {
        let dt = until_wake(&rt);
        checked_step(&mut rt, dt, &format!("after the fade, step {step}"));
    }
}

/// The motion audit's cells (`scripts/motion-audit/scenarios/essential-loops.sh`): essential
/// indicators beside held loops under reduced motion, a held loop dropped, and reduced motion
/// switched on and off under them.
#[derive(Clone, Copy)]
struct Audit {
    reduced: bool,
    pulse: bool,
    slide: bool,
}

fn audit_view(s: &Audit, cx: &mut Cx<Audit>) -> El {
    cx.reduced_motion(s.reduced);
    let shimmer = |to: f32| LoopSpec::slide(1.2, [0.0, 0.0], [to, 0.0]).easing(Easing::LINEAR).essential(true);
    let working = el().key("working").size(80.0, 16.0).child(el().key("label").size(80.0, 16.0).fill(Color { r: 0.3, g: 0.3, b: 0.3, a: 1.0 }))
        .child(el().key("sheen").absolute(0.0, 0.0).size(80.0, 16.0).clip_fade(12.0, 0.0, 12.0, 0.0).looping(shimmer(1.0))
            .child(el().key("lit").size(80.0, 16.0).looping(shimmer(-1.0)).child(el().size(80.0, 16.0).fill(Color::WHITE))));
    let loader = icon(&ARC, 16.0).key("loader").color(Color::WHITE).looping(LoopSpec::rotation(0.9).fps(30.0).essential(true));
    let skeleton = el().key("skeleton").size(60.0, 8.0).fill(Color::WHITE).a11y_hidden()
        .cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 });
    let mut pulse = el().key("pulse").size(20.0, 20.0).fill(Color::WHITE);
    if s.pulse { pulse = pulse.looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.0)); }
    let mut bar = el().key("bar").size(20.0, 8.0).fill(Color::WHITE);
    if s.slide { bar = bar.looping(LoopSpec::slide(1.4, [0.0, 0.0], [2.0, 0.0])); }
    col().size(240.0, 200.0).gap(8.0).padding(12.0).fill(Color::BLACK)
        .child(spinner(true)).child(loader).child(working).child(skeleton).child(pulse)
        .child(el().key("track").size(100.0, 8.0).clip_soft(0.0).child(bar))
}

fn record_audit(cell: &'static str) -> crate::motion_gate::Recording {
    let start = Audit { reduced: cell != "toggle", pulse: true, slide: true };
    let mut run = crate::motion_gate::Run::new(Runtime::new(start, audit_view, (240.0, 200.0), Env::new(true, 1.0)), 120.0);
    run.idle(0.3);
    run.step();
    match cell {
        // Essential indicators run beside held loops, and nothing else moves.
        "steady" => run.play(2.0),
        // Held loops dropped by elements that stay: reduced motion lands them at rest at once.
        "drop-held" => {
            run.play(0.4);
            run.act("drop the held pulse", |rt| rt.update(|s, _| s.pulse = false));
            run.play(0.6);
            run.act("drop the held slide", |rt| rt.update(|s, _| s.slide = false));
            run.play(0.8);
        }
        // Reduced motion switched on, then off: essential loops keep their phase through both.
        _ => {
            run.play(0.6);
            run.act("reduce motion", |rt| rt.update(|s, _| s.reduced = true));
            run.play(0.8);
            run.act("restore motion", |rt| rt.update(|s, _| s.reduced = false));
            run.play(0.8);
        }
    }
    run.rec
}

#[test]
fn essential_loops_motion_gate() {
    crate::motion_gate::gate_rows(
        ["steady", "drop-held", "toggle"].into_iter().map(|cell| {
            (format!("essential-loops/{cell}"), Box::new(move || record_audit(cell)) as crate::motion_gate::Job)
        }).collect(),
        // Switching reduced motion on holds every loop that isn't essential at its calm pose in
        // that frame: that is what it is for. The essential spinner, loader and shimmer in the
        // same cell must not show up here.
        &[
            AllowRow::new("loop-jump", "skeleton", "essential-loops/toggle", "reduced motion turning on holds a loop that isn't essential").max(1),
            AllowRow::new("loop-jump", "pulse", "essential-loops/toggle", "reduced motion turning on holds a loop that isn't essential").max(1),
            AllowRow::new("loop-jump", "track/bar", "essential-loops/toggle", "reduced motion turning on holds a loop that isn't essential").max(1),
            // Dropping a held loop lands it at rest in the commit's frame: under reduced motion its
            // envelope snaps (four edges of the scaled box, one of the slid bar).
            AllowRow::new("jump", "pulse", "essential-loops/drop-held", "reduced motion lands a dropped held loop at rest at once").max(4),
            AllowRow::new("jump", "track/bar", "essential-loops/drop-held", "reduced motion lands a dropped held loop at rest at once").max(1),
        ],
    );
}
