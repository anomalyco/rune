//! Deep unit tests for Rune's first-party `#![forbid(unsafe_code)]` ICC v2/v4 engine
//! (`crates/rune-image/src/icc/`): RGB & Gray profiles, parametric curves 0–4, `curv` identity/gamma/LUT,
//! Bradford chromatic adaptation (`wtpt`/`chad`), `A2B0`/`A2B1` `mft1`/`mft2`/`mAB ` 3D tetrahedral
//! CLUT interpolation (`XYZ ` and `Lab ` PCS), `F32Transform`, and hostile/malformed profile rejection.
#![forbid(unsafe_code)]

use crate::ColorGamut;
use crate::icc::math::{
    D50_XYZ, D65_XY, bradford_adapt, colorants_to_xyz_d50, mat3_mul, mat3_to_f32, mat3_vec,
    rgb_to_xyz_d50, xy_to_xyz, xyz_d50_to_display_p3, xyz_d50_to_lab, xyz_d50_to_srgb,
};
use crate::icc::parse::{Intent, ToneCurve, parse_profile};
use crate::icc::transform::{
    CompiledTransform, F32Transform, GrayTransform, TargetSpace, build_inverse_trc_lut,
};
use crate::icc::{RgbaColorAction, Transform, classify_rgba};
use crate::test_fixtures::{
    assemble_icc, assemble_icc_v2, encode_chad_tag, encode_curv_gamma_tag,
    encode_curv_identity_tag, encode_curv_lut_tag, encode_para_tag, encode_xyz_tag,
    icc_adobe_rgb, icc_bt2020, icc_dci_p3, icc_display_p3, icc_gray_gamma, icc_linear_srgb,
    icc_prophoto, icc_srgb,
};

fn build_mft1_rgb_profile(pcs: &[u8; 4], grid: u8, eval_grid: impl Fn(f32, f32, f32) -> [u8; 3]) -> Vec<u8> {
    let mut tag = Vec::new();
    tag.extend_from_slice(b"mft1");
    tag.extend_from_slice(&[0u8; 4]);
    tag.push(3); // in_ch
    tag.push(3); // out_ch
    tag.push(grid);
    tag.push(0);
    // Identity 3x3 matrix
    for i in 0..9 {
        let v = if i % 4 == 0 { 0x0001_0000i32 } else { 0 };
        tag.extend_from_slice(&v.to_be_bytes());
    }
    // 3 identity input tables (256 bytes each)
    for _ in 0..3 {
        for i in 0..=255u8 {
            tag.push(i);
        }
    }
    // CLUT (grid^3 * 3 bytes)
    let denom = f32::from(grid - 1);
    for ir in 0..grid {
        for ig in 0..grid {
            for ib in 0..grid {
                let rgb = eval_grid(f32::from(ir) / denom, f32::from(ig) / denom, f32::from(ib) / denom);
                tag.extend_from_slice(&rgb);
            }
        }
    }
    // 3 identity output tables (256 bytes each)
    for _ in 0..3 {
        for i in 0..=255u8 {
            tag.push(i);
        }
    }
    let wp = encode_xyz_tag(D50_XYZ);
    assemble_icc(b"RGB ", pcs, &[(b"wtpt", &wp), (b"A2B0", &tag)])
}

fn build_mft2_rgb_profile(pcs: &[u8; 4], grid: u8, eval_grid: impl Fn(f32, f32, f32) -> [u16; 3]) -> Vec<u8> {
    let mut tag = Vec::new();
    tag.extend_from_slice(b"mft2");
    tag.extend_from_slice(&[0u8; 4]);
    tag.push(3);
    tag.push(3);
    tag.push(grid);
    tag.push(0);
    for i in 0..9 {
        let v = if i % 4 == 0 { 0x0001_0000i32 } else { 0 };
        tag.extend_from_slice(&v.to_be_bytes());
    }
    tag.extend_from_slice(&2u16.to_be_bytes()); // in_entries = 2 (identity)
    tag.extend_from_slice(&2u16.to_be_bytes()); // out_entries = 2 (identity)
    for _ in 0..3 {
        tag.extend_from_slice(&0u16.to_be_bytes());
        tag.extend_from_slice(&65535u16.to_be_bytes());
    }
    let denom = f32::from(grid - 1);
    for ir in 0..grid {
        for ig in 0..grid {
            for ib in 0..grid {
                let vals = eval_grid(f32::from(ir) / denom, f32::from(ig) / denom, f32::from(ib) / denom);
                for v in vals {
                    tag.extend_from_slice(&v.to_be_bytes());
                }
            }
        }
    }
    for _ in 0..3 {
        tag.extend_from_slice(&0u16.to_be_bytes());
        tag.extend_from_slice(&65535u16.to_be_bytes());
    }
    let wp = encode_xyz_tag(D50_XYZ);
    assemble_icc(b"RGB ", pcs, &[(b"wtpt", &wp), (b"A2B0", &tag)])
}

fn build_mab_rgb_profile(pcs: &[u8; 4], grid: [u8; 3], eval_grid: impl Fn(f32, f32, f32) -> [u16; 3]) -> Vec<u8> {
    let id_curve = encode_curv_identity_tag();
    let b_curves: Vec<u8> = [id_curve.as_slice(), id_curve.as_slice(), id_curve.as_slice()].concat();
    let a_curves = b_curves.clone();

    let mut clut = Vec::new();
    let mut grid_hdr = [0u8; 16];
    grid_hdr[0] = grid[0];
    grid_hdr[1] = grid[1];
    grid_hdr[2] = grid[2];
    clut.extend_from_slice(&grid_hdr);
    clut.push(2); // 16-bit precision
    clut.extend_from_slice(&[0u8; 3]);
    for ir in 0..grid[0] {
        for ig in 0..grid[1] {
            for ib in 0..grid[2] {
                let vals = eval_grid(
                    f32::from(ir) / f32::from(grid[0] - 1),
                    f32::from(ig) / f32::from(grid[1] - 1),
                    f32::from(ib) / f32::from(grid[2] - 1),
                );
                for v in vals {
                    clut.extend_from_slice(&v.to_be_bytes());
                }
            }
        }
    }
    while clut.len() % 4 != 0 {
        clut.push(0);
    }

    let b_off = 32u32;
    let clut_off = b_off + b_curves.len() as u32;
    let a_off = clut_off + clut.len() as u32;

    let mut tag = Vec::new();
    tag.extend_from_slice(b"mAB ");
    tag.extend_from_slice(&[0u8; 4]);
    tag.push(3);
    tag.push(3);
    tag.extend_from_slice(&[0u8; 2]);
    tag.extend_from_slice(&b_off.to_be_bytes());
    tag.extend_from_slice(&0u32.to_be_bytes()); // matrix omitted
    tag.extend_from_slice(&0u32.to_be_bytes()); // m curves omitted
    tag.extend_from_slice(&clut_off.to_be_bytes());
    tag.extend_from_slice(&a_off.to_be_bytes());
    tag.extend_from_slice(&b_curves);
    tag.extend_from_slice(&clut);
    tag.extend_from_slice(&a_curves);

    let wp = encode_xyz_tag(D50_XYZ);
    assemble_icc(b"RGB ", pcs, &[(b"wtpt", &wp), (b"A2B0", &tag)])
}

