use super::*;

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
    let mid = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(300.0, 700.0));
    assert_eq!(mid, NSRect::new(NSPoint::new(312.0, 644.0), badge));

    // Pointer on a monitor to the right (x = 1800, y = 700) pins cleanly to the right edge
    // (x = 1440 - 120 = 1320) instead of teleporting to center (660).
    let right_monitor = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(1800.0, 700.0));
    assert_eq!(right_monitor, NSRect::new(NSPoint::new(1320.0, 644.0), badge));

    // Pointer on a monitor to the left (x = -400, y = 20) pins cleanly to bottom-left corner.
    let left_bottom = follow_rect_in_appkit_screen(screen, badge, (12.0, 16.0), NSPoint::new(-400.0, 20.0));
    assert_eq!(left_bottom, NSRect::new(NSPoint::new(0.0, 0.0), badge));
}
