use super::*;

fn phone_metrics() -> SheetMetrics {
    SheetMetrics::new((390.0, 844.0), [59.0, 0.0, 34.0, 0.0], 0.0)
}

fn collect(fx: Effects<SheetEffect>) -> Vec<SheetEffect> {
    fx.into_iter().collect()
}

#[test]
fn open_close_and_detent_clamping() {
    let mut state = SheetState::new();
    assert!(!state.is_open());
    assert_eq!(state.detent(), SheetDetent::Medium);

    assert_eq!(collect(state.open()), vec![SheetEffect::Opened(SheetDetent::Medium)]);
    assert!(state.is_open());
    assert_eq!(collect(state.open()), vec![]);

    assert_eq!(
        collect(state.set_detent(SheetDetent::Large)),
        vec![SheetEffect::DetentChanged(SheetDetent::Large)]
    );
    assert_eq!(state.detent(), SheetDetent::Large);

    assert_eq!(
        collect(state.toggle_detent()),
        vec![SheetEffect::DetentChanged(SheetDetent::Medium)]
    );
    assert_eq!(state.detent(), SheetDetent::Medium);

    assert_eq!(collect(state.close()), vec![SheetEffect::Dismissed]);
    assert!(!state.is_open());
    assert_eq!(collect(state.close()), vec![]);

    // Single-detent config clamps open_at and disables toggle.
    let large_only = SheetConfig::default().detents(&[SheetDetent::Large]);
    let mut s2 = SheetState::with_config(large_only);
    assert_eq!(s2.detent(), SheetDetent::Large);
    assert_eq!(
        collect(s2.open_at(SheetDetent::Medium)),
        vec![SheetEffect::Opened(SheetDetent::Large)]
    );
    assert_eq!(collect(s2.toggle_detent()), vec![]);

    // Empty detents slice falls back to keeping both enabled.
    let empty = SheetConfig::default().detents(&[]);
    assert!(empty.has_both_detents());
}

#[test]
fn keyboard_inset_and_safe_area_layout_clamping() {
    let cfg = SheetConfig::default();
    let closed_kb = SheetMetrics::new((390.0, 844.0), [59.0, 0.0, 34.0, 0.0], 0.0);
    let l0 = closed_kb.layout(SheetDetent::Large, &cfg);
    // Available: 844 - 59 - 12 = 773. Large target: 844 * 0.92 = 776.48 -> clamped to 773.
    assert!((l0.max_height - 773.0).abs() < 0.01);
    assert!((l0.large_height - 773.0).abs() < 0.01);
    assert!((l0.medium_height - 422.0).abs() < 0.01);
    assert_eq!(l0.bottom_offset, 0.0);
    assert_eq!(l0.content_bottom_padding, 34.0);
    assert_eq!(closed_kb.bottom_inset(), 34.0);

    // Keyboard raises 320 pt: sheet lifts by 320 pt, max_height shrinks to 453 pt, safe_bottom is
    // already covered by the keyboard so no duplicate bottom padding is added.
    let open_kb = SheetMetrics::new((390.0, 844.0), [59.0, 0.0, 34.0, 0.0], 320.0);
    let l1 = open_kb.layout(SheetDetent::Large, &cfg);
    assert!((l1.max_height - 453.0).abs() < 0.01);
    assert!((l1.height - 453.0).abs() < 0.01);
    assert!((l1.medium_height - 422.0).abs() < 0.01);
    assert_eq!(l1.bottom_offset, 320.0);
    assert_eq!(l1.content_bottom_padding, 0.0);
    assert_eq!(open_kb.bottom_inset(), 320.0);

    // Small keyboard (< safe_bottom) keeps remaining safe-area padding.
    let partial_kb = SheetMetrics::new((390.0, 844.0), [59.0, 0.0, 34.0, 0.0], 10.0);
    let l2 = partial_kb.layout(SheetDetent::Medium, &cfg);
    assert_eq!(l2.bottom_offset, 10.0);
    assert_eq!(l2.content_bottom_padding, 24.0);
}

