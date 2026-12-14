use alloc::format;
use core::num::FpCategory;
use num_traits::{Float, FromPrimitive, NumCast, ToPrimitive};

use super::f16;

#[test]
fn f16_exhaustive_roundtrip_all_65536_bit_patterns() {
    for bits in 0u16..=u16::MAX {
        let h = f16::from_bits(bits);
        let f = h.to_f32();
        let d = h.to_f64();
        let back32 = f16::from_f32(f);
        let back64 = f16::from_f64(d);

        if h.is_nan() {
            assert!(f.is_nan(), "bits {bits:#06x} must convert to f32 NaN");
            assert!(d.is_nan(), "bits {bits:#06x} must convert to f64 NaN");
            assert!(back32.is_nan(), "bits {bits:#06x} must stay NaN via f32");
            assert!(back64.is_nan(), "bits {bits:#06x} must stay NaN via f64");
            // Signaling NaNs are quieted (`| 0x0200`) while preserving sign and payload bits.
            let expected_quiet = bits | 0x0200;
            assert_eq!(
                back32.to_bits(),
                expected_quiet,
                "NaN quieting/payload mismatch via f32 for {bits:#06x}"
            );
            assert_eq!(
                back64.to_bits(),
                expected_quiet,
                "NaN quieting/payload mismatch via f64 for {bits:#06x}"
            );
        } else {
            assert_eq!(
                back32.to_bits(),
                bits,
                "f32 roundtrip mismatch for {bits:#06x}"
            );
            assert_eq!(
                back64.to_bits(),
                bits,
                "f64 roundtrip mismatch for {bits:#06x}"
            );
            assert_eq!(f as f64, d, "to_f32 vs to_f64 mismatch for {bits:#06x}");
        }
    }
}

#[test]
fn f16_nan_quieting_parity() {
    // Signaling NaN 0x7c01 -> quiet NaN in f32/f64/f16 with payload preserved.
    assert_eq!(f16::from_bits(0x7C01).to_f32().to_bits(), 0x7FC0_2000);
    assert_eq!(
        f16::from_bits(0x7C01).to_f64().to_bits(),
        0x7FF8_0400_0000_0000
    );
    assert_eq!(f16::from_bits(0xFC01).to_f32().to_bits(), 0xFFC0_2000);
    assert_eq!(
        f16::from_bits(0xFC01).to_f64().to_bits(),
        0xFFF8_0400_0000_0000
    );
    // f32/f64 signaling NaNs quieten to 0x7E00 | shifted payload.
    assert_eq!(f16::from_f32(f32::from_bits(0x7F80_2000)).to_bits(), 0x7E01);
    assert_eq!(f16::from_f32(f32::from_bits(0x7F80_0001)).to_bits(), 0x7E00);
    assert_eq!(
        f16::from_f64(f64::from_bits(0x7FF0_0400_0000_0000)).to_bits(),
        0x7E01
    );
    assert_eq!(
        f16::from_f64(f64::from_bits(0x7FF0_0000_0000_0001)).to_bits(),
        0x7E00
    );
}

#[test]
fn f16_special_values_and_categories() {
    assert_eq!(f16::ZERO.to_f32().to_bits(), 0x0000_0000);
    assert_eq!(f16::NEG_ZERO.to_f32().to_bits(), 0x8000_0000);
    assert_eq!(f16::ZERO, f16::NEG_ZERO);
    assert_eq!(f16::ONE.to_f32(), 1.0);
    assert_eq!(f16::NEG_ONE.to_f32(), -1.0);
    assert_eq!(f16::MAX.to_f32(), 65504.0);
    assert_eq!(f16::MIN.to_f32(), -65504.0);
    assert_eq!(f16::MIN_POSITIVE.to_f32(), 2.0f32.powi(-14));
    assert_eq!(f16::from_bits(0x0001).to_f32(), 2.0f32.powi(-24));
    assert_eq!(f16::from_bits(0x03FF).to_f32(), 1023.0 * 2.0f32.powi(-24));
    assert!(f16::INFINITY.is_infinite() && f16::INFINITY.is_sign_positive());
    assert!(f16::NEG_INFINITY.is_infinite() && f16::NEG_INFINITY.is_sign_negative());
    assert!(f16::NAN.is_nan() && f16::NAN != f16::NAN);

    assert_eq!(f16::ZERO.classify(), FpCategory::Zero);
    assert_eq!(f16::from_bits(0x0001).classify(), FpCategory::Subnormal);
    assert_eq!(f16::ONE.classify(), FpCategory::Normal);
    assert_eq!(f16::INFINITY.classify(), FpCategory::Infinite);
    assert_eq!(f16::NAN.classify(), FpCategory::Nan);
}

