use std::cell::Cell;
use std::rc::Rc;

use crate::{
    App, AppSpec, Cx, Drag, El, Env, OverlaySpec, Phase, PointerButton, Runtime, ScrollSpec,
    TouchPhase, Tx, col, el, row, text,
};

#[derive(Default)]
struct UiState {
    zoom: f32,
    offset_x: f32,
    occluded: bool,
    clicks_a: usize,
    clicks_b: usize,
    secondary_a: usize,
    middle_a: usize,
    hover_a: Vec<bool>,
    drag_phases: Vec<(Phase, bool, [f32; 2])>,
    wheel_hits: Vec<(String, f32, f32)>,
    seen_window_pts: std::cell::RefCell<Vec<(f32, f32)>>,
}

impl UiState {
    fn new() -> Self {
        Self { zoom: 1.0, ..Self::default() }
    }
}

fn two_pane_view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    if s.zoom != 1.0 {
        cx.zoom(s.zoom);
    }
    row()
        .size(400.0, 200.0)
        .child(
            col()
                .size(200.0, 200.0)
                .child(
                    el().key("btn_a")
                        .size(100.0, 100.0)
                        .on_hover_change(|st: &mut UiState, h, _| st.hover_a.push(h))
                        .on_press(|st: &mut UiState| st.clicks_a += 1)
                        .on_secondary_press(|st: &mut UiState, _, _| st.secondary_a += 1)
                        .on_middle_press(|st: &mut UiState, _| st.middle_a += 1),
                )
                .child(
                    el().key("drag_a")
                        .size(100.0, 100.0)
                        .on_drag(|st: &mut UiState, d: &mut Drag, _| {
                            st.drag_phases.push((d.phase, d.cancelled(), d.window));
                        }),
                ),
        )
        .child(
            col()
                .size(200.0, 200.0)
                .child(
                    el().key("btn_b")
                        .size(100.0, 100.0)
                        .on_press(|st: &mut UiState| st.clicks_b += 1),
                )
                .child(
                    col()
                        .key("scroll_b")
                        .size(200.0, 100.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .on_wheel(|st: &mut UiState, ev, _| {
                            st.wheel_hits.push(("scroll_b".into(), ev.x, ev.y));
                            false
                        })
                        .child(el().size(200.0, 600.0)),
                ),
        )
}

fn new_rt(scale: f32) -> Runtime<UiState> {
    let mut rt = Runtime::new(UiState::new(), two_pane_view, (400.0, 200.0), Env::new(true, scale));
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt
}

/// Solves a ray-plane intersection for a UI quad `[0, 400] x [0, 200]` mounted on a tilted 3D
/// plane in right-handed camera space (camera at origin looking down `-Z`).
///
/// The quad's center sits at `(0.0, 0.0, -3.0)`, tilted by `yaw_rad` around `+Y`, with world size
/// `(2.0, 1.0)`. Returns the view point `(u * 400, v * 200)` when the ray intersects inside the
/// quad `[0, 1]^2`, or `None` when off-plane or behind the camera.
fn raycast_tilted_quad(window_pt: (f32, f32), viewport: (f32, f32), yaw_rad: f32) -> Option<(f32, f32)> {
    let ndc_x = (window_pt.0 / viewport.0) * 2.0 - 1.0;
    let ndc_y = 1.0 - (window_pt.1 / viewport.1) * 2.0;
    let aspect = viewport.0 / viewport.1;
    let tan_half_fov = 0.5_f32;
    let ray = [ndc_x * aspect * tan_half_fov, ndc_y * tan_half_fov, -1.0];

    let center = [0.0_f32, 0.0, -3.0];
    let (s, c) = yaw_rad.sin_cos();
    let right = [c, 0.0, -s];
    let up = [0.0_f32, 1.0, 0.0];
    let normal = [s, 0.0, c];

    let denom = ray[0] * normal[0] + ray[1] * normal[1] + ray[2] * normal[2];
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = (center[0] * normal[0] + center[1] * normal[1] + center[2] * normal[2]) / denom;
    if t <= 0.0 {
        return None;
    }
    let hit = [ray[0] * t - center[0], ray[1] * t - center[1], ray[2] * t - center[2]];
    let local_x = hit[0] * right[0] + hit[1] * right[1] + hit[2] * right[2];
    let local_y = hit[0] * up[0] + hit[1] * up[1] + hit[2] * up[2];
    let u = local_x / 2.0 + 0.5;
    let v = 0.5 - local_y / 1.0;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some((u * 400.0, v * 200.0))
    } else {
        None
    }
}

