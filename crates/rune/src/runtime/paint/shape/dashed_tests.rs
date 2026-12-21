#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::super::stroke::{clear_stroke_cache, stroke_cache_stats};
use super::super::{RectSnap, push_expanded_stroke, push_shape};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::Instance;
use crate::runtime::paint::blend::premul;
use crate::{
    Color, Cx, El, Env, LineCap, LineJoin, Runtime, ScrollSpec, Shape, StrokeStyle, canvas, col, el,
};

fn instance_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), None, "dashed stroke must remain CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

fn render_shape(shape: Shape, w: f32, h: f32, scale: f32) -> (Runtime<(Shape, f32, f32)>, Vec<u8>) {
    let mut rt = Runtime::new(
        (shape, w, h),
        |(s, w, h), _| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(canvas(s.clone()).size(*w, *h))
        },
        (w, h),
        Env::new(true, scale),
    );
    rt.frame(0.0);
    let px = cpu_render(&rt, w, h, scale);
    (rt, px)
}

fn cpu_render_instances(instances: &[Instance], w: u32, h: u32) -> Vec<u8> {
    let rt = Runtime::new(
        (w as f32, h as f32),
        |&(w, h), _| el().size(w, h),
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    let scene = Scene::new(instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, w, h)).expect("CPU paint succeeds");
    buf
}

#[test]
fn opaque_straight_dashed_lines_emit_segments_matching_hand_rolled_segments() {
    clear_stroke_cache();
    let clip = [0.0, 0.0, 200.0, 80.0];
    let fade = [0.0; 4];

    for cap in [LineCap::Butt, LineCap::Round] {
        for join in [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round] {
            for scale in [1.0f32, 1.25, 2.0] {
                let style = StrokeStyle::new()
                    .with_cap(cap)
                    .with_join(join)
                    .with_dash_array([8.0, 4.0]);
                let styled = Shape::new().stroke_styled(
                    [[4.0, 12.0], [40.0, 12.0]],
                    false,
                    3.0,
                    style,
                    Color::WHITE,
                );
                // 36 pt line with [8, 4] pattern -> dashes at [4..12], [16..24], [28..36].
                let hand = Shape::new()
                    .segment([4.0, 12.0], [12.0, 12.0], 3.0, cap, Color::WHITE)
                    .segment([16.0, 12.0], [24.0, 12.0], 3.0, cap, Color::WHITE)
                    .segment([28.0, 12.0], [36.0, 12.0], 3.0, cap, Color::WHITE);

                let snap = RectSnap::Window {
                    origin_pt: None,
                    s: scale,
                    rigid: [0.0, 0.0],
                    shift: [0.0, 0.0],
                };
                let mut styled_out = Vec::new();
                let flags = push_shape(
                    &mut styled_out,
                    &styled,
                    [2.0, 3.0],
                    [scale, scale],
                    scale,
                    scale,
                    snap,
                    None,
                    1.0,
                    false,
                    clip,
                    fade,
                    None,
                );
                let mut hand_out = Vec::new();
                let hand_flags = push_shape(
                    &mut hand_out,
                    &hand,
                    [2.0, 3.0],
                    [scale, scale],
                    scale,
                    scale,
                    snap,
                    None,
                    1.0,
                    false,
                    clip,
                    fade,
                    None,
                );

                assert_eq!(styled_out.len(), 3, "cap={cap:?} join={join:?} scale={scale}");
                assert!(styled_out.iter().all(|i| i.kind() == Some(crate::render::Kind::Segment)));
                assert_eq!(flags, hand_flags, "shift flags must match hand-rolled segments");
                assert_eq!(
                    instance_bytes(&styled_out),
                    instance_bytes(&hand_out),
                    "cap={cap:?} join={join:?} scale={scale}: dashed stroke must match hand-rolled Shape::segment bytes"
                );
            }
        }
    }
    assert_eq!(stroke_cache_stats(), (0, 0), "straight dashed lines must not touch STROKE_CACHE");
}

