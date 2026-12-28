//! End-to-end Skia path GM conformance tests and large-path `rune-svg::aaa` coverage-mask fallback
//! tests covering `cpu_boot` and headless GPU rendering (#10340).

use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, TAU};

use rune::render::{Gpu, KIND_IMAGE, KIND_TRIANGLE, OFFSCREEN_FORMAT, Offscreen, Renderer, cpu_boot};
use rune::{
    ClipOp, Color, Cx, El, Env, FillRule, LineCap, LineJoin, Path, Runtime, Shape, StrokeStyle,
    canvas, el,
};

const GREEN: Color = Color { r: 0.2, g: 0.7, b: 0.3, a: 1.0 };

fn render_cpu<S>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut buf, w, h), 1)
        .expect("cpu_boot paints path GM");
    buf
}

fn render_gpu<S>(gpu: &Gpu, rt: &mut Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, w, h);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn alpha(buf: &[u8], w: u32, x: u32, y: u32) -> u8 {
    buf[((y * w + x) * 4 + 3) as usize]
}

fn regular_ring(cx: f32, cy: f32, r: f32, n: usize) -> Vec<[f32; 2]> {
    (0..n)
        .map(|i| {
            let a = i as f32 * TAU / n as f32;
            [cx + a.cos() * r, cy + a.sin() * r]
        })
        .collect()
}

fn paint_shape(shape: Shape, w: u32, h: u32, scale: f32) -> Runtime<(Shape, f32, f32)> {
    let (wf, hf) = (w as f32, h as f32);
    let mut rt = Runtime::new(
        (shape, wf, hf),
        |(s, wf, hf): &(Shape, f32, f32), _: &mut Cx<_>| {
            el().size(*wf, *hf).child(canvas(s.clone()).size(*wf, *hf))
        },
        (wf, hf),
        Env::new(true, scale),
    );
    rt.frame(0.0);
    rt
}

fn check_both<S>(gpu: Option<&Gpu>, rt: &mut Runtime<S>, w: u32, h: u32, check: impl Fn(&[u8], &str)) {
    check(&render_cpu(rt, w, h), "cpu");
    if let Some(g) = gpu {
        check(&render_gpu(g, rt, w, h), "gpu");
    }
}

