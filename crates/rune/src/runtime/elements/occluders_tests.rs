//! Deterministic unit tests for `Runtime::drawn_above` and `Occluder`.

use super::rounded_rect_contains;
use crate::app_drag::reset_global_for_test;
use crate::{
    Align, Color, Cx, El, Env, Key, KeyEvent, Mods, Occluder, Runtime, ScrollSpec, Side,
    SystemMaterial, TextStyle, Transition, col, el, text,
};

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DragItem(u32);

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    rgba(r, g, b, 1.0)
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02
}

fn assert_rect(actual: [f32; 4], expected: [f32; 4], label: &str) {
    assert!(
        approx(actual[0], expected[0])
            && approx(actual[1], expected[1])
            && approx(actual[2], expected[2])
            && approx(actual[3], expected[3]),
        "{label}: expected {expected:?}, got {actual:?}",
    );
}

fn assert_radii(actual: [f32; 4], expected: [f32; 4], label: &str) {
    assert!(
        approx(actual[0], expected[0])
            && approx(actual[1], expected[1])
            && approx(actual[2], expected[2])
            && approx(actual[3], expected[3]),
        "{label}: expected radii {expected:?}, got {actual:?}",
    );
}

fn build_once(view: fn(&(), &mut Cx<()>) -> El, size: (f32, f32)) -> Runtime<()> {
    let mut rt = Runtime::new((), view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn missing_empty_unbuilt_zero_size_and_clipped_targets_return_empty() {
    let rt_unbuilt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(200.0, 200.0))
                .child(el().absolute(0.0, 0.0).size(100.0, 100.0).fill(rgb(1.0, 0.0, 0.0)))
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    assert!(rt_unbuilt.drawn_above("page").is_empty());

    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("zero").absolute(10.0, 10.0).size(0.0, 50.0))
                .child(el().key("offscreen").absolute(500.0, 10.0).size(100.0, 100.0))
                .child(
                    el().absolute(0.0, 0.0)
                        .size(50.0, 50.0)
                        .clip_soft(0.0)
                        .child(el().key("clipped").absolute(100.0, 0.0).size(40.0, 40.0)),
                )
                .child(el().absolute(0.0, 0.0).size(600.0, 300.0).fill(rgb(0.2, 0.3, 0.4)))
        },
        (400.0, 300.0),
    );
    assert!(rt.drawn_above("").is_empty());
    assert!(rt.drawn_above("nope").is_empty());
    assert!(rt.drawn_above("zero").is_empty());
    assert!(rt.drawn_above("offscreen").is_empty());
    assert!(rt.drawn_above("clipped").is_empty());
}

#[test]
fn skips_earlier_siblings_non_overlapping_edge_touching_and_own_descendants() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                // Painted BEFORE page -> not above.
                .child(el().absolute(50.0, 50.0).size(200.0, 200.0).fill(rgb(0.1, 0.1, 0.1)))
                // Target placeholder with a loading fallback child inside its own subtree.
                .child(
                    el().key("page")
                        .absolute(100.0, 100.0)
                        .size(200.0, 150.0)
                        .child(el().key("fallback").absolute(10.0, 10.0).size(100.0, 40.0).fill(rgb(0.9, 0.9, 0.9))),
                )
                // Edge-touching siblings (left, right, top, bottom) -> zero overlap area.
                .child(el().absolute(0.0, 100.0).size(100.0, 150.0).fill(rgb(0.5, 0.0, 0.0)))
                .child(el().absolute(300.0, 100.0).size(100.0, 150.0).fill(rgb(0.5, 0.0, 0.0)))
                .child(el().absolute(100.0, 0.0).size(200.0, 100.0).fill(rgb(0.5, 0.0, 0.0)))
                .child(el().absolute(100.0, 250.0).size(200.0, 50.0).fill(rgb(0.5, 0.0, 0.0)))
                // Non-overlapping sibling.
                .child(el().absolute(350.0, 260.0).size(40.0, 30.0).fill(rgb(0.0, 0.5, 0.0)))
        },
        (400.0, 300.0),
    );
    assert!(rt.drawn_above("page").is_empty());
}

