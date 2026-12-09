use bytemuck::Zeroable;
use rune_core::color::{
    extended_srgb_decode, extended_srgb_encode, linear_p3_to_srgb, srgb_decode, srgb_encode,
};

use super::{
    AlphaContract, BackdropColorSpace, BackdropPrefixSpec, ColorTransferPolicy, PainterPrefixKey,
    TransferEncoding, decode_from_policy, encode_for_policy, jimenez_down13, optical_reach,
    premultiply, quantize_f16, sample_in_filter_space, store_from_filter_space, tent_up9,
    unpremultiply,
};
use crate::render::backdrop_blur::plan::{PreparedInput, clip_bounds, plan_batches};
use crate::render::backdrop_blur::{SIGMAS, STEP, plan_region};
use crate::render::{Instance, KIND_BACKDROP_BLUR, NO_CLIP, shader_consts};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn input_with(
    at: u32,
    inst: &Instance,
    vp: (u32, u32),
    target: Option<usize>,
    color: ColorTransferPolicy,
) -> PreparedInput {
    PreparedInput {
        at,
        target,
        batchable: true,
        color,
        clip_rect: clip_bounds(inst, vp),
        plan: plan_region(inst, vp).expect("valid blur region"),
    }
}

#[test]
fn color_transfer_policy_matrix_classifies_sdr_and_extended_formats() {
    use wgpu::TextureFormat as F;

    let sdr_gamma = ColorTransferPolicy::from_format(F::Bgra8Unorm, true, true);
    assert_eq!(sdr_gamma.color_space, BackdropColorSpace::Srgb);
    assert_eq!(sdr_gamma.transfer, TransferEncoding::SrgbGamma);
    assert_eq!(sdr_gamma.alpha, AlphaContract::PremultipliedOpaque);
    assert!(sdr_gamma.alpha.is_premultiplied());
    assert!(sdr_gamma.alpha.is_opaque());
    assert!(!sdr_gamma.extended_range);
    assert!(!sdr_gamma.preserves_negative_gamut());
    assert!(!sdr_gamma.preserves_edr_highlights());
    assert!(!sdr_gamma.transfer.is_linear_light());
    assert_eq!(sdr_gamma.pyramid_format(F::Bgra8Unorm), F::Bgra8Unorm);

    let sdr_hw_lin = ColorTransferPolicy::from_format(F::Bgra8UnormSrgb, false, false);
    assert_eq!(sdr_hw_lin.color_space, BackdropColorSpace::Srgb);
    assert_eq!(sdr_hw_lin.transfer, TransferEncoding::SrgbHardwareLinear);
    assert!(sdr_hw_lin.transfer.is_linear_light());
    assert!(sdr_hw_lin.transfer.is_hardware_srgb());
    assert!(!sdr_hw_lin.alpha.is_opaque());
    assert!(!sdr_hw_lin.extended_range);

    // Mismatched srgb_blend override on an *Srgb format must never share with linear srgb_blend=false.
    let sdr_hw_mismatch = ColorTransferPolicy::from_format(F::Bgra8UnormSrgb, true, false);
    assert!(!sdr_hw_lin.can_share_snapshot(sdr_hw_mismatch));

    let hdr_lin = ColorTransferPolicy::from_format(F::Rgba16Float, false, true);
    assert_eq!(hdr_lin.color_space, BackdropColorSpace::ExtendedSrgbLinear);
    assert_eq!(hdr_lin.transfer, TransferEncoding::ExtendedLinear);
    assert!(hdr_lin.transfer.is_linear_light());
    assert!(hdr_lin.extended_range);
    assert!(hdr_lin.preserves_negative_gamut());
    assert!(hdr_lin.preserves_edr_highlights());
    assert_eq!(hdr_lin.sdr_reference_white(), 1.0);
    // Extended-range policy refuses to downgrade its pyramid to 8-bit SDR.
    assert_eq!(hdr_lin.pyramid_format(F::Bgra8Unorm), F::Rgba16Float);
    assert_eq!(hdr_lin.pyramid_format(F::Rgba16Float), F::Rgba16Float);

    let hdr_gamma = ColorTransferPolicy::from_format(F::Rgba16Float, true, true);
    assert_eq!(hdr_gamma.color_space, BackdropColorSpace::ExtendedSrgb);
    assert_eq!(hdr_gamma.transfer, TransferEncoding::ExtendedSrgbGamma);
    assert!(!hdr_gamma.transfer.is_linear_light());
    assert!(hdr_gamma.extended_range);
    assert!(!hdr_lin.can_share_snapshot(hdr_gamma));

    #[cfg(not(target_arch = "wasm32"))]
    {
        let from_lin_surf = ColorTransferPolicy::from_surface(
            F::Rgba16Float,
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
            true,
            true,
        );
        assert_eq!(
            from_lin_surf, hdr_lin,
            "ExtendedSrgbLinear overrides srgb_blend to linear"
        );

        let from_srgb_surf = ColorTransferPolicy::from_surface(
            F::Rgba16Float,
            wgpu::SurfaceColorSpace::ExtendedSrgb,
            false,
            true,
        );
        assert_eq!(
            from_srgb_surf, hdr_gamma,
            "ExtendedSrgb overrides srgb_blend to gamma"
        );
    }
}

