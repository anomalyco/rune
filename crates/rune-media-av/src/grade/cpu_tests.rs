use super::cpu::{
    RgbaImageF32, eval_blur_separable, eval_cdl, eval_grain_pixel, eval_lut, eval_primary,
    eval_wipe_pixel, evaluate_chain,
};
use super::lut::{Lut3d, LutInterpolation};
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, GradeStage, LutStage, PreviewBlur, PrimaryGrade,
    WipeComposite,
};
use super::config::GradeError;
use std::sync::Arc;

#[test]
fn primary_grade_identity_and_controls() {
    let src = [0.25, 0.5, 0.75];
    assert_eq!(eval_primary(src, &PrimaryGrade::identity()), src);
    assert!(PrimaryGrade::identity().is_identity());

    // +1 EV exposure doubles linear RGB.
    let exposed = eval_primary(src, &PrimaryGrade::identity().with_exposure(1.0));
    assert!((exposed[0] - 0.5).abs() < 1e-5);
    assert!((exposed[1] - 1.0).abs() < 1e-5);
    assert!((exposed[2] - 1.5).abs() < 1e-5);

    // Zero saturation collapses to Rec.709 luminance.
    let mono = eval_primary(src, &PrimaryGrade::identity().with_saturation(0.0));
    let expected_luma = 0.2126 * 0.25 + 0.7152 * 0.5 + 0.0722 * 0.75;
    for ch in mono {
        assert!((ch - expected_luma).abs() < 1e-5);
    }

    // Warm temperature boosts red and reduces blue while preserving green.
    let warm = eval_primary([0.5, 0.5, 0.5], &PrimaryGrade::identity().with_temperature(0.5));
    assert!(warm[0] > 0.5);
    assert!((warm[1] - 0.5).abs() < 1e-5);
    assert!(warm[2] < 0.5);

    // Contrast around pivot preserves the pivot exactly.
    let pivot = 0.18;
    let at_pivot = eval_primary(
        [pivot; 3],
        &PrimaryGrade::identity().with_contrast(1.8).with_pivot(pivot),
    );
    for ch in at_pivot {
        assert!((ch - pivot).abs() < 1e-5);
    }
}

#[test]
fn asc_cdl_matches_spec_and_clamps_negative_before_power() {
    let cdl = AscCdl::identity()
        .with_slope([1.2, 1.0, 0.8])
        .with_offset([0.05, -0.5, 0.1])
        .with_power([1.5, 2.0, 0.5])
        .with_saturation(1.0);
    let out = eval_cdl([0.5, 0.2, 0.4], &cdl);
    let expected_r = (0.5f32 * 1.2 + 0.05).powf(1.5);
    let expected_g = 0.0f32; // 0.2 * 1.0 - 0.5 = -0.3 -> clamped to 0 before power
    let expected_b = (0.4f32 * 0.8 + 0.1).powf(0.5);
    assert!((out[0] - expected_r).abs() < 1e-5);
    assert!((out[1] - expected_g).abs() < 1e-5);
    assert!((out[2] - expected_b).abs() < 1e-5);
}

#[test]
fn film_grain_is_deterministic_seed_sensitive_and_enveloped() {
    let base = [0.5, 0.5, 0.5];
    let g1 = FilmGrain::new(0.8, 42).with_monochrome(true);
    let g2 = FilmGrain::new(0.8, 43).with_monochrome(true);

    let p_a = eval_grain_pixel(base, 10, 20, &g1);
    let p_b = eval_grain_pixel(base, 10, 20, &g1);
    assert_eq!(p_a, p_b, "identical seed + pixel must produce identical grain");
    assert_eq!(p_a[0], p_a[1], "monochrome grain must match across RGB");
    assert_eq!(p_a[1], p_a[2]);

    let p_seed2 = eval_grain_pixel(base, 10, 20, &g2);
    assert_ne!(p_a, p_seed2, "changing seed must change grain");

    // Pure black with roughness = 0 has zero midtone envelope, so black stays pure black.
    let black = eval_grain_pixel([0.0, 0.0, 0.0], 7, 9, &g1.with_roughness(0.0));
    assert_eq!(black, [0.0, 0.0, 0.0]);

    // Color grain varies independently per channel.
    let color = eval_grain_pixel(base, 11, 13, &g1.with_monochrome(false));
    assert!(color[0] != color[1] || color[1] != color[2]);
}