#[test]
fn large_vertex_path_uses_cached_aaa_mask_for_all_fill_rules() {
    let gpu = Gpu::test_headless();
    // 600 + 300 = 900 vertices (same winding) -> exceeds MASK_FALLBACK_MIN_VERTS (512).
    let outer = regular_ring(40.0, 40.0, 30.0, 600);
    let inner = regular_ring(40.0, 40.0, 14.0, 300);
    let path = Path::new().polygon(outer).polygon(inner);

    for (rule, want_out, want_ring, want_center) in [
        (FillRule::NonZero, 0u8, 255u8, 255u8),
        (FillRule::EvenOdd, 0, 255, 0),
        (FillRule::InverseNonZero, 255, 0, 0),
        (FillRule::InverseEvenOdd, 255, 0, 255),
    ] {
        let mut rt = paint_shape(Shape::new().fill_path_with(&path, rule, GREEN), 80, 80, 1.0);
        let imgs = rt.instances.iter().filter(|i| i.params[1] == KIND_IMAGE).count();
        let tris = rt.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count();
        assert_eq!(imgs, 1, "{rule:?}: expected single KIND_IMAGE coverage mask");
        assert_eq!(tris, 0, "{rule:?}: expected zero KIND_TRIANGLE instances");
        check_both(gpu.as_ref(), &mut rt, 80, 80, |buf, tag| {
            assert_eq!(alpha(buf, 80, 4, 4), want_out, "{tag} {rule:?}: outside");
            assert_eq!(alpha(buf, 80, 18, 40), want_ring, "{tag} {rule:?}: ring");
            assert_eq!(alpha(buf, 80, 40, 40), want_center, "{tag} {rule:?}: center");
        });
    }

    // Verify mask reuse across frames and color changes (same atlas page & UV, no re-upload).
    let mut rt = Runtime::new(
        (path, GREEN),
        |(p, c): &(Path, Color), _: &mut Cx<_>| {
            el().size(80.0, 80.0).child(canvas(Shape::new().fill_path_with(p, FillRule::EvenOdd, *c)).size(80.0, 80.0))
        },
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let first = rt.instances.iter().find(|i| i.params[1] == KIND_IMAGE).copied().expect("mask");
    for page in &mut rt.images.pages {
        page.dirty = None;
    }
    rt.update(|s, _| s.1 = Color { r: 0.9, g: 0.2, b: 0.2, a: 0.5 });
    rt.frame(0.016);
    let second = rt.instances.iter().find(|i| i.params[1] == KIND_IMAGE).copied().expect("mask 2");
    assert_eq!((first.params[0], first.uv), (second.params[0], second.uv), "reuses cached atlas slot");
    assert!(rt.images.pages.iter().all(|p| p.dirty.is_none()), "no atlas re-upload on color change");
    let cpu = render_cpu(&rt, 80, 80);
    assert!((120..=136).contains(&alpha(&cpu, 80, 18, 40)), "translucent tint applied");
    assert_eq!(alpha(&cpu, 80, 40, 40), 0, "hole remains transparent");
}

#[test]
fn many_contour_and_self_intersecting_paths_use_aaa_mask() {
    let gpu = Gpu::test_headless();
    // 20 disjoint 4x4 squares (>= 16 contour threshold).
    let mut grid = Path::new();
    for r in 0..4 {
        for c in 0..5 {
            let (x, y) = (4.0 + c as f32 * 12.0, 4.0 + r as f32 * 12.0);
            grid = grid.polygon([[x, y], [x + 6.0, y], [x + 6.0, y + 6.0], [x, y + 6.0]]);
        }
    }
    let mut rt = paint_shape(Shape::new().fill_path(&grid, Color::WHITE), 64, 64, 1.0);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_IMAGE).count(), 1);
    check_both(gpu.as_ref(), &mut rt, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 7, 7), 255, "{tag}: first cell");
        assert_eq!(alpha(buf, 64, 13, 7), 0, "{tag}: gap");
        assert_eq!(alpha(buf, 64, 55, 43), 255, "{tag}: last cell");
    });

    // 200-vertex self-intersecting star polygon (128..512 verts with proper crossings).
    let n = 201usize;
    let step = 80usize; // gcd(201, 80) == 1
    let star_pts: Vec<[f32; 2]> = (0..n)
        .map(|i| {
            let a = ((i * step) % n) as f32 * TAU / n as f32;
            [32.0 + a.cos() * 26.0, 32.0 + a.sin() * 26.0]
        })
        .collect();
    let star = Path::new().polygon(star_pts);
    let mut srt = paint_shape(Shape::new().fill_path_with(&star, FillRule::NonZero, Color::WHITE), 64, 64, 1.0);
    assert_eq!(srt.instances.iter().filter(|i| i.params[1] == KIND_IMAGE).count(), 1);
    check_both(gpu.as_ref(), &mut srt, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 32), 255, "{tag}: star center filled");
        assert_eq!(alpha(buf, 64, 2, 2), 0, "{tag}: outside empty");
    });
}

