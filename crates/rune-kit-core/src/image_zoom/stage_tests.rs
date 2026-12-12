use rune::{GesturePhase, MagnifyEvent, Mods, Tx, WheelEvent};

use super::*;

/// A 1600 × 1200 image fitted at half size in a 400 × 300 stage: zoom runs from 0.25 to 8.
fn stage() -> StageZoom {
    let z = StageZoom::default();
    z.geom.set(Geom { fit: 0.5, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    z
}

fn pinch(z: &mut StageZoom, dy: f32) {
    let cmd = Mods { cmd: true, ..Mods::default() };
    assert!(z.wheel(WheelEvent::new(0.0, dy).at(200.0, 150.0).mods(cmd), &mut Tx::default()));
}

#[test]
fn an_extreme_pinch_wheel_zooms_one_bounded_step() {
    let mut z = stage();
    pinch(&mut z, 1.0e6);
    assert!((z.zoom.get() - 0.3f32.exp()).abs() < 1e-5, "one wheel event zooms at most e^0.3, not {}", z.zoom.get());
    for dy in [f32::INFINITY, -1.0e9, f32::NEG_INFINITY, f32::NAN] {
        pinch(&mut z, dy);
        assert!(z.zoom.get().is_finite() && (z.min_zoom()..=z.max_zoom()).contains(&z.zoom.get()), "{dy}: {}", z.zoom.get());
        assert!(z.pan.get().iter().all(|p| p.is_finite()));
    }
}

#[test]
fn an_ordinary_pinch_wheel_keeps_its_factor() {
    let mut z = stage();
    pinch(&mut z, 10.0);
    assert!((z.zoom.get() - 0.1f32.exp()).abs() < 1e-5);
    pinch(&mut z, -10.0);
    assert!((z.zoom.get() - 1.0).abs() < 1e-5);
}

#[test]
fn the_default_controls_zoom_in_with_a_plus_and_fit_with_corners() {
    let k = Kit::neutral(true);
    let [zoom_in, zoom_out, fit] = default_icons(&k);
    assert_eq!((zoom_in.name, zoom_out.name, fit.name), ("kit-plus", k.glyph.dash.name, "kit-fit"));
    let [minus, plus] = super::super::default_icons(&k);
    assert_eq!((minus.name, plus.name), (k.glyph.dash.name, "kit-plus"));
}

#[test]
fn measure_returns_pan_zero_base_and_clamps_live_pan_on_resize() {
    let mut z = stage();
    let mut tx = Tx::default();
    z.zoom_by(2.0, &mut tx);
    // At 2x zoom in 400x300 with fit 0.5 and natural 1600x1200: image is 1600x1200,
    // pan-zero top-left is (-600, -450), pan limit is (400, 300).
    assert!(z.wheel(WheelEvent::new(150.0, -90.0).at(200.0, 150.0), &mut tx));
    assert_eq!(z.pan.get(), [150.0, -90.0]);
    assert_eq!(z.live_pan.get(), [150.0, -90.0]);

    let base = z.measure_geom(Geom { fit: 0.5, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    assert_eq!(base, [-600.0, -450.0, 1600.0, 1200.0]);
    assert_eq!(z.rect(), [-450.0, -540.0, 1600.0, 1200.0]);
    assert_eq!(z.live_pan.get(), [150.0, -90.0]);

    // Shrinking fit tightens pan bounds: measure updates live_pan to the clamped value.
    let smaller = z.measure_geom(Geom { fit: 0.1, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    assert_eq!(smaller, [40.0, 30.0, 320.0, 240.0]);
    assert_eq!(z.pan.get(), [80.0, -60.0]);
    assert_eq!(z.live_pan.get(), [80.0, -60.0]);

    // Reset zeroes both pan and live_pan.
    z.reset(&mut tx);
    assert_eq!(z.pan.get(), [0.0, 0.0]);
    assert_eq!(z.live_pan.get(), [0.0, 0.0]);
}

#[test]
fn touch_wheel_claims_unzoomed_stage_while_mouse_wheel_declines() {
    let mut z = stage();
    assert!(!z.zoomed());

    assert!(!z.wheel(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began), &mut Tx::default()));
    assert!(!z.wheel(WheelEvent::new(20.0, 15.0).at(200.0, 150.0), &mut Tx::default()));

    assert!(z.wheel(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true), &mut Tx::default()));
    assert!(z.wheel(WheelEvent::new(20.0, 15.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
    assert!(!z.zoomed());
    assert_eq!(z.pan.get(), [0.0, 0.0]);

    // Below fit (zoom < 1.0) behaves the same way: touch stays claimed, mouse declines.
    z.zoom_by(0.5, &mut Tx::default());
    assert!(!z.wheel(WheelEvent::new(10.0, 0.0).at(200.0, 150.0), &mut Tx::default()));
    assert!(z.wheel(WheelEvent::new(10.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
    assert_eq!(z.pan.get(), [0.0, 0.0]);
}

#[test]
fn ctrl_option_wheel_pans_stage_while_ctrl_and_cmd_wheel_zoom() {
    let mut z = stage();
    let mut tx = Tx::default();
    let plain = Mods::default();
    let ctrl_alt = Mods { ctrl: true, alt: true, ..plain };
    let cmd_alt = Mods { cmd: true, alt: true, ..plain };
    let ctrl = Mods { ctrl: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };

    // Unzoomed stage declines Ctrl+Option+wheel (allowing enclosing scroll views to scroll).
    assert!(!z.wheel(WheelEvent::new(0.0, 20.0).at(200.0, 150.0).mods(ctrl_alt), &mut tx));
    assert!((z.zoom.get() - 1.0).abs() < 1e-5);

    // Zoomed stage pans on Ctrl+Option+wheel and Cmd+Option+wheel without zooming.
    z.zoom_by(2.0, &mut tx);
    assert!(z.wheel(WheelEvent::new(30.0, -20.0).at(200.0, 150.0).mods(ctrl_alt), &mut tx));
    assert!((z.zoom.get() - 2.0).abs() < 1e-5);
    assert_eq!(z.pan.get(), [30.0, -20.0]);

    assert!(z.wheel(WheelEvent::new(-10.0, 5.0).at(200.0, 150.0).mods(cmd_alt), &mut tx));
    assert!((z.zoom.get() - 2.0).abs() < 1e-5);
    assert_eq!(z.pan.get(), [20.0, -15.0]);

    // Plain Ctrl+wheel and Cmd+wheel still zoom.
    assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(200.0, 150.0).mods(ctrl), &mut tx));
    assert!((z.zoom.get() - 2.0 * 0.1f32.exp()).abs() < 1e-4);

    assert!(z.wheel(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd), &mut tx));
    assert!((z.zoom.get() - 2.0).abs() < 1e-4);
}

#[test]
fn stage_public_engine_methods_cover_zoom_fit_actual_size_pan_and_clamping() {
    let mut z = StageZoom::new();
    let mut tx = Tx::default();

    // 1600x1200 fitted into 400x300 with 24pt per-side padding => fit = 252/1200 = 0.21.
    let base = z.measure([400.0, 300.0], [1600.0, 1200.0], false);
    assert!((base[0] - 32.0).abs() < 1e-3 && (base[1] - 24.0).abs() < 1e-3);
    assert!((base[2] - 336.0).abs() < 1e-3 && (base[3] - 252.0).abs() < 1e-3);
    assert_eq!(z.base_rect(), base);
    assert_eq!(z.rect(), base);
    assert_eq!(z.scale(), 1.0);
    assert_eq!(z.level(), 21);
    assert_eq!(z.offset(), [0.0, 0.0]);
    assert_eq!(z.pan_live().get(), [0.0, 0.0]);
    assert!(!z.panning());
    assert!(z.can_zoom_in() && z.can_zoom_out());

    // Step in / out match Stage controls (1.25x).
    z.zoom_in(&mut tx);
    assert!((z.scale() - 1.25).abs() < 1e-5);
    z.zoom_out(&mut tx);
    assert!((z.scale() - 1.0).abs() < 1e-5);

    // Actual size (1:1 natural pixels): level == 100%.
    z.actual_size(&mut tx);
    assert_eq!(z.level(), 100);
    assert!(z.zoomed());
    let expected_scale = 1.0 / 0.21;
    assert!((z.scale() - expected_scale).abs() < 1e-4);

    // Panning clamps to exact bounds and syncs pan_live + rect().
    z.pan_by([5000.0, -5000.0], &mut tx);
    let lim_x = 1600.0 * 0.21 * (z.scale() - 1.0) / 2.0;
    let lim_y = 1200.0 * 0.21 * (z.scale() - 1.0) / 2.0;
    let off = z.offset();
    assert!((off[0] - lim_x).abs() < 1e-2 && (off[1] + lim_y).abs() < 1e-2, "clamped pan: {off:?}");
    assert_eq!(z.pan_live().get(), off);
    let r = z.rect();
    let b = z.base_rect();
    assert!((r[0] - (b[0] + off[0])).abs() < 1e-3 && (r[1] - (b[1] + off[1])).abs() < 1e-3);

    // Non-finite pan deltas are ignored.
    z.pan_by([f32::NAN, 20.0], &mut tx);
    z.pan_by([10.0, f32::INFINITY], &mut tx);
    assert_eq!(z.offset(), off);

    // Clamping at max_zoom and min_zoom updates can_zoom_in / can_zoom_out.
    z.zoom_at(10_000.0, [200.0, 150.0], &mut tx);
    assert!((z.scale() - z.max_zoom()).abs() < 1e-5);
    assert!(!z.can_zoom_in() && z.can_zoom_out());

    z.zoom_at(0.001, [200.0, 150.0], &mut tx);
    assert!((z.scale() - z.min_zoom()).abs() < 1e-5);
    assert!(z.can_zoom_in() && !z.can_zoom_out());

    // Non-finite zoom_at inputs are ignored.
    let saved_scale = z.scale();
    let saved_off = z.offset();
    z.zoom_at(f32::NAN, [200.0, 150.0], &mut tx);
    z.zoom_at(2.0, [f32::INFINITY, 150.0], &mut tx);
    assert_eq!(z.scale(), saved_scale);
    assert_eq!(z.offset(), saved_off);

    // Fit returns to 1.0 and zeroes pan + pan_live.
    z.fit(&mut tx);
    assert_eq!(z.scale(), 1.0);
    assert_eq!(z.offset(), [0.0, 0.0]);
    assert_eq!(z.pan_live().get(), [0.0, 0.0]);
}

#[test]
fn stage_measure_supports_svg_grows_and_sanitizes_non_finite_inputs() {
    let mut z = StageZoom::new();
    let mut tx = Tx::default();

    let fixed = z.measure([400.0, 300.0], [100.0, 100.0], false);
    assert_eq!(fixed, [150.0, 100.0, 100.0, 100.0]);

    let grown = z.measure([400.0, 300.0], [100.0, 100.0], true);
    assert!((grown[0] - 74.0).abs() < 1e-3 && (grown[1] - 24.0).abs() < 1e-3);
    assert!((grown[2] - 252.0).abs() < 1e-3 && (grown[3] - 252.0).abs() < 1e-3);
    z.actual_size(&mut tx);
    assert_eq!(z.level(), 100);

    let safe = z.measure([f32::NAN, -20.0], [0.0, f32::INFINITY], true);
    assert!(safe.iter().all(|v| v.is_finite()));
    assert!(z.min_zoom().is_finite() && z.max_zoom().is_finite());
}

#[test]
fn stage_observe_layout_ignores_zero_non_finite_and_sub_half_point_jitter() {
    let mut z = StageZoom::new();
    assert_eq!(z.measured_size(), None);

    z.observe_layout([0.0, 0.0, 0.0, 300.0], &mut Tx::default());
    assert_eq!(z.measured_size(), None);

    z.observe_layout([0.0, 0.0, f32::NAN, 300.0], &mut Tx::default());
    assert_eq!(z.measured_size(), None);

    z.observe_layout([12.0, 24.0, 400.0, 300.0], &mut Tx::default());
    assert_eq!(z.measured_size(), Some([400.0, 300.0]));

    // Position change or <= 0.5pt jitter keeps the recorded size unchanged.
    z.observe_layout([80.0, 40.0, 400.4, 299.6], &mut Tx::default());
    assert_eq!(z.measured_size(), Some([400.0, 300.0]));

    // Real resize updates the recorded size.
    z.observe_layout([80.0, 40.0, 520.0, 360.0], &mut Tx::default());
    assert_eq!(z.measured_size(), Some([520.0, 360.0]));
}

#[test]
fn stage_measure_clamps_scale_and_pan_when_pane_enlarges() {
    let mut z = StageZoom::new();
    let mut tx = Tx::default();

    // 2000x2000 in 148x148 pane (24pt padding => 100x100) => 5% fit, max_zoom = 20x.
    z.measure([148.0, 148.0], [2000.0, 2000.0], false);
    z.zoom_at(20.0, [74.0, 74.0], &mut tx);
    assert!((z.scale() - 20.0).abs() < 1e-4, "expected ~20x at 5% fit, got {}", z.scale());
    z.pan_by([10_000.0, -10_000.0], &mut tx);
    assert!((z.offset()[0] - 950.0).abs() < 1e-2 && (z.offset()[1] + 950.0).abs() < 1e-2);

    // Enlarge to 12.5% fit (298x298 => max_zoom drops to 8x and pan limit drops to 875pt).
    z.measure([298.0, 298.0], [2000.0, 2000.0], false);
    assert!((z.max_zoom() - 8.0).abs() < 1e-5);
    assert!((z.scale() - 8.0).abs() < 1e-5, "scale must clamp to 8x on enlarge, got {}", z.scale());
    assert!(!z.can_zoom_in() && z.can_zoom_out());
    assert!((z.offset()[0] - 875.0).abs() < 1e-2 && (z.offset()[1] + 875.0).abs() < 1e-2);
    assert_eq!(z.pan_live().get(), z.offset());

    // Zoom to 20x at 5% fit again, then enlarge straight to 100% fit => scale clamps to 8x.
    z.measure([148.0, 148.0], [2000.0, 2000.0], false);
    z.zoom_at(20.0, [74.0, 74.0], &mut tx);
    assert!((z.scale() - 20.0).abs() < 1e-4);
    z.measure([2048.0, 2048.0], [2000.0, 2000.0], false);
    assert!((z.max_zoom() - 8.0).abs() < 1e-5);
    assert!((z.scale() - 8.0).abs() < 1e-5, "scale must clamp to 8x at 100% fit, got {}", z.scale());
    assert!(!z.can_zoom_in());
    assert_eq!(z.pan_live().get(), z.offset());
}

#[test]
fn stage_wheel_and_magnify_ignore_non_finite_deltas_and_coords() {
    let mut z = StageZoom::new();
    let mut tx = Tx::default();
    z.measure([400.0, 300.0], [1600.0, 1200.0], false);
    z.zoom_by(2.0, &mut tx);
    z.pan_by([30.0, -20.0], &mut tx);
    let saved_scale = z.scale();
    let saved_off = z.offset();
    let cmd = Mods { cmd: true, ..Mods::default() };

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // Plain wheel pan ignores non-finite deltas.
        assert!(z.wheel(WheelEvent::new(bad, 10.0).at(200.0, 150.0), &mut tx));
        assert!(z.wheel(WheelEvent::new(10.0, bad).at(200.0, 150.0), &mut tx));
        // Pinch wheel ignores non-finite deltas and pointer coordinates.
        assert!(z.wheel(WheelEvent::new(0.0, bad).at(200.0, 150.0).mods(cmd), &mut tx));
        assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(bad, 150.0).mods(cmd), &mut tx));
        assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(200.0, bad).mods(cmd), &mut tx));
        // Magnify ignores non-finite deltas and pointer coordinates.
        assert!(z.magnify(MagnifyEvent::new(bad).at(200.0, 150.0), &mut tx));
        assert!(z.magnify(MagnifyEvent::new(0.2).at(bad, 150.0), &mut tx));
        assert!(z.magnify(MagnifyEvent::new(0.2).at(200.0, bad), &mut tx));

        assert_eq!(z.scale(), saved_scale);
        assert_eq!(z.offset(), saved_off);
        assert_eq!(z.pan_live().get(), saved_off);
        assert!(z.scale().is_finite() && z.offset().iter().all(|v| v.is_finite()));
    }
}

#[test]
fn stage_actual_size_and_level_agree_for_tiny_positive_fit_ratio() {
    let mut z = StageZoom::new();
    let mut tx = Tx::default();

    // 1e10 x 1e10 in 400x300 => fit = 252 / 1e10 = 2.52e-8 < f32::EPSILON.
    z.measure([400.0, 300.0], [1.0e10, 1.0e10], false);
    z.actual_size(&mut tx);
    assert!(z.scale().is_finite());
    assert!((z.scale() - z.max_zoom()).abs() / z.max_zoom() < 1e-5);
    assert_eq!(z.level(), 100);
    assert!(!z.can_zoom_in());
    let rect = z.base_rect();
    assert!((rect[2] - 1.0e10).abs() / 1.0e10 < 1e-5);
    assert!((rect[3] - 1.0e10).abs() / 1.0e10 < 1e-5);
}
