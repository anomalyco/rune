use crate::{STOP_FADE_BIAS, f16_bits_to_f32, f32_to_f16_bits, pack_fade, unpack_fade};

const _: () = {
    assert!(f32_to_f16_bits(0.0) == 0x0000);
    assert!(f32_to_f16_bits(-0.0) == 0x8000);
    assert!(f32_to_f16_bits(1.0) == 0x3c00);
    assert!(f32_to_f16_bits(-1.0) == 0xbc00);
    assert!(f32_to_f16_bits(65504.0) == 0x7bff);
    assert!(f32_to_f16_bits(f32::INFINITY) == 0x7c00);
    assert!(f32_to_f16_bits(f32::NEG_INFINITY) == 0xfc00);
    assert!(f16_bits_to_f32(0x0000).to_bits() == 0x0000_0000);
    assert!(f16_bits_to_f32(0x8000).to_bits() == 0x8000_0000);
    assert!(f16_bits_to_f32(0x3c00).to_bits() == 1.0f32.to_bits());
    assert!(f16_bits_to_f32(0x0001).to_bits() == 0x3380_0000);
    assert!(f16_bits_to_f32(0x7bff).to_bits() == 65504.0f32.to_bits());
    assert!(f16_bits_to_f32(0x7c00).to_bits() == f32::INFINITY.to_bits());
    assert!(f16_bits_to_f32(0xfc00).to_bits() == f32::NEG_INFINITY.to_bits());
};

/// Independent exact IEEE-754 binary16 decoder using `f64` arithmetic.
fn f16_exact_value_f64(h: u16) -> f64 {
    let neg = (h & 0x8000) != 0;
    let exp = ((h >> 10) & 0x1f) as i32;
    let mant = (h & 0x03ff) as u32;
    let mag = if exp == 0 {
        if mant == 0 {
            0.0
        } else {
            f64::from(mant) * 2.0f64.powi(-24)
        }
    } else if exp == 31 {
        if mant == 0 { f64::INFINITY } else { f64::NAN }
    } else {
        (1.0 + f64::from(mant) / 1024.0) * 2.0f64.powi(exp - 15)
    };
    if neg { -mag } else { mag }
}

