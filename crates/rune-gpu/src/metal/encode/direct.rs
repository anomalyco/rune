//! Zero-vtable direct buffer/texture copy methods on [`MetalEncoder`] for `metal::exports`.

#![allow(unsafe_code)]

use std::sync::Arc;

use rune_objc::NSRange;

use super::{
    MetalEncoder, TextureCopy, buffer_to_texture, copy_range, extent, is_full_mip,
    metal_buffer_side, origin, refuse, slice_pairs, texture_to_buffer,
};
use super::super::clear::lazy_prepare_subresources;
use super::super::resource::{MetalBuffer, MetalTexture, TextureRaw};
use super::super::write_check::{
    Direction, Place, Target, check_clear_buffer, check_texel_copy, check_texture_copy,
};

fn place_direct(
    texture: &TextureRaw,
    mip: u32,
    orig: crate::types::Origin3d,
    aspect: crate::types::TextureAspect,
) -> Place {
    Place {
        target: Target::of(texture),
        usage: texture.usage,
        mip,
        origin: orig,
        aspect,
    }
}

impl MetalEncoder {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn copy_buffer_to_texture_direct(
        &self,
        src_buf: &MetalBuffer,
        layout: crate::types::TexelCopyBufferLayout,
        dst_tex: &MetalTexture,
        mip_level: u32,
        dst_origin: crate::types::Origin3d,
        aspect: crate::types::TextureAspect,
        size: crate::types::Extent3d,
    ) {
        let dst = &dst_tex.raw;
        if !dst.is_valid() || !src_buf.store.is_valid() {
            return;
        }
        let span = match check_texel_copy(
            place_direct(dst, mip_level, dst_origin, aspect),
            Direction::BufferToTexture,
            metal_buffer_side(src_buf),
            layout,
            size,
        ) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => return refuse(self.rec(), "copy_buffer_to_texture", "copy", err),
        };
        self.with_rec(|rec| {
            if rec.cb().is_none() {
                return;
            }
            let Some(src) = src_buf.raw() else { return };
            let range = copy_range(dst, mip_level, dst_origin, size);
            let full = is_full_mip(dst, mip_level, dst_origin, size);
            if !full && !lazy_prepare_subresources(rec, dst, range, true) {
                return;
            }
            let Some(blit) = rec.blit("copy_buffer_to_texture") else { return };
            buffer_to_texture(
                blit,
                &src.raw,
                span,
                TextureCopy { texture: dst, aspect, mip: mip_level, origin: dst_origin },
                size,
            );
            if full {
                rec.record_pending_init(dst, range);
            }
            rec.drawable |= dst.drawable;
            rec.use_texture(dst);
            rec.keep([src as _, Arc::clone(dst) as _]);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn copy_texture_to_buffer_direct(
        &self,
        src_tex: &MetalTexture,
        mip_level: u32,
        src_origin: crate::types::Origin3d,
        aspect: crate::types::TextureAspect,
        dst_buf: &MetalBuffer,
        layout: crate::types::TexelCopyBufferLayout,
        size: crate::types::Extent3d,
    ) {
        let src = &src_tex.raw;
        if !src.is_valid() || !dst_buf.store.is_valid() {
            return;
        }
        let span = match check_texel_copy(
            place_direct(src, mip_level, src_origin, aspect),
            Direction::TextureToBuffer,
            metal_buffer_side(dst_buf),
            layout,
            size,
        ) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => return refuse(self.rec(), "copy_texture_to_buffer", "copy", err),
        };
        let Some(dst) = dst_buf.store.gpu_write() else { return };
        self.with_rec(|rec| {
            if !lazy_prepare_subresources(rec, src, copy_range(src, mip_level, src_origin, size), true) {
                return;
            }
            let Some(blit) = rec.blit("copy_texture_to_buffer") else { return };
            texture_to_buffer(
                blit,
                TextureCopy { texture: src, aspect, mip: mip_level, origin: src_origin },
                &dst.raw,
                span,
                size,
            );
            rec.use_texture(src);
            rec.keep([Arc::clone(src) as _, dst as _]);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn copy_texture_to_texture_direct(
        &self,
        src_tex: &MetalTexture,
        src_mip: u32,
        src_origin: crate::types::Origin3d,
        src_aspect: crate::types::TextureAspect,
        dst_tex: &MetalTexture,
        dst_mip: u32,
        dst_origin: crate::types::Origin3d,
        dst_aspect: crate::types::TextureAspect,
        size: crate::types::Extent3d,
    ) {
        let (src, dst) = (&src_tex.raw, &dst_tex.raw);
        let (Some(src_raw), Some(dst_raw)) = (src.raw.as_ref(), dst.raw.as_ref()) else {
            return;
        };
        match check_texture_copy(
            place_direct(src, src_mip, src_origin, src_aspect),
            place_direct(dst, dst_mip, dst_origin, dst_aspect),
            Arc::ptr_eq(src, dst),
            size,
        ) {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => return refuse(self.rec(), "copy_texture_to_texture", "copy", err),
        }
        self.with_rec(|rec| {
            if !lazy_prepare_subresources(rec, src, copy_range(src, src_mip, src_origin, size), true) {
                return;
            }
            let dst_range = copy_range(dst, dst_mip, dst_origin, size);
            let full = is_full_mip(dst, dst_mip, dst_origin, size);
            if !full && !lazy_prepare_subresources(rec, dst, dst_range, true) {
                return;
            }
            let Some(blit) = rec.blit("copy_texture_to_texture") else { return };
            for ((from_slice, from_z), (to_slice, to_z), depth) in
                slice_pairs(src, src_origin, dst, dst_origin, size)
            {
                // SAFETY: `check_texture_copy` bounded the region by both textures.
                unsafe {
                    blit.copy_from_texture_to_texture(
                        src_raw,
                        from_slice,
                        src_mip as usize,
                        origin(src_origin, from_z),
                        extent(size.width, size.height, depth),
                        dst_raw,
                        to_slice,
                        dst_mip as usize,
                        origin(dst_origin, to_z),
                    );
                }
            }
            if full {
                rec.record_pending_init(dst, dst_range);
            }
            rec.drawable |= dst.drawable;
            rec.use_texture(src);
            rec.use_texture(dst);
            rec.keep([Arc::clone(src) as _, Arc::clone(dst) as _]);
        });
    }

    pub(in crate::metal) fn clear_buffer_direct(
        &self,
        buffer: &MetalBuffer,
        offset: crate::types::BufferAddress,
        size: Option<crate::types::BufferAddress>,
    ) {
        if !buffer.store.is_valid() {
            return;
        }
        let shared = self.shared_arc();
        if buffer.shared.device_id() != shared.device_id() {
            shared.report(
                crate::types::ErrorFilter::Validation,
                "CommandEncoder::clear_buffer: buffer belongs to a different device".to_owned(),
            );
            return;
        }
        let len = match check_clear_buffer(metal_buffer_side(buffer), offset, size) {
            Ok(len) => len,
            Err(err) => return refuse(self.rec(), "clear_buffer", "clear", err),
        };
        if len == 0 {
            return;
        }
        let (Ok(offset_usize), Ok(len_usize)) = (usize::try_from(offset), usize::try_from(len))
        else {
            return;
        };
        let Some(raw) = buffer.store.gpu_write() else {
            return;
        };
        if offset_usize
            .checked_add(len_usize)
            .is_none_or(|end| end > raw.raw.length())
        {
            return;
        }
        self.with_rec(|rec| {
            let Some(blit) = rec.blit("clear_buffer") else {
                return;
            };
            // SAFETY: `check_clear_buffer` verified `COPY_DST`, alignment, and bounds; we verified
            // same-device ownership, non-zero `len_usize`, and `offset + len <= raw.raw.length()`.
            unsafe {
                blit.fill_buffer(&raw.raw, NSRange::new(offset_usize, len_usize), 0);
            }
            rec.keep([raw as _]);
        });
    }
}