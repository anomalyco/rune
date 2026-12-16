use rune::{Key, KeyEvent, MagnifyEvent, Mods, Tx, WheelEvent};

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

#[test]
fn wheel_mode_zoom_zooms_plain_wheel_and_pans_modified_or_touch_wheels() {
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let ctrl = Mods { ctrl: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..plain };

    let mut z = ZoomPan::new_unbounded().with_wheel_mode(WheelMode::Zoom);
    assert_eq!(z.wheel_mode(), WheelMode::Zoom);
    z.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    let mut tx = Tx::default();

    // Plain mouse wheel zooms anchored at pointer.
    let anchor = [120.0, 260.0];
    let world_before = z.screen_to_world(anchor);
    assert!(z.handle_wheel(WheelEvent::new(0.0, 24.0).at(anchor[0], anchor[1]), &mut tx));
    let zoomed = z.scale();
    assert!(zoomed > 1.0);
    let world_after = z.screen_to_world(anchor);
    assert!(close(world_before[0], world_after[0]) && close(world_before[1], world_after[1]));

    // Shift/Ctrl/Cmd + wheel pan instead of zooming.
    let pan0 = z.resolved().1;
    assert!(z.handle_wheel(WheelEvent::new(10.0, -5.0).at(200.0, 200.0).mods(shift), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert_eq!(z.resolved().1, [pan0[0] + 10.0, pan0[1] - 5.0]);

    let pan1 = z.resolved().1;
    assert!(z.handle_wheel(WheelEvent::new(6.0, 8.0).at(200.0, 200.0).mods(ctrl), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert_eq!(z.resolved().1, [pan1[0] + 6.0, pan1[1] + 8.0]);

    let pan2 = z.resolved().1;
    assert!(z.handle_wheel(WheelEvent::new(-4.0, 12.0).at(200.0, 200.0).mods(cmd), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert_eq!(z.resolved().1, [pan2[0] - 4.0, pan2[1] + 12.0]);

    // Ctrl+Option+wheel keeps panning.
    let pan3 = z.resolved().1;
    assert!(z.handle_wheel(WheelEvent::new(15.0, -10.0).at(200.0, 200.0).mods(ctrl_alt), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert_eq!(z.resolved().1, [pan3[0] + 15.0, pan3[1] - 10.0]);

    // Two-finger touch pan keeps panning without zooming.
    let pan4 = z.resolved().1;
    assert!(z.handle_wheel(WheelEvent::new(-20.0, 14.0).at(200.0, 200.0).touch(true), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert_eq!(z.resolved().1, [pan4[0] - 20.0, pan4[1] + 14.0]);

    // Synthetic Ctrl+wheel magnification (Windows/Linux/Web) pans in Zoom mode, while native
    // trackpad pinch (wheel == false) still zooms.
    let pan5 = z.resolved().1;
    assert!(z.handle_magnify(MagnifyEvent::new(0.2).at(200.0, 200.0).wheel(true), &mut tx));
    assert!(close(z.scale(), zoomed));
    assert!(close(z.resolved().1[1], pan5[1] + 40.0));
    assert!(z.handle_magnify(MagnifyEvent::new(0.2).at(200.0, 200.0).wheel(false), &mut tx));
    assert!(z.scale() > zoomed);

    // Default mode remains Pan; touch events stay panning even with Ctrl/Cmd held.
    let mut default_z = ZoomPan::new_unbounded();
    assert_eq!(default_z.wheel_mode(), WheelMode::Pan);
    default_z.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    assert!(default_z.handle_wheel(WheelEvent::new(12.0, -8.0).at(200.0, 200.0), &mut tx));
    assert!(close(default_z.scale(), 1.0));
    assert_eq!(default_z.resolved().1, [12.0, -8.0]);
    assert!(default_z.handle_wheel(
        WheelEvent::new(5.0, 7.0).at(200.0, 200.0).mods(ctrl).touch(true),
        &mut tx
    ));
    assert!(close(default_z.scale(), 1.0));
    assert_eq!(default_z.resolved().1, [17.0, -1.0]);
    assert!(default_z.handle_magnify(MagnifyEvent::new(0.2).at(200.0, 200.0).wheel(true), &mut tx));
    assert!(default_z.scale() > 1.0);
}

#[test]
fn quarter_turn_projection_content_rect_and_viewport_center_rotation() {
    let g = ZoomPanGeom {
        content: [100.0, 40.0],
        viewport: [200.0, 200.0],
        padding: 0.0,
        min_scale: 0.25,
        max_scale: 8.0,
        grows: true,
        bounds: CanvasBounds::Bounded,
    };

    // Screen-down Cw90 rotates top-left [0, 0] to top-right [120, 50] and swaps rect to 40x100.
    let mut z = ZoomPan::new().with_rotation(QuarterTurn::Cw90);
    z.measure(g);
    let mut tx = Tx::default();
    z.set_view(ZoomPanView::Held { scale: 1.0, pan: [0.0, 0.0] }, &mut tx);
    assert_eq!(z.content_rect(), [80.0, 50.0, 40.0, 100.0]);
    let tl = z.world_to_screen([0.0, 0.0]);
    assert!(close(tl[0], 120.0) && close(tl[1], 50.0));
    let bl = z.world_to_screen([0.0, 40.0]);
    assert!(close(bl[0], 80.0) && close(bl[1], 50.0));

    // Exact screen <-> world round-trip across all four quarter turns.
    for turn in [QuarterTurn::Zero, QuarterTurn::Cw90, QuarterTurn::Cw180, QuarterTurn::Cw270] {
        z.set_rotation(turn, &mut tx);
        let probe = [23.5, 31.25];
        let scr = z.world_to_screen(probe);
        let back = z.screen_to_world(scr);
        assert!(
            close(back[0], probe[0]) && close(back[1], probe[1]),
            "round-trip failed for {turn:?}: {back:?} vs {probe:?}"
        );
    }

    // Rotating a held panned view 90 deg CW rotates pan [px, py] -> [-py, px] so the world point
    // at the viewport centre stays stationary.
    let mut zu = ZoomPan::new_unbounded();
    zu.measure(ZoomPanGeom {
        content: [100.0, 40.0],
        viewport: [200.0, 200.0],
        bounds: CanvasBounds::Unbounded,
        ..ZoomPanGeom::default()
    });
    zu.set_view(ZoomPanView::Held { scale: 2.0, pan: [20.0, 10.0] }, &mut tx);
    let center_before = zu.screen_to_world([100.0, 100.0]);
    zu.rotate_cw(&mut tx);
    assert_eq!(zu.rotation(), QuarterTurn::Cw90);
    assert_eq!(zu.resolved().1, [-10.0, 20.0]);
    let center_after = zu.screen_to_world([100.0, 100.0]);
    assert!(close(center_before[0], center_after[0]) && close(center_before[1], center_after[1]));

    // Three more CW turns return to Zero and the original pan.
    zu.rotate_cw(&mut tx);
    zu.rotate_cw(&mut tx);
    zu.rotate_cw(&mut tx);
    assert_eq!(zu.rotation(), QuarterTurn::Zero);
    assert_eq!(zu.resolved().1, [20.0, 10.0]);

    // CCW maps Zero -> Cw270 -> Zero cleanly.
    zu.rotate_ccw(&mut tx);
    assert_eq!(zu.rotation(), QuarterTurn::Cw270);
    assert_eq!(zu.resolved().1, [10.0, -20.0]);

    // Post-resize rotation rotates the resolved/clamped visible pan (not stale raw Held pan) so
    // the visible world point at viewport centre stays stationary.
    let mut zr = ZoomPan::new();
    zr.measure(ZoomPanGeom {
        content: [400.0, 500.0],
        viewport: [100.0, 100.0],
        padding: 0.0,
        min_scale: 0.25,
        max_scale: 4.0,
        grows: false,
        bounds: CanvasBounds::Bounded,
    });
    // Hold pan [140, 20] at scale 1.0 (limits [150, 200] -> fits).
    zr.set_view(ZoomPanView::Held { scale: 1.0, pan: [140.0, 20.0] }, &mut tx);
    // Viewport widens to 300x100 (new limits [50, 200] -> resolved pan clamps to [50, 20]).
    zr.measure(ZoomPanGeom {
        content: [400.0, 500.0],
        viewport: [300.0, 100.0],
        padding: 0.0,
        min_scale: 0.25,
        max_scale: 4.0,
        grows: false,
        bounds: CanvasBounds::Bounded,
    });
    assert_eq!(zr.resolved().1, [50.0, 20.0]);
    let vis_center_before = zr.screen_to_world([150.0, 50.0]);
    // After Cw90, rotated content is 500x400 in 300x100 (limits [100, 150]).
    // Rotating resolved [50, 20] gives [-20, 50] (stale raw [140, 20] would drift to [-20, 140]).
    zr.rotate_cw(&mut tx);
    assert_eq!(zr.resolved().1, [-20.0, 50.0]);
    let vis_center_after = zr.screen_to_world([150.0, 50.0]);
    assert!(
        close(vis_center_before[0], vis_center_after[0])
            && close(vis_center_before[1], vis_center_after[1]),
        "post-resize rotation drifted centre: {vis_center_before:?} vs {vis_center_after:?}"
    );
}

#[test]
fn zoom_fit_mode_fill_and_pan_drag_policies() {
    let g = ZoomPanGeom {
        content: [400.0, 200.0],
        viewport: [200.0, 200.0],
        padding: 0.0,
        min_scale: 0.25,
        max_scale: 4.0,
        grows: false,
        bounds: CanvasBounds::Bounded,
    };

    // Fit (contain) -> scale 0.5, no overflow; Fill (cover) -> scale 1.0, overflows horizontally.
    let mut z = ZoomPan::new();
    z.measure(g);
    assert!(close(z.scale(), 0.5));
    assert!(!z.overflows());

    let mut tx = Tx::default();
    z.set_fit_mode(ZoomFitMode::Fill, &mut tx);
    assert_eq!(z.fit_mode(), ZoomFitMode::Fill);
    assert!(close(z.scale(), 1.0));
    assert!(z.overflows());

    // Under WhenOverflowing when NOT overflowing: Moved is ignored (panning stays false), while
    // double-click Up { clicks: 2 } still triggers Fit!
    z.set_fit_mode(ZoomFitMode::Fit, &mut tx);
    z.set_pan_drag_policy(PanDragPolicy::WhenOverflowing);
    // Hold at fit scale so Fit is observable on double-click.
    z.set_view(ZoomPanView::Held { scale: 0.5, pan: [0.0, 0.0] }, &mut tx);
    assert!(!z.fitted() && !z.overflows());

    z.step_event(ZoomPanEvent::Down { view: z.view() }, &mut tx);
    z.step_event(ZoomPanEvent::Moved { travel: [40.0, 0.0] }, &mut tx);
    assert!(!z.panning(), "WhenOverflowing must ignore Moved while !overflows()");
    z.step_event(ZoomPanEvent::Up { clicks: 2 }, &mut tx);
    assert!(z.fitted(), "WhenOverflowing must still allow double-click to Fit");

    // Once zoomed in (overflowing), WhenOverflowing allows dragging to pan normally.
    z.zoom_at(2.0, [100.0, 100.0], &mut tx);
    assert!(z.overflows());
    z.step_event(ZoomPanEvent::Down { view: z.view() }, &mut tx);
    z.step_event(ZoomPanEvent::Moved { travel: [25.0, 0.0] }, &mut tx);
    assert!(z.panning());
    assert!(close(z.resolved().1[0], 25.0));
    z.step_event(ZoomPanEvent::Up { clicks: 1 }, &mut tx);
    assert!(!z.panning());

    // Under Never: gesture resets immediately to Idle; neither Moved nor double-click fires.
    z.set_pan_drag_policy(PanDragPolicy::Never);
    let before_pan = z.resolved().1;
    z.step_event(ZoomPanEvent::Down { view: z.view() }, &mut tx);
    z.step_event(ZoomPanEvent::Moved { travel: [50.0, 0.0] }, &mut tx);
    assert!(!z.panning());
    assert_eq!(z.resolved().1, before_pan);
    z.step_event(ZoomPanEvent::Up { clicks: 2 }, &mut tx);
    assert!(!z.fitted());
}

#[test]
fn discrete_magnify_ticks_reciprocal_stepping_and_wheel_mode_precedence() {
    // Reciprocal notch stepping with custom step 1.5x.
    let up = MagnifyEvent::new(0.2).ticks(Some(1.0));
    let down = MagnifyEvent::new(-0.166).ticks(Some(-1.0));
    assert!(close(magnify_event_zoom_factor(up, 1.5), 1.5));
    assert!(close(magnify_event_zoom_factor(down, 1.5), 1.0 / 1.5));
    assert!(close(
        magnify_event_zoom_factor(up, DEFAULT_NOTCH_ZOOM_STEP)
            * magnify_event_zoom_factor(down, DEFAULT_NOTCH_ZOOM_STEP),
        1.0
    ));

    // Deep multi-notch stepping (+7 / -7 at step 2.0) stays strictly reciprocal (2^-7 < 0.01).
    let up7 = MagnifyEvent::new(0.2).ticks(Some(7.0));
    let down7 = MagnifyEvent::new(-0.2).ticks(Some(-7.0));
    assert_eq!(magnify_event_zoom_factor(up7, 2.0), 128.0);
    assert_eq!(magnify_event_zoom_factor(down7, 2.0), 1.0 / 128.0);
    assert_eq!(magnify_event_zoom_factor(up7, 2.0) * magnify_event_zoom_factor(down7, 2.0), 1.0);

    // ticks: None / Some(0.0) / Some(NaN) fall back to continuous 1.0 + delta.
    assert!(close(magnify_event_zoom_factor(MagnifyEvent::new(0.35), 1.5), 1.35));
    assert!(close(magnify_event_zoom_factor(MagnifyEvent::new(0.35).ticks(Some(0.0)), 1.5), 1.35));
    assert!(close(
        magnify_event_zoom_factor(MagnifyEvent::new(0.35).ticks(Some(f32::NAN)), 1.5),
        1.35
    ));

    // Invalid notch_step falls back to DEFAULT_NOTCH_ZOOM_STEP (1.2).
    assert!(close(magnify_event_zoom_factor(up, 1.0), DEFAULT_NOTCH_ZOOM_STEP));
    assert!(close(magnify_event_zoom_factor(up, f32::NAN), DEFAULT_NOTCH_ZOOM_STEP));

    // ZoomPan::handle_magnify uses notch_zoom_step and returns to exact 1.0 after +1 / -1 notches.
    let mut z = ZoomPan::new_unbounded().with_notch_zoom_step(1.25);
    z.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
    let mut tx = Tx::default();
    assert!(z.handle_magnify(MagnifyEvent::new(0.2).at(200.0, 200.0).wheel(true).ticks(Some(1.0)), &mut tx));
    assert!(close(z.scale(), 1.25));
    assert!(z.handle_magnify(MagnifyEvent::new(-0.2).at(200.0, 200.0).wheel(true).ticks(Some(-1.0)), &mut tx));
    assert!(close(z.scale(), 1.0));

    // In WheelMode::Zoom, e.wheel == true STILL pans first even when e.ticks is Some.
    z.set_wheel_mode(WheelMode::Zoom);
    let pan0 = z.resolved().1;
    assert!(z.handle_magnify(MagnifyEvent::new(0.2).at(200.0, 200.0).wheel(true).ticks(Some(1.0)), &mut tx));
    assert!(close(z.scale(), 1.0));
    assert!(close(z.resolved().1[1], pan0[1] + 40.0));
}

#[test]
fn bounded_to_viewport_fits_padded_room_and_clamps_to_unpadded_viewport() {
    let mut tx = Tx::default();
    let pad = 24.0;
    let base = ZoomPanGeom {
        content: [800.0, 600.0],
        viewport: [400.0, 300.0],
        padding: pad,
        min_scale: 0.1,
        max_scale: 8.0,
        grows: false,
        bounds: CanvasBounds::BoundedToViewport,
    };

    // Fit & Fill use padded room() = [352, 252].
    assert!(close(base.fit_scale_with(ZoomFitMode::Fit, QuarterTurn::Zero), 252.0 / 600.0));
    assert!(close(base.fit_scale_with(ZoomFitMode::Fill, QuarterTurn::Zero), 352.0 / 800.0));
    assert!(close(base.fit_scale_with(ZoomFitMode::Fit, QuarterTurn::Cw90), 252.0 / 800.0));

    // fit_rect_rotated fits the world rect inside padded room() while clamping pan to viewport_room.
    let (rect_scale, _) = base.fit_rect_rotated([100.0, 50.0, 352.0, 252.0], QuarterTurn::Zero);
    assert!(close(rect_scale, 1.0));

    // Between padded room (352x252) and full viewport (400x300), scale = 0.475 -> 380x285:
    // Bounded overflows and pans, while BoundedToViewport neither overflows nor pans.
    let mid_scale = 0.475;
    let bounded = ZoomPanGeom { bounds: CanvasBounds::Bounded, ..base };
    assert!(bounded.overflows(mid_scale));
    assert!(!base.overflows(mid_scale));
    assert_eq!(base.clamp_pan(mid_scale, [200.0, -200.0]), [0.0, 0.0]);

    // Above full viewport across all QuarterTurn rotations, pan clamps edge-to-edge to [400, 300].
    for turn in [QuarterTurn::Zero, QuarterTurn::Cw90, QuarterTurn::Cw180, QuarterTurn::Cw270] {
        let rot = base.rotated_content(turn);
        let scale = 1.0;
        assert!(base.overflows_rotated(scale, turn));
        let clamped = base.clamp_pan_rotated(scale, [10_000.0, -10_000.0], turn);
        let lim_x = ((rot[0] * scale - base.viewport[0]) / 2.0).max(0.0);
        let lim_y = ((rot[1] * scale - base.viewport[1]) / 2.0).max(0.0);
        assert!(close(clamped[0], lim_x) && close(clamped[1], -lim_y), "{turn:?}: {clamped:?}");

        let rect = base.content_rect_rotated(scale, clamped, turn);
        assert!(close(rect[0], 0.0), "{turn:?}: left edge must reach 0.0, got {rect:?}");
        assert!(close(rect[1] + rect[3], base.viewport[1]), "{turn:?}: bottom edge must reach viewport height, got {rect:?}");
    }

    // Exact parity with Bounded when padding == 0.0 across all QuarterTurn rotations.
    let zero_pad_v = ZoomPanGeom { padding: 0.0, bounds: CanvasBounds::BoundedToViewport, ..base };
    let zero_pad_b = ZoomPanGeom { padding: 0.0, bounds: CanvasBounds::Bounded, ..base };
    for turn in [QuarterTurn::Zero, QuarterTurn::Cw90, QuarterTurn::Cw180, QuarterTurn::Cw270] {
        for scale in [0.25, 0.5, 0.75, 1.5] {
            assert_eq!(
                zero_pad_v.overflows_rotated(scale, turn),
                zero_pad_b.overflows_rotated(scale, turn),
            );
            assert_eq!(
                zero_pad_v.clamp_pan_rotated(scale, [500.0, -350.0], turn),
                zero_pad_b.clamp_pan_rotated(scale, [500.0, -350.0], turn),
            );
        }
    }

    // Zero false overflows() on [0, 0] frame 0 even with [800, 600] content at min_scale = 0.25.
    let frame0 = ZoomPanGeom {
        content: [800.0, 600.0],
        viewport: [0.0, 0.0],
        padding: 16.0,
        bounds: CanvasBounds::BoundedToViewport,
        ..ZoomPanGeom::default()
    };
    assert!(!frame0.overflows(frame0.fit_scale()));
    for turn in [QuarterTurn::Zero, QuarterTurn::Cw90, QuarterTurn::Cw180, QuarterTurn::Cw270] {
        assert!(!frame0.overflows_rotated(frame0.fit_scale(), turn));
    }
    let mut z = ZoomPan::new();
    z.measure(frame0);
    assert!(!z.overflows());
    z.measure(base);
    assert!(!z.overflows());
    z.zoom_at(1.0, [200.0, 150.0], &mut tx);
    assert!(z.overflows());
    assert!(z.pan_by([10_000.0, 10_000.0], &mut tx));
    let r = z.content_rect();
    assert!(close(r[0], 0.0) && close(r[1], 0.0), "edge-to-edge top-left: {r:?}");
}

#[test]
fn zoom_pan_sanitizes_non_finite_bounds_scales_and_gestures() {
    assert_eq!(clamp_axis(f32::NAN, 400.0, 200.0), 0.0);
    assert_eq!(clamp_axis(10.0, f32::INFINITY, 200.0), 0.0);
    assert_eq!(clamp_axis(10.0, 400.0, f32::NAN), 0.0);
    assert_eq!(clamp_axis(f32::MAX, f32::MAX, -f32::MAX), f32::MAX);

    let bad = ZoomPanGeom {
        content: [800.0, 600.0],
        viewport: [f32::INFINITY, f32::NAN],
        padding: f32::NEG_INFINITY,
        min_scale: f32::NAN,
        max_scale: -2.0,
        grows: false,
        bounds: CanvasBounds::Bounded,
    };
    assert_eq!(bad.room(), [1.0, 1.0]);
    assert_eq!(bad.clamp_scale(f32::NAN), 1.0);
    assert_eq!(bad.clamp_scale(0.01), DEFAULT_MIN_SCALE);
    assert_eq!(bad.clamp_scale(100.0), DEFAULT_MAX_SCALE);
    assert_eq!(bad.clamp_pan_rotated(f32::NAN, [f32::INFINITY, f32::NAN], QuarterTurn::Zero), [0.0, 0.0]);

    let bad_vp = ZoomPanGeom { bounds: CanvasBounds::BoundedToViewport, ..bad };
    assert_eq!(bad_vp.clamp_pan(1.0, [f32::INFINITY, -f32::INFINITY]), [0.0, 0.0]);
    assert_eq!(ZoomPanGeom::unbounded([100.0, 100.0]).clamp_pan(1.0, [f32::NAN, f32::INFINITY]), [0.0, 0.0]);

    let inverted = ZoomPanGeom { min_scale: 4.0, max_scale: 2.0, ..ZoomPanGeom::default() };
    assert_eq!(inverted.clamp_scale(f32::NAN), 4.0);
    assert_eq!(inverted.clamp_scale(1.0), 4.0);

    let g = ZoomPanGeom { content: [800.0, 600.0], viewport: [400.0, 300.0], ..ZoomPanGeom::default() };
    assert_eq!(
        g.fit_rect_rotated([f32::NAN, 0.0, 100.0, 100.0], QuarterTurn::Cw90),
        (g.fit_scale_with(ZoomFitMode::Fit, QuarterTurn::Cw90), [0.0, 0.0])
    );
    assert_eq!(
        g.fit_rect_rotated([0.0, 0.0, f32::INFINITY, 100.0], QuarterTurn::Zero),
        (g.fit_scale(), [0.0, 0.0])
    );

    assert_eq!(g.zoom_about_rotated(1.0, [0.0, 0.0], f32::NAN, [200.0, 150.0], QuarterTurn::Zero), None);
    assert_eq!(g.zoom_about_rotated(1.0, [0.0, 0.0], 2.0, [f32::NAN, 150.0], QuarterTurn::Zero), None);
    assert_eq!(g.zoom_about_rotated(1.0, [0.0, 0.0], 2.0, [200.0, f32::INFINITY], QuarterTurn::Zero), None);
    assert!(
        g.zoom_about_rotated(1.0, [0.0, 0.0], f32::INFINITY, [200.0, 150.0], QuarterTurn::Zero)
            .is_some_and(|(s, p)| s == DEFAULT_MAX_SCALE && p[0].is_finite() && p[1].is_finite())
    );

    assert_eq!(wheel_zoom_factor(f32::NAN), 1.0);
    assert_eq!(wheel_zoom_factor(f32::INFINITY), 1.0);
    assert_eq!(wheel_zoom_factor(f32::NEG_INFINITY), 1.0);
    assert_eq!(magnify_zoom_factor(f32::NAN), 1.0);
    assert_eq!(magnify_zoom_factor(f32::INFINITY), 1.0);
    assert_eq!(magnify_zoom_factor(f32::NEG_INFINITY), 1.0);

    let mut gs = ZoomPanGesture::default();
    assert!(step_gesture(&mut gs, ZoomPanEvent::Down { view: ZoomPanView::Fit }).is_empty());
    assert!(step_gesture(&mut gs, ZoomPanEvent::Moved { travel: [f32::NAN, 10.0] }).is_empty());
    assert!(step_gesture(&mut gs, ZoomPanEvent::Moved { travel: [10.0, f32::INFINITY] }).is_empty());
    assert!(!gs.panning());
    assert!(step_gesture_with_threshold(&mut gs, ZoomPanEvent::Moved { travel: [1.0, 0.0] }, f32::NAN).is_empty());
    assert_eq!(
        step_gesture_with_threshold(&mut gs, ZoomPanEvent::Moved { travel: [4.0, 0.0] }, f32::INFINITY),
        Effects::one(ZoomPanEffect::Pan([4.0, 0.0]))
    );

    let mut z = ZoomPan::new_unbounded();
    z.measure(ZoomPanGeom::unbounded([400.0, 300.0]));
    let mut tx = Tx::default();
    assert!(!z.pan_by([f32::NAN, 0.0], &mut tx));
    assert!(!z.pan_by([0.0, f32::INFINITY], &mut tx));
    assert!(!z.hold(f32::NAN, [0.0, 0.0], &mut tx));
    assert!(!z.hold(1.0, [f32::INFINITY, 0.0], &mut tx));
    assert_eq!(z.resolved().1, [0.0, 0.0]);
}
