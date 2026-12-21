use super::*;
use crate::overlay::app::Overlay;
use crate::overlay::{OverlayOptions, OverlaySpec, Placement};
use crate::app::AppSpec;
use crate::{Align, ContentSizing, Cx, El, OverlayPlacement, ScreenEdge, col, el, text};

trait ContentSizingExt {
    fn without_compositor_axes(self, stretched: CompositorSizedAxes) -> Self;
}

impl ContentSizingExt for ContentSizing {
    fn without_compositor_axes(self, stretched: CompositorSizedAxes) -> Self {
        self.without_stretched_axes(stretched.width, stretched.height)
    }
}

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
    // Before first configure: stretched width uses output width minus (start + end), not spec width.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 44.0), None, Some((1920.0, 1080.0)), (16.0, 16.0)),
        (1888.0, 44.0),
    );
    // Asymmetric positive insets subtract start + end.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 44.0), None, Some((1920.0, 1080.0)), (38.0, 0.0)),
        (1882.0, 44.0),
    );
    // Mixed positive/negative insets with positive sum subtract the net sum.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::HEIGHT, (42.0, 200.0), None, Some((1920.0, 1080.0)), (50.0, -20.0)),
        (42.0, 1050.0),
    );
    // Negative insets never inflate the pre-configure estimate past the output span.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (-42.0, 0.0)),
        (1920.0, 42.0),
    );
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (-42.0, 10.0)),
        (1920.0, 42.0),
    );
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::HEIGHT, (42.0, 200.0), None, Some((1920.0, 1080.0)), (-42.0, -42.0)),
        (42.0, 1080.0),
    );
    // Extreme finite sums do not overflow to infinity or NaN; huge positive sums floor to 1pt.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (1200.0, 1200.0)),
        (1.0, 42.0),
    );
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (f32::MAX, f32::MAX)),
        (1.0, 42.0),
    );
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (-f32::MAX, -f32::MAX)),
        (1920.0, 42.0),
    );
    // Non-finite raw inputs stay finite.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 42.0), None, Some((1920.0, 1080.0)), (f32::NAN, 10.0)),
        (1910.0, 42.0),
    );
    // After configure: stretched width uses compositor-assigned live width (even with negative insets).
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (200.0, 44.0), Some((1600.0, 44.0)), Some((1920.0, 1080.0)), (-42.0, 0.0)),
        (1600.0, 44.0),
    );
    // Vertical dock stretches height and preserves client width.
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::HEIGHT, (56.0, 200.0), None, Some((1920.0, 1080.0)), (10.0, 10.0)),
        (56.0, 1060.0),
    );
    // Without live size or output area, falls back cleanly to canvas_size (floored to 1pt).
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, (0.0, 40.0), None, None, (0.0, 0.0)),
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
        OverlaySpec::new("bar", (120.0, 32.0), bar_view).edge(ScreenEdge::Top)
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
        OverlaySpec::new("dock", (48.0, 200.0), dock_view).edge(ScreenEdge::Left)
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

