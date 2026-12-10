//! Essential loops (`LoopSpec::essential`, `DotCycle::essential`): indicators of ongoing work
//! that keep running while the window reduces motion, on the same loop-only steps they take
//! without it. Every other loop stays held, and a held loop beside one costs it nothing.

use std::time::Duration;

use super::*;
use crate::el::icon;
use crate::render::{KIND_GLYPH, KIND_RECT};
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
    rt.instances.iter().filter(|q| q.params[1] == KIND_RECT && q.rect[2] <= 5.0).map(|q| q.params[3]).collect()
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
    let glyph_turn = |rt: &Runtime<bool>| rt.instances.iter().find(|q| q.params[1] == KIND_GLYPH).expect("the arc").params[0];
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
fn a_held_loop_cooling_beside_an_essential_spinner_takes_ordinary_frames_until_it_rests() {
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

        // The node stays and drops its loop: the track cools from its held pose to rest, which a
        // step can't draw. Every frame of the cool-down is an ordinary one.
        rt.update(move |s, _| drop_loop(s));
        let dt = until_wake(&rt);
        rt.frame(dt);
        let mut cooling = Vec::new();
        let mut poses = vec![el_rect(&rt, key)];
        loop {
            let dt = until_wake(&rt);
            match rt.core_mut().loop_step_checked(dt) {
                Err(CHECKED) => break,
                Err(why) => cooling.push(why),
                Ok(_) => panic!("{label}: a checked step never applies"),
            }
            rt.frame(dt);
            assert_eq!(rt.core_mut().loop_checked(), None, "{label}: a refused step is never compared");
            poses.push(el_rect(&rt, key));
            assert!(cooling.len() < 120, "{label}: the cool-down never ended: {cooling:?}");
        }
        assert_eq!(cooling.first(), Some(&"a held loop still cooling"), "{label}: {cooling:?}");
        assert!(cooling.len() >= 3, "{label}: the cool-down spans several ordinary frames: {cooling:?}");
        assert!(poses.windows(2).any(|w| w[0] != w[1]), "{label}: the held pose moved while it cooled: {poses:?}");
        assert_ne!(*poses.last().unwrap(), held, "{label}: it cooled to rest");

        // Rested, the step that was just checked matches, and so does every one after it.
        let dt = until_wake(&rt);
        rt.frame(dt);
        assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "{label}: first step after the cool-down");
        for step in 0..6 {
            let dt = until_wake(&rt);
            checked_step(&mut rt, dt, &format!("{label}: after the cool-down, step {step}"));
        }
        assert_eq!(el_rect(&rt, key), *poses.last().unwrap(), "{label}: at rest it holds");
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