use std::borrow::Cow;

use super::window_hit_regions;
use crate::overlay::{Overlay, OverlayOptions, OverlaySpec, Presence};
use crate::app::AppSpec;
use crate::{Cx, El, OverlayInput};

#[derive(Clone, Copy, Default)]
struct ZoomState {
    zoom: f32,
    show_hits: bool,
    chevron_clicks: u32,
}

fn bar_view(s: &ZoomState, cx: &mut Cx<ZoomState>) -> El {
    cx.zoom(s.zoom);
    let mut root = crate::el().w_full().h_full();
    if s.show_hits {
        root = root
            .child(crate::el().key("primary").absolute(0.0, 0.0).size(100.0, 20.0).hit())
            .child(crate::el().key("offset").absolute(10.0, 4.0).size(20.0, 10.0).hit())
            .child(
                crate::el()
                    .key("chevron")
                    .absolute(220.0, 8.0)
                    .size(24.0, 16.0)
                    .hit()
                    .on_press(|s: &mut ZoomState| s.chevron_clicks += 1),
            );
    }
    root
}

fn make_overlay(zoom: f32, show_hits: bool, window_scale: f32) -> Overlay<ZoomState> {
    let initial = ZoomState { zoom, show_hits, chevron_clicks: 0 };
    let app = AppSpec::new("zoom-regions", (400.0, 200.0), ZoomState::default, bar_view);
    let spec = OverlaySpec::new("zoom-regions", app.size, bar_view)
        .options(OverlayOptions { input: OverlayInput::Regions, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, initial, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, window_scale);
    overlay.rt.frame(0.0);
    overlay
}

fn assert_rects_eq(actual: &[[f32; 4]], expected: &[[f32; 4]], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch ({actual:?} vs {expected:?})");
    for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
        for c in 0..4 {
            assert!(
                (a[c] - e[c]).abs() < 1e-5,
                "{label}: rect[{i}][{c}] mismatch: got {a:?}, expected {e:?}",
            );
        }
    }
}

#[test]
fn window_hit_regions_borrows_unzoomed_and_empty_slices() {
    let overlay = make_overlay(1.0, true, 1.0);
    let raw = overlay.rt.hit_regions();
    let mapped = window_hit_regions(overlay.rt.core());
    assert!(matches!(mapped, Cow::Borrowed(_)), "zoom == 1.0 should borrow without allocating");
    assert_eq!(mapped.as_ptr(), raw.as_ptr());
    assert_rects_eq(
        &mapped,
        &[
            [0.0, 0.0, 100.0, 20.0],
            [10.0, 4.0, 30.0, 14.0],
            [220.0, 8.0, 244.0, 24.0],
        ],
        "zoom 1.0 identity",
    );

    let empty = make_overlay(1.25, false, 1.0);
    assert!(empty.rt.hit_regions().is_empty());
    let empty_mapped = window_hit_regions(empty.rt.core());
    assert!(matches!(empty_mapped, Cow::Borrowed(_)), "empty regions should borrow even when zoomed");
    assert!(empty_mapped.is_empty());
}