#[test]
fn span_edge_resize_keeps_configured_width_and_uses_output_span_before_configure() {
    use crate::platform::layer_shell_machine::placement::compute_with;
    use crate::platform::layer_shell_machine::scale::SurfaceScale;

    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (mut bar, _) = Overlay::new(
        OverlaySpec::new("bar", (0.0, 46.0), |_: &(), _| el()).edge(ScreenEdge::Top)
        .options(OverlayOptions::default())
        .wayland_layer(WaylandLayer::Top)
        .exclusive_zone(ExclusiveZone::Reserve(46))
        .span_edge(true),
        (),
        &app,
    );

    // Before the first configure, stretched_base_size uses the output's span minus insets,
    // even if a zero/unconfigured live width is passed.
    let pre_cfg = bar.requested_size(bar.rt.core(), Some((0.0, 47.0)), None).unwrap();
    bar.record_client_size(pre_cfg);
    assert_eq!(bar.canvas_size, (0.0, 47.0));
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, bar.canvas_size, None, Some((1920.0, 1080.0)), (8.0, 8.0)),
        (1904.0, 47.0),
    );
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, bar.canvas_size, Some((0.0, 47.0)), Some((1920.0, 1080.0)), (8.0, 8.0)),
        (1904.0, 47.0),
    );

    // After compositor configure to 1920 x 46, resize((0.0, 47.0)) keeps 1920pt width
    // so set_destination is (1920, 47) and set_size is (0, 47), never 1pt wide.
    bar.at.size = (1920.0, 46.0);
    let next = bar.requested_size(bar.rt.core(), Some((0.0, 47.0)), None).unwrap();
    assert_eq!(next, (1920.0, 47.0));
    bar.record_client_size(next);
    bar.at.size = next;
    assert_eq!(bar.canvas_size, (0.0, 47.0), "stretched axis keeps original client canvas_size");
    assert_eq!(
        stretched_base_size(CompositorSizedAxes::WIDTH, bar.canvas_size, Some(bar.at.size), Some((1920.0, 1080.0)), (0.0, 0.0)),
        (1920.0, 47.0),
    );
    assert_eq!(SurfaceScale::logical_destination(bar.at.size), (1920, 47));
    assert_eq!(compute_with(bar.at, bar.options.placement, bar.wayland_layer, Some((1920.0, 1080.0)), None).size, (0, 47));

    // Same-height resize((0.0, 47.0)) keeps (1920.0, 47.0) with no size change; non-zero width is also ignored.
    assert_eq!(bar.requested_size(bar.rt.core(), Some((0.0, 47.0)), None), Some((1920.0, 47.0)));
    assert_eq!(bar.requested_size(bar.rt.core(), Some((999.0, 48.0)), None), Some((1920.0, 48.0)));

    // After a fractional-scale configure (1.25x -> 1536 x 46), resize((0.0, 47.0)) keeps 1536 x 47.
    bar.at.size = (1536.0, 46.0);
    let scaled_next = bar.requested_size(bar.rt.core(), Some((0.0, 47.0)), None).unwrap();
    assert_eq!(scaled_next, (1536.0, 47.0));
    bar.at.size = scaled_next;
    assert_eq!(SurfaceScale::logical_destination(bar.at.size), (1536, 47));
    assert_eq!(compute_with(bar.at, bar.options.placement, bar.wayland_layer, Some((1536.0, 864.0)), None).size, (0, 47));
}