/// Forward-projects a view point `(vx, vy)` on the same tilted 3D quad to logical window points.
fn project_tilted_quad(view_pt: (f32, f32), viewport: (f32, f32), yaw_rad: f32) -> (f32, f32) {
    let u = view_pt.0 / 400.0;
    let v = view_pt.1 / 200.0;
    let local_x = (u - 0.5) * 2.0;
    let local_y = (0.5 - v) * 1.0;
    let (s, c) = yaw_rad.sin_cos();
    let world = [local_x * c, local_y, -3.0 - local_x * s];
    let aspect = viewport.0 / viewport.1;
    let tan_half_fov = 0.5_f32;
    let ndc_x = world[0] / (-world[2] * aspect * tan_half_fov);
    let ndc_y = world[1] / (-world[2] * tan_half_fov);
    ((ndc_x + 1.0) * 0.5 * viewport.0, (1.0 - ndc_y) * 0.5 * viewport.1)
}

#[test]
fn el_and_tx_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn default_mapping_uses_zoom_and_preserves_to_window() {
    let mut rt = new_rt(2.0);
    assert!(!rt.has_pointer_map());
    rt.state.zoom = 1.5;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.zoom(), 1.5);
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.input_scale(), 3.0);

    // Default window mapping divides by zoom; physical mapping divides by input_scale.
    assert_eq!(rt.map_window_point(150.0, 90.0), Some((100.0, 60.0)));
    assert_eq!(rt.map_physical_point(300.0, 180.0), Some((100.0, 60.0)));
    // `to_window` multiplies view rect by zoom.
    assert_eq!(rt.to_window([10.0, 20.0, 40.0, 50.0]), [15.0, 30.0, 60.0, 75.0]);
}

#[test]
fn identity_mapping_routes_move_press_secondary_middle_wheel_and_touch() {
    let mut rt = new_rt(1.0);
    rt.set_pointer_map(|_, pt| Some(pt));
    assert!(rt.has_pointer_map());

    assert!(rt.window_pointer_move(50.0, 50.0));
    rt.frame(0.0);
    assert_eq!(rt.state.hover_a, [true]);

    assert!(rt.window_pointer_down(50.0, 50.0));
    assert!(rt.window_pointer_up(50.0, 50.0));
    assert!(rt.window_secondary_down(50.0, 50.0));
    assert!(rt.window_secondary_up(50.0, 50.0));
    assert!(rt.window_button_down(50.0, 50.0, PointerButton::Middle));
    assert!(rt.window_button_up(50.0, 50.0, PointerButton::Middle));
    assert!(rt.window_wheel(250.0, 150.0, -40.0));
    rt.frame(0.0);

    assert_eq!(rt.state.clicks_a, 1);
    assert_eq!(rt.state.secondary_a, 1);
    assert_eq!(rt.state.middle_a, 1);
    assert_eq!(rt.state.wheel_hits.len(), 1);
    assert_eq!(rt.state.wheel_hits[0].0, "scroll_b");

    // Touch tap on btn_b via window_touch.
    assert!(rt.window_touch(1, TouchPhase::Started, 250.0, 50.0, 0.1));
    assert!(rt.window_touch(1, TouchPhase::Ended, 250.0, 50.0, 0.15));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_b, 1);
}