#[test]
fn opaque_dashed_offset_odd_array_zero_gap_and_round_dots_emit_segments() {
    clear_stroke_cache();

    // Positive & negative equivalent offsets modulo period 6 ([4, 2] on x=4..22).
    let s_pos = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([4.0, 2.0])
        .with_dash_offset(4.0);
    let s_neg = s_pos.clone().with_dash_offset(-2.0);
    let (rt_pos, px_pos) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [22.0, 12.0]], false, 4.0, s_pos, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    let (rt_neg, px_neg) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [22.0, 12.0]], false, 4.0, s_neg, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert!(rt_pos.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Segment)));
    assert_eq!(rt_pos.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    assert_eq!(instance_bytes(&rt_pos.instances), instance_bytes(&rt_neg.instances));
    assert_eq!(px_pos, px_neg);
    assert_eq!(rgba_at(&px_pos, 32, 5, 12)[0], 0, "offset 4 starts inside 2-unit gap");
    assert_eq!(rgba_at(&px_pos, 32, 8, 12)[0], 255, "offset 4 resumes dash at x=6..10");

    // Odd-length dash array [6.0] doubles to [6.0, 6.0].
    let odd = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([6.0]);
    let (rt_odd, px_odd) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [28.0, 12.0]], false, 4.0, odd, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_odd.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);
    assert_eq!(rt_odd.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    assert_eq!(rgba_at(&px_odd, 32, 7, 12)[0], 255);
    assert_eq!(rgba_at(&px_odd, 32, 13, 12)[0], 0);
    assert_eq!(rgba_at(&px_odd, 32, 19, 12)[0], 255);

    // Zero-length gap merging: [4, 0, 4, 4] merges into 8-on, 4-off; [4, 0, 0, 4] stays 4-on, 4-off.
    let merge = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 0.0, 4.0, 4.0]);
    let (rt_m, px_m) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [24.0, 12.0]], false, 4.0, merge, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_m.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);
    assert_eq!(rgba_at(&px_m, 32, 8, 12)[0], 255, "merged 8-unit dash covers x=8");
    assert_eq!(rgba_at(&px_m, 32, 14, 12)[0], 0, "4-unit gap at x=12..16");

    let split = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 0.0, 0.0, 4.0]);
    let (rt_s, px_s) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [20.0, 12.0]], false, 4.0, split, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_s.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);
    assert_eq!(rgba_at(&px_s, 32, 6, 12)[0], 255);
    assert_eq!(rgba_at(&px_s, 32, 10, 12)[0], 0, "[4, 0, 0, 4] must not bridge across 4-unit gap");
    assert_eq!(rgba_at(&px_s, 32, 14, 12)[0], 255);

    // Zero-length Round dots [0.0, 8.0] on x=8..24 -> 3 analytical circular KIND_SEGMENT dots (including trailing dot).
    let dots_round = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Miter)
        .with_dash_array([0.0, 8.0]);
    let (rt_dots, px_dots) = render_shape(
        Shape::new().stroke_styled([[8.0, 12.0], [24.0, 12.0]], false, 4.0, dots_round.clone(), Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    let dot_segs: Vec<&Instance> = rt_dots.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).collect();
    assert_eq!(dot_segs.len(), 3, "expected 3 round dots at x=8, 16, 24");
    assert_eq!(rt_dots.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    for seg in dot_segs {
        assert_eq!([seg.radii[0], seg.radii[1]], [seg.radii[2], seg.radii[3]], "dot has a == b");
        assert_eq!(seg.params[2], 1.0, "dot uses round cap flag");
    }
    assert_eq!(rgba_at(&px_dots, 32, 8, 12)[0], 255);
    assert_eq!(rgba_at(&px_dots, 32, 12, 12)[0], 0);
    assert_eq!(rgba_at(&px_dots, 32, 16, 12)[0], 255);
    assert_eq!(rgba_at(&px_dots, 32, 20, 12)[0], 0);
    assert_eq!(rgba_at(&px_dots, 32, 24, 12)[0], 255);

    // Zero-length Butt dots [0.0, 8.0] produce zero ink and zero segment/triangle instances.
    let dots_butt = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([0.0, 8.0]);
    let (rt_empty, _) = render_shape(
        Shape::new().stroke_styled([[8.0, 12.0], [24.0, 12.0]], false, 4.0, dots_butt, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_empty.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert_eq!(rt_empty.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);

    // Multi-edge dotted polyline with Miter join emits ONLY KIND_SEGMENT dots.
    let (rt_poly_dots, _) = render_shape(
        Shape::new().stroke_styled(
            [[8.0, 8.0], [24.0, 8.0], [24.0, 24.0]],
            false,
            3.0,
            dots_round,
            Color::WHITE,
        ),
        32.0,
        32.0,
        1.0,
    );
    assert_eq!(rt_poly_dots.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 5);
    assert_eq!(rt_poly_dots.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);

    // Microscopic dash exceeding MAX_STROKE_DASH_SEGMENTS falls back cleanly to one solid KIND_SEGMENT.
    let micro = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([1e-3, 1e-3]);
    let (rt_micro, px_micro) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [28.0, 12.0]], false, 4.0, micro, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_micro.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 1);
    assert_eq!(rt_micro.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    assert_eq!(rgba_at(&px_micro, 32, 16, 12)[0], 255);

    assert_eq!(stroke_cache_stats(), (0, 0));
}

#[test]
fn opaque_multi_edge_dashed_polylines_use_segments_and_expand_corner_dashes() {
    clear_stroke_cache();

    // 1. Collinear 3-point polyline with Butt+Miter emits ONLY KIND_SEGMENT.
    let collinear_style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([12.0, 4.0]);
    let (rt_col, _) = render_shape(
        Shape::new().stroke_styled(
            [[4.0, 12.0], [12.0, 12.0], [36.0, 12.0]],
            false,
            4.0,
            collinear_style,
            Color::WHITE,
        ),
        40.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_col.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);
    assert_eq!(rt_col.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);

    // 2. Round cap + Round join around corners keeps straight dashes on KIND_SEGMENT and expands
    // corner-crossing dashes overlap-free into KIND_TRIANGLE (never splitting one dash into meeting segments).
    let round_style = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_dash_array([10.0, 6.0])
        .with_dash_offset(3.0);
    let sq = [[8.0, 8.0], [40.0, 8.0], [40.0, 40.0], [8.0, 40.0]];
    let (rt_rr, _) = render_shape(
        Shape::new().stroke_styled(sq, true, 4.0, round_style, Color::WHITE),
        48.0,
        48.0,
        1.0,
    );
    assert!(
        rt_rr.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Segment)),
        "straight Round dashes on square edges emit KIND_SEGMENT"
    );
    assert!(
        rt_rr.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)),
        "corner-crossing Round dashes stay on overlap-free CPU expansion"
    );

    // 3. L-corner with Butt+Miter where every dash lies strictly on a single straight edge -> ONLY KIND_SEGMENT.
    let no_corner_dash = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([4.0, 4.0]);
    let (rt_clean_l, _) = render_shape(
        Shape::new().stroke_styled(
            [[4.0, 12.0], [24.0, 12.0], [24.0, 32.0]],
            false,
            4.0,
            no_corner_dash,
            Color::WHITE,
        ),
        40.0,
        40.0,
        1.0,
    );
    assert_eq!(rt_clean_l.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 5);
    assert_eq!(rt_clean_l.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);

    // 4. L-corner with Butt+Miter vs Butt+Bevel where ONE dash crosses the corner at (28, 16)
    // while the other dashes stay straight: straight dashes use KIND_SEGMENT, corner uses KIND_TRIANGLE.
    let l_pts = [[4.0, 16.0], [28.0, 16.0], [28.0, 40.0]];
    let miter_style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([8.0, 4.0])
        .with_dash_offset(2.0);
    let bevel_style = miter_style.clone().with_join(LineJoin::Bevel);
    let (rt_miter, px_miter) = render_shape(
        Shape::new().stroke_styled(l_pts, false, 10.0, miter_style.clone(), Color::WHITE),
        48.0,
        48.0,
        1.0,
    );
    let (rt_bevel, px_bevel) = render_shape(
        Shape::new().stroke_styled(l_pts, false, 10.0, bevel_style, Color::WHITE),
        48.0,
        48.0,
        1.0,
    );
    assert!(
        rt_miter.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count() >= 3,
        "straight dashes around a Miter corner must emit KIND_SEGMENT"
    );
    assert!(
        rt_miter.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)),
        "corner-crossing Miter dash must expand to KIND_TRIANGLE"
    );
    assert!(
        rt_bevel.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count() >= 3
            && rt_bevel.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)),
        "corner-crossing Bevel dash must keep straight dashes on KIND_SEGMENT and expand the corner"
    );
    assert_eq!(rgba_at(&px_miter, 48, 31, 12)[0], 255, "Miter outer tip lit");
    assert_eq!(rgba_at(&px_bevel, 48, 31, 12)[0], 0, "Bevel outer corner cut off");

    // Check STROKE_CACHE stayed completely untouched BEFORE running the reference push_expanded_stroke.
    assert_eq!(
        stroke_cache_stats(),
        (0, 0),
        "opaque dashed fast path must not populate STROKE_CACHE"
    );

    // Verify exact pixel parity with push_expanded_stroke on interior miter & straight dash probes.
    let mut exp_insts = Vec::new();
    push_expanded_stroke(
        &mut exp_insts,
        &l_pts,
        false,
        10.0,
        &miter_style,
        [0.0, 0.0],
        [1.0, 1.0],
        1.0,
        true,
        None,
        premul(Color::WHITE, 1.0, false),
        [0.0, 0.0, 48.0, 48.0],
        [0.0; 4],
    );
    let exp_px = cpu_render_instances(&exp_insts, 48, 48);
    for (x, y) in [(7u32, 16u32), (12, 16), (18, 16), (28, 16), (31, 12), (28, 30), (28, 36)] {
        assert_eq!(
            rgba_at(&px_miter, 48, x, y),
            rgba_at(&exp_px, 48, x, y),
            "pixel parity mismatch at ({x}, {y})"
        );
    }

    // 5. Closed square wrap-around miter join at vertex 0 (12, 12) preserved, still zero STROKE_CACHE use.
    clear_stroke_cache();
    let wrap_sq = [[12.0, 12.0], [32.0, 12.0], [32.0, 32.0], [12.0, 32.0]];
    let wrap_style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([10.0, 10.0])
        .with_dash_offset(5.0);
    let (rt_wrap, px_wrap) = render_shape(
        Shape::new().stroke_styled(wrap_sq, true, 8.0, wrap_style, Color::WHITE),
        48.0,
        48.0,
        1.0,
    );
    assert!(rt_wrap.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));
    assert_eq!(rgba_at(&px_wrap, 48, 9, 9)[0], 255, "closed wrap-around miter tip at vertex 0 lit");
    assert_eq!(rgba_at(&px_wrap, 48, 22, 12)[0], 0, "top edge midpoint (22, 12) stays inside gap");
    assert_eq!(stroke_cache_stats(), (0, 0), "closed wrap-around opaque dashed path must not touch STROKE_CACHE");
}

