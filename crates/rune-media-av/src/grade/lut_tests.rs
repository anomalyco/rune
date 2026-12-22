use std::fmt::Write as _;
use std::sync::Arc;

use super::cpu::eval_lut;
use super::lut::{
    Lut3d, LutError, LutInterpolation, MAX_CUBE_BYTES, MAX_LUT_SIZE, MIN_LUT_SIZE, f16_to_f32,
    f32_to_f16,
};
use super::params::LutStage;

fn build_cube_text(size: u32, header: &str, f: impl Fn(f32, f32, f32) -> [f32; 3]) -> String {
    let mut out = String::new();
    out.push_str(header);
    writeln!(out, "LUT_3D_SIZE {size}").ok();
    let denom = (size - 1) as f32;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let [or, og, ob] = f(r as f32 / denom, g as f32 / denom, b as f32 / denom);
                writeln!(out, "{or:.6} {og:.6} {ob:.6}").ok();
            }
        }
    }
    out
}

#[test]
fn parse_cube_valid_with_comments_title_and_domain() {
    let text = build_cube_text(
        3,
        "# leading comment\r\nTITLE \"Warm #1 Grade\"\r\nDOMAIN_MIN -0.1 0.0 0.2 # inline comment\r\nDOMAIN_MAX 1.1 1.0 1.2\r\n",
        |r, g, b| [r * 0.9, g * 0.8 + 0.05, b * 0.7],
    );
    let lut = Lut3d::parse_cube(&text).expect("valid .cube");
    assert_eq!(lut.title(), Some("Warm #1 Grade"));
    assert_eq!(lut.size(), 3);
    assert_eq!(lut.domain_min(), [-0.1, 0.0, 0.2]);
    assert_eq!(lut.domain_max(), [1.1, 1.0, 1.2]);
    assert_eq!(lut.data().len(), 27);
}

#[test]
fn parse_cube_accepts_input_range_shorthand() {
    let text = build_cube_text(2, "LUT_3D_INPUT_RANGE 0.1 0.9\n", |r, g, b| [r, g, b]);
    let lut = Lut3d::parse_cube(&text).expect("valid input range");
    assert_eq!(lut.domain_min(), [0.1; 3]);
    assert_eq!(lut.domain_max(), [0.9; 3]);
}

#[test]
fn parse_cube_rejects_invalid_headers_and_bounds() {
    assert_eq!(Lut3d::parse_cube("# empty\n"), Err(LutError::MissingSize));
    assert_eq!(Lut3d::parse_cube("LUT_1D_SIZE 32\n0 0 0\n"), Err(LutError::Unsupported1dLut));
    assert_eq!(Lut3d::parse_cube("LUT_3D_SIZE 1\n"), Err(LutError::InvalidSize(1)));
    assert_eq!(
        Lut3d::parse_cube(&format!("LUT_3D_SIZE {}\n", MAX_LUT_SIZE + 1)),
        Err(LutError::InvalidSize(MAX_LUT_SIZE + 1))
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n"),
        Err(LutError::DuplicateSize)
    );
    assert_eq!(
        Lut3d::parse_cube(
            "LUT_3D_SIZE 2\nDOMAIN_MIN 1.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n\
             0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n"
        ),
        Err(LutError::InvalidDomain)
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n1 0 0\n"),
        Err(LutError::EntryCountMismatch { expected: 8, actual: 2 })
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 2\nNaN 0 0\n"),
        Err(LutError::NonFiniteValue { line: 2 })
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 2\n0 1\n"),
        Err(LutError::MalformedLine { line: 2 })
    );
    assert!(Lut3d::identity(MIN_LUT_SIZE - 1).is_err());
    assert!(Lut3d::identity(MAX_LUT_SIZE + 1).is_err());
}

#[test]
fn parse_cube_rejects_oversized_input() {
    // Verify the constant bound is sane and enforced without allocating 32 MiB unless needed.
    assert_eq!(MAX_CUBE_BYTES, 32 * 1024 * 1024);
    let too_big = " ".repeat(MAX_CUBE_BYTES + 1);
    assert_eq!(
        Lut3d::parse_cube(&too_big),
        Err(LutError::InputTooLarge { bytes: MAX_CUBE_BYTES + 1, limit: MAX_CUBE_BYTES })
    );
}

