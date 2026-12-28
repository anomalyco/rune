use rune_core::color::Color;
use rune_svg::aaa::Mask;
use rune_svg::{Command, Format, Origin};

use super::super::super::mask::{SmoothingInk, smoothed_glyph};
use super::super::{
    ApplePipeline, Cmd, Path, SmoothingScratch, dilate, mask, prepare_outline, radius_for_bucket,
};
use super::resolve_into;

fn rect_ccw(x0: f64, y0: f64, x1: f64, y1: f64) -> [Cmd; 5] {
    [
        Cmd::Move([x0, y0]),
        Cmd::Line([x1, y0]),
        Cmd::Line([x1, y1]),
        Cmd::Line([x0, y1]),
        Cmd::Close,
    ]
}

fn rect_cw(x0: f64, y0: f64, x1: f64, y1: f64) -> [Cmd; 5] {
    [
        Cmd::Move([x0, y0]),
        Cmd::Line([x0, y1]),
        Cmd::Line([x1, y1]),
        Cmd::Line([x1, y0]),
        Cmd::Close,
    ]
}

fn to_svg_cmds(path: &[Cmd]) -> Vec<Command> {
    let p = |v: [f64; 2]| rune_svg::Point::new(v[0] as f32, v[1] as f32);
    path.iter()
        .map(|c| match *c {
            Cmd::Move(a) => Command::MoveTo(p(a)),
            Cmd::Line(a) => Command::LineTo(p(a)),
            Cmd::Quad(a, b) => Command::QuadTo(p(a), p(b)),
            Cmd::Cubic(a, b, c) => Command::CurveTo(p(a), p(b), p(c)),
            Cmd::Close => Command::Close,
        })
        .collect()
}

