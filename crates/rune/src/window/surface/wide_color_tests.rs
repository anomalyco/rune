use super::{blend_target, is_wide_color_config, select_surface_format, supports_wide_color};

fn apple_metal_caps(with_extended_linear: bool) -> rune_gpu::SurfaceCapabilities {
    use rune_gpu::TextureFormat as F;
    let formats = vec![F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba16Float, F::Rgb10a2Unorm];
    let format_capabilities = formats
        .iter()
        .map(|&format| {
            let mut color_spaces = rune_gpu::SurfaceColorSpaces::SRGB;
            if with_extended_linear && format == F::Rgba16Float {
                color_spaces |= rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
            }
            rune_gpu::SurfaceFormatCapabilities { format, color_spaces }
        })
        .collect();
    rune_gpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

fn win32_dx12_scrgb_caps() -> rune_gpu::SurfaceCapabilities {
    use rune_gpu::TextureFormat as F;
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
                F::Rgba16Float => rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
                F::Rgb10a2Unorm => {
                    rune_gpu::SurfaceColorSpaces::SRGB | rune_gpu::SurfaceColorSpaces::BT2100_PQ
                }
                _ => rune_gpu::SurfaceColorSpaces::SRGB,
            };
            rune_gpu::SurfaceFormatCapabilities { format, color_spaces }
        })
        .collect();
    rune_gpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![rune_gpu::PresentMode::Mailbox, rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
    }
}

fn vulkan_linux_caps(with_extended_linear: bool) -> rune_gpu::SurfaceCapabilities {
    use rune_gpu::TextureFormat as F;
    let mut formats = vec![F::Bgra8UnormSrgb, F::Bgra8Unorm];
    let mut format_capabilities = vec![
        rune_gpu::SurfaceFormatCapabilities {
            format: F::Bgra8UnormSrgb,
            color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
        },
        rune_gpu::SurfaceFormatCapabilities {
            format: F::Bgra8Unorm,
            color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
        },
    ];
    if with_extended_linear {
        formats.push(F::Rgba16Float);
        format_capabilities.push(rune_gpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        });
    }
    rune_gpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![rune_gpu::PresentMode::Mailbox, rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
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
            Some((rune_gpu::TextureFormat::Bgra8Unorm, vec![], rune_gpu::SurfaceColorSpace::Auto)),
        );
        assert_eq!(
            select_surface_format(&caps, false, false),
            Some((rune_gpu::TextureFormat::Bgra8UnormSrgb, vec![], rune_gpu::SurfaceColorSpace::Auto)),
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
                    rune_gpu::TextureFormat::Rgba16Float,
                    vec![],
                    rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear,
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
            Some((rune_gpu::TextureFormat::Bgra8Unorm, vec![], rune_gpu::SurfaceColorSpace::Auto)),
            "{label} falls back cleanly to 8-bit non-sRGB for srgb_blend=true",
        );
        assert_eq!(
            select_surface_format(&caps, false, true),
            Some((rune_gpu::TextureFormat::Bgra8UnormSrgb, vec![], rune_gpu::SurfaceColorSpace::Auto)),
            "{label} falls back cleanly to 8-bit sRGB for srgb_blend=false",
        );
    }
}

#[test]
fn wide_color_falls_back_with_view_format_on_srgb_only_sdr_surface() {
    use rune_gpu::TextureFormat as F;
    let caps = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Rgba8UnormSrgb],
        format_capabilities: vec![rune_gpu::SurfaceFormatCapabilities {
            format: F::Rgba8UnormSrgb,
            color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
        }],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&caps));
    assert_eq!(
        select_surface_format(&caps, true, true),
        Some((F::Rgba8UnormSrgb, vec![F::Rgba8Unorm], rune_gpu::SurfaceColorSpace::Auto)),
    );
    assert_eq!(
        select_surface_format(&caps, false, true),
        Some((F::Rgba8UnormSrgb, vec![], rune_gpu::SurfaceColorSpace::Auto)),
    );
}

