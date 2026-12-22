//! Bit-exact parity tests for in-place and shared `feOffset`, tiled unzeroed `source_alpha` and
//! `Pixmap::from_straight_rgba`, and fast-path `feColorMatrix` / `feComposite` helpers.

use crate::blit::pixmap::{BlendMode, Pixmap, premul_rgba};
use crate::compile::defs::Units;
use crate::compile::{
    ColorInterp, ColorMatrixOp, CompositeOp, FilterInput, FilterPlan, FilterPrim, FilterPrimKind,
};
use crate::geom::Transform;
use crate::limits::CompileBudget;

use super::{FilterExecState, ops};

const REF_IDENTITY: [f32; 20] = [
    1.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0, 0.0,
];

fn must_ok<T, E: std::fmt::Debug>(res: Result<T, E>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => panic!("unexpected filter ops test error: {e:?}"),
    }
}

fn must_some<T>(opt: Option<T>) -> T {
    match opt {
        Some(v) => v,
        None => panic!("unexpected None in filter ops test"),
    }
}

fn ref_clamp01(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

fn ref_resolve_matrix(op: &ColorMatrixOp) -> [f32; 20] {
    match op {
        ColorMatrixOp::Matrix(mat) => {
            if mat.iter().all(|v| v.is_finite()) { *mat } else { REF_IDENTITY }
        }
        ColorMatrixOp::Saturate(s) => {
            let s = *s;
            if !s.is_finite() {
                REF_IDENTITY
            } else {
                [
                    0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                    0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                    0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
                    0.0, 0.0, 0.0, 1.0, 0.0,
                ]
            }
        }
        ColorMatrixOp::HueRotate(deg) => {
            if !deg.is_finite() {
                REF_IDENTITY
            } else {
                let rad = deg.to_radians();
                let (sin, cos) = rad.sin_cos();
                if !rad.is_finite() || !sin.is_finite() || !cos.is_finite() {
                    REF_IDENTITY
                } else {
                    [
                        0.213 + cos * 0.787 - sin * 0.213, 0.715 - cos * 0.715 - sin * 0.715, 0.072 - cos * 0.072 + sin * 0.928, 0.0, 0.0,
                        0.213 - cos * 0.213 + sin * 0.143, 0.715 + cos * 0.285 + sin * 0.140, 0.072 - cos * 0.072 - sin * 0.283, 0.0, 0.0,
                        0.213 - cos * 0.213 - sin * 0.787, 0.715 - cos * 0.715 + sin * 0.715, 0.072 + cos * 0.928 + sin * 0.072, 0.0, 0.0,
                        0.0, 0.0, 0.0, 1.0, 0.0,
                    ]
                }
            }
        }
        ColorMatrixOp::LuminanceToAlpha => [
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.2126, 0.7152, 0.0722, 0.0, 0.0,
        ],
    }
}

fn ref_color_matrix_pixel(s: [u8; 4], m: &[f32; 20]) -> [u8; 4] {
    let a = f32::from(s[3]) / 255.0;
    let (r, g, b) = if s[3] > 0 {
        let inv = 1.0 / (255.0 * a);
        (f32::from(s[0]) * inv, f32::from(s[1]) * inv, f32::from(s[2]) * inv)
    } else {
        (0.0, 0.0, 0.0)
    };
    let nr = ref_clamp01(m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4]);
    let ng = ref_clamp01(m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9]);
    let nb = ref_clamp01(m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14]);
    let na = ref_clamp01(m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19]);
    [
        ((nr * na) * 255.0).round() as u8,
        ((ng * na) * 255.0).round() as u8,
        ((nb * na) * 255.0).round() as u8,
        (na * 255.0).round() as u8,
    ]
}