#[test]
fn identity_lut_is_exact_for_trilinear_and_tetrahedral() {
    let lut = Lut3d::identity(17).expect("identity 17");
    let probes: [[f32; 3]; 7] = [
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        [0.123, 0.456, 0.789],
        [0.91, 0.04, 0.52],
        [0.33, 0.67, 0.11],
        [0.5, 0.5, 0.5],
        [-0.25, 1.5, 0.4],
    ];
    for rgb in probes {
        let clamped =
            [rgb[0].clamp(0.0_f32, 1.0), rgb[1].clamp(0.0_f32, 1.0), rgb[2].clamp(0.0_f32, 1.0)];
        let tri = lut.sample(rgb, LutInterpolation::Trilinear);
        let tet = lut.sample(rgb, LutInterpolation::Tetrahedral);
        for c in 0..3 {
            assert!((tri[c] - clamped[c]).abs() < 1e-5, "tri[{c}] mismatch for {rgb:?}");
            assert!((tet[c] - clamped[c]).abs() < 1e-5, "tet[{c}] mismatch for {rgb:?}");
        }
    }
}

#[test]
fn tetrahedral_and_trilinear_cover_all_six_simplices_on_affine_transform() {
    // Any affine transform M*rgb + t must be reproduced EXACTLY by both trilinear & tetrahedral!
    let affine = |r: f32, g: f32, b: f32| {
        [
            0.05 + 0.7 * r + 0.2 * g - 0.1 * b,
            0.02 - 0.05 * r + 0.85 * g + 0.15 * b,
            0.08 + 0.1 * r - 0.15 * g + 0.9 * b,
        ]
    };
    let text = build_cube_text(5, "", affine);
    let lut = Lut3d::parse_cube(&text).expect("affine lut");

    // One point strictly inside each of the 6 tetrahedra of a unit cube.
    let simplex_points = [
        [0.71, 0.43, 0.19], // fr > fg > fb
        [0.73, 0.17, 0.47], // fr > fb > fg
        [0.41, 0.13, 0.83], // fb > fr > fg
        [0.11, 0.37, 0.89], // fb > fg > fr
        [0.19, 0.79, 0.53], // fg > fb > fr
        [0.49, 0.81, 0.17], // fg > fr > fb
    ];
    for p in simplex_points {
        let expected = affine(p[0], p[1], p[2]);
        let tri = lut.sample_trilinear(p);
        let tet = lut.sample_tetrahedral(p);
        for c in 0..3 {
            assert!((tri[c] - expected[c]).abs() < 1e-4, "trilinear affine error at {p:?}");
            assert!((tet[c] - expected[c]).abs() < 1e-4, "tetrahedral affine error at {p:?}");
        }
    }
}

#[test]
fn custom_domain_scales_input_correctly() {
    let text = build_cube_text(
        2,
        "DOMAIN_MIN 0.2 0.2 0.2\nDOMAIN_MAX 0.6 0.6 0.6\n",
        |r, g, b| [r, g, b],
    );
    let lut = Lut3d::parse_cube(&text).expect("domain lut");
    let mid = lut.sample_tetrahedral([0.4, 0.3, 0.5]);
    assert!((mid[0] - 0.5).abs() < 1e-5);
    assert!((mid[1] - 0.25).abs() < 1e-5);
    assert!((mid[2] - 0.75).abs() < 1e-5);
}

#[test]
fn content_hash_is_deterministic_and_sensitive() {
    let a = Lut3d::identity(5).expect("a");
    let b = Lut3d::identity(5).expect("b");
    let c = Lut3d::identity(9).expect("c");
    assert_eq!(a.content_hash(), b.content_hash());
    assert_ne!(a.content_hash(), c.content_hash());
}

