//! CPU-side `MTLStorageMode::Shared` texture zeroing, `replaceRegion` writes (uncompressed and
//! block-compressed ASTC/BC/ETC2), and subresource range helpers for [`super`].

#![allow(unsafe_code)]

use std::ptr::NonNull;

use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLBlitCommandEncoder, MTLOrigin, MTLRegion, MTLSize, MTLTexture};

use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};

use super::super::Shared;
use super::super::resource::TextureRaw;
use super::super::write_check::Span;
use super::{ZEROS, Zeros, extent, layers, origin, texture_block_copy_size, zero_page};

/// Walks every `(slice, z, y)` strip of one `(mip, layer)` subresource that fits in `ZEROS` bytes.
fn for_each_zero_strip_subresource(
    texture: &TextureRaw,
    mip: u32,
    layer: u32,
    mut f: impl FnMut(&ProtocolObject<dyn MTLTexture>, usize, usize, usize, usize, usize, usize, usize, usize, bool),
) {
    let (Some(raw), Some(block)) = (&texture.raw, texture_block_copy_size(texture)) else { return };
    if mip >= texture.mips || layer >= texture.layers { return }
    let (bw, bh) = texture.format.block_dimensions();
    let three = texture.dimension == crate::types::TextureDimension::D3;
    let mip_us = mip as usize;
    let (w, h) = ((raw.width() >> mip_us).max(1), (raw.height() >> mip_us).max(1));
    let row = w.div_ceil(bw as usize) * block as usize;
    let strip = (ZEROS / row).max(1) * bh as usize;
    if three {
        let depth = (raw.depth() >> mip_us).max(1);
        for z in 0..depth {
            for y in (0..h).step_by(strip) {
                f(raw, mip_us, 0, z, y, w, strip.min(h - y), row, bh as usize, true);
            }
        }
    } else {
        let slice = layer as usize;
        for y in (0..h).step_by(strip) {
            f(raw, mip_us, slice, 0, y, w, strip.min(h - y), row, bh as usize, false);
        }
    }
}

/// Zeroes every mip and layer of a new texture, which wgpu promises reads as zero until written.
pub(in crate::metal) fn zero_texture(blit: &ProtocolObject<dyn MTLBlitCommandEncoder>, zeros: &Zeros, texture: &TextureRaw) {
    if texture.sample_count > 1 { return }
    for mip in 0..texture.mips {
        for layer in 0..texture.layers {
            for_each_zero_strip_subresource(texture, mip, layer, |raw, mip, slice, z, y, w, rows, row, _, _| {
                // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        &zeros.0, 0, row, 0, MTLSize { width: w, height: rows, depth: 1 }, raw, slice, mip, MTLOrigin { x: 0, y, z })
                }
            });
        }
    }
}

/// Zeroes one `(mip, layer)` subresource of an `MTLStorageMode::Shared` texture on the CPU via
/// `replaceRegion`, never opening a blit command encoder (#3806, #6101).
pub(in crate::metal) fn zero_shared_subresource(shared: &Shared, texture: &TextureRaw, sub: Subresource) {
    if texture.raw.is_none() || sub.mip >= texture.mips || sub.layer >= texture.layers { return }
    shared.note_shared_texture_zero();
    texture.note_zeroed();
    let one_d = texture.dimension == crate::types::TextureDimension::D1;
    let zero_ptr = NonNull::new(zero_page().as_ptr().cast_mut())
        .expect("zero page pointer is non-null")
        .cast::<core::ffi::c_void>();
    for_each_zero_strip_subresource(texture, sub.mip, sub.layer, |raw, mip, slice, z, y, w, rows, row, bh, three| {
        let region = MTLRegion { origin: MTLOrigin { x: 0, y, z }, size: MTLSize { width: w, height: rows, depth: 1 } };
        let (bpr, bpi) = (if one_d { 0 } else { row }, if three { row * rows.div_ceil(bh) } else { 0 });
        // SAFETY: each strip is within the mip and reads at most `ZEROS` bytes; `zero_ptr` carries
        // shared read provenance over the entire `zero_page()` slice.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip, slice, zero_ptr, bpr, bpi); }
    });
}