#[test]
fn span_edge_resize_covers_vertical_dock_content_sizing_fullscreen_edge_flip_and_non_span() {
    use crate::platform::layer_shell_machine::placement::compute_with;
    use crate::platform::layer_shell_machine::scale::SurfaceScale;

    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());

    // Vertical dock (Left, span_edge): keeps compositor-configured height, updates width.
    let (mut dock, _) = Overlay::new(
        OverlaySpec::new("dock", (56.0, 0.0), |_: &(), _| el()).edge(ScreenEdge::Left)
        .options(OverlayOptions::default())
        .span_edge(true),
        (),
        &app,
    );
    dock.at.size = (56.0, 1080.0);
    let next = dock.requested_size(dock.rt.core(), Some((64.0, 0.0)), None).unwrap();
    assert_eq!(next, (64.0, 1080.0));
    dock.at.size = next;
    assert_eq!(SurfaceScale::logical_destination(dock.at.size), (64, 1080));
    assert_eq!(compute_with(dock.at, dock.options.placement, dock.wayland_layer, Some((1920.0, 1080.0)), None).size, (64, 0));

    // Span-edge bar with ContentSizing::Fit (effective FitHeight): resize ignores both stretched width and fitted height.
    let (mut fit_bar, _) = Overlay::new(
        OverlaySpec::new("fit-bar", (120.0, 46.0), |_: &(), _| el()).edge(ScreenEdge::Top)
        .options(OverlayOptions::default())
        .span_edge(true)
        .sizing(ContentSizing::Fit),
        (),
        &app,
    );
    fit_bar.at.size = (1920.0, 46.0);
    assert_eq!(fit_bar.requested_size(fit_bar.rt.core(), Some((0.0, 99.0)), None), Some((1920.0, 46.0)));
    assert_eq!(fit_bar.requested_size(fit_bar.rt.core(), None, Some((300.0, 52.0))), Some((1920.0, 52.0)));

    // FullScreen: both axes are compositor-sized, so resize ignores both values.
    let (mut full, _) = Overlay::new(
        OverlaySpec::new("full", (400.0, 300.0), |_: &(), _| el())
            .options(OverlayOptions { placement: Some(OverlayPlacement::FullScreen), ..Default::default() }),
        (),
        &app,
    );
    full.at.size = (1920.0, 1080.0);
    assert_eq!(full.requested_size(full.rt.core(), Some((0.0, 0.0)), None), Some((1920.0, 1080.0)));
    assert_eq!(full.requested_size(full.rt.core(), Some((300.0, 200.0)), None), Some((1920.0, 1080.0)));

    // Same-turn edge flip (Top -> Left with span_edge) uses the target edge's stretched axis.
    let (mut flip, _) = Overlay::new(
        OverlaySpec::new("flip", (0.0, 46.0), |_: &(), _| el()).edge(ScreenEdge::Top)
        .options(OverlayOptions::default())
        .span_edge(true),
        (),
        &app,
    );
    flip.at.size = (1920.0, 46.0);
    let left_axes = CompositorSizedAxes::for_placement(ScreenEdge::Left, flip.options.placement, flip.wayland_layer.span_edge);
    assert_eq!(flip.requested_size_for(flip.rt.core(), left_axes, Some((56.0, 0.0)), None), Some((56.0, 46.0)));

    // Non-span overlay still takes both axes from resize.
    let (mut plain, _) = Overlay::new(
        OverlaySpec::new("plain", (200.0, 46.0), |_: &(), _| el()).options(OverlayOptions::default()),
        (),
        &app,
    );
    plain.at.size = (200.0, 46.0);
    let plain_next = plain.requested_size(plain.rt.core(), Some((320.0, 47.0)), None).unwrap();
    assert_eq!(plain_next, (320.0, 47.0));
    plain.at.size = plain_next;
    assert_eq!(SurfaceScale::logical_destination(plain.at.size), (320, 47));
    assert_eq!(compute_with(plain.at, plain.options.placement, plain.wayland_layer, Some((1920.0, 1080.0)), None).size, (320, 47));
}

