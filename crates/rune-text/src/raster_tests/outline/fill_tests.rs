use std::collections::HashMap;

use crate::outline::cover::integrate_x;
use crate::outline::lanes::{F4, F8, Lanes, MAX_LANES, Portable};
use rune_paint::atlas::{Fill, QueuedFill};
use crate::outline::fill::{
    Row, RowGroupsScratch, Scratch, Stretch, byte, share_rows, share_rows_into,
    texels_in_mode,
};

fn queued(record: u32, hint: u32, scale: f32, radius: f32, coverage: u32, h: u32, pen_y: f32, x: u32) -> QueuedFill {
    QueuedFill {
        rect: [x, 1, 10, h],
        fill: Fill {
            record,
            hint,
            scale,
            radius,
            pen: [x as f32 * 0.25, pen_y],
            coverage,
        },
    }
}

fn reference_share_rows(fills: &[QueuedFill]) -> Vec<Vec<u32>> {
    let mut groups: Vec<Vec<u32>> = Vec::new();
    let mut index: HashMap<[u32; 7], usize> = HashMap::new();
    for (i, q) in fills.iter().enumerate() {
        let f = &q.fill;
        let key = [
            f.record,
            f.hint,
            f.scale.to_bits(),
            f.radius.to_bits(),
            f.coverage,
            q.rect[3],
            f.pen[1].to_bits(),
        ];
        let k = *index.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[k].push(i as u32);
    }
    groups
}

fn dense_reference<const SUBPIXEL: bool>(
    rows: &[Row],
    by_min: &[u32],
    tail: &[f32],
    ly: f32,
    pen_x: f32,
    at_x: u32,
    w: u32,
) -> Vec<u8> {
    let hw = 0.5f32;
    let pen = at_x as f32 + pen_x;
    let mut out = vec![0u8; w as usize];
    for col in 0..w {
        let dx = (at_x + col) as f32 + 0.5 - pen;
        let lx = if SUBPIXEL { dx / 3.0 } else { dx };
        let mut started = 0usize;
        let mut terms = Vec::with_capacity(by_min.len());
        for &i in by_min {
            let rp = &rows[i as usize];
            let begun = rp.x[0] - lx < hw;
            if begun {
                started += 1;
            }
            let spans = begun && (rp.x[1] - lx > -hw);
            let term = match rp.stretch {
                Stretch::Empty => 0.0,
                Stretch::Within { lo, hi, right } => {
                    let right_of = lo - lx >= hw;
                    let left_of = hi - lx <= -hw;
                    if spans && right_of {
                        right
                    } else if spans && !left_of {
                        integrate_x(
                            [rp.p[0][0] - lx, rp.p[0][1] - ly],
                            [rp.p[1][0] - lx, rp.p[1][1] - ly],
                            [rp.p[2][0] - lx, rp.p[2][1] - ly],
                            [rp.ty[0], rp.ty[1]],
                            hw,
                        )
                    } else {
                        0.0
                    }
                }
                Stretch::Bent => {
                    if spans {
                        integrate_x(
                            [rp.p[0][0] - lx, rp.p[0][1] - ly],
                            [rp.p[1][0] - lx, rp.p[1][1] - ly],
                            [rp.p[2][0] - lx, rp.p[2][1] - ly],
                            [rp.ty[0], rp.ty[1]],
                            hw,
                        )
                    } else {
                        0.0
                    }
                }
            };
            terms.push(term);
        }
        let acc = terms.into_iter().fold(tail[started], |sum, term| sum + term);
        out[col as usize] = byte(acc, hw);
    }
    out
}