#[test]
fn window_hit_regions_maps_through_zoom_and_preserves_view_hit_regions() {
    let view_expected = [
        [0.0, 0.0, 100.0, 20.0],
        [10.0, 4.0, 30.0, 14.0],
        [220.0, 8.0, 244.0, 24.0],
    ];

    // zoom = 1.25: 100x20 view rect reaches native surfaces as 125x25 window points.
    let mut overlay = make_overlay(1.25, true, 1.0);
    assert_rects_eq(overlay.rt.hit_regions(), &view_expected, "view regions at zoom 1.25");
    let z125 = window_hit_regions(overlay.rt.core());
    assert!(matches!(z125, Cow::Owned(_)));
    assert_rects_eq(
        &z125,
        &[
            [0.0, 0.0, 125.0, 25.0],
            [12.5, 5.0, 37.5, 17.5],
            [275.0, 10.0, 305.0, 30.0],
        ],
        "window regions at zoom 1.25",
    );

    // A click in the zoomed right-edge chevron lies inside the window-point input region
    // even though it lies outside the unzoomed view-point rect [220..244].
    let click_win = (290.0_f32, 20.0_f32);
    assert!(
        !overlay.rt.hit_regions().iter().any(|r| crate::overlay::options::contains(*r, click_win.0, click_win.1)),
        "click point must be outside unzoomed view rect to catch the regression",
    );
    assert!(
        z125.iter().any(|r| crate::overlay::options::contains(*r, click_win.0, click_win.1)),
        "click point must fall inside zoomed window-point input region",
    );
    drop(z125);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        use crate::platform::layer_shell::Input;
        for ev in [Input::Move(click_win.0, click_win.1), Input::Button(true), Input::Button(false)] {
            overlay.surface_input(ev);
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    {
        let (vx, vy) = (click_win.0 / 1.25, click_win.1 / 1.25);
        overlay.rt.pointer_move(vx, vy);
        overlay.rt.pointer_down(vx, vy);
        overlay.rt.pointer_up(vx, vy);
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.chevron_clicks, 1, "window click divided by zoom hits chevron");

    // Dynamic zoom updates: 0.8, 0.75, 1.5, and back to 1.0.
    // At scale 0.8, `64 * 0.8 = 51.2` is non-integer, so paint lands non-multiple-of-5 extents
    // (chevron's 24x16) on the 1/64-device-pixel grid before `window_hit_regions` scales by zoom.
    overlay.rt.update(|s, _| s.zoom = 0.8);
    overlay.rt.frame(0.0);
    let view_08 = [
        [0.0, 0.0, 100.0, 20.0],
        [10.0, 4.0, 30.0, 14.0],
        [
            220.0,
            8.0,
            220.0 + rune_motion::snap::grid(24.0, 0.8),
            8.0 + rune_motion::snap::grid(16.0, 0.8),
        ],
    ];
    assert_rects_eq(overlay.rt.hit_regions(), &view_08, "view regions at zoom 0.8");
    let z08 = window_hit_regions(overlay.rt.core());
    assert_rects_eq(
        &z08,
        &view_08.map(|r| r.map(|v| v * 0.8)),
        "window regions at zoom 0.8 (exact to_window)",
    );
    let win_08_unsnapped = [
        [0.0, 0.0, 80.0, 16.0],
        [8.0, 3.2, 24.0, 11.2],
        [176.0, 6.4, 195.2, 19.2],
    ];
    for (i, (a, e)) in z08.iter().zip(win_08_unsnapped.iter()).enumerate() {
        for c in 0..4 {
            assert!(
                (a[c] - e[c]).abs() <= 0.5 / 64.0 + 1e-5,
                "window regions at zoom 0.8: rect[{i}][{c}] exceeded half-quantum snap: got {a:?}, expected ~{e:?}",
            );
        }
    }

    overlay.rt.update(|s, _| s.zoom = 0.75);
    overlay.rt.frame(0.0);
    assert_rects_eq(
        &window_hit_regions(overlay.rt.core()),
        &[
            [0.0, 0.0, 75.0, 15.0],
            [7.5, 3.0, 22.5, 10.5],
            [165.0, 6.0, 183.0, 18.0],
        ],
        "window regions at zoom 0.75",
    );

    overlay.rt.update(|s, _| s.zoom = 1.5);
    overlay.rt.frame(0.0);
    assert_rects_eq(
        &window_hit_regions(overlay.rt.core()),
        &[
            [0.0, 0.0, 150.0, 30.0],
            [15.0, 6.0, 45.0, 21.0],
            [330.0, 12.0, 366.0, 36.0],
        ],
        "window regions at zoom 1.5",
    );

    overlay.rt.update(|s, _| s.zoom = 1.0);
    overlay.rt.frame(0.0);
    let back = window_hit_regions(overlay.rt.core());
    assert!(matches!(back, Cow::Borrowed(_)), "returning to zoom 1.0 borrows again");
    assert_rects_eq(&back, &view_expected, "window regions back at zoom 1.0");
}

#[test]
fn window_hit_regions_stays_in_logical_window_points_on_hidpi_outputs() {
    // window_scale = 2.0, zoom = 1.25 => input_scale = 2.5, but native backends receive logical
    // window points (100x20 * 1.25 = 125x25) and apply window_scale themselves when needed.
    let overlay = make_overlay(1.25, true, 2.0);
    assert_eq!(overlay.rt.window_scale(), 2.0);
    assert_eq!(overlay.rt.input_scale(), 2.5);
    let mapped = window_hit_regions(overlay.rt.core());
    assert_rects_eq(
        &mapped,
        &[
            [0.0, 0.0, 125.0, 25.0],
            [12.5, 5.0, 37.5, 17.5],
            [275.0, 10.0, 305.0, 30.0],
        ],
        "hidpi logical window points",
    );
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn zoomed_window_hit_regions_round_outward_for_wayland_and_x11_surfaces() {
    let overlay = make_overlay(1.25, true, 1.0);
    let z125 = window_hit_regions(overlay.rt.core());
    let wayland_125: Vec<[i32; 4]> = z125
        .iter()
        .filter_map(crate::platform::layer_shell::wayland_input_rect)
        .collect();
    assert_eq!(
        wayland_125,
        vec![
            [0, 0, 125, 25],
            // [12.5, 5.0, 37.5, 17.5] rounds outward to [12..38, 5..18] so edges aren't clipped.
            [12, 5, 26, 13],
            [275, 10, 30, 20],
        ],
    );

    let overlay_75 = make_overlay(0.75, true, 1.0);
    let z075 = window_hit_regions(overlay_75.rt.core());
    let wayland_75: Vec<[i32; 4]> = z075
        .iter()
        .filter_map(crate::platform::layer_shell::wayland_input_rect)
        .collect();
    assert_eq!(
        wayland_75,
        vec![
            [0, 0, 75, 15],
            // [7.5, 3.0, 22.5, 10.5] rounds outward to [7..23, 3..11].
            [7, 3, 16, 8],
            [165, 6, 18, 12],
        ],
    );

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    {
        let x11_1x: Vec<(i16, i16, u16, u16)> = z125
            .iter()
            .filter_map(|r| crate::platform::x11::overlay::x11_input_rect(r, 1.0))
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect();
        assert_eq!(x11_1x, vec![(0, 0, 125, 25), (12, 5, 26, 13), (275, 10, 30, 20)]);

        let x11_hidpi: Vec<(i16, i16, u16, u16)> = z125
            .iter()
            .filter_map(|r| crate::platform::x11::overlay::x11_input_rect(r, 1.5))
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect();
        // [0, 0, 125, 25] * 1.5 = [0, 0, 187.5, 37.5] -> (0, 0, 188, 38)
        // [12.5, 5.0, 37.5, 17.5] * 1.5 = [18.75, 7.5, 56.25, 26.25] -> (18, 7, 39, 20)
        // [275, 10, 305, 30] * 1.5 = [412.5, 15, 457.5, 45] -> (412, 15, 46, 30)
        assert_eq!(x11_hidpi, vec![(0, 0, 188, 38), (18, 7, 39, 20), (412, 15, 46, 30)]);
    }
}

use crate::overlay::OverlayApp;

struct TestOverlayApp<'a, T: 'static>(&'a mut crate::runtime::Runtime<T>);

impl<T: 'static> crate::overlay::OverlayApp for TestOverlayApp<'_, T> {
    fn rt(&self) -> &crate::runtime::RuntimeCore { self.0.core() }
    fn rt_mut(&mut self) -> &mut crate::runtime::RuntimeCore { self.0.core_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver)) {
        let (core, mut driver) = self.0.split_mut();
        f(core, &mut driver);
    }
    fn has_poll(&self) -> bool { false }
    fn run_setup(&mut self, _waker: crate::runtime::Waker) {}
    fn notify_availability(&mut self, _availability: crate::overlay::Availability) -> bool { false }
    fn notify_outside_press(&mut self, _button: crate::PointerButton) -> bool { false }
    fn has_on_displays(&self) -> bool { false }
    fn notify_displays(&mut self, _event: &crate::DisplayEvent, _displays: &[crate::Display]) -> bool { false }
    fn has_on_active_space(&self) -> bool { false }
    fn notify_active_space(&mut self) -> bool { false }
    fn drain_updates(&mut self) -> (bool, bool) { (false, false) }
    fn close_updates(&mut self) {}
    fn take_after_hidden(&mut self) -> bool { false }
    fn run_after_hidden(&mut self) -> bool { false }
    fn drop_after_hidden(&mut self) {}
    fn close_after_hidden(&mut self) {}
    fn take_after_presented(&mut self) -> bool { false }
    fn close_after_presented(&mut self) -> bool { false }
    fn take_after_committed(&mut self) -> Vec<u64> { Vec::new() }
    fn close_after_committed(&mut self) -> Vec<u64> { Vec::new() }
    fn deliver_after_committed(&mut self, _id: u64, _outcome: crate::CommittedOutcome) -> bool { false }
    fn cancel_all_after_committed(&mut self) -> bool { false }
    fn has_compositor(&self) -> bool { false }
    fn compositor_features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }
    fn compositor_animating(&self) -> bool { false }
    fn render_compositor(&mut self, _args: crate::overlay::frame::OverlayRenderArgs<'_>) -> bool { false }
    fn release_compositor_gpu(&mut self) {}
    fn scene_names(&self) -> Vec<&'static str> { Vec::new() }
    fn apply_scene(&mut self, name: &str) -> Result<(), String> { Err(format!("no scene {name:?}; scenes: ")) }
    fn has_updates(&self) -> bool { false }
    fn has_pending_callbacks(&self) -> bool { false }
    fn compositor_summary(&mut self, _device: &rune_gpu::Device) -> Option<String> { None }
}

fn assert_point_near(actual: Option<(f32, f32)>, expected: (f32, f32), label: &str) {
    let (ax, ay) = actual.unwrap_or_else(|| panic!("{label}: expected Some({expected:?}), got None"));
    assert!(
        (ax - expected.0).abs() < 1e-4 && (ay - expected.1).abs() < 1e-4,
        "{label}: got ({ax}, {ay}), expected {expected:?}",
    );
}

#[derive(Default)]
struct PanelZoomState {
    zoom: f32,
    neighbour_clicks: u32,
    target_clicks: u32,
    corner_clicks: u32,
    drags: Vec<(crate::Phase, bool, f32, f32)>,
}

fn panel_click_view(s: &PanelZoomState, cx: &mut Cx<PanelZoomState>) -> El {
    cx.zoom(s.zoom);
    crate::el()
        .w_full()
        .h_full()
        // At zoom = 0.9, window point (90, 45) maps to view point (100, 50). Without zoom division,
        // it would falsely hit `neighbour` [80..94, 40..60] instead of `target` [95..115, 45..65].
        .child(
            crate::el()
                .key("neighbour")
                .absolute(80.0, 40.0)
                .size(14.0, 20.0)
                .hit()
                .on_press(|s: &mut PanelZoomState| s.neighbour_clicks += 1),
        )
        .child(
            crate::el()
                .key("target")
                .absolute(95.0, 45.0)
                .size(20.0, 20.0)
                .hit()
                .on_press(|s: &mut PanelZoomState| s.target_clicks += 1),
        )
        // Inside the 400x200 window's zoomed 444.44x222.22 view bounds at zoom = 0.9, yet beyond
        // unzoomed (400, 200) window bounds.
        .child(
            crate::el()
                .key("corner")
                .absolute(410.0, 195.0)
                .size(30.0, 20.0)
                .hit()
                .on_press(|s: &mut PanelZoomState| s.corner_clicks += 1),
        )
}

fn panel_drag_view(s: &PanelZoomState, cx: &mut Cx<PanelZoomState>) -> El {
    cx.zoom(s.zoom);
    crate::el()
        .w_full()
        .h_full()
        .hit()
        .on_drag(|s: &mut PanelZoomState, drag, _| {
            s.drags.push((drag.phase, drag.cancelled(), drag.x, drag.y));
        })
}

fn make_panel_overlay(
    zoom: f32,
    input: OverlayInput,
    view: fn(&PanelZoomState, &mut Cx<PanelZoomState>) -> El,
) -> Overlay<PanelZoomState> {
    let initial = PanelZoomState { zoom, ..Default::default() };
    let app = AppSpec::new("panel-zoom", (400.0, 200.0), PanelZoomState::default, view);
    let spec = OverlaySpec::new("panel-zoom", app.size, view)
        .options(OverlayOptions { input, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, initial, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 2.0);
    overlay.rt.frame(0.0);
    overlay
}

#[test]
fn to_view_scales_by_zoom_and_guards_degenerate_values() {
    assert_eq!(super::to_view(Some((90.0, 45.0)), 1.0), Some((90.0, 45.0)));
    assert_eq!(super::to_view(Some((0.0, 0.0)), 1.0), Some((0.0, 0.0)));
    assert_eq!(super::to_view(Some((-12.5, 40.0)), 1.0), Some((-12.5, 40.0)));

    assert_point_near(super::to_view(Some((90.0, 45.0)), 0.9), (100.0, 50.0), "zoom 0.9");
    assert_point_near(super::to_view(Some((150.0, 75.0)), 1.5), (100.0, 50.0), "zoom 1.5");
    assert_point_near(super::to_view(Some((290.0, 20.0)), 1.25), (232.0, 16.0), "zoom 1.25");

    assert_eq!(super::to_view(None, 1.0), None);
    assert_eq!(super::to_view(None, 0.9), None);
    assert_eq!(super::to_view(None, 0.0), None);

    for bad_zoom in [0.0_f32, -0.0, -0.9, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            super::to_view(Some((90.0, 45.0)), bad_zoom),
            None,
            "bad zoom {bad_zoom:?} must return None",
        );
    }

    for bad_pt in [
        (f32::NAN, 10.0),
        (10.0, f32::NAN),
        (f32::INFINITY, 10.0),
        (10.0, f32::NEG_INFINITY),
    ] {
        assert_eq!(
            super::to_view(Some(bad_pt), 1.0),
            None,
            "non-finite point {bad_pt:?} must return None at zoom 1.0",
        );
        assert_eq!(
            super::to_view(Some(bad_pt), 0.9),
            None,
            "non-finite point {bad_pt:?} must return None at zoom 0.9",
        );
    }

    assert_eq!(
        super::to_view(Some((f32::MAX, 1.0)), 0.5),
        None,
        "overflowing division must return None",
    );
}

#[test]
fn native_left_before_position_and_turn_position_divide_by_zoom_at_0_9() {
    // 1. native_left: window click (90, 45) at zoom 0.9 hits view (100, 50) (`target`), not `neighbour`.
    let mut overlay = make_panel_overlay(0.9, OverlayInput::Regions, panel_click_view);
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.native_left_window(&mut app, None, true, Some((90.0, 45.0)));
    }
    assert_point_near(overlay.rt.pointer(), (100.0, 50.0), "press pointer at zoom 0.9");
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.native_left_window(&mut app, None, false, Some((90.0, 45.0)));
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.target_clicks, 1, "zoomed target should receive click");
    assert_eq!(overlay.rt.state.neighbour_clicks, 0, "neighbour must not steal zoomed click");

    // 2. Bottom-right control inside 400x200 window (window 382.5, 184.5 => view 425, 205).
    let sampled = {
        let mut app = TestOverlayApp(&mut overlay.rt);
        let pos = overlay.core.turn_window_position(&mut app, None, Some((382.5, 184.5)));
        if let Some((x, y)) = pos {
            overlay.core.observe_pointer(&mut app, x, y);
        }
        pos
    };
    assert_point_near(sampled, (425.0, 205.0), "turn_position bottom-right at zoom 0.9");
    assert_point_near(
        overlay.rt.pointer(),
        (425.0, 205.0),
        "observe_pointer must accept zoomed view points past unzoomed window size",
    );
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.native_left_window(&mut app, None, true, Some((382.5, 184.5)));
        overlay.core.native_left_window(&mut app, None, false, Some((382.5, 184.5)));
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.corner_clicks, 1, "bottom-right corner control must click at zoom 0.9");

    // Leaving past the right window edge (window 405 > 400 => view 450 > 444.44) triggers leave.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        let pos = overlay.core.turn_window_position(&mut app, None, Some((405.0, 90.0)));
        assert_point_near(pos, (450.0, 100.0), "outside right edge at zoom 0.9");
        let (x, y) = pos.unwrap();
        overlay.core.observe_pointer(&mut app, x, y);
    }
    assert_eq!(overlay.rt.pointer(), None, "pointer past zoomed view edge must leave");

    // 3. before_position & lost release inside native_left both map lost points from window to view.
    let mut drag_overlay = make_panel_overlay(0.9, OverlayInput::All, panel_drag_view);
    {
        let mut app = TestOverlayApp(&mut drag_overlay.rt);
        drag_overlay.core.native_left_window(&mut app, None, true, Some((90.0, 45.0)));
        drag_overlay.core.before_window_position(&mut app, None);
        assert!(app.rt().pointer_captured(), "None lost release preserves capture");
        drag_overlay.core.before_window_position(&mut app, Some((135.0, 63.0)));
    }
    drag_overlay.rt.frame(0.0);
    assert!(!drag_overlay.rt.pointer_captured());
    assert_eq!(drag_overlay.rt.state.drags.len(), 2);
    assert_eq!(drag_overlay.rt.state.drags[0].0, crate::Phase::Down);
    assert_point_near(
        Some((drag_overlay.rt.state.drags[0].2, drag_overlay.rt.state.drags[0].3)),
        (100.0, 50.0),
        "drag down view point",
    );
    assert_eq!(drag_overlay.rt.state.drags[1].0, crate::Phase::Up);
    assert!(drag_overlay.rt.state.drags[1].1, "lost release cancels drag");
    assert_point_near(
        Some((drag_overlay.rt.state.drags[1].2, drag_overlay.rt.state.drags[1].3)),
        (150.0, 70.0),
        "before_position lost release view point",
    );

    // Lost release delivered alongside a second press in native_left.
    drag_overlay.rt.state.drags.clear();
    {
        let mut app = TestOverlayApp(&mut drag_overlay.rt);
        drag_overlay.core.native_left_window(&mut app, None, true, Some((90.0, 45.0)));
        drag_overlay.core.native_left_window(&mut app, Some((27.0, 18.0)), true, Some((180.0, 90.0)));
    }
    drag_overlay.rt.frame(0.0);
    assert_eq!(drag_overlay.rt.state.drags.len(), 3);
    assert_eq!(drag_overlay.rt.state.drags[1].0, crate::Phase::Up);
    assert!(drag_overlay.rt.state.drags[1].1);
    assert_point_near(
        Some((drag_overlay.rt.state.drags[1].2, drag_overlay.rt.state.drags[1].3)),
        (30.0, 20.0),
        "native_left lost release view point",
    );
    assert_eq!(drag_overlay.rt.state.drags[2].0, crate::Phase::Down);
    assert_point_near(
        Some((drag_overlay.rt.state.drags[2].2, drag_overlay.rt.state.drags[2].3)),
        (200.0, 100.0),
        "native_left second press view point",
    );

    // Lost release delivered through turn_position clears capture at view coordinates and returns
    // the sampled position in view coordinates.
    drag_overlay.rt.state.drags.clear();
    let turned = {
        let mut app = TestOverlayApp(&mut drag_overlay.rt);
        drag_overlay.core.turn_window_position(&mut app, Some((54.0, 27.0)), Some((90.0, 45.0)))
    };
    drag_overlay.rt.frame(0.0);
    assert_point_near(turned, (100.0, 50.0), "turn_position sampled point");
    assert!(!drag_overlay.rt.pointer_captured());
    assert_eq!(drag_overlay.rt.state.drags.len(), 1);
    assert_eq!(drag_overlay.rt.state.drags[0].0, crate::Phase::Up);
    assert!(drag_overlay.rt.state.drags[0].1);
    assert_point_near(
        Some((drag_overlay.rt.state.drags[0].2, drag_overlay.rt.state.drags[0].3)),
        (60.0, 30.0),
        "turn_position lost release view point",
    );
}

