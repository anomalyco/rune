use super::{
    MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, MAX_CACHE_ENTRY_PTS, MAX_CACHE_TRIS_TOTAL,
    MAX_CACHE_VERTS_TOTAL, STROKE_CACHE_STALE_FRAMES, begin_stroke_frame, clear_stroke_cache,
    end_stroke_frame, paint_stroke_scratch_bytes, push_expanded_stroke, stroke_cache_detail_stats,
    stroke_cache_stats, trim_stroke_cache,
};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, KIND_SEGMENT, KIND_TRIANGLE};
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::pixel_snap::quantize_px;
use super::super::push_triangles;
use crate::{Color, Env, LineCap, LineJoin, Path, Runtime, Shape, StrokeStyle, canvas, el};

fn instance_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

fn wave_points(segs: usize, phase: f32) -> Vec<[f32; 2]> {
    (0..=segs)
        .map(|i| {
            let t = i as f32;
            [4.0 + t * 0.75, 24.0 + (t * 0.05 + phase).sin() * 14.0]
        })
        .collect()
}

fn direct_expand_instances(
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
) -> Vec<Instance> {
    let raw_width_px = width * stroke_k_px;
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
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
    let mut out = Vec::new();
    push_triangles(&mut out, &verts, &tris, true, to_window, |_| eff_fill, clip, fade);
    out
}

