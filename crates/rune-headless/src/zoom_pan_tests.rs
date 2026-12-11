use rune::{Key, KeyEvent, Mods, Tx, WheelEvent};

use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn unbounded_canvas_allows_free_pan_and_fits_arbitrary_world_rect() {
    let mut z = ZoomPan::new_unbounded();
    let g = ZoomPanGeom::unbounded([800.0, 600.0]);
    z.measure(g);
    assert!(z.overflows());
    let mut tx = Tx::default();
    assert!(z.pan_by([5000.0, -3200.0], &mut tx));
    assert_eq!(z.resolved().1, [5000.0, -3200.0]);

    // Round-trip screen <-> world conversion at arbitrary pan & zoom.
    let at = [240.0, 180.0];
    let world = z.screen_to_world(at);
    z.zoom_at(2.5, at, &mut tx);
    let after = z.screen_to_world(at);
    assert!(close(world[0], after[0]) && close(world[1], after[1]));
    let back = z.world_to_screen(after);
    assert!(close(back[0], at[0]) && close(back[1], at[1]));

    // Fit arbitrary node-graph bounds [100, 200, 1600, 600] into 800x600 viewport -> scale 0.5.
    z.fit_rect([100.0, 200.0, 1600.0, 600.0], &mut tx);
    assert!(close(z.scale(), 0.5));
    let center_screen = z.world_to_screen([900.0, 500.0]);
    assert!(close(center_screen[0], 400.0) && close(center_screen[1], 300.0));
}

#[test]
fn bounded_canvas_clamps_pan_and_ignores_nan_zoom() {
    let mut z = ZoomPan::new();
    z.measure(ZoomPanGeom {
        content: [400.0, 400.0],
        viewport: [200.0, 200.0],
        padding: 0.0,
        min_scale: 0.5,
        max_scale: 4.0,
        grows: false,
        bounds: CanvasBounds::Bounded,
    });
    assert!(close(z.scale(), 0.5));
    assert!(!z.overflows());
    let mut tx = Tx::default();
    z.zoom_at(f32::NAN, [100.0, 100.0], &mut tx);
    assert!(z.fitted());
    z.zoom_at(100.0, [100.0, 100.0], &mut tx);
    assert!(close(z.scale(), 4.0));
    assert!(z.pan_by([9999.0, -9999.0], &mut tx));
    // 400 * 4 = 1600 in 200 -> max offset is (1600 - 200) / 2 = 700.
    assert_eq!(z.resolved().1, [700.0, -700.0]);
}

#[test]
fn key_decoder_and_wheel_zoom_step() {
    let plain = Mods::default();
    let alt = Mods { alt: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };
    assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("+".into()), mods: plain }), Some(ZoomPanKeyAction::ZoomIn));
    assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("-".into()), mods: plain }), Some(ZoomPanKeyAction::ZoomOut));
    assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("0".into()), mods: plain }), Some(ZoomPanKeyAction::Fit));
    assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Command('='), mods: cmd }), Some(ZoomPanKeyAction::ZoomIn));
    assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("+".into()), mods: alt }), None);

    let mut z = ZoomPan::new_unbounded();
    z.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    let mut tx = Tx::default();
    assert!(z.handle_wheel(WheelEvent::new(30.0, -20.0).at(200.0, 200.0).mods(Mods { ctrl: true, alt: true, ..plain }), &mut tx));
    assert!(close(z.scale(), 1.0));
    assert_eq!(z.resolved().1, [30.0, -20.0]);
    assert!(z.handle_wheel(WheelEvent::new(0.0, 20.0).at(200.0, 200.0).mods(Mods { ctrl: true, ..plain }), &mut tx));
    let after_ctrl = z.scale();
    assert!(after_ctrl > 1.0);
    assert!(z.handle_wheel(WheelEvent::new(0.0, 20.0).at(200.0, 200.0).mods(cmd), &mut tx));
    assert!(z.scale() > after_ctrl);
}

#[test]
fn gesture_threshold_double_click_and_cancel_restore() {
    let mut g = ZoomPanGesture::default();
    assert!(step_gesture(&mut g, ZoomPanEvent::Down { view: ZoomPanView::Fit }).is_empty());
    assert!(step_gesture(&mut g, ZoomPanEvent::Moved { travel: [1.0, 1.0] }).is_empty());
    assert!(!g.panning());
    assert_eq!(
        step_gesture(&mut g, ZoomPanEvent::Moved { travel: [4.0, 0.0] }),
        Effects::one(ZoomPanEffect::Pan([4.0, 0.0]))
    );
    assert!(g.panning());
    assert_eq!(
        step_gesture(&mut g, ZoomPanEvent::Cancel),
        Effects::one(ZoomPanEffect::Restore(ZoomPanView::Fit))
    );
    assert!(!g.panning());
}
