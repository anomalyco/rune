//! Tests for single-axis clipping (`El::clip_x`, `El::clip_fade_x`, `El::clip_fade_x_edges`,
//! `El::clip_fade_x_linear`, `El::clip_y`) across paint instances, `cpu_boot` pixel coverage,
//! hit-testing, RTL mirroring, nested clips, rounded clips, selection visibility, scroll-shift
//! reuse, and web CSS export.

use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::el::{ClipAxes, TextSpec, TxHandler, Visual};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{Instance, NO_CLIP, unpack_fade};
use crate::{Color, Direction, El, Env, ScrollSpec, TextStyle, col, el, row, text};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn alpha_at(px: &[u8], w: u32, x: u32, y: u32) -> u8 {
    px[((y * w + x) * 4 + 3) as usize]
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn struct_sizes_cold_allocation_and_same_visual_for_clip_axes() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
        assert_eq!(std::mem::size_of::<Visual>(), 32);
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
    }
    assert_eq!(std::mem::size_of::<Instance>(), 128);

    // Unclipped elements never allocate `VisualCold`.
    let plain = el();
    assert!(plain.vis.cold.is_empty());
    assert_eq!(plain.vis.clip, None);
    assert_eq!(plain.vis.clip_axes, ClipAxes::Both);

    let cx = el().clip_x();
    assert_eq!(cx.vis.clip, Some([0.0; 4]));
    assert_eq!(cx.vis.clip_axes, ClipAxes::X);

    let cy = el().clip_y();
    assert_eq!(cy.vis.clip, Some([0.0; 4]));
    assert_eq!(cy.vis.clip_axes, ClipAxes::Y);

    // Overwriting single-axis clip with 2D clip resets `clip_axes` back to `Both`, and vice versa.
    let reset_both = el().clip_x().clip_soft(0.0);
    assert_eq!(reset_both.vis.clip, Some([0.0; 4]));
    assert_eq!(reset_both.vis.clip_axes, ClipAxes::Both);

    let reset_x = el().clip_soft(4.0).clip_x();
    assert_eq!(reset_x.vis.clip, Some([0.0; 4]));
    assert_eq!(reset_x.vis.clip_axes, ClipAxes::X);

    // Symmetrical `clip_fade_x` matches `clip_fade_x_edges(w, w)`.
    let sym = el().clip_fade_x(12.0);
    let edges = el().clip_fade_x_edges(12.0, 12.0);
    assert!(same_visual(&sym.vis, &edges.vis));

    // Non-positive, `-0.0`, and `NaN` widths sanitize to canonical `+0.0`; huge values clamp.
    let sanitized_eased = el().clip_fade_x_edges(f32::NAN, -5.0);
    let eased_vals = sanitized_eased.vis.clip.expect("clip set");
    assert_eq!(eased_vals.map(f32::to_bits), [0u32; 4]);

    let sanitized_linear = el().clip_fade_x_linear(-0.0, 99_999.0);
    let lin_vals = sanitized_linear.vis.clip.expect("clip set");
    assert_eq!(lin_vals[0].to_bits(), 0);
    assert_eq!(lin_vals[1].to_bits(), 0);
    assert_eq!(lin_vals[2], -65504.0);
    assert_eq!(lin_vals[3].to_bits(), 0);

    // `same_visual` distinguishes clip mode, axis, and ramp kind.
    let soft = el().clip_soft(0.0);
    let fade_eased = el().clip_fade_x_edges(0.0, 16.0);
    let fade_linear = el().clip_fade_x_linear(0.0, 16.0);
    assert!(!same_visual(&plain.vis, &cx.vis));
    assert!(!same_visual(&soft.vis, &cx.vis));
    assert!(!same_visual(&soft.vis, &cy.vis));
    assert!(!same_visual(&cx.vis, &cy.vis));
    assert!(!same_visual(&fade_eased.vis, &fade_linear.vis));
    assert!(same_visual(&cx.vis, &el().clip_x().vis));

    // Scroll-area wrappers (`clip_to_content`) forward both `clip` and `clip_axes` to the viewport.
    let (_, _, outer, viewport) = col()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .wrap_scroll_area(("clip_x_tests", 1, 1));
    let wrapped = outer.child(viewport).clip_fade_x_linear(0.0, 12.0);
    assert_eq!(wrapped.vis.clip, None);
    assert_eq!(wrapped.children[0].vis.clip, Some([0.0, 0.0, -12.0, 0.0]));
    assert_eq!(wrapped.children[0].vis.clip_axes, ClipAxes::X);
}