#[test]
fn observe_pointer_leaves_outside_zoomed_in_view_bounds() {
    // At zoom = 1.5, a 400x200 window exposes a 266.67x133.33 view.
    let mut overlay = make_panel_overlay(1.5, OverlayInput::All, panel_click_view);
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        let inside = overlay.core.turn_window_position(&mut app, None, Some((150.0, 75.0))).unwrap();
        assert_point_near(Some(inside), (100.0, 50.0), "zoom 1.5 inside");
        overlay.core.observe_pointer(&mut app, inside.0, inside.1);
    }
    assert_point_near(overlay.rt.pointer(), (100.0, 50.0), "hovered inside zoomed-in view");

    // Window point (420, 90) is outside the 400x200 window; its view point (280, 60) is < 400
    // yet > 266.67, so observe_pointer must leave hover.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        let outside = overlay.core.turn_window_position(&mut app, None, Some((420.0, 90.0))).unwrap();
        assert_point_near(Some(outside), (280.0, 60.0), "zoom 1.5 outside");
        overlay.core.observe_pointer(&mut app, outside.0, outside.1);
    }
    assert_eq!(overlay.rt.pointer(), None, "outside zoomed-in view bounds must leave");
}

#[test]
fn panel_window_points_respect_custom_pointer_map_and_off_plane_release() {
    let mut overlay = make_panel_overlay(0.9, OverlayInput::All, panel_click_view);
    overlay.rt.set_pointer_map(|_, (wx, wy)| {
        // Map x in [0, 200] shifted into `target` [95..115, 45..65]; treat x > 200 as off-plane.
        (wx <= 200.0).then_some((wx + 50.0, wy + 25.0))
    });

    // Hover & press on-plane via map_pointer (window (55, 30) -> view (105, 55)).
    let pos = {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.turn_window_position(&mut app, None, Some((55.0, 30.0)))
    };
    assert_eq!(pos, Some((105.0, 55.0)));

    // Off-plane press must clear hover rather than click at a stale position.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.observe_pointer(&mut app, 105.0, 55.0);
        overlay.core.native_left_window(&mut app, None, true, Some((250.0, 30.0)));
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.pointer(), None);
    assert!(!overlay.rt.pointer_captured());
    assert_eq!(overlay.rt.state.target_clicks, 0);

    // On-plane press followed by off-plane release releases capture cleanly without firing click.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.native_left_window(&mut app, None, true, Some((55.0, 30.0)));
        assert!(app.rt().pointer_captured());
        overlay.core.native_left_window(&mut app, None, false, Some((250.0, 30.0)));
    }
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.pointer_captured());
    assert_eq!(overlay.rt.state.target_clicks, 0);

    // On-plane press followed by off-plane lost release also clears capture cleanly.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.native_left_window(&mut app, None, true, Some((55.0, 30.0)));
        assert!(app.rt().pointer_captured());
        overlay.core.before_window_position(&mut app, Some((250.0, 30.0)));
    }
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.pointer_captured());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_pointer_state_stays_in_window_points_and_delivers_view_points_at_zoom_0_9() {
    use crate::platform::macos::PointerState;

    let mut overlay = make_panel_overlay(0.9, OverlayInput::Regions, panel_click_view);
    let pointer = PointerState::new(OverlayInput::Regions, false);
    let now = crate::time::now();
    assert!(pointer.set_regions(&window_hit_regions(overlay.rt.core()), true, now));

    // Window point (90, 45) sits inside zoomed `target` window rect [85.5..103.5, 40.5..58.5]
    // and maps to view point (100, 50).
    assert!(pointer.hit(90.0, 45.0), "PointerState hit-tests window points against window_hit_regions");
    pointer.record_click(true, 90.0, 45.0);
    overlay.native_left(&pointer, true);
    assert_point_near(overlay.rt.pointer(), (100.0, 50.0), "macos native_left press at zoom 0.9");
    pointer.record_click(false, 90.0, 45.0);
    overlay.native_left(&pointer, false);
    pointer.released();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.target_clicks, 1);
    assert_eq!(overlay.rt.state.neighbour_clicks, 0);

    // Sampled bottom-right position via turn_position + observe_pointer.
    assert!(pointer.read(0, now, (382.5, 184.5), true, false));
    let sampled = overlay.turn_position(&pointer);
    assert_point_near(sampled, (425.0, 205.0), "macos turn_position at zoom 0.9");
    let (x, y) = sampled.unwrap();
    overlay.observe_pointer(x, y);
    assert_point_near(overlay.rt.pointer(), (425.0, 205.0), "macos observe_pointer bottom-right");

    // Lost release sampled on PointerState before winit's next CursorMoved (already in view pts).
    let mut drag_overlay = make_panel_overlay(0.9, OverlayInput::All, panel_drag_view);
    let drag_ptr = PointerState::new(OverlayInput::All, false);
    drag_ptr.record_click(true, 90.0, 45.0);
    drag_overlay.native_left(&drag_ptr, true);
    assert!(drag_ptr.read(0, now, (135.0, 63.0), true, false));
    drag_ptr.record_click(true, 180.0, 45.0);
    drag_overlay.native_moved(&drag_ptr, 200.0, 50.0);
    drag_overlay.rt.frame(0.0);
    let lost = drag_overlay
        .rt
        .state
        .drags
        .iter()
        .find(|d| d.0 == crate::Phase::Up)
        .copied()
        .expect("expected cancelled drag Up");
    assert!(lost.1, "lost release must be cancelled");
    assert_point_near(Some((lost.2, lost.3)), (150.0, 70.0), "macos before_position view point");
}