#[test]
fn prophoto_rgb_and_wide_gamut_profiles_convert_accurately_to_srgb() {
    // ProPhoto RGB mid-tone neutral (128, 128, 128) has gamma 1.8 -> linear (128/255)^1.8 = 0.2896
    // -> sRGB encode ~ 146.
    let prophoto = icc_prophoto();
    assert!(matches!(classify_rgba(Some(&prophoto), None), RgbaColorAction::Convert(_)));
    let tf = Transform::to_srgb(&prophoto).expect("ProPhoto RGB must build sRGB transform");
    let mut px = [128u8, 128, 128, 200, 255, 255, 255, 255, 0, 0, 0, 128];
    tf.apply_rgba(&mut px);
    assert!(px[0].abs_diff(146) <= 1 && px[0] == px[1] && px[1] == px[2] && px[3] == 200, "{px:?}");
    assert_eq!(&px[4..8], &[255, 255, 255, 255]);
    assert_eq!(&px[8..12], &[0, 0, 0, 128]);

    // Display P3, Adobe RGB, DCI-P3, BT.2020, Linear sRGB all compile cleanly.
    for profile in [icc_display_p3(), icc_adobe_rgb(), icc_dci_p3(), icc_bt2020(), icc_linear_srgb()] {
        assert!(Transform::to_srgb(&profile).is_some());
    }
}

#[test]
fn parametric_curves_types_0_through_4_evaluate_accurately() {
    let cases = [
        (ToneCurve::Parametric { kind: 0, params: [2.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] }, 0.5, 0.5f64.powf(2.2)),
        (ToneCurve::Parametric { kind: 1, params: [2.0, 0.9, 0.1, 0.0, 0.0, 0.0, 0.0] }, 0.5, (0.55f64).powf(2.0)),
        (ToneCurve::Parametric { kind: 2, params: [2.0, 0.8, 0.1, 0.05, 0.0, 0.0, 0.0] }, 0.5, (0.5f64).powf(2.0) + 0.05),
        (
            ToneCurve::Parametric { kind: 3, params: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0] },
            0.02,
            0.02 / 12.92,
        ),
        (
            ToneCurve::Parametric { kind: 4, params: [2.0, 0.9, 0.05, 0.2, 0.1, 0.02, 0.01] },
            0.05,
            0.2 * 0.05 + 0.01,
        ),
    ];
    for (curve, x, expected) in cases {
        let got = curve.eval(x);
        assert!((got - expected).abs() < 1e-6, "curve={curve:?} x={x} got={got} expected={expected}");
    }

    // Round-trip every parametric curve type through binary `para` tag parsing.
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    let r = encode_xyz_tag([m[0][0], m[1][0], m[2][0]]);
    let g = encode_xyz_tag([m[0][1], m[1][1], m[2][1]]);
    let b = encode_xyz_tag([m[0][2], m[1][2], m[2][2]]);
    let wp = encode_xyz_tag(D50_XYZ);
    let para_tags = [
        encode_para_tag(0, &[1.8]),
        encode_para_tag(1, &[2.0, 1.0, 0.0]),
        encode_para_tag(2, &[2.0, 1.0, 0.0, 0.0]),
        encode_para_tag(3, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045]),
        encode_para_tag(4, &[2.0, 0.95, 0.05, 0.1, 0.05, 0.0, 0.0]),
    ];
    for tag in &para_tags {
        let prof = assemble_icc(
            b"RGB ",
            b"XYZ ",
            &[(b"wtpt", &wp), (b"rXYZ", &r), (b"gXYZ", &g), (b"bXYZ", &b), (b"rTRC", tag), (b"gTRC", tag), (b"bTRC", tag)],
        );
        assert!(parse_profile(&prof).is_some());
    }
}