#[test]
fn wide_color_requires_rgba16float_with_extended_srgb_linear_in_both_lists() {
    use rune_gpu::TextureFormat as F;

    // Non-linear / HDR-only color spaces on Rgba16Float must not trigger ExtendedSrgbLinear.
    let non_linear_only = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm, F::Rgba16Float],
        format_capabilities: vec![rune_gpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: rune_gpu::SurfaceColorSpaces::SRGB
                | rune_gpu::SurfaceColorSpaces::DISPLAY_P3
                | rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB
                | rune_gpu::SurfaceColorSpaces::BT2100_PQ,
        }],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&non_linear_only));
    assert_eq!(
        select_surface_format(&non_linear_only, true, true),
        Some((F::Bgra8Unorm, vec![], rune_gpu::SurfaceColorSpace::Auto)),
    );

    // EXTENDED_SRGB_LINEAR on a non-Rgba16Float format must not select Rgba16Float.
    let wrong_format = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm, F::Rgb10a2Unorm],
        format_capabilities: vec![rune_gpu::SurfaceFormatCapabilities {
            format: F::Rgb10a2Unorm,
            color_spaces: rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        }],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&wrong_format));
    assert_eq!(
        select_surface_format(&wrong_format, true, true),
        Some((F::Bgra8Unorm, vec![], rune_gpu::SurfaceColorSpace::Auto)),
    );

    // format_capabilities advertising Rgba16Float when absent from caps.formats falls back.
    let missing_from_formats = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
        format_capabilities: vec![rune_gpu::SurfaceFormatCapabilities {
            format: F::Rgba16Float,
            color_spaces: rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        }],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    };
    assert!(!supports_wide_color(&missing_from_formats));
    assert_eq!(
        select_surface_format(&missing_from_formats, true, true),
        Some((F::Bgra8Unorm, vec![], rune_gpu::SurfaceColorSpace::Auto)),
    );

    // Empty capabilities return None.
    let empty = rune_gpu::SurfaceCapabilities {
        formats: vec![],
        format_capabilities: vec![],
        present_modes: vec![],
        alpha_modes: vec![],
        usages: rune_gpu::TextureUsages::empty(),
    };
    assert!(!supports_wide_color(&empty));
    assert_eq!(select_surface_format(&empty, true, true), None);
}

#[test]
fn is_wide_color_config_only_matches_rgba16float_extended_linear_srgb() {
    let base = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: 64,
        height: 64,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: rune_gpu::SurfaceColorSpace::Auto,
    };
    assert!(!is_wide_color_config(&base));
    assert!(!is_wide_color_config(&rune_gpu::SurfaceConfiguration {
        format: rune_gpu::TextureFormat::Rgba16Float,
        ..base.clone()
    }));
    assert!(is_wide_color_config(&rune_gpu::SurfaceConfiguration {
        format: rune_gpu::TextureFormat::Rgba16Float,
        color_space: rune_gpu::SurfaceColorSpace::ExtendedSrgbLinear,
        ..base
    }));
}

#[test]
fn blend_target_renders_through_the_unencoded_view_only_when_blending_in_srgb() {
    use rune_gpu::TextureFormat as F;
    let caps = apple_metal_caps(false);
    let (srgb_surface, ..) = select_surface_format(&caps, true, false).unwrap();
    let (linear_surface, ..) = select_surface_format(&caps, false, false).unwrap();
    assert_eq!(blend_target(srgb_surface, true), F::Bgra8Unorm);
    assert_eq!(blend_target(linear_surface, false), F::Bgra8UnormSrgb);
    assert_eq!(blend_target(F::Bgra8UnormSrgb, true), F::Bgra8Unorm);
    assert_eq!(blend_target(F::Rgba16Float, false), F::Rgba16Float);
    assert_eq!(blend_target(F::Rgba16Float, true), F::Rgba16Float);
}

