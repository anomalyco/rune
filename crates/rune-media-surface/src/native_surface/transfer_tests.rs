use super::*;
use super::gpu_tests::{Gpu, draw, pixel};

macro_rules! on_each_backend {
    ($wgpu:ident, $metal:ident, $body:ident) => {
        #[test]
        fn $wgpu() {
            let Some(gpu) = Gpu::headless_wgpu() else { return };
            $body(gpu);
        }
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        #[test]
        fn $metal() {
            let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
            $body(gpu);
        }
    };
}

fn srgb_u8(x: f32) -> u8 {
    let x = if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn publish(s: &NativeSurface, b: ByteFrame, id: u64, native: bool) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if native {
        s.push(macos::PixelBuffer::from_bytes(&b).unwrap(), id).unwrap();
        return;
    }
    let _ = native;
    s.push_bytes(b, id).unwrap();
}

fn f16_to_f32(h: u16) -> f32 {
    let h = u32::from(h);
    let sign = (h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let bits = if exp == 0 {
        sign | (mant as f32 * (1.0 / 16_777_216.0)).to_bits()
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13) | if mant != 0 { 0x0040_0000 } else { 0 }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

pub(super) fn pixel_f16(bytes: &[u8], width: u32, x: u32, y: u32) -> [f32; 4] {
    let at = ((y * width + x) * 8) as usize;
    [
        f16_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
        f16_to_f32(u16::from_le_bytes([bytes[at + 2], bytes[at + 3]])),
        f16_to_f32(u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])),
        f16_to_f32(u16::from_le_bytes([bytes[at + 6], bytes[at + 7]])),
    ]
}

pub(super) fn render_into(
    gpu: &Gpu,
    renderer: &mut SurfaceRenderer,
    draws: &[SurfaceDraw],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
) -> Vec<u8> {
    let bpp = if format == rune_gpu::TextureFormat::Rgba16Float { 8 } else { 4 };
    render_into_bpp(gpu, renderer, draws, size, format, bpp)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn render_into_on(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    renderer: &mut SurfaceRenderer,
    draws: &[SurfaceDraw],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
) -> Vec<u8> {
    let bpp = if format == rune_gpu::TextureFormat::Rgba16Float { 8 } else { 4 };
    renderer.prepare(device, queue, draws, size);
    for d in draws {
        assert_eq!(d.surface.last_error(), None);
    }
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("transfer-test-offscreen-on"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let padded_row = (size.0 * bpp).div_ceil(256) * 256;
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("transfer-test-readback-on"),
        size: (padded_row * size.1) as u64,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            timestamp_writes: renderer.timestamp_writes(),
            ..Default::default()
        });
        for i in 0..renderer.len() {
            renderer.draw(&mut pass, i);
        }
    }
    encoder.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(size.1) },
        },
        rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
    renderer.submit(queue, encoder);
    let slice = buffer.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let row = (size.0 * bpp) as usize;
    let stride = padded_row as usize;
    let pixels = {
        let data = slice.get_mapped_range().expect("mapped range");
        let mut out = Vec::with_capacity(row * size.1 as usize);
        for y in 0..size.1 as usize {
            out.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        out
    };
    buffer.unmap();
    pixels
}

fn render_into_bpp(
    gpu: &Gpu,
    renderer: &mut SurfaceRenderer,
    draws: &[SurfaceDraw],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    bpp: u32,
) -> Vec<u8> {
    let (completed, completion) = std::sync::mpsc::channel();
    for d in draws {
        let completed = completed.clone();
        d.surface.set_observer(Arc::new(move |t| {
            if t.completed_at.is_some() {
                completed.send(()).ok();
            }
        }));
    }
    renderer.prepare(&gpu.device, &gpu.queue, draws, size);
    for d in draws {
        assert_eq!(d.surface.last_error(), None);
    }
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("transfer-test-offscreen"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let padded_row = (size.0 * bpp).div_ceil(256) * 256;
    let buffer = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("transfer-test-readback"),
        size: (padded_row * size.1) as u64,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            timestamp_writes: renderer.timestamp_writes(),
            ..Default::default()
        });
        for i in 0..renderer.len() {
            renderer.draw(&mut pass, i);
        }
    }
    encoder.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(size.1) },
        },
        rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
    renderer.submit(&gpu.queue, encoder);
    let slice = buffer.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let row = (size.0 * bpp) as usize;
    let stride = padded_row as usize;
    let pixels = {
        let data = slice.get_mapped_range().expect("mapped range");
        let mut out = Vec::with_capacity(row * size.1 as usize);
        for y in 0..size.1 as usize {
            out.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        out
    };
    buffer.unmap();
    for _ in draws {
        gpu.wait(&completion, std::time::Duration::from_secs(10)).expect("frame completion");
    }
    pixels
}