#[test]
fn unadapted_v2_rgb_profile_applies_bradford_chromatic_adaptation_to_d50() {
    // Build a genuine ICC v2.1 (0x0210_0000) unadapted Adobe RGB matrix (columns sum to D65
    // instead of D50) with non-D50 `wtpt = D65` and NO `chad` tag.
    let d65 = xy_to_xyz(D65_XY.0, D65_XY.1).unwrap();
    let d50_to_d65 = bradford_adapt(D50_XYZ, d65).unwrap();
    let adobe_d50 = rgb_to_xyz_d50((0.64, 0.33), (0.21, 0.71), (0.15, 0.06), D65_XY).unwrap();
    let adobe_unadapted_d65 = mat3_mul(d50_to_d65, adobe_d50);

    let r = encode_xyz_tag([adobe_unadapted_d65[0][0], adobe_unadapted_d65[1][0], adobe_unadapted_d65[2][0]]);
    let g = encode_xyz_tag([adobe_unadapted_d65[0][1], adobe_unadapted_d65[1][1], adobe_unadapted_d65[2][1]]);
    let b = encode_xyz_tag([adobe_unadapted_d65[0][2], adobe_unadapted_d65[1][2], adobe_unadapted_d65[2][2]]);
    let wp = encode_xyz_tag(d65);
    let gamma_trc = encode_curv_gamma_tag(563.0 / 256.0);

    let unadapted_v2 = assemble_icc_v2(
        b"RGB ",
        b"XYZ ",
        &[
            (b"wtpt", &wp),
            (b"rXYZ", &r),
            (b"gXYZ", &g),
            (b"bXYZ", &b),
            (b"rTRC", &gamma_trc),
            (b"gTRC", &gamma_trc),
            (b"bTRC", &gamma_trc),
        ],
    );
    assert_eq!(&unadapted_v2[8..12], &0x0210_0000u32.to_be_bytes());
    // Must build a live Some(Transform) (not fallback None) and match D50-adapted Adobe RGB.
    let tf = Transform::to_srgb(&unadapted_v2)
        .expect("genuine ICC v2.1 unadapted Adobe RGB must compile a non-None transform");
    let mut px = [200u8, 120, 60, 255, 128, 128, 128, 255, 255, 255, 255, 255];
    tf.apply_rgba(&mut px);
    assert_eq!(&px[0..4], &[224, 121, 53, 255], "v2.1 Bradford adaptation must match Adobe RGB");
    // Mid-gray and white remain strictly neutral after D65->D50 Bradford adaptation.
    assert!(px[4] == px[5] && px[5] == px[6], "neutral gray must not tint: {:?}", &px[4..8]);
    assert_eq!(&px[8..12], &[255, 255, 255, 255]);

    let trc = encode_para_tag(3, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045]);

    // Also verify explicit `chad` tag parses cleanly on a Display P3 profile.
    let chad = encode_chad_tag(bradford_adapt(d65, D50_XYZ).unwrap());
    let p3_d50 = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY).unwrap();
    let pr = encode_xyz_tag([p3_d50[0][0], p3_d50[1][0], p3_d50[2][0]]);
    let pg = encode_xyz_tag([p3_d50[0][1], p3_d50[1][1], p3_d50[2][1]]);
    let pb = encode_xyz_tag([p3_d50[0][2], p3_d50[1][2], p3_d50[2][2]]);
    let p3_with_chad = assemble_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"wtpt", &wp),
            (b"chad", &chad),
            (b"rXYZ", &pr),
            (b"gXYZ", &pg),
            (b"bXYZ", &pb),
            (b"rTRC", &trc),
            (b"gTRC", &trc),
            (b"bTRC", &trc),
        ],
    );
    assert!(matches!(classify_rgba(Some(&p3_with_chad), None), RgbaColorAction::Keep(ColorGamut::DisplayP3)));
}

#[test]
fn grayscale_icc_profiles_convert_to_srgb_and_display_p3_via_gray_and_f32_transforms() {
    // Gamma 1.8 grayscale profile: 128/255 = 0.50196 -> 0.50196^1.8 = 0.2896 -> sRGB ~ 146.
    let gray18_bytes = icc_gray_gamma(1.8);
    let gray18 = parse_profile(&gray18_bytes).expect("parse gray gamma 1.8");
    let gt = GrayTransform::compile(&gray18, TargetSpace::Srgb).expect("compile gray -> sRGB");
    let rgba = gt.apply_gray_to_rgba(&[0, 128, 255]);
    assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
    assert!(rgba[4].abs_diff(146) <= 1 && rgba[4] == rgba[5] && rgba[5] == rgba[6] && rgba[7] == 255, "{rgba:?}");
    assert_eq!(&rgba[8..12], &[255, 255, 255, 255]);

    // Grayscale profile with 1D curv LUT (linear identity -> sRGB).
    let lut: Vec<u16> = (0..256).map(|i| (i * 257) as u16).collect();
    let ktrc = encode_curv_lut_tag(&lut);
    let wp = encode_xyz_tag(D50_XYZ);
    let gray_lin_bytes = assemble_icc(b"GRAY", b"XYZ ", &[(b"wtpt", &wp), (b"kTRC", &ktrc)]);
    let gray_lin = parse_profile(&gray_lin_bytes).expect("parse gray LUT");
    let gt_p3 = GrayTransform::compile(&gray_lin, TargetSpace::DisplayP3).expect("compile gray -> P3");
    let rgba_lin = gt_p3.apply_gray_to_rgba(&[128]);
    // Linear 128/255 (~0.502) -> sRGB/P3 encode ~ 188.
    assert!(rgba_lin[0].abs_diff(188) <= 1 && rgba_lin[3] == 255, "{rgba_lin:?}");

    // F32Transform: Gray gamma 1.8 -> sRGB RGB f32 (used by jxl-oxide CMS bridge).
    let srgb = parse_profile(&icc_srgb()).unwrap();
    let f32_tf = F32Transform::compile(&gray18, &srgb, Intent::RelativeColorimetric).unwrap();
    assert_eq!((f32_tf.num_input_channels(), f32_tf.num_output_channels()), (1, 3));
    let mut c0 = [0.0f32, 128.0 / 255.0, 1.0];
    let mut c1 = [0.0f32; 3];
    let mut c2 = [0.0f32; 3];
    f32_tf.transform_planar(&mut [&mut c0, &mut c1, &mut c2]);
    let mid = (c0[1] * 255.0).round() as u8;
    assert!(mid.abs_diff(146) <= 1 && (c0[1] - c1[1]).abs() < 1e-3 && (c1[1] - c2[1]).abs() < 1e-3);
}