#[test]
fn painter_order_prefix_shares_identical_and_splits_on_intervening_or_color_mismatch() {
    use wgpu::TextureFormat as F;
    let vp = (640, 360);
    let max_dim = 4096;
    let max_area = 4096u64 * 4096;
    let hdr_lin = ColorTransferPolicy::from_format(F::Rgba16Float, false, false);
    let hdr_gamma = ColorTransferPolicy::from_format(F::Rgba16Float, true, false);

    // 1. Two disjoint blurs with identical painter prefix and color contract share one snapshot.
    let shared_insts = [
        rect_inst([0.0, 0.0, 640.0, 360.0], [0.2, 0.3, 0.4, 1.0]),
        blur_inst([20.0, 20.0, 80.0, 40.0], 6.0),
        rect_inst([300.0, 300.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0]), // disjoint from both blurs
        blur_inst([420.0, 20.0, 80.0, 40.0], 10.0),
    ];
    let shared_in = [
        input_with(1, &shared_insts[1], vp, None, hdr_lin),
        input_with(3, &shared_insts[3], vp, None, hdr_lin),
    ];
    let groups = plan_batches(
        &shared_in,
        &shared_insts,
        &[],
        true,
        max_dim,
        max_area,
        |_| None,
    );
    assert_eq!(
        groups.len(),
        1,
        "independent sibling blurs with same color share one snapshot"
    );
    let spec = groups[0].spec;
    assert_eq!(
        spec.prefix,
        PainterPrefixKey {
            target: None,
            split_at: 1,
            last_at: 3,
            member_count: 2
        },
    );
    assert_eq!(spec.color, hdr_lin);
    assert_eq!(spec.clip_rect, [20.0, 20.0, 500.0, 60.0]);
    let expected_reach = optical_reach(10.0, SIGMAS[SIGMAS.len() - 1]);
    assert!((spec.max_sample_reach - expected_reach).abs() < 1e-4);
    assert_eq!(expected_reach, 32.0, "optical reach must equal 3σ + 2");
    assert!(spec.copy_region[0] <= 20.0 - optical_reach(6.0, SIGMAS[SIGMAS.len() - 1]) + 1e-4);
    assert!(spec.copy_region[2] >= 500.0 + expected_reach - 1e-4);
    assert!(spec.can_share_with(&spec));

    // 2. Intervening draw touching second blur's optical halo (3σ + 2 = 32 px) forces a split!
    let halo_hit_insts = [
        rect_inst([0.0, 0.0, 640.0, 360.0], [0.2, 0.3, 0.4, 1.0]),
        blur_inst([20.0, 20.0, 80.0, 40.0], 6.0),
        // Outside blur B's composite rect [420..500], but inside its 32 px optical reach [388..532].
        rect_inst([390.0, 25.0, 10.0, 20.0], [4.0, 4.0, 4.0, 1.0]),
        blur_inst([420.0, 20.0, 80.0, 40.0], 10.0),
    ];
    let halo_in = [
        input_with(1, &halo_hit_insts[1], vp, None, hdr_lin),
        input_with(3, &halo_hit_insts[3], vp, None, hdr_lin),
    ];
    let split = plan_batches(
        &halo_in,
        &halo_hit_insts,
        &[],
        true,
        max_dim,
        max_area,
        |_| None,
    );
    assert_eq!(
        split.len(),
        2,
        "intervening draw inside 3σ + 2 optical reach must split prefix"
    );
    assert!(!split[0].spec.can_share_with(&split[1].spec));
    assert_eq!(split[0].spec.prefix.split_at, 1);
    assert_eq!(split[1].spec.prefix.split_at, 3);

    // 3. Distinct ColorTransferPolicy prevents sharing even when regions are completely disjoint.
    let mismatch_in = [
        input_with(1, &shared_insts[1], vp, None, hdr_lin),
        input_with(3, &shared_insts[3], vp, None, hdr_gamma),
    ];
    let split_color = plan_batches(
        &mismatch_in,
        &shared_insts,
        &[],
        true,
        max_dim,
        max_area,
        |_| None,
    );
    assert_eq!(
        split_color.len(),
        2,
        "distinct color contracts must never share a snapshot"
    );
    assert_eq!(split_color[0].spec.color, hdr_lin);
    assert_eq!(split_color[1].spec.color, hdr_gamma);
    assert!(!split_color[0].spec.can_share_with(&split_color[1].spec));

    // 4. Distinct AlphaContract (opaque vs translucent) also rejects sharing.
    let hdr_lin_opaque = ColorTransferPolicy::from_format(F::Rgba16Float, false, true);
    let opaque_spec = BackdropPrefixSpec {
        color: hdr_lin_opaque,
        ..spec
    };
    assert!(!spec.can_share_with(&opaque_spec));

    // 5. Distinct target layer index rejects sharing.
    let layer_spec = BackdropPrefixSpec {
        prefix: PainterPrefixKey {
            target: Some(0),
            ..spec.prefix
        },
        ..spec
    };
    assert!(!spec.can_share_with(&layer_spec));
}

