//! Tests for `rune-svg::aaa` winding-preserving `f64` edge clipping past `|coord| <= 8191` and
//! Skia path GM category conformance against an independent 8×8 supersampled reference.

use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, TAU};

use crate::geom::{Cap, Join};
use crate::path_stroke::{PathBuf, PathBuilder, PathStroker, Stroke};

use super::{Rule, Scratch, fill, fill_bounded, fill_tight_with_scratch};

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    pb.finish().expect("rect")
}

fn poly(contours: &[&[[f32; 2]]]) -> PathBuf {
    let mut pb = PathBuilder::new();
    for c in contours {
        pb.move_to(c[0][0], c[0][1]);
        for p in &c[1..] {
            pb.line_to(p[0], p[1]);
        }
        pb.close();
    }
    pb.finish().expect("poly")
}

fn winding_at(contours: &[&[[f32; 2]]], x: f64, y: f64) -> i32 {
    let mut wn = 0i32;
    for c in contours {
        let n = c.len();
        for i in 0..n {
            let (x0, y0) = (f64::from(c[i][0]), f64::from(c[i][1]));
            let (x1, y1) = (f64::from(c[(i + 1) % n][0]), f64::from(c[(i + 1) % n][1]));
            if y0 <= y {
                if y1 > y && (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0) > 0.0 {
                    wn += 1;
                }
            } else if y1 <= y && (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0) < 0.0 {
                wn -= 1;
            }
        }
    }
    wn
}

fn supersample_poly(contours: &[&[[f32; 2]]], rule: Rule, w: usize, h: usize) -> Vec<u8> {
    const N: usize = 8;
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut hits = 0usize;
            for sy in 0..N {
                let py = y as f64 + (sy as f64 + 0.5) / N as f64;
                for sx in 0..N {
                    let px = x as f64 + (sx as f64 + 0.5) / N as f64;
                    let wn = winding_at(contours, px, py);
                    let inside = match rule {
                        Rule::NonZero => wn != 0,
                        Rule::EvenOdd => (wn & 1) != 0,
                        Rule::InverseNonZero => wn == 0,
                        Rule::InverseEvenOdd => (wn & 1) == 0,
                    };
                    if inside {
                        hits += 1;
                    }
                }
            }
            out[y * w + x] = ((hits * 255 + (N * N) / 2) / (N * N)) as u8;
        }
    }
    out
}

fn assert_matches_ref(actual: &[u8], expected: &[u8], max_mae: f64, label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: len");
    let mut sum = 0u64;
    for (&a, &e) in actual.iter().zip(expected) {
        sum += u64::from(a.abs_diff(e));
    }
    let mae = sum as f64 / actual.len() as f64;
    assert!(mae <= max_mae, "{label}: mean abs error {mae:.2} > {max_mae:.2}");
}

#[test]
fn huge_enclosing_and_offscreen_rects_all_fill_rules() {
    let (w, h) = (32, 32);
    for ext in [10_000.0f32, 1.0e6, 1.0e20, f32::MAX * 0.25] {
        let enclosing = rect(-ext, -ext, ext, ext);
        let mut buf = vec![0u8; w * h];
        for (rule, want) in [
            (Rule::NonZero, 255u8),
            (Rule::EvenOdd, 255),
            (Rule::InverseNonZero, 0),
            (Rule::InverseEvenOdd, 0),
        ] {
            fill(&enclosing, rule, w, h, &mut buf);
            assert!(buf.iter().all(|&b| b == want), "ext={ext} {rule:?}: expected all {want}");
        }

        let off_rects = [
            rect(-ext, -ext, -9000.0, ext),
            rect(9000.0, -ext, ext, ext),
            rect(-ext, -ext, ext, -9000.0),
            rect(-ext, 9000.0, ext, ext),
        ];
        for off in &off_rects {
            let mut guard = vec![0x77u8; w * h];
            assert_eq!(fill_bounded(off, Rule::NonZero, w, h, &mut guard), None);
            assert!(guard.iter().all(|&b| b == 0x77));
            fill(off, Rule::InverseNonZero, w, h, &mut buf);
            assert!(buf.iter().all(|&b| b == 255), "offscreen inverse must be opaque");
        }
    }
}

