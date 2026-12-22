//! Bit-exact (`0`-ULP) parity tests comparing hoisted `Prepared*` CPU grading stages against
//! independent scalar reference formulas matching the original per-pixel evaluator.

use std::sync::Arc;

use super::prepared::{PreparedCdl, PreparedGrain, PreparedLut, PreparedPrimary, PreparedWipe};
use super::{
    RgbaImageF32, eval_cdl, eval_grain_pixel, eval_lut, eval_primary, eval_wipe_pixel,
    evaluate_chain,
};
use crate::grade::lut::{Lut3d, LutInterpolation};
use crate::grade::params::{
    AscCdl, FilmGrain, GradeChain, LutStage, PrimaryGrade, WipeComposite, WipeMode,
    sanitize_clamped, sanitize_finite,
};

const LUMA_REF: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn sanitize_ref(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-1e16, 1e16) }
}

fn dot3_ref(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn safe_pow_pos_ref(v: f32, e: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    if (e - 1.0).abs() <= 1e-6 {
        return v;
    }
    v.powf(e)
}

fn safe_pow_signed_ref(v: f32, e: f32) -> f32 {
    let a = v.abs();
    if a <= 0.0 {
        return 0.0;
    }
    if (e - 1.0).abs() <= 1e-6 {
        return v;
    }
    if v < 0.0 { -a.powf(e) } else { a.powf(e) }
}

fn mix3_ref(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn mix4_ref(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn smoothstep_ref(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn pcg_ref(v: u32) -> u32 {
    let state = v.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let shift = (state >> 28).wrapping_add(4);
    let word = ((state >> shift) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

fn primary_ref(rgb: [f32; 3], params: &PrimaryGrade) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_ref);
    let exp_scale = sanitize_clamped(params.exposure, -16.0, 16.0, 0.0).exp2();
    let wb = params.white_balance_rgb();
    let lift = [
        sanitize_finite(params.lift[0], 0.0),
        sanitize_finite(params.lift[1], 0.0),
        sanitize_finite(params.lift[2], 0.0),
    ];
    let gain = [
        sanitize_finite(params.gain[0], 1.0),
        sanitize_finite(params.gain[1], 1.0),
        sanitize_finite(params.gain[2], 1.0),
    ];
    let inv_gamma = [
        1.0 / sanitize_finite(params.gamma[0], 1.0).max(0.01),
        1.0 / sanitize_finite(params.gamma[1], 1.0).max(0.01),
        1.0 / sanitize_finite(params.gamma[2], 1.0).max(0.01),
    ];
    let contrast = sanitize_finite(params.contrast, 1.0);
    let pivot = sanitize_finite(params.pivot, 0.18);
    let sat = sanitize_finite(params.saturation, 1.0).max(0.0);
    let mut c = [rgb[0] * exp_scale * wb[0], rgb[1] * exp_scale * wb[1], rgb[2] * exp_scale * wb[2]];
    let max_f32 = f64::from(f32::MAX);
    for ch in 0..3 {
        let x = f64::from(c[ch]);
        let lg = (x * f64::from(gain[ch]) + f64::from(lift[ch]) * (1.0 - x))
            .clamp(-max_f32, max_f32) as f32;
        c[ch] = safe_pow_signed_ref(lg, inv_gamma[ch]);
    }
    c = c.map(sanitize_ref);
    if (contrast - 1.0).abs() > 1e-6 {
        let pivot = f64::from(pivot);
        let contrast = f64::from(contrast);
        for v in &mut c {
            *v = ((f64::from(*v) - pivot) * contrast + pivot).clamp(-max_f32, max_f32) as f32;
        }
        c = c.map(sanitize_ref);
    }
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3_ref(c, LUMA_REF);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c.map(sanitize_ref)
}

fn cdl_ref(rgb: [f32; 3], params: &AscCdl) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_ref);
    let slope = [
        sanitize_finite(params.slope[0], 1.0).max(0.0),
        sanitize_finite(params.slope[1], 1.0).max(0.0),
        sanitize_finite(params.slope[2], 1.0).max(0.0),
    ];
    let offset = [
        sanitize_finite(params.offset[0], 0.0),
        sanitize_finite(params.offset[1], 0.0),
        sanitize_finite(params.offset[2], 0.0),
    ];
    let power = [
        sanitize_finite(params.power[0], 1.0).max(0.001),
        sanitize_finite(params.power[1], 1.0).max(0.001),
        sanitize_finite(params.power[2], 1.0).max(0.001),
    ];
    let sat = sanitize_finite(params.saturation, 1.0).max(0.0);
    let mut c = [0.0f32; 3];
    let max_f32 = f64::from(f32::MAX);
    for ch in 0..3 {
        let v = (f64::from(rgb[ch]) * f64::from(slope[ch]) + f64::from(offset[ch]))
            .clamp(0.0, max_f32) as f32;
        c[ch] = safe_pow_pos_ref(v, power[ch]);
    }
    c = c.map(sanitize_ref);
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3_ref(c, LUMA_REF);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c.map(sanitize_ref)
}

fn grain_sample_ref(cx: u32, cy: u32, seed: u32, ch: u32) -> f32 {
    let c_seed = seed.wrapping_add(ch.wrapping_mul(2_654_435_761));
    let h1 = pcg_ref(cx ^ pcg_ref(cy ^ pcg_ref(c_seed)));
    let h2 = pcg_ref(h1 ^ 0x9E37_79B9);
    let u1 = (h1 & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0);
    let u2 = (h2 & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0);
    (u1 + u2) - 1.0
}

fn grain_ref(rgb: [f32; 3], px: u32, py: u32, params: &FilmGrain) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_ref);
    let amount = sanitize_clamped(params.amount, 0.0, 1.0, 0.0);
    let inv_cell = 1.0 / sanitize_clamped(params.size, 0.5, 8.0, 1.0);
    let roughness = sanitize_clamped(params.roughness, 0.0, 1.0, 0.5);
    let cx = ((px as f32) * inv_cell).floor().max(0.0) as u32;
    let cy = ((py as f32) * inv_cell).floor().max(0.0) as u32;
    let noise = if params.monochrome {
        let g = grain_sample_ref(cx, cy, params.seed, 0);
        [g, g, g]
    } else {
        [
            grain_sample_ref(cx, cy, params.seed, 0),
            grain_sample_ref(cx, cy, params.seed, 1),
            grain_sample_ref(cx, cy, params.seed, 2),
        ]
    };
    let luma = dot3_ref(rgb, LUMA_REF).clamp(0.0, 1.0);
    let midtone = 4.0 * luma * (1.0 - luma);
    let envelope = midtone + (1.0 - midtone) * roughness;
    let strength = amount * 0.12 * envelope;
    [rgb[0] + noise[0] * strength, rgb[1] + noise[1] * strength, rgb[2] + noise[2] * strength]
        .map(sanitize_ref)
}