/// Writes a tightly packed `width × height` rectangle of an idle shared texture at `(x, y)`.
/// False, writing nothing, for a format without a block size, an empty rectangle, `data` too
/// short, or a rectangle past the texture's mip 0.
pub(in crate::metal) fn replace_texture_rect(shared: &Shared, texture: &TextureRaw, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> bool {
    let Some(raw) = &texture.raw else { return false };
    let Some(block) = texture_block_copy_size(texture) else { return false };
    if width == 0 || height == 0 { return false }
    let row = width as usize * block as usize;
    let Some(need) = row.checked_mul(height as usize) else { return false };
    if data.len() < need { return false }
    if (x as usize).checked_add(width as usize).is_none_or(|end| end > raw.width())
        || (y as usize).checked_add(height as usize).is_none_or(|end| end > raw.height())
    {
        return false;
    }
    let write_rect = || {
        let region = MTLRegion {
            origin: MTLOrigin { x: x as usize, y: y as usize, z: 0 },
            size: MTLSize { width: width as usize, height: height as usize, depth: 1 },
        };
        let bpr = if texture.dimension == crate::types::TextureDimension::D1 { 0 } else { row };
        let bytes_ptr = NonNull::new(data.as_ptr().cast_mut())
            .expect("slice pointer is non-null")
            .cast::<core::ffi::c_void>();
        // SAFETY: `data` holds `width * height` tightly packed texels within mip 0, checked above,
        // and `bytes_ptr` carries shared read provenance over the entire `data` slice.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, 0, 0, bytes_ptr, bpr, 0); }
    };
    if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
        let at = crate::types::Origin3d { x, y, z: 0 };
        let size = crate::types::Extent3d { width, height, depth_or_array_layers: 1 };
        let range = SubresourceRange::single(0, 0);
        let event = if is_full_mip(texture, 0, at, size) { Event::WriteFull(range) } else { Event::WritePartial(range) };
        lazy.step_with(event, |effects| {
            for effect in effects {
                if let Effect::ClearSubresource(sub) = effect { zero_shared_subresource(shared, texture, sub); }
            }
            write_rect();
        });
    } else {
        write_rect();
    }
    true
}

/// Writes an arbitrary region of an idle or disjoint shared texture on the CPU
/// (`Queue::write_texture` and `write_shared_texture_disjoint`), supporting both uncompressed
/// and block-compressed (`ASTC` / `BC` / `ETC2`) formats without opening an
/// `MTLBlitCommandEncoder`.
/// `span` is what `check_write` returned for this write of `data` into `texture`.
pub(in crate::metal) fn replace_texture(texture: &TextureRaw, mip: u32, at: crate::types::Origin3d, data: &[u8], span: Span, size: crate::types::Extent3d) {
    let Some(raw) = &texture.raw else { return };
    let data = &data[span.bytes()];
    let mut span = span.rebased();
    let packed_buf;
    let data = if texture.format.is_compressed() {
        let block = texture.format.block_copy_size(None).unwrap_or(1) as usize;
        let (bw, bh) = texture.format.block_dimensions();
        if size.height.div_ceil(bh) == 1 && size.depth_or_array_layers == 1 {
            let row_bytes = size.width.div_ceil(bw) as usize * block;
            span = Span::packed(data.len(), row_bytes, row_bytes);
            data
        } else if let Some((packed, row_bytes, image_bytes)) =
            crate::features::pack_block_rows(data, texture.format, size, span.row(), span.image())
        {
            span = Span::packed(packed.len(), row_bytes, image_bytes);
            packed_buf = packed;
            packed_buf.as_slice()
        } else {
            data
        }
    } else {
        data
    };
    let (copy_w, copy_h) = crate::features::clamp_copy_size_to_mip_virtual(texture.size, mip, at, size);
    let one_d = texture.dimension == crate::types::TextureDimension::D1;
    for (slice, z, depth, i) in layers(texture, at, size) {
        let region = MTLRegion { origin: origin(at, z), size: extent(copy_w, copy_h, depth) };
        let (bpr, bpi) = (if one_d { 0 } else { span.row() }, if depth > 1 { span.image() } else { 0 });
        let layer_bytes = &data[span.image() * i..];
        let bytes_ptr = NonNull::new(layer_bytes.as_ptr().cast_mut())
            .expect("slice pointer is non-null")
            .cast::<core::ffi::c_void>();
        // SAFETY: `check_write` bounded `at`, `size`, and `mip` by `texture`; `copy_w` / `copy_h`
        // clamp compressed tail blocks to Metal's virtual mip extent; `bpr` is block-aligned for
        // compressed formats; and `layer_bytes` carries shared read provenance over the slice tail.
        unsafe { raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip as usize, slice, bytes_ptr, bpr, bpi); }
    }
}

/// Whether a copy at `(at, size)` covers every texel of mip `mip` of `texture` (for every
/// target array layer in 2D/2DArray, or the full mip depth in 3D).
pub(in crate::metal) fn is_full_mip(texture: &TextureRaw, mip: u32, at: crate::types::Origin3d, size: crate::types::Extent3d) -> bool {
    let w = texture.size.width.checked_shr(mip).unwrap_or(0).max(1);
    let h = texture.size.height.checked_shr(mip).unwrap_or(0).max(1);
    let d_ok = if texture.dimension == crate::types::TextureDimension::D3 {
        let d = texture.size.depth_or_array_layers.checked_shr(mip).unwrap_or(0).max(1);
        at.z == 0 && size.depth_or_array_layers >= d
    } else {
        true
    };
    at.x == 0 && at.y == 0 && size.width >= w && size.height >= h && d_ok
}

pub(in crate::metal) fn copy_range(texture: &TextureRaw, mip: u32, at: crate::types::Origin3d, size: crate::types::Extent3d) -> SubresourceRange {
    if texture.dimension == crate::types::TextureDimension::D3 {
        SubresourceRange { base_mip: mip, mips: 1, base_layer: 0, layers: 1 }
    } else {
        SubresourceRange { base_mip: mip, mips: 1, base_layer: at.z, layers: size.depth_or_array_layers }
    }
}