#[test]
fn translucent_nearly_opaque_fade_overlapping_caps_hairlines_and_square_stay_expanded() {
    clear_stroke_cache();
    let clip = [0.0, 0.0, 64.0, 64.0];
    let snap = RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] };

    // 1. Nearly-opaque color (`a = 0.9997 < 1.0`), nearly-opaque inherited opacity (`0.9997 < 1.0`),
    // and active edge fade (`fade != [0.0; 4]`) must all stay on push_expanded_stroke.
    let butt_dash = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([6.0, 4.0]);
    let line_pts = vec![[4.0, 12.0], [44.0, 12.0]];
    let nearly_opaque = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.9997 };
    let cases = [
        ("nearly_opaque_color", nearly_opaque, 1.0f32, [0.0; 4]),
        ("nearly_opaque_opacity", Color::WHITE, 0.9997f32, [0.0; 4]),
        ("active_fade", Color::WHITE, 1.0f32, [4.0, 0.0, 0.0, 0.0]),
    ];
    for (label, color, opacity, fade) in cases {
        let s = Shape::new().stroke_styled(line_pts.clone(), false, 4.0, butt_dash.clone(), color);
        let mut out = Vec::new();
        let flags = push_shape(
            &mut out, &s, [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, snap, None, opacity, false, clip, fade, None,
        );
        assert!(flags.unshiftable && flags.unquantized_tri, "{label}: must be unshiftable/unquantized");
        assert_eq!(out.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0, "{label}: must not emit KIND_SEGMENT");
        assert!(out.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)), "{label}: must expand to KIND_TRIANGLE");
    }

    // 2. Translucent overlapping round caps must expand overlap-free without double-blending.
    let translucent = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };
    let overlap_round = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_dash_array([4.0, 2.0]);
    let (rt_tr, px_tr) = render_shape(
        Shape::new().stroke_styled([[8.0, 24.0], [48.0, 24.0]], false, 10.0, overlap_round.clone(), translucent),
        56.0,
        48.0,
        1.0,
    );
    assert_eq!(rt_tr.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert!(rt_tr.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));
    let center = rgba_at(&px_tr, 56, 7, 24);
    let gap_overlap = rgba_at(&px_tr, 56, 13, 24);
    assert!(center[0] > 50 && center[0] < 220, "expected translucent pixel, got {center:?}");
    assert_eq!(gap_overlap, center, "overlapping translucent round dash caps must not double-blend");

    // 3. Even an opaque Round stroke with overlapping caps (`gap = 2.0 < width = 10.0`) must fall back.
    let (rt_ov, _) = render_shape(
        Shape::new().stroke_styled([[8.0, 24.0], [48.0, 24.0]], false, 10.0, overlap_round, Color::WHITE),
        56.0,
        48.0,
        1.0,
    );
    assert_eq!(rt_ov.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert!(rt_ov.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));

    // 4. Sub-pixel hairlines (`raw_width_px = 0.5 < 1.0`): multi-edge and tight-gap hairlines fall
    // back to overlap-free expansion, while wide-gap straight hairlines stay on KIND_SEGMENT.
    let (rt_hl_multi, _) = render_shape(
        Shape::new().stroke_styled(
            [[4.0, 12.0], [24.0, 12.0], [24.0, 32.0]],
            false,
            0.5,
            butt_dash.clone(),
            Color::WHITE,
        ),
        40.0,
        40.0,
        1.0,
    );
    assert_eq!(rt_hl_multi.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert!(rt_hl_multi.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));

    let tight_butt = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 0.5]);
    let tight_round = StrokeStyle::new().with_cap(LineCap::Round).with_dash_array([4.0, 1.5]);
    for style in [tight_butt, tight_round] {
        let (rt_tight, _) = render_shape(
            Shape::new().stroke_styled([[4.0, 12.0], [44.0, 12.0]], false, 0.5, style, Color::WHITE),
            48.0,
            24.0,
            1.0,
        );
        assert_eq!(rt_tight.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
        assert!(rt_tight.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));
    }

    let wide_round = StrokeStyle::new().with_cap(LineCap::Round).with_dash_array([4.0, 4.0]);
    for style in [butt_dash, wide_round] {
        let (rt_wide, _) = render_shape(
            Shape::new().stroke_styled([[4.0, 12.0], [44.0, 12.0]], false, 0.5, style, Color::WHITE),
            48.0,
            24.0,
            1.0,
        );
        assert!(rt_wide.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Segment)));
        assert_eq!(rt_wide.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    }

    // 5. Inherited element opacity < 1.0 routes to KIND_TRIANGLE.
    let mut rt_op = Runtime::new(
        (),
        |_, _| {
            let style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([6.0, 4.0]);
            let s = Shape::new().stroke_styled([[4.0, 12.0], [44.0, 12.0]], false, 4.0, style, Color::WHITE);
            el().size(48.0, 24.0).child(canvas(s).size(48.0, 24.0).opacity(0.5))
        },
        (48.0, 24.0),
        Env::new(true, 1.0),
    );
    rt_op.frame(0.0);
    assert_eq!(rt_op.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert!(rt_op.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));

    // 6. Opaque LineCap::Square dashed stroke stays bit-identical to push_expanded_stroke.
    let sq_style = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Miter)
        .with_dash_array([6.0, 6.0]);
    let pts = vec![[4.0, 12.0], [40.0, 12.0]];
    let sq_shape = Shape::new().stroke_styled(pts.clone(), false, 4.0, sq_style.clone(), Color::WHITE);
    let mut actual = Vec::new();
    let flags = push_shape(
        &mut actual, &sq_shape, [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, snap, None, 1.0, false, clip, [0.0; 4], None,
    );
    let mut expected = Vec::new();
    push_expanded_stroke(
        &mut expected,
        &pts,
        false,
        4.0,
        &sq_style,
        [0.0, 0.0],
        [1.0, 1.0],
        1.0,
        true,
        None,
        premul(Color::WHITE, 1.0, false),
        clip,
        [0.0; 4],
    );
    assert!(flags.unshiftable && flags.unquantized_tri);
    assert_eq!(actual.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 0);
    assert_eq!(instance_bytes(&actual), instance_bytes(&expected));
    clear_stroke_cache();
}