#[test]
fn left_boundary_winding_preserved_for_nested_and_crossing_huge_paths() {
    let (w, h) = (32, 32);
    // Same-winding huge outer rect + inner rect whose left edge is far off-screen (-20_000).
    let outer = [[-50_000.0, -50_000.0], [50_000.0, -50_000.0], [50_000.0, 50_000.0], [-50_000.0, 50_000.0]];
    let inner_same = [[-20_000.0, 8.0], [20.0, 8.0], [20.0, 24.0], [-20_000.0, 24.0]];
    let inner_opp = [[-20_000.0, 8.0], [-20_000.0, 24.0], [20.0, 24.0], [20.0, 8.0]];

    let same = poly(&[&outer, &inner_same]);
    let mut nz = vec![0u8; w * h];
    let mut eo = vec![0u8; w * h];
    let mut inv_nz = vec![0u8; w * h];
    let mut inv_eo = vec![0u8; w * h];
    fill(&same, Rule::NonZero, w, h, &mut nz);
    fill(&same, Rule::EvenOdd, w, h, &mut eo);
    fill(&same, Rule::InverseNonZero, w, h, &mut inv_nz);
    fill(&same, Rule::InverseEvenOdd, w, h, &mut inv_eo);

    assert!(nz.iter().all(|&b| b == 255), "same-winding NonZero solid");
    assert!(inv_nz.iter().all(|&b| b == 0), "same-winding InverseNonZero empty");
    for y in 0..h {
        for x in 0..w {
            let in_hole = x < 20 && (8..24).contains(&y);
            let want = if in_hole { 0 } else { 255 };
            assert_eq!(eo[y * w + x], want, "eo ({x},{y})");
            assert_eq!(inv_eo[y * w + x], 255 - want, "inv_eo ({x},{y})");
        }
    }

    let opp = poly(&[&outer, &inner_opp]);
    fill(&opp, Rule::NonZero, w, h, &mut nz);
    assert_eq!(nz, eo, "opposite-winding NonZero cancels hole across left boundary");

    // Huge diagonal half-plane y >= x matches a compact in-bounds diagonal half-plane.
    let huge_tri = poly(&[&[[-100_000.0, -100_000.0], [100_000.0, 100_000.0], [-100_000.0, 100_000.0]]]);
    let small_tri = poly(&[&[[-64.0, -64.0], [128.0, 128.0], [-64.0, 128.0]]]);
    let mut a = vec![0u8; w * h];
    let mut b = vec![0u8; w * h];
    fill(&huge_tri, Rule::NonZero, w, h, &mut a);
    fill(&small_tri, Rule::NonZero, w, h, &mut b);
    assert_matches_ref(&a, &b, 2.0, "huge vs small diagonal half-plane");
    assert_eq!(a[28 * w + 4], 255);
    assert_eq!(a[4 * w + 28], 0);
}