fn apple_metal_caps_full() -> rune_gpu::SurfaceCapabilities {
    use rune_gpu::TextureFormat as F;
    let formats = vec![F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba16Float, F::Rgb10a2Unorm];
    let format_capabilities = formats
        .iter()
        .map(|&format| {
            let color_spaces = if format == F::Rgba16Float {
                rune_gpu::SurfaceColorSpaces::SRGB
                    | rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR
                    | rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB
            } else {
                rune_gpu::SurfaceColorSpaces::SRGB
            };
            rune_gpu::SurfaceFormatCapabilities { format, color_spaces }
        })
        .collect();
    rune_gpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

fn vulkan_extended_srgb_caps(with_linear: bool, with_nonlinear: bool) -> rune_gpu::SurfaceCapabilities {
    use rune_gpu::TextureFormat as F;
    let mut spaces = rune_gpu::SurfaceColorSpaces::empty();
    if with_linear {
        spaces |= rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
    }
    if with_nonlinear {
        spaces |= rune_gpu::SurfaceColorSpaces::EXTENDED_SRGB;
    }
    rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm, F::Rgba16Float],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities { format: F::Bgra8UnormSrgb, color_spaces: rune_gpu::SurfaceColorSpaces::SRGB },
            rune_gpu::SurfaceFormatCapabilities { format: F::Bgra8Unorm, color_spaces: rune_gpu::SurfaceColorSpaces::SRGB },
            rune_gpu::SurfaceFormatCapabilities { format: F::Rgba16Float, color_spaces: spaces },
        ],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

fn make_cfg(format: rune_gpu::TextureFormat, color_space: rune_gpu::SurfaceColorSpace) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: 64,
        height: 64,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space,
    }
}

#[test]
fn wide_color_blend_builder_defaults_linear_and_retains_opt_in() {
    use crate::{App, AppSpec, WideColorBlend, WindowSpec, el};
    assert_eq!(WideColorBlend::default(), WideColorBlend::Linear);
    let spec = || AppSpec::new("wc", (320.0, 200.0), || (), |_, _| el());

    let default_app = App::new(spec()).wide_color(true);
    assert!(default_app.wide_color);
    assert_eq!(default_app.wide_color_blend, WideColorBlend::Linear);

    let srgb_app = App::new(spec()).wide_color(true).wide_color_blend(WideColorBlend::Srgb);
    assert_eq!(srgb_app.wide_color_blend, WideColorBlend::Srgb);
    assert_eq!(srgb_app.wide_color_blend(WideColorBlend::Linear).wide_color_blend, WideColorBlend::Linear);

    let from_app = WindowSpec::from_app("p", App::new(spec()).wide_color(true).wide_color_blend(WideColorBlend::Srgb));
    assert_eq!(from_app.app.wide_color_blend, WideColorBlend::Srgb);

    let via_spec = WindowSpec::new("p", spec()).wide_color(true).wide_color_blend(WideColorBlend::Srgb);
    assert_eq!(via_spec.app.wide_color_blend, WideColorBlend::Srgb);
}

#[test]
fn wide_color_blend_srgb_selects_extended_srgb_and_preserves_linear_default() {
    use super::{
        WideColorBlend, effective_srgb_blend_for_config, select_surface_format_with,
        supports_wide_color_srgb, wide_color_space_of,
    };
    use rune_gpu::{SurfaceColorSpace as CS, TextureFormat as F};

    for (label, caps) in [
        ("apple_metal", apple_metal_caps_full()),
        ("vulkan_both", vulkan_extended_srgb_caps(true, true)),
    ] {
        assert!(supports_wide_color_srgb(&caps), "{label}");
        // Default `WideColorBlend::Linear` stays backward-compatible: linear-light (`srgb_blend == false`).
        let (fmt, views, space) = select_surface_format_with(&caps, true, true, WideColorBlend::Linear).unwrap();
        assert_eq!((fmt, views, space), (F::Rgba16Float, vec![], CS::ExtendedSrgbLinear), "{label} default");
        let linear_cfg = make_cfg(fmt, space);
        assert!(is_wide_color_config(&linear_cfg));
        assert_eq!(wide_color_space_of(&linear_cfg), Some(CS::ExtendedSrgbLinear));
        assert!(!effective_srgb_blend_for_config(&linear_cfg, true));

        // Opt-in `WideColorBlend::Srgb` with `srgb_blend = true` selects `ExtendedSrgb` (`srgb_blend == true`).
        let (fmt, views, space) = select_surface_format_with(&caps, true, true, WideColorBlend::Srgb).unwrap();
        assert_eq!((fmt, views, space), (F::Rgba16Float, vec![], CS::ExtendedSrgb), "{label} srgb");
        let srgb_cfg = make_cfg(fmt, space);
        assert!(is_wide_color_config(&srgb_cfg));
        assert_eq!(wide_color_space_of(&srgb_cfg), Some(CS::ExtendedSrgb));
        assert!(effective_srgb_blend_for_config(&srgb_cfg, true));

        // Explicit `srgb_blend = false` still picks `ExtendedSrgbLinear`.
        let (fmt, views, space) = select_surface_format_with(&caps, false, true, WideColorBlend::Srgb).unwrap();
        assert_eq!((fmt, views, space), (F::Rgba16Float, vec![], CS::ExtendedSrgbLinear), "{label} srgb off");

        // With `wide_color = false`, `wide_color_blend` is ignored (standard SDR).
        let (fmt, views, space) = select_surface_format_with(&caps, true, false, WideColorBlend::Srgb).unwrap();
        assert_eq!((fmt, views, space), (F::Bgra8Unorm, vec![], CS::Auto), "{label} wide off");
        let sdr_cfg = make_cfg(fmt, space);
        assert_eq!(wide_color_space_of(&sdr_cfg), None);
        assert!(effective_srgb_blend_for_config(&sdr_cfg, true));
        assert!(!effective_srgb_blend_for_config(&sdr_cfg, false));
    }
}

