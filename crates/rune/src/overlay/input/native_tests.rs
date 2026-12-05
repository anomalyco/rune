use std::borrow::Cow;

use super::window_hit_regions;
use crate::overlay::{Overlay, OverlayOptions, OverlaySpec, Presence};
use crate::tooling::AppSpec;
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

    #[cfg(x11)]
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