#[test]
fn huge_curves_and_multi_tile_targets_clip_cleanly() {
    // Path whose left edge is a huge curved arc wholly to the left of the viewport, and right edge
    // crosses through x = 16.
    let mut pb = PathBuilder::new();
    pb.move_to(-50_000.0, -50_000.0);
    pb.line_to(16.0, -50_000.0);
    pb.line_to(16.0, 50_000.0);
    pb.line_to(-50_000.0, 50_000.0);
    pb.quad_to(-100_000.0, 0.0, -50_000.0, -50_000.0);
    pb.close();
    let p_quad = pb.finish().expect("huge quad");
    let mut buf = vec![0u8; 32 * 32];
    fill(&p_quad, Rule::NonZero, 32, 32, &mut buf);
    assert_eq!(buf[16 * 32 + 4], 255);
    assert_eq!(buf[16 * 32 + 24], 0);

    // Huge cubic and conic crossing the viewport (plus degenerate conic weights) never overflow.
    let mut pb2 = PathBuilder::new();
    pb2.move_to(-20_000.0, 0.0);
    pb2.cubic_to(-20_000.0, 20.0, 20_000.0, 20.0, 20_000.0, 0.0);
    pb2.line_to(20_000.0, 32.0);
    pb2.line_to(-20_000.0, 32.0);
    pb2.close();
    let p_cubic = pb2.finish().expect("huge cubic");
    fill(&p_cubic, Rule::NonZero, 32, 32, &mut buf);
    assert_eq!(buf[2 * 32 + 16], 0, "above cubic crest");
    assert_eq!(buf[28 * 32 + 16], 255, "below cubic crest");

    // Huge conic circle of radius 20_000 centered at (-19_980, 16) -> right edge at x = 20.
    let r = 20_000.0f32;
    let cx = 20.0 - r;
    let cy = 16.0;
    let mut pb3 = PathBuilder::new();
    pb3.move_to(cx + r, cy);
    pb3.conic_to(cx + r, cy + r, cx, cy + r, FRAC_1_SQRT_2);
    pb3.conic_to(cx - r, cy + r, cx - r, cy, FRAC_1_SQRT_2);
    pb3.conic_to(cx - r, cy - r, cx, cy - r, FRAC_1_SQRT_2);
    pb3.conic_to(cx + r, cy - r, cx + r, cy, FRAC_1_SQRT_2);
    pb3.close();
    let p_conic = pb3.finish().expect("huge conic");
    fill(&p_conic, Rule::NonZero, 32, 32, &mut buf);
    assert_eq!(buf[16 * 32 + 10], 255, "inside huge conic circle");
    assert_eq!(buf[16 * 32 + 25], 0, "outside huge conic circle");

    // Multi-tile target wider than MAX_CLIP_TILE (4096) and wider than 8191.
    let w = 9000usize;
    let h = 4usize;
    let span = rect(-10_000.0, -5.0, 10_000.0, 10.0);
    let mut wide = vec![0u8; w * h];
    assert_eq!(fill_bounded(&span, Rule::NonZero, w, h, &mut wide), Some([0, 0, 9000, 4]));
    assert!(wide.iter().all(|&b| b == 255));

    // Tight output matches strided output across a tile boundary (x = 4096).
    let two_bars = poly(&[
        &[[10.0, 0.0], [20.0, 0.0], [20.0, 4.0], [10.0, 4.0]],
        &[[8500.0, 0.0], [8510.0, 0.0], [8510.0, 4.0], [8500.0, 4.0]],
    ]);
    let mut strided = vec![0xAAu8; w * h];
    let mut tight = vec![0xBBu8; 16];
    let mut scratch = Scratch::new();
    let r_s = fill_bounded(&two_bars, Rule::NonZero, w, h, &mut strided);
    let r_t = fill_tight_with_scratch(&two_bars, Rule::NonZero, w, h, &mut scratch, &mut tight);
    assert_eq!(r_s, Some([10, 0, 8510, 4]));
    assert_eq!(r_t, r_s);
    assert_eq!(strided[9], 0xAA);
    assert_eq!(strided[15], 255);
    assert_eq!(strided[5000], 0, "empty middle tile cleared to 0");
    assert_eq!(strided[8505], 255);
    assert_eq!(tight[5], 255);
    assert_eq!(tight[4990], 0);
    assert_eq!(tight[8495], 255);
}