#[test]
fn clip_x_clips_horizontally_and_preserves_vertical_overflow_in_cpu_boot() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(180.0, 100.0).child(
                el().absolute(40.0, 40.0).size(80.0, 16.0).clip_x().child(
                    el().absolute(-20.0, -10.0)
                        .size(120.0, 36.0)
                        .fill(Color::WHITE),
                ),
            )
        },
        (180.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("white rect instance");
    assert_eq!(rect.clip, [40.0, NO_CLIP[1], 120.0, NO_CLIP[3]]);

    let px = render_cpu(&rt, 180, 100);
    // Clipped past left/right edges at all y coordinates.
    assert_eq!(alpha_at(&px, 180, 30, 48), 0);
    assert_eq!(alpha_at(&px, 180, 130, 48), 0);
    assert_eq!(alpha_at(&px, 180, 30, 34), 0);
    assert_eq!(alpha_at(&px, 180, 130, 62), 0);
    // Visible inside horizontal span above, inside, and below the 40..56 box.
    assert_eq!(alpha_at(&px, 180, 80, 34), 255);
    assert_eq!(alpha_at(&px, 180, 80, 48), 255);
    assert_eq!(alpha_at(&px, 180, 80, 62), 255);
}

#[test]
fn clip_fade_x_preserves_glyph_vertical_bounds_and_avoids_extra_layer() {
    let mut unenclosed = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0).child(
                row()
                    .absolute(16.0, 40.0)
                    .size(80.0, 10.0)
                    .clip_fade_x_linear(0.0, 16.0)
                    .child(
                        text("Égÿqpj overflowing single-line label")
                            .font(TextStyle::new(14.0, 400.0).lh(10.0))
                            .color(Color::WHITE),
                    ),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    unenclosed.frame(0.0);

    assert!(
        !unenclosed
            .instances
            .iter()
            .any(|i| i.kind() == Some(crate::render::Kind::Layer)),
        "single-leaf text inside clip_fade_x_linear must not allocate an offscreen layer"
    );
    let glyphs: Vec<&Instance> = unenclosed
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .collect();
    assert!(!glyphs.is_empty(), "expected painted glyph instances");
    for g in glyphs {
        assert_eq!((g.clip[0], g.clip[2]), (16.0, 96.0));
        assert_eq!((g.clip[1], g.clip[3]), (NO_CLIP[1], NO_CLIP[3]));
        assert!(g.clip[1] <= g.rect[1] && g.clip[3] >= g.rect[1] + g.rect[3]);
        let (w, _) = unpack_fade(g.fade);
        assert_eq!((w[0], w[1], w[3]), (0.0, 0.0, 0.0));
        assert!(
            (w[2] + 16.0).abs() < 0.1,
            "expected -16px linear right fade, got {w:?}"
        );
    }

    // Inside an explicit vertical ancestor clip at fractional DPI, glyphs inherit the ancestor's
    // vertical clip instead of the tight single-line row's height.
    let mut enclosed = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 120.0).child(
                el().absolute(0.0, 20.0)
                    .size(200.0, 60.0)
                    .clip_soft(0.0)
                    .child(
                        row()
                            .absolute(16.0, 20.0)
                            .size(80.0, 10.0)
                            .clip_fade_x_linear(0.0, 16.0)
                            .child(
                                text("Égÿqpj overflowing single-line label")
                                    .font(TextStyle::new(14.0, 400.0).lh(10.0))
                                    .color(Color::WHITE),
                            ),
                    ),
            )
        },
        (200.0, 120.0),
        Env::new(true, 1.25),
    );
    enclosed.frame(0.0);
    for g in enclosed
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
    {
        assert_eq!((g.clip[1], g.clip[3]), (25.0, 100.0));
        assert!((g.clip[0] - 20.0).abs() <= 0.5 && (g.clip[2] - 120.0).abs() <= 0.5);
    }
}

