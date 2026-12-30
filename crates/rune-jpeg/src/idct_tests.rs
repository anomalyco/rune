//! Precision and overflow-safety tests for `crate::idct` (compatible with `#![no_std]`).

use crate::idct::{idct_1x1, idct_2x2, idct_4x4, idct_8x8, idct_dc_only, idct_dc_only_n};

const PI: f64 = core::f64::consts::PI;
const INV_SQRT2: f64 = core::f64::consts::FRAC_1_SQRT_2;

/// `core`-only cosine on `x >= 0` reduced to `[-pi, pi]`, accurate to `< 1e-13`.
fn cos_f64(mut x: f64) -> f64 {
    const TAU: f64 = 2.0 * PI;
    let k = (x / TAU) as i64;
    x -= (k as f64) * TAU;
    if x > PI {
        x -= TAU;
    } else if x < -PI {
        x += TAU;
    }
    let x2 = x * x;
    let mut term = 1.0;
    let mut sum = 1.0;
    for n in 1..=12 {
        term *= -x2 / ((2 * n - 1) * (2 * n)) as f64;
        sum += term;
    }
    sum
}

fn ref_idct_8x8(coeffs: &[i16; 64], quant: &[u16; 64]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for v in 0..8 {
                let cv = if v == 0 { INV_SQRT2 } else { 1.0 };
                let cos_y = cos_f64(((2 * y + 1) * v) as f64 * PI / 16.0);
                for u in 0..8 {
                    let cu = if u == 0 { INV_SQRT2 } else { 1.0 };
                    let f = f64::from(coeffs[v * 8 + u]) * f64::from(quant[v * 8 + u]);
                    sum += cu * cv * f * cos_f64(((2 * x + 1) * u) as f64 * PI / 16.0) * cos_y;
                }
            }
            let s = (0.25 * sum + 128.0 + 0.5) as i32;
            out[y * 8 + x] = s.clamp(0, 255) as u8;
        }
    }
    out
}

#[test]
fn idct_flat_dc_and_dc_only_parity() {
    let q1 = [1u16; 64];
    for dc in [-1024i16, -512, -1, 0, 1, 8, 64, 512, 1016, 1024] {
        let mut coeffs = [0i16; 64];
        coeffs[0] = dc;
        let mut got_full = [0u8; 64];
        let mut got_dc = [0u8; 64];
        idct_8x8(&coeffs, &q1, &mut got_full, 8);
        idct_dc_only(dc, 1, &mut got_dc, 8);
        let expected = ref_idct_8x8(&coeffs, &q1);
        assert_eq!(got_full, got_dc, "dc={dc}");
        for i in 0..64 {
            assert!(
                got_full[i].abs_diff(expected[i]) <= 1,
                "dc={dc} i={i} got={} exp={}",
                got_full[i],
                expected[i]
            );
        }
    }
}

#[test]
fn idct_all_64_impulses_match_reference() {
    let q1 = [1u16; 64];
    for idx in 0..64 {
        let mut coeffs = [0i16; 64];
        coeffs[idx] = 240;
        let mut got = [0u8; 64];
        idct_8x8(&coeffs, &q1, &mut got, 8);
        let expected = ref_idct_8x8(&coeffs, &q1);
        for i in 0..64 {
            assert!(
                got[i].abs_diff(expected[i]) <= 1,
                "impulse idx={idx} pos={i} got={} exp={}",
                got[i],
                expected[i]
            );
        }
    }
}

#[test]
fn idct_random_blocks_and_quant_within_one_lsb() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u32 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as u32
    };
    let mut q = [1u16; 64];
    for (i, slot) in q.iter_mut().enumerate() {
        *slot = ((i as u16) % 8) + 1;
    }
    let mut max_err = 0u8;
    for _ in 0..200 {
        let mut coeffs = [0i16; 64];
        coeffs[0] = ((next_u32() % 200) as i16) - 100;
        for c in &mut coeffs[1..20] {
            *c = ((next_u32() % 25) as i16) - 12;
        }
        let mut got = [0u8; 128];
        // Non-trivial stride 16 to verify row stride handling.
        idct_8x8(&coeffs, &q, &mut got, 16);
        let expected = ref_idct_8x8(&coeffs, &q);
        for r in 0..8 {
            for c in 0..8 {
                let d = got[r * 16 + c].abs_diff(expected[r * 8 + c]);
                max_err = max_err.max(d);
            }
        }
    }
    assert!(max_err <= 1, "max_err={max_err}");
}

