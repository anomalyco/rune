use rune::{Key, KeyEvent, MagnifyEvent, Mods, Tx, WheelEvent};

use super::ImageZoom;

#[test]
fn image_zoom_public_engine_methods_cover_measure_zoom_actual_size_pan_and_clamping() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);

    // Before first measure: safe defaults, no zoom room yet.
    assert_eq!(z.scale(), 1.0);
    assert_eq!(z.min_scale(), 1.0);
    assert_eq!(z.max_scale(), 1.0);
    assert!(!z.can_zoom_in());
    assert!(!z.can_zoom_out());
    assert_eq!(z.measured_size(), None);
    assert_eq!(z.offset(), [0.0, 0.0]);
    assert_eq!(z.pan_live().get(), [0.0, 0.0]);

    // Measure 1600x1200 into an 800x600 window with 56pt top/bottom bands.
    let (body, fitted) = z.measure([800.0, 600.0], [1600.0, 1200.0], 56.0);
    assert_eq!(body, [24.0, 56.0, 752.0, 488.0]);
    let expected_k = ((752.0f32 - 24.0) / 1600.0).min((488.0 - 24.0) / 1200.0);
    assert!((fitted[0] - 1600.0 * expected_k).abs() < 1e-3);
    assert!((fitted[1] - 1200.0 * expected_k).abs() < 1e-3);
    assert!(z.can_zoom_in() && !z.can_zoom_out());

    let base = z.image_base_rect(body, fitted);
    assert!((base[0] - (body[2] - fitted[0]) / 2.0).abs() < 1e-3);
    assert!((base[1] - (body[3] - fitted[1]) / 2.0).abs() < 1e-3);
    assert!((base[2] - fitted[0]).abs() < 1e-3 && (base[3] - fitted[1]).abs() < 1e-3);

    // Hit-testing distinguishes image centre from outer backdrop corners.
    assert!(z.hits_image([body[2] / 2.0, body[3] / 2.0]));
    assert!(!z.hits_image([0.0, 0.0]));

    // 1:1 natural pixel zoom (actual_size) sets level to 100%.
    z.actual_size(&mut tx);
    assert_eq!(z.level(), 100);
    assert!(z.zoomed() && z.can_zoom_in() && z.can_zoom_out());

    // Pan clamping keeps offset inside viewport overflow and syncs pan_live().
    z.pan_by([10_000.0, -10_000.0], &mut tx);
    let lim_x = ((fitted[0] * z.scale() - body[2]) / 2.0).max(0.0);
    let lim_y = ((fitted[1] * z.scale() - body[3]) / 2.0).max(0.0);
    let off = z.offset();
    assert!((off[0] - lim_x).abs() < 1e-2 && (off[1] + lim_y).abs() < 1e-2, "clamped off: {off:?}");
    assert_eq!(z.pan_live().get(), off);

    // Non-finite pan deltas are ignored.
    z.pan_by([f32::NAN, 10.0], &mut tx);
    z.pan_by([10.0, f32::NEG_INFINITY], &mut tx);
    assert_eq!(z.offset(), off);

    // zoom_at clamps both upper and lower bounds cleanly.
    z.zoom_at(10_000.0, [body[2] / 2.0, body[3] / 2.0], &mut tx);
    assert!((z.scale() - z.max_scale()).abs() < 1e-4);
    assert!(!z.can_zoom_in() && z.can_zoom_out());

    z.zoom_at(0.1, [body[2] / 2.0, body[3] / 2.0], &mut tx);
    assert_eq!(z.scale(), 1.0);
    assert!(z.can_zoom_in() && !z.can_zoom_out());
    assert_eq!(z.offset(), [0.0, 0.0]);

    // Non-finite zoom_at inputs are ignored.
    z.zoom_at(f32::NAN, [body[2] / 2.0, body[3] / 2.0], &mut tx);
    z.zoom_at(2.0, [f32::NAN, body[3] / 2.0], &mut tx);
    assert_eq!(z.scale(), 1.0);

    // Zooming about an off-centre point shifts pan to pin that point and syncs pan_live().
    z.zoom_at(3.0, [body[2] / 2.0 + 80.0, body[3] / 2.0 - 40.0], &mut tx);
    assert!((z.scale() - 3.0).abs() < 1e-4);
    assert!(z.offset()[0] < 0.0 && z.offset()[1] > 0.0, "off-centre zoom should shift pan: {:?}", z.offset());
    assert_eq!(z.pan_live().get(), z.offset());

    // Fit restores 1.0 and zeroes pan + pan_live().
    z.fit(&mut tx);
    assert_eq!(z.scale(), 1.0);
    assert_eq!(z.offset(), [0.0, 0.0]);
    assert_eq!(z.pan_live().get(), [0.0, 0.0]);
}

