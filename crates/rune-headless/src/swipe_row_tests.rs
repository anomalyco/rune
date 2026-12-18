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
fn full_swipe_distance_in_points_replaces_fraction_and_tray_floor() {
    // Exhaustive literal verifies `SwipeConfig` keeps its existing public field layout.
    let cfg = SwipeConfig {
        action_width: DEFAULT_ACTION_WIDTH,
        reveal_threshold: DEFAULT_REVEAL_THRESHOLD,
        full_swipe_fraction: DEFAULT_FULL_SWIPE_FRACTION,
        full_swipe_hysteresis: DEFAULT_FULL_SWIPE_HYSTERESIS,
        flick_velocity: DEFAULT_SWIPE_VELOCITY,
        leading_full_swipe: true,
        trailing_full_swipe: true,
        overswipe_limit: DEFAULT_OVERSWIPE_LIMIT,
    };
    let b = SwipeRowBounds::new(390.0, 1, 1, &cfg); // tray = 76, default arm = 241.8

    // Default behavior is unchanged when `full_swipe_distance` is unset.
    let default_state = SwipeState::<u32>::with_config(cfg);
    assert_eq!(default_state.full_swipe_distance(), None);
    assert_eq!(
        default_state.full_swipe_distance_for(b, SwipeSide::Leading),
        b.full_swipe_distance(&cfg, SwipeSide::Leading),
    );
    assert_eq!(
        default_state.full_swipe_disarm_distance_for(b, SwipeSide::Leading),
        b.full_swipe_disarm_distance(&cfg, SwipeSide::Leading),
    );

    // 64 pt on a 390 pt row (even below the 76 pt tray width + 24 pt clearance floor).
    let mut s = SwipeState::<u32>::with_config(cfg).with_full_swipe_distance(64.0);
    assert_eq!(s.full_swipe_distance(), Some(64.0));
    assert_eq!(s.full_swipe_distance_for(b, SwipeSide::Leading), 64.0);
    let disarm = s.full_swipe_disarm_distance_for(b, SwipeSide::Leading);
    assert!(
        (disarm - 60.16).abs() < 1e-3,
        "expected ~60.16, got {disarm}"
    );

    // Below 64 pt (60 pt >= 45% of 76 = 34.2) does not arm and snaps tray open.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 0.0,
    }));
    let m0 = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 60.0,
        bounds: b,
        now: 0.6,
    }));
    assert!(m0.is_empty());
    let e0 = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 60.0,
        bounds: b,
        now: 0.8,
    }));
    assert_eq!(
        e0,
        vec![SwipeEffect::Opened {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    drop(s.close());

    // At 64 pt: arms once, holds inside hysteresis band (61 pt), disarms at 59 pt, commits at 64 pt.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 1.0,
    }));
    let m1 = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 64.0,
        bounds: b,
        now: 1.5,
    }));
    assert_eq!(
        m1,
        vec![SwipeEffect::FullSwipeArmed {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    let m2 = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 61.0,
        bounds: b,
        now: 1.6,
    }));
    assert!(m2.is_empty());
    let m3 = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 59.0,
        bounds: b,
        now: 1.7,
    }));
    assert_eq!(
        m3,
        vec![SwipeEffect::FullSwipeDisarmed {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    let m4 = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 64.0,
        bounds: b,
        now: 1.8,
    }));
    assert_eq!(
        m4,
        vec![SwipeEffect::FullSwipeArmed {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    let e1 = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 64.0,
        bounds: b,
        now: 2.0,
    }));
    assert_eq!(
        e1,
        vec![SwipeEffect::Committed {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    assert_eq!(s.open_row(), None);

    // Clamps to row width; zero-width row returns infinity.
    let wide = SwipeState::<u32>::new().with_full_swipe_distance(500.0);
    assert_eq!(wide.full_swipe_distance_for(b, SwipeSide::Leading), 390.0);
    let zero_b = SwipeRowBounds::new(0.0, 1, 0, &cfg);
    assert_eq!(
        wide.full_swipe_distance_for(zero_b, SwipeSide::Leading),
        f32::INFINITY
    );
    assert_eq!(
        wide.full_swipe_disarm_distance_for(zero_b, SwipeSide::Leading),
        f32::INFINITY
    );
}

#[test]
fn full_swipe_flick_commits_with_haptic_and_preserves_tray_open_below_threshold() {
    let cfg = SwipeConfig::default();
    let b = SwipeRowBounds::new(390.0, 1, 1, &cfg); // tray = 76, reveal = 34.2, flick_open = 300

    // Default state: flick-to-commit is disabled so a fast 1200 pt/s flick only opens the tray.
    let mut def = SwipeState::<u32>::new();
    assert_eq!(def.full_swipe_flick_velocity(), None);
    drop(def.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 0.0,
    }));
    drop(def.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 0.02,
    }));
    let fx_def = collect(def.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 0.03,
    }));
    assert_eq!(
        fx_def,
        vec![SwipeEffect::Opened {
            id: 1,
            side: SwipeSide::Leading
        }]
    );

    let mut s = SwipeState::<u32>::new().with_full_swipe_flick(800.0, 24.0);
    assert_eq!(s.full_swipe_flick_velocity(), Some(800.0));
    assert_eq!(s.full_swipe_flick_min_distance(), 24.0);

    // Quick leading flick (24 pt in 0.02 s = 1200 pt/s) arms (haptic) and commits on short drag.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 1.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 1.02,
    }));
    let fx_lead = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 1.03,
    }));
    assert_eq!(
        fx_lead,
        vec![
            SwipeEffect::FullSwipeArmed {
                id: 1,
                side: SwipeSide::Leading
            },
            SwipeEffect::Committed {
                id: 1,
                side: SwipeSide::Leading
            },
        ],
    );
    assert_eq!(s.open_row(), None);

    // Quick trailing flick (-24 pt in 0.02 s = -1200 pt/s) commits trailing action.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 2.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: -24.0,
        bounds: b,
        now: 2.02,
    }));
    let fx_trail = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: -24.0,
        bounds: b,
        now: 2.03,
    }));
    assert_eq!(
        fx_trail,
        vec![
            SwipeEffect::FullSwipeArmed {
                id: 1,
                side: SwipeSide::Trailing
            },
            SwipeEffect::Committed {
                id: 1,
                side: SwipeSide::Trailing
            },
        ],
    );

    // Velocity below commit threshold (600 < 800) but >= 300 still snaps tray open.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 3.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 3.04,
    }));
    let fx_slow = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 3.05,
    }));
    assert_eq!(
        fx_slow,
        vec![SwipeEffect::Opened {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    drop(s.close());

    // Travel below min_distance (16 < 24) at 800 pt/s snaps tray open instead of committing.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 4.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 16.0,
        bounds: b,
        now: 4.02,
    }));
    let fx_short = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 16.0,
        bounds: b,
        now: 4.03,
    }));
    assert_eq!(
        fx_short,
        vec![SwipeEffect::Opened {
            id: 1,
            side: SwipeSide::Leading
        }]
    );

    // Tiny fast nudge (+8 pt) on an already-open row does not commit because travel < 24 pt.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 5.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 8.0,
        bounds: b,
        now: 5.008,
    }));
    let fx_nudge = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 8.0,
        bounds: b,
        now: 5.01,
    }));
    assert!(fx_nudge.is_empty());
    assert_eq!(s.open_row(), Some((&1, SwipeSide::Leading)));

    // Fast reverse flick closes the open row instead of committing.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 6.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: -30.0,
        bounds: b,
        now: 6.02,
    }));
    let fx_close = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: -30.0,
        bounds: b,
        now: 6.03,
    }));
    assert_eq!(fx_close, vec![SwipeEffect::Closed(1)]);

    // Stale velocity after pausing > 0.12 s before release does not flick-commit.
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 7.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 7.02,
    }));
    let fx_stale = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 24.0,
        bounds: b,
        now: 7.25,
    }));
    assert!(fx_stale.is_empty());
    assert_eq!(s.open_row(), None);

    // Side with full swipe disabled never flick-commits; snaps tray open instead.
    let no_full = SwipeRowBounds::new(
        390.0,
        1,
        0,
        &SwipeConfig::default().leading_full_swipe(false),
    );
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: no_full,
        now: 8.0,
    }));
    drop(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 24.0,
        bounds: no_full,
        now: 8.02,
    }));
    let fx_dis = collect(s.step(SwipeEvent::DragEnd {
        id: 1,
        logical_dx: 24.0,
        bounds: no_full,
        now: 8.03,
    }));
    assert_eq!(
        fx_dis,
        vec![SwipeEffect::Opened {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
}

#[test]
fn full_swipe_distance_and_flick_guard_non_finite_zero_and_negative_inputs() {
    let mut s = SwipeState::<u32>::new();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -12.0] {
        s.set_full_swipe_distance(Some(64.0));
        s.set_full_swipe_distance(Some(bad));
        assert_eq!(s.full_swipe_distance(), None, "bad distance={bad}");

        s.set_full_swipe_flick(Some(800.0), 20.0);
        s.set_full_swipe_flick(Some(bad), 20.0);
        assert_eq!(s.full_swipe_flick_velocity(), None, "bad velocity={bad}");
        assert_eq!(s.full_swipe_flick_min_distance(), 0.0);
    }
    for bad_min in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        s.set_full_swipe_flick(Some(800.0), bad_min);
        assert_eq!(s.full_swipe_flick_velocity(), None, "bad min={bad_min}");
    }
    s.set_full_swipe_flick(Some(800.0), -10.0);
    assert_eq!(s.full_swipe_flick_velocity(), Some(800.0));
    assert_eq!(s.full_swipe_flick_min_distance(), 0.0);
}

