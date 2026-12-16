use super::*;
use crate::popup::PopupConstraintAdjustment;

fn primary_retina_screen() -> MacScreenMetrics {
    // 1440x900 logical Retina display (2x): 25pt menu bar at top, 70pt Dock at bottom.
    // AppKit frame = (0, 0, 1440, 900); visibleFrame = (0, 70, 1440, 805).
    // In top-down coords: visible top = 900 - 70 - 805 = 25, bottom = 830.
    MacScreenMetrics {
        primary_height: 900.0,
        frame: AppKitRect::new(0.0, 0.0, 1440.0, 900.0),
        visible_frame: AppKitRect::new(0.0, 70.0, 1440.0, 805.0),
        backing_scale: 2.0,
    }
}

#[test]
fn top_left_and_appkit_rect_round_trip_single_and_multi_display() {
    let primary_h = 900.0;
    let cases = [
        // Primary screen interior
        PopupAnchorRect::new(100.0, 25.0, 200.0, 150.0),
        // Secondary display above primary (negative top-down Y)
        PopupAnchorRect::new(200.0, -700.0, 300.0, 120.0),
        // Secondary display below primary (top-down Y >= primary_h)
        PopupAnchorRect::new(50.0, 950.0, 180.0, 90.0),
        // Secondary display to the left of primary (negative X)
        PopupAnchorRect::new(-1200.0, 120.0, 240.0, 160.0),
    ];

    for rect in cases {
        let appkit = top_left_to_appkit_rect(primary_h, rect);
        let back = appkit_to_top_left_rect(primary_h, appkit);
        assert_eq!(back, rect);
    }

    // Verify exact AppKit Y values for primary and secondary above/below:
    let top_bar = top_left_to_appkit_rect(900.0, PopupAnchorRect::new(0.0, 25.0, 100.0, 75.0));
    assert_eq!(top_bar, AppKitRect::new(0.0, 800.0, 100.0, 75.0));

    let above = top_left_to_appkit_rect(900.0, PopupAnchorRect::new(0.0, -900.0, 100.0, 900.0));
    assert_eq!(above, AppKitRect::new(0.0, 900.0, 100.0, 900.0));

    let below = top_left_to_appkit_rect(900.0, PopupAnchorRect::new(0.0, 900.0, 100.0, 1080.0));
    assert_eq!(below, AppKitRect::new(0.0, -1080.0, 100.0, 1080.0));
}

#[test]
fn resolve_macos_popup_frame_flips_above_dock_and_preserves_gap_and_retina_size() {
    let screen = primary_retina_screen();
    // Parent window content starts at global top-left (100, 100).
    // Anchor button near bottom of visible area: parent-local y = 690, h = 30 -> global y = 790..820.
    // Visible bottom is 830 (Dock occupies 830..900), so a 140pt dropdown below does not fit.
    let anchor = PopupAnchorRect::new(40.0, 690.0, 120.0, 30.0);
    let placement = PopupPlacement::below(anchor, (200.0, 140.0), 6.0);

    let resolved = resolve_macos_popup_frame(&placement, (100.0, 100.0), screen, 8192, 0.0)
        .expect("resolved frame");

    assert!(resolved.flipped_y, "must flip above anchor to clear Dock");
    assert!(!resolved.flipped_x);
    // Parent-local Y should be 690 - 6 - 140 = 544.
    assert_eq!(
        resolved.parent_local_rect,
        PopupAnchorRect::new(40.0, 544.0, 200.0, 140.0)
    );
    // Global top-left = (140, 644, 200, 140)
    assert_eq!(
        resolved.global_top_left,
        PopupAnchorRect::new(140.0, 644.0, 200.0, 140.0)
    );
    // AppKit bottom-left Y = 900 - 644 - 140 = 116 (strictly above Dock at y=70).
    assert_eq!(
        resolved.appkit_frame,
        AppKitRect::new(140.0, 116.0, 200.0, 140.0)
    );
    assert!(resolved.appkit_frame.y >= screen.visible_frame.y);
    assert_eq!(resolved.scale_factor, 2.0);
    assert_eq!(resolved.physical_size, (400, 280));
}

