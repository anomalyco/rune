//! Cross-platform unit tests for `OutsideHoleFrame::{Catcher, Overlay}` translation, clipping,
//! lifecycle recomputation, `ExclusiveZone::Reserve(n)` handling, and `OutsideArea` compatibility.

use super::*;
use crate::el::Align;
use crate::overlay::wayland_layer::WaylandLayerConfig;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell_machine::placement::{
    compute_with, take_reserve_holes_warning, CatcherHoleContext, LayerAnchor, OverlayFrameLayout,
};
use crate::{ExclusiveZone, OutsideArea, OutsideHoleFrame, OverlayPlacement};

fn layout_from(
    at: Placement,
    placement: Option<OverlayPlacement>,
    layer: WaylandLayerConfig,
    pointer_anchor: Option<(f32, f32)>,
) -> (OverlayFrameLayout, i32) {
    let geom = compute_with(at, placement, layer, None, pointer_anchor);
    let mut layout = OverlayFrameLayout::default();
    layout.record_place(geom);
    (layout, geom.exclusive_zone)
}

fn edge_at(edge: ScreenEdge, align: Align, size: (f32, f32), margin: f32, inset: f32) -> Placement {
    Placement { size, edge, margin, align, inset }
}

fn raw_area(area: &OutsideArea) -> AreaRef<'_> {
    AreaRef { holes: &area.holes, bands: area.bands, hole_origin: (0.0, 0.0) }
}