#[test]
fn optical_reach_matches_plan_region_expansion_and_clamps_extremes() {
    let vp = (2000, 2000);
    let top_sigma = SIGMAS[SIGMAS.len() - 1];
    for sigma in [-10.0, 0.0, 1.5, 4.0, 12.5, 48.0, top_sigma, top_sigma * 3.0] {
        let inst = blur_inst([800.0, 800.0, 100.0, 80.0], sigma);
        let plan = plan_region(&inst, vp).expect("valid plan");
        let reach = optical_reach(sigma, SIGMAS[plan.levels]);
        assert!(
            (plan.region[0] - (800.0 - reach).max(0.0)).abs() < 1e-4,
            "sigma={sigma}"
        );
        assert!(
            (plan.region[1] - (800.0 - reach).max(0.0)).abs() < 1e-4,
            "sigma={sigma}"
        );
        assert!(
            (plan.region[2] - (900.0 + reach).min(2000.0)).abs() < 1e-4,
            "sigma={sigma}"
        );
        assert!(
            (plan.region[3] - (880.0 + reach).min(2000.0)).abs() < 1e-4,
            "sigma={sigma}"
        );
        assert!(plan.size[0] >= STEP && plan.size[0].is_multiple_of(STEP));
        assert!(plan.size[1] >= STEP && plan.size[1].is_multiple_of(STEP));
    }
}