#[test]
fn image_zoom_public_key_wheel_and_magnify_drive_custom_chrome() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);
    let (body, _) = z.measure([800.0, 600.0], [1600.0, 1200.0], 56.0);
    let (cx, cy) = (body[2] / 2.0, body[3] / 2.0);
    let cmd = Mods { cmd: true, ..Mods::default() };

    // Cmd + '=' zooms in; first Escape fits; second Escape signals close (Some(true)).
    assert_eq!(z.key(&KeyEvent { key: Key::Command('='), mods: cmd }, &mut tx), Some(false));
    assert!(z.zoomed());
    assert_eq!(z.key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx), Some(false));
    assert!(!z.zoomed());
    assert_eq!(z.key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx), Some(true));

    // Magnify zooms in and wheel pans while zoomed.
    assert!(z.magnify(MagnifyEvent::new(0.5).at(cx, cy), &mut tx));
    assert!(z.zoomed());
    assert!(z.wheel(WheelEvent::new(25.0, -15.0).at(cx, cy), &mut tx));
    assert_eq!(z.pan_live().get(), z.offset());
}

#[test]
fn image_zoom_observe_layout_ignores_jitter_and_reset_preserves_auto_size() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);

    z.observe_layout([0.0, 0.0, 0.0, 400.0], &mut tx);
    assert_eq!(z.measured_size(), None);

    z.observe_layout([10.0, 20.0, 640.0, 480.0], &mut tx);
    assert_eq!(z.measured_size(), Some([640.0, 480.0]));

    // Moving x/y or <= 0.5pt size jitter keeps measured_size unchanged.
    z.observe_layout([50.0, 90.0, 640.3, 479.8], &mut tx);
    assert_eq!(z.measured_size(), Some([640.0, 480.0]));

    // Real resize updates measured_size.
    z.observe_layout([50.0, 90.0, 720.0, 500.0], &mut tx);
    assert_eq!(z.measured_size(), Some([720.0, 500.0]));

    // reset() returns zoom to fit while preserving measured_size for in-place build_auto reuse.
    z.measure([720.0, 500.0], [1600.0, 1200.0], 56.0);
    z.zoom_in(&mut tx);
    assert!(z.zoomed());
    z.reset();
    assert!(!z.zoomed());
    assert_eq!(z.scale(), 1.0);
    assert_eq!(z.measured_size(), Some([720.0, 500.0]));
}

#[test]
fn image_zoom_measure_clamps_scale_and_pan_when_viewport_enlarges() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);

    // 2000x2000 in 140x124 (side = 8pt => body = 124x124, minus 2*12pt PAD = 100x100) => 5% fit.
    let (small_body, _) = z.measure([140.0, 124.0], [2000.0, 2000.0], 0.0);
    z.zoom_at(20.0, [small_body[2] / 2.0, small_body[3] / 2.0], &mut tx);
    assert!((z.scale() - 20.0).abs() < 1e-4, "expected 20x at 5% fit, got {}", z.scale());

    // Enlarge to 100% fit (2200x2200 => max_scale drops from 160x to 8x) => scale clamps to 8x.
    z.measure([2200.0, 2200.0], [2000.0, 2000.0], 0.0);
    assert!((z.max_scale() - 8.0).abs() < 1e-5);
    assert!((z.scale() - 8.0).abs() < 1e-5, "scale must clamp to 8x at 100% fit, got {}", z.scale());
    assert!(!z.can_zoom_in() && z.can_zoom_out());
    assert_eq!(z.pan_live().get(), z.offset());

    // Spring target was clamped too: one zoom_out immediately steps below 8x.
    z.zoom_out(&mut tx);
    assert!(z.scale() < 8.0 - 1.0, "zoom_out after clamp must step down from 8x, got {}", z.scale());

    // Verify pan also re-clamps when max-zoomed at 5% fit and enlarged to 100% fit.
    let (small_body, _) = z.measure([140.0, 124.0], [2000.0, 2000.0], 0.0);
    z.zoom_at(1000.0, [small_body[2] / 2.0, small_body[3] / 2.0], &mut tx);
    z.pan_by([10_000.0, -10_000.0], &mut tx);
    assert!(z.offset()[0] > 7900.0 && z.offset()[1] < -7900.0);

    let (large_body, large_fitted) = z.measure([2200.0, 2200.0], [2000.0, 2000.0], 0.0);
    assert!((z.scale() - 8.0).abs() < 1e-5);
    let lim_x = ((large_fitted[0] * 8.0 - large_body[2]) / 2.0).max(0.0);
    let lim_y = ((large_fitted[1] * 8.0 - large_body[3]) / 2.0).max(0.0);
    let off = z.offset();
    assert!((off[0] - lim_x).abs() < 1e-2 && (off[1] + lim_y).abs() < 1e-2, "re-clamped off: {off:?}");
    assert_eq!(z.pan_live().get(), off);
}

