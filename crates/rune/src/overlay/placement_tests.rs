use super::*;

fn spec(edge: ScreenEdge, margin: f32, align: Align, inset: f32, size: (f32, f32)) -> Placement {
    Placement { size, edge, margin, align, inset }
}

fn edge_opt(edge: ScreenEdge, margin: f32, align: Align, inset: f32) -> Option<OverlayPlacement> {
    Some(OverlayPlacement::Edge { edge, margin, align, inset })
}

#[test]
fn bottom_taskbar_matches_for_spec_edge_and_overlay_placement_edge() {
    let display = ((0, 0), (1920, 1080));
    let work = ((0, 0), (1920, 1032)); // 48 px bottom taskbar
    let at = spec(ScreenEdge::Bottom, 16.0, Align::Start, 12.0, (300.0, 80.0));
    let expected = PhysicalPosition::new(12, 1032 - 80 - 16);
    assert_eq!(position_in(display, work, 1.0, at, None), expected);
    assert_eq!(
        position_in(
            display,
            work,
            1.0,
            spec(ScreenEdge::Top, 0.0, Align::Center, 0.0, (300.0, 80.0)),
            edge_opt(ScreenEdge::Bottom, 16.0, Align::Start, 12.0),
        ),
        expected,
        "OverlayPlacement::Edge overrides spec fields and uses the same work area",
    );
    // Align::End clears the bottom taskbar too.
    assert_eq!(
        position_in(display, work, 1.0, at, edge_opt(ScreenEdge::Bottom, 0.0, Align::End, 0.0)),
        PhysicalPosition::new(1620, 952),
    );
}

#[test]
fn top_left_and_right_taskbars_anchor_all_four_sides_of_work_area() {
    let display = ((0, 0), (1920, 1080));
    let size = (300.0, 80.0);

    // 48 px top taskbar.
    let top_bar = ((0, 48), (1920, 1032));
    for placement in [None, edge_opt(ScreenEdge::Top, 16.0, Align::Center, 0.0)] {
        assert_eq!(
            position_in(display, top_bar, 1.0, spec(ScreenEdge::Top, 16.0, Align::Center, 0.0, size), placement),
            PhysicalPosition::new((1920 - 300) / 2, 48 + 16),
        );
    }

    // 64 px left taskbar shifts Start, Center, and End inside [64, 1920).
    let left_bar = ((64, 0), (1856, 1080));
    for (align, expected_x) in [
        (Align::Start, 64 + 12),
        (Align::Center, 64 + (1856 - 300) / 2),
        (Align::End, 1920 - 300 - 12),
    ] {
        let at = spec(ScreenEdge::Top, 10.0, align, 12.0, size);
        assert_eq!(position_in(display, left_bar, 1.0, at, None), PhysicalPosition::new(expected_x, 10));
        assert_eq!(
            position_in(display, left_bar, 1.0, at, edge_opt(ScreenEdge::Top, 10.0, align, 12.0)),
            PhysicalPosition::new(expected_x, 10),
        );
    }

    // 64 px right taskbar pulls End and Center inward inside [0, 1856).
    let right_bar = ((0, 0), (1856, 1080));
    for (align, expected_x) in [
        (Align::Start, 12),
        (Align::Center, (1856 - 300) / 2),
        (Align::End, 1856 - 300 - 12),
    ] {
        let at = spec(ScreenEdge::Bottom, 10.0, align, 12.0, size);
        assert_eq!(position_in(display, right_bar, 1.0, at, None), PhysicalPosition::new(expected_x, 1080 - 80 - 10));
        assert_eq!(
            position_in(display, right_bar, 1.0, at, edge_opt(ScreenEdge::Bottom, 10.0, align, 12.0)),
            PhysicalPosition::new(expected_x, 1080 - 80 - 10),
        );
    }
}

