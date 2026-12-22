#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)] use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use std::cell::Cell;
use std::rc::Rc;

use crate::el::{El, PassiveShapeMode, col, el, icon};
use crate::rewind::Rewind;
use rune_motion::AnimExt;

static ARC: crate::Icon = crate::Icon {
    name: "cycle-test-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

static COLOR_ICON: crate::Icon = crate::Icon {
    name: "cycle-test-color",
    view: 16.0,
    body: r##"<circle cx="8" cy="8" r="6" fill="#ff5500"/>"##,
};

fn assert_instances_identical(stepped: &[Instance], ordinary: &[Instance], label: &str) {
    assert_eq!(stepped.len(), ordinary.len(), "{label}: instance count mismatch");
    for (idx, (a, b)) in stepped.iter().zip(ordinary).enumerate() {
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "{label}: instance {idx} differed:\n  stepped:  rect={:?} params={:?} uv={:?} fill={:?} clip={:?} fade={:?}\n  ordinary: rect={:?} params={:?} uv={:?} fill={:?} clip={:?} fade={:?}",
            a.rect, a.params, a.uv, a.fill, a.clip, a.fade,
            b.rect, b.params, b.uv, b.fill, b.clip, b.fade,
        );
    }
}

#[test]
fn rotation_icon_loop_step_matches_ordinary_frames_across_scales_and_wraps() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(12.0)
            .fill(Color::BLACK)
            .child(
                icon(&ARC, 16.0)
                    .key("spinner")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
    }

    for scale in [1.0f32, 1.5, 1.875] {
        let mut stepped = Runtime::new((), view, (160.0, 120.0), Env::new(true, scale));
        let mut ordinary = Runtime::new((), view, (160.0, 120.0), Env::new(true, scale));
        stepped.wall_start = Some(crate::time::now());
        ordinary.wall_start = stepped.wall_start;

        assert!(stepped.frame(0.0), "scale {scale}: rotation loop animates");
        assert!(ordinary.frame(0.0));
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("scale {scale} frame 0"));
        assert!(!stepped.core_mut().paint_cycle_tick(), "web paint_cycle_tick skips rotation loops");

        // Step across more than a full 1.0 s revolution (including exact 60/60 wrap back to turn == 0).
        let dt = 1.0 / 60.0;
        let mut saw_nonzero = false;
        for frame in 1..=75 {
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("scale {scale} frame {frame}: loop_step refused: {why}"));
            assert_eq!(patched.len(), 1, "scale {scale} frame {frame}: patches only the spinner glyph");
            let idx = patched[0] as usize;
            assert_eq!(stepped.instances[idx].kind(), Some(crate::render::Kind::Glyph));
            if stepped.instances[idx].params[0] > 0.0 {
                saw_nonzero = true;
            }
            // Keep ordinary frame's clock identical to the stepped runtime's.
            ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
            ordinary.frame(dt);
            assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("scale {scale} frame {frame}"));
        }
        assert!(saw_nonzero, "scale {scale}: spinner actually rotated");
    }
}

#[test]
fn rotation_slot_preserves_base_icon_rotation_time_scale_and_cycles_beside_it() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let dot = el()
            .key("dot")
            .size(6.0, 6.0)
            .radius(3.0)
            .fill(Color::WHITE)
            .a11y_hidden()
            .cycle(crate::Cycle {
                period: 1.0,
                phase: 0.0,
                stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                still: 0.5,
                fps: crate::Cycle::DISPLAY_RATE,
            });
        let spin = icon(&ARC, 16.0)
            .key("spin")
            .color(Color::WHITE)
            .icon_rotation(0.75)
            .time_scale(0.5)
            .looping(rune_motion::LoopSpec::rotation(1.0));
        col()
            .w_full()
            .h_full()
            .gap(8.0)
            .padding(12.0)
            .fill(Color::BLACK)
            .child(dot)
            .child(spin)
    }

    let mut stepped = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.5));
    let mut ordinary = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.5));
    stepped.wall_start = Some(crate::time::now());
    ordinary.wall_start = stepped.wall_start;

    assert!(stepped.frame(0.0));
    assert!(ordinary.frame(0.0));
    let dt = 1.0 / 60.0;
    for frame in 1..=30 {
        let patched = stepped
            .core_mut()
            .loop_step(dt)
            .unwrap_or_else(|why| panic!("frame {frame}: loop_step refused: {why}"));
        assert_eq!(patched.len(), 2, "frame {frame}: patches both dot and rotating icon");
        ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
        ordinary.frame(dt);
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("combined frame {frame}"));
    }
}

