use crate::aaa::blit::{STACK_SPAN, blit_full_alpha, safely_add};
use crate::aaa::edge::STACK_EDGES;
use crate::aaa::flatten::{BoundsAcc, flatten_commands, flatten_path_buf};
use crate::aaa::scan::{RenderPlan, STACK_ROW_ACCUM, ScanScratch, rasterize_segments};
use crate::aaa::{
    AaaMask, Mask, Rule, STACK_EDGE_ORDER, STACK_MASK_BYTES, Scratch, Style, fill_bounded,
    fill_bounded_with_scratch, fill_tight_with_scratch,
};
use crate::geom::{Cap, Command, Fill, Format, Join, Origin, Placement, Point, Transform, Vector};
use crate::path_stroke::{PathBuf, PathBuilder, Stroke, Verb};

fn rect_cmds(x0: f32, y0: f32, x1: f32, y1: f32) -> [Command; 5] {
    [
        Command::MoveTo(Point::new(x0, y0)),
        Command::LineTo(Point::new(x1, y0)),
        Command::LineTo(Point::new(x1, y1)),
        Command::LineTo(Point::new(x0, y1)),
        Command::Close,
    ]
}

#[test]
fn axis_aligned_rect_alpha_and_fractional_placement() {
    let cmds = rect_cmds(0.5, 0.25, 2.5, 2.25);
    let (data, at) = Mask::new(&cmds)
        .format(Format::Alpha)
        .origin(Origin::TopLeft)
        .render();
    assert_eq!(
        at,
        Placement {
            left: 0,
            top: 0,
            width: 3,
            height: 3,
        }
    );
    assert_eq!(data[0], (0.375 * 255.0 + 0.5) as u8);
    assert_eq!(data[1], (0.75 * 255.0 + 0.5) as u8);
    assert_eq!(data[2], (0.375 * 255.0 + 0.5) as u8);
    assert_eq!(data[3], 128);
    assert_eq!(data[4], 255);
    assert_eq!(data[5], 128);
    assert_eq!(data[6], (0.125 * 255.0 + 0.5) as u8);
    assert_eq!(data[7], (0.25 * 255.0 + 0.5) as u8);
    assert_eq!(data[8], (0.125 * 255.0 + 0.5) as u8);
}

#[test]
fn bottom_left_origin_places_top_above_baseline() {
    let cmds = rect_cmds(2.0, -1.5, 4.0, 3.25);
    let (data, at) = Mask::new(&cmds).origin(Origin::BottomLeft).render();
    assert_eq!(
        at,
        Placement {
            left: 2,
            top: 4,
            width: 2,
            height: 6,
        }
    );
    assert_eq!(data[0], 64);
    assert_eq!(data[1], 64);
    for row in 1..=4 {
        assert_eq!(data[row * 2], 255);
        assert_eq!(data[row * 2 + 1], 255);
    }
    assert_eq!(data[10], 128);
    assert_eq!(data[11], 128);
}

#[test]
fn overlapping_half_pixel_rects_respect_nonzero_and_evenodd() {
    let mut cmds = Vec::new();
    cmds.extend_from_slice(&rect_cmds(0.0, 0.0, 0.5, 1.0));
    cmds.extend_from_slice(&rect_cmds(0.0, 0.0, 0.5, 1.0));

    let (nz, p_nz) = Mask::new(&cmds).style(Fill::NonZero).size(1, 1).render();
    let (eo, p_eo) = Mask::new(&cmds).style(Fill::EvenOdd).size(1, 1).render();
    assert_eq!(
        p_nz,
        Placement {
            left: 0,
            top: 0,
            width: 1,
            height: 1
        }
    );
    assert_eq!(p_eo, p_nz);
    assert_eq!(nz[0], 128, "two identical half-pixel rects must cover 0.5 under NonZero");
    assert_eq!(eo[0], 0, "two identical half-pixel rects must cancel to 0 under EvenOdd");

    let mut tall = Vec::new();
    tall.extend_from_slice(&rect_cmds(0.0, 0.0, 1.0, 0.5));
    tall.extend_from_slice(&rect_cmds(0.0, 0.0, 1.0, 0.5));
    let (nz_t, _) = Mask::new(&tall).style(Fill::NonZero).size(1, 1).render();
    let (eo_t, _) = Mask::new(&tall).style(Fill::EvenOdd).size(1, 1).render();
    assert_eq!(nz_t[0], 128);
    assert_eq!(eo_t[0], 0);
}

#[test]
fn fill_nonzero_vs_evenodd_concentric_squares() {
    let mut cmds = Vec::new();
    cmds.extend_from_slice(&rect_cmds(0.0, 0.0, 8.0, 8.0));
    cmds.extend_from_slice(&rect_cmds(2.0, 2.0, 6.0, 6.0));
    let (nz, p_nz) = Mask::new(&cmds).style(Fill::NonZero).render();
    let (eo, p_eo) = Mask::new(&cmds).style(Fill::EvenOdd).render();
    assert_eq!(p_nz, p_eo);
    assert_eq!(nz[4 * 8 + 4], 255);
    assert_eq!(eo[4 * 8 + 4], 0);
    assert_eq!(eo[0], 255);
}

#[test]
fn gentle_quadratic_curve_never_disappears_or_clips_extrema() {
    let cmds = [
        Command::MoveTo(Point::new(0.0, 1.0)),
        Command::QuadTo(Point::new(5.0, 1.125), Point::new(10.0, 1.0)),
        Command::Close,
    ];
    let (data, at) = Mask::new(&cmds).origin(Origin::TopLeft).render();
    assert_eq!(
        at,
        Placement {
            left: 0,
            top: 1,
            width: 10,
            height: 1,
        }
    );
    assert!(
        data.iter().any(|&v| v > 0),
        "gentle curve (0,1)->(5,1.125)->(10,1) must produce non-zero coverage"
    );
    assert!(data[4] > 0 && data[5] > 0, "peak pixels around x=5 must be covered");
}

