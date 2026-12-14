//! Live macOS Apple Silicon parity tests for `CommandEncoder::clear_texture` and cross-backend
//! mip-chain generation (`MipmapGenerator`, `rune_gpu::generate_mipmaps`, and
//! `rune_gpu::metal::generate_mipmaps`) (#4575).

use crate::lazy_init::Subresource;
use super::resource::MetalTexture;
use super::*;

pub(super) fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default()))
        .expect("native Metal adapter")
}

pub(super) fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(descriptor);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

pub(super) fn device_with(
    adapter: &wgpu::Adapter,
    required_features: wgpu::Features,
) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device")
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

/// Reads back a single `(mip, layer_or_z)` 2D slice (tightly packed bytes) for an uncompressed or
/// block-compressed texture.
pub(super) fn read_slice(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip: u32,
    z: u32,
    aspect: wgpu::TextureAspect,
) -> Vec<u8> {
    let fmt = texture.format();
    let (bw, bh) = fmt.block_dimensions();
    let block = fmt.block_copy_size(Some(aspect)).expect("copyable aspect");
    let virt_w = (texture.width() >> mip).max(1);
    let virt_h = if texture.dimension() == wgpu::TextureDimension::D1 {
        1
    } else {
        (texture.height() >> mip).max(1)
    };
    let copy_w = virt_w.next_multiple_of(bw);
    let copy_h = virt_h.next_multiple_of(bh);
    let blocks_x = copy_w / bw;
    let blocks_y = copy_h / bh;
    let unpadded = blocks_x * block;
    let row = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read-slice"),
        size: u64::from(row) * u64::from(blocks_y),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d { x: 0, y: 0, z },
            aspect,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: (blocks_y > 1).then_some(row),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: copy_w,
            height: copy_h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    let raw = read_buffer(device, &staging);
    let mut packed = Vec::with_capacity((unpadded * blocks_y) as usize);
    for by in 0..blocks_y as usize {
        let start = by * if blocks_y > 1 { row as usize } else { unpadded as usize };
        packed.extend_from_slice(&raw[start..start + unpadded as usize]);
    }
    packed
}

/// Exact IEEE 754 binary16 encoding for normal binary fractions and zero.
fn f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    if value == 0.0 {
        return sign;
    }
    assert_eq!(bits & 0x1fff, 0, "{value} must be exact in f16");
    let exp = (((bits >> 23) & 0xff) as i32) - 127 + 15;
    assert!((1..=30).contains(&exp), "{value} exponent out of normal f16 range");
    let frac = ((bits >> 13) & 0x03ff) as u16;
    sign | ((exp as u16) << 10) | frac
}

pub(super) fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);
    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let val = (frac as f32) * 2.0f32.powi(-24);
        return if sign != 0 { -val } else { val };
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7f80_0000 | (frac << 13));
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (frac << 13))
}

pub(super) fn rgba16f_pixel(r: f32, g: f32, b: f32, a: f32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&f16_bits(r).to_le_bytes());
    out[2..4].copy_from_slice(&f16_bits(g).to_le_bytes());
    out[4..6].copy_from_slice(&f16_bits(b).to_le_bytes());
    out[6..8].copy_from_slice(&f16_bits(a).to_le_bytes());
    out
}

fn pop_validation_error(device: &wgpu::Device, f: impl FnOnce()) -> wgpu::Error {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    f();
    rune_core::task::block_on(scope.pop()).expect("expected Validation error")
}

#[test]
fn adapter_advertises_clear_texture_and_stays_native() {
    assert!(FEATURES.contains(wgpu::Features::CLEAR_TEXTURE));
    assert!(
        !crate::backend::wgpu_for(wgpu::Features::CLEAR_TEXTURE),
        "requesting CLEAR_TEXTURE must stay on Rune's native Metal backend",
    );
    let native_ad = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    assert!(native_ad.features().contains(wgpu::Features::CLEAR_TEXTURE));
    assert!(wgpu_ad.features().contains(wgpu::Features::CLEAR_TEXTURE));
}

