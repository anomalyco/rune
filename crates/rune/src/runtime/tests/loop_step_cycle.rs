//! Regression tests for `El::cycle` loop-only stepping on elements with children or leaf text,
//! icons, and borders (#3621).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::time::Duration;

use super::*;
use crate::el::{icon, row};
use crate::text::Icon;
use crate::{Color, Cycle, text};

const CYCLE_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
const ZERO_STOPS: &[(f32, f32)] = &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)];
const RED: Color = Color { r: 1.0, g: 0.15, b: 0.15, a: 1.0 };

static STATIC_DOT_ICON: Icon = Icon {
    name: "loop-step-cycle-static-icon",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

static COLOR_BADGE_ICON: Icon = Icon {
    name: "loop-step-cycle-color-icon",
    view: 16.0,
    body: r##"<circle cx="8" cy="8" r="6" fill="#ff5500"/>"##,
};

static ANIM_PULSE_ICON: Icon = Icon {
    name: "loop-step-cycle-anim-pulse",
    view: 24.0,
    body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="butt"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></path>"#,
};

fn cycle(fps: f32) -> Cycle {
    Cycle { period: 1.0, phase: 0.0, stops: CYCLE_STOPS, still: 0.5, fps }
}

fn set_wall_clock<S: 'static>(rt: &mut Runtime<S>, secs: f64) {
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(secs));
}

fn assert_instances_close(stepped: &[Instance], ordinary: &[Instance], eps: f32, label: &str) {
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
            diff <= eps,
            "{label}: instance {idx} (kind {}) differed by {diff} > {eps}: stepped=(fill={:?}, border={:?}, params={:?}) ordinary=(fill={:?}, border={:?}, params={:?})",
            b.params[1], a.fill, a.border, a.params, b.fill, b.border, b.params,
        );
    }
}

fn assert_inh_close<S: 'static>(stepped: &Runtime<S>, ordinary: &Runtime<S>, node: usize, label: &str) {
    let s = stepped.core().paint.inh_scratch[node];
    let o = ordinary.core().paint.inh_scratch[node];
    let sm = stepped.core().paint.inh_mod_of(&s);
    let om = ordinary.core().paint.inh_mod_of(&o);
    assert!(
        (s.opacity - o.opacity).abs() <= 1e-5
            && (sm.paint_opacity - om.paint_opacity).abs() <= 1e-5
            && (sm.hit_opacity - om.hit_opacity).abs() <= 1e-5,
        "{label}: inh_scratch[{node}] mismatch: stepped=({}, {}, {}) ordinary=({}, {}, {})",
        s.opacity, sm.paint_opacity, sm.hit_opacity, o.opacity, om.paint_opacity, om.hit_opacity,
    );
}