fn build_single_glyph_ttf(upem: u16, contours: &[&[(i16, i16)]]) -> Vec<u8> {
    let mut glyph = Vec::new();
    let (mut xmin, mut ymin, mut xmax, mut ymax) = (i16::MAX, i16::MAX, i16::MIN, i16::MIN);
    let mut total_pts = 0usize;
    for c in contours {
        for &(x, y) in *c {
            xmin = xmin.min(x);
            ymin = ymin.min(y);
            xmax = xmax.max(x);
            ymax = ymax.max(y);
        }
        total_pts += c.len();
    }
    glyph.extend_from_slice(&(contours.len() as i16).to_be_bytes());
    glyph.extend_from_slice(&xmin.to_be_bytes());
    glyph.extend_from_slice(&ymin.to_be_bytes());
    glyph.extend_from_slice(&xmax.to_be_bytes());
    glyph.extend_from_slice(&ymax.to_be_bytes());
    let mut end = 0usize;
    for c in contours {
        end += c.len();
        glyph.extend_from_slice(&((end - 1) as u16).to_be_bytes());
    }
    glyph.extend_from_slice(&0u16.to_be_bytes()); // instructionLength
    glyph.resize(glyph.len() + total_pts, 0x01); // on-curve, 2-byte signed deltas
    let mut px = 0i16;
    for c in contours {
        for &(x, _) in *c {
            glyph.extend_from_slice(&(x - px).to_be_bytes());
            px = x;
        }
    }
    let mut py = 0i16;
    for c in contours {
        for &(_, y) in *c {
            glyph.extend_from_slice(&(y - py).to_be_bytes());
            py = y;
        }
    }
    while glyph.len() % 4 != 0 {
        glyph.push(0);
    }

    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&upem.to_be_bytes());
    head[36..38].copy_from_slice(&xmin.to_be_bytes());
    head[38..40].copy_from_slice(&ymin.to_be_bytes());
    head[40..42].copy_from_slice(&xmax.to_be_bytes());
    head[42..44].copy_from_slice(&ymax.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = 1

    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes()); // .notdef + gid 1

    let mut loca = Vec::new();
    loca.extend_from_slice(&0u32.to_be_bytes());
    loca.extend_from_slice(&0u32.to_be_bytes());
    loca.extend_from_slice(&(glyph.len() as u32).to_be_bytes());

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());

    let mut hmtx = vec![0u8; 6];
    hmtx[0..2].copy_from_slice(&upem.to_be_bytes());

    let mut tables: [(&[u8; 4], Vec<u8>); 6] = [
        (b"glyf", glyph),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    sfnt.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    sfnt.extend_from_slice(&64u16.to_be_bytes());
    sfnt.extend_from_slice(&2u16.to_be_bytes());
    sfnt.extend_from_slice(&32u16.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(*tag);
        sfnt.extend_from_slice(&0u32.to_be_bytes());
        sfnt.extend_from_slice(&(offset as u32).to_be_bytes());
        sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}

fn exact_nonzero_mask(path: &[Cmd]) -> (Vec<u8>, rune_svg::Placement) {
    let svg_cmds = to_svg_cmds(path);
    Mask::new(&svg_cmds)
        .format(Format::Alpha)
        .origin(Origin::BottomLeft)
        .cell_accumulation(false)
        .render()
}

#[track_caller]
fn assert_masks_close(
    got: &(Vec<u8>, rune_svg::Placement),
    want: &(Vec<u8>, rune_svg::Placement),
    tol: u8,
) {
    assert_eq!(got.1, want.1);
    let max_diff = got.0.iter().zip(&want.0).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(max_diff <= tol, "mask max_diff={max_diff} exceeded tolerance {tol}");
}

fn pixel_at(buf: &[u8], at: rune_svg::Placement, x: i32, y_up: i32) -> u8 {
    let col = x - at.left;
    let row = at.top - 1 - y_up;
    if col < 0 || row < 0 || col >= at.width as i32 || row >= at.height as i32 {
        return 0;
    }
    buf[row as usize * at.width as usize + col as usize]
}

#[test]
fn opposite_winding_filled_counter_dilates_per_contour_without_seams() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    let solid: Path = rect_ccw(0.0, 0.0, 20.0, 16.0).into();
    let want_solid =
        mask(&prepare_outline(&solid, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));

    // Outer CW (-1, area -320) + two inner CCW (+1 each, area +384): total area > 0, so CoreText
    // keeps the outer contour CW (thinning it to ~220 on the sides) while uniting the dilated
    // +1/-1 interior removes the 184/113 cancellation seam.
    let mut flipped = Path::new();
    flipped.extend(rect_cw(0.0, 0.0, 20.0, 16.0));
    flipped.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    flipped.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    let got_flipped =
        mask(&prepare_outline(&flipped, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let want_flipped = exact_nonzero_mask(&dilate(&flipped, r, r));
    assert_masks_close(&got_flipped, &want_flipped, 1);
    assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, -1, 8), 0);
    assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, 0, 8), 220);
    assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, 19, 8), 220);
    assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, 20, 8), 0);
    for x in 1..19 {
        assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, x, 8), 255, "seam at x={x}");
    }
    for y in 1..15 {
        assert_eq!(pixel_at(&got_flipped.0, got_flipped.1, 10, y), 255, "seam at y={y}");
    }

    // Outer CCW (+1, area +320) + two smaller inner CW (-1 each, area -200): total area > 0,
    // outer expands and the shrunk inner counters stay completely covered with no seam.
    let mut pos_outer = Path::new();
    pos_outer.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    pos_outer.extend(rect_cw(5.0, 3.0, 15.0, 13.0));
    pos_outer.extend(rect_cw(5.0, 3.0, 15.0, 13.0));
    let got_pos =
        mask(&prepare_outline(&pos_outer, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got_pos, want_solid);

    // Two abutting rectangles wound in opposite directions: left CCW expands and right CW shrinks,
    // meeting seamlessly at x = 10 + r with no signed-coverage cancellation in column 10.
    let mut abutting = Path::new();
    abutting.extend(rect_ccw(0.0, 0.0, 10.0, 16.0));
    abutting.extend(rect_cw(10.0, 0.0, 20.0, 16.0));
    let got_abutting =
        mask(&prepare_outline(&abutting, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let want_abutting = exact_nonzero_mask(&dilate(&abutting, r, r));
    assert_masks_close(&got_abutting, &want_abutting, 1);
    assert_eq!(pixel_at(&got_abutting.0, got_abutting.1, -1, 8), 35);
    assert_eq!(pixel_at(&got_abutting.0, got_abutting.1, 10, 8), 255);
    assert_eq!(pixel_at(&got_abutting.0, got_abutting.1, 19, 8), 220);
}

#[test]
fn opposite_winding_separate_part_thins_and_drops_collapsed_contour() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);

    // Outlined-icon layout (e.g. Material Symbols `delete` at FILL=0): CCW outer frame (+320),
    // CW hole (-192), and a separate CW inner bar (-16, net winding -1) that CoreText thins
    // instead of emboldening, plus a collapsed zero-width contour along the hole's left edge.
    let mut clean = Path::new();
    clean.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    clean.extend(rect_cw(2.0, 2.0, 18.0, 14.0));
    clean.extend(rect_cw(6.0, 4.0, 8.0, 12.0));

    let mut with_collapsed = clean.clone();
    with_collapsed.extend(rect_cw(2.0, 4.0, 2.0, 12.0));

    let got_clean =
        mask(&prepare_outline(&clean, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let got_collapsed =
        mask(&prepare_outline(&with_collapsed, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got_collapsed, got_clean);
    assert_masks_close(&got_clean, &exact_nonzero_mask(&dilate(&clean, r, r)), 1);

    // Outer frame expands (35, 255, 255, 35) without the collapsed contour doubling x = 2 to 71.
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, -1, 8), 35);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 0, 8), 255);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 1, 8), 255);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 2, 8), 35);
    // Inner CW bar thins (0, 220, 220, 0) instead of expanding to (35, 255, 255, 35).
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 5, 8), 0);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 6, 8), 220);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 7, 8), 220);
    assert_eq!(pixel_at(&got_clean.0, got_clean.1, 8, 8), 0);
}