#[test]
fn large_vertex_and_large_coord_clip_path_all_rules_and_crisp() {
    let gpu = Gpu::test_headless();
    let donut = Path::new()
        .polygon(regular_ring(32.0, 32.0, 24.0, 400))
        .polygon(regular_ring(32.0, 32.0, 10.0, 200));

    for (rule, op, aa, want_out, want_ring, want_center) in [
        (FillRule::EvenOdd, ClipOp::Intersect, true, 0u8, 255u8, 0u8),
        (FillRule::EvenOdd, ClipOp::Difference, true, 255, 0, 255),
        (FillRule::InverseNonZero, ClipOp::Intersect, true, 255, 0, 0),
        (FillRule::InverseEvenOdd, ClipOp::Intersect, false, 255, 0, 255),
    ] {
        let mut rt = Runtime::new(
            (donut.clone(), rule, op, aa),
            |(p, r, o, a): &(Path, FillRule, ClipOp, bool), _: &mut Cx<_>| {
                el().size(64.0, 64.0).child(
                    el().size(64.0, 64.0).fill(GREEN).clip_path_with(p, *r, *o, *a),
                )
            },
            (64.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.instances.iter().any(|i| i.params[1] == KIND_IMAGE), "{rule:?} {op:?}: uses mask");
        check_both(gpu.as_ref(), &mut rt, 64, 64, |buf, tag| {
            assert_eq!(alpha(buf, 64, 3, 3), want_out, "{tag} {rule:?} {op:?}: out");
            assert_eq!(alpha(buf, 64, 15, 32), want_ring, "{tag} {rule:?} {op:?}: ring");
            assert_eq!(alpha(buf, 64, 32, 32), want_center, "{tag} {rule:?} {op:?}: center");
            if !aa {
                assert!(
                    buf.chunks_exact(4).all(|p| p[3] == 0 || p[3] == 255),
                    "{tag}: crisp clip_path must produce binary alpha"
                );
            }
        });
    }

    // Large-coordinate path (|coord| = 100_000 > 8191) with hole crossing left boundary.
    let huge = Path::new()
        .polygon([[-100_000.0, -100_000.0], [100_000.0, -100_000.0], [100_000.0, 100_000.0], [-100_000.0, 100_000.0]])
        .polygon([[-50_000.0, 16.0], [32.0, 16.0], [32.0, 48.0], [-50_000.0, 48.0]]);
    for (rule, want_hole, want_rest) in [
        (FillRule::EvenOdd, 0u8, 255u8),
        (FillRule::InverseEvenOdd, 255, 0),
        (FillRule::NonZero, 255, 255),
        (FillRule::InverseNonZero, 0, 0),
    ] {
        let mut rt = paint_shape(Shape::new().fill_path_with(&huge, rule, GREEN), 64, 64, 1.0);
        check_both(gpu.as_ref(), &mut rt, 64, 64, |buf, tag| {
            assert_eq!(alpha(buf, 64, 10, 32), want_hole, "{tag} huge {rule:?}: hole");
            assert_eq!(alpha(buf, 64, 50, 32), want_rest, "{tag} huge {rule:?}: rest");
        });
    }

    // Completely off-screen huge path with inverse fill covers the entire viewport.
    let off = Path::new().polygon([[-200_000.0, -200_000.0], [-100_000.0, -200_000.0], [-100_000.0, -100_000.0]]);
    let mut ort = paint_shape(Shape::new().fill_path_with(&off, FillRule::InverseNonZero, GREEN), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut ort, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 32), 255, "{tag}: offscreen inverse filled");
    });
}