#[test]
fn clip_fade_x_fades_horizontally_and_preserves_parent_vertical_fade() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 120.0).child(
                el().absolute(0.0, 10.0)
                    .size(200.0, 100.0)
                    .clip_fade(0.0, 12.0, 0.0, 14.0)
                    .child(
                        el().absolute(20.0, 30.0)
                            .size(100.0, 20.0)
                            .clip_fade_x_linear(10.0, 20.0)
                            .child(
                                el().absolute(-20.0, -15.0)
                                    .size(160.0, 50.0)
                                    .fill(Color::WHITE),
                            ),
                    ),
            )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("rect instance");
    assert_eq!(rect.clip, [20.0, 10.0, 120.0, 110.0]);
    let (widths, _) = unpack_fade(rect.fade);
    assert!((widths[0] + 10.0).abs() < 0.1, "{widths:?}");
    assert!((widths[1] - 12.0).abs() < 0.1, "{widths:?}");
    assert!((widths[2] + 20.0).abs() < 0.1, "{widths:?}");
    assert!((widths[3] - 14.0).abs() < 0.1, "{widths:?}");

    let px = render_cpu(&rt, 200, 120);
    // Vertical overflow above (y=30) and below (y=70) the 40..60 row stays fully opaque in X band.
    assert_eq!(alpha_at(&px, 200, 60, 30), 255);
    assert_eq!(alpha_at(&px, 200, 60, 50), 255);
    assert_eq!(alpha_at(&px, 200, 60, 70), 255);
    // Linear right fade over x=[100, 120]: pixel 110 (center 110.5) has identical ramp at y=30 & 50.
    let a_right_above = alpha_at(&px, 200, 110, 30);
    let a_right_mid = alpha_at(&px, 200, 110, 50);
    assert_eq!(a_right_above, a_right_mid);
    assert!(
        (96..=160).contains(&a_right_mid),
        "a_right_mid={a_right_mid}"
    );
    // Linear left fade over x=[20, 30]: pixel 25 (center 25.5) fades smoothly.
    let a_left = alpha_at(&px, 200, 25, 50);
    assert!((96..=160).contains(&a_left), "a_left={a_left}");
    // Outside horizontal clip is completely transparent.
    assert_eq!(alpha_at(&px, 200, 15, 50), 0);
    assert_eq!(alpha_at(&px, 200, 125, 50), 0);

    // Symmetrical eased `clip_fade_x` packs positive widths while keeping Y open.
    let mut eased = Runtime::new(
        (),
        |_, _| {
            el().size(160.0, 60.0).child(
                el().absolute(10.0, 20.0)
                    .size(100.0, 16.0)
                    .clip_fade_x(16.0)
                    .child(el().size(100.0, 16.0).fill(Color::WHITE)),
            )
        },
        (160.0, 60.0),
        Env::new(true, 1.0),
    );
    eased.frame(0.0);
    let eased_rect = eased
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("eased rect");
    assert_eq!(eased_rect.clip, [10.0, NO_CLIP[1], 110.0, NO_CLIP[3]]);
    let (ew, _) = unpack_fade(eased_rect.fade);
    assert!((ew[0] - 16.0).abs() < 0.1 && (ew[2] - 16.0).abs() < 0.1);
    assert_eq!((ew[1], ew[3]), (0.0, 0.0));
}

#[test]
fn clip_fade_x_mirrors_horizontally_in_rtl_containers() {
    for linear in [false, true] {
        let mut rt = Runtime::new(
            linear,
            |&is_linear, _| {
                let box_el = row().dir(Direction::Rtl).size(120.0, 20.0);
                let box_el = if is_linear {
                    box_el.clip_fade_x_linear(0.0, 16.0)
                } else {
                    box_el.clip_fade_x_edges(0.0, 16.0)
                };
                box_el.child(el().size(120.0, 20.0).fill(Color::WHITE))
            },
            (120.0, 20.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let rect = rt
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect))
            .expect("rtl rect");
        assert_eq!((rect.clip[1], rect.clip[3]), (NO_CLIP[1], NO_CLIP[3]));
        let (w, _) = unpack_fade(rect.fade);
        let want = if linear { -16.0 } else { 16.0 };
        assert!((w[0] - want).abs() < 0.1, "linear={linear}: {w:?}");
        assert_eq!((w[1], w[2], w[3]), (0.0, 0.0, 0.0));
    }
}

