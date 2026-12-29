use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};

use super::*;
use crate::window::placement::{placement_to_reopen_state, should_center_on_create};
use crate::window::state::{ReopenState, apply_create_plan};
use crate::windows::{OpenAs, WindowOptions, WindowPlacement};

fn phys_display(
    origin: (i32, i32),
    size: (u32, u32),
    work_origin: (i32, i32),
    work_size: (u32, u32),
    scale: f64,
) -> DisplayArea {
    DisplayArea {
        bounds: DesktopRect::from_ints(origin, size),
        work_area: DesktopRect::from_ints(work_origin, work_size),
        threshold_scale: scale,
        backing_scale: scale,
    }
}

fn mac_display(
    origin_pt: (f64, f64),
    size_pt: (f64, f64),
    work_origin_pt: (f64, f64),
    work_size_pt: (f64, f64),
    scale: f64,
) -> DisplayArea {
    DisplayArea {
        bounds: DesktopRect {
            x: origin_pt.0,
            y: origin_pt.1,
            width: size_pt.0,
            height: size_pt.1,
        },
        work_area: DesktopRect {
            x: work_origin_pt.0,
            y: work_origin_pt.1,
            width: work_size_pt.0,
            height: work_size_pt.1,
        },
        threshold_scale: 1.0,
        backing_scale: scale,
    }
}

fn phys_pos(x: i32, y: i32) -> Option<Position> {
    Some(Position::Physical(PhysicalPosition::new(x, y)))
}

fn log_pos(x: f64, y: f64) -> Option<Position> {
    Some(Position::Logical(LogicalPosition::new(x, y)))
}

fn phys_size(w: u32, h: u32) -> Option<Size> {
    Some(Size::Physical(PhysicalSize::new(w, h)))
}

fn log_size(w: f64, h: f64) -> Option<Size> {
    Some(Size::Logical(LogicalSize::new(w, h)))
}

#[test]
fn disconnected_monitor_drops_position_in_every_direction() {
    let primary = [phys_display((0, 0), (1920, 1080), (0, 0), (1920, 1040), 1.0)];
    let sz = phys_size(1000, 700);

    // Connected primary: kept.
    assert_eq!(filter_reopen_position(phys_pos(120, 80), sz, false, false, &primary, 1.0), phys_pos(120, 80));

    // Unplugged monitors to the right, left (negative X), above (negative Y), and below.
    for gone in [(2000, 100), (1920, 0), (-1920, 100), (-1200, 100), (200, -1080), (200, 1100)] {
        assert_eq!(
            filter_reopen_position(phys_pos(gone.0, gone.1), sz, false, false, &primary, 1.0),
            None,
            "expected disconnected coordinate {gone:?} to drop position",
        );
    }

    // Windows maximized invisible 8px border bleeding from an unplugged right or bottom monitor
    // must NOT keep the window on the unplugged monitor.
    assert_eq!(
        filter_reopen_position(phys_pos(1912, -8), phys_size(1920, 1040), false, false, &primary, 1.0),
        None,
    );
    assert_eq!(
        filter_reopen_position(phys_pos(100, 1032), phys_size(1200, 800), false, false, &primary, 1.0),
        None,
    );
}

#[test]
fn negative_secondary_monitors_and_dwm_snapped_borders_stay_visible() {
    let monitors = [
        phys_display((0, 0), (1920, 1080), (0, 0), (1920, 1040), 1.0),
        phys_display((-1920, 0), (1920, 1080), (-1920, 0), (1920, 1040), 1.0),
        phys_display((-500, -1440), (2560, 1440), (-500, -1440), (2560, 1400), 1.0),
    ];

    // Window on left negative-X monitor.
    assert_eq!(
        filter_reopen_position(phys_pos(-1600, 120), phys_size(1200, 800), false, false, &monitors, 1.0),
        phys_pos(-1600, 120),
    );
    // Window on top negative-Y monitor.
    assert_eq!(
        filter_reopen_position(phys_pos(-400, -1300), phys_size(1400, 900), false, false, &monitors, 1.0),
        phys_pos(-400, -1300),
    );
    // Windows snapped left edge with -7px invisible DWM resize margin.
    assert_eq!(
        filter_reopen_position(phys_pos(-7, 0), phys_size(960, 1040), false, false, &monitors, 1.0),
        phys_pos(-7, 0),
    );
    // Windows maximized window saved without `restore`: -8px invisible border at 1x -> 24px of
    // 32px top strip remains visible (>= 16px).
    assert_eq!(
        filter_reopen_position(phys_pos(-8, -8), phys_size(1920, 1040), false, false, &monitors, 1.0),
        phys_pos(-8, -8),
    );
    // Window spanning the seam between the left secondary and primary monitor.
    assert_eq!(
        filter_reopen_position(phys_pos(-300, 200), phys_size(800, 600), false, false, &monitors, 1.0),
        phys_pos(-300, 200),
    );
}

