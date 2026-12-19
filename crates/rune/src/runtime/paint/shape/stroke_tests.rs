use std::cell::Cell;
use std::f32::consts::FRAC_PI_4;

use super::{RectSnap, push_expanded_stroke, push_shape, push_stroke_segments, push_triangles};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, KIND_SEGMENT, STOP_FADE_BIAS};
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::pixel_snap::quantize_px;
use crate::{Color, Env, LineCap, LineJoin, Runtime, Shape, StrokeStyle, canvas, el};

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    assert_eq!(scene.needs_gpu(), None, "expanded vector stroke must be CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

fn render_shape(shape: Shape, w: f32, h: f32) -> (Runtime<(Shape, f32, f32)>, Vec<u8>) {
    let mut rt = Runtime::new(
        (shape, w, h),
        |(s, w, h), _| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(canvas(s.clone()).size(*w, *h))
        },
        (w, h),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let px = cpu_render(&rt, w, h, 1.0);
    (rt, px)
}

#[test]
fn translucent_polyline_and_self_crossing_stroke_do_not_double_blend() {
    let half_white = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };

    // Unstyled Op::Stroke L-corner with translucent stroke color (element opacity = 1.0).
    let corner = Shape::new().stroke([[8.0, 24.0], [24.0, 24.0], [24.0, 40.0]], 10.0, half_white);
    let (rt, px) = render_shape(corner, 48.0, 48.0);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));
    let leg = rgba_at(&px, 48, 13, 24);
    let joint = rgba_at(&px, 48, 24, 24);
    assert!(leg[0] > 50 && leg[0] < 220, "expected translucent leg pixel, got {leg:?}");
    assert_eq!(joint, leg, "joint must match straight leg without alpha double-blending");

    // Self-crossing styled bowtie with translucent stroke color.
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let bowtie = Shape::new().stroke_styled(
        [[8.0, 8.0], [40.0, 40.0], [40.0, 8.0], [8.0, 40.0]],
        false,
        8.0,
        style,
        half_white,
    );
    let (_, bpx) = render_shape(bowtie, 48.0, 48.0);
    let arm = rgba_at(&bpx, 48, 14, 14);
    let cross = rgba_at(&bpx, 48, 24, 24);
    assert!(arm[0] > 50 && arm[0] < 220, "expected translucent arm pixel, got {arm:?}");
    assert_eq!(cross, arm, "self-crossing must not double-blend");
}

#[test]
fn opaque_solid_butt_and_round_stay_on_segment_fast_path() {
    let opaque = Shape::new()
        .stroke([[4.0, 12.0], [20.0, 12.0], [20.0, 28.0]], 3.0, Color::WHITE)
        .line([4.0, 32.0], [28.0, 32.0], 2.0, LineCap::Butt, Color::WHITE);
    let (rt, _) = render_shape(opaque, 40.0, 40.0);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 3);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
}

#[test]
fn square_cap_miter_bevel_and_dashes_render_expected_pixels() {
    // Square cap extends 5 px past x = 30 to x = 35; Butt stops at x = 30.
    let sq_shape = Shape::new().line([14.0, 20.0], [30.0, 20.0], 10.0, LineCap::Square, Color::WHITE);
    let butt_shape = Shape::new().line([14.0, 20.0], [30.0, 20.0], 10.0, LineCap::Butt, Color::WHITE);
    let (_, sq_px) = render_shape(sq_shape, 48.0, 40.0);
    let (_, butt_px) = render_shape(butt_shape, 48.0, 40.0);
    assert_eq!(rgba_at(&sq_px, 48, 33, 17)[0], 255, "square cap outer corner lit");
    assert_eq!(rgba_at(&butt_px, 48, 33, 17)[0], 0, "butt cap misses past endpoint");

    // Miter vs Bevel corner at (24, 16) turning down (outer tip near (29, 11) for width = 12).
    let pts = [[8.0, 16.0], [24.0, 16.0], [24.0, 36.0]];
    let miter = Shape::new().stroke_styled(
        pts,
        false,
        12.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter),
        Color::WHITE,
    );
    let bevel = Shape::new().stroke_styled(
        pts,
        false,
        12.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel),
        Color::WHITE,
    );
    let (_, m_px) = render_shape(miter, 48.0, 48.0);
    let (_, b_px) = render_shape(bevel, 48.0, 48.0);
    assert_eq!(rgba_at(&m_px, 48, 28, 12)[0], 255, "miter corner lit");
    assert_eq!(rgba_at(&b_px, 48, 28, 12)[0], 0, "bevel cuts off outer corner");

    // Dashed stroke [8, 8] along x = 4..44 leaves a clear gap around x = 16.
    let dashed = Shape::new().stroke_styled(
        [[4.0, 12.0], [44.0, 12.0]],
        false,
        4.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([8.0, 8.0]),
        Color::WHITE,
    );
    let (_, d_px) = render_shape(dashed, 48.0, 24.0);
    assert_eq!(rgba_at(&d_px, 48, 8, 12)[0], 255, "first dash lit");
    assert_eq!(rgba_at(&d_px, 48, 16, 12)[0], 0, "first gap empty");
    assert_eq!(rgba_at(&d_px, 48, 24, 12)[0], 255, "second dash lit");
}