#[test]
fn a2b0_mft1_mft2_and_mab_3d_tetrahedral_cluts_work_for_xyz_and_lab_pcs() {
    let p3_to_xyz = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY).unwrap();

    // 1. `mft1` (8-bit CLUT, XYZ PCS) encoding Display P3 -> D50 XYZ on a 9x9x9 grid.
    let mft1_bytes = build_mft1_rgb_profile(b"XYZ ", 9, |r, g, b| {
        let lin = [
            f64::from(rune_core::color::srgb_decode(r)),
            f64::from(rune_core::color::srgb_decode(g)),
            f64::from(rune_core::color::srgb_decode(b)),
        ];
        let xyz = mat3_vec(p3_to_xyz, lin);
        let to_u8 = |v: f64| ((v * 32768.0 / 65535.0) * 255.0).clamp(0.0, 255.0).round() as u8;
        [to_u8(xyz[0]), to_u8(xyz[1]), to_u8(xyz[2])]
    });
    let tf1 = Transform::to_srgb(&mft1_bytes).expect("mft1 XYZ transform");
    let mut px1 = [200u8, 120, 60, 255];
    tf1.apply_rgba(&mut px1);
    assert!(
        px1[0].abs_diff(213) <= 3 && px1[1].abs_diff(115) <= 3 && px1[2].abs_diff(42) <= 3 && px1[3] == 255,
        "mft1 XYZ Display P3 [200,120,60] -> {px1:?}",
    );

    // 2. `mft2` (16-bit CLUT, legacy v2 Lab PCS) encoding Display P3 -> D50 Lab on a 9x9x9 grid.
    let mft2_bytes = build_mft2_rgb_profile(b"Lab ", 9, |r, g, b| {
        let lin = [
            f64::from(rune_core::color::srgb_decode(r)),
            f64::from(rune_core::color::srgb_decode(g)),
            f64::from(rune_core::color::srgb_decode(b)),
        ];
        let xyz = mat3_vec(p3_to_xyz, lin);
        let lab = xyz_d50_to_lab([xyz[0] as f32, xyz[1] as f32, xyz[2] as f32]);
        let l16 = (lab[0] * 65280.0 / 100.0).clamp(0.0, 65535.0).round() as u16;
        let a16 = ((lab[1] + 128.0) * 256.0).clamp(0.0, 65535.0).round() as u16;
        let b16 = ((lab[2] + 128.0) * 256.0).clamp(0.0, 65535.0).round() as u16;
        [l16, a16, b16]
    });
    let tf2 = Transform::to_srgb(&mft2_bytes).expect("mft2 Lab transform");
    let mut px2 = [200u8, 120, 60, 255];
    tf2.apply_rgba(&mut px2);
    assert!(
        px2[0].abs_diff(213) <= 2 && px2[1].abs_diff(115) <= 2 && px2[2].abs_diff(42) <= 2 && px2[3] == 255,
        "mft2 Lab Display P3 [200,120,60] -> {px2:?}",
    );

    // 3. `mAB ` (v4 16-bit non-uniform 9x11x9 CLUT, v4 Lab PCS) encoding Display P3 -> D50 Lab.
    let mab_bytes = build_mab_rgb_profile(b"Lab ", [9, 11, 9], |r, g, b| {
        let lin = [
            f64::from(rune_core::color::srgb_decode(r)),
            f64::from(rune_core::color::srgb_decode(g)),
            f64::from(rune_core::color::srgb_decode(b)),
        ];
        let xyz = mat3_vec(p3_to_xyz, lin);
        let lab = xyz_d50_to_lab([xyz[0] as f32, xyz[1] as f32, xyz[2] as f32]);
        let l16 = (lab[0] * 65535.0 / 100.0).clamp(0.0, 65535.0).round() as u16;
        let a16 = ((lab[1] + 128.0) * 257.0).clamp(0.0, 65535.0).round() as u16;
        let b16 = ((lab[2] + 128.0) * 257.0).clamp(0.0, 65535.0).round() as u16;
        [l16, a16, b16]
    });
    let tf3 = Transform::to_srgb(&mab_bytes).expect("mAB Lab transform");
    let mut px3 = [200u8, 120, 60, 255];
    tf3.apply_rgba(&mut px3);
    assert!(
        px3[0].abs_diff(213) <= 2 && px3[1].abs_diff(115) <= 2 && px3[2].abs_diff(42) <= 2 && px3[3] == 255,
        "mAB Lab Display P3 [200,120,60] -> {px3:?}",
    );

    // 4. `mAB ` also works directly against Display P3 target classification.
    let mab_prof = parse_profile(&mab_bytes).unwrap();
    let to_p3 = CompiledTransform::compile_rgb(&mab_prof, TargetSpace::DisplayP3).unwrap();
    let mut check = [200u8, 120, 60];
    to_p3.apply_rgb_in_place(&mut check);
    assert!(check[0].abs_diff(200) <= 2 && check[1].abs_diff(120) <= 2 && check[2].abs_diff(60) <= 2, "{check:?}");
}