#[test]
fn subpixel_format_applies_energy_conserving_lcd_fir_filter() {
    let cmds = rect_cmds(1.0 / 3.0, 0.0, 4.0 / 3.0, 1.0);
    let (data, at) = Mask::new(&cmds)
        .format(Format::Subpixel)
        .origin(Origin::TopLeft)
        .render();
    assert_eq!(
        at,
        Placement {
            left: -1,
            top: 0,
            width: 4,
            height: 1,
        }
    );
    assert_eq!(data.len(), 12);
    let sum_r: u32 = data.chunks_exact(3).map(|p| u32::from(p[0])).sum();
    let sum_g: u32 = data.chunks_exact(3).map(|p| u32::from(p[1])).sum();
    let sum_b: u32 = data.chunks_exact(3).map(|p| u32::from(p[2])).sum();
    assert!(sum_r.abs_diff(255) <= 2, "R energy {sum_r}");
    assert!(sum_g.abs_diff(255) <= 2, "G energy {sum_g}");
    assert!(sum_b.abs_diff(255) <= 2, "B energy {sum_b}");
    for px in data.chunks_exact(3) {
        assert!(
            px[0].abs_diff(px[1]) < 200 && px[1].abs_diff(px[2]) < 200,
            "fringe in {px:?}"
        );
    }

    let wide = rect_cmds(0.0, 0.0, 4.0, 1.0);
    let (wdata, wat) = Mask::new(&wide)
        .format(Format::Subpixel)
        .size(4, 1)
        .render();
    assert_eq!(wat.width, 4);
    assert_eq!(&wdata[3..6], &[255, 255, 255]);
    assert_eq!(&wdata[6..9], &[255, 255, 255]);
}

#[test]
fn stroke_caps_joins_dashes_transform_and_embolden() {
    let line = [
        Command::MoveTo(Point::new(2.0, 5.0)),
        Command::LineTo(Point::new(14.0, 5.0)),
    ];
    let mut round = Stroke::new(4.0);
    round.cap(Cap::Round).join(Join::Round);
    let (butt_px, butt_at) = Mask::new(&line).style(Stroke::new(4.0)).render();
    let (round_px, round_at) = Mask::new(&line).style(round).render();
    assert!(round_at.width > butt_at.width, "round caps extend beyond butt caps");
    assert!(butt_px.contains(&255));
    assert!(round_px.contains(&255));

    let (_, scaled_at) = Mask::new(&line)
        .style(Stroke::new(2.0))
        .transform(Some(Transform::scale(2.0, 2.0)))
        .render();
    assert_eq!(scaled_at.height, 4, "2px stroke scaled 2x must be 4px tall");

    let (dashed, dash_at) = Mask::new(&line)
        .style(Stroke::new(2.0))
        .dashes(&[4.0, 4.0], 0.0)
        .size(16, 10)
        .render();
    assert_eq!((dash_at.width, dash_at.height), (16, 10));
    assert_eq!(dashed[5 * 16 + 4], 255);
    assert_eq!(dashed[5 * 16 + 8], 0);
    assert_eq!(dashed[5 * 16 + 12], 255);

    let glyph = rect_cmds(2.0, 2.0, 8.0, 8.0);
    let (fill_px, fill_at) = Mask::new(&glyph).origin(Origin::BottomLeft).render();
    let (bold_px, bold_at) = Mask::new(&glyph)
        .style(Style::Embolden(Stroke::new(2.0)))
        .origin(Origin::BottomLeft)
        .render();
    assert!(bold_at.width > fill_at.width && bold_at.height > fill_at.height);
    let dx = fill_at.left - bold_at.left;
    let dy = bold_at.top - fill_at.top;
    for r in 0..fill_at.height as i32 {
        for c in 0..fill_at.width as i32 {
            let f = fill_px[(r * fill_at.width as i32 + c) as usize];
            let b = bold_px[((r + dy) * bold_at.width as i32 + (c + dx)) as usize];
            assert!(b >= f, "embolden must cover fill at ({c}, {r}): {b} < {f}");
        }
    }
}

#[test]
fn post_close_line_to_continues_from_closed_contour_start() {
    let cmds = [
        Command::MoveTo(Point::new(0.0, 0.0)),
        Command::LineTo(Point::new(4.0, 0.0)),
        Command::LineTo(Point::new(4.0, 4.0)),
        Command::Close,
        Command::LineTo(Point::new(0.0, 4.0)),
        Command::LineTo(Point::new(4.0, 4.0)),
        Command::Close,
    ];
    let (data, at) = Mask::new(&cmds).size(4, 4).render();
    assert_eq!((at.width, at.height), (4, 4));
    assert_eq!(
        data[3 * 4],
        255,
        "second triangle starting from post-Close start must be filled"
    );
    assert_eq!(data[3], 255);
}

#[test]
fn offset_and_render_offset_semantics() {
    let cmds = rect_cmds(0.0, 0.0, 2.0, 2.0);
    let (d0, p0) = Mask::new(&cmds).render();
    let (d1, p1) = Mask::new(&cmds).offset(Vector::new(10.0, 5.0)).render();
    assert_eq!(p1.left, p0.left + 10);
    assert_eq!(p1.top, p0.top + 5);
    assert_eq!(d0, d1);

    let (d2, _) = Mask::new(&cmds)
        .size(6, 4)
        .offset(Vector::new(1.0, 0.0))
        .render_offset(Vector::new(2.0, 1.0))
        .render();
    assert_eq!(d2[6 + 3], 255);
    assert_eq!(d2[6 + 2], 0);
}