#[test]
fn rotation_loop_refuses_layers_children_input_missing_icon_color_icon_and_offscreen() {
    let run = |view: fn(&(), &mut Cx<()>) -> El| -> Result<Vec<u32>, &'static str> {
        let mut rt = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
        rt.wall_start = Some(crate::time::now());
        rt.frame(0.0);
        rt.core_mut().loop_step(1.0 / 60.0)
    };

    fn in_turned_layer(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().center().rotate(0.5).child(
            icon(&ARC, 16.0).key("s").color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(in_turned_layer), Err("a rotation in a layer"));

    fn self_turned(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().center().child(
            icon(&ARC, 16.0).key("s").rotate(0.5).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(self_turned), Err("a rotation in a layer"));

    fn self_isolated(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            icon(&ARC, 16.0).key("s").blur(2.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(self_isolated), Err("a rotation in a layer"));

    fn with_children(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            icon(&ARC, 16.0)
                .key("s")
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0))
                .child(el().size(4.0, 4.0)),
        )
    }
    assert_eq!(run(with_children), Err("a rotation with children"));

    fn takes_input(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            icon(&ARC, 16.0)
                .key("s")
                .color(Color::WHITE)
                .focusable(true)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(takes_input), Err("a rotation that takes input"));

    fn without_icon(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            el().key("s").size(16.0, 16.0).fill(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(without_icon), Err("a rotation without an icon"));

    fn color_icon(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            icon(&COLOR_ICON, 16.0).key("s").looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(color_icon), Err("a rotation on a colour icon"));

    fn out_of_sight(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(
            icon(&ARC, 16.0)
                .key("s")
                .absolute(400.0, 400.0)
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(out_of_sight), Err("no loop"));
}

#[test]
fn reduced_motion_keeps_rotating_icon_resting_and_unfiltered() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().padding(12.0).child(
            icon(&ARC, 16.0)
                .key("spinner")
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }

    let mut rt = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.wall_start = Some(crate::time::now());
    assert!(!rt.frame(0.0), "reduced motion stops rotation loop");
    let glyph = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Glyph)).expect("icon glyph");
    assert_eq!(glyph.params[0], 0.0, "holds calm 0-radian pose");
    assert_eq!(glyph.uv[2], 0.0, "stays on crisp 1:1 resting icon path");
    // A loop reduced motion holds still is not one a step has to draw.
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("no loop"));
}

#[test]
fn headless_loop_check_with_rotation_spinner_finds_zero_difference() {
    static RING: crate::Icon = crate::Icon {
        name: "cycle-test-ring",
        view: 16.0,
        body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="2" fill="none"/>"#,
    };
    fn loader_view(_: &(), _: &mut Cx<()>) -> El {
        let loader = el()
            .role("progressbar")
            .label("Loading")
            .size(16.0, 16.0)
            .child(icon(&RING, 16.0).absolute(0.0, 0.0).color(Color::WHITE).opacity(0.2))
            .child(icon(&ARC, 16.0).absolute(0.0, 0.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(0.9)));
        col().w_full().h_full().padding(12.0).fill(Color::BLACK).child(loader)
    }

    // Virtual clock (headless: wall_start is None), mirroring `RUNE_LOOP_CHECK=1`.
    let mut rt = Runtime::new((), loader_view, (160.0, 120.0), Env::new(true, 1.5));
    assert!(rt.wall_start.is_none());
    assert!(rt.frame(0.0));
    let dt = 1.0 / 60.0;
    for frame in 1..=70 {
        let asked = rt.core_mut().loop_step_with_check(dt, true);
        assert_eq!(asked, Err("checked against an ordinary frame"), "frame {frame}: step must check, not refuse");
        assert!(rt.frame(dt));
        assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "frame {frame}: checked step matches ordinary frame");
    }
}

#[test]
fn paced_rotation_loop_step_advances_timer_and_matches_ordinary_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().padding(12.0).fill(Color::BLACK).child(
            icon(&ARC, 16.0)
                .key("paced")
                .color(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0).fps(24.0)),
        )
    }

    let mut stepped = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.5));
    let mut ordinary = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.5));
    stepped.wall_start = Some(crate::time::now());
    ordinary.wall_start = stepped.wall_start;

    assert!(!stepped.frame(0.0), "paced rotation sleeps between timer wakes");
    assert!(!ordinary.frame(0.0));
    // Before the wake is due, loop_step refuses.
    assert_eq!(stepped.core_mut().loop_step(1.0 / 60.0), Err("no loop due"));

    // Drive 26 timer wakes at 24 Hz (dt = 1/24 > 1/30, crossing a full 1.0 s revolution).
    for frame in 1..=26 {
        let due = stepped.wake_deadline().expect("wake armed");
        let dt = due - stepped.clock;
        // Advance wall_start so now_clock() reaches the wake deadline.
        stepped.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due));
        let patched = stepped
            .core_mut()
            .loop_step(dt)
            .unwrap_or_else(|why| panic!("paced wake {frame}: loop_step refused: {why}"));
        assert_eq!(patched.len(), 1);
        ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
        assert!(!ordinary.frame(dt));
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("paced wake {frame}"));
        let next_due = stepped.wake_deadline().expect("next wake armed");
        assert!(next_due > due, "wake {frame} must advance deadline");
    }
}

