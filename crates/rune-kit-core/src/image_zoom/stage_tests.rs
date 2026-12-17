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

struct OptSlot {
    slot_id: u64,
    zoom: StageZoom,
}

fn opt_slot(slot_id: u64) -> OptSlot {
    OptSlot { slot_id, zoom: StageZoom::new() }
}

fn opt_slot_zoomed(slot_id: u64, factor: f32) -> OptSlot {
    let mut zoom = StageZoom::new();
    zoom.measure([400.0, 300.0], [1600.0, 1200.0], false);
    zoom.zoom_by(factor, &mut Tx::default());
    OptSlot { slot_id, zoom }
}

fn center_of(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn button_rect<S>(rt: &rune::Runtime<S>, label: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "button" && e.label.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing button {label}"))
        .rect
}

#[test]
fn stage_new_opt_some_parity_and_same_turn_replacement_on_press_release() {
    struct App {
        slot: Option<OptSlot>,
        fallback: StageZoom,
        watch_id: u64,
        declined: usize,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let (expected, zoom) = match &s.slot {
            Some(slot) => (Some(slot.slot_id), &slot.zoom),
            None => (None, &s.fallback),
        };
        let stage = Stage::new_opt(
            move |s: &mut App| {
                let matches = expected.is_some_and(|id| s.slot.as_ref().is_some_and(|st| st.slot_id == id));
                if !matches {
                    if expected == Some(s.watch_id) {
                        s.declined += 1;
                    }
                    return None;
                }
                s.slot.as_mut().map(|slot| &mut slot.zoom)
            },
            [1600.0, 1200.0],
            el().key("stage-picture").fill(rune::Color::WHITE),
        )
        .build(zoom, &Kit::neutral(true), [400.0, 300.0]);
        rune::col().size(400.0, 300.0).child(stage)
    }

    let mut rt = rune::Runtime::new(
        App { slot: Some(opt_slot(1)), fallback: StageZoom::new(), watch_id: 0, declined: 0 },
        view,
        (400.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Parity with Stage::new when the lens returns Some: click zooms to 1:1, second click resets.
    rt.pointer_down(200.0, 150.0);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.slot.as_ref().unwrap().zoom.scale() > 1.0);
    rt.frame(1.0);
    rt.pointer_down(200.0, 150.0);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);
    rt.frame(1.0);

    // 1. Same-turn replacement before commit: retired gen-1 lens executes and declines.
    rt.state.watch_id = 1;
    rt.state.declined = 0;
    rt.pointer_down(200.0, 150.0);
    rt.update(|s, _| s.slot = Some(opt_slot(2)));
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert!(rt.state.declined > 0, "retired gen-1 lens must run and decline before commit");
    assert_eq!(rt.state.slot.as_ref().unwrap().slot_id, 2);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // 2. Same-key rebuild between press and release refreshes the held drag handler to gen 3;
    // releasing the orphaned drag must NOT trigger a zoom-toggle click on gen 3's fresh StageZoom.
    rt.frame(1.0);
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.slot = Some(opt_slot(3)));
    rt.frame(1.0 / 60.0);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert_eq!(rt.state.slot.as_ref().unwrap().slot_id, 3);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // 3. Same-turn Option removal between press and release exits cleanly without live_only warnings.
    rt.frame(1.0);
    rt.state.watch_id = 3;
    rt.state.declined = 0;
    rt.pointer_down(200.0, 150.0);
    rt.update(|s, _| s.slot = None);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert!(rt.state.declined > 0, "retired gen-3 lens must run and decline on removal");
    assert!(rt.state.slot.is_none());
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn stage_new_opt_replacement_and_removal_mid_pan_drag() {
    struct App {
        slot: Option<OptSlot>,
        watch_id: u64,
        declined: usize,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let root = rune::col().size(400.0, 300.0);
        let Some(slot) = &s.slot else {
            return root;
        };
        let expected = slot.slot_id;
        let stage = Stage::new_opt(
            move |s: &mut App| {
                if !s.slot.as_ref().is_some_and(|st| st.slot_id == expected) {
                    if expected == s.watch_id {
                        s.declined += 1;
                    }
                    return None;
                }
                s.slot.as_mut().map(|st| &mut st.zoom)
            },
            [1600.0, 1200.0],
            el().key("stage-picture").fill(rune::Color::WHITE),
        )
        .build(&slot.zoom, &Kit::neutral(true), [400.0, 300.0]);
        root.child(stage)
    }

    let mut rt = rune::Runtime::new(
        App { slot: Some(opt_slot_zoomed(1, 2.0)), watch_id: 1, declined: 0 },
        view,
        (400.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Begin panning generation 1.
    rt.pointer_move(200.0, 150.0);
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(224.0, 162.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.slot.as_ref().unwrap().zoom.panning());
    assert!(rt.state.slot.as_ref().unwrap().zoom.offset()[0] > 0.0);

    // Same-turn replacement before commit: queued Phase::Move invokes retired gen-1 declining lens.
    rt.state.declined = 0;
    rt.update(|s, _| s.slot = Some(opt_slot(2)));
    rt.pointer_move(240.0, 170.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.declined > 0, "retired gen-1 lens must run on queued move before commit");

    // The frame above committed gen 2 on the same keys, refreshing the held drag handler to gen 2;
    // subsequent move and release must not pan or toggle zoom on gen 2's fresh StageZoom.
    rt.pointer_move(250.0, 175.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(250.0, 175.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    let slot2 = rt.state.slot.as_ref().unwrap();
    assert_eq!(slot2.slot_id, 2);
    assert_eq!(slot2.zoom.scale(), 1.0);
    assert_eq!(slot2.zoom.offset(), [0.0, 0.0]);
    assert!(!slot2.zoom.panning());
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Subsequent click on generation 2 still zooms normally.
    rt.frame(1.0);
    rt.pointer_down(200.0, 150.0);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.slot.as_ref().unwrap().zoom.scale() > 1.0);

    // Start panning generation 2, then remove Option mid-drag.
    rt.frame(1.0);
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(220.0, 160.0);
    rt.frame(1.0 / 60.0);
    rt.state.watch_id = 2;
    rt.state.declined = 0;
    rt.update(|s, _| s.slot = None);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(240.0, 170.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(240.0, 170.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert!(rt.state.declined > 0, "retired gen-2 lens must decline on cancelled drag after removal");
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn stage_new_opt_declined_wheel_and_magnify_bubble_to_outer_listeners() {
    struct App {
        slot: Option<OptSlot>,
        fallback: StageZoom,
        outer_wheel: usize,
        outer_magnify: usize,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let (expected, zoom) = match &s.slot {
            Some(slot) => (Some(slot.slot_id), &slot.zoom),
            None => (None, &s.fallback),
        };
        let stage = Stage::new_opt(
            move |s: &mut App| {
                let id = expected?;
                s.slot.as_mut().filter(|st| st.slot_id == id).map(|st| &mut st.zoom)
            },
            [1600.0, 1200.0],
            el().key("stage-picture").fill(rune::Color::WHITE),
        )
        .build(zoom, &Kit::neutral(true), [400.0, 300.0]);
        rune::col()
            .size(400.0, 300.0)
            .on_wheel(|s: &mut App, _, _| {
                s.outer_wheel += 1;
                true
            })
            .on_magnify(|s: &mut App, _, _| {
                s.outer_magnify += 1;
                true
            })
            .child(stage)
    }

    let mut rt = rune::Runtime::new(
        App { slot: Some(opt_slot(1)), fallback: StageZoom::new(), outer_wheel: 0, outer_magnify: 0 },
        view,
        (400.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let cmd = Mods { cmd: true, ..Mods::default() };

    // Live slot consumes pinch-wheel and magnify.
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd));
    rt.magnify_event(MagnifyEvent::new(0.2).at(200.0, 150.0).phase(GesturePhase::Began).wheel(true));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.outer_wheel, rt.state.outer_magnify), (0, 0));
    assert!(rt.state.slot.as_ref().unwrap().zoom.scale() > 1.0);

    // Same-turn generation replacement declines both events so outer listeners receive them.
    rt.update(|s, _| s.slot = Some(opt_slot(2)));
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd));
    rt.magnify_event(MagnifyEvent::new(0.2).at(200.0, 150.0).phase(GesturePhase::Began).wheel(true));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.outer_wheel, rt.state.outer_magnify), (1, 1));
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);

    // Mounted stage whose lens returns None also bubbles pinch-wheel and magnify.
    rt.update(|s, _| s.slot = None);
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd));
    rt.magnify_event(MagnifyEvent::new(0.2).at(200.0, 150.0).phase(GesturePhase::Began).wheel(true));
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert_eq!((rt.state.outer_wheel, rt.state.outer_magnify), (2, 2));
    assert_eq!(rt.state.fallback.scale(), 1.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn stage_new_opt_preview_controls_and_build_auto_layout_reports() {
    struct App {
        slot: Option<OptSlot>,
        fallback: StageZoom,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let (expected, zoom) = match &s.slot {
            Some(slot) => (Some(slot.slot_id), &slot.zoom),
            None => (None, &s.fallback),
        };
        let stage = Stage::new_opt(
            move |s: &mut App| {
                let id = expected?;
                s.slot.as_mut().filter(|st| st.slot_id == id).map(|st| &mut st.zoom)
            },
            [1600.0, 1200.0],
            el().key("stage-picture").fill(rune::Color::WHITE),
        )
        .labels("ZoomInOpt", "ZoomOutOpt", "FitOpt", "ControlsOpt")
        .build_auto(zoom, &Kit::neutral(true));
        row().w_full().h_full().child(el().w(200.0).h_full()).child(stage)
    }

    let mut rt = rune::Runtime::new(
        App { slot: Some(opt_slot(1)), fallback: StageZoom::new() },
        view,
        (600.0, 300.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.measured_size(), Some([400.0, 300.0]));

    // Live ZoomIn button steps zoom up.
    let (ix, iy) = center_of(button_rect(&rt, "ZoomInOpt"));
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.slot.as_ref().unwrap().zoom.scale() - 1.25).abs() < 1e-4);

    // Same-turn replacement between press and release on ZoomIn leaves new slot at 1.0.
    rt.frame(1.0);
    rt.pointer_down(ix, iy);
    rt.update(|s, _| s.slot = Some(opt_slot(2)));
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);

    // Same-turn removal on ZoomOut exits cleanly.
    rt.update(|s, _| s.slot = Some(opt_slot_zoomed(3, 2.0)));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (ox, oy) = center_of(button_rect(&rt, "ZoomOutOpt"));
    rt.pointer_down(ox, oy);
    rt.update(|s, _| s.slot = None);
    rt.pointer_up(ox, oy);
    rt.frame(1.0 / 60.0);

    // Same-turn replacement on Fit preserves the new slot's 2.0 scale.
    rt.update(|s, _| s.slot = Some(opt_slot_zoomed(4, 2.0)));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (fx, fy) = center_of(button_rect(&rt, "FitOpt"));
    rt.pointer_down(fx, fy);
    rt.update(|s, _| s.slot = Some(opt_slot_zoomed(5, 2.0)));
    rt.pointer_up(fx, fy);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.slot.as_ref().unwrap().zoom.scale() - 2.0).abs() < 1e-4);

    // build_auto layout report while lens returns None is a no-op with no live_only warnings.
    rt.update(|s, _| s.slot = None);
    rt.frame(1.0 / 60.0);
    rt.set_viewport((700.0, 360.0), 1.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert_eq!(rt.state.fallback.measured_size(), None);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

fn make_stage_drag(phase: Phase, x: f32, y: f32, dx: f32, dy: f32) -> Drag {
    Drag {
        phase,
        x,
        y,
        w: 100.0,
        h: 100.0,
        start_x: x,
        start_y: y,
        dx,
        dy,
        data: 0.0,
        data_xy: [0.0; 2],
        data_rect: [0.0; 4],
        clicks: 1,
        cancelled: false,
        escaped: false,
        rtl: false,
        touch: false,
        window: [x, y],
        screen: None,
        edge: None,
        press_mods: Mods::default(),
        velocity: [0.0; 2],
        time: 0.0,
        frame_id: 0,
        telemetry: Default::default(),
    }
}

#[test]
fn stage_gesture_and_drag_ignore_non_finite_coords_and_release_cleanly() {
    let mut g = StageGesture::Idle;
    assert!(stage_step(&mut g, StageEvent::PointerDown { zoomed: true, at: [f32::NAN, 10.0] }).is_empty());
    assert_eq!(g, StageGesture::Idle);

    assert!(stage_step(&mut g, StageEvent::PointerDown { zoomed: true, at: [-f32::MAX, 0.0] }).is_empty());
    let saved = g;
    assert!(stage_step(&mut g, StageEvent::PointerMoved { at: [10.0, f32::INFINITY] }).is_empty());
    assert_eq!(g, saved);
    assert_eq!(
        stage_step(&mut g, StageEvent::PointerMoved { at: [f32::MAX, 0.0] }),
        Effects::one(StageEffect::Pan([f32::MAX, 0.0]))
    );

    let mut z = stage();
    let mut tx = Tx::default();
    z.zoom_by(2.0, &mut tx);
    for bad in [
        make_stage_drag(Phase::Down, f32::NAN, 50.0, 0.0, 0.0),
        make_stage_drag(Phase::Down, 50.0, 50.0, f32::INFINITY, 0.0),
    ] {
        tx.live_only = false;
        z.drag(&bad, &mut tx);
        assert!(tx.live_only && !z.pressed && !z.panning());
    }

    z.drag(&make_stage_drag(Phase::Down, 50.0, 50.0, 0.0, 0.0), &mut tx);
    assert!(z.pressed && z.panning());
    z.drag(&make_stage_drag(Phase::Move, 70.0, 40.0, 20.0, -10.0), &mut tx);
    let off = z.offset();
    for bad in [
        make_stage_drag(Phase::Move, 70.0, f32::NAN, 20.0, -10.0),
        make_stage_drag(Phase::Move, 70.0, 40.0, f32::NEG_INFINITY, -10.0),
        make_stage_drag(Phase::Move, 70.0, 40.0, 20.0, f32::INFINITY),
    ] {
        tx.live_only = false;
        z.drag(&bad, &mut tx);
        assert!(tx.live_only && z.panning() && z.offset() == off);
    }

    z.drag(&make_stage_drag(Phase::Up, f32::NAN, f32::INFINITY, f32::NAN, 0.0), &mut tx);
    assert!(!z.pressed && !z.panning() && z.offset() == off && z.scale() == 2.0);

    z.drag(&make_stage_drag(Phase::Down, 50.0, 50.0, 0.0, 0.0), &mut tx);
    let mut cancel = make_stage_drag(Phase::Up, f32::NAN, 0.0, f32::INFINITY, 0.0);
    cancel.cancelled = true;
    z.drag(&cancel, &mut tx);
    assert!(!z.pressed && !z.panning());

    z.reset(&mut tx);
    z.drag(&make_stage_drag(Phase::Down, 50.0, 50.0, 0.0, 0.0), &mut tx);
    z.drag(&make_stage_drag(Phase::Up, f32::NAN, 50.0, 0.0, 0.0), &mut tx);
    assert!(!z.pressed && z.scale() == 1.0);
}

#[test]
fn stage_zoom_guards_overflow_and_non_finite_zoom_by_factor() {
    let mut z = stage();
    let mut tx = Tx::default();
    z.zoom_by(2.0, &mut tx);
    z.pan_by([25.0, -15.0], &mut tx);
    let (saved_scale, saved_off) = (z.scale(), z.offset());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        z.zoom_by(bad, &mut tx);
        assert_eq!((z.scale(), z.offset()), (saved_scale, saved_off));
    }

    z.measure([f32::MAX, f32::MAX], [f32::MAX, f32::MAX], false);
    z.zoom_at(8.0, [0.0, 0.0], &mut tx);
    assert_eq!(z.scale(), 8.0);
    assert_eq!(z.level(), 800);
    assert!(z.base_rect().iter().all(|v| v.is_finite()));
    z.pan_by([f32::MAX, -f32::MAX], &mut tx);
    assert!(z.offset().iter().all(|v| v.is_finite()));
    assert!(z.rect().iter().all(|v| v.is_finite()));

    z.geom.set(Geom { fit: 1.0, size: [400.0, 300.0], natural: [f32::MAX, f32::MAX] });
    z.zoom.set(f32::MAX);
    assert_eq!(z.level(), u32::MAX);
    assert!(z.base_rect().iter().all(|v| v.is_finite()));
    assert!(z.rect().iter().all(|v| v.is_finite()));

    z.geom.set(Geom { fit: f32::INFINITY, size: [f32::NAN, -10.0], natural: [f32::INFINITY, f32::NAN] });
    assert!(z.min_zoom().is_finite() && z.min_zoom() > 0.0 && z.max_zoom().is_finite());
    assert_eq!(z.level(), 0);
    assert!(z.base_rect().iter().all(|v| v.is_finite()));
    assert!(z.offset().iter().all(|v| v.is_finite()));

    z.geom.set(Geom { fit: 0.5, size: [400.0, 300.0], natural: [1600.0, 1200.0] });
    z.zoom.set(0.0);
    z.zoom_at(2.0, [200.0, 150.0], &mut tx);
    assert_eq!(z.scale(), 2.0);
    assert!(z.offset().iter().all(|v| v.is_finite()));

    z.zoom.set(f32::NAN);
    z.measure([400.0, 300.0], [1600.0, 1200.0], false);
    assert_eq!(z.scale(), 1.0);
    assert!(z.offset().iter().all(|v| v.is_finite()));
}