#[test]
fn translucent_1024_segment_polyline_matches_direct_expand_and_does_not_double_blend() {
    clear_stroke_cache();
    let pts = wave_points(1024, 0.0);
    let half_white = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };
    let fill = premul(half_white, 1.0, false);
    let clip = [0.0, 0.0, 800.0, 64.0];
    let fade = [0.0; 4];

    for (cap, join) in [
        (LineCap::Round, LineJoin::Round),
        (LineCap::Butt, LineJoin::Bevel),
        (LineCap::Square, LineJoin::Miter),
    ] {
        let style = StrokeStyle::new().with_cap(cap).with_join(join);
        let expected = direct_expand_instances(
            &pts, false, 3.0, &style, [2.0, 3.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
        assert!(!expected.is_empty());
        assert!(expected.iter().all(|i| i.params[1] == KIND_TRIANGLE));

        // First call populates cache; second call with shifted origin & tint hits cache and
        // still produces bit-identical bytes to direct expansion.
        let mut first = Vec::new();
        push_expanded_stroke(
            &mut first, &pts, false, 3.0, &style, [2.0, 3.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
        assert_eq!(instance_bytes(&first), instance_bytes(&expected));

        let shifted_fill = premul(Color { r: 0.4, g: 0.8, b: 1.0, a: 0.35 }, 1.0, false);
        let shifted_expected = direct_expand_instances(
            &pts, false, 3.0, &style, [11.5, 7.25], [1.0, 1.0], 1.0, true, None, shifted_fill, clip, fade,
        );
        let mut second = Vec::new();
        push_expanded_stroke(
            &mut second, &pts, false, 3.0, &style, [11.5, 7.25], [1.0, 1.0], 1.0, true, None, shifted_fill, clip, fade,
        );
        assert_eq!(instance_bytes(&second), instance_bytes(&shifted_expected));
    }

    // End-to-end CPU render of a translucent 1024-segment stroke: joints must not brighten.
    let wide_pts: Vec<[f32; 2]> = (0..=1024)
        .map(|i| [4.0 + (i as f32) * 0.25, 24.0 + ((i as f32) * 0.02).sin() * 8.0])
        .collect();
    let shape = Shape::new().stroke(wide_pts, 8.0, half_white);
    let mut rt = Runtime::new(
        shape,
        |s, _| el().w_full().h_full().fill(Color::BLACK).child(canvas(s.clone()).size(280.0, 48.0)),
        (280.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert!(rt.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));

    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (280, 48), rt.clear_color());
    let mut buf = vec![0u8; 280 * 48 * 4];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, 280, 48)).expect("CPU paint succeeds");
    // Reference single-segment translucent stroke of the exact same color.
    let mut ref_rt = Runtime::new(
        Shape::new().stroke([[10.0, 24.0], [70.0, 24.0]], 8.0, half_white),
        |s, _| el().w_full().h_full().fill(Color::BLACK).child(canvas(s.clone()).size(80.0, 48.0)),
        (80.0, 48.0),
        Env::new(true, 1.0),
    );
    ref_rt.frame(0.0);
    let ref_scene = Scene::new(&ref_rt.instances, &ref_rt.text.atlas, &ref_rt.images, (80, 48), ref_rt.clear_color());
    let mut ref_buf = vec![0u8; 80 * 48 * 4];
    painter.paint(&ref_scene, &mut Target::new(&mut ref_buf, 80, 48)).expect("CPU paint ref succeeds");
    let ref_off = ((24 * 80 + 40) * 4) as usize;
    let ref_r = ref_buf[ref_off + 2];
    assert!(ref_r > 50 && ref_r < 220, "expected translucent ref pixel, got r={ref_r}");

    // Sample interior centerline pixels across joints; all must match single-layer translucency.
    for x in [20u32, 60, 120, 180, 220] {
        let y = (24.0 + (((x as f32 - 4.0) / 0.25) * 0.02).sin() * 8.0).round() as u32;
        let off = ((y * 280 + x) * 4) as usize;
        let r = buf[off + 2];
        assert_eq!(r, ref_r, "translucent 1024-seg pixel at ({x},{y}) double-blended: got r={r}, want {ref_r}");
    }
    clear_stroke_cache();
}

#[test]
fn stroke_cache_respects_entry_and_vertex_caps_and_clears_cleanly() {
    clear_stroke_cache();
    assert_eq!(stroke_cache_stats(), (0, 0));

    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let fill = [0.5, 0.5, 0.5, 0.5];
    let clip = [0.0, 0.0, 1000.0, 100.0];
    let fade = [0.0; 4];
    let mut out = Vec::new();

    // Repeated paints of the same polyline (even at different origins) share one cache slot.
    let base_pts = wave_points(64, 0.0);
    for dx in [0.0f32, 5.0, 12.5, 30.0] {
        out.clear();
        push_expanded_stroke(
            &mut out, &base_pts, false, 2.0, &style, [dx, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
    }
    let (entries, total_verts) = stroke_cache_stats();
    assert_eq!(entries, 1);
    assert!(total_verts > 0 && total_verts <= MAX_CACHE_VERTS_TOTAL);

    // Flooding with more distinct strokes than MAX_CACHE_ENTRIES stays strictly bounded.
    for i in 0..(MAX_CACHE_ENTRIES + 12) {
        let pts = wave_points(256, i as f32 * 0.17);
        out.clear();
        push_expanded_stroke(
            &mut out, &pts, false, 2.0, &style, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
        let (e, v) = stroke_cache_stats();
        assert!(e <= MAX_CACHE_ENTRIES, "cache entries exceeded cap: {e}");
        assert!(v <= MAX_CACHE_VERTS_TOTAL, "cache verts exceeded cap: {v}");
    }

    // Oversized polyline past MAX_CACHE_ENTRY_PTS bypasses cache cleanly and matches direct expand.
    let huge = wave_points(MAX_CACHE_ENTRY_PTS + 64, 0.3);
    let before = stroke_cache_stats();
    out.clear();
    push_expanded_stroke(
        &mut out, &huge, false, 2.0, &style, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
    );
    let expected_huge = direct_expand_instances(
        &huge, false, 2.0, &style, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
    );
    assert_eq!(instance_bytes(&out), instance_bytes(&expected_huge));
    assert_eq!(stroke_cache_stats(), before, "oversized stroke must not enter cache");

    clear_stroke_cache();
    assert_eq!(stroke_cache_stats(), (0, 0));
}

#[test]
fn translucent_1024_closed_miter_single_anchor_drag_has_no_double_blending_or_seam() {
    clear_stroke_cache();
    let translucent = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.65 };
    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);

    // Reference single-segment translucent stroke of the exact same color and width.
    let mut painter = CpuPainter::new(1);
    let mut ref_rt = Runtime::new(
        Shape::new().stroke_styled([[10.0, 24.0], [70.0, 24.0]], false, 6.0, miter.clone(), translucent),
        |s, _| el().w_full().h_full().fill(Color::BLACK).child(canvas(s.clone()).size(80.0, 48.0)),
        (80.0, 48.0),
        Env::new(true, 1.0),
    );
    ref_rt.frame(0.0);
    let ref_scene = Scene::new(&ref_rt.instances, &ref_rt.text.atlas, &ref_rt.images, (80, 48), ref_rt.clear_color());
    let mut ref_buf = vec![0u8; 80 * 48 * 4];
    painter.paint(&ref_scene, &mut Target::new(&mut ref_buf, 80, 48)).expect("CPU paint ref succeeds");
    let ref_off = ((24 * 80 + 40) * 4) as usize;
    let ref_r = ref_buf[ref_off + 2];
    assert!(ref_r > 100 && ref_r < 230, "expected 0.65 translucent ref pixel, got r={ref_r}");

    // 1024-anchor closed miter polyline with 1 anchor dragged outward into a tight spike.
    let mut pts: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
            [110.0 + 80.0 * ang.cos(), 110.0 + 80.0 * ang.sin()]
        })
        .collect();
    pts[0][0] += 24.0;

    let shape = Shape::new().stroke_styled(pts, true, 6.0, miter, translucent);
    let mut rt = Runtime::new(
        shape,
        |s, _| el().w_full().h_full().fill(Color::BLACK).child(canvas(s.clone()).size(240.0, 220.0)),
        (240.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert!(rt.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));

    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (240, 220), rt.clear_color());
    let mut buf = vec![0u8; 240 * 220 * 4];
    painter.paint(&scene, &mut Target::new(&mut buf, 240, 220)).expect("CPU paint succeeds");

    // No pixel anywhere in the framebuffer may exceed single-layer 0.65 translucency.
    let max_r = buf.chunks_exact(4).map(|px| px[2]).max().unwrap_or(0);
    assert!(
        max_r <= ref_r,
        "translucent 1024-gon drag double-blended: max_r={max_r} > ref_r={ref_r}"
    );
    // Interior samples along both the dragged spike and the clean opposite arc must hit ref_r.
    for (x, y) in [(196u32, 110u32), (30, 110), (110, 30), (110, 190)] {
        let off = ((y * 240 + x) * 4) as usize;
        assert_eq!(
            buf[off + 2],
            ref_r,
            "interior stroke pixel at ({x},{y}) diverged from single-layer translucency: got {}, want {ref_r}",
            buf[off + 2]
        );
    }
    // Center hole must stay black.
    let center_off = ((110 * 240 + 110) * 4) as usize;
    assert_eq!(buf[center_off + 2], 0, "closed loop interior must remain unfilled");
    clear_stroke_cache();
}

