use super::*;
use crate::PointerEdgePolicy;

#[test]
fn overlay_appkit_top_row_belongs_to_secondary_display() {
    let secondary = NSRect::new(NSPoint::new(-1920.0, 0.0), NSSize::new(1920.0, 1080.0));
    assert!(contains_appkit_rect(secondary, NSPoint::new(-100.0, 1080.0)));
    assert!(!contains_appkit_rect(secondary, NSPoint::new(-100.0, 0.0)));
    assert!(!contains_appkit_rect(secondary, NSPoint::new(0.0, 500.0)));
    let below = NSRect::new(NSPoint::new(-1920.0, -1080.0), NSSize::new(1920.0, 1080.0));
    assert!(contains_appkit_rect(below, NSPoint::new(-100.0, 0.0)));
}

#[test]
fn follow_rect_in_appkit_screen_clamps_adjacent_monitor_pointer_to_nearest_edge() {
    // Primary screen: [0, 0]..[1440, 900] in AppKit bottom-up coordinates.
    let screen = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0));
    let badge = NSSize::new(120.0, 40.0);

    // Interior point (top-down y = 900 - 700 = 200) with offset (+12, +16) -> top-down (312, 216)
    // -> AppKit y = 900 - 216 - 40 = 644.
    let mid = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(300.0, 700.0), PointerEdgePolicy::Clamp);
    assert_eq!(mid, NSRect::new(NSPoint::new(312.0, 644.0), badge));

    // Pointer on a monitor to the right (x = 1800, y = 700) pins cleanly to the right edge
    // (x = 1440 - 120 = 1320) instead of teleporting to center (660).
    let right_monitor = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(1800.0, 700.0), PointerEdgePolicy::Clamp);
    assert_eq!(right_monitor, NSRect::new(NSPoint::new(1320.0, 644.0), badge));

    // Pointer on a monitor to the left (x = -400, y = 20) pins cleanly to bottom-left corner.
    let left_bottom = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(-400.0, 20.0), PointerEdgePolicy::Clamp);
    assert_eq!(left_bottom, NSRect::new(NSPoint::new(0.0, 0.0), badge));
}

#[test]
fn follow_rect_in_appkit_screen_applies_flip_and_allow_overflow_policies() {
    // Primary screen: [0, 0]..[1440, 900] in AppKit bottom-up coordinates.
    let screen = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0));
    let card = NSSize::new(200.0, 80.0);

    // Near bottom-right corner: AppKit (1350, 50) -> top-down (1350, 850) with offset (+12, +16).
    // Primary top-down (1362, 866) overflows both right (1562 > 1440) and bottom (946 > 900).
    // Flip mirrors X to 1350 - 12 - 200 = 1138 and Y to 850 - 16 - 80 = 754 -> AppKit y = 900 - 754 - 80 = 66.
    let flipped = follow_rect_in_appkit_screen(
        screen,
        card,
        (12.0, 16.0),
        NSPoint::new(1350.0, 50.0),
        PointerEdgePolicy::Flip,
    );
    assert_eq!(flipped, NSRect::new(NSPoint::new(1138.0, 66.0), card));

    // AllowOverflow keeps exact 1:1 pointer + offset alignment past right/bottom edges:
    // top-down (1362, 866) -> AppKit y = 900 - 866 - 80 = -46.
    let overflow = follow_rect_in_appkit_screen(
        screen,
        card,
        (12.0, 16.0),
        NSPoint::new(1350.0, 50.0),
        PointerEdgePolicy::AllowOverflow,
    );
    assert_eq!(overflow, NSRect::new(NSPoint::new(1362.0, -46.0), card));

    // AllowOverflow clamps pointer to [0, screen] when cursor crosses onto an adjacent monitor so
    // a fixed-display overlay does not drift onto Monitor 2:
    // AppKit (1800, 700) -> top-down (1800, 200) -> clamped pointer (1440, 200) + (12, 16) = (1452, 216)
    // -> AppKit y = 900 - 216 - 80 = 604.
    let adjacent = follow_rect_in_appkit_screen(
        screen,
        card,
        (12.0, 16.0),
        NSPoint::new(1800.0, 700.0),
        PointerEdgePolicy::AllowOverflow,
    );
    assert_eq!(adjacent, NSRect::new(NSPoint::new(1452.0, 604.0), card));
}

#[test]
fn resolve_follow_screen_id_keeps_pinned_screen_when_allow_overflow_shifts_panel_screen() {
    // AllowOverflow pushed >50% of the panel onto display 2 so panel.screen() reports 2,
    // while pinned_screen is still 1 -> must stay pinned to display 1.
    assert_eq!(resolve_follow_screen_id(&[1, 2], Some(1), Some(2)), Some(1));
    // Once display 1 disconnects (topology change), falls back cleanly to panel's surviving screen.
    assert_eq!(resolve_follow_screen_id(&[2], Some(1), Some(2)), Some(2));
    // When no screen is pinned yet, adopts panel's current screen.
    assert_eq!(resolve_follow_screen_id(&[1, 2], None, Some(2)), Some(2));
    // Empty screen list returns None cleanly.
    assert_eq!(resolve_follow_screen_id(&[], Some(1), Some(2)), None);
}