#[test]
fn hidpi_physical_thresholds_scale_with_candidate_monitor() {
    let hidpi_2x = [phys_display((0, 0), (3840, 2160), (0, 0), (3840, 2080), 2.0)];
    let sz = phys_size(1600, 1000);

    // At 2x: MIN_GRAB_WIDTH_PT (64pt) = 128px, MIN_GRAB_HEIGHT_PT (16pt) = 32px,
    // TITLEBAR_STRIP_PT (32pt) = 64px.
    // 80px horizontal overlap would pass at 1x, but at 2x it is only 40pt -> rejected.
    assert_eq!(filter_reopen_position(phys_pos(3840 - 80, 100), sz, false, false, &hidpi_2x, 2.0), None);
    assert_eq!(filter_reopen_position(phys_pos(3840 - 127, 100), sz, false, false, &hidpi_2x, 2.0), None);
    assert_eq!(
        filter_reopen_position(phys_pos(3840 - 128, 100), sz, false, false, &hidpi_2x, 2.0),
        phys_pos(3840 - 128, 100),
    );

    // Maximized -16px border at 2x leaves 48px (24pt) of 64px top strip visible -> kept.
    assert_eq!(
        filter_reopen_position(phys_pos(-16, -16), phys_size(3840, 2080), false, false, &hidpi_2x, 2.0),
        phys_pos(-16, -16),
    );
    // Pushed above top edge by 33px at 2x leaves 31px (< 32px) -> rejected; 32px passes.
    assert_eq!(filter_reopen_position(phys_pos(200, -33), sz, false, false, &hidpi_2x, 2.0), None);
    assert_eq!(
        filter_reopen_position(phys_pos(200, -32), sz, false, false, &hidpi_2x, 2.0),
        phys_pos(200, -32),
    );

    // Fractional 1.5x DPI (Windows 150%): 64 * 1.5 = 96px exact.
    let hidpi_150 = [phys_display((0, 0), (2880, 1800), (0, 0), (2880, 1740), 1.5)];
    assert_eq!(filter_reopen_position(phys_pos(2880 - 95, 100), sz, false, false, &hidpi_150, 1.5), None);
    assert_eq!(
        filter_reopen_position(phys_pos(2880 - 96, 100), sz, false, false, &hidpi_150, 1.5),
        phys_pos(2880 - 96, 100),
    );

    // Fractional 1.25x DPI (Windows 125%): 64 * 1.25 = 80px exact.
    let hidpi_125 = [phys_display((0, 0), (2400, 1500), (0, 0), (2400, 1450), 1.25)];
    assert_eq!(filter_reopen_position(phys_pos(2400 - 79, 100), sz, false, false, &hidpi_125, 1.25), None);
    assert_eq!(
        filter_reopen_position(phys_pos(2400 - 80, 100), sz, false, false, &hidpi_125, 1.25),
        phys_pos(2400 - 80, 100),
    );
}

