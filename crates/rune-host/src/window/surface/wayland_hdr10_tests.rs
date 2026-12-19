use rune_gpu::{
    SurfaceCapabilities, SurfaceColorSpace, SurfaceColorSpaces, SurfaceFormatCapabilities,
    TextureFormat,
};
use rune_image::{Align, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, SurfaceFit, SurfacePlace, Transfer};

use super::{
    COMPOSE_FORMAT, HDR10_HEADROOM, Hdr10Action, Hdr10Phase, SWAPCHAIN_COLOR_SPACE,
    SWAPCHAIN_FORMAT, draw_is_visible_hdr10, is_hdr10_transfer, plan_transition, pq_uniform_words,
    supports_hdr10_pq,
};

#[test]
fn constants_and_pq_uniforms_match_full_range_203_nit_white() {
    assert_eq!(COMPOSE_FORMAT, TextureFormat::Rgba16Float);
    assert_eq!(SWAPCHAIN_FORMAT, TextureFormat::Rgb10a2Unorm);
    assert_eq!(SWAPCHAIN_COLOR_SPACE, SurfaceColorSpace::Bt2100Pq);
    assert!((HDR10_HEADROOM - (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS)).abs() < 1e-4);

    let words = pq_uniform_words();
    let sdr_over_pq = f32::from_bits(words[0]);
    let peak_norm = f32::from_bits(words[1]);
    assert!((sdr_over_pq - (203.0 / 10_000.0)).abs() < 1e-7);
    assert_eq!(peak_norm, 1.0);
    assert_eq!(&words[4..], &[0, 0, 0, 0]);
}

#[test]
fn plan_transition_covers_sdr_hdr_unavailable_and_wide_color() {
    assert_eq!(plan_transition(Hdr10Phase::Sdr, false, false), Hdr10Action::None);
    assert_eq!(plan_transition(Hdr10Phase::Sdr, true, false), Hdr10Action::Promote);
    assert_eq!(plan_transition(Hdr10Phase::Sdr, true, true), Hdr10Action::None);

    let active_srgb = Hdr10Phase::Active { saved_srgb_blend: true };
    assert_eq!(plan_transition(active_srgb, true, false), Hdr10Action::None);
    assert_eq!(
        plan_transition(active_srgb, false, false),
        Hdr10Action::Demote { restore_srgb_blend: true }
    );
    assert_eq!(
        plan_transition(active_srgb, true, true),
        Hdr10Action::Demote { restore_srgb_blend: true }
    );

    let active_lin = Hdr10Phase::Active { saved_srgb_blend: false };
    assert_eq!(
        plan_transition(active_lin, false, false),
        Hdr10Action::Demote { restore_srgb_blend: false }
    );

    assert_eq!(plan_transition(Hdr10Phase::Unavailable, true, false), Hdr10Action::None);
    assert_eq!(
        plan_transition(Hdr10Phase::Unavailable, false, false),
        Hdr10Action::ClearUnavailable
    );
}

