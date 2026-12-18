use super::*;

fn bounds(leading: usize, trailing: usize, cfg: &SwipeConfig) -> SwipeRowBounds {
    SwipeRowBounds::new(360.0, leading, trailing, cfg)
}

fn collect<Id>(fx: Effects<SwipeEffect<Id>>) -> Vec<SwipeEffect<Id>> {
    fx.into_iter().collect()
}

#[test]
fn leading_and_trailing_reveal_threshold_snaps_open_or_closed() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(1, 2, s.config()); // leading = 76, trailing = 152

    // Leading below threshold (45% of 76 = 34.2) snaps closed.
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 25.0, bounds: b, now: 0.5 }));
    assert_eq!(s.offset_for(&1), 25.0);
    let fx = collect(s.step(SwipeEvent::DragEnd { id: 1, logical_dx: 25.0, bounds: b, now: 0.8 }));
    assert_eq!(fx, vec![]);
    assert_eq!(s.open_row(), None);
    assert_eq!(s.offset_for(&1), 0.0);

    // Leading past threshold snaps open to 76.0.
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 1.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 50.0, bounds: b, now: 1.5 }));
    let fx2 = collect(s.step(SwipeEvent::DragEnd { id: 1, logical_dx: 50.0, bounds: b, now: 1.8 }));
    assert_eq!(fx2, vec![SwipeEffect::Opened { id: 1, side: SwipeSide::Leading }]);
    assert_eq!(s.open_row(), Some((&1, SwipeSide::Leading)));
    assert_eq!(s.offset_for(&1), 76.0);
    assert_eq!(s.physical_offset_for(&1, false), 76.0);
    assert_eq!(s.physical_offset_for(&1, true), -76.0);

    // Starting a drag on row 2 automatically closes row 1.
    let start_r2 = collect(s.step(SwipeEvent::DragStart { id: 2, bounds: b, now: 2.0 }));
    assert_eq!(start_r2, vec![SwipeEffect::Closed(1)]);
    assert!(!s.is_open(&1));

    // Trailing past threshold (45% of 152 = 68.4) snaps open to -152.0.
    drop(s.step(SwipeEvent::DragMove { id: 2, logical_dx: -90.0, bounds: b, now: 2.5 }));
    let fx3 = collect(s.step(SwipeEvent::DragEnd { id: 2, logical_dx: -90.0, bounds: b, now: 2.8 }));
    assert_eq!(fx3, vec![SwipeEffect::Opened { id: 2, side: SwipeSide::Trailing }]);
    assert_eq!(s.open_row(), Some((&2, SwipeSide::Trailing)));
    assert_eq!(s.offset_for(&2), -152.0);
}

