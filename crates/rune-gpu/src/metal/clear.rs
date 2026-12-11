//! Native Apple Metal implementation of `CommandEncoder::clear_texture` and
//! `MTLBlitCommandEncoder::generateMipmapsForTexture:`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBlitOption, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder,
    MTLLoadAction, MTLOrigin, MTLRenderPassDescriptor, MTLSize, MTLStoreAction, MTLTexture,
    MTLTextureUsage,
};
use wgpu::custom::DispatchTexture;

use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};
use crate::mipmap::{MipmapError, validate_metal_blit};
use crate::texture_clear::{
    ClearAspect, ClearMode, ClearTarget, buffer_copy_layout, mip_extent, plan_clear_texture,
};

use super::device::{MetalDevice, Shared};
use super::encode::{MetalEncoder, Rec, ZEROS, zero_shared_subresource};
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

/// Zeroes uninitialized subresources in `range` not already covered by `rec.pending_inits`.
///
/// Idle or non-`RENDER_ATTACHMENT` `Shared` textures zero on the CPU while holding `lazy_init`'s
/// leaf lock before publishing the initialized state. GPU clear passes defer `lazy_init`
/// publication via `rec.pending_inits` when `defer_gpu_init` is `true`, so dropping an unsubmitted
/// command buffer leaves those subresources uninitialized.
pub(super) fn lazy_prepare_subresources(
    rec: &mut Rec,
    tex: &Arc<TextureRaw>,
    range: SubresourceRange,
    defer_gpu_init: bool,
) -> bool {
    let Some(lazy) = &tex.lazy_init else { return true };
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
    if tex.is_shared()
        && (tex.wait_idle(&shared) || !tex.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT))
    {
        for sub in needed {
            lazy.step_with(Event::Read(SubresourceRange::single(sub.mip, sub.layer)), |effects| {
                for effect in effects {
                    if let Effect::ClearSubresource(s) = effect {
                        zero_shared_subresource(&shared, tex, s);
                    }
                }
            });
        }
        return true;
    }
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

fn mark_initialized(tex: &TextureRaw, mips: &Range<u32>, layers: &Range<u32>) {
    if let Some(lazy) = &tex.lazy_init
        && lazy.has_uninit()
    {
        let effects = lazy.step(Event::WriteFull(SubresourceRange {
            base_mip: mips.start,
            mips: mips.end.saturating_sub(mips.start),
            base_layer: layers.start,
            layers: layers.end.saturating_sub(layers.start),
        }));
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
                mark_initialized(&tex, &plan.mips, &plan.layers);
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
                mark_initialized(&tex, &plan.mips, &plan.layers);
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
        mark_initialized(&tex, &(1..tex.mips), &(0..tex.layers));
        rec.drawable |= tex.drawable;
        if let Some(uses) = &tex.uses {
            rec.keep.use_texture(uses);
        }
        rec.keep.push(tex.clone());
    });
    Ok(true)
}
