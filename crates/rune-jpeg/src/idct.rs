//! Exact 13-bit fixed-point Loeffler/LLM 8×8 integer inverse DCT matching libjpeg's
//! `jpeg_idct_islow` column-then-row pass order and IEEE 1180 precision, with dequantization,
//! DC-only fast path, `+128` level shift, and clamping to `0..=255`.

/// Zigzag scan order mapping scan position `0..64` to natural row-major `row * 8 + col`.
pub(crate) static ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

const CONST_BITS: u32 = 13;
const PASS1_BITS: u32 = 2;
const PASS1_SHIFT: u32 = CONST_BITS - PASS1_BITS; // 11
const PASS2_SHIFT: u32 = CONST_BITS + PASS1_BITS + 3; // 18

// Fixed-point trigonometric multipliers rounded to `2^13 = 8192`.
const FIX_0_298631336: i32 = 2_446;
const FIX_0_390180644: i32 = 3_196;
const FIX_0_541196100: i32 = 4_433;
const FIX_0_765366865: i32 = 6_270;
const FIX_0_899976223: i32 = 7_373;
const FIX_1_175875602: i32 = 9_633;
const FIX_1_501321110: i32 = 12_299;
const FIX_1_847759065: i32 = 15_137;
const FIX_1_961570560: i32 = 16_069;
const FIX_2_053119869: i32 = 16_819;
const FIX_2_562915447: i32 = 20_995;
const FIX_3_072711026: i32 = 25_172;

#[inline]
const fn descale(x: i32, shift: u32) -> i32 {
    x.wrapping_add(1i32 << (shift - 1)) >> shift
}

#[inline]
const fn clamp_u8(v: i32) -> u8 {
    if v <= 0 {
        0
    } else if v >= 255 {
        255
    } else {
        v as u8
    }
}

/// Writes an 8×8 DC-only block (dequantized DC `dc * q0`, divided by 8, level-shifted `+128`,
/// clamped to `0..=255`) into `out` with row stride `stride` (must be `>= 8`).
#[inline]
pub(crate) fn idct_dc_only(dc: i16, q0: u16, out: &mut [u8], stride: usize) {
    let val = clamp_u8(descale(i32::from(dc) * i32::from(q0), 3) + 128);
    for r in 0..8 {
        let base = r * stride;
        out[base..base + 8].fill(val);
    }
}

/// Writes an `n×n` (`n` in `1..=8`) DC-only block into `out` with row stride `stride` (`>= n`).
#[inline]
pub(crate) fn idct_dc_only_n(dc: i16, q0: u16, out: &mut [u8], stride: usize, n: usize) {
    let val = clamp_u8(descale(i32::from(dc) * i32::from(q0), 3) + 128);
    for r in 0..n {
        let base = r * stride;
        out[base..base + n].fill(val);
    }
}

/// Writes a 1×1 (`1/8` scale) DC-only sample (exact 8×8 block average) into `out[0]`.
#[inline]
pub(crate) fn idct_1x1(dc: i16, q0: u16, out: &mut [u8]) {
    out[0] = clamp_u8(descale(i32::from(dc) * i32::from(q0), 3) + 128);
}

// Q13 (`2^13 = 8192`) multipliers for exact 4-sample box-averaged 1D 8->2 IDCT:
// `sqrt(2) / 4 * sum_{n=0..4} cos((2n + 1) * k * pi / 16)` for `k in {1, 3, 5, 7}`.
// Even AC terms `k in {2, 4, 6}` vanish identically.
const RED2_C1: i32 = 7_423; // +0.906127446
const RED2_C3: i32 = -2_607; // -0.318189645
const RED2_C5: i32 = 1_742; // +0.212607524
const RED2_C7: i32 = -1_477; // -0.180239956

// Q13 (`2^13 = 8192`) multipliers for exact 2-sample box-averaged 1D 8->4 IDCT:
// `sqrt(2) / 2 * (cos((4m + 1) * k * pi / 16) + cos((4m + 3) * k * pi / 16))`.
// Term `k = 4` vanishes identically.
const RED4_E2: i32 = 7_568; // +0.923879533
const RED4_E6: i32 = -3_135; // -0.382683432
const RED4_O1_0: i32 = 10_498; // +1.281457724
const RED4_O1_1: i32 = 4_348; // +0.530797169
const RED4_O3_0: i32 = 3_686; // +0.449988112
const RED4_O3_1: i32 = -8_900; // -1.086367402
const RED4_O5_0: i32 = -2_463; // -0.300672443
const RED4_O5_1: i32 = 5_946; // +0.725887491
const RED4_O7_0: i32 = -2_088; // -0.254897790
const RED4_O7_1: i32 = -865; // -0.105582121