on_each_backend!(
    video_transfers_match_reference_in_linear_and_srgb_blend,
    video_transfers_match_reference_in_linear_and_srgb_blend_on_metal,
    video_transfers_match_reference_in_linear_and_srgb_blend_on
);
fn video_transfers_match_reference_in_linear_and_srgb_blend_on(gpu: Gpu) {
    let mut linear_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    let mut srgb_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(!linear_renderer.srgb_blend(), "Rgba8UnormSrgb defaults to linear blending");
    assert!(srgb_renderer.srgb_blend(), "Rgba8Unorm defaults to sRGB blending");

    let surface = NativeSurface::new();
    let mut id = 0u64;

    let nv12_codes: &[[u8; 3]] = &[
        [0, 128, 128],
        [3, 128, 128],
        [16, 128, 128],
        [32, 128, 128],
        [51, 128, 128],
        [54, 128, 128],
        [64, 128, 128],
        [128, 128, 128],
        [192, 128, 128],
        [235, 128, 128],
        [255, 128, 128],
        [81, 90, 240],
        [145, 54, 34],
        [41, 240, 110],
    ];

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let natives: &[bool] = &[false, true];
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    let natives: &[bool] = &[false];

    for &native in natives {
        for format in [Format::Nv12Video, Format::Nv12Full] {
            for matrix in [Matrix::Bt601, Matrix::Bt709] {
                for transfer in [Transfer::Srgb, Transfer::Bt709] {
                    let color = ColorInfo { matrix, transfer, gamut: ColorGamut::Srgb };
                    for &codes in nv12_codes {
                        id += 1;
                        publish(
                            &surface,
                            ByteFrame {
                                width: 8,
                                height: 8,
                                format,
                                color,
                                planes: [vec![codes[0]; 64], [codes[1], codes[2]].repeat(16)],
                            },
                            id,
                            native,
                        );
                        let draws = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
                        let lin_px = render_into(&gpu, &mut linear_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb);
                        let srgb_px = render_into(&gpu, &mut srgb_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm);
                        let reference = nv12_reference(codes[0], codes[1], codes[2], format, color).map(srgb_u8);

                        let lin_p = pixel(&lin_px, 8, 4, 4);
                        let srgb_p = pixel(&srgb_px, 8, 4, 4);
                        for c in 0..3 {
                            assert!(
                                lin_p[c].abs_diff(reference[c]) <= 1,
                                "linear blend native={native} {format:?} {matrix:?} {transfer:?} {codes:?}: got {lin_p:?}, ref {reference:?}"
                            );
                            assert!(
                                srgb_p[c].abs_diff(reference[c]) <= 1,
                                "srgb blend native={native} {format:?} {matrix:?} {transfer:?} {codes:?}: got {srgb_p:?}, ref {reference:?}"
                            );
                            assert!(
                                lin_p[c].abs_diff(srgb_p[c]) <= 1,
                                "linear vs srgb blend diverged native={native} {format:?} {matrix:?} {transfer:?} {codes:?}: linear={lin_p:?}, srgb={srgb_p:?}"
                            );
                        }
                        assert_eq!(lin_p[3], 255);
                        assert_eq!(srgb_p[3], 255);

                        // sRGB NV12 full-range neutral chroma passes through exact in sRGB blend mode.
                        if format == Format::Nv12Full && transfer == Transfer::Srgb && codes[1] == 128 && codes[2] == 128 {
                            assert_eq!(
                                [srgb_p[0], srgb_p[1], srgb_p[2]],
                                [codes[0]; 3],
                                "sRGB NV12Full neutral must pass through unchanged in sRGB blend mode"
                            );
                        }
                    }
                }
            }
        }

        // BGRA frames in both transfers and both blend modes, including BT.709 code 54 (-> 70) and partial alpha.
        for transfer in [Transfer::Srgb, Transfer::Bt709] {
            let color = ColorInfo { matrix: Matrix::Bt709, transfer, gamut: ColorGamut::Srgb };
            for &v in &[0u8, 3, 16, 32, 51, 54, 64, 128, 192, 235, 255] {
                id += 1;
                publish(
                    &surface,
                    ByteFrame {
                        width: 8,
                        height: 8,
                        format: Format::Bgra,
                        color,
                        planes: [[v, v, v, 255].repeat(64), Vec::new()],
                    },
                    id,
                    native,
                );
                let draws = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
                let lin_px = render_into(&gpu, &mut linear_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb);
                let srgb_px = render_into(&gpu, &mut srgb_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm);
                let expected = srgb_u8(linear(v as f32 / 255.0, transfer));
                let lin_p = pixel(&lin_px, 8, 4, 4);
                let srgb_p = pixel(&srgb_px, 8, 4, 4);
                for c in 0..3 {
                    assert!(
                        lin_p[c].abs_diff(expected) <= 1,
                        "linear BGRA native={native} {transfer:?} v={v}: got {lin_p:?}, ref {expected}"
                    );
                    assert!(
                        srgb_p[c].abs_diff(expected) <= 1,
                        "srgb BGRA native={native} {transfer:?} v={v}: got {srgb_p:?}, ref {expected}"
                    );
                }
                if transfer == Transfer::Srgb {
                    assert_eq!([srgb_p[0], srgb_p[1], srgb_p[2]], [v; 3], "sRGB BGRA must pass through exact in sRGB blend");
                }
            }
        }

        // Partial-alpha BGRA with BT.709 premultiplies in the blend target's space.
        id += 1;
        publish(
            &surface,
            ByteFrame {
                width: 8,
                height: 8,
                format: Format::Bgra,
                color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
                planes: [[54u8, 54, 54, 128].repeat(64), Vec::new()],
            },
            id,
            native,
        );
        let draws = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
        let lin_px = render_into(&gpu, &mut linear_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb);
        let srgb_px = render_into(&gpu, &mut srgb_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm);
        let a = 128.0 / 255.0;
        let lin_val = linear(54.0 / 255.0, Transfer::Bt709);
        let expected_lin = srgb_u8(lin_val * a);
        let expected_srgb = (rune_core::color::srgb_encode(lin_val) * a * 255.0).round() as u8;
        let lin_p = pixel(&lin_px, 8, 4, 4);
        let srgb_p = pixel(&srgb_px, 8, 4, 4);
        for c in 0..3 {
            assert!(lin_p[c].abs_diff(expected_lin) <= 1, "linear premul BGRA BT.709: got {lin_p:?}, want {expected_lin}");
            assert!(srgb_p[c].abs_diff(expected_srgb) <= 1, "srgb premul BGRA BT.709: got {srgb_p:?}, want {expected_srgb}");
        }
        assert_eq!(lin_p[3], 128);
        assert_eq!(srgb_p[3], 128);
    }
}

