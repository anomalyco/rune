use super::cpu::{
    RgbaImageF32, eval_blur_separable, eval_cdl, eval_grain_pixel, eval_lut, eval_primary,
    eval_wipe_pixel, evaluate_chain,
};
use super::lut::{Lut3d, LutInterpolation};
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, LutStage, PreviewBlur, PrimaryGrade, WipeComposite,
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