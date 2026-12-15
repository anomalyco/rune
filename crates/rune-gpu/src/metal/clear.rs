//! Native Apple Metal implementation of `CommandEncoder::clear_texture` and
//! `MTLBlitCommandEncoder::generateMipmapsForTexture:`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr::NonNull;
use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBlitOption, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder,
    MTLLoadAction, MTLOrigin, MTLRegion, MTLRenderPassDescriptor, MTLSize, MTLStoreAction, MTLTexture,
    MTLTextureUsage,
};
use rune_core::sync::Mutex;
use wgpu::custom::DispatchTexture;

use crate::lazy_init::{Event, Subresource, SubresourceRange};
use crate::mipmap::{MipmapError, validate_metal_blit};
use crate::texture_clear::{
    ClearAspect, ClearMode, ClearTarget, buffer_copy_layout, mip_extent, plan_clear_texture,
};

use super::device::{MetalDevice, Shared};
use super::encode::{MetalEncoder, Rec, ZEROS, texture_block_copy_size, zero_page};
use super::resource::{MetalTexture, TextureRaw};

/// Clears the requested `aspect` of one `(mip, layer)` of a `RenderTarget` texture to zero via a
/// clear-only render pass, preserving unmentioned aspects on combined depth-stencil textures.
/// Returns `false` when Metal returned `nil` for the render command encoder.
pub(super) fn clear_subresource_aspect(
    shared: &Shared,
    cb: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &TextureRaw,
    mip: u32,
    layer: u32,
    aspect: ClearAspect,
) -> bool {
    let Some(raw) = &texture.raw else { return true };
    let d = MTLRenderPassDescriptor::new();
    if texture.format.is_depth_stencil_format() {
        if aspect.includes_depth() && texture.format.has_depth_aspect() {
            let depth = d.depthAttachment();
            depth.setTexture(Some(raw));
            depth.setLevel(mip as usize);
            depth.setSlice(layer as usize);
            depth.setLoadAction(MTLLoadAction::Clear);
            depth.setClearDepth(0.0);
            depth.setStoreAction(MTLStoreAction::Store);
        }
        if aspect.includes_stencil() && texture.format.has_stencil_aspect() {
            let stencil = d.stencilAttachment();
            stencil.setTexture(Some(raw));
            stencil.setLevel(mip as usize);
            stencil.setSlice(layer as usize);
            stencil.setLoadAction(MTLLoadAction::Clear);
            stencil.setClearStencil(0);
            stencil.setStoreAction(MTLStoreAction::Store);
        }
    } else {
        // SAFETY: color attachment 0 always exists on a newly created render pass descriptor.
        let color = unsafe { d.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(raw));
        color.setLevel(mip as usize);
        color.setSlice(layer as usize);
        color.setLoadAction(MTLLoadAction::Clear);
        color.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        });
        color.setStoreAction(MTLStoreAction::Store);
    }
    let Some(pass) = shared.clear_encoder(cb, &d) else {
        return false;
    };
    #[cfg(debug_assertions)]
    pass.setLabel(Some(&NSString::from_str("rune metal clear")));
    pass.endEncoding();
    true
}

fn range_covers(outer: SubresourceRange, inner: SubresourceRange) -> bool {
    inner.base_mip >= outer.base_mip
        && inner.base_mip.saturating_add(inner.mips) <= outer.base_mip.saturating_add(outer.mips)
        && inner.base_layer >= outer.base_layer
        && inner.base_layer.saturating_add(inner.layers)
            <= outer.base_layer.saturating_add(outer.layers)
}

impl Rec {
    pub(super) fn record_pending_init(&mut self, tex: &Arc<TextureRaw>, range: SubresourceRange) {
        self.pending_discards
            .retain(|(t, s)| !(Arc::ptr_eq(t, tex) && range.contains(*s)));
        if tex.needs_lazy_view()
            && !self
                .pending_inits
                .iter()
                .any(|(t, r)| Arc::ptr_eq(t, tex) && range_covers(*r, range))
        {
            self.pending_inits.push((tex.clone(), range));
        }
    }