#[test]
fn overlay_origin_covers_all_anchor_combinations_with_margins() {
    // Simulated zone = 0 clear area: e.g. 1920x1080 output with 44px top bar & 60px left dock.
    let catcher = (1860, 1036);
    let cfg = WaylandLayerConfig::default(); // ExclusiveZone::Auto -> 0 for edges

    // Top-left (edge = Top, align = Start)
    let (tl, z) = layout_from(edge_at(ScreenEdge::Top, Align::Start, (320.0, 240.0), 12.0, 16.0), None, cfg, None);
    assert_eq!(z, 0);
    assert_eq!(tl.origin_in_catcher(catcher), (16.0, 12.0));

    // Top-right (edge = Top, align = End)
    let (tr, _) = layout_from(edge_at(ScreenEdge::Top, Align::End, (320.0, 240.0), 12.0, 16.0), None, cfg, None);
    assert_eq!(tr.origin_in_catcher(catcher), (1524.0, 12.0));

    // Bottom-left (edge = Bottom, align = Start)
    let (bl, _) = layout_from(edge_at(ScreenEdge::Bottom, Align::Start, (320.0, 240.0), 10.0, 14.0), None, cfg, None);
    assert_eq!(bl.origin_in_catcher(catcher), (14.0, 786.0));

    // Bottom-right (edge = Bottom, align = End)
    let (br, _) = layout_from(edge_at(ScreenEdge::Bottom, Align::End, (320.0, 240.0), 10.0, 14.0), None, cfg, None);
    assert_eq!(br.origin_in_catcher(catcher), (1526.0, 786.0));

    // Bottom-right via Right edge + Align::End (margin is horizontal, inset is vertical).
    let (rb, _) = layout_from(edge_at(ScreenEdge::Right, Align::End, (320.0, 240.0), 14.0, 10.0), None, cfg, None);
    assert_eq!(rb.origin_in_catcher(catcher), (1526.0, 786.0));

    // Left edge centered vertically.
    let (lc, _) = layout_from(edge_at(ScreenEdge::Left, Align::Center, (200.0, 300.0), 8.0, 99.0), None, cfg, None);
    assert_eq!(lc.origin_in_catcher(catcher), (8.0, 368.0));

    // Right edge centered vertically.
    let (rc, _) = layout_from(edge_at(ScreenEdge::Right, Align::Center, (200.0, 300.0), 8.0, 99.0), None, cfg, None);
    assert_eq!(rc.origin_in_catcher(catcher), (1652.0, 368.0));

    // Top edge centered horizontally.
    let (tc, _) = layout_from(edge_at(ScreenEdge::Top, Align::Center, (300.0, 120.0), 6.0, 99.0), None, cfg, None);
    assert_eq!(tc.origin_in_catcher(catcher), (780.0, 6.0));

    // Fully centered (`AtPointer` with unknown pointer -> `LayerAnchor::NONE`).
    let (center, _) = layout_from(
        edge_at(ScreenEdge::Top, Align::Center, (300.0, 200.0), 0.0, 0.0),
        Some(OverlayPlacement::AtPointer { offset: (0.0, 0.0) }),
        cfg,
        None,
    );
    assert_eq!(center.anchor, LayerAnchor::NONE);
    assert_eq!(center.origin_in_catcher(catcher), (780.0, 418.0));

    // Odd parity centered axis rounds outward to whole points when normalized so neither
    // floor-based nor round-based compositors leave a 1pt unexcluded sliver.
    let odd_origin = center.origin_in_catcher((1001, 501));
    assert_eq!(odd_origin, (350.5, 150.5));
    assert_eq!(
        grow_hole_at([0.0, 0.0, 300.0, 200.0], odd_origin, (1001, 501)),
        Some([350, 150, 301, 201]),
    );

    // Explicit `Rect` placement (`TOP_LEFT` + margins).
    let (rect, _) = layout_from(
        edge_at(ScreenEdge::Top, Align::Start, (280.0, 160.0), 0.0, 0.0),
        Some(OverlayPlacement::Rect { x: 45.0, y: 75.0, width: 280.0, height: 160.0 }),
        cfg,
        None,
    );
    assert_eq!(rect.origin_in_catcher(catcher), (45.0, 75.0));

    // Stretched full-width (`span_edge: true` on Top and Bottom) and full-height (Left and Right).
    let span_cfg = WaylandLayerConfig { span_edge: true, ..cfg };
    let (span_top, _) = layout_from(edge_at(ScreenEdge::Top, Align::Start, (100.0, 40.0), 6.0, 12.0), None, span_cfg, None);
    assert_eq!(span_top.origin_in_catcher(catcher), (12.0, 6.0));

    let (span_bot, _) = layout_from(edge_at(ScreenEdge::Bottom, Align::Start, (100.0, 44.0), 8.0, 16.0), None, span_cfg, None);
    assert_eq!(span_bot.origin_in_catcher(catcher), (16.0, 984.0));

    let (span_left, _) = layout_from(edge_at(ScreenEdge::Left, Align::Start, (56.0, 100.0), 4.0, 20.0), None, span_cfg, None);
    assert_eq!(span_left.origin_in_catcher(catcher), (4.0, 20.0));

    let (span_right, _) = layout_from(edge_at(ScreenEdge::Right, Align::Start, (64.0, 100.0), 8.0, 18.0), None, span_cfg, None);
    assert_eq!(span_right.origin_in_catcher(catcher), (1788.0, 18.0));

    // FullScreen (`ALL`, Auto -> -1, Ignore -> -1, None -> 0): origin is always (0, 0).
    for ez in [ExclusiveZone::Auto, ExclusiveZone::None, ExclusiveZone::Ignore] {
        let (fs, zone) = layout_from(
            edge_at(ScreenEdge::Top, Align::Start, (1.0, 1.0), 0.0, 0.0),
            Some(OverlayPlacement::FullScreen),
            WaylandLayerConfig { exclusive_zone: ez, ..cfg },
            None,
        );
        assert!(zone <= 0);
        assert_eq!(fs.origin_in_catcher((1920, 1080)), (0.0, 0.0));
    }
}

#[test]
fn stretched_axis_keeps_margin_start_even_with_stale_configured_size() {
    // Stretched bottom bar (`Left | Right`, inset = 12, margin = 8, h = 44) previously configured
    // for a 1000px catcher; catcher shrinks to 800px before overlay's own new configure arrives.
    let span_cfg = WaylandLayerConfig { span_edge: true, ..Default::default() };
    let (mut layout, _) = layout_from(edge_at(ScreenEdge::Bottom, Align::Start, (100.0, 44.0), 8.0, 12.0), None, span_cfg, None);
    layout.record_configure(976, 44);
    assert_eq!(layout.origin_in_catcher((800, 600)), (12.0, 548.0));
}