#[inline]
fn dequant_clamp(coeff: i16, q: u16) -> i32 {
    (i32::from(coeff) * i32::from(q)).clamp(-2_048, 2_048)
}

#[inline]
fn idct_2_1d(d0: i32, d1: i32, d3: i32, d5: i32, d7: i32) -> [i32; 2] {
    let even = d0.wrapping_shl(CONST_BITS);
    let odd = d1
        .wrapping_mul(RED2_C1)
        .wrapping_add(d3.wrapping_mul(RED2_C3))
        .wrapping_add(d5.wrapping_mul(RED2_C5))
        .wrapping_add(d7.wrapping_mul(RED2_C7));
    [even.wrapping_add(odd), even.wrapping_sub(odd)]
}

#[inline]
fn idct_4_1d(d0: i32, d1: i32, d2: i32, d3: i32, d5: i32, d6: i32, d7: i32) -> [i32; 4] {
    let tmp0 = d0.wrapping_shl(CONST_BITS);
    let tmp2 = d2.wrapping_mul(RED4_E2).wrapping_add(d6.wrapping_mul(RED4_E6));
    let e0 = tmp0.wrapping_add(tmp2);
    let e1 = tmp0.wrapping_sub(tmp2);
    let o0 = d1
        .wrapping_mul(RED4_O1_0)
        .wrapping_add(d3.wrapping_mul(RED4_O3_0))
        .wrapping_add(d5.wrapping_mul(RED4_O5_0))
        .wrapping_add(d7.wrapping_mul(RED4_O7_0));
    let o1 = d1
        .wrapping_mul(RED4_O1_1)
        .wrapping_add(d3.wrapping_mul(RED4_O3_1))
        .wrapping_add(d5.wrapping_mul(RED4_O5_1))
        .wrapping_add(d7.wrapping_mul(RED4_O7_1));
    [e0.wrapping_add(o0), e1.wrapping_add(o1), e1.wrapping_sub(o1), e0.wrapping_sub(o0)]
}

/// Dequantizes a natural-order 8×8 coefficient block and computes its exact 4×4 box-averaged
/// 2×2 (`1/4` scale) inverse DCT into `out` with row stride `stride` (`>= 2`).
pub(crate) fn idct_2x2(coeffs: &[i16; 64], quant: &[u16; 64], out: &mut [u8], stride: usize) {
    // Only columns and rows `{0, 1, 3, 5, 7}` contribute to the 4-sample box averages.
    static COLS: [usize; 5] = [0, 1, 3, 5, 7];
    let mut ws = [[0i32; 5]; 2];
    for (ci, &c) in COLS.iter().enumerate() {
        let d0 = dequant_clamp(coeffs[c], quant[c]);
        let (r1, r3, r5, r7) = (coeffs[8 + c], coeffs[24 + c], coeffs[40 + c], coeffs[56 + c]);
        if (r1 | r3 | r5 | r7) == 0 {
            let dc_val = d0 << PASS1_BITS;
            ws[0][ci] = dc_val;
            ws[1][ci] = dc_val;
            continue;
        }
        let col = idct_2_1d(
            d0,
            dequant_clamp(r1, quant[8 + c]),
            dequant_clamp(r3, quant[24 + c]),
            dequant_clamp(r5, quant[40 + c]),
            dequant_clamp(r7, quant[56 + c]),
        );
        ws[0][ci] = descale(col[0], PASS1_SHIFT).clamp(-16_384, 16_384);
        ws[1][ci] = descale(col[1], PASS1_SHIFT).clamp(-16_384, 16_384);
    }
    for (r, w) in ws.iter().enumerate() {
        let base = r * stride;
        if (w[1] | w[2] | w[3] | w[4]) == 0 {
            let dc_val = clamp_u8(descale(w[0], PASS1_BITS + 3) + 128);
            out[base] = dc_val;
            out[base + 1] = dc_val;
            continue;
        }
        let row = idct_2_1d(w[0], w[1], w[2], w[3], w[4]);
        out[base] = clamp_u8(descale(row[0], PASS2_SHIFT) + 128);
        out[base + 1] = clamp_u8(descale(row[1], PASS2_SHIFT) + 128);
    }
}