#[test]
fn negative_monitor_origin_and_dpi_scaling_keep_origin_unscaled() {
    // 1.5x monitor left of primary with a 60 px left app bar and a 48 px bottom taskbar.
    let display = ((-1920, -200), (1920, 1080));
    let work = ((-1860, -200), (1860, 1032));
    // 200x60 pt -> 300x90 px; margin 10 pt -> 15 px; inset 8 pt -> 12 px.
    let at = spec(ScreenEdge::Bottom, 10.0, Align::End, 8.0, (200.0, 60.0));
    let expected_end = PhysicalPosition::new(-312, 727);
    assert_eq!(position_in(display, work, 1.5, at, None), expected_end);
    assert_eq!(position_in(display, work, 1.5, at, edge_opt(ScreenEdge::Bottom, 10.0, Align::End, 8.0)), expected_end);

    let top_start = spec(ScreenEdge::Top, 10.0, Align::Start, 8.0, (200.0, 60.0));
    let expected_start = PhysicalPosition::new(-1860 + 12, -200 + 15);
    assert_eq!(position_in(display, work, 1.5, top_start, None), expected_start);
    assert_eq!(
        position_in(display, work, 1.5, top_start, edge_opt(ScreenEdge::Top, 10.0, Align::Start, 8.0)),
        expected_start,
    );
}

#[test]
fn rect_and_fullscreen_stay_in_full_display_coordinates() {
    // Taskbars on all four sides: Rect and FullScreen must ignore rcWork and anchor to display.
    let display = ((-1920, -200), (1920, 1080));
    let work = ((-1856, -152), (1792, 984));
    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (200.0, 60.0));

    assert_eq!(
        position_in(display, work, 1.5, at, Some(OverlayPlacement::FullScreen)),
        PhysicalPosition::new(-1920, -200),
    );
    assert_eq!(
        position_in(display, work, 1.5, at, Some(OverlayPlacement::Rect { x: 10.0, y: 20.0, width: 200.0, height: 60.0 })),
        PhysicalPosition::new(-1920 + 15, -200 + 30),
    );
}

#[test]
fn full_display_work_area_preserves_non_windows_placement_and_handles_edge_sizes() {
    let display = ((0, 0), (1920, 1080));
    // When work_area == display (non-Windows or no docked bars), placement matches full monitor.
    let at = spec(ScreenEdge::Bottom, 24.0, Align::End, 12.0, (300.0, 80.0));
    assert_eq!(
        position_in(display, display, 2.0, at, None),
        PhysicalPosition::new(1920 - 600 - 24, 1080 - 160 - 48),
    );

    // Zero overlay size clamps to 1 pt (2 px at 2x), matching local_rect.
    let zero = spec(ScreenEdge::Bottom, 0.0, Align::End, 0.0, (0.0, 0.0));
    assert_eq!(position_in(display, display, 2.0, zero, None), PhysicalPosition::new(1918, 1078));

    // Overlay larger than work area centers cleanly without underflow.
    let huge = spec(ScreenEdge::Bottom, 0.0, Align::Center, 0.0, (2500.0, 1200.0));
    assert_eq!(
        position_in(display, ((64, 0), (1856, 1032)), 1.0, huge, None),
        PhysicalPosition::new(64 + (1856 - 2500) / 2, 1032 - 1200),
    );
}

#[test]
fn wayland_logical_area_uses_fractional_xdg_output_and_keeps_integer_defaults() {
    use crate::NativeDisplayId;
    use crate::platform::wayland::output::{OutputTransform, RawOutput};
    use crate::window::displays::resolve_monitor_geometry;

    let area_for = |fallback: ((i32, i32), (u32, u32), f64), raw: Option<RawOutput>| {
        let (_, size, scale) = resolve_monitor_geometry(Some(NativeDisplayId::Wayland(7)), fallback, raw.as_ref());
        logical_area_from(size, scale)
    };

    // GNOME Wayland at 125% scaling on 1920x1200: wl_output reports integer scale 2, while
    // zxdg_output_v1 reports 1536x960 logical points.
    let gnome_125 = RawOutput {
        mode: Some((1920, 1200)),
        transform: OutputTransform::Normal,
        integer_scale: Some(2),
        logical_size: Some((1536, 960)),
        ..Default::default()
    };
    assert_eq!(area_for(((0, 0), (1920, 1200), 2.0), Some(gnome_125)), (1536.0, 960.0));

    // 90-degree rotation at 125% swaps the physical mode axes to match logical_size.
    let rotated_125 = RawOutput {
        transform: OutputTransform::Rotate90,
        logical_size: Some((960, 1536)),
        ..gnome_125
    };
    assert_eq!(area_for(((0, 0), (1920, 1200), 2.0), Some(rotated_125)), (960.0, 1536.0));

    // 100% scaling default keeps 1920x1200 unchanged.
    let scale_100 = RawOutput {
        mode: Some((1920, 1200)),
        integer_scale: Some(1),
        logical_size: Some((1920, 1200)),
        ..Default::default()
    };
    assert_eq!(area_for(((0, 0), (1920, 1200), 1.0), Some(scale_100)), (1920.0, 1200.0));

    // 200% physical-layout mode (logical_size == mode alongside integer_scale 2) stays 1920x1080.
    let physical_200 = RawOutput {
        mode: Some((3840, 2160)),
        integer_scale: Some(2),
        logical_size: Some((3840, 2160)),
        ..Default::default()
    };
    assert_eq!(area_for(((0, 0), (3840, 2160), 2.0), Some(physical_200)), (1920.0, 1080.0));

    // Without zxdg_output_manager_v1, falls back to winit's monitor size / scale_factor.
    assert_eq!(area_for(((0, 0), (1920, 1200), 2.0), None), (960.0, 600.0));
}