#[test]
fn hostile_and_malformed_clut_and_header_profiles_are_rejected_without_panicking() {
    // 1. Bad magic
    let mut bad_magic = icc_display_p3();
    bad_magic[36..40].copy_from_slice(b"NOPE");
    assert!(parse_profile(&bad_magic).is_none());

    // 2. Huge tag_count DoS
    let mut huge_tags = icc_display_p3();
    huge_tags[128..132].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(parse_profile(&huge_tags).is_none());

    // 3. Zero-grid and oversized-grid mft1 CLUT
    let mut bad_mft1 = vec![0u8; 48 + 768 + 768];
    bad_mft1[0..4].copy_from_slice(b"mft1");
    bad_mft1[8] = 3;
    bad_mft1[9] = 3;
    bad_mft1[10] = 255; // exceeds MAX_CLUT_GRID
    let wp = encode_xyz_tag(D50_XYZ);
    let hostile_prof = assemble_icc(b"RGB ", b"XYZ ", &[(b"wtpt", &wp), (b"A2B0", &bad_mft1)]);
    let parsed = parse_profile(&hostile_prof).unwrap();
    assert!(parsed.a2b0.is_none());
    assert!(Transform::to_srgb(&hostile_prof).is_none());

    // 4. Singular matrix (all zero colorants)
    let z = encode_xyz_tag([0.0, 0.0, 0.0]);
    let trc = encode_curv_identity_tag();
    let singular = assemble_icc(
        b"RGB ",
        b"XYZ ",
        &[(b"wtpt", &wp), (b"rXYZ", &z), (b"gXYZ", &z), (b"bXYZ", &z), (b"rTRC", &trc), (b"gTRC", &trc), (b"bTRC", &trc)],
    );
    assert!(Transform::to_srgb(&singular).is_none());

    // 5. Negative gamma in `para` tag
    let bad_para = encode_para_tag(0, &[-1.5]);
    let bad_para_prof = assemble_icc(
        b"RGB ",
        b"XYZ ",
        &[(b"wtpt", &wp), (b"rXYZ", &z), (b"gXYZ", &z), (b"bXYZ", &z), (b"rTRC", &bad_para), (b"gTRC", &bad_para), (b"bTRC", &bad_para)],
    );
    assert!(parse_profile(&bad_para_prof).is_none());
}
#[test]
fn cmyk_4d_a2b0_mft2_clut_transforms_accurately_for_jxl_cms() {
    // Build a 5x5x5x5 CMYK `mft2` A2B0 profile (XYZ PCS) mapping subtractive CMYK -> sRGB -> D50 XYZ.
    let srgb_to_xyz = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    let grid = 5usize;
    let mut tag = Vec::new();
    tag.extend_from_slice(b"mft2");
    tag.extend_from_slice(&[0u8; 4]);
    tag.push(4); // in_ch = CMYK
    tag.push(3); // out_ch = XYZ
    tag.push(grid as u8);
    tag.push(0);
    for i in 0..9 {
        let v = if i % 4 == 0 { 0x0001_0000i32 } else { 0 };
        tag.extend_from_slice(&v.to_be_bytes());
    }
    tag.extend_from_slice(&2u16.to_be_bytes()); // in_entries
    tag.extend_from_slice(&2u16.to_be_bytes()); // out_entries
    for _ in 0..4 {
        tag.extend_from_slice(&0u16.to_be_bytes());
        tag.extend_from_slice(&65535u16.to_be_bytes());
    }
    let denom = (grid - 1) as f64;
    for ic in 0..grid {
        for im in 0..grid {
            for iy in 0..grid {
                for ik in 0..grid {
                    let c = ic as f64 / denom;
                    let m = im as f64 / denom;
                    let y = iy as f64 / denom;
                    let k = ik as f64 / denom;
                    let r = (1.0 - c) * (1.0 - k);
                    let g = (1.0 - m) * (1.0 - k);
                    let b = (1.0 - y) * (1.0 - k);
                    let lin = [
                        f64::from(rune_core::color::srgb_decode(r as f32)),
                        f64::from(rune_core::color::srgb_decode(g as f32)),
                        f64::from(rune_core::color::srgb_decode(b as f32)),
                    ];
                    let xyz = mat3_vec(srgb_to_xyz, lin);
                    for comp in xyz {
                        let u16v = (comp * 32768.0).clamp(0.0, 65535.0).round() as u16;
                        tag.extend_from_slice(&u16v.to_be_bytes());
                    }
                }
            }
        }
    }
    for _ in 0..3 {
        tag.extend_from_slice(&0u16.to_be_bytes());
        tag.extend_from_slice(&65535u16.to_be_bytes());
    }
    let wp = encode_xyz_tag(D50_XYZ);
    let cmyk_icc = assemble_icc(b"CMYK", b"XYZ ", &[(b"wtpt", &wp), (b"A2B0", &tag)]);

    // RGB8/RGBA8 image decode skips CMYK safely; float CMS bridge compiles 4 -> 3 channels.
    assert!(Transform::to_srgb(&cmyk_icc).is_none());
    let f32_tf = crate::icc::compile_f32_transform(&cmyk_icc, &icc_srgb(), Intent::RelativeColorimetric)
        .expect("CMYK A2B0 profile must compile via compile_f32_transform");
    assert_eq!((f32_tf.num_input_channels(), f32_tf.num_output_channels()), (4, 3));

    // White (0,0,0,0), Cyan (1,0,0,0), Magenta (0,1,0,0), Yellow (0,0,1,0), Black (0,0,0,1), Mid (0.25,0.5,0.25,0.0)
    let mut ch_c = [0.0f32, 1.0, 0.0, 0.0, 0.0, 0.25];
    let mut ch_m = [0.0f32, 0.0, 1.0, 0.0, 0.0, 0.5];
    let mut ch_y = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.25];
    let mut ch_k = [0.0f32, 0.0, 0.0, 0.0, 1.0, 0.0];
    f32_tf.transform_planar(&mut [&mut ch_c, &mut ch_m, &mut ch_y, &mut ch_k]);

    let to_u8 = |v: f32| (v * 255.0).round() as u8;
    let rgb = |i: usize| [to_u8(ch_c[i]), to_u8(ch_m[i]), to_u8(ch_y[i])];
    assert_eq!(rgb(0), [255, 255, 255], "CMYK white");
    assert!(rgb(1)[0] <= 2 && rgb(1)[1] >= 253 && rgb(1)[2] >= 253, "CMYK cyan: {:?}", rgb(1));
    assert!(rgb(2)[0] >= 253 && rgb(2)[1] <= 2 && rgb(2)[2] >= 253, "CMYK magenta: {:?}", rgb(2));
    assert!(rgb(3)[0] >= 253 && rgb(3)[1] >= 253 && rgb(3)[2] <= 2, "CMYK yellow: {:?}", rgb(3));
    assert_eq!(rgb(4), [0, 0, 0], "CMYK black");
    assert!(
        rgb(5)[0].abs_diff(191) <= 2 && rgb(5)[1].abs_diff(128) <= 2 && rgb(5)[2].abs_diff(191) <= 2,
        "CMYK mid-tone: {:?}",
        rgb(5)
    );
}