#[test]
fn separable_gaussian_blur_preserves_constants_and_conserves_energy() {
    let solid = RgbaImageF32::solid(16, 16, [0.3, 0.6, 0.9, 1.0]).expect("solid");
    let blurred = eval_blur_separable(&solid, &PreviewBlur::new(2.5));
    for px in &blurred.pixels {
        assert!((px[0] - 0.3).abs() < 1e-4);
        assert!((px[1] - 0.6).abs() < 1e-4);
        assert!((px[2] - 0.9).abs() < 1e-4);
        assert!((px[3] - 1.0).abs() < 1e-4);
    }

    // Impulse centered in a 21x21 image blurs symmetrically and conserves total intensity.
    let mut impulse = RgbaImageF32::solid(21, 21, [0.0, 0.0, 0.0, 1.0]).expect("impulse");
    impulse.pixels[10 * 21 + 10] = [1.0, 0.0, 0.0, 1.0];
    let blurred_imp = eval_blur_separable(&impulse, &PreviewBlur::new(1.5));
    let sum: f32 = blurred_imp.pixels.iter().map(|p| p[0]).sum();
    assert!((sum - 1.0).abs() < 1e-3, "Gaussian blur must conserve energy, got {sum}");
    let left = blurred_imp.pixel(8, 10)[0];
    let right = blurred_imp.pixel(12, 10)[0];
    let up = blurred_imp.pixel(10, 8)[0];
    let down = blurred_imp.pixel(10, 12)[0];
    assert!((left - right).abs() < 1e-6);
    assert!((left - up).abs() < 1e-6);
    assert!((up - down).abs() < 1e-6);
    assert!(blurred_imp.pixel(10, 10)[0] > left);
}