#[test]
fn resolve_macos_popup_frame_flips_below_menu_bar_and_slides_horizontally() {
    let screen = primary_retina_screen();
    // Parent content origin at (1200, 30); anchor near top-right edge of visibleFrame.
    // Menu bar occupies top-down y = 0..25; screen right edge is 1440.
    let anchor = PopupAnchorRect::new(160.0, 5.0, 60.0, 24.0);
    let placement = PopupPlacement::above(anchor, (180.0, 100.0), 4.0)
        .constraints(PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::SLIDE_X);

    let resolved = resolve_macos_popup_frame(&placement, (1200.0, 30.0), screen, 8192, 0.0)
        .expect("resolved frame");

    assert!(
        resolved.flipped_y,
        "must flip below anchor to clear menu bar"
    );
    assert!(
        resolved.slid_x,
        "must slide left to stay within right screen edge"
    );
    assert!(
        resolved.global_top_left.y() >= 25.0,
        "top must stay below menu bar"
    );
    assert!(
        resolved.global_top_left.right() <= 1440.0,
        "right edge must stay within visibleFrame"
    );
    assert!(
        resolved.appkit_frame.top() <= screen.visible_frame.top(),
        "AppKit top must stay below menu bar"
    );
}

#[test]
fn resolve_macos_popup_frame_resizes_when_taller_than_visible_area() {
    let screen = MacScreenMetrics {
        primary_height: 500.0,
        frame: AppKitRect::new(0.0, 0.0, 800.0, 500.0),
        visible_frame: AppKitRect::new(0.0, 40.0, 800.0, 435.0),
        backing_scale: 1.5,
    };
    let anchor = PopupAnchorRect::new(50.0, 100.0, 80.0, 24.0);
    let placement = PopupPlacement::below(anchor, (200.0, 600.0), 0.0)
        .min_size(80.0, 100.0)
        .constraints(PopupConstraintAdjustment::ALL);

    let resolved =
        resolve_macos_popup_frame(&placement, (0.0, 25.0), screen, 8192, 0.0).expect("resized");
    assert!(resolved.resized_y);
    assert_eq!(resolved.parent_local_rect.height(), 435.0);
    assert_eq!(resolved.physical_size, (300, 653));
}

#[test]
fn resolve_macos_popup_frame_handles_nested_child_origin_and_secondary_display() {
    let primary = primary_retina_screen();
    // Secondary 1920x1080 1x display positioned to the right of primary (x = 1440..3360).
    // Menu bar 25pt at top: top-down visible y = 25..1080 -> AppKit y = 900 - 1080 = -180, h = 1055.
    let secondary = MacScreenMetrics {
        primary_height: 900.0,
        frame: AppKitRect::new(1440.0, -180.0, 1920.0, 1080.0),
        visible_frame: AppKitRect::new(1440.0, -180.0, 1920.0, 1055.0),
        backing_scale: 1.0,
    };
    let screens = [primary, secondary];

    // Submenu row near right edge of secondary display, inside a parent popup at global (3160, 100).
    let parent_popup_origin = (3160.0, 100.0);
    let row = PopupAnchorRect::new(0.0, 40.0, 180.0, 28.0);
    let anchor_global = parent_local_to_screen_top_left(parent_popup_origin, row);
    let picked = pick_screen_for_anchor(anchor_global, &screens).expect("secondary screen");
    assert_eq!(picked, secondary);

    let submenu = PopupPlacement::right_of(row, (200.0, 120.0), 4.0);
    let resolved =
        resolve_macos_popup_frame(&submenu, parent_popup_origin, picked, 8192, 0.0).expect("submenu");
    assert!(
        resolved.flipped_x,
        "submenu must flip to left of parent menu"
    );
    // Parent-local X = 0 - 4 - 200 = -204; global X = 3160 - 204 = 2956.
    assert_eq!(resolved.parent_local_rect.x(), -204.0);
    assert_eq!(resolved.global_top_left.x(), 2956.0);
    assert_eq!(resolved.scale_factor, 1.0);
    assert_eq!(resolved.physical_size, (200, 120));
}