#[test]
fn cycle_badge_with_text_child_steps_loop_only_and_matches_ordinary_frames() {
    fn view(fps: &f32, _: &mut Cx<f32>) -> El {
        row().key("root").size(160.0, 60.0).child(
            el().key("dot")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .child(text("!").key("glyph").color(Color::BLACK))
                .cycle(cycle(*fps)),
        )
    }

    for scale in [1.0f32, 1.5] {
        for fps in [20.0f32, Cycle::DISPLAY_RATE] {
            let mut stepped = Runtime::new(fps, view, (160.0, 60.0), Env::new(true, scale));
            let mut ordinary = Runtime::new(fps, view, (160.0, 60.0), Env::new(true, scale));
            set_wall_clock(&mut stepped, 0.0);
            ordinary.wall_start = stepped.wall_start;

            let anim = stepped.frame(0.0);
            assert_eq!(anim, fps == Cycle::DISPLAY_RATE);
            ordinary.core_mut().set_loop_check_clock(stepped.clock);
            ordinary.frame(0.0);

            let paint0 = stepped.core().paint_count();
            let layer_idx = stepped
                .instances
                .iter()
                .position(|q| q.kind() == Some(crate::render::Kind::Layer))
                .expect("filled badge with text child opens an opacity layer");
            assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect)));
            assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)));
            assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::LayerEnd)));

            let dot_node = stepped.tree.nodes.iter().position(|n| n.named("dot")).unwrap();
            let glyph_node = stepped.tree.nodes.iter().position(|n| n.named("glyph")).unwrap();

            // Step across a full 1.0 s cycle (including past peak v == 1.0 at t = 0.5).
            let dt = 0.05;
            for step in 1..=20 {
                let next_wall = if fps > 0.0 {
                    stepped.wake_deadline().expect("stepped wake armed") + 0.001
                } else {
                    step as f64 * dt
                };
                set_wall_clock(&mut stepped, next_wall);
                let patched = stepped
                    .core_mut()
                    .loop_step(dt)
                    .unwrap_or_else(|why| panic!("scale={scale} fps={fps} step={step}: refused: {why}"));
                assert_eq!(patched, vec![layer_idx as u32]);
                assert_eq!(stepped.core().paint_count(), paint0, "loop_step must skip full paint");

                ordinary.core_mut().set_loop_check_clock(stepped.clock);
                ordinary.frame(dt);
                let label = format!("scale={scale} fps={fps} step={step}");
                assert_instances_close(&stepped.instances, &ordinary.instances, 0.0, &label);
                assert_inh_close(&stepped, &ordinary, dot_node, &label);
                assert_inh_close(&stepped, &ordinary, glyph_node, &label);
            }
            if fps > 0.0 {
                assert!(stepped.wake_deadline().is_some_and(|w| w > stepped.clock));
            }
        }
    }

    // Virtual-clock RUNE_LOOP_CHECK=1 parity, explicitly landing on exact peak t = 0.5 (v == 1.0).
    let mut checked = Runtime::new(20.0f32, view, (160.0, 60.0), Env::new(true, 1.0));
    checked.frame(0.0);
    for step in 1..=20 {
        let dt = 0.05;
        assert_eq!(
            checked.core_mut().loop_step_checked(dt),
            Err("checked against an ordinary frame"),
            "checked step {step} must not refuse",
        );
        checked.frame(dt);
        assert_eq!(
            checked.core_mut().loop_checked(),
            Some((0, 0.0)),
            "checked step {step} must match ordinary frame bit-for-bit (including v == 1.0)",
        );
    }

    // Initial ordinary paint landing directly on peak stop t = 0.5 (v == 1.0) still records a slot.
    let mut at_peak = Runtime::new(20.0f32, view, (160.0, 60.0), Env::new(true, 1.0));
    at_peak.core_mut().set_loop_check_clock(0.5);
    at_peak.clock = 0.5;
    set_wall_clock(&mut at_peak, 0.5);
    at_peak.frame(0.0);
    let paint0 = at_peak.core().paint_count();
    let due = at_peak.wake_deadline().expect("stepped wake armed at peak");
    set_wall_clock(&mut at_peak, due + 0.001);
    let patched = at_peak
        .core_mut()
        .loop_step(due + 0.001 - 0.5)
        .expect("cycle initially painted at v == 1.0 must step loop-only");
    assert_eq!(patched.len(), 1);
    assert_eq!(at_peak.core().paint_count(), paint0);
}