#[test]
fn skia_path_gm_categories_match_supersampled_reference() {
    let (w, h) = (64, 64);
    let mut actual = vec![0u8; w * h];

    // 1. Convex (rotated diamond).
    let convex = [[32.0, 6.0], [58.0, 32.0], [32.0, 58.0], [6.0, 32.0]];
    fill(&poly(&[&convex]), Rule::NonZero, w, h, &mut actual);
    assert_matches_ref(&actual, &supersample_poly(&[&convex], Rule::NonZero, w, h), 3.0, "convex");

    // 2. Concave (chevron / dart).
    let concave = [[32.0, 6.0], [58.0, 54.0], [32.0, 36.0], [6.0, 54.0]];
    fill(&poly(&[&concave]), Rule::NonZero, w, h, &mut actual);
    assert_matches_ref(&actual, &supersample_poly(&[&concave], Rule::NonZero, w, h), 3.0, "concave");

    // 3. Self-intersecting pentagram + 4. Inverse fills (all 4 rules).
    let star: Vec<[f32; 2]> = [0usize, 2, 4, 1, 3]
        .iter()
        .map(|&k| {
            let a = k as f32 * TAU / 5.0 - FRAC_PI_2;
            [32.0 + a.cos() * 26.0, 32.0 + a.sin() * 26.0]
        })
        .collect();
    let star_path = poly(&[&star]);
    for rule in [Rule::NonZero, Rule::EvenOdd, Rule::InverseNonZero, Rule::InverseEvenOdd] {
        fill(&star_path, rule, w, h, &mut actual);
        let expected = supersample_poly(&[&star], rule, w, h);
        assert_matches_ref(&actual, &expected, 4.0, &format!("pentagram {rule:?}"));
    }

    // 5. Conic circle (4 quarter-circle conics, w = sqrt(2)/2) vs analytic 8×8 supersampled disc.
    let (cx, cy, r) = (32.0f32, 32.0f32, 22.5f32);
    let mut pb = PathBuilder::new();
    pb.move_to(cx + r, cy);
    pb.conic_to(cx + r, cy + r, cx, cy + r, FRAC_1_SQRT_2);
    pb.conic_to(cx - r, cy + r, cx - r, cy, FRAC_1_SQRT_2);
    pb.conic_to(cx - r, cy - r, cx, cy - r, FRAC_1_SQRT_2);
    pb.conic_to(cx + r, cy - r, cx + r, cy, FRAC_1_SQRT_2);
    pb.close();
    let circle = pb.finish().expect("conic circle");
    fill(&circle, Rule::NonZero, w, h, &mut actual);
    let mut disc_ref = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut hits = 0usize;
            for sy in 0..8 {
                for sx in 0..8 {
                    let dx = x as f64 + (sx as f64 + 0.5) / 8.0 - f64::from(cx);
                    let dy = y as f64 + (sy as f64 + 0.5) / 8.0 - f64::from(cy);
                    if dx * dx + dy * dy <= f64::from(r) * f64::from(r) {
                        hits += 1;
                    }
                }
            }
            disc_ref[y * w + x] = ((hits * 255 + 32) / 64) as u8;
        }
    }
    assert_matches_ref(&actual, &disc_ref, 3.0, "conic circle");

    // 6. Hairline stroke via PathStroker::stroke_or_hairline_into.
    let mut lpb = PathBuilder::new();
    lpb.move_to(8.0, 32.5);
    lpb.line_to(56.0, 32.5);
    let line = lpb.finish().expect("line");
    let mut stroker = PathStroker::new();
    let mut stroked = PathBuf::new();
    assert!(stroker.stroke_or_hairline_into(&line, &Stroke::hairline(), 1.0, &mut stroked));
    fill(&stroked, Rule::NonZero, w, h, &mut actual);
    let col_sum: u32 = (0..h).map(|y| u32::from(actual[y * w + 32])).sum();
    assert!((220..=290).contains(&col_sum), "hairline col sum {col_sum}");

    // 7. Thick stroke caps (Butt/Round/Square) and joins (Miter/Bevel/Round + miter limit).
    let mut spb = PathBuilder::new();
    spb.move_to(20.0, 32.0);
    spb.line_to(44.0, 32.0);
    let seg = spb.finish().expect("seg");
    for (cap, expect_tip, expect_corner) in [
        (Cap::Butt, 0u8, 0u8),
        (Cap::Round, 255, 0),
        (Cap::Square, 255, 255),
    ] {
        let mut st = Stroke::new(16.0);
        st.cap(cap);
        assert!(stroker.stroke_or_hairline_into(&seg, &st, 1.0, &mut stroked));
        fill(&stroked, Rule::NonZero, w, h, &mut actual);
        assert_eq!(actual[32 * w + 15], expect_tip, "{cap:?} tip");
        assert_eq!(actual[25 * w + 13], expect_corner, "{cap:?} outer corner");
    }

    // Acute corner at (32, 20): miter length = 1 / sin(theta/2) > 2.5, so limit=10 keeps the
    // spike while limit=1.5 bevels it off.
    let mut cpb = PathBuilder::new();
    cpb.move_to(20.0, 56.0);
    cpb.line_to(32.0, 20.0);
    cpb.line_to(44.0, 56.0);
    let corner = cpb.finish().expect("corner");
    let mut miter_hi = Stroke::new(10.0);
    miter_hi.join(Join::Miter).miter_limit(10.0);
    assert!(stroker.stroke_or_hairline_into(&corner, &miter_hi, 1.0, &mut stroked));
    fill(&stroked, Rule::NonZero, w, h, &mut actual);
    assert_eq!(actual[8 * w + 32], 255, "high miter limit preserves spike");

    let mut miter_lo = Stroke::new(10.0);
    miter_lo.join(Join::Miter).miter_limit(1.5);
    assert!(stroker.stroke_or_hairline_into(&corner, &miter_lo, 1.0, &mut stroked));
    fill(&stroked, Rule::NonZero, w, h, &mut actual);
    assert_eq!(actual[8 * w + 32], 0, "low miter limit bevels spike");

    let mut bevel = Stroke::new(10.0);
    bevel.join(Join::Bevel);
    assert!(stroker.stroke_or_hairline_into(&corner, &bevel, 1.0, &mut stroked));
    fill(&stroked, Rule::NonZero, w, h, &mut actual);
    assert_eq!(actual[8 * w + 32], 0, "bevel join trims spike");

    let mut round = Stroke::new(10.0);
    round.join(Join::Round);
    assert!(stroker.stroke_or_hairline_into(&corner, &round, 1.0, &mut stroked));
    fill(&stroked, Rule::NonZero, w, h, &mut actual);
    assert_eq!(actual[8 * w + 32], 0, "round join has no miter spike");
    assert_eq!(actual[17 * w + 32], 255, "round join fills arc cap above vertex");
}