    pub(super) fn has_pending_init(&self, tex: &Arc<TextureRaw>, sub: Subresource) -> bool {
        self.pending_inits
            .iter()
            .any(|(t, r)| Arc::ptr_eq(t, tex) && r.contains(sub))
    }

    pub(super) fn cancel_pending_init(&mut self, tex: &Arc<TextureRaw>, sub: Subresource) {
        let mut i = 0;
        while i < self.pending_inits.len() {
            if Arc::ptr_eq(&self.pending_inits[i].0, tex) && self.pending_inits[i].1.contains(sub) {
                let (t, r) = self.pending_inits.swap_remove(i);
                self.pending_inits
                    .extend(r.without(sub).map(|part| (t.clone(), part)));
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn record_pending_discard(&mut self, tex: &Arc<TextureRaw>, sub: Subresource) {
        self.cancel_pending_init(tex, sub);
        if !self.has_pending_discard(tex, sub) {
            self.pending_discards.push((tex.clone(), sub));
        }
    }

    pub(super) fn has_pending_discard(&self, tex: &Arc<TextureRaw>, sub: Subresource) -> bool {
        self.pending_discards
            .iter()
            .any(|(t, s)| Arc::ptr_eq(t, tex) && *s == sub)
    }

    /// Defers a shared-texture CPU-zero check to `Queue::submit` for every subresource in `range`
    /// not already initialized or discarded earlier in this encoder (same-encoder discards are
    /// cleared in-stream via `flush_pending_discards` or load-action promotion, never pre-submit).
    pub(super) fn record_pending_cpu_zero(
        &mut self,
        tex: &Arc<TextureRaw>,
        range: SubresourceRange,
    ) {
        if range.mips == 0 || range.layers == 0 || !tex.needs_lazy_view() {
            return;
        }
        if !self.pending_inits.iter().any(|(t, _)| Arc::ptr_eq(t, tex))
            && !self.pending_discards.iter().any(|(t, _)| Arc::ptr_eq(t, tex))
        {
            if !self
                .pending_cpu_zeroes
                .iter()
                .any(|(t, r)| Arc::ptr_eq(t, tex) && range_covers(*r, range))
            {
                self.pending_cpu_zeroes.push((tex.clone(), range));
            }
            return;
        }
        let end_layer = range.base_layer.saturating_add(range.layers).min(tex.layers);
        let end_mip = range.base_mip.saturating_add(range.mips).min(tex.mips);
        for layer in range.base_layer..end_layer {
            for mip in range.base_mip..end_mip {
                let sub = Subresource { mip, layer };
                if !self.has_pending_init(tex, sub)
                    && !self.has_pending_discard(tex, sub)
                    && !self
                        .pending_cpu_zeroes
                        .iter()
                        .any(|(t, r)| Arc::ptr_eq(t, tex) && r.contains(sub))
                {
                    self.pending_cpu_zeroes
                        .push((tex.clone(), SubresourceRange::single(mip, layer)));
                }
            }
        }
    }
}

/// Emits ordered in-stream clear-only render passes on `rec`'s current command buffer for every
/// pending shared-texture `StoreOp::Discard` subresource where `keep_deferred(tex, sub)` returns
/// `false`, moving each cleared subresource from `pending_discards` into `pending_inits`.
///
/// Must only be called when no render or compute command encoder is currently active on `rec`
/// (before opening the next render or compute pass, or before a copy/mipmap command). Returns
/// `false` if command-buffer or clear-encoder creation failed and poisoned `rec`.
pub(super) fn flush_pending_discards(
    rec: &mut Rec,
    mut keep_deferred: impl FnMut(&Arc<TextureRaw>, Subresource) -> bool,
) -> bool {
    if rec.pending_discards.is_empty() {
        return true;
    }
    let mut to_clear = Vec::new();
    rec.pending_discards.retain(|(tex, sub)| {
        if keep_deferred(tex, *sub) {
            true
        } else {
            to_clear.push((tex.clone(), *sub));
            false
        }
    });
    if to_clear.is_empty() {
        return true;
    }
    let shared = rec.shared_arc();
    let Some(cb) = rec.pass_buffer() else {
        return false;
    };
    for (tex, sub) in &to_clear {
        let aspect = ClearAspect::for_format_all(tex.format);
        if !clear_subresource_aspect(&shared, cb, tex, sub.mip, sub.layer, aspect) {
            rec.poison("Metal could not create a clear render encoder");
            return false;
        }
    }
    for (tex, sub) in to_clear {
        rec.record_pending_init(&tex, SubresourceRange::single(sub.mip, sub.layer));
        if let Some(uses) = &tex.uses {
            rec.keep.use_texture(uses);
        }
        rec.keep.push(tex);
    }
    true
}

/// Locks `rec`, flushes same-encoder pending shared-texture discards not kept deferred by
/// `keep_deferred`, and dispatches device loss outside the `Rec` lock if encoder creation failed.
pub(super) fn flush_pass_pending_discards(
    rec: &Mutex<Rec>,
    keep_deferred: impl FnMut(&Arc<TextureRaw>, Subresource) -> bool,
) -> bool {
    let (ok, dispatch_lost) = {
        let mut guard = rec.lock();
        let ok = flush_pending_discards(&mut guard, keep_deferred);
        (ok, guard.take_dispatch_lost())
    };
    if let Some(shared) = dispatch_lost {
        shared.dispatch();
    }
    ok
}

/// Zeroes uninitialized subresources in `range` not already covered by `rec.pending_inits`.
///
/// `Shared` textures defer their CPU-zero check to `Queue::submit` via `rec.pending_cpu_zeroes`
/// so an earlier encoder's unsubmitted full write is preserved when submitted first (subresources
/// discarded earlier in the same encoder clear inline via a render pass so the clear runs after
/// the discard). Private GPU clear passes defer `lazy_init` publication via `rec.pending_inits`
/// when `defer_gpu_init` is `true`.
pub(super) fn lazy_prepare_subresources(
    rec: &mut Rec,
    tex: &Arc<TextureRaw>,
    range: SubresourceRange,
    defer_gpu_init: bool,
) -> bool {
    let Some(lazy) = &tex.lazy_init else { return true };
    if tex.is_shared() {
        if !flush_pending_discards(rec, |t, s| !(Arc::ptr_eq(t, tex) && range.contains(s))) {
            return false;
        }
        rec.record_pending_cpu_zero(tex, range);
        rec.record_pending_init(tex, range);
        return true;
    }
    if !lazy.has_uninit() {
        return true;
    }
    let needed: Vec<Subresource> = lazy
        .uninit_in(range)
        .into_iter()
        .filter(|&sub| !rec.has_pending_init(tex, sub))
        .collect();
    if needed.is_empty() {
        return true;
    }
    let shared = rec.shared_arc();
    let Some(cb) = rec.pass_buffer() else { return false };
    let aspect = ClearAspect::for_format_all(tex.format);
    for &sub in &needed {
        if !clear_subresource_aspect(&shared, cb, tex, sub.mip, sub.layer, aspect) {
            rec.poison("Metal could not create a clear render encoder");
            return false;
        }
    }
    for sub in needed {
        let sub_range = SubresourceRange::single(sub.mip, sub.layer);
        if defer_gpu_init {
            rec.record_pending_init(tex, sub_range);
        } else {
            let effects = lazy.step(Event::WriteFull(sub_range));
            debug_assert!(effects.is_empty());
        }
    }
    rec.keep.push(tex.clone());
    true
}

fn mark_range_initialized(
    rec: &mut Rec,
    tex: &Arc<TextureRaw>,
    mips: &Range<u32>,
    layers: &Range<u32>,
) {
    let range = SubresourceRange {
        base_mip: mips.start,
        mips: mips.end.saturating_sub(mips.start),
        base_layer: layers.start,
        layers: layers.end.saturating_sub(layers.start),
    };
    if tex.is_shared() {
        rec.record_pending_init(tex, range);
    } else if let Some(lazy) = &tex.lazy_init
        && lazy.has_uninit()
    {
        let effects = lazy.step(Event::WriteFull(range));
        debug_assert!(
            effects.is_empty(),
            "Event::WriteFull never emits lazy-clear effects"
        );
    }
}

/// Validates and records `CommandEncoder::clear_texture` on `encoder`.
///
/// Reports out-of-bounds mip/layer ranges, mismatched aspects, cross-device textures, and
/// unclearable textures via `ErrorFilter::Validation` without panicking when captured by an
/// error scope or uncaptured-error handler.
pub(super) fn encode_clear_texture(
    encoder: &MetalEncoder,
    target: &DispatchTexture,
    range: &wgpu::ImageSubresourceRange,
) {
    let shared = encoder.shared_arc();
    let Some(metal_tex) = target.as_custom::<MetalTexture>() else {
        shared.report(
            wgpu::ErrorFilter::Validation,
            "CommandEncoder::clear_texture: texture does not belong to Rune's Metal backend"
                .to_owned(),
        );
        return;
    };
    encode_clear_texture_direct(encoder, metal_tex, range);
}

pub(super) fn encode_clear_texture_direct(
    encoder: &MetalEncoder,
    metal_tex: &MetalTexture,
    range: &wgpu::ImageSubresourceRange,
) {
    let shared = encoder.shared_arc();
    let tex = metal_tex.raw.clone();
    let Some(raw) = &tex.raw else { return };
    if let Some(tex_shared) = &metal_tex.shared
        && !Arc::ptr_eq(tex_shared, &shared)
    {
        shared.report(
            wgpu::ErrorFilter::Validation,
            "CommandEncoder::clear_texture: texture belongs to a different Metal device".to_owned(),
        );
        return;
    }

    let clear_target = ClearTarget {
        format: tex.format,
        dimension: tex.dimension,
        size: tex.size,
        mips: tex.mips,
        sample_count: tex.sample_count,
        has_render_target: raw.usage().contains(MTLTextureUsage::RenderTarget),
    };
    let plan = match plan_clear_texture(clear_target, range) {
        Ok(Some(plan)) => plan,
        Ok(None) => return,
        Err(err) => {
            shared.report(wgpu::ErrorFilter::Validation, err.to_string());
            return;
        }
    };

    match plan.mode {
        ClearMode::RenderPass => {
            encoder.with_rec(|rec| {
                let rec_shared = rec.shared_arc();
                let Some(cb) = rec.pass_buffer() else { return };
                for layer in plan.layers.clone() {
                    for mip in plan.mips.clone() {
                        if !clear_subresource_aspect(&rec_shared, cb, &tex, mip, layer, plan.aspect)
                        {
                            rec.poison("Metal could not create a clear render encoder");
                            return;
                        }
                    }
                }
                mark_range_initialized(rec, &tex, &plan.mips, &plan.layers);
                rec.drawable |= tex.drawable;
                if let Some(uses) = &tex.uses {
                    rec.keep.use_texture(uses);
                }
                rec.keep.push(tex.clone());
            });
        }
        ClearMode::BufferCopy {
            block_bytes,
            block_width,
            block_height,
        } => {
            // Acquire the shared zero buffer and verify every mip's row fits before locking `Rec`.
            for mip in plan.mips.clone() {
                let (w, _, _) = mip_extent(tex.size, tex.dimension, mip);
                if buffer_copy_layout(w, block_bytes, block_width, block_height, ZEROS).is_none() {
                    shared.report(
                        wgpu::ErrorFilter::Validation,
                        format!(
                            "CommandEncoder::clear_texture: mip {mip} width {w} ({:?}) exceeds the {ZEROS}-byte zero-fill buffer",
                            tex.format,
                        ),
                    );
                    return;
                }
            }
            let Some(zeros) = shared.zeros() else { return };
            encoder.with_rec(|rec| {
                let Some(blit) = rec.blit("clear_texture") else { return };
                let is_3d = tex.dimension == wgpu::TextureDimension::D3;
                for mip in plan.mips.clone() {
                    let (w, h, depth) = mip_extent(tex.size, tex.dimension, mip);
                    let Some(layout) =
                        buffer_copy_layout(w, block_bytes, block_width, block_height, ZEROS)
                    else {
                        return;
                    };
                    let (w_us, h_us) = (w as usize, h as usize);
                    for layer in plan.layers.clone() {
                        for z in 0..depth {
                            let (slice, z_us) = if is_3d {
                                (0, z as usize)
                            } else {
                                (layer as usize, 0)
                            };
                            for y in (0..h_us).step_by(layout.strip_rows) {
                                let rows = layout.strip_rows.min(h_us - y);
                                // SAFETY: `plan_clear_texture` bounded `mip` and `layer` within
                                // `tex`; `mip_extent` produces virtual mip dimensions; and
                                // `buffer_copy_layout` guarantees each strip reads at most `ZEROS`
                                // bytes from `zeros.0`.
                                unsafe {
                                    blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin_options(
                                        &zeros.0,
                                        0,
                                        layout.bytes_per_row,
                                        0,
                                        MTLSize {
                                            width: w_us,
                                            height: rows,
                                            depth: 1,
                                        },
                                        raw,
                                        slice,
                                        mip as usize,
                                        MTLOrigin { x: 0, y, z: z_us },
                                        MTLBlitOption::None,
                                    );
                                }
                            }
                        }
                    }
                }
                mark_range_initialized(rec, &tex, &plan.mips, &plan.layers);
                rec.drawable |= tex.drawable;
                if let Some(uses) = &tex.uses {
                    rec.keep.use_texture(uses);
                }
                rec.keep.push(tex.clone());
            });
        }
    }
}

/// Checks whether `device`, `encoder`, and `texture` all belong to the same native Metal device
/// (`Ok(true)`), all belong to another backend (`Ok(false)`), or mix backends/devices
/// (`Err(MipmapError::DeviceMismatch)`).
pub(super) fn check_same_native_device(
    device: &wgpu::Device,
    encoder: &wgpu::CommandEncoder,
    texture: &wgpu::Texture,
) -> Result<bool, MipmapError> {
    match (
        device.as_custom::<MetalDevice>(),
        encoder.as_custom::<MetalEncoder>(),
        texture.as_custom::<MetalTexture>(),
    ) {
        (None, None, None) => Ok(false),
        (Some(dev), Some(enc), Some(tex)) => {
            if !Arc::ptr_eq(&dev.shared, &enc.shared_arc()) {
                return Err(MipmapError::DeviceMismatch);
            }
            if let Some(tex_shared) = &tex.shared
                && !Arc::ptr_eq(&dev.shared, tex_shared)
            {
                return Err(MipmapError::DeviceMismatch);
            }
            Ok(true)
        }
        _ => Err(MipmapError::DeviceMismatch),
    }
}

/// Whether `texture` is a valid (allocated) native Metal texture.
pub(super) fn texture_is_valid(texture: &wgpu::Texture) -> bool {
    texture
        .as_custom::<MetalTexture>()
        .is_some_and(|t| t.raw.is_valid())
}

/// Encodes `-[MTLBlitCommandEncoder generateMipmapsForTexture:]` when both `encoder` and
/// `texture` belong to the same native Metal device.
///
/// Materializes any uninitialized mip-0 subresources before running the blit, and marks mips
/// `1..mip_level_count` initialized across all layers afterwards so lazy zero-init never wipes
/// freshly generated mipmaps.
pub(super) fn encode_generate_mipmaps(
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
) -> Result<bool, MipmapError> {
    let (enc, metal_tex) = match (
        encoder.as_custom::<MetalEncoder>(),
        texture.as_custom::<MetalTexture>(),
    ) {
        (None, None) => return Ok(false),
        (Some(enc), Some(tex)) => (enc, tex),
        (Some(_), None) | (None, Some(_)) => return Err(MipmapError::DeviceMismatch),
    };
    let enc_shared = enc.shared_arc();
    if let Some(tex_shared) = &metal_tex.shared
        && !Arc::ptr_eq(tex_shared, &enc_shared)
    {
        return Err(MipmapError::DeviceMismatch);
    }
    let tex = metal_tex.raw.clone();
    let Some(raw) = &tex.raw else {
        return Err(MipmapError::InvalidTexture);
    };
    validate_metal_blit(
        tex.format,
        tex.dimension,
        tex.sample_count,
        enc_shared.device_features,
    )?;
    if tex.mips <= 1 {
        return Ok(true);
    }
    enc.with_rec(|rec| {
        let mip0 = SubresourceRange {
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: tex.layers,
        };
        if !lazy_prepare_subresources(rec, &tex, mip0, false) {
            return;
        }
        let Some(blit) = rec.blit("generate_mipmaps") else { return };
        blit.generateMipmapsForTexture(raw);
        mark_range_initialized(rec, &tex, &(1..tex.mips), &(0..tex.layers));
        rec.drawable |= tex.drawable;
        if let Some(uses) = &tex.uses {
            rec.keep.use_texture(uses);
        }
        rec.keep.push(tex.clone());
    });
    Ok(true)
}

/// Copies rows `0..rows` of mip 0 from idle `MTLStorageMode::Shared` texture `src` into idle
/// `MTLStorageMode::Shared` texture `dst` via `getBytes` + `replaceRegion`, zeroing any grown
/// tail rows `rows..dst.height` without `COPY_SRC` or an `MTLBlitCommandEncoder` (#3806, #6107).
pub(super) fn copy_shared_texture_rows(src: &TextureRaw, dst: &TextureRaw, rows: u32) -> bool {
    let (Some(src_raw), Some(dst_raw)) = (&src.raw, &dst.raw) else { return false };
    let src_mtl = src_raw.pixelFormat();
    let dst_mtl = dst_raw.pixelFormat();
    if !src.is_shared()
        || !dst.is_shared()
        || src.dimension != wgpu::TextureDimension::D2
        || dst.dimension != wgpu::TextureDimension::D2
        || src.sample_count != 1
        || dst.sample_count != 1
        || src.format != dst.format
        || src.mtl_format != dst.mtl_format
        || src_mtl != dst_mtl
        || src_mtl != src.mtl_format
        || super::format::compact_format_of_mtl(src_mtl).is_some()
        || src.format.block_dimensions() != (1, 1)
    {
        return false;
    }
    let (Some(src_block), Some(dst_block)) = (texture_block_copy_size(src), texture_block_copy_size(dst)) else {
        return false;
    };
    if src_block != dst_block {
        return false;
    }
    let block = dst_block;
    let width = src_raw.width().min(dst_raw.width());
    let copy_h = (rows as usize).min(src_raw.height()).min(dst_raw.height());
    let dst_h = dst_raw.height();
    let dst_w = dst_raw.width();
    if width == 0 || copy_h == 0 || width != dst_w {
        return false;
    }
    let Some(row_bytes) = width.checked_mul(block as usize) else {
        return false;
    };
    if row_bytes == 0 || row_bytes > ZEROS {
        return false;
    }
    let src_uninit = src
        .lazy_init
        .as_ref()
        .is_some_and(|l| !l.uninit_in(SubresourceRange::single(0, 0)).is_empty());
    let copy_and_zero_tail = || {
        let zero_ptr = || {
            NonNull::new(zero_page().as_ptr().cast_mut())
                .expect("zero page pointer is non-null")
                .cast::<core::ffi::c_void>()
        };
        let zero_strip = ZEROS / row_bytes;
        debug_assert!(zero_strip >= 1 && zero_strip * row_bytes <= ZEROS);
        if src_uninit {
            let zero_ptr = zero_ptr();
            for y in (0..dst_h).step_by(zero_strip) {
                let h = zero_strip.min(dst_h - y);
                let region = MTLRegion {
                    origin: MTLOrigin { x: 0, y, z: 0 },
                    size: MTLSize { width: dst_w, height: h, depth: 1 },
                };
                // SAFETY: `region` is within mip 0 and `h * row_bytes <= zero_strip * row_bytes <= ZEROS`.
                unsafe {
                    dst_raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                        region, 0, 0, zero_ptr, row_bytes, 0,
                    );
                }
            }
            return;
        }
        let strip_rows = (ZEROS / row_bytes).clamp(1, 64).min(copy_h);
        let mut scratch = vec![0u8; row_bytes * strip_rows];
        let buf_ptr = NonNull::new(scratch.as_mut_ptr())
            .expect("non-empty Vec pointer is non-null")
            .cast::<core::ffi::c_void>();
        for y in (0..copy_h).step_by(strip_rows) {
            let h = strip_rows.min(copy_h - y);
            let region = MTLRegion {
                origin: MTLOrigin { x: 0, y, z: 0 },
                size: MTLSize { width, height: h, depth: 1 },
            };
            // SAFETY: both `src_raw` and `dst_raw` are idle `Shared` 2D textures matching
            // `row_bytes * h <= scratch.len()`, and `region` is bounded by both extents.
            unsafe {
                src_raw.getBytes_bytesPerRow_bytesPerImage_fromRegion_mipmapLevel_slice(
                    buf_ptr, row_bytes, 0, region, 0, 0,
                );
                dst_raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                    region, 0, 0, buf_ptr, row_bytes, 0,
                );
            }
        }
        if copy_h < dst_h {
            let zero_ptr = zero_ptr();
            for y in (copy_h..dst_h).step_by(zero_strip) {
                let h = zero_strip.min(dst_h - y);
                let region = MTLRegion {
                    origin: MTLOrigin { x: 0, y, z: 0 },
                    size: MTLSize { width: dst_w, height: h, depth: 1 },
                };
                // SAFETY: `region` is within mip 0 tail rows and `h * row_bytes <= zero_strip * row_bytes <= ZEROS`.
                unsafe {
                    dst_raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                        region, 0, 0, zero_ptr, row_bytes, 0,
                    );
                }
            }
        }
    };
    if let Some(lazy) = &dst.lazy_init && lazy.has_uninit() {
        lazy.step_with(Event::WriteFull(SubresourceRange::single(0, 0)), |_| {
            copy_and_zero_tail();
        });
    } else {
        copy_and_zero_tail();
    }
    true
}

