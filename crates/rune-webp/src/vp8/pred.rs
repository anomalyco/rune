//! RFC 6386 Section 12 intra prediction for 16x16 luma, 8x8 chroma, and 4x4 luma subblocks.

use crate::vp8::tree::{
    B_DC_PRED, B_HD_PRED, B_HE_PRED, B_HU_PRED, B_LD_PRED, B_RD_PRED, B_TM_PRED, B_VE_PRED,
    B_VL_PRED, B_VR_PRED, DC_PRED, H_PRED, TM_PRED, V_PRED,
};

/// Predicts a square `N x N` block (`N = 16` for Y, `N = 8` for U/V).
///
/// The plane has a 1-row top border (filled with `127`) and a 1-column left border (filled with
/// `129`, except `(0, 0) = 127`), so `offset` points to pixel `(0, 0)` of the block (`row >= 1`,
/// `col >= 1`).
pub(crate) fn predict_square<const N: usize>(
    plane: &mut [u8],
    offset: usize,
    stride: usize,
    mode: u8,
    has_above: bool,
    has_left: bool,
) {
    match mode {
        DC_PRED => {
            let dc = if has_above && has_left {
                let mut sum = N as u32;
                let above = offset - stride;
                for c in 0..N {
                    sum += u32::from(plane[above + c]);
                }
                for r in 0..N {
                    sum += u32::from(plane[offset + r * stride - 1]);
                }
                let shift = if N == 16 { 5 } else { 4 };
                (sum >> shift) as u8
            } else if has_above {
                let mut sum = (N / 2) as u32;
                let above = offset - stride;
                for c in 0..N {
                    sum += u32::from(plane[above + c]);
                }
                let shift = if N == 16 { 4 } else { 3 };
                (sum >> shift) as u8
            } else if has_left {
                let mut sum = (N / 2) as u32;
                for r in 0..N {
                    sum += u32::from(plane[offset + r * stride - 1]);
                }
                let shift = if N == 16 { 4 } else { 3 };
                (sum >> shift) as u8
            } else {
                128
            };
            for r in 0..N {
                let row = offset + r * stride;
                plane[row..row + N].fill(dc);
            }
        }
        V_PRED => {
            let above = offset - stride;
            let mut top = [0u8; N];
            top.copy_from_slice(&plane[above..above + N]);
            for r in 0..N {
                let row = offset + r * stride;
                plane[row..row + N].copy_from_slice(&top);
            }
        }
        H_PRED => {
            for r in 0..N {
                let row = offset + r * stride;
                let left = plane[row - 1];
                plane[row..row + N].fill(left);
            }
        }
        TM_PRED => {
            let above = offset - stride;
            let tl = i32::from(plane[above - 1]);
            let mut top = [0i32; N];
            for c in 0..N {
                top[c] = i32::from(plane[above + c]) - tl;
            }
            for r in 0..N {
                let row = offset + r * stride;
                let left = i32::from(plane[row - 1]);
                for c in 0..N {
                    plane[row + c] = (left + top[c]).clamp(0, 255) as u8;
                }
            }
        }
        _ => {}
    }
}

#[inline]
const fn avg2(x: u8, y: u8) -> u8 {
    (((x as u16) + (y as u16) + 1) >> 1) as u8
}

#[inline]
const fn avg3(x: u8, y: u8, z: u8) -> u8 {
    (((x as u16) + 2 * (y as u16) + (z as u16) + 2) >> 2) as u8
}