#[test]
fn pick_screen_falls_back_to_nearest_for_offscreen_anchor_and_handles_point_anchors() {
    let left = MacScreenMetrics {
        primary_height: 900.0,
        frame: AppKitRect::new(-1920.0, 0.0, 1920.0, 900.0),
        visible_frame: AppKitRect::new(-1920.0, 0.0, 1920.0, 875.0),
        backing_scale: 1.0,
    };
    let right = primary_retina_screen();
    let screens = [right, left];

    // Zero-sized context menu point anchor on left monitor.
    let pt = PopupAnchorRect::from_point(-400.0, 300.0);
    assert_eq!(pick_screen_for_anchor(pt, &screens), Some(left));

    // Offscreen point far to the right picks primary (nearest).
    let far = PopupAnchorRect::from_point(2500.0, 200.0);
    assert_eq!(pick_screen_for_anchor(far, &screens), Some(right));
}

#[test]
fn point_conversions_and_invalid_inputs_are_guarded() {
    let frame = AppKitRect::new(200.0, 150.0, 180.0, 120.0);
    // Top-left of panel in AppKit screen coords is (200, 270) -> local (0, 0).
    assert_eq!(
        appkit_screen_point_to_local(200.0, 270.0, frame),
        (0.0, 0.0)
    );
    // Bottom-right of panel in AppKit screen coords is (380, 150) -> local (180, 120).
    assert_eq!(
        appkit_screen_point_to_local(380.0, 150.0, frame),
        (180.0, 120.0)
    );
    // Window-local bottom-left (25, 110) in height 120 -> top-left (25, 10).
    assert_eq!(
        appkit_window_point_to_local(25.0, 110.0, 120.0),
        (25.0, 10.0)
    );

    // Invalid scale / non-finite / max texture dim rejection.
    assert_eq!(
        physical_drawable_size(100.0, 50.0, f32::NAN, 4096),
        Some((100, 50))
    );
    assert_eq!(physical_drawable_size(100.0, 50.0, 2.0, 150), None);
    assert_eq!(physical_drawable_size(0.0, 50.0, 2.0, 4096), None);
    assert!(
        resolve_macos_popup_frame(
            &PopupPlacement::at_point(10.0, 10.0, (100.0, 100.0)),
            (f32::NAN, 0.0),
            primary_retina_screen(),
            8192,
            0.0,
        )
        .is_none()
    );
}

#[test]
fn macos_wheel_input_handles_precise_notched_and_shift_routing() {
    let precise = macos_wheel_input(
        -4.5,
        12.0,
        true,
        Mods::default(),
        GesturePhase::Moved,
        false,
    );
    assert_eq!(precise.dx, -4.5);
    assert_eq!(precise.dy, 12.0);
    assert!(precise.precise && !precise.notch && precise.ticks.is_none() && precise.ticks_x.is_none());

    let notched = macos_wheel_input(
        0.0,
        -1.0,
        false,
        Mods::default(),
        GesturePhase::Moved,
        false,
    );
    assert_eq!(notched.dx, 0.0);
    assert_eq!(notched.dy, -MACOS_WHEEL_LINE_POINTS);
    assert_eq!(notched.ticks, Some(-1.0));
    assert_eq!(notched.ticks_x, Some(0.0));
    assert!(!notched.precise && notched.notch);

    let shifted = macos_wheel_input(
        0.0,
        2.0,
        false,
        Mods {
            shift: true,
            ..Mods::default()
        },
        GesturePhase::Moved,
        false,
    );
    assert_eq!(shifted.dx, 2.0 * MACOS_WHEEL_LINE_POINTS);
    assert_eq!(shifted.dy, 0.0);
    assert_eq!(shifted.unrouted_dy, Some(2.0 * MACOS_WHEEL_LINE_POINTS));
    assert_eq!(shifted.ticks, Some(2.0));
    assert_eq!(shifted.ticks_x, Some(0.0));

    // Native horizontal notched wheel (e.g. tilt-wheel or thumb wheel) populates ticks_x without
    // setting unrouted_dy, distinct from Shift+vertical.
    let horiz = macos_wheel_input(
        -2.0,
        0.0,
        false,
        Mods::default(),
        GesturePhase::Moved,
        false,
    );
    assert_eq!(horiz.dx, -2.0 * MACOS_WHEEL_LINE_POINTS);
    assert_eq!(horiz.dy, 0.0);
    assert_eq!(horiz.ticks, Some(0.0));
    assert_eq!(horiz.ticks_x, Some(-2.0));
    assert_eq!(horiz.unrouted_dy, None);
    assert!(!horiz.precise && horiz.notch);

    let horiz_shifted = macos_wheel_input(
        0.5,
        0.0,
        false,
        Mods {
            shift: true,
            ..Mods::default()
        },
        GesturePhase::Moved,
        false,
    );
    assert_eq!(horiz_shifted.dx, 0.5 * MACOS_WHEEL_LINE_POINTS);
    assert_eq!(horiz_shifted.dy, 0.0);
    assert_eq!(horiz_shifted.ticks, Some(0.0));
    assert_eq!(horiz_shifted.ticks_x, Some(0.5));
    assert_eq!(horiz_shifted.unrouted_dy, None);
    assert!(!horiz_shifted.precise && horiz_shifted.notch);

    let nan = macos_wheel_input(
        f64::NAN,
        f64::INFINITY,
        true,
        Mods::default(),
        GesturePhase::Ended,
        true,
    );
    assert_eq!(nan.dx, 0.0);
    assert_eq!(nan.dy, 0.0);
    assert!(nan.ticks.is_none() && nan.ticks_x.is_none());
    assert!(nan.cancelled);
}