#[test]
fn cycle_container_with_single_child_primitive_folds_and_steps_under_faded_parent() {
    fn plain(_: &(), _: &mut Cx<()>) -> El {
        el().size(80.0, 40.0).child(
            el().key("badge")
                .size(16.0, 16.0)
                .a11y_hidden()
                .child(text("!").key("glyph").color(Color::WHITE))
                .cycle(cycle(20.0)),
        )
    }
    fn under_faded_parent(_: &(), _: &mut Cx<()>) -> El {
        el().size(80.0, 40.0).child(
            el().size(16.0, 16.0).opacity(0.5).child(
                el().key("badge")
                    .size(16.0, 16.0)
                    .a11y_hidden()
                    .child(text("!").key("glyph").color(Color::WHITE))
                    .cycle(cycle(20.0)),
            ),
        )
    }

    for (label, view) in [
        ("plain_folded", plain as fn(&(), &mut Cx<()>) -> El),
        ("double_folded", under_faded_parent),
    ] {
        let mut stepped = Runtime::new((), view, (80.0, 40.0), Env::new(true, 1.0));
        let mut ordinary = Runtime::new((), view, (80.0, 40.0), Env::new(true, 1.0));
        set_wall_clock(&mut stepped, 0.0);
        ordinary.wall_start = stepped.wall_start;

        stepped.frame(0.0);
        ordinary.core_mut().set_loop_check_clock(stepped.clock);
        ordinary.frame(0.0);
        assert!(
            !stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)),
            "{label}: single-glyph container layer should fold",
        );
        assert_eq!(stepped.instances.len(), 1);
        assert_eq!(stepped.instances[0].kind(), Some(crate::render::Kind::Glyph));

        let paint0 = stepped.core().paint_count();
        let badge = stepped.tree.nodes.iter().position(|n| n.named("badge")).unwrap();
        let glyph = stepped.tree.nodes.iter().position(|n| n.named("glyph")).unwrap();
        let dt = 0.05;
        for step in 1..=12 {
            let due = stepped.wake_deadline().expect("stepped wake armed");
            set_wall_clock(&mut stepped, due + 0.001);
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("{label} step {step}: refused: {why}"));
            assert_eq!(patched, vec![0]);
            assert_eq!(stepped.core().paint_count(), paint0);
            ordinary.core_mut().set_loop_check_clock(stepped.clock);
            ordinary.frame(dt);
            assert_instances_close(&stepped.instances, &ordinary.instances, 1e-5, &format!("{label} step {step}"));
            assert_inh_close(&stepped, &ordinary, badge, &format!("{label} step {step}"));
            assert_inh_close(&stepped, &ordinary, glyph, &format!("{label} step {step}"));
        }

        // Web `paint_cycle_tick` + `cycle_paint` path also patches folded slot 0 cleanly.
        let mut web = Runtime::new((), view, (80.0, 40.0), Env::new(true, 1.0));
        set_wall_clock(&mut web, 0.0);
        web.frame(0.0);
        assert_eq!(web.core().cycle_paint().1, vec![0]);
        let due = web.wake_deadline().expect("web stepped wake");
        set_wall_clock(&mut web, due + 0.005);
        assert!(web.core_mut().paint_cycle_tick(), "{label}: web paint_cycle_tick must step");
        if label == "double_folded" {
            assert!(web.instances[0].fill[3] <= 0.5001, "folded glyph alpha stays scaled by 0.5");
        }
    }
}

#[test]
fn cycle_pill_with_icon_label_border_and_dim_child_steps_loop_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 60.0).child(
            row()
                .key("pill")
                .padding(4.0)
                .gap(4.0)
                .radius(8.0)
                .fill(RED)
                .border(1.0, Color::WHITE)
                .a11y_hidden()
                .child(icon(&STATIC_DOT_ICON, 12.0).color(Color::WHITE))
                .child(
                    el().child(text("LIVE").color(Color::WHITE).opacity(0.6)),
                )
                .cycle(cycle(20.0)),
        )
    }

    let mut checked = Runtime::new((), view, (200.0, 60.0), Env::new(true, 1.5));
    checked.frame(0.0);
    assert!(checked.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)));
    for step in 1..=12 {
        let dt = 0.05;
        assert_eq!(checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
        checked.frame(dt);
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "pill step {step}");
    }
}