#[test]
fn rotation_spinner_in_faded_parent_steps_when_layer_folds_and_when_it_stays_open() {
    fn alone_in_faded_parent(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().opacity(0.5).child(
            icon(&ARC, 16.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    fn nested_faded_parents(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().opacity(0.5).child(
            col().opacity(0.5).child(
                icon(&ARC, 16.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
            ),
        )
    }
    fn faded_with_raised_sibling(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full()
            .child(
                el().size(16.0, 16.0).opacity(0.5).child(
                    icon(&ARC, 16.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
                ),
            )
            .child(el().size(8.0, 8.0).raise())
    }
    fn beside_fill_in_faded_parent(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().opacity(0.5).fill(Color::BLACK).child(
            icon(&ARC, 16.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }

    type ViewFn = fn(&(), &mut Cx<()>) -> El;
    let cases: &[(&str, ViewFn, bool)] = &[
        ("alone_folded", alone_in_faded_parent, false),
        ("nested_folded", nested_faded_parents, false),
        ("raised_folded", faded_with_raised_sibling, false),
        ("beside_fill_open_layer", beside_fill_in_faded_parent, true),
    ];

    for &(label, view, expect_layer) in cases {
        let mut stepped = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
        let mut ordinary = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
        stepped.wall_start = Some(crate::time::now());
        ordinary.wall_start = stepped.wall_start;

        assert!(stepped.frame(0.0), "{label}: rotation loop animates");
        assert!(ordinary.frame(0.0));
        let has_layer = stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer));
        assert_eq!(has_layer, expect_layer, "{label}: layer fold expectation");
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("{label} frame 0"));

        let dt = 1.0 / 60.0;
        for frame in 1..=40 {
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("{label} frame {frame}: loop_step refused: {why}"));
            assert_eq!(patched.len(), 1, "{label} frame {frame}: patches only the spinner glyph");
            ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
            ordinary.frame(dt);
            assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("{label} frame {frame}"));
        }
    }
}

#[test]
fn rotation_spinner_alone_in_faded_box_under_same_sized_spinner_turns_the_right_glyph() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(160.0, 120.0)
            .child(
                el().absolute(10.0, 10.0).size(16.0, 16.0).opacity(0.5).child(
                    icon(&ARC, 16.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)),
                ),
            )
            .child(
                icon(&ARC, 16.0)
                    .absolute(10.0, 10.0)
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(0.5)),
            )
    }

    let mut stepped = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
    let mut ordinary = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
    stepped.wall_start = Some(crate::time::now());
    ordinary.wall_start = stepped.wall_start;

    assert!(stepped.frame(0.0));
    assert!(ordinary.frame(0.0));
    let dt = 1.0 / 60.0;
    for frame in 1..=40 {
        let patched = stepped
            .core_mut()
            .loop_step(dt)
            .unwrap_or_else(|why| panic!("stacked frame {frame}: loop_step refused: {why}"));
        assert_eq!(patched.len(), 2, "stacked frame {frame}: both spinners patched");
        ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
        ordinary.frame(dt);
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("stacked frame {frame}"));
    }

    // Virtual-clock check (RUNE_LOOP_CHECK=1) also reports zero differing instances.
    let mut checked = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
    assert!(checked.frame(0.0));
    for frame in 1..=10 {
        assert_eq!(
            checked.core_mut().loop_step_checked(dt),
            Err("checked against an ordinary frame"),
            "checked stacked frame {frame}: step must check, not refuse"
        );
        assert!(checked.frame(dt));
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "checked stacked frame {frame}");
    }
}

fn cycle_dot(period: f32) -> El {
    el().size(6.0, 6.0)
        .fill(Color::WHITE)
        .a11y_hidden()
        .cycle(crate::Cycle {
            period,
            phase: 0.0,
            stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
            still: 0.5,
            fps: crate::Cycle::DISPLAY_RATE,
        })
}

fn assert_instances_close(stepped: &[Instance], ordinary: &[Instance], label: &str) {
    assert_eq!(stepped.len(), ordinary.len(), "{label}: instance count mismatch");
    for (idx, (a, b)) in stepped.iter().zip(ordinary).enumerate() {
        assert_eq!(a.fade, b.fade, "{label}: instance {idx} fade differed");
        let fields = |i: &Instance| [i.rect, i.radii, i.fill, i.border, i.params, i.uv, i.clip];
        let diff = fields(a)
            .iter()
            .flatten()
            .zip(fields(b).iter().flatten())
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f32, f32::max);
        assert!(
            diff <= 1e-5,
            "{label}: instance {idx} differed by {diff}: stepped=(fill={:?}, params={:?}) ordinary=(fill={:?}, params={:?})",
            a.fill, a.params, b.fill, b.params,
        );
    }
}