on_each_backend!(
    byte_frames_do_not_retain_stale_binds,
    byte_frames_do_not_retain_stale_binds_on_metal,
    byte_frames_do_not_retain_stale_binds_on
);
fn byte_frames_do_not_retain_stale_binds_on(gpu: Gpu) {
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    let surface = NativeSurface::new();
    let one_shot_native = cfg!(any(target_os = "macos", target_os = "ios"));
    for id in 1..=12u64 {
        publish(&surface, synthetic(16, 16, id), id, one_shot_native);
        let _ = render_into(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 16.0, 16.0])], (16, 16), rune_gpu::TextureFormat::Rgba8UnormSrgb);
    }
    if one_shot_native {
        assert_eq!(renderer.kept_bind_counts(), vec![0], "one-shot textures must not be retained in Prepared::binds");
    } else {
        // `SurfaceRenderer` pools `Source::Bytes` in a 2-slot `ByteRingPool` in synchronous steady
        // state (matching `pipeline::byte_ring_tests`), so `Prepared::binds` retains only the
        // single standby slot across 12 frames and evicts it on `trim_unused`.
        assert_eq!(renderer.kept_bind_counts(), vec![1], "pooled byte ring must retain only the standby slot's bind group");
        renderer.trim_unused();
        assert_eq!(renderer.kept_bind_counts(), vec![0], "trim_unused must evict the standby byte-ring bind group");
    }
}