fn ref_composite_pixel(s1: [u8; 4], s2: [u8; 4], op: CompositeOp) -> [u8; 4] {
    let a1 = f32::from(s1[3]) / 255.0;
    let a2 = f32::from(s2[3]) / 255.0;
    let mut px = [0u8; 4];
    for c in 0..4 {
        let c1 = f32::from(s1[c]) / 255.0;
        let c2 = f32::from(s2[c]) / 255.0;
        let v = match op {
            CompositeOp::Over => c1 + c2 * (1.0 - a1),
            CompositeOp::In => c1 * a2,
            CompositeOp::Out => c1 * (1.0 - a2),
            CompositeOp::Atop => c1 * a2 + c2 * (1.0 - a1),
            CompositeOp::Xor => c1 * (1.0 - a2) + c2 * (1.0 - a1),
            CompositeOp::Lighter => c1 + c2,
            CompositeOp::Arithmetic { k1, k2, k3, k4 } => {
                let f = |k: f32| if k.is_finite() { k } else { 0.0 };
                f(k1) * c1 * c2 + f(k2) * c1 + f(k3) * c2 + f(k4)
            }
        };
        px[c] = (ref_clamp01(v) * 255.0).round() as u8;
    }
    let a = px[3];
    [px[0].min(a), px[1].min(a), px[2].min(a), a]
}

fn sample_pattern(w: u32, h: u32) -> Pixmap {
    let mut raw = Vec::with_capacity((w * h * 4) as usize);
    for idx in 0..(w * h) {
        let k = idx as u8;
        let px = match idx % 6 {
            0 => [0, 0, 0, 0],
            1 => [200u8.wrapping_add(k), 100, 50, 0],
            2 => [220, 180u8.wrapping_sub(k), 90, 64],
            3 => [k.wrapping_mul(17), k.wrapping_mul(31), k.wrapping_mul(53), 255],
            4 => premul_rgba(k.wrapping_mul(73), 255 - k, k.wrapping_mul(29), 128),
            _ => premul_rgba(255, k.wrapping_mul(41), 17, 1 + (k % 254)),
        };
        raw.extend_from_slice(&px);
    }
    must_some(Pixmap::from_premul_vec(w, h, raw))
}

#[test]
fn fe_offset_in_place_and_shared_match_composite_reference() {
    for (w, h) in [(1u32, 1u32), (1, 4), (4, 1), (5, 4), (7, 6)] {
        let src = sample_pattern(w, h);
        let (wf, hf) = (w as f32, h as f32);
        let xs = [
            0.0, -0.0, 0.49, -0.49, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5,
            wf - 1.0, -(wf - 1.0), wf, -wf, wf + 5.0, -(wf + 5.0),
            f32::MAX, f32::MIN,
        ];
        let ys = [
            0.0, -0.0, 0.49, -0.49, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5,
            hf - 1.0, -(hf - 1.0), hf, -hf, hf + 5.0, -(hf + 5.0),
            f32::MAX, f32::MIN,
        ];
        for &dy in &ys {
            for &dx in &xs {
                let mut want = must_some(Pixmap::new(w, h));
                want.composite_pixmap(&src, dx.round() as i32, dy.round() as i32, 1.0, BlendMode::Normal);
                let out = must_ok(ops::fe_offset(&src, dx, dy));
                assert_eq!(out, want, "fe_offset mismatch at {w}x{h} ({dx}, {dy})");
                let mut in_place = src.clone();
                ops::fe_offset_in_place(&mut in_place, dx, dy);
                assert_eq!(in_place, want, "fe_offset_in_place mismatch at {w}x{h} ({dx}, {dy})");
            }
        }
        // Non-finite offsets preserve pixels verbatim, including malformed transparent RGB.
        for (dx, dy) in [
            (f32::NAN, 0.0),
            (0.0, f32::NAN),
            (f32::INFINITY, 1.0),
            (1.0, f32::NEG_INFINITY),
        ] {
            assert_eq!(must_ok(ops::fe_offset(&src, dx, dy)), src);
            let mut in_place = src.clone();
            ops::fe_offset_in_place(&mut in_place, dx, dy);
            assert_eq!(in_place, src);
        }
    }
}

