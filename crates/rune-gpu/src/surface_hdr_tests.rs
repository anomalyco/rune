//! Cross-platform deterministic unit tests for Metal surface color spaces, EDR headroom mapping,
//! and `EdrMetadata` validation.

use crate::types::{SurfaceColorSpace as CS, SurfaceColorSpaces as Flags, TextureFormat as F};

use super::{
    CgColorSpaceKey, ColorSpaceAction, ColorSpaceSupport, EdrMetadata, HDR10_CONTENT_INFO_LEN,
    HDR10_DISPLAY_INFO_LEN, HLG_AMBIENT_VIEWING_ENV_LEN, SURFACE_FORMATS,
    display_hdr_info_from_headroom, finite_f32, format_color_spaces, validate_color_space,
};

const ALL_SUPPORT: ColorSpaceSupport = ColorSpaceSupport {
    bt2100: true,
    extended_display_p3: true,
};

#[test]
fn display_hdr_info_idle_xdr_treats_zero_reference_as_none() {
    // Matches probe P1 on an M3 Max MacBook Pro Liquid Retina XDR panel (idle desktop).
    let info = display_hdr_info_from_headroom(1.0, Some(16.0), Some(0.0));
    assert_eq!(info.luminance, None);
    assert_eq!(info.chromaticity, None);
    assert_eq!(info.bits_per_color, None);
    let headroom = info.headroom.expect("headroom present");
    assert_eq!(headroom.current, Some(1.0));
    assert_eq!(headroom.potential, Some(16.0));
    assert_eq!(headroom.reference, None);
    let coarse = info.coarse.expect("coarse present");
    assert_eq!(coarse.high_dynamic_range, Some(false));
    assert_eq!(coarse.gamut, None);
}

#[test]
fn display_hdr_info_active_edr_and_reference_preset() {
    let climbing = display_hdr_info_from_headroom(1.29, Some(16.0), Some(0.0));
    assert_eq!(climbing.headroom.unwrap().current, Some(1.29));
    assert_eq!(climbing.headroom.unwrap().reference, None);
    assert_eq!(climbing.coarse.unwrap().high_dynamic_range, Some(true));

    let ref_mode = display_hdr_info_from_headroom(4.5, Some(16.0), Some(2.0));
    assert_eq!(ref_mode.headroom.unwrap().current, Some(4.5));
    assert_eq!(ref_mode.headroom.unwrap().potential, Some(16.0));
    assert_eq!(ref_mode.headroom.unwrap().reference, Some(2.0));
    assert_eq!(ref_mode.coarse.unwrap().high_dynamic_range, Some(true));

    // Negative reference value is treated as unknown (`None`).
    let neg_ref = display_hdr_info_from_headroom(2.0, Some(8.0), Some(-1.0));
    assert_eq!(neg_ref.headroom.unwrap().reference, None);
}

#[test]
fn display_hdr_info_ios_and_pre_10_15_omit_unavailable_fields() {
    let ios = display_hdr_info_from_headroom(2.25, Some(8.0), None);
    assert_eq!(ios.headroom.unwrap().current, Some(2.25));
    assert_eq!(ios.headroom.unwrap().potential, Some(8.0));
    assert_eq!(ios.headroom.unwrap().reference, None);
    assert_eq!(ios.coarse.unwrap().high_dynamic_range, Some(true));

    let legacy = display_hdr_info_from_headroom(1.0, None, None);
    assert_eq!(legacy.headroom.unwrap().current, Some(1.0));
    assert_eq!(legacy.headroom.unwrap().potential, None);
    assert_eq!(legacy.headroom.unwrap().reference, None);
    assert_eq!(legacy.coarse.unwrap().high_dynamic_range, Some(false));
}

#[test]
fn display_hdr_info_rejects_non_finite_and_f32_overflow() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let info = display_hdr_info_from_headroom(bad, Some(bad), Some(bad));
        let headroom = info.headroom.unwrap();
        assert_eq!(headroom.current, None);
        assert_eq!(headroom.potential, None);
        assert_eq!(headroom.reference, None);
        assert_eq!(info.coarse.unwrap().high_dynamic_range, None);
    }
    assert_eq!(finite_f32(f64::MAX), None);
    assert_eq!(finite_f32(-f64::MAX), None);
    assert_eq!(finite_f32(16.0), Some(16.0));
}