#[test]
fn nested_clip_x_intersects_only_x_and_preserves_outer_fade_origin() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(240.0, 150.0).child(
                el().absolute(0.0, 10.0)
                    .size(240.0, 120.0)
                    .clip_soft(0.0)
                    .child(
                        el().absolute(20.0, 30.0)
                            .size(120.0, 20.0)
                            .clip_fade_x_linear(0.0, 20.0)
                            .child(
                                el().absolute(10.0, 6.0)
                                    .size(100.0, 8.0)
                                    .clip_x()
                                    .child(el().size(100.0, 8.0).fill(Color::WHITE)),
                            ),
                    ),
            )
        },
        (240.0, 150.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("nested rect");
    // X intersects to [30, 130]; Y stays on outer clip [10, 130] (not 40..60 or 46..54).
    assert_eq!(rect.clip, [30.0, 10.0, 130.0, 130.0]);
    let (widths, offsets) = unpack_fade(rect.fade);
    assert!((widths[2] + 20.0).abs() < 0.1, "{widths:?}");
    // Outer right fade origin is at x=140; cut at x=130 shifts the ramp by 10 / 20 = 0.5.
    assert!((offsets[2] - 0.5).abs() < 0.02, "offsets={offsets:?}");
}

#[test]
fn clip_y_clips_vertically_and_preserves_horizontal_overflow() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(160.0, 120.0).child(
                el().absolute(40.0, 40.0).size(40.0, 30.0).clip_y().child(
                    el().absolute(-20.0, -15.0)
                        .size(100.0, 60.0)
                        .fill(Color::WHITE),
                ),
            )
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("rect instance");
    assert_eq!(rect.clip, [NO_CLIP[0], 40.0, NO_CLIP[2], 70.0]);

    let px = render_cpu(&rt, 160, 120);
    assert_eq!(alpha_at(&px, 160, 25, 55), 255);
    assert_eq!(alpha_at(&px, 160, 105, 55), 255);
    assert_eq!(alpha_at(&px, 160, 60, 30), 0);
    assert_eq!(alpha_at(&px, 160, 60, 80), 0);
}

#[test]
fn scroll_viewport_with_clip_fade_x_still_clips_both_axes() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 160.0).child(
                col()
                    .key("vp")
                    .absolute(10.0, 20.0)
                    .size(100.0, 50.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .clip_fade_x_linear(0.0, 12.0)
                    .child(el().size(160.0, 120.0).fill(Color::WHITE)),
            )
        },
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("scroll child rect");
    assert_eq!(rect.clip, [10.0, 20.0, 110.0, 70.0]);
    let (w, _) = unpack_fade(rect.fade);
    assert!((w[2] + 12.0).abs() < 0.1, "{w:?}");
}

#[test]
fn hit_testing_matches_clip_x_painted_bounds() {
    let hits = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        Rc::clone(&hits),
        |hits, _| {
            let h = Rc::clone(hits);
            el().size(200.0, 120.0).child(
                el().absolute(0.0, 20.0)
                    .size(200.0, 60.0)
                    .clip_soft(0.0)
                    .child(
                        el().absolute(40.0, 20.0).size(60.0, 16.0).clip_x().child(
                            el().key("target")
                                .absolute(-20.0, -30.0)
                                .size(120.0, 80.0)
                                .on_press(TxHandler::any(move |tx| {
                                    h.set(h.get() + 1);
                                    tx.live_only();
                                })),
                        ),
                    ),
            )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Inside both X and `clip_x` box Y.
    click(&mut rt, 70.0, 48.0);
    assert_eq!(hits.get(), 1);
    // Inside X, above `clip_x` top (40), still inside enclosing outer clip top (20).
    click(&mut rt, 70.0, 30.0);
    assert_eq!(hits.get(), 2);
    // Inside X, below `clip_x` bottom (56), still inside enclosing outer clip bottom (80).
    click(&mut rt, 70.0, 70.0);
    assert_eq!(hits.get(), 3);
    // Above/below the enclosing outer clip (20..80) must miss.
    click(&mut rt, 70.0, 15.0);
    click(&mut rt, 70.0, 85.0);
    assert_eq!(hits.get(), 3);
    // Left/right of `clip_x` (40..100) must miss even inside Y.
    click(&mut rt, 30.0, 48.0);
    click(&mut rt, 110.0, 48.0);
    assert_eq!(hits.get(), 3);
}

#[test]
fn rounded_clip_ancestor_with_inner_clip_x_strips_in_central_strip() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 60.0).clip_rounded(8.0).child(
                el().absolute(16.0, 20.0)
                    .size(88.0, 16.0)
                    .clip_x()
                    .child(el().size(88.0, 16.0).fill(Color::WHITE)),
            )
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(
        !rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)),
        "clip_x inside rounded clip's central strip should not isolate a layer"
    );
    let rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect))
        .expect("rect");
    assert_eq!(rect.clip, [16.0, 0.0, 104.0, 60.0]);
}

