use super::{blend_target, is_wide_color_config, select_surface_format, supports_wide_color};

fn apple_metal_caps(with_extended_linear: bool) -> wgpu::SurfaceCapabilities {
    use wgpu::TextureFormat as F;
    let formats = vec![F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba16Float, F::Rgb10a2Unorm];
    let format_capabilities = formats
        .iter()
        .map(|&format| {
            let mut color_spaces = wgpu::SurfaceColorSpaces::SRGB;
            if with_extended_linear && format == F::Rgba16Float {
                color_spaces |= wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
            }
            wgpu::SurfaceFormatCapabilities { format, color_spaces }
        })
        .collect();
    wgpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

fn win32_dx12_scrgb_caps() -> wgpu::SurfaceCapabilities {
    use wgpu::TextureFormat as F;
    let formats = vec![
        F::Bgra8UnormSrgb,
        F::Bgra8Unorm,
        F::Rgba8UnormSrgb,
        F::Rgba8Unorm,
        F::Rgb10a2Unorm,
        F::Rgba16Float,
    ];
    let format_capabilities = formats
        .iter()
        .map(|&format| {
            let color_spaces = match format {
                F::Rgba16Float => wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
                F::Rgb10a2Unorm => {
                    wgpu::SurfaceColorSpaces::SRGB | wgpu::SurfaceColorSpaces::BT2100_PQ
                }
                _ => wgpu::SurfaceColorSpaces::SRGB,
            };
            wgpu::SurfaceFormatCapabilities { format, color_spaces }
        })
        .collect();
    wgpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo],
        alpha_modes: vec![
            wgpu::CompositeAlphaMode::Opaque,
            wgpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
    }
}

fn vulkan_linux_caps(with_extended_linear: bool) -> wgpu::SurfaceCapabilities {
    use wgpu::TextureFormat as F;
    let mut formats = vec![F::Bgra8UnormSrgb, F::Bgra8Unorm];
    let mut format_capabilities = vec![
        wgpu::SurfaceFormatCapabilities {
            format: F::Bgra8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        },
        wgpu::SurfaceFormatCapabilities {
            format: F::Bgra8Unorm,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        },
    ];
    if with_extended_linear {
        formats.push(F::Rgba16Float);
        format_capabilities.push(wgpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        });
    }
    wgpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

#[test]
fn default_wide_color_off_keeps_standard_srgb_surface_format() {
    for caps in [
        apple_metal_caps(true),
        win32_dx12_scrgb_caps(),
        vulkan_linux_caps(true),
    ] {
        assert_eq!(
            select_surface_format(&caps, true, false),
            Some((wgpu::TextureFormat::Bgra8Unorm, vec![], wgpu::SurfaceColorSpace::Auto)),
        );
        assert_eq!(
            select_surface_format(&caps, false, false),
            Some((wgpu::TextureFormat::Bgra8UnormSrgb, vec![], wgpu::SurfaceColorSpace::Auto)),
        );
    }
}

#[test]
fn opt_in_wide_color_selects_rgba16float_extended_linear_srgb_when_supported() {
    let cases = [
        ("apple_metal", apple_metal_caps(true)),
        ("win32_dx12_scrgb", win32_dx12_scrgb_caps()),
        ("linux_vulkan_wayland", vulkan_linux_caps(true)),
    ];
    for (label, caps) in cases {
        assert!(supports_wide_color(&caps), "{label} should advertise wide color");
        // Regardless of initial srgb_blend flag, opt-in wide color uses linear Rgba16Float.
        for srgb_blend in [true, false] {
            assert_eq!(
                select_surface_format(&caps, srgb_blend, true),
                Some((
                    wgpu::TextureFormat::Rgba16Float,
                    vec![],
                    wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
                )),
                "{label} srgb_blend={srgb_blend}",
            );
        }
    }
}

#[test]
fn wide_color_falls_back_to_sdr_when_extended_linear_is_unsupported() {
    let cases = [
        ("metal_srgb_only_f16", apple_metal_caps(false)),
        ("linux_vulkan_sdr_only", vulkan_linux_caps(false)),
    ];
    for (label, caps) in cases {
        assert!(!supports_wide_color(&caps), "{label} must not advertise wide color");
        assert_eq!(
            select_surface_format(&caps, true, true),
            Some((wgpu::TextureFormat::Bgra8Unorm, vec![], wgpu::SurfaceColorSpace::Auto)),
            "{label} falls back cleanly to 8-bit non-sRGB for srgb_blend=true",
        );
        assert_eq!(
            select_surface_format(&caps, false, true),
            Some((wgpu::TextureFormat::Bgra8UnormSrgb, vec![], wgpu::SurfaceColorSpace::Auto)),
            "{label} falls back cleanly to 8-bit sRGB for srgb_blend=false",
        );
    }
}