#[test]
fn full_swipe_arms_haptic_latch_once_disarms_with_hysteresis_and_commits() {
    let mut s = SwipeState::<&'static str>::new();
    let b = bounds(1, 1, s.config()); // row = 360, arm = 223.2, disarm = 201.6
    let arm = b.full_swipe_distance(s.config(), SwipeSide::Trailing);
    let disarm = b.full_swipe_disarm_distance(s.config(), SwipeSide::Trailing);
    assert!((arm - 223.2).abs() < 0.1);
    assert!(disarm < arm);

    drop(s.step(SwipeEvent::DragStart { id: "m1", bounds: b, now: 0.0 }));
    // Below arm: no effect.
    let f0 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -180.0, bounds: b, now: 0.05 }));
    assert!(f0.is_empty());
    assert_eq!(s.armed_side(&"m1"), None);

    // Cross past arm: emits FullSwipeArmed once.
    let f1 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -230.0, bounds: b, now: 0.10 }));
    assert_eq!(f1, vec![SwipeEffect::FullSwipeArmed { id: "m1", side: SwipeSide::Trailing }]);
    assert_eq!(s.armed_side(&"m1"), Some(SwipeSide::Trailing));

    // Moving further or hovering inside hysteresis band does NOT re-emit or disarm.
    let f2 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -260.0, bounds: b, now: 0.15 }));
    assert!(f2.is_empty());
    let f3 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -(arm - 5.0), bounds: b, now: 0.20 }));
    assert!(f3.is_empty());
    assert_eq!(s.armed_side(&"m1"), Some(SwipeSide::Trailing));

    // Pulling back below disarm threshold disarms once.
    let f4 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -(disarm - 10.0), bounds: b, now: 0.25 }));
    assert_eq!(f4, vec![SwipeEffect::FullSwipeDisarmed { id: "m1", side: SwipeSide::Trailing }]);
    assert_eq!(s.armed_side(&"m1"), None);

    // Crossing again re-arms once, then releasing commits first trailing action and closes row.
    let f5 = collect(s.step(SwipeEvent::DragMove { id: "m1", logical_dx: -245.0, bounds: b, now: 0.30 }));
    assert_eq!(f5, vec![SwipeEffect::FullSwipeArmed { id: "m1", side: SwipeSide::Trailing }]);
    let f6 = collect(s.step(SwipeEvent::DragEnd { id: "m1", logical_dx: -245.0, bounds: b, now: 0.35 }));
    assert_eq!(f6, vec![SwipeEffect::Committed { id: "m1", side: SwipeSide::Trailing }]);
    assert_eq!(s.open_row(), None);
    assert_eq!(s.offset_for(&"m1"), 0.0);
}

#[test]
fn side_without_actions_does_not_slide_and_disabled_full_swipe_rubber_bands() {
    let cfg = SwipeConfig::default().leading_full_swipe(false);
    let mut s = SwipeState::<u32>::with_config(cfg);
    let b = bounds(1, 0, s.config()); // leading only, no full swipe

    drop(s.step(SwipeEvent::DragStart { id: 7, bounds: b, now: 0.0 }));
    // Swiping toward empty trailing side clamps to 0.
    drop(s.step(SwipeEvent::DragMove { id: 7, logical_dx: -120.0, bounds: b, now: 0.1 }));
    assert_eq!(s.offset_for(&7), 0.0);

    // Overswiping leading without full-swipe rubber-bands past 76.0 and snaps open (never commits).
    let fx_move = collect(s.step(SwipeEvent::DragMove { id: 7, logical_dx: 300.0, bounds: b, now: 0.2 }));
    assert!(fx_move.is_empty());
    let off = s.offset_for(&7);
    assert!(off > 76.0 && off < 76.0 + DEFAULT_OVERSWIPE_LIMIT, "got {off}");
    let fx_end = collect(s.step(SwipeEvent::DragEnd { id: 7, logical_dx: 300.0, bounds: b, now: 0.5 }));
    assert_eq!(fx_end, vec![SwipeEffect::Opened { id: 7, side: SwipeSide::Leading }]);
    assert_eq!(s.offset_for(&7), 76.0);
}

#[test]
fn fast_flick_opens_and_closes_already_open_row() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(2, 0, s.config()); // leading = 152

    // Fast flick open (+20 pt in 0.03 s = 666 pt/s >= 300) even though below 45% of 152.
    drop(s.step(SwipeEvent::DragStart { id: 3, bounds: b, now: 0.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 3, logical_dx: 20.0, bounds: b, now: 0.03 }));
    let fx = collect(s.step(SwipeEvent::DragEnd { id: 3, logical_dx: 20.0, bounds: b, now: 0.04 }));
    assert_eq!(fx, vec![SwipeEffect::Opened { id: 3, side: SwipeSide::Leading }]);
    assert_eq!(s.offset_for(&3), 152.0);

    // Fast flick back closed (-30 pt in 0.03 s = -1000 pt/s).
    drop(s.step(SwipeEvent::DragStart { id: 3, bounds: b, now: 1.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 3, logical_dx: -30.0, bounds: b, now: 1.03 }));
    let fx2 = collect(s.step(SwipeEvent::DragEnd { id: 3, logical_dx: -30.0, bounds: b, now: 1.04 }));
    assert_eq!(fx2, vec![SwipeEffect::Closed(3)]);
    assert_eq!(s.open_row(), None);
}

