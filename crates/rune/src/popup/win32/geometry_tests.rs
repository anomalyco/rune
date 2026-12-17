use crate::popup::{PopupAnchorRect, PopupConstraintAdjustment, PopupPlacement};

use super::super::machine::{PopupDwmChrome, WIN11_CORNER_BUILD, resolve_popup_window_chrome};
use super::{
    MonitorWorkArea, PhysicalRect, WIN32_DEFAULT_DPI, anchor_probe_screen_point, dpi_to_scale,
    physical_client_to_logical, rescale_popup_rect, resolve_popup_geometry,
    resolve_popup_geometry_with_shadow,
};

#[test]
fn dpi_to_scale_handles_standard_fractional_and_zero_fallback() {
    assert_eq!(dpi_to_scale(WIN32_DEFAULT_DPI, 2.0), 1.0);
    assert_eq!(dpi_to_scale(120, 1.0), 1.25);
    assert_eq!(dpi_to_scale(144, 1.0), 1.5);
    assert_eq!(dpi_to_scale(168, 1.0), 1.75);
    assert_eq!(dpi_to_scale(192, 1.0), 2.0);
    assert_eq!(dpi_to_scale(0, 1.5), 1.5);
    assert_eq!(dpi_to_scale(0, f32::NAN), 1.0);
}

#[test]
fn popup_extends_freely_outside_parent_window_inside_monitor_work_area() {
    // Small parent window (300x200) at (100, 100) on a 1920x1040 monitor work area.
    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    let anchor = PopupAnchorRect::new(20.0, 160.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (260.0, 320.0), 6.0);

    let res = resolve_popup_geometry(&placement, (100, 100), work, 1.0, 8192);
    // Popup starts at parent y = 198 -> screen y = 298, height = 320 -> bottom = 618 (far outside
    // the 300x200 parent window, yet comfortably inside the 1040px monitor work area!).
    assert!(!res.flipped_y);
    assert!(!res.slid_y);
    assert_eq!(res.physical_rect, PhysicalRect::new(120, 298, 260, 320));
    assert_eq!(
        res.logical_rect,
        PopupAnchorRect::new(20.0, 198.0, 260.0, 320.0)
    );
}

#[test]
fn popup_flips_above_when_bottom_would_collide_with_taskbar_work_area() {
    // 1920x1080 screen with 40px taskbar at bottom -> rcWork bottom = 1040.
    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    // Parent client at (200, 800), anchor near bottom at local y = 140..172 (screen y = 940..972).
    let anchor = PopupAnchorRect::new(40.0, 140.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (200.0, 160.0), 6.0);

    let res = resolve_popup_geometry(&placement, (200, 800), work, 1.0, 8192);
    assert!(
        res.flipped_y,
        "must flip above anchor instead of clipping behind taskbar"
    );
    // Flipped above with gap=6: top = 940 - 6 - 160 = 774.
    assert_eq!(res.physical_rect, PhysicalRect::new(240, 774, 200, 160));
    assert!(res.physical_rect.bottom() <= work.bottom as i64);
}

#[test]
fn popup_slides_and_clamps_exact_physical_pixels_at_150_percent_fractional_dpi() {
    // 2560x1400 physical work area at 150% DPI (144 DPI -> scale 1.5).
    let work = MonitorWorkArea::new(0, 0, 2560, 1400);
    // Anchor near the right edge of the monitor so popup would overflow right.
    let parent_origin = (2300, 100);
    let anchor = PopupAnchorRect::new(100.0, 20.0, 60.0, 28.0);
    let placement = PopupPlacement::below(anchor, (220.0, 150.0), 4.0).flip_x(false);

    let res = resolve_popup_geometry(&placement, parent_origin, work, 1.5, 8192);
    assert!(
        res.physical_rect.x >= work.left && res.physical_rect.right() <= work.right as i64,
        "physical popup rect {:?} must stay strictly within monitor horizontal work area {:?}",
        res.physical_rect,
        work
    );
    assert!(
        res.physical_rect.y >= work.top && res.physical_rect.bottom() <= work.bottom as i64,
        "physical popup rect {:?} must stay strictly within monitor vertical work area {:?}",
        res.physical_rect,
        work
    );
    assert!(
        res.slid_x,
        "popup overflowing right edge must slide left into work area"
    );
    assert!(!res.slid_y);
    assert!(!res.flipped_x);
    assert_eq!(res.physical_rect.width, 330);
    assert_eq!(res.physical_rect.height, 225);
    assert_eq!(res.physical_rect.right(), work.right as i64);
}