#[test]
fn scaled_and_translated_mapping_receives_window_points_independent_of_zoom() {
    let mut rt = new_rt(2.0);
    rt.state.zoom = 2.0;
    rt.invalidate();
    rt.frame(0.0);
    // Physical pixels (240, 160) -> window points (120, 80) (divided by window_scale=2.0, NOT input_scale=4.0).
    rt.set_pointer_map(|st, (wx, wy)| {
        st.seen_window_pts.borrow_mut().push((wx, wy));
        Some(((wx - 100.0) * 2.0, (wy - 60.0) * 2.0))
    });

    assert_eq!(rt.map_physical_point(240.0, 160.0), Some((40.0, 40.0)));
    assert_eq!(*rt.state.seen_window_pts.borrow(), vec![(120.0, 80.0)]);
    // `to_window` remains unchanged (zoom-only).
    assert_eq!(rt.to_window([10.0, 20.0, 30.0, 40.0]), [20.0, 40.0, 60.0, 80.0]);
}

#[test]
fn rotated_90_deg_mapping_routes_pointer_drag_and_wheel() {
    let mut rt = new_rt(1.0);
    // Rotate window (x, y) into view (y, 200 - x) (90-degree rotation).
    rt.set_pointer_map(|_, (wx, wy)| Some((wy, 200.0 - wx)));

    // Window (150, 50) -> view (50, 50) -> btn_a.
    assert!(rt.window_pointer_move(150.0, 50.0));
    assert!(rt.window_pointer_down(150.0, 50.0));
    assert!(rt.window_pointer_up(150.0, 50.0));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_a, 1);
    assert_eq!(rt.state.clicks_b, 0);

    // Drag on drag_a: view (50, 150) -> (70, 150) corresponds to window (50, 50) -> (50, 70).
    assert!(rt.window_pointer_down(50.0, 50.0));
    assert!(rt.window_pointer_move(50.0, 70.0));
    assert!(rt.window_pointer_up(50.0, 70.0));
    rt.frame(0.0);
    assert_eq!(rt.state.drag_phases.first().map(|p| (p.0, p.2)), Some((Phase::Down, [50.0, 150.0])));
    assert!(rt.state.drag_phases.iter().any(|p| p.0 == Phase::Move && p.2 == [70.0, 150.0]));
    assert_eq!(rt.state.drag_phases.last().map(|p| (p.0, p.1, p.2)), Some((Phase::Up, false, [70.0, 150.0])));

    // Wheel over scroll_b: view (250, 150) corresponds to window (50, 250).
    assert!(rt.window_wheel(50.0, 250.0, -50.0));
    rt.frame(0.0);
    assert_eq!(rt.state.wheel_hits.len(), 1);
    assert_eq!(rt.state.wheel_hits[0], ("scroll_b".into(), 50.0, 50.0));
}