#[test]
fn extended_and_negative_holes_clip_only_to_catcher_bounds() {
    // Bottom-right card (200x100) with right inset 20, bottom margin 10 inside 1000x600 catcher.
    // Overlay sits at [780, 490, 200, 100].
    let (layout, zone) = layout_from(
        edge_at(ScreenEdge::Bottom, Align::End, (200.0, 100.0), 10.0, 20.0),
        None,
        WaylandLayerConfig::default(),
        None,
    );
    let ctx = CatcherHoleContext {
        frame: OutsideHoleFrame::Overlay,
        layout,
        overlay_exclusive_zone: zone,
        overlay_output: Some(3),
    };
    let area = OutsideArea {
        holes: vec![
            // Negative left offset (-50) covers an adjacent trigger button beside the card,
            // and extends past the overlay's right/bottom (width 290, height 140) beyond catcher.
            [-50.0, -20.0, 290.0, 140.0],
            // Entirely outside the catcher to the right -> dropped.
            [250.0, 0.0, 40.0, 40.0],
            // Non-finite and non-positive holes -> dropped.
            [f32::NAN, 0.0, 10.0, 10.0],
            [0.0, 0.0, 0.0, 10.0],
        ],
        bands: [0.0; 4],
    };
    let resolved = area_for_catcher(raw_area(&area), ctx, 3, (1000, 600));
    let grown = normalize_area((1000, 600), resolved);
    // 780 - 50 = 730 .. min(730 + 290, 1000) = 1000 (w = 270)
    // 490 - 20 = 470 .. min(470 + 140, 600) = 600 (h = 130)
    assert_eq!(grown, vec![[730, 470, 270, 130]]);

    // Top-left card at (10, 15) with hole reaching past catcher's left/top edges (clamped to 0).
    let (tl_layout, tl_zone) = layout_from(
        edge_at(ScreenEdge::Top, Align::Start, (100.0, 80.0), 15.0, 10.0),
        None,
        WaylandLayerConfig::default(),
        None,
    );
    let tl_ctx = CatcherHoleContext {
        frame: OutsideHoleFrame::Overlay,
        layout: tl_layout,
        overlay_exclusive_zone: tl_zone,
        overlay_output: Some(3),
    };
    let tl_area = OutsideArea {
        holes: vec![[-30.0, -25.0, 150.0, 120.0], [-50.0, -50.0, 10.0, 10.0]],
        bands: [0.0; 4],
    };
    let tl_resolved = area_for_catcher(raw_area(&tl_area), tl_ctx, 3, (1000, 600));
    // 10 - 30 = -20 -> 0 .. 10 - 30 + 150 = 130; 15 - 25 = -10 -> 0 .. 15 - 25 + 120 = 110
    assert_eq!(normalize_area((1000, 600), tl_resolved), vec![[0, 0, 130, 110]]);
}

