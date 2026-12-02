use super::*;
use crate::overlay::app::Overlay;
use crate::overlay::{OverlayOptions, OverlaySpec, Placement};
use crate::tooling::AppSpec;
use crate::{Align, ContentSizing, Cx, El, OverlayPlacement, ScreenEdge, col, el, text};

#[test]
fn exclusive_zone_resolves_auto_none_reserve_ignore_and_raw_conversions() {
    let edge = Some(OverlayPlacement::Edge {
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Center,
        inset: 0.0,
    });
    let rect = Some(OverlayPlacement::Rect { x: 10.0, y: 10.0, width: 200.0, height: 40.0 });
    let ptr = Some(OverlayPlacement::AtPointer { offset: (0.0, 0.0) });
    let full = Some(OverlayPlacement::FullScreen);

    // Auto preserves Rune's existing defaults.
    assert_eq!(ExclusiveZone::Auto.resolve(None), 0);
    assert_eq!(ExclusiveZone::Auto.resolve(edge), 0);
    assert_eq!(ExclusiveZone::Auto.resolve(rect), 0);
    assert_eq!(ExclusiveZone::Auto.resolve(ptr), 0);
    assert_eq!(ExclusiveZone::Auto.resolve(full), -1);

    // None sends 0 even on FullScreen (e.g. auto-hide or stay inside other panels).
    assert_eq!(ExclusiveZone::None.resolve(full), 0);
    assert_eq!(ExclusiveZone::None.resolve(edge), 0);

    // Reserve sends explicit positive points clamped to i32::MAX.
    assert_eq!(ExclusiveZone::Reserve(36).resolve(edge), 36);
    assert_eq!(ExclusiveZone::Reserve(0).resolve(edge), 0);
    assert_eq!(ExclusiveZone::Reserve(u32::MAX).resolve(edge), i32::MAX);

    // Ignore sends -1 on any placement (Edge, Rect, AtPointer, FullScreen).
    assert_eq!(ExclusiveZone::Ignore.resolve(None), -1);
    assert_eq!(ExclusiveZone::Ignore.resolve(edge), -1);
    assert_eq!(ExclusiveZone::Ignore.resolve(rect), -1);
    assert_eq!(ExclusiveZone::Ignore.resolve(ptr), -1);

    // Raw i32 conversions match Wayland wire semantics.
    assert_eq!(ExclusiveZone::from(-1), ExclusiveZone::Ignore);
    assert_eq!(ExclusiveZone::from(-42), ExclusiveZone::Ignore);
    assert_eq!(ExclusiveZone::from(0), ExclusiveZone::None);
    assert_eq!(ExclusiveZone::from(44), ExclusiveZone::Reserve(44));
}

#[test]
fn compositor_sized_axes_and_content_sizing_strip_only_stretched_axes() {
    let top_bar = CompositorSizedAxes::for_placement(ScreenEdge::Top, None, true);
    let bottom_bar = CompositorSizedAxes::for_placement(
        ScreenEdge::Top,
        Some(OverlayPlacement::Edge {
            edge: ScreenEdge::Bottom,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
        }),
        true,
    );
    let left_dock = CompositorSizedAxes::for_placement(ScreenEdge::Left, None, true);
    let right_dock = CompositorSizedAxes::for_placement(ScreenEdge::Right, None, true);
    let fullscreen = CompositorSizedAxes::for_placement(ScreenEdge::Top, Some(OverlayPlacement::FullScreen), false);
    let rect_span = CompositorSizedAxes::for_placement(
        ScreenEdge::Top,
        Some(OverlayPlacement::Rect { x: 0.0, y: 0.0, width: 200.0, height: 40.0 }),
        true,
    );
    let unstretched = CompositorSizedAxes::for_placement(ScreenEdge::Top, None, false);

    assert_eq!(top_bar, CompositorSizedAxes::WIDTH);
    assert_eq!(bottom_bar, CompositorSizedAxes::WIDTH);
    assert_eq!(left_dock, CompositorSizedAxes::HEIGHT);
    assert_eq!(right_dock, CompositorSizedAxes::HEIGHT);
    assert_eq!(fullscreen, CompositorSizedAxes::BOTH);
    assert_eq!(rect_span, CompositorSizedAxes::NONE);
    assert_eq!(unstretched, CompositorSizedAxes::NONE);

    // Full-width bar: Fit and FitHeight fit height only; FitWidth turns sizing off.
    assert_eq!(ContentSizing::Fit.without_compositor_axes(top_bar), ContentSizing::FitHeight);
    assert_eq!(ContentSizing::FitHeight.without_compositor_axes(top_bar), ContentSizing::FitHeight);
    assert_eq!(ContentSizing::FitWidth.without_compositor_axes(top_bar), ContentSizing::Fixed);
    assert_eq!(ContentSizing::Fixed.without_compositor_axes(top_bar), ContentSizing::Fixed);

    // Full-height dock: Fit and FitWidth fit width only; FitHeight turns sizing off.
    assert_eq!(ContentSizing::Fit.without_compositor_axes(left_dock), ContentSizing::FitWidth);
    assert_eq!(ContentSizing::FitWidth.without_compositor_axes(left_dock), ContentSizing::FitWidth);
    assert_eq!(ContentSizing::FitHeight.without_compositor_axes(left_dock), ContentSizing::Fixed);

    // FullScreen (both axes): every sizing mode turns off.
    for mode in [ContentSizing::Fixed, ContentSizing::Fit, ContentSizing::FitHeight, ContentSizing::FitWidth] {
        assert_eq!(mode.without_compositor_axes(fullscreen), ContentSizing::Fixed);
        assert_eq!(mode.without_compositor_axes(unstretched), mode);
    }
}