#[test]
fn drag_cancel_disarms_latch_and_restores_previous_state() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(1, 1, s.config());

    // Cancel from closed armed drag returns to Closed without committing.
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 260.0, bounds: b, now: 0.1 }));
    assert_eq!(s.armed_side(&1), Some(SwipeSide::Leading));
    let fx = collect(s.step(SwipeEvent::DragCancel { id: 1 }));
    assert_eq!(fx, vec![SwipeEffect::FullSwipeDisarmed { id: 1, side: SwipeSide::Leading }]);
    assert_eq!(s.open_row(), None);

    // Cancel from open row restores Open on that side.
    drop(s.step(SwipeEvent::Open { id: 1, side: SwipeSide::Trailing, width: 76.0 }));
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 1.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 50.0, bounds: b, now: 1.1 }));
    let fx2 = collect(s.step(SwipeEvent::DragCancel { id: 1 }));
    assert!(fx2.is_empty());
    assert_eq!(s.open_row(), Some((&1, SwipeSide::Trailing)));
    assert_eq!(s.offset_for(&1), -76.0);
}

#[test]
fn context_menu_closes_open_swipe_and_vice_versa() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(1, 1, s.config());

    drop(s.step(SwipeEvent::Open { id: 1, side: SwipeSide::Leading, width: 76.0 }));
    let fx = collect(s.open_context_menu(2, [120.0, 240.0]));
    assert_eq!(fx, vec![SwipeEffect::Closed(1), SwipeEffect::ContextMenuOpened(2)]);
    assert_eq!(s.open_row(), None);
    assert_eq!(s.context_menu_for(&2), Some([120.0, 240.0]));

    // Opening a swipe drag dismisses the open context menu.
    let fx2 = collect(s.step(SwipeEvent::DragStart { id: 3, bounds: b, now: 0.0 }));
    assert_eq!(fx2, vec![SwipeEffect::ContextMenuClosed(2)]);
    assert!(s.context_menu().is_none());

    // Closing empty context menu is a no-op.
    assert!(collect(s.close_context_menu()).is_empty());
}

#[test]
fn jump_past_full_swipe_on_drag_end_arms_and_commits() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(1, 0, s.config());
    drop(s.step(SwipeEvent::DragStart { id: 5, bounds: b, now: 0.0 }));
    let fx = collect(s.step(SwipeEvent::DragEnd { id: 5, logical_dx: 280.0, bounds: b, now: 0.1 }));
    assert_eq!(
        fx,
        vec![
            SwipeEffect::FullSwipeArmed { id: 5, side: SwipeSide::Leading },
            SwipeEffect::Committed { id: 5, side: SwipeSide::Leading },
        ]
    );
    assert_eq!(s.open_row(), None);
}

#[test]
fn record_velocity_ignores_non_monotonic_timestamps() {
    let mut s = SwipeState::<u32>::new();
    let b = bounds(1, 0, s.config());
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 1.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 20.0, bounds: b, now: 1.02 }));
    let v_before = match s.phase() {
        &SwipePhase::Dragging { velocity, .. } => velocity,
        other => panic!("expected dragging, got {other:?}"),
    };
    assert!((v_before - 1000.0).abs() < 1e-2);
    assert_eq!(s.last_time, 1.02);
    assert_eq!(s.last_dx, 20.0);

    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 35.0, bounds: b, now: 0.5 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 40.0, bounds: b, now: f64::NAN }));
    assert_eq!(s.last_time, 1.02);
    assert_eq!(s.last_dx, 20.0);
    let v_after = match s.phase() {
        &SwipePhase::Dragging { velocity, .. } => velocity,
        other => panic!("expected dragging, got {other:?}"),
    };
    assert_eq!(v_after, v_before);
    assert_eq!(s.record_velocity(50.0, f64::NAN, v_before), v_before);
    assert_eq!(s.last_time, 1.02);
}