#[test]
fn closing_open_tray_never_arms_or_commits_when_full_swipe_distance_is_smaller() {
    let cfg = SwipeConfig::default();
    let b = SwipeRowBounds::new(390.0, 1, 1, &cfg); // tray = 76 pt > 64 pt full_swipe_distance
    let mut s = SwipeState::<u32>::with_config(cfg).with_full_swipe_distance(64.0);

    for (side, sign) in [
        (SwipeSide::Leading, 1.0_f32),
        (SwipeSide::Trailing, -1.0_f32),
    ] {
        drop(s.step(SwipeEvent::Open {
            id: 1,
            side,
            width: 76.0,
        }));
        assert_eq!(s.physical_offset_for(&1, false), sign * 76.0);
        assert_eq!(s.physical_offset_for(&1, true), -sign * 76.0);

        // Dragging 10 pt toward closed (76 -> 66 pt, still >= 64 pt) must neither arm nor commit.
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 0.0,
        }));
        let m_close = collect(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: -sign * 10.0,
            bounds: b,
            now: 0.2,
        }));
        assert!(m_close.is_empty(), "side={side:?}: {m_close:?}");
        assert_eq!(s.armed_side(&1), None);
        let e_close = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: -sign * 10.0,
            bounds: b,
            now: 0.4,
        }));
        assert!(e_close.is_empty(), "side={side:?}: {e_close:?}");
        assert_eq!(s.open_row(), Some((&1, side)));

        // Zero-delta release and 1 pt outward jitter must not arm or commit either.
        for jitter in [0.0_f32, sign * 1.0] {
            drop(s.step(SwipeEvent::DragStart {
                id: 1,
                bounds: b,
                now: 1.0,
            }));
            assert!(
                collect(s.step(SwipeEvent::DragMove {
                    id: 1,
                    logical_dx: jitter,
                    bounds: b,
                    now: 1.2,
                }))
                .is_empty()
            );
            assert!(
                collect(s.step(SwipeEvent::DragEnd {
                    id: 1,
                    logical_dx: jitter,
                    bounds: b,
                    now: 1.4,
                }))
                .is_empty()
            );
            assert_eq!(s.open_row(), Some((&1, side)));
        }

        // Pulling inward past the reveal threshold closes the tray cleanly without committing.
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 2.0,
        }));
        assert!(
            collect(s.step(SwipeEvent::DragMove {
                id: 1,
                logical_dx: -sign * 56.0,
                bounds: b,
                now: 2.2,
            }))
            .is_empty()
        );
        let closed = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: -sign * 56.0,
            bounds: b,
            now: 2.4,
        }));
        assert_eq!(closed, vec![SwipeEffect::Closed(1)]);
        assert_eq!(s.open_row(), None);

        // Deliberate outward travel by a full 64 pt beyond the 76 pt open tray (to 140 pt) arms
        // and commits on release.
        drop(s.step(SwipeEvent::Open {
            id: 1,
            side,
            width: 76.0,
        }));
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 3.0,
        }));
        assert!(
            collect(s.step(SwipeEvent::DragMove {
                id: 1,
                logical_dx: sign * 50.0,
                bounds: b,
                now: 3.2,
            }))
            .is_empty()
        );
        let armed = collect(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 64.0,
            bounds: b,
            now: 3.4,
        }));
        assert_eq!(armed, vec![SwipeEffect::FullSwipeArmed { id: 1, side }]);
        let committed = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 64.0,
            bounds: b,
            now: 3.6,
        }));
        assert_eq!(committed, vec![SwipeEffect::Committed { id: 1, side }]);
        assert_eq!(s.open_row(), None);

        // When the open tray already fills the entire row width, no outward travel is possible.
        let full_b = SwipeRowBounds::new(76.0, 1, 1, &cfg);
        drop(s.step(SwipeEvent::Open {
            id: 1,
            side,
            width: 76.0,
        }));
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: full_b,
            now: 4.0,
        }));
        assert!(
            collect(s.step(SwipeEvent::DragMove {
                id: 1,
                logical_dx: -sign * 10.0,
                bounds: full_b,
                now: 4.2,
            }))
            .is_empty()
        );
        assert!(
            collect(s.step(SwipeEvent::DragEnd {
                id: 1,
                logical_dx: sign * 10.0,
                bounds: full_b,
                now: 4.4,
            }))
            .is_empty()
        );
        drop(s.close());
    }

    // Crossing from open Trailing (-76 pt) across 0 into Leading (+64 pt) still arms Leading.
    drop(s.step(SwipeEvent::Open {
        id: 1,
        side: SwipeSide::Trailing,
        width: 76.0,
    }));
    drop(s.step(SwipeEvent::DragStart {
        id: 1,
        bounds: b,
        now: 5.0,
    }));
    let cross = collect(s.step(SwipeEvent::DragMove {
        id: 1,
        logical_dx: 140.0,
        bounds: b,
        now: 5.2,
    }));
    assert_eq!(
        cross,
        vec![SwipeEffect::FullSwipeArmed {
            id: 1,
            side: SwipeSide::Leading
        }]
    );
    drop(s.close());
}