#[test]
fn lifecycle_recomputes_translated_holes_on_catcher_resize_overlay_resize_and_margin_change() {
    let cfg = WaylandLayerConfig { exclusive_zone: ExclusiveZone::None, ..Default::default() };
    let (mut layout, zone) = layout_from(edge_at(ScreenEdge::Bottom, Align::End, (200.0, 100.0), 10.0, 20.0), None, cfg, None);
    let area = OutsideArea {
        holes: vec![[0.0, 0.0, 200.0, 100.0]],
        bands: [0.0, 0.0, 0.0, 8.0],
    };
    let make_ctx = |l: OverlayFrameLayout, ez: i32| CatcherHoleContext {
        frame: OutsideHoleFrame::Overlay,
        layout: l,
        overlay_exclusive_zone: ez,
        overlay_output: Some(3),
    };

    let mut state = LifecycleState::default();
    let e = step_lifecycle(
        &mut state,
        LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(3),
            area: Some(area_for_catcher(raw_area(&area), make_ctx(layout, zone), 3, (0, 0))),
            protocols_available: true,
        },
    );
    assert_eq!(e.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::Create { output: 3 }]);

    // 1. Initial map at 1000x600 -> overlay at (780, 490, 200, 100), left band [0, 0, 8, 600].
    let mapped = area_for_catcher(raw_area(&area), make_ctx(layout, zone), 3, (1000, 600));
    let expected_map = subtract_area((1000, 600), AreaRef { holes: &[[780.0, 490.0, 200.0, 100.0]], bands: area.bands, hole_origin: (0.0, 0.0) });
    let e = step_lifecycle(&mut state, LifecycleEvent::Configure { width: 1000, height: 600, area: mapped });
    assert_eq!(e.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::Map { width: 1000, height: 600, input_rects: expected_map }]);

    // Idempotent sync emits nothing.
    let e = step_lifecycle(
        &mut state,
        LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(mapped), protocols_available: true },
    );
    assert!(e.is_empty());

    // 2. Catcher resizes to 900x520 (another client reserved space) -> hole shifts to (680, 410).
    let resized_area = area_for_catcher(raw_area(&area), make_ctx(layout, zone), 3, (900, 520));
    let expected_rsz = subtract_area((900, 520), AreaRef { holes: &[[680.0, 410.0, 200.0, 100.0]], bands: area.bands, hole_origin: (0.0, 0.0) });
    let e = step_lifecycle(&mut state, LifecycleEvent::Configure { width: 900, height: 520, area: resized_area });
    assert_eq!(e.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::Resize { width: 900, height: 520, input_rects: expected_rsz }]);

    // 3. Overlay margin changes (margin 10 -> 30, inset 20 -> 40) -> hole shifts to (660, 390).
    // Also verify a compositor-clamped configured width (180) is preserved across margin-only edits!
    layout.record_configure(180, 100);
    let margin_geom = compute_with(edge_at(ScreenEdge::Bottom, Align::End, (200.0, 100.0), 30.0, 40.0), None, cfg, None, None);
    layout.record_place(margin_geom);
    assert_eq!(layout.effective_size(), (180, 100));
    let after_margin = area_for_catcher(raw_area(&area), make_ctx(layout, zone), 3, (900, 520));
    // origin = (900 - 180 - 40, 520 - 100 - 30) = (680, 390)
    let expected_margin = subtract_area((900, 520), AreaRef { holes: &[[680.0, 390.0, 200.0, 100.0]], bands: area.bands, hole_origin: (0.0, 0.0) });
    let e = step_lifecycle(
        &mut state,
        LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(after_margin), protocols_available: true },
    );
    assert_eq!(e.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::UpdateRegion { input_rects: expected_margin }]);

    // 4. Overlay requested height changes (100 -> 160) -> clears stale configured height immediately,
    // keeps clamped configured width (180), hole shifts up to y = 520 - 160 - 30 = 330.
    let taller_geom = compute_with(edge_at(ScreenEdge::Bottom, Align::End, (200.0, 160.0), 30.0, 40.0), None, cfg, None, None);
    layout.record_place(taller_geom);
    assert_eq!(layout.effective_size(), (180, 160));
    let after_resize = area_for_catcher(raw_area(&area), make_ctx(layout, zone), 3, (900, 520));
    let expected_taller = subtract_area((900, 520), AreaRef { holes: &[[680.0, 330.0, 200.0, 100.0]], bands: area.bands, hole_origin: (0.0, 0.0) });
    let e = step_lifecycle(
        &mut state,
        LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(after_resize), protocols_available: true },
    );
    assert_eq!(e.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::UpdateRegion { input_rects: expected_taller }]);

    // 5. Compositor sends `configure(0, 0)` -> reverts to requested size (200, 160).
    layout.record_configure(0, 0);
    assert_eq!(layout.effective_size(), (200, 160));
    assert_eq!(layout.origin_in_catcher((900, 520)), (660.0, 330.0));

    // 6. Gesture invalidation against updated translated hole cancels press now inside the hole.
    let mut g = GestureState::default();
    let old_grown = normalize_area((900, 520), after_margin); // x: 680..880, y: 390..490
    assert!(step_gesture(&mut g, GestureEvent::PointerEnter { x: 700.0, y: 350.0 }, (900, 520), &old_grown).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, (900, 520), &old_grown).is_empty());
    let new_grown = normalize_area((900, 520), after_resize); // x: 680..880, y: 330..430
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, (900, 520), &new_grown).is_empty());
    let rel = step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, (900, 520), &new_grown);
    assert!(rel.is_empty(), "press covered by resized overlay's translated hole must cancel");
}