#[test]
fn cycle_unisolated_leaves_text_fill_text_icons_and_border_step_loop_only() {
    fn text_single(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(text("!").key("leaf").color(Color::WHITE).a11y_hidden().cycle(cycle(20.0)))
    }
    fn text_multi(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(text("LIVE").key("leaf").color(Color::WHITE).a11y_hidden().cycle(cycle(20.0)))
    }
    fn text_with_fill(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            text("Hi")
                .key("leaf")
                .size(48.0, 20.0)
                .fill(RED)
                .color(Color::WHITE)
                .a11y_hidden()
                .cycle(cycle(20.0)),
        )
    }
    fn text_in_faded_parent(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            el().size(40.0, 20.0).opacity(0.5).child(
                text("!").key("leaf").color(Color::WHITE).a11y_hidden().cycle(cycle(20.0)),
            ),
        )
    }
    fn mono_icon_with_fill(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            icon(&STATIC_DOT_ICON, 16.0)
                .key("leaf")
                .size(20.0, 20.0)
                .fill(Color::BLACK)
                .color(Color::WHITE)
                .a11y_hidden()
                .cycle(cycle(20.0)),
        )
    }
    fn color_icon_leaf(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            icon(&COLOR_BADGE_ICON, 16.0).key("leaf").a11y_hidden().cycle(cycle(20.0)),
        )
    }
    fn bordered_dot(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            el().key("leaf")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .border(1.0, RED)
                .a11y_hidden()
                .cycle(cycle(20.0)),
        )
    }

    type ViewFn = fn(&(), &mut Cx<()>) -> El;
    let cases: &[(&str, ViewFn, usize)] = &[
        ("text_single", text_single, 1),
        ("text_multi", text_multi, 4),
        ("text_with_fill", text_with_fill, 3),
        ("text_in_faded_parent", text_in_faded_parent, 1),
        ("mono_icon_with_fill", mono_icon_with_fill, 2),
        ("color_icon_leaf", color_icon_leaf, 1),
        ("bordered_dot", bordered_dot, 1),
    ];

    for &(label, view, min_patched) in cases {
        let mut stepped = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
        let mut ordinary = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
        set_wall_clock(&mut stepped, 0.0);
        ordinary.wall_start = stepped.wall_start;

        stepped.frame(0.0);
        ordinary.core_mut().set_loop_check_clock(stepped.clock);
        ordinary.frame(0.0);
        if label == "color_icon_leaf" {
            assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Image)));
        }
        let paint0 = stepped.core().paint_count();
        let leaf = stepped.tree.nodes.iter().position(|n| n.named("leaf")).unwrap();
        let dt = 0.05;
        for step in 1..=12 {
            let due = stepped.wake_deadline().expect("stepped wake armed");
            set_wall_clock(&mut stepped, due + 0.001);
            let patched = stepped
                .core_mut()
                .loop_step(dt)
                .unwrap_or_else(|why| panic!("{label} step {step}: refused: {why}"));
            assert!(
                patched.len() >= min_patched,
                "{label} step {step}: expected >= {min_patched} patched instances, got {patched:?}",
            );
            assert!(patched.windows(2).all(|w| w[0] < w[1]), "{label}: patched ascending: {patched:?}");
            assert_eq!(stepped.core().paint_count(), paint0);
            ordinary.core_mut().set_loop_check_clock(stepped.clock);
            ordinary.frame(dt);
            assert_instances_close(&stepped.instances, &ordinary.instances, 1e-5, &format!("{label} step {step}"));
            assert_inh_close(&stepped, &ordinary, leaf, &format!("{label} step {step}"));
        }

        // Virtual-clock RUNE_LOOP_CHECK=1 check passes with 0 differing instances.
        let mut checked = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
        checked.frame(0.0);
        for step in 1..=6 {
            assert_eq!(
                checked.core_mut().loop_step_checked(dt),
                Err("checked against an ordinary frame"),
                "{label} checked step {step}",
            );
            checked.frame(dt);
            assert_eq!(
                checked.core_mut().loop_checked().map(|(d, _)| d),
                Some(0),
                "{label} checked step {step}: zero differing instances",
            );
        }
    }
}

#[test]
fn sibling_cycle_badges_beside_animated_icon_step_together() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(200.0, 40.0)
            .gap(8.0)
            .child(
                el().key("b1")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .child(text("!").color(Color::BLACK))
                    .cycle(cycle(10.0)),
            )
            .child(icon(&ANIM_PULSE_ICON, 20.0).key("anim").color(Color::WHITE))
            .child(
                el().key("b2")
                    .size(16.0, 16.0)
                    .fill(RED)
                    .a11y_hidden()
                    .child(text("2").color(Color::WHITE))
                    .cycle(Cycle { phase: 0.25, ..cycle(10.0) }),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0));
    let paint0 = rt.core().paint_count();
    let due = rt.wake_deadline().expect("wake armed");
    set_wall_clock(&mut rt, due + 0.001);
    let patched = rt.core_mut().loop_step(due + 0.001).expect("sibling badges + icon step");
    assert_eq!(rt.core().paint_count(), paint0);
    assert!(patched.len() >= 3, "expected both badge layers + animated icon patched: {patched:?}");
    assert!(patched.windows(2).all(|w| w[0] < w[1]), "patched strictly ascending");
}

