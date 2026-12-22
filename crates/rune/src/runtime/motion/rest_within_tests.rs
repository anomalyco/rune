//! End-to-end `Live::smooth(...).rest_within(...)` tests covering #4546.
use super::*;
use crate::el::{col, el};
use crate::{AnimExt, El, Env, Live, Runtime, Spring, Tx};
use rune_motion::{Vec2, prop};
use std::time::Duration;

const DT: f64 = 1.0 / 120.0;

#[derive(Clone, Copy)]
enum Mode {
    Default,
    BindingThreshold(f32),
    AnimThreshold(f32),
    HalfDevicePxFromEnv,
}

struct StripApp {
    offset: Live<[f32; 2]>,
    mode: Mode,
}

fn strip_view(s: &StripApp, cx: &mut Cx<StripApp>) -> El {
    let spring = Spring::new(0.3, 0.0);
    let binding = match s.mode {
        Mode::Default => s.offset.smooth(spring),
        Mode::BindingThreshold(t) => s.offset.smooth(spring).rest_within(t),
        Mode::AnimThreshold(t) => s.offset.smooth_with(spring.rest_within(t)),
        Mode::HalfDevicePxFromEnv => s.offset.smooth(spring).rest_within(0.5 / cx.env().scale),
    };
    col()
        .size(390.0, 200.0)
        .child(el().key("strip").size(390.0, 200.0).live_offset(binding))
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.iter_nodes().find(|n| n.named(key)).unwrap().id
}

fn measure_page_slide(scale: f32, mode: Mode) -> (usize, Vec<f32>, Vec2, Vec2) {
    let offset = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new(
        StripApp { offset: offset.clone(), mode },
        strip_view,
        (390.0, 200.0),
        Env::new(true, scale),
    );
    rt.frame(0.0);

    offset.snap([-390.0, 0.0]);
    rt.frame(DT);
    let id = node_id(&rt, "strip");
    assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::new(-390.0, 0.0)));
    assert!(!rt.animating);

    offset.set_with_velocity([0.0, 0.0], [0.0, 0.0]);
    let mut frames = 0;
    let mut xs = Vec::new();
    while frames < 240 {
        frames += 1;
        rt.frame(DT);
        xs.push(rt.scene.get(id, prop::OFFSET).unwrap().x);
        if !rt.animating {
            break;
        }
    }
    let pos = rt.scene.get(id, prop::OFFSET).unwrap();
    let vel = rt.scene.store().velocity(id, prop::OFFSET).unwrap();
    (frames, xs, pos, vel)
}

#[test]
fn live_offset_rest_within_cuts_subpixel_tail_and_lands_exact() {
    let scale = 2.0;
    let (def_frames, def_xs, def_pos, def_vel) = measure_page_slide(scale, Mode::Default);
    let (cus_frames, cus_xs, cus_pos, cus_vel) =
        measure_page_slide(scale, Mode::BindingThreshold(0.5 / scale));
    let (anim_frames, anim_xs, anim_pos, anim_vel) =
        measure_page_slide(scale, Mode::AnimThreshold(0.5 / scale));

    assert!(def_frames >= 80, "control default should keep fine tail: {def_frames}");
    assert!(
        def_frames - cus_frames >= 20,
        "half-px threshold should stop >= 20 frames earlier at 120 Hz: default={def_frames}, custom={cus_frames}"
    );
    let last_outside = cus_xs
        .iter()
        .rposition(|x| x.abs() >= 0.5 / scale)
        .expect("slide starts well outside half device pixel")
        + 1;
    assert!(
        cus_frames - last_outside <= 2,
        "must settle within <= 2 frames of last frame >= 0.5 device px: custom={cus_frames}, last_outside={last_outside}"
    );
    assert_eq!(anim_frames, cus_frames, "AnimExt::rest_within matches Binding::rest_within");
    assert_eq!(anim_xs, cus_xs);

    // Every in-flight frame prior to the settle frame matches the unmodified spring bit-for-bit.
    for i in 0..cus_frames - 1 {
        assert_eq!(cus_xs[i].to_bits(), def_xs[i].to_bits(), "frame {} diverged", i + 1);
    }

    assert_eq!((def_pos, def_vel), (Vec2::ZERO, Vec2::ZERO));
    assert_eq!((cus_pos, cus_vel), (Vec2::ZERO, Vec2::ZERO));
    assert_eq!((anim_pos, anim_vel), (Vec2::ZERO, Vec2::ZERO));
}