fn synthetic_rows() -> Vec<Row> {
    vec![
        // Wholly left of the active scanline.
        Row {
            ty: [0.0, 1.0],
            right: 0.4,
            x: [-20.0, -18.0],
            p: [[-20.0, -0.5], [-19.0, 0.0], [-18.0, 0.5]],
            stretch: Stretch::Within { lo: -20.0, hi: -18.0, right: 0.4 },
        },
        // Exact left-boundary touch for col 0 (lx = 0.5, x[1] - lx = -0.5).
        Row {
            ty: [0.0, 1.0],
            right: 0.25,
            x: [-1.0, 0.0],
            p: [[-1.0, -0.5], [-0.5, 0.0], [0.0, 0.5]],
            stretch: Stretch::Within { lo: -1.0, hi: 0.0, right: 0.25 },
        },
        // Tied left edges to confirm stable ordering preserves original record indices.
        Row {
            ty: [0.1, 0.9],
            right: -0.0,
            x: [3.25, 4.75],
            p: [[3.25, -0.4], [4.0, 0.0], [4.75, 0.4]],
            stretch: Stretch::Within { lo: 3.25, hi: 4.75, right: -0.0 },
        },
        Row {
            ty: [0.5, 0.5],
            right: 0.125,
            x: [3.25, 6.5],
            p: [[3.25, 0.0], [4.5, 0.0], [6.5, 0.0]],
            stretch: Stretch::Empty,
        },
        // Non-monotone (bent) segment spanning the middle lanes.
        Row {
            ty: [0.0, 1.0],
            right: -0.3,
            x: [6.0, 9.5],
            p: [[6.0, -0.5], [11.0, 0.0], [9.5, 0.5]],
            stretch: Stretch::Bent,
        },
        // Exact right-boundary touch for lane 7 (lx = 7.5, x[0] - lx = 0.5).
        Row {
            ty: [0.0, 1.0],
            right: 0.6,
            x: [8.0, 12.0],
            p: [[8.0, -0.5], [10.0, 0.0], [12.0, 0.5]],
            stretch: Stretch::Within { lo: 8.0, hi: 12.0, right: 0.6 },
        },
        // Far right segment pruned by early break.
        Row {
            ty: [0.0, 1.0],
            right: -0.2,
            x: [48.0, 52.0],
            p: [[48.0, -0.5], [50.0, 0.0], [52.0, 0.5]],
            stretch: Stretch::Within { lo: 48.0, hi: 52.0, right: -0.2 },
        },
    ]
}

fn run_pruned<L: Lanes, const SUBPIXEL: bool>(s: &mut Scratch, pen_x: f32, at_x: u32, w: u32) -> Vec<u8> {
    let mut out = Vec::new();
    texels_in_mode::<L, SUBPIXEL>(s, pen_x, at_x, w, 1, &mut out, None);
    out
}

#[test]
fn f8_lane_ops_match_scalar_bit_for_bit() {
    let a = [-2.5f32, -0.0, 0.0, 0.25, 1.0, 3.5, 9.0, 16.25];
    let b = [1.5f32, 0.0, -0.5, 0.25, 2.0, -4.0, 3.0, 2.5];
    let fa = F8::load(&a);
    let fb = F8::load(&b);

    assert_eq!((fa + fb).store().map(f32::to_bits), std::array::from_fn(|i| (a[i] + b[i]).to_bits()));
    assert_eq!((fa - fb).store().map(f32::to_bits), std::array::from_fn(|i| (a[i] - b[i]).to_bits()));
    assert_eq!((fa * fb).store().map(f32::to_bits), std::array::from_fn(|i| (a[i] * b[i]).to_bits()));
    assert_eq!((fa / F8::splat(2.5)).store().map(f32::to_bits), std::array::from_fn(|i| (a[i] / 2.5).to_bits()));
    assert_eq!((-fa).store().map(f32::to_bits), std::array::from_fn(|i| (-a[i]).to_bits()));
    let pos = fa.max(F8::splat(0.0));
    assert_eq!(
        pos.sqrt().store().map(f32::to_bits),
        std::array::from_fn(|i| <f32 as Lanes>::max(a[i], 0.0).sqrt().to_bits()),
    );

    let lt = fa.lt(fb);
    let le = fa.le(fb);
    let ge = fa.ge(fb);
    let gt = fa.gt(fb);
    let ne = fa.ne(fb);
    let expected_bits = |pred: fn(f32, f32) -> bool| -> u32 {
        (0..8).fold(0u32, |acc, i| acc | (u32::from(pred(a[i], b[i])) << i))
    };
    assert_eq!(F8::bits(lt), expected_bits(|x, y| x < y));
    assert_eq!(F8::bits(le), expected_bits(|x, y| x <= y));
    assert_eq!(F8::bits(ge), expected_bits(|x, y| x >= y));
    assert_eq!(F8::bits(gt), expected_bits(|x, y| x > y));
    assert_eq!(F8::bits(ne), expected_bits(|x, y| x != y));
    assert_eq!(F8::bits(F8::and(le, ne)), F8::bits(lt));
    assert_eq!(F8::bits(F8::and_not(ge, gt)), expected_bits(|x, y| x == y));
    assert_eq!(F8::bits(F8::same(lt, le)), expected_bits(|x, y| (x < y) == (x <= y)));
    assert_eq!(
        F8::select(lt, fa, fb).store().map(f32::to_bits),
        std::array::from_fn(|i| (if a[i] < b[i] { a[i] } else { b[i] }).to_bits()),
    );
}