/// Dequantizes a natural-order 8×8 coefficient block and computes its exact 2×2 box-averaged
/// 4×4 (`1/2` scale) inverse DCT into `out` with row stride `stride` (`>= 4`).
pub(crate) fn idct_4x4(coeffs: &[i16; 64], quant: &[u16; 64], out: &mut [u8], stride: usize) {
    // Row 4 and column 4 cancel identically in every 2-sample box average.
    static COLS: [usize; 7] = [0, 1, 2, 3, 5, 6, 7];
    let mut ws = [[0i32; 7]; 4];
    for (ci, &c) in COLS.iter().enumerate() {
        let d0 = dequant_clamp(coeffs[c], quant[c]);
        let (r1, r2, r3) = (coeffs[8 + c], coeffs[16 + c], coeffs[24 + c]);
        let (r5, r6, r7) = (coeffs[40 + c], coeffs[48 + c], coeffs[56 + c]);
        if (r1 | r2 | r3 | r5 | r6 | r7) == 0 {
            let dc_val = d0 << PASS1_BITS;
            for row in &mut ws {
                row[ci] = dc_val;
            }
            continue;
        }
        let col = idct_4_1d(
            d0,
            dequant_clamp(r1, quant[8 + c]),
            dequant_clamp(r2, quant[16 + c]),
            dequant_clamp(r3, quant[24 + c]),
            dequant_clamp(r5, quant[40 + c]),
            dequant_clamp(r6, quant[48 + c]),
            dequant_clamp(r7, quant[56 + c]),
        );
        for r in 0..4 {
            ws[r][ci] = descale(col[r], PASS1_SHIFT).clamp(-16_384, 16_384);
        }
    }
    for (r, w) in ws.iter().enumerate() {
        let base = r * stride;
        if (w[1] | w[2] | w[3] | w[4] | w[5] | w[6]) == 0 {
            let dc_val = clamp_u8(descale(w[0], PASS1_BITS + 3) + 128);
            out[base..base + 4].fill(dc_val);
            continue;
        }
        let row = idct_4_1d(w[0], w[1], w[2], w[3], w[4], w[5], w[6]);
        for c in 0..4 {
            out[base + c] = clamp_u8(descale(row[c], PASS2_SHIFT) + 128);
        }
    }
}

/// Inverse-transforms a buffered natural-order 8×8 coefficient block at `scale`.
#[inline]
pub(crate) fn idct_block_scaled(
    block: &[i16; 64],
    quant: &[u16; 64],
    out: &mut [u8],
    stride: usize,
    scale: crate::scale::IdctScale,
) {
    match scale {
        crate::scale::IdctScale::Full => {
            if block[1..].iter().all(|&v| v == 0) {
                idct_dc_only(block[0], quant[0], out, stride);
            } else {
                idct_8x8(block, quant, out, stride);
            }
        }
        crate::scale::IdctScale::Half => idct_4x4(block, quant, out, stride),
        crate::scale::IdctScale::Quarter => idct_2x2(block, quant, out, stride),
        crate::scale::IdctScale::Eighth => idct_1x1(block[0], quant[0], out),
    }
}