#[test]
fn extended_linear_cpu_reference_preserves_hdr_wide_gamut_and_partial_alpha() {
    use wgpu::TextureFormat as F;
    let hdr_lin = ColorTransferPolicy::from_format(F::Rgba16Float, false, false);
    let hdr_gamma = ColorTransferPolicy::from_format(F::Rgba16Float, true, false);

    // Saturated non-neutral Display P3 primary red/green/blue mapped to extended linear sRGB
    // (contains both > 1.0 and negative out-of-sRGB-gamut channels).
    let p3_red = linear_p3_to_srgb([1.0, 0.0, 0.0]);
    let p3_green = linear_p3_to_srgb([0.0, 1.0, 0.0]);
    assert!(p3_red[0] > 1.2 && p3_red[1] < -0.04 && p3_red[2] < -0.01);
    assert!(p3_green[0] < -0.22 && p3_green[1] > 1.04 && p3_green[2] < -0.07);

    let samples: &[(&str, [f32; 4], f32)] = &[
        (
            "saturated P3 red opaque",
            [p3_red[0], p3_red[1], p3_red[2], 1.0],
            2e-3,
        ),
        (
            "saturated P3 green partial alpha",
            [p3_green[0], p3_green[1], p3_green[2], 0.5],
            3e-3,
        ),
        ("neutral EDR highlight 4x SDR", [4.0, 4.0, 4.0, 1.0], 5e-3),
        (
            "neutral EDR highlight 12.5x partial alpha",
            [12.5, 12.5, 12.5, 0.4],
            2e-2,
        ),
        (
            "negative wide-gamut & peak mix",
            [3.5, -0.35, -0.18, 0.75],
            5e-3,
        ),
        ("zero alpha stays zero", [8.0, -2.0, 0.5, 0.0], 0.0),
    ];

    for &(label, straight, tol) in samples {
        for policy in [hdr_lin, hdr_gamma] {
            let stored = encode_for_policy(straight, policy);
            let sampled = sample_in_filter_space(stored, policy);
            // Constant-field filter pass (13-tap down + 9-tap tent up) must be an identity up to f16 rounding.
            let down = store_from_filter_space(jimenez_down13([sampled; 13]), policy);
            let up = store_from_filter_space(tent_up9([down; 9], down, 0.65), policy);
            let decoded = decode_from_policy(up, policy);
            if straight[3] == 0.0 {
                assert_eq!(decoded, [0.0; 4], "{label} ({policy:?})");
                continue;
            }
            for ch in 0..4 {
                assert!(
                    (decoded[ch] - straight[ch]).abs() <= tol,
                    "{label} ({policy:?}) ch {ch}: got {}, want {}",
                    decoded[ch],
                    straight[ch],
                );
            }
        }
    }

    // Mixing two translucent extended-linear samples in premultiplied space preserves energy:
    // 4 inner taps = (12.0, -0.4, 0.2, 0.5) straight -> (6.0, -0.2, 0.1, 0.5) premul,
    // 9 outer taps = (0.0, 0.0, 0.0, 0.0). Total weight of inner taps (d,e,i,j) is 4 * 0.125 = 0.5.
    let hot = premultiply([12.0, -0.4, 0.2, 0.5]);
    let zero = [0.0; 4];
    let taps = [
        zero, zero, zero, hot, hot, zero, zero, zero, hot, hot, zero, zero, zero,
    ];
    let filtered = jimenez_down13(taps);
    assert!((filtered[0] - 3.0).abs() < 1e-6);
    assert!((filtered[1] - (-0.1)).abs() < 1e-6);
    assert!((filtered[2] - 0.05).abs() < 1e-6);
    assert!((filtered[3] - 0.25).abs() < 1e-6);
    // Unpremultiplying recovers the exact original straight HDR hue with zero dark fringing!
    let recovered = unpremultiply(filtered);
    assert!((recovered[0] - 12.0).abs() < 1e-5);
    assert!((recovered[1] - (-0.4)).abs() < 1e-5);
    assert!((recovered[2] - 0.2).abs() < 1e-5);
    assert!((recovered[3] - 0.25).abs() < 1e-6);
}

