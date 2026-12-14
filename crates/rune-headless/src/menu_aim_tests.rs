use std::time::Duration;

use rune::Side;

use super::{
    AimMoveIntent, MenuAimConfig, MenuAimTracker, evaluate_aim_move, resolve_submenu_side,
};

#[test]
fn right_side_aim_triangle_accepts_diagonals_and_rejects_away_or_vertical() {
    let sub = [180.0, 60.0, 160.0, 120.0];
    let parent = Some([20.0, 40.0, 160.0, 220.0]);
    let cfg = MenuAimConfig::DEFAULT;
    assert_eq!(resolve_submenu_side(parent, [80.0, 72.0], sub), Side::Right);
    assert_eq!(resolve_submenu_side(None, [80.0, 72.0], sub), Side::Right);

    // Down-right diagonal toward the lower half of the submenu.
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [110.0, 100.0], sub, Side::Right, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Up-right diagonal toward a submenu clamped above the trigger row.
    assert_eq!(
        evaluate_aim_move([80.0, 160.0], [110.0, 130.0], sub, Side::Right, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Inside the submenu rect always counts.
    assert_eq!(
        evaluate_aim_move([170.0, 100.0], [190.0, 100.0], sub, Side::Right, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Moving left (away from right-side submenu) immediately cancels.
    assert_eq!(
        evaluate_aim_move([110.0, 100.0], [95.0, 100.0], sub, Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    // Steep downward jump outside the lower triangle edge cancels.
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [90.0, 170.0], sub, Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    // Pure vertical step with zero x progress does not arm or cancel grace.
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [80.0, 74.0], sub, Side::Right, &cfg),
        AimMoveIntent::NeutralInCone,
    );
}

#[test]
fn left_side_and_rtl_aim_triangle_mirrors_leading_edge() {
    let sub = [460.0, 60.0, 160.0, 120.0];
    let parent = Some([620.0, 40.0, 160.0, 220.0]);
    let cfg = MenuAimConfig::DEFAULT;
    assert_eq!(resolve_submenu_side(parent, [700.0, 72.0], sub), Side::Left);
    assert_eq!(resolve_submenu_side(None, [700.0, 72.0], sub), Side::Left);

    // Down-left diagonal toward left-side submenu's right edge (x = 620).
    assert_eq!(
        evaluate_aim_move([700.0, 72.0], [670.0, 100.0], sub, Side::Left, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Up-left diagonal toward upper leading corner.
    assert_eq!(
        evaluate_aim_move([700.0, 160.0], [670.0, 130.0], sub, Side::Left, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Moving right (away from left-side submenu) immediately cancels.
    assert_eq!(
        evaluate_aim_move([670.0, 100.0], [690.0, 100.0], sub, Side::Left, &cfg),
        AimMoveIntent::Away,
    );
    // Outside the lower edge of the left-opening triangle cancels.
    assert_eq!(
        evaluate_aim_move([700.0, 72.0], [690.0, 170.0], sub, Side::Left, &cfg),
        AimMoveIntent::Away,
    );
    // Pure vertical step inside the left-opening cone is neutral.
    assert_eq!(
        evaluate_aim_move([700.0, 72.0], [700.0, 74.0], sub, Side::Left, &cfg),
        AimMoveIntent::NeutralInCone,
    );
}

#[test]
fn bottom_side_aim_triangle_supports_dropdown_panels() {
    let panel = [80.0, 100.0, 200.0, 120.0];
    let cfg = MenuAimConfig::DEFAULT;

    // Down-right and down-left diagonals toward the panel's top edge (y = 100).
    assert_eq!(
        evaluate_aim_move([120.0, 40.0], [160.0, 70.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::TowardTarget,
    );
    assert_eq!(
        evaluate_aim_move([240.0, 40.0], [200.0, 70.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Inside the panel rect counts.
    assert_eq!(
        evaluate_aim_move([150.0, 95.0], [150.0, 110.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Moving upward (away from bottom panel) immediately cancels.
    assert_eq!(
        evaluate_aim_move([160.0, 70.0], [160.0, 55.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::Away,
    );
    // Steep horizontal move outside the triangle cancels.
    assert_eq!(
        evaluate_aim_move([120.0, 40.0], [260.0, 45.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::Away,
    );
    // Pure horizontal quantization step inside the cone is neutral.
    assert_eq!(
        evaluate_aim_move([120.0, 40.0], [122.0, 40.0], panel, Side::Bottom, &cfg),
        AimMoveIntent::NeutralInCone,
    );

    let mut tracker = MenuAimTracker::default();
    tracker.record_layout("bar", [40.0, 20.0, 320.0, 32.0]);
    tracker.record_layout("dropdown", panel);
    tracker.sync_open_submenu("bar", Some("dropdown"));
    tracker.record_pointer_move_for_side("bar", None, [120.0, 40.0], 1.0, Side::Bottom);
    tracker.record_pointer_move_for_side("bar", None, [160.0, 70.0], 1.05, Side::Bottom);
    assert!(tracker.remaining_grace("bar", "dropdown", 1.10).is_some());
    tracker.record_pointer_move_for_side("bar", None, [160.0, 55.0], 1.11, Side::Bottom);
    assert_eq!(tracker.remaining_grace("bar", "dropdown", 1.11), None);
}

#[test]
fn top_side_aim_triangle_supports_dropup_panels() {
    let panel = [80.0, 100.0, 200.0, 120.0]; // bottom edge y = 220
    let cfg = MenuAimConfig::DEFAULT;

    // Up-right and up-left diagonals toward the panel's bottom edge (y = 220).
    assert_eq!(
        evaluate_aim_move([120.0, 280.0], [160.0, 250.0], panel, Side::Top, &cfg),
        AimMoveIntent::TowardTarget,
    );
    assert_eq!(
        evaluate_aim_move([240.0, 280.0], [200.0, 250.0], panel, Side::Top, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Inside the panel rect counts.
    assert_eq!(
        evaluate_aim_move([150.0, 225.0], [150.0, 210.0], panel, Side::Top, &cfg),
        AimMoveIntent::TowardTarget,
    );
    // Moving downward (away from top panel) immediately cancels.
    assert_eq!(
        evaluate_aim_move([160.0, 250.0], [160.0, 265.0], panel, Side::Top, &cfg),
        AimMoveIntent::Away,
    );
    // Steep horizontal move outside the triangle cancels.
    assert_eq!(
        evaluate_aim_move([120.0, 280.0], [260.0, 275.0], panel, Side::Top, &cfg),
        AimMoveIntent::Away,
    );
    // Pure horizontal quantization step inside the cone is neutral.
    assert_eq!(
        evaluate_aim_move([120.0, 280.0], [122.0, 280.0], panel, Side::Top, &cfg),
        AimMoveIntent::NeutralInCone,
    );

    let mut tracker = MenuAimTracker::default();
    tracker.record_layout("bar", [40.0, 260.0, 320.0, 32.0]);
    tracker.record_layout("dropup", panel);
    tracker.sync_open_submenu("bar", Some("dropup"));
    tracker.record_pointer_move_for_side("bar", None, [120.0, 280.0], 1.0, Side::Top);
    tracker.record_pointer_move_for_side("bar", None, [160.0, 250.0], 1.05, Side::Top);
    assert!(tracker.remaining_grace("bar", "dropup", 1.10).is_some());
    tracker.record_pointer_move_for_side("bar", None, [160.0, 265.0], 1.11, Side::Top);
    assert_eq!(tracker.remaining_grace("bar", "dropup", 1.11), None);
}

#[test]
fn degenerate_or_non_finite_geometry_returns_away() {
    let cfg = MenuAimConfig::DEFAULT;
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [100.0, 90.0], [180.0, 60.0, 0.0, 120.0], Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [100.0, 90.0], [180.0, 60.0, 160.0, 0.0], Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [100.0, 90.0], [180.0, 60.0, -10.0, 120.0], Side::Bottom, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([f32::NAN, 72.0], [100.0, 90.0], [180.0, 60.0, 160.0, 120.0], Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [f32::INFINITY, 90.0], [180.0, 60.0, 160.0, 120.0], Side::Top, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [100.0, 90.0], [f32::NAN, 60.0, 160.0, 120.0], Side::Right, &cfg),
        AimMoveIntent::Away,
    );
    assert_eq!(
        evaluate_aim_move([80.0, 72.0], [100.0, 90.0], [180.0, 60.0, f32::INFINITY, 120.0], Side::Right, &cfg),
        AimMoveIntent::Away,
    );
}

#[test]
fn tracker_enforces_rest_timeout_min_defer_and_bounded_max_stall() {
    let mut tracker = MenuAimTracker::default();
    tracker.record_layout("file", [20.0, 40.0, 160.0, 220.0]);
    tracker.record_layout("export-sub", [180.0, 60.0, 160.0, 120.0]);
    tracker.sync_open_submenu("file", Some("export-sub"));

    tracker.record_pointer_move("file", None, [60.0, 72.0], 1.0);
    tracker.record_pointer_move("file", None, [90.0, 90.0], 1.05);
    assert!(tracker.remaining_grace("file", "export-sub", 1.10).is_some());
    // Remaining 2 ms (< 10 ms min_defer) floors to min_defer.
    assert_eq!(
        tracker.remaining_grace("file", "export-sub", 1.148),
        Some(Duration::from_millis(10)),
    );
    // Rest timeout expires at 1.05 + 0.10 = 1.15.
    assert_eq!(tracker.remaining_grace("file", "export-sub", 1.16), None);

    // Closing and re-opening the submenu resets `lock_started` for a fresh aim sequence.
    tracker.sync_open_submenu("file", None);
    tracker.sync_open_submenu("file", Some("export-sub"));

    // Continuous tiny steps still hit the bounded max-stall cap.
    let mut x = 60.0;
    let mut t = 2.0;
    tracker.record_pointer_move("file", None, [x, 80.0], t);
    for step in 0..25 {
        x += 1.0;
        t += 0.05;
        tracker.record_pointer_move("file", None, [x, 80.0], t);
        if step == 4 {
            assert!(tracker.remaining_grace("file", "export-sub", t + 0.01).is_some());
        }
    }
    // Started at 2.05 -> max stall caps at 3.05, so at t = 3.25 grace is gone.
    assert_eq!(tracker.remaining_grace("file", "export-sub", t), None);

    tracker.clear();
    assert!(tracker.rects.is_empty());
    assert!(tracker.menus.is_empty());
}

#[test]
fn tracker_jitter_cannot_reset_max_stall_until_submenu_entered_or_changed() {
    let mut tracker = MenuAimTracker::default();
    tracker.record_layout("file", [20.0, 40.0, 160.0, 220.0]);
    tracker.record_layout("export-sub", [180.0, 60.0, 160.0, 120.0]);
    tracker.sync_open_submenu("file", Some("export-sub"));

    // Initial diagonal move arms `lock_started` at t = 1.05 (cap = 2.05).
    tracker.record_pointer_move("file", None, [60.0, 90.0], 1.0);
    tracker.record_pointer_move("file", None, [90.0, 95.0], 1.05);
    assert!(tracker.remaining_grace("file", "export-sub", 1.08).is_some());

    // Alternate Away (-2 pt) and TowardTarget (+2 pt) every 30 ms for > 1 s.
    // Each Away clears `grace_until` without resetting `lock_started`.
    let mut t = 1.05;
    for step in 0..20 {
        t += 0.03;
        tracker.record_pointer_move("file", None, [88.0, 95.0], t);
        assert_eq!(tracker.remaining_grace("file", "export-sub", t), None);

        t += 0.03;
        tracker.record_pointer_move("file", None, [90.0, 95.0], t);
        if step < 14 {
            assert!(
                tracker.remaining_grace("file", "export-sub", t + 0.01).is_some(),
                "jitter should still defer before original max_stall at step {step} (t={t:.2})",
            );
        }
    }
    // By step 19, t = 2.25 > 2.05 -> original 1 s cap is exhausted.
    assert_eq!(tracker.remaining_grace("file", "export-sub", t), None);

    // Entering the child submenu refreshes parent's `last_pos` (from x = 90 to x = 200) and
    // clears `lock_started`.
    tracker.record_pointer_move("export-sub", Some("file"), [200.0, 95.0], 3.0);
    assert_eq!(tracker.remaining_grace("file", "export-sub", 3.0), None);
    // Returning to x = 110 would look TowardTarget from stale x = 90, but registers as Away from
    // the refreshed x = 200 (no spurious grace).
    tracker.record_pointer_move("file", None, [110.0, 95.0], 3.05);
    assert_eq!(tracker.remaining_grace("file", "export-sub", 3.06), None);
    // Advancing from x = 110 to x = 130 (still left of x = 200) proves `last_pos` updated on the
    // return and arms a fresh grace sequence toward the submenu.
    tracker.record_pointer_move("file", None, [130.0, 95.0], 3.10);
    assert!(tracker.remaining_grace("file", "export-sub", 3.12).is_some());
}

#[test]
fn tracker_caps_entries_at_default_64_and_sanitizes_custom_config() {
    let mut tracker = MenuAimTracker::default();
    for i in 0..64 {
        let key = format!("menu-{i}");
        tracker.record_layout(&key, [0.0, 0.0, 100.0, 100.0]);
        tracker.sync_open_submenu(&key, Some("sub"));
    }
    assert_eq!(tracker.rects.len(), 64);
    assert_eq!(tracker.menus.len(), 64);
    // Updating an existing entry at capacity does not evict.
    tracker.record_layout("menu-0", [10.0, 10.0, 100.0, 100.0]);
    tracker.sync_open_submenu("menu-0", Some("sub"));
    assert_eq!(tracker.rects.len(), 64);
    assert_eq!(tracker.menus.len(), 64);

    // The 65th distinct key clears the cache to keep memory bounded.
    tracker.record_layout("menu-64", [0.0, 0.0, 100.0, 100.0]);
    tracker.sync_open_submenu("menu-64", Some("sub"));
    assert_eq!(tracker.rects.len(), 1);
    assert_eq!(tracker.menus.len(), 1);
    assert!(tracker.rects.contains_key("menu-64"));
    assert!(tracker.menus.contains_key("menu-64"));

    let cfg = MenuAimConfig::new()
        .rest_timeout(Duration::from_millis(250))
        .max_stall(Duration::from_millis(500))
        .min_defer(Duration::from_millis(5))
        .apex_back_shift(-3.0)
        .corner_tolerance(f32::NAN)
        .max_tracked(0);
    assert_eq!(cfg.rest_timeout, Duration::from_millis(250));
    assert_eq!(cfg.max_stall, Duration::from_millis(500));
    assert_eq!(cfg.min_defer, Duration::from_millis(5));
    assert_eq!(cfg.apex_back_shift, 0.0);
    assert_eq!(cfg.corner_tolerance, MenuAimConfig::DEFAULT.corner_tolerance);
    assert_eq!(cfg.max_tracked, 1);

    let custom = MenuAimTracker::with_config(cfg);
    assert_eq!(custom.config(), &cfg);
}