#[test]
fn skia_path_gm_curves_and_strokes_render_within_tolerance() {
    let gpu = Gpu::test_headless();

    // Convex, concave, self-intersecting, conic circle, quad, and cubic.
    let convex = Path::new().polygon([[32.0, 6.0], [58.0, 32.0], [32.0, 58.0], [6.0, 32.0]]);
    let mut rt = paint_shape(Shape::new().fill_path(&convex, Color::WHITE), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut rt, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 32), 255, "{tag}: convex inside");
        assert_eq!(alpha(buf, 64, 8, 8), 0, "{tag}: convex outside");
    });

    let concave = Path::new().polygon([[32.0, 6.0], [58.0, 54.0], [32.0, 34.0], [6.0, 54.0]]);
    let mut rt = paint_shape(Shape::new().fill_path(&concave, Color::WHITE), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut rt, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 24), 255, "{tag}: concave body");
        assert_eq!(alpha(buf, 64, 32, 48), 0, "{tag}: concave notch");
    });

    let star_pts: Vec<[f32; 2]> = [0usize, 2, 4, 1, 3]
        .iter()
        .map(|&k| {
            let a = k as f32 * TAU / 5.0 - FRAC_PI_2;
            [32.0 + a.cos() * 26.0, 32.0 + a.sin() * 26.0]
        })
        .collect();
    let star = Path::new().polygon(star_pts);
    let mut rt_eo = paint_shape(Shape::new().fill_path_with(&star, FillRule::EvenOdd, Color::WHITE), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut rt_eo, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 32), 0, "{tag}: pentagram EvenOdd hollow");
        assert_eq!(alpha(buf, 64, 32, 14), 255, "{tag}: pentagram spike");
    });

    // Conic circle (r = 22) matches analytic 8x8 supersampled disc within MAE <= 4/255.
    let (cx, cy, r) = (32.0f32, 32.0f32, 22.0f32);
    let conic_circle = Path::new()
        .move_to([cx + r, cy])
        .conic_to([cx + r, cy + r], [cx, cy + r], FRAC_1_SQRT_2)
        .conic_to([cx - r, cy + r], [cx - r, cy], FRAC_1_SQRT_2)
        .conic_to([cx - r, cy - r], [cx, cy - r], FRAC_1_SQRT_2)
        .conic_to([cx + r, cy - r], [cx + r, cy], FRAC_1_SQRT_2)
        .close();
    let mut rt_c = paint_shape(Shape::new().fill_path(&conic_circle, Color::WHITE), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut rt_c, 64, 64, |buf, tag| {
        let mut err = 0u64;
        for y in 0..64u32 {
            for x in 0..64u32 {
                let mut hits = 0u32;
                for sy in 0..8 {
                    for sx in 0..8 {
                        let dx = x as f64 + (sx as f64 + 0.5) / 8.0 - f64::from(cx);
                        let dy = y as f64 + (sy as f64 + 0.5) / 8.0 - f64::from(cy);
                        if dx * dx + dy * dy <= f64::from(r * r) {
                            hits += 1;
                        }
                    }
                }
                let want = ((hits * 255 + 32) / 64) as u8;
                err += u64::from(alpha(buf, 64, x, y).abs_diff(want));
            }
        }
        let mae = err as f64 / (64.0 * 64.0);
        assert!(mae <= 4.0, "{tag}: conic circle MAE {mae:.2} > 4.0");
    });

    // Quad + cubic closed blob.
    let qc = Path::new()
        .move_to([10.0, 32.0])
        .quad_to([32.0, 2.0], [54.0, 32.0])
        .cubic_to([46.0, 58.0], [18.0, 58.0], [10.0, 32.0])
        .close();
    let mut rt_qc = paint_shape(Shape::new().fill_path(&qc, Color::WHITE), 64, 64, 1.0);
    check_both(gpu.as_ref(), &mut rt_qc, 64, 64, |buf, tag| {
        assert_eq!(alpha(buf, 64, 32, 32), 255, "{tag}: quad/cubic center");
        assert_eq!(alpha(buf, 64, 32, 4), 0, "{tag}: above quad apex");
        assert_eq!(alpha(buf, 64, 32, 60), 0, "{tag}: below cubic belly");
    });

    // Hairline (1 device pixel at 2x scale) and thick strokes (caps, joins, miter limit).
    let mut rt_h = paint_shape(
        Shape::new().hairline([[4.0, 16.25], [28.0, 16.25]], false, Color::WHITE),
        32,
        32,
        2.0,
    );
    check_both(gpu.as_ref(), &mut rt_h, 64, 64, |buf, tag| {
        let sum: u32 = (0..64).map(|y| u32::from(alpha(buf, 64, 32, y))).sum();
        assert!((180..=340).contains(&sum), "{tag}: 2x hairline sum {sum}");
    });

    let seg = Path::new().move_to([20.0, 32.0]).line_to([44.0, 32.0]);
    for (cap, want_tip, want_corner) in [
        (LineCap::Butt, 0u8, 0u8),
        (LineCap::Round, 255, 0),
        (LineCap::Square, 255, 255),
    ] {
        let style = StrokeStyle::new().with_cap(cap);
        let mut rt_s = paint_shape(Shape::new().stroke_path_styled(&seg, 16.0, &style, Color::WHITE), 64, 64, 1.0);
        check_both(gpu.as_ref(), &mut rt_s, 64, 64, |buf, tag| {
            assert_eq!(alpha(buf, 64, 15, 32), want_tip, "{tag} {cap:?}: tip");
            assert_eq!(alpha(buf, 64, 13, 25), want_corner, "{tag} {cap:?}: corner");
        });
    }

    let corner = Path::new().move_to([20.0, 56.0]).line_to([32.0, 20.0]).line_to([44.0, 56.0]);
    for (style, want_spike, label) in [
        (StrokeStyle::new().with_join(LineJoin::Miter).with_miter_limit(10.0), 255u8, "miter-10"),
        (StrokeStyle::new().with_join(LineJoin::Miter).with_miter_limit(1.5), 0, "miter-1.5"),
        (StrokeStyle::new().with_join(LineJoin::Bevel), 0, "bevel"),
        (StrokeStyle::new().with_join(LineJoin::Round), 0, "round"),
    ] {
        let mut rt_j = paint_shape(Shape::new().stroke_path_styled(&corner, 10.0, &style, Color::WHITE), 64, 64, 1.0);
        check_both(gpu.as_ref(), &mut rt_j, 64, 64, |buf, tag| {
            assert_eq!(alpha(buf, 64, 32, 8), want_spike, "{tag} {label}: spike");
        });
    }
}