#[test]
fn idct_extreme_corrupt_inputs_never_overflow() {
    let q_max = [u16::MAX; 64];
    let mut out = [0u8; 64];
    for &val in &[i16::MIN, i16::MAX, -16_384, 16_384] {
        idct_8x8(&[val; 64], &q_max, &mut out, 8);
        idct_dc_only(val, u16::MAX, &mut out, 8);
    }
    let mut alt = [0i16; 64];
    for (i, c) in alt.iter_mut().enumerate() {
        *c = if i % 2 == 0 { i16::MAX } else { i16::MIN };
    }
    idct_8x8(&alt, &q_max, &mut out, 8);
}

#[test]
fn idct_matches_libjpeg_column_then_row_order() {
    let q1 = [1u16; 64];
    let mut coeffs = [0i16; 64];
    coeffs[0] = 5;
    coeffs[1] = 5;
    let mut out = [0u8; 64];
    idct_8x8(&coeffs, &q1, &mut out, 8);
    assert_eq!(&out[..8], &[129, 129, 129, 129, 128, 128, 128, 128]);
}

/// Unclipped floating-point 8×8 IDCT (level-shifted by `+128`) for exact box-average comparison.
fn ref_idct_8x8_f64(coeffs: &[i16; 64], quant: &[u16; 64]) -> [f64; 64] {
    let mut out = [0.0f64; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for v in 0..8 {
                let cv = if v == 0 { INV_SQRT2 } else { 1.0 };
                let cos_y = cos_f64(((2 * y + 1) * v) as f64 * PI / 16.0);
                for u in 0..8 {
                    let cu = if u == 0 { INV_SQRT2 } else { 1.0 };
                    let f = f64::from(coeffs[v * 8 + u]) * f64::from(quant[v * 8 + u]);
                    sum += cu * cv * f * cos_f64(((2 * x + 1) * u) as f64 * PI / 16.0) * cos_y;
                }
            }
            out[y * 8 + x] = 0.25 * sum + 128.0;
        }
    }
    out
}

fn box_avg_u8(src: &[f64; 64], bx: usize, by: usize, step: usize) -> u8 {
    let mut sum = 0.0;
    for dy in 0..step {
        for dx in 0..step {
            sum += src[(by * step + dy) * 8 + (bx * step + dx)];
        }
    }
    let avg = sum / ((step * step) as f64);
    let rounded = if avg >= 0.0 { (avg + 0.5) as i32 } else { (avg - 0.5) as i32 };
    rounded.clamp(0, 255) as u8
}

#[test]
fn reduced_idct_all_64_impulses_match_box_averaged_reference() {
    let q1 = [1u16; 64];
    for idx in 0..64 {
        let mut coeffs = [0i16; 64];
        coeffs[idx] = 240;
        let full = ref_idct_8x8_f64(&coeffs, &q1);

        let mut g4 = [0u8; 16];
        idct_4x4(&coeffs, &q1, &mut g4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let exp = box_avg_u8(&full, x, y, 2);
                assert!(
                    g4[y * 4 + x].abs_diff(exp) <= 1,
                    "4x4 idx={idx} ({x},{y}) got={} exp={exp}",
                    g4[y * 4 + x]
                );
            }
        }

        let mut g2 = [0u8; 4];
        idct_2x2(&coeffs, &q1, &mut g2, 2);
        for y in 0..2 {
            for x in 0..2 {
                let exp = box_avg_u8(&full, x, y, 4);
                assert!(
                    g2[y * 2 + x].abs_diff(exp) <= 1,
                    "2x2 idx={idx} ({x},{y}) got={} exp={exp}",
                    g2[y * 2 + x]
                );
            }
        }

        let mut g1 = [0u8; 1];
        idct_1x1(coeffs[0], q1[0], &mut g1);
        let exp1 = box_avg_u8(&full, 0, 0, 8);
        assert!(g1[0].abs_diff(exp1) <= 1, "1x1 idx={idx} got={} exp={exp1}", g1[0]);
    }
}

