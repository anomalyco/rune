//! Deterministic CPU unit tests for [`OutputResolve`], [`ResolveMode`], [`OutputAlpha`], frame
//! uniform packing, and the soft-shoulder math mirrored in `shaders/composite.wgsl`.

#![forbid(unsafe_code)]

use crate::resolve::{
    FRAME_FLAG_ALPHA_PREMUL, FRAME_FLAG_ENCODE_SRGB, FRAME_FLAG_RESOLVE_LINEAR, OutputAlpha, OutputResolve,
    PackedResolve, ResolveMode, SHOULDER_KNEE, is_float_format, pack_frame_resolve,
};
use rune_gpu::TextureFormat as Tf;

/// Reference implementation of `shoulder(x, headroom)` in `shaders/composite.wgsl`.
fn shoulder_wgsl(x: f32, headroom: f32) -> f32 {
    let h = headroom.max(1.0);
    let k = SHOULDER_KNEE * h;
    let r = (h - k).max(1e-6);
    let over = (x - k).max(0.0);
    x.min(k) + r * (1.0 - (-over / r).exp())
}

/// Legacy SDR-only `shoulder(x)` before headroom scaling.
fn legacy_sdr_shoulder(x: f32) -> f32 {
    let k = 0.8f32;
    let over = (x - k).max(0.0);
    x.min(k) + (1.0 - k) * (1.0 - (-over / (1.0 - k)).exp())
}

#[test]
fn defaults_match_historical_opaque_sdr_contract() {
    assert_eq!(ResolveMode::default(), ResolveMode::Sdr);
    assert_eq!(OutputAlpha::default(), OutputAlpha::Opaque);
    assert_eq!(OutputResolve::default(), OutputResolve::SDR_OPAQUE);
    assert_eq!(OutputResolve::sdr(), OutputResolve::SDR_OPAQUE);
    assert_eq!(OutputResolve::linear(), OutputResolve::LINEAR_OPAQUE);
    assert_eq!(
        OutputResolve::linear().with_alpha(OutputAlpha::Premultiplied),
        OutputResolve::LINEAR_PREMULTIPLIED
    );
}

#[test]
fn headroom_sanitizes_invalid_and_sdr_values_to_sdr() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, -0.0, 0.0, 0.5, 0.9999, 1.0] {
        assert_eq!(
            ResolveMode::Headroom(bad).sanitized(),
            ResolveMode::Sdr,
            "expected headroom {bad:?} to sanitize to Sdr"
        );
        assert_eq!(
            OutputResolve::headroom(bad),
            OutputResolve::SDR_OPAQUE,
            "expected OutputResolve::headroom({bad:?}) to equal SDR_OPAQUE"
        );
    }

    for good in [1.0 + f32::EPSILON, 1.5, 2.0, 4.0, 16.0, 65504.0, f32::MAX] {
        assert_eq!(ResolveMode::Headroom(good).sanitized(), ResolveMode::Headroom(good));
        assert_eq!(
            OutputResolve::headroom(good),
            OutputResolve { mode: ResolveMode::Headroom(good), alpha: OutputAlpha::Opaque }
        );
    }
}

#[test]
fn float_format_classification_matches_contract() {
    assert!(is_float_format(Tf::Rgba16Float));
    assert!(is_float_format(Tf::Rgba32Float));
    for norm in [Tf::Rgba8Unorm, Tf::Rgba8UnormSrgb, Tf::Bgra8Unorm, Tf::Bgra8UnormSrgb, Tf::Rgb10a2Unorm] {
        assert!(!is_float_format(norm), "{norm:?} must not be classified as RGBA float");
    }
}

#[test]
fn effective_mode_falls_back_to_sdr_on_normalized_targets_while_preserving_alpha() {
    let hdr_premul = OutputResolve::headroom(4.0).with_alpha(OutputAlpha::Premultiplied);
    let lin_premul = OutputResolve::LINEAR_PREMULTIPLIED;

    for float_fmt in [Tf::Rgba16Float, Tf::Rgba32Float] {
        assert_eq!(hdr_premul.effective_for(float_fmt), hdr_premul);
        assert_eq!(lin_premul.effective_for(float_fmt), lin_premul);
        assert_eq!(OutputResolve::SDR_OPAQUE.effective_for(float_fmt), OutputResolve::SDR_OPAQUE);
    }

    let expected_norm = OutputResolve { mode: ResolveMode::Sdr, alpha: OutputAlpha::Premultiplied };
    for norm_fmt in [Tf::Rgba8Unorm, Tf::Rgba8UnormSrgb, Tf::Bgra8Unorm, Tf::Bgra8UnormSrgb, Tf::Rgb10a2Unorm] {
        assert_eq!(hdr_premul.effective_for(norm_fmt), expected_norm, "{norm_fmt:?}");
        assert_eq!(lin_premul.effective_for(norm_fmt), expected_norm, "{norm_fmt:?}");
    }
}