#[test]
fn wipe_composite_modes_and_swap_accuracy() {
    let a = [1.0, 0.0, 0.0, 1.0];
    let b = [0.0, 0.0, 1.0, 1.0];

    // Vertical split at 0.5.
    let vert = WipeComposite::vertical(0.5);
    assert_eq!(eval_wipe_pixel(a, b, [0.25, 0.5], &vert), a);
    assert_eq!(eval_wipe_pixel(a, b, [0.75, 0.5], &vert), b);

    // Swap flips sides.
    let swapped = vert.with_swap_ab(true);
    assert_eq!(eval_wipe_pixel(a, b, [0.25, 0.5], &swapped), b);
    assert_eq!(eval_wipe_pixel(a, b, [0.75, 0.5], &swapped), a);

    // Horizontal split at 0.4.
    let horiz = WipeComposite::horizontal(0.4);
    assert_eq!(eval_wipe_pixel(a, b, [0.5, 0.2], &horiz), a);
    assert_eq!(eval_wipe_pixel(a, b, [0.5, 0.8], &horiz), b);

    // Feather smooths transition around the split line.
    let feathered = vert.with_feather(0.2);
    let mid = eval_wipe_pixel(a, b, [0.5, 0.5], &feathered);
    assert!((mid[0] - 0.5).abs() < 1e-5 && (mid[2] - 0.5).abs() < 1e-5);

    // Divider draws over the split line.
    let divided = vert.with_divider(0.04, [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(eval_wipe_pixel(a, b, [0.5, 0.5], &divided), [0.0, 1.0, 0.0, 1.0]);

    // Blend and Difference modes.
    let blended = eval_wipe_pixel(a, b, [0.1, 0.9], &WipeComposite::blend(0.25));
    assert!((blended[0] - 0.75).abs() < 1e-5 && (blended[2] - 0.25).abs() < 1e-5);

    let diff = eval_wipe_pixel([0.2, 0.5, 0.8, 1.0], [0.4, 0.5, 0.3, 1.0], [0.5, 0.5], &WipeComposite::difference(2.0));
    assert!((diff[0] - 0.4).abs() < 1e-5);
    assert!((diff[1] - 0.0).abs() < 1e-5);
    assert!((diff[2] - 1.0).abs() < 1e-5);
}

#[test]
fn pass_chain_ordering_and_identity_bypass() {
    let img = RgbaImageF32::solid(4, 4, [0.25, 0.4, 0.6, 1.0]).expect("img");
    let lut = Arc::new(Lut3d::identity(5).expect("lut"));

    // Chain composed solely of identity stages is recognized as identity and returns exact pixels.
    let id_chain = GradeChain::new()
        .with_primary(PrimaryGrade::identity())
        .with_cdl(AscCdl::identity())
        .with_lut(LutStage::new(lut.clone()).with_intensity(0.0))
        .with_grain(FilmGrain::identity())
        .with_blur(PreviewBlur::identity())
        .with_wipe(WipeComposite::blend(0.0))
        .with_custom(CustomPass::new("").with_enabled(false));
    assert!(id_chain.is_identity());
    assert_eq!(id_chain.total_gpu_passes(), 0);
    assert!(!id_chain.uses_secondary());
    assert_eq!(evaluate_chain(&img, None, &id_chain).expect("id eval"), img);

    // Verify pass ordering matters: Primary (exposure +1) -> CDL (offset +0.2) != CDL -> Primary.
    let p = PrimaryGrade::identity().with_exposure(1.0);
    let c = AscCdl::identity().with_offset([0.2, 0.2, 0.2]);
    let ab = evaluate_chain(&img, None, &GradeChain::new().with_primary(p).with_cdl(c)).expect("ab");
    let ba = evaluate_chain(&img, None, &GradeChain::new().with_cdl(c).with_primary(p)).expect("ba");
    assert!((ab.pixel(0, 0)[0] - 0.7).abs() < 1e-5); // 0.25 * 2 + 0.2 = 0.7
    assert!((ba.pixel(0, 0)[0] - 0.9).abs() < 1e-5); // (0.25 + 0.2) * 2 = 0.9
    assert_ne!(ab, ba);

    // Lut intensity blending.
    let half_lut = LutStage::new(lut).with_intensity(0.5).with_interpolation(LutInterpolation::Trilinear);
    let lut_out = eval_lut([0.3, 0.6, 0.9], &half_lut);
    assert!((lut_out[0] - 0.3).abs() < 1e-5);

    // Missing secondary input errors cleanly.
    let wipe_chain = GradeChain::new().with_wipe(WipeComposite::vertical(0.5));
    assert_eq!(evaluate_chain(&img, None, &wipe_chain), Err(GradeError::MissingSecondaryInput));

    // Active custom stage errors cleanly on CPU evaluator.
    let custom_chain = GradeChain::new().with_custom(CustomPass::new("fn grade_custom() {}"));
    assert_eq!(
        evaluate_chain(&img, None, &custom_chain),
        Err(GradeError::UnsupportedOnCpu("custom WGSL stage"))
    );
}

#[test]
fn rgba_image_f32_rejects_oversized_dimensions_and_guards_mutated_public_fields() {
    let over = crate::frame::MAX_FRAME_DIMENSION + 1;
    assert_eq!(RgbaImageF32::new(0, 4, Vec::new()), Err(GradeError::ZeroDimensions));
    assert_eq!(RgbaImageF32::new(4, 0, Vec::new()), Err(GradeError::ZeroDimensions));
    assert_eq!(RgbaImageF32::solid(0, 4, [0.0; 4]), Err(GradeError::ZeroDimensions));
    assert!(matches!(
        RgbaImageF32::new(over, 1, Vec::new()),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));
    assert!(matches!(
        RgbaImageF32::new(1, over, Vec::new()),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));
    assert!(matches!(
        RgbaImageF32::solid(over, 1, [0.0; 4]),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));
    assert!(matches!(
        RgbaImageF32::new(u32::MAX, u32::MAX, Vec::new()),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));
    assert!(matches!(
        RgbaImageF32::solid(u32::MAX, u32::MAX, [0.0; 4]),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));

    // Mutated public fields return `[0.0; 4]` from `pixel` instead of panicking or wrapping.
    let zero = RgbaImageF32 { width: 0, height: 0, pixels: Vec::new() };
    assert_eq!(zero.pixel(0, 0), [0.0; 4]);
    let short = RgbaImageF32 { width: 4, height: 4, pixels: vec![[1.0, 0.0, 0.0, 1.0]] };
    assert_eq!(short.pixel(0, 0), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(short.pixel(3, 3), [0.0; 4]);
    let huge = RgbaImageF32 { width: u32::MAX, height: u32::MAX, pixels: Vec::new() };
    assert_eq!(huge.pixel(u32::MAX, u32::MAX), [0.0; 4]);

    // `evaluate_chain` validates primary and secondary images before stepping stages.
    let id = GradeChain::new();
    assert_eq!(evaluate_chain(&zero, None, &id), Err(GradeError::ZeroDimensions));
    assert!(matches!(evaluate_chain(&huge, None, &id), Err(GradeError::PoolBudgetExceeded { .. })));
    assert_eq!(
        evaluate_chain(&short, None, &id),
        Err(GradeError::DimensionMismatch { expected: [4, 4], actual: [1, 1] })
    );

    let valid = RgbaImageF32::solid(2, 2, [0.5; 4]).expect("valid");
    let wipe = GradeChain::new().with_wipe(WipeComposite::vertical(0.5));
    assert_eq!(evaluate_chain(&valid, Some(&zero), &wipe), Err(GradeError::ZeroDimensions));
    assert!(matches!(
        evaluate_chain(&valid, Some(&huge), &wipe),
        Err(GradeError::PoolBudgetExceeded { .. })
    ));
    let short_sec = RgbaImageF32 { width: 2, height: 2, pixels: vec![[0.5; 4]] };
    assert_eq!(
        evaluate_chain(&valid, Some(&short_sec), &wipe),
        Err(GradeError::DimensionMismatch { expected: [2, 2], actual: [1, 1] })
    );

    // Non-identity stages sanitize non-finite inputs and outputs without producing `NaN`.
    let weird = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    assert!(eval_primary(weird, &PrimaryGrade::identity())[0].is_nan());

    let primary = eval_primary(
        weird,
        &PrimaryGrade::identity().with_exposure(1.0).with_saturation(0.5),
    );
    assert!(primary.iter().all(|v| v.is_finite()), "primary={primary:?}");

    let cdl = eval_cdl(
        weird,
        &AscCdl::identity().with_slope([1.5, 1.0, 0.5]).with_saturation(0.5),
    );
    assert!(cdl.iter().all(|v| v.is_finite()), "cdl={cdl:?}");

    let cdl_overflow = eval_cdl(
        [f32::INFINITY; 3],
        &AscCdl::identity().with_power([100.0; 3]).with_saturation(0.5),
    );
    assert!(cdl_overflow.iter().all(|v| v.is_finite()), "cdl_overflow={cdl_overflow:?}");

    let lut = Arc::new(Lut3d::identity(3).expect("lut"));
    let lut_out = eval_lut(weird, &LutStage::new(Arc::clone(&lut)).with_intensity(0.5));
    assert!(lut_out.iter().all(|v| v.is_finite()), "lut_out={lut_out:?}");
    let full_lut = LutStage::new(lut).with_intensity(1.0);
    assert_eq!(eval_lut([f32::INFINITY; 3], &full_lut), [1.0, 1.0, 1.0]);
    assert_eq!(eval_lut(weird, &full_lut), [0.0, 1.0, 0.0]);

    let grain = eval_grain_pixel(weird, 3, 5, &FilmGrain::new(0.5, 7));
    assert!(grain.iter().all(|v| v.is_finite()), "grain={grain:?}");

    let wipe_blend = eval_wipe_pixel(
        [f32::INFINITY, f32::NAN, f32::NEG_INFINITY, 1.0],
        [f32::INFINITY, 1.0, f32::INFINITY, f32::NAN],
        [0.5, 0.5],
        &WipeComposite::blend(0.5),
    );
    assert!(wipe_blend.iter().all(|v| v.is_finite()), "wipe_blend={wipe_blend:?}");

    let wipe_diff = eval_wipe_pixel(
        [f32::INFINITY; 4],
        [f32::INFINITY; 4],
        [0.5, 0.5],
        &WipeComposite::difference(2.0),
    );
    assert!(wipe_diff.iter().all(|v| v.is_finite()), "wipe_diff={wipe_diff:?}");

    let wipe_uv = eval_wipe_pixel(
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [f32::NAN, f32::INFINITY],
        &WipeComposite::vertical(0.5).with_feather(0.2),
    );
    assert!(wipe_uv.iter().all(|v| v.is_finite()), "wipe_uv={wipe_uv:?}");

    // Endpoint mixes return `a` / `b` directly so sanitized `±1e16` values do not swallow small endpoints.
    let dest = [0.25, 0.5, 0.75, 1.0];
    assert_eq!(
        eval_wipe_pixel([f32::INFINITY; 4], dest, [0.5, 0.5], &WipeComposite::blend(1.0)),
        dest
    );
    assert_eq!(
        eval_wipe_pixel([f32::INFINITY; 4], dest, [0.75, 0.5], &WipeComposite::vertical(0.5)),
        dest
    );
    assert_eq!(
        eval_wipe_pixel(dest, [f32::INFINITY; 4], [0.5, 0.5], &WipeComposite::blend(0.0)),
        dest
    );
    assert_eq!(
        eval_wipe_pixel(
            [f32::INFINITY; 4],
            [f32::INFINITY; 4],
            [0.5, 0.5],
            &WipeComposite::vertical(0.5).with_divider(0.04, [0.0, 1.0, 0.0, 1.0]),
        ),
        [0.0, 1.0, 0.0, 1.0]
    );
}

#[test]
fn blur_primary_cdl_and_chain_sanitize_extreme_and_non_finite_values() {
    let single = RgbaImageF32::new(
        1,
        1,
        vec![[f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::INFINITY]],
    )
    .expect("single");
    let blurred_single = eval_blur_separable(&single, &PreviewBlur::new(1.5));
    let px = blurred_single.pixel(0, 0);
    assert!(px[0].is_finite() && px[0] > 0.99e16 && px[0] < 1.01e16, "px={px:?}");
    assert!(px[1].is_finite() && px[1] < -0.99e16 && px[1] > -1.01e16, "px={px:?}");
    assert_eq!(px[2], 0.0, "px={px:?}");
    assert!(px[3].is_finite() && px[3] > 0.99e16 && px[3] < 1.01e16, "px={px:?}");

    let mixed = RgbaImageF32::new(
        2,
        2,
        vec![
            [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::MAX],
            [-f32::MAX, f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
            [0.5, -0.5, 0.25, 1.0],
            [f32::NAN, f32::NAN, f32::NAN, f32::NEG_INFINITY],
        ],
    )
    .expect("mixed");
    let blurred_mixed = eval_blur_separable(&mixed, &PreviewBlur::new(1.5));
    for p in &blurred_mixed.pixels {
        assert!(p.iter().all(|v| v.is_finite() && v.abs() < 1.01e16), "p={p:?}");
    }

    let primary_gamma = eval_primary(
        [1e10; 3],
        &PrimaryGrade::identity().with_gamma([0.01; 3]).with_saturation(0.5),
    );
    assert!(
        primary_gamma.iter().all(|&v| v.is_finite() && v > 0.99e16 && v <= 1e16),
        "primary_gamma={primary_gamma:?}"
    );
    let primary_contrast = eval_primary(
        [1e10; 3],
        &PrimaryGrade::identity().with_contrast(1e30).with_saturation(0.5),
    );
    assert!(
        primary_contrast.iter().all(|&v| v.is_finite() && v > 0.99e16 && v <= 1e16),
        "primary_contrast={primary_contrast:?}"
    );
    assert_eq!(
        eval_primary([1e10; 3], &PrimaryGrade::identity().with_gain([1e30; 3]).with_lift([1e29; 3])),
        [1e16; 3]
    );
    assert_eq!(
        eval_primary(
            [1e10; 3],
            &PrimaryGrade::identity()
                .with_gain([1e30; 3])
                .with_lift([1e29; 3])
                .with_gamma([2.0; 3]),
        ),
        [1e16; 3]
    );
    assert_eq!(
        eval_primary([1e10; 3], &PrimaryGrade::identity().with_gain([1e29; 3]).with_lift([1e30; 3])),
        [-1e16; 3]
    );
    assert_eq!(
        eval_primary([-1e16; 3], &PrimaryGrade::identity().with_pivot(f32::MAX).with_contrast(0.0)),
        [1e16; 3]
    );

    assert_eq!(
        eval_cdl([1e10; 3], &AscCdl::identity().with_slope([1e30; 3]).with_offset([-1e29; 3])),
        [1e16; 3]
    );
    for sat in [0.5f32, 0.0] {
        let cdl = eval_cdl(
            [f32::INFINITY; 3],
            &AscCdl::identity().with_power([100.0; 3]).with_saturation(sat),
        );
        assert!(
            cdl.iter().all(|&v| v.is_finite() && v > 0.99e16 && v <= 1e16),
            "sat={sat} cdl={cdl:?}"
        );
    }

    let alpha_img = RgbaImageF32::new(
        4,
        1,
        vec![
            [0.2, 0.3, 0.4, f32::NAN],
            [0.2, 0.3, 0.4, f32::INFINITY],
            [0.2, 0.3, 0.4, f32::NEG_INFINITY],
            [0.2, 0.3, 0.4, 0.5],
        ],
    )
    .expect("alpha_img");
    let lut = Arc::new(Lut3d::identity(2).expect("lut"));
    let chains = [
        GradeChain::new().with_primary(PrimaryGrade::identity().with_exposure(1.0)),
        GradeChain::new().with_cdl(AscCdl::identity().with_offset([0.1; 3])),
        GradeChain::new().with_lut(LutStage::new(lut)),
        GradeChain::new().with_grain(FilmGrain::new(0.5, 7)),
    ];
    for chain in chains {
        let out = evaluate_chain(&alpha_img, None, &chain).expect("chain eval");
        let alphas: Vec<f32> = out.pixels.iter().map(|p| p[3]).collect();
        assert_eq!(alphas, vec![0.0, 1e16, -1e16, 0.5]);
    }
    let blur_chain = GradeChain::new().with_blur(PreviewBlur::new(1.0));
    let blur_out = evaluate_chain(&alpha_img, None, &blur_chain).expect("blur chain eval");
    for p in &blur_out.pixels {
        assert!(p.iter().all(|v| v.is_finite() && v.abs() < 1.01e16), "p={p:?}");
    }
}

fn sanitize_sample_ref(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-1e16, 1e16) }
}

fn eval_blur_full_frame_ref(src: &RgbaImageF32, params: &PreviewBlur) -> RgbaImageF32 {
    if params.is_identity() {
        return src.clone();
    }
    let w = src.width as usize;
    let h = src.height as usize;
    let Some(total) = w
        .checked_mul(h)
        .filter(|&n| w > 0 && h > 0 && src.pixels.len() >= n)
    else {
        return src.clone();
    };
    let (sigma, k) = params.kernel_params();
    let inv_two_sigma_sq = 0.5 / (sigma * sigma);
    let r = k as usize;
    let radius = k as i32;
    let mut weights = Vec::with_capacity(2 * r + 1);
    let mut wsum = 0.0f32;
    for i in -radius..=radius {
        let fi = i as f32;
        let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
        weights.push(weight);
        wsum += weight;
    }
    let inv = 1.0 / wsum.max(1e-6);
    let mut horiz = vec![[0.0f32; 4]; total];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (tap_idx, &weight) in weights.iter().enumerate() {
                let sx = (x + tap_idx).saturating_sub(r).min(w - 1);
                let p = src.pixels[row + sx].map(sanitize_sample_ref);
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
            }
            horiz[row + x] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }
    let mut out = vec![[0.0f32; 4]; total];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (tap_idx, &weight) in weights.iter().enumerate() {
                let sy = (y + tap_idx).saturating_sub(r).min(h - 1);
                let p = horiz[sy * w + x];
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
            }
            for c in 0..4 {
                let v = acc[c] * inv;
                out[row + x][c] = if v.is_finite() { v } else { sanitize_sample_ref(v) };
            }
        }
    }
    RgbaImageF32 { width: src.width, height: src.height, pixels: out }
}