#[test]
fn at_pointer_clamps_to_work_area_edges_and_centers_when_pointer_is_missing_or_off_display() {
    // 1.5x monitor with 60 px left bar and 48 px bottom taskbar: work area is 1240 x 688 pt.
    let display = ((-1920, 0), (1920, 1080));
    let work = ((-1860, 0), (1860, 1032));
    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (200.0, 100.0));
    let place = Some(OverlayPlacement::AtPointer { offset: (10.0, 12.0) });

    // Interior pointer inside the monitor places at pointer + offset in work area coordinates.
    // (-1860 + 300*1.5, 0 + 200*1.5) = (-1410, 300) -> local (300, 200) -> + (10, 12) = (310, 212).
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, place, Some((-1410, 300))),
        PhysicalPosition::new(-1860 + (310.0 * 1.5_f64).round() as i32, (212.0 * 1.5_f64).round() as i32),
    );

    // Near bottom-right edge clamps inside work area (1240 - 200 = 1040 pt, 688 - 100 = 588 pt).
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, place, Some((-20, 1020))),
        PhysicalPosition::new(-1860 + (1040.0 * 1.5_f64).round() as i32, (588.0 * 1.5_f64).round() as i32),
    );

    // Pointer inside the left taskbar strip (in display, left of work_area) clamps to work_area left edge.
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, Some(OverlayPlacement::AtPointer { offset: (0.0, 0.0) }), Some((-1900, 150))),
        PhysicalPosition::new(-1860, 150),
    );

    // Pointer on another monitor (or None) centers cleanly inside work_area: ((1240-200)/2, (688-100)/2) = (520, 294).
    let centered = PhysicalPosition::new(-1860 + (520.0 * 1.5_f64).round() as i32, (294.0 * 1.5_f64).round() as i32);
    assert_eq!(position_in_with_pointer(display, work, 1.5, at, place, Some((500, 500))), centered);
    assert_eq!(position_in_with_pointer(display, work, 1.5, at, place, None), centered);
}

#[test]
fn wayland_under_pointer_tracks_pointer_output_and_falls_back_focused_then_primary() {
    use crate::overlay::lifetime::{WaylandOutputTarget, resolve_wayland_output};
    use crate::platform::wayland::pointer::{FocusOwner, Tracker};

    let outputs = [11, 22, 33];
    let mut tracker = Tracker::default();

    // 1. No pointer, no focused window -> primary output (33), or Any if no primary.
    let resolved_primary = tracker.resolve_output(&outputs, Some(33));
    assert_eq!(resolved_primary, Some(33));
    assert_eq!(
        resolve_wayland_output(&DisplayTarget::UnderPointer, |_| None, |id| outputs.contains(&id), resolved_primary),
        WaylandOutputTarget::Output(33),
    );
    assert_eq!(
        resolve_wayland_output(&DisplayTarget::UnderPointer, |_| None, |id| outputs.contains(&id), tracker.resolve_output(&outputs, None)),
        WaylandOutputTarget::Any,
    );

    // 2. Focused Rune window on output 22 beats primary 33 while no pointer has entered Rune.
    tracker.record_focus(FocusOwner(1), true, Some(22));
    let resolved_focused = tracker.resolve_output(&outputs, Some(33));
    assert_eq!(resolved_focused, Some(22));
    assert_eq!(tracker.choose_output_index(&outputs, Some(2)), Some(1));
    assert_eq!(
        resolve_wayland_output(&DisplayTarget::UnderPointer, |_| None, |id| outputs.contains(&id), resolved_focused),
        WaylandOutputTarget::Output(22),
    );

    // 3. Pointer motion on output 11 beats focused window 22 and primary 33.
    tracker.record_pointer_motion(11, (480.0, 260.0));
    let resolved_ptr = tracker.resolve_output(&outputs, Some(33));
    assert_eq!(resolved_ptr, Some(11));
    assert_eq!(tracker.choose_output_index(&outputs, Some(2)), Some(0));
    assert_eq!(tracker.pointer_position_for(Some(11)), Some((480.0, 260.0)));
    assert_eq!(tracker.pointer_position_for(Some(22)), None);

    // 4. Stale pointer output (11 unplugged) falls back to focused window output 22.
    let remaining = [22, 33];
    assert_eq!(tracker.resolve_output(&remaining, Some(33)), Some(22));
    assert_eq!(tracker.choose_output_index(&remaining, Some(1)), Some(0));

    // 5. Stale pointer (11) and stale focus (22) fall back to primary 33.
    let only_primary = [33];
    assert_eq!(tracker.resolve_output(&only_primary, Some(33)), Some(33));
    assert_eq!(tracker.choose_output_index(&only_primary, Some(0)), Some(0));
}