#[test]
fn perspective_3d_tilted_plane_mapping_hover_click_drag_and_wheel() {
    let mut rt = new_rt(1.0);
    let yaw = 0.55_f32; // ~31.5 deg yaw tilt
    let vp = (400.0_f32, 200.0_f32);
    rt.set_pointer_map(move |st, pt| {
        if st.occluded {
            return None;
        }
        raycast_tilted_quad((pt.0 - st.offset_x, pt.1), vp, yaw)
    });

    // Click btn_b at view (250, 50) through perspective projection.
    let wb = project_tilted_quad((250.0, 50.0), vp, yaw);
    assert!((wb.0 - 250.0).abs() > 1.0, "tilted projection must move coordinates: {wb:?}");
    // btn_b has no hover visual/handler, so move may report quiet while still tracking view pos.
    let _quiet_move = rt.window_pointer_move(wb.0, wb.1);
    let mapped_b = rt.pointer().expect("pointer on tilted quad");
    assert!((mapped_b.0 - 250.0).abs() < 0.5 && (mapped_b.1 - 50.0).abs() < 0.5, "got {mapped_b:?}");
    assert!(rt.window_pointer_down(wb.0, wb.1));
    assert!(rt.window_pointer_up(wb.0, wb.1));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_b, 1);
    assert_eq!(rt.state.clicks_a, 0);

    // Hover btn_a at view (50, 50), then move off the tilted quad (corner of window).
    let wa = project_tilted_quad((50.0, 50.0), vp, yaw);
    assert!(rt.window_pointer_move(wa.0, wa.1));
    rt.frame(0.0);
    assert_eq!(rt.state.hover_a, [true]);

    // Corner (2.0, 2.0) misses the tilted 3D plane -> pointer_leave, quiet on repeat.
    assert!(rt.window_pointer_move(2.0, 2.0));
    assert_eq!(rt.pointer(), None);
    assert!(!rt.window_pointer_move(3.0, 3.0), "repeated off-plane move stays quiet");
    rt.frame(0.0);
    assert_eq!(rt.state.hover_a, [true, false]);

    // Wheel over scroll_b at view (300, 150).
    let ws = project_tilted_quad((300.0, 150.0), vp, yaw);
    assert!(rt.window_wheel(ws.0, ws.1, -80.0));
    rt.frame(0.0);
    assert_eq!(rt.state.wheel_hits.len(), 1);
    assert!((rt.state.wheel_hits[0].1 - 100.0).abs() < 0.5);
    assert!((rt.state.wheel_hits[0].2 - 50.0).abs() < 0.5);

    // Off-plane wheel and click are dropped.
    assert!(!rt.window_wheel(2.0, 2.0, -80.0));
    assert!(!rt.window_pointer_down(2.0, 2.0));
    assert!(!rt.window_pointer_up(2.0, 2.0));
    rt.frame(0.0);
    assert_eq!(rt.state.wheel_hits.len(), 1);
    assert_eq!(rt.state.clicks_a, 0);
    assert_eq!(rt.state.clicks_b, 1);

    // Dynamic occlusion via &S drops previously valid window point and leaves hover.
    assert!(rt.window_pointer_move(wa.0, wa.1));
    rt.frame(0.0);
    rt.state.occluded = true;
    assert!(rt.window_pointer_move(wa.0, wa.1));
    assert_eq!(rt.pointer(), None);
    rt.frame(0.0);
    assert_eq!(rt.state.hover_a, [true, false, true, false]);

    // Dynamic camera pan via &S shifts the plane without re-registering the callback.
    rt.state.occluded = false;
    rt.state.offset_x = 12.0;
    assert!(rt.window_pointer_down(wa.0 + 12.0, wa.1));
    assert!(rt.window_pointer_up(wa.0 + 12.0, wa.1));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_a, 1);
}

#[test]
fn active_button_press_off_plane_cancels_click_without_sticking_capture() {
    let mut rt = new_rt(1.0);
    rt.set_pointer_map(|st, (x, y)| {
        (!st.occluded && (0.0..=400.0).contains(&x) && (0.0..=200.0).contains(&y)).then_some((x, y))
    });

    // 1. Press on btn_a -> move off-plane -> release off-plane: no click, capture cleared.
    assert!(rt.window_pointer_move(50.0, 50.0));
    assert!(rt.window_pointer_down(50.0, 50.0));
    assert!(rt.pressing());
    assert!(rt.window_pointer_move(-20.0, 50.0));
    assert!(!rt.window_pointer_move(-25.0, 50.0), "repeated off-plane move during drag stays quiet");
    assert!(rt.pressing(), "capture preserved while moving off-plane");
    assert!(rt.window_pointer_up(-25.0, 50.0));
    rt.frame(0.0);
    assert!(!rt.pressing(), "press capture must not stick");
    assert!(!rt.pointer_captured(), "pointer capture must not stick");
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.state.clicks_a, 0, "releasing off-plane must cancel button click");

    // 2. Press on btn_a -> plane occluded without intermediate move -> release off-plane.
    assert!(rt.window_pointer_move(50.0, 50.0));
    assert!(rt.window_pointer_down(50.0, 50.0));
    rt.state.occluded = true;
    assert!(rt.window_pointer_up(50.0, 50.0));
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.state.clicks_a, 0, "camera-occluded release must cancel button click");

    // 3. Press on btn_a -> move off-plane -> move back onto btn_a -> release: click succeeds.
    rt.state.occluded = false;
    assert!(rt.window_pointer_move(50.0, 50.0));
    assert!(rt.window_pointer_down(50.0, 50.0));
    assert!(rt.window_pointer_move(-20.0, 50.0));
    assert!(rt.window_pointer_move(50.0, 50.0));
    assert!(rt.window_pointer_up(50.0, 50.0));
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert_eq!(rt.state.clicks_a, 1);
}

