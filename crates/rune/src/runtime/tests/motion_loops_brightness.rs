//! End-to-end tests for issue #360: looping scale keyframes, looping shadow keyframes
//! (including damage bounds expansion), brightness filter (0.0/1.0/1.25 clamping, subtree
//! inheritance, hover/press brightening, and CPU painter pixel output), pressed offset, and
//! Reduce Motion disabling loops cleanly.

use super::*;
use crate::color::{Color, srgb_decode};
use crate::el::{Shadow, col, el};
use crate::render::cpu_boot;
use rune_motion::{Anim, Beat, Easing, LoopSpec, Sequence, ShadowBeat, ShadowSequence};

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| approx(a[i], b[i], eps))
}

#[test]
fn motion_looping_scale_and_repeating_sequence_pulse_pace_and_respect_reduced_motion() {
    const PULSE: &[Beat] = &[
        Beat::new(0.0).opacity(0.4).scale(0.8),
        Beat::new(0.5).opacity(1.0).scale(1.0).easing(Easing::LINEAR),
        Beat::new(1.0).opacity(0.4).scale(0.8).easing(Easing::LINEAR),
    ];

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                el().key("seq")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .sequence(Sequence::new(PULSE).repeating()),
            )
            .child(
                el().key("scale-loop")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::scale(1.0, 0.0, 0.8, 1.2).fps(20.0)),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0));
    let seq0 = rt.presented("seq").unwrap().0;
    let sc0 = rt.presented("scale-loop").unwrap().0;
    assert!(approx(seq0[2], 32.0, 0.5), "t=0 seq starts at 0.8x: {seq0:?}");
    assert!(approx(sc0[2], 32.0, 0.5), "t=0 scale-loop starts at 0.8x: {sc0:?}");

    rt.frame(0.5);
    let seq_mid = rt.presented("seq").unwrap().0;
    let sc_mid = rt.presented("scale-loop").unwrap().0;
    assert!(approx(seq_mid[2], 40.0, 0.5), "t=0.5 seq peaks at 1.0x: {seq_mid:?}");
    assert!(approx(sc_mid[2], 48.0, 0.5), "t=0.5 scale-loop peaks at 1.2x: {sc_mid:?}");

    let mut paced = Runtime::new(
        (),
        |_: &(), _| {
            el().key("paced")
                .size(40.0, 40.0)
                .fill(Color::WHITE)
                .looping(LoopSpec::scale(1.0, 0.0, 0.8, 1.2).fps(20.0))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    assert!(!paced.frame(0.0), "paced scale loop sleeps on timer between ticks");
    assert!(paced.wake_deadline().is_some(), "paced scale loop schedules timer wake");

    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.25), "reduced motion disables continuous loop frames");
    let seq_red = rt.presented("seq").unwrap().0;
    let sc_red = rt.presented("scale-loop").unwrap().0;
    assert!(approx(seq_red[2], 32.0, 0.5), "reduced motion holds seq frame 0: {seq_red:?}");
    assert!(approx(sc_red[2], 32.0, 0.5), "reduced motion holds scale-loop low: {sc_red:?}");
}