fn cubic_bezier_points(p0: [f32; 2], c1: [f32; 2], c2: [f32; 2], p3: [f32; 2], steps: usize) -> Vec<[f32; 2]> {
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let u2 = u * u;
            let t2 = t * t;
            [
                u2 * u * p0[0] + 3.0 * u2 * t * c1[0] + 3.0 * u * t2 * c2[0] + t2 * t * p3[0],
                u2 * u * p0[1] + 3.0 * u2 * t * c1[1] + 3.0 * u * t2 * c2[1] + t2 * t * p3[1],
            ]
        })
        .collect()
}

#[test]
fn stroke_cache_enforces_byte_budget_and_recycled_slot_capacity_ceiling() {
    clear_stroke_cache();
    assert_eq!(stroke_cache_detail_stats(), (0, 0, 0, 0));

    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let fill = [0.4, 0.5, 0.8, 0.7];
    let clip = [0.0, 0.0, 1280.0, 720.0];
    let fade = [0.0; 4];
    let mut out = Vec::new();

    // Flood with large 1024-segment strokes whose combined payload exceeds MAX_CACHE_BYTES.
    for i in 0..16 {
        let pts = wave_points(1024, i as f32 * 0.23);
        out.clear();
        push_expanded_stroke(
            &mut out, &pts, false, 4.0, &miter, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
        let (entries, verts, tris, bytes) = stroke_cache_detail_stats();
        assert!(entries <= MAX_CACHE_ENTRIES, "entries {entries} exceeded {MAX_CACHE_ENTRIES}");
        assert!(verts <= MAX_CACHE_VERTS_TOTAL, "verts {verts} exceeded {MAX_CACHE_VERTS_TOTAL}");
        assert!(tris <= MAX_CACHE_TRIS_TOTAL, "tris {tris} exceeded {MAX_CACHE_TRIS_TOTAL}");
        assert!(bytes <= MAX_CACHE_BYTES, "bytes {bytes} exceeded {MAX_CACHE_BYTES}");
    }
    let peak_bytes = stroke_cache_detail_stats().3;
    assert!(peak_bytes > 256 * 1024, "expected populated large-stroke cache, got {peak_bytes} B");

    // Overwrite every slot with small 8-segment strokes: recycled slots must shed bloated
    // capacities instead of retaining large-stroke allocations.
    for i in 0..(MAX_CACHE_ENTRIES + 4) {
        let pts = wave_points(8, i as f32 * 0.31);
        out.clear();
        push_expanded_stroke(
            &mut out, &pts, false, 4.0, &miter, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
        );
        let (entries, verts, tris, bytes) = stroke_cache_detail_stats();
        assert!(entries <= MAX_CACHE_ENTRIES);
        assert!(verts <= MAX_CACHE_VERTS_TOTAL);
        assert!(tris <= MAX_CACHE_TRIS_TOTAL);
        assert!(bytes <= MAX_CACHE_BYTES);
    }
    let small_bytes = stroke_cache_detail_stats().3;
    assert!(
        small_bytes < peak_bytes / 4,
        "recycled slots retained bloated capacity: peak={peak_bytes} B, after small={small_bytes} B"
    );

    clear_stroke_cache();
    assert_eq!(stroke_cache_detail_stats(), (0, 0, 0, 0));
    assert_eq!(paint_stroke_scratch_bytes(), 0);
}

#[test]
fn continuous_pan_of_200_gradient_style_miter_strokes_keeps_cache_and_scratch_bounded() {
    clear_stroke_cache();
    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let fill = premul(Color { r: 0.42, g: 0.37, b: 0.85, a: 0.7 }, 1.0, false);
    let clip = [0.0, 0.0, 1280.0, 720.0];
    let fade = [0.0; 4];

    // 200 distinct smooth cubic bezier paths laid out on a 20x10 grid.
    let base_paths: Vec<Vec<[f32; 2]>> = (0..200)
        .map(|idx| {
            let col = (idx % 20) as f32;
            let row = (idx / 20) as f32;
            let ox = 16.0 + col * 58.0;
            let oy = 16.0 + row * 62.0;
            let skew = ((idx as f32) * 0.37).sin() * 6.0;
            cubic_bezier_points(
                [ox, oy + 20.0],
                [ox + 16.0, oy + skew],
                [ox + 32.0, oy + 40.0 - skew],
                [ox + 48.0, oy + 20.0],
                24,
            )
        })
        .collect();

    let mut out = Vec::new();
    let mut shifted = Vec::with_capacity(25);
    // 120 continuous pan frames (never idling): cache stays strictly within byte budget mid-frame
    // and drops dead thrashed entries immediately at frame end.
    for frame in 0..120usize {
        let pan_x = 10.0 + (frame as f32 * 0.2).sin() * 40.0;
        begin_stroke_frame();
        for pts in &base_paths {
            shifted.clear();
            shifted.extend(pts.iter().map(|&[x, y]| [x + pan_x, y]));
            out.clear();
            push_expanded_stroke(
                &mut out, &shifted, false, 4.0, &miter, [0.0, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
            );
            let (entries, verts, tris, bytes) = stroke_cache_detail_stats();
            assert!(entries <= MAX_CACHE_ENTRIES);
            assert!(verts <= MAX_CACHE_VERTS_TOTAL);
            assert!(tris <= MAX_CACHE_TRIS_TOTAL);
            assert!(bytes <= MAX_CACHE_BYTES);
        }
        end_stroke_frame();
        assert_eq!(
            stroke_cache_detail_stats(),
            (0, 0, 0, 0),
            "pure-thrash panning frame {frame} must release unhit stroke cache entries at frame end"
        );
        if frame % 30 == 29 {
            trim_stroke_cache();
            assert!(paint_stroke_scratch_bytes() <= 512 * 1024);
        }
    }

    // Steady-state origin panning of 8 strokes stays warm in STROKE_CACHE and ages out cleanly
    // once no longer drawn.
    for frame in 0..24usize {
        let pan_x = 10.0 + (frame as f32 * 0.2).sin() * 40.0;
        begin_stroke_frame();
        for pts in &base_paths[..8] {
            out.clear();
            push_expanded_stroke(
                &mut out, pts, false, 4.0, &miter, [pan_x, 0.0], [1.0, 1.0], 1.0, true, None, fill, clip, fade,
            );
        }
        end_stroke_frame();
        assert_eq!(stroke_cache_stats().0, 8, "8 origin-panned strokes must remain cached");
    }
    for _ in 0..STROKE_CACHE_STALE_FRAMES {
        begin_stroke_frame();
        end_stroke_frame();
    }
    assert_eq!(
        stroke_cache_detail_stats(),
        (0, 0, 0, 0),
        "unused stroke cache entries must evict after STROKE_CACHE_STALE_FRAMES continuous frames"
    );

    // End-to-end Runtime continuous pan of 200 miter-joined translucent bezier paths without rest.
    let mut rt = Runtime::new(
        0usize,
        |&frame, _| {
            let color = Color { r: 0.05, g: 0.6, b: 1.0, a: 0.7 };
            let pan_x = 10.0 + (frame as f32 * 0.2).sin() * 40.0;
            let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
            let mut shape = Shape::new();
            for idx in 0..200usize {
                let col = (idx % 20) as f32;
                let row = (idx / 20) as f32;
                let ox = pan_x + col * 36.0;
                let oy = 10.0 + row * 34.0;
                let skew = ((idx as f32) * 0.37).sin() * 4.0;
                let path = Path::new()
                    .move_to([ox, oy + 14.0])
                    .cubic_to([ox + 10.0, oy + skew], [ox + 20.0, oy + 28.0 - skew], [ox + 30.0, oy + 14.0]);
                shape = shape.stroke_path_styled(&path, 4.0, &style, color);
            }
            el().w_full().h_full().child(canvas(shape).size(800.0, 400.0))
        },
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    for frame in 0..16usize {
        rt.update(|s, _| *s = frame);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            stroke_cache_detail_stats(),
            (0, 0, 0, 0),
            "Runtime pan frame {frame} must not retain dead thrashed stroke cache entries"
        );
    }
    rt.core_mut().trim_unused();
    assert_eq!(stroke_cache_detail_stats(), (0, 0, 0, 0));
    clear_stroke_cache();
}