#[test]
fn fractional_position_dashed_lines_match_segment_and_expanded_pixels() {
    let clip = [0.0, 0.0, 56.0, 40.0];
    let fade = [0.0; 4];

    // 1. Fractional horizontal line & dash array: y = 12.3, width = 3.0 -> edges at y = 10.8..13.8.
    // Compare mid-dash AA side-edge rows (y = 10..=14) and gap pixels against push_expanded_stroke
    // under both quantized Window placement (1/64 px snap) and Exact placement.
    let frac_pts = vec![[4.3, 12.3], [44.3, 12.3]];
    let frac_style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([5.3, 3.7])
        .with_dash_offset(1.1);
    let frac_shape = Shape::new().stroke_styled(frac_pts.clone(), false, 3.0, frac_style.clone(), Color::WHITE);

    for (label, rect_snap, quantize, max_edge_delta) in [
        ("exact", RectSnap::Exact { origin: [0.0, 0.0] }, false, 1u8),
        ("window_quantized", RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] }, true, 3u8),
    ] {
        clear_stroke_cache();
        let mut fast_insts = Vec::new();
        push_shape(
            &mut fast_insts, &frac_shape, [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, rect_snap, None, 1.0, false, clip, fade, None,
        );
        assert!(fast_insts.iter().all(|i| i.kind() == Some(crate::render::Kind::Segment)), "{label}: must emit KIND_SEGMENT");
        assert_eq!(stroke_cache_stats(), (0, 0), "{label}: fast path must not touch STROKE_CACHE");

        let mut exp_insts = Vec::new();
        push_expanded_stroke(
            &mut exp_insts, &frac_pts, false, 3.0, &frac_style, [0.0, 0.0], [1.0, 1.0], 1.0, quantize,
            None, premul(Color::WHITE, 1.0, false), clip, fade,
        );
        let fast_px = cpu_render_instances(&fast_insts, 56, 40);
        let exp_px = cpu_render_instances(&exp_insts, 56, 40);

        // Dash 0 spans x = 4.3..8.5 (probe x = 6), gap 0 spans 8.5..12.2 (probe x = 10),
        // dash 1 spans 12.2..17.5 (probe x = 14).
        for y in 10u32..=14 {
            assert_eq!(rgba_at(&fast_px, 56, 10, y)[0], 0, "{label}: gap pixel (10, {y}) must be empty");
            assert_eq!(rgba_at(&exp_px, 56, 10, y)[0], 0, "{label}: ref gap pixel (10, {y}) must be empty");
            for x in [6u32, 14] {
                let got = rgba_at(&fast_px, 56, x, y)[0];
                let want = rgba_at(&exp_px, 56, x, y)[0];
                assert!(
                    got.abs_diff(want) <= max_edge_delta,
                    "{label}: fractional AA mismatch at ({x}, {y}): got={got}, want={want} (max_delta={max_edge_delta})"
                );
            }
        }
        // Interior solid rows (y = 11, 12) match 255 identically; AA rows (y = 10, 13) are fractional.
        assert_eq!(rgba_at(&fast_px, 56, 6, 11)[0], 255);
        assert_eq!(rgba_at(&fast_px, 56, 6, 12)[0], 255);
        assert!(rgba_at(&fast_px, 56, 6, 10)[0] > 0 && rgba_at(&fast_px, 56, 6, 10)[0] < 255);
        assert!(rgba_at(&fast_px, 56, 6, 13)[0] > 0 && rgba_at(&fast_px, 56, 6, 13)[0] < 255);
    }

    // 2. Exact 3-4-5 diagonal ([4, 6] -> [36, 30], length = 40) across fractional HiDPI scales:
    // matches hand-rolled Shape::segment dashes byte-for-byte in both instances and CPU pixels.
    for cap in [LineCap::Butt, LineCap::Round] {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let styled = Shape::new().stroke_styled(
                [[4.0, 6.0], [36.0, 30.0]],
                false,
                3.0,
                StrokeStyle::new().with_cap(cap).with_dash_array([5.0, 5.0]),
                Color::WHITE,
            );
            let hand = Shape::new()
                .segment([4.0, 6.0], [8.0, 9.0], 3.0, cap, Color::WHITE)
                .segment([12.0, 12.0], [16.0, 15.0], 3.0, cap, Color::WHITE)
                .segment([20.0, 18.0], [24.0, 21.0], 3.0, cap, Color::WHITE)
                .segment([28.0, 24.0], [32.0, 27.0], 3.0, cap, Color::WHITE);
            let (rt_s, px_s) = render_shape(styled, 44.0, 38.0, scale);
            let (rt_h, px_h) = render_shape(hand, 44.0, 38.0, scale);
            assert_eq!(rt_s.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 4);
            assert_eq!(rt_s.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
            assert_eq!(instance_bytes(&rt_s.instances), instance_bytes(&rt_h.instances));
            assert_eq!(px_s, px_h, "diagonal cap={cap:?} scale={scale}: CPU pixels diverged from Shape::segment");
        }
    }
    clear_stroke_cache();
}