#[test]
fn stale_velocity_after_pause_with_release_jitter_does_not_flick_commit() {
    let cfg = SwipeConfig::default();
    let b = SwipeRowBounds::new(390.0, 1, 1, &cfg); // reveal = 34.2 pt > 31 pt
    let mut s = SwipeState::<u32>::with_config(cfg).with_full_swipe_flick(800.0, 24.0);

    for (side, sign) in [
        (SwipeSide::Leading, 1.0_f32),
        (SwipeSide::Trailing, -1.0_f32),
    ] {
        // Move 30 pt in 10 ms (3000 pt/s), pause 250 ms, release at 31 pt (1 pt lift jitter):
        // stale velocity must reset before blending so the release does not flick-commit.
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 0.0,
        }));
        drop(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 30.0,
            bounds: b,
            now: 0.010,
        }));
        let end = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 31.0,
            bounds: b,
            now: 0.260,
        }));
        assert!(end.is_empty(), "side={side:?}: {end:?}");
        assert_eq!(s.open_row(), None);

        // Stationary intermediate moves during the 250 ms pause followed by 1 pt jitter 1 ms before
        // release must still produce zero velocity because `now - last_move_time` exceeded 120 ms.
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 1.0,
        }));
        drop(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 30.0,
            bounds: b,
            now: 1.010,
        }));
        for t in [1.06, 1.11, 1.16, 1.21, 1.259] {
            drop(s.step(SwipeEvent::DragMove {
                id: 1,
                logical_dx: sign * 30.0,
                bounds: b,
                now: t,
            }));
        }
        let end_stat = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 31.0,
            bounds: b,
            now: 1.260,
        }));
        assert!(end_stat.is_empty(), "side={side:?}: {end_stat:?}");
        assert_eq!(s.open_row(), None);

        // 1 pt jitter arriving on DragMove after a 250 ms pause resets EMA before blending, so an
        // immediate DragEnd 5 ms later does not retain the prior 3000 pt/s velocity.
        drop(s.step(SwipeEvent::DragStart {
            id: 1,
            bounds: b,
            now: 2.0,
        }));
        drop(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 30.0,
            bounds: b,
            now: 2.010,
        }));
        drop(s.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 31.0,
            bounds: b,
            now: 2.260,
        }));
        let end_move = collect(s.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 31.0,
            bounds: b,
            now: 2.265,
        }));
        assert!(end_move.is_empty(), "side={side:?}: {end_move:?}");
        assert_eq!(s.open_row(), None);
    }
}