#[test]
fn clear_texture_hdr_cubemap_subranges_match_wgpu() {
    let run = |device: &wgpu::Device, queue: &wgpu::Queue| {
        let cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr-cube"),
            size: wgpu::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 6,
            },
            mip_level_count: 3,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        // Seed every (face, mip) with a distinct nonzero HDR color.
        for face in 0..6u32 {
            for mip in 0..3u32 {
                let side = 16u32 >> mip;
                let px = rgba16f_pixel(
                    (face + 1) as f32,
                    (mip + 1) as f32 * 0.5,
                    2.5,
                    1.0,
                );
                let data: Vec<u8> = std::iter::repeat_n(px, (side * side) as usize)
                    .flatten()
                    .collect();
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &cube,
                        mip_level: mip,
                        origin: wgpu::Origin3d { x: 0, y: 0, z: face },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(side * 8),
                        rows_per_image: Some(side),
                    },
                    wgpu::Extent3d {
                        width: side,
                        height: side,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        // Clear only mips 1..3 of faces 2..5.
        let mut enc = device.create_command_encoder(&Default::default());
        enc.clear_texture(
            &cube,
            &wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::All,
                base_mip_level: 1,
                mip_level_count: Some(2),
                base_array_layer: 2,
                array_layer_count: Some(3),
            },
        );
        queue.submit([enc.finish()]);

        let mut partial = Vec::new();
        for face in 0..6u32 {
            for mip in 0..3u32 {
                let bytes = read_slice(device, queue, &cube, mip, face, wgpu::TextureAspect::All);
                let cleared = (1..3).contains(&mip) && (2..5).contains(&face);
                if cleared {
                    assert!(
                        bytes.iter().all(|&b| b == 0),
                        "face={face} mip={mip} should be zeroed",
                    );
                } else {
                    assert!(
                        bytes.iter().any(|&b| b != 0),
                        "face={face} mip={mip} should stay untouched",
                    );
                }
                partial.push(bytes);
            }
        }

        // Now clear the entire cube map and confirm all bytes are zero.
        let mut enc = device.create_command_encoder(&Default::default());
        enc.clear_texture(&cube, &wgpu::ImageSubresourceRange::default());
        queue.submit([enc.finish()]);
        for face in 0..6u32 {
            for mip in 0..3u32 {
                let bytes = read_slice(device, queue, &cube, mip, face, wgpu::TextureAspect::All);
                assert!(bytes.iter().all(|&b| b == 0), "full clear face={face} mip={mip}");
            }
        }
        partial
    };

    let (ndev, nq) = device_with(&native_adapter(), wgpu::Features::CLEAR_TEXTURE);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), wgpu::Features::CLEAR_TEXTURE);
    assert_eq!(run(&ndev, &nq), run(&wdev, &wq));

    // Also works on a default native Metal device created without explicitly requesting features.
    let (default_dev, default_q) = bench::gpu();
    let _ = run(&default_dev, &default_q);
}