#[test]
fn cycle_dot_in_faded_parent_steps_when_layer_folds_and_when_it_stays_open() {
    fn alone_in_faded_box(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(el().absolute(10.0, 10.0).size(6.0, 6.0).opacity(0.5).child(cycle_dot(1.0)))
    }
    fn nested_faded_boxes(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0)
                .size(6.0, 6.0)
                .opacity(0.5)
                .child(el().size(6.0, 6.0).opacity(0.4).child(cycle_dot(1.0))),
        )
    }
    fn inner_folds_outer_stays_open(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0)
                .size(20.0, 20.0)
                .opacity(0.5)
                .fill(Color::BLACK)
                .child(el().size(6.0, 6.0).opacity(0.4).child(cycle_dot(1.0))),
        )
    }
    fn faded_with_raised_sibling(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(el().absolute(10.0, 10.0).size(6.0, 6.0).opacity(0.5).child(cycle_dot(1.0)))
            .child(el().size(8.0, 8.0).raise())
    }
    fn beside_fill_open_layer(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0)
                .size(20.0, 20.0)
                .opacity(0.5)
                .fill(Color::BLACK)
                .child(cycle_dot(1.0)),
        )
    }
    fn layer_opacity_alone(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(el().absolute(10.0, 10.0).size(6.0, 6.0).layer_opacity(0.5).child(cycle_dot(1.0)))
    }

    type ViewFn = fn(&(), &mut Cx<()>) -> El;
    let cases: &[(&str, ViewFn, bool)] = &[
        ("alone_folded", alone_in_faded_box, false),
        ("nested_folded", nested_faded_boxes, false),
        ("inner_folded_outer_open", inner_folds_outer_stays_open, true),
        ("raised_folded", faded_with_raised_sibling, false),
        ("beside_fill_open_layer", beside_fill_open_layer, true),
        ("layer_opacity_folded", layer_opacity_alone, false),
    ];

    for &(label, view, expect_layer) in cases {
        let mut stepped = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
        let mut ordinary = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
        stepped.wall_start = Some(crate::time::now());
        ordinary.wall_start = stepped.wall_start;

        assert!(stepped.frame(0.0), "{label}: cycle animates");
        ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
        assert!(ordinary.frame(0.0));
        let has_layer = stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer));
        assert_eq!(has_layer, expect_layer, "{label}: layer fold expectation");
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("{label} frame 0"));

        let dot_node = stepped.core().paint.keep.or_init().cycles.slots[0].node;
        let dt = 1.0 / 20.0;
        for frame in 1..=12 {
            let wall_t = frame as f64 * dt;
            stepped.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(wall_t));
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("{label} frame {frame}: loop_step refused: {why}"));
            assert_eq!(patched.len(), 1, "{label} frame {frame}: patches only the cycle dot");
            ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
            ordinary.frame(dt);
            assert_instances_close(&stepped.instances, &ordinary.instances, &format!("{label} frame {frame}"));
            let (s_inh, o_inh) = (stepped.core().paint.inh_scratch[dot_node], ordinary.core().paint.inh_scratch[dot_node]);
            let (s_mod, o_mod) = (stepped.core().paint.inh_mod_of(&s_inh), ordinary.core().paint.inh_mod_of(&o_inh));
            assert!(
                (s_inh.opacity - o_inh.opacity).abs() <= 1e-5
                    && (s_mod.paint_opacity - o_mod.paint_opacity).abs() <= 1e-5
                    && (s_mod.hit_opacity - o_mod.hit_opacity).abs() <= 1e-5,
                "{label} frame {frame}: inh_scratch mismatch: stepped=({}, {}, {}) ordinary=({}, {}, {})",
                s_inh.opacity, s_mod.paint_opacity, s_mod.hit_opacity,
                o_inh.opacity, o_mod.paint_opacity, o_mod.hit_opacity,
            );
        }

        // Virtual-clock RUNE_LOOP_CHECK=1 comparison also reports zero differing instances.
        let mut checked = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
        checked.frame(0.0);
        for frame in 1..=8 {
            assert_eq!(
                checked.core_mut().loop_step_checked(dt),
                Err("checked against an ordinary frame"),
                "{label} checked frame {frame}: must check, not refuse"
            );
            checked.frame(dt);
            assert_eq!(
                checked.core_mut().loop_checked().map(|(differ, _)| differ),
                Some(0),
                "{label} checked frame {frame}: differing instances"
            );
        }
    }

    // Web path (`paint_cycle_tick` + `cycle_paint`) also uses the folded slot index and opacity.
    fn stepped_alone_in_faded_box(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().absolute(10.0, 10.0).size(6.0, 6.0).opacity(0.5).child(
                el().size(6.0, 6.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(crate::Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                        still: 0.5,
                        fps: 10.0,
                    }),
            ),
        )
    }
    let mut web = Runtime::new((), stepped_alone_in_faded_box, (100.0, 100.0), Env::new(true, 1.0));
    web.wall_start = Some(crate::time::now());
    web.frame(0.0);
    assert_eq!(web.core().cycle_paint().1, vec![0], "web cycle_paint must report folded slot 0");
    let due = web.wake_deadline().expect("stepped cycle wake");
    web.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due + 0.01));
    assert!(web.core_mut().paint_cycle_tick(), "web paint_cycle_tick must step folded dot");
    assert!(web.instances[0].fill[3] <= 0.5001, "folded dot alpha stays scaled by 0.5");
}