#[test]
fn wide_color_blend_srgb_fallback_and_live_reblend_matrix() {
    use super::{
        WideColorBlend, effective_srgb_blend_for_config, resolve_wide_color_reblend,
        select_surface_format_with, supports_wide_color_srgb,
    };
    use rune_gpu::{SurfaceColorSpace as CS, TextureFormat as F};

    // DX12 scRGB / linear-only Vulkan: falls back to linear wide-color (`srgb_blend == false`).
    let dx12 = win32_dx12_scrgb_caps();
    assert!(!supports_wide_color_srgb(&dx12));
    let (fmt, views, space) = select_surface_format_with(&dx12, true, true, WideColorBlend::Srgb).unwrap();
    assert_eq!((fmt, views, space), (F::Rgba16Float, vec![], CS::ExtendedSrgbLinear));
    assert!(!effective_srgb_blend_for_config(&make_cfg(fmt, space), true));
    assert_eq!(resolve_wide_color_reblend(&dx12, CS::ExtendedSrgbLinear, true), (CS::ExtendedSrgbLinear, false));
    assert_eq!(resolve_wide_color_reblend(&dx12, CS::ExtendedSrgbLinear, false), (CS::ExtendedSrgbLinear, false));

    // Nonlinear-only Vulkan (`EXTENDED_SRGB` without `EXTENDED_SRGB_LINEAR`).
    let nl_only = vulkan_extended_srgb_caps(false, true);
    assert_eq!(
        select_surface_format_with(&nl_only, true, true, WideColorBlend::Srgb),
        Some((F::Rgba16Float, vec![], CS::ExtendedSrgb)),
    );
    assert_eq!(
        select_surface_format_with(&nl_only, false, true, WideColorBlend::Srgb),
        Some((F::Bgra8UnormSrgb, vec![], CS::Auto)),
    );
    assert_eq!(
        select_surface_format_with(&nl_only, true, true, WideColorBlend::Linear),
        Some((F::Bgra8Unorm, vec![], CS::Auto)),
    );
    assert_eq!(resolve_wide_color_reblend(&nl_only, CS::ExtendedSrgb, false), (CS::ExtendedSrgb, true));

    // Full Metal / dual Vulkan: live toggle switches cleanly both ways.
    let metal = apple_metal_caps_full();
    assert_eq!(resolve_wide_color_reblend(&metal, CS::ExtendedSrgbLinear, true), (CS::ExtendedSrgb, true));
    assert_eq!(resolve_wide_color_reblend(&metal, CS::ExtendedSrgb, false), (CS::ExtendedSrgbLinear, false));

    // SDR-only fallback when neither extended space is advertised.
    let sdr = vulkan_linux_caps(false);
    assert_eq!(
        select_surface_format_with(&sdr, true, true, WideColorBlend::Srgb),
        Some((F::Bgra8Unorm, vec![], CS::Auto)),
    );
}