#[test]
fn secondary_monitor_negative_coordinates_flip_and_clamp_cleanly() {
    // Secondary monitor placed to the LEFT of primary: [-1920, 0) x [0, 1040).
    let left_work = MonitorWorkArea::new(-1920, 0, 0, 1040);
    // Parent window near the right edge of the left monitor: x = -220, y = 100.
    let parent_origin = (-220, 100);
    // Nested submenu expanding right of a 180px item would cross x = 0 into the other monitor.
    let anchor = PopupAnchorRect::new(0.0, 40.0, 180.0, 28.0);
    let placement = PopupPlacement::right_of(anchor, (160.0, 120.0), 4.0);

    let res = resolve_popup_geometry(&placement, parent_origin, left_work, 1.0, 8192);
    assert!(
        res.flipped_x,
        "submenu should flip to left side on right edge of left monitor"
    );
    // Flipped left of anchor [x=-220..-40] with gap=4 -> x = -220 - 4 - 160 = -384.
    assert_eq!(res.physical_rect, PhysicalRect::new(-384, 140, 160, 120));
    assert!(res.physical_rect.x >= left_work.left);
    assert!(res.physical_rect.right() <= left_work.right as i64);
}

#[test]
fn tiny_monitor_resizes_popup_to_fit_work_area_and_respects_max_texture_dim() {
    let tiny = MonitorWorkArea::new(0, 0, 300, 200);
    let anchor = PopupAnchorRect::new(10.0, 10.0, 40.0, 20.0);
    let placement = PopupPlacement::below(anchor, (500.0, 400.0), 4.0)
        .constraints(PopupConstraintAdjustment::ALL);

    let res = resolve_popup_geometry(&placement, (0, 0), tiny, 1.0, 256);
    assert!(res.resized_x);
    assert!(res.resized_y);
    assert!(res.physical_rect.width <= 256);
    assert!(res.physical_rect.height <= 200);
    assert!(res.physical_rect.x >= tiny.left && res.physical_rect.right() <= tiny.right as i64);
    assert!(res.physical_rect.y >= tiny.top && res.physical_rect.bottom() <= tiny.bottom as i64);
}

#[test]
fn nested_popup_logical_rect_is_relative_to_immediate_parent_popup_origin() {
    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    // Root popup placed at screen (300, 200).
    let root_origin = (300, 200);
    let child_anchor = PopupAnchorRect::new(0.0, 64.0, 200.0, 28.0);
    let child_placement = PopupPlacement::right_of(child_anchor, (150.0, 100.0), 4.0);

    let child = resolve_popup_geometry(&child_placement, root_origin, work, 2.0, 8192);
    // Logical x relative to root popup: 200 + 4 = 204, y = 64 -> physical offset (+408, +128).
    assert_eq!(child.physical_rect, PhysicalRect::new(708, 328, 300, 200));
    assert_eq!(
        child.logical_rect,
        PopupAnchorRect::new(204.0, 64.0, 150.0, 100.0)
    );
}

#[test]
fn anchor_probe_point_and_rescale_handle_dpi_change_cleanly() {
    let probe = anchor_probe_screen_point(
        (-1000, 200),
        PopupAnchorRect::new(40.0, 20.0, 80.0, 20.0),
        1.5,
    );
    // Center is (80, 30) logical -> (120, 45) physical -> (-880, 245).
    assert_eq!(probe, (-880, 245));

    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    let (phys, log) = rescale_popup_rect((1700, 900), (1600, 800), (200.0, 120.0), work, 2.0, 8192);
    // At 2x, 200x120 logical = 400x240 physical -> clamped to right=1920 (x=1520), bottom=1040 (y=800).
    assert_eq!(phys, PhysicalRect::new(1520, 800, 400, 240));
    assert_eq!(log, PopupAnchorRect::new(-40.0, 0.0, 200.0, 120.0));

    assert_eq!(physical_client_to_logical(150, 75, 1.5), (100.0, 50.0));
}