#[test]
fn many_distinct_opaque_dashed_strokes_leave_stroke_cache_empty() {
    clear_stroke_cache();
    let clip = [0.0, 0.0, 400.0, 400.0];
    let fade = [0.0; 4];
    let snap = RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] };
    let mut out = Vec::new();

    for idx in 0..64usize {
        let f = idx as f32;
        let straight = Shape::new().stroke_styled(
            [[4.0 + f, 8.0], [120.0 + f, 12.0 + (f * 0.5)]],
            false,
            1.5,
            StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter).with_dash_array([1.5, 3.0]),
            Color::WHITE,
        );
        let dotted = Shape::new().stroke_styled(
            [[4.0, 20.0 + f], [40.0, 20.0 + f], [40.0, 60.0 + f]],
            false,
            1.5,
            StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Miter).with_dash_array([0.0, 3.0]),
            Color::WHITE,
        );
        let corner = Shape::new().stroke_styled(
            [[8.0, 8.0 + f], [48.0, 8.0 + f], [48.0, 48.0 + f]],
            false,
            2.0,
            StrokeStyle::new()
                .with_cap(LineCap::Butt)
                .with_join(LineJoin::Miter)
                .with_dash_array([6.0, 4.0])
                .with_dash_offset(f * 0.25),
            Color::WHITE,
        );
        for shape in [&straight, &dotted, &corner] {
            out.clear();
            push_shape(
                &mut out, shape, [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, snap, None, 1.0, false, clip, fade, None,
            );
            assert!(out.iter().any(|i| i.kind() == Some(crate::render::Kind::Segment)));
        }
    }
    assert_eq!(stroke_cache_stats(), (0, 0), "64 distinct opaque dashed strokes must leave STROKE_CACHE empty");
}