#[test]
fn stretched_base_size_prefers_live_configured_size_then_output_span_minus_insets() {
    // Before first configure: stretched width uses output width minus 2 * inset, not spec width.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 44.0), None, Some((1920.0, 1080.0)), 16.0),
        (1888.0, 44.0),
    );
    // After configure: stretched width uses compositor-assigned live width.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 44.0), Some((1600.0, 44.0)), Some((1920.0, 1080.0)), 16.0),
        (1600.0, 44.0),
    );
    // Vertical dock stretches height and preserves client width.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::HEIGHT, (56.0, 200.0), None, Some((1920.0, 1080.0)), 10.0),
        (56.0, 1060.0),
    );
    // Without live size or output area, falls back cleanly to canvas_size (floored to 1pt).
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (0.0, 40.0), None, None, 0.0),
        (1.0, 40.0),
    );
}

#[allow(clippy::ptr_arg)]
fn bar_view(label: &String, _cx: &mut Cx<String>) -> El {
    col().w_full().padding(8.0).child(text(label.clone()).wrap())
}

fn dock_view(width: &f32, _cx: &mut Cx<f32>) -> El {
    el().w(*width).h_full()
}

#[test]
fn full_width_bar_measures_wrapped_text_at_output_width_and_never_fights_compositor_width() {
    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let long_label = "Status bar segment with enough words to wrap if measured at 120 points wide instead of 1920".to_owned();

    // Spec width is intentionally narrow (120pt), while output width is 1920pt.
    // Under ContentSizing::Fit + span_edge(true), effective sizing must be FitHeight and
    // pre-show measurement must measure at 1920pt (one line tall, not multi-line wrapped).
    let (mut bar, _handle) = Overlay::new(
        OverlaySpec {
            edge: ScreenEdge::Top,
            ..OverlaySpec::new("bar", (120.0, 32.0), bar_view)
        }
        .options(OverlayOptions::default())
        .wayland_layer(WaylandLayer::Top)
        .exclusive_zone(ExclusiveZone::Reserve(32))
        .span_edge(true)
        .sizing(ContentSizing::Fit),
        long_label.clone(),
        &app,
    );
    assert_eq!(bar.effective_sizing_mode(), ContentSizing::FitHeight);
    assert!(bar.sizing_active());
    assert_eq!(bar.rt.core().host.content_sizing, ContentSizing::FitHeight);

    // Measure the same content in an unstretched 120pt-wide FitHeight overlay for comparison.
    let (mut narrow, _) = Overlay::new(
        OverlaySpec::new("narrow", (120.0, 32.0), bar_view)
            .options(OverlayOptions::default())
            .sizing(ContentSizing::FitHeight),
        long_label,
        &app,
    );
    narrow.last_work_area = Some((1920.0, 1080.0));
    narrow.fit_for_show();

    bar.last_work_area = Some((1920.0, 1080.0));
    bar.fit_for_show();

    assert_eq!(bar.at.size.0, 1920.0, "pre-configure full-width bar must measure at output width");
    assert!(
        bar.at.size.1 < narrow.at.size.1,
        "full-width bar ({}pt) must be shorter than narrow wrapped overlay ({}pt)",
        bar.at.size.1,
        narrow.at.size.1,
    );
    // Client spec width stays preserved in canvas_size if span_edge is later disabled.
    assert_eq!(bar.canvas_size.0, 120.0);

    // Simulate compositor configure assigning a different width (e.g. 1440pt after another dock's zone).
    bar.at.size = (1440.0, bar.at.size.1);
    bar.rt.core_mut().host.overlay_fit = Some((640.0, 56.0));
    let next = bar.core.take_live_fit_resize(bar.rt.core_mut()).expect("height change must trigger resize");
    assert_eq!(next, (1440.0, 56.0), "live fit must keep compositor width 1440pt and only resize height");
}