#[test]
fn f16_round_to_nearest_even_and_edge_cases() {
    // Ties to even at 1.0 (mantissa 0 = even, ULP = 2^-10, half-ULP = 2^-11).
    let half_ulp = 2.0f32.powi(-11);
    assert_eq!(f16::from_f32(1.0 + half_ulp).to_bits(), 0x3C00);
    assert_eq!(f16::from_f32(1.0 + half_ulp + 1e-7).to_bits(), 0x3C01);
    let one_plus_ulp = f16::from_bits(0x3C01).to_f32();
    assert_eq!(f16::from_f32(one_plus_ulp + half_ulp).to_bits(), 0x3C02);

    // Overflow boundary: MAX = 65504, halfway to 65536 is 65520 (mantissa 0x3FF odd -> Inf).
    assert_eq!(f16::from_f32(65519.0).to_bits(), f16::MAX.to_bits());
    assert_eq!(f16::from_f32(65520.0).to_bits(), f16::INFINITY.to_bits());
    assert_eq!(
        f16::from_f32(-65520.0).to_bits(),
        f16::NEG_INFINITY.to_bits()
    );
    assert_eq!(f16::from_f64(65519.999999999).to_bits(), f16::MAX.to_bits());
    assert_eq!(f16::from_f64(65520.0).to_bits(), f16::INFINITY.to_bits());

    // NumCast routes directly through f64 without intermediate f32 double-rounding.
    assert_eq!(<f16 as NumCast>::from(65519.999_f64), Some(f16::MAX));
    assert_eq!(<f16 as NumCast>::from(65520.0_f64), Some(f16::INFINITY));

    // Underflow / subnormal boundary: smallest subnormal = 2^-24, halfway = 2^-25.
    let half_min_sub = 2.0f32.powi(-25);
    assert_eq!(f16::from_f32(half_min_sub).to_bits(), 0x0000);
    assert_eq!(f16::from_f32(-half_min_sub).to_bits(), 0x8000);
    assert_eq!(
        f16::from_f32(f32::from_bits(half_min_sub.to_bits() + 1)).to_bits(),
        0x0001
    );
    // Subnormal carry into smallest normal (0x03FF + 0.5 ULP = 1023.5 * 2^-24 -> 0x0400).
    let sub_to_norm_mid = 1023.5 * 2.0f32.powi(-24);
    assert_eq!(f16::from_f32(sub_to_norm_mid).to_bits(), 0x0400);
    assert_eq!(f16::from_f64(1023.5 * 2.0f64.powi(-24)).to_bits(), 0x0400);

    // No double rounding in from_f64: value slightly below midpoint (1.0 + 2^-10 + 2^-11)
    // that rounds up to the exact midpoint in f32 still rounds down to 0x3C01 in f64->f16.
    let f64_mid = 1.0f64 + 2.0f64.powi(-10) + 2.0f64.powi(-11);
    let just_below_mid = f64::from_bits(f64_mid.to_bits() - 1);
    assert_eq!(just_below_mid as f32, f64_mid as f32);
    assert_eq!(f16::from_f64(just_below_mid).to_bits(), 0x3C01);
    assert_eq!(f16::from_f64(f64_mid).to_bits(), 0x3C02);
}

#[test]
fn f16_from_str_exact_decimal_midpoint_rounding() {
    // Midpoint between 1.0 (0x3C00, even) and 1.0 + 2^-10 (0x3C01, odd) is 1.00048828125.
    assert_eq!("1.00048828125".parse::<f16>().unwrap().to_bits(), 0x3C00);
    assert_eq!(
        "1.000488281250000000000".parse::<f16>().unwrap().to_bits(),
        0x3C00
    );
    // Past f64 precision (> 53 bits), sticky trailing non-zero digit breaks tie upward.
    assert_eq!(
        "1.00048828125000001".parse::<f16>().unwrap().to_bits(),
        0x3C01
    );
    assert_eq!(
        "-1.00048828125000001".parse::<f16>().unwrap().to_bits(),
        0xBC01
    );
    assert_eq!(
        "100048828125000001e-17".parse::<f16>().unwrap().to_bits(),
        0x3C01
    );

    // Overflow boundary 65520.0 (midpoint between MAX = 65504 and 65536).
    assert_eq!(
        "65519.999999999999".parse::<f16>().unwrap().to_bits(),
        0x7BFF
    );
    assert_eq!(
        "65519.99999999999999999999"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0x7BFF
    );
    assert_eq!(
        "-65519.99999999999999999999"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0xFBFF
    );
    assert_eq!(
        "65520.0".parse::<f16>().unwrap().to_bits(),
        f16::INFINITY.to_bits()
    );
    assert_eq!(
        "6.552e4".parse::<f16>().unwrap().to_bits(),
        f16::INFINITY.to_bits()
    );

    // Underflow boundary 2^-25 = 2.98023223876953125e-8.
    assert_eq!(
        "2.98023223876953125e-8".parse::<f16>().unwrap().to_bits(),
        0x0000
    );
    assert_eq!(
        "2.98023223876953125000000001e-8"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0x0001
    );
    assert_eq!(
        "-2.98023223876953125000000001e-8"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0x8001
    );

    // Subnormal-to-normal midpoint 1023.5 * 2^-24 = 0.0000610053539276123046875.
    assert_eq!(
        "0.0000610053539276123046875"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0x0400
    );
    assert_eq!(
        "0.0000610053539276123046874999999"
            .parse::<f16>()
            .unwrap()
            .to_bits(),
        0x03FF
    );
}

#[test]
fn f16_formatting_parsing_and_traits() {
    assert_eq!(format!("{}", f16::ONE), "1");
    assert_eq!(format!("{:?}", f16::ONE), "1.0");
    assert_eq!(format!("{:e}", f16::from_f32(16.0)), "1.6e1");
    assert_eq!("1.5".parse::<f16>().unwrap(), f16::from_f32(1.5));
    assert_eq!((f16::from_f32(2.0) + f16::from_f32(3.5)).to_f32(), 5.5);
    assert_eq!((-f16::from_f32(2.5)).to_f32(), -2.5);
    assert_eq!(f16::from_f32(4.0).sqrt(), f16::from_f32(2.0));
    assert_eq!(f16::from_i64(42).unwrap().to_i32().unwrap(), 42);
}