#[test]
fn texels_in_mode_pruning_matches_dense_reference_and_compacts_slots() {
    let rows = synthetic_rows();
    let mut by_min: Vec<u32> = (0..rows.len() as u32).collect();
    by_min.sort_by(|&i, &j| rows[i as usize].x[0].total_cmp(&rows[j as usize].x[0]));
    assert_eq!(by_min, vec![0, 1, 2, 3, 4, 5, 6], "stable sort must preserve tied x[0] order");

    let mut tail = vec![0.0f32; rows.len() + 1];
    for k in (0..rows.len()).rev() {
        tail[k] = tail[k + 1] + rows[by_min[k] as usize].right;
    }
    tail[rows.len()] = -0.0;

    let ly = 0.0f32;
    let mut scratch = Scratch {
        starts: vec![0, rows.len() as u32],
        by_min: by_min.clone(),
        tail: tail.clone(),
        ly: vec![ly],
        rows,
        ..Scratch::default()
    };

    for &pen_x in &[-2.25f32, 0.0, 0.375, 4.5] {
        for &w in &[0u32, 1, 3, 7, 8, 9, 15, 16, 23] {
            let expected = dense_reference::<false>(&scratch.rows, &by_min, &tail, ly, pen_x, 12, w);
            assert_eq!(run_pruned::<F8, false>(&mut scratch, pen_x, 12, w), expected);
            let groups = (w as usize).div_ceil(MAX_LANES);
            assert_eq!(scratch.group_slot_starts.len(), groups + 1);
            if w == 23 {
                assert!(scratch.slots.len() < groups * scratch.rows.len(), "pruning must drop inactive slots");
            }
            assert_eq!(run_pruned::<F4, false>(&mut scratch, pen_x, 12, w), expected);
            assert_eq!(run_pruned::<Portable, false>(&mut scratch, pen_x, 12, w), expected);
            assert_eq!(run_pruned::<f32, false>(&mut scratch, pen_x, 12, w), expected);

            let expected_sub = dense_reference::<true>(&scratch.rows, &by_min, &tail, ly, pen_x, 12, w);
            assert_eq!(run_pruned::<F8, true>(&mut scratch, pen_x, 12, w), expected_sub);
            assert_eq!(run_pruned::<F4, true>(&mut scratch, pen_x, 12, w), expected_sub);
            assert_eq!(run_pruned::<Portable, true>(&mut scratch, pen_x, 12, w), expected_sub);
            assert_eq!(run_pruned::<f32, true>(&mut scratch, pen_x, 12, w), expected_sub);
        }
    }
}