/// Independent exact IEEE-754 binary32 -> binary16 encoder via binary search over the exact
/// sorted finite binary16 table in `f64` (round-to-nearest, ties-to-even).
fn f32_to_f16_oracle(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    if x.is_nan() {
        return sign | 0x7e00 | (((bits & 0x007f_ffff) >> 13) as u16);
    }
    let ax = f64::from(x.abs());
    if ax.is_infinite() || ax >= 65520.0 {
        return sign | 0x7c00;
    }
    // Positive finite binary16 magnitudes `0x0000..=0x7bff` are strictly increasing.
    let mut lo = 0u16;
    let mut hi = 0x7bffu16;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if f16_exact_value_f64(mid) < ax {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    // `lo` is the smallest f16 >= ax; compare distance to `lo - 1` vs `lo`.
    if lo == 0 {
        return sign;
    }
    let upper = f16_exact_value_f64(lo);
    let lower = f16_exact_value_f64(lo - 1);
    let dl = ax - lower;
    let du = upper - ax;
    let chosen = if dl < du {
        lo - 1
    } else if du < dl {
        lo
    } else if ((lo - 1) & 1) == 0 {
        lo - 1
    } else {
        lo
    };
    sign | chosen
}

#[test]
fn f32_to_f16_exact_special_and_boundary_values() {
    let cases: &[(u32, u16, &str)] = &[
        (0x0000_0000, 0x0000, "+0.0"),
        (0x8000_0000, 0x8000, "-0.0"),
        (0x7f80_0000, 0x7c00, "+Inf"),
        (0xff80_0000, 0xfc00, "-Inf"),
        // f32 subnormals and deep underflow preserve sign
        (0x0000_0001, 0x0000, "+min f32 subnormal"),
        (0x8000_0001, 0x8000, "-min f32 subnormal"),
        (0x007f_ffff, 0x0000, "+max f32 subnormal"),
        (0x3280_0000, 0x0000, "2^-26"),
        // Half of min f16 subnormal (2^-25): ties to even zero
        (0x3300_0000, 0x0000, "+2^-25 tie to +0"),
        (0xb300_0000, 0x8000, "-2^-25 tie to -0"),
        (0x3300_0001, 0x0001, "next above +2^-25 -> min subnormal"),
        (0xb300_0001, 0x8001, "next below -2^-25 -> -min subnormal"),
        // Subnormal ties to even
        (0x3380_0000, 0x0001, "2^-24 min subnormal"),
        (0x33c0_0000, 0x0002, "1.5 * 2^-24 odd tie up"),
        (0x3420_0000, 0x0002, "2.5 * 2^-24 even tie down"),
        // Max subnormal -> min normal carry boundary
        (0x387f_c000, 0x03ff, "max subnormal"),
        (0x387f_dfff, 0x03ff, "1 ULP below subnormal->normal tie"),
        (0x387f_e000, 0x0400, "subnormal->normal odd tie carries to min normal"),
        (0xb87f_e000, 0x8400, "negative subnormal->normal carry"),
        (0x3880_0000, 0x0400, "2^-14 min normal"),
        // Normal ties to even and exponent carry
        (0x3f80_0000, 0x3c00, "1.0"),
        (0x3f80_1000, 0x3c00, "1.0 + 2^-11 even tie down"),
        (0x3f80_1001, 0x3c01, "1.0 + 2^-11 + 1 ULP rounds up"),
        (0x3f80_3000, 0x3c02, "1.0 + 3*2^-11 odd tie up"),
        (0x3fff_efff, 0x3fff, "1 ULP below 2.0 tie"),
        (0x3fff_f000, 0x4000, "2.0 - 2^-11 odd tie carries exponent"),
        // Max finite (65504.0) and overflow tie (65520.0 -> Inf)
        (0x477f_e000, 0x7bff, "+65504.0 max finite"),
        (0xc77f_e000, 0xfbff, "-65504.0 min finite"),
        (0x477f_efff, 0x7bff, "65519.996 rounds down to 65504.0"),
        (0x477f_f000, 0x7c00, "+65520.0 odd tie overflows to +Inf"),
        (0xc77f_f000, 0xfc00, "-65520.0 odd tie overflows to -Inf"),
        (0x4780_0000, 0x7c00, "+65536.0 overflows to +Inf"),
        (f32::MAX.to_bits(), 0x7c00, "f32::MAX -> +Inf"),
        (f32::MIN.to_bits(), 0xfc00, "f32::MIN -> -Inf"),
    ];
    for &(in_bits, want, label) in cases {
        let x = f32::from_bits(in_bits);
        assert_eq!(f32_to_f16_bits(x), want, "{label} (f32 0x{in_bits:08x})");
    }

    // Quiet and signaling NaNs (including payloads strictly in dropped low 13 bits).
    for nan_bits in [
        0x7fc0_0000u32, 0xffc0_0000, 0x7fff_ffff, 0xffff_ffff,
        0x7f80_0001, 0xff80_0001, 0x7f80_1fff, 0xff80_1fff,
    ] {
        let got = f32_to_f16_bits(f32::from_bits(nan_bits));
        let want_sign = ((nan_bits >> 16) & 0x8000) as u16;
        assert_eq!(got & 0x8000, want_sign, "NaN sign lost for 0x{nan_bits:08x}: 0x{got:04x}");
        assert_eq!(got & 0x7c00, 0x7c00, "NaN exponent wrong for 0x{nan_bits:08x}: 0x{got:04x}");
        assert_ne!(got & 0x03ff, 0, "NaN collapsed to Inf for 0x{nan_bits:08x}: 0x{got:04x}");
        assert_ne!(got & 0x0200, 0, "NaN not quieted for 0x{nan_bits:08x}: 0x{got:04x}");
    }
}

#[test]
fn f16_roundtrips_and_matches_exact_value_for_all_65536_patterns() {
    for h in 0..=u16::MAX {
        let f = f16_bits_to_f32(h);
        let back = f32_to_f16_bits(f);
        let is_nan = (h & 0x7c00) == 0x7c00 && (h & 0x03ff) != 0;
        if is_nan {
            assert!(f.is_nan(), "f16 NaN 0x{h:04x} produced non-NaN f32");
            assert_eq!(f.to_bits() & 0x8000_0000, u32::from(h & 0x8000) << 16);
            assert_ne!(f.to_bits() & 0x0040_0000, 0, "f16 NaN 0x{h:04x} not quieted in f32");
            assert_eq!(back & 0x7c00, 0x7c00);
            assert_ne!(back & 0x03ff, 0);
            assert_eq!(back & 0x8000, h & 0x8000);
        } else {
            let want = f16_exact_value_f64(h) as f32;
            assert_eq!(
                f.to_bits(),
                want.to_bits(),
                "f16->f32 exact value mismatch for 0x{h:04x}"
            );
            assert_eq!(
                back, h,
                "round-trip mismatch for f16 0x{h:04x} via f32 0x{:08x}",
                f.to_bits()
            );
        }
    }
}

#[test]
fn f32_to_f16_ties_to_even_across_all_adjacent_finite_pairs() {
    // Every midpoint between adjacent finite f16 values is exactly representable in f32.
    for sign in [0x0000u16, 0x8000u16] {
        for mag in 0x0000u16..0x7bffu16 {
            let lo = sign | mag;
            let hi = sign | (mag + 1);
            let f_lo = f16_bits_to_f32(lo);
            let f_hi = f16_bits_to_f32(hi);
            let mid = (0.5 * (f64::from(f_lo) + f64::from(f_hi))) as f32;
            let want_tie = if (mag & 1) == 0 { lo } else { hi };
            assert_eq!(
                f32_to_f16_bits(mid),
                want_tie,
                "midpoint tie mismatch between 0x{lo:04x} and 0x{hi:04x} (mid=0x{:08x})",
                mid.to_bits()
            );
            // 1 f32 ULP closer to zero rounds to `lo`; 1 f32 ULP farther rounds to `hi`.
            let nearer_zero = f32::from_bits(mid.to_bits() - 1);
            let farther = f32::from_bits(mid.to_bits() + 1);
            assert_eq!(f32_to_f16_bits(nearer_zero), lo, "below midpoint for 0x{lo:04x}");
            assert_eq!(f32_to_f16_bits(farther), hi, "above midpoint for 0x{hi:04x}");
        }
    }
}

#[test]
fn f32_to_f16_matches_exact_oracle_across_dense_sweep() {
    // Dense critical mantissa patterns across every (sign, exponent) pair.
    let mut mants = vec![
        0u32, 1, 2, 0x007f_ffff, 0x007f_fffe, 0x007f_f000, 0x007f_efff, 0x007f_e000, 0x007f_dfff,
    ];
    for shift in 13u32..=23 {
        let half = 1i32 << (shift - 1);
        for base in [0u32, 1, 2, 3, 0x01ff, 0x0200, 0x03fe, 0x03ff] {
            let b = ((base << shift) & 0x007f_ffff) as i32;
            for delta in [-1, 0, 1, half - 1, half, half + 1] {
                let m = b + delta;
                if (0..=0x007f_ffff).contains(&m) {
                    mants.push(m as u32);
                }
            }
        }
    }
    mants.sort_unstable();
    mants.dedup();

    let check = |x: f32| {
        let got = f32_to_f16_bits(x);
        let want = f32_to_f16_oracle(x);
        if x.is_nan() {
            assert_eq!(got & 0x7c00, 0x7c00, "expected NaN for 0x{:08x}", x.to_bits());
            assert_ne!(got & 0x03ff, 0, "expected NaN payload for 0x{:08x}", x.to_bits());
            assert_eq!(got & 0x8000, ((x.to_bits() >> 16) & 0x8000) as u16);
        } else {
            assert_eq!(got, want, "f32->f16 mismatch for {x:?} (0x{:08x})", x.to_bits());
        }
    };

    for sign in [0u32, 0x8000_0000] {
        for exp in 0u32..=255 {
            for &mant in &mants {
                check(f32::from_bits(sign | (exp << 23) | mant));
            }
        }
    }
    // Dense fade range [0.0, 1.0] and representative signed scroll-fade widths.
    for i in 0..=4096u32 {
        let t = i as f32 / 4096.0;
        check(t);
        check(-t);
        check(t * 65504.0);
        check(-t * 65504.0);
    }
}

#[test]
fn pack_and_unpack_fade_roundtrip() {
    let clip = [10.0, 20.0, 110.0, 220.0];
    let origin = [6.0, 20.0, 110.0, 223.0];
    let packed = pack_fade([8.0, -16.0, 100_000.0, STOP_FADE_BIAS + 12.0], origin, clip);
    let (widths, offsets) = unpack_fade(packed);
    assert_eq!(widths, [8.0, -16.0, 65504.0, 12.0]);
    assert!((offsets[0] - 0.5).abs() < 0.01);
    assert_eq!(offsets[1], 0.0);
    assert_eq!(offsets[2], 0.0);
    assert!((offsets[3] - 0.25).abs() < 0.01);
    assert_ne!(packed[2] & (0x80 << 24), 0);
}