on_each_backend!(
    display_p3_renders_unclamped_on_rgba16float_and_clamps_on_srgb_blend,
    display_p3_renders_unclamped_on_rgba16float_and_clamps_on_srgb_blend_on_metal,
    display_p3_renders_unclamped_on_rgba16float_and_clamps_on_srgb_blend_on
);
fn display_p3_renders_unclamped_on_rgba16float_and_clamps_on_srgb_blend_on(gpu: Gpu) {
    let mut f16_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let mut lin_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    let mut srgb_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(!f16_renderer.srgb_blend(), "Rgba16Float defaults to linear blending");
    assert!(!lin_renderer.srgb_blend());
    assert!(srgb_renderer.srgb_blend());

    let surface = NativeSurface::new();
    let mut id = 0u64;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let natives: &[bool] = &[false, true];
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    let natives: &[bool] = &[false];

    let bgra_cases: &[([u8; 4], Transfer)] = &[
        ([0, 0, 255, 255], Transfer::Srgb),      // pure Display P3 red
        ([0, 255, 0, 255], Transfer::Srgb),      // pure Display P3 green
        ([0, 0, 255, 128], Transfer::Srgb),      // 50%-alpha Display P3 red
        ([60, 120, 200, 255], Transfer::Srgb),   // warm Display P3 orange (in-gamut shift)
        ([60, 120, 200, 128], Transfer::Srgb),   // 50%-alpha warm Display P3 orange
        ([0, 0, 255, 255], Transfer::Bt709),     // pure Display P3 red with BT.709 transfer
    ];

    for &native in natives {
        for &(bgra, transfer) in bgra_cases {
            id += 1;
            let color = ColorInfo { matrix: Matrix::Bt709, transfer, gamut: ColorGamut::DisplayP3 };
            publish(
                &surface,
                ByteFrame { width: 8, height: 8, format: Format::Bgra, color, planes: [bgra.repeat(64), Vec::new()] },
                id,
                native,
            );
            let draws = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
            let f16_px = render_into(&gpu, &mut f16_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba16Float);
            let lin_px = render_into(&gpu, &mut lin_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb);
            let srgb_px = render_into(&gpu, &mut srgb_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm);

            let rgb_in = [bgra[2] as f32 / 255.0, bgra[1] as f32 / 255.0, bgra[0] as f32 / 255.0];
            let a = bgra[3] as f32 / 255.0;
            let lin_srgb = rune_core::color::linear_p3_to_srgb(rgb_in.map(|x| linear(x, transfer)));

            let got_f16 = pixel_f16(&f16_px, 8, 4, 4);
            assert!(got_f16.iter().all(|v| v.is_finite()), "NaN/inf on f16: {got_f16:?}");
            for c in 0..3 {
                assert!(
                    (got_f16[c] - lin_srgb[c] * a).abs() < 0.01,
                    "f16 BGRA native={native} {bgra:?} {transfer:?} ch {c}: got {got_f16:?}, want {:?}",
                    lin_srgb.map(|v| v * a),
                );
            }
            assert!((got_f16[3] - a).abs() < 0.01);

            if bgra == [0, 0, 255, 255] {
                assert!(got_f16[0] > 1.2 && got_f16[1] < -0.04 && got_f16[2] < -0.015, "P3 red f16: {got_f16:?}");
            }
            if bgra == [0, 255, 0, 255] {
                assert!(got_f16[0] < -0.22 && got_f16[1] > 1.04 && got_f16[2] < -0.07, "P3 green f16: {got_f16:?}");
            }

            let got_lin = pixel(&lin_px, 8, 4, 4);
            let got_srgb = pixel(&srgb_px, 8, 4, 4);
            let want_lin = lin_srgb.map(|v| srgb_u8(v * a));
            let want_srgb = lin_srgb.map(|v| (rune_core::color::srgb_encode(v.clamp(0.0, 1.0)) * a * 255.0).round() as u8);
            for c in 0..3 {
                assert!(got_lin[c].abs_diff(want_lin[c]) <= 1, "lin BGRA {bgra:?}: got {got_lin:?}, want {want_lin:?}");
                assert!(got_srgb[c].abs_diff(want_srgb[c]) <= 1, "srgb BGRA {bgra:?}: got {got_srgb:?}, want {want_srgb:?}");
            }
            assert_eq!(got_lin[3], bgra[3]);
            assert_eq!(got_srgb[3], bgra[3]);
        }

        // Switching gamut in place on the same surface with identical pixels updates uniforms.
        let orange = [60u8, 120, 200, 255].repeat(64);
        id += 1;
        publish(&surface, ByteFrame { width: 8, height: 8, format: Format::Bgra, color: ColorInfo::default(), planes: [orange.clone(), Vec::new()] }, id, native);
        let srgb_out = pixel(&render_into(&gpu, &mut srgb_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
        assert_eq!(srgb_out, [200, 120, 60, 255]);
        id += 1;
        let p3_info = ColorInfo { gamut: ColorGamut::DisplayP3, ..ColorInfo::default() };
        publish(&surface, ByteFrame { width: 8, height: 8, format: Format::Bgra, color: p3_info, planes: [orange, Vec::new()] }, id, native);
        let p3_out = pixel(&render_into(&gpu, &mut srgb_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
        assert!(p3_out[0].abs_diff(213) <= 1 && p3_out[1].abs_diff(115) <= 1 && p3_out[2].abs_diff(42) <= 1, "p3_out={p3_out:?}");

        // NV12 Display P3 across both ranges, both matrices, and both transfers.
        let nv12_samples: &[(Format, [u8; 3])] = &[
            (Format::Nv12Full, [54, 99, 255]),    // BT.709 pure red
            (Format::Nv12Full, [182, 30, 12]),    // BT.709 pure green
            (Format::Nv12Video, [63, 102, 240]),  // BT.709 limited-range red
            (Format::Nv12Video, [128, 128, 128]), // neutral gray
        ];
        for &(format, codes) in nv12_samples {
            for matrix in [Matrix::Bt601, Matrix::Bt709] {
                for transfer in [Transfer::Srgb, Transfer::Bt709] {
                    id += 1;
                    let color = ColorInfo { matrix, transfer, gamut: ColorGamut::DisplayP3 };
                    publish(
                        &surface,
                        ByteFrame {
                            width: 8,
                            height: 8,
                            format,
                            color,
                            planes: [vec![codes[0]; 64], [codes[1], codes[2]].repeat(16)],
                        },
                        id,
                        native,
                    );
                    let draws = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
                    let f16_px = render_into(&gpu, &mut f16_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba16Float);
                    let srgb_px = render_into(&gpu, &mut srgb_renderer, &draws, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm);
                    let ref_lin = nv12_reference(codes[0], codes[1], codes[2], format, color);
                    let got_f16 = pixel_f16(&f16_px, 8, 4, 4);
                    for c in 0..3 {
                        assert!(
                            (got_f16[c] - ref_lin[c]).abs() < 0.01,
                            "f16 NV12 native={native} {format:?} {matrix:?} {transfer:?} {codes:?}: got {got_f16:?}, ref {ref_lin:?}",
                        );
                    }
                    let want_srgb = ref_lin.map(srgb_u8);
                    let got_srgb = pixel(&srgb_px, 8, 4, 4);
                    for c in 0..3 {
                        assert!(
                            got_srgb[c].abs_diff(want_srgb[c]) <= 1,
                            "srgb NV12 native={native} {format:?} {matrix:?} {transfer:?} {codes:?}: got {got_srgb:?}, ref {want_srgb:?}",
                        );
                    }
                    if matrix == Matrix::Bt709 && (codes == [54, 99, 255] || codes == [63, 102, 240]) {
                        assert!(got_f16[0] > 1.2 && got_f16[1] < -0.04, "NV12 P3 red must be unclamped: {got_f16:?}");
                    }
                }
            }
        }
    }
}

#[cfg(all(any(target_os = "macos", target_os = "ios"), feature = "metal-backend"))]
#[test]
#[allow(unsafe_code)]
fn premultiplied_alpha_pixel_buffer_blends_without_dark_fringe() {
    use rune_objc::core_video::{
        CVAttachmentMode, kCVImageBufferAlphaChannelMode_PremultipliedAlpha,
        kCVImageBufferAlphaChannelMode_StraightAlpha, kCVImageBufferAlphaChannelModeKey,
    };

    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    let mut lin_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    let mut srgb_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);

    let backdrop = NativeSurface::new();
    backdrop
        .push_bytes(
            ByteFrame {
                width: 8,
                height: 8,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [[255u8, 255, 255, 255].repeat(64), Vec::new()],
            },
            1,
        )
        .unwrap();

    let fg = NativeSurface::new();
    let mut id = 1u64;
    for transfer in [Transfer::Srgb, Transfer::Bt709] {
        let color = ColorInfo { matrix: Matrix::Bt709, transfer, gamut: ColorGamut::Srgb };

        // Premultiplied 50% white (128, 128, 128, 128), as emitted by default HEVC-with-Alpha.
        let pb = macos::PixelBuffer::from_bytes(&ByteFrame {
            width: 8,
            height: 8,
            format: Format::Bgra,
            color,
            planes: [[128u8, 128, 128, 128].repeat(64), Vec::new()],
        })
        .unwrap();
        assert!(!pb.is_premultiplied_alpha(), "untagged BGRA defaults to straight alpha");
        // SAFETY: `pb` is uniquely owned before pushing; CoreVideo key/value are static CFStrings.
        unsafe {
            pb.cv_pixel_buffer().set_attachment(
                kCVImageBufferAlphaChannelModeKey,
                kCVImageBufferAlphaChannelMode_PremultipliedAlpha.cast(),
                CVAttachmentMode::ShouldPropagate,
            );
        }
        assert!(pb.is_premultiplied_alpha());
        id += 1;
        fg.push(pb, id).unwrap();
        assert!(fg.latest().unwrap().is_premultiplied_alpha());

        // Over transparent clear: premultiplied RGB must stay ~0.5 (not double-multiplied to 0.25/0.13).
        let solo = [draw(&fg, [0.0, 0.0, 8.0, 8.0])];
        let lin_solo = pixel(&render_into(&gpu, &mut lin_renderer, &solo, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb), 8, 4, 4);
        let srgb_solo = pixel(&render_into(&gpu, &mut srgb_renderer, &solo, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
        let want_lin = srgb_u8(128.0 / 255.0);
        for c in 0..3 {
            assert!(lin_solo[c].abs_diff(want_lin) <= 2, "premul solo linear {transfer:?}: got {lin_solo:?}, want {want_lin}");
            assert!(srgb_solo[c].abs_diff(128) <= 2, "premul solo srgb {transfer:?}: got {srgb_solo:?}, want 128");
        }
        assert_eq!(lin_solo[3], 128);
        assert_eq!(srgb_solo[3], 128);

        // Over an opaque white backdrop: 50% white stays pure white (no dark fringe).
        let over_white = [draw(&backdrop, [0.0, 0.0, 8.0, 8.0]), draw(&fg, [0.0, 0.0, 8.0, 8.0])];
        let lin_over = pixel(&render_into(&gpu, &mut lin_renderer, &over_white, (8, 8), rune_gpu::TextureFormat::Rgba8UnormSrgb), 8, 4, 4);
        let srgb_over = pixel(&render_into(&gpu, &mut srgb_renderer, &over_white, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
        for c in 0..3 {
            assert!(lin_over[c] >= 253, "premul over white linear {transfer:?}: got {lin_over:?}");
            assert!(srgb_over[c] >= 253, "premul over white srgb {transfer:?}: got {srgb_over:?}");
        }

        // Straight-alpha 50% white (255, 255, 255, 128) tagged StraightAlpha also blends cleanly.
        let straight = macos::PixelBuffer::from_bytes(&ByteFrame {
            width: 8,
            height: 8,
            format: Format::Bgra,
            color,
            planes: [[255u8, 255, 255, 128].repeat(64), Vec::new()],
        })
        .unwrap();
        // SAFETY: `straight` is uniquely owned before pushing; CoreVideo key/value are static CFStrings.
        unsafe {
            straight.cv_pixel_buffer().set_attachment(
                kCVImageBufferAlphaChannelModeKey,
                kCVImageBufferAlphaChannelMode_StraightAlpha.cast(),
                CVAttachmentMode::ShouldPropagate,
            );
        }
        assert!(!straight.is_premultiplied_alpha());
        id += 1;
        fg.push(straight, id).unwrap();
        assert!(!fg.latest().unwrap().is_premultiplied_alpha());
        let srgb_str = pixel(&render_into(&gpu, &mut srgb_renderer, &over_white, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
        for c in 0..3 {
            assert!(srgb_str[c] >= 253, "straight over white srgb {transfer:?}: got {srgb_str:?}");
        }
    }

    // Zero-alpha premultiplied pixel with lossy non-zero RGB must output exact (0, 0, 0, 0).
    let zero = macos::PixelBuffer::from_bytes(&ByteFrame {
        width: 8,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [[10u8, 20, 30, 0].repeat(64), Vec::new()],
    })
    .unwrap();
    // SAFETY: `zero` is uniquely owned before pushing; CoreVideo key/value are static CFStrings.
    unsafe {
        zero.cv_pixel_buffer().set_attachment(
            kCVImageBufferAlphaChannelModeKey,
            kCVImageBufferAlphaChannelMode_PremultipliedAlpha.cast(),
            CVAttachmentMode::ShouldPropagate,
        );
    }
    fg.push(zero, id + 1).unwrap();
    let solo = [draw(&fg, [0.0, 0.0, 8.0, 8.0])];
    let z = pixel(&render_into(&gpu, &mut srgb_renderer, &solo, (8, 8), rune_gpu::TextureFormat::Rgba8Unorm), 8, 4, 4);
    assert_eq!(z, [0, 0, 0, 0]);
}

on_each_backend!(
    packed_444_ayuv_and_y410_preserve_single_pixel_chroma_wgpu,
    packed_444_ayuv_and_y410_preserve_single_pixel_chroma_metal,
    packed_444_ayuv_and_y410_preserve_single_pixel_chroma
);

fn packed_444_ayuv_and_y410_preserve_single_pixel_chroma(gpu: Gpu) {
    let (w, h) = (6u32, 5u32);
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb };
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    let mut id = 1u64;

    // 8-bit AYUV ([V, U, Y, A] in memory): alternating 1-px equal-luma columns, alpha 0/127 ignored.
    let ayuv_cols = [(128u8, 80u8, 200u8, 0u8), (128u8, 200u8, 80u8, 127u8)];
    let mut ayuv_bytes = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            let (y, u, v, a) = ayuv_cols[(x % 2) as usize];
            ayuv_bytes.extend_from_slice(&[v, u, y, a]);
        }
    }
    for format in [Format::AyuvVideo, Format::AyuvFull] {
        surface
            .push_bytes(
                ByteFrame { width: w, height: h, format, color, planes: [ayuv_bytes.clone(), Vec::new()] },
                id,
            )
            .unwrap();
        id += 1;
        let out = render_into(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        for row in [0u32, 2, h - 1] {
            for x in 0..w {
                let (y, u, v, _) = ayuv_cols[(x % 2) as usize];
                let want = nv12_reference(y, u, v, format, color).map(srgb_u8);
                let got = pixel(&out, w, x, row);
                assert_eq!(got[3], 255, "{format:?} ({x},{row}) must be opaque");
                for c in 0..3 {
                    assert!(
                        got[c].abs_diff(want[c]) <= 2,
                        "{format:?} ({x},{row}) ch {c}: got {got:?}, want {want:?}"
                    );
                }
            }
        }
        assert!(pixel(&out, w, 0, 2)[0] > pixel(&out, w, 1, 2)[0] + 60);
        assert!(pixel(&out, w, 1, 2)[2] > pixel(&out, w, 0, 2)[2] + 60);
    }

    // 10-bit Y410 (LE u32: U10 | Y10<<10 | V10<<20 | A2<<30): odd 6x5, alpha 0/1 ignored.
    let y410_cols = [(512u16, 320u16, 800u16, 0u32), (512u16, 800u16, 320u16, 1u32)];
    let mut y410_bytes = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            let (y, u, v, a) = y410_cols[(x % 2) as usize];
            let word = u32::from(u) | (u32::from(y) << 10) | (u32::from(v) << 20) | (a << 30);
            y410_bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    for (format, ref_fmt) in [(Format::Y410Video, Format::P010Video), (Format::Y410Full, Format::P010Full)] {
        surface
            .push_bytes(
                ByteFrame { width: w, height: h, format, color, planes: [y410_bytes.clone(), Vec::new()] },
                id,
            )
            .unwrap();
        id += 1;
        let out = render_into(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        for row in [0u32, 2, h - 1] {
            for x in 0..w {
                let (y, u, v, _) = y410_cols[(x % 2) as usize];
                let want = p010_reference(y << 6, u << 6, v << 6, ref_fmt, color).map(srgb_u8);
                let got = pixel(&out, w, x, row);
                assert_eq!(got[3], 255, "{format:?} ({x},{row}) must be opaque");
                for c in 0..3 {
                    assert!(
                        got[c].abs_diff(want[c]) <= 2,
                        "{format:?} ({x},{row}) ch {c}: got {got:?}, want {want:?}"
                    );
                }
            }
        }
        assert!(pixel(&out, w, 0, 2)[0] > pixel(&out, w, 1, 2)[0] + 60);
        assert!(pixel(&out, w, 1, 2)[2] > pixel(&out, w, 0, 2)[2] + 60);
    }

    // Check 10-bit Y410 precision (black/white nominal endpoints) in an f16 linear target.
    let mut f16_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let lin_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Linear, gamut: ColorGamut::Srgb };
    let pack = |y: u32, u: u32, v: u32| (u | (y << 10) | (v << 20)).to_le_bytes();
    let mut endpoints = Vec::new();
    endpoints.extend_from_slice(&pack(64, 512, 512));
    endpoints.extend_from_slice(&pack(940, 512, 512));
    surface
        .push_bytes(
            ByteFrame { width: 2, height: 1, format: Format::Y410Video, color: lin_color, planes: [endpoints, Vec::new()] },
            id,
        )
        .unwrap();
    let f16_out = render_into(
        &gpu,
        &mut f16_renderer,
        &[draw(&surface, [0.0, 0.0, 2.0, 1.0])],
        (2, 1),
        rune_gpu::TextureFormat::Rgba16Float,
    );
    let black = pixel_f16(&f16_out, 2, 0, 0);
    let white = pixel_f16(&f16_out, 2, 1, 0);
    for c in 0..3 {
        assert!(black[c].abs() < 0.002, "Y410Video black ch {c}: {black:?}");
        assert!((white[c] - 1.0).abs() < 0.002, "Y410Video white ch {c}: {white:?}");
    }
    assert_eq!(black[3], 1.0);
    assert_eq!(white[3], 1.0);
}

#[test]
fn packed_444_formats_reject_external_texture_descriptor_cleanly() {
    for format in [Format::AyuvVideo, Format::AyuvFull, Format::Y410Video, Format::Y410Full] {
        let err = external_texture_descriptor(
            [6, 5],
            format,
            ColorInfo::default(),
            Orient::UP,
            false,
            ExternalTextureOptions::default(),
            None,
        )
        .unwrap_err();
        assert!(err.contains("ImportedSurface"), "{format:?}: {err}");
    }
}