#[test]
fn f16_conversion_round_trips_normals_subnormals_and_extremes() {
    let values = [0.0f32, -0.0, 1.0, -1.0, 0.5, 0.25, 0.18, 2.5, -3.75, 65504.0, 6.103_515_6e-5];
    for v in values {
        let bits = f32_to_f16(v);
        let back = f16_to_f32(bits);
        if v == 0.0 {
            assert_eq!(back.to_bits() >> 31, v.to_bits() >> 31, "signed zero mismatch");
            assert_eq!(back, 0.0);
        } else {
            let rel = (back - v).abs() / v.abs();
            assert!(rel < 1e-3, "f16 round-trip error for {v}: got {back}");
        }
    }
    assert!(f16_to_f32(f32_to_f16(f32::INFINITY)).is_infinite());
    assert!(f16_to_f32(f32_to_f16(f32::NEG_INFINITY)).is_infinite());
    assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
    // Subnormal half-float value: 2^-16 = 1/65536.
    let sub = 1.0 / 65_536.0;
    assert!((f16_to_f32(f32_to_f16(sub)) - sub).abs() < 1e-7);

    let lut = Lut3d::identity(2).expect("2x2x2");
    assert_eq!(lut.pack_rgba16f().len(), 8 * 8);
    assert_eq!(lut.pack_rgba8_unorm().len(), 8 * 4);
}

#[test]
fn pack_rgba16f_clamps_out_of_f16_range_to_finite_max() {
    let mut data = vec![[0.0_f32, 0.0, 0.0]; 8];
    data[0] = [100_000.0, -100_000.0, 65_520.0];
    data[1] = [-65_520.0, 65_504.0, -65_504.0];
    let lut = Lut3d::from_rgb_data(2, [0.0; 3], [1.0; 3], data).expect("valid finite lut");
    let packed = lut.pack_rgba16f();
    let decode = |entry: usize, ch: usize| {
        let off = entry * 8 + ch * 2;
        f16_to_f32(u16::from_le_bytes([packed[off], packed[off + 1]]))
    };
    assert_eq!(decode(0, 0), 65_504.0);
    assert_eq!(decode(0, 1), -65_504.0);
    assert_eq!(decode(0, 2), 65_504.0);
    assert_eq!(decode(1, 0), -65_504.0);
    assert_eq!(decode(1, 1), 65_504.0);
    assert_eq!(decode(1, 2), -65_504.0);
    for entry in 0..8 {
        for ch in 0..4 {
            assert!(decode(entry, ch).is_finite(), "entry {entry} ch {ch} must be finite");
        }
    }
}

#[test]
fn lut3d_sample_clamps_non_finite_coordinates_cleanly() {
    let lut = Lut3d::identity(5).expect("identity lut");
    for mode in [LutInterpolation::Trilinear, LutInterpolation::Tetrahedral] {
        assert_eq!(
            lut.sample([f32::NAN, f32::INFINITY, f32::NEG_INFINITY], mode),
            [0.0, 1.0, 0.0],
            "mixed non-finite mode={mode:?}"
        );
        assert_eq!(lut.sample([f32::INFINITY; 3], mode), [1.0, 1.0, 1.0], "+Inf mode={mode:?}");
        assert_eq!(lut.sample([f32::NEG_INFINITY; 3], mode), [0.0, 0.0, 0.0], "-Inf mode={mode:?}");
        assert_eq!(lut.sample([f32::NAN; 3], mode), [0.0, 0.0, 0.0], "NaN mode={mode:?}");
    }

    let shared = Arc::new(lut);
    for mode in [LutInterpolation::Trilinear, LutInterpolation::Tetrahedral] {
        let full = LutStage::new(Arc::clone(&shared))
            .with_intensity(1.0)
            .with_interpolation(mode);
        assert_eq!(
            eval_lut([f32::INFINITY; 3], &full),
            [1.0, 1.0, 1.0],
            "full-strength +Inf mode={mode:?}"
        );
        assert_eq!(
            eval_lut([f32::NAN, f32::INFINITY, f32::NEG_INFINITY], &full),
            [0.0, 1.0, 0.0],
            "full-strength mixed mode={mode:?}"
        );
        assert_eq!(
            eval_lut([f32::NEG_INFINITY; 3], &full),
            [0.0, 0.0, 0.0],
            "full-strength -Inf mode={mode:?}"
        );
    }
}