#[test]
fn follow_pointer_projects_cross_monitor_samples_to_nearest_edge_without_centering() {
    // 1.5x monitor left of primary with a 60 px left bar and a 48 px bottom taskbar:
    // display = [-1920, 0) x [0, 1080), work_area = [-1860, 0) x [0, 1032) -> 1240 x 688 pt.
    let display = ((-1920, 0), (1920, 1080));
    let work = ((-1860, 0), (1860, 1032));
    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (200.0, 100.0));
    let follow = Some(OverlayPlacement::FollowPointer { offset: (10.0, 12.0) });
    let at_ptr = Some(OverlayPlacement::AtPointer { offset: (10.0, 12.0) });

    // Interior point matches AtPointer exactly.
    let interior = Some((-1410, 300));
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, follow, interior),
        position_in_with_pointer(display, work, 1.5, at, at_ptr, interior),
    );

    // Pointer moved onto a monitor to the right (x = +500, y = 300):
    // - AtPointer centers inside work_area: ((1240-200)/2, (688-100)/2) = (520, 294).
    // - FollowPointer pins smoothly to the right edge (x = 1040 pt) while keeping y = 200 + 12 = 212 pt!
    let centered = PhysicalPosition::new(
        -1860 + (520.0 * 1.5_f64).round() as i32,
        (294.0 * 1.5_f64).round() as i32,
    );
    assert_eq!(position_in_with_pointer(display, work, 1.5, at, at_ptr, Some((500, 300))), centered);
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, follow, Some((500, 300))),
        PhysicalPosition::new(
            -1860 + (1040.0 * 1.5_f64).round() as i32,
            (212.0 * 1.5_f64).round() as i32,
        ),
        "crossing onto a monitor to the right must clamp to the right edge instead of centering",
    );

    // Pointer moved onto a monitor further left (x = -2600, y = 300) pins to the left work_area edge.
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, follow, Some((-2600, 300))),
        PhysicalPosition::new(-1860, (212.0 * 1.5_f64).round() as i32),
    );

    // Pointer moved onto a monitor above (x = -1410, y = -400) pins to the top edge while preserving x.
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, follow, Some((-1410, -400))),
        PhysicalPosition::new(-1860 + (310.0 * 1.5_f64).round() as i32, 0),
    );

    // Pointer moved onto a monitor below-right (x = 900, y = 1800) pins to the bottom-right corner.
    assert_eq!(
        position_in_with_pointer(display, work, 1.5, at, follow, Some((900, 1800))),
        PhysicalPosition::new(
            -1860 + (1040.0 * 1.5_f64).round() as i32,
            (588.0 * 1.5_f64).round() as i32,
        ),
    );

    // Only pointer: None centers cleanly inside work_area.
    assert_eq!(position_in_with_pointer(display, work, 1.5, at, follow, None), centered);
}

#[test]
fn follow_pointer_fit_resize_reclamps_at_latest_pointer_sample() {
    let display = ((0, 0), (1920, 1080));
    let work = ((0, 0), (1920, 1032));
    let follow = Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) });
    let pointer = Some((1750, 920));

    // Initial compact badge (120x60) fits without clamping: (1766, 936).
    let compact = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (120.0, 60.0));
    assert_eq!(
        position_in_with_pointer(display, work, 1.0, compact, follow, pointer),
        PhysicalPosition::new(1766, 936),
    );

    // Live Fit* growth to (260x140) re-clamps inside work_area at the same pointer sample:
    // max_x = 1920 - 260 = 1660, max_y = 1032 - 140 = 892.
    let expanded = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (260.0, 140.0));
    assert_eq!(
        position_in_with_pointer(display, work, 1.0, expanded, follow, pointer),
        PhysicalPosition::new(1660, 892),
    );
}