#[test]
fn partially_offscreen_titlebars_enforce_top_strip_and_work_area_boundaries() {
    let display = [phys_display((0, 0), (1920, 1080), (0, 48), (1920, 992), 1.0)];
    let sz = phys_size(800, 600);

    // Body overlaps screen [48..500], but titlebar [-100..-68] is completely above display.
    assert_eq!(filter_reopen_position(phys_pos(200, -100), sz, false, false, &display, 1.0), None);

    // Normal window at y = 0: titlebar [0..32] is completely hidden behind 48px top taskbar.
    assert_eq!(filter_reopen_position(phys_pos(200, 0), sz, false, false, &display, 1.0), None);
    // At y = 31: [31..63] overlaps [48..1040] by 15px (< 16px) -> rejected.
    assert_eq!(filter_reopen_position(phys_pos(200, 31), sz, false, false, &display, 1.0), None);
    // At y = 32: [32..64] overlaps [48..1040] by 16px (>= 16px) -> kept.
    assert_eq!(
        filter_reopen_position(phys_pos(200, 32), sz, false, false, &display, 1.0),
        phys_pos(200, 32),
    );

    // Bottom taskbar ends work_area at y = 48 + 992 = 1040.
    // At y = 1025: 15px visible above bottom taskbar -> rejected.
    assert_eq!(filter_reopen_position(phys_pos(200, 1025), sz, false, false, &display, 1.0), None);
    // At y = 1024: 16px visible above bottom taskbar -> kept.
    assert_eq!(
        filter_reopen_position(phys_pos(200, 1024), sz, false, false, &display, 1.0),
        phys_pos(200, 1024),
    );

    // Left edge: width = 800, x = -737 leaves 63px -> rejected; x = -736 leaves 64px -> kept.
    assert_eq!(filter_reopen_position(phys_pos(-737, 100), sz, false, false, &display, 1.0), None);
    assert_eq!(
        filter_reopen_position(phys_pos(-736, 100), sz, false, false, &display, 1.0),
        phys_pos(-736, 100),
    );

    // Full-screen window on the connected monitor at y = 0 checks full bounds (not work_area), so
    // it stays on that monitor despite the 48px top taskbar.
    assert_eq!(
        filter_reopen_position(phys_pos(0, 0), phys_size(1920, 1080), true, false, &display, 1.0),
        phys_pos(0, 0),
    );
    // Full-screen window saved on a disconnected secondary monitor is still dropped.
    assert_eq!(
        filter_reopen_position(phys_pos(1920, 0), phys_size(1920, 1080), true, false, &display, 1.0),
        None,
    );
}

#[test]
fn macos_logical_space_avoids_mixed_scale_physical_overlap_and_handles_clamshell() {
    // Only the 2x built-in display remains after unplugging a 1x external display at x = 1512pt.
    // Built-in physical width is 3024px, logical width is 1512pt, menu bar 38pt, dock 70pt.
    let builtin_only = [mac_display((0.0, 0.0), (1512.0, 982.0), (0.0, 38.0), (1512.0, 874.0), 2.0)];

    // Window previously on unplugged 1x external: physical (2000, 500) / 1.0 = logical (2000, 500).
    // Even though 2000 < 3024 in physical space, it is off-screen in global logical points!
    let on_gone_1x = WindowPlacement {
        position: (2000, 500),
        content_size: (1200, 800),
        scale: 1.0,
        ..Default::default()
    };
    let (pos_1x, sz_1x) = placement_to_reopen_state(on_gone_1x, true, false);
    assert_eq!(
        filter_reopen_position(pos_1x, size_for_plan(sz_1x, None), false, true, &builtin_only, 2.0),
        None,
    );

    // Window saved on the connected 2x built-in: physical (2000, 500) / 2.0 = logical (1000, 250).
    let on_builtin_2x = WindowPlacement {
        position: (2000, 500),
        content_size: (1600, 1000),
        scale: 2.0,
        ..Default::default()
    };
    let (pos_2x, sz_2x) = placement_to_reopen_state(on_builtin_2x, true, false);
    assert_eq!(
        filter_reopen_position(pos_2x, size_for_plan(sz_2x, None), false, true, &builtin_only, 2.0),
        log_pos(1000.0, 250.0),
    );

    // Window saved below a 25pt external menu bar restored onto a 38pt notched built-in:
    // top strip [25..57] overlaps [38..912] by 19pt (>= 16pt) -> kept.
    assert_eq!(
        filter_reopen_position(log_pos(100.0, 25.0), log_size(800.0, 600.0), false, true, &builtin_only, 2.0),
        log_pos(100.0, 25.0),
    );

    // Clamshell mode: built-in lid closed, only external 1x monitor above at negative Y remains.
    let external_only = [mac_display((-500.0, -1440.0), (2560.0, 1440.0), (-500.0, -1415.0), (2560.0, 1415.0), 1.0)];
    assert_eq!(
        filter_reopen_position(pos_2x, size_for_plan(sz_2x, None), false, true, &external_only, 1.0),
        None,
    );
    assert_eq!(
        filter_reopen_position(log_pos(-400.0, -1300.0), log_size(1200.0, 800.0), false, true, &external_only, 1.0),
        log_pos(-400.0, -1300.0),
    );

    // Invalid saved scale on macOS yields Position::Physical, converted with fallback_scale (2.0).
    assert_eq!(
        filter_reopen_position(phys_pos(2000, 500), phys_size(1200, 800), false, true, &builtin_only, 2.0),
        phys_pos(2000, 500),
    );
    assert_eq!(
        filter_reopen_position(phys_pos(3200, 500), phys_size(1200, 800), false, true, &builtin_only, 2.0),
        None,
    );
}