#[test]
fn extreme_coordinates_budgets_and_crisp_edges() {
    let huge = rect_cmds(-100_000.0, -100_000.0, 100_000.0, 100_000.0);
    let mut scratch = Scratch::new();
    let mut out = vec![0u8; 32 * 32];
    let at = Mask::with_scratch(&huge, &mut scratch)
        .size(32, 32)
        .render_into(&mut out, None);
    assert_eq!(
        at,
        Placement {
            left: 0,
            top: 0,
            width: 32,
            height: 32,
        }
    );
    assert!(out.iter().all(|&v| v == 255));

    let (auto_huge, auto_at) = Mask::with_scratch(&huge, &mut scratch).render();
    assert!(auto_huge.is_empty());
    assert_eq!(auto_at, Placement::default());

    let small = rect_cmds(0.0, 0.0, 2.0, 2.0);
    let (oom_buf, oom_at) = Mask::new(&small).size(100_000, 100_000).render();
    assert!(oom_buf.is_empty());
    assert_eq!(oom_at, Placement::default());

    let (oom_rgb, oom_rgb_at) = Mask::new(&small)
        .format(Format::Subpixel)
        .size(5000, 5000)
        .render();
    assert!(oom_rgb.is_empty());
    assert_eq!(oom_rgb_at, Placement::default());

    let half = rect_cmds(0.25, 0.0, 2.75, 2.0);
    let (crisp, _) = Mask::new(&half).size(3, 2).crisp_edges(true).render();
    assert!(crisp.iter().all(|&v| v == 0 || v == 255));
    assert_eq!(&crisp[0..3], &[255, 255, 255]);
}

#[test]
fn curves_transform_offset_and_scratch_reuse_parity() {
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 12.0);
    let circle = pb.finish().unwrap();

    let mut scratch = Scratch::new();
    let (a, pa) = Mask::from_path(&circle, &mut scratch).size(32, 32).render();
    assert_eq!(a[16 * 32 + 16], 255);
    assert_eq!(a[0], 0);

    let cubic = [
        Command::MoveTo(Point::new(0.0, 0.0)),
        Command::CurveTo(
            Point::new(0.0, 10.0),
            Point::new(10.0, 10.0),
            Point::new(10.0, 0.0),
        ),
        Command::QuadTo(Point::new(5.0, -4.0), Point::new(0.0, 0.0)),
        Command::Close,
    ];
    let tf = Transform::translation(1.25, -0.5).then(&Transform::scale(1.5, 1.5));
    let (fresh, pf) = Mask::new(&cubic)
        .transform(Some(tf))
        .origin(Origin::BottomLeft)
        .offset(Vector::new(0.25, 0.0))
        .render();
    let (reused, pr) = Mask::with_scratch(&cubic, &mut scratch)
        .transform(Some(tf))
        .origin(Origin::BottomLeft)
        .offset(Vector::new(0.25, 0.0))
        .render();
    assert_eq!(pf, pr);
    assert_eq!(fresh, reused);
    assert!(scratch.heap_bytes() > 0);
    scratch.reset();
    assert_eq!(scratch.heap_bytes(), 0);
    assert_eq!(pa.width, 32);
}

#[test]
fn empty_and_non_finite_paths_return_empty_without_panicking() {
    let empty: [Command; 0] = [];
    let (buf, at) = Mask::new(&empty).render();
    assert!(buf.is_empty());
    assert_eq!(at, Placement::default());

    let nan_cmds = rect_cmds(f32::NAN, 0.0, 10.0, 10.0);
    let (buf2, at2) = Mask::new(&nan_cmds).render();
    assert!(buf2.is_empty());
    assert_eq!(at2, Placement::default());
}

fn rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    pb.finish().expect("non-empty rect path")
}