#[test]
fn clear_color_uses_extended_srgb_encode_for_negative_p3_channels() {
    use crate::{Color, Env, Runtime, el};
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let mut rt = Runtime::new(
        p3_red,
        |c: &Color, _| el().w_full().h_full().fill(*c),
        (16.0, 16.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let enc = rt.core().clear_color();
    assert!((enc[0] - crate::color::extended_srgb_encode(p3_red.r)).abs() < 1e-6);
    assert!((enc[1] - crate::color::extended_srgb_encode(p3_red.g)).abs() < 1e-6);
    assert!((enc[2] - crate::color::extended_srgb_encode(p3_red.b)).abs() < 1e-6);
    assert!(enc[1] > -0.24 && enc[1] < -0.22, "sign-preserving negative P3 green: {enc:?}");

    rt.set_srgb_blend(false);
    rt.frame(1.0 / 60.0);
    let lin = rt.core().clear_color();
    assert_eq!(lin, [p3_red.r, p3_red.g, p3_red.b, 1.0]);
}

#[test]
fn offscreen_rgba16float_srgb_blend_matches_sdr_and_preserves_p3_gamut() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, f16_bits_to_f32};
    use crate::{Color, El, Env, Runtime, el, row};

    fn view(_: &(), _: &mut crate::Cx<()>) -> El {
        let p3_red = Color::p3(1.0, 0.0, 0.0);
        row()
            .size(80.0, 16.0)
            // Tile 0 (x = 0..16): translucent white fill over black (gamma vs linear compositing).
            .child(
                el().size(16.0, 16.0)
                    .fill(Color::BLACK)
                    .child(el().w_full().h_full().fill(Color::WHITE.alpha(0.5))),
            )
            // Tile 1 (x = 16..32): opaque Display P3 red (out-of-sRGB gamut preservation).
            .child(el().size(16.0, 16.0).fill(p3_red))
            // Tile 2 (x = 32..48): translucent Display P3 red over black (wide-gamut + gamma blend).
            .child(
                el().size(16.0, 16.0)
                    .fill(Color::BLACK)
                    .child(el().w_full().h_full().fill(p3_red.alpha(0.5))),
            )
            // Spacer (x = 48..64): keeps Tile 3's blur well clear of Tile 2.
            .child(el().size(16.0, 16.0).fill(Color::WHITE))
            // Tile 3 (x = 64..80): drop shadow over white background (shadow falloff parity with SDR).
            .child(
                el().size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .child(el().size(16.0, 6.0).fill(Color::WHITE).shadow(4.0, 6.0, Color::BLACK.alpha(0.6))),
            )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (80u32, 16u32);
    let p3_red = Color::p3(1.0, 0.0, 0.0);

    // 1. SDR `Rgba8Unorm` reference (`srgb_blend = true`).
    let mut sdr_rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    let mut sdr_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let sdr_target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    sdr_rt.frame(0.0);
    sdr_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &sdr_target, &mut sdr_rt);
    let sdr_px = sdr_target.read(&gpu.device);
    let sdr_blend_r = sdr_px[((8 * w + 8) * 4) as usize];

    // 2. Wide `Rgba16Float` with `srgb_blend = true` (ExtendedSrgb gamma blending).
    let mut wide_srgb_rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    let mut wide_srgb_renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    assert!(!wide_srgb_renderer.srgb_blend(), "Rgba16Float defaults to linear-light blending");
    wide_srgb_renderer.set_srgb_blend(true);
    assert!(wide_srgb_renderer.srgb_blend());
    let wide_srgb_target = Offscreen::with_format(&gpu.device, w, h, rune_gpu::TextureFormat::Rgba16Float);
    wide_srgb_rt.frame(0.0);
    wide_srgb_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &wide_srgb_target, &mut wide_srgb_rt);
    let wide_srgb_raw = wide_srgb_target.read(&gpu.device);
    let sample_f16 = |buf: &[u8], x: u32, y: u32| -> [f32; 4] {
        let i = ((y * w + x) * 8) as usize;
        [
            f16_bits_to_f32(u16::from_le_bytes([buf[i], buf[i + 1]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 2], buf[i + 3]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 4], buf[i + 5]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 6], buf[i + 7]])),
        ]
    };

    // Translucent 50% white over black matches SDR srgb_blend (`0.5` -> byte 128).
    let blend_px = sample_f16(&wide_srgb_raw, 8, 8);
    let blend_byte = (blend_px[0] * 255.0).round() as u8;
    assert!((blend_px[0] - 0.5).abs() < 0.005, "gamma blend 50% white over black: {blend_px:?}");
    assert!(blend_byte.abs_diff(sdr_blend_r) <= 1, "wide srgb {blend_byte} vs sdr {sdr_blend_r}");

    // Drop shadow over white matches SDR srgb_blend falloff (within 1 LSB).
    let sdr_shadow_r = sdr_px[((10 * w + 72) * 4) as usize];
    assert!(sdr_shadow_r < 250 && sdr_shadow_r > 80, "expected mid shadow pixel, got {sdr_shadow_r}");
    let wide_shadow_byte = (sample_f16(&wide_srgb_raw, 72, 10)[0] * 255.0).round() as u8;
    assert!(wide_shadow_byte.abs_diff(sdr_shadow_r) <= 1, "shadow wide srgb {wide_shadow_byte} vs sdr {sdr_shadow_r}");

    // Opaque Display P3 red retains extended-range R > 1.0 and sign-preserving negative G, B.
    let p3_px = sample_f16(&wide_srgb_raw, 24, 8);
    assert!(p3_px[0] > 1.08 && p3_px[1] < -0.22 && p3_px[1] > -0.24 && p3_px[2] < -0.14, "p3 red: {p3_px:?}");
    let decoded_p3 = Color {
        r: crate::color::extended_srgb_decode(p3_px[0]),
        g: crate::color::extended_srgb_decode(p3_px[1]),
        b: crate::color::extended_srgb_decode(p3_px[2]),
        a: p3_px[3],
    }
    .to_p3();
    assert!((decoded_p3[0] - 1.0).abs() < 0.005 && decoded_p3[1].abs() < 0.005 && decoded_p3[2].abs() < 0.005, "{decoded_p3:?}");

    // Translucent 50% Display P3 red over black blends in extended gamma space without clamping negative G/B.
    let p3_half = sample_f16(&wide_srgb_raw, 40, 8);
    assert!((p3_half[0] - p3_px[0] * 0.5).abs() < 0.005 && p3_half[1] < -0.10, "p3 half: {p3_half:?}");

    // 3. Wide `Rgba16Float` with default linear-light blending (`srgb_blend = false`) stays distinct.
    let mut wide_lin_rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    wide_lin_rt.set_srgb_blend(false);
    let mut wide_lin_renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let wide_lin_target = Offscreen::with_format(&gpu.device, w, h, rune_gpu::TextureFormat::Rgba16Float);
    wide_lin_rt.frame(0.0);
    wide_lin_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &wide_lin_target, &mut wide_lin_rt);
    let lin_blend_px = sample_f16(&wide_lin_target.read(&gpu.device), 8, 8);
    let lin_as_srgb_byte = (crate::color::srgb_encode(lin_blend_px[0]) * 255.0).round() as u8;
    assert!(lin_as_srgb_byte > sdr_blend_r + 40, "linear {lin_as_srgb_byte} should be lighter than srgb {sdr_blend_r}");

    // 4. Frame capture on gamma `Rgba16Float` avoids double-gamma and decodes linear P3 accurately.
    let srgb8_cap = crate::frame::capture::decode_region_to_straight_rgba_with(
        &wide_srgb_raw, (w * 8) as usize, [8, 8, 1, 1], rune_gpu::TextureFormat::Rgba16Float, true,
    ).unwrap();
    assert!(srgb8_cap[0].abs_diff(sdr_blend_r) <= 1, "capture srgb8 {srgb8_cap:?} vs sdr {sdr_blend_r}");
    let lin_cap = crate::frame::capture::decode_region_to_straight_linear_with(
        &wide_srgb_raw, (w * 8) as usize, [24, 8, 1, 1], rune_gpu::TextureFormat::Rgba16Float, true,
    ).unwrap();
    assert!((lin_cap[0][0] - p3_red.r).abs() < 0.005 && (lin_cap[0][1] - p3_red.g).abs() < 0.005, "lin cap: {:?}", lin_cap[0]);
}