#[test]
fn overlay_whole_window_modal_preserves_native_input_regions_while_normal_overlays_stay_per_widget() {
    #[derive(Clone, Copy, Default)]
    struct ModalOverlayState {
        zoom: f32,
        open: bool,
    }

    fn modal_panel_view(s: &ModalOverlayState, cx: &mut Cx<ModalOverlayState>) -> El {
        cx.zoom(s.zoom);
        crate::col()
            .key("panel")
            .w_full()
            .h_full()
            .hit()
            .children(s.open.then(|| {
                crate::el()
                    .key("dlg")
                    .w(100.0)
                    .h(50.0)
                    .fill(crate::Color::BLACK)
                    .transition(crate::Transition::none())
                    .on_press(|_: &mut ModalOverlayState| {})
                    .modal(true, |s: &mut ModalOverlayState| s.open = false)
            }))
    }

    for zoom in [1.0_f32, 1.25] {
        let initial = ModalOverlayState { zoom, open: false };
        let app = AppSpec::new("modal-regions", (400.0, 300.0), ModalOverlayState::default, modal_panel_view);
        let spec = OverlaySpec::new("modal-regions", app.size, modal_panel_view)
            .options(OverlayOptions { input: OverlayInput::Regions, ..Default::default() });
        let (mut overlay, _) = Overlay::new(spec, initial, &app);
        overlay.presence = Presence::Shown { occluded: false };
        overlay.rt.set_viewport(app.size, 1.0);
        overlay.rt.frame(0.0);

        assert_rects_eq(
            &window_hit_regions(overlay.rt.core()),
            &[[0.0, 0.0, 400.0, 300.0]],
            "full-window panel before modal",
        );

        overlay.rt.update(|s, tx| {
            s.open = true;
            tx.instant();
        });
        overlay.rt.frame(0.0);

        let while_open = window_hit_regions(overlay.rt.core());
        assert_rects_eq(
            &while_open,
            &[[0.0, 0.0, 400.0, 300.0]],
            "full-window native input region stays intact while whole-window modal is open",
        );

        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let wayland: Vec<[i32; 4]> = while_open
                .iter()
                .filter_map(crate::platform::layer_shell::wayland_input_rect)
                .collect();
            assert_eq!(wayland, vec![[0, 0, 400, 300]]);
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            {
                let x11: Vec<(i16, i16, u16, u16)> = while_open
                    .iter()
                    .filter_map(|r| crate::platform::x11::overlay::x11_input_rect(r, 1.0))
                    .map(|r| (r.x, r.y, r.width, r.height))
                    .collect();
                assert_eq!(x11, vec![(0, 0, 400, 300)]);
            }
        }

        #[cfg(target_os = "windows")]
        {
            use crate::platform::win32::layered::{LayeredHitResult, layered_hit_test};
            assert_eq!(
                layered_hit_test(255, false, false, OverlayInput::Regions, &while_open, (50.0, 25.0)),
                LayeredHitResult::Client,
                "Windows layered hit test accepts modal hits",
            );
            assert_eq!(
                layered_hit_test(255, false, false, OverlayInput::Regions, &while_open, (250.0, 150.0)),
                LayeredHitResult::Client,
                "Windows layered hit test accepts click-outside hits",
            );
        }

        #[cfg(target_os = "macos")]
        {
            let pointer = crate::platform::macos::PointerState::new(OverlayInput::Regions, false);
            assert!(pointer.set_regions(&while_open, true, crate::time::now()));
            assert!(pointer.hit(50.0, 25.0), "macOS PointerState accepts modal hits");
            assert!(pointer.hit(250.0, 150.0), "macOS PointerState accepts click-outside hits");
        }
    }

    // Normal click-through overlays without modals still emit exact per-widget `.hit()` rects.
    let per_widget = make_overlay(1.0, true, 1.0);
    assert_rects_eq(
        &window_hit_regions(per_widget.rt.core()),
        &[
            [0.0, 0.0, 100.0, 20.0],
            [10.0, 4.0, 30.0, 14.0],
            [220.0, 8.0, 244.0, 24.0],
        ],
        "normal click-through overlay computes exact per-widget rects",
    );
}