#[test]
fn fill_bounded_rejects_short_slices_and_fixed_point_overflow_coordinates() {
    let small = rect_path(2.0, 2.0, 6.0, 6.0);

    let mut short = vec![0xA5u8; 63];
    assert_eq!(fill_bounded(&small, Rule::NonZero, 8, 8, &mut short), None);
    assert!(short.iter().all(|&b| b == 0xA5));

    let mut empty = Vec::new();
    assert_eq!(fill_bounded(&small, Rule::NonZero, 0, 8, &mut empty), None);
    assert_eq!(fill_bounded(&small, Rule::NonZero, 8, 0, &mut empty), None);

    let mut guard = vec![0xA5u8; 16];
    assert_eq!(
        fill_bounded(&small, Rule::NonZero, usize::MAX, 2, &mut guard),
        None
    );
    assert!(guard.iter().all(|&b| b == 0xA5));

    let mut padded = vec![0xA5u8; 70];
    assert_eq!(
        fill_bounded(&small, Rule::NonZero, 8, 8, &mut padded),
        Some([2, 2, 6, 6])
    );
    for y in 0..8 {
        for x in 0..8 {
            let expected = if (2..6).contains(&x) && (2..6).contains(&y) {
                255
            } else {
                0xA5
            };
            assert_eq!(padded[y * 8 + x], expected);
        }
    }
    assert!(padded[64..].iter().all(|&b| b == 0xA5));

    let at_limit = rect_path(8180.0, 0.0, 8191.0, 4.0);
    let mut wide = vec![0u8; 8192 * 4];
    assert_eq!(
        fill_bounded(&at_limit, Rule::NonZero, 8192, 4, &mut wide),
        Some([8180, 0, 8191, 4])
    );
    assert_eq!(wide[8185], 255);
    assert_eq!(wide[8179], 0);

    // Coordinates past 8191 are clipped in f64 to the padded target viewport without overflow.
    let over_limit = rect_path(8180.0, 0.0, 8192.0, 4.0);
    let mut wide_guard = vec![0x5Au8; 8192 * 4];
    assert_eq!(
        fill_bounded(&over_limit, Rule::NonZero, 8192, 4, &mut wide_guard),
        Some([8180, 0, 8192, 4])
    );
    assert_eq!(wide_guard[8179], 0x5A);
    assert!(wide_guard[8180..8192].iter().all(|&b| b == 255));

    let frac_over = rect_path(8180.0, 0.0, 8191.5, 4.0);
    wide_guard.fill(0x5A);
    assert_eq!(
        fill_bounded(&frac_over, Rule::NonZero, 8192, 4, &mut wide_guard),
        Some([8180, 0, 8192, 4])
    );
    assert_eq!(wide_guard[8179], 0x5A);
    assert!(wide_guard[8180..8191].iter().all(|&b| b == 255));
    assert!((120..=136).contains(&wide_guard[8191]), "half-covered edge: {}", wide_guard[8191]);

    // Non-finite coordinates are still rejected without touching the output buffer.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut mutated = rect_path(1.0, 1.0, 5.0, 5.0);
        mutated.points[0].x = bad;
        let mut buf = vec![0x5Au8; 64];
        assert_eq!(fill_bounded(&mutated, Rule::NonZero, 8, 8, &mut buf), None);
        assert!(buf.iter().all(|&b| b == 0x5A));
    }
    // Finite mutated points past ±8191 (even with stale bounds) clip cleanly without overflow.
    for huge in [8192.0, -8192.0] {
        let mut mutated = rect_path(1.0, 1.0, 5.0, 5.0);
        mutated.points[0].x = huge;
        let mut buf = vec![0u8; 64];
        assert!(fill_bounded(&mutated, Rule::NonZero, 8, 8, &mut buf).is_some());
    }
}

#[test]
fn flatten_without_leading_move_to_uses_transformed_origin() {
    let tf = Some(Transform::translation(10.0, 20.0));
    let implicit_cmds = [
        Command::LineTo(Point::new(4.0, 0.0)),
        Command::LineTo(Point::new(4.0, 4.0)),
        Command::LineTo(Point::new(0.0, 4.0)),
        Command::Close,
    ];
    let explicit_cmds = [
        Command::MoveTo(Point::ZERO),
        Command::LineTo(Point::new(4.0, 0.0)),
        Command::LineTo(Point::new(4.0, 4.0)),
        Command::LineTo(Point::new(0.0, 4.0)),
        Command::Close,
    ];
    let (mut imp_segs, mut exp_segs) = (Vec::new(), Vec::new());
    let (mut imp_bounds, mut exp_bounds) = (BoundsAcc::new(), BoundsAcc::new());
    assert!(flatten_commands(&implicit_cmds, tf, &mut imp_segs, &mut imp_bounds));
    assert!(flatten_commands(&explicit_cmds, tf, &mut exp_segs, &mut exp_bounds));
    assert_eq!(imp_segs, exp_segs);
    assert_eq!(imp_bounds.finish(), Some((10.0, 20.0, 14.0, 24.0)));

    let mut path = PathBuf::new();
    path.verbs = vec![Verb::Line, Verb::Line, Verb::Line, Verb::Close];
    path.points = vec![Point::new(4.0, 0.0), Point::new(4.0, 4.0), Point::new(0.0, 4.0)];
    let mut pb_segs = Vec::new();
    let mut pb_bounds = BoundsAcc::new();
    assert!(flatten_path_buf(&path, tf, &mut pb_segs, &mut pb_bounds));
    assert_eq!(pb_segs, exp_segs);
    assert_eq!(pb_bounds.finish(), Some((10.0, 20.0, 14.0, 24.0)));
}

fn single_row_plan() -> RenderPlan {
    RenderPlan {
        placement: Placement {
            left: 0,
            top: 0,
            width: 8,
            height: 1,
        },
        format: Format::Alpha,
        origin: Origin::TopLeft,
        fill: Fill::NonZero,
        shift_x: 0.0,
        shift_y: 0.0,
        crisp_edges: false,
        embolden_aux: false,
        cell_accumulation: false,
    }
}

#[test]
fn scan_row_crossing_probe_cap_preserves_in_bounds_coverage() {
    let plan = single_row_plan();
    let mut scan = ScanScratch::default();
    let hourglass = [[2.0, 0.0, 4.0, 1.0], [2.0, 1.0, 4.0, 0.0]];
    let mut base = vec![0u8; 8];
    rasterize_segments(&hourglass, &plan, &mut scan, &mut base, None);
    assert!(base[2] > 0 && base[2] == base[3]);

    // Steep canceling pair extrapolates past x = 1000 so subsequent disjoint edges trigger
    // backward probing until MAX_ROW_CROSSING_PROBES stops the inner scan.
    let mut segs = hourglass.to_vec();
    segs.push([10.0, 0.0, 260.0, 0.25]);
    segs.push([260.0, 0.25, 10.0, 0.0]);
    for k in 0..250 {
        let x = 12.0 + k as f32 * 0.5;
        segs.push([x, 0.5, x, 1.0]);
        segs.push([x, 1.0, x, 0.5]);
    }
    let mut out = vec![0u8; 8];
    rasterize_segments(&segs, &plan, &mut scan, &mut out, None);
    assert_eq!(out, base);
}