#[test]
fn source_alpha_and_from_straight_rgba_match_across_tile_boundaries() {
    assert!(Pixmap::from_straight_rgba(0, 1, &[]).is_none());
    assert!(Pixmap::from_straight_rgba(1, 0, &[]).is_none());
    assert!(Pixmap::from_straight_rgba(2, 2, &[0; 12]).is_none());
    assert!(Pixmap::from_straight_rgba(2, 2, &[0; 20]).is_none());
    assert!(Pixmap::from_straight_rgba(u32::MAX, u32::MAX, &[]).is_none());

    // Span below, equal to, and above the 1024-byte (256-pixel) stack tile size.
    for (w, h) in [(1u32, 1u32), (17, 15), (16, 16), (257, 1), (23, 23), (33, 32)] {
        let count = (w * h) as usize;
        let mut straight = Vec::with_capacity(count * 4);
        let mut want_premul = Vec::with_capacity(count * 4);
        let mut want_alpha = Vec::with_capacity(count * 4);
        for i in 0..count {
            let r = (i.wrapping_mul(37) + 11) as u8;
            let g = (i.wrapping_mul(73) + 29) as u8;
            let b = (i.wrapping_mul(131) + 53) as u8;
            let a = match i % 5 {
                0 => 0,
                1 => 255,
                2 => 1,
                3 => 128,
                _ => ((i % 254) + 1) as u8,
            };
            straight.extend_from_slice(&[r, g, b, a]);
            want_premul.extend_from_slice(&premul_rgba(r, g, b, a));
            want_alpha.extend_from_slice(&[0, 0, 0, a]);
        }
        let pm = must_some(Pixmap::from_straight_rgba(w, h, &straight));
        assert_eq!(pm.data(), want_premul.as_slice(), "from_straight_rgba mismatch at {w}x{h}");

        let raw_src = must_some(Pixmap::from_premul_vec(w, h, straight));
        let sa = must_ok(ops::source_alpha(&raw_src));
        assert_eq!(sa.data(), want_alpha.as_slice(), "source_alpha mismatch at {w}x{h}");
    }
}

#[test]
fn fe_color_matrix_fast_paths_match_reference() {
    let inv_const = 1.0f32 / 255.0;
    let inv_opaque = 1.0f32 / (255.0 * (255.0f32 / 255.0));
    assert_eq!(inv_const.to_bits(), inv_opaque.to_bits());

    let alphas = [0u8, 1, 64, 128, 254, 255];
    let mut raw = Vec::with_capacity(256 * alphas.len() * 4);
    for &a in &alphas {
        for c in 0..=255u8 {
            raw.extend_from_slice(&[c, 255 - c, c.wrapping_mul(3).wrapping_add(a), a]);
        }
    }
    let src = must_some(Pixmap::from_premul_vec(256, alphas.len() as u32, raw));

    let opaque_preserves_with_offsets = [
        0.3, 0.59, 0.11, 0.3, 0.7,
        -0.2, 0.9, 0.15, 0.1, -0.05,
        0.1, -0.1, 1.1, -0.2, 0.25,
        -0.0, 0.0, -0.0, 1.0, -0.0,
    ];
    let nonzero_alpha_offset = [
        0.6, 0.2, 0.1, 0.05, 0.2,
        0.1, 0.5, 0.2, 0.0, 0.3,
        0.0, 0.1, 0.4, 0.1, 0.4,
        0.1, -0.05, 0.05, 0.5, 0.35,
    ];
    let alpha_row_changes = [
        0.8, 0.1, 0.1, 0.0, 0.0,
        0.1, 0.8, 0.1, 0.0, 0.0,
        0.1, 0.1, 0.8, 0.0, 0.0,
        0.2, 0.3, 0.1, 0.4, 0.0,
    ];
    let cm_ops = [
        ColorMatrixOp::LuminanceToAlpha,
        ColorMatrixOp::Matrix(REF_IDENTITY),
        ColorMatrixOp::Matrix(opaque_preserves_with_offsets),
        ColorMatrixOp::Matrix(nonzero_alpha_offset),
        ColorMatrixOp::Matrix(alpha_row_changes),
        ColorMatrixOp::Matrix([f32::INFINITY; 20]),
        ColorMatrixOp::Saturate(0.0),
        ColorMatrixOp::Saturate(0.35),
        ColorMatrixOp::Saturate(1.0),
        ColorMatrixOp::Saturate(2.5),
        ColorMatrixOp::Saturate(f32::NAN),
        ColorMatrixOp::HueRotate(0.0),
        ColorMatrixOp::HueRotate(45.0),
        ColorMatrixOp::HueRotate(180.0),
        ColorMatrixOp::HueRotate(270.0),
        ColorMatrixOp::HueRotate(-33.5),
        ColorMatrixOp::HueRotate(f32::INFINITY),
    ];

    for op in &cm_ops {
        let m = ref_resolve_matrix(op);
        let out = must_ok(ops::fe_color_matrix(&src, op));
        let mut in_place = src.clone();
        ops::fe_color_matrix_in_place(&mut in_place, op);
        assert_eq!(in_place, out, "color matrix in-place/alloc mismatch for {op:?}");
        for (got, s) in out.data().chunks_exact(4).zip(src.data().chunks_exact(4)) {
            let want = ref_color_matrix_pixel([s[0], s[1], s[2], s[3]], &m);
            assert_eq!(got, want.as_slice(), "color matrix ref mismatch for {op:?} on {s:?}");
        }
    }
}