#[test]
fn invalid_live_rest_within_preserves_default_behavior() {
    let scale = 2.0;
    let (def_frames, def_xs, _, _) = measure_page_slide(scale, Mode::Default);
    for bad in [0.0, -0.0, -0.25, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let (frames, xs, pos, vel) = measure_page_slide(scale, Mode::BindingThreshold(bad));
        assert_eq!(frames, def_frames, "bad threshold {bad:?} must match default");
        assert_eq!(xs, def_xs);
        assert_eq!((pos, vel), (Vec2::ZERO, Vec2::ZERO));
    }
}

#[test]
fn live_offset_already_within_threshold_settles_at_exact_target() {
    let offset = Live::new([-0.1, 0.0]);
    let mut rt = Runtime::new(
        StripApp { offset: offset.clone(), mode: Mode::BindingThreshold(0.25) },
        strip_view,
        (390.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    offset.set([0.0, 0.0]);
    rt.frame(DT);
    let id = node_id(&rt, "strip");
    assert!(!rt.animating);
    assert!(!rt.scene.store().is_animating(id, prop::OFFSET));
    assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(rt.scene.store().velocity(id, prop::OFFSET), Some(Vec2::ZERO));
}

#[test]
fn live_pulse_delayed_return_honors_binding_rest_within() {
    #[derive(Clone, Copy)]
    enum PulseOrder {
        Default,
        BeforeRest,
        AfterRest,
    }
    struct PulseApp {
        offset: Live<[f32; 2]>,
        order: PulseOrder,
    }
    fn pulse_view(s: &PulseApp, _: &mut Cx<PulseApp>) -> El {
        let enter = Spring::new(0.15, 0.0);
        let leave = Spring::new(0.3, 0.0);
        let binding = match s.order {
            PulseOrder::Default => s.offset.smooth(enter).rest(leave),
            PulseOrder::BeforeRest => s.offset.smooth(enter).rest_within(0.25).rest(leave),
            PulseOrder::AfterRest => s.offset.smooth(enter).rest(leave).rest_within(0.25),
        };
        col().size(200.0, 100.0).child(el().key("p").size(40.0, 40.0).live_offset(binding))
    }
    let run_pulse = |order: PulseOrder| -> usize {
        let offset = Live::new([0.0, 0.0]);
        let mut rt = Runtime::new(
            PulseApp { offset: offset.clone(), order },
            pulse_view,
            (200.0, 100.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let id = node_id(&rt, "p");
        offset.pulse([300.0, 0.0], [0.0, 0.0], Duration::from_millis(50));
        let mut frames = 0;
        while frames < 360 {
            frames += 1;
            rt.frame(DT);
            if !rt.scene.store().is_animating(id, prop::OFFSET) {
                break;
            }
        }
        assert!(!rt.animating);
        assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
        assert_eq!(rt.scene.store().velocity(id, prop::OFFSET), Some(Vec2::ZERO));
        frames
    };

    let def_f = run_pulse(PulseOrder::Default);
    let before_f = run_pulse(PulseOrder::BeforeRest);
    let after_f = run_pulse(PulseOrder::AfterRest);
    assert_eq!(before_f, after_f);
    assert!(def_f - before_f >= 15, "pulse leave default={def_f}, custom={before_f}");
}

#[test]
fn scale_rebuild_updates_env_derived_rest_within() {
    let offset = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new(
        StripApp { offset: offset.clone(), mode: Mode::HalfDevicePxFromEnv },
        strip_view,
        (390.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let slide = |rt: &mut Runtime<StripApp>, offset: &Live<[f32; 2]>| -> usize {
        offset.snap([-390.0, 0.0]);
        rt.frame(DT);
        offset.set_with_velocity([0.0, 0.0], [0.0, 0.0]);
        let mut f = 0;
        while f < 240 {
            f += 1;
            rt.frame(DT);
            if !rt.animating {
                break;
            }
        }
        let id = node_id(rt, "strip");
        assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
        assert_eq!(rt.scene.store().velocity(id, prop::OFFSET), Some(Vec2::ZERO));
        f
    };

    let frames_at_2x = slide(&mut rt, &offset);
    rt.set_viewport((390.0, 200.0), 1.0);
    rt.frame(DT);
    let frames_at_1x = slide(&mut rt, &offset);
    assert!(
        frames_at_1x < frames_at_2x,
        "0.5/1.0=0.5 pt should settle earlier than 0.5/2.0=0.25 pt: 1x={frames_at_1x}, 2x={frames_at_2x}"
    );
}

#[test]
fn el_and_tx_sizes_remain_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