#[test]
fn skips_transparent_containers_text_borders_outlines_and_shadows() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                .child(el().absolute(10.0, 10.0).size(200.0, 200.0))
                .child(text("overlay glyph").font(TextStyle::new(16.0, 400.0)).absolute(20.0, 20.0))
                .child(el().absolute(30.0, 30.0).size(80.0, 40.0).border(2.0, rgb(1.0, 0.0, 0.0)))
                .child(el().absolute(40.0, 40.0).size(80.0, 40.0).outline(2.0, 2.0, rgb(0.0, 1.0, 0.0)))
                .child(el().absolute(50.0, 50.0).size(80.0, 40.0).shadow(4.0, 12.0, rgba(0.0, 0.0, 0.0, 0.5)))
                .child(el().absolute(60.0, 60.0).size(80.0, 40.0).fill(rgb(1.0, 1.0, 1.0)).opacity(0.0))
        },
        (400.0, 300.0),
    );
    assert!(rt.drawn_above("page").is_empty());
}

#[test]
fn reports_scrim_and_dialog_in_paint_order_and_culls_descendants_inside_opaque_dialog() {
    let scrim_col = rgba(0.0, 0.0, 0.0, 0.45);
    let dialog_col = rgb(0.95, 0.96, 0.98);
    let badge_col = rgb(0.2, 0.5, 1.0);
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(500.0, 400.0))
                // Translucent scrim over the whole page.
                .child(el().key("scrim").absolute(0.0, 0.0).size(500.0, 400.0).fill(rgba(0.0, 0.0, 0.0, 0.45)))
                // Opaque rounded dialog with children inside and one dropdown poking outside.
                .child(
                    el().key("dialog")
                        .absolute(100.0, 80.0)
                        .size(300.0, 200.0)
                        .radius(12.0)
                        .fill(rgb(0.95, 0.96, 0.98))
                        // Wholly inside opaque dialog -> culled.
                        .child(el().absolute(16.0, 16.0).size(120.0, 32.0).fill(rgb(0.1, 0.1, 0.1)))
                        .child(el().absolute(16.0, 60.0).size(260.0, 32.0).fill(rgba(0.0, 0.0, 0.0, 0.08)))
                        // Pokes out the bottom of the dialog -> NOT culled.
                        .child(el().key("dropdown").absolute(20.0, 170.0).size(140.0, 90.0).radius(6.0).fill(rgb(0.2, 0.5, 1.0))),
                )
        },
        (500.0, 400.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 3, "expected [scrim, dialog, dropdown], got {occs:?}");

    assert_rect(occs[0].rect, [0.0, 0.0, 500.0, 400.0], "scrim");
    assert_radii(occs[0].radii, [0.0; 4], "scrim radii");
    assert!(approx(occs[0].alpha, 0.45));
    assert!(!occs[0].is_opaque());
    assert_eq!(occs[0].color, Some(scrim_col));

    assert_rect(occs[1].rect, [100.0, 80.0, 300.0, 200.0], "dialog");
    assert_radii(occs[1].radii, [12.0; 4], "dialog radii");
    assert!(occs[1].is_opaque());
    assert_eq!(occs[1].color, Some(dialog_col));

    assert_rect(occs[2].rect, [120.0, 250.0, 140.0, 90.0], "dropdown");
    assert_radii(occs[2].radii, [6.0; 4], "dropdown radii");
    assert!(occs[2].is_opaque());
    assert_eq!(occs[2].color, Some(badge_col));
}

