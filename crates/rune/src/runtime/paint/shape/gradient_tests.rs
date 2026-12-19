use std::f32::consts::{FRAC_PI_2, PI};

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::KIND_RADIAL;
use crate::shape::Gradient;
use crate::{Area, Color, Env, FillRule, LineCap, Live, Path, Runtime, Shape, canvas, col, el};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const WHITE: Color = Color::WHITE;
const BG: Color = Color { r: 0.05, g: 0.05, b: 0.05, a: 1.0 };

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

/// BGRA byte at pixel (x, y), returned as [r, g, b, a].
fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

#[test]
fn linear_gradient_compound_svg_rasterizes_smoothly_without_seams_and_respects_even_odd_hole() {
    // 80x80 square with a 30x30 centre hole, filled with a 50%-alpha left-to-right red->blue gradient.
    let donut = "M 10 10 H 90 V 90 H 10 Z M 35 35 H 65 V 65 H 35 Z";
    let grad = Gradient::linear(
        [10.0, 50.0],
        [90.0, 50.0],
        [(0.0, RED.alpha(0.5)), (1.0, BLUE.alpha(0.5))],
    );
    let shape = Shape::new().fill_svg_gradient_with(donut, FillRule::EvenOdd, grad);

    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(100.0, 100.0).fill(BG).child(canvas(s.clone()).size(100.0, 100.0)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    let layer_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count();
    let tri_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count();
    assert_eq!(layer_count, 0, "gradient shape must emit zero KIND_LAYER markers");
    assert!(tri_count >= 16, "linear gradient should slice into multiple bands, got {tri_count}");

    let px = cpu_render(&rt, 100.0, 100.0, 1.0);
    let bg_px = rgba_at(&px, 100, 2, 2);

    // Centre hole must stay exact background colour (EvenOdd fill rule preserved).
    for y in 40..60 {
        for x in 40..60 {
            assert_eq!(rgba_at(&px, 100, x, y), bg_px, "hole pixel ({x},{y}) must stay background");
        }
    }

    // Top solid band (y = 22, x = 14..86): smoothly transitions from red to blue with zero seams
    // and zero double-blending spikes across every internal slice boundary.
    let left = rgba_at(&px, 100, 14, 22);
    let mid = rgba_at(&px, 100, 50, 22);
    let right = rgba_at(&px, 100, 86, 22);
    assert!(left[0] > left[2] + 60, "left edge should be red-dominant: {left:?}");
    assert!(right[2] > right[0] + 60, "right edge should be blue-dominant: {right:?}");
    assert!((mid[0] as i32 - mid[2] as i32).abs() < 25, "midpoint should balance red & blue: {mid:?}");

    let mut prev = left;
    for x in 15..=86 {
        let cur = rgba_at(&px, 100, x, 22);
        assert_ne!(cur, bg_px, "seam drop to background at x={x}");
        // Monotonic (allowing 1-LSB rounding): red never spikes up, blue never spikes down.
        assert!(cur[0] <= prev[0] + 2, "red jumped up at x={x}: prev={prev:?} cur={cur:?}");
        assert!(cur[2] + 2 >= prev[2], "blue dropped at x={x}: prev={prev:?} cur={cur:?}");
        // No double-blended bright seam: total chroma stays bounded.
        assert!(
            (cur[0] as i32 - prev[0] as i32).abs() <= 12 && (cur[2] as i32 - prev[2] as i32).abs() <= 12,
            "step too large (seam or double-blend) at x={x}: prev={prev:?} cur={cur:?}"
        );
        prev = cur;
    }
}

#[test]
fn vertical_angle_and_area_gradient_fills_match_expected_direction() {
    let poly = vec![[10.0, 10.0], [90.0, 10.0], [90.0, 90.0], [10.0, 90.0]];
    let area = Area::new(&Path::new().polygon(poly), FillRule::NonZero);
    let shape = Shape::new().fill_area_gradient(&area, Gradient::vertical(RED, BLUE));

    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(100.0, 100.0).fill(Color::BLACK).child(canvas(s.clone()).size(100.0, 100.0)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    let px = cpu_render(&rt, 100.0, 100.0, 1.0);
    let top = rgba_at(&px, 100, 50, 15);
    let bot = rgba_at(&px, 100, 50, 85);
    assert!(top[0] > 200 && top[2] < 40, "top of vertical gradient must be red: {top:?}");
    assert!(bot[2] > 200 && bot[0] < 40, "bottom of vertical gradient must be blue: {bot:?}");
}

#[test]
fn radial_gradient_shape_rasterizes_smoothly_without_seams_and_respects_hole() {
    let donut = "M 10 10 H 90 V 90 H 10 Z M 42 42 H 58 V 58 H 42 Z";
    let grad = Gradient::radial(
        [50.0, 50.0],
        40.0,
        [(0.0, WHITE.alpha(0.6)), (1.0, BLUE.alpha(0.6))],
    );
    let shape = Shape::new().fill_svg_gradient_with(donut, FillRule::EvenOdd, grad);

    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(100.0, 100.0).fill(BG).child(canvas(s.clone()).size(100.0, 100.0)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count() > 20);

    let px = cpu_render(&rt, 100.0, 100.0, 1.0);
    let bg_px = rgba_at(&px, 100, 2, 2);

    // Centre hole stays exact background.
    assert_eq!(rgba_at(&px, 100, 50, 50), bg_px, "centre hole must stay background");

    // Moving outward from near the hole (x = 61) to the outer edge (x = 88) at y = 50:
    // red & green channels fade smoothly from bright white toward pure blue with zero seams.
    let inner = rgba_at(&px, 100, 61, 50);
    let outer = rgba_at(&px, 100, 88, 50);
    assert!(inner[0] > outer[0] + 40, "inner ring should be brighter/whiter than outer: inner={inner:?} outer={outer:?}");
    assert!(outer[2] > 100 && outer[0] < 60, "outer ring should be blue: {outer:?}");

    let mut prev = inner;
    for x in 62..=88 {
        let cur = rgba_at(&px, 100, x, 50);
        assert_ne!(cur, bg_px, "radial seam drop to background at x={x}");
        assert!(cur[0] <= prev[0] + 6, "red spiked (double-blend seam) at x={x}: prev={prev:?} cur={cur:?}");
        prev = cur;
    }
}

#[test]
fn rect_gradient_uses_analytic_radial_unrotated_and_rotates_directly_without_layer() {
    let shape = Shape::new()
        .rounded_rect_gradient([10.0, 10.0, 60.0, 60.0], 8.0, Gradient::vertical(RED, BLUE));

    // Unrotated: analytic KIND_RADIAL fast path, zero KIND_LAYER.
    let mut rt_up = Runtime::new(
        shape.clone(),
        |s, _| canvas(s.clone()).size(80.0, 80.0),
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_up.page_mode();
    rt_up.frame(0.0);
    assert_eq!(rt_up.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    assert_eq!(rt_up.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Radial)).count(), 1);

    // Rotated 90 deg CW: directly triangulated & rotated with ZERO KIND_LAYER; red moves to right,
    // blue moves to left!
    let mut rt_rot = Runtime::new(
        shape,
        |s, _| el().size(80.0, 80.0).fill(Color::BLACK).child(canvas(s.clone()).size(80.0, 80.0).rotate(FRAC_PI_2)),
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_rot.page_mode();
    rt_rot.frame(0.0);
    assert_eq!(rt_rot.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0, "rotated rect_gradient shape must emit zero KIND_LAYER");
    assert!(rt_rot.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count() > 4);

    let px = cpu_render(&rt_rot, 80.0, 80.0, 1.0);
    let right = rgba_at(&px, 80, 64, 40);
    let left = rgba_at(&px, 80, 16, 40);
    assert!(right[0] > 200 && right[2] < 40, "top (red) rotated 90 deg CW lands on right: {right:?}");
    assert!(left[2] > 200 && left[0] < 40, "bottom (blue) rotated 90 deg CW lands on left: {left:?}");
}

#[test]
fn rotated_shape_emits_zero_layers_for_static_and_live_rotation_and_keeps_hit_testing() {
    // Shape: a red bar extending right from the centre [50, 50] to [90, 50], plus a white stroke.
    let needle_shape = Shape::new()
        .fill_svg("M 50 44 H 90 V 56 H 50 Z", RED)
        .stroke_svg("M 50 50 H 88", 2.0, LineCap::Round, WHITE);

    struct State {
        shape: Shape,
        angle: Live<f32>,
    }

    let mut rt = Runtime::new(
        State { shape: needle_shape, angle: Live::new(0.0) },
        |s, _| {
            el().size(100.0, 100.0)
                .fill(Color::BLACK)
                .child(
                    canvas(s.shape.clone())
                        .key("needle")
                        .size(100.0, 100.0)
                        .origin(0.5, 0.5)
                        .live_rotation(&s.angle),
                )
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    // At 0 rad: right arm is lit, bottom arm is black, zero layers.
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    let px0 = cpu_render(&rt, 100.0, 100.0, 1.0);
    assert!(rgba_at(&px0, 100, 75, 50)[0] > 200, "at 0 rad right arm must be lit");
    assert!(rgba_at(&px0, 100, 50, 75)[0] < 10, "at 0 rad bottom arm must be black");

    // Live-rotate to +90 deg CW (PI/2): ZERO KIND_LAYER emitted, arm now points downward!
    rt.state.angle.set(FRAC_PI_2);
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(),
        0,
        "live-rotated pure shape must emit ZERO KIND_LAYER markers"
    );
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count() >= 2);
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count() >= 1);
    let px90 = cpu_render(&rt, 100.0, 100.0, 1.0);
    assert!(rgba_at(&px90, 100, 50, 75)[0] > 200, "at +90 deg CW bottom arm must be lit: {:?}", rgba_at(&px90, 100, 50, 75));
    assert!(rgba_at(&px90, 100, 75, 50)[0] < 10, "at +90 deg CW old right arm must be black");

    // Live-rotate to 180 deg (PI): arm now points left, still ZERO KIND_LAYER!
    rt.state.angle.set(PI);
    rt.frame(2.0 / 120.0);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    let px180 = cpu_render(&rt, 100.0, 100.0, 1.0);
    assert!(rgba_at(&px180, 100, 25, 50)[0] > 200, "at 180 deg left arm must be lit");
    assert!(rgba_at(&px180, 100, 50, 75)[0] < 10, "at 180 deg bottom arm must be black");
}

#[test]
fn rotated_shape_hit_testing_and_parent_clip_and_non_pure_fallback() {
    // 1. Wide bar (80x20) rotated 90 deg CW about its centre -> hit testing follows rotated box,
    //    while emitting ZERO KIND_LAYER markers!
    let bar_shape = Shape::new().rect([0.0, 0.0, 80.0, 20.0], RED);
    let mut rt = Runtime::new(
        bar_shape.clone(),
        |s, _| {
            el().size(120.0, 120.0).child(
                canvas(s.clone())
                    .key("bar")
                    .absolute(20.0, 50.0)
                    .size(80.0, 20.0)
                    .origin(0.5, 0.5)
                    .rotate(FRAC_PI_2),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    // Centre is (60, 60). Upright box was x in [20, 100], y in [50, 70].
    // Rotated 90 deg CW, box is x in [50, 70], y in [20, 100].
    assert!(rt.contains("bar", 60.0, 30.0), "rotated vertical bar must hit at (60, 30)");
    assert!(!rt.contains("bar", 30.0, 60.0), "old upright arm (30, 60) must miss");

    // 2. Rotated shape inside a clipped parent respects the parent clip with ZERO KIND_LAYER.
    let mut rt_clip = Runtime::new(
        bar_shape.clone(),
        |s, _| {
            el().size(120.0, 120.0).fill(Color::BLACK).child(
                el().absolute(0.0, 0.0)
                    .size(120.0, 60.0)
                    .clip_soft(0.0)
                    .child(
                        canvas(s.clone())
                            .absolute(20.0, 50.0)
                            .size(80.0, 20.0)
                            .origin(0.5, 0.5)
                            .rotate(FRAC_PI_2),
                    ),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_clip.page_mode();
    rt_clip.frame(0.0);
    assert_eq!(rt_clip.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    let px = cpu_render(&rt_clip, 120.0, 120.0, 1.0);
    assert!(rgba_at(&px, 120, 60, 35)[0] > 200, "inside parent clip (y=35) must paint");
    assert!(rgba_at(&px, 120, 60, 80)[0] < 10, "outside parent clip (y=80) must be clipped");

    // 3. Non-pure element (shape + box fill) STILL uses KIND_LAYER so its box fill turns too.
    let mut rt_box = Runtime::new(
        bar_shape,
        |s, _| canvas(s.clone()).size(80.0, 20.0).fill(BLUE).rotate(0.5),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_box.page_mode();
    rt_box.frame(0.0);
    assert!(
        rt_box.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)),
        "element with both box fill and shape must still open KIND_LAYER when rotated"
    );
}

#[test]
fn svg_export_emits_defs_for_linear_and_radial_shape_gradients() {
    let shape = Shape::new()
        .fill_svg_gradient_with(
            "M0 0 H40 V40 H0 Z M10 10 H30 V30 H10 Z",
            FillRule::EvenOdd,
            Gradient::linear([0.0, 0.0], [40.0, 40.0], [(0.0, RED), (1.0, BLUE)]),
        )
        .rect_gradient(
            [40.0, 0.0, 40.0, 40.0],
            Gradient::radial([60.0, 20.0], 20.0, [(0.0, WHITE), (1.0, BLUE)]),
        );
    let mut rt = Runtime::new(
        shape,
        |s, _| col().size(80.0, 40.0).child(canvas(s.clone()).key("grad").size(80.0, 40.0)),
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    let nodes = rt.export_nodes();
    let node = nodes.iter().find(|n| n.path.ends_with("grad")).expect("grad node");
    assert!(node.inner.contains("<defs>"), "expected <defs> in {}", node.inner);
    assert!(node.inner.contains("<linearGradient id=\"sg0\""), "expected linearGradient in {}", node.inner);
    assert!(node.inner.contains("<radialGradient id=\"sg1\""), "expected radialGradient in {}", node.inner);
    assert!(node.inner.contains("fill=\"url(#sg0)\""), "expected url(#sg0) in {}", node.inner);
    assert!(node.inner.contains("fill-rule=\"evenodd\""), "expected evenodd in {}", node.inner);
    assert!(node.inner.contains("fill=\"url(#sg1)\""), "expected url(#sg1) in {}", node.inner);
}

#[allow(clippy::too_many_arguments)]
fn reference_try_push_rect_gradient(
    out: &mut Vec<crate::render::Instance>,
    rect_px: [f32; 4],
    radii_px: [f32; 4],
    origin: [f32; 2],
    k: [f32; 2],
    gradient: &Gradient,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
) -> bool {
    let [x0, y0, bw, bh] = rect_px;
    let stops: Vec<(f32, [f32; 4])> =
        gradient.stops().iter().map(|&(t, c)| (t, super::premul(c, opacity, srgb))).collect();
    if stops.len() < 2 {
        return true;
    }
    let uv = match gradient.kind() {
        crate::shape::GradientKind::LinearAngle { angle } => {
            let (sin, cos) = angle.sin_cos();
            let (dx, dy) = (sin, -cos);
            let span = (dx.abs() * bw + dy.abs() * bh).max(1e-3);
            [dx / span, dy / span, 0.0, 0.0]
        }
        crate::shape::GradientKind::Radial { center, radius, rotation } if rotation.abs() <= 1e-6 => {
            let cx = (origin[0] + center[0] * k[0]) - x0;
            let cy = (origin[1] + center[1] * k[1]) - y0;
            let rx = (radius[0] * k[0]).max(1e-3);
            let ry = (radius[1] * k[1]).max(1e-3);
            [cx, cy, rx, ry]
        }
        _ => return false,
    };
    let segs = stops.len() - 1;
    for seg in 0..segs {
        let (t0_val, c0) = stops[seg];
        let (t1_val, c1) = stops[seg + 1];
        if c0[3] <= 0.0005 && c1[3] <= 0.0005 {
            continue;
        }
        let t0 = t0_val + if seg > 0 { 2.0 } else { 0.0 };
        let t1 = t1_val + if seg + 1 < segs { 2.0 } else { 0.0 };
        out.push(crate::render::Instance {
            rect: [x0, y0, bw, bh],
            radii: radii_px,
            fill: c0,
            border: c1,
            params: [t0, KIND_RADIAL, 0.0, t1],
            uv,
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        });
    }
    true
}

#[test]
fn try_push_rect_gradient_and_premul_stops_match_vec_reference_bit_for_bit() {
    let make_stops = |n: usize| -> Vec<(f32, Color)> {
        (0..n)
            .map(|i| {
                let t = if n <= 1 { 0.0 } else { i as f32 / (n - 1) as f32 };
                let a = if i % 4 == 2 { 0.0 } else { 0.25 + 0.75 * t };
                (t, Color { r: 1.0 - t, g: (t * 0.7).min(1.0), b: t, a })
            })
            .collect()
    };

    let gradients = [
        Gradient::linear_angle(PI, []),
        Gradient::linear([0.0, 0.0], [10.0, 0.0], []),
        Gradient::linear_angle(PI, [(0.3, RED)]),
        Gradient::vertical(RED, BLUE),
        Gradient::vertical(Color::TRANSPARENT, Color::TRANSPARENT),
        Gradient::linear_angle(0.75, make_stops(3)),
        Gradient::linear_angle(FRAC_PI_2, make_stops(5)),
        Gradient::radial([30.0, 25.0], [18.0, 12.0], make_stops(2)),
        Gradient::radial([30.0, 25.0], 20.0, make_stops(8)),
        Gradient::linear_angle(PI, make_stops(9)),
        Gradient::linear_angle(PI, make_stops(12)),
        Gradient::linear([0.0, 0.0], [60.0, 40.0], [(0.0, RED), (1.0, BLUE)]),
        Gradient::radial([30.0, 25.0], [18.0, 12.0], [(0.0, RED), (1.0, BLUE)]).rotated(0.5, [30.0, 25.0]),
    ];

    let rect_px = [12.0, 18.0, 64.0, 40.0];
    let radii_px = [4.0, 6.0, 2.0, 8.0];
    let origin = [10.0, 14.0];
    let k = [2.0, 2.0];
    let clip = [0.0, 0.0, 200.0, 200.0];
    let fade = [0.0, 0.0, 0.0, 0.0];

    for grad in &gradients {
        for &opacity in &[0.0f32, 0.65, 1.0] {
            for &srgb in &[false, true] {
                let mut got = Vec::new();
                let mut want = Vec::new();
                let got_ok = super::try_push_rect_gradient(
                    &mut got, rect_px, radii_px, origin, k, grad, opacity, srgb, clip, fade,
                );
                let want_ok = reference_try_push_rect_gradient(
                    &mut want, rect_px, radii_px, origin, k, grad, opacity, srgb, clip, fade,
                );
                assert_eq!(got_ok, want_ok, "return mismatch for len={}", grad.stops().len());
                assert_eq!(got.len(), want.len(), "instance count mismatch for len={}", grad.stops().len());
                for (a, b) in got.iter().zip(&want) {
                    assert_eq!(
                        bytemuck::bytes_of(a),
                        bytemuck::bytes_of(b),
                        "bit mismatch for len={} opacity={opacity} srgb={srgb}",
                        grad.stops().len(),
                    );
                }

                let ps = super::premul_stops(grad, opacity, srgb);
                let expect_inline = grad.stops().len() <= super::INLINE_PREMUL_STOPS;
                assert_eq!(matches!(ps, super::PremulStops::Inline { .. }), expect_inline);
                let ref_ps: Vec<(f32, [f32; 4])> =
                    grad.stops().iter().map(|&(t, c)| (t, super::premul(c, opacity, srgb))).collect();
                assert_eq!(ps.as_slice().len(), ref_ps.len());
                for (&(gt, gc), &(wt, wc)) in ps.as_slice().iter().zip(&ref_ps) {
                    assert_eq!(gt.to_bits(), wt.to_bits());
                    assert_eq!(gc.map(f32::to_bits), wc.map(f32::to_bits));
                }
            }
        }
    }

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