#[test]
fn reduced_idct_random_blocks_and_stride_within_one_lsb() {
    let mut seed = 0x517C_C1B7_2722_0A95u64;
    let mut next_u32 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as u32
    };
    let mut q = [1u16; 64];
    for (i, slot) in q.iter_mut().enumerate() {
        *slot = ((i as u16) % 8) + 1;
    }
    for _ in 0..200 {
        let mut coeffs = [0i16; 64];
        coeffs[0] = ((next_u32() % 400) as i16) - 200;
        for c in &mut coeffs[1..64] {
            *c = ((next_u32() % 21) as i16) - 10;
        }
        let full = ref_idct_8x8_f64(&coeffs, &q);

        let mut g4 = [0xAAu8; 64];
        idct_4x4(&coeffs, &q, &mut g4, 16);
        for y in 0..4 {
            for x in 0..4 {
                let exp = box_avg_u8(&full, x, y, 2);
                assert!(g4[y * 16 + x].abs_diff(exp) <= 1);
            }
            assert_eq!(g4[y * 16 + 4], 0xAA);
        }

        let mut g2 = [0x55u8; 32];
        idct_2x2(&coeffs, &q, &mut g2, 16);
        for y in 0..2 {
            for x in 0..2 {
                let exp = box_avg_u8(&full, x, y, 4);
                assert!(g2[y * 16 + x].abs_diff(exp) <= 1);
            }
            assert_eq!(g2[y * 16 + 2], 0x55);
        }

        let mut g1 = [0u8; 1];
        idct_1x1(coeffs[0], q[0], &mut g1);
        assert!(g1[0].abs_diff(box_avg_u8(&full, 0, 0, 8)) <= 1);
    }
}

#[test]
fn reduced_idct_dc_only_and_extreme_corrupt_inputs() {
    let q1 = [1u16; 64];
    for dc in [-1024i16, -512, -1, 0, 1, 8, 64, 512, 1016, 1024] {
        let mut coeffs = [0i16; 64];
        coeffs[0] = dc;
        let mut g4 = [0u8; 16];
        let mut d4 = [0u8; 16];
        idct_4x4(&coeffs, &q1, &mut g4, 4);
        idct_dc_only_n(dc, 1, &mut d4, 4, 4);
        assert_eq!(g4, d4);

        let mut g2 = [0u8; 4];
        let mut d2 = [0u8; 4];
        idct_2x2(&coeffs, &q1, &mut g2, 2);
        idct_dc_only_n(dc, 1, &mut d2, 2, 2);
        assert_eq!(g2, d2);

        let mut g1 = [0u8; 1];
        idct_1x1(dc, 1, &mut g1);
        assert_eq!(g1[0], d4[0]);
    }

    let q_max = [u16::MAX; 64];
    let mut out = [0u8; 64];
    for &val in &[i16::MIN, i16::MAX, -16_384, 16_384] {
        idct_4x4(&[val; 64], &q_max, &mut out, 8);
        idct_2x2(&[val; 64], &q_max, &mut out, 8);
        idct_1x1(val, u16::MAX, &mut out);
        idct_dc_only_n(val, u16::MAX, &mut out, 8, 4);
    }
    let mut alt = [0i16; 64];
    for (i, c) in alt.iter_mut().enumerate() {
        *c = if i % 2 == 0 { i16::MAX } else { i16::MIN };
    }
    idct_4x4(&alt, &q_max, &mut out, 8);
    idct_2x2(&alt, &q_max, &mut out, 8);
}