fn wipe_ref(a: [f32; 4], b: [f32; 4], uv: [f32; 2], params: &WipeComposite) -> [f32; 4] {
    let a = a.map(sanitize_ref);
    let b = b.map(sanitize_ref);
    let uv = uv.map(sanitize_ref);
    let (a, b) = if params.swap_ab { (b, a) } else { (a, b) };
    let position = sanitize_clamped(params.position, 0.0, 1.0, 0.5);
    let feather = sanitize_clamped(params.feather, 0.0, 0.5, 0.0);
    let divider_width = sanitize_clamped(params.divider_width, 0.0, 0.05, 0.0);
    let diff_gain = sanitize_clamped(params.difference_gain, 0.0, 64.0, 1.0);
    match params.mode {
        WipeMode::Blend => mix4_ref(a, b, position),
        WipeMode::Difference => [
            (a[0] - b[0]).abs() * diff_gain,
            (a[1] - b[1]).abs() * diff_gain,
            (a[2] - b[2]).abs() * diff_gain,
            a[3].max(b[3]),
        ],
        WipeMode::Vertical | WipeMode::Horizontal | WipeMode::Diagonal { .. } => {
            let signed_dist = match params.mode {
                WipeMode::Vertical => uv[0] - position,
                WipeMode::Horizontal => uv[1] - position,
                WipeMode::Diagonal { angle_rad } => {
                    let (sin, cos) = sanitize_finite(angle_rad, 0.0).sin_cos();
                    (uv[0] - position) * cos + (uv[1] - 0.5) * sin
                }
                WipeMode::Blend | WipeMode::Difference => 0.0,
            };
            let t = if feather <= 1e-6 {
                if signed_dist >= 0.0 { 1.0 } else { 0.0 }
            } else {
                let half_f = feather * 0.5;
                smoothstep_ref(-half_f, half_f, signed_dist)
            };
            let mut out = mix4_ref(a, b, t);
            if divider_width > 1e-6 && signed_dist.abs() <= divider_width * 0.5 {
                let d = params.divider_color;
                out = mix4_ref(
                    out,
                    [
                        sanitize_finite(d[0], 1.0),
                        sanitize_finite(d[1], 1.0),
                        sanitize_finite(d[2], 1.0),
                        1.0,
                    ],
                    sanitize_clamped(d[3], 0.0, 1.0, 0.85),
                );
            }
            out
        }
    }
    .map(sanitize_ref)
}

