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