#[test]
fn transfer_and_visibility_filter_matches_settled_v1_contract() {
    assert!(is_hdr10_transfer(Transfer::Pq));
    assert!(is_hdr10_transfer(Transfer::Hlg));
    assert!(!is_hdr10_transfer(Transfer::Linear));
    assert!(!is_hdr10_transfer(Transfer::Srgb));
    assert!(!is_hdr10_transfer(Transfer::Bt709));

    let rect = [10.0, 20.0, 100.0, 50.0];
    let clip = [0.0, 0.0, 800.0, 600.0];
    let vp = (800, 600);
    let fit = SurfaceFit::Fit;
    let place = SurfacePlace::CENTRED;
    let pq = Some((Transfer::Pq, [100, 50]));

    assert!(draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, pq));
    assert!(draw_is_visible_hdr10(rect, clip, 0.25, vp, fit, place, Some((Transfer::Hlg, [100, 50]))));
    // Negative opacity encodes Smart Invert while remaining visible.
    assert!(draw_is_visible_hdr10(rect, clip, -0.5, vp, fit, place, pq));

    // Preloaded (no frame), zero-sized frames, zero/NaN opacity, and non-HDR transfers do not promote.
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, None));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, Some((Transfer::Pq, [0, 50]))));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, Some((Transfer::Pq, [100, 0]))));
    assert!(!draw_is_visible_hdr10(rect, clip, 0.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, clip, -0.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, clip, f32::NAN, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, Some((Transfer::Linear, [100, 50]))));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, vp, fit, place, Some((Transfer::Srgb, [100, 50]))));

    // Zero-sized, off-screen, clipped, non-finite, and zero-viewport draws do not promote.
    assert!(!draw_is_visible_hdr10([10.0, 10.0, 0.0, 50.0], clip, 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10([10.0, 10.0, 50.0, -1.0], clip, 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10([900.0, 10.0, 50.0, 50.0], clip, 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, [200.0, 0.0, 300.0, 100.0], 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10([f32::NAN, 0.0, 50.0, 50.0], clip, 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, [0.0, 0.0, f32::INFINITY, 100.0], 1.0, vp, fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, (0, 600), fit, place, pq));
    assert!(!draw_is_visible_hdr10(rect, clip, 1.0, (800, 0), fit, place, pq));
}

#[test]
fn fitted_video_rect_prevents_letterbox_and_cropped_fill_hdr_promotion() {
    let vp = (800, 600);
    let centred = SurfacePlace::CENTRED;
    let wide = Some((Transfer::Pq, [100, 50]));
    let tall = Some((Transfer::Pq, [50, 100]));

    // Fit (contain) letterbox: [0, 0, 100, 100] with 2:1 video fits into [0, 25, 100, 50].
    let node = [0.0, 0.0, 100.0, 100.0];
    assert!(!draw_is_visible_hdr10(node, [0.0, 0.0, 100.0, 25.0], 1.0, vp, SurfaceFit::Fit, centred, wide));
    assert!(!draw_is_visible_hdr10(node, [0.0, 75.0, 100.0, 100.0], 1.0, vp, SurfaceFit::Fit, centred, wide));
    assert!(draw_is_visible_hdr10(node, [0.0, 0.0, 100.0, 26.0], 1.0, vp, SurfaceFit::Fit, centred, wide));
    // Viewport edge clipping that exposes only the top letterbox bar must not promote.
    assert!(!draw_is_visible_hdr10([0.0, 575.0, 100.0, 100.0], [0.0, 0.0, 800.0, 600.0], 1.0, vp, SurfaceFit::Fit, centred, wide));
    // Anchoring to Start places the fitted rect at [0, 0, 100, 50].
    let top_left = SurfacePlace::anchored(Align::Start, Align::Start);
    assert!(draw_is_visible_hdr10(node, [0.0, 0.0, 100.0, 25.0], 1.0, vp, SurfaceFit::Fit, top_left, wide));
    assert!(!draw_is_visible_hdr10(node, [0.0, 50.0, 100.0, 100.0], 1.0, vp, SurfaceFit::Fit, top_left, wide));

    // Fit (contain) pillarbox: [0, 0, 100, 100] with 1:2 video fits into [25, 0, 50, 100].
    assert!(!draw_is_visible_hdr10(node, [0.0, 0.0, 25.0, 100.0], 1.0, vp, SurfaceFit::Fit, centred, tall));
    assert!(draw_is_visible_hdr10(node, [0.0, 0.0, 26.0, 100.0], 1.0, vp, SurfaceFit::Fit, centred, tall));

    // Fill (cover): [100, 0, 100, 100] with 2:1 video overflows to [50, 0, 200, 100], cropped to node.
    let fill_node = [100.0, 0.0, 100.0, 100.0];
    assert!(!draw_is_visible_hdr10(fill_node, [50.0, 0.0, 100.0, 100.0], 1.0, vp, SurfaceFit::Fill, centred, Some((Transfer::Pq, [200, 100]))));
    assert!(draw_is_visible_hdr10(fill_node, [99.0, 0.0, 101.0, 100.0], 1.0, vp, SurfaceFit::Fill, centred, Some((Transfer::Pq, [200, 100]))));
    assert!(draw_is_visible_hdr10(fill_node, [100.0, 0.0, 200.0, 25.0], 1.0, vp, SurfaceFit::Fill, centred, Some((Transfer::Pq, [200, 100]))));

    // Stretch (fill) covers the entire node rectangle.
    assert!(draw_is_visible_hdr10(node, [0.0, 0.0, 100.0, 25.0], 1.0, vp, SurfaceFit::Stretch, centred, wide));
    assert!(!draw_is_visible_hdr10(node, [100.0, 0.0, 200.0, 100.0], 1.0, vp, SurfaceFit::Stretch, centred, wide));

    // Unscaled 10x10 frame centred in 100x100 node occupies [45, 45, 10, 10].
    let unscaled = SurfacePlace { anchor: [Align::Center; 2], unscaled: true };
    let small = Some((Transfer::Pq, [10, 10]));
    assert!(!draw_is_visible_hdr10(node, [0.0, 0.0, 45.0, 100.0], 1.0, vp, SurfaceFit::Stretch, unscaled, small));
    assert!(draw_is_visible_hdr10(node, [45.0, 45.0, 46.0, 46.0], 1.0, vp, SurfaceFit::Stretch, unscaled, small));
}

#[test]
fn supports_hdr10_pq_requires_both_format_and_color_space() {
    let empty = SurfaceCapabilities::default();
    assert!(!supports_hdr10_pq(&empty));

    let format_only = SurfaceCapabilities {
        formats: vec![TextureFormat::Rgb10a2Unorm],
        format_capabilities: vec![SurfaceFormatCapabilities {
            format: TextureFormat::Rgb10a2Unorm,
            color_spaces: SurfaceColorSpaces::SRGB,
        }],
        ..Default::default()
    };
    assert!(!supports_hdr10_pq(&format_only));

    let wrong_format_cs = SurfaceCapabilities {
        formats: vec![TextureFormat::Bgra8UnormSrgb],
        format_capabilities: vec![SurfaceFormatCapabilities {
            format: TextureFormat::Rgb10a2Unorm,
            color_spaces: SurfaceColorSpaces::BT2100_PQ,
        }],
        ..Default::default()
    };
    assert!(!supports_hdr10_pq(&wrong_format_cs));

    let supported = SurfaceCapabilities {
        formats: vec![TextureFormat::Bgra8UnormSrgb, TextureFormat::Rgb10a2Unorm],
        format_capabilities: vec![
            SurfaceFormatCapabilities {
                format: TextureFormat::Bgra8UnormSrgb,
                color_spaces: SurfaceColorSpaces::SRGB,
            },
            SurfaceFormatCapabilities {
                format: TextureFormat::Rgb10a2Unorm,
                color_spaces: SurfaceColorSpaces::SRGB | SurfaceColorSpaces::BT2100_PQ,
            },
        ],
        ..Default::default()
    };
    assert!(supports_hdr10_pq(&supported));
}