#[test]
fn zero_height_clip_x_keeps_selectable_text_visible_while_zero_width_hides() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .size(200.0, 80.0)
                .child(
                    el().size(100.0, 0.0)
                        .clip_x()
                        .child(text("visible").key("vis").selectable(true)),
                )
                .child(
                    el().size(0.0, 20.0)
                        .clip_x()
                        .child(text("hidden").key("hid").selectable(true)),
                )
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let vis = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("vis"))
        .expect("vis node");
    let hid = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("hid"))
        .expect("hid node");
    assert!(
        !rt.core().is_text_hidden(vis),
        "zero-height clip_x must not hide text"
    );
    assert!(
        rt.core().is_text_hidden(hid),
        "zero-width clip_x must hide text"
    );
}

#[test]
fn web_css_export_emits_single_axis_overflow_clip_and_mask_clip() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .key("root")
                .w_full()
                .role("main")
                .child(
                    row()
                        .key("cx")
                        .role("region")
                        .label("cx")
                        .size(120.0, 20.0)
                        .clip_x()
                        .child(text("a")),
                )
                .child(
                    row()
                        .key("cfx")
                        .role("region")
                        .label("cfx")
                        .size(120.0, 20.0)
                        .clip_fade_x_linear(0.0, 16.0)
                        .child(text("b")),
                )
                .child(
                    row()
                        .key("cy")
                        .role("region")
                        .label("cy")
                        .size(120.0, 20.0)
                        .clip_y()
                        .child(text("c")),
                )
                .child(
                    row()
                        .key("both")
                        .role("region")
                        .label("both")
                        .size(120.0, 20.0)
                        .clip_soft(0.0)
                        .child(text("d")),
                )
                .child(
                    row()
                        .key("round")
                        .role("region")
                        .label("round")
                        .size(120.0, 20.0)
                        .clip_x()
                        .clip_rounded(6.0)
                        .child(text("e")),
                )
        },
        (400.0, 400.0),
        Env::default(),
    );
    rt.page_mode();
    rt.set_viewport((400.0, 400.0), 1.0);
    rt.frame(0.0);
    rt.frame(0.0);
    let nodes = rt.export_nodes();
    let decls_of = |id: &str| {
        let needle = format!("id=\"{id}\"");
        nodes
            .iter()
            .find(|n| n.attrs.contains(&needle))
            .unwrap_or_else(|| panic!("missing exported node {id}"))
            .decls
            .clone()
    };

    let cx = decls_of("cx");
    assert!(cx.contains(&("overflow-x", "clip".into())), "{cx:?}");
    assert!(cx.contains(&("overflow-y", "visible".into())), "{cx:?}");
    assert!(!cx.iter().any(|(k, _)| *k == "mask-clip"), "{cx:?}");

    let cfx = decls_of("cfx");
    assert!(cfx.contains(&("overflow-x", "clip".into())), "{cfx:?}");
    assert!(cfx.contains(&("overflow-y", "visible".into())), "{cfx:?}");
    assert!(cfx.iter().any(|(k, _)| *k == "mask-image"), "{cfx:?}");
    assert!(cfx.contains(&("mask-clip", "no-clip".into())), "{cfx:?}");

    let cy = decls_of("cy");
    assert!(cy.contains(&("overflow-x", "visible".into())), "{cy:?}");
    assert!(cy.contains(&("overflow-y", "clip".into())), "{cy:?}");

    let both = decls_of("both");
    assert!(both.contains(&("overflow", "hidden".into())), "{both:?}");

    let round = decls_of("round");
    assert!(round.contains(&("overflow", "hidden".into())), "{round:?}");
}