#[test]
fn cycle_dot_alone_in_faded_box_under_like_dot_steps_the_right_instance() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0)
            .child(el().absolute(10.0, 10.0).size(6.0, 6.0).opacity(0.5).child(cycle_dot(1.0)))
            .child(cycle_dot(0.7).absolute(10.0, 10.0))
    }

    let mut stepped = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    let mut ordinary = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    stepped.wall_start = Some(crate::time::now());
    ordinary.wall_start = stepped.wall_start;
    assert!(stepped.frame(0.0));
    assert!(ordinary.frame(0.0));
    assert_eq!(stepped.instances.len(), 2, "faded box must fold, leaving only the two dots");

    let dt = 1.0 / 20.0;
    for frame in 1..=12 {
        let wall_t = frame as f64 * dt;
        stepped.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(wall_t));
        let patched = stepped
            .core_mut()
            .loop_step(dt)
            .unwrap_or_else(|why| panic!("stacked dot frame {frame}: loop_step refused: {why}"));
        assert_eq!(patched, vec![0, 1], "stacked dot frame {frame}: patches both dots");
        ordinary.core_mut().paint.keep.or_insert().cycles.check_clock = Some(stepped.clock);
        ordinary.frame(dt);
        assert_instances_close(&stepped.instances, &ordinary.instances, &format!("stacked dot frame {frame}"));
    }

    let mut checked = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    checked.frame(0.0);
    for frame in 1..=8 {
        assert_eq!(
            checked.core_mut().loop_step_checked(dt),
            Err("checked against an ordinary frame"),
            "checked stacked dot frame {frame}: must check, not refuse"
        );
        checked.frame(dt);
        assert_eq!(
            checked.core_mut().loop_checked().map(|(differ, _)| differ),
            Some(0),
            "checked stacked dot frame {frame}: differing instances"
        );
    }
}

#[test]
fn single_primitive_slide_in_faded_box_steps_when_layer_folds() {
    fn shimmer_box() -> El {
        let w = 24.0f32;
        let spec = |a: f32, b: f32| {
            rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0])
                .easing(rune_motion::Easing::LINEAR)
        };
        let lit = el()
            .absolute(0.0, 0.0)
            .w(w)
            .h(12.0)
            .looping(spec(1.0, -40.0 / w))
            .child(el().absolute(0.0, 0.0).size(40.0, 12.0).fill(Color::WHITE));
        el().absolute(0.0, 0.0)
            .w(w)
            .h(12.0)
            .clip_fade(6.0, 0.0, 6.0, 0.0)
            .looping(spec(-1.0, 40.0 / w))
            .child(lit)
    }
    fn plain(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 40.0)
            .child(el().absolute(10.0, 10.0).size(40.0, 12.0).opacity(0.5).child(shimmer_box()))
    }
    fn with_raised_sibling(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 40.0)
            .child(el().absolute(10.0, 10.0).size(40.0, 12.0).opacity(0.5).child(shimmer_box()))
            .child(el().size(4.0, 4.0).raise())
    }

    for (label, view) in [("plain", plain as fn(&(), &mut Cx<()>) -> El), ("raised", with_raised_sibling)] {
        let mut rt = Runtime::new((), view, (100.0, 40.0), Env::new(true, 1.0));
        assert!(rt.frame(0.0));
        assert!(
            !rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)),
            "{label}: single-primitive slide inside faded box should fold its layer"
        );
        // Settle anchor on a second frame, then check loop_step_checked parity.
        assert!(rt.frame(1.0 / 60.0));
        let mut checked = 0usize;
        for frame in 0..8 {
            let dt = 1.0 / 60.0;
            let res = rt.core_mut().loop_step_checked(dt);
            assert_ne!(res, Err("a slide drew otherwise"), "{label} frame {frame}: stale slide range");
            rt.frame(dt);
            if let Some((differ, _)) = rt.core_mut().loop_checked() {
                assert_eq!(differ, 0, "{label} frame {frame}: slide step must match ordinary frame");
                checked += 1;
            }
        }
        assert!(checked > 0, "{label}: expected at least one checked slide step");
    }
}