fn evaluate_chain_ref(
    primary: &RgbaImageF32,
    secondary: Option<&RgbaImageF32>,
    chain: &GradeChain,
) -> Result<RgbaImageF32, GradeError> {
    let mut cur = primary.clone();
    let (w, h) = (cur.width, cur.height);
    let (wu, hu) = (w as usize, h as usize);
    for stage in chain.active_stages() {
        match stage {
            GradeStage::Primary(p) => {
                for px in &mut cur.pixels {
                    let rgb = eval_primary([px[0], px[1], px[2]], p);
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_ref(px[3])];
                }
            }
            GradeStage::Cdl(cdl) => {
                for px in &mut cur.pixels {
                    let rgb = eval_cdl([px[0], px[1], px[2]], cdl);
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_ref(px[3])];
                }
            }
            GradeStage::Lut3d(lut) => {
                for px in &mut cur.pixels {
                    let rgb = eval_lut([px[0], px[1], px[2]], lut);
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_ref(px[3])];
                }
            }
            GradeStage::Grain(grain) => {
                for (y, row) in cur.pixels.chunks_exact_mut(wu).take(hu).enumerate() {
                    let y = y as u32;
                    for (x, px) in row.iter_mut().enumerate() {
                        let rgb = eval_grain_pixel([px[0], px[1], px[2]], x as u32, y, grain);
                        *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_ref(px[3])];
                    }
                }
            }
            GradeStage::Blur(blur) => {
                cur = eval_blur_full_frame_ref(&cur, blur);
            }
            GradeStage::Wipe(wipe) => {
                let sec = secondary.ok_or(GradeError::MissingSecondaryInput)?;
                let (fw, fh) = (w as f32, h as f32);
                for (y, (cur_row, sec_row)) in cur
                    .pixels
                    .chunks_exact_mut(wu)
                    .take(hu)
                    .zip(sec.pixels.chunks_exact(wu))
                    .enumerate()
                {
                    let v = (y as f32 + 0.5) / fh;
                    for (x, (px, &spx)) in cur_row.iter_mut().zip(sec_row).enumerate() {
                        let u = (x as f32 + 0.5) / fw;
                        *px = eval_wipe_pixel(*px, spx, [u, v], wipe);
                    }
                }
            }
            GradeStage::Custom(_) => {
                return Err(GradeError::UnsupportedOnCpu("custom WGSL stage"));
            }
        }
    }
    Ok(cur)
}