#[test]
fn opaque_dashed_strokes_preserve_paint_keep_strict_scroll_shift_equivalence() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let straight = Shape::new()
            .stroke_styled(
                [[6.0, 10.0], [114.0, 10.0]],
                false,
                1.5,
                StrokeStyle::new()
                    .with_cap(LineCap::Butt)
                    .with_join(LineJoin::Miter)
                    .with_dash_array([3.0, 2.0])
                    .with_dash_offset(0.75),
                Color::WHITE,
            )
            .stroke_styled(
                [[6.0, 22.0], [114.0, 34.0]],
                false,
                2.0,
                StrokeStyle::new()
                    .with_cap(LineCap::Round)
                    .with_join(LineJoin::Round)
                    .with_dash_array([0.0, 5.0]),
                Color { r: 0.3, g: 0.8, b: 1.0, a: 1.0 },
            );
        let corner_hybrid = Shape::new().stroke_styled(
            [[10.0, 8.0], [60.0, 8.0], [60.0, 36.0], [10.0, 36.0]],
            true,
            3.0,
            StrokeStyle::new()
                .with_cap(LineCap::Butt)
                .with_join(LineJoin::Miter)
                .with_dash_array([6.0, 4.0])
                .with_dash_offset(2.0),
            Color { r: 0.95, g: 0.65, b: 0.2, a: 1.0 },
        );
        col()
            .key("scroll")
            .size(160.0, 120.0)
            .fill(Color::BLACK)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(160.0, 480.0)
                    .child(canvas(straight).key("straight").absolute(8.0, 40.0).size(120.0, 44.0))
                    .child(canvas(corner_hybrid).key("hybrid").absolute(8.0, 96.0).size(80.0, 44.0)),
            )
    }

    let vp = (160.0, 120.0);
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;

        assert!(copy.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Segment)));
        assert!(copy.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));

        for step in 0..10 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel(80.0, 60.0, -0.37);
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(
                strict.paint_keep_mismatches(),
                0,
                "scale={scale} step={step}: PaintKeep strict mismatch"
            );
            assert_eq!(
                instance_bytes(&copy.instances),
                instance_bytes(&fresh.instances),
                "scale={scale} step={step}: PaintKeep copy diverged from fresh"
            );
            assert_eq!(
                cpu_render(&copy, vp.0, vp.1, scale),
                cpu_render(&fresh, vp.0, vp.1, scale),
                "scale={scale} step={step}: CPU raster diverged from fresh"
            );
        }
    }
}