#[test]
fn fe_composite_fast_paths_match_reference() {
    let palette: [[u8; 4]; 10] = [
        [0, 0, 0, 0],
        [255, 0, 128, 0],
        [0, 1, 0, 0],
        [255, 128, 64, 100],
        [1, 1, 1, 1],
        [64, 128, 32, 128],
        [127, 254, 128, 254],
        [10, 20, 30, 255],
        [200, 150, 100, 255],
        [255, 255, 255, 255],
    ];
    let n = palette.len() as u32;
    let mut raw1 = Vec::with_capacity((n * n * 4) as usize);
    let mut raw2 = Vec::with_capacity((n * n * 4) as usize);
    for &p1 in &palette {
        for &p2 in &palette {
            raw1.extend_from_slice(&p1);
            raw2.extend_from_slice(&p2);
        }
    }
    let pm1 = must_some(Pixmap::from_premul_vec(n, n, raw1));
    let pm2 = must_some(Pixmap::from_premul_vec(n, n, raw2));
    let short = must_some(Pixmap::from_premul_vec(2, 1, vec![0, 0, 0, 0, 50, 100, 150, 200]));

    let comp_ops = [
        CompositeOp::Over,
        CompositeOp::In,
        CompositeOp::Out,
        CompositeOp::Atop,
        CompositeOp::Xor,
        CompositeOp::Lighter,
        CompositeOp::Arithmetic { k1: 0.5, k2: 0.25, k3: 0.25, k4: 0.0 },
        CompositeOp::Arithmetic { k1: 0.2, k2: 0.3, k3: 0.4, k4: 0.3 },
        CompositeOp::Arithmetic { k1: 1.0, k2: -0.5, k3: -0.5, k4: -0.5 },
        CompositeOp::Arithmetic { k1: 0.0, k2: 0.0, k3: 0.0, k4: 1.5 },
        CompositeOp::Arithmetic {
            k1: f32::NAN, k2: f32::INFINITY, k3: f32::NEG_INFINITY, k4: f32::NAN,
        },
    ];
    for (a, b) in [(&pm1, &pm2), (&pm1, &short), (&short, &pm2)] {
        for op in comp_ops {
            let out = must_ok(ops::fe_composite(a, b, op));
            let mut in_place = a.clone();
            ops::fe_composite_in_place(&mut in_place, b, op);
            assert_eq!(in_place, out, "composite in-place/alloc mismatch for {op:?}");
            let common = a.data().len().min(b.data().len());
            for (got, (s1, s2)) in out.data()[..common]
                .chunks_exact(4)
                .zip(a.data()[..common].chunks_exact(4).zip(b.data()[..common].chunks_exact(4)))
            {
                let want = ref_composite_pixel(
                    [s1[0], s1[1], s1[2], s1[3]],
                    [s2[0], s2[1], s2[2], s2[3]],
                    op,
                );
                assert_eq!(got, want.as_slice(), "composite ref mismatch for {op:?} on {s1:?} {s2:?}");
            }
            assert!(out.data()[common..].iter().all(|&byte| byte == 0));
        }
    }

    // Exhaustive 256 x 256 sweep for `Lighter` saturating-add fast path.
    let mut l1 = Vec::with_capacity(256 * 256 * 4);
    let mut l2 = Vec::with_capacity(256 * 256 * 4);
    for c1 in 0..=255u8 {
        for c2 in 0..=255u8 {
            l1.extend_from_slice(&[c1, 255 - c1, c1 / 2, 255]);
            l2.extend_from_slice(&[c2, c2 / 2, 255 - c2, c2]);
        }
    }
    let lp1 = must_some(Pixmap::from_premul_vec(256, 256, l1));
    let lp2 = must_some(Pixmap::from_premul_vec(256, 256, l2));
    let lout = must_ok(ops::fe_composite(&lp1, &lp2, CompositeOp::Lighter));
    for (got, (s1, s2)) in lout
        .data()
        .chunks_exact(4)
        .zip(lp1.data().chunks_exact(4).zip(lp2.data().chunks_exact(4)))
    {
        let want = ref_composite_pixel(
            [s1[0], s1[1], s1[2], s1[3]],
            [s2[0], s2[1], s2[2], s2[3]],
            CompositeOp::Lighter,
        );
        assert_eq!(got, want.as_slice());
    }
}

