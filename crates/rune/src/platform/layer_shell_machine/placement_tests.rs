use super::*;

fn spec(size: (f32, f32)) -> Placement {
    Placement { size, edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 0.0 }
}

#[test]
fn at_pointer_clamps_margins_at_all_four_edges_and_handles_oversized_overlays() {
    let at = spec((300.0, 200.0));
    let area = Some((1920.0, 1080.0));

    // Interior point applies offset without clamping.
    let mid = compute(at, Some(OverlayPlacement::AtPointer { offset: (8.0, 12.0) }), area, Some((500.0, 400.0)));
    assert_eq!(mid.anchor, LayerAnchor::TOP_LEFT);
    assert_eq!(mid.size, (300, 200));
    assert_eq!(mid.margins, (412, 0, 0, 508));
    assert_eq!(mid.exclusive_zone, 0);
    assert_eq!(mid.origin, Some((508.0, 412.0)));

    // Top-left overflow clamps to (0, 0).
    let tl = compute(at, Some(OverlayPlacement::AtPointer { offset: (-40.0, -30.0) }), area, Some((10.0, 5.0)));
    assert_eq!(tl.margins, (0, 0, 0, 0));
    assert_eq!(tl.origin, Some((0.0, 0.0)));

    // Bottom-right overflow clamps to (area.w - w, area.h - h).
    let br = compute(at, Some(OverlayPlacement::AtPointer { offset: (16.0, 16.0) }), area, Some((1850.0, 1020.0)));
    assert_eq!(br.margins, (880, 0, 0, 1620));
    assert_eq!(br.origin, Some((1620.0, 880.0)));

    // Overlay larger than the output pins cleanly to (0, 0) without negative margins.
    let huge = compute(spec((2400.0, 1400.0)), Some(OverlayPlacement::AtPointer { offset: (10.0, 10.0) }), area, Some((900.0, 500.0)));
    assert_eq!(huge.margins, (0, 0, 0, 0));
    assert_eq!(huge.origin, Some((0.0, 0.0)));
}

#[test]
fn at_pointer_without_known_pointer_centers_on_output_and_unknown_area_floors_at_zero() {
    let at = spec((240.0, 120.0));

    // No pointer observed: empty anchors center the layer surface on the output.
    let centered = compute(at, Some(OverlayPlacement::AtPointer { offset: (8.0, 8.0) }), Some((1600.0, 900.0)), None);
    assert_eq!(centered.anchor, LayerAnchor::NONE);
    assert_eq!(centered.margins, (0, 0, 0, 0));
    assert_eq!(centered.origin, Some((680.0, 390.0)));

    // Non-finite pointer also falls back to centered empty anchors.
    let nan_ptr = compute(at, Some(OverlayPlacement::AtPointer { offset: (8.0, 8.0) }), Some((1600.0, 900.0)), Some((f32::NAN, 10.0)));
    assert_eq!(nan_ptr.anchor, LayerAnchor::NONE);
    assert_eq!(nan_ptr.margins, (0, 0, 0, 0));

    // Known pointer with unknown output area still floors margins at zero.
    let no_area = compute(at, Some(OverlayPlacement::AtPointer { offset: (-50.0, 12.0) }), None, Some((20.0, 300.0)));
    assert_eq!(no_area.anchor, LayerAnchor::TOP_LEFT);
    assert_eq!(no_area.margins, (312, 0, 0, 0));
    assert_eq!(no_area.origin, Some((0.0, 312.0)));
}

#[test]
fn fullscreen_rect_and_edge_preserve_existing_layer_geometry_and_origins() {
    let at = Placement { size: (300.0, 80.0), edge: ScreenEdge::Bottom, margin: 24.0, align: Align::End, inset: 12.0 };
    let area = Some((1920.0, 1080.0));

    let full = compute(at, Some(OverlayPlacement::FullScreen), area, None);
    assert_eq!(full.size, (0, 0));
    assert_eq!(full.anchor, LayerAnchor::ALL);
    assert_eq!(full.exclusive_zone, -1);
    assert_eq!(full.origin, Some((0.0, 0.0)));

    let rect = compute(at, Some(OverlayPlacement::Rect { x: 100.4, y: 50.6, width: 300.0, height: 80.0 }), area, None);
    assert_eq!(rect.anchor, LayerAnchor::TOP_LEFT);
    assert_eq!(rect.margins, (51, 0, 0, 100));
    assert_eq!(rect.origin, Some((100.0, 51.0)));

    let edge = compute(at, None, area, None);
    assert_eq!(edge.anchor, LayerAnchor { top: false, bottom: true, left: false, right: true });
    assert_eq!(edge.margins, (0, 12, 24, 0));
    assert_eq!(edge.origin, Some((1608.0, 976.0)));
}

