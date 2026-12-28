use rune_core::color::Color;
use rune_svg::aaa::Mask;
use rune_svg::{Command, Format, Origin};

use super::super::super::mask::{SmoothingInk, smoothed_glyph};
use super::super::{
    ApplePipeline, Cmd, Path, SmoothingScratch, mask, prepare_outline, radius_for_bucket,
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

#[test]
fn opposite_winding_filled_counter_matches_solid_rect_without_seams() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    let solid: Path = rect_ccw(0.0, 0.0, 20.0, 16.0).into();
    let want = mask(&prepare_outline(&solid, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));

    // Outer CW (-1, area -320) + two inner CCW (+1 each, area +384): total area > 0, rim is -1,
    // interior is +1 (the exact configuration that previously produced 220/184/113 seams).
    let mut flipped = Path::new();
    flipped.extend(rect_cw(0.0, 0.0, 20.0, 16.0));
    flipped.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    flipped.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    let got_flipped =
        mask(&prepare_outline(&flipped, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got_flipped, want);

    // Outer CCW (+1, area +320) + two smaller inner CW (-1 each, area -200): total area > 0,
    // rim is +1, interior is -1.
    let mut pos_outer = Path::new();
    pos_outer.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    pos_outer.extend(rect_cw(5.0, 3.0, 15.0, 13.0));
    pos_outer.extend(rect_cw(5.0, 3.0, 15.0, 13.0));
    let got_pos =
        mask(&prepare_outline(&pos_outer, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got_pos, want);

    // Two abutting rectangles wound in opposite directions share a seamless boundary at x = 10.
    let mut abutting = Path::new();
    abutting.extend(rect_ccw(0.0, 0.0, 10.0, 16.0));
    abutting.extend(rect_cw(10.0, 0.0, 20.0, 16.0));
    let got_abutting =
        mask(&prepare_outline(&abutting, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got_abutting, want);
}

#[test]
fn opposite_winding_with_inner_hole_preserves_cutout_and_removes_seam() {
    let ppem = 24.0;
    let r = radius_for_bucket(ppem, 0);
    // Outer CW (-1) + two inner CCW (+2 -> net +1) + CW cutout (-1 -> net 0).
    let mut mixed = Path::new();
    mixed.extend(rect_cw(0.0, 0.0, 20.0, 16.0));
    mixed.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    mixed.extend(rect_ccw(2.0, 2.0, 18.0, 14.0));
    mixed.extend(rect_cw(6.0, 6.0, 14.0, 10.0));

    let mut clean = Path::new();
    clean.extend(rect_ccw(0.0, 0.0, 20.0, 16.0));
    clean.extend(rect_cw(6.0, 6.0, 14.0, 10.0));

    let got = mask(&prepare_outline(&mixed, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    let want = mask(&prepare_outline(&clean, ApplePipeline::SMOOTHED, ppem, r, [0.0, 0.0], None));
    assert_eq!(got, want);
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
    // Same-direction overlap (winding +2 in overlap, never negative).
    ordinary.extend(rect_ccw(18.0, 2.0, 24.0, 18.0));

    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(&ordinary);
    assert!(resolve_into(&mut scratch));
    assert_eq!(scratch.path_a, ordinary);
}

#[test]
fn smoothed_glyph_ttf_matches_solid_outline() {
    let outer_cw = [(0, 0), (0, 640), (800, 640), (800, 0)];
    let inner_ccw = [(80, 80), (720, 80), (720, 560), (80, 560)];
    let mixed_ttf = build_single_glyph_ttf(960, &[&outer_cw, &inner_ccw, &inner_ccw]);
    let solid_ttf = build_single_glyph_ttf(960, &[&outer_cw]);
    let ink = SmoothingInk::of(Color::BLACK);
    let got = smoothed_glyph(&mixed_ttf, 0, &[], 1, 24.0, 0.0, ink).expect("mixed mask");
    let want = smoothed_glyph(&solid_ttf, 0, &[], 1, 24.0, 0.0, ink).expect("solid mask");
    assert_eq!(got, want);
}