/// Predicts one 4x4 luma subblock using RFC 6386 Section 12.3 rules.
///
/// `above_right` supplies `A[4..8]` from the macroblock's top border row when `sb_x == 3`.
pub(crate) fn predict_4x4(
    plane: &mut [u8],
    offset: usize,
    stride: usize,
    mode: u8,
    above_right: [u8; 4],
) {
    let ab = offset - stride;
    let p = plane[ab - 1];
    let a = [
        plane[ab],
        plane[ab + 1],
        plane[ab + 2],
        plane[ab + 3],
        above_right[0],
        above_right[1],
        above_right[2],
        above_right[3],
    ];
    let l = [
        plane[offset - 1],
        plane[offset + stride - 1],
        plane[offset + 2 * stride - 1],
        plane[offset + 3 * stride - 1],
    ];

    let b: [[u8; 4]; 4] = match mode {
        B_DC_PRED => {
            let sum = u16::from(a[0])
                + u16::from(a[1])
                + u16::from(a[2])
                + u16::from(a[3])
                + u16::from(l[0])
                + u16::from(l[1])
                + u16::from(l[2])
                + u16::from(l[3])
                + 4;
            [[(sum >> 3) as u8; 4]; 4]
        }
        B_TM_PRED => {
            let pi = i32::from(p);
            let mut out = [[0u8; 4]; 4];
            for r in 0..4 {
                let li = i32::from(l[r]);
                for c in 0..4 {
                    out[r][c] = (li + i32::from(a[c]) - pi).clamp(0, 255) as u8;
                }
            }
            out
        }
        B_VE_PRED => {
            let row = [
                avg3(p, a[0], a[1]),
                avg3(a[0], a[1], a[2]),
                avg3(a[1], a[2], a[3]),
                avg3(a[2], a[3], a[4]),
            ];
            [row; 4]
        }
        B_HE_PRED => [
            [avg3(p, l[0], l[1]); 4],
            [avg3(l[0], l[1], l[2]); 4],
            [avg3(l[1], l[2], l[3]); 4],
            [avg3(l[2], l[3], l[3]); 4],
        ],
        B_LD_PRED => {
            let d = [
                avg3(a[0], a[1], a[2]),
                avg3(a[1], a[2], a[3]),
                avg3(a[2], a[3], a[4]),
                avg3(a[3], a[4], a[5]),
                avg3(a[4], a[5], a[6]),
                avg3(a[5], a[6], a[7]),
                avg3(a[6], a[7], a[7]),
            ];
            [
                [d[0], d[1], d[2], d[3]],
                [d[1], d[2], d[3], d[4]],
                [d[2], d[3], d[4], d[5]],
                [d[3], d[4], d[5], d[6]],
            ]
        }
        B_RD_PRED => {
            let e = [l[3], l[2], l[1], l[0], p, a[0], a[1], a[2], a[3]];
            let d = [
                avg3(e[0], e[1], e[2]),
                avg3(e[1], e[2], e[3]),
                avg3(e[2], e[3], e[4]),
                avg3(e[3], e[4], e[5]),
                avg3(e[4], e[5], e[6]),
                avg3(e[5], e[6], e[7]),
                avg3(e[6], e[7], e[8]),
            ];
            [
                [d[3], d[4], d[5], d[6]],
                [d[2], d[3], d[4], d[5]],
                [d[1], d[2], d[3], d[4]],
                [d[0], d[1], d[2], d[3]],
            ]
        }
        B_VR_PRED => {
            let v0 = avg2(p, a[0]);
            let v1 = avg2(a[0], a[1]);
            let v2 = avg2(a[1], a[2]);
            let v3 = avg2(a[2], a[3]);
            let w0 = avg3(l[0], p, a[0]);
            let w1 = avg3(p, a[0], a[1]);
            let w2 = avg3(a[0], a[1], a[2]);
            let w3 = avg3(a[1], a[2], a[3]);
            [
                [v0, v1, v2, v3],
                [w0, w1, w2, w3],
                [avg3(l[1], l[0], p), v0, v1, v2],
                [avg3(l[2], l[1], l[0]), w0, w1, w2],
            ]
        }
        B_VL_PRED => {
            let v0 = avg2(a[0], a[1]);
            let v1 = avg2(a[1], a[2]);
            let v2 = avg2(a[2], a[3]);
            let v3 = avg2(a[3], a[4]);
            let w0 = avg3(a[0], a[1], a[2]);
            let w1 = avg3(a[1], a[2], a[3]);
            let w2 = avg3(a[2], a[3], a[4]);
            let w3 = avg3(a[3], a[4], a[5]);
            // RFC 6386 Section 12.3: B[2][3] and B[3][3] intentionally use avg3(a4,a5,a6) and avg3(a5,a6,a7).
            [
                [v0, v1, v2, v3],
                [w0, w1, w2, w3],
                [v1, v2, v3, avg3(a[4], a[5], a[6])],
                [w1, w2, w3, avg3(a[5], a[6], a[7])],
            ]
        }
        B_HD_PRED => {
            let h0 = avg2(l[0], p);
            let h1 = avg2(l[1], l[0]);
            let h2 = avg2(l[2], l[1]);
            let h3 = avg2(l[3], l[2]);
            let g0 = avg3(l[0], p, a[0]);
            let g1 = avg3(l[1], l[0], p);
            let g2 = avg3(l[2], l[1], l[0]);
            let g3 = avg3(l[3], l[2], l[1]);
            [
                [h0, g0, avg3(p, a[0], a[1]), avg3(a[0], a[1], a[2])],
                [h1, g1, h0, g0],
                [h2, g2, h1, g1],
                [h3, g3, h2, g2],
            ]
        }
        B_HU_PRED => {
            let h0 = avg2(l[0], l[1]);
            let h1 = avg2(l[1], l[2]);
            let h2 = avg2(l[2], l[3]);
            let g0 = avg3(l[0], l[1], l[2]);
            let g1 = avg3(l[1], l[2], l[3]);
            let g2 = avg3(l[2], l[3], l[3]);
            [
                [h0, g0, h1, g1],
                [h1, g1, h2, g2],
                [h2, g2, l[3], l[3]],
                [l[3], l[3], l[3], l[3]],
            ]
        }
        _ => [[128; 4]; 4],
    };

    for (r, row_vals) in b.iter().enumerate() {
        let dst = offset + r * stride;
        plane[dst..dst + 4].copy_from_slice(row_vals);
    }
}