#[test]
fn respects_raise_paint_order_and_anchored_overlay_reordering() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                // Earlier in tree, but raised above everything -> paints in lifted pass 1.
                .child(el().key("raised").absolute(20.0, 20.0).size(60.0, 40.0).fill(rgb(1.0, 0.0, 0.0)).raise())
                // Earlier in tree, higher sibling paint_order -> paints after page (pass 0).
                .child(el().key("z_high").absolute(100.0, 20.0).size(60.0, 40.0).fill(rgb(0.0, 1.0, 0.0)).paint_order(10))
                // Earlier in tree, anchored to a trigger placed after page -> lifted after raised.
                .child(
                    el().key("popover")
                        .size(80.0, 40.0)
                        .fill(rgb(0.0, 0.0, 1.0))
                        .anchored("trigger", Side::Bottom, Align::Start, 4.0),
                )
                // Target page at default paint_order 0.
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                // Later in tree, but lower paint_order -> paints BEFORE page (ignored!).
                .child(el().key("z_low").absolute(180.0, 20.0).size(60.0, 40.0).fill(rgb(0.5, 0.5, 0.5)).paint_order(-5))
                // Invisible anchor trigger placed after page.
                .child(el().key("trigger").absolute(200.0, 40.0).size(40.0, 20.0))
        },
        (400.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    let colors: Vec<Option<Color>> = occs.iter().map(|o| o.color).collect();
    assert_eq!(
        colors,
        vec![
            Some(rgb(0.0, 1.0, 0.0)), // z_high (main pass after page)
            Some(rgb(1.0, 0.0, 0.0)), // raised (lifted pass 1)
            Some(rgb(0.0, 0.0, 1.0)), // popover (lifted after trigger)
        ],
        "expected [z_high, raised, popover] in true paint order, got {occs:?}",
    );
}

#[test]
fn raised_target_ignores_unraised_later_siblings() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(200.0, 200.0).raise())
                .child(el().absolute(10.0, 10.0).size(80.0, 80.0).fill(rgb(1.0, 0.0, 0.0)))
                .child(el().absolute(30.0, 30.0).size(50.0, 50.0).fill(rgb(0.0, 1.0, 0.0)).raise())
        },
        (300.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1);
    assert_eq!(occs[0].color, Some(rgb(0.0, 1.0, 0.0)));
}

#[test]
fn sticky_header_paints_above_later_scrolled_sibling_target() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .size(300.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(el().key("hdr").size(300.0, 40.0).fill(rgb(0.2, 0.2, 0.2)).sticky_top(0.0))
                .child(el().key("page").size(300.0, 400.0))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Before scrolling, header sits at y=0..40 and page at y=40..440 (touching, not overlapping).
    assert!(rt.drawn_above("page").is_empty());

    // Scroll down so page slides underneath the stuck header.
    rt.wheel(150.0, 100.0, -80.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1, "stuck header must occlude scrolled page: {occs:?}");
    assert_rect(occs[0].rect, [0.0, 0.0, 300.0, 40.0], "sticky header");
}

#[test]
fn preserves_own_visible_rect_across_target_edge_and_zeroes_radii_on_own_clip() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(100.0, 50.0).size(200.0, 200.0))
                // Straddles page's left edge (x=60..160) -> keeps full uncropped rect & corners.
                .child(
                    el().absolute(60.0, 80.0)
                        .size(100.0, 60.0)
                        .corners([16.0, 12.0, 8.0, 4.0])
                        .fill(rgb(0.3, 0.4, 0.5)),
                )
                // Clipped on its own left & bottom by an ancestor clip box [180, 60, 260, 140].
                .child(
                    el().absolute(180.0, 60.0)
                        .size(80.0, 80.0)
                        .clip_soft(0.0)
                        .child(
                            el().absolute(-20.0, 10.0)
                                .size(90.0, 100.0)
                                .corners([14.0, 12.0, 10.0, 8.0])
                                .fill(rgb(0.8, 0.2, 0.2)),
                        ),
                )
        },
        (400.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 2, "got {occs:?}");

    assert_rect(occs[0].rect, [60.0, 80.0, 100.0, 60.0], "straddling popover");
    assert_radii(occs[0].radii, [16.0, 12.0, 8.0, 4.0], "straddling corners");

    // Own rect was [160, 70, 90, 100], clipped to [180, 60, 260, 140] => [180, 70, 70, 70].
    // Left and bottom edges were trimmed => TL, BR, BL zeroed; only TR (12.0) survives.
    assert_rect(occs[1].rect, [180.0, 70.0, 70.0, 70.0], "clipped popover");
    assert_radii(occs[1].radii, [0.0, 12.0, 0.0, 0.0], "clipped corners");
}