#[test]
fn reserve_exclusive_zone_ignores_overlay_holes_preserves_bands_and_warns_once() {
    let reserve_cfg = WaylandLayerConfig { exclusive_zone: ExclusiveZone::Reserve(36), ..Default::default() };
    let (layout, reserve_zone) = layout_from(edge_at(ScreenEdge::Bottom, Align::End, (200.0, 100.0), 0.0, 0.0), None, reserve_cfg, None);
    assert_eq!(reserve_zone, 36);

    let area = OutsideArea {
        holes: vec![[0.0, 0.0, 200.0, 100.0]],
        bands: [10.0, 0.0, 12.0, 0.0],
    };

    // Under Reserve(n > 0) with Overlay frame: holes ignored, bands preserved.
    for n in [1_u32, 36, u32::MAX] {
        let ez = ExclusiveZone::Reserve(n).resolve(None);
        assert!(ez > 0);
        let ctx = CatcherHoleContext {
            frame: OutsideHoleFrame::Overlay,
            layout,
            overlay_exclusive_zone: ez,
            overlay_output: Some(3),
        };
        let resolved = area_for_catcher(raw_area(&area), ctx, 3, (1000, 600));
        assert!(resolved.holes.is_empty());
        assert_eq!(resolved.bands, [10.0, 0.0, 12.0, 0.0]);
        assert_eq!(subtract_area((1000, 600), resolved), vec![[0, 10, 1000, 578]]);
    }

    // Switching live from None (0) -> Reserve(36) -> None (0) drops and restores holes.
    let mut state = LifecycleState::default();
    let none_ctx = CatcherHoleContext { frame: OutsideHoleFrame::Overlay, layout, overlay_exclusive_zone: 0, overlay_output: Some(3) };
    let res_ctx = CatcherHoleContext { frame: OutsideHoleFrame::Overlay, layout, overlay_exclusive_zone: 36, overlay_output: Some(3) };
    let e_create = step_lifecycle(&mut state, LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(area_for_catcher(raw_area(&area), none_ctx, 3, (0, 0))), protocols_available: true });
    assert_eq!(e_create.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::Create { output: 3 }]);
    let mapped = area_for_catcher(raw_area(&area), none_ctx, 3, (1000, 600));
    let e_map = step_lifecycle(&mut state, LifecycleEvent::Configure { width: 1000, height: 600, area: mapped });
    assert_eq!(e_map.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::Map { width: 1000, height: 600, input_rects: subtract_area((1000, 600), mapped) }]);
    let e_drop = step_lifecycle(&mut state, LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(area_for_catcher(raw_area(&area), res_ctx, 3, (1000, 600))), protocols_available: true });
    assert_eq!(e_drop.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::UpdateRegion { input_rects: vec![[0, 10, 1000, 578]] }]);
    let e_restore = step_lifecycle(&mut state, LifecycleEvent::Sync { overlay_ready: true, output: Some(3), area: Some(mapped), protocols_available: true });
    assert_eq!(e_restore.into_iter().collect::<Vec<_>>(), vec![LifecycleEffect::UpdateRegion { input_rects: subtract_area((1000, 600), mapped) }]);

    // Warning latch: silent for Catcher frame, zone <= 0, and empty holes; fires ONCE for
    // non-empty holes under Overlay + Reserve(n > 0).
    let mut warned = false;
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Catcher, 36, &area.holes));
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, 0, &area.holes));
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, -1, &area.holes));
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, 36, &[]));
    assert!(!warned);
    assert!(take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, 36, &area.holes));
    assert!(warned);
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, 36, &area.holes));
    assert!(!take_reserve_holes_warning(&mut warned, OutsideHoleFrame::Overlay, 48, &area.holes));
}