#[test]
fn image_zoom_wheel_and_magnify_ignore_non_finite_deltas_and_coords() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);
    let (body, _) = z.measure([800.0, 600.0], [1600.0, 1200.0], 56.0);
    let (cx, cy) = (body[2] / 2.0, body[3] / 2.0);
    z.zoom_at(2.0, [cx, cy], &mut tx);
    z.pan_by([30.0, -20.0], &mut tx);
    let saved_scale = z.scale();
    let saved_off = z.offset();
    let cmd = Mods { cmd: true, ..Mods::default() };

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // Plain wheel pan ignores non-finite deltas.
        assert!(z.wheel(WheelEvent::new(bad, 10.0).at(cx, cy), &mut tx));
        assert!(z.wheel(WheelEvent::new(10.0, bad).at(cx, cy), &mut tx));
        // Pinch wheel ignores non-finite deltas and pointer coordinates.
        assert!(z.wheel(WheelEvent::new(0.0, bad).at(cx, cy).mods(cmd), &mut tx));
        assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(bad, cy).mods(cmd), &mut tx));
        assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(cx, bad).mods(cmd), &mut tx));
        // Magnify (trackpad and wheel-synthesised) ignores non-finite deltas and coords.
        assert!(z.magnify(MagnifyEvent::new(bad).at(cx, cy), &mut tx));
        assert!(z.magnify(MagnifyEvent::new(bad).at(cx, cy).wheel(true), &mut tx));
        assert!(z.magnify(MagnifyEvent::new(0.2).at(bad, cy), &mut tx));
        assert!(z.magnify(MagnifyEvent::new(0.2).at(cx, bad), &mut tx));

        assert_eq!(z.scale(), saved_scale);
        assert_eq!(z.offset(), saved_off);
        assert_eq!(z.pan_live().get(), saved_off);
        assert!(z.scale().is_finite() && z.offset().iter().all(|v| v.is_finite()));
    }
}

#[test]
fn image_zoom_actual_size_and_level_agree_for_tiny_positive_fit_ratio() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);

    // 1e10 x 1e10 in 800x600 => fit_ratio < f32::EPSILON.
    z.measure([800.0, 600.0], [1.0e10, 1.0e10], 56.0);
    z.actual_size(&mut tx);
    assert!(z.scale().is_finite() && z.scale() <= z.max_scale());
    assert_eq!(z.level(), 100);
}