#[test]
fn long_clipped_dashed_strokes_stay_dashed_and_bypass_stroke_cache() {
    clear_stroke_cache();
    let line = [[-6_000.0f32, 100.0], [7_000.0, 100.0]];

    // Exact #11067 repro on opaque KIND_SEGMENT path.
    let opaque_style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([2.0, 4.0]);
    let (rt, px) = render_shape(
        Shape::new().stroke_styled(line, false, 1.0, opaque_style, Color::WHITE),
        1500.0,
        200.0,
        1.0,
    );
    let seg_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count();
    let tri_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count();
    assert!((248..=260).contains(&seg_count), "expected ~252 visible dashes, got {seg_count}");
    assert_eq!(tri_count, 0);
    assert!(rgba_at(&px, 1500, 12, 100)[0] > 80 && rgba_at(&px, 1500, 15, 100)[0] < 10);
    assert_eq!(stroke_cache_stats(), (0, 0));

    // Translucent and Square-cap paths (KIND_TRIANGLE) stay dashed and never pollute STROKE_CACHE.
    for (cap, color) in [
        (LineCap::Butt, Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 }),
        (LineCap::Square, Color::WHITE),
    ] {
        clear_stroke_cache();
        let st = StrokeStyle::new().with_cap(cap).with_dash_array([2.0, 4.0]);
        let (rt_t, px_t) = render_shape(Shape::new().stroke_styled(line, false, 1.0, st, color), 1500.0, 200.0, 1.0);
        assert!(rt_t.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count() > 200);
        assert!(rgba_at(&px_t, 1500, 12, 100)[0] > 30 && rgba_at(&px_t, 1500, 15, 100)[0] < 10);
        assert_eq!(stroke_cache_stats(), (0, 0), "clipped dashed mesh must bypass STROKE_CACHE");
    }

    // Directly rotated long dashed stroke without `.clip()` still culls to viewport via Runtime.
    let rot_shape = Shape::new().stroke_styled(
        [[-30_000.0, 100.0], [30_000.0, 100.0]], false, 2.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([2.0, 4.0]), Color::WHITE,
    );
    let mut rot_rt = Runtime::new(
        rot_shape,
        |s, _| el().w_full().h_full().fill(Color::BLACK).child(canvas(s.clone()).size(200.0, 200.0).rotate(0.5)),
        (200.0, 200.0), Env::new(true, 1.0),
    );
    rot_rt.frame(0.0);
    let r_segs = rot_rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count();
    assert!((30..=75).contains(&r_segs), "expected direct-rotated viewport-culled dashes, got {r_segs}");
    assert_eq!(rot_rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(), 0);
    assert_eq!(rot_rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(), 0);
    let r_px = cpu_render(&rot_rt, 200.0, 200.0, 1.0);
    assert!(rgba_at(&r_px, 200, 100, 100)[0] < 10, "center gap must stay dark on rotated line");

    // Asymmetric rotated cull rect verifies inverse-rotation sign (+PI/2 maps +X to +Y).
    let asym = Shape::new().stroke_styled(
        [[-10_000.0, 0.0], [10_000.0, 0.0]], false, 2.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 4.0]), Color::WHITE,
    );
    let mut insts = Vec::new();
    let flags = super::super::push_shape_culled(
        &mut insts, &asym, [100.0, 100.0], [1.0, 1.0], 1.0, 1.0, RectSnap::Exact { origin: [100.0, 100.0] },
        Some((std::f32::consts::FRAC_PI_2, [100.0, 100.0])),
        1.0, false, crate::render::NO_CLIP, [0.0, 120.0, 200.0, 200.0], [0.0; 4], None,
    );
    assert!(flags.clip_culled && (8..=20).contains(&insts.len()), "got {}", insts.len());
    assert!(insts.iter().all(|i| i.radii[1].max(i.radii[3]) >= 110.0));
}