#[test]
fn pack_frame_resolve_sets_exact_flags_and_headroom() {
    // Default SDR opaque across format classes.
    assert_eq!(
        pack_frame_resolve(Tf::Rgba8Unorm, OutputResolve::SDR_OPAQUE),
        PackedResolve { flags: FRAME_FLAG_ENCODE_SRGB, headroom: 1.0 }
    );
    assert_eq!(
        pack_frame_resolve(Tf::Bgra8UnormSrgb, OutputResolve::SDR_OPAQUE),
        PackedResolve { flags: 0, headroom: 1.0 }
    );
    assert_eq!(
        pack_frame_resolve(Tf::Rgba16Float, OutputResolve::SDR_OPAQUE),
        PackedResolve { flags: 0, headroom: 1.0 }
    );

    // Float target extended modes never set ENCODE_SRGB.
    assert_eq!(
        pack_frame_resolve(Tf::Rgba16Float, OutputResolve::headroom(3.25)),
        PackedResolve { flags: 0, headroom: 3.25 }
    );
    assert_eq!(
        pack_frame_resolve(Tf::Rgba32Float, OutputResolve::LINEAR_OPAQUE),
        PackedResolve { flags: FRAME_FLAG_RESOLVE_LINEAR, headroom: 1.0 }
    );
    assert_eq!(
        pack_frame_resolve(Tf::Rgba16Float, OutputResolve::LINEAR_PREMULTIPLIED),
        PackedResolve { flags: FRAME_FLAG_RESOLVE_LINEAR | FRAME_FLAG_ALPHA_PREMUL, headroom: 1.0 }
    );

    // Normalized non-sRGB keeps ENCODE_SRGB + ALPHA_PREMUL, drops RESOLVE_LINEAR and clamps headroom to 1.0.
    assert_eq!(
        pack_frame_resolve(Tf::Rgba8Unorm, OutputResolve::LINEAR_PREMULTIPLIED),
        PackedResolve { flags: FRAME_FLAG_ENCODE_SRGB | FRAME_FLAG_ALPHA_PREMUL, headroom: 1.0 }
    );
    assert_eq!(
        pack_frame_resolve(Tf::Bgra8UnormSrgb, OutputResolve::headroom(5.0).with_alpha(OutputAlpha::Premultiplied)),
        PackedResolve { flags: FRAME_FLAG_ALPHA_PREMUL, headroom: 1.0 }
    );

    // Flag bits must not collide with existing Frame.counts.w bits (0, 1, 3, 4).
    let existing_other = (1u32 << 0) | (1u32 << 1) | (1u32 << 3) | (1u32 << 4);
    let ours = FRAME_FLAG_ENCODE_SRGB | FRAME_FLAG_RESOLVE_LINEAR | FRAME_FLAG_ALPHA_PREMUL;
    assert_eq!(existing_other & ours, 0);
    assert_eq!(FRAME_FLAG_ENCODE_SRGB & FRAME_FLAG_RESOLVE_LINEAR, 0);
    assert_eq!(FRAME_FLAG_ENCODE_SRGB & FRAME_FLAG_ALPHA_PREMUL, 0);
    assert_eq!(FRAME_FLAG_RESOLVE_LINEAR & FRAME_FLAG_ALPHA_PREMUL, 0);
}

#[test]
fn shoulder_at_sdr_headroom_is_bit_identical_to_legacy() {
    for &x in &[-0.25, 0.0, 0.001, 0.4, 0.7999, 0.8, 0.8001, 1.0, 1.5, 4.0, 20.0, 1000.0] {
        assert_eq!(
            shoulder_wgsl(x, 1.0).to_bits(),
            legacy_sdr_shoulder(x).to_bits(),
            "bit mismatch at x={x}"
        );
        // Defensive zero headroom also resolves identically to 1.0.
        assert_eq!(
            shoulder_wgsl(x, 0.0).to_bits(),
            legacy_sdr_shoulder(x).to_bits(),
            "zero-headroom guard mismatch at x={x}"
        );
    }
}

#[test]
fn shoulder_headroom_preserves_identity_monotonicity_c1_and_bound() {
    for &h in &[1.0f32, 1.5, 2.5, 4.0, 16.0] {
        let knee = SHOULDER_KNEE * h;
        // Exact identity up to the knee (including negative wide-gamut components).
        for &x in &[-0.5, 0.0, 0.25 * knee, 0.5 * knee, knee] {
            assert_eq!(shoulder_wgsl(x, h), x, "h={h}, x={x}");
        }
        // Strictly monotonic above zero and bounded by headroom.
        let mut prev = shoulder_wgsl(0.0, h);
        for i in 1..=100 {
            let x = (i as f32) * 0.1 * h;
            let y = shoulder_wgsl(x, h);
            assert!(y.is_finite() && y >= prev && y <= h, "h={h}, x={x}, prev={prev}, y={y}");
            prev = y;
        }
        // C1 continuity at the knee: right finite-difference slope ≈ 1.0.
        let eps = 1e-4 * h;
        let slope = (shoulder_wgsl(knee + eps, h) - shoulder_wgsl(knee, h)) / eps;
        assert!((slope - 1.0).abs() < 2e-3, "h={h}, slope={slope}");
        // Scale equivariance: shoulder(x, h) ≈ h * shoulder(x / h, 1.0).
        let probe = 1.3 * h;
        let lhs = shoulder_wgsl(probe, h);
        let rhs = h * shoulder_wgsl(probe / h, 1.0);
        assert!((lhs - rhs).abs() < 1e-5 * h, "h={h}, lhs={lhs}, rhs={rhs}");
        // Extreme finite headroom never produces NaN/Inf.
        assert!(shoulder_wgsl(10.0, f32::MAX).is_finite());
        assert!(shoulder_wgsl(f32::MAX, f32::MAX).is_finite());
    }
}
