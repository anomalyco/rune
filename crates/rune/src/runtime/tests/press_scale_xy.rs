use super::*;
use crate::render::LAYER_AFFINE_PARAM;
use crate::runtime::motion::props::{P_PRESS_SCALE, P_PRESS_SCALE_Y};
use crate::{Anim, Color, Curve, ScrollSpec, TouchPhase};

const DT: f64 = 1.0 / 60.0;

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn info<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node index {key}"))
}

#[test]
fn press_scale_xy_transforms_about_origin_and_keeps_resting_hit_bounds() {
    #[derive(Default)]
    struct State {
        origin: Option<[f32; 2]>,
        presses: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut btn = el()
            .key("btn")
            .absolute(100.0, 60.0)
            .size(100.0, 40.0)
            .fill(Color::WHITE)
            .press_scale_xy(1.06, 0.94)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut State| s.presses += 1);
        if let Some([ox, oy]) = s.origin {
            btn = btn.origin(ox, oy);
        }
        el().size(320.0, 200.0).child(btn)
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let id = id_of(&rt, "btn");
    let btn_idx = idx_of(&rt, "btn");
    assert!(
        rt.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)),
        "resting press_scale_xy must not open a layer"
    );
    assert!(!rt.scene.store().has(id, P_PRESS_SCALE));
    assert!(!rt.scene.store().has(id, P_PRESS_SCALE_Y));

    // Press inside: non-uniform affine layer scales width 100 -> 106 and height 40 -> 37.6
    // centered at (150, 80) -> [97.0, 61.2, 106.0, 37.6].
    rt.pointer_move(150.0, 80.0);
    rt.pointer_down(150.0, 80.0);
    rt.frame(DT);

    let layer = rt
        .instances
        .iter()
        .find(|q| q.is_affine_layer())
        .expect("active non-uniform press_scale_xy must emit an affine layer");
    assert_eq!(layer.params[3], LAYER_AFFINE_PARAM);
    assert!(approx(layer.border[0], 1.06, 1e-4), "sx={}", layer.border[0]);
    assert!(approx(layer.border[3], 0.94, 1e-4), "sy={}", layer.border[3]);
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap(), 1.06, 1e-4));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE_Y).unwrap(), 0.94, 1e-4));

    let pressed = info(&rt, "btn");
    assert!(
        approx(pressed.rect[0], 97.0, 0.05)
            && approx(pressed.rect[1], 61.2, 0.05)
            && approx(pressed.rect[2], 106.0, 0.05)
            && approx(pressed.rect[3], 37.6, 0.05),
        "unexpected center-origin pressed rect: {:?}",
        pressed.rect
    );

    // Hit geometry stays compensated to resting bounds [100..200, 60..100]:
    // inside resting top edge (y=60.5) hits even though squashed top is at 61.2;
    // outside resting right edge (x=202.0) misses even though stretched right is at 203.0.
    assert_eq!(rt.core().top_hit(150.0, 60.5), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 150.0, 60.5));
    assert_eq!(rt.core().top_hit(150.0, 59.5), None);
    assert!(!rt.core().node_contains(btn_idx, 150.0, 59.5));
    assert_eq!(rt.core().top_hit(199.5, 80.0), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 199.5, 80.0));
    assert_eq!(rt.core().top_hit(202.0, 80.0), None);
    assert!(!rt.core().node_contains(btn_idx, 202.0, 80.0));

    // Release inside fires on_press and returns to zero-layer rest.
    rt.pointer_up(150.0, 80.0);
    rt.frame(DT);
    assert_eq!(rt.state.presses, 1);
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap(), 1.0, 1e-4));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE_Y).unwrap(), 1.0, 1e-4));
    assert!(
        rt.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)),
        "released press_scale_xy returns to zero layers"
    );

    // Non-center El::origin(0.0, 0.0) pins the top-left corner at (100, 60) while scaling.
    rt.update(|s, _| s.origin = Some([0.0, 0.0]));
    rt.frame(DT);
    rt.pointer_move(150.0, 80.0);
    rt.pointer_down(150.0, 80.0);
    rt.frame(DT);

    let tl = info(&rt, "btn");
    assert!(
        approx(tl.rect[0], 100.0, 0.05)
            && approx(tl.rect[1], 60.0, 0.05)
            && approx(tl.rect[2], 106.0, 0.05)
            && approx(tl.rect[3], 37.6, 0.05),
        "unexpected top-left-origin pressed rect: {:?}",
        tl.rect
    );
    // Resting bottom edge (y=99.5) still hits; stretched beyond x=200 (x=204) still misses.
    let btn_idx = idx_of(&rt, "btn");
    assert_eq!(rt.core().top_hit(150.0, 99.5), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 150.0, 99.5));
    assert_eq!(rt.core().top_hit(204.0, 80.0), None);
    assert!(!rt.core().node_contains(btn_idx, 204.0, 80.0));
}