#[test]
fn opposite_winding_with_inner_hole_preserves_cutout_and_removes_seam() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    // Outer CW (-1) + two inner CCW (+2 -> net +1) + CW cutout (-1 -> net 0); total area > 0.
    let mut mixed = Path::new();
    mixed.extend(rect_cw(0.0, 0.0, 20.0, 16.0));
    mixed.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    mixed.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    mixed.extend(rect_cw(6.0, 6.0, 14.0, 10.0));

    let got = mask(&prepare_outline(&mixed, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let want = exact_nonzero_mask(&dilate(&mixed, r, r));
    assert_masks_close(&got, &want, 1);
    assert_eq!(pixel_at(&got.0, got.1, 1, 8), 255);
    assert_eq!(pixel_at(&got.0, got.1, 18, 8), 255);
    assert_eq!(pixel_at(&got.0, got.1, 10, 8), 0);
}

#[test]
fn crossing_opposite_winding_unsmoothed_avoids_signed_cell_cancellation() {
    // A CCW square and a CW diamond crossing it at fractional pixel coordinates, producing
    // +1, 0, and -1 regions that share boundary pixels.
    let mut path = Path::new();
    path.extend(rect_ccw(0.0, 0.0, 10.0, 10.0));
    path.extend([
        Cmd::Move([6.25, 5.0]),
        Cmd::Line([11.0, 9.75]),
        Cmd::Line([15.75, 5.0]),
        Cmd::Line([11.0, 0.25]),
        Cmd::Close,
    ]);
    let prepared = prepare_outline(&path, ApplePipeline::UNSMOOTHED, 24.0, 0.0, [0.0, 0.0], None);
    let (got, got_at) = mask(&prepared);
    let svg_cmds = to_svg_cmds(&path);
    let (want, want_at) = Mask::new(&svg_cmds)
        .format(Format::Alpha)
        .origin(Origin::BottomLeft)
        .cell_accumulation(false)
        .render();
    assert_eq!(got_at, want_at);
    let max_diff = got.iter().zip(&want).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "expected exact non-zero coverage without cancellation, max_diff={max_diff}");
}