#[test]
fn cycle_with_children_works_when_paint_keep_copies_descendant() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).child(
            el().key("badge")
                .size(24.0, 24.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .child(el().key("inner").size(16.0, 16.0).fill(RED).child(text("!").key("glyph").color(Color::WHITE)))
                .cycle(cycle(20.0)),
        )
    }

    let mut stepped = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    let mut ordinary = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    stepped.core_mut().set_paint_keep_force_copy(true);
    stepped.core_mut().set_loop_check_clock(0.0);
    set_wall_clock(&mut stepped, 0.0);
    stepped.frame(0.0);
    // Second ordinary paint at the same clock so PaintKeep can reuse the unchanged child subtree.
    stepped.core_mut().set_loop_check_clock(0.0);
    stepped.invalidate();
    stepped.frame(0.0);

    let paint0 = stepped.core().paint_count();
    let glyph = stepped.tree.nodes.iter().position(|n| n.named("glyph")).unwrap();
    set_wall_clock(&mut stepped, 0.151);
    let patched = stepped.core_mut().loop_step(0.05).expect("cycle steps after PaintKeep copy");
    assert_eq!(patched.len(), 1);
    assert_eq!(stepped.core().paint_count(), paint0);

    ordinary.core_mut().set_loop_check_clock(stepped.clock);
    ordinary.frame(0.0);
    assert_instances_close(&stepped.instances, &ordinary.instances, 0.0, "after paint_keep copy");
    assert_inh_close(&stepped, &ordinary, glyph, "after paint_keep copy");
}

#[test]
fn cycle_subtree_refusals_nested_loop_input_layer_lifted_zero_stop_and_visibility_flip() {
    let run = |view: fn(&(), &mut Cx<()>) -> El| -> Result<Vec<u32>, &'static str> {
        let mut rt = Runtime::new((), view, (160.0, 60.0), Env::new(true, 1.0));
        set_wall_clock(&mut rt, 0.0);
        rt.frame(0.0);
        set_wall_clock(&mut rt, 0.06);
        rt.core_mut().loop_step(0.06)
    };

    fn nested_cycle(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(8.0, 8.0).fill(RED).a11y_hidden().cycle(cycle(20.0)),
        )
    }
    assert_eq!(run(nested_cycle), Err("a cycle with a nested loop"));

    fn nested_rotation(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            icon(&STATIC_DOT_ICON, 12.0).color(Color::BLACK).looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }
    assert_eq!(run(nested_rotation), Err("a cycle with a nested loop"));

    fn nested_anim_icon(_: &(), _: &mut Cx<()>) -> El {
        el().size(24.0, 24.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            icon(&ANIM_PULSE_ICON, 16.0).color(Color::BLACK),
        )
    }
    assert_eq!(run(nested_anim_icon), Err("a cycle with a nested loop"));

    fn child_focusable(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(8.0, 8.0).focusable(true),
        )
    }
    assert_eq!(run(child_focusable), Err("a cycle that takes input"));

    fn child_hit(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(8.0, 8.0).hit(),
        )
    }
    assert_eq!(run(child_hit), Err("a cycle that takes input"));

    fn child_selectable(_: &(), _: &mut Cx<()>) -> El {
        el().size(40.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            text("!").selectable(true),
        )
    }
    assert_eq!(run(child_selectable), Err("a cycle that takes input"));

    fn child_cached(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(10.0, 10.0).fill(RED).cache(),
        )
    }
    assert_eq!(run(child_cached), Err("a cycle in a layer"));

    fn child_blurred(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(10.0, 10.0).fill(RED).blur(2.0),
        )
    }
    assert_eq!(run(child_blurred), Err("a cycle in a layer"));

    fn child_rotated(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(10.0, 10.0).fill(RED).rotate(0.5),
        )
    }
    assert_eq!(run(child_rotated), Err("a cycle in a layer"));

    fn child_raised(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(10.0, 10.0).fill(RED).raise(),
        )
    }
    assert_eq!(run(child_raised), Err("a cycle with a lifted child"));

    fn child_crosses_cull_threshold(_: &(), _: &mut Cx<()>) -> El {
        // At v = 0.2, effective_opacity = 0.0006 <= 0.001; at v = 1.0, 0.003 > 0.001.
        el().size(20.0, 20.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)).child(
            el().size(10.0, 10.0).fill(RED).opacity(0.003),
        )
    }
    assert_eq!(run(child_crosses_cull_threshold), Err("a cycle that shows or hides a child"));

    fn visible_to_a11y(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0).fill(Color::WHITE).cycle(cycle(20.0)).child(text("!"))
    }
    assert_eq!(run(visible_to_a11y), Err("a cycle screen readers see"));

    fn zero_stop(_: &(), _: &mut Cx<()>) -> El {
        el().size(20.0, 20.0)
            .fill(Color::WHITE)
            .a11y_hidden()
            .child(text("!"))
            .cycle(Cycle { period: 1.0, phase: 0.0, stops: ZERO_STOPS, still: 0.5, fps: 20.0 })
    }
    assert_eq!(run(zero_stop), Err("a cycle paint didn't record"));

    fn leaf_with_brightness(_: &(), _: &mut Cx<()>) -> El {
        text("!").color(Color::WHITE).brightness(0.5).a11y_hidden().cycle(cycle(20.0))
    }
    assert!(run(leaf_with_brightness).is_err(), "un-isolated leaf with brightness must refuse");
}