#[test]
fn handles_tiny_windows_empty_monitors_invalid_work_area_and_non_finite_inputs() {
    let primary = [phys_display((0, 0), (1920, 1080), (0, 0), (1920, 1040), 1.0)];

    // Small utility window completely on-screen passes (thresholds cap at window dimensions).
    assert_eq!(
        filter_reopen_position(phys_pos(100, 100), phys_size(24, 12), false, false, &primary, 1.0),
        phys_pos(100, 100),
    );
    // Small utility window half off the right edge is rejected.
    assert_eq!(
        filter_reopen_position(phys_pos(1908, 100), phys_size(24, 12), false, false, &primary, 1.0),
        None,
    );

    // Empty monitor list or all-zero-sized / non-finite monitor list drops position safely.
    assert_eq!(filter_reopen_position(phys_pos(100, 100), phys_size(800, 600), false, false, &[], 1.0), None);
    let broken = [
        phys_display((0, 0), (0, 0), (0, 0), (0, 0), 1.0),
        mac_display((f64::NAN, 0.0), (1920.0, 1080.0), (0.0, 0.0), (0.0, 0.0), 1.0),
    ];
    assert_eq!(filter_reopen_position(phys_pos(100, 100), phys_size(800, 600), false, false, &broken, 1.0), None);

    // Invalid (zero) work_area falls back to display bounds.
    let zero_work = [phys_display((0, 0), (1920, 1080), (0, 0), (0, 0), 1.0)];
    assert_eq!(
        filter_reopen_position(phys_pos(100, 100), phys_size(800, 600), false, false, &zero_work, 1.0),
        phys_pos(100, 100),
    );

    // Non-finite / overflowing logical positions and None position return None without panicking.
    assert_eq!(filter_reopen_position(None, phys_size(800, 600), false, false, &primary, 1.0), None);
    for bad in [(f64::NAN, 100.0), (f64::INFINITY, 100.0), (100.0, f64::NEG_INFINITY), (f64::MAX, 0.0)] {
        assert_eq!(filter_reopen_position(log_pos(bad.0, bad.1), log_size(800.0, 600.0), false, true, &primary, 1.0), None);
    }

    // Fallback logical size (when saved placement had zero size) scales by candidate display DPI.
    let hidpi = [phys_display((0, 0), (3840, 2160), (0, 0), (3840, 2080), 2.0)];
    // Logical width 400pt -> 800px at 2x: x = -672 leaves 128px (64pt) visible -> kept.
    assert_eq!(
        filter_reopen_position(phys_pos(-672, 100), log_size(400.0, 300.0), false, false, &hidpi, 2.0),
        phys_pos(-672, 100),
    );
    assert_eq!(
        filter_reopen_position(phys_pos(-673, 100), log_size(400.0, 300.0), false, false, &hidpi, 2.0),
        None,
    );

    // Absent or zero size falls back to a 1x1 origin-containment check without inflating width.
    assert_eq!(filter_reopen_position(phys_pos(100, 100), None, false, false, &primary, 1.0), phys_pos(100, 100));
    assert_eq!(filter_reopen_position(phys_pos(-100, 100), None, false, false, &primary, 1.0), None);
    assert_eq!(filter_reopen_position(phys_pos(100, 100), phys_size(0, 0), false, false, &primary, 1.0), phys_pos(100, 100));
}