#[test]
fn non_finite_inputs_are_sanitized() {
    let m = SheetMetrics::new((f32::NAN, -100.0), [f32::INFINITY, 0.0, -5.0, 0.0], f32::NAN);
    assert_eq!(m.viewport_width, 0.0);
    assert_eq!(m.viewport_height, 0.0);
    assert_eq!(m.safe_top, 0.0);
    assert_eq!(m.safe_bottom, 0.0);
    assert_eq!(m.keyboard_inset, 0.0);

    let cfg = SheetConfig::default()
        .medium_fraction(f32::NAN)
        .large_fraction(0.1)
        .desktop_breakpoint(-50.0)
        .snap_velocity(f32::INFINITY)
        .dismiss_velocity(-1.0)
        .dismiss_fraction(2.0);
    assert_eq!(cfg.medium_fraction, DEFAULT_MEDIUM_FRACTION);
    assert_eq!(cfg.large_fraction, cfg.medium_fraction);
    assert_eq!(cfg.desktop_breakpoint, 0.0);
    assert_eq!(cfg.snap_velocity, DEFAULT_SNAP_VELOCITY);
    assert_eq!(cfg.dismiss_velocity, 0.0);
    assert_eq!(cfg.dismiss_fraction, 0.95);
}

#[test]
fn desktop_presentation_is_explicit_and_defaults_to_dialog() {
    let default_cfg = SheetConfig::default();
    assert_eq!(default_cfg.desktop_presentation, SheetDesktopPresentation::Dialog);
    assert_eq!(default_cfg.resolve_presentation(390.0), SheetPresentation::Sheet);
    assert_eq!(default_cfg.resolve_presentation(639.9), SheetPresentation::Sheet);
    assert_eq!(default_cfg.resolve_presentation(640.0), SheetPresentation::Dialog);
    assert_eq!(default_cfg.resolve_presentation(1280.0), SheetPresentation::Dialog);

    let pop_cfg = SheetConfig::default().desktop_presentation(SheetDesktopPresentation::Popover);
    assert_eq!(pop_cfg.resolve_presentation(500.0), SheetPresentation::Sheet);
    assert_eq!(pop_cfg.resolve_presentation(800.0), SheetPresentation::Popover);

    let keep_sheet = SheetConfig::default().desktop_presentation(SheetDesktopPresentation::Sheet);
    assert_eq!(keep_sheet.resolve_presentation(1440.0), SheetPresentation::Sheet);
}

#[test]
fn slow_drag_between_medium_and_large_snaps_to_nearest_detent() {
    let m = phone_metrics();
    let mut s = SheetState::new();
    drop(s.open_at(SheetDetent::Medium));

    // Midpoint between 422 and 773 is 597.5 (need upward drag >= 175.5 pt).
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    assert!(s.is_dragging());
    drop(s.step(SheetEvent::DragMove { dy: -210.0, metrics: m, now: 1.0 }));
    assert_eq!(s.scrim_opacity(m), 1.0);
    // Pause > STALE_VELOCITY_DT so velocity decays to 0.
    let fx = collect(s.step(SheetEvent::DragEnd { dy: -210.0, metrics: m, now: 1.5 }));
    assert_eq!(fx, vec![SheetEffect::DetentChanged(SheetDetent::Large), SheetEffect::Snapped(SheetDetent::Large)]);
    assert_eq!(s.detent(), SheetDetent::Large);
    assert!(!s.is_dragging());

    // Small downward drag from Large snaps back to Large.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 2.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 90.0, metrics: m, now: 3.0 }));
    let fx2 = collect(s.step(SheetEvent::DragEnd { dy: 90.0, metrics: m, now: 3.5 }));
    assert_eq!(fx2, vec![SheetEffect::Snapped(SheetDetent::Large)]);
    assert_eq!(s.detent(), SheetDetent::Large);

    // Past midpoint downward snaps to Medium without dismissing.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 4.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 240.0, metrics: m, now: 5.0 }));
    let fx3 = collect(s.step(SheetEvent::DragEnd { dy: 240.0, metrics: m, now: 5.5 }));
    assert_eq!(fx3, vec![SheetEffect::DetentChanged(SheetDetent::Medium), SheetEffect::Snapped(SheetDetent::Medium)]);
    assert_eq!(s.detent(), SheetDetent::Medium);
}