#[test]
fn offscreen_cycle_and_rotation_keep_visible_loops_on_loop_step_and_resume_on_scroll() {
    fn spinner_dots(prefix: &str, fps: f32) -> El {
        let mut box_el = el().key(format!("{prefix}-box")).size(24.0, 24.0);
        for d in 0..4 {
            let phase = d as f32 * 0.25;
            box_el = box_el.child(
                el().key(format!("{prefix}-d{d}"))
                    .absolute((d % 2) as f32 * 10.0, (d / 2) as f32 * 10.0)
                    .size(6.0, 6.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle { period: 1.0, phase, stops: CYCLE_STOPS, still: 0.5, fps }),
            );
        }
        box_el
    }

    // 1. One visible stepped cycle cluster + one scrolled far out of view (y = 5000).
    fn cycle_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 300.0)
            .child(spinner_dots("top", 30.0))
            .child(
                col().key("scroll")
                    .size(400.0, 260.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().key("pad-top").size(400.0, 200.0))
                    .child(spinner_dots("mid", 30.0))
                    .child(el().key("pad-bot").size(400.0, 4800.0))
                    .child(spinner_dots("far", 30.0)),
            )
    }

    let mut stepped = Runtime::new((), cycle_view, (400.0, 300.0), Env::new(true, 1.0));
    let mut ordinary = Runtime::new((), cycle_view, (400.0, 300.0), Env::new(true, 1.0));
    set_wall_clock(&mut stepped, 0.0);
    ordinary.wall_start = stepped.wall_start;

    assert!(!stepped.frame(0.0), "stepped cycles sleep on loop_wake");
    ordinary.core_mut().set_loop_check_clock(stepped.clock);
    ordinary.frame(0.0);

    // At scroll y = 0: "top" (4 dots) and "mid" (4 dots) are in view; "far" (4 dots at y ~ 5024) is culled.
    let paint0 = stepped.core().paint_count();
    let due = stepped.wake_deadline().expect("visible stepped cycles arm wake");
    set_wall_clock(&mut stepped, due + 0.001);
    let patched = stepped
        .core_mut()
        .loop_step(due + 0.001)
        .unwrap_or_else(|why| panic!("offscreen cycle must not refuse loop_step: {why}"));
    assert_eq!(patched.len(), 8, "steps only the 8 visible dots, not the 4 offscreen dots");
    assert_eq!(stepped.core().paint_count(), paint0, "loop_step skips full paint");
    ordinary.core_mut().set_loop_check_clock(stepped.clock);
    ordinary.frame(due + 0.001);
    assert_instances_close(&stepped.instances, &ordinary.instances, 0.0, "cycle with offscreen peer");

    // Web paint_cycle_tick also succeeds while the offscreen cycle is culled.
    let mut web = Runtime::new((), cycle_view, (400.0, 300.0), Env::new(true, 1.0));
    set_wall_clock(&mut web, 0.0);
    assert!(!web.frame(0.0));
    let web_due = web.wake_deadline().expect("web wake armed");
    set_wall_clock(&mut web, web_due + 0.001);
    assert!(web.core_mut().paint_cycle_tick(), "web paint_cycle_tick succeeds with offscreen cycles");

    // Scroll "far" into view (now "mid" is scrolled above, "top" + "far" are in view: still 8 dots).
    // Run one extra frame past the instant-scroll hover hold (`NUDGE_HOLD = 2/60s`) so `keep.mixed` clears.
    stepped.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 5000.0));
    ordinary.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 5000.0));
    for _ in 0..2 {
        let t_next = stepped.clock + 0.05;
        set_wall_clock(&mut stepped, t_next);
        stepped.frame(0.05);
        ordinary.core_mut().set_loop_check_clock(stepped.clock);
        ordinary.frame(0.05);
    }

    let paint1 = stepped.core().paint_count();
    assert!(paint1 > paint0, "scroll repainted to bring offscreen cycle into view");
    let due2 = stepped.wake_deadline().expect("scrolled-in cycle arms wake");
    let dt2 = due2 + 0.001 - stepped.clock;
    set_wall_clock(&mut stepped, due2 + 0.001);
    let patched2 = stepped
        .core_mut()
        .loop_step(dt2)
        .unwrap_or_else(|why| panic!("scrolled-in cycle must take loop_step: {why}"));
    assert_eq!(patched2.len(), 8, "steps both visible top and scrolled-in far dots");
    assert_eq!(stepped.core().paint_count(), paint1, "loop_step resumes after scroll");
    ordinary.core_mut().set_loop_check_clock(stepped.clock);
    ordinary.frame(dt2);
    assert_instances_close(&stepped.instances, &ordinary.instances, 0.0, "cycle after scroll into view");

    // Virtual-clock loop_step_checked parity with both visible + offscreen cycles.
    let mut checked = Runtime::new((), cycle_view, (400.0, 300.0), Env::new(true, 1.0));
    checked.frame(0.0);
    let c_due = checked.wake_deadline().expect("checked wake");
    assert_eq!(checked.core_mut().loop_step_checked(c_due + 0.001), Err("checked against an ordinary frame"));
    checked.frame(c_due + 0.001);
    assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)));

    // 2. Visible Rotation + scrolled-out Rotation; scroll brings both into view.
    fn rotation_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(
                icon(&STATIC_DOT_ICON, 16.0)
                    .key("vis-spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(
                col().key("scroll")
                    .size(200.0, 160.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().size(200.0, 600.0))
                    .child(
                        icon(&STATIC_DOT_ICON, 16.0)
                            .key("hid-spin")
                            .color(Color::WHITE)
                            .looping(rune_motion::LoopSpec::rotation(1.0)),
                    ),
            )
    }

    let mut rot = Runtime::new((), rotation_view, (200.0, 200.0), Env::new(true, 1.0));
    set_wall_clock(&mut rot, 0.0);
    assert!(rot.frame(0.0));
    let rot_paint0 = rot.core().paint_count();
    set_wall_clock(&mut rot, 1.0 / 60.0);
    let rot_patched = rot
        .core_mut()
        .loop_step(1.0 / 60.0)
        .unwrap_or_else(|why| panic!("offscreen rotation must not refuse loop_step: {why}"));
    assert_eq!(rot_patched.len(), 1, "patches only the visible rotation");
    assert_eq!(rot.core().paint_count(), rot_paint0);

    // Scroll hidden rotation into view and clear the instant-scroll hover hold: now BOTH rotations step via loop_step.
    rot.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 600.0));
    for _ in 0..2 {
        let t_next = rot.clock + 0.05;
        set_wall_clock(&mut rot, t_next);
        assert!(rot.frame(0.05));
    }
    let rot_paint1 = rot.core().paint_count();
    let t_step = rot.clock + 1.0 / 60.0;
    set_wall_clock(&mut rot, t_step);
    let rot_both = rot
        .core_mut()
        .loop_step(1.0 / 60.0)
        .unwrap_or_else(|why| panic!("both visible rotations must step via loop_step: {why}"));
    assert_eq!(rot_both.len(), 2, "patches both visible rotations once scrolled into view");
    assert_eq!(rot.core().paint_count(), rot_paint1);

    let mut rot_chk = Runtime::new((), rotation_view, (200.0, 200.0), Env::new(true, 1.0));
    rot_chk.frame(0.0);
    assert_eq!(rot_chk.core_mut().loop_step_checked(1.0 / 60.0), Err("checked against an ordinary frame"));
    rot_chk.frame(1.0 / 60.0);
    assert_eq!(rot_chk.core_mut().loop_checked(), Some((0, 0.0)));
}

