//! Gauss error function (`erf`, `erff`) via piecewise Chebyshev minimax polynomials.
//!
//! Uses an odd Taylor expansion on `[0, 0.5)` and Chebyshev-interpolated power polynomials over
//! exact-binary-midpoint intervals covering `[0.5, 6.0)`. Leading terms are evaluated in
//! double-double precision so `erf` stays within 0.501 ULP across all finite `f64` values.

use crate::bits::copysign;
use crate::bits::dd_ldexp;
use crate::bits::fabs;
use crate::bits::ldexp;
use crate::dd::Dd;
use crate::dd::eval_mixed_poly;
use crate::dd::two_prod;

// Below 2^-34, the omitted cubic term `x^2 / 3` is under 2^-68 (~1e-6 ULP).
const TINY_34: f64 = f64::from_bits(0x3dd0_0000_0000_0000); // 2^-34
const SUBNORM_GUARD: f64 = f64::from_bits(0x07b0_0000_0000_0000); // 2^-900
const TWO_OVER_SQRTPI: Dd = Dd::from_bits(0x3ff2_0dd7_5042_9b6d, 0x3c71_ae3a_914f_ed80);

// `erf(x) / x` in `x^2` on `[0, 0.5)`.
const ERF0_DD: [Dd; 7] = [
    Dd::from_bits(0x3ff2_0dd7_5042_9b6d, 0x3c71_ae3a_914f_ed80),
    Dd::from_bits(0xbfd8_1274_6b03_79e7, 0x3c6e_e12e_49ca_b700),
    Dd::from_bits(0x3fbc_e2f2_1a04_2be2, 0xbc52_871b_c5e0_0766),
    Dd::from_bits(0xbf9b_82ce_3128_8b51, 0x3c21_0159_78e7_ac92),
    Dd::from_bits(0x3f75_65bc_d0e6_a53f, 0xbbfa_73e0_832f_7e39),
    Dd::from_bits(0xbf4c_02db_4004_0b86, 0x3bed_9a49_7a0f_8b0e),
    Dd::from_bits(0x3f1f_9a32_6f9b_89b7, 0x3bbe_9a23_41c7_1459),
];
const ERF0_TAIL: [f64; 9] = [
    f64::from_bits(0xbeef_4d25_c3e0_c2eb), f64::from_bits(0x3ebb_9e6c_9dc6_51a3), f64::from_bits(0xbe85_f742_ec43_e71a),
    f64::from_bits(0x3e4f_cc57_2062_4c1c), f64::from_bits(0xbe15_1d71_81c5_d36d), f64::from_bits(0x3dd9_e6ad_5e55_a730),
    f64::from_bits(0xbd9d_8453_cb0c_46ea), f64::from_bits(0x3d5f_683a_e4a9_7007), f64::from_bits(0xbd1f_56f0_71a8_85cf),
];

// `erf(x)` on `[0.5, 1.0)`, `u = (x - 0.75) * 4`.
const ERF1_DD: [Dd; 9] = [
    Dd::from_bits(0x3fe6_c1c9_759d_0e5f, 0x3c8b_1432_f2cb_c455),
    Dd::from_bits(0x3fc4_92e4_2d78_d2c5, 0xbc68_bd37_9d13_b11e),
    Dd::from_bits(0xbf9e_dc56_4435_3c27, 0x3c14_6f46_c81c_2f73),
    Dd::from_bits(0x3f3b_6e85_91f6_6e5b, 0x3bde_a36d_1615_ff25),
    Dd::from_bits(0x3f43_49b5_eaa1_4598, 0x3be4_e492_5615_9a7e),
    Dd::from_bits(0xbf0b_42a1_890c_e410, 0xbbaf_126c_11bb_ca96),
    Dd::from_bits(0xbedb_8477_966b_3384, 0x3b7a_261b_4768_ae23),
    Dd::from_bits(0x3eb2_e0af_b0bb_954a, 0xbb2d_f5fd_6518_cfbb),
    Dd::from_bits(0x3e62_db33_2f9e_70eb, 0xbab8_7cc6_442c_f386),
];
const ERF1_TAIL: [f64; 10] = [
    f64::from_bits(0xbe50_4105_cd6c_6d26), f64::from_bits(0x3de8_6234_ebff_0988), f64::from_bits(0x3de4_725a_bb95_ce29),
    f64::from_bits(0xbd9b_d5ee_9684_f058), f64::from_bits(0xbd73_db32_fb97_4421), f64::from_bits(0x3d37_3139_48c8_801f),
    f64::from_bits(0x3cfe_0de1_ef87_b1fb), f64::from_bits(0xbccb_453d_5b16_4b4d), f64::from_bits(0xbc80_b155_079c_5767),
    f64::from_bits(0x3c58_e648_a336_0a05),
];