#[test]
fn end_to_end_reopen_plan_preserves_size_maximized_and_fullscreen_when_display_is_gone() {
    let primary = [phys_display((0, 0), (1920, 1080), (0, 0), (1920, 1040), 1.0)];

    // Saved maximized window whose OS restore frame lived on a now-disconnected right monitor.
    let saved_max = WindowPlacement {
        position: (1920, 0),
        content_position: (1920, 0),
        content_size: (2560, 1400),
        scale: 1.0,
        maximized: true,
        minimized: false,
        full_screen: false,
        restore: Some(((2100, 120), (1280, 760))),
        display: Some(((1920, 0), (2560, 1440))),
        work_area: Some(((1920, 0), (2560, 1400))),
    };
    let (pos, size) = placement_to_reopen_state(saved_max, false, false);
    let mut reopen = ReopenState::new(OpenAs::Normal.maximized(saved_max.maximized));
    reopen.seed_initial(pos, size);

    let mut plan = reopen.create_plan(true, false);
    let base = WindowOptions::default().attributes("App", (800.0, 600.0), None, true);
    let frame_size = size_for_plan(plan.size, base.inner_size);
    plan.position = filter_reopen_position(plan.position, frame_size, plan.open_as.full_screens(), false, &primary, 1.0);

    assert_eq!(plan.position, None);
    assert_eq!(plan.size, Some(RestoredSize::Physical(1280, 760)));
    assert_eq!(plan.open_as, OpenAs::Maximized);
    assert!(!should_center_on_create(false, None, None, false, plan.position));

    let attrs = apply_create_plan(base, plan, false);
    assert_eq!(attrs.position, None, "off-screen position must fall back to default OS placement");
    assert_eq!(attrs.inner_size, Some(Size::Physical(PhysicalSize::new(1280, 760))));
    assert!(attrs.maximized, "maximized flag must still apply");

    // Full-screen window on a disconnected monitor keeps full-screen and saved size.
    let saved_fs = WindowPlacement {
        position: (-1920, 0),
        content_size: (1100, 720),
        scale: 1.0,
        full_screen: true,
        ..Default::default()
    };
    let (pos, size) = placement_to_reopen_state(saved_fs, false, false);
    let mut reopen_fs = ReopenState::new(OpenAs::Normal.full_screen(true));
    reopen_fs.seed_initial(pos, size);
    let mut plan_fs = reopen_fs.create_plan(true, false);
    let base_fs = WindowOptions::default().attributes("App", (800.0, 600.0), None, true);
    plan_fs.position = filter_reopen_position(
        plan_fs.position,
        size_for_plan(plan_fs.size, base_fs.inner_size),
        plan_fs.open_as.full_screens(),
        false,
        &primary,
        1.0,
    );
    let attrs_fs = apply_create_plan(base_fs, plan_fs, false);
    assert_eq!(attrs_fs.position, None);
    assert_eq!(attrs_fs.inner_size, Some(Size::Physical(PhysicalSize::new(1100, 720))));
    assert!(attrs_fs.fullscreen.is_some(), "full_screen must still apply");

    // A `.centered()` window hidden and reopened after its display is unplugged re-centres.
    assert!(should_center_on_create(true, None, None, false, plan.position));
}

#[test]
fn window_plan_filters_reopen_position_before_center_and_apply() {
    let plan_rs = include_str!("../../../../rune-host/src/window/host/create/plan.rs");
    let filter_at = plan_rs
        .find("filter_reopen_position(")
        .expect("window_plan must filter restored position against connected displays");
    let clamp_at = plan_rs
        .find("clamp_reopen_frame(")
        .expect("window_plan must clamp restored frame when ClampToNearest is selected");
    let center_at = plan_rs
        .find("should_center_on_create(")
        .expect("window_plan must compute should_center_on_create");
    let apply_at = plan_rs
        .find("apply_create_plan(")
        .expect("window_plan must apply create plan");
    assert!(filter_at < center_at, "filter_reopen_position must run before should_center_on_create");
    assert!(clamp_at < center_at, "clamp_reopen_frame must run before should_center_on_create");
    assert!(center_at < apply_at, "should_center_on_create must run before apply_create_plan");
}

