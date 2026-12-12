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
        span_insets: None,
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
        WaylandLayerConfig {
            layer: WaylandLayer::Overlay,
            exclusive_zone: ExclusiveZone::Ignore,
            span_edge: false,
            span_insets: None,
        },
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
        WaylandLayerConfig {
            layer: WaylandLayer::Top,
            exclusive_zone: ExclusiveZone::None,
            span_edge: false,
            span_insets: None,
        },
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

#[test]
fn span_insets_apply_independent_signed_margins_on_all_four_edges_and_fall_back_when_unset_or_non_finite() {
    use crate::{ExclusiveZone, WaylandLayer};

    let area = Some((1920.0, 1080.0));
    let base_cfg = WaylandLayerConfig {
        layer: WaylandLayer::Top,
        exclusive_zone: ExclusiveZone::None,
        span_edge: true,
        span_insets: None,
    };

    // Multi-bar corner ownership on Top: margin = -42, start (left) = -42, end (right) = 0.
    let top_neg = compute_with(
        Placement { size: (0.0, 42.0), edge: ScreenEdge::Top, margin: -42.0, align: Align::Center, inset: 12.0 },
        None,
        WaylandLayerConfig { span_insets: Some((-42.0, 0.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(top_neg.size, (0, 42));
    assert_eq!(top_neg.anchor, LayerAnchor { top: true, bottom: false, left: true, right: true });
    assert_eq!(top_neg.margins, (-42, 0, 0, -42));
    assert_eq!(top_neg.origin, Some((-42.0, -42.0)));

    // Top with positive asymmetric insets (38, 0) via explicit OverlayPlacement::Edge.
    let top_pos = compute_with(
        spec((0.0, 36.0)),
        Some(OverlayPlacement::Edge { edge: ScreenEdge::Top, margin: 4.0, align: Align::Start, inset: 12.0 }),
        WaylandLayerConfig { span_insets: Some((38.0, 0.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(top_pos.margins, (4, 0, 0, 38));
    assert_eq!(top_pos.origin, Some((38.0, 4.0)));

    // Bottom: start = left, end = right (fractional values rounded via round_margin).
    let bot_asym = compute_with(
        spec((0.0, 44.0)),
        Some(OverlayPlacement::Edge { edge: ScreenEdge::Bottom, margin: 6.0, align: Align::End, inset: 15.0 }),
        WaylandLayerConfig { span_insets: Some((-42.6, 10.4)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(bot_asym.size, (0, 44));
    assert_eq!(bot_asym.anchor, LayerAnchor { top: false, bottom: true, left: true, right: true });
    assert_eq!(bot_asym.margins, (0, 10, 6, -43));
    assert_eq!(bot_asym.origin, Some((-43.0, 1030.0)));

    // Left: start = top, end = bottom (positive asymmetric (38, 0)).
    let left_pos = compute_with(
        spec((42.0, 0.0)),
        Some(OverlayPlacement::Edge { edge: ScreenEdge::Left, margin: -42.0, align: Align::Start, inset: 8.0 }),
        WaylandLayerConfig { span_insets: Some((38.0, 0.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(left_pos.size, (42, 0));
    assert_eq!(left_pos.anchor, LayerAnchor { top: true, bottom: true, left: true, right: false });
    assert_eq!(left_pos.margins, (38, 0, 0, -42));
    assert_eq!(left_pos.origin, Some((-42.0, 38.0)));

    // Left with negative asymmetric (-42, 0).
    let left_neg = compute_with(
        Placement { size: (42.0, 0.0), edge: ScreenEdge::Left, margin: 0.0, align: Align::Center, inset: 8.0 },
        None,
        WaylandLayerConfig { span_insets: Some((-42.0, 0.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(left_neg.margins, (-42, 0, 0, 0));
    assert_eq!(left_neg.origin, Some((0.0, -42.0)));

    // Right: start = top, end = bottom (mixed negative start, positive end).
    let right_asym = compute_with(
        spec((56.0, 0.0)),
        Some(OverlayPlacement::Edge { edge: ScreenEdge::Right, margin: 8.0, align: Align::Center, inset: 20.0 }),
        WaylandLayerConfig { span_insets: Some((-42.0, 14.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(right_asym.size, (56, 0));
    assert_eq!(right_asym.anchor, LayerAnchor { top: true, bottom: true, left: false, right: true });
    assert_eq!(right_asym.margins, (-42, 8, 14, 0));
    assert_eq!(right_asym.origin, Some((1856.0, -42.0)));

    // Unset span_insets (None) matches Edge::inset on both ends for all 4 edges.
    for (edge, expected_margins) in [
        (ScreenEdge::Top, (5, 11, 0, 11)),
        (ScreenEdge::Bottom, (0, 11, 5, 11)),
        (ScreenEdge::Left, (11, 0, 11, 5)),
        (ScreenEdge::Right, (11, 5, 11, 0)),
    ] {
        let g = compute_with(
            Placement { size: (48.0, 48.0), edge, margin: 5.0, align: Align::Center, inset: 11.0 },
            None,
            base_cfg,
            area,
            None,
        );
        assert_eq!(g.margins, expected_margins, "unset default for {edge:?}");
    }

    // Non-finite span_insets fall back cleanly to Edge::inset on both ends (and 0 if inset is non-finite).
    for bad in [(f32::NAN, 10.0), (10.0, f32::NAN), (f32::INFINITY, 0.0), (0.0, f32::NEG_INFINITY)] {
        let g = compute_with(
            Placement { size: (0.0, 40.0), edge: ScreenEdge::Top, margin: 4.0, align: Align::Center, inset: 12.0 },
            None,
            WaylandLayerConfig { span_insets: Some(bad), ..base_cfg },
            area,
            None,
        );
        assert_eq!(g.margins, (4, 12, 0, 12), "non-finite {bad:?} must fall back to inset");
    }
    let both_bad = compute_with(
        Placement { size: (0.0, 40.0), edge: ScreenEdge::Top, margin: 4.0, align: Align::Center, inset: f32::NAN },
        None,
        WaylandLayerConfig { span_insets: Some((f32::NAN, 8.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(both_bad.margins, (4, 0, 0, 0));

    // Ignored when span_edge is false, and on FullScreen / Rect / AtPointer.
    let unstretched = compute_with(
        Placement { size: (300.0, 40.0), edge: ScreenEdge::Top, margin: 4.0, align: Align::Start, inset: 12.0 },
        None,
        WaylandLayerConfig { span_edge: false, span_insets: Some((-42.0, 99.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(unstretched.margins, (4, 0, 0, 12));

    let full = compute_with(
        spec((100.0, 100.0)),
        Some(OverlayPlacement::FullScreen),
        WaylandLayerConfig { span_insets: Some((38.0, 12.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(full.margins, (0, 0, 0, 0));

    let rect = compute_with(
        spec((200.0, 80.0)),
        Some(OverlayPlacement::Rect { x: 10.0, y: 20.0, width: 200.0, height: 80.0 }),
        WaylandLayerConfig { span_insets: Some((-42.0, 30.0)), ..base_cfg },
        area,
        None,
    );
    assert_eq!(rect.margins, (20, 0, 0, 10));
}

#[test]
fn pointer_edge_policy_flip_and_allow_overflow_with_and_without_output_area() {
    use crate::PointerEdgePolicy;

    let at = spec((200.0, 100.0));
    let area = Some((1000.0, 600.0));
    let layer = WaylandLayerConfig::default();

    for placement in [
        Some(OverlayPlacement::AtPointer { offset: (16.0, 16.0) }),
        Some(OverlayPlacement::FollowPointer { offset: (16.0, 16.0) }),
    ] {
        // Near bottom-right corner (900, 540):
        // Clamp -> (800, 500)
        let clamped = compute_with_policy(at, placement, layer, area, Some((900.0, 540.0)), PointerEdgePolicy::Clamp);
        assert_eq!(clamped.margins, (500, 0, 0, 800));
        assert_eq!(clamped.origin, Some((800.0, 500.0)));

        // Flip -> mirrors both axes: (900 - 16 - 200, 540 - 16 - 100) = (684, 424)
        let flipped = compute_with_policy(at, placement, layer, area, Some((900.0, 540.0)), PointerEdgePolicy::Flip);
        assert_eq!(flipped.margins, (424, 0, 0, 684));
        assert_eq!(flipped.origin, Some((684.0, 424.0)));

        // AllowOverflow -> preserves 1:1 pointer + offset = (916, 556)
        let overflow = compute_with_policy(at, placement, layer, area, Some((900.0, 540.0)), PointerEdgePolicy::AllowOverflow);
        assert_eq!(overflow.margins, (556, 0, 0, 916));
        assert_eq!(overflow.origin, Some((916.0, 556.0)));
    }

    // Without output_area (None):
    // Negative offset (-220, -40) at pointer (100, 20): primary = (-120, -20).
    let neg_place = Some(OverlayPlacement::AtPointer { offset: (-220.0, -40.0) });

    // Clamp floors at 0.
    let no_area_clamp = compute_with_policy(at, neg_place, layer, None, Some((100.0, 20.0)), PointerEdgePolicy::Clamp);
    assert_eq!(no_area_clamp.margins, (0, 0, 0, 0));

    // Flip mirrors X (< 0) to 100 - (-220) - 200 = 120 (>= 0), while Y flips to 20 - (-40) - 100 = -40 (< 0) -> falls back to 0.
    let no_area_flip = compute_with_policy(at, neg_place, layer, None, Some((100.0, 20.0)), PointerEdgePolicy::Flip);
    assert_eq!(no_area_flip.margins, (0, 0, 0, 120));
    assert_eq!(no_area_flip.origin, Some((120.0, 0.0)));

    // AllowOverflow keeps signed negative margins (-120, -20).
    let no_area_overflow = compute_with_policy(at, neg_place, layer, None, Some((100.0, 20.0)), PointerEdgePolicy::AllowOverflow);
    assert_eq!(no_area_overflow.margins, (-20, 0, 0, -120));
    assert_eq!(no_area_overflow.origin, Some((-120.0, -20.0)));

    // Unknown pointer still centers with empty anchors under every policy.
    for policy in [PointerEdgePolicy::Clamp, PointerEdgePolicy::Flip, PointerEdgePolicy::AllowOverflow] {
        let centered = compute_with_policy(at, neg_place, layer, area, None, policy);
        assert_eq!(centered.anchor, LayerAnchor::NONE);
        assert_eq!(centered.margins, (0, 0, 0, 0));
    }
}