#[test]
fn resolve_macos_popup_frame_flips_on_logical_bounds_then_expands_appkit_frame_by_shadow_insets() {
    let screen = primary_retina_screen();
    // visibleFrame top-down Y range is [25, 830] (Dock occupies [830, 900]).
    // Case 1: Logical card ends right at y = 826 (4 pt above Dock), while card + 16 pt bleed would
    // cross y = 842 into the Dock. Flip MUST NOT trigger because the logical card still fits!
    let anchor_fits = PopupAnchorRect::new(40.0, 592.0, 120.0, 28.0); // bottom = 620, screen = 720
    let placement_fits = PopupPlacement::below(anchor_fits, (200.0, 100.0), 6.0);
    let base_fits =
        resolve_macos_popup_frame(&placement_fits, (100.0, 100.0), screen, 8192, 0.0).expect("base");
    let bleed_fits =
        resolve_macos_popup_frame(&placement_fits, (100.0, 100.0), screen, 8192, 16.0)
            .expect("bleed");
    assert!(!base_fits.flipped_y);
    assert!(
        !bleed_fits.flipped_y,
        "shadow_insets must not shift the logical screen-edge flip threshold"
    );
    assert_eq!(bleed_fits.parent_local_rect, base_fits.parent_local_rect);
    assert_eq!(bleed_fits.global_top_left, base_fits.global_top_left);
    assert_eq!(
        bleed_fits.appkit_frame,
        AppKitRect::new(
            base_fits.appkit_frame.x - 16.0,
            base_fits.appkit_frame.y - 16.0,
            base_fits.appkit_frame.width + 32.0,
            base_fits.appkit_frame.height + 32.0,
        )
    );
    // At 2x Retina: logical (200x100) + 2*16 = (232x132) -> (464x264) physical pixels.
    assert_eq!(bleed_fits.physical_size, (464, 264));

    // Case 2: Logical card itself overflows the Dock -> flips above based strictly on logical
    // bounds, then expands the flipped appkit_frame outward by 16 pt on all four sides.
    let anchor_overflow = PopupAnchorRect::new(40.0, 620.0, 120.0, 28.0);
    let placement_overflow = PopupPlacement::below(anchor_overflow, (200.0, 160.0), 6.0);
    let base_flip =
        resolve_macos_popup_frame(&placement_overflow, (100.0, 100.0), screen, 8192, 0.0)
            .expect("base flip");
    let bleed_flip =
        resolve_macos_popup_frame(&placement_overflow, (100.0, 100.0), screen, 8192, 16.0)
            .expect("bleed flip");
    assert!(base_flip.flipped_y && bleed_flip.flipped_y);
    assert_eq!(bleed_flip.parent_local_rect, base_flip.parent_local_rect);
    assert_eq!(bleed_flip.global_top_left, base_flip.global_top_left);
    assert_eq!(
        bleed_flip.appkit_frame,
        AppKitRect::new(
            base_flip.appkit_frame.x - 16.0,
            base_flip.appkit_frame.y - 16.0,
            base_flip.appkit_frame.width + 32.0,
            base_flip.appkit_frame.height + 32.0,
        )
    );
    assert_eq!(bleed_flip.physical_size, (464, 384));
}
