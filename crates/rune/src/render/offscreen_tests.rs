use super::*;
use crate::render::{Gpu, Renderer};
use crate::{Color, Env, Runtime, el};

fn make_texture(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
    usage: rune_gpu::TextureUsages,
) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("offscreen-from-texture-test"),
        size: rune_gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

#[test]
fn from_texture_skips_readback_across_capture_formats_and_runs_before_submit() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let formats = [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::Rgb10a2Unorm,
        rune_gpu::TextureFormat::Rgba16Float,
    ];
    for format in formats {
        let tex = make_texture(
            &gpu.device,
            16,
            12,
            format,
            rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let target = Offscreen::from_texture(tex);
        assert!(
            !target.has_readback(),
            "{format:?} must not allocate readback"
        );
        assert_eq!(target.format(), format);
        assert_eq!((target.width, target.height), (16, 12));

        let mut renderer = Renderer::new(&gpu.device, format);
        let mut rt = Runtime::new(
            (),
            |_: &(), _| {
                el().w_full().h_full().fill(Color {
                    r: 1.0,
                    g: 0.25,
                    b: 0.125,
                    a: 1.0,
                })
            },
            (16.0, 12.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(renderer.srgb_blend());
        rt.frame(0.0);

        let mut hooked = false;
        let _sub = renderer.render_runtime_to_offscreen_with(
            &gpu.device,
            &gpu.queue,
            &target,
            &mut rt,
            |encoder| {
                encoder.insert_debug_marker("before-submit-hook");
                hooked = true;
            },
        );
        assert!(
            hooked,
            "before_submit must run before queue.submit for {format:?}"
        );
        // Reuse the same GPU target across a second frame without readback.
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).unwrap();
        let returned = target.into_texture();
        assert_eq!(returned.format(), format);
    }
}

#[test]
fn from_texture_with_readback_reads_rendered_pixels_including_10bit_and_f16() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;

    // Rgba8Unorm (sRGB-encoded blending by default)
    let tex8 = make_texture(&gpu.device, 8, 8, rune_gpu::TextureFormat::Rgba8Unorm, usage);
    let target8 = Offscreen::from_texture(tex8).with_readback(&gpu.device);
    assert!(target8.has_readback());
    let mut r8 = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut rt8 = Runtime::new(
        (),
        |_: &(), _| {
            el().w_full().h_full().fill(Color {
                r: 1.0,
                g: 0.25,
                b: 0.0,
                a: 1.0,
            })
        },
        (8.0, 8.0),
        Env::new(true, 1.0),
    );
    rt8.frame(0.0);
    r8.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target8, &mut rt8);
    let px8 = target8.read(&gpu.device);
    assert_eq!(px8.len(), 8 * 8 * 4);
    let want_g = (crate::color::srgb_encode(0.25) * 255.0).round() as i32;
    assert_eq!(px8[0], 255);
    assert!(
        (px8[1] as i32 - want_g).abs() <= 2,
        "got {}, want ~{want_g}",
        px8[1]
    );
    assert_eq!(px8[2], 0);
    assert_eq!(px8[3], 255);

    // Rgb10a2Unorm (linear light blending by default)
    let tex10 = make_texture(&gpu.device, 8, 8, rune_gpu::TextureFormat::Rgb10a2Unorm, usage);
    let target10 = Offscreen::from_texture(tex10).with_readback(&gpu.device);
    let mut r10 = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgb10a2Unorm);
    assert!(
        !r10.srgb_blend(),
        "Rgb10a2Unorm defaults to linear-light blending"
    );
    let mut rt10 = Runtime::new(
        (),
        |_: &(), _| {
            el().w_full().h_full().fill(Color {
                r: 1.0,
                g: 0.0,
                b: 0.25,
                a: 1.0,
            })
        },
        (8.0, 8.0),
        Env::new(true, 1.0),
    );
    rt10.set_srgb_blend(false);
    rt10.frame(0.0);
    r10.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target10, &mut rt10);
    let px10 = target10.read(&gpu.device);
    assert_eq!(px10.len(), 8 * 8 * 4);
    let packed = u32::from_le_bytes([px10[0], px10[1], px10[2], px10[3]]);
    assert_eq!(packed & 0x3ff, 1023, "red channel full scale");
    assert_eq!((packed >> 10) & 0x3ff, 0, "green channel zero");
    let b_lin = ((packed >> 20) & 0x3ff) as f32 / 1023.0;
    assert!(
        (b_lin - 0.25).abs() < 0.01,
        "expected linear blue ~0.25, got {b_lin}"
    );
    assert_eq!((packed >> 30) & 0x3, 3, "alpha full scale");

    // Rgba16Float (8 bytes per pixel, linear extended sRGB preserving wide-gamut P3 red)
    let tex16 = make_texture(&gpu.device, 8, 8, rune_gpu::TextureFormat::Rgba16Float, usage);
    let target16 = Offscreen::from_texture(tex16).with_readback(&gpu.device);
    let mut r16 = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    assert!(
        !r16.srgb_blend(),
        "Rgba16Float defaults to linear-light blending"
    );
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let mut rt16 = Runtime::new(
        p3_red,
        |c: &Color, _| el().w_full().h_full().fill(*c),
        (8.0, 8.0),
        Env::new(true, 1.0),
    );
    rt16.set_srgb_blend(false);
    rt16.frame(0.0);
    r16.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target16, &mut rt16);
    let px16 = target16.read(&gpu.device);
    assert_eq!(px16.len(), 8 * 8 * 8);
    let r_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[0], px16[1]]));
    let g_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[2], px16[3]]));
    let a_f = crate::render::f16_bits_to_f32(u16::from_le_bytes([px16[6], px16[7]]));
    assert!(r_f > 1.1, "expected extended-range P3 red > 1.1, got {r_f}");
    assert!(
        g_f < -0.02,
        "expected negative extended-range P3 green, got {g_f}"
    );
    assert!((a_f - 1.0).abs() < 0.01);
}