#[test]
fn ignore_exclusive_zone_and_multi_output_and_catcher_default_compat() {
    // Source-compatibility check: exhaustive `OutsideArea { holes, bands }` literal.
    let area = OutsideArea {
        holes: vec![[10.0, 20.0, 100.0, 50.0]],
        bands: [0.0, 12.0, 0.0, 0.0],
    };
    assert_eq!(OutsideHoleFrame::default(), OutsideHoleFrame::Catcher);

    let ignore_cfg = WaylandLayerConfig { exclusive_zone: ExclusiveZone::Ignore, ..Default::default() };
    let (layout, ignore_zone) = layout_from(edge_at(ScreenEdge::Bottom, Align::End, (200.0, 100.0), 10.0, 20.0), None, ignore_cfg, None);
    assert_eq!(ignore_zone, -1);

    // Overlay frame under ExclusiveZone::Ignore (-1): translates holes on owner output only;
    // sibling outputs and unknown overlay output keep bands only.
    let overlay_ctx = CatcherHoleContext {
        frame: OutsideHoleFrame::Overlay,
        layout,
        overlay_exclusive_zone: ignore_zone,
        overlay_output: Some(3),
    };
    let own = area_for_catcher(raw_area(&area), overlay_ctx, 3, (1920, 1080));
    assert_eq!(own.hole_origin, (1700.0, 970.0));
    assert_eq!(normalize_area((1920, 1080), own), vec![[1908, 0, 12, 1080], [1710, 990, 100, 50]]);

    let sibling = area_for_catcher(raw_area(&area), overlay_ctx, 4, (1280, 720));
    assert!(sibling.holes.is_empty());
    assert_eq!(normalize_area((1280, 720), sibling), vec![[1268, 0, 12, 720]]);

    let unknown_ctx = CatcherHoleContext { overlay_output: None, ..overlay_ctx };
    let unknown = area_for_catcher(raw_area(&area), unknown_ctx, 3, (1920, 1080));
    assert!(unknown.holes.is_empty());
    assert_eq!(unknown.bands, area.bands);

    // Default Catcher frame is 100% unchanged even on bottom-right overlay and even under Reserve(36).
    let catcher_ctx = CatcherHoleContext {
        frame: OutsideHoleFrame::Catcher,
        layout,
        overlay_exclusive_zone: 36,
        overlay_output: Some(3),
    };
    let catcher_own = area_for_catcher(raw_area(&area), catcher_ctx, 3, (1920, 1080));
    assert_eq!(catcher_own.hole_origin, (0.0, 0.0));
    assert_eq!(normalize_area((1920, 1080), catcher_own), vec![[1908, 0, 12, 1080], [10, 20, 100, 50]]);
}