#[test]
fn full_swipe_distance_replaces_fraction_and_tray_floor_with_hysteresis() {
    // Defaults stay unchanged: fraction-based with tray + 24 pt floor and flick-commit off.
    let def = SwipeConfig::default();
    assert_eq!(def.full_swipe_distance, None);
    assert_eq!(def.flick_commit_velocity, None);
    assert_eq!(def.flick_commit_min_distance, DEFAULT_FLICK_COMMIT_MIN_DISTANCE);
    let phone_default = SwipeRowBounds::new(390.0, 1, 2, &def);
    assert!((phone_default.full_swipe_distance(&def, SwipeSide::Leading) - 390.0 * 0.62).abs() < 0.1);
    let min_frac = SwipeConfig::default().full_swipe_fraction(0.25);
    assert!((phone_default.full_swipe_distance(&min_frac, SwipeSide::Leading) - 100.0).abs() < 0.1);

    // Point override replaces both fraction and tray floor on leading (76 pt) and trailing (152 pt).
    let cfg = SwipeConfig::default().full_swipe_distance(Some(64.0));
    let mut s = SwipeState::<u32>::with_config(cfg);
    let b = SwipeRowBounds::new(390.0, 1, 2, s.config());
    assert_eq!(b.full_swipe_distance(s.config(), SwipeSide::Leading), 64.0);
    assert_eq!(b.full_swipe_distance(s.config(), SwipeSide::Trailing), 64.0);

    // Hysteresis stays below arm even when arm < tray width, and stays independent of row width.
    let disarm = b.full_swipe_disarm_distance(s.config(), SwipeSide::Leading);
    let wide = SwipeRowBounds::new(1200.0, 1, 2, s.config());
    assert!((disarm - 64.0 * (1.0 - DEFAULT_FULL_SWIPE_HYSTERESIS)).abs() < 1e-3);
    assert!((wide.full_swipe_disarm_distance(s.config(), SwipeSide::Leading) - disarm).abs() < 1e-3);

    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
    assert!(collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 63.0, bounds: b, now: 0.1 })).is_empty());
    assert_eq!(
        collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 64.0, bounds: b, now: 0.2 })),
        vec![SwipeEffect::FullSwipeArmed { id: 1, side: SwipeSide::Leading }],
    );
    // Inside hysteresis band stays armed; below disarm disarms once.
    assert!(collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 61.0, bounds: b, now: 0.3 })).is_empty());
    assert_eq!(s.armed_side(&1), Some(SwipeSide::Leading));
    assert_eq!(
        collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 58.0, bounds: b, now: 0.4 })),
        vec![SwipeEffect::FullSwipeDisarmed { id: 1, side: SwipeSide::Leading }],
    );
    assert_eq!(
        collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 66.0, bounds: b, now: 0.5 })),
        vec![SwipeEffect::FullSwipeArmed { id: 1, side: SwipeSide::Leading }],
    );
    assert_eq!(
        collect(s.step(SwipeEvent::DragEnd { id: 1, logical_dx: 66.0, bounds: b, now: 0.6 })),
        vec![SwipeEffect::Committed { id: 1, side: SwipeSide::Leading }],
    );

    // Dragging an already-open row (76 pt > 64 pt) backward to close must not arm full-swipe.
    drop(s.step(SwipeEvent::Open { id: 2, side: SwipeSide::Leading, width: 76.0 }));
    drop(s.step(SwipeEvent::DragStart { id: 2, bounds: b, now: 1.0 }));
    assert!(collect(s.step(SwipeEvent::DragMove { id: 2, logical_dx: -6.0, bounds: b, now: 1.1 })).is_empty());
    assert_eq!(s.armed_side(&2), None);
    let fx_close = collect(s.step(SwipeEvent::DragEnd { id: 2, logical_dx: -60.0, bounds: b, now: 1.2 }));
    assert_eq!(fx_close, vec![SwipeEffect::Closed(2)]);

    // Narrow row still caps at 90% of row width; invalid point overrides fall back to fraction + floor.
    let narrow = SwipeRowBounds::new(50.0, 1, 0, s.config());
    assert!((narrow.full_swipe_distance(s.config(), SwipeSide::Leading) - 45.0).abs() < 1e-3);
    for bad in [None, Some(0.0), Some(-12.0), Some(f32::NAN), Some(f32::INFINITY)] {
        let mut mutated = SwipeConfig::default();
        mutated.full_swipe_distance = bad;
        assert!((phone_default.full_swipe_distance(&mutated, SwipeSide::Leading) - 390.0 * 0.62).abs() < 0.1);
        assert_eq!(SwipeConfig::default().full_swipe_distance(bad).full_swipe_distance, None);
    }
}