#[test]
fn slow_drag_past_dismiss_fraction_dismisses_and_fades_scrim() {
    let m = phone_metrics();
    let mut s = SheetState::new();
    drop(s.open_at(SheetDetent::Medium));
    // medium_height = 422.0; dismiss_fraction = 0.35 -> cutoff at dy >= 147.7.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 211.0, metrics: m, now: 1.0 }));
    assert!((s.scrim_opacity(m) - 0.5).abs() < 0.02);

    let fx = collect(s.step(SheetEvent::DragEnd { dy: 211.0, metrics: m, now: 1.5 }));
    assert_eq!(fx, vec![SheetEffect::Dismissed]);
    assert!(!s.is_open());
    assert_eq!(s.scrim_opacity(m), 0.0);
}

#[test]
fn fast_flick_velocity_steps_detents_and_dismisses() {
    let m = phone_metrics();
    let mut s = SheetState::new();
    drop(s.open_at(SheetDetent::Medium));

    // Fast upward flick (-40 pt in 0.05 s = -800 pt/s) expands to Large.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    drop(s.step(SheetEvent::DragMove { dy: -40.0, metrics: m, now: 0.05 }));
    let fx = collect(s.step(SheetEvent::DragEnd { dy: -40.0, metrics: m, now: 0.06 }));
    assert_eq!(fx, vec![SheetEffect::DetentChanged(SheetDetent::Large), SheetEffect::Snapped(SheetDetent::Large)]);

    // Fast downward flick from Large (+50 pt in 0.05 s = +1000 pt/s, still above Medium height)
    // steps down to Medium first rather than unexpectedly dismissing.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 1.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 50.0, metrics: m, now: 1.05 }));
    let fx2 = collect(s.step(SheetEvent::DragEnd { dy: 50.0, metrics: m, now: 1.06 }));
    assert_eq!(fx2, vec![SheetEffect::DetentChanged(SheetDetent::Medium), SheetEffect::Snapped(SheetDetent::Medium)]);

    // Fast downward flick from Medium (+50 pt in 0.05 s = +1000 pt/s >= 600) dismisses.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 2.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 50.0, metrics: m, now: 2.05 }));
    let fx3 = collect(s.step(SheetEvent::DragEnd { dy: 50.0, metrics: m, now: 2.06 }));
    assert_eq!(fx3, vec![SheetEffect::Dismissed]);
    assert!(!s.is_open());
}

#[test]
fn non_dismissible_sheet_rubber_bands_and_never_dismisses() {
    let m = phone_metrics();
    let cfg = SheetConfig::default().dismissible(false);
    let mut s = SheetState::with_config(cfg);
    drop(s.open_at(SheetDetent::Medium));

    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 300.0, metrics: m, now: 0.1 }));
    let visual = s.visual_drag_dy(m);
    assert!(visual > 0.0 && visual < MAX_RUBBER_BAND, "expected rubber band, got {visual}");
    assert_eq!(s.scrim_opacity(m), 1.0);

    let fx = collect(s.step(SheetEvent::DragEnd { dy: 300.0, metrics: m, now: 0.11 }));
    assert_eq!(fx, vec![SheetEffect::Snapped(SheetDetent::Medium)]);
    assert!(s.is_open());
}

#[test]
fn drag_cancel_restores_pre_drag_detent() {
    let m = phone_metrics();
    let mut s = SheetState::new();
    drop(s.open_at(SheetDetent::Medium));
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 280.0, metrics: m, now: 0.2 }));
    let fx = collect(s.step(SheetEvent::DragCancel));
    assert_eq!(fx, vec![SheetEffect::Snapped(SheetDetent::Medium)]);
    assert!(s.is_open());
    assert!(!s.is_dragging());
    assert_eq!(s.visual_drag_dy(m), 0.0);
}