/// Copies a sub-rectangle `[x..x+width, y..y+height)` on mip 0 from a GPU-read-only `Shared`
/// texture `src` into an idle `Shared` texture `dst` in unified RAM with zero GPU waits and
/// zero blit encoders.
pub(super) fn copy_shared_texture_rect(
    src: &TextureRaw,
    dst: &TextureRaw,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> bool {
    let (Some(src_raw), Some(dst_raw)) = (&src.raw, &dst.raw) else { return false };
    if width == 0 || height == 0 { return true; }
    if !src.is_shared()
        || !dst.is_shared()
        || src.dimension != wgpu::TextureDimension::D2
        || dst.dimension != wgpu::TextureDimension::D2
        || src.sample_count != 1
        || dst.sample_count != 1
        || src.format != dst.format
        || src.format.is_compressed()
        || src.usage.intersects(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::STORAGE_BINDING)
    {
        return false;
    }
    if dst.lazy_init.as_ref().is_some_and(|l| l.has_uninit()) {
        return false;
    }
    let Some(block) = texture_block_copy_size(dst) else { return false };
    let (ux, uy, uw, uh) = (x as usize, y as usize, width as usize, height as usize);
    if ux.checked_add(uw).is_none_or(|e| e > src_raw.width().min(dst_raw.width()))
        || uy.checked_add(uh).is_none_or(|e| e > src_raw.height().min(dst_raw.height()))
    {
        return false;
    }
    let Some(row_bytes) = uw.checked_mul(block as usize) else { return false };
    if row_bytes == 0 || row_bytes > ZEROS { return false; }
    let strip_rows = (ZEROS / row_bytes).clamp(1, 64).min(uh);
    let mut scratch = vec![0u8; row_bytes * strip_rows];
    let buf_ptr = NonNull::new(scratch.as_mut_ptr())
        .expect("non-empty Vec pointer is non-null")
        .cast::<core::ffi::c_void>();
    for dy in (0..uh).step_by(strip_rows) {
        let h = strip_rows.min(uh - dy);
        let region = MTLRegion {
            origin: MTLOrigin { x: ux, y: uy + dy, z: 0 },
            size: MTLSize { width: uw, height: h, depth: 1 },
        };
        // SAFETY: `src_raw` is GPU-read-only Shared memory, `dst_raw` is idle Shared memory,
        // `region` is in bounds of both mip-0 extents, and `h * row_bytes <= scratch.len()`.
        unsafe {
            src_raw.getBytes_bytesPerRow_bytesPerImage_fromRegion_mipmapLevel_slice(
                buf_ptr, row_bytes, 0, region, 0, 0,
            );
            dst_raw.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                region, 0, 0, buf_ptr, row_bytes, 0,
            );
        }
    }
    true
}