#[test]
fn active_drag_and_secondary_and_touch_off_plane_semantics() {
    let mut rt = new_rt(1.0);
    rt.set_pointer_map(|_, (x, y)| (x >= 0.0 && y >= 0.0).then_some((x, y)));

    // Drag moves off-plane, returns, continues, moves off-plane, releases cleanly.
    assert!(rt.window_pointer_down(40.0, 150.0));
    assert!(rt.window_pointer_move(60.0, 150.0));
    assert!(rt.window_pointer_move(-10.0, 150.0));
    assert!(rt.window_pointer_move(80.0, 150.0));
    assert!(rt.window_pointer_move(-10.0, 150.0));
    assert!(rt.window_pointer_up(-10.0, 150.0));
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert!(!rt.pointer_captured());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.state.drag_phases.first().map(|p| (p.0, p.2)), Some((Phase::Down, [40.0, 150.0])));
    assert!(rt.state.drag_phases.iter().any(|p| p.0 == Phase::Move && p.2 == [80.0, 150.0]));
    assert_eq!(rt.state.drag_phases.last().map(|p| (p.0, p.1, p.2)), Some((Phase::Up, false, [80.0, 150.0])));

    // Explicit cancel_pointer while dragged off-plane reports cancelled=true.
    rt.state.drag_phases.clear();
    assert!(rt.window_pointer_down(40.0, 150.0));
    assert!(rt.window_pointer_move(65.0, 150.0));
    assert!(rt.window_pointer_move(-10.0, 150.0));
    rt.cancel_pointer();
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert_eq!(rt.state.drag_phases.last().map(|p| (p.0, p.1)), Some((Phase::Up, true)));

    // Secondary press moved off-plane and released does not fire spurious secondary click.
    assert!(rt.window_secondary_down(50.0, 50.0));
    assert!(rt.window_pointer_move(-10.0, 50.0));
    assert!(rt.window_secondary_up(-10.0, 50.0));
    rt.frame(0.0);
    assert!(!rt.pointer_captured());
    assert_eq!(rt.pointer(), None);
    assert_eq!(rt.state.secondary_a, 0);

    // Touch started off-plane is dropped; touch ending off-plane cancels without clicking or sticking.
    assert!(!rt.window_touch(10, TouchPhase::Started, -5.0, 50.0, 0.1));
    assert!(!rt.touching());
    assert!(rt.window_touch(11, TouchPhase::Started, 50.0, 50.0, 0.2));
    assert!(rt.touching());
    assert!(!rt.window_touch(11, TouchPhase::Moved, -5.0, 50.0, 0.22));
    assert!(rt.touching());
    assert!(rt.window_touch(11, TouchPhase::Ended, -5.0, 50.0, 0.25));
    rt.frame(0.0);
    assert!(!rt.touching());
    assert!(!rt.pressing());
    assert_eq!(rt.state.clicks_a, 0);

    // Plain background press released off-plane clears button tracking.
    assert!(rt.window_pointer_down(150.0, 50.0));
    let _quiet_leave = rt.window_pointer_move(-5.0, 50.0);
    assert_eq!(rt.pointer(), None);
    assert!(rt.window_pointer_up(-5.0, 50.0));
    assert!(!rt.pointer_captured());
    assert!(!rt.window_pointer_up(-5.0, 50.0), "idle release off-plane is a no-op");
}

#[test]
fn selectable_text_drag_releases_cleanly_off_plane() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col()
                .size(200.0, 100.0)
                .child(text("hello selectable world").selectable(true))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_pointer_map(|_, (x, y)| (x >= 0.0 && y >= 0.0).then_some((x, y)));
    rt.frame(0.0);
    assert!(rt.window_pointer_down(6.0, 10.0));
    assert!(rt.window_pointer_move(40.0, 10.0));
    assert!(rt.window_pointer_move(-10.0, 10.0));
    assert!(rt.window_pointer_up(-10.0, 10.0));
    rt.frame(0.0);
    assert!(!rt.pointer_captured());
    assert_eq!(rt.pointer(), None);
}