#[test]
fn from_texture_without_readback_panics_cleanly_on_read() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let tex = make_texture(
        &gpu.device,
        4,
        4,
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let target = Offscreen::from_texture(tex);
    let err =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| target.read(&gpu.device)));
    assert!(
        err.is_err(),
        "read() must panic when no staging readback buffer is allocated"
    );
}

#[test]
fn from_texture_rejects_missing_render_attachment_usage() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let tex = make_texture(
        &gpu.device,
        4,
        4,
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureUsages::COPY_SRC,
    );
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Offscreen::from_texture(tex)
    }));
    assert!(
        err.is_err(),
        "from_texture must reject textures without RENDER_ATTACHMENT"
    );
}

#[test]
fn from_texture_without_copy_src_rejects_frame_capture_without_wgpu_error() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let tex = make_texture(
        &gpu.device,
        16,
        16,
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let target = Offscreen::from_texture(tex);
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut rt = Runtime::new(
        None::<bool>,
        |_: &Option<bool>, _| el().w_full().h_full().fill(Color::WHITE),
        (16.0, 16.0),
        Env::new(true, 1.0),
    );
    rt.update(|_, tx| {
        tx.capture_frame(|s: &mut Option<bool>, res, _| {
            *s = Some(res.is_err());
        });
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, Some(true));
}

#[test]
fn decode_offscreen_timestamp_ms_validates_ticks() {
    assert_eq!(decode_offscreen_timestamp_ms(1_000, 1_501_000, 1.0), Some(1.5));
    assert_eq!(decode_offscreen_timestamp_ms(42, 42, 1.0), Some(0.0));
    assert_eq!(decode_offscreen_timestamp_ms(0, 0, 1.0), None);
    assert_eq!(decode_offscreen_timestamp_ms(100, 99, 1.0), None);
    assert_eq!(decode_offscreen_timestamp_ms(u64::MAX, u64::MAX, 1.0), None);
    assert_eq!(decode_offscreen_timestamp_ms(10, u64::MAX, 1.0), None);
    assert_eq!(decode_offscreen_timestamp_ms(10, 20, 0.0), None);
    assert_eq!(decode_offscreen_timestamp_ms(10, 20, f32::NAN), None);
}

#[test]
fn render_instances_to_offscreen_timed_reads_back_and_reports_timing() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let target = Offscreen::new(&gpu.device, 8, 6);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el(),
        (8.0, 6.0),
        Env::new(true, 1.0),
    );
    let mut timer = OffscreenTimer::new(&gpu.device, &gpu.queue);
    let frame = renderer.render_instances_to_offscreen_timed(
        &gpu.device,
        &gpu.queue,
        &target,
        &mut rt.core_mut().text.atlas,
        &[],
        [1.0, 0.0, 0.0, 1.0],
        timer.as_mut(),
    );
    assert_eq!(frame.report.width, 8);
    assert_eq!(frame.report.height, 6);
    assert!(frame.report.cpu_record_ms.is_finite() && frame.report.cpu_record_ms >= 0.0);
    if let Some(gpu_ms) = frame.report.gpu_ms {
        assert!(gpu_ms.is_finite() && gpu_ms >= 0.0);
    }
    assert_eq!(frame.pixels.len(), 8 * 6 * 4);
}
