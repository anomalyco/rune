//! IEEE-754 special-value and reference ULP accuracy tests for `rune-libm`.
//!
//! Reference bit patterns were generated with high-precision `mpmath` (120-450 decimal digits)
//! using exact IEEE-754 round-to-nearest-even conversion.

fn ordered_u64(b: u64) -> u64 {
    if (b & (1_u64 << 63)) != 0 { !b } else { b | (1_u64 << 63) }
}

fn ordered_u32(b: u32) -> u32 {
    if (b & (1_u32 << 31)) != 0 { !b } else { b | (1_u32 << 31) }
}

fn ulp_f64(got: f64, expected: f64) -> u64 {
    if got.is_nan() && expected.is_nan() {
        return 0;
    }
    assert!(!got.is_nan() && !expected.is_nan(), "NaN mismatch: got={got:?} expected={expected:?}");
    if got == 0.0 && expected == 0.0 {
        return 0;
    }
    ordered_u64(got.to_bits()).abs_diff(ordered_u64(expected.to_bits()))
}

fn ulp_f32(got: f32, expected: f32) -> u32 {
    if got.is_nan() && expected.is_nan() {
        return 0;
    }
    assert!(!got.is_nan() && !expected.is_nan(), "NaN mismatch: got={got:?} expected={expected:?}");
    if got == 0.0 && expected == 0.0 {
        return 0;
    }
    ordered_u32(got.to_bits()).abs_diff(ordered_u32(expected.to_bits()))
}

fn assert_bits_f64(label: &str, got: f64, expected: f64) {
    assert_eq!(
        got.to_bits(),
        expected.to_bits(),
        "{label}: got {got:?} ({:#018x}), expected {expected:?} ({:#018x})",
        got.to_bits(),
        expected.to_bits()
    );
}

fn assert_bits_f32(label: &str, got: f32, expected: f32) {
    assert_eq!(
        got.to_bits(),
        expected.to_bits(),
        "{label}: got {got:?} ({:#010x}), expected {expected:?} ({:#010x})",
        got.to_bits(),
        expected.to_bits()
    );
}

fn check_unary(name: &str, f: fn(f64) -> f64, table: &[(u64, u64)], max_ulp: u64) {
    for &(xb, rb) in table {
        let x = f64::from_bits(xb);
        let expected = f64::from_bits(rb);
        let got = f(x);
        let d = ulp_f64(got, expected);
        assert!(
            d <= max_ulp,
            "{name}({x:?} / {xb:#018x}): got={got:?} ({:#018x}) expected={expected:?} ({rb:#018x}) ulp={d} > {max_ulp}",
            got.to_bits()
        );
    }
}

fn check_binary(name: &str, f: fn(f64, f64) -> f64, table: &[(u64, u64, u64)], max_ulp: u64) {
    for &(ab, bb, rb) in table {
        let a = f64::from_bits(ab);
        let b = f64::from_bits(bb);
        let expected = f64::from_bits(rb);
        let got = f(a, b);
        let d = ulp_f64(got, expected);
        assert!(
            d <= max_ulp,
            "{name}({a:?}, {b:?}): got={got:?} ({:#018x}) expected={expected:?} ({rb:#018x}) ulp={d} > {max_ulp}",
            got.to_bits()
        );
    }
}

#[test]
fn special_values_unary() {
    let nan = f64::NAN;
    let inf = f64::INFINITY;
    let ninf = f64::NEG_INFINITY;

    for f in [rune_libm::sin, rune_libm::tan, rune_libm::asin, rune_libm::atan, rune_libm::sinh, rune_libm::tanh, rune_libm::erf, rune_libm::expm1, rune_libm::log1p] {
        assert_bits_f64("odd(+0)", f(0.0), 0.0);
        assert_bits_f64("odd(-0)", f(-0.0), -0.0);
        assert!(f(nan).is_nan());
    }
    assert_bits_f64("cos(+0)", rune_libm::cos(0.0), 1.0);
    assert_bits_f64("cos(-0)", rune_libm::cos(-0.0), 1.0);
    assert!(rune_libm::sin(inf).is_nan() && rune_libm::sin(ninf).is_nan());
    assert!(rune_libm::cos(inf).is_nan() && rune_libm::cos(ninf).is_nan());
    assert!(rune_libm::tan(inf).is_nan() && rune_libm::tan(ninf).is_nan());
    let (sn, cn) = rune_libm::sincos(inf);
    assert!(sn.is_nan() && cn.is_nan());
    let (s0, c0) = rune_libm::sincos(-0.0);
    assert_bits_f64("sincos(-0).0", s0, -0.0);
    assert_bits_f64("sincos(-0).1", c0, 1.0);

    assert_bits_f64("exp(0)", rune_libm::exp(0.0), 1.0);
    assert_bits_f64("exp(-0)", rune_libm::exp(-0.0), 1.0);
    assert_bits_f64("exp(-inf)", rune_libm::exp(ninf), 0.0);
    assert_bits_f64("exp(+inf)", rune_libm::exp(inf), inf);
    assert!(rune_libm::exp(nan).is_nan());

    assert_bits_f64("exp2(0)", rune_libm::exp2(0.0), 1.0);
    assert_bits_f64("exp2(-inf)", rune_libm::exp2(ninf), 0.0);
    assert_bits_f64("exp2(+inf)", rune_libm::exp2(inf), inf);
    assert_bits_f64("exp2(1024)", rune_libm::exp2(1024.0), inf);
    assert_bits_f64("exp2(-1075)", rune_libm::exp2(-1075.0), 0.0);
    assert!(rune_libm::exp2(nan).is_nan());

    assert_bits_f64("expm1(-inf)", rune_libm::expm1(ninf), -1.0);
    assert_bits_f64("expm1(+inf)", rune_libm::expm1(inf), inf);

    for f in [rune_libm::ln, rune_libm::log, rune_libm::log2, rune_libm::log10] {
        assert_bits_f64("log(+0)", f(0.0), ninf);
        assert_bits_f64("log(-0)", f(-0.0), ninf);
        assert_bits_f64("log(1)", f(1.0), 0.0);
        assert_bits_f64("log(+inf)", f(inf), inf);
        assert!(f(-1.0).is_nan() && f(ninf).is_nan() && f(nan).is_nan());
    }
    assert_bits_f64("log1p(-1)", rune_libm::log1p(-1.0), ninf);
    assert_bits_f64("log1p(+inf)", rune_libm::log1p(inf), inf);
    assert!(rune_libm::log1p(-1.5).is_nan() && rune_libm::log1p(ninf).is_nan());

    assert!(rune_libm::asin(1.0001).is_nan() && rune_libm::asin(-1.0001).is_nan());
    assert!(rune_libm::acos(1.0001).is_nan() && rune_libm::acos(-1.0001).is_nan());
    assert_bits_f64("acos(1)", rune_libm::acos(1.0), 0.0);
    assert!(rune_libm::acos(nan).is_nan());

    assert_bits_f64("sqrt(+0)", rune_libm::sqrt(0.0), 0.0);
    assert_bits_f64("sqrt(-0)", rune_libm::sqrt(-0.0), -0.0);
    assert_bits_f64("sqrt(+inf)", rune_libm::sqrt(inf), inf);
    assert!(rune_libm::sqrt(-1.0).is_nan() && rune_libm::sqrt(ninf).is_nan() && rune_libm::sqrt(nan).is_nan());
    assert_bits_f32("sqrtf(-0)", rune_libm::sqrtf(-0.0), -0.0);

    assert_bits_f64("cbrt(-0)", rune_libm::cbrt(-0.0), -0.0);
    assert_bits_f64("cbrt(-inf)", rune_libm::cbrt(ninf), ninf);
    assert_bits_f64("cbrt(+inf)", rune_libm::cbrt(inf), inf);
    assert!(rune_libm::cbrt(nan).is_nan());

    assert_bits_f64("cosh(+0)", rune_libm::cosh(0.0), 1.0);
    assert_bits_f64("cosh(-inf)", rune_libm::cosh(ninf), inf);
    assert_bits_f64("sinh(-inf)", rune_libm::sinh(ninf), ninf);
    assert_bits_f64("tanh(+inf)", rune_libm::tanh(inf), 1.0);
    assert_bits_f64("tanh(-inf)", rune_libm::tanh(ninf), -1.0);
    assert_bits_f64("erf(+inf)", rune_libm::erf(inf), 1.0);
    assert_bits_f64("erf(-inf)", rune_libm::erf(ninf), -1.0);
}