#[test]
fn configured_and_handle_span_insets_preserve_negative_ignore_non_finite_and_update_in_place() {
    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());

    // Builder stores signed negative insets, normalizes -0.0, and ignores non-finite calls.
    let (mut bar, handle) = Overlay::new(
        OverlaySpec::new("bar", (120.0, 42.0), |_: &(), _| el().w_full().h(42.0))
            .edge(ScreenEdge::Top)
            .inset(12.0)
        .options(OverlayOptions::default())
        .span_edge(true)
        .span_insets(-42.0, -0.0)
        .span_insets(f32::NAN, 10.0)
        .span_insets(10.0, f32::INFINITY)
        .span_insets(f32::NEG_INFINITY, 0.0)
        .sizing(ContentSizing::Fit),
        (),
        &app,
    );
    assert_eq!(bar.wayland_layer.span_insets, Some((-42.0, 0.0)));
    assert!(bar.wayland_layer.span_insets.unwrap().1.is_sign_positive());

    // Pre-configure fit_for_show clamps negative insets to the output width (1920, not 1962).
    bar.last_work_area = Some((1920.0, 1080.0));
    bar.fit_for_show();
    assert_eq!(bar.at.size, (1920.0, 42.0));

    // Positive asymmetric insets shrink the pre-configure estimate by start + end (1920 - 38 = 1882).
    bar.wayland_layer.span_insets = Some((38.0, 0.0));
    bar.fit_for_show();
    assert_eq!(bar.at.size, (1882.0, 42.0));

    // span_insets_for_placement never shrinks FullScreen or Rect even when span_insets is set.
    let at = Placement { size: (0.0, 42.0), edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 12.0 };
    assert_eq!(span_insets_for_placement(at, None, None), (12.0, 12.0));
    assert_eq!(span_insets_for_placement(at, None, Some((-42.0, 0.0))), (-42.0, 0.0));
    assert_eq!(
        span_insets_for_placement(
            at,
            Some(OverlayPlacement::Edge { edge: ScreenEdge::Bottom, margin: 0.0, align: Align::Start, inset: 9.0 }),
            None,
        ),
        (9.0, 9.0),
    );
    assert_eq!(
        span_insets_for_placement(at, Some(OverlayPlacement::FullScreen), Some((38.0, 12.0))),
        (0.0, 0.0),
    );
    assert_eq!(
        span_insets_for_placement(
            at,
            Some(OverlayPlacement::Rect { x: 0.0, y: 0.0, width: 200.0, height: 40.0 }),
            Some((38.0, 12.0)),
        ),
        (0.0, 0.0),
    );

    // Handle queues valid values, ignores non-finite values without overwriting prior request,
    // and supports clearing back to Edge::inset with None.
    handle.set_span_insets(Some((-42.0, -0.0)));
    handle.set_span_insets(Some((f32::NAN, 5.0)));
    handle.set_span_insets(Some((5.0, f32::INFINITY)));
    handle.set_span_insets(Some((f32::NEG_INFINITY, 5.0)));
    {
        let q = crate::sync::lock_unpoisoned(&bar.shared.core.requests);
        assert_eq!(q.span_insets, Some(Some((-42.0, 0.0))));
        assert!(q.span_insets.unwrap().unwrap().1.is_sign_positive());
    }
    handle.set_span_insets(None);
    {
        let q = crate::sync::lock_unpoisoned(&bar.shared.core.requests);
        assert_eq!(q.span_insets, Some(None));
    }

    // Live span_insets updates never recreate the layer surface, even on protocol v1.
    let primary = crate::DisplayTarget::Primary;
    let set_req = crate::overlay::Requests { span_insets: Some(Some((-42.0, 0.0))), ..Default::default() };
    let clear_req = crate::overlay::Requests { span_insets: Some(None), ..Default::default() };
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Top, false, &set_req, true));
    assert!(!crate::overlay::input::should_recreate_layer(&primary, WaylandLayer::Top, false, &clear_req, true));

    // WaylandLayerConfig::apply_requests updates in place, deduplicates identical values, rejects
    // non-finite values, and resets cleanly to None.
    let mut cfg = WaylandLayerConfig { span_edge: true, ..Default::default() };
    assert_eq!(
        cfg.apply_requests(None, None, None, Some(Some((-42.0, 0.0)))),
        WaylandLayerDelta { changed: true, span_changed: false, insets_changed: true },
    );
    assert_eq!(cfg.span_insets, Some((-42.0, 0.0)));
    // Identical (including -0.0) is a no-op.
    assert_eq!(
        cfg.apply_requests(None, None, None, Some(Some((-42.0, -0.0)))),
        WaylandLayerDelta::default(),
    );
    // Non-finite is ignored and leaves (-42.0, 0.0) intact.
    assert_eq!(
        cfg.apply_requests(None, None, None, Some(Some((f32::NAN, 10.0)))),
        WaylandLayerDelta::default(),
    );
    assert_eq!(cfg.span_insets, Some((-42.0, 0.0)));
    // Clearing transitions back to None and reports changed + insets_changed.
    assert_eq!(
        cfg.apply_requests(None, None, None, Some(None)),
        WaylandLayerDelta { changed: true, span_changed: false, insets_changed: true },
    );
    assert_eq!(cfg.span_insets, None);
    // Clearing when already None is a no-op.
    assert_eq!(
        cfg.apply_requests(None, None, None, Some(None)),
        WaylandLayerDelta::default(),
    );

    // Non-finite on a fresh builder leaves span_insets unset (None).
    let (fresh, _) = Overlay::new(
        OverlaySpec::new("fresh", (120.0, 42.0), |_: &(), _| el())
            .options(OverlayOptions::default())
            .span_insets(f32::NAN, 0.0),
        (),
        &app,
    );
    assert_eq!(fresh.wayland_layer.span_insets, None);
}