#[test]
fn rejects_non_finite_inputs_outputs_scales_and_wheel_deltas() {
    let calls = Rc::new(Cell::new(0usize));
    let calls_cb = Rc::clone(&calls);
    let mut rt = new_rt(1.0);
    rt.set_pointer_map(move |_, (x, y)| {
        calls_cb.set(calls_cb.get() + 1);
        if x == 1.0 {
            Some((f32::NAN, y))
        } else if x == 2.0 {
            Some((x, f32::INFINITY))
        } else if x == 3.0 {
            Some((f32::NEG_INFINITY, y))
        } else {
            Some((x, y))
        }
    });

    // Hover btn_a first so we verify non-finite input triggers pointer leave cleanly.
    assert!(rt.window_pointer_move(50.0, 50.0));
    rt.frame(0.0);
    assert_eq!(calls.get(), 1);
    assert_eq!(rt.pointer(), Some((50.0, 50.0)));

    // Non-finite window/physical inputs never reach callback.
    for (x, y) in [
        (f32::NAN, 10.0),
        (10.0, f32::NAN),
        (f32::INFINITY, 10.0),
        (10.0, f32::NEG_INFINITY),
    ] {
        assert_eq!(rt.map_window_point(x, y), None);
    }
    for (x, y) in [
        (f64::NAN, 10.0),
        (f64::INFINITY, 10.0),
        (f64::NEG_INFINITY, 10.0),
        (1e300_f64, 10.0),
    ] {
        assert_eq!(rt.map_physical_point(x, y), None);
    }
    assert_eq!(calls.get(), 1, "callback must not be called with non-finite inputs");

    // Moving to NaN clears hover without panic.
    assert!(rt.window_pointer_move(f32::NAN, 50.0));
    assert_eq!(rt.pointer(), None);
    assert_eq!(calls.get(), 1);

    // Non-finite outputs from callback are rejected as None and trigger leave.
    assert!(rt.window_pointer_move(50.0, 50.0));
    assert_eq!(rt.pointer(), Some((50.0, 50.0)));
    assert_eq!(rt.map_window_point(1.0, 50.0), None);
    assert_eq!(rt.map_window_point(2.0, 50.0), None);
    assert_eq!(rt.map_window_point(3.0, 50.0), None);
    assert!(rt.window_pointer_move(1.0, 50.0));
    assert_eq!(rt.pointer(), None);

    // Non-finite wheel deltas are rejected.
    assert!(!rt.window_wheel(250.0, 150.0, f32::NAN));
    assert!(!rt.window_wheel(250.0, 150.0, f32::INFINITY));
    assert!(!rt.window_wheel_xy(250.0, 150.0, f32::NEG_INFINITY, -10.0));
    rt.frame(0.0);
    assert!(rt.state.wheel_hits.is_empty());

    // Invalid (zero / non-finite) window scale rejects physical mapping safely.
    rt.set_viewport((400.0, 200.0), 0.0);
    assert_eq!(rt.map_physical_point(100.0, 100.0), None);
    rt.clear_pointer_map();
    assert_eq!(rt.map_physical_point(100.0, 100.0), None);
    rt.set_viewport((400.0, 200.0), f32::NAN);
    assert_eq!(rt.map_physical_point(100.0, 100.0), None);
}