#[test]
fn wide_domain_and_extreme_entries_sample_without_f32_overflow() {
    let mut data = Vec::with_capacity(8);
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                data.push([
                    if r == 0 { -f32::MAX } else { f32::MAX },
                    if g == 0 { -f32::MAX } else { f32::MAX },
                    if b == 0 { -f32::MAX } else { f32::MAX },
                ]);
            }
        }
    }
    let lut = Lut3d::from_rgb_data(2, [-f32::MAX; 3], [f32::MAX; 3], data).expect("wide lut");
    let hi = 0.5 * f32::MAX;
    let lo = -0.5 * f32::MAX;
    let mid = 0.0;
    let simplex_points = [
        [hi, mid, lo],
        [hi, lo, mid],
        [mid, lo, hi],
        [lo, mid, hi],
        [lo, hi, mid],
        [mid, hi, lo],
    ];
    let tol = f32::MAX * 1e-6;
    for mode in [LutInterpolation::Trilinear, LutInterpolation::Tetrahedral] {
        assert_eq!(lut.sample([-f32::MAX; 3], mode), [-f32::MAX; 3], "min mode={mode:?}");
        assert_eq!(lut.sample([f32::MAX; 3], mode), [f32::MAX; 3], "max mode={mode:?}");
        assert_eq!(lut.sample([0.0; 3], mode), [0.0; 3], "zero mode={mode:?}");
        assert_eq!(
            lut.sample([f32::NAN, f32::INFINITY, f32::NEG_INFINITY], mode),
            [-f32::MAX, f32::MAX, -f32::MAX],
            "non-finite mode={mode:?}"
        );
        for p in simplex_points {
            let got = lut.sample(p, mode);
            for c in 0..3 {
                assert!(
                    got[c].is_finite() && (got[c] - p[c]).abs() <= tol,
                    "mode={mode:?} p={p:?} got={got:?}"
                );
            }
        }
    }
}

fn sample_lut_ref(lut: &Lut3d, rgb: [f32; 3], mode: LutInterpolation) -> [f32; 3] {
    let n = lut.size() as usize;
    let max_idx = n - 1;
    let max_f = max_idx as f64;
    let dmin = lut.domain_min();
    let dmax = lut.domain_max();
    let data = lut.data();
    let mut lo = [0usize; 3];
    let mut hi = [0usize; 3];
    let mut f = [0.0f32; 3];
    for c in 0..3 {
        let min = f64::from(dmin[c]);
        let max = f64::from(dmax[c]);
        let denom = max - min;
        let raw = if denom == 0.0 { 0.0 } else { (f64::from(rgb[c]) - min) / denom };
        let norm = if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else if raw > 0.0 {
            1.0
        } else {
            0.0
        };
        let scaled = norm * max_f;
        let idx = (scaled.floor() as usize).min(max_idx);
        lo[c] = idx;
        hi[c] = (idx + 1).min(max_idx);
        f[c] = (scaled - idx as f64).clamp(0.0, 1.0) as f32;
    }
    let at = |r: usize, g: usize, b: usize| data[r + n * (g + n * b)];
    let fin = |v: f64| if v.is_nan() { 0.0 } else { (v as f32).clamp(-f32::MAX, f32::MAX) };
    let lerp = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        let t = f64::from(t);
        std::array::from_fn(|i| fin(f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * t))
    };
    let tetra = |c0: [f32; 3], c1: [f32; 3], c2: [f32; 3], c3: [f32; 3], w: [f32; 3]| -> [f32; 3] {
        let (w1, w2, w3) = (f64::from(w[0]), f64::from(w[1]), f64::from(w[2]));
        std::array::from_fn(|i| {
            let (v0, v1, v2, v3) = (f64::from(c0[i]), f64::from(c1[i]), f64::from(c2[i]), f64::from(c3[i]));
            fin(v0 + w1 * (v1 - v0) + w2 * (v2 - v1) + w3 * (v3 - v2))
        })
    };
    let c000 = at(lo[0], lo[1], lo[2]);
    let c111 = at(hi[0], hi[1], hi[2]);
    match mode {
        LutInterpolation::Trilinear => {
            let c00 = lerp(c000, at(hi[0], lo[1], lo[2]), f[0]);
            let c10 = lerp(at(lo[0], hi[1], lo[2]), at(hi[0], hi[1], lo[2]), f[0]);
            let c01 = lerp(at(lo[0], lo[1], hi[2]), at(hi[0], lo[1], hi[2]), f[0]);
            let c11 = lerp(at(lo[0], hi[1], hi[2]), c111, f[0]);
            lerp(lerp(c00, c10, f[1]), lerp(c01, c11, f[1]), f[2])
        }
        LutInterpolation::Tetrahedral => {
            let [fr, fg, fb] = f;
            if fr >= fg {
                if fg >= fb {
                    tetra(c000, at(hi[0], lo[1], lo[2]), at(hi[0], hi[1], lo[2]), c111, [fr, fg, fb])
                } else if fr >= fb {
                    tetra(c000, at(hi[0], lo[1], lo[2]), at(hi[0], lo[1], hi[2]), c111, [fr, fb, fg])
                } else {
                    tetra(c000, at(lo[0], lo[1], hi[2]), at(hi[0], lo[1], hi[2]), c111, [fb, fr, fg])
                }
            } else if fb > fg {
                tetra(c000, at(lo[0], lo[1], hi[2]), at(lo[0], hi[1], hi[2]), c111, [fb, fg, fr])
            } else if fb > fr {
                tetra(c000, at(lo[0], hi[1], lo[2]), at(lo[0], hi[1], hi[2]), c111, [fg, fb, fr])
            } else {
                tetra(c000, at(lo[0], hi[1], lo[2]), at(hi[0], hi[1], lo[2]), c111, [fg, fr, fb])
            }
        }
    }
}