#[test]
fn offscreen_only_loops_arm_no_wake_and_cost_zero_frames() {
    fn offscreen_cycle(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll")
            .size(200.0, 120.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().size(200.0, 2000.0))
            .child(el().key("dot").size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(30.0)))
    }
    fn offscreen_rotation(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll")
            .size(200.0, 120.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().size(200.0, 2000.0))
            .child(
                icon(&STATIC_DOT_ICON, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
    }

    for (label, view) in [
        ("offscreen cycle", offscreen_cycle as fn(&(), &mut Cx<()>) -> El),
        ("offscreen rotation", offscreen_rotation as fn(&(), &mut Cx<()>) -> El),
    ] {
        let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
        set_wall_clock(&mut rt, 0.0);
        assert!(!rt.frame(0.0), "{label}: must not animate");
        assert_eq!(rt.wake_deadline(), None, "{label}: must arm no loop wake");
        assert_eq!(rt.core().ambient, None, "{label}: must set no ambient interval");
        set_wall_clock(&mut rt, 0.05);
        assert_eq!(rt.core_mut().loop_step(0.05), Err("no loop"), "{label}: loop_step reports no visible loop");
        assert!(!rt.core_mut().paint_cycle_tick(), "{label}: paint_cycle_tick stays idle");
    }
}

#[test]
fn visible_non_patchable_loop_still_refuses_beside_offscreen_loop() {
    // 1. Visible blurred cycle beside an offscreen cycle: must still refuse with the visible reason.
    fn blurred_and_offscreen(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 160.0)
            .child(el().key("good").size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)))
            .child(el().key("blurred").size(16.0, 16.0).fill(RED).blur(2.0).a11y_hidden().cycle(cycle(20.0)))
            .child(
                col().key("scroll")
                    .size(200.0, 100.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().size(200.0, 2000.0))
                    .child(el().key("off").size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0))),
            )
    }

    let mut rt = Runtime::new((), blurred_and_offscreen, (200.0, 160.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(!rt.frame(0.0));
    let due = rt.wake_deadline().expect("wake armed");
    set_wall_clock(&mut rt, due + 0.001);
    assert_eq!(
        rt.core_mut().loop_step(due + 0.001),
        Err("a cycle in a layer"),
        "visible non-patchable cycle must still refuse with its own reason, never 'a cycle out of sight'",
    );

    // 2. Visible slide starting outside its clip beside a visible cycle must still refuse (loop_vis is true).
    fn slide_sweeping_into_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = rune_motion::LoopSpec::slide(1.0, [0.0, -1.5], [0.0, 4.0]).easing(rune_motion::Easing::LINEAR);
        col().size(200.0, 120.0)
            .child(el().key("dot").size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)))
            .child(
                row().key("track")
                    .size(100.0, 8.0)
                    .clip_soft(0.0)
                    .child(el().key("bar").w_frac(0.25).h_full().fill(Color::WHITE).looping(spec)),
            )
    }

    let mut sl = Runtime::new((), slide_sweeping_into_view, (200.0, 120.0), Env::new(true, 1.0));
    set_wall_clock(&mut sl, 0.0);
    assert!(sl.frame(0.0), "visible slide starting outside clip runs continuously");
    set_wall_clock(&mut sl, 1.0 / 60.0);
    assert!(
        sl.core_mut().loop_step(1.0 / 60.0).is_err(),
        "visible slide starting outside clip must still refuse loop_step so it sweeps into view",
    );

    // 3. A counter-slide shimmer scrolled completely out of view must NOT refuse loop_step for a visible cycle.
    fn offscreen_shimmer_with_visible_cycle(_: &(), _: &mut Cx<()>) -> El {
        let w = 80.0;
        let spec = |a, b| rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0]).easing(rune_motion::Easing::LINEAR);
        let shimmer = el()
            .key("win")
            .size(w, 16.0)
            .clip_soft(4.0)
            .looping(spec(-1.0, 1.0))
            .child(el().key("lit").absolute(0.0, 0.0).size(w, 16.0).fill(Color::WHITE).looping(spec(1.0, -1.0)));
        col().size(200.0, 140.0)
            .child(el().key("dot").size(16.0, 16.0).fill(Color::WHITE).a11y_hidden().cycle(cycle(20.0)))
            .child(
                col().key("scroll")
                    .size(200.0, 100.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().size(200.0, 2000.0))
                    .child(shimmer),
            )
    }

    let mut sh = Runtime::new((), offscreen_shimmer_with_visible_cycle, (200.0, 140.0), Env::new(true, 1.0));
    set_wall_clock(&mut sh, 0.0);
    assert!(!sh.frame(0.0), "offscreen shimmer sleeps while visible stepped cycle wakes on timer");
    let sh_due = sh.wake_deadline().expect("visible cycle wake");
    set_wall_clock(&mut sh, sh_due + 0.001);
    let sh_patched = sh
        .core_mut()
        .loop_step(sh_due + 0.001)
        .unwrap_or_else(|why| panic!("offscreen shimmer must not refuse visible cycle loop_step: {why}"));
    assert_eq!(sh_patched.len(), 1);
}