#[test]
fn clamp_to_nearest_disconnected_monitor_and_oversized_preserves_aspect_ratio() {
    // Built-in 1440x900 macOS display with 25 pt menu bar and 15 pt bottom Dock (work area 1440x860).
    let builtin = [mac_display((0.0, 0.0), (1440.0, 900.0), (0.0, 25.0), (1440.0, 860.0), 2.0)];

    // 1600x1000 (16:10) saved on an unplugged external display to the right shrinks by 0.86 to
    // 1376x860 and hugs the right edge of the work area (x = 1440 - 1376 = 64, y = 25).
    let (pos, size) = clamp_reopen_frame(
        log_pos(2000.0, 100.0),
        Some(RestoredSize::Logical(1600.0, 1000.0)),
        None,
        None,
        None,
        false,
        true,
        &builtin,
        2.0,
    );
    assert_eq!(pos, log_pos(64.0, 25.0));
    assert_eq!(size, Some(RestoredSize::Logical(1376.0, 860.0)));

    // Default Drop policy remains unchanged: position dropped, oversized size untouched.
    assert_eq!(
        filter_reopen_position(
            log_pos(2000.0, 100.0),
            log_size(1600.0, 1000.0),
            false,
            true,
            &builtin,
            2.0,
        ),
        None,
    );
    assert_eq!(
        ReopenState::new(OpenAs::Normal).offscreen_placement,
        crate::OffscreenPlacement::Drop,
    );

    // Explicit aspect_ratio overrides the saved frame's ratio when shrinking.
    let (pos, size) = clamp_reopen_frame(
        log_pos(2000.0, 100.0),
        Some(RestoredSize::Logical(1600.0, 1000.0)),
        None,
        None,
        Some((1.0, 1.0)),
        false,
        true,
        &builtin,
        2.0,
    );
    assert_eq!(pos, log_pos(1440.0 - 860.0, 25.0));
    assert_eq!(size, Some(RestoredSize::Logical(860.0, 860.0)));

    // min_inner_size is respected when the target work area can hold it.
    let (pos, size) = clamp_reopen_frame(
        log_pos(2000.0, 0.0),
        Some(RestoredSize::Logical(2880.0, 800.0)),
        None,
        log_size(600.0, 500.0),
        None,
        false,
        true,
        &builtin,
        2.0,
    );
    assert_eq!(pos, log_pos(0.0, 25.0));
    assert_eq!(size, Some(RestoredSize::Logical(1440.0, 500.0)));

    // Oversized fallback_inner_size (when plan_size is None) is also shrunk into a RestoredSize.
    let (pos, size) = clamp_reopen_frame(
        phys_pos(3000, 50),
        None,
        phys_size(2000, 1000),
        None,
        None,
        false,
        false,
        &[phys_display((0, 0), (1920, 1080), (0, 0), (1600, 1000), 1.0)],
        1.0,
    );
    assert_eq!(pos, phys_pos(0, 50));
    assert_eq!(size, Some(RestoredSize::Physical(1600, 800)));
}

#[test]
fn clamp_to_nearest_handles_negative_coordinates_and_multi_monitor() {
    let left = phys_display((-1920, -200), (1920, 1080), (-1920, -200), (1920, 1040), 1.0);
    let primary = phys_display((0, 0), (1920, 1080), (0, 0), (1920, 1040), 1.0);
    let above = phys_display((-500, -1440), (2560, 1440), (-500, -1440), (2560, 1400), 1.0);
    let monitors = [left, primary, above];

    // Already completely inside a negative-coordinate display: returned untouched.
    let (pos, size) = clamp_reopen_frame(
        phys_pos(-1600, -100),
        Some(RestoredSize::Physical(1200, 800)),
        None,
        None,
        None,
        false,
        false,
        &monitors,
        1.0,
    );
    assert_eq!(pos, phys_pos(-1600, -100));
    assert_eq!(size, Some(RestoredSize::Physical(1200, 800)));

    // Disconnected far-left / negative-Y monitor clamps to `left` (nearest by edge distance).
    let (pos, size) = clamp_reopen_frame(
        phys_pos(-4000, -500),
        Some(RestoredSize::Physical(800, 600)),
        None,
        None,
        None,
        false,
        false,
        &monitors,
        1.0,
    );
    assert_eq!(pos, phys_pos(-1920, -200));
    assert_eq!(size, Some(RestoredSize::Physical(800, 600)));

    // Disconnected monitor far above clamps to `above` (negative Y preserved).
    let (pos, size) = clamp_reopen_frame(
        phys_pos(100, -3000),
        Some(RestoredSize::Physical(1000, 700)),
        None,
        None,
        None,
        false,
        false,
        &monitors,
        1.0,
    );
    assert_eq!(pos, phys_pos(100, -1440));
    assert_eq!(size, Some(RestoredSize::Physical(1000, 700)));

    // Straddling `left` (300 px) and `primary` (500 px) picks `primary` (largest overlap).
    let (pos, size) = clamp_reopen_frame(
        phys_pos(-300, 200),
        Some(RestoredSize::Physical(800, 600)),
        None,
        None,
        None,
        false,
        false,
        &monitors,
        1.0,
    );
    assert_eq!(pos, phys_pos(0, 200));
    assert_eq!(size, Some(RestoredSize::Physical(800, 600)));

    // Straddling `left` (600 px) and `primary` (200 px) picks `left` and shifts inside its right edge.
    let (pos, size) = clamp_reopen_frame(
        phys_pos(-600, 200),
        Some(RestoredSize::Physical(800, 600)),
        None,
        None,
        None,
        false,
        false,
        &monitors,
        1.0,
    );
    assert_eq!(pos, phys_pos(-800, 200));
    assert_eq!(size, Some(RestoredSize::Physical(800, 600)));
}