#[test]
fn unit_domain_fast_path_and_offset_sampling_match_reference_bit_exact() {
    let make_lut = |size: u32, dmin: [f32; 3], dmax: [f32; 3]| {
        let n = size as usize;
        let mut data = Vec::with_capacity(n * n * n);
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let i = (r + n * (g + n * b)) as f32;
                    data.push([
                        if r == 0 && g == 0 && b == 0 { -0.0 } else { (i * 0.29).sin() * 1.4 },
                        (i * 0.53).cos() * 1.1 + 0.2,
                        (i * 0.17).sin() * 0.8 + (r as f32 - b as f32) * 0.15,
                    ]);
                }
            }
        }
        Lut3d::from_rgb_data(size, dmin, dmax, data).expect("lut")
    };
    let luts = [
        make_lut(2, [0.0; 3], [1.0; 3]),
        make_lut(2, [-0.0; 3], [1.0; 3]),
        make_lut(5, [0.0; 3], [1.0; 3]),
        make_lut(5, [-0.25, 0.0, -0.0], [1.5, 1.0, 1.0]),
        make_lut(5, [-2.0, 0.1, 10.0], [3.0, 0.9, 50.0]),
        make_lut(2, [-f32::MAX; 3], [f32::MAX; 3]),
        make_lut(MAX_LUT_SIZE, [0.0; 3], [1.0; 3]),
    ];
    let probes = [
        [0.0f32, 0.0, 0.0],
        [-0.0, -0.0, -0.0],
        [-0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 0.5],
        [1.0, 1.0, 1.0],
        [f32::from_bits(1), -f32::from_bits(1), f32::MIN_POSITIVE],
        [0.71, 0.43, 0.19],
        [0.73, 0.17, 0.47],
        [0.41, 0.13, 0.83],
        [0.11, 0.37, 0.89],
        [0.19, 0.79, 0.53],
        [0.49, 0.81, 0.17],
        [0.5, 0.5, 0.5],
        [0.5, 0.5, 0.2],
        [0.2, 0.5, 0.5],
        [0.5, 0.2, 0.5],
        [-10.0, 10.0, 0.25],
        [f32::from_bits(0x3f7f_ffff); 3],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
        [f32::INFINITY, f32::NAN, -0.0],
    ];
    for (li, lut) in luts.iter().enumerate() {
        for &rgb in &probes {
            for mode in [LutInterpolation::Trilinear, LutInterpolation::Tetrahedral] {
                let got = lut.sample(rgb, mode);
                let exp = sample_lut_ref(lut, rgb, mode);
                assert_eq!(
                    got.map(f32::to_bits),
                    exp.map(f32::to_bits),
                    "lut[{li}] size={} mode={mode:?} rgb={rgb:?}",
                    lut.size()
                );
            }
        }
    }
}