#[test]
fn collapsed_zero_area_contours_are_dropped_while_figure_eight_is_kept() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);

    // Zero-width and zero-height counters inside an open hole must not inflate into phantom lines.
    let mut with_collapsed = Path::new();
    with_collapsed.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    with_collapsed.extend(rect_cw(4.0, 4.0, 16.0, 12.0));
    with_collapsed.extend(rect_cw(10.0, 5.0, 10.0, 11.0));
    with_collapsed.extend(rect_cw(5.0, 8.0, 15.0, 8.0));

    let mut clean = Path::new();
    clean.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    clean.extend(rect_cw(4.0, 4.0, 16.0, 12.0));

    let got = mask(&prepare_outline(&with_collapsed, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let want = mask(&prepare_outline(&clean, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got, want);

    // Standalone collapsed contour becomes empty.
    let only_collapsed: Path = rect_cw(2.0, 2.0, 2.0, 14.0).into();
    assert!(prepare_outline(&only_collapsed, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None).is_empty());

    // Symmetric figure-eight (bowtie) has signed area 0, yet both lobes are filled under non-zero.
    let bowtie = vec![
        Cmd::Move([0.0, 0.0]),
        Cmd::Line([10.0, 10.0]),
        Cmd::Line([10.0, 0.0]),
        Cmd::Line([0.0, 10.0]),
        Cmd::Close,
    ];
    let (bw_mask, bw_at) =
        mask(&prepare_outline(&bowtie, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert!(bw_at.width >= 10 && bw_at.height >= 10);
    let mid_row = (bw_at.height / 2) as usize;
    assert_eq!(bw_mask[mid_row * bw_at.width as usize + 2], 255);
    assert_eq!(bw_mask[mid_row * bw_at.width as usize + (bw_at.width as usize - 3)], 255);
}

#[test]
fn ordinary_glyphs_stay_untouched_with_original_curves() {
    let mut ordinary = Path::new();
    ordinary.extend([
        Cmd::Move([0.0, 0.0]),
        Cmd::Quad([10.0, -2.0], [20.0, 0.0]),
        Cmd::Line([20.0, 20.0]),
        Cmd::Line([0.0, 20.0]),
        Cmd::Close,
    ]);
    ordinary.extend(rect_cw(5.0, 5.0, 15.0, 15.0));
    // Disjoint same-direction contour (winding stays +1, never overlapping).
    ordinary.extend(rect_ccw(22.0, 2.0, 26.0, 18.0));

    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(&ordinary);
    assert!(resolve_into(&mut scratch, false));
    assert_eq!(scratch.path_a, ordinary);
    assert!(resolve_into(&mut scratch, true));
    assert_eq!(scratch.path_a, ordinary);
}

#[test]
fn smoothed_glyph_ttf_dilates_by_contour_direction_without_seams() {
    let outer_cw = [(0, 0), (0, 640), (800, 640), (800, 0)];
    let big_inner_ccw = [(80, 80), (720, 80), (720, 560), (80, 560)];
    let small_inner_ccw = [(200, 120), (600, 120), (600, 520), (200, 520)];
    let ink = SmoothingInk::of(Color::BLACK);

    // Two large CCW counters outweigh the CW outer contour, so total area is positive and the
    // outer contour thins (220 on its left/right edges) while the interior seam stays solid (255).
    let flipped_ttf = build_single_glyph_ttf(960, &[&outer_cw, &big_inner_ccw, &big_inner_ccw]);
    let (flipped_buf, mp) =
        smoothed_glyph(&flipped_ttf, 0, &[], 1, 24.0, 0.0, ink).expect("flipped mask");
    let flipped_at =
        rune_svg::Placement { left: mp.left, top: mp.top, width: mp.width, height: mp.height };
    assert_eq!(pixel_at(&flipped_buf, flipped_at, -1, 8), 0);
    assert_eq!(pixel_at(&flipped_buf, flipped_at, 0, 8), 220);
    assert_eq!(pixel_at(&flipped_buf, flipped_at, 19, 8), 220);
    assert_eq!(pixel_at(&flipped_buf, flipped_at, 20, 8), 0);
    for x in 1..19 {
        assert_eq!(pixel_at(&flipped_buf, flipped_at, x, 8), 255, "seam at x={x}");
    }

    // Two smaller CCW counters leave total area negative, so normalization turns the outer contour
    // CCW and the smoothed mask matches a plain solid rectangle.
    let small_ttf = build_single_glyph_ttf(960, &[&outer_cw, &small_inner_ccw, &small_inner_ccw]);
    let solid_ttf = build_single_glyph_ttf(960, &[&outer_cw]);
    let got_small = smoothed_glyph(&small_ttf, 0, &[], 1, 24.0, 0.0, ink).expect("small mask");
    let want_solid = smoothed_glyph(&solid_ttf, 0, &[], 1, 24.0, 0.0, ink).expect("solid mask");
    assert_eq!(got_small, want_solid);
}

#[test]
fn same_winding_overlapping_contours_are_counted_once() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    let render = |path: &Path, pipeline: ApplePipeline, rad: f64| {
        mask(&prepare_outline(path, pipeline, ppem, rad, [0.0, 0.0], None))
    };

    // Duplicate identical CCW rectangles at fractional pixel coordinates must not double coverage.
    let single: Path = rect_ccw(0.35, 0.25, 11.65, 9.75).into();
    let mut doubled = single.clone();
    doubled.extend(rect_ccw(0.35, 0.25, 11.65, 9.75));
    assert_eq!(
        render(&doubled, ApplePipeline::SMOOTHED, r),
        render(&single, ApplePipeline::SMOOTHED, r),
    );
    assert_eq!(
        render(&doubled, ApplePipeline::UNSMOOTHED, 0.0),
        render(&single, ApplePipeline::UNSMOOTHED, 0.0),
    );

    // Partial same-winding overlap sharing the left/top/bottom edges, alongside a separate CW hole.
    let mut with_hole = single.clone();
    with_hole.extend(rect_cw(6.5, 2.5, 9.5, 7.5));
    let mut with_overlap = with_hole.clone();
    with_overlap.extend(rect_ccw(0.35, 0.25, 4.5, 9.75));
    assert_masks_close(
        &render(&with_overlap, ApplePipeline::SMOOTHED, r),
        &render(&with_hole, ApplePipeline::SMOOTHED, r),
        2,
    );

    // Crossing CCW bars (plus sign) whose shared interior meets at fractional pixel edges.
    let mut cross: Path = rect_ccw(0.4, 3.35, 11.6, 6.65).into();
    cross.extend(rect_ccw(4.35, 0.25, 7.65, 9.75));
    assert_masks_close(
        &render(&cross, ApplePipeline::SMOOTHED, r),
        &exact_nonzero_mask(&dilate(&cross, r, r)),
        1,
    );
    assert_masks_close(
        &render(&cross, ApplePipeline::UNSMOOTHED, 0.0),
        &exact_nonzero_mask(&cross),
        1,
    );

    // Diagonal CCW leg meeting a vertical CCW stem (as in variable-font `K` / `A` joints).
    let mut joint: Path = rect_ccw(1.2, 0.0, 3.4, 12.0).into();
    joint.extend([
        Cmd::Move([2.1, 5.3]),
        Cmd::Line([3.2, 3.6]),
        Cmd::Line([10.6, 10.4]),
        Cmd::Line([9.2, 11.8]),
        Cmd::Close,
    ]);
    assert_masks_close(
        &render(&joint, ApplePipeline::SMOOTHED, r),
        &exact_nonzero_mask(&dilate(&joint, r, r)),
        1,
    );

    // Single self-overlapping contour whose tab folds back over its own interior (winding +2).
    let self_overlap = vec![
        Cmd::Move([0.35, 0.25]),
        Cmd::Line([11.65, 0.25]),
        Cmd::Line([11.65, 9.75]),
        Cmd::Line([0.35, 9.75]),
        Cmd::Line([0.35, 3.5]),
        Cmd::Line([4.5, 3.5]),
        Cmd::Line([4.5, 6.5]),
        Cmd::Line([0.35, 6.5]),
        Cmd::Close,
    ];
    let got_self = render(&self_overlap, ApplePipeline::SMOOTHED, r);
    assert_masks_close(&got_self, &exact_nonzero_mask(&dilate(&self_overlap, r, r)), 1);
    assert_masks_close(&got_self, &render(&single, ApplePipeline::SMOOTHED, r), 3);

    // End-to-end `smoothed_glyph` on a synthetic TrueType glyph with overlapping CW contours.
    let box_cw = [(16, 12), (16, 388), (464, 388), (464, 12)];
    let sub_cw = [(16, 12), (16, 388), (200, 388), (200, 12)];
    let ink = SmoothingInk::of(Color::BLACK);
    let ttf_single = build_single_glyph_ttf(960, &[&box_cw]);
    let ttf_overlap = build_single_glyph_ttf(960, &[&box_cw, &sub_cw]);
    let got = smoothed_glyph(&ttf_overlap, 0, &[], 1, 24.0, 0.0, ink).expect("overlap mask");
    let want = smoothed_glyph(&ttf_single, 0, &[], 1, 24.0, 0.0, ink).expect("single mask");
    assert_eq!(got.1, want.1);
    let max_diff = got.0.iter().zip(&want.0).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "ttf overlap max_diff={max_diff}");
}

#[cfg(target_os = "macos")]
#[test]
fn san_francisco_overlapping_strokes_match_exact_nonzero() {
    use rune_font::{FontRef, Tag};

    use super::super::{autohint, design_outline, flatten, truetype_metrics};

    let Ok(data) = std::fs::read("/System/Library/Fonts/SFNS.ttf") else {
        return;
    };
    let font = FontRef::from_index(&data, 0).expect("SFNS face");
    let cmap = font.cmap().expect("SFNS cmap");
    let mut coords = Vec::new();
    font.normalize_coords(&[(Tag::new(*b"opsz"), 17.0), (Tag::new(*b"wght"), 400.0)], &mut coords)
        .expect("normalize SFNS coords");
    let raw: Vec<i16> = coords.iter().map(|c| c.to_raw()).collect();
    let metrics = truetype_metrics(&font, &raw);
    let ppem = 13.0;
    let r = radius_for_bucket(ppem, 0);

    for ch in ['K', 'A', 'X', 'e', '6', '#', '&', '+', '$'] {
        let gid = cmap.map(ch).expect("glyph in SFNS").to_u16();
        let outline = design_outline(&font, &raw, gid, ppem).expect("outline");
        let got = mask(&prepare_outline(&outline, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], metrics));

        let mut ref_path = dilate(&outline, r, r);
        if let Some(t) = metrics.and_then(|m| autohint(m, ppem, r)) {
            for c in &mut ref_path {
                *c = c.map(|v| [v[0], t.apply(v[1])]);
            }
        }
        let mut flat = Path::new();
        flatten::flatten_into(&ref_path, &mut flat);
        let want = exact_nonzero_mask(&flat);
        assert_masks_close(&got, &want, 2);
    }
}
#[test]
fn touching_frame_and_plate_contours_count_shared_edges_once() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    let draw = |path: &[Cmd]| {
        mask(&prepare_outline(path, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None))
    };

    // Outer frame with an inner opening, plus a plate filling that opening and its own hole that
    // leaves a vertical bar on the right. Every seam touches without overlapping pre-dilation.
    let mut touching: Path = rect_ccw(2.0, 2.0, 14.0, 14.0).into();
    touching.extend(rect_cw(5.0, 5.0, 11.0, 11.0));
    touching.extend(rect_ccw(5.0, 5.0, 11.0, 11.0));
    touching.extend(rect_cw(5.0, 5.0, 9.0, 11.0));

    let mut plain: Path = rect_ccw(2.0, 2.0, 14.0, 14.0).into();
    plain.extend(rect_cw(5.0, 5.0, 9.0, 11.0));
    assert_masks_close(&draw(&touching), &draw(&plain), 2);
}

