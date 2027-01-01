use crate::aaa::scan::{RenderPlan, ScanScratch, rasterize_segments};
use crate::aaa::{Mask, Scratch};
use crate::geom::{Cap, Command, Fill, Format, Join, Origin, Placement, Point};
use crate::path_stroke::Stroke;

fn rect_cmds(x0: f32, y0: f32, x1: f32, y1: f32) -> [Command; 5] {
    [
        Command::MoveTo(Point::new(x0, y0)),
        Command::LineTo(Point::new(x1, y0)),
        Command::LineTo(Point::new(x1, y1)),
        Command::LineTo(Point::new(x0, y1)),
        Command::Close,
    ]
}

fn sample_polyline(points: usize, width: f32, height: f32) -> Vec<Command> {
    let mid = height * 0.5;
    let amp = height * 0.45;
    (0..points)
        .map(|i| {
            let t = i as f32;
            let x = width * t / points as f32;
            let y = mid + amp * (t * 1.37).sin() * (t * 0.83).cos();
            let p = Point::new(x, y);
            if i == 0 {
                Command::MoveTo(p)
            } else {
                Command::LineTo(p)
            }
        })
        .collect()
}

/// Independent supersampled reference for a single row of closed segments.
fn supersample_row(segs: &[[f32; 4]], width: usize, fill: Fill, sub_y: usize) -> Vec<u8> {
    let mut accum = vec![0.0f64; width];
    let mut xs: Vec<(f64, i32)> = Vec::new();
    for sy in 0..sub_y {
        let y = (sy as f64 + 0.5) / sub_y as f64;
        xs.clear();
        for &[x0, y0, x1, y1] in segs {
            let (x0, y0, x1, y1) = (f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
            let (ax, ay, bx, by, dir) = if y0 < y1 {
                (x0, y0, x1, y1, 1)
            } else if y1 < y0 {
                (x1, y1, x0, y0, -1)
            } else {
                continue;
            };
            if ay <= y && y < by {
                let x = ax + (y - ay) * (bx - ax) / (by - ay);
                xs.push((x, dir));
            }
        }
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut winding = 0i32;
        let mut inside = false;
        let mut left = 0.0f64;
        for &(x, dir) in &xs {
            winding += dir;
            let now = match fill {
                Fill::NonZero => winding != 0,
                Fill::EvenOdd => (winding & 1) != 0,
            };
            if !inside && now {
                inside = true;
                left = x;
            } else if inside && !now {
                inside = false;
                let lo = left.max(0.0);
                let hi = x.min(width as f64);
                if hi > lo {
                    let i0 = lo.floor() as usize;
                    let i1 = (hi.ceil() as usize).min(width);
                    for (ix, cell) in accum[i0..i1].iter_mut().enumerate() {
                        let px0 = (i0 + ix) as f64;
                        let px1 = px0 + 1.0;
                        *cell += (hi.min(px1) - lo.max(px0)).max(0.0);
                    }
                }
            }
        }
    }
    accum
        .into_iter()
        .map(|v| ((v / sub_y as f64).clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        .collect()
}

fn push_rect_segs(out: &mut Vec<[f32; 4]>, x0: f32, y0: f32, x1: f32, y1: f32) {
    out.push([x0, y0, x0, y1]);
    out.push([x1, y1, x1, y0]);
}

fn row_plan(width: u32, fill: Fill) -> RenderPlan {
    RenderPlan {
        placement: Placement {
            left: 0,
            top: 0,
            width,
            height: 1,
        },
        format: Format::Alpha,
        origin: Origin::TopLeft,
        fill,
        shift_x: 0.0,
        shift_y: 0.0,
        crisp_edges: false,
        embolden_aux: false,
        cell_accumulation: false,
    }
}

#[test]
fn disjoint_partial_row_shapes_inside_outer_span_preserve_winding() {
    // An outer full-row rectangle keeps base_winding = 1 across many disjoint inner partial-row
    // rectangles and crossing diamonds, plus a wide partial-row rectangle whose left and right
    // edges sit far apart and must stay grouped until their interior Y delta cancels.
    let width = 64usize;
    let mut segs = Vec::new();
    push_rect_segs(&mut segs, 1.25, 0.0, 62.75, 1.0);
    for i in 0..10 {
        let x = 4.0 + i as f32 * 5.0;
        let y0 = 0.1 + (i % 3) as f32 * 0.15;
        let y1 = y0 + 0.4;
        push_rect_segs(&mut segs, x, y0, x + 2.5, y1);
    }
    // Wide partial-row span straddling several inner rectangles.
    push_rect_segs(&mut segs, 10.5, 0.25, 42.5, 0.75);
    // Overlapping same-pixel disjoint edges (x = 56.2 and x = 56.7).
    push_rect_segs(&mut segs, 56.2, 0.0, 56.7, 1.0);

    let mut scan = ScanScratch::default();
    for fill in [Fill::NonZero, Fill::EvenOdd] {
        let mut out = vec![0u8; width];
        rasterize_segments(&segs, &row_plan(width as u32, fill), &mut scan, &mut out, None);
        let expected = supersample_row(&segs, width, fill, 256);
        for (x, (&got, &exp)) in out.iter().zip(&expected).enumerate() {
            assert!(
                got.abs_diff(exp) <= 1,
                "fill={fill:?} x={x}: got {got}, expected {exp}"
            );
        }
    }
}

#[test]
fn dense_overlapping_group_matches_supersampled_winding_without_leaking() {
    // 80 overlapping partial-row rectangles with distinct interior Y endpoints force the dense
    // uniform-slab fallback, flanked by an outer full-row span and a clean trailing edge to
    // verify winding does not leak past the dense group.
    let width = 48usize;
    let mut segs = Vec::new();
    push_rect_segs(&mut segs, 2.0, 0.0, 44.0, 1.0);
    for i in 0..80 {
        let x0 = 6.0 + (i % 16) as f32 * 1.25;
        let x1 = x0 + 8.0;
        let y0 = 0.02 + (i as f32) * 0.005;
        let y1 = 0.55 + (i as f32) * 0.005;
        push_rect_segs(&mut segs, x0, y0, x1, y1);
    }
    // Also add a shallow partial-row triangle inside the dense group so clamping to [ay, by]
    // is exercised instead of extrapolating outside the edge.
    segs.push([10.0, 0.40, 30.0, 0.43]);
    segs.push([30.0, 0.43, 10.0, 0.46]);
    segs.push([10.0, 0.46, 10.0, 0.40]);

    let mut scan = ScanScratch::default();
    for fill in [Fill::NonZero, Fill::EvenOdd] {
        let mut out = vec![0u8; width];
        rasterize_segments(&segs, &row_plan(width as u32, fill), &mut scan, &mut out, None);
        let expected = supersample_row(&segs, width, fill, 256);
        // Outside the outer rectangle must be strictly zero (no leaked coverage).
        assert_eq!(&out[..2], &[0, 0], "fill={fill:?} left margin");
        assert_eq!(&out[44..], &[0, 0, 0, 0], "fill={fill:?} right margin");
        // Between the dense group and the outer right edge, coverage must stay solid 255.
        assert!(
            out[34..44].iter().all(|&v| v == 255),
            "fill={fill:?} trailing span: {:?}",
            &out[34..44]
        );
        let mean_err: f64 = out
            .iter()
            .zip(&expected)
            .map(|(&g, &e)| f64::from(g.abs_diff(e)))
            .sum::<f64>()
            / width as f64;
        assert!(mean_err <= 8.0, "fill={fill:?} mean_err={mean_err:.2}");
    }
}

#[test]
fn many_disjoint_partial_rects_sharing_one_row_stay_exact() {
    // 200 disjoint partial-row rectangles with distinct Y endpoints share one row; because each
    // forms its own small x-group, every rectangle stays on the exact analytic path.
    let width = 800usize;
    let mut cmds = Vec::new();
    for i in 0..200 {
        let x0 = i as f32 * 4.0 + 0.5;
        let y0 = 0.05 + (i as f32 / 200.0) * 0.4;
        let y1 = y0 + 0.5;
        cmds.extend_from_slice(&rect_cmds(x0, y0, x0 + 2.0, y1));
    }
    let (out, placement) = Mask::new(&cmds).size(width as u32, 1).render();
    assert_eq!(placement.width, width as u32);
    for i in 0..200 {
        let base = i * 4;
        // Each rect has height 0.5, spanning [base+0.5, base+2.5]:
        // pixel base = 0.25, base+1 = 0.5, base+2 = 0.25, base+3 = 0.
        assert!(out[base].abs_diff(64) <= 1, "i={i} left={}", out[base]);
        assert!(out[base + 1].abs_diff(128) <= 1, "i={i} mid={}", out[base + 1]);
        assert!(out[base + 2].abs_diff(64) <= 1, "i={i} right={}", out[base + 2]);
        assert_eq!(out[base + 3], 0, "i={i} gap={}", out[base + 3]);
    }
}

#[test]
fn stroked_512_point_polyline_renders_consistently_with_reused_scratch() {
    let path = sample_polyline(512, 400.0, 120.0);
    let mut scratch = Scratch::new();
    let mut first = Vec::new();
    let mut second = Vec::new();
    for join in [Join::Round, Join::Bevel] {
        let stroke = Stroke {
            width: 2.0,
            cap: Cap::Square,
            join,
            ..Default::default()
        };
        let p1 = Mask::with_scratch(&path, &mut scratch)
            .style(&stroke)
            .size(400, 120)
            .render_into_vec(&mut first);
        let p2 = Mask::with_scratch(&path, &mut scratch)
            .style(&stroke)
            .size(400, 120)
            .render_into_vec(&mut second);
        assert_eq!(p1, p2);
        assert_eq!(first.len(), 400 * 120);
        assert_eq!(first, second, "join={join:?} scratch reuse mismatch");
        assert!(first.contains(&255), "join={join:?} expected solid stroke pixels");
        assert!(first.contains(&0), "join={join:?} expected uncovered background pixels");
        // Verify top and bottom margins stay empty (waveform stays within [6, 114] +/- 1px).
        assert!(first[..400].iter().all(|&v| v == 0), "join={join:?} top row not empty");
        assert!(
            first[119 * 400..].iter().all(|&v| v == 0),
            "join={join:?} bottom row not empty"
        );
    }
}

#[test]
fn open_y_overflow_and_offscreen_right_edges_match_reference() {
    // 40 nested partial-row rectangles exceed MAX_OPEN_Y (32) at the center, while extra
    // canceling edges past the right edge of the mask should be skipped without affecting output.
    let width = 100usize;
    let mut segs = Vec::new();
    for i in 0..40 {
        let x0 = 2.0 + i as f32;
        let x1 = 98.0 - i as f32;
        let y0 = 0.01 * (i + 1) as f32;
        let y1 = 1.0 - 0.01 * (i + 1) as f32;
        push_rect_segs(&mut segs, x0, y0, x1, y1);
    }
    for i in 0..20 {
        let x = 120.0 + i as f32 * 2.0;
        push_rect_segs(&mut segs, x, 0.2, x + 1.0, 0.8);
    }
    let mut scan = ScanScratch::default();
    let mut out = vec![0u8; width];
    rasterize_segments(&segs, &row_plan(width as u32, Fill::NonZero), &mut scan, &mut out, None);
    let expected = supersample_row(&segs, width, Fill::NonZero, 256);
    assert_eq!(&out[..2], &[0, 0]);
    assert_eq!(&out[98..], &[0, 0]);
    for (x, (&got, &exp)) in out.iter().zip(&expected).enumerate() {
        assert!(got.abs_diff(exp) <= 16, "x={x}: got {got}, expected {exp}");
    }
}

#[test]
fn subpixel_mask_with_many_row_edges_matches_fresh_scratch() {
    let mut cmds = Vec::new();
    cmds.extend_from_slice(&rect_cmds(1.0, 0.0, 30.0, 2.0));
    for i in 0..12 {
        let x = 2.0 + i as f32 * 2.2;
        cmds.extend_from_slice(&rect_cmds(x, 0.2, x + 1.1, 0.8));
    }
    let mut scratch = Scratch::new();
    for fill in [Fill::NonZero, Fill::EvenOdd] {
        let (a, pa) = Mask::with_scratch(&cmds, &mut scratch)
            .style(fill)
            .format(Format::Subpixel)
            .size(32, 2)
            .render();
        let (b, pb) = Mask::new(&cmds)
            .style(fill)
            .format(Format::Subpixel)
            .size(32, 2)
            .render();
        assert_eq!(pa, pb);
        assert_eq!(a, b);
    }
}

#[test]
fn sparse_row_spans_overwrite_dirty_buffer_and_match_reference() {
    let width = 320usize; // > STACK_ROW_ACCUM (256) so heap row_accum reuse is exercised.
    let mut cases: Vec<Vec<[f32; 4]>> = Vec::new();

    // Narrow span in the middle of a wide row.
    let mut narrow = Vec::new();
    push_rect_segs(&mut narrow, 150.25, 0.0, 152.75, 1.0);
    cases.push(narrow);

    // Wide filled span and wide hollow outline (large constant interior gaps).
    let mut wide_fill = Vec::new();
    push_rect_segs(&mut wide_fill, 5.5, 0.0, 314.25, 1.0);
    cases.push(wide_fill);

    let mut wide_outline = Vec::new();
    push_rect_segs(&mut wide_outline, 5.5, 0.0, 7.5, 1.0);
    push_rect_segs(&mut wide_outline, 312.25, 0.0, 314.75, 1.0);
    cases.push(wide_outline);

    // Exact gap boundaries around SPAN_FLUSH_GAP (8).
    let mut gaps = Vec::new();
    let mut x = 10.25f32;
    for gap in [0.0f32, 1.0, 7.0, 8.0, 9.0, 10.0, 16.0, 64.0] {
        push_rect_segs(&mut gaps, x, 0.0, x + 1.5, 1.0);
        x += 1.5 + gap;
    }
    cases.push(gaps);

    // Left-clipped, right-clipped, full-spanning, and completely off-screen spans.
    let mut left_clip = Vec::new();
    push_rect_segs(&mut left_clip, -20.0, 0.0, 12.5, 1.0);
    cases.push(left_clip);

    let mut right_clip = Vec::new();
    push_rect_segs(&mut right_clip, 300.25, 0.0, 360.0, 1.0);
    cases.push(right_clip);

    let mut full_span = Vec::new();
    push_rect_segs(&mut full_span, -10.0, 0.25, 340.0, 0.75);
    cases.push(full_span);

    let mut offscreen = Vec::new();
    push_rect_segs(&mut offscreen, -30.0, 0.0, -5.0, 1.0);
    push_rect_segs(&mut offscreen, 330.0, 0.0, 350.0, 1.0);
    cases.push(offscreen);

    // Edge sitting right inside the last pixel (touches sentinel accum[grid_w]).
    let mut right_edge = Vec::new();
    push_rect_segs(&mut right_edge, 319.25, 0.0, 320.0, 1.0);
    cases.push(right_edge);

    let mut scan = ScanScratch::default();
    for (ci, segs) in cases.iter().enumerate() {
        let expected = supersample_row(segs, width, Fill::NonZero, 256);
        for cell_acc in [false, true] {
            for crisp in [false, true] {
                let mut plan = row_plan(width as u32, Fill::NonZero);
                plan.cell_accumulation = cell_acc;
                plan.crisp_edges = crisp;
                let mut out = vec![0xA5u8; width];
                rasterize_segments(segs, &plan, &mut scan, &mut out, None);
                for (px, (&got, &exp)) in out.iter().zip(&expected).enumerate() {
                    if crisp {
                        let exp_c = if exp >= 128 { 255 } else { 0 };
                        if exp.abs_diff(128) > 1 {
                            assert_eq!(got, exp_c, "case={ci} cell={cell_acc} crisp x={px}");
                        }
                    } else {
                        assert!(
                            got.abs_diff(exp) <= 1,
                            "case={ci} cell={cell_acc} x={px}: got {got}, expected {exp}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn sparse_subpixel_row_matches_full_fir_and_handles_padding_edges() {
    let width = 120usize; // 360 subpixels + 4 pad > STACK_ROW_ACCUM.
    let mut segs = Vec::new();
    // Touch left FIR pad, leave a wide filled gap, leave a wide empty gap, and touch right pad.
    push_rect_segs(&mut segs, -0.5, 0.0, 40.0, 1.0);
    push_rect_segs(&mut segs, 60.0, 0.0, 62.0, 1.0);
    push_rect_segs(&mut segs, 65.0, 0.0, 66.0, 1.0); // 9 subpixels after 62.0 (right at gap)
    push_rect_segs(&mut segs, 119.5, 0.0, 120.5, 1.0);

    let mut scan = ScanScratch::default();
    for crisp in [false, true] {
        let mut plan = row_plan(width as u32, Fill::NonZero);
        plan.format = Format::Subpixel;
        plan.crisp_edges = crisp;
        let mut out = vec![0xA5u8; width * 3];
        rasterize_segments(&segs, &plan, &mut scan, &mut out, None);
        // Solid interior of first span [2..38] px must be 255; empty gap [42..58] px must be 0.
        assert!(out[6..114].iter().all(|&v| v == 255), "crisp={crisp} solid interior");
        assert!(out[126..174].iter().all(|&v| v == 0), "crisp={crisp} empty gap");
        assert!(out[204..354].iter().all(|&v| v == 0), "crisp={crisp} second empty gap");
        assert!(out[359] > 0, "crisp={crisp} right edge covered");
        // Verify reuse with a fresh empty-on-screen row leaves no residue from sentinel slot.
        let mut empty_out = vec![0x5Au8; width * 3];
        rasterize_segments(&[[200.0, 0.0, 200.0, 1.0], [201.0, 1.0, 201.0, 0.0]], &plan, &mut scan, &mut empty_out, None);
        assert!(empty_out.iter().all(|&v| v == 0), "crisp={crisp} offscreen residue");
    }
}

#[test]
fn thin_diagonal_line_and_wide_outline_on_4k_mask() {
    let (w, h) = (3840u32, 2160u32);
    let line = [
        Command::MoveTo(Point::new(4.0, 4.0)),
        Command::LineTo(Point::new(w as f32 - 4.0, h as f32 - 4.0)),
    ];
    let stroke = Stroke {
        width: 2.0,
        cap: Cap::Round,
        join: Join::Round,
        ..Default::default()
    };
    let mut scratch = Scratch::new();
    let mut out = vec![0xA5u8; (w * h) as usize];
    let p = Mask::with_scratch(&line, &mut scratch)
        .style(stroke)
        .size(w, h)
        .render_into(&mut out, None);
    assert_eq!((p.width, p.height), (w, h));
    // Opposite corners and far-off-diagonal pixels are strictly cleared to 0.
    assert_eq!(out[0], 0);
    assert_eq!(out[(w - 1) as usize], 0);
    assert_eq!(out[((h - 1) * w) as usize], 0);
    assert_eq!(out[(1080 * w + 100) as usize], 0);
    assert_eq!(out[(1080 * w + 3700) as usize], 0);
    // Center of the diagonal is covered.
    let mid = (1080 * w + 1920) as usize;
    assert!(out[mid - 2..=mid + 2].contains(&255));

    // Wide stroked rectangle outline reuses the same scratch and clears the huge interior.
    let rect = rect_cmds(10.0, 10.0, w as f32 - 10.0, 54.0);
    let mut rect_out = vec![0xA5u8; (w * 64) as usize];
    Mask::with_scratch(&rect, &mut scratch)
        .style(stroke)
        .size(w, 64)
        .render_into(&mut rect_out, None);
    let row = &rect_out[(32 * w) as usize..(33 * w) as usize];
    assert!(row[..8].iter().all(|&v| v == 0));
    assert_eq!(row[10], 255);
    assert!(row[12..3828].iter().all(|&v| v == 0));
    assert_eq!(row[3830], 255);
    assert!(row[3832..].iter().all(|&v| v == 0));
}

#[test]
fn incremental_active_edge_sort_and_merge_matches_reference_across_rows() {
    // Mixes long surviving edges that reverse order mid-mask (exceeding the insertion-sort move
    // budget), staggered bursts of newly entering edges at left/middle/right (exercising backward
    // merge and append fast paths), and edges ending on exact integer row boundaries.
    let (w, h) = (96usize, 24usize);
    let mut segs = Vec::new();
    // 24 crossing slanted strips that reverse left-to-right order between row 0 and row 24.
    for i in 0..24 {
        let x_top = 4.0 + i as f32 * 3.5;
        let x_bot = 88.0 - i as f32 * 3.5;
        segs.push([x_top, 0.0, x_bot, h as f32]);
        segs.push([x_bot + 1.25, h as f32, x_top + 1.25, 0.0]);
    }
    // Staggered rectangles entering and leaving on different rows (left, middle, and far right).
    for r in 0..h {
        let y0 = r as f32 + 0.25;
        let y1 = (r as f32 + 2.0).min(h as f32);
        push_rect_segs(&mut segs, 0.5, y0, 2.0, y1);
        let xm = 10.0 + ((r * 19) % 60) as f32;
        push_rect_segs(&mut segs, xm, y0, xm + 2.5, y1);
        push_rect_segs(&mut segs, 92.0, y0, 94.5, y1);
    }

    let mut scan = ScanScratch::default();
    for fill in [Fill::NonZero, Fill::EvenOdd] {
        let mut plan = row_plan(w as u32, fill);
        plan.placement.height = h as u32;
        let mut out = vec![0xA5u8; w * h];
        rasterize_segments(&segs, &plan, &mut scan, &mut out, None);

        // Compare every row against rendering that row in isolation (fresh active list, no
        // carried order from prior rows).
        let mut single_scan = ScanScratch::default();
        let mut single = vec![0u8; w];
        for r in 0..h {
            let mut rp = row_plan(w as u32, fill);
            rp.shift_y = -(r as f32);
            rasterize_segments(&segs, &rp, &mut single_scan, &mut single, None);
            let got = &out[r * w..(r + 1) * w];
            for (x, (&g, &e)) in got.iter().zip(&single).enumerate() {
                assert!(
                    g.abs_diff(e) <= 1,
                    "fill={fill:?} row={r} x={x}: got {g}, isolated {e}"
                );
            }
        }
    }
}

#[test]
fn dense_512_point_miter_polyline_on_large_mask_is_deterministic_and_clean() {
    let (w, h) = (640u32, 360u32);
    let path: Vec<Command> = (0..512usize)
        .map(|i| {
            let t = i as f32;
            let x = w as f32 * t / 512.0;
            let y = h as f32 * (0.5 + 0.35 * (t * t * 0.13).sin());
            let p = Point::new(x, y);
            if i == 0 { Command::MoveTo(p) } else { Command::LineTo(p) }
        })
        .collect();
    let stroke = Stroke {
        width: 2.0,
        miter_limit: 2.0,
        cap: Cap::Square,
        join: Join::Miter,
    };
    let mut scratch = Scratch::new();
    let mut first = Vec::new();
    let mut second = Vec::new();
    let p1 = Mask::with_scratch(&path, &mut scratch)
        .style(stroke)
        .size(w, h)
        .render_into_vec(&mut first);
    let p2 = Mask::new(&path)
        .style(stroke)
        .size(w, h)
        .render_into_vec(&mut second);
    assert_eq!(p1, p2);
    assert_eq!(first, second);
    assert!(first.contains(&255));
    assert!(first[..w as usize].iter().all(|&v| v == 0));
    assert!(first[((h - 1) * w) as usize..].iter().all(|&v| v == 0));
    scratch.reset();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[test]
fn two_edge_run_matches_general_scanline_path_bit_for_bit() {
    // Appending a balanced, off-screen-right vertical pair spanning the full mask height keeps
    // `row_balanced` true and exits grouping at `g_x_min >= grid_w_f`, forcing the general
    // scanline path as an exact reference for the two-edge run fast path.
    struct Case {
        name: &'static str,
        w: usize,
        h: usize,
        segs: Vec<[f32; 4]>,
    }
    let quad = |lx0: f32, lx1: f32, rx0: f32, rx1: f32, y0: f32, y1: f32, flip: bool| {
        if flip {
            vec![[lx1, y1, lx0, y0], [rx0, y0, rx1, y1]]
        } else {
            vec![[lx0, y0, lx1, y1], [rx1, y1, rx0, y0]]
        }
    };
    let mut cases = vec![
        Case { name: "vert_int", w: 8, h: 8, segs: quad(2.0, 2.0, 5.0, 5.0, 0.0, 8.0, false) },
        Case { name: "vert_frac", w: 12, h: 10, segs: quad(2.25, 2.25, 3.75, 3.75, 0.5, 9.25, true) },
        Case { name: "vert_subpx", w: 8, h: 8, segs: quad(3.2, 3.2, 3.7, 3.7, 0.0, 8.0, false) },
        Case { name: "vert_adj", w: 8, h: 8, segs: quad(2.3, 2.3, 3.4, 3.4, 0.0, 8.0, false) },
        Case { name: "diag_steep_pos", w: 24, h: 35, segs: quad(1.3, 19.7, 3.7, 22.1, 0.4, 34.6, false) },
        Case { name: "diag_steep_neg", w: 24, h: 35, segs: quad(19.7, 1.3, 22.1, 3.7, 0.4, 34.6, true) },
        Case { name: "diag_45_thin", w: 20, h: 20, segs: quad(1.1, 16.1, 2.3, 17.3, 1.0, 16.0, false) },
        Case { name: "diag_45_wide", w: 24, h: 35, segs: quad(0.2, 12.2, 10.8, 22.8, 1.0, 33.0, false) },
        Case { name: "diag_shallow", w: 40, h: 12, segs: quad(1.2, 31.2, 4.6, 34.6, 0.5, 11.5, false) },
        Case { name: "diag_overlap", w: 32, h: 16, segs: quad(2.0, 26.0, 2.6, 26.6, 0.0, 16.0, false) },
        Case { name: "wide_gap_heap", w: 300, h: 12, segs: quad(4.2, 9.8, 280.3, 286.1, 0.0, 12.0, false) },
        Case { name: "left_clip", w: 16, h: 12, segs: quad(-6.5, 2.5, 3.25, 10.75, -2.0, 14.0, false) },
        Case { name: "right_clip", w: 16, h: 12, segs: quad(6.25, 14.5, 12.5, 22.0, 0.0, 12.0, true) },
        Case { name: "full_span", w: 16, h: 10, segs: quad(-5.0, -1.0, 17.0, 22.0, 0.0, 10.0, false) },
        Case { name: "exact_bounds", w: 16, h: 10, segs: quad(0.0, 0.0, 16.0, 16.0, 0.0, 10.0, false) },
        Case { name: "last_pixel", w: 16, h: 10, segs: quad(13.2, 14.8, 15.1, 15.9, 0.0, 10.0, false) },
        Case { name: "off_left", w: 16, h: 8, segs: quad(-10.0, -4.0, -8.0, -1.0, 0.0, 8.0, false) },
        Case { name: "off_right", w: 16, h: 8, segs: quad(18.0, 22.0, 20.0, 25.0, 0.0, 8.0, false) },
        Case { name: "bowtie_mid", w: 20, h: 16, segs: quad(2.2, 17.4, 17.1, 2.6, 0.0, 16.0, false) },
        Case { name: "bowtie_exact_row", w: 20, h: 16, segs: quad(2.0, 18.0, 18.0, 2.0, 0.0, 16.0, false) },
        Case { name: "same_dir", w: 16, h: 8, segs: vec![[3.2, 0.0, 3.2, 8.0], [10.4, 0.0, 10.4, 8.0]] },
    ];
    // Include a shape where a third edge enters mid-run and exits before the bottom.
    let mut mid_enter = quad(2.25, 6.25, 16.75, 20.75, 0.0, 20.0, false);
    push_rect_segs(&mut mid_enter, 8.5, 7.3, 12.5, 11.7);
    cases.push(Case { name: "mid_enter_hole", w: 24, h: 20, segs: mid_enter });

    let mut scan_fast = ScanScratch::default();
    let mut scan_ref = ScanScratch::default();
    for case in &cases {
        let mut ref_segs = case.segs.clone();
        let gx = case.w as f32 + 100.0;
        push_rect_segs(&mut ref_segs, gx, 0.0, gx + 1.0, case.h as f32);
        for fill in [Fill::NonZero, Fill::EvenOdd] {
            for crisp in [false, true] {
                for cell_acc in [false, true] {
                    // For degenerate same-direction unclosed edges, only compare balanced cases
                    // because adding a trailing group changes `is_last_group` on an unclosed span.
                    if case.name == "same_dir" && !cell_acc {
                        continue;
                    }
                    let plan = RenderPlan {
                        placement: Placement {
                            left: 0,
                            top: 0,
                            width: case.w as u32,
                            height: case.h as u32,
                        },
                        format: Format::Alpha,
                        origin: Origin::TopLeft,
                        fill,
                        shift_x: 0.0,
                        shift_y: 0.0,
                        crisp_edges: crisp,
                        embolden_aux: false,
                        cell_accumulation: cell_acc,
                    };
                    let mut got = vec![0xA5u8; case.w * case.h];
                    let mut exp = vec![0x5Au8; case.w * case.h];
                    rasterize_segments(&case.segs, &plan, &mut scan_fast, &mut got, None);
                    rasterize_segments(&ref_segs, &plan, &mut scan_ref, &mut exp, None);
                    assert_eq!(
                        got, exp,
                        "case={} fill={fill:?} crisp={crisp} cell={cell_acc}",
                        case.name
                    );
                }
            }
        }
    }

    // Verify custom pitch preserves row padding bytes and short buffers stop cleanly.
    let (w, h, pitch) = (16usize, 12usize, 24usize);
    let segs = quad(2.3, 9.7, 5.1, 12.5, 0.0, h as f32, false);
    let mut plan = row_plan(w as u32, Fill::NonZero);
    plan.placement.height = h as u32;
    let mut pitched = vec![0xEEu8; pitch * h];
    rasterize_segments(&segs, &plan, &mut scan_fast, &mut pitched, Some(pitch));
    let mut tight = vec![0xA5u8; w * h];
    rasterize_segments(&segs, &plan, &mut scan_ref, &mut tight, None);
    for r in 0..h {
        assert_eq!(&pitched[r * pitch..r * pitch + w], &tight[r * w..(r + 1) * w], "row={r}");
        assert!(pitched[r * pitch + w..(r + 1) * pitch].iter().all(|&b| b == 0xEE), "pad row={r}");
    }
    let mut short = vec![0xA5u8; w * 4 + 3];
    rasterize_segments(&segs, &plan, &mut scan_fast, &mut short, None);
    assert_eq!(&short[..w * 4], &tight[..w * 4]);
    assert_eq!(&short[w * 4..], &[0xA5, 0xA5, 0xA5]);
}

#[test]
fn two_edge_stroked_masks_match_general_path_across_sizes_and_origins() {
    let mut scratch = Scratch::new();
    let mut got = Vec::new();
    let mut exp = Vec::new();
    for (w, h, width) in [(8u32, 8u32, 2.0f32), (24, 35, 2.0), (24, 35, 10.0), (35, 24, 2.0), (100, 100, 2.0)] {
        let m = width * 0.5 + 1.0;
        let line = [
            Command::MoveTo(Point::new(m, m)),
            Command::LineTo(Point::new(w as f32 - m, h as f32 - m)),
        ];
        // Guard line far off-screen right forces >2 active edges on every row without touching
        // any pixel inside `[0, w)`.
        let gx = w as f32 + 200.0 + width;
        let mut guarded = line.to_vec();
        guarded.push(Command::MoveTo(Point::new(gx, -10.0)));
        guarded.push(Command::LineTo(Point::new(gx, h as f32 + 10.0)));
        for cap in [Cap::Butt, Cap::Square, Cap::Round] {
            for origin in [Origin::TopLeft, Origin::BottomLeft] {
                let stroke = Stroke { width, miter_limit: 10.0, cap, join: Join::Miter };
                Mask::with_scratch(&line, &mut scratch)
                    .style(stroke)
                    .origin(origin)
                    .size(w, h)
                    .render_into_vec(&mut got);
                Mask::with_scratch(&guarded, &mut scratch)
                    .style(stroke)
                    .origin(origin)
                    .size(w, h)
                    .render_into_vec(&mut exp);
                assert_eq!(got, exp, "{w}x{h} width={width} cap={cap:?} origin={origin:?}");
            }
        }
    }
}