#[test]
fn scan_row_y_event_limit_preserves_in_bounds_coverage() {
    let plan = single_row_plan();
    let mut scan = ScanScratch::default();
    let hourglass = [[2.0, 0.0, 4.0, 1.0], [2.0, 1.0, 4.0, 0.0]];
    let mut base = vec![0u8; 8];
    rasterize_segments(&hourglass, &plan, &mut scan, &mut base, None);
    assert!(base[2] > 0 && base[2] == base[3]);

    // Separate row without probe-heavy edges: 8 canceling pairs intersecting at (32, 0.5) yield
    // 112 pairwise crossings, hitting MAX_ROW_Y_EVENTS before MAX_ROW_CROSSING_PROBES.
    let mut segs = hourglass.to_vec();
    for k in 0..8 {
        let dx = k as f32;
        segs.push([16.0 + dx, 0.0, 48.0 - dx, 1.0]);
        segs.push([48.0 - dx, 1.0, 16.0 + dx, 0.0]);
    }
    let mut out = vec![0u8; 8];
    rasterize_segments(&segs, &plan, &mut scan, &mut out, None);
    assert_eq!(out, base);
}
fn shallow_triangle(span: f32, y0: f32, y1: f32, y2: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, y0);
    pb.line_to(span, y1);
    pb.line_to(0.0, y2);
    pb.close();
    pb.finish().expect("non-empty triangle")
}

fn zigzag_polygon(teeth: usize) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(1.0, 2.0);
    for i in 0..teeth {
        let x_mid = 3.0 + i as f32 * 4.0;
        let x_end = 5.0 + i as f32 * 4.0;
        pb.line_to(x_mid, 24.0);
        pb.line_to(x_end, 4.0);
    }
    let end_x = 1.0 + teeth as f32 * 4.0;
    pb.line_to(end_x, 30.0);
    pb.line_to(1.0, 30.0);
    pb.close();
    pb.finish().expect("non-empty zigzag")
}

fn concentric_squares() -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(4.0, 4.0);
    pb.line_to(28.0, 4.0);
    pb.line_to(28.0, 28.0);
    pb.line_to(4.0, 28.0);
    pb.close();
    pb.move_to(10.0, 10.0);
    pb.line_to(22.0, 10.0);
    pb.line_to(22.0, 22.0);
    pb.line_to(10.0, 22.0);
    pb.close();
    pb.finish().expect("non-empty concentric squares")
}