#[test]
fn composes_opacity_layer_opacity_and_scaled_corners() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                .child(
                    el().absolute(100.0, 100.0)
                        .size(100.0, 60.0)
                        .opacity(0.5)
                        .layer_opacity(0.8)
                        .scale(2.0)
                        .child(
                            el().size(100.0, 60.0)
                                .corners([10.0, 6.0, 0.0, 0.0])
                                .fill(rgba(0.2, 0.4, 0.6, 0.5)),
                        ),
                )
        },
        (400.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1);
    let o = occs[0];
    // 0.5 * 0.8 * 0.5 = 0.2
    assert!(approx(o.alpha, 0.2), "expected alpha 0.2, got {}", o.alpha);
    assert!(!o.is_opaque());
    assert!(o.color.is_some_and(|c| approx(c.r, 0.2) && approx(c.g, 0.4) && approx(c.b, 0.6) && approx(c.a, 0.2)));
    assert_radii(o.radii, [20.0, 12.0, 0.0, 0.0], "scaled radii");
}

#[test]
fn resolves_non_uniform_surfaces_gradients_backdrop_blur_material_and_effect() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(600.0, 300.0))
                // 0: opaque vertical gradient (culls inner child)
                .child(
                    el().absolute(10.0, 10.0)
                        .size(80.0, 80.0)
                        .gradient(rgb(1.0, 0.0, 0.0), rgb(0.0, 0.0, 1.0))
                        .child(el().absolute(10.0, 10.0).size(20.0, 20.0).fill(rgb(1.0, 1.0, 1.0))),
                )
                // 1: fading vertical gradient (does NOT cull inner child!)
                .child(
                    el().absolute(110.0, 10.0)
                        .size(80.0, 80.0)
                        .gradient(rgb(0.0, 0.0, 0.0), rgba(0.0, 0.0, 0.0, 0.0))
                        .child(el().absolute(10.0, 10.0).size(20.0, 20.0).fill(rgb(1.0, 1.0, 0.0))),
                )
                // 3: radial gradient (translucent)
                .child(
                    el().absolute(210.0, 10.0)
                        .size(80.0, 80.0)
                        .radial_gradient(
                            [0.5, 0.5],
                            40.0,
                            [(0.0, rgba(1.0, 1.0, 1.0, 0.8)), (1.0, rgba(1.0, 1.0, 1.0, 0.0))],
                        ),
                )
                // 4: unbacked backdrop_blur (dropped under reduced transparency)
                .child(el().absolute(310.0, 10.0).size(80.0, 80.0).backdrop_blur(12.0))
                // 5: tinted backdrop_blur (keeps tint colour)
                .child(el().absolute(410.0, 10.0).size(80.0, 80.0).backdrop_blur(12.0).fill(rgba(0.1, 0.2, 0.3, 0.6)))
                // 6: system_material (uses fallback_fill when native_materials is off)
                .child(el().absolute(10.0, 120.0).size(80.0, 80.0).system_material(SystemMaterial::Popover))
                // 7: effect slot
                .child(el().absolute(110.0, 120.0).size(80.0, 80.0).effect(1))
        },
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 8, "got {occs:?}");
    assert!(occs[0].is_opaque() && occs[0].color.is_none(), "opaque gradient");
    assert!(!occs[1].is_opaque() && occs[1].color.is_none() && approx(occs[1].alpha, 0.5), "fading gradient");
    assert_eq!(occs[2].color, Some(rgb(1.0, 1.0, 0.0)), "child inside fading gradient kept");
    assert!(!occs[3].is_opaque() && occs[3].color.is_none() && approx(occs[3].alpha, 0.4), "radial gradient");
    assert!(occs[4].color.is_none() && approx(occs[4].alpha, 1.0), "unbacked backdrop_blur");
    assert_eq!(occs[5].color, Some(rgba(0.1, 0.2, 0.3, 0.6)), "tinted backdrop_blur");
    assert!(occs[6].color.is_some(), "system_material fallback fill");
    assert!(occs[7].color.is_none() && approx(occs[7].alpha, 1.0), "effect slot");

    // With system reduced transparency, unbacked backdrop_blur disappears.
    rt.set_system_reduced_transparency(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.drawn_above("page").len(), 7);

    // With native_materials enabled, system_material reports color: None (platform vibrancy).
    rt.core_mut().paint.set_native_materials(true);
    rt.frame(1.0 / 60.0);
    let mat = rt
        .drawn_above("page")
        .into_iter()
        .find(|o| approx(o.rect[0], 10.0) && approx(o.rect[1], 120.0))
        .unwrap();
    assert!(mat.color.is_none() && approx(mat.alpha, 1.0));
}