#[test]
fn follow_pointer_wayland_and_sizing_degrade_cleanly_like_at_pointer() {
    use crate::overlay::sizing::target_area_px;
    use crate::overlay::wayland_layer::{CompositorSizedAxes, ExclusiveZone};
    use crate::platform::layer_shell_machine::placement::compute;

    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (180.0, 48.0));
    let follow = Some(OverlayPlacement::FollowPointer { offset: (12.0, 14.0) });
    let at_ptr = Some(OverlayPlacement::AtPointer { offset: (12.0, 14.0) });
    let area = Some((1600.0, 900.0));

    assert_eq!(compute(at, follow, area, Some((400.0, 300.0))), compute(at, at_ptr, area, Some((400.0, 300.0))));
    assert_eq!(compute(at, follow, area, None), compute(at, at_ptr, area, None));
    assert_eq!(ExclusiveZone::Auto.resolve(follow), 0);
    assert_eq!(CompositorSizedAxes::for_placement(ScreenEdge::Top, follow, true), CompositorSizedAxes::NONE);
    assert_eq!(target_area_px(follow, (1920, 1080), Some((1920, 1032))), (1920, 1032));
}

#[test]
fn resolve_display_index_keeps_fixed_targets_pinned_and_skips_redundant_sampler() {
    let bounds = [[0.0, 0.0, 1920.0, 1080.0], [1920.0, 0.0, 3840.0, 1080.0]];

    // DisplayTarget::Primary (requested: None, under_pointer: false) stays on primary (0) even
    // when sampled pointer lies on monitor 1, and never calls the OS sampler.
    let mut sampled_calls = 0;
    assert_eq!(
        resolve_display_index(&bounds, Some(0), None, false, Some((2500, 300)), || {
            sampled_calls += 1;
            Some((2500, 300))
        }),
        Some(0),
        "Primary target must never migrate to another monitor when sampled pointer is passed",
    );
    assert_eq!(sampled_calls, 0);

    // Disconnected Id/Native (requested: None, under_pointer: false) falls back to primary (0),
    // not to sampled monitor 1.
    assert_eq!(
        resolve_display_index(&bounds, Some(0), None, false, Some((2500, 300)), || {
            sampled_calls += 1;
            Some((2500, 300))
        }),
        Some(0),
    );
    assert_eq!(sampled_calls, 0);

    // DisplayTarget::UnderPointer with an already-sampled desktop coordinate selects monitor 1
    // directly without calling the OS sampler.
    assert_eq!(
        resolve_display_index(&bounds, Some(0), None, true, Some((2500, 300)), || {
            sampled_calls += 1;
            Some((100, 100))
        }),
        Some(1),
    );
    assert_eq!(sampled_calls, 0, "existing sampled pointer must not invoke redundant OS query");

    // DisplayTarget::UnderPointer without a sampled coordinate falls back to the OS sampler once.
    assert_eq!(
        resolve_display_index(&bounds, Some(0), None, true, None, || {
            sampled_calls += 1;
            Some((2500, 300))
        }),
        Some(1),
    );
    assert_eq!(sampled_calls, 1);
}

#[test]
fn pointer_insets_clamp_and_flip_inner_box_with_asymmetric_shadow() {
    use crate::PointerEdgePolicy;
    use crate::overlay::options::place_at_pointer_with_insets;
    // Card is 100x100 with [top=10, right=12, bottom=20, left=12] shadow -> surface 124x130.
    let size = (124.0, 130.0);
    let insets = [10.0, 12.0, 20.0, 12.0];
    let offset = (-12.0, -10.0);
    let area = (800.0, 600.0);

    // Card fits flush at bottom (y=500..600); only the 20 pt bottom shadow overflows -> no flip.
    assert_eq!(
        place_at_pointer_with_insets(size, offset, Some((100.0, 500.0)), area, PointerEdgePolicy::Flip, insets),
        (88.0, 490.0),
    );
    // Card overflows bottom (y=550..650) -> flips so card bottom (440 + 130 - 20 = 550) sits at pointer.
    assert_eq!(
        place_at_pointer_with_insets(size, offset, Some((100.0, 550.0)), area, PointerEdgePolicy::Flip, insets),
        (88.0, 440.0),
    );
    // Clamp keeps card flush with left/top edges, letting shadow sit at (-12, -10).
    assert_eq!(
        place_at_pointer_with_insets(size, offset, Some((0.0, 0.0)), area, PointerEdgePolicy::Clamp, insets),
        (-12.0, -10.0),
    );
    // Inner box larger than area pins its start edge to 0 (surface at -start_inset).
    assert_eq!(
        place_at_pointer_with_insets((900.0, 700.0), offset, Some((400.0, 300.0)), area, PointerEdgePolicy::Clamp, insets),
        (-12.0, -10.0),
    );
}