#[test]
fn upward_drag_above_large_applies_rubber_band() {
    let m = phone_metrics();
    let mut s = SheetState::new();
    drop(s.open_at(SheetDetent::Large));
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    drop(s.step(SheetEvent::DragMove { dy: -200.0, metrics: m, now: 0.1 }));
    let visual = s.visual_drag_dy(m);
    assert!(visual < 0.0 && visual > -MAX_RUBBER_BAND, "expected top rubber band, got {visual}");
}

#[test]
fn horizontal_safe_area_insets_and_sanitization() {
    let cfg = SheetConfig::default();
    let m = SheetMetrics::new((844.0, 390.0), [0.0, 18.0, 21.0, 59.0], 0.0);
    assert_eq!(m.safe_top, 0.0);
    assert_eq!(m.safe_right, 18.0);
    assert_eq!(m.safe_bottom, 21.0);
    assert_eq!(m.safe_left, 59.0);

    let layout = m.layout(SheetDetent::Medium, &cfg);
    assert_eq!(layout.content_left_padding, 59.0);
    assert_eq!(layout.content_right_padding, 18.0);
    assert_eq!(layout.content_bottom_padding, 21.0);

    let bad = SheetMetrics::new((844.0, 390.0), [f32::INFINITY, f32::NAN, -5.0, -12.0], 0.0);
    assert_eq!((bad.safe_top, bad.safe_right, bad.safe_bottom, bad.safe_left), (0.0, 0.0, 0.0, 0.0));
    let bad_layout = bad.layout(SheetDetent::Medium, &cfg);
    assert_eq!(
        (bad_layout.content_left_padding, bad_layout.content_right_padding, bad_layout.content_bottom_padding),
        (0.0, 0.0, 0.0)
    );
}

#[test]
fn directly_mutated_config_and_metrics_never_panic_or_invert() {
    // `large_fraction` guards against corrupted `medium_fraction` and preserves `large >= lo`.
    let mut cfg_nan = SheetConfig::default();
    cfg_nan.medium_fraction = f32::NAN;
    let cfg_nan = cfg_nan.large_fraction(0.2);
    assert_eq!(cfg_nan.large_fraction, DEFAULT_MEDIUM_FRACTION);

    let mut cfg_hi = SheetConfig::default();
    cfg_hi.medium_fraction = 1.5;
    let cfg_hi = cfg_hi.large_fraction(f32::NAN);
    assert_eq!(cfg_hi.large_fraction, 0.95);

    // Directly mutated non-finite / negative metrics and inverted fractions stay ordered and finite.
    let mut bad_cfg = SheetConfig::default();
    bad_cfg.medium_fraction = 0.9;
    bad_cfg.large_fraction = 0.2;
    bad_cfg.top_margin = f32::NAN;
    let bad_metrics = SheetMetrics {
        viewport_width: f32::NAN,
        viewport_height: 800.0,
        safe_top: f32::INFINITY,
        safe_right: -10.0,
        safe_bottom: f32::NAN,
        safe_left: f32::NEG_INFINITY,
        keyboard_inset: -20.0,
    };
    let layout = bad_metrics.layout(SheetDetent::Large, &bad_cfg);
    assert_eq!(layout.max_height, 800.0);
    assert!((layout.medium_height - 720.0).abs() < 0.01);
    assert!((layout.large_height - 720.0).abs() < 0.01);
    assert_eq!(layout.bottom_offset, 0.0);
    assert_eq!(layout.content_left_padding, 0.0);
    assert_eq!(layout.content_right_padding, 0.0);
    assert_eq!(layout.content_bottom_padding, 0.0);
    assert_eq!(SheetDetent::Medium.height(bad_metrics, &bad_cfg), layout.medium_height);
    assert_eq!(SheetDetent::Large.height(bad_metrics, &bad_cfg), layout.large_height);

    let nan_metrics = SheetMetrics {
        viewport_width: 0.0,
        viewport_height: f32::NAN,
        safe_top: f32::MAX,
        safe_right: 0.0,
        safe_bottom: 0.0,
        safe_left: 0.0,
        keyboard_inset: f32::MAX,
    };
    let mut nan_cfg = SheetConfig::default();
    nan_cfg.medium_fraction = f32::NAN;
    nan_cfg.large_fraction = f32::INFINITY;
    assert_eq!(nan_metrics.max_sheet_height(f32::MAX), 0.0);
    assert_eq!(SheetDetent::Large.height(nan_metrics, &nan_cfg), 0.0);
    let nan_layout = nan_metrics.layout(SheetDetent::Medium, &nan_cfg);
    assert_eq!(nan_layout.medium_height, 0.0);
    assert_eq!(nan_layout.large_height, 0.0);
    assert_eq!(nan_layout.max_height, 0.0);
}

