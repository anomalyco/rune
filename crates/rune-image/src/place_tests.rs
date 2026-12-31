use super::*;

fn near2(got: Option<[f32; 2]>, want: [f32; 2], tol: f32, label: &str) {
    let got = got.unwrap_or_else(|| panic!("{label}: expected Some({want:?}), got None"));
    assert!(
        (got[0] - want[0]).abs() <= tol && (got[1] - want[1]).abs() <= tol,
        "{label}: got {got:?}, want {want:?} (tol {tol})",
    );
}

#[test]
fn fit_snapped_letterbox_and_pillarbox_match_renderer_not_naive_math() {
    // 300x100 in 100x100: naive unsnapped y is 33.333..66.667, but fit_in snaps to 34..67.
    let c = SurfacePlace::CENTRED;
    assert_eq!(
        SurfaceFit::Fit.placement(c, [100.0, 100.0], (300, 100)),
        Some(([0.0, 34.0, 100.0, 33.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(SurfaceFit::Fit.source_point(c, [100.0, 100.0], (300, 100), [50.0, 33.5]), None);
    assert_eq!(SurfaceFit::Fit.source_point(c, [100.0, 100.0], (300, 100), [50.0, 67.5]), None);
    assert_eq!(
        SurfaceFit::Fit.source_point(c, [100.0, 100.0], (300, 100), [0.0, 34.0]),
        Some([0.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point(c, [100.0, 100.0], (300, 100), [50.0, 50.5]),
        Some([150.0, 50.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point(c, [100.0, 100.0], (300, 100), [100.0, 67.0]),
        Some([300.0, 100.0]),
    );

    // Clamped form holds onto the nearest visible edge across letterbox bars and outside bounds.
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (300, 100), [50.0, 33.5]),
        Some([150.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (300, 100), [50.0, 67.5]),
        Some([150.0, 100.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (300, 100), [-20.0, -10.0]),
        Some([0.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (300, 100), [140.0, 130.0]),
        Some([300.0, 100.0]),
    );

    // Pillarbox symmetric case: 100x300 in 100x100 snaps to x = 34..67.
    assert_eq!(
        SurfaceFit::Fit.placement(c, [100.0, 100.0], (100, 300)),
        Some(([34.0, 0.0, 33.0, 100.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(SurfaceFit::Fit.source_point(c, [100.0, 100.0], (100, 300), [33.5, 50.0]), None);
    assert_eq!(SurfaceFit::Fit.source_point(c, [100.0, 100.0], (100, 300), [67.5, 50.0]), None);
    assert_eq!(
        SurfaceFit::Fit.source_point(c, [100.0, 100.0], (100, 300), [34.0, 0.0]),
        Some([0.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point(c, [100.0, 100.0], (100, 300), [67.0, 100.0]),
        Some([100.0, 300.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (100, 300), [0.0, 50.0]),
        Some([0.0, 150.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped(c, [100.0, 100.0], (100, 300), [99.0, 50.0]),
        Some([100.0, 150.0]),
    );
}

#[test]
fn fill_crops_and_clamps_to_visible_source_window() {
    let c = SurfacePlace::CENTRED;
    // 80x20 in 40x40 -> visible horizontal fraction [0.375, 0.625] -> x in [30, 50].
    assert_eq!(
        SurfaceFit::Fill.placement(c, [40.0, 40.0], (80, 20)),
        Some(([0.0, 0.0, 40.0, 40.0], [0.375, 0.0, 0.625, 1.0])),
    );
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (80, 20), [0.0, 0.0]), Some([30.0, 0.0]));
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (80, 20), [20.0, 20.0]), Some([40.0, 10.0]));
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (80, 20), [40.0, 40.0]), Some([50.0, 20.0]));
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (80, 20), [-0.5, 20.0]), None);
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (80, 20), [40.5, 20.0]), None);
    // Clamped drags stop on the visible edge of the cropped window, never jumping offscreen.
    assert_eq!(
        SurfaceFit::Fill.source_point_clamped(c, [40.0, 40.0], (80, 20), [-25.0, 20.0]),
        Some([30.0, 10.0]),
    );
    assert_eq!(
        SurfaceFit::Fill.source_point_clamped(c, [40.0, 40.0], (80, 20), [99.0, 20.0]),
        Some([50.0, 10.0]),
    );

    // Anchored Start / End shift the cropped window to the left / right edge.
    let left = SurfacePlace::anchored(Align::Start, Align::Center);
    assert_eq!(SurfaceFit::Fill.source_point(left, [40.0, 40.0], (80, 20), [0.0, 20.0]), Some([0.0, 10.0]));
    assert_eq!(SurfaceFit::Fill.source_point(left, [40.0, 40.0], (80, 20), [40.0, 20.0]), Some([20.0, 10.0]));
    let right = SurfacePlace::anchored(Align::End, Align::Center);
    assert_eq!(SurfaceFit::Fill.source_point(right, [40.0, 40.0], (80, 20), [0.0, 20.0]), Some([60.0, 10.0]));
    assert_eq!(SurfaceFit::Fill.source_point(right, [40.0, 40.0], (80, 20), [40.0, 20.0]), Some([80.0, 10.0]));

    // Tall image cropped vertically: 20x80 in 40x40 -> y in [30, 50].
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (20, 80), [20.0, 0.0]), Some([10.0, 30.0]));
    assert_eq!(SurfaceFit::Fill.source_point(c, [40.0, 40.0], (20, 80), [20.0, 40.0]), Some([10.0, 50.0]));
}

#[test]
fn unscaled_handles_smaller_larger_and_mixed_axes_and_ignores_fit_variant() {
    let smaller_place = SurfacePlace::CENTRED.with_unscaled(true);
    // 51x31 in 100x100: (100 - 51)/2 = 24.5 -> snapped 25, (100 - 31)/2 = 34.5 -> snapped 35.
    for mode in [SurfaceFit::Fit, SurfaceFit::Fill, SurfaceFit::Stretch, SurfaceFit::ScaleDown] {
        assert_eq!(
            mode.placement(smaller_place, [100.0, 100.0], (51, 31)),
            Some(([25.0, 35.0, 51.0, 31.0], [0.0, 0.0, 1.0, 1.0])),
        );
        assert_eq!(mode.source_point(smaller_place, [100.0, 100.0], (51, 31), [24.5, 40.0]), None);
        assert_eq!(mode.source_point(smaller_place, [100.0, 100.0], (51, 31), [25.0, 35.0]), Some([0.0, 0.0]));
        assert_eq!(mode.source_point(smaller_place, [100.0, 100.0], (51, 31), [76.0, 66.0]), Some([51.0, 31.0]));
        assert_eq!(
            mode.source_point_clamped(smaller_place, [100.0, 100.0], (51, 31), [0.0, 100.0]),
            Some([0.0, 31.0]),
        );

        // Larger image than box: 100x80 in 40x30 -> centred crop [30..70, 25..55].
        near2(mode.source_point(smaller_place, [40.0, 30.0], (100, 80), [0.0, 0.0]), [30.0, 25.0], 1e-4, "unscaled crop tl");
        near2(mode.source_point(smaller_place, [40.0, 30.0], (100, 80), [20.0, 15.0]), [50.0, 40.0], 1e-4, "unscaled crop mid");
        near2(mode.source_point(smaller_place, [40.0, 30.0], (100, 80), [40.0, 30.0]), [70.0, 55.0], 1e-4, "unscaled crop br");

        // Mixed axes: wider than box (100 > 40) and shorter than box (30 < 80).
        let mixed = SurfacePlace::anchored(Align::End, Align::Start).with_unscaled(true);
        near2(mode.source_point(mixed, [40.0, 80.0], (100, 30), [0.0, 0.0]), [60.0, 0.0], 1e-4, "mixed tl");
        near2(mode.source_point(mixed, [40.0, 80.0], (100, 30), [40.0, 30.0]), [100.0, 30.0], 1e-4, "mixed br");
        assert_eq!(mode.source_point(mixed, [40.0, 80.0], (100, 30), [20.0, 30.5]), None);
        near2(mode.source_point_clamped(mixed, [40.0, 80.0], (100, 30), [20.0, 75.0]), [80.0, 30.0], 1e-4, "mixed clamp");
    }
}

#[test]
fn stretched_none_fit_ignores_anchor_and_unscaled() {
    let weird = SurfacePlace::anchored(Align::End, Align::Start).with_unscaled(true);
    near2(
        source_point_for_fit(None, weird, [50.0, 100.0], (200, 50), [0.0, 0.0], 1.0, 1.0, false),
        [0.0, 0.0],
        1e-5,
        "stretch tl",
    );
    near2(
        source_point_for_fit(None, weird, [50.0, 100.0], (200, 50), [25.0, 50.0], 1.0, 1.0, false),
        [100.0, 25.0],
        1e-5,
        "stretch mid",
    );
    near2(
        source_point_for_fit(None, weird, [50.0, 100.0], (200, 50), [50.0, 100.0], 1.0, 1.0, false),
        [200.0, 50.0],
        1e-5,
        "stretch br",
    );
    assert_eq!(
        source_point_for_fit(None, weird, [50.0, 100.0], (200, 50), [51.0, 50.0], 1.0, 1.0, false),
        None,
    );
    near2(
        source_point_for_fit(None, weird, [50.0, 100.0], (200, 50), [51.0, -4.0], 1.0, 1.0, true),
        [200.0, 0.0],
        1e-5,
        "stretch clamp",
    );
}

#[test]
fn stretch_fills_the_rect_on_both_axes_and_maps_the_whole_source() {
    let c = SurfacePlace::CENTRED;
    // 300x100 in 100x100: no letterboxing, the picture covers the full 100x100.
    assert_eq!(
        SurfaceFit::Stretch.placement(c, [100.0, 100.0], (300, 100)),
        Some(([0.0, 0.0, 100.0, 100.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(
        SurfaceFit::Stretch.placement(c, [100.0, 100.0], (100, 300)),
        Some(([0.0, 0.0, 100.0, 100.0], [0.0, 0.0, 1.0, 1.0])),
    );
    // Every point, including the letterbox bands Fit would leave empty, maps into the source.
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (300, 100), [0.0, 0.0]), Some([0.0, 0.0]));
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (300, 100), [50.0, 50.0]), Some([150.0, 50.0]));
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (300, 100), [100.0, 100.0]), Some([300.0, 100.0]));
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (300, 100), [50.0, 33.5]), Some([150.0, 33.5]));
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (300, 100), [-0.5, 50.0]), None);
    assert_eq!(
        SurfaceFit::Stretch.source_point_clamped(c, [100.0, 100.0], (300, 100), [-20.0, 130.0]),
        Some([0.0, 100.0]),
    );

    // Anchor and snapping never move or shrink the rect.
    for place in [
        SurfacePlace::anchored(Align::Start, Align::Start),
        SurfacePlace::anchored(Align::End, Align::Center),
        SurfacePlace::CENTRED,
    ] {
        assert_eq!(
            SurfaceFit::Stretch.placement(place, [100.0, 77.0], (41, 29)),
            Some(([0.0, 0.0, 100.0, 77.0], [0.0, 0.0, 1.0, 1.0])),
        );
    }

    // HiDPI keeps the same fractions: 60x40 in 50x50 pt at 2x fills the 100x100 px area.
    assert_eq!(
        SurfaceFit::Stretch.placement_scaled(c, [50.0, 50.0], (60, 40), 2.0),
        Some(([0.0, 0.0, 50.0, 50.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(
        SurfaceFit::Stretch.source_point_scaled(c, [50.0, 50.0], (60, 40), [25.0, 25.0], 2.0),
        Some([30.0, 20.0]),
    );
    assert_eq!(SurfaceFit::Stretch.source_point_scaled(c, [50.0, 50.0], (60, 40), [50.0, 50.0], 2.0), Some([60.0, 40.0]));

    // A 1:1 image stretches exactly like Fit, and degenerate inputs still return None.
    assert_eq!(
        SurfaceFit::Stretch.placement(c, [100.0, 100.0], (100, 100)),
        Some(([0.0, 0.0, 100.0, 100.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(SurfaceFit::Stretch.placement(c, [100.0, 100.0], (0, 10)), None);
    assert_eq!(SurfaceFit::Stretch.placement(c, [0.0, 100.0], (10, 10)), None);
    assert_eq!(SurfaceFit::Stretch.placement_scaled(c, [100.0, 100.0], (10, 10), 0.0), None);
    assert_eq!(SurfaceFit::Stretch.source_point(c, [100.0, 100.0], (10, 10), [f32::NAN, 0.0]), None);
}

#[test]
fn stretch_ignores_unscaled_place_like_the_plain_fill_rect() {
    // An unscaled place still means one texel per device pixel; Stretch only applies when scaled.
    let unscaled = SurfacePlace::CENTRED.with_unscaled(true);
    assert_eq!(
        SurfaceFit::Stretch.placement(unscaled, [100.0, 100.0], (51, 31)),
        Some(([25.0, 35.0, 51.0, 31.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(
        SurfaceFit::Stretch.source_point(unscaled, [100.0, 100.0], (51, 31), [25.0, 35.0]),
        Some([0.0, 0.0]),
    );

    // image_rect with Stretch is the node itself.
    assert_eq!(
        image_rect([7.0, 9.0, 120.0, 50.0], [300, 100], SurfaceFit::Stretch, SurfacePlace::CENTRED),
        [7.0, 9.0, 120.0, 50.0],
    );
    assert_eq!(
        image_rect([0.0, 0.0, 80.0, 60.0], [100, 300], SurfaceFit::Stretch, SurfacePlace::CENTRED),
        [0.0, 0.0, 80.0, 60.0],
    );
}

#[test]
fn hidpi_scales_snap_on_device_grid_and_match_manual_device_pixel_scaling() {
    let c = SurfacePlace::CENTRED;
    // At 2x, 100x100 pt = 200x200 device px; 300x100 snaps to y = 67..134 px (33.5..67.0 pt).
    assert_eq!(
        SurfaceFit::Fit.placement_scaled(c, [100.0, 100.0], (300, 100), 2.0),
        Some(([0.0, 33.5, 100.0, 33.5], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(c, [100.0, 100.0], (300, 100), [50.0, 33.5], 2.0),
        Some([150.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(c, [100.0, 100.0], (300, 100), [50.0, 33.25], 2.0),
        None,
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped_scaled(c, [100.0, 100.0], (300, 100), [50.0, 33.25], 2.0),
        Some([150.0, 0.0]),
    );

    // Unscaled draws 1 texel per device pixel: 60x40 image inside 50x50 pt at 2x (= 100x100 px)
    // occupies [20, 30, 60, 40] px = [10, 15, 30, 20] pt.
    let unscaled = SurfacePlace::CENTRED.with_unscaled(true);
    assert_eq!(
        SurfaceFit::Fit.placement_scaled(unscaled, [50.0, 50.0], (60, 40), 2.0),
        Some(([10.0, 15.0, 30.0, 20.0], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(SurfaceFit::Fit.source_point_scaled(unscaled, [50.0, 50.0], (60, 40), [10.0, 15.0], 2.0), Some([0.0, 0.0]));
    assert_eq!(SurfaceFit::Fit.source_point_scaled(unscaled, [50.0, 50.0], (60, 40), [25.0, 25.0], 2.0), Some([30.0, 20.0]));
    assert_eq!(SurfaceFit::Fit.source_point_scaled(unscaled, [50.0, 50.0], (60, 40), [40.0, 35.0], 2.0), Some([60.0, 40.0]));
    assert_eq!(SurfaceFit::Fit.source_point_scaled(unscaled, [50.0, 50.0], (60, 40), [9.5, 25.0], 2.0), None);

    // Fractional device-pixel element size at 1.25x: 480x322 pt = 600x402.5 px snaps to
    // 600x403 px, so a centred 1920x1080 Fit image snaps to y = 33..371 px (26.4..296.8 pt,
    // height 270.4 pt = 338 device rows).
    assert_eq!(
        SurfaceFit::Fit.placement_scaled(c, [480.0, 322.0], (1920, 1080), 1.25),
        Some(([0.0, 26.4, 480.0, 270.4], [0.0, 0.0, 1.0, 1.0])),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 26.35], 1.25),
        None,
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 296.85], 1.25),
        None,
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 26.35], 1.25),
        Some([960.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_clamped_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 296.85], 1.25),
        Some([960.0, 1080.0]),
    );
    // First and last device-row centres: 33.5 / 1.25 = 26.8 pt and 370.5 / 1.25 = 296.4 pt.
    near2(
        SurfaceFit::Fit.source_point_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 26.8], 1.25),
        [960.0, 1080.0 * 0.5 / 338.0],
        1e-4,
        "1.25x first device-row centre",
    );
    near2(
        SurfaceFit::Fit.source_point_scaled(c, [480.0, 322.0], (1920, 1080), [240.0, 296.4], 1.25),
        [960.0, 1080.0 * 337.5 / 338.0],
        1e-4,
        "1.25x last device-row centre",
    );

    // `grid(v, s) * s` round-trip parity with `paint/build.rs`: `[17.71, 40.0]` at 1.75x with a
    // centred 180x90 Fit image lands on `[0, 28, 31, 15]` device px (not `[0, 27, 31, 16]`).
    assert_eq!(
        SurfaceFit::Fit.placement_scaled(c, [17.71, 40.0], (180, 90), 1.75),
        Some(([0.0, 28.0 / 1.75, 31.0 / 1.75, 15.0 / 1.75], [0.0, 0.0, 1.0, 1.0])),
    );

    // Fractional logical sizes across fractional DPI scales snap onto whole device pixels,
    // match manual device-pixel scaling, and round-trip exact top-left and bottom-right corners
    // (including 1.5x and 1.75x where `(rect[1] + rect[3]) * scale` rounds 1 ULP past the edge).
    for scale in [1.0f32, 1.1, 1.25, 1.333_333_4, 1.5, 1.75, 2.0] {
        for mode in [SurfaceFit::Fit, SurfaceFit::Fill, SurfaceFit::Stretch, SurfaceFit::ScaleDown] {
            for place in [c, unscaled, SurfacePlace::anchored(Align::Start, Align::End)] {
                let elem = [101.3, 77.7];
                let img = (317, 113);
                let (rect_pt, crop_scaled) = mode.placement_scaled(place, elem, img, scale).unwrap();
                let (rect_px, crop_px) = mode.placement(place, [elem[0] * scale, elem[1] * scale], img).unwrap();
                assert_eq!(crop_scaled, crop_px);
                for (px, pt) in rect_px.into_iter().zip(rect_pt) {
                    assert_eq!(px, px.round(), "device rect must snap: {rect_px:?}");
                    assert_eq!(pt, px / scale);
                }
                let (iw, ih) = (img.0 as f32, img.1 as f32);
                let tl = [rect_pt[0], rect_pt[1]];
                let br = [rect_pt[0] + rect_pt[2], rect_pt[1] + rect_pt[3]];
                near2(
                    mode.source_point_scaled(place, elem, img, tl, scale),
                    [crop_scaled[0] * iw, crop_scaled[1] * ih],
                    1e-3,
                    "placement_scaled top-left round-trip",
                );
                near2(
                    mode.source_point_scaled(place, elem, img, br, scale),
                    [crop_scaled[2] * iw, crop_scaled[3] * ih],
                    1e-3,
                    "placement_scaled bottom-right round-trip",
                );
                assert_eq!(
                    mode.source_point_scaled(place, elem, img, [br[0] + 1e-3, tl[1] + rect_pt[3] * 0.5], scale),
                    None,
                );
                assert_eq!(
                    mode.source_point_scaled(place, elem, img, [tl[0] + rect_pt[2] * 0.5, br[1] + 1e-3], scale),
                    None,
                );
                for pt in [[0.0, 0.0], [17.25, 41.5], [50.0, 40.0], [101.3, 77.7], [-3.0, 95.0]] {
                    assert_eq!(
                        mode.source_point_scaled(place, elem, img, pt, scale),
                        mode.source_point(place, [elem[0] * scale, elem[1] * scale], img, [pt[0] * scale, pt[1] * scale]),
                        "fractional scale={scale} mode={mode:?} place={place:?} pt={pt:?}",
                    );
                    assert_eq!(
                        mode.source_point_clamped_scaled(place, elem, img, pt, scale),
                        mode.source_point_clamped(place, [elem[0] * scale, elem[1] * scale], img, [pt[0] * scale, pt[1] * scale]),
                        "fractional clamped scale={scale} mode={mode:?} place={place:?} pt={pt:?}",
                    );
                }
            }
        }
    }
    // Explicit 1-ULP bottom-edge boundary check on `[101.3, 77.7]` centred Fit with (180, 120) at 1.5x and 1.75x.
    for scale in [1.5f32, 1.75] {
        let (rect_pt, _) = SurfaceFit::Fit.placement_scaled(c, [101.3, 77.7], (180, 120), scale).unwrap();
        let tl = [rect_pt[0], rect_pt[1]];
        let br = [rect_pt[0] + rect_pt[2], rect_pt[1] + rect_pt[3]];
        near2(SurfaceFit::Fit.source_point_scaled(c, [101.3, 77.7], (180, 120), tl, scale), [0.0, 0.0], 1e-3, "1-ULP tl");
        near2(SurfaceFit::Fit.source_point_scaled(c, [101.3, 77.7], (180, 120), br, scale), [180.0, 120.0], 1e-3, "1-ULP br");
        assert_eq!(
            SurfaceFit::Fit.source_point_scaled(c, [101.3, 77.7], (180, 120), [br[0] * 0.5, br[1].next_up()], scale),
            None,
        );
    }
    // Strict 1-ULP logical rejection: on `[101.3, 77.7]` centred Fit (317, 113) at 1.25x,
    // `(rect[1] + rect[3]).next_up() * 1.25` rounds back to `71.0 px`, yet `source_point_scaled`
    // must reject `next_up(bottom)` as strictly outside `placement_scaled`'s logical rectangle.
    let (fit_125_rect, _) = SurfaceFit::Fit.placement_scaled(c, [101.3, 77.7], (317, 113), 1.25).unwrap();
    let fit_125_mid_x = fit_125_rect[0] + fit_125_rect[2] * 0.5;
    let fit_125_bot = fit_125_rect[1] + fit_125_rect[3];
    assert!(
        SurfaceFit::Fit
            .source_point_scaled(c, [101.3, 77.7], (317, 113), [fit_125_mid_x, fit_125_bot], 1.25)
            .is_some(),
    );
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(
            c,
            [101.3, 77.7],
            (317, 113),
            [fit_125_mid_x, fit_125_bot.next_up()],
            1.25,
        ),
        None,
    );

    // Across arbitrary HiDPI scales, `*_scaled` equals calling device-pixel form on scaled inputs.
    for scale in [0.75f32, 1.0, 1.25, 1.5, 2.0, 3.0] {
        for mode in [SurfaceFit::Fit, SurfaceFit::Fill] {
            for place in [c, unscaled, SurfacePlace::anchored(Align::Start, Align::End)] {
                let elem = [100.0, 80.0];
                let img = (317, 113);
                for pt in [[0.0, 0.0], [17.25, 41.5], [50.0, 40.0], [100.0, 80.0], [-3.0, 95.0]] {
                    assert_eq!(
                        mode.source_point_scaled(place, elem, img, pt, scale),
                        mode.source_point(place, [elem[0] * scale, elem[1] * scale], img, [pt[0] * scale, pt[1] * scale]),
                        "scale={scale} mode={mode:?} place={place:?} pt={pt:?}",
                    );
                    assert_eq!(
                        mode.source_point_clamped_scaled(place, elem, img, pt, scale),
                        mode.source_point_clamped(place, [elem[0] * scale, elem[1] * scale], img, [pt[0] * scale, pt[1] * scale]),
                        "clamped scale={scale} mode={mode:?} place={place:?} pt={pt:?}",
                    );
                }
            }
        }
    }
}

#[test]
fn round_trip_matches_fit_in_across_all_nine_anchors_and_snap_weights() {
    let aligns = [Align::Start, Align::Center, Align::End];
    for ax in aligns {
        for ay in aligns {
            for unscaled in [false, true] {
                let place = SurfacePlace::anchored(ax, ay).with_unscaled(unscaled);
                for fit_mode in [None, Some(SurfaceFit::Fit), Some(SurfaceFit::Fill), Some(SurfaceFit::Stretch), Some(SurfaceFit::ScaleDown)] {
                    for elem in [[100.0f32, 77.0], [77.3, 100.0], [0.5, 40.0], [40.0, 0.5]] {
                        for img in [(300u32, 100), (100, 300), (41, 29), (200, 200)] {
                            for snap in [0.0f32, 0.5, 1.0, f32::NAN] {
                                let (rect, crop) = placement_px(fit_mode, place, elem, img, 1.0, snap).unwrap();
                                let (iw, ih) = (img.0 as f32, img.1 as f32);
                                for (fx, fy) in [(0.0f32, 0.0f32), (0.25, 0.75), (0.5, 0.5), (1.0, 1.0)] {
                                    let p = [rect[0] + rect[2] * fx, rect[1] + rect[3] * fy];
                                    let want = [
                                        (crop[0] + (crop[2] - crop[0]) * fx) * iw,
                                        (crop[1] + (crop[3] - crop[1]) * fy) * ih,
                                    ];
                                    let got = source_point_for_fit(fit_mode, place, elem, img, p, 1.0, snap, false);
                                    near2(got, want, 1e-3, "round-trip unclamped");
                                    let got_c = source_point_for_fit(fit_mode, place, elem, img, p, 1.0, snap, true);
                                    near2(got_c, want, 1e-3, "round-trip clamped");
                                    let s = got.unwrap();
                                    assert!(s[0] >= 0.0 && s[0] <= iw && s[1] >= 0.0 && s[1] <= ih);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn degenerate_zero_negative_and_non_finite_inputs_return_none_without_panicking() {
    let c = SurfacePlace::CENTRED;
    let modes = [SurfaceFit::Fit, SurfaceFit::Fill, SurfaceFit::Stretch, SurfaceFit::ScaleDown];

    for mode in modes {
        // Zero image dimensions.
        for img in [(0, 0), (0, 10), (10, 0)] {
            assert_eq!(mode.placement(c, [100.0, 100.0], img), None);
            assert_eq!(mode.source_point(c, [100.0, 100.0], img, [50.0, 50.0]), None);
            assert_eq!(mode.source_point_clamped(c, [100.0, 100.0], img, [50.0, 50.0]), None);
        }

        // Zero, negative, NaN, and infinite element sizes.
        for elem in [
            [0.0, 50.0],
            [50.0, 0.0],
            [-10.0, 50.0],
            [50.0, -10.0],
            [f32::NAN, 50.0],
            [50.0, f32::NAN],
            [f32::INFINITY, 50.0],
            [50.0, f32::NEG_INFINITY],
        ] {
            assert_eq!(mode.placement(c, elem, (10, 10)), None);
            assert_eq!(mode.source_point(c, elem, (10, 10), [1.0, 1.0]), None);
            assert_eq!(mode.source_point_clamped(c, elem, (10, 10), [1.0, 1.0]), None);
        }

        // Non-finite pointer coordinates.
        for pt in [
            [f32::NAN, 10.0],
            [10.0, f32::NAN],
            [f32::INFINITY, 10.0],
            [10.0, f32::NEG_INFINITY],
        ] {
            assert_eq!(mode.source_point(c, [100.0, 100.0], (10, 10), pt), None);
            assert_eq!(mode.source_point_clamped(c, [100.0, 100.0], (10, 10), pt), None);
        }

        // Invalid HiDPI scale factors and overflow on multiplication.
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(mode.placement_scaled(c, [100.0, 100.0], (10, 10), scale), None);
            assert_eq!(mode.source_point_scaled(c, [100.0, 100.0], (10, 10), [10.0, 10.0], scale), None);
            assert_eq!(mode.source_point_clamped_scaled(c, [100.0, 100.0], (10, 10), [10.0, 10.0], scale), None);
        }
        assert_eq!(mode.placement_scaled(c, [f32::MAX, 10.0], (10, 10), 2.0), None);
        assert_eq!(mode.source_point_scaled(c, [f32::MAX, 10.0], (10, 10), [1.0, 1.0], 2.0), None);

        // Extreme finite drag under scale > 1 overflows point * scale to +inf/-inf but clamps cleanly.
        assert_eq!(
            mode.source_point_scaled(c, [100.0, 100.0], (10, 10), [f32::MAX, 50.0], 2.0),
            None,
        );
        assert_eq!(
            mode.source_point_clamped_scaled(c, [100.0, 100.0], (10, 10), [f32::MAX, 50.0], 2.0),
            Some([10.0, 5.0]),
        );
        assert_eq!(
            mode.source_point_clamped_scaled(c, [100.0, 100.0], (10, 10), [f32::MIN, 50.0], 2.0),
            Some([0.0, 5.0]),
        );
    }

    // Extreme aspect ratio where Fill's crop span collapses to 0.0 in f32 draws nothing -> None.
    assert_eq!(SurfaceFit::Fill.placement(c, [1.0, 1e38], (100, 100)), None);
    assert_eq!(SurfaceFit::Fill.source_point(c, [1.0, 1e38], (100, 100), [0.5, 0.5]), None);

    // Negative zero at origin normalizes to +0.0.
    let origin = SurfaceFit::Fit.source_point(c, [10.0, 10.0], (10, 10), [-0.0, -0.0]).unwrap();
    assert_eq!(origin[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(origin[1].to_bits(), 0.0f32.to_bits());
}

#[test]
fn fit_in_exact_eliminates_snap_slivers_and_jitter() {
    let whole = [0.0, 0.0, 1.0, 1.0];
    let aligns = [Align::Start, Align::Center, Align::End];

    // Exact #4420 repro: 1920x1080 in 590 x 331.875 snapped to 590 x 331 or 590 x 332.
    for snapped in [[8.0, 118.0, 590.0, 331.0], [8.0, 117.0, 590.0, 332.0]] {
        for ax in aligns {
            for ay in aligns {
                let place = SurfacePlace::anchored(ax, ay);
                assert_eq!(
                    fit_in_exact(Some(SurfaceFit::Fit), place, snapped, [590.0, 331.875], (1920, 1080), 1.0),
                    (snapped, whole),
                    "exact 16:9 must cover {snapped:?} for anchor ({ax:?}, {ay:?})",
                );
            }
        }
    }

    // Snapped width wider than exact_size.round() (e.g. x = 8.4..597.7333 -> 8..598 = 590 vs 589.3333).
    assert_eq!(
        fit_in_exact(
            Some(SurfaceFit::Fit),
            SurfacePlace::CENTRED,
            [8.0, 117.0, 590.0, 332.0],
            [589.3333, 331.5],
            (1920, 1080),
            1.0,
        ),
        ([8.0, 117.0, 590.0, 332.0], whole),
    );

    // Sub-pixel spare (< 1 px) covers the snapped box; exact >= 1 px spare still letterboxes.
    assert_eq!(
        fit_in(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [0.0, 0.0, 100.0, 57.0], (1920, 1080), 1.0),
        ([0.0, 0.0, 100.0, 57.0], whole),
    );
    assert_eq!(
        fit_in(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [0.0, 0.0, 200.0, 112.0], (1920, 1080), 1.0),
        ([0.0, 0.0, 200.0, 112.0], whole),
    );
    assert_eq!(
        fit_in(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [0.0, 0.0, 100.0, 100.0], (100, 99), 1.0),
        ([0.0, 1.0, 100.0, 99.0], whole),
    );
    // f64 cross-product avoids f32 rounding drift turning an exact 1 px bar (28x21 in 4x4) into < 1 px.
    assert_eq!(
        fit_in(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [0.0, 0.0, 4.0, 4.0], (28, 21), 1.0),
        ([0.0, 1.0, 4.0, 3.0], whole),
    );
    assert_eq!(
        fit_in_exact(
            Some(SurfaceFit::Fit),
            SurfacePlace::CENTRED,
            [0.0, 0.0, 591.0, 331.0],
            [591.0, 331.875],
            (1920, 1080),
            1.0,
        ),
        ([1.0, 0.0, 590.0, 331.0], whole),
    );

    // Sweep aspect ratios (incl. ultrawide/tall/odd primes), fractional DPI scales, odd logical widths,
    // and fractional positions using the runtime's 1/64 px quantized exact edges and half-up snapping.
    let q64 = |v: f32| (v * 64.0).round() / 64.0;
    let snap_edge = |v: f32| (q64(v) + 0.5).floor();
    for (iw, ih) in [
        (1920u32, 1080u32),
        (1080, 1920),
        (2560, 1080),
        (2000, 200),
        (200, 2000),
        (317, 113),
        (1919, 1079),
    ] {
        for scale in [1.0f32, 1.25, 1.333_333_4, 1.5, 1.75, 2.0, 2.25, 3.0] {
            for wl in [17.0f32, 33.0, 55.5, 99.0, 101.3, 333.33, 590.0, 591.0, 777.125] {
                let hl = wl * (ih as f32) / (iw as f32);
                for step in 0..10 {
                    let ox = step as f32 * 0.11;
                    let oy = ((step * 3 + 2) % 10) as f32 * 0.11;
                    let (ex0, ey0) = (q64(ox * scale), q64(oy * scale));
                    let (ex1, ey1) = (q64((ox + wl) * scale), q64((oy + hl) * scale));
                    let (sx0, sy0) = (snap_edge(ex0), snap_edge(ey0));
                    let (sx1, sy1) = (snap_edge(ex1), snap_edge(ey1));
                    let (sw, sh) = (sx1 - sx0, sy1 - sy0);
                    if sw <= 0.0 || sh <= 0.0 {
                        continue;
                    }
                    let snapped = [sx0, sy0, sw, sh];
                    let (got, crop) = fit_in_exact(
                        Some(SurfaceFit::Fit),
                        SurfacePlace::CENTRED,
                        snapped,
                        [ex1 - ex0, ey1 - ey0],
                        (iw, ih),
                        1.0,
                    );
                    assert_eq!(
                        (got, crop),
                        (snapped, whole),
                        "sliver for ({iw}x{ih}) scale={scale} wl={wl} step={step}: snapped={snapped:?} got={got:?}",
                    );
                }
            }
        }
    }

    // Genuinely letterboxed 16:9 image in a 4:3 box panning horizontally: snapped w alternates
    // between 589 and 590, yet the constraining width stays covered and letterboxed height stays locked.
    let exact_4_3 = [589.4, 442.05];
    let (r_narrow, _) = fit_in_exact(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [10.0, 20.0, 589.0, 442.0], exact_4_3, (1920, 1080), 1.0);
    let (r_wide, _) = fit_in_exact(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [10.0, 20.0, 590.0, 442.0], exact_4_3, (1920, 1080), 1.0);
    assert_eq!(r_narrow[2], 589.0);
    assert_eq!(r_wide[2], 590.0);
    assert_eq!(r_narrow[3], 332.0);
    assert_eq!(r_wide[3], 332.0);
    assert_eq!(r_narrow[1], r_wide[1]);

    // Gliding resize (fractional h -> u == 0) keeps exact-aspect image filling the gliding box,
    // while unsnapped snap_weight == 0 preserves continuous sub-pixel letterboxing.
    let (gliding, _) = fit_in_exact(
        Some(SurfaceFit::Fit),
        SurfacePlace::CENTRED,
        [8.0, 117.8, 590.0, 331.4],
        [590.0, 331.875],
        (1920, 1080),
        1.0,
    );
    assert_eq!(gliding, [8.0, 117.8, 590.0, 331.4]);
    let (unsnapped, _) = fit_in(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [0.0, 0.0, 50.0, 50.0], (100, 99), 0.0);
    assert!((unsnapped[3] - 49.5).abs() < 1e-5, "snap_weight=0 must stay continuous: {unsnapped:?}");

    // Degenerate exact_size safely falls back to rect's dimensions.
    for bad in [[0.0, 40.0], [40.0, 0.0], [-5.0, 40.0], [f32::NAN, 40.0], [f32::INFINITY, 40.0]] {
        assert_eq!(
            fit_in_exact(Some(SurfaceFit::Fit), SurfacePlace::CENTRED, [10.0, 20.0, 40.0, 40.0], bad, (80, 20), 1.0),
            ([10.0, 35.0, 40.0, 10.0], whole),
        );
    }
}

#[test]
fn image_rect_guards_zero_source_non_positive_non_finite_and_overflow() {
    let places = [
        SurfacePlace::CENTRED,
        SurfacePlace::anchored(Align::Start, Align::Start),
        SurfacePlace::anchored(Align::End, Align::End),
        SurfacePlace::CENTRED.with_unscaled(true),
        SurfacePlace::anchored(Align::Start, Align::Start).with_unscaled(true),
    ];
    let fits = [SurfaceFit::Fit, SurfaceFit::Fill, SurfaceFit::Stretch, SurfaceFit::ScaleDown];

    // Zero source dimensions never divide by zero or return NaN/±inf.
    let node = [12.0, 34.0, 100.0, 80.0];
    for source in [[0, 100], [100, 0], [0, 0]] {
        for fit in fits {
            for place in places {
                let r = image_rect(node, source, fit, place);
                assert_eq!(r, [12.0, 34.0, 0.0, 0.0], "source={source:?} fit={fit:?} place={place:?}");
            }
        }
    }

    // Non-positive or non-finite node extents return an empty rect at the node's origin.
    for bad_node in [
        [12.0, 34.0, 0.0, 80.0],
        [12.0, 34.0, 100.0, 0.0],
        [12.0, 34.0, -50.0, 80.0],
        [12.0, 34.0, 100.0, -50.0],
        [12.0, 34.0, f32::NAN, 80.0],
        [12.0, 34.0, 100.0, f32::NAN],
        [12.0, 34.0, f32::INFINITY, 80.0],
        [12.0, 34.0, 100.0, f32::NEG_INFINITY],
    ] {
        for fit in fits {
            for place in places {
                let r = image_rect(bad_node, [100, 50], fit, place);
                assert_eq!(r, [12.0, 34.0, 0.0, 0.0], "node={bad_node:?} fit={fit:?} place={place:?}");
            }
        }
    }

    // Non-finite node origin returns an all-zero finite rect.
    for bad_origin in [
        [f32::NAN, 34.0, 100.0, 80.0],
        [12.0, f32::INFINITY, 100.0, 80.0],
        [f32::NEG_INFINITY, f32::NAN, 100.0, 80.0],
    ] {
        for fit in fits {
            for place in places {
                let r = image_rect(bad_origin, [100, 50], fit, place);
                assert_eq!(r, [0.0, 0.0, 0.0, 0.0], "origin={bad_origin:?} fit={fit:?} place={place:?}");
            }
        }
    }

    // Extreme aspect ratio where Fill scaling overflows f32 stays finite and empty.
    for place in [SurfacePlace::CENTRED, SurfacePlace::anchored(Align::Start, Align::Start)] {
        let r = image_rect([12.0, 34.0, 1e38, 1.0], [1, 100], SurfaceFit::Fill, place);
        assert_eq!(r, [12.0, 34.0, 0.0, 0.0], "overflow Fill place={place:?}");
    }

    // Valid defaults are unchanged.
    assert_eq!(
        image_rect([0.0, 0.0, 120.0, 50.0], [100, 50], SurfaceFit::Fit, SurfacePlace::CENTRED),
        [10.0, 0.0, 100.0, 50.0],
    );
    assert_eq!(
        image_rect([7.0, 9.0, 120.0, 50.0], [300, 100], SurfaceFit::Stretch, SurfacePlace::CENTRED),
        [7.0, 9.0, 120.0, 50.0],
    );
    assert_eq!(
        image_rect([0.2, 0.4, 120.0, 50.0], [100, 50], SurfaceFit::Fit, SurfacePlace::CENTRED.with_unscaled(true)),
        [10.0, 0.0, 100.0, 50.0],
    );
}

#[test]
fn unit_scale_odd_overflow_snaps_crop_to_whole_texels() {
    let whole = |v: f32| (v - v.round()).abs() < 1e-3;
    let unscaled = SurfacePlace::CENTRED.with_unscaled(true);

    // Centred 160x96 at 1:1 in 41x41 overflows by 119 and 55 texels (odd on both axes).
    let (rect, crop_rest) = fit_in(Some(SurfaceFit::Fit), unscaled, [0.0, 0.0, 41.0, 41.0], (160, 96), 1.0);
    assert_eq!(rect, [0.0, 0.0, 41.0, 41.0]);
    near2(Some([crop_rest[0] * 160.0, crop_rest[1] * 96.0]), [60.0, 28.0], 1e-3, "unscaled rest start");
    near2(Some([crop_rest[2] * 160.0, crop_rest[3] * 96.0]), [101.0, 69.0], 1e-3, "unscaled rest end");

    // Moving / unsnapped (`snap_weight == 0`) keeps the exact half-texel start; intermediate weight blends.
    let (_, crop_move) = fit_in(Some(SurfaceFit::Fit), unscaled, [0.0, 0.0, 41.0, 41.0], (160, 96), 0.0);
    near2(Some([crop_move[0] * 160.0, crop_move[1] * 96.0]), [59.5, 27.5], 1e-3, "unscaled moving start");
    let (_, crop_mid) = fit_in(Some(SurfaceFit::Fit), unscaled, [0.0, 0.0, 41.0, 41.0], (160, 96), 0.5);
    near2(Some([crop_mid[0] * 160.0, crop_mid[1] * 96.0]), [59.75, 27.75], 1e-3, "unscaled mid-blend start");
    near2(Some([(crop_mid[2] - crop_mid[0]) * 160.0, (crop_mid[3] - crop_mid[1]) * 96.0]), [41.0, 41.0], 1e-3, "unscaled mid-blend span");

    // `SurfaceFit::Fill` at unit scale snaps the overflowing axis on both orientations and stays exact at u=0.
    let (_, fill_x) = fit_in(Some(SurfaceFit::Fill), SurfacePlace::CENTRED, [0.0, 0.0, 41.0, 96.0], (160, 96), 1.0);
    near2(Some([fill_x[0] * 160.0, fill_x[1] * 96.0]), [60.0, 0.0], 1e-3, "fill 1:1 x-overflow");
    near2(Some([fill_x[2] * 160.0, fill_x[3] * 96.0]), [101.0, 96.0], 1e-3, "fill 1:1 x-overflow end");
    let (_, fill_y) = fit_in(Some(SurfaceFit::Fill), SurfacePlace::CENTRED, [0.0, 0.0, 160.0, 41.0], (160, 96), 1.0);
    near2(Some([fill_y[0] * 160.0, fill_y[1] * 96.0]), [0.0, 28.0], 1e-3, "fill 1:1 y-overflow");
    near2(Some([fill_y[2] * 160.0, fill_y[3] * 96.0]), [160.0, 69.0], 1e-3, "fill 1:1 y-overflow end");
    let (_, fill_x_move) = fit_in(Some(SurfaceFit::Fill), SurfacePlace::CENTRED, [0.0, 0.0, 41.0, 96.0], (160, 96), 0.0);
    near2(Some([fill_x_move[0] * 160.0, fill_x_move[1] * 96.0]), [59.5, 0.0], 1e-3, "fill 1:1 moving");

    // Odd/even overflows on each axis and anchor stay whole-texel aligned, span-preserving, and in [0, 1].
    for (w, h) in [(41.0, 41.0), (41.0, 40.0), (40.0, 41.0), (40.0, 40.0), (159.0, 95.0), (160.0, 95.0)] {
        for ax in [Align::Start, Align::Center, Align::End] {
            for ay in [Align::Start, Align::Center, Align::End] {
                let place = SurfacePlace::anchored(ax, ay).with_unscaled(true);
                let (r, [x0, y0, x1, y1]) = fit_in(Some(SurfaceFit::Fit), place, [3.0, 5.0, w, h], (160, 96), 1.0);
                assert_eq!(r, [3.0, 5.0, w, h]);
                assert!(whole(x0 * 160.0) && whole(y0 * 96.0), "{w}x{h} ({ax:?},{ay:?}): [{x0}, {y0}]");
                assert!(((x1 - x0) * 160.0 - w).abs() < 1e-3 && ((y1 - y0) * 96.0 - h).abs() < 1e-3);
                assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= 1.0 && y1 <= 1.0, "{w}x{h} ({ax:?},{ay:?}): [{x1}, {y1}]");
            }
        }
    }

    // Near-integer box widths within `fit_in_exact`'s `1/512` snap window must stay clamped within [0, 1].
    for w in [159.001_f32, 159.999, 158.999] {
        for align in [Align::Start, Align::Center, Align::End] {
            let place = SurfacePlace::anchored(align, Align::Center).with_unscaled(true);
            let (_, [x0, y0, x1, y1]) = fit_in(Some(SurfaceFit::Fit), place, [0.0, 0.0, w, 96.0], (160, 96), 1.0);
            assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= 1.0 && y1 <= 1.0, "w={w} {align:?}: [{x0}, {x1}]");
            assert!(whole(x0 * 160.0), "w={w} {align:?}: x0={x0}");
        }
    }

    // Consistent side for the odd texel across sizes (including odd sizes where f32 `(1 - span) * 0.5 * n` drifts below .5).
    for texels in [96_u32, 97, 160, 1000, 1921, 3999, 4000] {
        for shown in 1..=texels.min(1200) {
            let ([.., w, _], [x0, _, x1, _]) = fit_in(Some(SurfaceFit::Fit), unscaled, [0.0, 0.0, shown as f32, 10.0], (texels, 10), 1.0);
            let want = (texels - shown).div_ceil(2) as f32;
            let (start, end) = (x0 * texels as f32, x1 * texels as f32);
            assert!(w == shown as f32 && (start - want).abs() < 1e-2, "{shown}/{texels}: got {start}, want {want}");
            assert!((end - want - shown as f32).abs() < 1e-2 && x1 <= 1.0, "{shown}/{texels}: end {end}, x1={x1}");
        }
    }

    // Scaled `SurfaceFit::Fill` crops must remain exact and fractional (defaults that must not move).
    let (r2x, c2x) = fit_in(Some(SurfaceFit::Fill), SurfacePlace::CENTRED, [0.0, 0.0, 41.0, 192.0], (160, 96), 1.0);
    assert_eq!((r2x, c2x[1], c2x[3]), ([0.0, 0.0, 41.0, 192.0], 0.0, 1.0));
    near2(Some([c2x[0] * 160.0, c2x[2] * 160.0]), [69.75, 90.25], 1e-3, "2x fill stays exact");

    let (_, c_near_1x) = fit_in(Some(SurfaceFit::Fill), SurfacePlace::CENTRED, [0.0, 0.0, 41.0, 97.0], (160, 96), 1.0);
    let want_near = (160.0 - 41.0 * 96.0 / 97.0) * 0.5;
    assert!((c_near_1x[0] * 160.0 - want_near).abs() < 1e-3, "97/96 fill stays exact: {} vs {want_near}", c_near_1x[0] * 160.0);

    // Public `placement` and `source_point` stay aligned with the snapped 1:1 crop.
    near2(SurfaceFit::Fill.source_point(SurfacePlace::CENTRED, [41.0, 96.0], (160, 96), [0.0, 0.0]), [60.0, 0.0], 1e-3, "source_point fill 1:1");
    near2(SurfaceFit::Fit.source_point(unscaled, [41.0, 41.0], (160, 96), [0.0, 0.0]), [60.0, 28.0], 1e-3, "source_point unscaled");
}

#[test]
fn scale_down_keeps_small_images_unit_scale_and_shrinks_large_ones() {
    let whole = [0.0, 0.0, 1.0, 1.0];
    let c = SurfacePlace::CENTRED;
    let size = (96, 64);

    // Smaller than the box (and exact match) stays 1:1 in device pixels with anchor snapping.
    assert_eq!(
        SurfaceFit::ScaleDown.placement(c, [200.0, 120.0], size),
        Some(([52.0, 28.0, 96.0, 64.0], whole)),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.placement(c, [96.0, 64.0], size),
        Some(([0.0, 0.0, 96.0, 64.0], whole)),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.placement(c, [100.0, 100.0], (51, 31)),
        Some(([25.0, 35.0, 51.0, 31.0], whole)),
    );
    let start_end = SurfacePlace::anchored(Align::Start, Align::End);
    assert_eq!(
        SurfaceFit::ScaleDown.placement(start_end, [200.0, 120.0], size),
        Some(([0.0, 56.0, 96.0, 64.0], whole)),
    );

    // Larger than the box on either or both axes scales down identically to `Fit`.
    for [bw, bh] in [[72.0, 40.0], [40.0, 72.0], [95.0, 300.0], [300.0, 63.0]] {
        let rect = [0.0, 0.0, bw, bh];
        for snap in [0.0, 1.0] {
            assert_eq!(
                fit_in(Some(SurfaceFit::ScaleDown), c, rect, size, snap),
                fit_in(Some(SurfaceFit::Fit), c, rect, size, snap),
                "box=[{bw}, {bh}] snap={snap}",
            );
        }
    }

    // 1x source_point mapping (inside, outside in margin, and clamped).
    assert_eq!(SurfaceFit::ScaleDown.source_point(c, [200.0, 120.0], size, [52.0, 28.0]), Some([0.0, 0.0]));
    assert_eq!(SurfaceFit::ScaleDown.source_point(c, [200.0, 120.0], size, [52.5, 28.5]), Some([0.5, 0.5]));
    assert_eq!(SurfaceFit::ScaleDown.source_point(c, [200.0, 120.0], size, [148.0, 92.0]), Some([96.0, 64.0]));
    assert_eq!(SurfaceFit::ScaleDown.source_point(c, [200.0, 120.0], size, [51.5, 28.5]), None);
    assert_eq!(SurfaceFit::ScaleDown.source_point_clamped(c, [200.0, 120.0], size, [0.0, 120.0]), Some([0.0, 64.0]));

    // 1x vs 2x HiDPI: 96x64 in 80x60 pt shrinks at 1x, but fits at 1:1 device px (48x32 pt) at 2x
    // because 80x60 pt is 160x120 device px.
    assert_eq!(
        SurfaceFit::ScaleDown.placement_scaled(c, [80.0, 60.0], size, 1.0),
        SurfaceFit::Fit.placement_scaled(c, [80.0, 60.0], size, 1.0),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.placement_scaled(c, [80.0, 60.0], size, 2.0),
        Some(([16.0, 14.0, 48.0, 32.0], whole)),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.source_point_scaled(c, [80.0, 60.0], size, [16.0, 14.0], 2.0),
        Some([0.0, 0.0]),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.source_point_scaled(c, [80.0, 60.0], size, [40.0, 30.0], 2.0),
        Some([48.0, 32.0]),
    );
    assert_eq!(
        SurfaceFit::ScaleDown.source_point_scaled(c, [80.0, 60.0], size, [15.5, 30.0], 2.0),
        None,
    );
    assert_eq!(
        SurfaceFit::ScaleDown.source_point_clamped_scaled(c, [80.0, 60.0], size, [80.0, 0.0], 2.0),
        Some([96.0, 0.0]),
    );

    // Native surface `image_rect` also caps at 1:1 (rounding the origin at unit scale) and shrinks
    // like `Fit` when oversized.
    assert_eq!(image_rect([0.0, 0.0, 200.0, 120.0], [96, 64], SurfaceFit::ScaleDown, c), [52.0, 28.0, 96.0, 64.0]);
    assert_eq!(image_rect([0.2, 0.4, 200.0, 120.0], [96, 64], SurfaceFit::ScaleDown, c), [52.0, 28.0, 96.0, 64.0]);
    assert_eq!(
        image_rect([0.0, 0.0, 48.0, 120.0], [96, 64], SurfaceFit::ScaleDown, c),
        image_rect([0.0, 0.0, 48.0, 120.0], [96, 64], SurfaceFit::Fit, c),
    );
}