#[test]
fn special_values_binary() {
    let nan = f64::NAN;
    let inf = f64::INFINITY;
    let ninf = f64::NEG_INFINITY;

    // IEEE-754 pow rules
    assert_bits_f64("pow(nan, 0)", rune_libm::pow(nan, 0.0), 1.0);
    assert_bits_f64("pow(nan, -0)", rune_libm::pow(nan, -0.0), 1.0);
    assert_bits_f64("pow(1, nan)", rune_libm::pow(1.0, nan), 1.0);
    assert_bits_f64("pow(1, inf)", rune_libm::pow(1.0, inf), 1.0);
    assert_bits_f64("pow(-1, inf)", rune_libm::pow(-1.0, inf), 1.0);
    assert_bits_f64("pow(-1, -inf)", rune_libm::pow(-1.0, ninf), 1.0);
    assert!(rune_libm::pow(-1.0, nan).is_nan());
    assert_bits_f64("pow(-0, 3)", rune_libm::pow(-0.0, 3.0), -0.0);
    assert_bits_f64("pow(-0, 2)", rune_libm::pow(-0.0, 2.0), 0.0);
    assert_bits_f64("pow(-0, -3)", rune_libm::pow(-0.0, -3.0), ninf);
    assert_bits_f64("pow(-0, -2)", rune_libm::pow(-0.0, -2.0), inf);
    assert_bits_f64("pow(-0, -1.5)", rune_libm::pow(-0.0, -1.5), inf);
    assert_bits_f64("pow(-inf, -3)", rune_libm::pow(ninf, -3.0), -0.0);
    assert_bits_f64("pow(-inf, -2)", rune_libm::pow(ninf, -2.0), 0.0);
    assert_bits_f64("pow(-inf, 3)", rune_libm::pow(ninf, 3.0), ninf);
    assert_bits_f64("pow(-inf, 2)", rune_libm::pow(ninf, 2.0), inf);
    assert!(rune_libm::pow(-2.0, 0.5).is_nan());
    assert_bits_f64("pow(2, inf)", rune_libm::pow(2.0, inf), inf);
    assert_bits_f64("pow(2, -inf)", rune_libm::pow(2.0, ninf), 0.0);
    assert_bits_f64("pow(0.5, inf)", rune_libm::pow(0.5, inf), 0.0);
    assert_bits_f64("pow(0.5, -inf)", rune_libm::pow(0.5, ninf), inf);

    // IEEE-754 hypot rules
    assert_bits_f64("hypot(inf, nan)", rune_libm::hypot(inf, nan), inf);
    assert_bits_f64("hypot(-inf, nan)", rune_libm::hypot(ninf, nan), inf);
    assert_bits_f64("hypot(nan, inf)", rune_libm::hypot(nan, inf), inf);
    assert_bits_f64("hypot(nan, -inf)", rune_libm::hypot(nan, ninf), inf);
    assert_bits_f64("hypot(-0, -0)", rune_libm::hypot(-0.0, -0.0), 0.0);
    assert!(rune_libm::hypot(nan, 1.0).is_nan());

    // IEEE-754 atan2 quadrant zeros and infinities
    let pi = f64::from_bits(0x4009_21fb_5444_2d18);
    let pio2 = f64::from_bits(0x3ff9_21fb_5444_2d18);
    let pio4 = f64::from_bits(0x3fe9_21fb_5444_2d18);
    assert_bits_f64("atan2(+0, +0)", rune_libm::atan2(0.0, 0.0), 0.0);
    assert_bits_f64("atan2(-0, +0)", rune_libm::atan2(-0.0, 0.0), -0.0);
    assert_bits_f64("atan2(+0, -0)", rune_libm::atan2(0.0, -0.0), pi);
    assert_bits_f64("atan2(-0, -0)", rune_libm::atan2(-0.0, -0.0), -pi);
    assert_bits_f64("atan2(1, 0)", rune_libm::atan2(1.0, 0.0), pio2);
    assert_bits_f64("atan2(-1, 0)", rune_libm::atan2(-1.0, 0.0), -pio2);
    assert_bits_f64("atan2(inf, inf)", rune_libm::atan2(inf, inf), pio4);
    assert_bits_f64("atan2(inf, -inf)", rune_libm::atan2(inf, ninf), 3.0 * pio4);
    assert_bits_f64("atan2(-inf, -inf)", rune_libm::atan2(ninf, ninf), -3.0 * pio4);
    assert!(rune_libm::atan2(nan, 1.0).is_nan() && rune_libm::atan2(1.0, nan).is_nan());
}

#[test]
fn rounding_and_scaling_exact() {
    let min_sub = f64::from_bits(1);
    let neg_min_sub = f64::from_bits((1_u64 << 63) | 1);
    let half_minus = f64::from_bits(0x3fdf_ffff_ffff_ffff);
    let two52 = f64::from_bits(0x4330_0000_0000_0000);
    let vals = [
        0.0, -0.0, f64::INFINITY, f64::NEG_INFINITY, min_sub, neg_min_sub,
        0.5, -0.5, 1.5, -1.5, 2.5, -2.5, half_minus, -half_minus, two52, two52 - 0.5,
        -1.999_999_999_999_999_8, 3.25, -3.75, 12345.5,
    ];
    for x in vals {
        assert_bits_f64("floor", rune_libm::floor(x), x.floor());
        assert_bits_f64("ceil", rune_libm::ceil(x), x.ceil());
        assert_bits_f64("trunc", rune_libm::trunc(x), x.trunc());
        assert_bits_f64("round", rune_libm::round(x), x.round());
        assert_bits_f64("rint", rune_libm::rint(x), x.round_ties_even());
        assert_bits_f64("roundeven", rune_libm::roundeven(x), x.round_ties_even());
        assert_bits_f64("fabs", rune_libm::fabs(x), x.abs());
        assert_bits_f64("copysign", rune_libm::copysign(x, -1.0), x.copysign(-1.0));
    }
    let vals32 = [0.0_f32, -0.0, f32::INFINITY, f32::NEG_INFINITY, 0.5, -0.5, 1.5, -1.5, 2.5, -2.5, f32::from_bits(1), f32::from_bits(0x3eff_ffff), f32::from_bits(0x4b00_0000)];
    for x in vals32 {
        assert_bits_f32("floorf", rune_libm::floorf(x), x.floor());
        assert_bits_f32("ceilf", rune_libm::ceilf(x), x.ceil());
        assert_bits_f32("truncf", rune_libm::truncf(x), x.trunc());
        assert_bits_f32("roundf", rune_libm::roundf(x), x.round());
        assert_bits_f32("rintf", rune_libm::rintf(x), x.round_ties_even());
        assert_bits_f32("roundevenf", rune_libm::roundevenf(x), x.round_ties_even());
        assert_bits_f32("fabsf", rune_libm::fabsf(x), x.abs());
        assert_bits_f32("copysignf", rune_libm::copysignf(x, -1.0), x.copysign(-1.0));
    }

    assert_eq!(rune_libm::frexp(0.0).1, 0);
    assert_bits_f64("frexp(-0)", rune_libm::frexp(-0.0).0, -0.0);
    let (m, e) = rune_libm::frexp(min_sub);
    assert_bits_f64("frexp(min_sub)", m, 0.5);
    assert_eq!(e, -1073);
    assert_bits_f64("ldexp(roundtrip)", rune_libm::ldexp(m, e), min_sub);
    assert_bits_f64("ldexp(ovf)", rune_libm::ldexp(1.0, 1024), f64::INFINITY);
    assert_bits_f64("ldexp(unf)", rune_libm::ldexp(-1.0, -1075), -0.0);
    assert_bits_f64("scalbn", rune_libm::scalbn(1.5, 3), 12.0);
    assert_bits_f32("ldexpf(sub)", rune_libm::ldexpf(1.0, -149), f32::from_bits(1));
    assert_bits_f32("scalbnf", rune_libm::scalbnf(1.5, 3), 12.0);
    assert_eq!(rune_libm::frexpf(8.0), (0.5, 4));
}