#[test]
fn touching_horizontal_vertical_and_diagonal_contours_count_once() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    let draw = |path: &[Cmd]| {
        mask(&prepare_outline(path, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None))
    };

    // Stacked rectangles touching strictly along a horizontal edge (fractional vertical sides).
    let mut stacked: Path = rect_ccw(1.35, 1.0, 9.65, 6.0).into();
    stacked.extend(rect_ccw(1.35, 6.0, 9.65, 11.0));
    let tall: Path = rect_ccw(1.35, 1.0, 9.65, 11.0).into();
    assert_masks_close(&draw(&stacked), &draw(&tall), 2);

    // Side-by-side rectangles touching strictly along a vertical edge (fractional horizontal sides).
    let mut beside: Path = rect_ccw(1.0, 1.35, 6.0, 9.65).into();
    beside.extend(rect_ccw(6.0, 1.35, 11.0, 9.65));
    let wide: Path = rect_ccw(1.0, 1.35, 11.0, 9.65).into();
    assert_masks_close(&draw(&beside), &draw(&wide), 2);

    // Two right triangles sharing a diagonal hypotenuse.
    let diag: Path = vec![
        Cmd::Move([1.35, 1.25]),
        Cmd::Line([9.65, 1.25]),
        Cmd::Line([9.65, 9.75]),
        Cmd::Close,
        Cmd::Move([1.35, 1.25]),
        Cmd::Line([9.65, 9.75]),
        Cmd::Line([1.35, 9.75]),
        Cmd::Close,
    ];
    let mut probe = SmoothingScratch { path_a: diag.clone(), ..Default::default() };
    assert!(!resolve_into(&mut probe, false), "shared diagonal edge must trigger post-dilation union");
    assert_masks_close(&draw(&diag), &exact_nonzero_mask(&dilate(&diag, r, r)), 2);
}