// `erf(x)` on `[1.0, 1.5)`, `u = (x - 1.25) * 4`.
const ERF2_DD: [Dd; 9] = [
    Dd::from_bits(0x3fed_8865_d98a_be01, 0xbc8f_cec4_afb9_74d9),
    Dd::from_bits(0x3fae_4652_fadc_b6b2, 0xbc0e_9542_5065_202c),
    Dd::from_bits(0xbf92_ebf3_dcc9_f22f, 0xbc2d_9c57_cb9f_32c7),
    Dd::from_bits(0x3f65_71d0_1c5c_56be, 0x3be0_2169_0b05_5985),
    Dd::from_bits(0xbef9_3a9a_7bb7_ed94, 0xbb95_6929_9fd2_3375),
    Dd::from_bits(0xbf08_281c_e0b3_4fa5, 0xbba5_da38_e543_0714),
    Dd::from_bits(0x3ed5_d000_3af7_056a, 0x3b50_0d43_2974_177b),
    Dd::from_bits(0x3e8d_b43c_9726_4c02, 0x3b29_ca48_5f20_31d6),
    Dd::from_bits(0xbe77_5672_ceba_de72, 0xbb12_07c3_aec8_74d2),
];
const ERF2_TAIL: [f64; 10] = [
    f64::from_bits(0x3e2c_c225_55ce_b100), f64::from_bits(0x3e0a_0074_f868_d19d), f64::from_bits(0xbdd5_3b17_7c72_cda6),
    f64::from_bits(0xbd8b_a661_16d7_a8c3), f64::from_bits(0x3d6d_451e_0d69_240e), f64::from_bits(0xbd09_4a34_7e1a_52cd),
    f64::from_bits(0xbcfa_e154_2105_c86e), f64::from_bits(0x3cb6_b07d_5e03_5738), f64::from_bits(0x3c80_d139_9845_998c),
    f64::from_bits(0xbc4b_8fec_83cc_92d6),
];

// `erf(x)` on `[1.5, 2.0)`, `u = (x - 1.75) * 4`.
const ERF3_DD: [Dd; 9] = [
    Dd::from_bits(0x3fef_92d0_77f8_d56d, 0x3c78_b55e_f493_fce7),
    Dd::from_bits(0x3f8b_0553_0322_1015, 0x3c2c_baa9_afab_26eb),
    Dd::from_bits(0xbf77_a4a8_a2bd_ce13, 0x3c0d_b963_ae22_07e5),
    Dd::from_bits(0x3f57_148c_3d57_c312, 0x3bf4_7560_37d3_afef),
    Dd::from_bits(0xbf28_a0da_5430_6154, 0x3bcc_e9a3_df5d_d7f2),
    Dd::from_bits(0x3edb_2225_7dd0_124e, 0x3b7b_7945_1a40_a21f),
    Dd::from_bits(0x3ec2_5b37_8c92_a6be, 0xbb46_0cd4_d0a4_8aa3),
    Dd::from_bits(0xbe98_d10f_b6b8_0348, 0x3b23_4ba0_bfcf_ea41),
    Dd::from_bits(0x3e47_ec1d_1d8d_4153, 0x3abc_427c_10a3_c031),
];
const ERF3_TAIL: [f64; 10] = [
    f64::from_bits(0x3e2d_4cf0_ad34_96c3), f64::from_bits(0xbdfd_041e_ea29_d2cc), f64::from_bits(0xbd76_d70d_7d6b_d8e6),
    f64::from_bits(0x3d92_007a_723c_5222), f64::from_bits(0xbd52_94d1_99d1_5a01), f64::from_bits(0xbd13_6694_ad06_1399),
    f64::from_bits(0x3ceb_73df_80a0_df47), f64::from_bits(0xbc87_9f23_ed46_f7ee), f64::from_bits(0xbc75_7238_ac4c_a4a8),
    f64::from_bits(0x3c35_0e2a_d446_bb07),
];