/// Dequantizes a natural-order 8×8 coefficient block by `quant` (also in natural order), runs the
/// separable 13-bit fixed-point Loeffler/LLM IDCT in libjpeg's column-then-row order, adds `+128`,
/// clamps to `0..=255`, and writes the 8×8 result into `out` with row stride `stride` (`>= 8`).
///
/// Dequantized inputs and pass-1 intermediates use wrapping arithmetic after clamping corrupt
/// out-of-spec values outside `[-2048, 2048]` (2× the legal 8-bit 2D DCT maximum `1024`) so
/// malformed bitstreams can never overflow in debug builds while legal 8-bit JPEGs remain exact.
pub(crate) fn idct_8x8(coeffs: &[i16; 64], quant: &[u16; 64], out: &mut [u8], stride: usize) {
    let mut ws = [0i32; 64];

    // Pass 1: process columns from `coeffs` into `ws` scaled up by `2^PASS1_BITS` (matches
    // libjpeg `jidctint.c` `jpeg_idct_islow`).
    for c in 0..8 {
        let d0 = (i32::from(coeffs[c]) * i32::from(quant[c])).clamp(-2_048, 2_048);
        let d1 = coeffs[8 + c];
        let d2 = coeffs[16 + c];
        let d3 = coeffs[24 + c];
        let d4 = coeffs[32 + c];
        let d5 = coeffs[40 + c];
        let d6 = coeffs[48 + c];
        let d7 = coeffs[56 + c];

        if (d1 | d2 | d3 | d4 | d5 | d6 | d7) == 0 {
            let dc_val = d0 << PASS1_BITS;
            for r in 0..8 {
                ws[r * 8 + c] = dc_val;
            }
            continue;
        }

        let d1 = (i32::from(d1) * i32::from(quant[8 + c])).clamp(-2_048, 2_048);
        let d2 = (i32::from(d2) * i32::from(quant[16 + c])).clamp(-2_048, 2_048);
        let d3 = (i32::from(d3) * i32::from(quant[24 + c])).clamp(-2_048, 2_048);
        let d4 = (i32::from(d4) * i32::from(quant[32 + c])).clamp(-2_048, 2_048);
        let d5 = (i32::from(d5) * i32::from(quant[40 + c])).clamp(-2_048, 2_048);
        let d6 = (i32::from(d6) * i32::from(quant[48 + c])).clamp(-2_048, 2_048);
        let d7 = (i32::from(d7) * i32::from(quant[56 + c])).clamp(-2_048, 2_048);

        let col = idct_1d([d0, d1, d2, d3, d4, d5, d6, d7]);
        for r in 0..8 {
            ws[r * 8 + c] = descale(col[r], PASS1_SHIFT).clamp(-16_384, 16_384);
        }
    }

    // Pass 2: process rows from `ws`, descale, add +128 level shift, and clamp to `u8`.
    for r in 0..8 {
        let i = r * 8;
        let w0 = ws[i];
        let w1 = ws[i + 1];
        let w2 = ws[i + 2];
        let w3 = ws[i + 3];
        let w4 = ws[i + 4];
        let w5 = ws[i + 5];
        let w6 = ws[i + 6];
        let w7 = ws[i + 7];
        let base = r * stride;

        if (w1 | w2 | w3 | w4 | w5 | w6 | w7) == 0 {
            let dc_val = clamp_u8(descale(w0, PASS1_BITS + 3) + 128);
            out[base..base + 8].fill(dc_val);
            continue;
        }

        let row = idct_1d([w0, w1, w2, w3, w4, w5, w6, w7]);
        for c in 0..8 {
            out[base + c] = clamp_u8(descale(row[c], PASS2_SHIFT) + 128);
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn idct_1d(d: [i32; 8]) -> [i32; 8] {
    // Even part.
    let z2 = d[2];
    let z3 = d[6];
    let z1 = z2.wrapping_add(z3).wrapping_mul(FIX_0_541196100);
    let tmp2 = z1.wrapping_add(z3.wrapping_mul(-FIX_1_847759065));
    let tmp3 = z1.wrapping_add(z2.wrapping_mul(FIX_0_765366865));

    let tmp0 = d[0].wrapping_add(d[4]).wrapping_shl(CONST_BITS);
    let tmp1 = d[0].wrapping_sub(d[4]).wrapping_shl(CONST_BITS);

    let tmp10 = tmp0.wrapping_add(tmp3);
    let tmp13 = tmp0.wrapping_sub(tmp3);
    let tmp11 = tmp1.wrapping_add(tmp2);
    let tmp12 = tmp1.wrapping_sub(tmp2);

    // Odd part (figure 11-11 of Pennebaker & Mitchell).
    let t0 = d[7];
    let t1 = d[5];
    let t2 = d[3];
    let t3 = d[1];

    let z1 = t0.wrapping_add(t3);
    let z2 = t1.wrapping_add(t2);
    let z3 = t0.wrapping_add(t2);
    let z4 = t1.wrapping_add(t3);
    let z5 = z3.wrapping_add(z4).wrapping_mul(FIX_1_175875602);

    let t0 = t0.wrapping_mul(FIX_0_298631336);
    let t1 = t1.wrapping_mul(FIX_2_053119869);
    let t2 = t2.wrapping_mul(FIX_3_072711026);
    let t3 = t3.wrapping_mul(FIX_1_501321110);

    let z1 = z1.wrapping_mul(-FIX_0_899976223);
    let z2 = z2.wrapping_mul(-FIX_2_562915447);
    let z3 = z3.wrapping_mul(-FIX_1_961570560).wrapping_add(z5);
    let z4 = z4.wrapping_mul(-FIX_0_390180644).wrapping_add(z5);

    let o0 = t0.wrapping_add(z1).wrapping_add(z3);
    let o1 = t1.wrapping_add(z2).wrapping_add(z4);
    let o2 = t2.wrapping_add(z2).wrapping_add(z3);
    let o3 = t3.wrapping_add(z1).wrapping_add(z4);

    [
        tmp10.wrapping_add(o3),
        tmp11.wrapping_add(o2),
        tmp12.wrapping_add(o1),
        tmp13.wrapping_add(o0),
        tmp13.wrapping_sub(o0),
        tmp12.wrapping_sub(o1),
        tmp11.wrapping_sub(o2),
        tmp10.wrapping_sub(o3),
    ]
}