#[test]
fn record_velocity_ignores_non_monotonic_timestamps() {
    let mut s = SheetState::new();
    let m = phone_metrics();
    drop(s.open());
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 1.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 20.0, metrics: m, now: 1.02 }));
    let v_before = match s.phase() {
        SheetPhase::Dragging { velocity_y, .. } => velocity_y,
        other => panic!("expected dragging, got {other:?}"),
    };
    assert!((v_before - 1000.0).abs() < 1e-2);
    assert_eq!(s.last_time, 1.02);
    assert_eq!(s.last_dy, 20.0);

    // Backward and NaN timestamps (mapped to 0.0) must not rewind `last_time` or corrupt velocity.
    drop(s.step(SheetEvent::DragMove { dy: 35.0, metrics: m, now: 0.5 }));
    drop(s.step(SheetEvent::DragMove { dy: 40.0, metrics: m, now: f64::NAN }));
    assert_eq!(s.last_time, 1.02);
    assert_eq!(s.last_dy, 20.0);
    let v_after = match s.phase() {
        SheetPhase::Dragging { velocity_y, .. } => velocity_y,
        other => panic!("expected dragging, got {other:?}"),
    };
    assert_eq!(v_after, v_before);
    assert_eq!(s.record_velocity(50.0, f64::NAN, v_before), v_before);
    assert_eq!(s.last_time, 1.02);
}
#[test]
fn sheet_records_last_release_velocity_and_clears_on_cancel_or_open() {
    let m = SheetMetrics::new((400.0, 800.0), [0.0; 4], 0.0);
    let mut s = SheetState::new();
    drop(s.open());
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 1.0 }));
    drop(s.step(SheetEvent::DragMove { dy: 20.0, metrics: m, now: 1.04 }));
    drop(s.step(SheetEvent::DragEnd { dy: 25.0, metrics: m, now: 1.06 }));
    assert!(s.last_release_velocity() > 100.0 && s.last_release_velocity().is_finite());

    drop(s.step(SheetEvent::DragStart { metrics: m, now: 2.0 }));
    assert_eq!(s.last_release_velocity(), 0.0);
    drop(s.step(SheetEvent::DragMove { dy: 20.0, metrics: m, now: 2.02 }));
    drop(s.step(SheetEvent::DragCancel));
    assert_eq!(s.last_release_velocity(), 0.0);
}

