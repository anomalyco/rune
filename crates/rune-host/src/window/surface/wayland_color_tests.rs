use rune_gpu::{
    CompositeAlphaMode, PresentMode, SurfaceCapabilities, SurfaceColorSpace, SurfaceColorSpaces,
    SurfaceConfiguration, SurfaceFormatCapabilities, TextureFormat, TextureUsages,
};
use winit::platform::wayland_color::{WaylandColorLuminance, WaylandSurfaceTransfer};

use crate::EdrHeadroom;

use super::{headroom_from_luminance, should_use_pass_through, transfer_for_color_space};

fn make_config(format: TextureFormat, color_space: SurfaceColorSpace) -> SurfaceConfiguration {
    SurfaceConfiguration {
        usage: TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space,
        width: 800,
        height: 600,
        present_mode: PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
    }
}

fn make_caps(rgba16f_spaces: SurfaceColorSpaces) -> SurfaceCapabilities {
    SurfaceCapabilities {
        formats: vec![TextureFormat::Bgra8UnormSrgb, TextureFormat::Rgba16Float],
        format_capabilities: vec![
            SurfaceFormatCapabilities {
                format: TextureFormat::Bgra8UnormSrgb,
                color_spaces: SurfaceColorSpaces::SRGB | SurfaceColorSpaces::PASS_THROUGH,
            },
            SurfaceFormatCapabilities {
                format: TextureFormat::Rgba16Float,
                color_spaces: rgba16f_spaces,
            },
        ],
        ..Default::default()
    }
}

#[test]
fn transfer_maps_only_extended_srgb() {
    assert_eq!(
        transfer_for_color_space(SurfaceColorSpace::ExtendedSrgbLinear),
        Some(WaylandSurfaceTransfer::ExtendedLinear)
    );
    assert_eq!(
        transfer_for_color_space(SurfaceColorSpace::ExtendedSrgb),
        Some(WaylandSurfaceTransfer::ExtendedSrgb)
    );
    assert_eq!(transfer_for_color_space(SurfaceColorSpace::Auto), None);
    assert_eq!(transfer_for_color_space(SurfaceColorSpace::Srgb), None);
    assert_eq!(transfer_for_color_space(SurfaceColorSpace::Bt2100Pq), None);
}

#[test]
fn pass_through_requires_wide_color_compositor_and_driver_support() {
    let with_pt =
        make_caps(SurfaceColorSpaces::EXTENDED_SRGB_LINEAR | SurfaceColorSpaces::PASS_THROUGH);
    let without_pt = make_caps(SurfaceColorSpaces::EXTENDED_SRGB_LINEAR);
    let wide = make_config(TextureFormat::Rgba16Float, SurfaceColorSpace::ExtendedSrgbLinear);
    let sdr = make_config(TextureFormat::Bgra8UnormSrgb, SurfaceColorSpace::Auto);

    assert!(should_use_pass_through(&with_pt, &wide, true));
    assert!(!should_use_pass_through(&with_pt, &wide, false));
    assert!(!should_use_pass_through(&without_pt, &wide, true));
    assert!(!should_use_pass_through(&with_pt, &sdr, true));
}

#[test]
fn headroom_from_luminance_computes_ratio_and_clamps_sdr() {
    let hypr = headroom_from_luminance(WaylandColorLuminance {
        min_lum_x10000: 0,
        peak_nits: 1015,
        reference_white_nits: 203,
    })
    .expect("valid HDR");
    assert!((hypr.current - 5.0).abs() < 1e-4);
    assert!((hypr.potential - 5.0).abs() < 1e-4);
    assert_eq!(hypr.reference, None);

    let kwin = headroom_from_luminance(WaylandColorLuminance {
        min_lum_x10000: 0,
        peak_nits: 1015,
        reference_white_nits: 300,
    })
    .expect("valid HDR");
    assert!((kwin.current - (1015.0 / 300.0)).abs() < 1e-4);

    assert_eq!(
        headroom_from_luminance(WaylandColorLuminance {
            min_lum_x10000: 0,
            peak_nits: 203,
            reference_white_nits: 203,
        }),
        Some(EdrHeadroom::SDR)
    );
    assert_eq!(
        headroom_from_luminance(WaylandColorLuminance {
            min_lum_x10000: 0,
            peak_nits: 100,
            reference_white_nits: 203,
        }),
        Some(EdrHeadroom::SDR)
    );
    assert_eq!(
        headroom_from_luminance(WaylandColorLuminance {
            min_lum_x10000: 0,
            peak_nits: 1000,
            reference_white_nits: 0,
        }),
        None
    );
    assert_eq!(
        headroom_from_luminance(WaylandColorLuminance {
            min_lum_x10000: 0,
            peak_nits: 0,
            reference_white_nits: 203,
        }),
        None
    );
}