#[test]
fn uniform_press_scale_and_uniform_press_scale_xy_stay_zero_layer_crisp() {
    for use_xy in [false, true] {
        let mut rt = Runtime::new(
            use_xy,
            |&xy, _: &mut Cx<bool>| {
                let btn = el()
                    .key("btn")
                    .absolute(50.0, 40.0)
                    .size(100.0, 40.0)
                    .fill(Color::WHITE)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut bool| {});
                let btn = if xy {
                    btn.press_scale_xy(0.96, 0.96)
                } else {
                    btn.press_scale(0.96)
                };
                el().size(240.0, 140.0).child(btn)
            },
            (240.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let id = id_of(&rt, "btn");

        rt.pointer_move(100.0, 60.0);
        rt.pointer_down(100.0, 60.0);
        rt.frame(DT);

        assert!(
            rt.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)),
            "use_xy={use_xy}: uniform press scale must stay zero-layer crisp"
        );
        assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap(), 0.96, 1e-4));
        assert!(
            !rt.scene.store().has(id, P_PRESS_SCALE_Y),
            "use_xy={use_xy}: uniform press scale must leave P_PRESS_SCALE_Y untouched"
        );
        let pressed = info(&rt, "btn");
        assert!(
            approx(pressed.rect[2], 96.0, 0.05) && approx(pressed.rect[3], 38.4, 0.05),
            "use_xy={use_xy}: uniform rect={:?}",
            pressed.rect
        );
    }
}

#[test]
fn press_scale_xy_rejects_invalid_or_identity_factors_and_accepts_single_axis() {
    for (sx, sy) in [
        (1.0, 1.0),
        (0.0, 0.94),
        (1.06, 0.0),
        (-1.0, 0.94),
        (1.06, -0.5),
        (f32::NAN, 0.94),
        (1.06, f32::NAN),
        (f32::INFINITY, 1.0),
        (1.0, f32::NEG_INFINITY),
    ] {
        let e = el().press_scale_xy(sx, sy);
        assert!(
            e.handlers.is_empty(),
            "press_scale_xy({sx}, {sy}) must not allocate Handlers"
        );
    }

    let cleared = el().press_scale_xy(1.06, 0.94).press_scale_xy(1.0, 1.0);
    assert!(!cleared.handlers.has_press_scale());
    assert_eq!(cleared.handlers.press_scale_opt(), None);

    let y_only = el().press_scale_xy(1.0, 0.94);
    assert_eq!(y_only.handlers.press_scale_opt(), Some([1.0, 0.94]));
    let x_only = el().press_scale_xy(1.06, 1.0);
    assert_eq!(x_only.handlers.press_scale_opt(), Some([1.06, 1.0]));
}

#[test]
fn press_scale_xy_follows_press_motion_and_disables_under_reduced_motion() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .press_scale_xy(1.08, 0.92)
                .press_motion(Curve::linear(0.2), Curve::linear(0.2))
                .on_press(|_: &mut ()| {}),
        )
    }

    // Normal motion: both axes interpolate linearly to midpoints on down and release.
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = id_of(&rt, "btn");
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.frame(0.0);
    rt.frame(0.1);
    let mid_x = rt.scene.get(id, P_PRESS_SCALE).unwrap_or(1.0);
    let mid_y = rt.scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0);
    assert!(approx(mid_x, 1.04, 0.01), "down X midpoint ~1.04, got {mid_x}");
    assert!(approx(mid_y, 0.96, 0.01), "down Y midpoint ~0.96, got {mid_y}");
    assert!(info(&rt, "btn").moving, "ElementInfo::moving must be true while press_scale_xy animates");

    rt.frame(0.15);
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap_or(1.0), 1.08, 1e-4));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0), 0.92, 1e-4));

    rt.pointer_up(50.0, 20.0);
    rt.frame(0.0);
    rt.frame(0.1);
    let up_x = rt.scene.get(id, P_PRESS_SCALE).unwrap_or(1.0);
    let up_y = rt.scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0);
    assert!(approx(up_x, 1.04, 0.01), "release X midpoint ~1.04, got {up_x}");
    assert!(approx(up_y, 0.96, 0.01), "release Y midpoint ~0.96, got {up_y}");

    rt.frame(0.15);
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap_or(1.0), 1.0, 1e-4));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0, 1e-4));

    // Reduce Motion: both tracks remain idle at 1.0 with zero affine layers.
    let mut rm = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rm.set_system_reduced_motion(true);
    rm.frame(0.0);
    let rm_id = id_of(&rm, "btn");
    rm.pointer_move(50.0, 20.0);
    rm.pointer_down(50.0, 20.0);
    rm.frame(0.0);
    rm.frame(0.25);
    assert!(approx(rm.scene.get(rm_id, P_PRESS_SCALE).unwrap_or(1.0), 1.0, 1e-4));
    assert!(approx(rm.scene.get(rm_id, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0, 1e-4));
    assert!(rm.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)));
}

