use super::*;
use crate::popup::{PopupAnchorRect, PopupConstraintAdjustment, PopupPlacement};

#[test]
fn flips_slides_and_resizes_inside_x11_monitor_work_area() {
    let work = X11WorkArea::new(0, 32, 1920, 1040);
    // Anchor near bottom edge -> flips above.
    let anchor = PopupAnchorRect::new(100.0, 960.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (200.0, 140.0), 6.0);
    let res = resolve_x11_popup_geometry(&placement, (0, 0), work, 1.0, 8192).expect("resolved");
    assert!(res.flipped_y);
    assert!(res.physical_rect.y >= work.top);
    assert!(res.physical_rect.bottom() <= i64::from(work.bottom));

    // Anchor near right edge of submenu -> flips left.
    let sub_anchor = PopupAnchorRect::new(1800.0, 200.0, 100.0, 28.0);
    let sub = PopupPlacement::right_of(sub_anchor, (180.0, 120.0), 4.0);
    let sub_res = resolve_x11_popup_geometry(&sub, (0, 0), work, 1.0, 8192).expect("sub resolved");
    assert!(sub_res.flipped_x);
    assert!(sub_res.physical_rect.right() <= i64::from(work.right));

    // Oversized menu with RESIZE_Y clamps cleanly inside work area.
    let tall = PopupPlacement::below(PopupAnchorRect::new(40.0, 50.0, 80.0, 24.0), (200.0, 2000.0), 0.0)
        .constraints(PopupConstraintAdjustment::ALL);
    let tall_res = resolve_x11_popup_geometry(&tall, (0, 32), work, 1.0, 8192).expect("tall");
    assert!(tall_res.resized_y);
    assert!(tall_res.physical_rect.height <= work.height());
    assert!(tall_res.physical_rect.y >= work.top);
    assert!(tall_res.physical_rect.bottom() <= i64::from(work.bottom));
}

#[test]
fn multi_monitor_selection_and_net_workarea_intersection_handle_secondary_screens() {
    let primary = X11WorkArea::from_xywh(0, 0, 1920, 1080);
    let secondary_right = X11WorkArea::from_xywh(1920, 0, 2560, 1440);
    let monitors = [primary, secondary_right];

    let probe = anchor_probe_root_point((2100, 120), PopupAnchorRect::new(20.0, 30.0, 100.0, 24.0), 1.5);
    assert_eq!(pick_x11_monitor(probe, &monitors), Some(secondary_right));

    // _NET_WORKAREA restricted to primary must NOT collapse secondary monitor!
    let primary_wa = X11WorkArea::new(0, 28, 1920, 1052);
    assert_eq!(intersect_net_workarea(primary, Some(primary_wa)), primary_wa);
    assert_eq!(
        intersect_net_workarea(secondary_right, Some(primary_wa)),
        secondary_right
    );

    // Spanning _NET_WORKAREA clips struts on both monitors cleanly.
    let spanning_wa = X11WorkArea::new(0, 28, 4480, 1400);
    assert_eq!(
        intersect_net_workarea(secondary_right, Some(spanning_wa)),
        X11WorkArea::new(1920, 28, 4480, 1400)
    );
}