fn assert_images_bit_exact(actual: &RgbaImageF32, expected: &RgbaImageF32, label: &str) {
    assert_eq!(actual.width, expected.width, "{label}: width mismatch");
    assert_eq!(actual.height, expected.height, "{label}: height mismatch");
    assert_eq!(actual.pixels.len(), expected.pixels.len(), "{label}: len mismatch");
    for (i, (a, e)) in actual.pixels.iter().zip(&expected.pixels).enumerate() {
        for c in 0..4 {
            assert_eq!(a[c].to_bits(), e[c].to_bits(), "{label}: px={i} ch={c}");
        }
    }
}

fn make_pattern_image(w: u32, h: u32, salt: u32) -> RgbaImageF32 {
    let sub = f32::from_bits(1);
    let extremes = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        sub,
        -sub,
        f32::MIN_POSITIVE,
        42.5,
        1000.0,
        1e16,
        -1e16,
        f32::MAX,
        f32::MIN,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];
    let pixels: Vec<[f32; 4]> = (0..(w * h) as usize)
        .map(|i| {
            let k = i.wrapping_add(salt as usize);
            if k % 11 == 0 {
                [
                    extremes[k % extremes.len()],
                    extremes[(k + 5) % extremes.len()],
                    extremes[(k + 9) % extremes.len()],
                    extremes[(k + 13) % extremes.len()],
                ]
            } else {
                let f = k as f32;
                [
                    (f * 0.37).sin() * 2.5,
                    (f * 0.71).cos() * 1.2 + 0.3,
                    ((k % 9) as f32) * 0.25 - 0.5,
                    ((k % 5) as f32) * 0.25,
                ]
            }
        })
        .collect();
    RgbaImageF32::new(w, h, pixels).expect("pattern image")
}