#[test]
fn pointer_edge_policy_covers_all_policies_four_corners_offsets_and_oversized_fallback() {
    use crate::PointerEdgePolicy;
    use crate::overlay::options::place_at_pointer;

    let area = (1000.0, 600.0);
    let size = (200.0, 100.0);

    // Absent or non-finite pointer centers under all three policies.
    for policy in [PointerEdgePolicy::Clamp, PointerEdgePolicy::Flip, PointerEdgePolicy::AllowOverflow] {
        assert_eq!(place_at_pointer(size, (16.0, 16.0), None, area, policy), (400.0, 250.0));
        assert_eq!(
            place_at_pointer(size, (16.0, 16.0), Some((f32::NAN, 100.0)), area, policy),
            (400.0, 250.0),
        );
    }

    // Positive offset (+16, +16) near all 4 corners:
    // Top-left (10, 10): fits directly for all policies -> (26, 26).
    for policy in [PointerEdgePolicy::Clamp, PointerEdgePolicy::Flip, PointerEdgePolicy::AllowOverflow] {
        assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((10.0, 10.0)), area, policy), (26.0, 26.0));
    }
    // Top-right (900, 10): X overflows, Y fits.
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 10.0)), area, PointerEdgePolicy::Clamp), (800.0, 26.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 10.0)), area, PointerEdgePolicy::Flip), (684.0, 26.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 10.0)), area, PointerEdgePolicy::AllowOverflow), (916.0, 26.0));
    // Bottom-left (10, 540): X fits, Y overflows.
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((10.0, 540.0)), area, PointerEdgePolicy::Clamp), (26.0, 500.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((10.0, 540.0)), area, PointerEdgePolicy::Flip), (26.0, 424.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((10.0, 540.0)), area, PointerEdgePolicy::AllowOverflow), (26.0, 556.0));
    // Bottom-right (900, 540): both axes overflow.
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 540.0)), area, PointerEdgePolicy::Clamp), (800.0, 500.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 540.0)), area, PointerEdgePolicy::Flip), (684.0, 424.0));
    assert_eq!(place_at_pointer(size, (16.0, 16.0), Some((900.0, 540.0)), area, PointerEdgePolicy::AllowOverflow), (916.0, 556.0));

    // Zero offset (0, 0) near bottom-right: Flip places overlay flush to the left/above pointer.
    assert_eq!(place_at_pointer(size, (0.0, 0.0), Some((900.0, 550.0)), area, PointerEdgePolicy::Flip), (700.0, 450.0));
    assert_eq!(place_at_pointer(size, (0.0, 0.0), Some((900.0, 550.0)), area, PointerEdgePolicy::AllowOverflow), (900.0, 550.0));

    // Negative offset (-216, -116) near top-left (100, 60): Flip mirrors symmetrically to (116, 76);
    // AllowOverflow keeps exact (-116, -56).
    assert_eq!(place_at_pointer(size, (-216.0, -116.0), Some((100.0, 60.0)), area, PointerEdgePolicy::Clamp), (0.0, 0.0));
    assert_eq!(place_at_pointer(size, (-216.0, -116.0), Some((100.0, 60.0)), area, PointerEdgePolicy::Flip), (116.0, 76.0));
    assert_eq!(place_at_pointer(size, (-216.0, -116.0), Some((100.0, 60.0)), area, PointerEdgePolicy::AllowOverflow), (-116.0, -56.0));

    // Centered negative offset (-100, -50) near top-left (20, 20): neither primary nor flipped fits,
    // so Flip falls back to clamping at (0, 0), while AllowOverflow stays at (-80, -30).
    assert_eq!(place_at_pointer(size, (-100.0, -50.0), Some((20.0, 20.0)), area, PointerEdgePolicy::Flip), (0.0, 0.0));
    assert_eq!(place_at_pointer(size, (-100.0, -50.0), Some((20.0, 20.0)), area, PointerEdgePolicy::AllowOverflow), (-80.0, -30.0));

    // Oversized overlay (> area) falls back cleanly to (0, 0) under Clamp and Flip.
    let huge = (1400.0, 900.0);
    assert_eq!(place_at_pointer(huge, (12.0, 12.0), Some((500.0, 300.0)), area, PointerEdgePolicy::Clamp), (0.0, 0.0));
    assert_eq!(place_at_pointer(huge, (12.0, 12.0), Some((500.0, 300.0)), area, PointerEdgePolicy::Flip), (0.0, 0.0));
    assert_eq!(place_at_pointer(huge, (12.0, 12.0), Some((500.0, 300.0)), area, PointerEdgePolicy::AllowOverflow), (512.0, 312.0));
}

