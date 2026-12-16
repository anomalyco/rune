use crate::aaa::{Mask, Scratch, Style};
use crate::geom::{Cap, Command, Fill, Format, Join, Origin, Placement, Point, Transform, Vector};
use crate::path_stroke::{PathBuilder, Stroke};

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