#[test]
fn win32_queued_left_clicks_map_through_zoom_and_identity() {
    use std::collections::VecDeque;
    #[cfg(target_os = "windows")]
    use crate::platform::win32::clicks::take_click;
    #[cfg(not(target_os = "windows"))]
    use crate::platform::win32_clicks::take_click;

    // Queue holds logical window points; at zoom 1.5, (90, 150) maps to view (60, 100) for both
    // press and release (regression test for #11156).
    let mut overlay = make_panel_overlay(1.5, OverlayInput::All, panel_drag_view);
    let mut clicks = VecDeque::from([(true, (90.0, 150.0)), (false, (90.0, 150.0))]);
    let down = take_click(&mut clicks, true);
    assert_eq!(down, Some((90.0, 150.0)), "click queue stays in window points");
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.left_button_window(&mut app, true, down);
    }
    assert_point_near(overlay.rt.pointer(), (60.0, 100.0), "press pointer at zoom 1.5");
    let up = take_click(&mut clicks, false);
    assert_eq!(up, Some((90.0, 150.0)), "release stays in window points");
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.left_button_window(&mut app, false, up);
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.drags.len(), 2);
    assert_eq!(overlay.rt.state.drags[0].0, crate::Phase::Down);
    assert_point_near(
        Some((overlay.rt.state.drags[0].2, overlay.rt.state.drags[0].3)),
        (60.0, 100.0),
        "zoom 1.5 press view point",
    );
    assert_eq!(overlay.rt.state.drags[1].0, crate::Phase::Up);
    assert!(!overlay.rt.state.drags[1].1);
    assert_point_near(
        Some((overlay.rt.state.drags[1].2, overlay.rt.state.drags[1].3)),
        (60.0, 100.0),
        "zoom 1.5 release view point",
    );

    // At zoom 1.0, queued window points pass through unchanged.
    let mut identity = make_panel_overlay(1.0, OverlayInput::All, panel_drag_view);
    let mut id_clicks = VecDeque::from([(true, (90.0, 150.0)), (false, (90.0, 150.0))]);
    {
        let mut app = TestOverlayApp(&mut identity.rt);
        identity.core.left_button_window(&mut app, true, take_click(&mut id_clicks, true));
        identity.core.left_button_window(&mut app, false, take_click(&mut id_clicks, false));
    }
    identity.rt.frame(0.0);
    assert_eq!(identity.rt.state.drags.len(), 2);
    assert_point_near(
        Some((identity.rt.state.drags[0].2, identity.rt.state.drags[0].3)),
        (90.0, 150.0),
        "zoom 1.0 press identity",
    );
    assert_point_near(
        Some((identity.rt.state.drags[1].2, identity.rt.state.drags[1].3)),
        (90.0, 150.0),
        "zoom 1.0 release identity",
    );

    // Empty queue (None -> None) synthesizes no pointer position or press, and when a view-space
    // pointer is already hovered it is reused without dividing by zoom a second time.
    let mut empty = make_panel_overlay(1.5, OverlayInput::All, panel_drag_view);
    let mut no_clicks = VecDeque::new();
    let none_pt = take_click(&mut no_clicks, true);
    assert_eq!(none_pt, None);
    {
        let mut app = TestOverlayApp(&mut empty.rt);
        empty.core.left_button_window(&mut app, true, none_pt);
    }
    empty.rt.frame(0.0);
    assert_eq!(empty.rt.pointer(), None);
    assert!(empty.rt.state.drags.is_empty());
    {
        let mut app = TestOverlayApp(&mut empty.rt);
        empty.core.left_button_window(&mut app, false, None);
        empty.core.cursor_moved(&mut app, 20.0, 30.0);
        empty.core.left_button_window(&mut app, true, None);
        empty.core.left_button_window(&mut app, false, None);
    }
    empty.rt.frame(0.0);
    assert_eq!(empty.rt.state.drags.len(), 2);
    assert_point_near(
        Some((empty.rt.state.drags[0].2, empty.rt.state.drags[0].3)),
        (20.0, 30.0),
        "None preserves hovered view point",
    );
}

#[test]
fn left_button_window_respects_map_pointer_and_off_plane_release() {
    let mut overlay = make_panel_overlay(1.5, OverlayInput::All, panel_click_view);
    overlay.rt.set_pointer_map(|_, (wx, wy)| (wx <= 200.0).then_some((wx + 50.0, wy + 25.0)));

    // Off-plane press clears hover instead of clicking a stale pointer position.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.observe_pointer(&mut app, 105.0, 55.0);
        overlay.core.left_button_window(&mut app, true, Some((250.0, 30.0)));
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.pointer(), None);
    assert!(!overlay.rt.pointer_captured());
    assert_eq!(overlay.rt.state.target_clicks, 0);

    // On-plane press followed by off-plane release clears capture without firing a click.
    {
        let mut app = TestOverlayApp(&mut overlay.rt);
        overlay.core.left_button_window(&mut app, true, Some((55.0, 30.0)));
        assert!(app.rt().pointer_captured());
        overlay.core.left_button_window(&mut app, false, Some((250.0, 30.0)));
    }
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.pointer_captured());
    assert_eq!(overlay.rt.state.target_clicks, 0);
}