#[test]
fn span_insets_update_overlay_frame_origin_and_catcher_holes_across_all_edges() {
    let catcher = (1878, 1038);
    let base_cfg = WaylandLayerConfig {
        exclusive_zone: ExclusiveZone::None,
        span_edge: true,
        ..Default::default()
    };

    // Multi-bar corner ownership: Top bar with margin = -42, span_insets = (-42, 0).
    let top_cfg = WaylandLayerConfig { span_insets: Some((-42.0, 0.0)), ..base_cfg };
    let (mut top_layout, zone) = layout_from(
        edge_at(ScreenEdge::Top, Align::Center, (0.0, 42.0), -42.0, 12.0),
        None,
        top_cfg,
        None,
    );
    assert_eq!(zone, 0);
    assert_eq!(top_layout.margins, (-42, 0, 0, -42));
    assert_eq!(top_layout.origin_in_catcher(catcher), (-42.0, -42.0));

    // Bottom bar with asymmetric (38, 10) overrides inset 12; x origin uses start = 38.
    let (bot_layout, _) = layout_from(
        edge_at(ScreenEdge::Bottom, Align::Center, (0.0, 44.0), 8.0, 12.0),
        None,
        WaylandLayerConfig { span_insets: Some((38.0, 10.0)), ..base_cfg },
        None,
    );
    assert_eq!(bot_layout.margins, (0, 10, 8, 38));
    assert_eq!(bot_layout.origin_in_catcher(catcher), (38.0, 986.0));

    // Left bar with asymmetric (38, 0); y origin uses start = 38.
    let (left_layout, _) = layout_from(
        edge_at(ScreenEdge::Left, Align::Start, (42.0, 0.0), -42.0, 10.0),
        None,
        WaylandLayerConfig { span_insets: Some((38.0, 0.0)), ..base_cfg },
        None,
    );
    assert_eq!(left_layout.margins, (38, 0, 0, -42));
    assert_eq!(left_layout.origin_in_catcher(catcher), (-42.0, 38.0));

    // Right bar with negative start (-24, 16); y origin uses start = -24.
    let (right_layout, _) = layout_from(
        edge_at(ScreenEdge::Right, Align::End, (56.0, 0.0), 6.0, 10.0),
        None,
        WaylandLayerConfig { span_insets: Some((-24.0, 16.0)), ..base_cfg },
        None,
    );
    assert_eq!(right_layout.margins, (-24, 6, 16, 0));
    assert_eq!(right_layout.origin_in_catcher(catcher), (1816.0, -24.0));

    // Live in-place span_insets update via record_place keeps configured_size (requested_size unchanged)
    // and immediately shifts OutsideHoleFrame::Overlay hole translation in the catcher.
    top_layout.record_configure(1920, 42);
    let area = OutsideArea { holes: vec![[100.0, 50.0, 80.0, 24.0]], bands: [0.0; 4] };
    let before = area_for_catcher(
        raw_area(&area),
        CatcherHoleContext {
            frame: OutsideHoleFrame::Overlay,
            layout: top_layout,
            overlay_exclusive_zone: 0,
            overlay_output: Some(1),
        },
        1,
        catcher,
    );
    assert_eq!(before.hole_origin, (-42.0, -42.0));
    assert_eq!(normalize_area(catcher, before), vec![[58, 8, 80, 24]]);

    // Update span_insets to Some((20.0, 4.0)) in place.
    let geom_next = compute_with(
        edge_at(ScreenEdge::Top, Align::Center, (0.0, 42.0), -42.0, 12.0),
        None,
        WaylandLayerConfig { span_insets: Some((20.0, 4.0)), ..base_cfg },
        None,
        None,
    );
    top_layout.record_place(geom_next);
    assert_eq!(top_layout.configured_size, (1920, 42));
    assert_eq!(top_layout.origin_in_catcher(catcher), (20.0, -42.0));
    let after = area_for_catcher(
        raw_area(&area),
        CatcherHoleContext {
            frame: OutsideHoleFrame::Overlay,
            layout: top_layout,
            overlay_exclusive_zone: 0,
            overlay_output: Some(1),
        },
        1,
        catcher,
    );
    assert_eq!(normalize_area(catcher, after), vec![[120, 8, 80, 24]]);

    // Clearing span_insets (None) falls back to scalar inset = 12 in place.
    let geom_reset = compute_with(
        edge_at(ScreenEdge::Top, Align::Center, (0.0, 42.0), -42.0, 12.0),
        None,
        base_cfg,
        None,
        None,
    );
    top_layout.record_place(geom_reset);
    assert_eq!(top_layout.margins, (-42, 12, 0, 12));
    assert_eq!(top_layout.origin_in_catcher(catcher), (12.0, -42.0));
}