#[test]
fn staged_live_layer_flushes_on_rest_or_unchanged_and_blocks_committed_state() {
    use crate::overlay::frame::{Gate, Turn, turn};
    use crate::overlay::sizing::WaylandResize;

    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (mut overlay, handle) = Overlay::new(
        OverlaySpec::new("staged", (200.0, 80.0), |_: &(), _| el()),
        (),
        &app,
    );
    overlay.mark_shown_for_test();
    overlay.rt.frame(0.0);
    overlay.test_presented_once = true;
    overlay.test_layer_can_present = Some(true);
    overlay.dirty = false;
    overlay.idle = true;
    overlay.runtime_idle = true;

    let base_gate = Gate {
        prewarm: false,
        occluded: false,
        awaiting_frame: false,
        dirty: false,
        idle: true,
        retry: None,
        missed_this_turn: false,
        held: false,
    };

    assert!(!overlay.has_staged_live_layer());
    assert!(overlay.is_current_state_committed());

    // Staged state counts as an intervening mutation and waits while configure is pending.
    overlay.test_layer_staged = true;
    assert!(overlay.has_staged_live_layer());
    assert!(!overlay.is_current_state_committed());
    overlay.wayland_resize = WaylandResize::PendingConfigure { target: (320, 120) };
    overlay.commit_staged_live_layer_on_rest();
    assert!(overlay.has_staged_live_layer());

    // Resting (!dirty, idle, !held) with no pending configure flushes staged state.
    overlay.wayland_resize = WaylandResize::Ready;
    assert_eq!(turn(base_gate, crate::time::now), Turn::Rest);
    if !base_gate.held {
        overlay.commit_staged_live_layer_on_rest();
    }
    assert!(!overlay.has_staged_live_layer());
    assert!(overlay.is_current_state_committed());

    // Held and dirty moves leave staged state pending until draw or an unchanged frame.
    overlay.test_layer_staged = true;
    let held_gate = Gate { held: true, ..base_gate };
    assert_eq!(turn(held_gate, crate::time::now), Turn::Rest);
    if !held_gate.held {
        overlay.commit_staged_live_layer_on_rest();
    }
    assert!(overlay.has_staged_live_layer());

    let dirty_gate = Gate { dirty: true, idle: false, ..base_gate };
    assert_eq!(turn(dirty_gate, crate::time::now), Turn::Draw);
    assert!(overlay.has_staged_live_layer());

    // An unchanged frame commits staged state when no follow-up frame is queued, and skips
    // once nothing remains staged.
    let mut commits = 0usize;
    let follow_up = overlay.unchanged_frame_with_commit_flag(false, |core| {
        commits += 1;
        core.test_layer_staged = false;
    });
    assert!(!follow_up);
    assert_eq!(commits, 1);
    assert!(!overlay.has_staged_live_layer());
    assert!(overlay.is_current_state_committed());

    overlay.unchanged_frame_with_commit_flag(false, |_| commits += 1);
    assert_eq!(commits, 1);

    // after_committed must wait for a commit rather than resolving on next turn while staged.
    overlay.test_layer_staged = true;
    handle.after_committed(|_, _, _| {});
    overlay.sync_after_committed();
    assert!(overlay.after_committed.has_waiting_commit());
    assert!(!overlay.after_committed.has_pending_next_turn());
}

