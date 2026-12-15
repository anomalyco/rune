//! Regression tests for `ActivePass::split_checked` diagnostics, transparent swapchain-configured
//! `backdrop_blur` targets, `resend_uploads` white-mask recovery, and `BackdropBlur::first`
//! binding recovery on reused pooled backdrops.

use super::{
    ActivePass, BackdropCopyMode, BackdropCopyPath, DIAGNOSTIC_TEST_LOCK, EffectPhase, Gpu,
    Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, NO_CLIP, OFFSCREEN_FORMAT, Renderer, SplitFailure,
};
use crate::{BackdropBlur, Color, El, Env, Runtime, el, row};

fn force_copy_texture_mode(renderer: &mut Renderer) {
    renderer.set_prefer_backdrop_blit(false);
    for bd in &mut renderer.backdrops {
        bd.last_copy.clear();
        bd.copy = BackdropCopyMode::CopyTexture;
    }
}

fn last_copy_for(renderer: &Renderer, format: rune_gpu::TextureFormat) -> Option<BackdropCopyPath> {
    renderer.backdrops.iter().find(|b| b.format == format)?.last_copy.get()
}

fn stripe_spread(rgba: &[u8], width: u32, y: u32, x0: u32, x1: u32) -> u8 {
    let (mut lo, mut hi) = (255u8, 0u8);
    for x in x0..x1 {
        let i = ((y * width + x) * 4) as usize;
        let luma = rgba[i];
        lo = lo.min(luma);
        hi = hi.max(luma);
    }
    hi.saturating_sub(lo)
}

