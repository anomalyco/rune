use super::super::stroke::{clear_stroke_cache, stroke_cache_stats};
use super::super::{RectSnap, push_expanded_stroke, push_shape};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, KIND_SEGMENT, KIND_TRIANGLE};
use crate::runtime::paint::blend::premul;
use crate::{
    Color, Cx, El, Env, LineCap, LineJoin, Runtime, ScrollSpec, Shape, StrokeStyle, canvas, col, el,
};

fn instance_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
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
    let rt = Runtime::new((), |_, _| el().size(w as f32, h as f32), (w as f32, h as f32), Env::new(true, 1.0));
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
                // 36 pt line with [8, 4] pattern -> dashes at [4..12], [16..24], [28..36], [40..40].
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
                assert!(styled_out.iter().all(|i| i.params[1] == KIND_SEGMENT));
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

    // Positive & negative equivalent offsets modulo period 6 ([4, 2] on x=0..18).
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
    assert!(rt_pos.instances.iter().any(|i| i.params[1] == KIND_SEGMENT));
    assert_eq!(rt_pos.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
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
    assert_eq!(rt_odd.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 2);
    assert_eq!(rt_odd.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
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
    assert_eq!(rt_m.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 2);
    assert_eq!(rgba_at(&px_m, 32, 8, 12)[0], 255, "merged 8-unit dash covers x=8");
    assert_eq!(rgba_at(&px_m, 32, 14, 12)[0], 0, "4-unit gap at x=12..16");

    let split = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 0.0, 0.0, 4.0]);
    let (rt_s, px_s) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [20.0, 12.0]], false, 4.0, split, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_s.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 2);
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
    let dot_segs: Vec<&Instance> = rt_dots.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).collect();
    assert_eq!(dot_segs.len(), 3, "expected 3 round dots at x=8, 16, 24");
    assert_eq!(rt_dots.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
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
    assert_eq!(rt_empty.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert_eq!(rt_empty.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);

    // Multi-edge dotted polyline with Miter join still emits ONLY KIND_SEGMENT dots.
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
    assert_eq!(rt_poly_dots.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 5);
    assert_eq!(rt_poly_dots.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);

    // Microscopic dash exceeding MAX_STROKE_DASH_SEGMENTS falls back cleanly to one solid KIND_SEGMENT.
    let micro = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([1e-3, 1e-3]);
    let (rt_micro, px_micro) = render_shape(
        Shape::new().stroke_styled([[4.0, 12.0], [28.0, 12.0]], false, 4.0, micro, Color::WHITE),
        32.0,
        24.0,
        1.0,
    );
    assert_eq!(rt_micro.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 1);
    assert_eq!(rt_micro.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
    assert_eq!(rgba_at(&px_micro, 32, 16, 12)[0], 255);

    assert_eq!(stroke_cache_stats(), (0, 0));
}

#[test]
fn opaque_multi_edge_dashed_polylines_use_segments_and_expand_only_non_round_corners() {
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
    assert_eq!(rt_col.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 2);
    assert_eq!(rt_col.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);

    // 2. Round cap + Round join around corners (open & closed wrap-around) emits ONLY KIND_SEGMENT.
    let round_style = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_dash_array([10.0, 6.0])
        .with_dash_offset(3.0);
    let sq = [[8.0, 8.0], [32.0, 8.0], [32.0, 32.0], [8.0, 32.0]];
    let (rt_rr, _) = render_shape(
        Shape::new().stroke_styled(sq, true, 4.0, round_style, Color::WHITE),
        40.0,
        40.0,
        1.0,
    );
    assert!(rt_rr.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count() >= 6);
    assert_eq!(rt_rr.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);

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
    assert_eq!(rt_clean_l.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 5);
    assert_eq!(rt_clean_l.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);

    // 4. L-corner with Butt+Miter vs Butt+Bevel where ONE dash crosses the corner at (28, 16)
    // while the other dashes stay straight: straight dashes use KIND_SEGMENT, corner uses KIND_TRIANGLE,
    // and rendered pixels match direct push_expanded_stroke (preserving Miter tip vs Bevel chamfer).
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
        Shape::new().stroke_styled(l_pts, false, 10.0, bevel_style.clone(), Color::WHITE),
        48.0,
        48.0,
        1.0,
    );
    assert!(
        rt_miter.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count() >= 3,
        "straight dashes around a Miter corner must emit KIND_SEGMENT"
    );
    assert!(
        rt_miter.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE),
        "corner-crossing Miter dash must expand to KIND_TRIANGLE"
    );
    assert!(
        rt_bevel.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count() >= 3
            && rt_bevel.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE),
        "corner-crossing Bevel dash must keep straight dashes on KIND_SEGMENT and expand the corner"
    );
    assert_eq!(rgba_at(&px_miter, 48, 31, 12)[0], 255, "Miter outer tip lit");
    assert_eq!(rgba_at(&px_bevel, 48, 31, 12)[0], 0, "Bevel outer corner cut off");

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

    // 5. Closed square wrap-around miter join at vertex 0 (12, 12) preserved.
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
    assert!(rt_wrap.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));
    assert_eq!(rgba_at(&px_wrap, 48, 9, 9)[0], 255, "closed wrap-around miter tip at vertex 0 lit");
    assert_eq!(rgba_at(&px_wrap, 48, 22, 12)[0], 0, "top edge midpoint (22, 12) stays inside gap");

    assert_eq!(stroke_cache_stats(), (0, 0), "opaque dashed fast path must never populate STROKE_CACHE");
}

#[test]
fn translucent_and_square_cap_dashed_strokes_stay_on_expanded_path_without_double_blend() {
    clear_stroke_cache();
    let translucent = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };
    let clip = [0.0, 0.0, 64.0, 64.0];
    let fade = [0.0; 4];

    // Translucent 2-point dashed Round stroke (overlapping caps when gap < width) must expand to KIND_TRIANGLE.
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
    assert_eq!(rt_tr.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert!(rt_tr.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));
    let center = rgba_at(&px_tr, 56, 7, 24);
    let gap_overlap = rgba_at(&px_tr, 56, 13, 24);
    assert!(center[0] > 50 && center[0] < 220, "expected translucent pixel, got {center:?}");
    assert_eq!(gap_overlap, center, "overlapping translucent round dash caps must not double-blend");

    // Inherited element opacity < 1.0 on an opaque-color dashed stroke must also route to KIND_TRIANGLE.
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
    assert_eq!(rt_op.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert!(rt_op.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));

    // Opaque LineCap::Square dashed stroke must stay on push_expanded_stroke (bit-identical bytes).
    let sq_style = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Miter)
        .with_dash_array([6.0, 6.0]);
    let pts = vec![[4.0, 12.0], [40.0, 12.0]];
    let sq_shape = Shape::new().stroke_styled(pts.clone(), false, 4.0, sq_style.clone(), Color::WHITE);
    let snap = RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] };
    let mut actual = Vec::new();
    let flags = push_shape(
        &mut actual, &sq_shape, [0.0, 0.0], [1.0, 1.0], 1.0, 1.0, snap, None, 1.0, false, clip, fade, None,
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
        fade,
    );
    assert!(flags.unshiftable && flags.unquantized_tri);
    assert_eq!(actual.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert_eq!(instance_bytes(&actual), instance_bytes(&expected));
    clear_stroke_cache();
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
        copy.paint.keep.force_copy = true;

        assert!(copy.instances.iter().any(|i| i.params[1] == KIND_SEGMENT));
        assert!(copy.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));

        for step in 0..10 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel(80.0, 60.0, -0.37);
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.off_once = true;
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