#[test]
fn format_color_spaces_matches_wgpu_hal_parity() {
    assert_eq!(
        format_color_spaces(F::Bgra8Unorm, ALL_SUPPORT),
        Flags::SRGB | Flags::DISPLAY_P3
    );
    assert_eq!(
        format_color_spaces(F::Bgra8UnormSrgb, ALL_SUPPORT),
        Flags::SRGB | Flags::DISPLAY_P3
    );
    assert_eq!(
        format_color_spaces(F::Rgb10a2Unorm, ALL_SUPPORT),
        Flags::SRGB | Flags::DISPLAY_P3 | Flags::BT2100_PQ | Flags::BT2100_HLG
    );
    assert_eq!(
        format_color_spaces(F::Rgba16Float, ALL_SUPPORT),
        Flags::SRGB
            | Flags::DISPLAY_P3
            | Flags::EXTENDED_SRGB_LINEAR
            | Flags::EXTENDED_SRGB
            | Flags::EXTENDED_DISPLAY_P3
            | Flags::BT2100_PQ
            | Flags::BT2100_HLG
    );
    assert_eq!(format_color_spaces(F::Rgba8Unorm, ALL_SUPPORT), Flags::empty());

    // Without BT.2100 or ExtendedDisplayP3 symbols on older OS releases:
    let no_dyn = ColorSpaceSupport {
        bt2100: false,
        extended_display_p3: false,
    };
    assert_eq!(
        format_color_spaces(F::Rgb10a2Unorm, no_dyn),
        Flags::SRGB | Flags::DISPLAY_P3
    );
    assert_eq!(
        format_color_spaces(F::Rgba16Float, no_dyn),
        Flags::SRGB | Flags::DISPLAY_P3 | Flags::EXTENDED_SRGB_LINEAR | Flags::EXTENDED_SRGB
    );
}

#[test]
fn validate_color_space_covers_all_variants_and_edr_flags() {
    let all_spaces = [
        CS::Auto,
        CS::Srgb,
        CS::DisplayP3,
        CS::ExtendedSrgbLinear,
        CS::ExtendedSrgb,
        CS::ExtendedDisplayP3,
        CS::Bt2100Pq,
        CS::Bt2100Hlg,
    ];
    for format in SURFACE_FORMATS {
        let advertised = format_color_spaces(format, ALL_SUPPORT);
        for space in all_spaces {
            let res = validate_color_space(format, space, ALL_SUPPORT);
            match space.to_color_spaces() {
                None => {
                    assert_eq!(res, Ok(ColorSpaceAction::PreserveAuto));
                    assert!(!res.unwrap().wants_edr());
                }
                Some(flag) if advertised.contains(flag) => {
                    let action = res.unwrap_or_else(|e| panic!("{format:?} + {space:?}: {e}"));
                    assert_eq!(action.wants_edr(), space.is_hdr(), "{space:?} EDR flag");
                }
                Some(_) => {
                    let err = res.expect_err(&format!("{format:?} + {space:?} must fail"));
                    assert!(err.contains("surface color space"), "unexpected message: {err}");
                }
            }
        }
    }

    // Symbol name check for every explicit CoreGraphics mapping.
    assert_eq!(CgColorSpaceKey::Srgb.symbol_name(), "kCGColorSpaceSRGB");
    assert_eq!(CgColorSpaceKey::DisplayP3.symbol_name(), "kCGColorSpaceDisplayP3");
    assert_eq!(
        CgColorSpaceKey::ExtendedSrgbLinear.symbol_name(),
        "kCGColorSpaceExtendedLinearSRGB"
    );
    assert_eq!(CgColorSpaceKey::ExtendedSrgb.symbol_name(), "kCGColorSpaceExtendedSRGB");
    assert_eq!(
        CgColorSpaceKey::ExtendedDisplayP3.symbol_name(),
        "kCGColorSpaceExtendedDisplayP3"
    );
    assert_eq!(CgColorSpaceKey::Bt2100Pq.symbol_name(), "kCGColorSpaceITUR_2100_PQ");
    assert_eq!(CgColorSpaceKey::Bt2100Hlg.symbol_name(), "kCGColorSpaceITUR_2100_HLG");

    // Non-surface formats reject wide-gamut / HDR spaces with clean validation errors.
    for space in [CS::DisplayP3, CS::ExtendedSrgbLinear, CS::ExtendedDisplayP3, CS::Bt2100Pq] {
        let err = validate_color_space(F::Depth32Float, space, ALL_SUPPORT).unwrap_err();
        assert!(err.contains("surface color space"), "{err}");
    }

    // OS availability gates report clean validation errors containing "surface color space".
    let no_bt2100 = ColorSpaceSupport { bt2100: false, extended_display_p3: true };
    assert!(validate_color_space(F::Rgb10a2Unorm, CS::Bt2100Pq, no_bt2100)
        .unwrap_err()
        .contains("surface color space"));
    assert!(validate_color_space(F::Rgba16Float, CS::Bt2100Hlg, no_bt2100)
        .unwrap_err()
        .contains("surface color space"));

    let no_ext_p3 = ColorSpaceSupport { bt2100: true, extended_display_p3: false };
    assert!(validate_color_space(F::Rgba16Float, CS::ExtendedDisplayP3, no_ext_p3)
        .unwrap_err()
        .contains("surface color space"));
}