#[test]
fn scroll_shift_preserves_clip_x_inherited_vertical_bounds() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .key("vp")
                .size(160.0, 80.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .children((0..12).map(|k| {
                    row().key(format!("r-{k}")).w(160.0).h(20.0).px(20.0).child(
                        el().size(120.0, 14.0).clip_x().child(
                            el().absolute(-10.0, -2.0)
                                .size(140.0, 18.0)
                                .fill(Color::WHITE),
                        ),
                    )
                }))
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_y("vp", 24.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let rects: Vec<&Instance> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect))
        .collect();
    assert!(!rects.is_empty(), "expected visible scrolled rects");
    for r in rects {
        assert_eq!(r.clip, [20.0, 0.0, 140.0, 80.0], "clip={:?}", r.clip);
    }
}

fn assert_snapshot_balanced(snap: &crate::FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            crate::PaintCommand::PushTransform(_)
            | crate::PaintCommand::PushClip(_)
            | crate::PaintCommand::PushOpacityGroup(_) => depth += 1,
            crate::PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

#[test]
fn frame_snapshot_emits_viewport_clamped_push_clip_for_half_open_clips() {
    use crate::PaintCommand;

    // Unenclosed `clip_x` at 2x DPI clamps open Y edges to the logical viewport [0, 100].
    let mut rt_x = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0).child(
                el().absolute(40.0, 20.0)
                    .size(80.0, 16.0)
                    .clip_x()
                    .child(el().key("leaf").size(120.0, 40.0).fill(Color::WHITE)),
            )
        },
        (200.0, 100.0),
        Env::new(true, 2.0),
    );
    let snap_x = rt_x.frame_snapshot(0.0).snapshot;
    assert_snapshot_balanced(&snap_x);
    let clip_pos = snap_x
        .commands
        .iter()
        .position(
            |c| matches!(c, PaintCommand::PushClip(rb) if rb.rect == [40.0, 0.0, 80.0, 100.0]),
        )
        .expect("unenclosed clip_x must emit viewport-clamped PushClip");
    let fill_pos = snap_x
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == "leaf"))
        .expect("leaf fill");
    assert!(clip_pos < fill_pos);

    // Unenclosed `clip_y` clamps open X edges to the logical viewport [0, 200].
    let mut rt_y = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0).child(
                el().absolute(40.0, 25.0)
                    .size(80.0, 30.0)
                    .clip_y()
                    .child(el().key("leaf-y").size(140.0, 60.0).fill(Color::WHITE)),
            )
        },
        (200.0, 100.0),
        Env::new(true, 2.0),
    );
    let snap_y = rt_y.frame_snapshot(0.0).snapshot;
    assert_snapshot_balanced(&snap_y);
    assert!(
        snap_y.commands.iter().any(
            |c| matches!(c, PaintCommand::PushClip(rb) if rb.rect == [0.0, 25.0, 200.0, 30.0])
        ),
        "unenclosed clip_y must emit viewport-clamped PushClip: {:?}",
        snap_y.commands
    );

    // `clip_x` inside a 90° rotated layer off-center in a 200x100 viewport inverse-maps open Y
    // bounds into the rotated local frame so visible negative-Y ink is not cropped.
    let mut rt_rot = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0).child(
                el().absolute(100.0, 20.0)
                    .size(40.0, 20.0)
                    .rotate(std::f32::consts::FRAC_PI_2)
                    .child(
                        el().size(40.0, 20.0).clip_x().child(
                            el().key("rot-leaf")
                                .absolute(0.0, -50.0)
                                .size(60.0, 120.0)
                                .fill(Color::WHITE),
                        ),
                    ),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    let snap_rot = rt_rot.frame_snapshot(0.0).snapshot;
    assert_snapshot_balanced(&snap_rot);
    let tx_pos = snap_rot
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::PushTransform(_)))
        .expect("rotated PushTransform");
    let (rot_clip_pos, rot_rect) = snap_rot
        .commands
        .iter()
        .enumerate()
        .find_map(|(idx, c)| match c {
            PaintCommand::PushClip(rb) => Some((idx, rb.rect)),
            _ => None,
        })
        .expect("clip_x inside rotated layer must emit PushClip");
    let rot_fill_pos = snap_rot
        .commands
        .iter()
        .position(
            |c| matches!(c, PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == "rot-leaf"),
        )
        .expect("rot-leaf fill");
    assert!(tx_pos < rot_clip_pos && rot_clip_pos < rot_fill_pos);
    assert!(rot_rect.iter().all(|v| v.is_finite() && v.abs() < 1e4));
    assert!((rot_rect[0] - 100.0).abs() < 1e-2 && (rot_rect[2] - 40.0).abs() < 1e-2);
    // Child spans local y = 20 - 50 = -30 .. 90; inverse viewport covers y = -50 .. 150.
    assert!(
        rot_rect[1] <= -30.0 && rot_rect[1] + rot_rect[3] >= 90.0,
        "{rot_rect:?}"
    );

    // Raised descendant under an unenclosed `clip_x` replays its ancestor's rectangular clip.
    let mut rt_raised = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0)
                .child(
                    el().absolute(30.0, 20.0).size(70.0, 16.0).clip_x().child(
                        el().key("raised-leaf")
                            .raise()
                            .size(120.0, 16.0)
                            .fill(Color::WHITE),
                    ),
                )
                .child(el().key("after").size(10.0, 10.0).fill(Color::BLACK))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    let snap_raised = rt_raised.frame_snapshot(0.0).snapshot;
    assert_snapshot_balanced(&snap_raised);
    let mut active_clips: Vec<[f32; 4]> = Vec::new();
    let mut kind_stack: Vec<bool> = Vec::new();
    let mut clip_at_raised: Option<[f32; 4]> = None;
    for cmd in &snap_raised.commands {
        match cmd {
            PaintCommand::PushClip(rb) => {
                active_clips.push(rb.rect);
                kind_stack.push(true);
            }
            PaintCommand::PushTransform(_) | PaintCommand::PushOpacityGroup(_) => {
                kind_stack.push(false);
            }
            PaintCommand::Pop => {
                if kind_stack.pop() == Some(true) {
                    active_clips.pop();
                }
            }
            PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == "raised-leaf" => {
                clip_at_raised = active_clips.last().copied();
            }
            _ => {}
        }
    }
    assert_eq!(clip_at_raised, Some([30.0, 0.0, 70.0, 100.0]));

    // Unenclosed overflowing `truncate` text narrower than its ellipsis also emits `PushClip`.
    let mut rt_trunc = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 80.0).child(
                text("Overflowing")
                    .key("narrow")
                    .font(TextStyle::new(16.0, 400.0))
                    .color(Color::WHITE)
                    .absolute(10.0, 10.0)
                    .size(4.0, 20.0)
                    .truncate(),
            )
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    let snap_trunc = rt_trunc.frame_snapshot(0.0).snapshot;
    assert_snapshot_balanced(&snap_trunc);
    assert!(
        snap_trunc
            .commands
            .iter()
            .any(|c| matches!(c, PaintCommand::PushClip(rb) if rb.rect == [10.0, 0.0, 4.0, 80.0])),
        "narrow overflowing truncate text must emit PushClip: {:?}",
        snap_trunc.commands
    );
}