#[test]
fn spanned_bars_and_docks_set_zero_on_stretched_axis_anchors_margins_and_exclusive_zone() {
    use crate::{ExclusiveZone, WaylandLayer};

    let area = Some((1920.0, 1080.0));
    let bar_cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::Reserve(36),
        span_edge: true,
    };

    // Full-width top bar with side insets.
    let top_bar = compute_with(
        Placement { size: (800.0, 36.0), edge: ScreenEdge::Top, margin: 4.0, align: Align::Center, inset: 12.0 },
        None,
        bar_cfg,
        area,
        None,
    );
    assert_eq!(top_bar.size, (0, 36));
    assert_eq!(top_bar.anchor, LayerAnchor { top: true, bottom: false, left: true, right: true });
    assert_eq!(top_bar.margins, (4, 12, 0, 12));
    assert_eq!(top_bar.exclusive_zone, 36);
    assert_eq!(top_bar.origin, Some((12.0, 4.0)));

    // Full-width bottom taskbar.
    let bottom_bar = compute_with(
        Placement { size: (800.0, 44.0), edge: ScreenEdge::Bottom, margin: 0.0, align: Align::Center, inset: 0.0 },
        None,
        WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(44), ..bar_cfg },
        area,
        None,
    );
    assert_eq!(bottom_bar.size, (0, 44));
    assert_eq!(bottom_bar.anchor, LayerAnchor { top: false, bottom: true, left: true, right: true });
    assert_eq!(bottom_bar.margins, (0, 0, 0, 0));
    assert_eq!(bottom_bar.exclusive_zone, 44);
    assert_eq!(bottom_bar.origin, Some((0.0, 1036.0)));

    // Full-height left vertical dock.
    let left_dock = compute_with(
        Placement { size: (56.0, 600.0), edge: ScreenEdge::Left, margin: 0.0, align: Align::Start, inset: 8.0 },
        None,
        WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(56), ..bar_cfg },
        area,
        None,
    );
    assert_eq!(left_dock.size, (56, 0));
    assert_eq!(left_dock.anchor, LayerAnchor { top: true, bottom: true, left: true, right: false });
    assert_eq!(left_dock.margins, (8, 0, 8, 0));
    assert_eq!(left_dock.exclusive_zone, 56);
    assert_eq!(left_dock.origin, Some((0.0, 8.0)));

    // Full-height right vertical dock.
    let right_dock = compute_with(
        Placement { size: (56.0, 600.0), edge: ScreenEdge::Right, margin: 6.0, align: Align::End, inset: 10.0 },
        None,
        WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(56), ..bar_cfg },
        area,
        None,
    );
    assert_eq!(right_dock.size, (56, 0));
    assert_eq!(right_dock.anchor, LayerAnchor { top: true, bottom: true, left: false, right: true });
    assert_eq!(right_dock.margins, (10, 6, 10, 0));
    assert_eq!(right_dock.exclusive_zone, 56);
    assert_eq!(right_dock.origin, Some((1858.0, 10.0)));
}

#[test]
fn exclusive_zone_ignore_and_none_override_defaults_and_non_stretched_zero_clamps_to_one() {
    use crate::{ExclusiveZone, WaylandLayer};

    // Dynamic Island at true top edge over a reserving panel: ExclusiveZone::Ignore -> -1.
    let island = compute_with(
        Placement { size: (0.0, 0.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 0.0 },
        None,
        WaylandLayerConfig { layer: WaylandLayer::Overlay, exclusive_zone: ExclusiveZone::Ignore, span_edge: false },
        Some((1920.0, 1080.0)),
        None,
    );
    assert_eq!(island.exclusive_zone, -1);
    // Non-stretched zero size clamps to 1 to avoid fatal invalid_size protocol error.
    assert_eq!(island.size, (1, 1));

    // ExclusiveZone::None overrides FullScreen's default -1 to 0.
    let full_respect = compute_with(
        spec((100.0, 100.0)),
        Some(OverlayPlacement::FullScreen),
        WaylandLayerConfig { layer: WaylandLayer::Top, exclusive_zone: ExclusiveZone::None, span_edge: false },
        Some((1920.0, 1080.0)),
        None,
    );
    assert_eq!(full_respect.exclusive_zone, 0);
    assert_eq!(full_respect.size, (0, 0));
    assert_eq!(full_respect.anchor, LayerAnchor::ALL);

    // Protocol v2+ supports live set_layer; v1 requires surface recreation.
    assert!(!supports_live_layer_change(1));
    assert!(supports_live_layer_change(2));
    assert!(supports_live_layer_change(4));
}