#[test]
fn seed_drag_offset_preserves_position_velocity_and_release_outcome() {
    let m = SheetMetrics::new((400.0, 800.0), [0.0; 4], 0.0);
    let mut s = SheetState::new();
    drop(s.open());

    // No-op when not dragging.
    s.seed_drag_offset(80.0);
    assert_eq!(s.visual_drag_dy(m), 0.0);

    // Seed mid-settle below Medium (400 pt; dismiss cutoff is 35% = 140 pt).
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 1.0 }));
    s.seed_drag_offset(120.0);
    s.seed_drag_offset(f32::NAN);
    s.seed_drag_offset(f32::INFINITY);
    assert!((s.visual_drag_dy(m) - 120.0).abs() < 1e-4);
    assert!((s.scrim_opacity(m) - 0.7).abs() < 1e-4);

    // First move computes velocity from the gesture delta (10 pt), not from 130 pt.
    drop(s.step(SheetEvent::DragMove { dy: 10.0, metrics: m, now: 1.02 }));
    assert!((s.visual_drag_dy(m) - 130.0).abs() < 1e-4);
    let v = match s.phase() {
        SheetPhase::Dragging { velocity_y, .. } => velocity_y,
        other => panic!("expected dragging, got {other:?}"),
    };
    assert!((v - 500.0).abs() < 1e-2, "got velocity {v}");

    // Dragging 30 pt past the 120 pt catch point crosses the 140 pt dismiss cutoff.
    drop(s.step(SheetEvent::DragMove { dy: 30.0, metrics: m, now: 1.04 }));
    let fx = collect(s.step(SheetEvent::DragEnd { dy: 30.0, metrics: m, now: 1.5 }));
    assert_eq!(fx, vec![SheetEffect::Dismissed]);

    // Upward catch + drag crosses the Medium (400) / Large (736) midpoint (568).
    drop(s.open_at(SheetDetent::Medium));
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 2.0 }));
    s.seed_drag_offset(-100.0);
    drop(s.step(SheetEvent::DragMove { dy: -90.0, metrics: m, now: 2.05 }));
    let fx = collect(s.step(SheetEvent::DragEnd { dy: -90.0, metrics: m, now: 2.5 }));
    assert_eq!(fx, vec![SheetEffect::DetentChanged(SheetDetent::Large), SheetEffect::Snapped(SheetDetent::Large)]);

    // Cancel clears the seeded base offset for subsequent drags.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 3.0 }));
    s.seed_drag_offset(75.0);
    drop(s.step(SheetEvent::DragCancel));
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 4.0 }));
    assert_eq!(s.visual_drag_dy(m), 0.0);
    drop(s.step(SheetEvent::DragMove { dy: 12.0, metrics: m, now: 4.02 }));
    assert!((s.visual_drag_dy(m) - 12.0).abs() < 1e-4);
}

#[test]
fn seed_drag_offset_handles_rubber_band_and_spring_overshoot_without_jump() {
    let m = SheetMetrics::new((390.0, 844.0), [0.0; 4], 0.0);
    let mut s = SheetState::with_config(SheetConfig::default().dismissible(false));
    drop(s.open_at(SheetDetent::Medium));

    // Caught past MAX_RUBBER_BAND (56 pt) after a fast downward release overshoot.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 0.0 }));
    s.seed_drag_offset(58.5);
    assert!((s.visual_drag_dy(m) - 58.5).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: 20.0, metrics: m, now: 0.02 }));
    assert!((s.visual_drag_dy(m) - 58.5).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: -15.0, metrics: m, now: 0.04 }));
    assert!((s.visual_drag_dy(m) - 43.5).abs() < 1e-4);
    drop(s.step(SheetEvent::DragCancel));

    // Caught inside the rubber-band zone stays continuous and bounded below MAX_RUBBER_BAND.
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 1.0 }));
    s.seed_drag_offset(28.0);
    assert!((s.visual_drag_dy(m) - 28.0).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: 28.0, metrics: m, now: 1.02 }));
    assert!((s.visual_drag_dy(m) - 42.0).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: -10.0, metrics: m, now: 1.04 }));
    assert!((s.visual_drag_dy(m) - 18.0).abs() < 1e-4);
    drop(s.step(SheetEvent::DragCancel));

    // Caught above the Large ceiling overshoot is symmetric.
    drop(s.set_detent(SheetDetent::Large));
    drop(s.step(SheetEvent::DragStart { metrics: m, now: 2.0 }));
    s.seed_drag_offset(-64.0);
    assert!((s.visual_drag_dy(m) + 64.0).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: -10.0, metrics: m, now: 2.02 }));
    assert!((s.visual_drag_dy(m) + 64.0).abs() < 1e-4);
    drop(s.step(SheetEvent::DragMove { dy: 20.0, metrics: m, now: 2.04 }));
    assert!((s.visual_drag_dy(m) + 44.0).abs() < 1e-4);
}