#[test]
fn legacy_tray_snap_preserves_120ms_cutoff_while_flick_commit_uses_80ms() {
    let cfg = SwipeConfig::default();
    let b = SwipeRowBounds::new(390.0, 1, 1, &cfg);
    for (side, sign) in [(SwipeSide::Leading, 1.0_f32), (SwipeSide::Trailing, -1.0_f32)] {
        // Default SwipeState (no new options): 20 pt flick in 20 ms (1000 pt/s) followed by a
        // 100 ms pause still snaps the tray open under the 120 ms legacy cutoff.
        let mut legacy = SwipeState::<u32>::with_config(cfg);
        drop(legacy.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
        drop(legacy.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 20.0,
            bounds: b,
            now: 0.020,
        }));
        let fx = collect(legacy.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 20.0,
            bounds: b,
            now: 0.120,
        }));
        assert_eq!(fx, vec![SwipeEffect::Opened { id: 1, side }], "side={side:?}");
        assert_eq!(legacy.open_row(), Some((&1, side)));

        // With flick-to-commit enabled, a 100 ms pause exceeds the 80 ms flick-commit cutoff so it
        // does not commit, while still opening the tray under the 120 ms legacy tray cutoff.
        let mut flick = SwipeState::<u32>::with_config(cfg).with_full_swipe_flick(500.0, 16.0);
        drop(flick.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
        drop(flick.step(SwipeEvent::DragMove {
            id: 1,
            logical_dx: sign * 20.0,
            bounds: b,
            now: 0.020,
        }));
        let fx_flick = collect(flick.step(SwipeEvent::DragEnd {
            id: 1,
            logical_dx: sign * 20.0,
            bounds: b,
            now: 0.120,
        }));
        assert_eq!(fx_flick, vec![SwipeEffect::Opened { id: 1, side }], "side={side:?}");
        assert_eq!(flick.open_row(), Some((&1, side)));

        // 30 pt in 10 ms -> 100 ms pause -> 1 pt DragMove jitter -> release 5 ms later: the 80 ms
        // flick-commit velocity resets before blending (10 pt/s < 800 pt/s, no commit), while the
        // legacy 120 ms velocity still snaps the tray open.
        let mut jitter = SwipeState::<u32>::with_config(cfg).with_full_swipe_flick(800.0, 24.0);
        drop(jitter.step(SwipeEvent::DragStart { id: 1, bounds: b, now: 0.0 }));
        drop(jitter.step(SwipeEvent::DragMove { id: 1, logical_dx: sign * 30.0, bounds: b, now: 0.010 }));
        drop(jitter.step(SwipeEvent::DragMove { id: 1, logical_dx: sign * 31.0, bounds: b, now: 0.110 }));
        let fx_j = collect(jitter.step(SwipeEvent::DragEnd { id: 1, logical_dx: sign * 31.0, bounds: b, now: 0.115 }));
        assert_eq!(fx_j, vec![SwipeEffect::Opened { id: 1, side }], "side={side:?}");
        assert_eq!(jitter.open_row(), Some((&1, side)));
    }
}
