//! Unit tests for Wayland `wp_color_management_v1` capability, luminance, and spec helpers.

use rune_wayland::wp::color_management::v1::client::wp_color_manager_v1::{
    Feature, Primaries, RenderIntent, TransferFunction,
};

use crate::platform::wayland_color::{WaylandColorLuminance, WaylandSurfaceTransfer};

use super::color::{
    ColorCapabilities, DEFAULT_SDR_REFERENCE_WHITE_NITS, StagedColorInfo, SurfaceColorSpec,
};

fn full_caps() -> ColorCapabilities {
    let mut caps = ColorCapabilities::default();
    caps.record_feature(Feature::Parametric);
    caps.record_feature(Feature::SetLuminances);
    caps.record_feature(Feature::SetMasteringDisplayPrimaries);
    caps.record_feature(Feature::ExtendedTargetVolume);
    caps.record_primaries(Primaries::Srgb);
    caps.record_tf(TransferFunction::ExtLinear);
    caps.record_tf(TransferFunction::ExtSrgb);
    caps.record_intent(RenderIntent::Perceptual);
    caps.done = true;
    caps
}

#[test]
fn capabilities_require_done_and_all_required_features() {
    let mut caps = full_caps();
    assert!(caps.supports_transfer(WaylandSurfaceTransfer::ExtendedLinear));
    assert!(caps.supports_transfer(WaylandSurfaceTransfer::ExtendedSrgb));
    assert!(caps.supports_extended_mastering_luminance());

    caps.done = false;
    assert!(!caps.supports_transfer(WaylandSurfaceTransfer::ExtendedLinear));
    caps.done = true;

    caps.set_luminances = false;
    assert!(!caps.supports_transfer(WaylandSurfaceTransfer::ExtendedLinear));
    caps.set_luminances = true;

    caps.tf_ext_srgb = false;
    assert!(caps.supports_transfer(WaylandSurfaceTransfer::ExtendedLinear));
    assert!(!caps.supports_transfer(WaylandSurfaceTransfer::ExtendedSrgb));

    caps.intents = 0;
    assert_eq!(caps.preferred_intent(), None);
    assert!(!caps.supports_transfer(WaylandSurfaceTransfer::ExtendedLinear));
}

#[test]
fn preferred_intent_prefers_perceptual_then_relative_bpc() {
    let mut caps = ColorCapabilities::default();
    caps.record_intent(RenderIntent::Saturation);
    assert_eq!(caps.preferred_intent(), Some(RenderIntent::Saturation));
    caps.record_intent(RenderIntent::Relative);
    assert_eq!(caps.preferred_intent(), Some(RenderIntent::Relative));
    caps.record_intent(RenderIntent::RelativeBpc);
    assert_eq!(caps.preferred_intent(), Some(RenderIntent::RelativeBpc));
    caps.record_intent(RenderIntent::Perceptual);
    assert_eq!(caps.preferred_intent(), Some(RenderIntent::Perceptual));
}

#[test]
fn staged_luminance_prefers_target_peak_and_rejects_zero() {
    // PQ container advertises 10_000 nits in `luminances`, while panel peak is in `target_luminance`.
    let pq = StagedColorInfo {
        luminances: Some((0, 10_000, 300)),
        target_luminance: Some((5, 1015)),
    };
    assert_eq!(
        pq.resolve_luminance(),
        Some(WaylandColorLuminance {
            min_lum_x10000: 5,
            peak_nits: 1015,
            reference_white_nits: 300,
        })
    );

    // Without `target_luminance`, falls back to `luminances.max_lum`.
    let sdr = StagedColorInfo { luminances: Some((2000, 203, 203)), target_luminance: None };
    assert_eq!(
        sdr.resolve_luminance(),
        Some(WaylandColorLuminance {
            min_lum_x10000: 2000,
            peak_nits: 203,
            reference_white_nits: 203,
        })
    );

    // Missing or zero reference/peak are rejected.
    assert_eq!(StagedColorInfo::default().resolve_luminance(), None);
    assert_eq!(
        StagedColorInfo { luminances: Some((0, 1000, 0)), target_luminance: None }
            .resolve_luminance(),
        None
    );
    assert_eq!(
        StagedColorInfo { luminances: Some((0, 0, 203)), target_luminance: Some((0, 0)) }
            .resolve_luminance(),
        None
    );
}

#[test]
fn surface_color_spec_anchors_reference_white_and_gates_mastering_luminance() {
    let mut caps = full_caps();
    // Before feedback arrives, defaults to BT.2408 203 nits with no mastering override.
    let initial = SurfaceColorSpec::from_state(
        caps,
        WaylandSurfaceTransfer::ExtendedLinear,
        None,
        true,
    )
    .expect("supported");
    assert_eq!(initial.reference_white_nits, DEFAULT_SDR_REFERENCE_WHITE_NITS);
    assert_eq!(initial.mastering_peak_nits, None);
    assert_eq!(initial.intent, RenderIntent::Perceptual);

    // HDR luminance includes mastering peak only when `extended_target_volume` is supported.
    let hdr = Some(WaylandColorLuminance {
        min_lum_x10000: 0,
        peak_nits: 1015,
        reference_white_nits: 300,
    });
    let with_hdr = SurfaceColorSpec::from_state(
        caps,
        WaylandSurfaceTransfer::ExtendedLinear,
        hdr,
        true,
    )
    .expect("supported");
    assert_eq!(with_hdr.reference_white_nits, 300);
    assert_eq!(with_hdr.mastering_peak_nits, Some(1015));

    // Retry without mastering luminance drops `mastering_peak_nits`.
    let no_master = SurfaceColorSpec::from_state(
        caps,
        WaylandSurfaceTransfer::ExtendedLinear,
        hdr,
        false,
    )
    .expect("supported");
    assert_eq!(no_master.mastering_peak_nits, None);

    // Missing `extended_target_volume` never emits mastering luminance above primary max.
    caps.extended_target_volume = false;
    let clamped = SurfaceColorSpec::from_state(
        caps,
        WaylandSurfaceTransfer::ExtendedLinear,
        hdr,
        true,
    )
    .expect("supported");
    assert_eq!(clamped.mastering_peak_nits, None);

    // SDR (peak <= reference) omits mastering luminance.
    caps.extended_target_volume = true;
    let sdr = Some(WaylandColorLuminance {
        min_lum_x10000: 0,
        peak_nits: 203,
        reference_white_nits: 203,
    });
    let sdr_spec = SurfaceColorSpec::from_state(
        caps,
        WaylandSurfaceTransfer::ExtendedLinear,
        sdr,
        true,
    )
    .expect("supported");
    assert_eq!(sdr_spec.mastering_peak_nits, None);
}