#[test]
fn split_checked_reports_every_failure_variant_and_diagnostic_description() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let device = &gpu.device;
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.set_prefer_backdrop_blit(false);

    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("split diag target (no COPY_SRC)"),
        size: rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    // 1. Missing pooled backdrop for format.
    let mut enc = device.create_command_encoder(&Default::default());
    let pass = enc
        .begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("split missing pool"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    let mut active = ActivePass::owned(pass, &mut enc, &view);
    let err = active
        .split_checked(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [32, 32], false, None, |_, _| {})
        .err()
        .expect("missing pooled backdrop must fail");
    assert_eq!(err, SplitFailure::NoPooledBackdrop);
    let desc = err.describe(OFFSCREEN_FORMAT, false, &[]);
    assert!(desc.contains("no pooled backdrop") && desc.contains("Rgba8Unorm"), "desc={desc}");
    drop(active);

    // 2. Borrowed pass cannot split even when backdrop is pooled.
    renderer.ensure_backdrop(device, OFFSCREEN_FORMAT, [0, 0], [32, 32]);
    force_copy_texture_mode(&mut renderer);
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("split borrowed"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let mut active = ActivePass::borrowed(&mut pass);
        let err = active
            .split_checked(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [32, 32], false, None, |_, _| {})
            .err()
            .expect("borrowed pass must fail");
        assert_eq!(err, SplitFailure::BorrowedPass);
        let desc = err.describe(OFFSCREEN_FORMAT, false, &[OFFSCREEN_FORMAT]);
        assert!(desc.contains("borrowed pass") && desc.contains("Rgba8Unorm"), "desc={desc}");
    }

    // 3. Parked pass fails with ParkedPass.
    let mut parked = ActivePass::Parked;
    let err = parked
        .split_checked(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [32, 32], false, None, |_, _| {})
        .err()
        .expect("parked pass must fail");
    assert_eq!(err, SplitFailure::ParkedPass);
    assert!(err.describe(OFFSCREEN_FORMAT, false, &[OFFSCREEN_FORMAT]).contains("parked pass"));

    // 4. Owned pass on a RENDER_ATTACHMENT-only target without COPY_SRC fails with exact usage.
    let mut enc = device.create_command_encoder(&Default::default());
    let pass = enc
        .begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("split no copy_src"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    let mut active = ActivePass::owned(pass, &mut enc, &view);
    let err = active
        .split_checked(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [32, 32], false, None, |_, _| {})
        .err()
        .expect("target without COPY_SRC must fail on non-Metal CopyTexture mode");
    assert_eq!(
        err,
        SplitFailure::UnsupportedCopyPath {
            src_format: OFFSCREEN_FORMAT,
            src_usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            prefer_blit: false,
        }
    );
    let desc = err.describe(OFFSCREEN_FORMAT, false, &[OFFSCREEN_FORMAT]);
    assert!(
        desc.contains("no supported copy path")
            && desc.contains("RENDER_ATTACHMENT")
            && desc.contains("src_format=Rgba8Unorm")
            && desc.contains("pool=[Rgba8Unorm]"),
        "desc={desc}",
    );
    drop(active);
}

#[test]
fn ensure_backdrop_and_prepare_rebind_missing_backdrop_blur_first_binding() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (128u32, 128u32);
    let blur = Instance {
        rect: [16.0, 16.0, 64.0, 48.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };

    renderer.prepare(device, queue, &mut text.atlas, &[blur], size);
    assert!(renderer.backdrop_blur.as_ref().unwrap().has_backdrop_binding(OFFSCREEN_FORMAT));
    let bd = &renderer.backdrops[0];
    let (origin, bd_size) = (bd.origin, [bd.texture.width(), bd.texture.height()]);

    // Same-size reuse in `ensure_backdrop` must restore a missing `first` bind group.
    renderer.backdrop_blur.as_mut().unwrap().first.clear();
    assert!(!renderer.backdrop_blur.as_ref().unwrap().has_backdrop_binding(OFFSCREEN_FORMAT));
    renderer.ensure_backdrop(device, OFFSCREEN_FORMAT, origin, bd_size);
    assert!(
        renderer.backdrop_blur.as_ref().unwrap().has_backdrop_binding(OFFSCREEN_FORMAT),
        "ensure_backdrop reuse fast path must rebind missing BackdropBlur::first entry",
    );

    // `prepare` must also heal a missing `first` bind group on an existing `BackdropBlur`.
    renderer.backdrop_blur.as_mut().unwrap().first.clear();
    renderer.prepare(device, queue, &mut text.atlas, &[blur], size);
    assert!(
        renderer.backdrop_blur.as_ref().unwrap().has_backdrop_binding(OFFSCREEN_FORMAT),
        "prepare_backdrop_blur must rebind missing BackdropBlur::first entry",
    );
}

#[test]
fn gpu_transparent_backdrop_blur_recovers_white_mask_after_resend_uploads() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (200u32, 120u32);
    const ALPHA: f32 = 0.82;
    let expected_a = (ALPHA * 255.0).round() as i32;

    let view = |_: &(), _: &mut crate::Cx<()>| -> El {
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0).children((0..50).map(|i| {
            let c = if i % 2 == 0 { Color::BLACK.alpha(ALPHA) } else { Color::WHITE.alpha(ALPHA) };
            el().size(4.0, 120.0).fill(c)
        }));
        el().size(200.0, 120.0)
            .child(stripes)
            .child(
                el().absolute(40.0, 30.0)
                    .size(120.0, 60.0)
                    .radius(12.0)
                    .backdrop_blur(8.0)
                    .fill(Color::TRANSPARENT),
            )
    };

    let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(false, 1.0));
    rt.set_srgb_blend(true);
    rt.set_transparent(true);
    rt.frame(0.0);

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let core = rt.core_mut();
    // Frame 1 prepares and stages the initial 1x1 white mask upload, then loses that encoder
    // without submitting it (simulating an aborted submit / dropped encoder).
    renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);
    assert!(renderer.backdrop_blur.as_ref().unwrap().white_uploaded);
    {
        let mut abandoned = device.create_command_encoder(&Default::default());
        renderer.flush_uploads(&mut abandoned);
        drop(abandoned);
    }
    renderer.resend_uploads(&mut core.text.atlas);
    assert!(
        !renderer.backdrop_blur.as_ref().unwrap().white_uploaded,
        "resend_uploads must reset BackdropBlur::white_uploaded so translucent erase mask re-uploads",
    );

    // Frame 2 re-prepares and draws into a transparent target (`clear = [0; 4]`).
    renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);
    assert!(renderer.backdrop_blur.as_ref().unwrap().white_uploaded);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("transparent resend target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let readback = rune_staging::Readback::new(device, "transparent resend readback", size.0, size.1, 4);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target_view, [0.0; 4]);
    readback.copy_from(&mut encoder, &target);
    renderer.submit(queue, encoder);
    let px = readback.read(device);

    // Without the white mask re-upload, erase is a no-op and sharp stripes stay intact + alpha inflates.
    let spread = stripe_spread(&px, size.0, 60, 60, 140);
    assert!(spread <= 4, "transparent blur must erase sharp stripes after resend_uploads (spread={spread})");
    let mid = ((60 * size.0 + 100) * 4) as usize;
    assert!(
        (px[mid + 3] as i32 - expected_a).abs() <= 3,
        "transparent blur alpha must stay ~{expected_a} after resend_uploads, got {:?}",
        &px[mid..mid + 4],
    );
}