#[test]
fn fma_exact() {
    let triples: &[(u64, u64, u64, u64)] = &[
    (0x3ff0_0000_0000_0001, 0x3fef_ffff_ffff_fffe, 0xbff0_0000_0000_0000, 0xb970_0000_0000_0000),
    (0x3ff0_0000_0000_0001, 0x3ff0_0000_0000_0001, 0xbff0_0000_0000_0002, 0x3970_0000_0000_0000),
    (0x7fe1_ccf3_85eb_c8a0, 0x4000_0000_0000_0000, 0xffe1_ccf3_85eb_c8a0, 0x7fe1_ccf3_85eb_c8a0),
    (0x7fe1_ccf3_85eb_c8a0, 0xc000_0000_0000_0000, 0x7fe1_ccf3_85eb_c8a0, 0xffe1_ccf3_85eb_c8a0),
    (0x0007_30d6_7819_e8d2, 0x0007_30d6_7819_e8d2, 0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x7fef_ffff_ffff_ffff, 0x4000_0000_0000_0000, 0xffef_ffff_ffff_ffff, 0x7fef_ffff_ffff_ffff),
    (0x0000_0000_0000_0001, 0x3fe0_0000_0000_0000, 0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
    (0x0000_0000_0000_0001, 0x3ff8_0000_0000_0000, 0x0000_0000_0000_0000, 0x0000_0000_0000_0002),
    (0x0000_0000_0000_0001, 0x3ff0_0000_0000_0000, 0x0000_0000_0000_0001, 0x0000_0000_0000_0002),
    (0x0010_0000_0000_0000, 0x3cb0_0000_0000_0000, 0x0000_0000_0000_0001, 0x0000_0000_0000_0002),
    (0x3ff8_0000_0000_0000, 0x4004_0000_0000_0000, 0xc00e_0000_0000_0000, 0x0000_0000_0000_0000),
    (0x3ff4_cccc_cccc_cccd, 0x4005_9999_9999_999a, 0xc00c_147a_e147_ae14, 0x3cc4_51eb_851e_b852),
    ];
    for &(ab, bb, cb, rb) in triples {
        let a = f64::from_bits(ab);
        let b = f64::from_bits(bb);
        let c = f64::from_bits(cb);
        let r = f64::from_bits(rb);
        assert_bits_f64("fma", rune_libm::fma(a, b, c), r);
    }
    assert_bits_f64("fma(-0,0,-0)", rune_libm::fma(-0.0, 0.0, -0.0), -0.0);
    assert_bits_f64("fma(1,-1,1)", rune_libm::fma(1.0, -1.0, 1.0), 0.0);
    assert_bits_f64("fma(max,2,-inf)", rune_libm::fma(f64::MAX, 2.0, f64::NEG_INFINITY), f64::NEG_INFINITY);
    assert_bits_f64("fma(max,-2,inf)", rune_libm::fma(f64::MAX, -2.0, f64::INFINITY), f64::INFINITY);
    assert_bits_f64("fma(max,max,-inf)", rune_libm::fma(f64::MAX, f64::MAX, f64::NEG_INFINITY), f64::NEG_INFINITY);
    assert_bits_f64("fma(inf,1,inf)", rune_libm::fma(f64::INFINITY, 1.0, f64::INFINITY), f64::INFINITY);
    assert!(rune_libm::fma(f64::INFINITY, 0.0, 1.0).is_nan());
    assert!(rune_libm::fma(0.0, f64::INFINITY, f64::INFINITY).is_nan());
    assert!(rune_libm::fma(f64::INFINITY, 0.0, f64::NEG_INFINITY).is_nan());
    assert!(rune_libm::fma(f64::INFINITY, 1.0, f64::NEG_INFINITY).is_nan());
    assert!(rune_libm::fma(1.0, f64::INFINITY, f64::NEG_INFINITY).is_nan());
    assert!(rune_libm::fma(f64::MAX, 2.0, f64::NAN).is_nan());

    assert_bits_f32("fmaf(dr-trap)", rune_libm::fmaf(f32::from_bits(0x3f80_0001), f32::from_bits(0x3fc0_0000), f32::from_bits(0xa180_0000)), f32::from_bits(0x3fc0_0001));
    assert_bits_f32("fmaf(-0,0,-0)", rune_libm::fmaf(-0.0, 0.0, -0.0), -0.0);
    assert_bits_f32("fmaf(ovf-cancel)", rune_libm::fmaf(f32::MAX, 2.0, -f32::MAX), f32::MAX);
    assert_bits_f32("fmaf(max,2,-inf)", rune_libm::fmaf(f32::MAX, 2.0, f32::NEG_INFINITY), f32::NEG_INFINITY);
    assert_bits_f32("fmaf(max,max,-inf)", rune_libm::fmaf(f32::MAX, f32::MAX, f32::NEG_INFINITY), f32::NEG_INFINITY);
    assert!(rune_libm::fmaf(0.0, f32::INFINITY, f32::INFINITY).is_nan());
    assert!(rune_libm::fmaf(f32::INFINITY, 0.0, f32::NEG_INFINITY).is_nan());
    assert!(rune_libm::fmaf(f32::INFINITY, 1.0, f32::NEG_INFINITY).is_nan());
    assert!(rune_libm::fmaf(1.0, f32::INFINITY, f32::NEG_INFINITY).is_nan());
}

#[test]
fn transcendentals_ulp() {
    check_unary("sin", rune_libm::sin, &[
    (0x3d71_9799_812d_ea11, 0x3d71_9799_812d_ea11),
    (0x3e45_798e_e230_8c3a, 0x3e45_798e_e230_8c3a),
    (0x3fd0_0000_0000_0000, 0x3fcf_aaee_d4f3_1577),
    (0x3fe0_0000_0000_0000, 0x3fde_aee8_744b_05f0),
    (0x3fe9_21fb_5444_2d18, 0x3fe6_a09e_667f_3bcc),
    (0x3ff0_0000_0000_0000, 0x3fea_ed54_8f09_0cee),
    (0x3ff9_21fb_5444_2d18, 0x3ff0_0000_0000_0000),
    (0x4004_0000_0000_0000, 0x3fe3_26af_0dcf_cab1),
    (0x4009_21fb_5444_2d18, 0x3ca1_a626_3314_5c07),
    (0x4012_d97c_7f33_21d2, 0xbff0_0000_0000_0000),
    (0x4019_21fb_5444_2d18, 0xbcb1_a626_3314_5c07),
    (0xbff3_c0ca_428c_59fb, 0xbfee_354b_7e89_cc4b),
    (0xc059_0000_0000_0000, 0x3fe0_3425_b78c_4db8),
    (0x412e_8480_0000_0000, 0xbfd6_664b_2568_d867),
    (0x4139_21fc_0000_0000, 0x3fe3_e479_a618_36eb),
    (0x426d_1a94_a200_0000, 0xbfe3_8f44_7798_4352),
    (0x54b2_49ad_2594_c37d, 0xbfd8_5c5e_5b92_9359),
    (0x7e37_e43c_8800_759c, 0xbfea_2c16_b010_e385),
    (0x7506_ac5b_262c_a1ff, 0x3ff0_0000_0000_0000),
    (0xf506_ac5b_262c_a1ff, 0xbff0_0000_0000_0000),
    (0x7fef_ffff_ffff_ffff, 0x3f74_52fc_98b3_4e97),
    (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
    ], 1);
    check_unary("cos", rune_libm::cos, &[
    (0x3d71_9799_812d_ea11, 0x3ff0_0000_0000_0000),
    (0x3e45_798e_e230_8c3a, 0x3ff0_0000_0000_0000),
    (0x3fd0_0000_0000_0000, 0x3fef_0154_9f7d_eea1),
    (0x3fe0_0000_0000_0000, 0x3fec_1528_065b_7d50),
    (0x3fe9_21fb_5444_2d18, 0x3fe6_a09e_667f_3bcd),
    (0x3ff0_0000_0000_0000, 0x3fe1_4a28_0fb5_068c),
    (0x3ff9_21fb_5444_2d18, 0x3c91_a626_3314_5c07),
    (0x4004_0000_0000_0000, 0xbfe9_a2f7_ef85_8b7d),
    (0x4009_21fb_5444_2d18, 0xbff0_0000_0000_0000),
    (0x4012_d97c_7f33_21d2, 0xbcaa_7939_4c9e_8a0a),
    (0x4019_21fb_5444_2d18, 0x3ff0_0000_0000_0000),
    (0xbff3_c0ca_428c_59fb, 0x3fd5_1d8e_d12b_6275),
    (0xc059_0000_0000_0000, 0x3feb_981d_bf66_5fdf),
    (0x412e_8480_0000_0000, 0x3fed_f9df_9906_d32c),
    (0x4139_21fc_0000_0000, 0x3fe9_10d1_8d26_c0d4),
    (0x426d_1a94_a200_0000, 0x3fe9_5387_31df_f223),
    (0x54b2_49ad_2594_c37d, 0x3fed_9757_4968_41f5),
    (0x7e37_e43c_8800_759c, 0xbfe2_6990_22ad_c4c1),
    (0x7506_ac5b_262c_a1ff, 0xbc21_4ae7_2e6b_a22f),
    (0xf506_ac5b_262c_a1ff, 0xbc21_4ae7_2e6b_a22f),
    (0x7fef_ffff_ffff_ffff, 0xbfef_ffe6_2ecf_ab75),
    (0x0000_0000_0000_0001, 0x3ff0_0000_0000_0000),
    ], 1);
    check_unary("tan", rune_libm::tan, &[
    (0x3d71_9799_812d_ea11, 0x3d71_9799_812d_ea11),
    (0x3e45_798e_e230_8c3a, 0x3e45_798e_e230_8c3a),
    (0x3fd0_0000_0000_0000, 0x3fd0_5785_a43c_4c56),
    (0x3fe0_0000_0000_0000, 0x3fe1_7b4f_5bf3_474a),
    (0x3fe9_21fb_5444_2d18, 0x3fef_ffff_ffff_ffff),
    (0x3ff0_0000_0000_0000, 0x3ff8_eb24_5cbe_e3a6),
    (0x3ff9_21fb_5444_2d18, 0x434d_0296_7c31_cdb5),
    (0x4004_0000_0000_0000, 0xbfe7_e79b_4e00_bb15),
    (0x4009_21fb_5444_2d18, 0xbca1_a626_3314_5c07),
    (0x4012_d97c_7f33_21d2, 0x4333_570e_fd76_8923),
    (0x4019_21fb_5444_2d18, 0xbcb1_a626_3314_5c07),
    (0xbff3_c0ca_428c_59fb, 0xc006_e3d0_f5db_3ba8),
    (0xc059_0000_0000_0000, 0x3fe2_ca74_d62b_5d38),
    (0x412e_8480_0000_0000, 0xbfd7_e976_8ab7_34c0),
    (0x4139_21fc_0000_0000, 0x3fe9_6548_94d5_652a),
    (0x426d_1a94_a200_0000, 0xbfe8_b6bb_0174_398f),
    (0x54b2_49ad_2594_c37d, 0xbfda_5807_d6f7_6f7d),
    (0x7e37_e43c_8800_759c, 0x3ff6_be41_1f37_ac77),
    (0x7506_ac5b_262c_a1ff, 0xc3bd_9ba9_a797_5636),
    (0xf506_ac5b_262c_a1ff, 0x43bd_9ba9_a797_5636),
    (0x7fef_ffff_ffff_ffff, 0xbf74_530c_fe72_9484),
    (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
    ], 1);
    check_unary("exp", rune_libm::exp, &[
    (0xc087_4910_d52d_3052, 0x0000_0000_0000_0000),
    (0xc087_4800_0000_0000, 0x0000_0000_0000_0001),
    (0xc086_2800_0000_0000, 0x0008_bfe5_5de0_2338),
    (0xc086_245f_a428_eaea, 0x000d_c477_e33f_ec39),
    (0xc086_232b_dd7a_bcd2, 0x0010_0000_0000_007c),
    (0xc059_0000_0000_0000, 0x36ea_8c1f_14e2_af5d),
    (0xbff0_0000_0000_0000, 0x3fd7_8b56_362c_ef38),
    (0xbfd6_2e42_fefa_39ef, 0x3fe6_a09e_667f_3bcd),
    (0xbd71_9799_812d_ea11, 0x3fef_ffff_ffff_dcd1),
    (0xbe4b_befc_ba83_d431, 0x3fef_ffff_f910_40d2),
    (0x3d71_9799_812d_ea11, 0x3ff0_0000_0000_1198),
    (0x3fe0_0000_0000_0000, 0x3ffa_6129_8e1e_069c),
    (0x3ff0_0000_0000_0000, 0x4005_bf0a_8b14_5769),
    (0x4036_89a7_8781_2fe0, 0x41f6_dd58_dca1_2d61),
    (0x4059_0000_0000_0000, 0x48f3_494a_9b17_1bf5),
    (0x4086_2e42_fefa_39ee, 0x7fef_ffff_ffff_fb2a),
    ], 1);
    check_unary("expm1", rune_libm::expm1, &[
    (0xc049_0000_0000_0000, 0xbff0_0000_0000_0000),
    (0xc042_8000_0000_0000, 0xbfef_ffff_ffff_ffff),
    (0xbff0_0000_0000_0000, 0xbfe4_3a54_e4e9_8864),
    (0xbfd3_3333_3333_3333, 0xbfd0_966f_2c79_07f6),
    (0xbeb0_c6f7_a0b5_ed8d, 0xbeb0_c6f7_13f9_2497),
    (0xbcd2_03af_9ee7_5616, 0xbcd2_03af_9ee7_5613),
    (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
    (0x3cd2_03af_9ee7_5616, 0x3cd2_03af_9ee7_5619),
    (0x3eb8_ed94_d353_e648, 0x3eb8_ed96_0a08_22a1),
    (0x3fd3_3333_3333_3333, 0x3fd6_6416_3230_6a56),
    (0x3ff0_0000_0000_0000, 0x3ffb_7e15_1628_aed3),
    (0x4024_0000_0000_0000, 0x40d5_825d_cf95_0560),
    (0x4086_2800_0000_0000, 0x7fdd_422d_2be5_dc9b),
    ], 1);
    check_unary("exp2", rune_libm::exp2, &[
    (0xc090_ca00_0000_0000, 0x0000_0000_0000_0001),
    (0xc090_c800_0000_0000, 0x0000_0000_0000_0001),
    (0xc08f_f196_e7a0_03db, 0x000d_f107_7f0b_1a99),
    (0xc08f_f000_0000_0000, 0x0010_0000_0000_0000),
    (0xc080_e8d4_b7fb_4c33, 0x1e1d_c6f2_e010_ad1b),
    (0xbfe0_0000_0000_0000, 0x3fe6_a09e_667f_3bcd),
    (0x0000_0000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x3fd0_0000_0000_0000, 0x3ff3_06fe_0a31_b715),
    (0x3fe0_0000_0000_0000, 0x3ff6_a09e_667f_3bcd),
    (0x3ff0_0000_0000_0000, 0x4000_0000_0000_0000),
    (0x4024_0000_0000_0000, 0x4090_0000_0000_0000),
    (0x408f_f800_0000_0000, 0x7fe0_0000_0000_0000),
    (0x408f_ffff_ffff_ffff, 0x7fef_ffff_ffff_fd3a),
    ], 1);
    check_unary("ln", rune_libm::ln, &[
    (0x0000_0000_0000_0001, 0xc087_4385_446d_71c3),
    (0x000f_ffff_ffff_ffff, 0xc086_232b_dd7a_bcd2),
    (0x0010_0000_0000_0000, 0xc086_232b_dd7a_bcd2),
    (0x2b2b_ff2e_e48e_0530, 0xc06c_c845_b54b_54f2),
    (0x3fe0_0000_0000_0000, 0xbfe6_2e42_fefa_39ef),
    (0x3fe6_a09e_667f_3bcc, 0xbfd6_2e42_fefa_39f1),
    (0x3fef_ffff_ffff_ffff, 0xbca0_0000_0000_0000),
    (0x3ff0_0000_0000_0000, 0x0000_0000_0000_0000),
    (0x3ff0_0000_0000_0001, 0x3caf_ffff_ffff_ffff),
    (0x3ff6_a09e_667f_3bcd, 0x3fd6_2e42_fefa_39f0),
    (0x4000_0000_0000_0000, 0x3fe6_2e42_fefa_39ef),
    (0x4005_bf0a_8b14_5769, 0x3ff0_0000_0000_0000),
    (0x4024_0000_0000_0000, 0x4002_6bb1_bbb5_5516),
    (0x408f_4000_0000_0000, 0x401b_a18a_998f_ffa0),
    (0x4480_f0cf_064d_d592, 0x4049_5414_6219_54fe),
    (0x7fef_ffff_ffff_ffff, 0x4086_2e42_fefa_39ef),
    ], 1);
    check_unary("log2", rune_libm::log2, &[
    (0x0000_0000_0000_0001, 0xc090_c800_0000_0000),
    (0x000f_ffff_ffff_ffff, 0xc08f_f000_0000_0000),
    (0x0010_0000_0000_0000, 0xc08f_f000_0000_0000),
    (0x2b2b_ff2e_e48e_0530, 0xc074_c315_bf67_07b1),
    (0x3fe0_0000_0000_0000, 0xbff0_0000_0000_0000),
    (0x3fe6_a09e_667f_3bcc, 0xbfe0_0000_0000_0001),
    (0x3fef_ffff_ffff_ffff, 0xbca7_1547_652b_82fe),
    (0x3ff0_0000_0000_0000, 0x0000_0000_0000_0000),
    (0x3ff0_0000_0000_0001, 0x3cb7_1547_652b_82fd),
    (0x3ff6_a09e_667f_3bcd, 0x3fe0_0000_0000_0001),
    (0x4000_0000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x4005_bf0a_8b14_5769, 0x3ff7_1547_652b_82fe),
    (0x4024_0000_0000_0000, 0x400a_934f_0979_a371),
    (0x408f_4000_0000_0000, 0x4023_ee7b_471b_3a95),
    (0x4480_f0cf_064d_d592, 0x4052_4546_5683_a05e),
    (0x7fef_ffff_ffff_ffff, 0x4090_0000_0000_0000),
    ], 1);
    check_unary("log10", rune_libm::log10, &[
    (0x0000_0000_0000_0001, 0xc074_34e6_420f_4374),
    (0x000f_ffff_ffff_ffff, 0xc073_3a71_46f7_2a42),
    (0x0010_0000_0000_0000, 0xc073_3a71_46f7_2a42),
    (0x2b2b_ff2e_e48e_0530, 0xc059_0000_0000_0000),
    (0x3fe0_0000_0000_0000, 0xbfd3_4413_509f_79ff),
    (0x3fe6_a09e_667f_3bcc, 0xbfc3_4413_509f_7a00),
    (0x3fef_ffff_ffff_ffff, 0xbc8b_cb7b_1526_e50f),
    (0x3ff0_0000_0000_0000, 0x0000_0000_0000_0000),
    (0x3ff0_0000_0000_0001, 0x3c9b_cb7b_1526_e50d),
    (0x3ff6_a09e_667f_3bcd, 0x3fc3_4413_509f_7a00),
    (0x4000_0000_0000_0000, 0x3fd3_4413_509f_79ff),
    (0x4005_bf0a_8b14_5769, 0x3fdb_cb7b_1526_e50e),
    (0x4024_0000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x408f_4000_0000_0000, 0x4008_0000_0000_0000),
    (0x4480_f0cf_064d_d592, 0x4036_0000_0000_0000),
    (0x7fef_ffff_ffff_ffff, 0x4073_4413_509f_79ff),
    ], 1);
    check_unary("log1p", rune_libm::log1p, &[
    (0xbfef_ffff_ffff_ffff, 0xc042_5e4f_7b27_37fa),
    (0xbfe0_0000_0000_0000, 0xbfe6_2e42_fefa_39ef),
    (0xbfd2_bec3_3301_8867, 0xbfd6_2e42_fefa_39ef),
    (0xbd71_9799_812d_ea11, 0xbd71_9799_812d_f3bd),
    (0x3d71_9799_812d_ea11, 0x3d71_9799_812d_e065),
    (0x3fda_8279_99fc_ef32, 0x3fd6_2e42_fefa_39ef),
    (0x3ff0_0000_0000_0000, 0x3fe6_2e42_fefa_39ef),
    (0x4059_0000_0000_0000, 0x4012_75e2_271b_ba31),
    (0x4341_c379_37e0_8000, 0x4042_6bb1_bbb5_5516),
    (0x7e37_e43c_8800_759c, 0x4085_9634_47f8_7fb5),
    ], 1);
    check_unary("atan", rune_libm::atan, &[
    (0xc341_c379_37e0_8000, 0xbff9_21fb_5444_2d18),
    (0xc024_0000_0000_0000, 0xbff7_89bd_2c16_0054),
    (0xc018_0000_0000_0000, 0xbff6_7d88_63bc_99bd),
    (0xc008_0000_0000_0000, 0xbff3_fc17_6b7a_8560),
    (0xbff0_0000_0000_0000, 0xbfe9_21fb_5444_2d18),
    (0xbfe0_0000_0000_0000, 0xbfdd_ac67_0561_bb4f),
    (0xbfc0_0000_0000_0000, 0xbfbf_d5ba_9aac_2f6e),
    (0xbddb_7cdf_d9d7_bdbb, 0xbddb_7cdf_d9d7_bdbb),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ddb_7cdf_d9d7_bdbb),
    (0x3fc0_0000_0000_0000, 0x3fbf_d5ba_9aac_2f6e),
    (0x3fd8_0000_0000_0000, 0x3fd6_f619_41e4_def1),
    (0x3fe4_0000_0000_0000, 0x3fe1_e00b_abde_feb4),
    (0x3fec_0000_0000_0000, 0x3fe7_00a7_c578_4634),
    (0x3ff0_0000_0000_0000, 0x3fe9_21fb_5444_2d18),
    (0x3ff4_0000_0000_0000, 0x3fec_ac7c_5784_6f9e),
    (0x3ffc_0000_0000_0000, 0x3ff0_d38f_2c5b_a09f),
    (0x4004_0000_0000_0000, 0x3ff3_0b6d_796a_4da8),
    (0x4010_0000_0000_0000, 0x3ff5_368c_951e_9cfd),
    (0x4020_0000_0000_0000, 0x3ff7_249f_aa99_6a21),
    (0x4341_c379_37e0_8000, 0x3ff9_21fb_5444_2d18),
    ], 1);
    check_unary("asin", rune_libm::asin, &[
    (0xbff0_0000_0000_0000, 0xbff9_21fb_5444_2d18),
    (0xbfef_ffff_ffff_ffff, 0xbff9_21fb_5044_2d18),
    (0xbfec_cccc_cccc_cccd, 0xbff1_ea93_705f_a172),
    (0xbfe6_a09e_667f_3bcd, 0xbfe9_21fb_5444_2d19),
    (0xbfe0_0000_0000_0000, 0xbfe0_c152_382d_7366),
    (0xbc8f_7ec5_96b8_b50c, 0xbc8f_7ec5_96b8_b50c),
    (0xbddb_7cdf_d9d7_bdbb, 0xbddb_7cdf_d9d7_bdbb),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ddb_7cdf_d9d7_bdbb),
    (0x3c8f_7ec5_96b8_b50c, 0x3c8f_7ec5_96b8_b50c),
    (0x3fe0_0000_0000_0000, 0x3fe0_c152_382d_7366),
    (0x3fe6_a09e_667f_3bcd, 0x3fe9_21fb_5444_2d19),
    (0x3fec_cccc_cccc_cccd, 0x3ff1_ea93_705f_a172),
    (0x3fef_ffff_ffff_ffff, 0x3ff9_21fb_5044_2d18),
    (0x3ff0_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
    ], 1);
    check_unary("acos", rune_libm::acos, &[
    (0xbff0_0000_0000_0000, 0x4009_21fb_5444_2d18),
    (0xbfef_ffff_ffff_ffff, 0x4009_21fb_5244_2d18),
    (0xbfec_cccc_cccc_cccd, 0x4005_8647_6251_e745),
    (0xbfe6_a09e_667f_3bcd, 0x4002_d97c_7f33_21d2),
    (0xbfe0_0000_0000_0000, 0x4000_c152_382d_7366),
    (0xbc8f_7ec5_96b8_b50c, 0x3ff9_21fb_5444_2d19),
    (0xbddb_7cdf_d9d7_bdbb, 0x3ff9_21fb_544b_0c50),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ff9_21fb_543d_4de0),
    (0x3c8f_7ec5_96b8_b50c, 0x3ff9_21fb_5444_2d18),
    (0x3fe0_0000_0000_0000, 0x3ff0_c152_382d_7366),
    (0x3fe6_a09e_667f_3bcd, 0x3fe9_21fb_5444_2d18),
    (0x3fec_cccc_cccc_cccd, 0x3fdc_dd9f_8f92_2e98),
    (0x3fef_ffff_ffff_ffff, 0x3e50_0000_0000_0000),
    (0x3ff0_0000_0000_0000, 0x0000_0000_0000_0000),
    ], 1);
    check_unary("cbrt", rune_libm::cbrt, &[
    (0xffef_ffff_ffff_ffff, 0xd544_28a2_f98d_728b),
    (0xc08f_4000_0000_0000, 0xc024_0000_0000_0000),
    (0xc050_0000_0000_0000, 0xc010_0000_0000_0000),
    (0xc000_0000_0000_0000, 0xbff4_28a2_f98d_728b),
    (0x8000_0000_0000_0001, 0xa990_0000_0000_0000),
    (0x0000_0000_0000_0001, 0x2990_0000_0000_0000),
    (0x3fc0_0000_0000_0000, 0x3fe0_0000_0000_0000),
    (0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x4000_0000_0000_0000, 0x3ff4_28a2_f98d_728b),
    (0x4020_0000_0000_0000, 0x4000_0000_0000_0000),
    (0x403b_0000_0000_0000, 0x4008_0000_0000_0000),
    (0x408f_4000_0000_0000, 0x4024_0000_0000_0000),
    (0x7fef_ffff_ffff_ffff, 0x5544_28a2_f98d_728b),
    ], 1);
    check_unary("sinh", rune_libm::sinh, &[
    (0xc086_33ce_8fb9_f87d, 0xffef_ffff_ffff_fd3b),
    (0xc086_2e3d_70a3_d70a, 0xffdf_e9ce_5c4c_52b4),
    (0xc03c_0000_0000_0000, 0xc265_0bba_3796_379a),
    (0xc03b_e666_6666_6666, 0xc263_0b04_71a9_dc37),
    (0xbff0_0000_0000_0000, 0xbff2_cd9f_c44e_b982),
    (0xbddb_7cdf_d9d7_bdbb, 0xbddb_7cdf_d9d7_bdbb),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ddb_7cdf_d9d7_bdbb),
    (0x3fe0_0000_0000_0000, 0x3fe0_acd0_0fe6_3b97),
    (0x3ff0_0000_0000_0000, 0x3ff2_cd9f_c44e_b982),
    (0x4024_0000_0000_0000, 0x40c5_829d_ced6_9992),
    (0x403b_e666_6666_6666, 0x4263_0b04_71a9_dc37),
    (0x403c_0000_0000_0000, 0x4265_0bba_3796_379a),
    (0x4086_2e3d_70a3_d70a, 0x7fdf_e9ce_5c4c_52b4),
    (0x4086_33ce_8fb9_f87d, 0x7fef_ffff_ffff_fd3b),
    ], 1);
    check_unary("cosh", rune_libm::cosh, &[
    (0xc086_33ce_8fb9_f87d, 0x7fef_ffff_ffff_fd3b),
    (0xc086_2e3d_70a3_d70a, 0x7fdf_e9ce_5c4c_52b4),
    (0xc03c_0000_0000_0000, 0x4265_0bba_3796_379a),
    (0xc03b_e666_6666_6666, 0x4263_0b04_71a9_dc37),
    (0xbff0_0000_0000_0000, 0x3ff8_b075_51d9_f550),
    (0xbddb_7cdf_d9d7_bdbb, 0x3ff0_0000_0000_0000),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ff0_0000_0000_0000),
    (0x3fe0_0000_0000_0000, 0x3ff2_0ac1_862a_e8d0),
    (0x3ff0_0000_0000_0000, 0x3ff8_b075_51d9_f550),
    (0x4024_0000_0000_0000, 0x40c5_829d_d053_712d),
    (0x403b_e666_6666_6666, 0x4263_0b04_71a9_dc37),
    (0x403c_0000_0000_0000, 0x4265_0bba_3796_379a),
    (0x4086_2e3d_70a3_d70a, 0x7fdf_e9ce_5c4c_52b4),
    (0x4086_33ce_8fb9_f87d, 0x7fef_ffff_ffff_fd3b),
    ], 1);
    check_unary("tanh", rune_libm::tanh, &[
    (0xc034_0000_0000_0000, 0xbff0_0000_0000_0000),
    (0xc033_8000_0000_0000, 0xbff0_0000_0000_0000),
    (0xc024_0000_0000_0000, 0xbfef_ffff_fdc9_6f35),
    (0xbff0_0000_0000_0000, 0xbfe8_5efa_b514_f394),
    (0xbddb_7cdf_d9d7_bdbb, 0xbddb_7cdf_d9d7_bdbb),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ddb_7cdf_d9d7_bdbb),
    (0x3fe0_0000_0000_0000, 0x3fdd_9353_d756_8af3),
    (0x3ff0_0000_0000_0000, 0x3fe8_5efa_b514_f394),
    (0x4014_0000_0000_0000, 0x3fef_ff41_9668_df11),
    (0x4033_0000_0000_0000, 0x3fef_ffff_ffff_ffff),
    (0x4033_8000_0000_0000, 0x3ff0_0000_0000_0000),
    (0x4034_0000_0000_0000, 0x3ff0_0000_0000_0000),
    ], 1);
    check_unary("erf", rune_libm::erf, &[
    (0xc018_0000_0000_0000, 0xbff0_0000_0000_0000),
    (0xc017_9999_9999_999a, 0xbfef_ffff_ffff_ffff),
    (0xc00c_0000_0000_0000, 0xbfef_fffe_710d_565e),
    (0xc000_0000_0000_0000, 0xbfef_d9ae_1427_95e3),
    (0xbff0_0000_0000_0000, 0xbfea_f767_a741_088b),
    (0xbfe0_0000_0000_0000, 0xbfe0_a7ef_5c18_edd2),
    (0xbddb_7cdf_d9d7_bdbb, 0xbddf_0443_32d6_8161),
    (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
    (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
    (0x0010_0000_0000_0000, 0x0012_0dd7_5042_9b6d),
    (0x2b2b_ff2e_e48e_0530, 0x2b2f_974c_d8b0_0f7e),
    (0x3ddb_7cdf_d9d7_bdbb, 0x3ddf_0443_32d6_8161),
    (0x3fd0_0000_0000_0000, 0x3fd1_af54_e232_d609),
    (0x3fdf_ffff_ffff_ffff, 0x3fe0_a7ef_5c18_edd2),
    (0x3fe0_0000_0000_0000, 0x3fe0_a7ef_5c18_edd2),
    (0x3fe8_0000_0000_0000, 0x3fe6_c1c9_759d_0e5f),
    (0x3fef_ffff_ffff_ffff, 0x3fea_f767_a741_088a),
    (0x3ff0_0000_0000_0000, 0x3fea_f767_a741_088b),
    (0x3ff4_0000_0000_0000, 0x3fed_8865_d98a_be01),
    (0x3ff8_0000_0000_0000, 0x3fee_ea55_5713_7ae0),
    (0x3ffc_0000_0000_0000, 0x3fef_92d0_77f8_d56d),
    (0x3ffe_9e2b_72c9_3d90, 0x3fef_c841_d312_5962),
    (0x4000_0000_0000_0000, 0x3fef_d9ae_1427_95e3),
    (0x4004_0000_0000_0000, 0x3fef_fcaa_8f4c_9bea),
    (0x4008_0000_0000_0000, 0x3fef_ffd1_ac41_35f9),
    (0x400c_0000_0000_0000, 0x3fef_fffe_710d_565e),
    (0x4010_0000_0000_0000, 0x3fef_ffff_f7b9_1176),
    (0x4014_0000_0000_0000, 0x3fef_ffff_ffff_c9e8),
    (0x4017_3333_3333_3333, 0x3fef_ffff_ffff_fffe),
    (0x4017_cccc_cccc_cccd, 0x3ff0_0000_0000_0000),
    (0x4018_0000_0000_0000, 0x3ff0_0000_0000_0000),
    ], 1);
    check_binary("pow", rune_libm::pow, &[
    (0x4000_0000_0000_0000, 0x4024_0000_0000_0000, 0x4090_0000_0000_0000),
    (0x4000_0000_0000_0000, 0xc090_c800_0000_0000, 0x0000_0000_0000_0001),
    (0x4000_0000_0000_0000, 0x408f_f800_0000_0000, 0x7fe0_0000_0000_0000),
    (0x4008_0000_0000_0000, 0x4034_0000_0000_0000, 0x41e9_fa83_7220_0000),
    (0x4024_0000_0000_0000, 0x4036_0000_0000_0000, 0x4480_f0cf_064d_d592),
    (0x3fe0_0000_0000_0000, 0x4090_c800_0000_0000, 0x0000_0000_0000_0001),
    (0x3fda_aaaa_aaaa_aaab, 0x4003_3333_3333_3333, 0x3fbf_5048_0587_37b2),
    (0x3fe0_0000_0000_0000, 0x3fda_aaaa_aaaa_aaab, 0x3fe7_f910_d768_cfb0),
    (0x3ff0_0000_0000_0001, 0x4341_c379_37e0_8000, 0x4022_6c41_b1a6_1c92),
    (0x3fef_ffff_ffff_ffff, 0xc341_c379_37e0_8000, 0x4008_47c0_89d2_b399),
    (0x3ff0_0000_0000_0001, 0x432f_f973_cafa_8000, 0x4005_ba97_e5c5_ee1c),
    (0x0000_0000_0000_0001, 0x3fe0_0000_0000_0000, 0x1e60_0000_0000_0000),
    (0xc008_0000_0000_0000, 0x4008_0000_0000_0000, 0xc03b_0000_0000_0000),
    (0xc008_0000_0000_0000, 0x4010_0000_0000_0000, 0x4054_4000_0000_0000),
    (0xc000_0000_0000_0000, 0xc008_0000_0000_0000, 0xbfc0_0000_0000_0000),
    (0x405e_dd2f_1a9f_be77, 0x3fe9_3f7c_ed91_6873, 0x4046_5839_8ca9_d814),
    (0x3f54_26fe_718a_86d7, 0xc046_cccc_cccc_cccd, 0x5b7c_43d6_44ae_f709),
    ], 1);
    check_binary("atan2", rune_libm::atan2, &[
    (0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000, 0x3fe9_21fb_5444_2d18),
    (0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0x4002_d97c_7f33_21d2),
    (0xbff0_0000_0000_0000, 0x3ff0_0000_0000_0000, 0xbfe9_21fb_5444_2d18),
    (0xbff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0xc002_d97c_7f33_21d2),
    (0x4008_0000_0000_0000, 0x4010_0000_0000_0000, 0x3fe4_978f_a326_9ee1),
    (0xc010_0000_0000_0000, 0x4008_0000_0000_0000, 0xbfed_ac67_0561_bb4f),
    (0x0000_0000_0000_07e8, 0x0000_0000_0000_07e8, 0x3fe9_21fb_5444_2d18),
    (0x7fe1_ccf3_85eb_c8a0, 0x7fe1_ccf3_85eb_c8a0, 0x3fe9_21fb_5444_2d18),
    (0x01a5_6e1f_c2f8_f359, 0xfe37_e43c_8800_759c, 0x4009_21fb_5444_2d18),
    (0x7e37_e43c_8800_759c, 0x81a5_6e1f_c2f8_f359, 0x3ff9_21fb_5444_2d18),
    (0x0000_0000_0000_0001, 0x3ff0_0000_0000_0000, 0x0000_0000_0000_0001),
    (0x0000_0000_0000_0001, 0xbff0_0000_0000_0000, 0x4009_21fb_5444_2d18),
    ], 1);
    check_binary("hypot", rune_libm::hypot, &[
    (0x4008_0000_0000_0000, 0x4010_0000_0000_0000, 0x4014_0000_0000_0000),
    (0xc008_0000_0000_0000, 0x4010_0000_0000_0000, 0x4014_0000_0000_0000),
    (0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000, 0x3ff6_a09e_667f_3bcd),
    (0x7fe1_ccf3_85eb_c8a0, 0x7fe1_ccf3_85eb_c8a0, 0x7fe9_2c80_954c_51f5),
    (0x0007_30d6_7819_e8d2, 0x0007_30d6_7819_e8d2, 0x000a_2b56_762b_0afd),
    (0x0000_0000_0000_0001, 0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
    (0x000f_ffff_ffff_ffff, 0x000f_ffff_ffff_ffff, 0x0016_a09e_667f_3bcb),
    (0x3ff0_0000_0000_0000, 0x3ddb_7cdf_d9d7_bdbb, 0x3ff0_0000_0000_0000),
    (0x5fe7_dddf_6b09_5ff1, 0x5fe7_dddf_6b09_5ff1, 0x5ff0_e055_1a9e_dea1),
    (0x1668_7e92_154e_f7ac, 0x1668_7e92_154e_f7ac, 0x1671_51f6_8876_f410),
    ], 1);
}

#[test]
fn f32_wrappers_and_sqrt_exact() {
    for x in [f64::from_bits(1), f64::from_bits(0x0010_0000_0000_0000), 1.0, 2.0, 3.0, 4.0, f64::MAX] {
        assert_bits_f64("sqrt", rune_libm::sqrt(x), x.sqrt());
    }
    // Allow 2 ULP against host libm because platform f32 libms can differ from exact by 1-2 ULP.
    for i in -200_i32..=200 {
        let x = (i as f32) * 0.137;
        assert!(ulp_f32(rune_libm::sinf(x), x.sin()) <= 2);
        assert!(ulp_f32(rune_libm::cosf(x), x.cos()) <= 2);
        assert!(ulp_f32(rune_libm::tanf(x), x.tan()) <= 2);
        let (s, c) = rune_libm::sincosf(x);
        assert_bits_f32("sincosf.0", s, rune_libm::sinf(x));
        assert_bits_f32("sincosf.1", c, rune_libm::cosf(x));
        assert!(ulp_f32(rune_libm::atanf(x), x.atan()) <= 2);
        assert!(ulp_f32(rune_libm::cbrtf(x), x.cbrt()) <= 2);
        assert!(ulp_f32(rune_libm::tanhf(x * 0.2), (x * 0.2).tanh()) <= 2);
        assert!(ulp_f32(rune_libm::sinhf(x * 0.5), (x * 0.5).sinh()) <= 2);
        assert!(ulp_f32(rune_libm::coshf(x * 0.5), (x * 0.5).cosh()) <= 2);
        assert!(ulp_f32(rune_libm::expf(x), x.exp()) <= 2);
        assert!(ulp_f32(rune_libm::exp2f(x), x.exp2()) <= 2);
        assert!(ulp_f32(rune_libm::expm1f(x * 0.1), (x * 0.1).exp_m1()) <= 2);
    }
    for i in 1_u32..=200 {
        let x = (i as f32) * 0.05;
        assert!(ulp_f32(rune_libm::lnf(x), x.ln()) <= 2);
        assert!(ulp_f32(rune_libm::logf(x), x.ln()) <= 2);
        assert!(ulp_f32(rune_libm::log2f(x), x.log2()) <= 2);
        assert!(ulp_f32(rune_libm::log10f(x), x.log10()) <= 2);
        assert!(ulp_f32(rune_libm::log1pf(x - 0.99), (x - 0.99).ln_1p()) <= 2);
        assert!(ulp_f32(rune_libm::powf(x, 1.0 / 2.4), x.powf(1.0 / 2.4)) <= 2);
        assert!(ulp_f32(rune_libm::atan2f(x, -x * 0.7), x.atan2(-x * 0.7)) <= 2);
        assert!(ulp_f32(rune_libm::hypotf(x * 1.0e20, x * 2.0e20), (x * 1.0e20).hypot(x * 2.0e20)) <= 2);
    }
    for i in -100_i32..=100 {
        let x = (i as f32) * 0.01;
        assert!(ulp_f32(rune_libm::asinf(x), x.asin()) <= 2);
        assert!(ulp_f32(rune_libm::acosf(x), x.acos()) <= 2);
    }
    // Linear-shortcut boundary regressions: old 2^-28 - 1 ulp and new 2^-34 - 1 ulp.
    assert_bits_f64("erf(2^-28-1ulp)", rune_libm::erf(f64::from_bits(0x3e2f_ffff_ffff_ffff)), f64::from_bits(0x3e32_0dd7_5042_9b6c));
    assert_bits_f64("erf(2^-34-1ulp)", rune_libm::erf(f64::from_bits(0x3dcf_ffff_ffff_ffff)), f64::from_bits(0x3dd2_0dd7_5042_9b6d));
    assert_eq!(ulp_f32(rune_libm::erff(1.0), rune_libm::erf(1.0) as f32), 0);
    assert_eq!(ulp_f32(rune_libm::erff(-2.5), rune_libm::erf(-2.5) as f32), 0);
    assert_eq!(ulp_f32(rune_libm::erff(f32::from_bits(0x31ff_ffff)), rune_libm::erf(f64::from(f32::from_bits(0x31ff_ffff))) as f32), 0);
    assert_eq!(ulp_f32(rune_libm::erff(f32::from_bits(0x2eff_ffff)), rune_libm::erf(f64::from(f32::from_bits(0x2eff_ffff))) as f32), 0);
}