#[test]
fn stale_configure_preserves_unflushed_client_requested_size_and_resolves_stretched_and_fit() {
    use crate::overlay::sizing::{
        WaylandResize, apply_wayland_configure_with_scale, filter_stale_configure_size,
    };
    use crate::platform::layer_shell_machine::scale::SurfaceScale;

    let scale = SurfaceScale::Integer(1);

    // Unflushed client-requested 1920x100 masks a stale 800x100 configure with no rescale.
    let mut state = WaylandResize::Ready;
    let effective = filter_stale_configure_size((800, 100), Some((1920, 100)), false);
    assert_eq!(effective, (0, 0));
    let resolved = apply_wayland_configure_with_scale(
        &mut state,
        effective,
        (1920.0, 100.0),
        (1920.0, 100.0),
        Some((1920, 100)),
        scale,
        8192,
    )
    .expect("configured");
    assert_eq!(resolved.size, (1920.0, 100.0));
    assert!(!resolved.needs_rescale);

    // Stretched top bar (width = 0, height = 60): adopts compositor width 2560, keeps height 60.
    let effective = filter_stale_configure_size((2560, 44), Some((0, 60)), false);
    assert_eq!(effective, (2560, 0));
    let resolved = apply_wayland_configure_with_scale(
        &mut state,
        effective,
        (1920.0, 60.0),
        (1920.0, 60.0),
        Some((1920, 60)),
        scale,
        8192,
    )
    .expect("stretched configured");
    assert_eq!(resolved.size, (2560.0, 60.0));
    assert!(resolved.needs_rescale);

    // Pending Fit* roundtrip adopts compositor's clamped response and returns to Ready.
    let mut fit_state = WaylandResize::PendingConfigure { target: (420, 120) };
    let effective = filter_stale_configure_size((400, 120), Some((420, 120)), true);
    assert_eq!(effective, (400, 120));
    let resolved = apply_wayland_configure_with_scale(
        &mut fit_state,
        effective,
        (300.0, 80.0),
        (300.0, 80.0),
        Some((300, 80)),
        scale,
        8192,
    )
    .expect("fit configured");
    assert_eq!(resolved.size, (400.0, 120.0));
    assert!(resolved.needs_rescale);
    assert_eq!(fit_state, WaylandResize::Ready);

    // With no staged placement, compositor configure applies directly.
    assert_eq!(filter_stale_configure_size((800, 100), None, false), (800, 100));
}

#[test]
fn dirty_staged_layer_waits_for_frame_callback_then_bypasses_after_deadline() {
    use std::time::Duration;
    use crate::overlay::after_presented::{STAGED_FRAME_CALLBACK_TIMEOUT, StagedFrameWait};
    use crate::overlay::frame::{Gate, Turn, turn};
    use crate::overlay::sizing::WaylandResize;

    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (mut overlay, _handle) = Overlay::new(
        OverlaySpec::new("covered-staged", (200.0, 80.0), |_: &(), _| el()),
        (),
        &app,
    );
    overlay.mark_shown_for_test();
    overlay.rt.frame(0.0);
    overlay.dirty = true;
    overlay.idle = false;
    overlay.test_layer_staged = true;
    overlay.layer_frame_pending = true;
    overlay.test_layer_can_present = Some(true);
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Mailbox);

    let t0 = crate::time::now();
    let deadline = t0 + STAGED_FRAME_CALLBACK_TIMEOUT;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, t0), StagedFrameWait::Wait(deadline));
    assert_eq!(overlay.wake_deadline(), Some(deadline));

    // Normal 50 ms wl_surface.frame wait stays in AwaitingFrame without flushing staged state.
    let mid = t0 + Duration::from_millis(50);
    assert!(mid < deadline);
    assert_eq!(overlay.poll_staged_frame_wait(false, true, mid), StagedFrameWait::Wait(deadline));
    let gate = Gate {
        prewarm: false,
        occluded: false,
        awaiting_frame: true,
        dirty: true,
        idle: false,
        retry: None,
        missed_this_turn: false,
        held: false,
    };
    assert_eq!(turn(gate, || mid), Turn::AwaitingFrame);
    assert!(overlay.has_staged_live_layer());

    // Returning frame callback before deadline clears the timer.
    overlay.layer_frame_pending = false;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, mid), StagedFrameWait::Inactive);
    assert_eq!(overlay.wake_deadline(), None);

    // Pending Fit* configure never arms the frame-callback bypass.
    overlay.layer_frame_pending = true;
    overlay.wayland_resize = WaylandResize::PendingConfigure { target: (320, 120) };
    assert_eq!(overlay.poll_staged_frame_wait(false, true, mid), StagedFrameWait::Inactive);
    assert_eq!(overlay.wake_deadline(), None);

    // Mailbox bypasses into an atomic draw once the bounded deadline elapses.
    overlay.wayland_resize = WaylandResize::Ready;
    let t1 = mid + Duration::from_millis(10);
    let d1 = t1 + STAGED_FRAME_CALLBACK_TIMEOUT;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, t1), StagedFrameWait::Wait(d1));
    assert_eq!(overlay.poll_staged_frame_wait(false, true, d1), StagedFrameWait::DrawPastFrame);
    assert_eq!(overlay.staged_layer_deadline, None);

    // Fifo cannot acquire past wl_surface.frame safely; falls back to bufferless commit at deadline.
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Fifo);
    let t2 = d1 + Duration::from_millis(5);
    let d2 = t2 + STAGED_FRAME_CALLBACK_TIMEOUT;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, t2), StagedFrameWait::Wait(d2));
    assert_eq!(overlay.poll_staged_frame_wait(false, true, d2), StagedFrameWait::CommitBufferless);
    overlay.commit_staged_live_layer_on_rest();
    assert!(!overlay.has_staged_live_layer());
    assert_eq!(overlay.wake_deadline(), None);
}

