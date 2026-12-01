use super::*;
use crate::el::{El, col, el, icon};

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
            assert_eq!(stepped.instances[idx].params[1], KIND_GLYPH);
            if stepped.instances[idx].params[0] > 0.0 {
                saw_nonzero = true;
            }
            // Keep ordinary frame's clock identical to the stepped runtime's.
            ordinary.core_mut().paint.keep.cycles.check_clock = Some(stepped.clock);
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
        ordinary.core_mut().paint.keep.cycles.check_clock = Some(stepped.clock);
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
    assert_eq!(run(out_of_sight), Err("a rotation out of sight"));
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
    let glyph = rt.instances.iter().find(|i| i.params[1] == KIND_GLYPH).expect("icon glyph");
    assert_eq!(glyph.params[0], 0.0, "holds calm 0-radian pose");
    assert_eq!(glyph.uv[2], 0.0, "stays on crisp 1:1 resting icon path");
    assert_eq!(rt.core_mut().loop_step(1.0 / 60.0), Err("a rotation paint didn't record"));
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
        ordinary.core_mut().paint.keep.cycles.check_clock = Some(stepped.clock);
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

    let cases: &[(&str, fn(&(), &mut Cx<()>) -> El, bool)] = &[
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
        let has_layer = stepped.instances.iter().any(|q| q.params[1] == crate::render::KIND_LAYER);
        assert_eq!(has_layer, expect_layer, "{label}: layer fold expectation");
        assert_instances_identical(&stepped.instances, &ordinary.instances, &format!("{label} frame 0"));

        let dt = 1.0 / 60.0;
        for frame in 1..=40 {
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("{label} frame {frame}: loop_step refused: {why}"));
            assert_eq!(patched.len(), 1, "{label} frame {frame}: patches only the spinner glyph");
            ordinary.core_mut().paint.keep.cycles.check_clock = Some(stepped.clock);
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
        ordinary.core_mut().paint.keep.cycles.check_clock = Some(stepped.clock);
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