#[test]
fn full_height_dock_fits_width_and_keeps_compositor_height() {
    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (mut dock, _) = Overlay::new(
        OverlaySpec {
            edge: ScreenEdge::Left,
            ..OverlaySpec::new("dock", (48.0, 200.0), dock_view)
        }
        .options(OverlayOptions::default())
        .wayland_layer(WaylandLayer::Top)
        .exclusive_zone(ExclusiveZone::Reserve(64))
        .span_edge(true)
        .sizing(ContentSizing::Fit),
        64.0_f32,
        &app,
    );
    assert_eq!(dock.effective_sizing_mode(), ContentSizing::FitWidth);
    assert!(dock.sizing_active());
    assert_eq!(dock.rt.core().host.content_sizing, ContentSizing::FitWidth);

    dock.last_work_area = Some((1920.0, 1080.0));
    dock.fit_for_show();
    assert_eq!(dock.at.size, (64.0, 1080.0));

    // After compositor configures height to 1044pt (below a 36pt top bar), fitting width keeps 1044pt.
    dock.at.size = (64.0, 1044.0);
    dock.rt.core_mut().host.overlay_fit = Some((80.0, 300.0));
    let next = dock.core.take_live_fit_resize(dock.rt.core_mut()).expect("width change must trigger resize");
    assert_eq!(next, (80.0, 1044.0));
}

#[test]
fn anchor_change_leaving_no_fitted_axis_disables_runtime_content_sizing_too() {
    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    // FitWidth on an unstretched top overlay starts active in both host and runtime.
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("pill", (200.0, 44.0), |_: &(), _| el().w(240.0).h(44.0))
            .options(OverlayOptions::default())
            .sizing(ContentSizing::FitWidth),
        (),
        &app,
    );
    assert!(overlay.sizing_active());
    assert_eq!(overlay.rt.core().host.content_sizing, ContentSizing::FitWidth);

    // Enabling span_edge on a Top bar hands width to the compositor, leaving no axis to fit.
    overlay.wayland_layer.span_edge = true;
    overlay.rt.core_mut().host.overlay_fit = Some((240.0, 44.0));
    assert!(!overlay.sizing_active());
    assert!(overlay.core.sync_runtime_sizing(overlay.rt.core_mut()));
    assert_eq!(overlay.rt.core().host.content_sizing, ContentSizing::Fixed);
    assert_eq!(overlay.rt.core().host.content_limits, (None, None));
    assert_eq!(overlay.rt.core().host.overlay_fit, None);

    // Switching back to unstretched re-enables FitWidth in the runtime.
    overlay.wayland_layer.span_edge = false;
    assert!(overlay.core.sync_runtime_sizing(overlay.rt.core_mut()));
    assert_eq!(overlay.rt.core().host.content_sizing, ContentSizing::FitWidth);

    // Switching to FullScreen also turns fitting off in the runtime.
    overlay.options.placement = Some(OverlayPlacement::FullScreen);
    assert!(!overlay.sizing_active());
    assert!(overlay.core.sync_runtime_sizing(overlay.rt.core_mut()));
    assert_eq!(overlay.rt.core().host.content_sizing, ContentSizing::Fixed);
}

#[test]
fn handle_queues_wayland_layer_exclusive_zone_and_span_edge_requests() {
    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (overlay, handle) = Overlay::new(OverlaySpec::new("bar", (400.0, 36.0), |_: &(), _| el()), (), &app);
    handle.set_wayland_layer(WaylandLayer::Top);
    handle.set_exclusive_zone(ExclusiveZone::Reserve(36));
    handle.set_span_edge(true);
    let q = crate::sync::lock_unpoisoned(&overlay.shared.core.requests);
    assert_eq!(q.wayland_layer, Some(WaylandLayer::Top));
    assert_eq!(q.exclusive_zone, Some(ExclusiveZone::Reserve(36)));
    assert_eq!(q.span_edge, Some(true));

    // Live layer change updates in place on v2+ (set_layer) and recreates only on v1.
    let primary = crate::DisplayTarget::Primary;
    let to_top = crate::overlay::Requests { wayland_layer: Some(WaylandLayer::Top), ..Default::default() };
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Overlay, true, &to_top, true));
    assert!(crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Overlay, false, &to_top, true));
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Top, false, &to_top, true));
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Overlay, false, &to_top, false));

    // Exclusive zone and span_edge updates never recreate, even on v1.
    let bar_update = crate::overlay::Requests {
        exclusive_zone: Some(ExclusiveZone::Reserve(44)),
        span_edge: Some(true),
        ..Default::default()
    };
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Top, false, &bar_update, true));
}

#[test]
fn left_and_right_screen_edges_place_cross_platform_local_rects() {
    let area = (1920.0, 1080.0);
    let left_center = Placement { size: (56.0, 300.0), edge: ScreenEdge::Left, margin: 10.0, align: Align::Center, inset: 0.0 };
    assert_eq!(crate::overlay::options::local_rect(left_center, None, area), [10.0, 390.0, 56.0, 300.0]);

    let right_end = Placement { size: (56.0, 300.0), edge: ScreenEdge::Right, margin: 12.0, align: Align::End, inset: 20.0 };
    assert_eq!(crate::overlay::options::local_rect(right_end, None, area), [1852.0, 760.0, 56.0, 300.0]);
}