#[test]
fn blur_ring_buffer_matches_full_frame_reference_bit_exact() {
    // Degenerate dimensions, short slices, overflow, and oversized trailing slices.
    let degenerate = [
        RgbaImageF32 { width: 0, height: 0, pixels: Vec::new() },
        RgbaImageF32 { width: 0, height: 5, pixels: Vec::new() },
        RgbaImageF32 { width: 5, height: 0, pixels: Vec::new() },
        RgbaImageF32 { width: 4, height: 4, pixels: vec![[0.25; 4]; 3] },
        RgbaImageF32 { width: u32::MAX, height: u32::MAX, pixels: Vec::new() },
        RgbaImageF32 {
            width: 3,
            height: 2,
            pixels: (0..9).map(|i| [i as f32 * 0.1, -0.0, f32::NAN, 1.0]).collect(),
        },
    ];
    for (idx, img) in degenerate.iter().enumerate() {
        for sigma in [0.0f32, 1e-5, -1.0, 0.1, 2.0, 100.0, f32::NAN, f32::INFINITY] {
            let blur = PreviewBlur::new(sigma);
            assert_images_bit_exact(
                &eval_blur_separable(img, &blur),
                &eval_blur_full_frame_ref(img, &blur),
                &format!("degenerate[{idx}] sigma={sigma}"),
            );
        }
    }

    // Active shapes covering 2r + 1 < h (ring wrap), 2r + 1 == h, r < h < 2r + 1, r == h, r > h.
    let sigmas = [0.0f32, 1e-5, 0.1, 0.5, 1.0, 2.0, 6.4, 12.8, 100.0];
    for (w, h) in [(1u32, 1u32), (1, 7), (7, 1), (3, 5), (13, 11), (64, 48)] {
        let img = make_pattern_image(w, h, w * 31 + h);
        for sigma in sigmas {
            let blur = PreviewBlur::new(sigma);
            assert_images_bit_exact(
                &eval_blur_separable(&img, &blur),
                &eval_blur_full_frame_ref(&img, &blur),
                &format!("shape={w}x{h} sigma={sigma}"),
            );
        }
    }

    // All `-0.0` input locks `+0.0 + (-0.0) == +0.0` sign-bit parity when ring slots are reused.
    let neg_zero = RgbaImageF32::solid(4, 9, [-0.0; 4]).expect("neg_zero");
    for sigma in [0.0f32, 0.1, 1.0, 12.8] {
        let blur = PreviewBlur::new(sigma);
        assert_images_bit_exact(
            &eval_blur_separable(&neg_zero, &blur),
            &eval_blur_full_frame_ref(&neg_zero, &blur),
            &format!("neg_zero sigma={sigma}"),
        );
    }

    // Identity blur preserves NaN payload bits verbatim.
    let nan_payload = RgbaImageF32::solid(2, 2, [f32::from_bits(0x7fc0_1234), -0.0, 0.0, 1.0])
        .expect("nan_payload");
    assert_images_bit_exact(
        &eval_blur_separable(&nan_payload, &PreviewBlur::identity()),
        &nan_payload,
        "identity nan payload",
    );
}