#[test]
fn standard_65_cubed_rgb_clut_parses_and_transforms_cleanly() {
    // 65x65x65x3 = 823,875 samples (<= 2_000_000 aggregate cap): standard 16-bit 65^3 RGB CLUT.
    let p3_to_xyz = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY).unwrap();
    let mft2_65 = build_mft2_rgb_profile(b"XYZ ", 65, |r, g, b| {
        let lin = [
            f64::from(rune_core::color::srgb_decode(r)),
            f64::from(rune_core::color::srgb_decode(g)),
            f64::from(rune_core::color::srgb_decode(b)),
        ];
        let xyz = mat3_vec(p3_to_xyz, lin);
        let to_u16 = |v: f64| (v * 32768.0).clamp(0.0, 65535.0).round() as u16;
        [to_u16(xyz[0]), to_u16(xyz[1]), to_u16(xyz[2])]
    });
    let tf = Transform::to_srgb(&mft2_65).expect("65^3 RGB CLUT profile must parse and compile");
    let mut px = [200u8, 120, 60, 255];
    tf.apply_rgba(&mut px);
    assert!(
        px[0].abs_diff(213) <= 1 && px[1].abs_diff(115) <= 1 && px[2].abs_diff(42) <= 1 && px[3] == 255,
        "65^3 CLUT Display P3 [200,120,60] -> {px:?}",
    );
}