#[test]
fn rotated_and_cutout_occluders_do_not_falsely_cull_later_surfaces() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                // Rotated square -> zeroed radii and does NOT cull small box in its AABB corner.
                .child(
                    el().absolute(60.0, 60.0)
                        .size(80.0, 80.0)
                        .radius(10.0)
                        .rotate(std::f32::consts::FRAC_PI_4)
                        .fill(rgb(0.8, 0.1, 0.1)),
                )
                .child(el().absolute(52.0, 52.0).size(10.0, 10.0).fill(rgb(0.1, 0.8, 0.1)))
                // Opaque box with a circular cutout hole -> does NOT cull surface behind/in hole.
                .child(
                    el().absolute(220.0, 60.0)
                        .size(100.0, 100.0)
                        .cutout_circle([50.0, 50.0], 20.0, 22.0)
                        .fill(rgb(0.2, 0.2, 0.8)),
                )
                .child(el().absolute(260.0, 100.0).size(20.0, 20.0).fill(rgb(0.9, 0.9, 0.1)))
        },
        (400.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 4, "got {occs:?}");
    assert_radii(occs[0].radii, [0.0; 4], "rotated occluder radii zeroed");
    assert_eq!(occs[1].color, Some(rgb(0.1, 0.8, 0.1)));
    assert_eq!(occs[3].color, Some(rgb(0.9, 0.9, 0.1)));
}

#[test]
fn continuous_corners_and_rounded_corner_poke_out_are_handled_conservatively() {
    let rt = build_once(
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                // Circular rounded rect r=20: square child at (0,0) pokes outside arc -> kept.
                .child(
                    el().absolute(20.0, 20.0)
                        .size(120.0, 120.0)
                        .radius(20.0)
                        .fill(rgb(0.9, 0.9, 0.9))
                        .child(el().absolute(0.0, 0.0).size(12.0, 12.0).fill(rgb(1.0, 0.0, 0.0)))
                        .child(el().absolute(24.0, 24.0).size(40.0, 40.0).fill(rgb(0.0, 1.0, 0.0))),
                )
                // Continuous-corner menu card r=10: well-inset row culled, radii stay uninflated.
                .child(
                    el().absolute(200.0, 20.0)
                        .size(120.0, 120.0)
                        .radius(10.0)
                        .continuous_corners()
                        .fill(rgb(0.8, 0.8, 0.8))
                        .child(el().absolute(20.0, 20.0).size(80.0, 30.0).fill(rgb(0.2, 0.2, 0.2))),
                )
        },
        (400.0, 300.0),
    );
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 3, "got {occs:?}");
    assert_eq!(occs[1].color, Some(rgb(1.0, 0.0, 0.0)), "corner poke-out kept");
    assert_radii(occs[2].radii, [10.0; 4], "continuous card reports real radii");
}

#[test]
fn includes_cached_subtree_across_elided_frames_and_hover_overlay_color() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(400.0, 300.0))
                .child(
                    el().key("cached_menu")
                        .absolute(40.0, 40.0)
                        .size(120.0, 80.0)
                        .radius(8.0)
                        .fill(rgb(0.1, 0.2, 0.3))
                        .cache(),
                )
                .child(
                    el().key("hover_chip")
                        .absolute(200.0, 40.0)
                        .size(80.0, 40.0)
                        .hover(rgba(1.0, 0.0, 0.0, 0.5)),
                )
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Second frame allows El::cache elision path; hover_chip not hovered yet -> invisible.
    rt.frame(1.0 / 60.0);
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1);
    assert_rect(occs[0].rect, [40.0, 40.0, 120.0, 80.0], "cached_menu");

    // Hovering hover_chip makes its translucent hover overlay appear as an occluder.
    rt.pointer_move(240.0, 60.0);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 2, "got {occs:?}");
    assert!(approx(occs[1].alpha, 0.5));
    assert!(occs[1].color.is_some_and(|c| approx(c.r, 1.0) && approx(c.a, 0.5)));
}