#[test]
fn pointer_edge_policy_windows_taskbar_work_area_vs_full_display_and_cross_monitor_pinning() {
    use crate::PointerEdgePolicy;
    use crate::overlay::sizing::target_area_px_with_policy;

    // 1x monitor with a 48 px bottom taskbar: display = 1920x1080, work_area = 1920x1032.
    let display = ((0, 0), (1920, 1080));
    let work = ((0, 0), (1920, 1032));
    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (200.0, 100.0));
    let follow = Some(OverlayPlacement::FollowPointer { offset: (10.0, 12.0) });
    let at_ptr = Some(OverlayPlacement::AtPointer { offset: (10.0, 12.0) });

    // Pointer near bottom above taskbar at (500, 960):
    // primary_y = 972 -> bottom 1072 > 1032 (work_area), so:
    // - Clamp clamps inside work_area: y = 1032 - 100 = 932
    // - Flip flips cleanly ABOVE the taskbar: y = 960 - 12 - 100 = 848
    // - AllowOverflow tracks 1:1 into taskbar region: y = 972
    for placement in [follow, at_ptr] {
        assert_eq!(
            position_in_with_pointer_policy(display, work, 1.0, at, placement, Some((500, 960)), PointerEdgePolicy::Clamp),
            PhysicalPosition::new(510, 932),
        );
        assert_eq!(
            position_in_with_pointer_policy(display, work, 1.0, at, placement, Some((500, 960)), PointerEdgePolicy::Flip),
            PhysicalPosition::new(510, 848),
        );
        assert_eq!(
            position_in_with_pointer_policy(display, work, 1.0, at, placement, Some((500, 960)), PointerEdgePolicy::AllowOverflow),
            PhysicalPosition::new(510, 972),
        );
    }

    // Pointer directly ON the bottom taskbar at (500, 1060):
    // AllowOverflow uses full display bounds (1920x1080) so it tracks 1:1 right over the taskbar.
    assert_eq!(
        position_in_with_pointer_policy(display, work, 1.0, at, follow, Some((500, 1060)), PointerEdgePolicy::AllowOverflow),
        PhysicalPosition::new(510, 1072),
    );
    assert_eq!(
        position_in_with_pointer_policy(display, work, 1.0, at, at_ptr, Some((500, 1060)), PointerEdgePolicy::AllowOverflow),
        PhysicalPosition::new(510, 1072),
    );

    // Multi-monitor FollowPointer pinning when cursor crosses onto Monitor 2 (x = 2400, y = 300):
    // - Clamp & Flip pin to right edge of work_area (1920 - 200 = 1720)
    // - AllowOverflow clamps pointer to Monitor 1's right edge (1920) + offset (10) = 1930, never drifting to 2410!
    assert_eq!(
        position_in_with_pointer_policy(display, work, 1.0, at, follow, Some((2400, 300)), PointerEdgePolicy::Clamp),
        PhysicalPosition::new(1720, 312),
    );
    assert_eq!(
        position_in_with_pointer_policy(display, work, 1.0, at, follow, Some((2400, 300)), PointerEdgePolicy::Flip),
        PhysicalPosition::new(1720, 312),
    );
    assert_eq!(
        position_in_with_pointer_policy(display, work, 1.0, at, follow, Some((2400, 300)), PointerEdgePolicy::AllowOverflow),
        PhysicalPosition::new(1930, 312),
    );

    // Windows ContentSizing target area respects work_area for Clamp/Flip and full display for AllowOverflow.
    assert_eq!(target_area_px_with_policy(follow, PointerEdgePolicy::Clamp, (1920, 1080), Some((1920, 1032))), (1920, 1032));
    assert_eq!(target_area_px_with_policy(follow, PointerEdgePolicy::Flip, (1920, 1080), Some((1920, 1032))), (1920, 1032));
    assert_eq!(target_area_px_with_policy(follow, PointerEdgePolicy::AllowOverflow, (1920, 1080), Some((1920, 1032))), (1920, 1080));
}