#[test]
fn motion_looping_shadow_keyframes_animate_expand_damage_bounds_and_respect_reduced_motion() {
    const RING: &[ShadowBeat] = &[
        ShadowBeat::new(0.0).blur(2.0).spread(0.0).alpha(0.8),
        ShadowBeat::new(1.0).blur(12.0).spread(10.0).alpha(0.2).easing(Easing::LINEAR),
    ];

    struct S {
        ringing: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut avatar = el()
            .key("avatar")
            .size(40.0, 40.0)
            .radius(20.0)
            .fill(Color::WHITE)
            .box_shadow(Shadow {
                x: 0.0,
                y: 0.0,
                blur: 2.0,
                spread: 0.0,
                color: Color { r: 0.1, g: 0.8, b: 0.3, a: 1.0 },
                inset: false,
            });
        if s.ringing {
            avatar = avatar.shadow_sequence(ShadowSequence::new(RING).repeating());
        }
        col().padding(30.0).size(120.0, 120.0).child(avatar)
    }

    let mut rt = Runtime::new(S { ringing: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0), "repeating shadow loop requests frames");
    let sh0 = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).expect("shadow at t=0");
    let b0 = sh0.damage_quad_bounds().expect("damage bounds at t=0");
    let alpha0 = sh0.fill[3];

    assert!(rt.frame(0.5));
    let sh_mid = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).expect("shadow at t=0.5");
    let b_mid = sh_mid.damage_quad_bounds().expect("damage bounds at t=0.5");
    assert!(b_mid.0 < b0.0 - 5.0 && b_mid.2 > b0.2 + 5.0, "damage bounds expand horizontally: {b0:?} -> {b_mid:?}");
    assert!(b_mid.1 < b0.1 - 5.0 && b_mid.3 > b0.3 + 5.0, "damage bounds expand vertically: {b0:?} -> {b_mid:?}");
    assert!(sh_mid.fill[3] < alpha0 - 0.1, "shadow alpha fades across pulse: {alpha0} -> {}", sh_mid.fill[3]);

    let idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("avatar")).unwrap();
    let presented = rt.core().presented_shadows_at(idx);
    assert!(approx(presented[0].spread, 5.0, 0.25), "presented spread: {:?}", presented[0]);
    assert!(approx(presented[0].blur, 7.0, 0.25), "presented blur: {:?}", presented[0]);
    assert!(approx(presented[0].color.a, 0.5, 0.05), "presented alpha: {:?}", presented[0]);

    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.25), "reduced motion stops shadow loop frames");
    let presented_red = rt.core().presented_shadows_at(idx);
    assert!(approx(presented_red[0].spread, 0.0, 1e-3));
    assert!(approx(presented_red[0].blur, 2.0, 1e-3));
    assert!(approx(presented_red[0].color.a, 0.8, 1e-3));

    rt.set_system_reduced_motion(false);
    rt.state.ringing = false;
    rt.commit(&Tx::default());
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let presented_rest = rt.core().presented_shadows_at(idx);
    assert!(approx(presented_rest[0].spread, 0.0, 0.05));
    assert!(approx(presented_rest[0].blur, 2.0, 0.05));
    assert!(approx(presented_rest[0].color.a, 1.0, 0.05));
}