#[test]
fn flick_commit_commits_with_arm_effect_once_velocity_and_min_travel_pass() {
    let cfg = SwipeConfig::default()
        .full_swipe_distance(Some(64.0))
        .flick_commit_velocity(Some(500.0))
        .trailing_full_swipe(false);
    let mut s = SwipeState::<u32>::with_config(cfg);
    let b = SwipeRowBounds::new(390.0, 1, 1, s.config());

    // 1. Fast flick below min distance (18 < 24 pt) does not commit; snaps tray open.
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 18.0, bounds: b, now: 0.02 }));
    let fx_short = collect(s.step(SwipeEvent::DragEnd { id: 1, logical_dx: 18.0, bounds: b, now: 0.03 }));
    assert_eq!(fx_short, vec![SwipeEffect::Opened { id: 1, side: SwipeSide::Leading }]);
    drop(s.close());

    // 2. Fast flick at/above min distance (28 >= 24 pt, 933 pt/s >= 500) commits with arm + commit effects.
    drop(s.step(SwipeEvent::DragStart { id: 2, bounds: b, now: 1.0 }));
    assert!(collect(s.step(SwipeEvent::DragMove { id: 2, logical_dx: 28.0, bounds: b, now: 1.03 })).is_empty());
    let fx_flick = collect(s.step(SwipeEvent::DragEnd { id: 2, logical_dx: 28.0, bounds: b, now: 1.04 }));
    assert_eq!(
        fx_flick,
        vec![
            SwipeEffect::FullSwipeArmed { id: 2, side: SwipeSide::Leading },
            SwipeEffect::Committed { id: 2, side: SwipeSide::Leading },
        ]
    );
    assert_eq!(s.open_row(), None);

    // 3. Fast flick paused before release (> STALE_VELOCITY_DT) does not flick-commit.
    drop(s.step(SwipeEvent::DragStart { id: 3, bounds: b, now: 2.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 3, logical_dx: 28.0, bounds: b, now: 2.03 }));
    let fx_paused = collect(s.step(SwipeEvent::DragEnd { id: 3, logical_dx: 28.0, bounds: b, now: 2.30 }));
    assert!(fx_paused.is_empty());
    assert_eq!(s.open_row(), None);

    // 4. Side with full-swipe disabled never flick-commits (only snaps tray open).
    drop(s.step(SwipeEvent::DragStart { id: 4, bounds: b, now: 3.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 4, logical_dx: -36.0, bounds: b, now: 3.03 }));
    let fx_trail = collect(s.step(SwipeEvent::DragEnd { id: 4, logical_dx: -36.0, bounds: b, now: 3.04 }));
    assert_eq!(fx_trail, vec![SwipeEffect::Opened { id: 4, side: SwipeSide::Trailing }]);

    // 5. Flicking across zero from an open trailing row by only 8 pt into leading does not commit leading.
    drop(s.step(SwipeEvent::DragStart { id: 4, bounds: b, now: 4.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 4, logical_dx: 84.0, bounds: b, now: 4.04 }));
    let fx_cross = collect(s.step(SwipeEvent::DragEnd { id: 4, logical_dx: 84.0, bounds: b, now: 4.05 }));
    assert_eq!(fx_cross, vec![SwipeEffect::Opened { id: 4, side: SwipeSide::Leading }]);

    // 6. Small nudge from an already-open leading row (+4 pt fast) does not commit (signed_dx < 24).
    drop(s.step(SwipeEvent::DragStart { id: 4, bounds: b, now: 5.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 4, logical_dx: 4.0, bounds: b, now: 5.004 }));
    let fx_nudge = collect(s.step(SwipeEvent::DragEnd { id: 4, logical_dx: 4.0, bounds: b, now: 5.01 }));
    assert!(fx_nudge.is_empty());
    assert_eq!(s.open_row(), Some((&4, SwipeSide::Leading)));
    drop(s.close());

    // 7. Trailing flick commits when trailing_full_swipe is enabled; min_distance 0 allows short flicks.
    let cfg_both = SwipeConfig::default()
        .full_swipe_distance(Some(64.0))
        .flick_commit_velocity(Some(450.0))
        .flick_commit_min_distance(0.0);
    s.set_config(cfg_both);
    let b_both = SwipeRowBounds::new(390.0, 1, 1, s.config());
    drop(s.step(SwipeEvent::DragStart { id: 5, bounds: b_both, now: 6.0 }));
    drop(s.step(SwipeEvent::DragMove { id: 5, logical_dx: -10.0, bounds: b_both, now: 6.015 }));
    let fx_short_trail = collect(s.step(SwipeEvent::DragEnd { id: 5, logical_dx: -10.0, bounds: b_both, now: 6.02 }));
    assert_eq!(
        fx_short_trail,
        vec![
            SwipeEffect::FullSwipeArmed { id: 5, side: SwipeSide::Trailing },
            SwipeEffect::Committed { id: 5, side: SwipeSide::Trailing },
        ]
    );

    // 8. Non-finite or non-positive flick_commit_velocity disables flick-commit.
    for bad in [None, Some(0.0), Some(-50.0), Some(f32::NAN), Some(f32::INFINITY)] {
        assert_eq!(SwipeConfig::default().flick_commit_velocity(bad).flick_commit_velocity, None);
    }
}