#[test]
fn includes_builtin_help_tooltip_overlapping_target() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("btn").absolute(40.0, 10.0).size(60.0, 24.0).help("Save changes"))
                .child(el().key("page").absolute(0.0, 36.0).size(300.0, 200.0))
        },
        (300.0, 250.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.drawn_above("page").is_empty());

    rt.pointer_move(70.0, 22.0);
    rt.frame(1.0 / 60.0);
    let delay = rt.core().help_delay;
    rt.frame(delay + 0.5);
    // Advance past tooltip fade-in so alpha > 0.
    rt.frame(0.5);
    assert!(rt.core().pointer.help_tooltip().is_some(), "tooltip must be open");
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1, "open tooltip overlapping page must be reported: {occs:?}");
    assert!(occs[0].alpha > 0.0 && occs[0].color.is_some());

    // Moving away and letting any fade-out finish clears the tooltip occluder.
    rt.pointer_move(280.0, 220.0);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0);
    assert!(rt.drawn_above("page").is_empty());
}

#[test]
fn includes_active_in_app_drag_preview_and_clears_on_escape() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(
                    el().key("src")
                        .absolute(10.0, 10.0)
                        .size(80.0, 28.0)
                        .fill(rgb(0.2, 0.2, 0.2))
                        .drag_payload(DragItem(1))
                        .drag_preview_label("Dragging")
                        .drag_preview_opacity(0.8)
                        .drag_ghost_offset(8.0, 8.0)
                        .drag_threshold(4.0),
                )
                .child(el().key("page").absolute(0.0, 60.0).size(400.0, 240.0))
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.drawn_above("page").is_empty());

    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(100.0, 120.0);
    rt.frame(1.0 / 60.0);
    let preview_rect = rt.app_drag_preview_rect().expect("drag preview drawn");
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1, "label pill drag preview collapses to 1 occluder: {occs:?}");
    assert_rect(occs[0].rect, preview_rect, "drag preview rect");
    assert!(occs[0].alpha <= 0.81 && occs[0].alpha > 0.1, "scaled by preview opacity: {}", occs[0].alpha);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.drawn_above("page").is_empty());
}

#[test]
fn exiting_overlay_remains_visible_while_fading_out() {
    let mut rt = Runtime::new(
        true,
        |open: &bool, _| {
            let mut root = el()
                .w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(300.0, 200.0));
            if *open {
                root = root.child(
                    el().key("toast")
                        .absolute(50.0, 50.0)
                        .size(120.0, 40.0)
                        .fill(rgb(0.1, 0.1, 0.1))
                        .transition(Transition::opacity()),
                );
            }
            root
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.drawn_above("page").len(), 1);

    rt.state = false;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let mid = rt.drawn_above("page");
    assert_eq!(mid.len(), 1, "fading-out overlay must stay reported mid-exit");
    assert!(mid[0].alpha > 0.0 && mid[0].alpha <= 1.0);

    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(rt.drawn_above("page").is_empty(), "gone once exit finishes");
}

#[test]
fn reports_view_points_matching_presented_under_zoom() {
    let mut rt = Runtime::new(
        (),
        |_, cx| {
            cx.zoom(1.5);
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(200.0, 150.0))
                .child(el().key("menu").absolute(40.0, 20.0).size(80.0, 60.0).radius(8.0).fill(rgb(1.0, 1.0, 1.0)))
        },
        (600.0, 450.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let (menu_rect, _) = rt.presented("menu").unwrap();
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 1);
    assert_rect(occs[0].rect, menu_rect, "matches rt.presented in view points");
    assert_rect(rt.to_window(occs[0].rect), [60.0, 30.0, 120.0, 90.0], "to_window converts to CSS points");
    assert_radii(occs[0].radii.map(|r| r * rt.zoom()), [12.0; 4], "radii * zoom matches CSS points");
}