#[test]
fn intermediate_clip_between_intersects_clip_x_with_row_mask_bottom() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col().key("root").size(200.0, 200.0).child(
                el().key("grow")
                    .absolute(20.0, 10.0)
                    .size(100.0, 40.0)
                    .clip_x()
                    .child(el().key("child").size(100.0, 80.0)),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let root = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("root"))
        .expect("root node");
    let grow = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("grow"))
        .expect("grow node");
    rt.paint.ensure_growth_rows(rt.tree.nodes.len());
    rt.paint.row_mask[grow] = 40.0;

    let got = rt
        .core()
        .intermediate_clip_between(Some(grow), root, 0.0)
        .expect("expected combined clip_x + row_mask bounds");
    assert_eq!(got, [20.0, f32::NEG_INFINITY, 120.0, 50.0]);
}

#[test]
fn clip_fade_and_clip_fade_linear_sanitize_nan_and_negative_zero() {
    let eased = el().clip_fade(f32::NAN, -2.0, -0.0, 99_999.0);
    let ev = eased.vis.clip.expect("clip_fade sets clip");
    assert_eq!(ev[0].to_bits(), 0);
    assert_eq!(ev[1].to_bits(), 0);
    assert_eq!(ev[2].to_bits(), 0);
    assert_eq!(ev[3], 65504.0);

    let linear = el().clip_fade_linear(f32::NAN, -2.0, -0.0, 99_999.0);
    let lv = linear.vis.clip.expect("clip_fade_linear sets clip");
    assert_eq!(lv[0].to_bits(), 0);
    assert_eq!(lv[1].to_bits(), 0);
    assert_eq!(lv[2].to_bits(), 0);
    assert_eq!(lv[3], -65504.0);
}