fn make_plan(prims: Vec<FilterPrim>) -> FilterPlan {
    FilterPlan {
        region_user: None,
        owner_ctm: Transform::IDENTITY,
        primitive_units: Units::UserSpaceOnUse,
        owner_bbox: None,
        prims,
    }
}

#[test]
fn filter_exec_offset_reuses_dead_plane_and_preserves_shared() {
    let src = sample_pattern(3, 3);
    let plane = src.data().len() as u64;

    // Dead `Previous` plane (cloned verbatim by identity blur, keeping malformed alpha=0 RGB) is
    // shifted in place with zero extra allocation and cleared transparent RGB.
    let reuse_plan = make_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::SourceGraphic,
                std_x: 0.0,
                std_y: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset { input: FilterInput::Previous, dx: 1.0, dy: -1.0 },
            result: None,
            interp: ColorInterp::LinearRgb,
        },
    ]);
    let mut b = CompileBudget::root();
    b.max_alloc_bytes = plane;
    let out = must_some(
        must_ok(Box::new(FilterExecState::new(src.clone(), &reuse_plan, Transform::IDENTITY, [3.0, 3.0])).step(&mut b)).ok(),
    );
    assert_eq!(out, must_ok(ops::fe_offset(&src, 1.0, -1.0)));
    assert_eq!((b.peak_alloc_bytes, b.alloc_bytes_used, b.live_alloc_bytes), (plane, plane, 0));

    // Single-use `SourceAlpha` is also reused in place by `Offset` (1 plane total).
    let sa_plan = make_plan(vec![FilterPrim {
        kind: FilterPrimKind::Offset { input: FilterInput::SourceAlpha, dx: -1.0, dy: 1.0 },
        result: None,
        interp: ColorInterp::SRgb,
    }]);
    let mut b_sa = CompileBudget::root();
    b_sa.max_alloc_bytes = plane;
    let sa_out = must_some(
        must_ok(Box::new(FilterExecState::new(src.clone(), &sa_plan, Transform::IDENTITY, [3.0, 3.0])).step(&mut b_sa)).ok(),
    );
    assert_eq!(sa_out, must_ok(ops::fe_offset(&must_ok(ops::source_alpha(&src)), -1.0, 1.0)));
    assert_eq!((b_sa.peak_alloc_bytes, b_sa.alloc_bytes_used, b_sa.live_alloc_bytes), (plane, plane, 0));

    // Shared `Named("s")` stays intact when shifted into a discarded branch, then is reused.
    let shared_plan = make_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::Flood { color: [20, 40, 60, 255] },
            result: Some("s".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset { input: FilterInput::Previous, dx: 2.0, dy: 2.0 },
            result: None,
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset { input: FilterInput::Named("s".into()), dx: 0.0, dy: 0.0 },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut b_sh = CompileBudget::root();
    b_sh.max_alloc_bytes = plane * 2;
    let sh_out = must_some(
        must_ok(Box::new(FilterExecState::new(src, &shared_plan, Transform::IDENTITY, [3.0, 3.0])).step(&mut b_sh)).ok(),
    );
    assert_eq!(sh_out.data(), [20u8, 40, 60, 255].repeat(9).as_slice());
    assert_eq!((b_sh.peak_alloc_bytes, b_sh.alloc_bytes_used, b_sh.live_alloc_bytes), (plane * 2, plane * 2, 0));
}