#[test]
fn collapsed_touching_contour_and_unsmoothed_touch_stay_plain() {
    // A zero-area contour lying along a real contour's edge is dropped without forcing a union.
    let base: Path = rect_ccw(1.0, 1.0, 9.0, 9.0).into();
    let mut with_collapsed = base.clone();
    with_collapsed.extend(rect_ccw(9.0, 1.0, 9.0, 9.0));
    let mut scratch = SmoothingScratch { path_a: with_collapsed, ..Default::default() };
    assert!(resolve_into(&mut scratch, false));
    assert_eq!(scratch.path_a, base);

    // Well-separated contours stay plain.
    let mut separate = base;
    separate.extend(rect_ccw(12.0, 1.0, 18.0, 9.0));
    let mut scratch = SmoothingScratch { path_a: separate, ..Default::default() };
    assert!(resolve_into(&mut scratch, false));

    // Without dilation (`unite = true`), touching non-overlapping contours are left untouched.
    let mut stacked: Path = rect_ccw(1.0, 1.0, 9.0, 5.0).into();
    stacked.extend(rect_ccw(1.0, 5.0, 9.0, 9.0));
    let mut scratch = SmoothingScratch { path_a: stacked.clone(), ..Default::default() };
    assert!(resolve_into(&mut scratch, true));
    assert_eq!(scratch.path_a, stacked);
}