#[test]
fn share_rows_into_matches_reference_order_and_reuses_buffers() {
    let mut scratch = RowGroupsScratch::default();
    share_rows_into(&[], &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.len(), 0);
    assert!(scratch.get(0).is_none());
    assert_eq!(scratch.retained_bytes(), 0);
    assert!(share_rows(&[]).is_empty());

    let fills = vec![
        queued(5, 0, 1.0, 0.0, 0, 12, 4.0, 1),
        queued(2, 0, 1.0, 0.0, 0, 12, 4.0, 2),
        queued(5, 0, 1.0, 0.0, 0, 12, 4.0, 3),
        queued(2, 0, 1.0, 0.0, 0, 12, -0.0, 4),
        queued(2, 0, 1.0, 0.0, 0, 12, 0.0, 5),
        queued(2, 1, 1.0, 0.0, 0, 12, 4.0, 6),
        queued(2, 0, 1.0, 0.0, 0, 12, 4.0, 7),
        queued(5, 0, 2.0, 0.0, 0, 12, 4.0, 8),
        queued(2, 0, 1.0, 0.0, 0, 12, -0.0, 9),
        queued(2, 0, 1.0, 0.0, 3, 12, 4.0, 10),
        queued(2, 0, 1.0, 0.0, 0, 14, 4.0, 11),
    ];
    let expected = reference_share_rows(&fills);
    assert_eq!(share_rows(&fills), expected);

    share_rows_into(&fills, &mut scratch);
    let got: Vec<Vec<u32>> = scratch.iter().map(<[u32]>::to_vec).collect();
    assert_eq!(got, expected);
    assert_eq!(scratch.len(), expected.len());
    for (k, exp) in expected.iter().enumerate() {
        assert_eq!(scratch.get(k), Some(exp.as_slice()));
    }
    assert!(scratch.get(expected.len()).is_none());

    let ptrs = (scratch.entries.as_ptr(), scratch.ranges.as_ptr(), scratch.indices.as_ptr());
    let caps = (scratch.entries.capacity(), scratch.ranges.capacity(), scratch.indices.capacity());
    share_rows_into(&fills[..5], &mut scratch);
    assert_eq!(scratch.iter().map(<[u32]>::to_vec).collect::<Vec<_>>(), reference_share_rows(&fills[..5]));
    assert_eq!((scratch.entries.as_ptr(), scratch.ranges.as_ptr(), scratch.indices.as_ptr()), ptrs);
    assert_eq!((scratch.entries.capacity(), scratch.ranges.capacity(), scratch.indices.capacity()), caps);

    scratch.sort_by_key(|g| std::cmp::Reverse((g.len(), std::cmp::Reverse(g[0]))));
    let mut expected_sorted = reference_share_rows(&fills[..5]);
    expected_sorted.sort_by_key(|g| std::cmp::Reverse((g.len(), std::cmp::Reverse(g[0]))));
    assert_eq!(scratch.iter().map(<[u32]>::to_vec).collect::<Vec<_>>(), expected_sorted);

    let before_trim = scratch.retained_bytes();
    assert!(before_trim > 0);
    scratch.clear();
    assert!(scratch.is_empty());
    assert_eq!(scratch.retained_bytes(), before_trim);

    scratch.trim_hysteresis(1, 1);
    assert!(scratch.retained_bytes() < before_trim);
    scratch.release();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[cfg(feature = "embedded-sans")]
#[test]
fn f8_fill_shared_matches_f4_portable_and_scalar_byte_for_byte() {
    use crate::outline::fill::fill_shared;
    use crate::{FontSmoothing, SubpixelOrder, TextStyle, TextSystem, outline, with_dual_source_for_test};

    with_dual_source_for_test(true, || {
        for (smoothing, order) in [
            (FontSmoothing::Windfoil, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilChromium, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilRgb, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilRgb, SubpixelOrder::Bgr),
        ] {
            let mut ts = TextSystem::default();
            let _ = ts.set_respect_user_font_smoothing(false);
            ts.atlas.outlines.set_support(outline::Support::MasksOnly);
            ts.set_font_smoothing(smoothing);
            let _ = ts.set_subpixel_order(order);
            let style = TextStyle::new(14.0, 500.0);
            let layout = ts.layout_rich("il1MWQg08&@#%(){}[]", &[], style, 1.5, None);
            let mut quads = Vec::new();
            for phase in [0.0f32, 0.25, 0.5, 0.75] {
                ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [phase, 16.0], 1.5, false, &mut quads);
            }
            let fills: Vec<QueuedFill> = ts
                .atlas
                .take_cpu_fills()
                .into_iter()
                .flat_map(|(_, v)| v)
                .collect();
            assert!(!fills.is_empty(), "expected queued Windfoil fills for {smoothing:?}/{order:?}");

            let mut groups = RowGroupsScratch::default();
            share_rows_into(&fills, &mut groups);
            assert_eq!(
                groups.iter().map(<[u32]>::to_vec).collect::<Vec<_>>(),
                reference_share_rows(&fills),
            );
            for group in groups.iter() {
                let mut out_f8: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
                let mut out_f4: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
                let mut out_p4: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
                let mut out_s1: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
                fill_shared::<F8>(&ts.atlas.outlines, &fills, group, &mut out_f8, None);
                fill_shared::<F4>(&ts.atlas.outlines, &fills, group, &mut out_f4, None);
                fill_shared::<Portable>(&ts.atlas.outlines, &fills, group, &mut out_p4, None);
                fill_shared::<f32>(&ts.atlas.outlines, &fills, group, &mut out_s1, None);
                assert_eq!(out_f8, out_f4, "F8 vs F4 mismatch for {smoothing:?}/{order:?}");
                assert_eq!(out_f8, out_p4, "F8 vs Portable mismatch for {smoothing:?}/{order:?}");
                assert_eq!(out_f8, out_s1, "F8 vs f32 mismatch for {smoothing:?}/{order:?}");
            }
        }
    });
}