// `erfc(x)` on `[2.0, 3.0)`, `u = (x - 2.5) * 2`.
const ERFC4_DD: [Dd; 8] = [
    Dd::from_bits(0x3f3a_ab85_9b20_ac9e, 0x3bd8_8f4f_f748_376b),
    Dd::from_bits(0xbf51_d831_70fb_f6fb, 0xbbfe_a585_157b_f1ba),
    Dd::from_bits(0x3f56_4e3d_cd3a_f4ba, 0x3bf6_4c8c_9676_827e),
    Dd::from_bits(0xbf51_19da_0c46_ccb1, 0x3ba6_6195_c52e_2341),
    Dd::from_bits(0x3f41_a89b_97ce_ac69, 0xbbd2_6f5c_3a04_1ef7),
    Dd::from_bits(0xbf29_0e81_283f_aad0, 0xbbc2_2723_9b94_4f49),
    Dd::from_bits(0x3f06_ecdb_f67c_97fa, 0xbba0_e63e_8b10_dc3d),
    Dd::from_bits(0xbed1_c610_bcb9_ef68, 0x3b6b_211f_4ace_9157),
];
const ERFC4_TAIL: [f64; 15] = [
    f64::from_bits(0xbeb1_1551_df36_4dab), f64::from_bits(0x3ea0_6717_8c82_2ebb), f64::from_bits(0xbe74_a844_85ab_34a9),
    f64::from_bits(0xbe25_8bd1_10f2_100d), f64::from_bits(0x3e2d_8726_5ef9_6fd3), f64::from_bits(0xbe03_acdc_0d81_0cfa),
    f64::from_bits(0xbda8_57cb_480e_1e72), f64::from_bits(0x3db5_843b_6342_07c0), f64::from_bits(0xbd88_0e3e_5dab_b059),
    f64::from_bits(0xbd43_5a99_374a_b555), f64::from_bits(0x3d39_8044_e36a_63cc), f64::from_bits(0xbd02_fb59_8365_de74),
    f64::from_bits(0xbcd3_b0ac_615b_c79a), f64::from_bits(0x3cb5_00b0_3a8d_e600), f64::from_bits(0xbc64_25f7_0c9a_f6c1),
];

// `erfc(x)` on `[3.0, 4.0)`, `u = (x - 3.5) * 2`.
const ERFC5_DD: [Dd; 6] = [
    Dd::from_bits(0x3ea8_ef2a_9a18_d857, 0xbb42_d76d_c03e_80a5),
    Dd::from_bits(0xbec6_a597_219a_93da, 0x3b6c_7c7c_c8c0_7489),
    Dd::from_bits(0x3ed3_d0e4_3d67_415e, 0x3b76_dbf7_e872_c504),
    Dd::from_bits(0xbed6_2cce_a63c_b0c5, 0x3b64_b098_a08b_5aed),
    Dd::from_bits(0x3ed1_c077_21ac_7fe5, 0xbb7f_6f06_8957_c55c),
    Dd::from_bits(0xbec5_86ba_fc9b_9892, 0xbb53_d16e_5b73_d702),
];
const ERFC5_TAIL: [f64; 17] = [
    f64::from_bits(0x3eb4_6153_fb98_9865), f64::from_bits(0xbe9e_827f_afaa_2193), f64::from_bits(0x3e81_f630_4de1_30ad),
    f64::from_bits(0xbe60_1352_5f80_6bb2), f64::from_bits(0x3e33_7741_3bec_fdfd), f64::from_bits(0xbded_d7f3_b385_6d75),
    f64::from_bits(0xbddd_c7fa_a582_5241), f64::from_bits(0x3dc4_3ea5_ed8a_e4d2), f64::from_bits(0xbd98_c7db_7aa9_7ff8),
    f64::from_bits(0x3d48_9d5c_21a4_352e), f64::from_bits(0x3d41_be88_da26_f45e), f64::from_bits(0xbd21_54d8_9346_fc22),
    f64::from_bits(0x3ce8_399e_495f_e260), f64::from_bits(0x3cb3_c360_6d7f_17cb), f64::from_bits(0xbca0_0d46_51e4_039c),
    f64::from_bits(0x3c68_5081_d4fa_d33f), f64::from_bits(0x3c27_7a8b_f891_8dfa),
];