#[test]
fn single_fading_styled_stroke_needs_no_layer_and_exports_svg_attrs() {
    let style = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Miter)
        .with_miter_limit(6.0)
        .with_dash_array([5.0, 3.0])
        .with_dash_offset(2.0);
    let shape = Shape::new().stroke_styled(
        [[4.0, 4.0], [28.0, 4.0], [28.0, 28.0]],
        false,
        4.0,
        style,
        Color::WHITE,
    );
    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(40.0, 40.0).child(canvas(s.clone()).key("st").size(40.0, 40.0).opacity(0.5)),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);
    assert!(
        !rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)),
        "single styled stroke is non-overlapping and needs no fade layer"
    );
    let nodes = rt.export_nodes();
    let st = nodes.iter().find(|n| n.path.ends_with("st")).expect("st node");
    assert!(st.inner.contains(r#"stroke-linecap="square""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-linejoin="miter""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-miterlimit="6""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-dasharray="5 3""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-dashoffset="2""#), "svg: {}", st.inner);
}

fn push_stroke_segments_legacy(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    hw: f32,
    round: bool,
    quantize: bool,
    at: &impl Fn([f32; 2]) -> [f32; 2],
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if !hw.is_finite() || hw <= 0.0 {
        return;
    }
    let raw_pad = hw.max(0.5) + 1.0;
    let pad = if quantize && raw_pad < 131_072.0 { (raw_pad * 64.0).ceil() / 64.0 } else { raw_pad };
    let n = points.len();
    let count = if closed { n } else { n - 1 };
    let cap_flag = if round { 1.0 } else { 0.0 };
    for i in 0..count {
        let (a, b) = (at(points[i]), at(points[(i + 1) % n]));
        let (x0, y0) = (a[0].min(b[0]) - pad, a[1].min(b[1]) - pad);
        out.push(Instance {
            rect: [x0, y0, a[0].max(b[0]) + pad - x0, a[1].max(b[1]) + pad - y0],
            radii: [a[0], a[1], b[0], b[1]],
            fill,
            border: [0.0; 4],
            params: [hw, KIND_SEGMENT, cap_flag, 1.0],
            uv: [0.0; 4],
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        });
    }
}

fn push_expanded_stroke_baseline(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let raw_width_px = width * stroke_k_px;
    if !raw_width_px.is_finite()
        || raw_width_px <= 0.0
        || !origin[0].is_finite()
        || !origin[1].is_finite()
        || !k[0].is_finite()
        || !k[1].is_finite()
    {
        return;
    }
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
    if eff_fill[3] <= 0.0005 {
        return;
    }
    let local_px: Vec<[f32; 2]> = points
        .iter()
        .map(|&[px, py]| {
            if quantize {
                [quantize_px(px * k[0]), quantize_px(py * k[1])]
            } else {
                [px * k[0], py * k[1]]
            }
        })
        .collect();
    let dev_style = style.scaled(stroke_k_px);
    let (verts, tris) = crate::shape::expand_stroke(&local_px, closed, width_px, &dev_style);
    if tris.is_empty() {
        return;
    }
    let to_window = |p: [f32; 2]| {
        let q = [origin[0] + p[0], origin[1] + p[1]];
        match turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    };
    push_triangles(out, &verts, &tris, true, to_window, |_| eff_fill, clip, fade);
}

fn instance_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

fn shape_transform(
    origin: [f32; 2],
    k: [f32; 2],
    quantize: bool,
    direct_turn: Option<(f32, [f32; 2])>,
) -> impl Fn([f32; 2]) -> [f32; 2] {
    let turn_sc = direct_turn.map(|(angle, pivot)| {
        let (sin, cos) = angle.sin_cos();
        (sin, cos, pivot)
    });
    move |p: [f32; 2]| {
        let q = if quantize {
            [origin[0] + quantize_px(p[0] * k[0]), origin[1] + quantize_px(p[1] * k[1])]
        } else {
            [origin[0] + p[0] * k[0], origin[1] + p[1] * k[1]]
        };
        match turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    }
}

#[test]
fn push_stroke_segments_matches_legacy_bytes_across_matrix() {
    let sparkline: Vec<[f32; 2]> = (0..64)
        .map(|i| {
            let x = i as f32 * 2.375;
            let y = 18.25 + ((i as f32) * 0.41).sin() * 11.5;
            [x, y]
        })
        .collect();
    let point_sets: [(&str, &[[f32; 2]]); 7] = [
        ("single", &[[3.5, 4.5]]),
        ("two_pts", &[[1.25, -3.5], [14.75, 9.125]]),
        (
            "polyline",
            &[
                [0.0, 12.25],
                [7.333_333_5, 4.5],
                [15.625, 19.75],
                [23.125, -2.5],
                [31.875, 8.125],
                [40.0, 11.0],
            ],
        ),
        (
            "repeated_interior",
            &[
                [2.0, 3.0],
                [2.0, 3.0],
                [10.25, 4.75],
                [10.25, 4.75],
                [10.25, 4.75],
                [18.5, -1.25],
            ],
        ),
        ("repeated_closure_endpoint", &[[1.5, 2.5], [12.5, 2.5], [12.5, 9.5], [1.5, 2.5]]),
        ("zero_length_dot", &[[5.25, 7.75], [5.25, 7.75]]),
        ("sparkline_64", &sparkline),
    ];
    let transforms: [(&str, [f32; 2], [f32; 2], bool, Option<(f32, [f32; 2])>); 7] = [
        ("quantized_1x", [3.0, 5.0], [1.0, 1.0], true, None),
        ("quantized_1_25x", [3.333_333_3, 7.625], [1.25, 1.25], true, None),
        ("quantized_1_5x_aniso", [0.125, -2.75], [1.5, 1.333_333_4], true, None),
        ("quantized_2x", [11.5, 4.25], [2.0, 2.0], true, None),
        ("exact_fractional", [3.333_333_3, 7.625], [1.25, 1.75], false, None),
        ("rotated_0_73", [4.5, 6.25], [1.25, 1.25], false, Some((0.73, [25.5, 18.25]))),
        ("rotated_frac_pi_4", [-3.25, 8.5], [1.5, 1.5], false, Some((FRAC_PI_4, [16.0, 16.0]))),
    ];
    let half_widths = [
        0.0f32,
        -0.5,
        f32::NAN,
        f32::INFINITY,
        0.125,
        0.25,
        0.5,
        0.75,
        1.5,
        6.25,
        131_072.0,
    ];
    let fill = [0.85, 0.45, 0.2, 1.0];
    let clip = [2.5, 3.25, 198.75, 94.5];
    let fades = [
        [0.0; 4],
        [12.0, 8.0, 16.0, 4.0],
        [-10.0, 6.0, STOP_FADE_BIAS + 14.0, -4.5],
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for &(pts_name, pts) in &point_sets {
        for closed in [false, true] {
            for round in [false, true] {
                for &(tx_name, origin, k, quantize, turn) in &transforms {
                    let at = shape_transform(origin, k, quantize, turn);
                    for &hw in &half_widths {
                        for &fade in &fades {
                            actual.clear();
                            expected.clear();
                            push_stroke_segments(
                                &mut actual,
                                pts,
                                closed,
                                hw,
                                round,
                                quantize,
                                &at,
                                fill,
                                clip,
                                fade,
                            );
                            push_stroke_segments_legacy(
                                &mut expected,
                                pts,
                                closed,
                                hw,
                                round,
                                quantize,
                                &at,
                                fill,
                                clip,
                                fade,
                            );
                            assert_eq!(
                                instance_bytes(&actual),
                                instance_bytes(&expected),
                                "byte mismatch for {pts_name} closed={closed} round={round} tx={tx_name} hw={hw} fade={fade:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    for closed in [false, true] {
        actual.clear();
        let at = shape_transform([0.0, 0.0], [1.0, 1.0], true, None);
        push_stroke_segments(&mut actual, &[], closed, 1.0, true, true, &at, fill, clip, [0.0; 4]);
        assert!(actual.is_empty());
    }
}

#[test]
fn push_stroke_segments_non_finite_endpoints_match_legacy_bytes() {
    let non_finite = [("nan", f32::NAN), ("inf", f32::INFINITY), ("neg_inf", f32::NEG_INFINITY)];
    let transforms: [(&str, [f32; 2], [f32; 2], bool, Option<(f32, [f32; 2])>); 3] = [
        ("quantized_1_25x", [3.333_333_3, 7.625], [1.25, 1.25], true, None),
        ("exact_fractional", [3.333_333_3, 7.625], [1.25, 1.75], false, None),
        ("rotated_0_73", [4.5, 6.25], [1.25, 1.25], false, Some((0.73, [25.5, 18.25]))),
    ];
    let fill = [0.85, 0.45, 0.2, 1.0];
    let clip = [2.5, 3.25, 198.75, 94.5];
    let fade = [12.0, 8.0, 16.0, 4.0];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (nf_name, nf) in non_finite {
        let first_x = [[nf, 4.5], [10.25, 12.75], [22.5, 8.0]];
        let first_y = [[2.5, nf], [10.25, 12.75], [22.5, 8.0]];
        let interior_x = [[2.5, 4.5], [nf, 12.75], [22.5, 8.0]];
        let interior_y = [[2.5, 4.5], [10.25, nf], [22.5, 8.0]];
        let last_x = [[2.5, 4.5], [10.25, 12.75], [nf, 8.0]];
        let last_y = [[2.5, 4.5], [10.25, 12.75], [22.5, nf]];
        let first_and_last = [[nf, 4.5], [10.25, 12.75], [nf, nf]];
        let single = [[nf, 4.5]];
        let cases: [(&str, &[[f32; 2]]); 8] = [
            ("first_x", &first_x),
            ("first_y", &first_y),
            ("interior_x", &interior_x),
            ("interior_y", &interior_y),
            ("last_x", &last_x),
            ("last_y", &last_y),
            ("first_and_last", &first_and_last),
            ("single", &single),
        ];
        for (case_name, pts) in cases {
            for closed in [false, true] {
                let expected_count = if closed { pts.len() } else { pts.len() - 1 };
                for round in [false, true] {
                    for (tx_name, origin, k, quantize, turn) in transforms {
                        let at = shape_transform(origin, k, quantize, turn);
                        for hw in [0.25f32, 1.5] {
                            actual.clear();
                            expected.clear();
                            push_stroke_segments(
                                &mut actual, pts, closed, hw, round, quantize, &at, fill, clip,
                                fade,
                            );
                            push_stroke_segments_legacy(
                                &mut expected, pts, closed, hw, round, quantize, &at, fill, clip,
                                fade,
                            );
                            assert_eq!(
                                actual.len(),
                                expected_count,
                                "count mismatch for {nf_name}/{case_name} closed={closed}"
                            );
                            assert_eq!(
                                instance_bytes(&actual),
                                instance_bytes(&expected),
                                "byte mismatch for {nf_name}/{case_name} closed={closed} round={round} tx={tx_name} hw={hw}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn push_stroke_segments_transforms_each_vertex_once() {
    let pts = [
        [1.0, 2.0],
        [4.5, 6.25],
        [9.0, 3.5],
        [14.25, 11.0],
        [18.0, 7.5],
        [22.5, 13.75],
        [27.0, 5.0],
        [31.25, 9.25],
    ];
    let fill = [1.0; 4];
    let clip = [0.0, 0.0, 100.0, 100.0];
    let fade = [4.0, 4.0, 4.0, 4.0];

    let count_calls = |slice: &[[f32; 2]], closed: bool, hw: f32| -> (usize, Vec<Instance>) {
        let calls = Cell::new(0usize);
        let at = |p: [f32; 2]| {
            calls.set(calls.get() + 1);
            [p[0] * 1.25 + 3.0, p[1] * 1.25 + 5.0]
        };
        let mut out = Vec::new();
        push_stroke_segments(&mut out, slice, closed, hw, true, true, &at, fill, clip, fade);
        (calls.get(), out)
    };

    let (open_calls, open_out) = count_calls(&pts, false, 1.0);
    assert_eq!(open_calls, pts.len(), "open stroke transforms each vertex once (n, not 2*(n-1))");
    assert_eq!(open_out.len(), pts.len() - 1);

    let (closed_calls, closed_out) = count_calls(&pts, true, 1.0);
    assert_eq!(closed_calls, pts.len(), "closed stroke reuses first vertex on closure (n, not 2*n)");
    assert_eq!(closed_out.len(), pts.len());

    let (two_open_calls, two_open_out) = count_calls(&pts[..2], false, 1.0);
    assert_eq!(two_open_calls, 2);
    assert_eq!(two_open_out.len(), 1);

    let (two_closed_calls, two_closed_out) = count_calls(&pts[..2], true, 1.0);
    assert_eq!(two_closed_calls, 2);
    assert_eq!(two_closed_out.len(), 2);

    let (one_open_calls, one_open_out) = count_calls(&pts[..1], false, 1.0);
    assert_eq!(one_open_calls, 0);
    assert!(one_open_out.is_empty());

    let (one_closed_calls, one_closed_out) = count_calls(&pts[..1], true, 1.0);
    assert_eq!(one_closed_calls, 1);
    assert_eq!(one_closed_out.len(), 1);

    let (zero_hw_calls, zero_hw_out) = count_calls(&pts, false, 0.0);
    assert_eq!(zero_hw_calls, 0);
    assert!(zero_hw_out.is_empty());
}

#[test]
fn push_shape_stroke_paths_and_translucent_fallback_match_expected_emission() {
    let pts = vec![
        [4.0, 12.25],
        [11.5, 6.75],
        [11.5, 6.75],
        [22.75, 19.5],
        [34.125, 9.0],
    ];
    let opaque = Color { r: 0.25, g: 0.7, b: 0.95, a: 1.0 };
    let translucent = Color { r: 0.25, g: 0.7, b: 0.95, a: 0.5 };
    let clip = [1.0, 2.0, 120.0, 80.0];
    let fade = [6.0, 0.0, 8.0, 0.0];

    let configs: [([f32; 2], [f32; 2], f32, RectSnap, Option<(f32, [f32; 2])>); 4] = [
        (
            [3.25, 5.5],
            [1.25, 1.25],
            1.25,
            RectSnap::Window { origin_pt: None, s: 1.25, rigid: [0.0, 0.0], shift: [0.0, 0.0] },
            None,
        ),
        (
            [2.125, 4.75],
            [1.5, 1.5],
            1.5,
            RectSnap::Exact { origin: [2.125, 4.75] },
            None,
        ),
        (
            [6.0, 8.0],
            [1.25, 1.25],
            1.25,
            RectSnap::Window { origin_pt: None, s: 1.25, rigid: [0.0, 0.0], shift: [0.0, 0.0] },
            Some((0.65, [24.0, 18.0])),
        ),
        (
            [0.5, 1.5],
            [1.0, 1.0],
            1.0,
            RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] },
            None,
        ),
    ];

    let round_style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let butt_bevel = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let butt_miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);

    for (origin, k, stroke_k_px, rect_snap, direct_turn) in configs {
        let quantize = direct_turn.is_none() && !matches!(rect_snap, RectSnap::Exact { .. });
        let at = shape_transform(origin, k, quantize, direct_turn);
        for closed in [false, true] {
            for cap in [LineCap::Butt, LineCap::Round] {
                for width in [0.25f32, 1.75] {
                    let shape = Shape::new().stroke_with(pts.clone(), closed, width, cap, opaque);
                    let mut actual = Vec::new();
                    push_shape(
                        &mut actual,
                        &shape,
                        origin,
                        k,
                        stroke_k_px,
                        stroke_k_px,
                        rect_snap,
                        direct_turn,
                        1.0,
                        false,
                        clip,
                        fade,
                        None,
                    );
                    let mut expected = Vec::new();
                    push_stroke_segments_legacy(
                        &mut expected,
                        &pts,
                        closed,
                        width * stroke_k_px * 0.5,
                        cap == LineCap::Round,
                        quantize,
                        &at,
                        premul(opaque, 1.0, false),
                        clip,
                        fade,
                    );
                    assert_eq!(instance_bytes(&actual), instance_bytes(&expected));
                    assert!(actual.iter().all(|i| i.kind() == Some(crate::render::Kind::Segment)));
                }
            }
        }

        // Styled solid round stroke and single-segment translucent open Butt stroke stay byte-identical.
        let styled_closed = Shape::new().stroke_styled(pts.clone(), true, 1.5, round_style.clone(), opaque);
        let mut actual_styled = Vec::new();
        push_shape(
            &mut actual_styled,
            &styled_closed,
            origin,
            k,
            stroke_k_px,
            stroke_k_px,
            rect_snap,
            direct_turn,
            1.0,
            false,
            clip,
            fade,
            None,
        );
        let mut expected_styled = Vec::new();
        push_stroke_segments_legacy(
            &mut expected_styled,
            &pts,
            true,
            1.5 * stroke_k_px * 0.5,
            true,
            quantize,
            &at,
            premul(opaque, 1.0, false),
            clip,
            fade,
        );
        assert_eq!(instance_bytes(&actual_styled), instance_bytes(&expected_styled));

        let single_translucent =
            Shape::new().stroke_styled(pts[..2].to_vec(), false, 0.4, butt_miter.clone(), translucent);
        let mut actual_single = Vec::new();
        push_shape(
            &mut actual_single,
            &single_translucent,
            origin,
            k,
            stroke_k_px,
            stroke_k_px,
            rect_snap,
            direct_turn,
            1.0,
            false,
            clip,
            fade,
            None,
        );
        let mut expected_single = Vec::new();
        push_stroke_segments_legacy(
            &mut expected_single,
            &pts[..2],
            false,
            0.4 * stroke_k_px * 0.5,
            false,
            quantize,
            &at,
            premul(translucent, 1.0, false),
            clip,
            fade,
        );
        assert_eq!(instance_bytes(&actual_single), instance_bytes(&expected_single));

        // Translucent multi-segment strokes stay byte-for-byte identical to the direct
        // `push_expanded_stroke` baseline across open/closed paths, caps/joins, and hairlines.
        let turn_sc = direct_turn.map(|(angle, pivot)| {
            let (sin, cos) = angle.sin_cos();
            (sin, cos, pivot)
        });
        let translucent_fill = premul(translucent, 1.0, false);
        for closed in [false, true] {
            for width in [0.4f32, 4.0] {
                let expanded_cases = [
                    (
                        "stroke_round",
                        Shape::new().stroke_with(pts.clone(), closed, width, LineCap::Round, translucent),
                        &round_style,
                    ),
                    (
                        "stroke_butt",
                        Shape::new().stroke_with(pts.clone(), closed, width, LineCap::Butt, translucent),
                        &butt_bevel,
                    ),
                    (
                        "styled_round",
                        Shape::new().stroke_styled(pts.clone(), closed, width, round_style.clone(), translucent),
                        &round_style,
                    ),
                    (
                        "styled_butt_miter",
                        Shape::new().stroke_styled(pts.clone(), closed, width, butt_miter.clone(), translucent),
                        &butt_miter,
                    ),
                ];
                for (name, translucent_shape, style) in expanded_cases {
                    let mut expanded = Vec::new();
                    push_shape(
                        &mut expanded, &translucent_shape, origin, k, stroke_k_px, stroke_k_px,
                        rect_snap, direct_turn, 1.0, false, clip, fade, None,
                    );
                    let mut direct = Vec::new();
                    push_expanded_stroke(
                        &mut direct, &pts, closed, width, style, origin, k, stroke_k_px, quantize,
                        turn_sc, translucent_fill, clip, fade,
                    );
                    let mut baseline = Vec::new();
                    push_expanded_stroke_baseline(
                        &mut baseline, &pts, closed, width, style, origin, k, stroke_k_px,
                        quantize, turn_sc, translucent_fill, clip, fade,
                    );
                    assert_eq!(
                        expanded.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(),
                        0,
                        "translucent {name} closed={closed} width={width} must not emit KIND_SEGMENT"
                    );
                    assert!(
                        expanded.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)),
                        "translucent {name} closed={closed} width={width} must keep KIND_TRIANGLE expansion"
                    );
                    assert_eq!(
                        instance_bytes(&expanded),
                        instance_bytes(&direct),
                        "translucent {name} closed={closed} width={width} must match direct push_expanded_stroke bytes"
                    );
                    assert_eq!(
                        instance_bytes(&expanded),
                        instance_bytes(&baseline),
                        "translucent {name} closed={closed} width={width} must match baseline expanded stroke bytes"
                    );
                }
            }
        }
    }
}