#[test]
fn clearing_pointer_map_restores_default_zoom_mapping() {
    let mut rt = new_rt(2.0);
    rt.set_viewport((800.0, 400.0), 2.0);
    rt.state.zoom = 2.0;
    rt.invalidate();
    rt.frame(0.0);

    assert_eq!(rt.zoom(), 2.0);
    // Shift everything right by 200 view points so window (50, 50) hits btn_b (view 250, 50).
    rt.set_pointer_map(|_, (x, y)| Some((x + 200.0, y)));
    assert!(rt.has_pointer_map());
    assert!(rt.window_pointer_down(50.0, 50.0));
    assert!(rt.window_pointer_up(50.0, 50.0));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_b, 1);
    assert_eq!(rt.state.clicks_a, 0);

    // Clear the map: default Zoom=2.0 returns (window 100, 100 -> view 50, 50 -> btn_a).
    rt.clear_pointer_map();
    assert!(!rt.has_pointer_map());
    assert_eq!(rt.map_window_point(100.0, 100.0), Some((50.0, 50.0)));
    assert_eq!(rt.map_physical_point(200.0, 200.0), Some((50.0, 50.0)));
    assert!(rt.window_pointer_down(100.0, 100.0));
    assert!(rt.window_pointer_up(100.0, 100.0));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_a, 1);
    assert_eq!(rt.state.clicks_b, 1);
}

#[test]
fn app_and_overlay_builders_wire_map_pointer_and_host_physical_move() {
    let spec = AppSpec::new("mapped", (400.0, 200.0), UiState::new, two_pane_view);
    let app = App::new(spec).map_pointer(|_, (x, y)| {
        (x >= 100.0).then_some((x - 100.0, y))
    });
    let mut rt = app.headless_runtime((400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.has_pointer_map());
    assert_eq!(rt.map_window_point(50.0, 50.0), None);
    assert_eq!(rt.map_window_point(150.0, 50.0), Some((50.0, 50.0)));
    assert!(rt.window_pointer_down(150.0, 50.0));
    assert!(rt.window_pointer_up(150.0, 50.0));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_a, 1);

    // Exercise the native host DriverBridge physical-point mapping & off-plane release path.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        use crate::window::DriverBridge as _;
        let spec2 = AppSpec::new("host", (400.0, 200.0), UiState::new, two_pane_view);
        let app2 = App::new(spec2).map_pointer(|_, (x, y)| {
            (x >= 100.0).then_some((x - 100.0, y))
        });
        let mut win_app = crate::window::TypedWindowApp::from_app(app2, std::sync::Arc::new(|| {}));
        win_app.rt.core_mut().set_viewport((400.0, 200.0), 2.0);
        let bridge: &mut dyn crate::window::WindowApp = &mut win_app;
        assert!(bridge.has_pointer_map());
        let _built = bridge.frame(0.0);

        // Physical (300, 100) / scale 2 = window (150, 50) -> view (50, 50) inside btn_a.
        assert_eq!(bridge.map_physical_point(300.0, 100.0), Some((50.0, 50.0)));
        assert!(bridge.driver(|core, drv| core.observe_physical_pointer(drv, 300.0, 100.0)));
        assert_eq!(bridge.rt().pointer(), Some((50.0, 50.0)));

        // Physical (40, 100) / scale 2 = window (20, 50) -> None -> pointer_leave, then quiet.
        assert_eq!(bridge.map_physical_point(40.0, 100.0), None);
        assert!(bridge.driver(|core, drv| core.observe_physical_pointer(drv, 40.0, 100.0)));
        assert_eq!(bridge.rt().pointer(), None);
        assert!(!bridge.driver(|core, drv| core.observe_physical_pointer(drv, 30.0, 100.0)));

        // Press on btn_a, move off-plane, release via bridge.release_off_plane -> no click, no stick.
        bridge.pointer_down(50.0, 50.0);
        assert!(bridge.driver(|core, drv| core.observe_physical_pointer(drv, 40.0, 100.0)));
        assert!(bridge.rt().pointer_left());
        assert!(bridge.release_off_plane(PointerButton::Primary));
        let _built = bridge.frame(0.0);
        assert!(!bridge.rt().pressing());
        assert_eq!(bridge.rt().pointer(), None);
    }

    // Overlay builder stores the callback in RuntimeConfig.
    let overlay = OverlaySpec::new("hud", (200.0, 100.0), |_: &(), _| el())
        .options(crate::OverlayOptions::default())
        .map_pointer(|_, (x, y)| Some((x * 0.5, y * 0.5)));
    assert!(overlay.runtime.map_pointer.is_some());
}