#[test]
fn wide_color_falls_back_with_view_format_on_srgb_only_sdr_surface() {
    use wgpu::TextureFormat as F;
    let caps = wgpu::SurfaceCapabilities {
        formats: vec![F::Rgba8UnormSrgb],
        format_capabilities: vec![wgpu::SurfaceFormatCapabilities {
            format: F::Rgba8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        }],
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&caps));
    assert_eq!(
        select_surface_format(&caps, true, true),
        Some((F::Rgba8UnormSrgb, vec![F::Rgba8Unorm], wgpu::SurfaceColorSpace::Auto)),
    );
    assert_eq!(
        select_surface_format(&caps, false, true),
        Some((F::Rgba8UnormSrgb, vec![], wgpu::SurfaceColorSpace::Auto)),
    );
}

#[test]
fn wide_color_requires_rgba16float_with_extended_srgb_linear_in_both_lists() {
    use wgpu::TextureFormat as F;

    // Non-linear / HDR-only color spaces on Rgba16Float must not trigger ExtendedSrgbLinear.
    let non_linear_only = wgpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm, F::Rgba16Float],
        format_capabilities: vec![wgpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB
                | wgpu::SurfaceColorSpaces::DISPLAY_P3
                | wgpu::SurfaceColorSpaces::EXTENDED_SRGB
                | wgpu::SurfaceColorSpaces::BT2100_PQ,
        }],
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&non_linear_only));
    assert_eq!(
        select_surface_format(&non_linear_only, true, true),
        Some((F::Bgra8Unorm, vec![], wgpu::SurfaceColorSpace::Auto)),
    );

    // EXTENDED_SRGB_LINEAR on a non-Rgba16Float format must not select Rgba16Float.
    let wrong_format = wgpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm, F::Rgb10a2Unorm],
        format_capabilities: vec![wgpu::SurfaceFormatCapabilities {
            format: F::Rgb10a2Unorm,
            color_spaces: wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        }],
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&wrong_format));
    assert_eq!(
        select_surface_format(&wrong_format, true, true),
        Some((F::Bgra8Unorm, vec![], wgpu::SurfaceColorSpace::Auto)),
    );

    // format_capabilities advertising Rgba16Float when absent from caps.formats falls back.
    let missing_from_formats = wgpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
        format_capabilities: vec![wgpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        }],
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&missing_from_formats));
    assert_eq!(
        select_surface_format(&missing_from_formats, true, true),
        Some((F::Bgra8Unorm, vec![], wgpu::SurfaceColorSpace::Auto)),
    );

    // Empty capabilities return None.
    let empty = wgpu::SurfaceCapabilities {
        formats: vec![],
        format_capabilities: vec![],
        present_modes: vec![],
        alpha_modes: vec![],
        usages: wgpu::TextureUsages::empty(),
    };
    assert!(!supports_wide_color(&empty));
    assert_eq!(select_surface_format(&empty, true, true), None);
}

#[test]
fn is_wide_color_config_only_matches_rgba16float_extended_linear_srgb() {
    let base = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 64,
        height: 64,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: wgpu::SurfaceColorSpace::Auto,
    };
    assert!(!is_wide_color_config(&base));
    assert!(!is_wide_color_config(&wgpu::SurfaceConfiguration {
        format: wgpu::TextureFormat::Rgba16Float,
        ..base.clone()
    }));
    assert!(is_wide_color_config(&wgpu::SurfaceConfiguration {
        format: wgpu::TextureFormat::Rgba16Float,
        color_space: wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        ..base
    }));
}

#[test]
fn blend_target_renders_through_the_unencoded_view_only_when_blending_in_srgb() {
    use wgpu::TextureFormat as F;
    let caps = apple_metal_caps(false);
    let (srgb_surface, ..) = select_surface_format(&caps, true, false).unwrap();
    let (linear_surface, ..) = select_surface_format(&caps, false, false).unwrap();
    assert_eq!(blend_target(srgb_surface, true), F::Bgra8Unorm);
    assert_eq!(blend_target(linear_surface, false), F::Bgra8UnormSrgb);
    assert_eq!(blend_target(F::Bgra8UnormSrgb, true), F::Bgra8Unorm);
    assert_eq!(blend_target(F::Rgba16Float, false), F::Rgba16Float);
    assert_eq!(blend_target(F::Rgba16Float, true), F::Rgba16Float);
}
