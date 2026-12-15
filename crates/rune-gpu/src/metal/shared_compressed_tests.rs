//! Live macOS Apple Silicon tests verifying `MTLStorageMode::Shared` ASTC 4×4 sRGB and BC7 sRGB
//! `replaceRegion` uploads open zero `MTLBlitCommandEncoder`s, support non-waiting disjoint
//! sub-region writes, and read back bit-exact raw blocks (#6505).

use std::ptr::NonNull;

use objc2_metal::{MTLOrigin, MTLRegion, MTLSize, MTLTexture};
use wgpu::{
    AstcBlock as B, AstcChannel as C, Features as F, TextureFormat as Tf, TextureUsages as U,
};

use super::*;

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default()))
        .expect("native Metal adapter")
}

fn device_with(
    adapter: &wgpu::Adapter,
    required_features: wgpu::Features,
) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device with required features")
}

fn astc_void_extent(rgba: [u16; 4]) -> [u8; 16] {
    let mut blk = [0u8; 16];
    let lo: u64 = 0xFFFF_FFFF_FFFF_FDFC;
    blk[0..8].copy_from_slice(&lo.to_le_bytes());
    for (i, &c) in rgba.iter().enumerate() {
        blk[8 + i * 2..10 + i * 2].copy_from_slice(&c.to_le_bytes());
    }
    blk
}

fn bc7_mode6_solid(rgba: [u8; 4]) -> [u8; 16] {
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut pos = 0u32;
    let mut push = |val: u32, bits: u32| {
        let v = u64::from(val) & ((1u64 << bits) - 1);
        if pos + bits <= 64 {
            lo |= v << pos;
        } else if pos >= 64 {
            hi |= v << (pos - 64);
        } else {
            lo |= v << pos;
            hi |= v >> (64 - pos);
        }
        pos += bits;
    };
    push(0b100_0000, 7);
    for ch in 0..4 {
        push(u32::from(rgba[ch] >> 1), 7);
        push(u32::from(rgba[ch] >> 1), 7);
    }
    push(0, 1);
    push(0, 1);
    push(0, 3);
    for _ in 1..16 {
        push(0, 4);
    }
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

/// Acceptance check #3 (#6505): on physical Apple Silicon unified memory, sampled ASTC 4×4 sRGB
/// and BC7 sRGB textures allocate as `MTLStorageMode::Shared`, write two mip levels via
/// `replaceRegion` with ZERO `MTLBlitCommandEncoder`s, support non-waiting disjoint sub-region
/// writes, and read back bit-exact raw blocks.
#[test]
#[allow(unsafe_code)]
fn shared_astc_and_bc7_replace_region_zero_blits_and_bit_exact_readback() {
    let adapter = native_adapter();
    let feats = adapter.features();
    let wanted = feats & (F::TEXTURE_COMPRESSION_ASTC | F::TEXTURE_COMPRESSION_BC);
    if wanted.is_empty() {
        return;
    }
    let (dev, q) = device_with(&adapter, wanted);
    if !uses_shared_textures(&dev) {
        return;
    }
    let shared_dev = dev
        .as_custom::<MetalDevice>()
        .expect("native MetalDevice")
        .shared
        .clone();

    let read_shared_blocks = |tex: &wgpu::Texture, mip: u32, w: u32, h: u32| -> Vec<u8> {
        let mtl = tex.as_custom::<resource::MetalTexture>().expect("MetalTexture");
        assert!(mtl.raw.is_shared(), "sampled compressed texture must be Shared on Apple Silicon");
        let raw = mtl.raw.raw.as_ref().expect("live MTLTexture");
        let bpr = (w.div_ceil(4) as usize) * 16;
        let rows = h.div_ceil(4) as usize;
        let mut out = vec![0u8; bpr * rows];
        let ptr = NonNull::new(out.as_mut_ptr())
            .expect("non-null")
            .cast::<core::ffi::c_void>();
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize { width: w as usize, height: h as usize, depth: 1 },
        };
        // SAFETY: `out` holds exact `bpr * rows` bytes for this `Shared` 2D compressed mip.
        unsafe {
            raw.getBytes_bytesPerRow_bytesPerImage_fromRegion_mipmapLevel_slice(
                ptr,
                bpr,
                0,
                region,
                mip as usize,
                0,
            );
        }
        out
    };

    let mut formats = Vec::new();
    if wanted.contains(F::TEXTURE_COMPRESSION_ASTC) {
        formats.push((
            Tf::Astc { block: B::B4x4, channel: C::UnormSrgb },
            astc_void_extent([0xA0A0, 0x3030, 0xE0E0, 0xFFFF]),
            astc_void_extent([0x2020, 0xD0D0, 0x4040, 0xFFFF]),
        ));
    }
    if wanted.contains(F::TEXTURE_COMPRESSION_BC) {
        formats.push((
            Tf::Bc7RgbaUnormSrgb,
            bc7_mode6_solid([220, 40, 180, 255]),
            bc7_mode6_solid([40, 200, 90, 255]),
        ));
    }

    for (fmt, blk0, blk1) in formats {
        let blits_before = shared_dev.blit_encoders();
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("shared-compressed-2mip"),
            size: wgpu::Extent3d { width: 16, height: 12, depth_or_array_layers: 1 },
            mip_level_count: 2,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: U::TEXTURE_BINDING | U::COPY_DST,
            view_formats: &[],
        });

        // Mip 0: 16x12 (4x3 blocks = 12 blocks); Mip 1: 8x6 -> physical 8x8 (2x2 blocks = 4 blocks).
        let mut mip0 = Vec::with_capacity(12 * 16);
        for i in 0..12u8 {
            let mut b = blk0;
            b[15] ^= i;
            mip0.extend_from_slice(&b);
        }
        let mut mip1 = Vec::with_capacity(4 * 16);
        for i in 0..4u8 {
            let mut b = blk1;
            b[14] ^= i;
            mip1.extend_from_slice(&b);
        }

        q.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &mip0,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * 16), rows_per_image: Some(3) },
            wgpu::Extent3d { width: 16, height: 12, depth_or_array_layers: 1 },
        );
        q.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 1,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &mip1,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * 16), rows_per_image: Some(2) },
            wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        );

        assert_eq!(
            shared_dev.blit_encoders(),
            blits_before,
            "{fmt:?}: Shared compressed 2-mip write must open 0 MTLBlitCommandEncoders"
        );
        assert_eq!(read_shared_blocks(&tex, 0, 16, 12), mip0, "{fmt:?}: mip 0 must read back bit-exact");
        assert_eq!(
            read_shared_blocks(&tex, 1, 8, 6),
            mip1,
            "{fmt:?}: mip 1 (non-block-multiple virtual height 6) must read back bit-exact"
        );

        // Disjoint sub-region write at block (1, 1) = texel (4, 4) of mip 0 with zero blits.
        let mut patched = blk1;
        patched[13] ^= 0x5A;
        assert!(
            crate::write_shared_texture_disjoint(
                &tex,
                0,
                wgpu::Origin3d { x: 4, y: 4, z: 0 },
                &patched,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            ),
            "{fmt:?}: disjoint Shared sub-region write must succeed in place"
        );
        assert_eq!(shared_dev.blit_encoders(), blits_before);
        let mut expected_mip0 = mip0;
        let patch_idx = (1 * 4 + 1) * 16;
        expected_mip0[patch_idx..patch_idx + 16].copy_from_slice(&patched);
        assert_eq!(
            read_shared_blocks(&tex, 0, 16, 12),
            expected_mip0,
            "{fmt:?}: disjoint sub-region patch must read back bit-exact"
        );
    }
}