#[test]
fn resolve_live_display_index_keeps_pinned_monitor_when_allow_overflow_crosses_into_monitor_two() {
    let bounds = [[0.0, 0.0, 1000.0, 600.0], [1000.0, 0.0, 2000.0, 600.0]];

    // AllowOverflow moved >50% of the window onto Monitor 2 (window_monitor == Some(1)) and the
    // pointer moved to (1400, 250), but pinned == Some(0) with follow_pointer == false MUST keep Monitor 1.
    assert_eq!(
        resolve_live_display_index(&bounds, Some(0), None, true, false, true, Some(0), Some(1), Some((1400, 250)), || Some((1400, 250))),
        Some(0),
        "pinned monitor must win over window.current_monitor() when AllowOverflow crosses border",
    );

    // Enabling follow_pointer == true migrates to Monitor 2 as expected.
    assert_eq!(
        resolve_live_display_index(&bounds, Some(0), None, true, true, true, Some(0), Some(1), Some((1400, 250)), || Some((1400, 250))),
        Some(1),
    );

    // If the pinned display index disappears on topology change, gracefully re-resolves surviving display.
    let single = [[0.0, 0.0, 1000.0, 600.0]];
    assert_eq!(
        resolve_live_display_index(&single, Some(0), None, true, false, true, Some(1), Some(0), Some((200, 200)), || Some((200, 200))),
        Some(0),
    );
}

#[test]
fn placement_and_pixel_delta_saturate_and_guard_non_finite_scale() {
    use crate::PointerEdgePolicy;
    use crate::overlay::geometry::pixel_delta_points;

    let extreme = ((i32::MAX, i32::MIN), (1920, 1080));
    let at = spec(ScreenEdge::Top, 0.0, Align::Start, 0.0, (100.0, 40.0));
    assert_eq!(
        position_in(extreme, extreme, 2.0, at, Some(OverlayPlacement::Rect { x: 100.0, y: -100.0, width: 50.0, height: 50.0 })),
        PhysicalPosition::new(i32::MAX, i32::MIN),
    );
    let display = ((10, 20), (1920, 1080));
    assert_eq!(
        position_in(display, display, f64::NAN, at, Some(OverlayPlacement::Rect { x: f32::NAN, y: f32::INFINITY, width: 50.0, height: 50.0 })),
        PhysicalPosition::new(10, 20),
    );

    let shifted = ((1000, -1000), (1920, 1080));
    assert_eq!(
        position_in_with_pointer_policy(
            shifted,
            shifted,
            2.0,
            at,
            Some(OverlayPlacement::AtPointer { offset: (f32::MAX, -f32::MAX) }),
            Some((1000, -1000)),
            PointerEdgePolicy::AllowOverflow,
        ),
        PhysicalPosition::new(i32::MAX, i32::MIN),
    );

    let work = ((100, 200), (1920, 1080));
    let bad_at = spec(ScreenEdge::Top, f32::INFINITY, Align::Start, f32::NAN, (f32::NAN, f32::INFINITY));
    for scale in [f64::NAN, 0.0, -2.0, f64::INFINITY] {
        assert_eq!(position_in(work, work, scale, bad_at, None), PhysicalPosition::new(100, 200));
    }
    let huge_at = spec(ScreenEdge::Bottom, 0.0, Align::End, 0.0, (f32::MAX, f32::MAX));
    assert_eq!(position_in(work, work, 1.0, huge_at, None), PhysicalPosition::new(i32::MIN, i32::MIN));

    assert_eq!(
        pixel_delta_points((i32::MAX, i32::MIN), (i32::MIN, i32::MAX), 2.0),
        (2_147_483_648.0, -2_147_483_648.0),
    );
    for scale in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
        assert_eq!(pixel_delta_points((15, -5), (5, 5), scale), (10.0, -10.0));
    }
    assert_eq!(pixel_delta_points((10, -10), (0, 0), 1e-300), (f32::MAX, f32::MIN));
}