#[test]
fn sdr_8bit_round_trip_matches_exact_srgb_without_double_gamma() {
    use wgpu::TextureFormat as F;
    let hw_srgb = ColorTransferPolicy::from_format(F::Bgra8UnormSrgb, false, true);
    let gamma_srgb = ColorTransferPolicy::from_format(F::Bgra8Unorm, true, true);
    let norm_lin = ColorTransferPolicy::from_format(F::Rgba8Unorm, false, true);

    // Every 8-bit sRGB code point round-trips identically through constant-field filtering.
    for code in 0u8..=255 {
        let s = code as f32 / 255.0;
        let lin = srgb_decode(s);

        let st_hw = encode_for_policy([lin, lin, lin, 1.0], hw_srgb);
        let smp_hw = sample_in_filter_space(st_hw, hw_srgb);
        let out_hw = store_from_filter_space(jimenez_down13([smp_hw; 13]), hw_srgb);
        assert_eq!(
            (out_hw[0] * 255.0).round() as u8,
            code,
            "hw sRGB code {code}"
        );

        let st_g = encode_for_policy([lin, lin, lin, 1.0], gamma_srgb);
        let out_g = store_from_filter_space(jimenez_down13([st_g; 13]), gamma_srgb);
        assert_eq!(
            (out_g[0] * 255.0).round() as u8,
            code,
            "gamma sRGB code {code}"
        );

        // Verify SDR policies clamp out-of-range HDR values instead of wrapping.
        let clamped = encode_for_policy([4.0, -0.5, 0.5, 1.0], norm_lin);
        assert_eq!(clamped[0], 1.0);
        assert_eq!(clamped[1], 0.0);
    }

    // Verify no double-gamma on mid-grey (linear 0.214 -> sRGB ~0.5, NOT ~0.735).
    let mid_lin = srgb_decode(0.5);
    let encoded_hw = encode_for_policy([mid_lin, mid_lin, mid_lin, 1.0], hw_srgb);
    assert!(
        (encoded_hw[0] - 0.5).abs() < 0.005,
        "no double-gamma on hw sRGB: {encoded_hw:?}"
    );
    let decoded_hw = decode_from_policy(encoded_hw, hw_srgb);
    assert!((decoded_hw[0] - mid_lin).abs() < 0.005);

    // Sign-preserving extended transfer matches standard sRGB identically for [0, 1] and mirrors < 0.
    for x in [0.0f32, 0.002, 0.214, 0.5, 1.0] {
        assert_eq!(extended_srgb_encode(x), srgb_encode(x));
        assert_eq!(extended_srgb_decode(x), srgb_decode(x));
        assert_eq!(extended_srgb_encode(-x), -srgb_encode(x));
        assert_eq!(extended_srgb_decode(-x), -srgb_decode(x));
    }
    // Extended > 1.0 round-trips cleanly through extended sRGB transfer.
    for x in [1.5f32, 4.0, 10.0, -0.45] {
        let rt = extended_srgb_decode(extended_srgb_encode(x));
        assert!(
            (rt - x).abs() < 1e-5,
            "extended round-trip failed for {x}: {rt}"
        );
    }
}

#[test]
fn jimenez_and_tent_weights_are_energy_conserving_and_f16_rounding_is_ieee754() {
    let down_sum = 4.0 * shader_consts::BACKDROP_DOWN_INNER_WEIGHT
        + 16.0 * shader_consts::BACKDROP_DOWN_OUTER_WEIGHT;
    assert!(
        (down_sum - 1.0).abs() < 1e-7,
        "Jimenez 13-tap sum must be 1.0, got {down_sum}"
    );

    let up_sum = (shader_consts::BACKDROP_UP_CENTER_WEIGHT
        + 4.0 * shader_consts::BACKDROP_UP_AXIAL_WEIGHT
        + 4.0)
        / shader_consts::BACKDROP_UP_DIVISOR;
    assert!(
        (up_sum - 1.0).abs() < 1e-7,
        "9-tap tent sum must be 1.0, got {up_sum}"
    );

    // Exact IEEE-754 binary16 round-to-nearest-even spot checks.
    assert_eq!(quantize_f16(0.0), 0.0);
    assert!(quantize_f16(-0.0).is_sign_negative());
    assert_eq!(quantize_f16(1.0), 1.0);
    assert_eq!(quantize_f16(-1.0), -1.0);
    assert_eq!(quantize_f16(4.0), 4.0);
    assert_eq!(quantize_f16(65504.0), 65504.0);
    assert_eq!(quantize_f16(65519.0), 65504.0);
    assert!(quantize_f16(65520.0).is_infinite() && quantize_f16(65520.0).is_sign_positive());
    assert!(quantize_f16(-65520.0).is_infinite() && quantize_f16(-65520.0).is_sign_negative());
    let min_sub = 2.0f32.powi(-24);
    assert_eq!(quantize_f16(min_sub), min_sub);
    assert_eq!(
        quantize_f16(min_sub * 0.5),
        0.0,
        "exact tie rounds to even (0)"
    );
    assert_eq!(quantize_f16(min_sub * 0.75), min_sub);
    assert!(quantize_f16(f32::NAN).is_nan());
}