#[test]
fn evaluate_chain_fused_stage_zero_and_in_place_blur_match_reference_bit_exact() {
    let primary_stage = PrimaryGrade::identity().with_exposure(0.5).with_saturation(1.25);
    let cdl_stage = AscCdl::identity().with_slope([1.1, 0.9, 1.2]).with_offset([0.05, -0.02, 0.03]);
    let lut_stage = LutStage::new(Arc::new(Lut3d::identity(4).expect("lut"))).with_intensity(0.75);
    let grain_stage = FilmGrain::new(0.4, 17);
    let blur_small = PreviewBlur::new(0.1); // r = 1
    let blur_mid = PreviewBlur::new(1.0); // r = 3
    let blur_large = PreviewBlur::new(12.8); // r = 32
    let wipe_stage = WipeComposite::vertical(0.45).with_feather(0.1);

    let chains = [
        ("identity", GradeChain::new().with_primary(PrimaryGrade::identity())),
        ("primary", GradeChain::new().with_primary(primary_stage)),
        ("cdl", GradeChain::new().with_cdl(cdl_stage)),
        ("lut", GradeChain::new().with_lut(lut_stage.clone())),
        ("grain", GradeChain::new().with_grain(grain_stage)),
        ("blur_small", GradeChain::new().with_blur(blur_small)),
        ("blur_large", GradeChain::new().with_blur(blur_large)),
        ("wipe", GradeChain::new().with_wipe(wipe_stage)),
        ("primary_then_blur_small", GradeChain::new().with_primary(primary_stage).with_blur(blur_small)),
        ("primary_then_blur_large", GradeChain::new().with_primary(primary_stage).with_blur(blur_large)),
        ("cdl_then_blur_mid", GradeChain::new().with_cdl(cdl_stage).with_blur(blur_mid)),
        ("lut_then_blur_mid", GradeChain::new().with_lut(lut_stage.clone()).with_blur(blur_mid)),
        ("grain_then_blur_mid", GradeChain::new().with_grain(grain_stage).with_blur(blur_mid)),
        ("wipe_then_blur_mid", GradeChain::new().with_wipe(wipe_stage).with_blur(blur_mid)),
        ("blur_then_blur", GradeChain::new().with_blur(blur_small).with_blur(blur_mid)),
        (
            "full_pipeline",
            GradeChain::new()
                .with_primary(PrimaryGrade::identity())
                .with_blur(blur_mid)
                .with_primary(primary_stage)
                .with_cdl(cdl_stage)
                .with_blur(blur_small)
                .with_lut(lut_stage)
                .with_grain(grain_stage)
                .with_wipe(wipe_stage)
                .with_custom(CustomPass::new("fn grade_custom() {}").with_enabled(false)),
        ),
    ];

    for (w, h) in [(1u32, 1u32), (1, 7), (7, 1), (3, 5), (13, 11)] {
        let primary = make_pattern_image(w, h, 101 + w * 7 + h);
        let secondary = make_pattern_image(w, h, 202 + w * 13 + h);
        for (name, chain) in &chains {
            let actual = evaluate_chain(&primary, Some(&secondary), chain).expect("chain eval");
            let expected = evaluate_chain_ref(&primary, Some(&secondary), chain).expect("ref eval");
            assert_images_bit_exact(&actual, &expected, &format!("{name} {w}x{h}"));
        }
        // Aliased primary and secondary references in a fused wipe stage.
        let wipe_only = GradeChain::new().with_wipe(wipe_stage);
        let actual = evaluate_chain(&primary, Some(&primary), &wipe_only).expect("alias eval");
        let expected = evaluate_chain_ref(&primary, Some(&primary), &wipe_only).expect("alias ref");
        assert_images_bit_exact(&actual, &expected, &format!("wipe_alias {w}x{h}"));
    }

    // All `-0.0` input locks sign-bit parity on in-place mid-chain blur row zero-fill.
    let neg_zero = RgbaImageF32::solid(4, 9, [-0.0; 4]).expect("neg_zero");
    for chain in [
        GradeChain::new().with_blur(blur_small).with_blur(blur_mid),
        GradeChain::new().with_primary(primary_stage).with_blur(blur_mid),
    ] {
        let actual = evaluate_chain(&neg_zero, None, &chain).expect("neg_zero chain");
        let expected = evaluate_chain_ref(&neg_zero, None, &chain).expect("neg_zero ref");
        assert_images_bit_exact(&actual, &expected, "neg_zero chain");
    }

    // Error precedence when `Custom` is combined with earlier stages or missing secondary input.
    let tiny = RgbaImageF32::solid(2, 2, [0.5; 4]).expect("tiny");
    let custom = CustomPass::new("fn grade_custom() {}");
    assert_eq!(
        evaluate_chain(&tiny, None, &GradeChain::new().with_primary(primary_stage).with_custom(custom.clone())),
        Err(GradeError::UnsupportedOnCpu("custom WGSL stage"))
    );
    assert_eq!(
        evaluate_chain(&tiny, None, &GradeChain::new().with_wipe(wipe_stage).with_custom(custom.clone())),
        Err(GradeError::MissingSecondaryInput)
    );
    assert_eq!(
        evaluate_chain(
            &tiny,
            None,
            &GradeChain::new().with_primary(primary_stage).with_custom(custom.with_uses_secondary(true)),
        ),
        Err(GradeError::MissingSecondaryInput)
    );
}

