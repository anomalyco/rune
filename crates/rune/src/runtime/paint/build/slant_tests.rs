use std::f32::consts::FRAC_PI_2;

use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{CLIP_WGSL, Instance, KIND_RADIAL, KIND_RECT, NO_CLIP};
use crate::runtime::commit::memo_reuse::same_visual;
use crate::{Anim, Color, Cx, El, Env, Runtime, Tx, col, el, text};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn rgba(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * w + x) * 4) as usize;
    [buf[at + 2], buf[at + 1], buf[at], buf[at + 3]]
}

#[test]
fn size_invariants_hold() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn zero_non_finite_and_right_angle_slant_match_upright_instances() {
    fn build(angle: Option<f32>) -> Vec<Instance> {
        let mut rt = Runtime::new(
            angle,
            |&a, _: &mut Cx<Option<f32>>| {
                let b = el().size(100.0, 40.0).fill(RED).border(2.0, WHITE).outline(2.0, 2.0, BLUE);
                if let Some(rad) = a { b.slant(rad) } else { b }
            },
            (140.0, 80.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.instances.clone()
    }

    let plain = build(None);
    for bad in [0.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, FRAC_PI_2, -FRAC_PI_2, 2.0] {
        let got = build(Some(bad));
        assert_eq!(
            bytemuck::cast_slice::<Instance, u32>(&got),
            bytemuck::cast_slice::<Instance, u32>(&plain),
            "slant({bad:?}) must emit byte-identical instances to upright",
        );
        // Must not allocate VisualCold when starting empty.
        assert!(el().slant(bad).vis.cold.is_empty(), "slant({bad:?}) should stay cold-empty");
    }
    // Resetting a previously slanted element back to 0 clears the tangent.
    let reset = el().slant(0.3).slant(0.0);
    assert_eq!(reset.vis.slant, 0.0);
}

#[test]
fn slanted_fill_clips_opposite_corners_and_exposes_background() {
    let angle = 0.5_f32.atan(); // tan = 0.5 => lean = 20 px on a 100x40 box
    let paint_for = |rad: f32| {
        let mut rt = Runtime::new(
            rad,
            |&a, _: &mut Cx<f32>| {
                el().size(100.0, 40.0)
                    .child(el().absolute(0.0, 0.0).size(100.0, 40.0).fill(BLUE))
                    .child(el().absolute(0.0, 0.0).size(100.0, 40.0).fill(RED).slant(a))
            },
            (100.0, 40.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        render_cpu(&rt, 100, 40)
    };

    // Positive slant leans top edge right: top-left & bottom-right show BLUE background,
    // top-right, bottom-left and center show RED fill (also proves opaque_box skips slanted rects).
    let pos = paint_for(angle);
    assert_eq!(rgba(&pos, 100, 50, 20), [255, 0, 0, 255], "center filled");
    assert_eq!(rgba(&pos, 100, 95, 2), [255, 0, 0, 255], "top-right inside");
    assert_eq!(rgba(&pos, 100, 4, 37), [255, 0, 0, 255], "bottom-left inside");
    assert_eq!(rgba(&pos, 100, 4, 2), [0, 0, 255, 255], "top-left clipped corner exposes bg");
    assert_eq!(rgba(&pos, 100, 95, 37), [0, 0, 255, 255], "bottom-right clipped corner exposes bg");

    // Negative slant leans top edge left: top-right & bottom-left expose BLUE background.
    let neg = paint_for(-angle);
    assert_eq!(rgba(&neg, 100, 50, 20), [255, 0, 0, 255], "center filled");
    assert_eq!(rgba(&neg, 100, 4, 2), [255, 0, 0, 255], "top-left inside");
    assert_eq!(rgba(&neg, 100, 95, 37), [255, 0, 0, 255], "bottom-right inside");
    assert_eq!(rgba(&neg, 100, 95, 2), [0, 0, 255, 255], "top-right clipped corner exposes bg");
    assert_eq!(rgba(&neg, 100, 4, 37), [0, 0, 255, 255], "bottom-left clipped corner exposes bg");
}

#[test]
fn slanted_uniform_border_and_outline_lean_without_banding_or_fill_fringe() {
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let angle = 0.5_f32.atan();
            col().size(260.0, 100.0).padding(20.0).child(
                el().size(200.0, 40.0)
                    .fill(RED)
                    .border(4.0, GREEN)
                    .outline(2.0, 4.0, BLUE)
                    .slant(angle),
            )
        },
        (260.0, 100.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let rects: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).collect();
    assert_eq!(rects.len(), 2, "box + outline emit 2 slanted KIND_RECTs (no banding)");
    for inst in &rects {
        assert_eq!(inst.uv[2], 0.0);
        assert!(inst.uv[3] < 0.0);
        assert!((inst.uv[0] - 0.5).abs() < 1e-5);
    }
    // Outline rect expands horizontally by gx = g * (sqrt(1 + t^2) + |t|), g = 4 + 2 = 6.
    let g = 6.0_f32;
    let gx = g * ((1.0 + 0.25_f32).sqrt() + 0.5);
    assert!((rects[1].rect[2] - (200.0 + 2.0 * gx)).abs() < 1e-3);
    assert!((rects[1].rect[3] - (40.0 + 2.0 * g)).abs() < 1e-3);

    let px = render_cpu(&rt, 260, 100);
    // Box rect is [20, 20, 200, 40], center = (120, 40), inner_hx = 100 - 10 = 90.
    // At y = 40 (center row), left outer edge is x = 30, right outer edge is x = 210.
    assert_eq!(rgba(&px, 260, 120, 40), [255, 0, 0, 255], "interior is red fill");
    assert_eq!(rgba(&px, 260, 32, 40), [0, 255, 0, 255], "left slanted border is green");
    assert_eq!(rgba(&px, 260, 207, 40), [0, 255, 0, 255], "right slanted border is green");
    // Outside top-left corner of upright box [20..40, 20]: clear of fill and border.
    let tl = rgba(&px, 260, 22, 22);
    assert_eq!(tl[0], 0, "no red fill bleed in clipped top-left corner: {tl:?}");
    // Anti-aliased outer pixel on right slanted edge must not show red fill bleed through opaque green border.
    let edge = rgba(&px, 260, 210, 40);
    assert_eq!(edge[0], 0, "opaque border suppresses red fill fringe on slanted edge: {edge:?}");

    // Pure border-only huge slanted box skips the 4-band split (bands.rs).
    let mut ring_rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| el().size(300.0, 200.0).border(2.0, GREEN).slant(0.25),
        (300.0, 200.0),
        Env::new(false, 1.0),
    );
    ring_rt.frame(0.0);
    assert_eq!(ring_rt.instances.len(), 1, "slanted ring skips banded-ring fast path");
}

#[test]
fn linear_gradient_leans_while_vertical_radial_conic_dashed_and_per_side_stay_upright() {
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let angle = 0.5_f32.atan();
            col().size(100.0, 40.0).child(
                el().size(100.0, 40.0)
                    .linear_gradient(FRAC_PI_2, [(0.0, RED), (1.0, GREEN)])
                    .slant(angle),
            )
        },
        (100.0, 40.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let lin = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Radial)).expect("linear gradient");
    assert_eq!(lin.uv[2], 0.0);
    assert!((lin.uv[3] - 0.5).abs() < 1e-5, "linear gradient carries slant tangent in uv[3]");
    let px = render_cpu(&rt, 100, 40);
    assert_eq!(rgba(&px, 100, 4, 2)[3], 0, "top-left corner of slanted linear gradient is clear");
    assert_eq!(rgba(&px, 100, 95, 37)[3], 0, "bottom-right corner of slanted linear gradient is clear");
    assert!(rgba(&px, 100, 50, 20)[3] == 255, "center of slanted linear gradient is opaque");
    assert!(rgba(&px, 100, 95, 2)[3] == 255, "top-right of slanted linear gradient is opaque");
    assert!(rgba(&px, 100, 4, 37)[3] == 255, "bottom-left of slanted linear gradient is opaque");

    // Vertical gradient, dashed border, and per-side border stay upright; fill beneath leans.
    let mut mixed = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let angle = 0.5_f32.atan();
            col()
                .size(120.0, 200.0)
                .child(el().size(100.0, 30.0).gradient(RED, BLUE).slant(angle))
                .child(el().size(100.0, 30.0).radial_gradient([0.5, 0.5], 40.0, [(0.0, RED), (1.0, BLUE)]).slant(angle))
                .child(el().size(100.0, 30.0).conic_gradient([0.5, 0.5], 0.2, [(0.0, RED), (1.0, BLUE)]).slant(angle))
                .child(el().size(100.0, 30.0).fill(RED).border(2.0, WHITE).border_dash(4.0, 2.0).slant(angle))
                .child(el().size(100.0, 30.0).fill(RED).border_sides([2.0, 0.0, 2.0, 0.0], GREEN).slant(angle))
        },
        (120.0, 200.0),
        Env::new(false, 1.0),
    );
    mixed.frame(0.0);
    assert!(mixed.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Gradient)), "vertical gradient emitted");
    assert!(mixed.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Radial) && i.uv[2] > 0.0), "radial stays radial");
    assert!(mixed.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Radial) && i.uv[2] < 0.0 && (i.uv[3] - 0.2).abs() < 1e-5), "conic keeps from_angle in uv[3]");
    assert!(mixed.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Dashed)), "dashed stays KIND_DASHED");
    // Per-side border box splits into slanted fill + upright per-side ring.
    let per_side_fill = mixed.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 0.0 && i.uv[3] < 0.0).count();
    let per_side_ring = mixed.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0 && i.uv == [2.0, 0.0, 2.0, 0.0]).count();
    assert_eq!(per_side_fill, 2, "both dashed and per-side boxes keep slanted fill");
    assert_eq!(per_side_ring, 1, "per-side border stays upright");
}