#[test]
fn fractional_hidpi_scale_clamps_without_edge_spillover_and_validates_inputs() {
    let work = X11WorkArea::from_xywh(0, 0, 1500, 1000);
    let placement = PopupPlacement::below(
        PopupAnchorRect::new(920.0, 100.0, 80.0, 30.0),
        (201.0, 101.0),
        4.0,
    );
    let res = resolve_x11_popup_geometry(&placement, (0, 0), work, 1.5, 4096).expect("hidpi");
    assert!(res.physical_rect.x >= work.left);
    assert!(res.physical_rect.right() <= i64::from(work.right));
    assert!(res.physical_rect.y >= work.top);
    assert!(res.physical_rect.bottom() <= i64::from(work.bottom));

    // Zero max_texture_dim or invalid placement returns None.
    assert!(resolve_x11_popup_geometry(&placement, (0, 0), work, 1.0, 0).is_none());
    let bad = PopupPlacement::new(PopupAnchorRect::new(0.0, 0.0, 10.0, 10.0), (0.0, 10.0));
    assert!(resolve_x11_popup_geometry(&bad, (0, 0), work, 1.0, 4096).is_none());

    // Rescale preserves top-left origin and clamps to max_texture_dim.
    let scaled = rescale_x11_popup_rect(X11Rect::new(50, 80, 200, 100), (200.0, 100.0), 2.0, 300);
    assert_eq!(scaled, X11Rect::new(50, 80, 300, 200));
    assert_eq!(scaled.to_x11_coords(), (50, 80, 300, 200));
    assert_eq!(
        X11Rect::new(-100_000, 100_000, 0, 999_999).to_x11_coords(),
        (i16::MIN, i16::MAX, 1, u16::MAX)
    );
    assert_eq!(physical_to_logical(150, 75, 1.5), (100.0, 50.0));
}

#[test]
fn x11_shadow_insets_expand_only_on_32bit_argb_and_clamp_to_zero_on_24bit_opaque() {
    let work = X11WorkArea::new(0, 32, 1920, 1040);
    // Anchor positioned so logical card fits above bottom work-area edge without flipping,
    // verifying shadow_insets does not shift flip threshold.
    let anchor = PopupAnchorRect::new(100.0, 880.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (200.0, 120.0), 4.0);

    let base = resolve_x11_popup_geometry(&placement, (0, 0), work, 1.0, 8192).expect("base");
    let (argb, argb_bleed) =
        resolve_x11_popup_geometry_with_shadow(&placement, (0, 0), work, 1.0, 8192, 16.0, true)
            .expect("32-bit ARGB");
    let (opaque, opaque_bleed) =
        resolve_x11_popup_geometry_with_shadow(&placement, (0, 0), work, 1.0, 8192, 16.0, false)
            .expect("24-bit opaque");

    assert!(!base.flipped_y && !argb.flipped_y && !opaque.flipped_y);
    assert_eq!(argb_bleed, 16.0);
    assert_eq!(argb.logical_rect, base.logical_rect);
    assert_eq!(
        argb.physical_rect,
        X11Rect::new(
            base.physical_rect.x - 16,
            base.physical_rect.y - 16,
            base.physical_rect.width + 32,
            base.physical_rect.height + 32,
        )
    );

    assert_eq!(opaque_bleed, 0.0);
    assert_eq!(opaque.logical_rect, base.logical_rect);
    assert_eq!(opaque.physical_rect, base.physical_rect);

    // Near max_texture_dim at 1.5x scale: logical (328x100) = 492x150 px against max_dim=512
    // allows at most 10 px per side on X -> both axes clamp uniformly to 10 px (10/1.5 pt).
    let wide = PopupPlacement::below(PopupAnchorRect::new(20.0, 40.0, 80.0, 24.0), (328.0, 100.0), 4.0);
    let wide_base = resolve_x11_popup_geometry(&wide, (0, 0), work, 1.5, 512).expect("wide base");
    let (wide_clamped, wide_bleed) =
        resolve_x11_popup_geometry_with_shadow(&wide, (0, 0), work, 1.5, 512, 16.0, true)
            .expect("wide clamped");
    assert!((wide_bleed - (10.0 / 1.5)).abs() < 1e-4, "bleed={wide_bleed}");
    assert_eq!(
        wide_clamped.physical_rect,
        X11Rect::new(
            wide_base.physical_rect.x - 10,
            wide_base.physical_rect.y - 10,
            512,
            170,
        )
    );
    assert_eq!(
        (
            ((wide_clamped.logical_rect.width() + wide_bleed * 2.0) * 1.5).round() as u32,
            ((wide_clamped.logical_rect.height() + wide_bleed * 2.0) * 1.5).round() as u32,
        ),
        (wide_clamped.physical_rect.width, wide_clamped.physical_rect.height)
    );
}