#[test]
fn press_scale_xy_retargets_both_axes_on_drag_outside_disable_and_touch_cancel() {
    #[derive(Default)]
    struct S {
        disabled: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 140.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .press_scale_xy(1.06, 0.94)
                .disabled(s.disabled)
                .on_press(|_: &mut S| {}),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = id_of(&rt, "btn");

    // 1. Drag outside retargets both axes to 1.0; dragging back re-engages both.
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.frame(DT);
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.06));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE_Y), Some(0.94));

    rt.pointer_move(200.0, 100.0);
    rt.frame(DT);
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE_Y), Some(1.0));

    rt.pointer_move(50.0, 20.0);
    rt.frame(DT);
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.06));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE_Y), Some(0.94));

    // 2. Disabling mid-press retargets both axes to 1.0 on the same commit frame.
    rt.update(|s, _| s.disabled = true);
    rt.frame(DT);
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE_Y), Some(1.0));

    // 3. Touch pan cancelling a press inside a scrollable list snaps both axes back to 1.0.
    fn list_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("list")
                .w_full()
                .h(200.0)
                .scroll(ScrollSpec::default())
                .children((0..12).map(|i| {
                    el().key(format!("row{i}"))
                        .w_full()
                        .h(40.0)
                        .fill(Color::WHITE)
                        .press_scale_xy(1.06, 0.94)
                        .on_press(|_: &mut ()| {})
                })),
        )
    }

    let mut trt = Runtime::new((), list_view, (200.0, 200.0), Env::new(false, 1.0));
    trt.frame(0.0);
    trt.frame(DT);
    let row_id = id_of(&trt, "row2");
    let mut t = 1.0;
    trt.touch(1, TouchPhase::Started, 100.0, 100.0, t);
    // Hold past TOUCH_PRESS_DELAY so both press_scale_xy axes engage.
    for _ in 0..14 {
        t += DT;
        trt.frame(DT);
    }
    assert!(trt.scene.get(row_id, P_PRESS_SCALE).unwrap_or(1.0) > 1.0);
    assert!(trt.scene.get(row_id, P_PRESS_SCALE_Y).unwrap_or(1.0) < 1.0);

    // Pan past touch slop: cancels press and snaps both tracks cleanly to 1.0.
    t += DT;
    trt.touch(1, TouchPhase::Moved, 100.0, 60.0, t);
    trt.frame(DT);
    assert!(approx(trt.scene.get(row_id, P_PRESS_SCALE).unwrap_or(1.0), 1.0, 1e-4));
    assert!(approx(trt.scene.get(row_id, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0, 1e-4));
    t += DT;
    trt.touch(1, TouchPhase::Cancelled, 100.0, 60.0, t);
    trt.frame(DT);
    assert!(approx(trt.scene.get(row_id, P_PRESS_SCALE).unwrap_or(1.0), 1.0, 1e-4));
    assert!(approx(trt.scene.get(row_id, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0, 1e-4));
}

#[test]
fn press_scale_xy_preserves_size_budgets_and_hot_handlers_storage() {
    #[cfg(target_pointer_width = "64")]
    {
        assert!(std::mem::size_of::<crate::el::Handlers>() <= 128);
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
    }
    assert_eq!(P_PRESS_SCALE.id.0, 79);
    assert_eq!(P_PRESS_SCALE_Y.id.0, 114);

    let btn = el().on_press(|_: &mut ()| {}).press_scale_xy(1.06, 0.94);
    let h = btn.handlers.get().expect("press_scale_xy allocates hot Handlers");
    assert_eq!(h.press_scale, [1.06, 0.94]);
    assert_eq!(h.press_scale_opt(), Some([1.06, 0.94]));
    assert!(h.rare.is_empty(), "press_scale_xy must stay in hot Handlers without allocating HandlersRare");
}

#[test]
fn switching_held_press_scale_xy_to_uniform_restores_zero_layer_fast_path() {
    #[derive(Default)]
    struct S {
        uniform: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut btn = el()
            .key("btn")
            .absolute(50.0, 40.0)
            .size(100.0, 40.0)
            .fill(Color::WHITE)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|_: &mut S| {});
        btn = if s.uniform {
            btn.press_scale(0.96)
        } else {
            btn.press_scale_xy(1.06, 0.94)
        };
        el().size(240.0, 140.0).child(btn)
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = id_of(&rt, "btn");

    // Hold in non-uniform mode: affine layer active, both tracks populated.
    rt.pointer_move(100.0, 60.0);
    rt.pointer_down(100.0, 60.0);
    rt.frame(DT);
    assert!(rt.instances.iter().any(|q| q.is_affine_layer()));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap(), 1.06, 1e-4));
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE_Y).unwrap(), 0.94, 1e-4));

    // Switch to uniform while still held: P_PRESS_SCALE_Y clears and zero-layer fast path returns.
    rt.update(|s, _| s.uniform = true);
    rt.frame(DT);
    assert!(
        !rt.scene.store().has(id, P_PRESS_SCALE_Y),
        "switching held node to uniform must clear P_PRESS_SCALE_Y"
    );
    assert!(approx(rt.scene.get(id, P_PRESS_SCALE).unwrap(), 0.96, 1e-4));
    assert!(
        rt.instances.iter().all(|q| q.kind() != Some(crate::render::Kind::Layer)),
        "held node switched to uniform must return to zero-layer crisp scale path"
    );
    let held_uniform = info(&rt, "btn");
    assert!(
        approx(held_uniform.rect[2], 96.0, 0.05) && approx(held_uniform.rect[3], 38.4, 0.05),
        "expected uniform 96x38.4, got {:?}",
        held_uniform.rect
    );
}