#[test]
fn hover_let_go_by_paint_fades_out_while_spinner_turns() {
    const DT: f64 = 1.0 / 60.0;
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        col()
            .size(200.0, 400.0)
            .child(icon(&ARC, 24.0).absolute(170.0, 0.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.5)))
            .child(crate::row().key("top").w_full().h(if *open { 220.0 } else { 20.0 }))
            .child(crate::row().key("row").w_full().h(20.0).hover(Color::WHITE))
    }

    let mut rt = Runtime::new(false, view, (200.0, 400.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(DT);
    rt.frame(DT);
    let row = rt.tree.iter_nodes().find(|n| n.named("row")).unwrap().id;
    assert_eq!(rt.scene.store().target(row, P_HOVER), Some(1.0), "row starts hovered");

    // Growing "top" slides "row" out from under the still pointer; the landing paint starts P_HOVER -> 0.
    rt.update(|open, _| *open = true);
    for _ in 0..240 {
        rt.frame(DT);
        if rt.scene.store().is_animating(row, P_HOVER) {
            break;
        }
    }
    assert!(rt.scene.store().is_animating(row, P_HOVER), "landing paint let hover go");
    assert_ne!(rt.motion.anim_sources() & AnimSource::TRACKS, 0, "build-started track sets AnimSource::TRACKS");
    assert_eq!(rt.core_mut().loop_step(DT), Err("motion: a track"), "loop_step refuses while build-started hover fades");

    // Host loop: take loop_step when allowed, otherwise an ordinary frame.
    let mut loop_steps = 0usize;
    for _ in 0..120 {
        if rt.core_mut().loop_step(DT).is_ok() {
            loop_steps += 1;
        } else {
            rt.frame(DT);
        }
    }
    assert_eq!(rt.scene.get(row, P_HOVER).unwrap_or(0.0), 0.0, "hover leave faded out completely");
    assert!(loop_steps > 0, "loop_step resumes for the spinner once hover fade settles");
    assert!(rt.core_mut().loop_step(DT).is_ok(), "steady spinner takes loop_step after hover settles");
}

#[test]
fn delayed_hover_let_go_by_paint_starts_and_fades_while_spinner_turns() {
    const DT: f64 = 1.0 / 60.0;
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let leave = rune_motion::Curve::tween(0.1, rune_motion::Easing::EASE_OUT).delay(0.2);
        col()
            .size(200.0, 400.0)
            .child(icon(&ARC, 24.0).absolute(170.0, 0.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.5)))
            .child(crate::row().key("top").w_full().h(if *open { 220.0 } else { 20.0 }))
            .child(crate::row().key("row").w_full().h(20.0).hover(Color::WHITE).hover_motion(Anim::INSTANT, leave))
    }

    let mut rt = Runtime::new(false, view, (200.0, 400.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(DT);
    rt.frame(DT);
    let row = rt.tree.iter_nodes().find(|n| n.named("row")).unwrap().id;
    assert_eq!(rt.scene.store().target(row, P_HOVER), Some(1.0), "row starts hovered");

    rt.update(|open, _| *open = true);
    for _ in 0..240 {
        rt.frame(DT);
        if rt.scene.store().is_animating(row, P_HOVER) {
            break;
        }
    }
    assert!(rt.scene.store().is_animating(row, P_HOVER), "landing paint scheduled delayed hover leave");
    assert!(rt.core_mut().loop_step(DT).is_err(), "loop_step refuses while delayed hover leave waits");

    let mut loop_steps = 0usize;
    for _ in 0..120 {
        if rt.core_mut().loop_step(DT).is_ok() {
            loop_steps += 1;
        } else {
            rt.frame(DT);
        }
    }
    assert_eq!(rt.scene.get(row, P_HOVER).unwrap_or(0.0), 0.0, "delayed hover leave started and faded out");
    assert!(loop_steps > 0, "loop_step resumes for the spinner after delayed hover settles");
    assert!(rt.core_mut().loop_step(DT).is_ok(), "steady spinner takes loop_step after delayed hover settles");
}

#[test]
fn instant_hover_let_go_by_paint_repaints_while_spinner_turns() {
    const DT: f64 = 1.0 / 60.0;
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        col()
            .size(200.0, 400.0)
            .child(icon(&ARC, 24.0).absolute(170.0, 0.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.5)))
            .child(crate::row().key("top").w_full().h(if *open { 220.0 } else { 20.0 }))
            .child(crate::row().key("row").w_full().h(20.0).hover(Color::WHITE).hover_motion(Anim::INSTANT, Anim::INSTANT))
    }

    let mut rt = Runtime::new(false, view, (200.0, 400.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(DT);
    rt.frame(DT);
    let row = rt.tree.iter_nodes().find(|n| n.named("row")).unwrap().id;
    assert_eq!(rt.scene.store().target(row, P_HOVER), Some(1.0), "row starts hovered");
    let lit_instances = rt.instances.len();

    rt.update(|open, _| *open = true);
    for _ in 0..240 {
        rt.frame(DT);
        if rt.scene.store().target(row, P_HOVER) == Some(0.0) {
            break;
        }
    }
    assert_eq!(rt.scene.store().target(row, P_HOVER), Some(0.0), "landing paint released instant hover");
    assert!(rt.core_mut().loop_step(DT).is_err(), "loop_step refuses so instant hover release repaints");

    // One ordinary frame repaints the unhovered row; loop_step resumes immediately after.
    rt.frame(DT);
    assert!(rt.instances.len() < lit_instances, "repaint removed the hover overlay instance");
    assert!(rt.core_mut().loop_step(DT).is_ok(), "loop_step resumes once instant hover release painted");
}

#[test]
fn paint_cycle_tick_refuses_while_store_track_running() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 120.0)
            .child(
                el().key("dot")
                    .size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(crate::Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                        still: 0.5,
                        fps: 15.0,
                    }),
            )
            .child(el().key("box").size(20.0, 20.0).fill(Color::WHITE))
    }

    let mut rt = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    let target_id = rt.tree.iter_nodes().find(|n| n.named("box")).unwrap().id;
    // Start a track directly in the store while the runtime otherwise rests on its stepped cycle.
    rt.core_mut().scene_set(target_id, P_HOVER, 1.0);
    rt.core_mut().scene_animate(target_id, P_HOVER, 0.0, rune_motion::Curve::tween(0.2, rune_motion::Easing::EASE_OUT));
    assert!(rt.scene.store().running());
    // Push the loop wake into the past so wall >= due.
    rt.motion.set_loop_wake((0.0, 0.0));
    assert!(!rt.core_mut().paint_cycle_tick(), "paint_cycle_tick refuses while a store track is running");
}