#[test]
fn win32_shadow_insets_expand_only_under_direct_composition_and_clamp_to_zero_on_opaque_fallbacks() {
    let dcomp = resolve_popup_window_chrome(Some(WIN11_CORNER_BUILD), true, false, true);
    let opaque_w11 = resolve_popup_window_chrome(Some(WIN11_CORNER_BUILD), false, false, true);
    let opaque_w10 = resolve_popup_window_chrome(Some(19045), false, false, true);

    assert_eq!(dcomp.dwm, PopupDwmChrome::TransparentDirectComposition);
    assert!(dcomp.dwm.supports_transparency());
    assert_eq!(dcomp.dwm.effective_shadow_insets(16.0), 16.0);
    assert_eq!(dcomp.dwm.effective_shadow_insets(f32::NAN), 0.0);
    assert_eq!(dcomp.dwm.effective_shadow_insets(-8.0), 0.0);

    assert_eq!(opaque_w11.dwm, PopupDwmChrome::OpaqueWin11RoundSmall);
    assert!(!opaque_w11.dwm.supports_transparency());
    assert_eq!(opaque_w11.dwm.effective_shadow_insets(16.0), 0.0);

    assert_eq!(opaque_w10.dwm, PopupDwmChrome::OpaqueWin10DropShadow);
    assert!(!opaque_w10.dwm.supports_transparency());
    assert_eq!(opaque_w10.dwm.effective_shadow_insets(16.0), 0.0);

    // 1920x1040 work area at 1.5x DPI (144 DPI): 16 pt bleed = 24 physical px on each side.
    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    let anchor = PopupAnchorRect::new(40.0, 60.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (200.0, 100.0), 6.0);

    let base = resolve_popup_geometry(&placement, (100, 100), work, 1.5, 8192);
    let (dcomp_res, dcomp_bleed) = resolve_popup_geometry_with_shadow(
        &placement,
        (100, 100),
        work,
        1.5,
        8192,
        dcomp.dwm.effective_shadow_insets(16.0),
    );
    let (opaque_res, opaque_bleed) = resolve_popup_geometry_with_shadow(
        &placement,
        (100, 100),
        work,
        1.5,
        8192,
        opaque_w11.dwm.effective_shadow_insets(16.0),
    );

    // DComp expands physical_rect outward by 24 px on all 4 sides while keeping logical_rect exact.
    assert_eq!(dcomp_bleed, 16.0);
    assert_eq!(dcomp_res.logical_rect, base.logical_rect);
    assert_eq!(
        dcomp_res.physical_rect,
        PhysicalRect::new(
            base.physical_rect.x - 24,
            base.physical_rect.y - 24,
            base.physical_rect.width + 48,
            base.physical_rect.height + 48,
        )
    );
    // Opaque fallback keeps physical_rect identical to base (zero opaque shadow border).
    assert_eq!(opaque_bleed, 0.0);
    assert_eq!(opaque_res.logical_rect, base.logical_rect);
    assert_eq!(opaque_res.physical_rect, base.physical_rect);
}

#[test]
fn win32_shadow_insets_clamp_uniformly_across_both_axes_near_max_texture_dim() {
    // Card width 500 is 12 px below max_dim=512 (so X can fit at most 6 px per side), while card
    // height 120 has 196 px headroom per side. Both axes MUST clamp uniformly to 6 px (effective
    // bleed 6.0) so physical surface, PopupContent viewport, and nested origins stay 1:1.
    let work = MonitorWorkArea::new(0, 0, 1920, 1040);
    let anchor = PopupAnchorRect::new(40.0, 60.0, 120.0, 32.0);
    let placement = PopupPlacement::below(anchor, (500.0, 120.0), 6.0);

    let base = resolve_popup_geometry(&placement, (100, 100), work, 1.0, 512);
    let (clamped, eff_bleed) =
        resolve_popup_geometry_with_shadow(&placement, (100, 100), work, 1.0, 512, 16.0);

    assert_eq!(eff_bleed, 6.0);
    assert_eq!(clamped.logical_rect, base.logical_rect);
    assert_eq!(
        clamped.physical_rect,
        PhysicalRect::new(
            base.physical_rect.x - 6,
            base.physical_rect.y - 6,
            512,
            132,
        )
    );
    // Exact 1:1 agreement with PopupContent viewport (logical + 2 * eff_bleed) at scale 1.0.
    assert_eq!(
        (
            (clamped.logical_rect.width() + eff_bleed * 2.0).round() as u32,
            (clamped.logical_rect.height() + eff_bleed * 2.0).round() as u32,
        ),
        (clamped.physical_rect.width, clamped.physical_rect.height)
    );

    // At exact max_dim on one axis (512x120), uniform bleed collapses to 0.0 on BOTH axes.
    let full_width = PopupPlacement::below(anchor, (512.0, 120.0), 6.0);
    let base_full = resolve_popup_geometry(&full_width, (100, 100), work, 1.0, 512);
    let (zeroed, zero_bleed) =
        resolve_popup_geometry_with_shadow(&full_width, (100, 100), work, 1.0, 512, 16.0);
    assert_eq!(zero_bleed, 0.0);
    assert_eq!(zeroed.physical_rect, base_full.physical_rect);

    // At 1.5x fractional DPI, an unclamped 1.0 pt bleed rounds to 2 physical px per side;
    // effective_bleed MUST report the exact physical-matched logical inset (2.0 / 1.5 pt).
    let frac_card = PopupPlacement::below(anchor, (200.0, 100.0), 6.0);
    let frac_base = resolve_popup_geometry(&frac_card, (100, 100), work, 1.5, 8192);
    let (frac_res, frac_bleed) =
        resolve_popup_geometry_with_shadow(&frac_card, (100, 100), work, 1.5, 8192, 1.0);
    assert_eq!(frac_bleed, 2.0 / 1.5);
    assert_eq!(
        frac_res.physical_rect,
        PhysicalRect::new(
            frac_base.physical_rect.x - 2,
            frac_base.physical_rect.y - 2,
            frac_base.physical_rect.width + 4,
            frac_base.physical_rect.height + 4,
        )
    );
    assert_eq!(
        (
            ((frac_res.logical_rect.width() + frac_bleed * 2.0) * 1.5).round() as u32,
            ((frac_res.logical_rect.height() + frac_bleed * 2.0) * 1.5).round() as u32,
        ),
        (frac_res.physical_rect.width, frac_res.physical_rect.height)
    );
}
