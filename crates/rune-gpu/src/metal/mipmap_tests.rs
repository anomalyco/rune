//! Live macOS Apple Silicon parity tests for cross-backend mip-chain generation
//! (`MipmapGenerator`, `rune_gpu::generate_mipmaps`, and `rune_gpu::metal::generate_mipmaps`) (#4575).

use crate::mipmap::{MipmapError, MipmapGenerator, RENDER_DOWNSAMPLE_USAGES};

use super::clear_tests::{
    device_with, f16_to_f32, native_adapter, read_slice, rgba16f_pixel, wgpu_metal_adapter,
};
use super::resource::MetalTexture;
use super::*;

#[test]
fn generate_mipmaps_hdr_cubemap_parity_across_all_mips() {
    let run = |device: &wgpu::Device, queue: &wgpu::Queue, expect_native_blit: bool| {
        let cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr-cube-mips"),
            size: wgpu::Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 6,
            },
            mip_level_count: 4,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: RENDER_DOWNSAMPLE_USAGES
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // Four exact-f16 quadrants per face so every mip level has an exact box-filter average.
        for face in 0..6u32 {
            let base = (face + 1) as f32;
            let mut mip0 = Vec::with_capacity(8 * 8 * 8);
            for y in 0..8u32 {
                for x in 0..8u32 {
                    let (r, g, b, a) = match (x < 4, y < 4) {
                        (true, true) => (base * 4.0, 0.0, 1.0, 1.0),
                        (false, true) => (0.0, base * 2.0, 1.0, 1.0),
                        (true, false) => (base * 2.0, base * 2.0, 3.0, 1.0),
                        (false, false) => (base * 2.0, 0.0, 3.0, 1.0),
                    };
                    mip0.extend_from_slice(&rgba16f_pixel(r, g, b, a));
                }
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &cube,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: face },
                    aspect: wgpu::TextureAspect::All,
                },
                &mip0,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8 * 8),
                    rows_per_image: Some(8),
                },
                wgpu::Extent3d {
                    width: 8,
                    height: 8,
                    depth_or_array_layers: 1,
                },
            );
        }

        let mut generator = MipmapGenerator::new(device);
        let mut enc = device.create_command_encoder(&Default::default());
        generator.generate(&mut enc, &cube).expect("generate cube mips");
        queue.submit([enc.finish()]);
        assert_eq!(
            generator.cached_pipeline_count(),
            usize::from(!expect_native_blit),
        );

        // Second invocation reuses any cached pipeline without compiling another.
        let mut enc = device.create_command_encoder(&Default::default());
        generator.generate(&mut enc, &cube).expect("regenerate cube mips");
        queue.submit([enc.finish()]);
        assert_eq!(
            generator.cached_pipeline_count(),
            usize::from(!expect_native_blit),
        );

        let mut all_mips = Vec::new();
        for face in 0..6u32 {
            let base = (face + 1) as f32;
            for mip in 0..4u32 {
                let bytes = read_slice(device, queue, &cube, mip, face, wgpu::TextureAspect::All);
                let floats: Vec<f32> = bytes
                    .chunks_exact(2)
                    .map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))
                    .collect();
                if mip == 3 {
                    // 1x1 mip average of the four quadrants: (2*base, base, 2.0, 1.0).
                    assert_eq!(floats.len(), 4);
                    assert!((floats[0] - base * 2.0).abs() < 0.01, "face={face} r={}", floats[0]);
                    assert!((floats[1] - base).abs() < 0.01, "face={face} g={}", floats[1]);
                    assert!((floats[2] - 2.0).abs() < 0.01, "face={face} b={}", floats[2]);
                    assert!((floats[3] - 1.0).abs() < 0.01, "face={face} a={}", floats[3]);
                }
                all_mips.push(floats);
            }
        }
        all_mips
    };

    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::empty());
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::empty());
    let native_mips = run(&ndev, &nq, true);
    let wgpu_mips = run(&wdev, &wq, false);
    assert_eq!(native_mips.len(), wgpu_mips.len());
    for (idx, (a, b)) in native_mips.iter().zip(wgpu_mips.iter()).enumerate() {
        assert_eq!(a.len(), b.len(), "slice {idx}");
        for (i, (&va, &vb)) in a.iter().zip(b.iter()).enumerate() {
            assert!(
                (va - vb).abs() <= 0.01,
                "slice {idx} channel {i}: native={va} wgpu={vb}",
            );
        }
    }
}