const SHAPE_TICK_BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const SHAPE_TICK_BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };

/// A stepped dot beside a passive `El::shape_with_rev` leaf (revision 2 adds a third bar).
struct ShapeTickState {
    rev: Rc<Cell<u64>>,
    rewind: Option<Rewind>,
}

fn shape_tick_runtime(rewind: bool) -> (Runtime<ShapeTickState>, Rc<Cell<u64>>) {
    fn view(s: &ShapeTickState, _: &mut Cx<ShapeTickState>) -> El {
        let rev = Rc::clone(&s.rev);
        let dot = el().size(6.0, 6.0).fill(Color::WHITE).a11y_hidden().cycle(crate::Cycle {
            period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)], still: 0.5, fps: 15.0,
        });
        col().size(160.0, 100.0).padding(8.0).gap(8.0).child(dot)
            .child(el().key("bars").size(120.0, 24.0).shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                let r = rev.get() as f32;
                let sh = sh
                    .rect([0.0, 0.0, 12.0 + r * 6.0, h], SHAPE_TICK_BAR_A)
                    .rect([50.0, 0.0, 16.0 + r * 4.0, h], SHAPE_TICK_BAR_B);
                if rev.get() >= 2 {
                    sh.rect([100.0, 0.0, 8.0, h], SHAPE_TICK_BAR_A)
                } else {
                    sh
                }
            }))
    }
    let rev = Rc::new(Cell::new(0u64));
    let state = ShapeTickState { rev: Rc::clone(&rev), rewind: rewind.then(Rewind::new) };
    let mut rt = Runtime::new(state, view, (160.0, 100.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    if rewind {
        rt.update(|s, tx| tx.record_rewind(s.rewind.as_ref()));
    }
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    (rt, rev)
}

fn arm_shape_tick(rt: &mut Runtime<ShapeTickState>) {
    let due = rt.wake_deadline().expect("stepped dot cycle wake");
    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due + 0.01));
}

fn bar_index(rt: &Runtime<ShapeTickState>, w: f32) -> usize {
    rt.instances
        .iter()
        .position(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.rect[2] - w).abs() < 0.01)
        .unwrap_or_else(|| panic!("a {w} wide bar"))
}