fn probe_pixels(count: usize, salt: usize) -> Vec<[f32; 4]> {
    let vals = [
        0.0f32,
        -0.0,
        f32::from_bits(1),
        -f32::from_bits(1),
        f32::MIN_POSITIVE,
        0.001,
        0.18,
        0.37,
        0.73,
        1.0,
        -0.25,
        -1.0,
        3.5,
        1e16,
        -1e16,
        f32::MAX,
        f32::MIN,
        f32::NAN,
        f32::from_bits(0x7fc0_1234),
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];
    let n = vals.len();
    (0..count)
        .map(|i| {
            let k = i.wrapping_add(salt);
            if k % 3 == 0 {
                [vals[k % n], vals[(k + 5) % n], vals[(k + 11) % n], vals[(k + 17) % n]]
            } else {
                let f = k as f32;
                [
                    (f * 0.41).sin() * 1.9,
                    (f * 0.67).cos() * 0.9 + 0.25,
                    ((k % 13) as f32) * 0.17 - 0.35,
                    ((k % 7) as f32) * 0.2 - 0.1,
                ]
            }
        })
        .collect()
}

fn assert_rgba_bits_eq(actual: &[[f32; 4]], expected: &[[f32; 4]], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        for c in 0..4 {
            assert_eq!(a[c].to_bits(), e[c].to_bits(), "{label}: px={i} ch={c}");
        }
    }
}