#[test]
fn narrow_box_clamps_lean_inside_its_rect() {
    // 10x40 box with tan = 1.0 (|tan| * h = 40 > w = 10) must stay inside [20..30, 10..50].
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            el().size(60.0, 60.0).child(
                el().absolute(20.0, 10.0).size(10.0, 40.0).fill(RED).slant(std::f32::consts::FRAC_PI_4),
            )
        },
        (60.0, 60.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let px = render_cpu(&rt, 60, 60);
    for y in 0..60 {
        for x in 0..60 {
            let c = rgba(&px, 60, x, y);
            if x < 19 || x > 30 || y < 9 || y > 50 {
                assert_eq!(c[3], 0, "narrow slanted box leaked outside rect at ({x}, {y}): {c:?}");
            }
        }
    }
    // Pixel centres along the clamped diagonal x = 25 - 0.25 * (y - 30) still draw.
    assert!(rgba(&px, 60, 24, 30)[3] > 0, "narrow slanted box draws along clamped diagonal at (24, 30)");
    assert!(rgba(&px, 60, 25, 29)[3] > 0, "narrow slanted box draws along clamped diagonal at (25, 29)");
}

#[test]
fn hover_overlay_and_layer_opacity_preserve_slant() {
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let angle = 0.5_f32.atan();
            el().key("btn")
                .size(100.0, 40.0)
                .linear_gradient(FRAC_PI_2, [(0.0, RED), (1.0, BLUE)])
                .hover(WHITE.alpha(0.5))
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .slant(angle)
        },
        (100.0, 40.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(50.0, 20.0);
    rt.frame(0.016);
    let ov = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).expect("hover overlay");
    assert_eq!(ov.uv[2], 0.0);
    assert!(ov.uv[3] < 0.0);
    assert!((ov.uv[0] - 0.5).abs() < 1e-5, "layered hover overlay carries slant");

    // Layer opacity folding via Instance::scale_opacity preserves uv slant payload.
    let mut rect_inst = Instance {
        rect: [0.0, 0.0, 100.0, 40.0],
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0, 1.0, 0.0, 1.0],
        params: [2.0, KIND_RECT, 0.0, 1.0],
        uv: [0.5, 0.0, 0.0, -1.0],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    rect_inst.scale_opacity(0.4);
    assert!((rect_inst.fill[3] - 0.4).abs() < 1e-6);
    assert!((rect_inst.border[3] - 0.4).abs() < 1e-6);
    assert!((rect_inst.params[3] - 0.4).abs() < 1e-6);
    assert_eq!(rect_inst.uv, [0.5, 0.0, 0.0, -1.0]);

    let mut lin_inst = Instance {
        rect: [0.0, 0.0, 100.0, 40.0],
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0, 0.0, 1.0, 1.0],
        params: [0.0, KIND_RADIAL, 0.0, 1.0],
        uv: [0.01, 0.0, 0.0, 0.5],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    lin_inst.scale_opacity(0.4);
    assert!((lin_inst.fill[3] - 0.4).abs() < 1e-6);
    assert!((lin_inst.border[3] - 0.4).abs() < 1e-6);
    assert_eq!(lin_inst.uv, [0.01, 0.0, 0.0, 0.5]);
}