#[test]
fn clear_texture_3d_1d_non_renderable_shared_and_compressed() {
    let native_ad = native_adapter();
    let wgpu_ad = wgpu_metal_adapter();
    let want_bc = native_ad
        .features()
        .contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    let feats = wgpu::Features::CLEAR_TEXTURE
        | if want_bc {
            wgpu::Features::TEXTURE_COMPRESSION_BC
        } else {
            wgpu::Features::empty()
        };
    let (ndev, nq) = device_with(&native_ad, feats);
    let (wdev, wq) = device_with(&wgpu_ad, feats);

    // 1. 3D volume texture: clear mip 1 (all 2 depth slices), keep mip 0 and mip 2 intact.
    let run_3d = |device: &wgpu::Device, queue: &wgpu::Queue| {
        let vol = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vol"),
            size: wgpu::Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 4,
            },
            mip_level_count: 3,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        for mip in 0..3u32 {
            let side = 8u32 >> mip;
            let depth = 4u32 >> mip;
            let fill = vec![(0x30 + mip * 0x20) as u8; (side * side * depth * 4) as usize];
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &vol,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &fill,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(side * 4),
                    rows_per_image: Some(side),
                },
                wgpu::Extent3d {
                    width: side,
                    height: side,
                    depth_or_array_layers: depth,
                },
            );
        }
        let mut enc = device.create_command_encoder(&Default::default());
        enc.clear_texture(
            &vol,
            &wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::All,
                base_mip_level: 1,
                mip_level_count: Some(1),
                base_array_layer: 0,
                array_layer_count: Some(1),
            },
        );
        queue.submit([enc.finish()]);
        let mut out = Vec::new();
        for mip in 0..3u32 {
            let depth = 4u32 >> mip;
            for z in 0..depth {
                let slice = read_slice(device, queue, &vol, mip, z, wgpu::TextureAspect::All);
                if mip == 1 {
                    assert!(slice.iter().all(|&b| b == 0), "3D mip 1 z={z} must be zero");
                } else {
                    assert!(slice.iter().all(|&b| b == (0x30 + mip * 0x20) as u8));
                }
                out.push(slice);
            }
        }
        out
    };
    assert_eq!(run_3d(&ndev, &nq), run_3d(&wdev, &wq));

    // 2. Non-renderable Rgb9e5Ufloat and copy-only Rgba8Unorm (both Private and Shared storage).
    let shared = ndev.as_custom::<MetalDevice>().unwrap().shared.clone();
    let prev_shared = shared.shared_textures();
    for use_shared in [false, true] {
        shared.set_shared_textures(use_shared);
        for fmt in [wgpu::TextureFormat::Rgb9e5Ufloat, wgpu::TextureFormat::Rgba8Unorm] {
            let tex = ndev.create_texture(&wgpu::TextureDescriptor {
                label: Some("non-renderable"),
                size: wgpu::Extent3d {
                    width: 8,
                    height: 8,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 2,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: fmt,
                usage: wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            nq.write_texture(
                tex.as_image_copy(),
                &vec![0x7Au8; 8 * 8 * 4],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(32),
                    rows_per_image: Some(8),
                },
                tex.size(),
            );
            let mut enc = ndev.create_command_encoder(&Default::default());
            enc.clear_texture(&tex, &Default::default());
            nq.submit([enc.finish()]);
            let mip0 = read_slice(&ndev, &nq, &tex, 0, 0, wgpu::TextureAspect::All);
            let mip1 = read_slice(&ndev, &nq, &tex, 1, 0, wgpu::TextureAspect::All);
            assert!(mip0.iter().all(|&b| b == 0), "{fmt:?} shared={use_shared} mip0");
            assert!(mip1.iter().all(|&b| b == 0), "{fmt:?} shared={use_shared} mip1");
        }
    }
    shared.set_shared_textures(prev_shared);

    // 3. 1D texture clear (no RENDER_ATTACHMENT).
    let d1 = ndev.create_texture(&wgpu::TextureDescriptor {
        label: Some("d1"),
        size: wgpu::Extent3d {
            width: 16,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D1,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    nq.write_texture(
        d1.as_image_copy(),
        &[0xCDu8; 64],
        wgpu::TexelCopyBufferLayout::default(),
        d1.size(),
    );
    let mut enc = ndev.create_command_encoder(&Default::default());
    enc.clear_texture(&d1, &Default::default());
    nq.submit([enc.finish()]);
    assert!(
        read_slice(&ndev, &nq, &d1, 0, 0, wgpu::TextureAspect::All)
            .iter()
            .all(|&b| b == 0)
    );

    // 4. Compressed BC7 texture with non-block-multiple tail mips (12x12 -> 6x6 -> 3x3).
    if want_bc {
        let bc7 = ndev.create_texture(&wgpu::TextureDescriptor {
            label: Some("bc7-tail-mips"),
            size: wgpu::Extent3d {
                width: 12,
                height: 12,
                depth_or_array_layers: 1,
            },
            mip_level_count: 3,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bc7RgbaUnorm,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        for (mip, phys, byte) in [(0u32, 12u32, 0x11u8), (1, 8, 0x22), (2, 4, 0x33)] {
            let blocks = phys / 4;
            let data = vec![byte; (blocks * blocks * 16) as usize];
            nq.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &bc7,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(blocks * 16),
                    rows_per_image: Some(blocks),
                },
                wgpu::Extent3d {
                    width: phys,
                    height: phys,
                    depth_or_array_layers: 1,
                },
            );
        }
        let mut enc = ndev.create_command_encoder(&Default::default());
        enc.clear_texture(
            &bc7,
            &wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::All,
                base_mip_level: 1,
                mip_level_count: Some(2),
                base_array_layer: 0,
                array_layer_count: Some(1),
            },
        );
        nq.submit([enc.finish()]);
        assert!(
            read_slice(&ndev, &nq, &bc7, 0, 0, wgpu::TextureAspect::All)
                .iter()
                .all(|&b| b == 0x11)
        );
        assert!(
            read_slice(&ndev, &nq, &bc7, 1, 0, wgpu::TextureAspect::All)
                .iter()
                .all(|&b| b == 0)
        );
        assert!(
            read_slice(&ndev, &nq, &bc7, 2, 0, wgpu::TextureAspect::All)
                .iter()
                .all(|&b| b == 0)
        );
    }
}

#[test]
fn clear_texture_depth_stencil_and_single_aspect_isolation() {
    let feats = wgpu::Features::CLEAR_TEXTURE | wgpu::Features::DEPTH32FLOAT_STENCIL8;
    let (ndev, nq) = device_with(&native_adapter(), feats);
    let (wdev, wq) = device_with(&wgpu_metal_adapter(), feats);

    // Depth32Float 2-layer array: clear only layer 1, verify layer 0 keeps 0.75.
    let run_depth = |device: &wgpu::Device, queue: &wgpu::Queue| {
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut enc = device.create_command_encoder(&Default::default());
        for layer in 0..2u32 {
            let v = depth.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..Default::default()
            });
            drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &v,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.75),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            }));
        }
        enc.clear_texture(
            &depth,
            &wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::DepthOnly,
                base_mip_level: 0,
                mip_level_count: Some(1),
                base_array_layer: 1,
                array_layer_count: Some(1),
            },
        );
        queue.submit([enc.finish()]);
        let l0 = read_slice(device, queue, &depth, 0, 0, wgpu::TextureAspect::DepthOnly);
        let l1 = read_slice(device, queue, &depth, 0, 1, wgpu::TextureAspect::DepthOnly);
        let expected_075 = 0.75f32.to_le_bytes();
        assert!(l0.chunks_exact(4).all(|c| c == expected_075));
        assert!(l1.iter().all(|&b| b == 0));
        (l0, l1)
    };
    assert_eq!(run_depth(&ndev, &nq), run_depth(&wdev, &wq));

    // Combined Depth32FloatStencil8: single-aspect clear preserves the opposite aspect on native Metal.
    let ds = ndev.create_texture(&wgpu::TextureDescriptor {
        label: Some("d32s8"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32FloatStencil8,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let ds_view = ds.create_view(&Default::default());
    let seed_ds = |enc: &mut wgpu::CommandEncoder| {
        drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &ds_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.5),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0xA5),
                    store: wgpu::StoreOp::Store,
                }),
            }),
            ..Default::default()
        }));
    };

    // DepthOnly leaves stencil 0xA5 intact.
    let mut enc = ndev.create_command_encoder(&Default::default());
    seed_ds(&mut enc);
    enc.clear_texture(
        &ds,
        &wgpu::ImageSubresourceRange {
            aspect: wgpu::TextureAspect::DepthOnly,
            ..Default::default()
        },
    );
    nq.submit([enc.finish()]);
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::DepthOnly)
            .iter()
            .all(|&b| b == 0)
    );
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::StencilOnly)
            .iter()
            .all(|&b| b == 0xA5)
    );

    // StencilOnly leaves depth 0.5 intact.
    let mut enc = ndev.create_command_encoder(&Default::default());
    seed_ds(&mut enc);
    enc.clear_texture(
        &ds,
        &wgpu::ImageSubresourceRange {
            aspect: wgpu::TextureAspect::StencilOnly,
            ..Default::default()
        },
    );
    nq.submit([enc.finish()]);
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::DepthOnly)
            .chunks_exact(4)
            .all(|c| c == 0.5f32.to_le_bytes())
    );
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::StencilOnly)
            .iter()
            .all(|&b| b == 0)
    );

    // All clears both aspects.
    let mut enc = ndev.create_command_encoder(&Default::default());
    seed_ds(&mut enc);
    enc.clear_texture(&ds, &wgpu::ImageSubresourceRange::default());
    nq.submit([enc.finish()]);
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::DepthOnly)
            .iter()
            .all(|&b| b == 0)
    );
    assert!(
        read_slice(&ndev, &nq, &ds, 0, 0, wgpu::TextureAspect::StencilOnly)
            .iter()
            .all(|&b| b == 0)
    );

    // Standalone Stencil8 clear.
    let s8 = ndev.create_texture(&wgpu::TextureDescriptor {
        label: Some("s8"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Stencil8,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let s8_view = s8.create_view(&Default::default());
    let mut enc = ndev.create_command_encoder(&Default::default());
    drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &s8_view,
            depth_ops: None,
            stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0x5A), store: wgpu::StoreOp::Store }),
        }),
        ..Default::default()
    }));
    enc.clear_texture(&s8, &wgpu::ImageSubresourceRange { aspect: wgpu::TextureAspect::StencilOnly, ..Default::default() });
    nq.submit([enc.finish()]);
    assert!(read_slice(&ndev, &nq, &s8, 0, 0, wgpu::TextureAspect::StencilOnly).iter().all(|&b| b == 0));

    // Depth16Unorm created without RENDER_ATTACHMENT still clears cleanly via internal RenderTarget.
    let depth_no_rt = ndev.create_texture(&wgpu::TextureDescriptor {
        label: Some("d16-no-rt"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth16Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let scope = ndev.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut enc = ndev.create_command_encoder(&Default::default());
    enc.clear_texture(&depth_no_rt, &Default::default());
    nq.submit([enc.finish()]);
    assert!(rune_core::task::block_on(scope.pop()).is_none());
    assert!(
        read_slice(&ndev, &nq, &depth_no_rt, 0, 0, wgpu::TextureAspect::DepthOnly)
            .iter()
            .all(|&b| b == 0)
    );
}

#[test]
fn clear_texture_updates_lazy_init_bitsets_accurately() {
    let (device, queue) = bench::gpu();
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lazy-cube"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 6,
        },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let raw = tex.as_custom::<MetalTexture>().unwrap().raw.clone();
    let lazy = raw.lazy_init.as_ref().expect("Private RENDER_ATTACHMENT uses lazy_init");
    assert!(lazy.has_uninit());

    // Empty range leaves every bit uninitialized.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_texture(
        &tex,
        &wgpu::ImageSubresourceRange {
            mip_level_count: Some(0),
            ..Default::default()
        },
    );
    assert!(lazy.is_uninit(Subresource { mip: 1, layer: 2 }));

    // Partial range clears only (1..3, 2..4).
    enc.clear_texture(
        &tex,
        &wgpu::ImageSubresourceRange {
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 1,
            mip_level_count: Some(2),
            base_array_layer: 2,
            array_layer_count: Some(2),
        },
    );
    for layer in 0..6u32 {
        for mip in 0..3u32 {
            let expected_uninit = !((1..3).contains(&mip) && (2..4).contains(&layer));
            assert_eq!(
                lazy.is_uninit(Subresource { mip, layer }),
                expected_uninit,
                "mip={mip} layer={layer}",
            );
        }
    }
    assert!(lazy.has_uninit());

    // Full clear marks the entire texture initialized.
    enc.clear_texture(&tex, &Default::default());
    assert!(!lazy.has_uninit());
    queue.submit([enc.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}

#[test]
fn clear_texture_invalid_ranges_and_aspects_report_validation_errors_without_panic() {
    let (device, queue) = bench::gpu();
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("color"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 2,
        },
        mip_level_count: 2,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("depth"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let vol = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vol"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 4,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });

    let bad_cases: [(&wgpu::Texture, wgpu::ImageSubresourceRange); 6] = [
        (
            &color,
            wgpu::ImageSubresourceRange {
                base_mip_level: 2,
                mip_level_count: None,
                ..Default::default()
            },
        ),
        (
            &color,
            wgpu::ImageSubresourceRange {
                base_mip_level: 1,
                mip_level_count: Some(2),
                ..Default::default()
            },
        ),
        (
            &color,
            wgpu::ImageSubresourceRange {
                base_array_layer: 2,
                array_layer_count: None,
                ..Default::default()
            },
        ),
        (
            &color,
            wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::DepthOnly,
                ..Default::default()
            },
        ),
        (
            &depth,
            wgpu::ImageSubresourceRange {
                aspect: wgpu::TextureAspect::StencilOnly,
                ..Default::default()
            },
        ),
        (
            &vol,
            wgpu::ImageSubresourceRange {
                base_array_layer: 1,
                array_layer_count: Some(1),
                ..Default::default()
            },
        ),
    ];
    for (tex, range) in bad_cases {
        let err = pop_validation_error(&device, || {
            let mut enc = device.create_command_encoder(&Default::default());
            enc.clear_texture(tex, &range);
            queue.submit([enc.finish()]);
        });
        assert!(err.to_string().contains("clear_texture"), "{err}");
    }

    // Queue remains healthy after validation errors.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_texture(&color, &Default::default());
    queue.submit([enc.finish()]);
    assert!(
        read_slice(&device, &queue, &color, 0, 0, wgpu::TextureAspect::All)
            .iter()
            .all(|&b| b == 0)
    );
}