fn ref_inverse_trc_lut(curve: &ToneCurve) -> Vec<f32> {
    const N: usize = 4096;
    let mut inv = Vec::with_capacity(N);
    let ascending = curve.eval(1.0) >= curve.eval(0.0);
    for i in 0..N {
        let target = i as f64 / (N - 1) as f64;
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            if (curve.eval(mid) < target) == ascending {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        inv.push((0.5 * (lo + hi)) as f32);
    }
    inv
}

#[test]
fn inverse_trc_lut_matches_bisection_and_deduplicates_rgb_channels() {
    let srgb_lut: Vec<f32> = (0..256)
        .map(|i| rune_core::color::srgb_decode(i as f32 / 255.0))
        .collect();
    let curves = [
        ToneCurve::Identity,
        ToneCurve::Gamma(1.0),
        ToneCurve::Gamma(1.8),
        ToneCurve::Gamma(2.2),
        ToneCurve::Gamma(0.5),
        ToneCurve::Gamma(1.0 / 256.0),
        ToneCurve::Gamma(65535.0 / 256.0),
        ToneCurve::Gamma(1e-9),
        ToneCurve::Gamma(1e9),
        ToneCurve::Gamma(1e-12),
        ToneCurve::Gamma(1e-18),
        ToneCurve::Gamma(f64::MIN_POSITIVE),
        ToneCurve::Gamma(f64::from_bits(1)),
        ToneCurve::Gamma(1e308),
        ToneCurve::Gamma(0.0),
        ToneCurve::Gamma(-0.0),
        ToneCurve::Gamma(-2.2),
        ToneCurve::Gamma(f64::INFINITY),
        ToneCurve::Gamma(f64::NAN),
        ToneCurve::Lut(vec![]),
        ToneCurve::Lut(vec![0.35]),
        ToneCurve::Lut(srgb_lut),
        ToneCurve::Lut(vec![0.0, 0.0, 0.4, 0.4, 0.4, 1.0]),
        ToneCurve::Lut(vec![1.0, 0.6, 0.2, 0.0]),
        ToneCurve::Lut(vec![0.5, 0.5, 0.5, 0.5]),
        ToneCurve::Lut(vec![0.0, 0.8, 0.2, 1.0]),
        ToneCurve::Lut(vec![0.0, f32::NAN, 1.0]),
        ToneCurve::Lut(vec![-0.5, 0.5, 1.5]),
        ToneCurve::Parametric { kind: 0, params: [2.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] },
        ToneCurve::Parametric { kind: 1, params: [2.0, 0.9, 0.1, 0.0, 0.0, 0.0, 0.0] },
        ToneCurve::Parametric { kind: 2, params: [2.0, 0.8, 0.1, 0.05, 0.0, 0.0, 0.0] },
        ToneCurve::Parametric {
            kind: 3,
            params: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0],
        },
        ToneCurve::Parametric {
            kind: 3,
            params: [1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081, 0.0, 0.0],
        },
        ToneCurve::Parametric { kind: 4, params: [2.0, 0.9, 0.05, 0.2, 0.1, 0.02, 0.01] },
        ToneCurve::Parametric { kind: 4, params: [2.0, 0.9, 0.05, 0.2, 0.1, 0.0, 0.2] },
        ToneCurve::Parametric { kind: 4, params: [2.0, 1.0, 0.0, 1.0, -0.1, 0.0, 0.0] },
        ToneCurve::Parametric { kind: 4, params: [2.0, 1.0, 0.0, 0.8, 1.2, 0.0, 0.05] },
        ToneCurve::Parametric { kind: 99, params: [1.0; 7] },
    ];
    for (idx, curve) in curves.iter().enumerate() {
        let got = build_inverse_trc_lut(curve);
        let expected = ref_inverse_trc_lut(curve);
        assert_eq!(got.len(), 4096);
        for (i, (&g, &e)) in got.iter().zip(expected.iter()).enumerate() {
            assert!((g - e).abs() < 1e-6, "curve[{idx}]={curve:?} i={i} got={g} expected={e}");
        }
    }
    let id_inv = build_inverse_trc_lut(&ToneCurve::Identity);
    assert_eq!((id_inv[0], id_inv[4095]), (0.0, 1.0));
    let g22_inv = build_inverse_trc_lut(&ToneCurve::Gamma(2.2));
    assert_eq!((g22_inv[0], g22_inv[4095]), (0.0, 1.0));
    let g_tiny = ToneCurve::Gamma(1e-12);
    let g_tiny_inv = build_inverse_trc_lut(&g_tiny);
    let g_tiny_ref = ref_inverse_trc_lut(&g_tiny);
    assert_eq!(g_tiny_inv[0].to_bits(), 0x3300_0000);
    assert!(
        g_tiny_inv.iter().zip(g_tiny_ref.iter()).all(|(g, e)| g.to_bits() == e.to_bits()),
        "under-resolved Gamma(1e-12) must match 24-step bisection bit-for-bit",
    );

    // Bitwise `same_curve` distinguishes `-0.0` vs `+0.0`, distinct NaN payloads, and variants.
    assert!(ToneCurve::Identity.same_curve(&ToneCurve::Identity));
    assert!(!ToneCurve::Identity.same_curve(&ToneCurve::Gamma(1.0)));
    assert!(!ToneCurve::Gamma(-0.0).same_curve(&ToneCurve::Gamma(0.0)));
    let nan_a = f64::from_bits(0x7ff8_0000_0000_0001);
    let nan_b = f64::from_bits(0x7ff8_0000_0000_0002);
    assert!(ToneCurve::Gamma(nan_a).same_curve(&ToneCurve::Gamma(nan_a)));
    assert!(!ToneCurve::Gamma(nan_a).same_curve(&ToneCurve::Gamma(nan_b)));
    assert!(!ToneCurve::Lut(vec![-0.0]).same_curve(&ToneCurve::Lut(vec![0.0])));
    let nan32 = f32::from_bits(0x7fc0_0001);
    assert!(ToneCurve::Lut(vec![nan32]).same_curve(&ToneCurve::Lut(vec![nan32])));
    assert!(!ToneCurve::Lut(vec![0.0]).same_curve(&ToneCurve::Lut(vec![0.0, 0.0])));
    let p_pos = ToneCurve::Parametric { kind: 0, params: [2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] };
    let p_neg = ToneCurve::Parametric { kind: 0, params: [2.0, -0.0, 0.0, 0.0, 0.0, 0.0, 0.0] };
    assert!(!p_pos.same_curve(&p_neg));
    let p_nan = ToneCurve::Parametric { kind: 0, params: [2.0, nan_a, 0.0, 0.0, 0.0, 0.0, 0.0] };
    assert!(p_nan.same_curve(&p_nan));

    // Exercise all RGB TRC dedup partitions (`r==g==b`, `r!=g==b`, `r==g!=b`, `r==b!=g`, distinct).
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    let r_xyz = encode_xyz_tag([m[0][0], m[1][0], m[2][0]]);
    let g_xyz = encode_xyz_tag([m[0][1], m[1][1], m[2][1]]);
    let b_xyz = encode_xyz_tag([m[0][2], m[1][2], m[2][2]]);
    let wp = encode_xyz_tag(D50_XYZ);
    let id = encode_curv_identity_tag();
    let g2 = encode_curv_gamma_tag(2.0);
    let g4 = encode_curv_gamma_tag(4.0);
    let build = |tr: &[u8], tg: &[u8], tb: &[u8]| {
        assemble_icc(
            b"RGB ",
            b"XYZ ",
            &[
                (b"wtpt", &wp),
                (b"rXYZ", &r_xyz),
                (b"gXYZ", &g_xyz),
                (b"bXYZ", &b_xyz),
                (b"rTRC", tr),
                (b"gTRC", tg),
                (b"bTRC", tb),
            ],
        )
    };
    let src = parse_profile(&build(&id, &id, &id)).unwrap();
    let partitions: [(&[u8], &[u8], &[u8], [f32; 3]); 5] = [
        (&g2, &g2, &g2, [0.5, 0.5, 0.5]),
        (&id, &g2, &g2, [0.25, 0.5, 0.5]),
        (&g2, &g2, &id, [0.5, 0.5, 0.25]),
        (&g2, &id, &g2, [0.5, 0.25, 0.5]),
        (&id, &g2, &g4, [0.25, 0.5, std::f32::consts::FRAC_1_SQRT_2]),
    ];
    for (tr, tg, tb, expected) in partitions {
        let dst = parse_profile(&build(tr, tg, tb)).unwrap();
        let tf = F32Transform::compile(&src, &dst, Intent::RelativeColorimetric).unwrap();
        let mut out = [0.0f32; 3];
        tf.eval_pixel(&[0.25, 0.25, 0.25], &mut out);
        for ch in 0..3 {
            assert!((out[ch] - expected[ch]).abs() < 1e-3, "ch={ch} out={out:?} expected={expected:?}");
        }
    }

    // Batched `mft1` and `mft2` decoding keeps exact `f32` bits and rejects truncated tags.
    let mut mft1 = vec![0u8; 48];
    mft1[0..4].copy_from_slice(b"mft1");
    mft1[8..11].copy_from_slice(&[3, 3, 2]);
    for i in 0..(3 * 256 + 24 + 3 * 256) {
        mft1.push((i % 256) as u8);
    }
    let p1 = parse_profile(&assemble_icc(b"RGB ", b"XYZ ", &[(b"A2B0", &mft1)])).unwrap();
    let c1 = p1.a2b0.unwrap().clut.unwrap().data;
    assert_eq!(c1.len(), 24);
    assert_eq!(c1[13].to_bits(), (13.0f32 * (1.0 / 255.0)).to_bits());
    let p1_trunc = parse_profile(&assemble_icc(b"RGB ", b"XYZ ", &[(b"A2B0", &mft1[..mft1.len() - 1])])).unwrap();
    assert!(p1_trunc.a2b0.is_none());

    let mut mft2 = vec![0u8; 52];
    mft2[0..4].copy_from_slice(b"mft2");
    mft2[8..11].copy_from_slice(&[3, 3, 2]);
    mft2[48..50].copy_from_slice(&3u16.to_be_bytes());
    mft2[50..52].copy_from_slice(&4u16.to_be_bytes());
    for i in 0u16..(3 * 3 + 24 + 3 * 4) {
        let sample = if i == 9 { 257 } else { i.wrapping_mul(1031) };
        mft2.extend_from_slice(&sample.to_be_bytes());
    }
    let p2 = parse_profile(&assemble_icc(b"RGB ", b"XYZ ", &[(b"A2B0", &mft2)])).unwrap();
    let a2b2 = p2.a2b0.unwrap();
    let c2 = a2b2.clut.as_ref().unwrap().data.as_slice();
    assert_eq!(c2.len(), 24);
    assert_eq!(c2[0].to_bits(), 0x3b80_8080);
    assert_eq!(c2[5].to_bits(), (f32::from(14u16.wrapping_mul(1031)) * (1.0 / 65535.0)).to_bits());
    assert!(matches!(&a2b2.b_curves.as_ref().unwrap()[0], ToneCurve::Lut(v) if v.len() == 4));
    let p2_trunc = parse_profile(&assemble_icc(b"RGB ", b"XYZ ", &[(b"A2B0", &mft2[..mft2.len() - 1])])).unwrap();
    assert!(p2_trunc.a2b0.is_none());
}