#[test]
fn edr_metadata_validation_accepts_valid_and_rejects_malformed() {
    assert!(EdrMetadata::Hdr10 {
        min_nits: 0.005,
        max_nits: 1000.0,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(EdrMetadata::Hdr10 {
        min_nits: 0.0,
        max_nits: 400.0,
        optical_output_scale: 80.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10 {
        min_nits: -0.1,
        max_nits: 1000.0,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10 {
        min_nits: 1000.0,
        max_nits: 1000.0,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10 {
        min_nits: 0.005,
        max_nits: f32::INFINITY,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10 {
        min_nits: 0.005,
        max_nits: 1000.0,
        optical_output_scale: 0.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10 {
        min_nits: f32::NAN,
        max_nits: 1000.0,
        optical_output_scale: 100.0,
    }
    .is_valid());

    assert!(EdrMetadata::Hdr10Raw {
        display_info: Some(vec![0; HDR10_DISPLAY_INFO_LEN]),
        content_info: Some(vec![0; HDR10_CONTENT_INFO_LEN]),
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(EdrMetadata::Hdr10Raw {
        display_info: None,
        content_info: None,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10Raw {
        display_info: Some(vec![0; HDR10_DISPLAY_INFO_LEN - 1]),
        content_info: None,
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10Raw {
        display_info: None,
        content_info: Some(vec![0; HDR10_CONTENT_INFO_LEN + 1]),
        optical_output_scale: 100.0,
    }
    .is_valid());
    assert!(!EdrMetadata::Hdr10Raw {
        display_info: None,
        content_info: None,
        optical_output_scale: -10.0,
    }
    .is_valid());

    assert!(EdrMetadata::Hlg.is_valid());
    assert!(EdrMetadata::HlgWithAmbientViewingEnvironment(vec![0; HLG_AMBIENT_VIEWING_ENV_LEN])
        .is_valid());
    assert!(!EdrMetadata::HlgWithAmbientViewingEnvironment(vec![0; 7]).is_valid());
    assert!(!EdrMetadata::HlgWithAmbientViewingEnvironment(Vec::new()).is_valid());
}

#[test]
fn resolve_compact_wide_color_matches_opaque_extended_srgb_only() {
    use super::{CgColorSpaceKey, resolve_compact_wide_color};
    use crate::CompactWideColorFormat as CF;
    use crate::types::{CompositeAlphaMode as A, SurfaceColorSpace as CS, TextureFormat as F};

    // Opaque & Auto with Apple3+ and Rgba16Float pick BGR10_XR_sRGB / BGR10_XR + ExtendedSrgb layer tag.
    for alpha in [A::Opaque, A::Auto] {
        assert_eq!(
            resolve_compact_wide_color(true, true, F::Rgba16Float, alpha, CS::ExtendedSrgbLinear),
            Some((CF::Bgr10XrSrgb, CgColorSpaceKey::ExtendedSrgb)),
            "linear wide-color opaque ({alpha:?}) must pick BGR10_XR_sRGB + ExtendedSRGB"
        );
        assert_eq!(
            resolve_compact_wide_color(true, true, F::Rgba16Float, alpha, CS::ExtendedSrgb),
            Some((CF::Bgr10Xr, CgColorSpaceKey::ExtendedSrgb)),
            "gamma wide-color opaque ({alpha:?}) must pick BGR10_XR + ExtendedSRGB"
        );
    }

    // Compact off, non-Apple3 (Intel/AMD Mac), transparent alpha modes, SDR formats, and PQ/HLG stay Float16.
    assert_eq!(
        resolve_compact_wide_color(false, true, F::Rgba16Float, A::Opaque, CS::ExtendedSrgbLinear),
        None
    );
    assert_eq!(
        resolve_compact_wide_color(true, false, F::Rgba16Float, A::Opaque, CS::ExtendedSrgbLinear),
        None
    );
    for transparent in [A::PostMultiplied, A::PreMultiplied, A::Inherit] {
        assert_eq!(
            resolve_compact_wide_color(true, true, F::Rgba16Float, transparent, CS::ExtendedSrgbLinear),
            None,
            "transparent alpha mode {transparent:?} must stay Rgba16Float"
        );
        assert_eq!(
            resolve_compact_wide_color(true, true, F::Rgba16Float, transparent, CS::ExtendedSrgb),
            None,
            "transparent alpha mode {transparent:?} must stay Rgba16Float"
        );
    }
    for non_f16 in [F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgb10a2Unorm] {
        assert_eq!(
            resolve_compact_wide_color(true, true, non_f16, A::Opaque, CS::ExtendedSrgbLinear),
            None
        );
    }
    for other_cs in [CS::Auto, CS::Srgb, CS::DisplayP3, CS::ExtendedDisplayP3, CS::Bt2100Pq, CS::Bt2100Hlg] {
        assert_eq!(
            resolve_compact_wide_color(true, true, F::Rgba16Float, A::Opaque, other_cs),
            None,
            "non-extended-sRGB space {other_cs:?} must stay Rgba16Float"
        );
    }
    assert_eq!(CF::Bgr10Xr.bytes_per_pixel(), 4);
    assert_eq!(CF::Bgr10XrSrgb.bytes_per_pixel(), 4);
    assert_eq!(CF::Bgr10Xr.metal_raw_value(), 554);
    assert_eq!(CF::Bgr10XrSrgb.metal_raw_value(), 555);
}