// `erfc(x)` on `[4.0, 6.0)`, `u = x - 5.0`.
const ERFC6_DD: [Dd; 4] = [
    Dd::from_bits(0x3d7b_0c1a_759f_7739, 0xba1b_2856_8855_c7a1),
    Dd::from_bits(0xbdb1_3af4_f04c_b35d, 0xba54_8083_c166_d033),
    Dd::from_bits(0x3dd5_89b2_2c63_605b, 0xba72_30bc_7cc4_aeb1),
    Dd::from_bits(0xbdf1_96da_0ab9_703a, 0x3a93_3dca_607c_4e43),
];
const ERFC6_TAIL: [f64; 21] = [
    f64::from_bits(0x3e05_16d3_cb78_5e40), f64::from_bits(0xbe13_c51d_0a19_2047), f64::from_bits(0x3e1e_2358_6e04_341e),
    f64::from_bits(0xbe23_2c72_947b_1b65), f64::from_bits(0x3e24_bcea_4e01_7317), f64::from_bits(0xbe23_505f_b5d9_18f7),
    f64::from_bits(0x3e1f_4122_5e0f_16da), f64::from_bits(0xbe16_179a_c551_24f4), f64::from_bits(0x3e0b_596a_3b9a_bf50),
    f64::from_bits(0xbdfd_9d00_e470_aab8), f64::from_bits(0x3deb_e105_2855_795a), f64::from_bits(0xbdd6_822c_5362_46d4),
    f64::from_bits(0x3dbe_3f34_dc24_1c2b), f64::from_bits(0xbd9f_65e1_25ec_b8b9), f64::from_bits(0x3d73_3e25_86ff_90b9),
    f64::from_bits(0x3d41_4811_7288_9405), f64::from_bits(0xbd47_c17e_58c6_34fa), f64::from_bits(0x3d35_7c64_e64e_7266),
    f64::from_bits(0xbd14_4cbb_f3e0_6507), f64::from_bits(0xbcd3_2f47_36f4_3ac9), f64::from_bits(0x3cd6_2d1f_c0ee_4c6e),
];

/// Computes the Gauss error function `erf(x) = (2 / sqrt(pi)) * integral_0^x e^(-t^2) dt`.
pub fn erf(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    let ax = fabs(x);
    if ax < TINY_34 {
        if ax < SUBNORM_GUARD {
            let scaled = TWO_OVER_SQRTPI.mul_f64(ldexp(ax, 300));
            return copysign(dd_ldexp(scaled.hi, scaled.lo, -300), x);
        }
        return copysign(TWO_OVER_SQRTPI.mul_f64(ax).to_f64(), x);
    }
    if ax < 0.5 {
        let u = ax * ax;
        let u_dd = two_prod(ax, ax);
        let mut p = 0.0;
        for &c in ERF0_TAIL.iter().rev() {
            p = p * u + c;
        }
        let mut acc = Dd::from_f64(p);
        for &c in ERF0_DD.iter().rev() {
            acc = acc.mul(u_dd).add(c);
        }
        return copysign(acc.mul_f64(ax).to_f64(), x);
    }
    let mag = if ax < 1.0 {
        eval_mixed_poly((ax - 0.75) * 4.0, &ERF1_DD, &ERF1_TAIL).to_f64()
    } else if ax < 1.5 {
        eval_mixed_poly((ax - 1.25) * 4.0, &ERF2_DD, &ERF2_TAIL).to_f64()
    } else if ax < 2.0 {
        eval_mixed_poly((ax - 1.75) * 4.0, &ERF3_DD, &ERF3_TAIL).to_f64()
    } else if ax < 3.0 {
        let ec = eval_mixed_poly((ax - 2.5) * 2.0, &ERFC4_DD, &ERFC4_TAIL);
        Dd::from_f64(1.0).sub(ec).to_f64()
    } else if ax < 4.0 {
        let ec = eval_mixed_poly((ax - 3.5) * 2.0, &ERFC5_DD, &ERFC5_TAIL);
        Dd::from_f64(1.0).sub(ec).to_f64()
    } else if ax < 6.0 {
        let ec = eval_mixed_poly(ax - 5.0, &ERFC6_DD, &ERFC6_TAIL);
        Dd::from_f64(1.0).sub(ec).to_f64()
    } else {
        1.0
    };
    copysign(mag, x)
}

/// Computes the Gauss error function `erf(x)` (`f32`).
#[inline]
pub fn erff(x: f32) -> f32 {
    erf(f64::from(x)) as f32
}
