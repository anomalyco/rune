use rune::{GesturePhase, Mods, Tx, WheelEvent};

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
    assert!((z.zoom - 0.3f32.exp()).abs() < 1e-5, "one wheel event zooms at most e^0.3, not {}", z.zoom);
    for dy in [f32::INFINITY, -1.0e9, f32::NEG_INFINITY, f32::NAN] {
        pinch(&mut z, dy);
        assert!(z.zoom.is_finite() && (z.min_zoom()..=z.max_zoom()).contains(&z.zoom), "{dy}: {}", z.zoom);
        assert!(z.pan.iter().all(|p| p.is_finite()));
    }
}

#[test]
fn an_ordinary_pinch_wheel_keeps_its_factor() {
    let mut z = stage();
    pinch(&mut z, 10.0);
    assert!((z.zoom - 0.1f32.exp()).abs() < 1e-5);
    pinch(&mut z, -10.0);
    assert!((z.zoom - 1.0).abs() < 1e-5);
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
    assert_eq!(z.pan, [150.0, -90.0]);
    assert_eq!(z.live_pan.get(), [150.0, -90.0]);

    let base = z.measure(Geom { fit: 0.5, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    assert_eq!(base, [-600.0, -450.0, 1600.0, 1200.0]);
    assert_eq!(z.rect(), [-450.0, -540.0, 1600.0, 1200.0]);
    assert_eq!(z.live_pan.get(), [150.0, -90.0]);

    // Shrinking fit tightens pan bounds: measure updates live_pan to the clamped value.
    let smaller = z.measure(Geom { fit: 0.1, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    assert_eq!(smaller, [40.0, 30.0, 320.0, 240.0]);
    assert_eq!(z.live_pan.get(), [80.0, -60.0]);

    // Reset zeroes both pan and live_pan.
    z.reset(&mut tx);
    assert_eq!(z.pan, [0.0, 0.0]);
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
    assert_eq!(z.pan, [0.0, 0.0]);

    // Below fit (zoom < 1.0) behaves the same way: touch stays claimed, mouse declines.
    z.zoom_by(0.5, &mut Tx::default());
    assert!(!z.wheel(WheelEvent::new(10.0, 0.0).at(200.0, 150.0), &mut Tx::default()));
    assert!(z.wheel(WheelEvent::new(10.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
    assert_eq!(z.pan, [0.0, 0.0]);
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
    assert!((z.zoom - 1.0).abs() < 1e-5);

    // Zoomed stage pans on Ctrl+Option+wheel and Cmd+Option+wheel without zooming.
    z.zoom_by(2.0, &mut tx);
    assert!(z.wheel(WheelEvent::new(30.0, -20.0).at(200.0, 150.0).mods(ctrl_alt), &mut tx));
    assert!((z.zoom - 2.0).abs() < 1e-5);
    assert_eq!(z.pan, [30.0, -20.0]);

    assert!(z.wheel(WheelEvent::new(-10.0, 5.0).at(200.0, 150.0).mods(cmd_alt), &mut tx));
    assert!((z.zoom - 2.0).abs() < 1e-5);
    assert_eq!(z.pan, [20.0, -15.0]);

    // Plain Ctrl+wheel and Cmd+wheel still zoom.
    assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(200.0, 150.0).mods(ctrl), &mut tx));
    assert!((z.zoom - 2.0 * 0.1f32.exp()).abs() < 1e-4);

    assert!(z.wheel(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd), &mut tx));
    assert!((z.zoom - 2.0).abs() < 1e-4);
}