#[test]
fn image_zoom_measure_in_asymmetric_inset_centres_fit_and_pans_edge_to_edge() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);

    // 600x500 pane with asymmetric fit inset [top=12, right=16, bottom=80, left=40].
    // Available fit rect: x in [40, 584] (w=544, cx=312), y in [12, 420] (h=408, cy=216).
    let pane = [600.0, 500.0];
    let inset = [12.0, 16.0, 80.0, 40.0];
    let (body, fitted) = z.measure_in(pane, inset, [1600.0, 1200.0]);
    assert_eq!(body, [0.0, 0.0, 600.0, 500.0]);
    assert!((fitted[0] - 544.0).abs() < 1e-3 && (fitted[1] - 408.0).abs() < 1e-3, "fitted: {fitted:?}");

    let base = z.image_base_rect(body, fitted);
    let off = z.offset();
    // fit_bias = [(40 - 16)/2, (12 - 80)/2] = [12, -34].
    assert!((off[0] - 12.0).abs() < 1e-3 && (off[1] - (-34.0)).abs() < 1e-3, "fit offset: {off:?}");
    let drawn = [base[0] + off[0], base[1] + off[1], base[2], base[3]];
    assert!((drawn[0] - 40.0).abs() < 1e-3 && (drawn[1] - 12.0).abs() < 1e-3, "drawn: {drawn:?}");
    assert!((drawn[0] + drawn[2] - 584.0).abs() < 1e-3 && (drawn[1] + drawn[3] - 420.0).abs() < 1e-3);
    assert_eq!(z.pan_live().get(), off);

    // hits_image tracks the biased fitted rect (hits biased top-left, misses bottom 80pt inset).
    assert!(z.hits_image([45.0, 18.0]));
    assert!(!z.hits_image([300.0, 460.0]));

    // Sweeping scale smoothly from fit (1.0) past the viewport boundary has no jump and never clips
    // before overflowing.
    let mut prev_y = z.offset()[1];
    for step in 1..=30 {
        let s = 1.0 + step as f32 * 0.02;
        z.zoom_at(s, [300.0, 250.0], &mut tx);
        let cur_y = z.offset()[1];
        assert!(
            (cur_y - prev_y).abs() < 10.0,
            "offset jumped at scale {s}: {prev_y} -> {cur_y}",
        );
        let h = fitted[1] * s;
        if h <= pane[1] {
            let top = (pane[1] - h) / 2.0 + cur_y;
            let bot = top + h;
            assert!(top >= -1e-3 && bot <= pane[1] + 1e-3, "clipped while fitting at scale {s}: [{top}, {bot}]");
        }
        prev_y = cur_y;
    }

    // Zoomed past pane: pans edge-to-edge (0..600, 0..500), ignoring the fit-only inset.
    z.zoom_at(3.0, [300.0, 250.0], &mut tx);
    let (zw, zh) = (fitted[0] * 3.0, fitted[1] * 3.0);
    z.pan_by([10_000.0, 10_000.0], &mut tx);
    let base_z = z.image_base_rect(body, fitted);
    let off_tl = z.offset();
    assert!((base_z[0] + off_tl[0]).abs() < 1e-2 && (base_z[1] + off_tl[1]).abs() < 1e-2);
    z.pan_by([-20_000.0, -20_000.0], &mut tx);
    let off_br = z.offset();
    assert!((base_z[0] + off_br[0] + zw - pane[0]).abs() < 1e-2);
    assert!((base_z[1] + off_br[1] + zh - pane[1]).abs() < 1e-2);

    // Gliding back to fit (reduced_motion = false) settles smoothly at asymmetric fit_bias.
    z.set_reduced_motion(false);
    z.fit(&mut tx);
    assert!(z.gliding());
    let mut t = 0.0;
    while z.gliding() && t < 5.0 {
        t += 1.0 / 60.0;
        z.poll(t, &mut tx);
    }
    assert!(!z.gliding());
    assert!((z.scale() - 1.0).abs() < 1e-3);
    assert!((z.offset()[0] - 12.0).abs() < 1e-2 && (z.offset()[1] - (-34.0)).abs() < 1e-2);

    // Non-finite and negative sides clamp cleanly to 0.0 without NaN.
    let (safe_body, safe_fit) = z.measure_in(
        [f32::NAN, -10.0],
        [-5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
        [0.0, f32::NAN],
    );
    assert_eq!(safe_body, [0.0, 0.0, 1.0, 1.0]);
    assert!(safe_fit[0].is_finite() && safe_fit[1].is_finite());
    assert!(z.offset().iter().all(|v| v.is_finite()));
}

#[test]
fn image_zoom_pane_key_consumes_escape_only_when_zoomed() {
    let mut z = ImageZoom::new();
    let mut tx = Tx::default();
    z.set_reduced_motion(true);
    z.measure_in([600.0, 400.0], [12.0; 4], [1600.0, 1200.0]);
    let cmd = Mods { cmd: true, ..Mods::default() };

    // At fit: Escape is NOT consumed so enclosing dialogs/popovers still receive it.
    assert!(!z.pane_key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx));
    assert!(!z.pane_key(&KeyEvent { key: Key::Right, mods: Mods::default() }, &mut tx));

    // Cmd+= zooms in and consumes; Escape while zoomed consumes and fits back; next Escape passes.
    assert!(z.pane_key(&KeyEvent { key: Key::Command('='), mods: cmd }, &mut tx));
    assert!(z.zoomed() && z.owns_escape());
    assert!(z.pane_key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx));
    assert!(!z.zoomed() && !z.owns_escape());
    assert!(!z.pane_key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx));

    // Cmd+-, Cmd+0, and bare '0' are consumed cleanly.
    assert!(z.pane_key(&KeyEvent { key: Key::Command('+'), mods: cmd }, &mut tx));
    assert!(z.pane_key(&KeyEvent { key: Key::Command('-'), mods: cmd }, &mut tx));
    assert!(z.pane_key(&KeyEvent { key: Key::Command('+'), mods: cmd }, &mut tx));
    assert!(z.pane_key(&KeyEvent { key: Key::Text("0".into()), mods: Mods::default() }, &mut tx));
    assert!(!z.zoomed());
}