#[test]
fn paint_cycle_tick_splices_a_passive_shape_then_resumes_a_pure_dot_cycle() {
    const DT: f64 = 1.0 / 60.0;
    let (mut web, web_rev) = shape_tick_runtime(false);
    let (mut ordinary, ordinary_rev) = shape_tick_runtime(false);
    ordinary.wall_start = web.wall_start;
    assert!(!web.core().cycle_paint().1.is_empty(), "the dot cycle steps before the bump");
    web_rev.set(1);
    ordinary_rev.set(1);
    arm_shape_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick(), "paint_cycle_tick must splice a same-length passive shape beside the dot");
    assert!(web.core().cycle_shape_spliced(), "a spliced revision must reach the host's damage diff");
    assert!(!web.core().has_dirty_versioned_shape(), "the spliced revision is painted");
    let bar = bar_index(&web, 18.0);
    assert!(
        !web.core().cycle_paint().1.contains(&(bar as u32)),
        "a spliced bar keeps its slot, so the slot list alone can never name it"
    );
    ordinary.core_mut().set_loop_check_clock(web.clock);
    ordinary.frame(DT);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&web.instances[bar..bar + 2]),
        bytemuck::cast_slice::<Instance, u8>(&ordinary.instances[bar..bar + 2]),
        "the spliced bars must match an ordinary paint exactly"
    );
    assert_instances_close(&web.instances, &ordinary.instances, "shape tick");
    web_rev.set(0);
    arm_shape_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick(), "shrinking 18 -> 12 splices in place");
    assert!(web.core().cycle_shape_spliced(), "a shrunk bar leaves stale pixels unless the host diffs");
    assert!((web.instances[bar_index(&web, 12.0)].rect[2] - 12.0).abs() < 0.01);
    assert!(!web.core().has_dirty_versioned_shape(), "the shrinking revision is painted");
    arm_shape_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick(), "the dot keeps stepping");
    assert!(!web.core().cycle_shape_spliced(), "a pure dot tick arms slot-only frames again");
    assert!(!web.core().cycle_paint().1.is_empty(), "the dot slots still step");
}

#[test]
fn paint_cycle_tick_declines_length_changing_shape_rev_without_mutating() {
    let (mut web, rev) = shape_tick_runtime(false);
    let before: Vec<u8> = bytemuck::cast_slice(&web.instances).to_vec();
    let paint = web.core().paint_count();
    rev.set(2);
    arm_shape_tick(&mut web);
    assert!(
        !web.core_mut().paint_cycle_tick(),
        "a length-changing revision takes an ordinary frame"
    );
    assert!(!web.core().cycle_shape_spliced(), "a declined tick splices nothing");
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&web.instances),
        before.as_slice(),
        "a declined tick writes no instance"
    );
    assert_eq!(web.core().paint_count(), paint, "a declined tick never bumps the paint id");
    assert!(web.core().has_dirty_versioned_shape(), "a declined splice keeps the revision dirty");
}

#[test]
fn paint_cycle_tick_splices_passive_shape_bump_with_rewind_attached() {
    let (mut web, rev) = shape_tick_runtime(true);
    let frames0 = web.state.rewind.as_ref().expect("the test attaches Rewind").frames();
    assert!(frames0 >= 1 && web.core().motion.rewind_can_record_unchanged(web.viewport));
    rev.set(1);
    arm_shape_tick(&mut web);
    assert!(web.core_mut().paint_cycle_tick(), "a Rewind-attached tick splices a fixed-arity shape bump");
    assert!(web.core().cycle_shape_spliced() && !web.core().has_dirty_versioned_shape());
    let rewind = web.state.rewind.as_ref().expect("the test attaches Rewind");
    assert_eq!(rewind.frames(), frames0 + 1, "paint_cycle_tick must append an unchanged Rewind frame");
    let clip = rewind.freeze();
    assert_eq!((clip.frame(frames0 - 1), clip.changes(frames0).is_empty()), (clip.frame(frames0), true));
}

#[test]
fn paint_cycle_tick_hold_keeps_stepping_a_passive_only_shape_bump() {
    let (mut web, rev) = shape_tick_runtime(false);
    web.core_mut().paint.passive_shape_mode = PassiveShapeMode::Hold;
    let bar = bar_index(&web, 12.0);
    let before: Vec<u8> = bytemuck::cast_slice(&web.instances[bar..bar + 2]).to_vec();
    rev.set(1);
    arm_shape_tick(&mut web);
    assert!(
        web.core_mut().paint_cycle_tick(),
        "Hold ignores passive bumps, so the dot keeps stepping"
    );
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&web.instances[bar..bar + 2]),
        before.as_slice(),
        "Hold holds the passive shape unchanged"
    );
    assert!(!web.core().cycle_shape_spliced(), "a held shape is never spliced");
    assert!(web.core().has_dirty_versioned_shape(), "Hold leaves the passive revision unpainted");
}