#[test]
fn rounded_rect_contains_corner_math() {
    let outer = [0.0, 0.0, 100.0, 100.0];
    let r10 = [10.0; 4];
    assert!(rounded_rect_contains(outer, r10, outer, r10));
    // Larger inner radius only carves away more corner -> contained.
    assert!(rounded_rect_contains(outer, r10, outer, [16.0; 4]));
    // Smaller inner radius pokes outside -> NOT contained.
    assert!(!rounded_rect_contains(outer, r10, outer, [8.0; 4]));
    // Concentric inset by 2 with radius 8 -> contained.
    assert!(rounded_rect_contains(outer, r10, [2.0, 2.0, 98.0, 98.0], [8.0; 4]));
    // Square inset by (4, 4): dist from (10,10) is sqrt(72) ~= 8.49 <= 10 -> contained.
    assert!(rounded_rect_contains(outer, r10, [4.0, 4.0, 96.0, 96.0], [0.0; 4]));
    // Square inset by (2, 2): dist from (10,10) is sqrt(128) ~= 11.31 > 10 -> NOT contained.
    assert!(!rounded_rect_contains(outer, r10, [2.0, 2.0, 98.0, 98.0], [0.0; 4]));
    // Square tangent at y=10 -> contained.
    assert!(rounded_rect_contains(outer, r10, [0.0, 10.0, 100.0, 90.0], [0.0; 4]));
    // Square at (0, 5) pokes out TL/TR -> NOT contained.
    assert!(!rounded_rect_contains(outer, r10, [0.0, 5.0, 100.0, 95.0], [0.0; 4]));
    // Touching outside right edge -> NOT contained.
    assert!(!rounded_rect_contains(outer, [0.0; 4], [0.0, 0.0, 101.0, 100.0], [0.0; 4]));
    // Confirm Occluder::is_opaque threshold.
    let opaque = Occluder::from_parts([0.0; 4], [0.0; 4], 1.0, None);
    let semi = Occluder::from_parts([0.0; 4], [0.0; 4], 0.99, None);
    assert!(opaque.is_opaque() && !semi.is_opaque());
}