#[test]
fn generate_mipmaps_lazy_init_3d_srgb_and_validation() {
    let (device, queue) = bench::gpu();

    // 1. Lazy-init cube map: render only faces 0..3 at mip 0; leave faces 3..6 and mips 1..4 uninit.
    let cube = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lazy-mip-cube"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 6,
        },
        mip_level_count: 4,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut enc = device.create_command_encoder(&Default::default());
    for face in 0..3u32 {
        let view = cube.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: face,
            array_layer_count: Some(1),
            ..Default::default()
        });
        drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 1.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
    }
    crate::generate_mipmaps(&device, &mut enc, &cube).expect("generate lazy cube mips");
    let lazy = cube
        .as_custom::<MetalTexture>()
        .unwrap()
        .raw
        .lazy_init
        .as_ref()
        .expect("lazy_init");
    assert!(
        !lazy.has_uninit(),
        "generate_mipmaps must mark mip 0 (via Read) and mips 1..N (via WriteFull) initialized",
    );
    queue.submit([enc.finish()]);
    for face in 0..3u32 {
        assert_eq!(
            read_slice(&device, &queue, &cube, 3, face, wgpu::TextureAspect::All),
            vec![255, 0, 0, 255],
            "face={face} mip 3 must retain generated color and not be wiped by lazy-init",
        );
    }
    for face in 3..6u32 {
        assert_eq!(
            read_slice(&device, &queue, &cube, 3, face, wgpu::TextureAspect::All),
            vec![0, 0, 0, 0],
            "unrendered face={face} mip 3 must be zero",
        );
    }

    // 2. Copy-only linear 2D texture (no RENDER_ATTACHMENT) succeeds via Metal blit.
    let copy_only = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("copy-only-mips"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    queue.write_texture(
        copy_only.as_image_copy(),
        &[80, 160, 240, 255].repeat(16),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(16),
            rows_per_image: Some(4),
        },
        copy_only.size(),
    );
    let mut enc = device.create_command_encoder(&Default::default());
    assert_eq!(generate_mipmaps(&mut enc, &copy_only), Ok(true));
    queue.submit([enc.finish()]);
    assert_eq!(
        read_slice(&device, &queue, &copy_only, 2, 0, wgpu::TextureAspect::All),
        vec![80, 160, 240, 255],
    );

    // 3. 3D volume texture mip generation on native Metal.
    let vol = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vol-mips"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 4,
        },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut vol_data = Vec::with_capacity(4 * 4 * 4 * 4);
    for z in 0..4u32 {
        let px = if z < 2 { [200u8, 0, 0, 255] } else { [0, 200, 0, 255] };
        for _ in 0..16 {
            vol_data.extend_from_slice(&px);
        }
    }
    queue.write_texture(
        vol.as_image_copy(),
        &vol_data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(16),
            rows_per_image: Some(4),
        },
        vol.size(),
    );
    let mut enc = device.create_command_encoder(&Default::default());
    crate::generate_mipmaps(&device, &mut enc, &vol).expect("3D Metal blit mipgen");
    queue.submit([enc.finish()]);
    let apex = read_slice(&device, &queue, &vol, 2, 0, wgpu::TextureAspect::All);
    assert!((i32::from(apex[0]) - 100).abs() <= 1, "apex={apex:?}");
    assert!((i32::from(apex[1]) - 100).abs() <= 1, "apex={apex:?}");
    assert_eq!(apex[2], 0);
    assert_eq!(apex[3], 255);

    // 4. sRGB rejected by blit-only metal::generate_mipmaps, handled in linear space by MipmapGenerator.
    let srgb = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("srgb-mips"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: RENDER_DOWNSAMPLE_USAGES
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut checker = Vec::with_capacity(16 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
            checker.extend_from_slice(&[v, v, v, 255]);
        }
    }
    queue.write_texture(
        srgb.as_image_copy(),
        &checker,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(16),
            rows_per_image: Some(4),
        },
        srgb.size(),
    );
    let mut enc = device.create_command_encoder(&Default::default());
    assert_eq!(
        generate_mipmaps(&mut enc, &srgb),
        Err(MipmapError::UnsupportedFormat(
            wgpu::TextureFormat::Rgba8UnormSrgb
        )),
    );
    let mut srgb_gen = MipmapGenerator::new(&device);
    srgb_gen.generate(&mut enc, &srgb).expect("sRGB render-pass mipgen");
    assert_eq!(srgb_gen.cached_pipeline_count(), 1);
    queue.submit([enc.finish()]);
    let srgb_avg = read_slice(&device, &queue, &srgb, 2, 0, wgpu::TextureAspect::All);
    // Linear 0.5 encodes to sRGB ~188 (not gamma-space 127).
    assert!(
        (184..=192).contains(&srgb_avg[0]),
        "expected linear-space sRGB average ~188, got {srgb_avg:?}",
    );

    // 5. Unsupported formats, dimensions, MSAA, and device mismatch return Err without panicking.
    for fmt in [
        wgpu::TextureFormat::Rgba8Uint,
        wgpu::TextureFormat::Depth32Float,
        wgpu::TextureFormat::Rgb9e5Ufloat,
        wgpu::TextureFormat::Rgba32Float, // FLOAT32_FILTERABLE not enabled on bench::gpu()
    ] {
        let usage = if fmt == wgpu::TextureFormat::Rgb9e5Ufloat {
            wgpu::TextureUsages::TEXTURE_BINDING
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        let bad = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 2,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage,
            view_formats: &[],
        });
        let mut enc = device.create_command_encoder(&Default::default());
        assert_eq!(
            crate::generate_mipmaps(&device, &mut enc, &bad),
            Err(MipmapError::UnsupportedFormat(fmt)),
        );
    }

    let d1 = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("d1-mip"),
        size: wgpu::Extent3d { width: 8, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D1,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mut enc = device.create_command_encoder(&Default::default());
    assert_eq!(
        crate::generate_mipmaps(&device, &mut enc, &d1),
        Err(MipmapError::UnsupportedDimension(wgpu::TextureDimension::D1)),
    );

    let msaa = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("msaa-mip"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 4,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    assert_eq!(
        crate::generate_mipmaps(&device, &mut enc, &msaa),
        Err(MipmapError::Multisampled(4)),
    );

    let (other_dev, _) = bench::gpu();
    let mut other_enc = other_dev.create_command_encoder(&Default::default());
    assert_eq!(
        generate_mipmaps(&mut other_enc, &copy_only),
        Err(MipmapError::DeviceMismatch),
    );
    assert_eq!(
        crate::generate_mipmaps(&device, &mut other_enc, &copy_only),
        Err(MipmapError::DeviceMismatch),
    );
}