fn eval_blur_naive_ref(src: &RgbaImageF32, params: &PreviewBlur) -> RgbaImageF32 {
    let (sigma, k) = params.kernel_params();
    let inv_two_sigma_sq = 0.5 / (sigma * sigma);
    let radius = k as i32;
    let (w, h) = (src.width as usize, src.height as usize);
    let mut horiz = vec![[0.0f32; 4]; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            for i in -radius..=radius {
                let fi = i as f32;
                let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
                let sx = (x as i32 + i).clamp(0, w as i32 - 1) as usize;
                let p = src.pixels[row + sx];
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
                wsum += weight;
            }
            let inv = 1.0 / wsum.max(1e-6);
            horiz[row + x] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }
    let mut out = vec![[0.0f32; 4]; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            for i in -radius..=radius {
                let fi = i as f32;
                let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
                let sy = (y as i32 + i).clamp(0, h as i32 - 1) as usize;
                let p = horiz[sy * w + x];
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
                wsum += weight;
            }
            let inv = 1.0 / wsum.max(1e-6);
            out[row + x] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }
    RgbaImageF32 {
        width: src.width,
        height: src.height,
        pixels: out,
    }
}

#[test]
fn precomputed_blur_matches_naive_reference_within_ieee754_parity() {
    for (w, h, sigma) in [
        (1u32, 1u32, 2.0f32),
        (2, 5, 4.0),
        (7, 2, 3.5),
        (17, 11, 6.25),
    ] {
        let pixels: Vec<[f32; 4]> = (0..(w * h) as usize)
            .map(|i| {
                let f = i as f32;
                [
                    (f * 0.37).sin() * 1.5,
                    (f * 0.71).cos() * 0.8 + 0.4,
                    ((i % 7) as f32) * 0.25 - 0.2,
                    ((i % 5) as f32) * 0.2,
                ]
            })
            .collect();
        let img = RgbaImageF32::new(w, h, pixels).unwrap();
        let blur = PreviewBlur::new(sigma);
        let actual = eval_blur_separable(&img, &blur);
        let expected = eval_blur_naive_ref(&img, &blur);
        assert_eq!(actual.pixels.len(), expected.pixels.len());
        for (a, e) in actual.pixels.iter().zip(&expected.pixels) {
            for c in 0..4 {
                assert_eq!(
                    a[c].to_bits(),
                    e[c].to_bits(),
                    "mismatch at w={w} h={h} c={c}"
                );
            }
        }
    }

    let boundary = RgbaImageF32::solid(3, 3, [1e16, -1e16, 0.5, 1e16]).unwrap();
    let blur = PreviewBlur::new(2.0);
    let actual = eval_blur_separable(&boundary, &blur);
    let expected = eval_blur_naive_ref(&boundary, &blur);
    for (a, e) in actual.pixels.iter().zip(&expected.pixels) {
        for c in 0..4 {
            assert_eq!(a[c].to_bits(), e[c].to_bits(), "boundary mismatch c={c}");
        }
    }
}