#[test]
fn matrix_shaper_column_luts_match_reference_and_edge_cases() {
    assert!(std::mem::size_of::<CompiledTransform>() <= 512);

    // `encode_linear_clamped` maps NaN/-Inf/<=0.0 to 0 and >=1.0/+Inf to 255;
    // `srgb_encode_linear` matches on finite values and NaN/-Inf while mapping +Inf to 0.
    let srgb = crate::mips::srgb_table();
    for v in [f32::NAN, f32::NEG_INFINITY, -1.0, -0.0, 0.0, 0.0f32.next_up(), f32::MIN_POSITIVE] {
        assert_eq!(srgb.encode_linear_clamped(v), 0, "clamped({v:?})");
        assert_eq!(crate::mips::srgb_encode_linear(v), 0, "linear({v:?})");
    }
    for v in [1.0f32.next_down(), 1.0, 1.5, f32::MAX] {
        assert_eq!(srgb.encode_linear_clamped(v), 255, "clamped({v:?})");
        assert_eq!(crate::mips::srgb_encode_linear(v), 255, "linear({v:?})");
    }
    assert_eq!(srgb.encode_linear_clamped(f32::INFINITY), 255);
    assert_eq!(crate::mips::srgb_encode_linear(f32::INFINITY), 0);
    for i in 0..=4096u32 {
        let base = i as f32 / 4096.0;
        for v in [base.next_down(), base, base.next_up()] {
            let ref_u8 = crate::mips::srgb_encode_straight(v);
            assert_eq!(srgb.encode_linear_clamped(v), ref_u8, "clamped({v:?})");
            assert_eq!(crate::mips::srgb_encode_linear(v), ref_u8, "linear({v:?})");
        }
    }

    let mut samples: Vec<[u8; 3]> = Vec::with_capacity(256 * 4 + 4096);
    for v in 0..=u8::MAX {
        samples.push([v, 0, 0]);
        samples.push([0, v, 0]);
        samples.push([0, 0, v]);
        samples.push([v, v, v]);
    }
    for ri in 0..16u8 {
        for gi in 0..16u8 {
            for bi in 0..16u8 {
                samples.push([ri * 17, gi * 17, bi * 17]);
            }
        }
    }

    for bytes in [icc_display_p3(), icc_prophoto()] {
        let profile = parse_profile(&bytes).expect("valid matrix profile");
        let rm = profile.rgb_matrix.as_ref().expect("rgb_matrix");
        let src_to_xyz =
            colorants_to_xyz_d50(rm.r_xyz, rm.g_xyz, rm.b_xyz, profile.wtpt, profile.chad).unwrap();
        let m = mat3_to_f32(mat3_mul(xyz_d50_to_srgb(), src_to_xyz));
        assert!(m[0][0] > 1.0 && m[1][0] < 0.0, "expected out-of-gamut matrix coefficients");
        let lut_r: [f32; 256] = std::array::from_fn(|i| rm.r_trc.eval(i as f64 / 255.0) as f32);
        let lut_g: [f32; 256] = std::array::from_fn(|i| rm.g_trc.eval(i as f64 / 255.0) as f32);
        let lut_b: [f32; 256] = std::array::from_fn(|i| rm.b_trc.eval(i as f64 / 255.0) as f32);
        let compiled = CompiledTransform::compile_rgb(&profile, TargetSpace::Srgb).unwrap();

        let mut rgb = Vec::with_capacity(samples.len() * 3);
        let mut rgba = Vec::with_capacity(samples.len() * 4 + 2);
        let mut expected = Vec::with_capacity(samples.len() * 3);
        for (idx, &[r, g, b]) in samples.iter().enumerate() {
            rgb.extend_from_slice(&[r, g, b]);
            rgba.extend_from_slice(&[r, g, b, (idx.wrapping_mul(37).wrapping_add(13) & 0xFF) as u8]);
            let (lr, lg, lb) = (lut_r[r as usize], lut_g[g as usize], lut_b[b as usize]);
            expected.push(crate::mips::srgb_encode_straight(m[0][0] * lr + m[0][1] * lg + m[0][2] * lb));
            expected.push(crate::mips::srgb_encode_straight(m[1][0] * lr + m[1][1] * lg + m[1][2] * lb));
            expected.push(crate::mips::srgb_encode_straight(m[2][0] * lr + m[2][1] * lg + m[2][2] * lb));
        }
        rgba.extend_from_slice(&[0xAA, 0x55]);

        compiled.apply_rgb_in_place(&mut rgb);
        compiled.apply_rgba_in_place(&mut rgba);
        assert_eq!(rgb, expected, "apply_rgb_in_place must match reference with 0 LSB drift");
        for idx in 0..samples.len() {
            assert_eq!(&rgba[idx * 4..idx * 4 + 3], &expected[idx * 3..idx * 3 + 3]);
            assert_eq!(rgba[idx * 4 + 3], (idx.wrapping_mul(37).wrapping_add(13) & 0xFF) as u8);
        }
        assert_eq!(&rgba[samples.len() * 4..], &[0xAA, 0x55]);

        let mp = mat3_to_f32(mat3_mul(xyz_d50_to_display_p3(), src_to_xyz));
        let mut retarget: Vec<u8> = (0..=u8::MAX).flat_map(|v| [v, 255 - v, v / 2]).collect();
        assert!(compiled.apply_rgb_retargeted(&profile, TargetSpace::DisplayP3, &mut retarget));
        for v in 0..=u8::MAX {
            let (lr, lg, lb) = (lut_r[v as usize], lut_g[(255 - v) as usize], lut_b[(v / 2) as usize]);
            let want = [
                crate::mips::srgb_encode_straight(mp[0][0] * lr + mp[0][1] * lg + mp[0][2] * lb),
                crate::mips::srgb_encode_straight(mp[1][0] * lr + mp[1][1] * lg + mp[1][2] * lb),
                crate::mips::srgb_encode_straight(mp[2][0] * lr + mp[2][1] * lg + mp[2][2] * lb),
            ];
            let off = v as usize * 3;
            assert_eq!(&retarget[off..off + 3], &want, "retargeted mismatch at {v}");
        }
    }
}