#[test]
fn prepared_primary_matches_scalar_reference_bit_exact() {
    let configs = [
        PrimaryGrade::identity(),
        PrimaryGrade::identity()
            .with_exposure(1.37)
            .with_temperature(0.45)
            .with_tint(-0.35)
            .with_lift([0.04, -0.03, 0.02])
            .with_gamma([0.75, 1.0, 1.45])
            .with_gain([1.2, 0.95, 1.1])
            .with_contrast(1.35)
            .with_pivot(0.22)
            .with_saturation(1.4),
        PrimaryGrade::identity()
            .with_gamma([0.0, -2.0, 0.005])
            .with_contrast(1.0 + 5e-7)
            .with_saturation(1.0 - 5e-7),
        PrimaryGrade {
            lift: [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            gamma: [f32::NAN, 0.001, f32::INFINITY],
            gain: [1e30, f32::NAN, -1e29],
            exposure: 40.0,
            contrast: f32::NAN,
            pivot: f32::INFINITY,
            saturation: f32::NEG_INFINITY,
            temperature: -5.0,
            tint: f32::NAN,
        },
        PrimaryGrade::identity().with_exposure(f32::NAN).with_saturation(0.0),
    ];
    let src = probe_pixels(63, 7);
    for (ci, params) in configs.iter().enumerate() {
        let prep = PreparedPrimary::from_params(params);
        let expected: Vec<[f32; 4]> = src
            .iter()
            .map(|&px| {
                let rgb = primary_ref([px[0], px[1], px[2]], params);
                assert_eq!(
                    eval_primary([px[0], px[1], px[2]], params).map(f32::to_bits),
                    rgb.map(f32::to_bits),
                    "primary[{ci}] single"
                );
                assert_eq!(
                    prep.eval([px[0], px[1], px[2]]).map(f32::to_bits),
                    rgb.map(f32::to_bits),
                    "primary[{ci}] prepared"
                );
                [rgb[0], rgb[1], rgb[2], sanitize_ref(px[3])]
            })
            .collect();
        assert_rgba_bits_eq(&prep.eval_alloc(&src), &expected, &format!("primary[{ci}] alloc"));
        let mut buf = src.clone();
        prep.eval_in_place(&mut buf);
        assert_rgba_bits_eq(&buf, &expected, &format!("primary[{ci}] in_place"));
        if !params.is_identity() {
            let img = RgbaImageF32::new(9, 7, src.clone()).expect("img");
            let chain = GradeChain::new().with_primary(*params);
            let out = evaluate_chain(&img, None, &chain).expect("chain");
            assert_rgba_bits_eq(&out.pixels, &expected, &format!("primary[{ci}] chain"));
            let twice = evaluate_chain(&img, None, &chain.clone().with_primary(*params))
                .expect("chain twice");
            let expected_twice: Vec<[f32; 4]> = expected
                .iter()
                .map(|&px| {
                    let rgb = primary_ref([px[0], px[1], px[2]], params);
                    [rgb[0], rgb[1], rgb[2], sanitize_ref(px[3])]
                })
                .collect();
            assert_rgba_bits_eq(&twice.pixels, &expected_twice, &format!("primary[{ci}] mid"));
        }
    }
}

#[test]
fn prepared_cdl_matches_scalar_reference_bit_exact() {
    let configs = [
        AscCdl::identity(),
        AscCdl::identity()
            .with_slope([1.15, 0.85, 1.3])
            .with_offset([-0.05, 0.08, 0.0])
            .with_power([0.8, 1.0, 1.6])
            .with_saturation(0.65),
        AscCdl::identity()
            .with_slope([-1.0, 0.0, 1e30])
            .with_offset([0.2, -1e29, 0.0])
            .with_power([0.0, 0.0001, 1.0 + 5e-7])
            .with_saturation(1.0 - 5e-7),
        AscCdl {
            slope: [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            offset: [f32::NAN, 0.1, f32::NEG_INFINITY],
            power: [f32::NAN, f32::INFINITY, 2.2],
            saturation: f32::NAN,
        },
    ];
    let src = probe_pixels(63, 19);
    for (ci, params) in configs.iter().enumerate() {
        let prep = PreparedCdl::from_params(params);
        let expected: Vec<[f32; 4]> = src
            .iter()
            .map(|&px| {
                let rgb = cdl_ref([px[0], px[1], px[2]], params);
                assert_eq!(
                    eval_cdl([px[0], px[1], px[2]], params).map(f32::to_bits),
                    rgb.map(f32::to_bits),
                    "cdl[{ci}] single"
                );
                [rgb[0], rgb[1], rgb[2], sanitize_ref(px[3])]
            })
            .collect();
        assert_rgba_bits_eq(&prep.eval_alloc(&src), &expected, &format!("cdl[{ci}] alloc"));
        let mut buf = src.clone();
        prep.eval_in_place(&mut buf);
        assert_rgba_bits_eq(&buf, &expected, &format!("cdl[{ci}] in_place"));
    }
}

#[test]
fn prepared_lut_matches_scalar_reference_bit_exact() {
    let mut data = Vec::with_capacity(27);
    for b in 0..3 {
        for g in 0..3 {
            for r in 0..3 {
                data.push([
                    (r as f32) * 0.4 + (g as f32) * 0.1,
                    if r == 2 && g == 2 && b == 2 { f32::MAX } else { (g as f32) * 0.35 + 0.05 },
                    (b as f32) * 0.5 - (r as f32) * 0.05,
                ]);
            }
        }
    }
    let lut = Arc::new(Lut3d::from_rgb_data(3, [-0.1, 0.0, 0.1], [1.2, 1.0, 0.9], data).unwrap());
    let src = probe_pixels(45, 31);
    for mode in [LutInterpolation::Trilinear, LutInterpolation::Tetrahedral] {
        for intensity in [0.0f32, 1e-7, 0.37, 1.0, 2.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY]
        {
            let stage = LutStage::new(Arc::clone(&lut))
                .with_intensity(intensity)
                .with_interpolation(mode);
            let prep = PreparedLut::from_params(&stage);
            let expected: Vec<[f32; 4]> = src
                .iter()
                .map(|&px| {
                    let in_rgb = [px[0], px[1], px[2]];
                    let rgb = if stage.is_identity() {
                        in_rgb
                    } else {
                        let clean = in_rgb.map(sanitize_ref);
                        let t = sanitize_clamped(stage.intensity, 0.0, 1.0, 1.0);
                        mix3_ref(clean, stage.lut.sample(clean, stage.interpolation), t)
                            .map(sanitize_ref)
                    };
                    assert_eq!(eval_lut(in_rgb, &stage).map(f32::to_bits), rgb.map(f32::to_bits));
                    [rgb[0], rgb[1], rgb[2], sanitize_ref(px[3])]
                })
                .collect();
            let label = format!("lut mode={mode:?} intensity={intensity}");
            assert_rgba_bits_eq(&prep.eval_alloc(&src), &expected, &format!("{label} alloc"));
            let mut buf = src.clone();
            prep.eval_in_place(&mut buf);
            assert_rgba_bits_eq(&buf, &expected, &format!("{label} in_place"));
        }
    }
}

#[test]
fn prepared_grain_matches_scalar_reference_bit_exact() {
    let sizes = [0.5f32, 1.0, 1.7, 4.0, 8.0, 0.0, -3.0, 99.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let configs: Vec<FilmGrain> = [
        FilmGrain::identity(),
        FilmGrain::new(1e-7, 5),
        FilmGrain::new(f32::NAN, 5),
        FilmGrain::new(f32::NEG_INFINITY, 5),
        FilmGrain::new(0.65, u32::MAX).with_size(1.7).with_roughness(0.0).with_monochrome(false),
        FilmGrain::new(2.0, 0).with_size(4.0).with_roughness(f32::NAN).with_monochrome(true),
    ]
    .into_iter()
    .chain(sizes.into_iter().flat_map(|size| {
        [
            FilmGrain::new(0.45, 123).with_size(size).with_roughness(0.3).with_monochrome(true),
            FilmGrain::new(0.45, 123).with_size(size).with_roughness(0.8).with_monochrome(false),
        ]
    }))
    .collect();

    assert!(PreparedGrain::from_params(&configs[0]).eval_alloc(&[], 0, 5).is_empty());
    PreparedGrain::from_params(&configs[4]).eval_in_place(&mut [], 5, 0);

    for (w, h) in [(1usize, 1usize), (1, 7), (19, 1), (19, 11)] {
        let src = probe_pixels(w * h, w * 13 + h);
        for (ci, params) in configs.iter().enumerate() {
            let prep = PreparedGrain::from_params(params);
            let mut expected = Vec::with_capacity(src.len());
            for y in 0..h {
                for x in 0..w {
                    let px = src[y * w + x];
                    let rgb = grain_ref([px[0], px[1], px[2]], x as u32, y as u32, params);
                    assert_eq!(
                        eval_grain_pixel([px[0], px[1], px[2]], x as u32, y as u32, params)
                            .map(f32::to_bits),
                        rgb.map(f32::to_bits),
                        "grain[{ci}] {w}x{h} ({x},{y})"
                    );
                    expected.push([rgb[0], rgb[1], rgb[2], sanitize_ref(px[3])]);
                }
            }
            let label = format!("grain[{ci}] {w}x{h}");
            assert_rgba_bits_eq(&prep.eval_alloc(&src, w, h), &expected, &format!("{label} alloc"));
            let mut buf = src.clone();
            prep.eval_in_place(&mut buf, w, h);
            assert_rgba_bits_eq(&buf, &expected, &format!("{label} in_place"));
        }
    }
}

#[test]
fn prepared_wipe_matches_scalar_reference_bit_exact() {
    let configs = [
        WipeComposite::vertical(0.5),
        WipeComposite::vertical(0.37).with_feather(0.12).with_divider(0.02, [0.2, 0.8, 0.4, 0.6]),
        WipeComposite::horizontal(0.45).with_feather(0.08).with_swap_ab(true),
        WipeComposite::horizontal(0.5).with_divider(0.05, [f32::NAN, 1.0, f32::INFINITY, f32::NAN]),
        WipeComposite::diagonal(0.4, 0.0),
        WipeComposite::diagonal(0.42, 0.63).with_feather(0.1).with_divider(0.015, [1.0; 4]),
        WipeComposite::diagonal(0.6, -1.15).with_feather(0.2).with_swap_ab(true),
        WipeComposite::diagonal(f32::NAN, f32::NAN).with_feather(f32::NAN).with_divider(1e-7, [0.0; 4]),
        WipeComposite::diagonal(0.5, f32::INFINITY).with_divider(f32::INFINITY, [1.0; 4]),
        WipeComposite::diagonal(0.5, f32::NEG_INFINITY),
        WipeComposite::blend(0.0),
        WipeComposite::blend(0.35).with_swap_ab(true),
        WipeComposite::blend(1.0),
        WipeComposite::blend(f32::NAN),
        WipeComposite::difference(0.0),
        WipeComposite::difference(2.75).with_swap_ab(true),
        WipeComposite::difference(100.0),
        WipeComposite::difference(f32::NAN),
    ];

    assert!(PreparedWipe::from_params(&configs[0]).eval_alloc(&[], &[], 0, 4).is_empty());
    PreparedWipe::from_params(&configs[5]).eval_in_place(&mut [], &[], 4, 0);

    for (w, h) in [(1u32, 1u32), (1, 7), (7, 1), (13, 11)] {
        let (wu, hu) = (w as usize, h as usize);
        let (fw, fh) = (w as f32, h as f32);
        let primary = probe_pixels(wu * hu, wu * 5 + hu);
        let secondary = probe_pixels(wu * hu, wu * 11 + hu + 3);
        for (ci, params) in configs.iter().enumerate() {
            let prep = PreparedWipe::from_params(params);
            let mut expected = Vec::with_capacity(primary.len());
            for y in 0..hu {
                let v = (y as f32 + 0.5) / fh;
                for x in 0..wu {
                    let u = (x as f32 + 0.5) / fw;
                    let idx = y * wu + x;
                    expected.push(wipe_ref(primary[idx], secondary[idx], [u, v], params));
                }
            }
            let label = format!("wipe[{ci}] {w}x{h}");
            assert_rgba_bits_eq(
                &prep.eval_alloc(&primary, &secondary, w, h),
                &expected,
                &format!("{label} alloc"),
            );
            let mut buf = primary.clone();
            prep.eval_in_place(&mut buf, &secondary, w, h);
            assert_rgba_bits_eq(&buf, &expected, &format!("{label} in_place"));
        }
    }

    // Non-finite and extreme UVs on single-pixel entry point.
    let a = [0.25, -0.0, 1e16, f32::NAN];
    let b = [0.75, 0.5, -1e16, f32::INFINITY];
    for uv in [
        [f32::NAN, 0.5],
        [f32::INFINITY, f32::NEG_INFINITY],
        [1e30, -1e30],
        [-0.0, 0.5],
    ] {
        for params in &configs {
            assert_eq!(
                eval_wipe_pixel(a, b, uv, params).map(f32::to_bits),
                wipe_ref(a, b, uv, params).map(f32::to_bits),
                "wipe single uv={uv:?}"
            );
        }
    }
}