#[test]
fn default_narrow_row_open_drag_keeps_existing_cap_threshold() {
    // Default config (`full_swipe_distance: None`) on a 180 pt row with 2 default actions
    // (tray = 152 pt, 0.9 * row_width = 162 pt < 152 + 24) keeps arming at 162 pt when dragged from open.
    let mut s = SwipeState::<u32>::new();
    let b = SwipeRowBounds::new(180.0, 2, 0, s.config());
    assert!((b.full_swipe_distance(s.config(), SwipeSide::Leading) - 162.0).abs() < 1e-3);

    drop(s.step(SwipeEvent::Open { id: 1, side: SwipeSide::Leading, width: 152.0 }));
    drop(s.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
    assert!(collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 9.0, bounds: b, now: 0.1 })).is_empty());
    assert_eq!(s.armed_side(&1), None);
    assert_eq!(
        collect(s.step(SwipeEvent::DragMove { id: 1, logical_dx: 10.0, bounds: b, now: 0.2 })),
        vec![SwipeEffect::FullSwipeArmed { id: 1, side: SwipeSide::Leading }],
    );
    assert_eq!(
        collect(s.step(SwipeEvent::DragEnd { id: 1, logical_dx: 10.0, bounds: b, now: 0.3 })),
        vec![SwipeEffect::Committed { id: 1, side: SwipeSide::Leading }],
    );
}