#[test]
fn hit_testing_follows_parallelogram_and_keeps_upright_child_hits() {
    #[derive(Default)]
    struct S {
        tab_a: u32,
        tab_b: u32,
        child: u32,
    }
    let mut rt = Runtime::new(
        S::default(),
        |_, _: &mut Cx<S>| {
            let angle = 0.5_f32.atan();
            el().size(200.0, 100.0)
                // Adjacent slanted tabs overlapping by 20 px horizontally so their angled edges meet:
                // tab_a = [0..100, 0..40], tab_b = [80..180, 0..40]; shared seam at x = 90 - 0.5 * (y - 20).
                .child(
                    el().key("tab_a")
                        .absolute(0.0, 0.0)
                        .size(100.0, 40.0)
                        .slant(angle)
                        .on_press(|s: &mut S| s.tab_a += 1),
                )
                .child(
                    el().key("tab_b")
                        .absolute(80.0, 0.0)
                        .size(100.0, 40.0)
                        .slant(angle)
                        .on_press(|s: &mut S| s.tab_b += 1),
                )
                // Slanted parent at [0..100, 50..90] with an upright child covering its top-left corner.
                .child(
                    el().key("parent")
                        .absolute(0.0, 50.0)
                        .size(100.0, 40.0)
                        .slant(angle)
                        .child(
                            el().key("child")
                                .absolute(0.0, 0.0)
                                .size(20.0, 20.0)
                                .on_press(|s: &mut S| s.child += 1),
                        ),
                )
        },
        (200.0, 100.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let click = |rt: &mut Runtime<S>, x: f32, y: f32| {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    };

    // Clipped top-left corner of tab_a misses.
    click(&mut rt, 4.0, 2.0);
    assert_eq!((rt.state.tab_a, rt.state.tab_b), (0, 0), "top-left clipped corner misses");

    // Clipped bottom-right corner of tab_b misses.
    click(&mut rt, 176.0, 38.0);
    assert_eq!((rt.state.tab_a, rt.state.tab_b), (0, 0), "bottom-right clipped corner misses");

    // Inside tab_a near seam at y = 5 (seam x = 97.5): x = 94 hits tab_a even though tab_b paints later.
    click(&mut rt, 94.0, 5.0);
    assert_eq!((rt.state.tab_a, rt.state.tab_b), (1, 0), "left of slanted seam hits tab_a");

    // Right of seam at y = 5: x = 99 hits tab_b.
    click(&mut rt, 99.0, 5.0);
    assert_eq!((rt.state.tab_a, rt.state.tab_b), (1, 1), "right of slanted seam hits tab_b");

    // Right of seam near bottom y = 35 (seam x = 82.5): x = 85 hits tab_b.
    click(&mut rt, 85.0, 35.0);
    assert_eq!((rt.state.tab_a, rt.state.tab_b), (1, 2), "right of bottom slanted seam hits tab_b");

    // Upright child positioned in slanted parent's clipped top-left corner still receives clicks.
    click(&mut rt, 4.0, 54.0);
    assert_eq!(rt.state.child, 1, "upright child hit rect stays upright");
}

#[test]
fn upright_child_layout_rect_unchanged_and_same_visual_cold_tracks_slant() {
    let run = |rad: f32| {
        let mut rt = Runtime::new(
            rad,
            |&a, _: &mut Cx<f32>| {
                col().size(120.0, 48.0).fill(RED).slant(a).padding(8.0).child(
                    text("OK").key("label"),
                )
            },
            (120.0, 48.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.presented("label").expect("label rect").0
    };
    assert_eq!(run(0.0), run(0.35), "child layout rect must not shift when parent slants");

    let a = el().fill(RED).slant(0.2);
    let b = el().fill(RED).slant(0.2);
    let c = el().fill(RED).slant(0.3);
    let d = el().fill(RED);
    assert!(same_visual(&a.vis, &b.vis), "identical slant matches in same_visual_cold");
    assert!(!same_visual(&a.vis, &c.vis), "different slant invalidates same_visual_cold");
    assert!(!same_visual(&a.vis, &d.vis), "slanted vs upright invalidates same_visual_cold");
}

#[test]
fn effect_slot_reports_direct_slant_only_and_clip_wgsl_exposes_sd_slanted() {
    assert!(CLIP_WGSL.contains("fn sd_slanted("), "CLIP_WGSL must export sd_slanted");
    let mut rt = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let angle = 0.325_f32.atan();
            col()
                .size(200.0, 120.0)
                // Direct slant on normal effect slot.
                .child(el().size(100.0, 30.0).effect(1).slant(angle))
                // Direct slant on self-fading backdrop effect slot.
                .child(
                    el().size(100.0, 30.0)
                        .effect(2)
                        .effect_backdrop(true)
                        .effect_applies_opacity(true)
                        .opacity(0.6)
                        .slant(-angle),
                )
                // Child effect under a slanted parent does NOT inherit slant unless set on itself.
                .child(
                    col().size(100.0, 30.0).slant(angle).child(el().size(100.0, 30.0).effect(3)),
                )
        },
        (200.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let s1 = rt.effect_slot(1).expect("slot 1");
    let s2 = rt.effect_slot(2).expect("slot 2");
    let s3 = rt.effect_slot(3).expect("slot 3");
    assert!((s1.slant - 0.325).abs() < 1e-5, "slot 1 slant: {}", s1.slant);
    assert!((s1.instance.effect_slant() - 0.325).abs() < 1e-5);
    assert!((s2.slant + 0.325).abs() < 1e-5, "slot 2 backdrop slant: {}", s2.slant);
    assert_eq!(s3.slant, 0.0, "child effect without .slant() stays upright");
}

#[test]
fn web_css_export_emits_clamped_clip_path_polygon() {
    let mut rt = Runtime::new(
        (),
        |_, cx: &mut Cx<()>| {
            let angle = 0.5_f32.atan();
            let wide = cx.layout_size("root").is_some_and(|s| s[0] >= 600.0);
            let mut resp = el().key("resp").size(100.0, 40.0).fill(RED);
            if !wide { resp = resp.slant(angle); }
            col()
                .key("root")
                .w_full()
                .child(el().key("pos").size(100.0, 40.0).fill(RED).slant(angle))
                .child(el().key("neg").size(100.0, 40.0).fill(RED).slant(-angle))
                .child(el().key("narrow").size(10.0, 40.0).fill(RED).slant(angle))
                .child(el().key("plain").size(100.0, 40.0).fill(RED))
                .child(resp)
        },
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);
    rt.frame(0.0);
    let narrow_nodes = rt.export_nodes();

    let clip_of = |key: &str| {
        narrow_nodes
            .iter()
            .find(|n| n.path.ends_with(key))
            .and_then(|n| n.decls.iter().find(|(p, _)| *p == "clip-path").map(|(_, v)| v.clone()))
    };
    assert_eq!(clip_of("pos").as_deref(), Some("polygon(20px 0,100% 0,calc(100% - 20px) 100%,0 100%)"));
    assert_eq!(clip_of("neg").as_deref(), Some("polygon(0 0,calc(100% - 20px) 0,100% 100%,20px 100%)"));
    assert_eq!(clip_of("narrow").as_deref(), Some("polygon(10px 0,100% 0,calc(100% - 10px) 100%,0 100%)"));
    assert_eq!(clip_of("plain"), None);

    rt.set_viewport((700.0, 300.0), 1.0);
    rt.frame(0.0);
    rt.frame(0.0);
    let wide_nodes = rt.export_nodes();
    let (_, css) = crate::runtime::web::export::page(&[(400.0, narrow_nodes), (700.0, wide_nodes)]);
    assert!(css.contains("clip-path:none"), "responsive media query resets clip-path to none: {css}");
}