#[test]
fn clamp_to_nearest_preserves_fullscreen_bounds_and_handles_invalid_inputs() {
    let primary = phys_display((0, 0), (1920, 1080), (0, 40), (1920, 1000), 1.0);
    let secondary = phys_display((1920, 0), (2560, 1440), (1920, 40), (2560, 1360), 1.0);

    // Full-screen window on a connected secondary monitor uses full bounds and stays untouched.
    let (pos, size) = clamp_reopen_frame(
        phys_pos(1920, 0),
        Some(RestoredSize::Physical(2560, 1440)),
        None,
        None,
        None,
        true,
        false,
        &[primary, secondary],
        1.0,
    );
    assert_eq!(pos, phys_pos(1920, 0));
    assert_eq!(size, Some(RestoredSize::Physical(2560, 1440)));

    // Full-screen window from a disconnected secondary monitor clamps to primary's full bounds.
    let (pos, size) = clamp_reopen_frame(
        phys_pos(1920, 0),
        Some(RestoredSize::Physical(2560, 1440)),
        None,
        None,
        None,
        true,
        false,
        &[primary],
        1.0,
    );
    assert_eq!(pos, phys_pos(0, 0));
    assert_eq!(size, Some(RestoredSize::Physical(1920, 1080)));

    // Empty/invalid display list, None position, and non-finite coordinates drop position.
    let saved_sz = Some(RestoredSize::Logical(800.0, 600.0));
    assert_eq!(
        clamp_reopen_frame(log_pos(100.0, 100.0), saved_sz, None, None, None, false, true, &[], 1.0),
        (None, saved_sz),
    );
    let broken = [phys_display((0, 0), (0, 0), (0, 0), (0, 0), 1.0)];
    assert_eq!(
        clamp_reopen_frame(phys_pos(100, 100), saved_sz, None, None, None, false, false, &broken, 1.0),
        (None, saved_sz),
    );
    assert_eq!(
        clamp_reopen_frame(None, saved_sz, None, None, None, false, false, &[primary], 1.0),
        (None, saved_sz),
    );
    for bad in [(f64::NAN, 0.0), (0.0, f64::INFINITY), (f64::NEG_INFINITY, 0.0)] {
        assert_eq!(
            clamp_reopen_frame(log_pos(bad.0, bad.1), saved_sz, None, None, None, false, true, &[primary], 1.0),
            (None, saved_sz),
        );
    }

    // Overflow-safe distance when coordinates are huge (1e200 would overflow dx*dx to infinity).
    let far_left = mac_display((-1e200, 0.0), (1000.0, 1000.0), (-1e200, 0.0), (1000.0, 1000.0), 1.0);
    let (pos, size) = clamp_reopen_frame(
        log_pos(1e200, 0.0),
        saved_sz,
        None,
        None,
        None,
        false,
        true,
        &[far_left, primary],
        1.0,
    );
    assert_eq!(pos, log_pos(1920.0 - 800.0, 40.0));
    assert_eq!(size, saved_sz);
}