#[test]
fn press_scale_xy_with_press_offset_keeps_resting_hit_bounds_and_node_contains() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(320.0, 200.0).child(
            el().key("btn")
                .absolute(100.0, 60.0)
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .press_scale_xy(1.06, 0.94)
                .press_offset(0.0, 4.0)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|_: &mut ()| {}),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let btn_idx = idx_of(&rt, "btn");

    rt.pointer_move(150.0, 80.0);
    rt.pointer_down(150.0, 80.0);
    rt.frame(DT);

    // Visually shifted down by +4pt and squashed/stretched -> [97.0, 65.2, 106.0, 37.6] (y in 65.2..102.8).
    let pressed = info(&rt, "btn");
    assert!(
        approx(pressed.rect[0], 97.0, 0.05)
            && approx(pressed.rect[1], 65.2, 0.05)
            && approx(pressed.rect[2], 106.0, 0.05)
            && approx(pressed.rect[3], 37.6, 0.05),
        "unexpected squashed+offset rect: {:?}",
        pressed.rect
    );

    // Resting bounds [100..200, 60..100] must match across top_hit, node_contains, and conservative rect.
    assert_eq!(rt.core().top_hit(150.0, 60.5), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 150.0, 60.5));
    assert_eq!(rt.core().top_hit(150.0, 59.5), None);
    assert!(!rt.core().node_contains(btn_idx, 150.0, 59.5));
    assert_eq!(rt.core().top_hit(150.0, 99.5), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 150.0, 99.5));
    assert_eq!(rt.core().top_hit(150.0, 101.5), None);
    assert!(!rt.core().node_contains(btn_idx, 150.0, 101.5));
    assert_eq!(rt.core().top_hit(199.5, 80.0), Some(btn_idx));
    assert!(rt.core().node_contains(btn_idx, 199.5, 80.0));
    assert_eq!(rt.core().top_hit(202.0, 80.0), None);
    assert!(!rt.core().node_contains(btn_idx, 202.0, 80.0));

    let (cons, _) = rt
        .core()
        .node_conservative_screen_rect(btn_idx)
        .expect("conservative rect present while pressed");
    assert!(
        cons[0] <= 100.0 && cons[1] <= 60.0 && cons[2] >= 200.0 && cons[3] >= 100.0,
        "conservative rect must enclose resting [100, 60, 200, 100], got {cons:?}"
    );
}