#[test]
fn pixels_occluder_reflects_frame_opacity_and_el_occludes_opt_out() {
    use std::sync::Arc;

    use crate::runtime::same_visual;
    use crate::{ImageCache, Pixels, SurfaceFit};

    let plain = el();
    let explicit_on = el().occludes(true);
    assert!(plain.vis.occludes() && explicit_on.vis.occludes());
    assert!(
        explicit_on.vis.cold.get().is_none(),
        "default occludes(true) must not allocate VisualCold",
    );
    let off = el().occludes(false);
    let restored = el().occludes(false).occludes(true);
    assert!(!off.vis.occludes() && restored.vis.occludes());
    assert!(!same_visual(&plain.vis, &off.vis));
    assert!(same_visual(&plain.vis, &explicit_on.vis));
    assert!(same_visual(&plain.vis, &restored.vis));

    let cache = ImageCache::new(Arc::new(|| {}));
    let opaque_img = cache.rgba(4, 4, vec![255u8; 4 * 4 * 4]);
    opaque_img.wait().expect("opaque test image");
    assert!(opaque_img.pixels().is_opaque());

    let mut hole_rgba = vec![255u8; 4 * 4 * 4];
    hole_rgba[3] = 0;
    let alpha_img = cache.rgba(4, 4, hole_rgba);
    alpha_img.wait().expect("transparent-pixel test image");
    assert!(!alpha_img.pixels().is_opaque());

    let raw_px = Pixels::from_rgba(4, 4, vec![255u8; 4 * 4 * 4]);
    assert!(!raw_px.is_opaque());

    struct ImgState {
        opaque: Pixels,
        alpha: Pixels,
        raw: Pixels,
    }

    let mut rt = Runtime::new(
        ImgState {
            opaque: opaque_img.pixels().clone(),
            alpha: alpha_img.pixels().clone(),
            raw: raw_px,
        },
        |s, _| {
            el().w_full()
                .h_full()
                .child(el().key("page").absolute(0.0, 0.0).size(700.0, 200.0))
                // 0: decoded opaque pixels (is_opaque == true, culls inner child)
                .child(
                    el().absolute(10.0, 10.0)
                        .size(80.0, 80.0)
                        .pixels(&s.opaque)
                        .child(
                            el().absolute(10.0, 10.0)
                                .size(20.0, 20.0)
                                .fill(rgb(1.0, 1.0, 1.0)),
                        ),
                )
                // 1: decoded non-opaque pixels (is_opaque == false, keeps inner child 2)
                .child(
                    el().absolute(110.0, 10.0)
                        .size(80.0, 80.0)
                        .pixels(&s.alpha)
                        .child(
                            el().absolute(10.0, 10.0)
                                .size(20.0, 20.0)
                                .fill(rgb(1.0, 1.0, 0.0)),
                        ),
                )
                // 3: non-opaque pixels backed by an opaque fill (stays opaque)
                .child(
                    el().absolute(210.0, 10.0)
                        .size(80.0, 80.0)
                        .fill(rgb(0.2, 0.2, 0.2))
                        .pixels(&s.alpha),
                )
                // 4: opaque pixels tinted at 0.5 alpha (becomes non-opaque)
                .child(
                    el().absolute(310.0, 10.0)
                        .size(80.0, 80.0)
                        .pixels(&s.opaque)
                        .pixels_tint(rgba(1.0, 1.0, 1.0, 0.5)),
                )
                // 5: unscanned raw RGBA (FrameData::opaque() == false)
                .child(el().absolute(410.0, 10.0).size(80.0, 80.0).pixels(&s.raw))
                // 6: opaque pixels with SurfaceFit::Fit (is_opaque, keeps inner child 7)
                .child(
                    el().absolute(510.0, 10.0)
                        .size(80.0, 80.0)
                        .pixels_fit(&s.opaque, SurfaceFit::Fit)
                        .child(
                            el().absolute(10.0, 10.0)
                                .size(20.0, 20.0)
                                .fill(rgb(0.0, 1.0, 0.0)),
                        ),
                )
                // opted-out opaque bezel (omitted; inner child 8 remains reported)
                .child(
                    el().absolute(610.0, 10.0)
                        .size(80.0, 80.0)
                        .pixels(&s.opaque)
                        .occludes(false)
                        .child(
                            el().absolute(10.0, 10.0)
                                .size(20.0, 20.0)
                                .fill(rgb(0.0, 0.5, 1.0)),
                        ),
                )
        },
        (700.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let occs = rt.drawn_above("page");
    assert_eq!(occs.len(), 9, "got {occs:?}");
    assert!(
        occs[0].is_opaque() && occs[0].color.is_none(),
        "opaque decoded pixels"
    );
    assert!(
        !occs[1].is_opaque() && occs[1].color.is_none() && approx(occs[1].alpha, 0.5),
        "non-opaque decoded pixels",
    );
    assert_eq!(
        occs[2].color,
        Some(rgb(1.0, 1.0, 0.0)),
        "child inside non-opaque pixels kept"
    );
    assert!(
        occs[3].is_opaque() && occs[3].color.is_none(),
        "opaque fill behind alpha pixels"
    );
    assert!(
        !occs[4].is_opaque() && occs[4].color.is_none() && approx(occs[4].alpha, 0.5),
        "tinted opaque pixels",
    );
    assert!(
        !occs[5].is_opaque() && occs[5].color.is_none() && approx(occs[5].alpha, 0.5),
        "raw unscanned RGBA pixels",
    );
    assert!(
        occs[6].is_opaque() && occs[6].color.is_none(),
        "opaque pixels with Fit"
    );
    assert_eq!(
        occs[7].color,
        Some(rgb(0.0, 1.0, 0.0)),
        "child inside Fit pixels not culled"
    );
    assert_eq!(
        occs[8].color,
        Some(rgb(0.0, 0.5, 1.0)),
        "child inside occludes(false) kept"
    );
}