#[test]
fn gpu_transparent_swapchain_configured_target_splits_and_blurs_in_whole_frames_mode() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (256u32, 160u32);

    // Mirrors Linux/Wayland/Vulkan capabilities on a PreMultiplied transparent window.
    let caps_direct = rune_gpu::SurfaceCapabilities {
        formats: vec![
            rune_gpu::TextureFormat::Rgba8UnormSrgb,
            rune_gpu::TextureFormat::Rgba8Unorm,
            rune_gpu::TextureFormat::Bgra8UnormSrgb,
            rune_gpu::TextureFormat::Bgra8Unorm,
        ],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities {
                format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
            rune_gpu::SurfaceFormatCapabilities {
                format: rune_gpu::TextureFormat::Rgba8Unorm,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
        ],
        present_modes: vec![rune_gpu::PresentMode::Mailbox, rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
    };
    let cfg_direct = crate::window::surface_config_from_caps(
        &caps_direct,
        rune_gpu::Backend::Vulkan,
        size,
        true,
        true,
        false,
        crate::window::WideColorBlend::Linear,
        true,
        2,
    )
    .expect("direct Vulkan Wayland surface config");
    assert_eq!(cfg_direct.format, rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(cfg_direct.view_formats.is_empty());
    assert!(cfg_direct.usage.contains(rune_gpu::TextureUsages::COPY_SRC));
    assert!(cfg_direct.usage.contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));

    // Also test an sRGB-only swapchain format viewed as non-sRGB via `view_formats`.
    let caps_srgb_view = rune_gpu::SurfaceCapabilities {
        formats: vec![rune_gpu::TextureFormat::Rgba8UnormSrgb],
        format_capabilities: vec![rune_gpu::SurfaceFormatCapabilities {
            format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
            color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
        }],
        present_modes: vec![rune_gpu::PresentMode::Mailbox, rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
    };
    let cfg_srgb_view = crate::window::surface_config_from_caps(
        &caps_srgb_view,
        rune_gpu::Backend::Vulkan,
        size,
        true,
        true,
        false,
        crate::window::WideColorBlend::Linear,
        true,
        2,
    )
    .expect("view_formats Vulkan surface config");
    assert_eq!(cfg_srgb_view.format, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    assert_eq!(cfg_srgb_view.view_formats, vec![rune_gpu::TextureFormat::Rgba8Unorm]);

    fn view(with_blur: &bool, _: &mut crate::Cx<bool>) -> El {
        let stripes = row().size(256.0, 160.0).absolute(0.0, 0.0).children((0..64).map(|i| {
            let c = if i % 2 == 0 {
                Color::BLACK.alpha(0.9)
            } else {
                Color::WHITE.alpha(0.9)
            };
            el().size(4.0, 160.0).fill(c)
        }));
        let tint = Color { r: 0.14, g: 0.16, b: 0.22, a: 0.32 };
        let mut plain_cap = el().absolute(16.0, 24.0).size(100.0, 96.0).radius(16.0).fill(tint);
        let mut vib_cap = el().absolute(140.0, 24.0).size(100.0, 96.0).radius(16.0).fill(tint);
        if *with_blur {
            plain_cap = plain_cap.backdrop_blur(10.0);
            vib_cap = vib_cap.backdrop_blur(
                BackdropBlur::new(16.0).saturate(1.35).brightness(1.08),
            );
        }
        el().size(256.0, 160.0).child(stripes).child(plain_cap).child(vib_cap)
    }

    let render_case = |cfg: &rune_gpu::SurfaceConfiguration, with_blur: bool| -> (Vec<u8>, Option<BackdropCopyPath>) {
        let target_format = crate::window::blend_target(cfg.format, true);
        let mut rt = Runtime::new(with_blur, view, (size.0 as f32, size.1 as f32), Env::new(false, 1.0));
        rt.set_srgb_blend(true);
        rt.set_transparent(true);
        rt.frame(0.0);

        let mut renderer = Renderer::new(device, target_format);
        renderer.set_srgb_blend(true);
        let core = rt.core_mut();
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_backdrop_filters(core.backdrop_filters());
        renderer.prepare_ui(device, queue, &mut core.text.atlas, &core.instances, size);
        force_copy_texture_mode(&mut renderer);

        let swapchain_tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("swapchain-configured transparent target"),
            size: rune_gpu::Extent3d { width: cfg.width, height: cfg.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: cfg.format,
            usage: cfg.usage,
            view_formats: &cfg.view_formats,
        });
        let swapchain_view = swapchain_tex.create_view(&rune_gpu::TextureViewDescriptor {
            format: (target_format != cfg.format).then_some(target_format),
            ..Default::default()
        });
        let readback = rune_staging::Readback::new(device, "swapchain blur readback", size.0, size.1, 4);
        let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &swapchain_view, core.clear_color());
        readback.copy_from(&mut encoder, &swapchain_tex);
        renderer.submit(queue, encoder);
        let err = rune_core::task::block_on(scope.pop());
        assert!(err.is_none(), "validation error on swapchain-configured target: {err:?}");
        (readback.read(device), last_copy_for(&renderer, target_format))
    };

    let supports_view_formats = gpu
        .adapter
        .get_downlevel_capabilities()
        .flags
        .contains(rune_gpu::DownlevelFlags::VIEW_FORMATS);
    let mut cases: Vec<(&str, &rune_gpu::SurfaceConfiguration)> = vec![("direct Rgba8Unorm", &cfg_direct)];
    if supports_view_formats {
        cases.push(("sRGB view_formats", &cfg_srgb_view));
    }
    for (label, cfg) in cases {
        let (plain_px, _) = render_case(cfg, false);
        let (blur_px, copy_path) = render_case(cfg, true);
        assert_eq!(copy_path, Some(BackdropCopyPath::CopyTexture), "{label}: must copy via CopyTexture");

        let unblurred_left = stripe_spread(&plain_px, size.0, 72, 32, 100);
        let blurred_left = stripe_spread(&blur_px, size.0, 72, 32, 100);
        assert!(unblurred_left > 100, "{label}: plain left stripes must have high contrast ({unblurred_left})");
        assert!(blurred_left <= 6, "{label}: plain sigma=10 capsule must blur, not fill-only (spread={blurred_left})");

        let unblurred_right = stripe_spread(&plain_px, size.0, 72, 156, 224);
        let blurred_right = stripe_spread(&blur_px, size.0, 72, 156, 224);
        assert!(unblurred_right > 100, "{label}: plain right stripes must have high contrast ({unblurred_right})");
        assert!(blurred_right <= 6, "{label}: vibrancy sigma=16 capsule must blur, not fill-only (spread={blurred_right})");
    }
}

#[test]
fn gpu_draw_backdrop_blur_skips_composite_when_encode_batch_misses_first_bind() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (192u32, 96u32);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    // Separate the two sigma=8 blurs by 48 px (> 26 px blur reach + 1 px pad) so they share one
    // batch, and give both visible composite alpha so stale white pyramid pixels would show on
    // the solid-black frame-2 target if composited.
    let instances = [
        Instance {
            rect: [16.0, 16.0, 56.0, 56.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        Instance {
            rect: [120.0, 16.0, 56.0, 56.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        },
    ];
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert!(renderer.is_backdrop_blur_single_batch());

    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("encode_batch failure target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let readback = rune_staging::Readback::new(device, "encode_batch failure readback", size.0, size.1, 4);

    // Frame 1 encodes a solid-white pyramid into the shared blur texture.
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target_view, [1.0, 1.0, 1.0, 1.0]);
    renderer.submit(queue, enc1);
    let passes_after_frame1 = renderer.backdrop_blur_encoded_passes();
    assert!(passes_after_frame1 > 0, "frame 1 must encode the shared blur pyramid");

    // Remove the first-pass backdrop bind group without re-preparing, then draw into a solid-black
    // target: encode_batch must return false, and neither batch member may composite stale white
    // pyramid pixels or mark the batch ready.
    renderer.backdrop_blur.as_mut().unwrap().first.clear();
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target_view, [0.0, 0.0, 0.0, 1.0]);
    readback.copy_from(&mut enc2, &target);
    renderer.submit(queue, enc2);
    let px = readback.read(device);

    assert_eq!(
        renderer.backdrop_blur_encoded_passes(),
        passes_after_frame1,
        "skipped encode_batch must not record pyramid passes",
    );
    for (label, x, y) in [("first batch member", 44u32, 44u32), ("second batch member", 148u32, 44u32)] {
        let i = ((y * size.0 + x) * 4) as usize;
        assert_eq!(
            &px[i..i + 4],
            &[0, 0, 0, 255],
            "{label} must skip compositing stale white pyramid pixels when encode_batch returns false",
        );
    }
}

#[test]
fn missing_copy_src_on_effect_backdrop_and_backdrop_blur_emits_single_surface_fallback_diagnostic() {
    use std::sync::{Arc, Mutex};

    let _diag_lock = DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tid = std::thread::current().id();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (64u32, 64u32);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));

    // Target lacks both COPY_SRC and TEXTURE_BINDING, so both CopyTexture and Metal PreferBlit
    // paths hit `SplitFailure::UnsupportedCopyPath`.
    let no_copy_target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("missing COPY_SRC diagnostic target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let no_copy_view = no_copy_target.create_view(&Default::default());

    let effect_slot = Instance {
        rect: [8.0, 8.0, 48.0, 48.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [1.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: [8.0, 8.0, 56.0, 56.0],
        fade: [0; 4],
    };

    // 1. `El::effect_backdrop(true)` via `ActivePass::split` emits once across 2 frames.
    renderer.prepare(device, queue, &mut text.atlas, &[effect_slot], size);
    let effect_diags = Arc::new(Mutex::new(Vec::new()));
    let effect_sink = Arc::clone(&effect_diags);
    let tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() != tid {
            return;
        }
        if diag.code() == crate::DiagnosticCode::SurfaceFeatureFallback {
            effect_sink.lock().unwrap().push(diag.clone());
        }
    });
    let mut draw_calls = 0usize;
    for _ in 0..2 {
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_over_with_backdrop(&mut enc, &no_copy_view, &mut |phase, site| {
            if let EffectPhase::Draw(_) = phase {
                draw_calls += 1;
                assert!(site.backdrop.is_none(), "missing COPY_SRC must yield backdrop = None");
            }
        });
        renderer.submit(queue, enc);
    }
    drop(tap);
    assert_eq!(draw_calls, 2);
    {
        let list = effect_diags.lock().unwrap();
        assert_eq!(list.len(), 1, "ActivePass::split must emit once across 2 frames: {list:?}");
        assert_eq!(list[0].subsystem(), crate::DiagnosticSubsystem::Surface);
        assert_eq!(list[0].severity(), crate::DiagnosticSeverity::Degraded);
        assert!(list[0].message().contains("ActivePass::split"), "msg={}", list[0].message());
        assert!(list[0].message().contains("COPY_SRC"), "msg={}", list[0].message());
    }

    // 2. `El::backdrop_blur` via `draw_over` emits once across 2 frames.
    let blur = Instance {
        rect: [8.0, 8.0, 48.0, 48.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    renderer.prepare(device, queue, &mut text.atlas, &[blur], size);
    let blur_diags = Arc::new(Mutex::new(Vec::new()));
    let blur_sink = Arc::clone(&blur_diags);
    let tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() != tid {
            return;
        }
        if diag.code() == crate::DiagnosticCode::SurfaceFeatureFallback {
            blur_sink.lock().unwrap().push(diag.clone());
        }
    });
    for _ in 0..2 {
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_over(&mut enc, &no_copy_view);
        renderer.submit(queue, enc);
    }
    drop(tap);
    {
        let list = blur_diags.lock().unwrap();
        assert_eq!(list.len(), 1, "backdrop_blur must emit once across 2 frames: {list:?}");
        assert_eq!(list[0].subsystem(), crate::DiagnosticSubsystem::Surface);
        assert_eq!(list[0].severity(), crate::DiagnosticSeverity::Degraded);
        assert!(list[0].message().contains("backdrop_blur"), "msg={}", list[0].message());
        assert!(list[0].message().contains("COPY_SRC"), "msg={}", list[0].message());
    }

    // 3. Caller-owned `draw_range_with` (`ActivePass::Borrowed`) emits ZERO diagnostics.
    renderer.prepare(device, queue, &mut text.atlas, &[effect_slot], size);
    let borrowed_diags = Arc::new(Mutex::new(Vec::new()));
    let borrowed_sink = Arc::clone(&borrowed_diags);
    let tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() != tid {
            return;
        }
        if diag.code() == crate::DiagnosticCode::SurfaceFeatureFallback {
            borrowed_sink.lock().unwrap().push(diag.clone());
        }
    });
    let mut borrowed_calls = 0usize;
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("caller-owned draw_range_with"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &no_copy_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.draw_range_with(&mut pass, OFFSCREEN_FORMAT, 0..1, &mut |_pass, site| {
            borrowed_calls += 1;
            assert!(site.backdrop.is_none());
        });
    }
    renderer.submit(queue, enc);
    drop(tap);
    assert_eq!(borrowed_calls, 1);
    assert!(
        borrowed_diags.lock().unwrap().is_empty(),
        "caller-owned draw_range_with (BorrowedPass) must not emit missing COPY_SRC diagnostics",
    );
}