#[test]
fn motion_brightness_filter_clamps_inherits_hovers_presses_and_renders_cpu_pixels() {
    let base = Color { r: srgb_decode(0.5), g: srgb_decode(0.4), b: srgb_decode(0.9), a: 0.8 };
    let child_base = Color { r: srgb_decode(0.4), g: srgb_decode(0.4), b: srgb_decode(0.4), a: 1.0 };

    struct BState {
        base: Color,
        child_base: Color,
    }
    fn b_view(s: &BState, _: &mut Cx<BState>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().key("b0").size(30.0, 30.0).fill(s.base).brightness(0.0))
            .child(el().key("b1").size(30.0, 30.0).fill(s.base).brightness(1.0))
            .child(el().key("b125").size(30.0, 30.0).fill(s.base).brightness(1.25))
            .child(
                el().key("parent")
                    .size(30.0, 30.0)
                    .brightness(0.5)
                    .child(el().key("nested").size(20.0, 20.0).fill(s.child_base).brightness(0.5)),
            )
            .child(
                el().key("interactive")
                    .size(40.0, 30.0)
                    .fill(s.child_base)
                    .hover_brightness(1.25)
                    .press_brightness(0.5)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut BState| {}),
            )
    }

    for srgb in [false, true] {
        let mut rt = Runtime::new(BState { base, child_base }, b_view, (200.0, 200.0), Env::new(true, 1.0));
        rt.set_srgb_blend(srgb);
        rt.frame(0.0);

        let premul = |c: Color| if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
        let rect_at = |rt: &Runtime<BState>, y: f32| {
            rt.instances
                .iter()
                .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.rect[1] - y).abs() < 1.0)
                .copied()
                .unwrap_or_else(|| panic!("missing rect at y={y} (srgb={srgb})"))
        };

        let i0 = rect_at(&rt, 0.0);
        assert!(approx4(i0.fill, [0.0, 0.0, 0.0, 0.8], 1e-4), "srgb={srgb} b=0: {:?}", i0.fill);

        let i1 = rect_at(&rt, 30.0);
        assert!(approx4(i1.fill, premul(base), 1e-4), "srgb={srgb} b=1: {:?}", i1.fill);

        let i125 = rect_at(&rt, 60.0);
        assert!(approx4(i125.fill, premul(base.brightness(1.25)), 1e-4), "srgb={srgb} b=1.25: {:?}", i125.fill);
        assert!(i125.fill[2] <= i125.fill[3] + 1e-5, "clamped channel never exceeds alpha");

        let nested = rect_at(&rt, 90.0);
        assert!(approx4(nested.fill, premul(child_base.brightness(0.25)), 1e-4), "srgb={srgb} nested 0.25: {:?}", nested.fill);

        let rest_int = rect_at(&rt, 120.0);
        assert!(approx4(rest_int.fill, premul(child_base), 1e-4));

        let (hx, hy) = rt.find("interactive").unwrap();
        rt.pointer_move(hx, hy);
        rt.frame(1.0 / 60.0);
        let hov_int = rect_at(&rt, 120.0);
        assert!(approx4(hov_int.fill, premul(child_base.brightness(1.25)), 1e-4), "srgb={srgb} hover_brightness(1.25): {:?}", hov_int.fill);

        rt.pointer_down(hx, hy);
        rt.frame(1.0 / 60.0);
        let prs_int = rect_at(&rt, 120.0);
        assert!(approx4(prs_int.fill, premul(child_base.brightness(0.5)), 1e-4), "srgb={srgb} press_brightness(0.5): {:?}", prs_int.fill);

        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);
        let back_hov = rect_at(&rt, 120.0);
        assert!(approx4(back_hov.fill, premul(child_base.brightness(1.25)), 1e-4));
    }

    // Verify real CPU painter BGRA8 pixels for brightness 0.0 / 1.0 / 1.25.
    let solid = Color { r: srgb_decode(0.5), g: srgb_decode(0.4), b: srgb_decode(0.9), a: 1.0 };
    fn cpu_view(solid: &Color, _: &mut Cx<Color>) -> El {
        col()
            .size(64.0, 96.0)
            .child(el().size(64.0, 32.0).fill(*solid).brightness(0.0))
            .child(el().size(64.0, 32.0).fill(*solid).brightness(1.0))
            .child(el().size(64.0, 32.0).fill(*solid).brightness(1.25))
    }
    let mut rt = Runtime::new(solid, cpu_view, (64.0, 96.0), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let mut pixels = vec![0u8; 64 * 96 * 4];
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 96), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt.spatial_nodes());
    let mut target = cpu_boot::Target::new(&mut pixels, 64, 96);
    cpu_boot::paint(&scene, &mut target, 1).expect("CPU painter renders brightness scene");

    let px = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 64 + x) * 4;
        [pixels[i + 2], pixels[i + 1], pixels[i], pixels[i + 3]]
    };
    assert_eq!(px(32, 16), [0, 0, 0, 255], "CPU pixel brightness(0.0) is black");
    let p1 = px(32, 48);
    assert!((p1[0] as i32 - 128).abs() <= 1 && (p1[1] as i32 - 102).abs() <= 1 && (p1[2] as i32 - 230).abs() <= 1);
    let p125 = px(32, 80);
    assert!((p125[0] as i32 - 159).abs() <= 1, "R brightened: {p125:?}");
    assert!((p125[1] as i32 - 128).abs() <= 1, "G brightened: {p125:?}");
    assert_eq!(p125[2], 255, "B clamped at 255: {p125:?}");
    assert_eq!(p125[3], 255, "alpha preserved");
}

#[test]
fn motion_press_offset_shifts_subtree_keeps_rest_hit_and_disables_under_reduced_motion() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(20.0).size(160.0, 100.0).child(
            el().key("btn")
                .size(80.0, 32.0)
                .fill(Color::WHITE)
                .press_offset(0.0, 2.0)
                .on_press(|_: &mut ()| {})
                .child(el().key("face").size(40.0, 16.0).fill(Color::BLACK)),
        )
    }

    let info = |rt: &Runtime<()>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap()
    };
    let mut rt = Runtime::new((), view, (160.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let btn_rest = info(&rt, "btn");
    let face_rest = info(&rt, "face");
    let (cx, cy) = rt.find("btn").unwrap();

    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let btn_down = info(&rt, "btn");
    let face_down = info(&rt, "face");
    assert_eq!(btn_down.target, btn_rest.target, "layout keeps resting rect while pressed");
    assert!(approx(btn_down.rect[1] - btn_rest.rect[1], 2.0, 0.05), "button shifts down 2pt while pressed: {:?}", btn_down.rect);
    assert!(approx(face_down.rect[1] - face_rest.rect[1], 2.0, 0.05), "child shifts with pressed button: {:?}", face_down.rect);

    rt.pointer_up(cx, cy);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(approx(info(&rt, "btn").rect[1], btn_rest.rect[1], 0.05), "springs back on release");

    rt.set_system_reduced_motion(true);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(approx(info(&rt, "btn").rect[1], btn_rest.rect[1], 0.01), "reduced motion keeps button still");
}