#[test]
fn fill_bounded_with_scratch_matches_fresh_across_stack_and_heap_thresholds() {
    assert_eq!(STACK_SPAN, 512);
    assert_eq!(STACK_EDGES, 32);
    assert_eq!(STACK_EDGE_ORDER, 128);
    assert_eq!(STACK_MASK_BYTES, 1026);

    let cases: Vec<(PathBuf, Rule, usize, usize)> = vec![
        // Tiny (mask <= STACK_MASK_BYTES, span <= STACK_SPAN, edges <= STACK_EDGES).
        (rect_path(2.0, 2.0, 14.0, 14.0), Rule::NonZero, 24, 24),
        // Shallow-slope wide triangles below, at, and above STACK_SPAN (both partial and full row alpha).
        (shallow_triangle(64.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(511.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(512.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(700.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(700.0, 0.0, 1.0, 1.0), Rule::NonZero, 720, 4),
        // Mask exceeding STACK_MASK_BYTES (40 * 40 + 2 = 1602 > 1026) and back down.
        (rect_path(3.25, 4.5, 43.25, 44.5), Rule::NonZero, 64, 64),
        (rect_path(1.0, 1.0, 33.0, 33.0), Rule::NonZero, 40, 40),
        (rect_path(5.0, 5.0, 11.0, 11.0), Rule::NonZero, 20, 20),
        // Edge counts below and above STACK_EDGES (32) and STACK_EDGE_ORDER (128).
        (zigzag_polygon(8), Rule::NonZero, 400, 36),
        (zigzag_polygon(80), Rule::NonZero, 400, 36),
        (zigzag_polygon(80), Rule::EvenOdd, 400, 36),
        // Overlapping concentric squares under both fill rules.
        (concentric_squares(), Rule::NonZero, 32, 32),
        (concentric_squares(), Rule::EvenOdd, 32, 32),
        // Re-check narrow wide-span fallback after large buffers were dirtied.
        (shallow_triangle(560.0, 0.5, 0.75, 1.0), Rule::EvenOdd, 720, 4),
        (shallow_triangle(18.0, 0.25, 0.75, 1.0), Rule::NonZero, 32, 4),
    ];

    let mut scratch = Scratch::new();
    let mut expected_buf = Vec::new();
    let mut actual_buf = Vec::new();
    let mut peak_bytes = 0usize;

    for round in 0..2 {
        for (idx, (path, rule, w, h)) in cases.iter().enumerate() {
            let len = w * h;
            expected_buf.clear();
            expected_buf.resize(len, 0xA5);
            actual_buf.clear();
            actual_buf.resize(len, 0xA5);

            let exp_rect = fill_bounded(path, *rule, *w, *h, &mut expected_buf);
            let act_rect =
                fill_bounded_with_scratch(path, *rule, *w, *h, &mut scratch, &mut actual_buf);
            assert_eq!(act_rect, exp_rect, "rect mismatch round={round} case={idx}");
            assert_eq!(actual_buf, expected_buf, "pixel mismatch round={round} case={idx}");
        }
        if round == 0 {
            peak_bytes = scratch.heap_bytes();
            assert!(peak_bytes > 0);
        } else {
            assert_eq!(
                scratch.heap_bytes(),
                peak_bytes,
                "reused AAA scratch reallocated on identical second round"
            );
        }
    }

    // Verify concentric NonZero vs EvenOdd center coverage and untouched sentinel outside dirty rect.
    let rings = concentric_squares();
    let mut nz = vec![0xA5u8; 32 * 32];
    let mut eo = vec![0xA5u8; 32 * 32];
    assert_eq!(
        fill_bounded_with_scratch(&rings, Rule::NonZero, 32, 32, &mut scratch, &mut nz),
        Some([4, 4, 28, 28])
    );
    assert_eq!(
        fill_bounded_with_scratch(&rings, Rule::EvenOdd, 32, 32, &mut scratch, &mut eo),
        Some([4, 4, 28, 28])
    );
    assert_eq!(nz[16 * 32 + 16], 255);
    assert_eq!(eo[16 * 32 + 16], 0);
    assert_eq!(eo[6 * 32 + 6], 255);
    assert_eq!(eo[32 + 1], 0xA5);

    // Empty, degenerate, offscreen, and overflowing inputs leave output untouched even after warm fills.
    let empty = PathBuf::new();
    let mut pb_h = PathBuilder::new();
    pb_h.move_to(2.0, 5.0);
    pb_h.line_to(50.0, 5.0);
    let horiz = pb_h.finish().expect("horizontal line");
    let offscreen = rect_path(100.0, 100.0, 120.0, 120.0);
    let mut guard = vec![0x5Au8; 64];
    for p in [&empty, &horiz, &offscreen] {
        assert_eq!(fill_bounded_with_scratch(p, Rule::NonZero, 8, 8, &mut scratch, &mut guard), None);
        assert!(guard.iter().all(|&b| b == 0x5A));
    }
    assert_eq!(
        fill_bounded_with_scratch(&rings, Rule::NonZero, usize::MAX, 2, &mut scratch, &mut guard),
        None
    );
    assert_eq!(fill_bounded_with_scratch(&rings, Rule::NonZero, 0, 8, &mut scratch, &mut []), None);
    assert_eq!(fill_bounded_with_scratch(&rings, Rule::NonZero, 8, 0, &mut scratch, &mut []), None);
    assert!(guard.iter().all(|&b| b == 0x5A));

    scratch.reset();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[test]
fn scan_row_stack_and_heap_paths_match_fresh_without_bleed() {
    assert_eq!(STACK_ROW_ACCUM, 256);
    let rings = concentric_squares();
    let mut reused = Scratch::new();

    for (fmt, widths) in [
        (Format::Alpha, &[16u32, 255, 256, 400, 16, 256][..]),
        (Format::Subpixel, &[16u32, 83, 84, 85, 120, 16, 84][..]),
    ] {
        for &w in widths {
            for fill in [Fill::NonZero, Fill::EvenOdd] {
                for cell_acc in [false, true] {
                    if cell_acc && fmt == Format::Subpixel {
                        continue;
                    }
                    let mut fresh = Scratch::new();
                    let (exp, ep) = Mask::from_path(&rings, &mut fresh)
                        .style(fill)
                        .format(fmt)
                        .size(w, 32)
                        .cell_accumulation(cell_acc)
                        .render();
                    let (act, ap) = Mask::from_path(&rings, &mut reused)
                        .style(fill)
                        .format(fmt)
                        .size(w, 32)
                        .cell_accumulation(cell_acc)
                        .render();
                    assert_eq!(ap, ep);
                    assert_eq!(act, exp, "mismatch fmt={fmt:?} w={w} fill={fill:?} cell={cell_acc}");
                }
            }
        }
    }

    // Even-length and odd-length dashes plus embolden aux_mask reuse across varying sizes.
    let stroke = Stroke { width: 2.0, ..Stroke::default() };
    for dashes in [&[4.0f32, 2.0][..], &[3.0f32, 1.0, 2.0][..]] {
        let mut fresh = Scratch::new();
        let (exp, ep) = Mask::from_path(&rings, &mut fresh)
            .style(stroke)
            .dashes(dashes, 0.5)
            .size(32, 32)
            .render();
        let (act, ap) = Mask::from_path(&rings, &mut reused)
            .style(stroke)
            .dashes(dashes, 0.5)
            .size(32, 32)
            .render();
        assert_eq!(ap, ep);
        assert_eq!(act, exp);
    }
    for side in [64u32, 16, 48] {
        let mut fresh = Scratch::new();
        let (exp, ep) = Mask::from_path(&rings, &mut fresh).embolden(1.5).size(side, side).render();
        let (act, ap) = Mask::from_path(&rings, &mut reused).embolden(1.5).size(side, side).render();
        assert_eq!(ap, ep);
        assert_eq!(act, exp);
    }
}

#[test]
fn path_buf_copy_from_reuses_capacity_and_overwrites_conics() {
    let mut pb = PathBuilder::new();
    pb.set_keep_conics(true);
    pb.move_to(0.0, 0.0);
    for i in 0..24 {
        let x = (i + 1) as f32 * 5.0;
        pb.conic_to(x - 2.0, 12.0, x, 0.0, 0.7);
    }
    pb.close();
    let big = pb.finish().expect("big conic path");
    assert!(!big.weights().is_empty());

    let small = rect_path(3.0, 4.0, 9.0, 11.0);
    let mut dst = PathBuf::new();
    dst.copy_from(&big);
    assert_eq!(dst, big);
    let v_snap = (dst.verbs.as_ptr(), dst.verbs.capacity());
    let p_snap = (dst.points.as_ptr(), dst.points.capacity());
    let w_snap = (dst.weights.as_ptr(), dst.weights.capacity());

    dst.copy_from(&small);
    assert_eq!(dst, small);
    assert_eq!(dst.bounds(), small.bounds());
    assert!(dst.weights().is_empty());
    assert_eq!((dst.verbs.as_ptr(), dst.verbs.capacity()), v_snap);
    assert_eq!((dst.points.as_ptr(), dst.points.capacity()), p_snap);
    assert_eq!((dst.weights.as_ptr(), dst.weights.capacity()), w_snap);
}

#[test]
fn fill_tight_with_scratch_matches_fill_bounded_and_reuses_dirty_buffer() {
    let mut scratch = Scratch::new();
    let mut tight = Vec::new();

    // Small shape inside a large canvas allocates only its clipped bounding box.
    let small = rect_path(200.0, 300.0, 212.0, 316.0);
    assert_eq!(
        fill_tight_with_scratch(&small, Rule::NonZero, 512, 512, &mut scratch, &mut tight),
        Some([200, 300, 212, 316])
    );
    assert_eq!(tight.len(), 12 * 16);
    assert!(tight.capacity() < 512 * 512);
    assert!(tight.iter().all(|&b| b == 255));

    // Exercises stack-tier boundaries (16, 64, 512), heap spill, clipped edges, masked vs snapped,
    // both fill rules, and dirty-prefix reuse across shrinking shapes.
    let mut right_slope_pb = PathBuilder::new();
    right_slope_pb.move_to(0.25, 0.0);
    right_slope_pb.line_to(140.75, 0.0);
    right_slope_pb.line_to(70.5, 1.0);
    right_slope_pb.close();
    let right_slope = right_slope_pb.finish().expect("triangle");

    let cases: Vec<(PathBuf, Rule, usize, usize)> = vec![
        (shallow_triangle(4.0, 0.25, 0.75, 1.0), Rule::NonZero, 32, 4),
        (shallow_triangle(14.0, 0.25, 0.75, 1.0), Rule::NonZero, 32, 4),
        (shallow_triangle(15.0, 0.25, 0.75, 1.0), Rule::NonZero, 32, 4),
        (shallow_triangle(16.0, 0.25, 0.75, 1.0), Rule::NonZero, 32, 4),
        (shallow_triangle(62.0, 0.25, 0.75, 1.0), Rule::NonZero, 96, 4),
        (shallow_triangle(63.0, 0.25, 0.75, 1.0), Rule::NonZero, 96, 4),
        (shallow_triangle(64.0, 0.25, 0.75, 1.0), Rule::NonZero, 96, 4),
        (shallow_triangle(200.0, 0.0, 1.0, 1.0), Rule::NonZero, 256, 4),
        (shallow_triangle(511.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(512.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (shallow_triangle(640.0, 0.25, 0.75, 1.0), Rule::NonZero, 720, 4),
        (right_slope, Rule::NonZero, 160, 4),
        (rect_path(-10.25, -5.5, 12.75, 8.25), Rule::NonZero, 64, 64),
        (rect_path(50.25, 48.5, 90.0, 80.0), Rule::NonZero, 64, 64),
        (rect_path(3.25, 4.5, 43.25, 44.5), Rule::NonZero, 128, 128),
        (concentric_squares(), Rule::NonZero, 32, 32),
        (concentric_squares(), Rule::EvenOdd, 32, 32),
        (zigzag_polygon(24), Rule::EvenOdd, 160, 36),
    ];

    let mut expected_full = Vec::new();
    for (idx, (path, rule, w, h)) in cases.iter().enumerate() {
        let (rule, w, h) = (*rule, *w, *h);
        expected_full.clear();
        expected_full.resize(w * h, 0xA5);
        tight.fill(0xA5);
        let prev_len = tight.len();

        let exp_rect = fill_bounded(path, rule, w, h, &mut expected_full);
        let act_rect = fill_tight_with_scratch(path, rule, w, h, &mut scratch, &mut tight);
        assert_eq!(act_rect, exp_rect, "rect mismatch case={idx}");
        if let Some([x0, y0, x1, y1]) = exp_rect {
            let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
            let cw = x1 - x0;
            let tight_len = cw * (y1 - y0);
            assert_eq!(tight.len(), prev_len.max(tight_len));
            for y in y0..y1 {
                let act_row = &tight[(y - y0) * cw..(y - y0 + 1) * cw];
                let exp_row = &expected_full[y * w + x0..y * w + x1];
                assert_eq!(act_row, exp_row, "row mismatch case={idx} y={y}");
            }
            assert!(tight[tight_len..].iter().all(|&b| b == 0xA5));
        } else {
            assert_eq!(tight.len(), prev_len);
            assert!(tight.iter().all(|&b| b == 0xA5));
        }
    }

    // Shrinking fill reuses allocation and skips shrinking len; invalid/offscreen inputs return None.
    let snap = (tight.as_ptr(), tight.len(), tight.capacity());
    let tiny = rect_path(1.0, 1.0, 5.0, 5.0);
    assert_eq!(
        fill_tight_with_scratch(&tiny, Rule::NonZero, 64, 64, &mut scratch, &mut tight),
        Some([1, 1, 5, 5])
    );
    assert_eq!((tight.as_ptr(), tight.len(), tight.capacity()), snap);

    let mut fresh = vec![0x5Au8; 8];
    let empty = PathBuf::new();
    let offscreen = rect_path(100.0, 100.0, 120.0, 120.0);
    let mut non_finite = rect_path(0.0, 0.0, 4.0, 4.0);
    non_finite.points[1].x = f32::NAN;
    for p in [&empty, &offscreen, &non_finite] {
        assert_eq!(fill_tight_with_scratch(p, Rule::NonZero, 32, 32, &mut scratch, &mut fresh), None);
    }
    assert_eq!(fill_tight_with_scratch(&tiny, Rule::NonZero, 0, 8, &mut scratch, &mut fresh), None);
    assert_eq!(fill_tight_with_scratch(&tiny, Rule::NonZero, 8, 0, &mut scratch, &mut fresh), None);
    assert_eq!(
        fill_tight_with_scratch(&tiny, Rule::NonZero, usize::MAX, 2, &mut scratch, &mut fresh),
        None
    );
    assert_eq!(fresh, vec![0x5Au8; 8]);
    let over = rect_path(0.0, 0.0, 9000.0, 4.0);
    assert_eq!(
        fill_tight_with_scratch(&over, Rule::NonZero, 32, 32, &mut scratch, &mut fresh),
        Some([0, 0, 32, 4])
    );
    assert!(fresh[..32 * 4].iter().all(|&b| b == 255));
}

#[test]
fn aaa_mask_span_mut_and_blit_full_alpha_match_at_on_sentinels_and_overflow() {
    let (w, h, left, top) = (8usize, 3i32, -5i32, 3i32);
    let mut seed = vec![0u8; w * h as usize + 2];
    for (i, slot) in seed.iter_mut().enumerate() {
        *slot = ((i * 37 + 11) & 0xFF) as u8;
    }

    for y in (top - 1)..=(top + h) {
        for x in (left - 3)..=(left + w as i32 + 2) {
            for len in -2i32..=12 {
                for full in [0u8, 1, 7, 128, 250, 255] {
                    let mut exp = seed.clone();
                    let mut act = seed.clone();
                    let mut exp_mask = AaaMask { w, left, top, data: &mut exp };
                    for i in 0..len {
                        safely_add(exp_mask.at(y, x + i), full);
                    }
                    let mut act_mask = AaaMask { w, left, top, data: &mut act };
                    blit_full_alpha(&mut act_mask, y, x, len, full);
                    assert_eq!(act, exp, "y={y} x={x} len={len} full={full}");
                }
            }
        }
    }

    // Leading negative offsets return exact skip count and align with `data[0]`.
    let mut buf = seed.clone();
    let mut mask = AaaMask { w, left, top, data: &mut buf };
    let (skip, span) = mask.span_mut_with_skip(top, left - 4, 8);
    assert_eq!(skip, 3);
    assert_eq!(&*span, &seed[..5]);
    assert!(mask.span_mut(top, left, 0).is_empty());
    assert!(mask.span_mut(top, left - 10, 4).is_empty());
    assert!(mask.span_mut(top + h, left + w as i32, 4).is_empty());

    // Extreme i32 differences never overflow or panic.
    let mut extreme = AaaMask { w: 4, left: i32::MAX, top: i32::MAX, data: &mut buf };
    assert!(extreme.span_mut(i32::MIN, i32::MIN, 16).is_empty());
    extreme.left = i32::MIN;
    extreme.top = i32::MIN;
    assert!(extreme.span_mut(i32::MAX, i32::MAX, 16).is_empty());
}

#[test]
fn dx_dy_f32_overflow_does_not_poison_scanline() {
    let cmds = [
        Command::MoveTo(Point::new(2e38, 0.0)),
        Command::LineTo(Point::new(-2e38, 0.5)),
        Command::LineTo(Point::new(-2e38, 8.0)),
        Command::LineTo(Point::new(2e38, 8.0)),
        Command::Close,
    ];
    let (pixels, _placement) = Mask::new(&cmds).size(8, 8).render();
    assert!(pixels[32..40].iter().all(|&v| v == 255));
    assert!(pixels[0..8].iter().all(|&v| v > 0), "row 0 was blanked: {:?}", &pixels[0..8]);
}

#[test]
fn aaa_inverse_fill_rules_and_hairline_stroker() {
    let rings = concentric_squares();
    let mut nz = vec![0u8; 32 * 32];
    let mut inv_nz = vec![0u8; 32 * 32];
    let mut eo = vec![0u8; 32 * 32];
    let mut inv_eo = vec![0u8; 32 * 32];
    super::fill(&rings, Rule::NonZero, 32, 32, &mut nz);
    super::fill(&rings, Rule::InverseNonZero, 32, 32, &mut inv_nz);
    super::fill(&rings, Rule::EvenOdd, 32, 32, &mut eo);
    super::fill(&rings, Rule::InverseEvenOdd, 32, 32, &mut inv_eo);
    for i in 0..nz.len() {
        assert_eq!(inv_nz[i], 255 - nz[i], "InverseNonZero mismatch at {i}");
        assert_eq!(inv_eo[i], 255 - eo[i], "InverseEvenOdd mismatch at {i}");
    }
    let mut empty_inv = vec![0u8; 8 * 8];
    let empty = crate::path_stroke::PathBuf::new();
    assert_eq!(fill_bounded(&empty, Rule::InverseNonZero, 8, 8, &mut empty_inv), Some([0, 0, 8, 8]));
    assert!(empty_inv.iter().all(|&v| v == 255));

    // Hairline stroker expands width == 0.0 to 1.0 / res_scale while stroke_into still rejects it.
    let mut pb = crate::path_stroke::PathBuilder::new();
    pb.move_to(0.0, 5.0);
    pb.line_to(10.0, 5.0);
    let line = pb.finish().expect("line path");
    let mut stroker = crate::path_stroke::PathStroker::default();
    let mut out = crate::path_stroke::PathBuf::new();
    let hair = crate::path_stroke::Stroke::hairline();
    assert!(hair.is_hairline());
    assert!(!stroker.stroke_into(&line, &hair, 2.0, &mut out));
    assert!(stroker.stroke_or_hairline_into(&line, &hair, 2.0, &mut out));
    let b = out.bounds();
    assert!((b.bottom() - b.top() - 0.5).abs() <= 1e-4, "expected 0.5pt (=1px at 2x), got {b:?}");
}