#[test]
fn paint_keep_scroll_and_resize_repaint_clip_culled_dashed_strokes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let long_dashed = Shape::new().stroke_styled(
            [[40.0, -5_000.0], [40.0, 15_000.0]],
            false,
            4.0,
            StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([10.0, 50.0]).with_dash_offset(10.0),
            Color::WHITE,
        );
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(160.0, 600.0)
                    .child(canvas(long_dashed).key("long").absolute(0.0, 0.0).size(160.0, 600.0)),
            )
    }

    let vp = (160.0, 120.0);
    let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, 1.0)));
    for r in &mut rts {
        r.set_system_reduced_motion(false);
        r.frame(0.0);
    }
    let [mut strict, mut copy, mut fresh] = rts;
    strict.set_paint_keep_strict(true);
    copy.paint.keep.or_insert().force_copy = true;
    assert!(copy.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count() < 100);

    for step in 0..8 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel(80.0, 60.0, -1.5);
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        assert_eq!(instance_bytes(&copy.instances), instance_bytes(&fresh.instances), "step={step}: copy diverged");
        assert_eq!(cpu_render(&copy, vp.0, vp.1, 1.0), cpu_render(&fresh, vp.0, vp.1, 1.0), "step={step}: raster diverged");
    }

    // Viewport expansion reveals newly exposed dashes with zero stale reuse.
    let vp2 = (160.0, 260.0);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_viewport(vp2, 1.0);
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert_eq!(strict.paint_keep_mismatches(), 0, "resize: strict mismatch");
    assert_eq!(instance_bytes(&copy.instances), instance_bytes(&fresh.instances), "resize: copy diverged");
    assert_eq!(cpu_render(&copy, vp2.0, vp2.1, 1.0), cpu_render(&fresh, vp2.0, vp2.1, 1.0), "resize: raster diverged");

    // Unclipped dashed stroke stays eligible for PaintKeep scroll-shift reuse.
    let short_shape = Shape::new().stroke_styled(
        [[10.0, 40.0], [110.0, 40.0]],
        false,
        2.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([6.0, 4.0]),
        Color::WHITE,
    );
    let mut unclipped_insts = Vec::new();
    let uf = push_shape(
        &mut unclipped_insts,
        &short_shape,
        [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, RectSnap::Exact { origin: [0.0, 0.0] }, None, 1.0, false,
        [0.0, 0.0, 200.0, 200.0], [0.0; 4], None,
    );
    assert!(!uf.clip_culled, "fully enclosed dashed stroke must not be marked clip_culled");
    let mut short_rt = Runtime::new(
        short_shape,
        |s, _| {
            col().key("sc").size(160.0, 120.0).scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(160.0, 400.0).child(canvas(s.clone()).key("short").absolute(8.0, 20.0).size(120.0, 60.0)))
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    use crate::runtime::paint::keep::shift::{SHIFT_OFF, SHIFT_VIS};
    let long_i = copy.tree.nodes.iter().position(|n| n.vis.has_shape()).unwrap();
    let lk = copy.paint.keep.or_init();
    assert_eq!(lk.shift[long_i].flags & (SHIFT_VIS | SHIFT_OFF), 0, "clip-culled dashed stroke must clear SHIFT_VIS/SHIFT_OFF");
    assert!(!lk.recs[long_i].layout_vis(), "clip-culled dashed stroke must clear layout_vis");

    short_rt.set_system_reduced_motion(false);
    short_rt.paint.keep.or_insert().force_copy = true;
    short_rt.frame(0.0);
    let short_i = short_rt.tree.nodes.iter().position(|n| n.vis.has_shape()).unwrap();
    let sk = short_rt.paint.keep.or_init();
    assert_eq!(sk.shift[short_i].flags & (SHIFT_VIS | SHIFT_OFF), SHIFT_VIS | SHIFT_OFF, "unclipped dashed stroke must keep SHIFT_VIS|SHIFT_OFF");
    assert!(sk.recs[short_i].layout_vis(), "unclipped dashed stroke must keep layout_vis");
    let mut max_kept = 0usize;
    let mut exec_paths = Vec::new();
    for _ in 0..4 {
        short_rt.wheel(80.0, 60.0, -1.0);
        short_rt.frame(1.0 / 60.0);
        let k = short_rt.paint.keep.or_init();
        max_kept = max_kept.max(k.last_kept);
        exec_paths.push((k.last_kept, k.keep_begin_count, k.frame_exec_path, short_rt.paint.spatial.has_scroll_entry()));
    }
    assert!(max_kept > 0 || short_rt.paint.spatial.has_scroll_entry(), "unclipped dashed stroke must remain PaintKeep-reusable: {exec_paths:?}");
}