#[test]
fn scale_only_staged_never_arms_bufferless_timeout_and_early_present_clears_deadline() {
    use std::time::Duration;
    use crate::overlay::after_presented::{STAGED_FRAME_CALLBACK_TIMEOUT, StagedFrameWait};

    let app = AppSpec::new("host", (800.0, 600.0), || (), |_, _| el());
    let (mut overlay, _handle) = Overlay::new(
        OverlaySpec::new("scale-only-staged", (200.0, 80.0), |_: &(), _| el()),
        (),
        &app,
    );
    overlay.mark_shown_for_test();
    overlay.rt.frame(0.0);
    overlay.test_presented_once = true;
    overlay.test_layer_can_present = Some(true);
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Fifo);

    // Scale-only staged state still blocks is_current_state_committed, but never triggers
    // bufferless commits or the withheld-frame-callback timer.
    overlay.dirty = false;
    overlay.idle = true;
    overlay.runtime_idle = true;
    overlay.test_layer_staged_scale_only = true;
    assert!(overlay.has_staged_live_layer());
    assert!(!overlay.has_staged_live_layer_geometry());
    assert!(!overlay.is_current_state_committed());

    overlay.dirty = true;
    overlay.idle = false;
    overlay.layer_frame_pending = true;
    let t0 = crate::time::now();
    assert_eq!(overlay.poll_staged_frame_wait(false, true, t0), StagedFrameWait::Inactive);
    assert_eq!(overlay.staged_layer_deadline, None);
    assert_eq!(overlay.wake_deadline(), None);
    overlay.commit_staged_live_layer_geometry_only();
    assert!(overlay.test_layer_staged_scale_only);

    let mut commits = 0usize;
    overlay.unchanged_frame_with_commit_flag(false, |_| commits += 1);
    assert_eq!(commits, 0);

    // When both geometry and scale are staged on Fifo, timeout flushes geometry only, keeps
    // scale_and_size pending, and clears the deadline without spinning.
    overlay.test_layer_staged = true;
    let d1 = t0 + STAGED_FRAME_CALLBACK_TIMEOUT;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, t0), StagedFrameWait::Wait(d1));
    assert_eq!(overlay.poll_staged_frame_wait(false, true, d1), StagedFrameWait::CommitBufferless);
    overlay.commit_staged_live_layer_geometry_only();
    assert!(!overlay.has_staged_live_layer_geometry());
    assert!(overlay.has_staged_live_layer());
    assert!(overlay.test_layer_staged_scale_only);
    assert_eq!(overlay.staged_layer_deadline, None);
    assert_eq!(overlay.poll_staged_frame_wait(false, true, d1), StagedFrameWait::Inactive);
    assert_eq!(overlay.wake_deadline(), None);

    // Early bypass presentation clears the armed deadline so a later staged update gets a fresh one.
    overlay.test_present_mode = Some(rune_gpu::PresentMode::Mailbox);
    overlay.test_layer_staged = true;
    let d2 = d1 + STAGED_FRAME_CALLBACK_TIMEOUT;
    assert_eq!(overlay.poll_staged_frame_wait(false, true, d1), StagedFrameWait::Wait(d2));
    let early = d1 + Duration::from_millis(150);
    overlay.test_layer_staged = false;
    if !overlay.has_staged_live_layer_geometry() {
        overlay.clear_staged_frame_wait();
    }
    assert_eq!(overlay.staged_layer_deadline, None);
    overlay.test_layer_staged = true;
    assert_eq!(
        overlay.poll_staged_frame_wait(false, true, early),
        StagedFrameWait::Wait(early + STAGED_FRAME_CALLBACK_TIMEOUT),
    );
}
