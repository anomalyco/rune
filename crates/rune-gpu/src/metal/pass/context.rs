//! Render-pass attachment compatibility signature and inline buffer/bytes binding helpers.

#![allow(unsafe_code)]

use std::num::NonZeroU32;
use std::sync::Arc;

use rune_objc::Retained;
use rune_objc::metal::{
    MTLBuffer, MTLComputeCommandEncoder, MTLCullMode, MTLDepthClipMode, MTLRenderCommandEncoder,
    MTLRenderStages, MTLResourceUsage, MTLTriangleFillMode, MTLWinding,
};
use rune_core::sync::Mutex;

use crate::types::{ErrorFilter, TextureFormat};
use super::super::MAX_IMMEDIATE_SIZE;
use super::super::binding::{BoundGroup, PassDeviceInfo, SmallU32, StoreCache};
use super::super::encode::Rec;
use super::super::layout::Counts;
use super::super::resource::BufferRaw;
use super::super::shader::ResourceBinding;
use super::super::submit::Keep;
use super::super::Obj;

pub(in crate::metal) const MAX_COLOR_ATTACHMENTS: usize = crate::pass_check::MAX_COLOR_ATTACHMENTS;
const _: () = assert!(MAX_COLOR_ATTACHMENTS == super::super::pipeline_check::MAX_COLOR_ATTACHMENTS);

/// Stack-allocated attachment compatibility signature shared by render passes and pipelines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::metal) struct PassContext {
    colors: [Option<TextureFormat>; MAX_COLOR_ATTACHMENTS],
    color_len: u8,
    pub(in crate::metal) depth_stencil: Option<TextureFormat>,
    pub(in crate::metal) sample_count: u32,
    pub(in crate::metal) multiview: Option<NonZeroU32>,
    pub(in crate::metal) depth_read_only: bool,
    pub(in crate::metal) stencil_read_only: bool,
}

impl Default for PassContext {
    fn default() -> Self {
        Self::new(&[], None, 1, None, false, false)
    }
}

impl PassContext {
    pub(in crate::metal) fn new(
        color_formats: &[Option<TextureFormat>],
        depth_stencil: Option<TextureFormat>,
        sample_count: u32,
        multiview: Option<NonZeroU32>,
        depth_read_only: bool,
        stencil_read_only: bool,
    ) -> Self {
        let mut colors = [None; MAX_COLOR_ATTACHMENTS];
        let count = color_formats.len().min(MAX_COLOR_ATTACHMENTS);
        colors[..count].copy_from_slice(&color_formats[..count]);
        Self {
            colors,
            color_len: count as u8,
            depth_stencil,
            sample_count,
            multiview,
            depth_read_only,
            stencil_read_only,
        }
    }

    pub(in crate::metal) fn color_formats(&self) -> &[Option<TextureFormat>] {
        &self.colors[..usize::from(self.color_len)]
    }

    #[inline]
    pub(in crate::metal) fn as_signature(&self) -> crate::pass_check::PassSignature {
        crate::pass_check::PassSignature {
            colors: self.colors,
            depth_stencil: self.depth_stencil,
            sample_count: self.sample_count,
            multiview: self.multiview,
            depth_read_only: self.depth_read_only,
            stencil_read_only: self.stencil_read_only,
        }
    }
}

/// Hardware rasterizer state currently programmed on `MTLRenderCommandEncoder`.
///
/// Initialized to Metal's documented per-encoder defaults (`MTLCullMode::None`,
/// `MTLWinding::Clockwise`, `MTLTriangleFillMode::Fill`, `MTLDepthClipMode::Clip`) and
/// preserved across `self.pipeline = None` (bundle boundaries or broken pipelines) because Metal
/// keeps encoder rasterizer state until explicitly overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RasterState {
    pub(super) cull: MTLCullMode,
    pub(super) winding: MTLWinding,
    pub(super) fill: MTLTriangleFillMode,
    pub(super) depth_clip: MTLDepthClipMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RasterDiff {
    pub(super) cull: Option<MTLCullMode>,
    pub(super) winding: Option<MTLWinding>,
    pub(super) fill: Option<MTLTriangleFillMode>,
    pub(super) depth_clip: Option<MTLDepthClipMode>,
}

impl Default for RasterState {
    fn default() -> Self {
        Self {
            cull: MTLCullMode::None,
            winding: MTLWinding::Clockwise,
            fill: MTLTriangleFillMode::Fill,
            depth_clip: MTLDepthClipMode::Clip,
        }
    }
}

impl RasterState {
    #[inline]
    pub(super) fn transition(&mut self, next: Self) -> RasterDiff {
        let diff = RasterDiff {
            cull: (next.cull != self.cull).then_some(next.cull),
            winding: (next.winding != self.winding).then_some(next.winding),
            fill: (next.fill != self.fill).then_some(next.fill),
            depth_clip: (next.depth_clip != self.depth_clip).then_some(next.depth_clip),
        };
        *self = next;
        diff
    }
}

/// Cached dynamic render-encoder state (`None` until explicitly programmed on this encoder).
///
/// Floating-point inputs are compared via [`f32::to_bits`] on the exact `f32` values forwarded to
/// Metal so `-0.0` remains distinct from `+0.0` and equal casts deduplicate.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DynamicState {
    viewport: Option<[u32; 6]>,
    scissor: Option<[u32; 4]>,
    blend_color: Option<[u32; 4]>,
    stencil_ref: Option<u32>,
}

impl DynamicState {
    #[inline]
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub(super) fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) -> bool {
        let next = [x.to_bits(), y.to_bits(), width.to_bits(), height.to_bits(), min_depth.to_bits(), max_depth.to_bits()];
        if self.viewport == Some(next) { return false }
        self.viewport = Some(next);
        true
    }

    #[inline]
    pub(super) fn set_scissor(&mut self, x: u32, y: u32, width: u32, height: u32) -> bool {
        let next = [x, y, width, height];
        if self.scissor == Some(next) { return false }
        self.scissor = Some(next);
        true
    }

    #[inline]
    pub(super) fn set_blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) -> bool {
        let next = [r.to_bits(), g.to_bits(), b.to_bits(), a.to_bits()];
        if self.blend_color == Some(next) { return false }
        self.blend_color = Some(next);
        true
    }

    #[inline]
    pub(super) fn set_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil_ref == Some(reference) { return false }
        self.stencil_ref = Some(reference);
        true
    }
}

/// First Metal vertex buffer slot reserved for WebGPU vertex buffers (matching `metal/pass.rs`).
const VERTEX_BUFFER_BASE: usize = 30;

#[inline]
fn note_vertex_slot_clobber(at: usize, vertex_clobbered: &mut u8) {
    if let Some(rel) = VERTEX_BUFFER_BASE.checked_sub(at)
        && rel < 8
    {
        *vertex_clobbered |= 1u8 << rel;
    }
}

pub(in crate::metal) fn set_render_buffer(
    enc: &Obj<MTLRenderCommandEncoder>,
    stage: usize,
    buf: &MTLBuffer,
    offset: usize,
    at: usize,
    vertex_clobbered: &mut u8,
) {
    // SAFETY: `at` matches the pipeline layout slot and callers retain `buf` in `keep`.
    unsafe {
        if stage == 0 {
            enc.set_vertex_buffer(Some(buf), offset, at);
            note_vertex_slot_clobber(at, vertex_clobbered);
        } else {
            enc.set_fragment_buffer(Some(buf), offset, at);
        }
    }
}

pub(in crate::metal) fn set_render_bytes(
    enc: &Obj<MTLRenderCommandEncoder>,
    stage: usize,
    data: &[u8],
    at: usize,
    vertex_clobbered: &mut u8,
) {
    let ptr = data.as_ptr().cast();
    // SAFETY: Metal copies `data.len()` bytes before returning (`data.len() <= 4096`).
    unsafe {
        if stage == 0 {
            enc.set_vertex_bytes(ptr, data.len(), at);
            note_vertex_slot_clobber(at, vertex_clobbered);
        } else {
            enc.set_fragment_bytes(ptr, data.len(), at);
        }
    }
}

pub(in crate::metal) fn set_compute_bytes(
    enc: &Obj<MTLComputeCommandEncoder>,
    data: &[u8],
    at: usize,
) {
    // SAFETY: Metal copies `data.len()` bytes before returning (`data.len() <= 4096`).
    unsafe { enc.set_bytes(data.as_ptr().cast(), data.len(), at) };
}

enum SizesPayload<'a> {
    Inline(&'a [u32]),
    Buffer(&'a MTLBuffer),
}

fn upload_sizes(
    rec: &Mutex<Rec>,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
    bind: impl FnOnce(SizesPayload<'_>, usize),
) -> bool {
    scratch.clear();
    for &(binding, array_index) in sized {
        let size = groups
            .get(binding.group as usize)
            .and_then(|s| s.group.as_ref())
            .and_then(|g| {
                g.sizes
                    .iter()
                    .find(|&&(at, idx, _)| at == binding.binding && idx == array_index)
            })
            .map_or(0, |&(_, _, size)| size);
        scratch.push(size);
    }
    let data = scratch.as_slice();
    let (byte_len, at) = (std::mem::size_of_val(data), usize::from(slot));
    if byte_len <= MAX_IMMEDIATE_SIZE as usize {
        bind(SizesPayload::Inline(data), at);
        return true;
    }
    let shared = rec.lock().shared_arc();
    let Some(raw) =
        BufferRaw::with_bytes(&shared, bytemuck::cast_slice(data), Some("rune metal sizes"))
    else {
        shared.report(
            ErrorFilter::OutOfMemory,
            format!("Metal could not allocate {byte_len}-byte storage sizes buffer"),
        );
        return false;
    };
    let raw = Arc::new(raw);
    bind(SizesPayload::Buffer(&raw.raw), at);
    keep.push(raw as Arc<dyn std::any::Any + Send + Sync>);
    true
}

#[allow(clippy::too_many_arguments)]
pub(in crate::metal) fn upload_render_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<MTLRenderCommandEncoder>,
    stage: usize,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
    vertex_clobbered: &mut u8,
) -> bool {
    upload_sizes(rec, slot, groups, sized, scratch, keep, |payload, at| match payload {
        SizesPayload::Inline(data) => {
            set_render_bytes(enc, stage, bytemuck::cast_slice(data), at, vertex_clobbered)
        }
        SizesPayload::Buffer(buf) => {
            set_render_buffer(enc, stage, buf, 0, at, vertex_clobbered)
        }
    })
}

pub(in crate::metal) fn upload_compute_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<MTLComputeCommandEncoder>,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
) -> bool {
    upload_sizes(rec, slot, groups, sized, scratch, keep, |payload, at| match payload {
        SizesPayload::Inline(data) => set_compute_bytes(enc, bytemuck::cast_slice(data), at),
        SizesPayload::Buffer(buf) => {
            // SAFETY: `at` matches the compiled sizes buffer slot and `buf` stays alive in `keep`.
            unsafe { enc.set_buffer(Some(buf), 0, at) };
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_bind_group(
    rec: &Mutex<Rec>,
    device: PassDeviceInfo,
    raw: &Obj<MTLRenderCommandEncoder>,
    bound: &mut BoundGroup,
    store_cache: &mut StoreCache,
    bases: &[Counts; 3],
    keep: &mut Keep,
    state: &mut super::PassBindState,
) -> bool {
    if !bound.ensure_buffers(0..2, store_cache) { return false }
    let Some(group) = bound.group.as_deref() else { return false };
    let offsets = bound.offsets.as_slice();
    if offsets.len() != group.dynamic_count || !group.dynamic_bindings.is_empty() {
        if let Err(msg) = crate::bind_check::validate_dynamic_offsets(
            "render pass",
            group.dynamic_count,
            group.dynamic_bindings.as_slice(),
            offsets,
            device.min_uniform_align,
            device.min_storage_align,
        ) {
            rec.lock().shared_arc().report(crate::types::ErrorFilter::Validation, msg);
            return false;
        }
    }
    let mut buffers = bound.resolved_buffers().iter();
    for (s, binds) in group.stages[..2].iter().enumerate() {
        let base = bases[s];
        let stage_slots = &mut state.slots[s];
        for b in &binds.buffers {
            let Some(buffer) = buffers.next() else { return false };
            let dyn_off = match b.dynamic {
                Some(i) => match offsets.get(i) { Some(&v) => u64::from(v), None => return false },
                None => 0,
            };
            let Some(offset) = crate::bind_check::checked_buffer_bind_offset(
                b.offset,
                dyn_off,
                b.bound_size,
                buffer.size,
            ) else {
                rec.lock().shared_arc().report(
                    crate::types::ErrorFilter::Validation,
                    format!(
                        "render pass: buffer binding offset {} + dynamic offset {dyn_off} + size {} exceeds buffer length {}",
                        b.offset, b.bound_size, buffer.size,
                    ),
                );
                return false;
            };
            let Some(at) = crate::bind_check::checked_buffer_slot(base.buffers, b.slot) else {
                rec.lock().shared_arc().report(
                    crate::types::ErrorFilter::Validation,
                    format!(
                        "render pass: buffer slot {} + {} exceeds Metal limit ({})",
                        base.buffers, b.slot, crate::bind_check::MAX_STAGE_BUFFERS,
                    ),
                );
                return false;
            };
            let addr = Retained::as_ptr(&buffer.raw).cast::<()>().addr();
            if stage_slots.bind_buffer(at, addr, offset) {
                set_render_buffer(raw, s, &buffer.raw, offset, at, &mut state.vertex_clobbered);
                #[cfg(test)]
                super::note_slot_bind();
                keep.retain(buffer);
            }
        }
        // SAFETY: every `at` was checked against Metal's per-stage hardware table limits, and the
        // resources stay alive in the pass's keep list.
        unsafe {
            for (slot, texture) in &binds.textures {
                let Some(at) = crate::bind_check::checked_texture_slot(base.textures, *slot) else {
                    rec.lock().shared_arc().report(
                        crate::types::ErrorFilter::Validation,
                        format!(
                            "render pass: texture slot {} + {slot} exceeds Metal limit ({})",
                            base.textures, crate::bind_check::MAX_STAGE_TEXTURES,
                        ),
                    );
                    return false;
                };
                let addr = Retained::as_ptr(texture).cast::<()>().addr();
                if stage_slots.bind_texture(at, addr) {
                    if s == 0 {
                        raw.set_vertex_texture(Some(texture), at);
                    } else {
                        raw.set_fragment_texture(Some(texture), at);
                    }
                    #[cfg(test)]
                    super::note_slot_bind();
                }
            }
            if !binds.used_textures.is_empty() {
                let stages = if s == 0 { MTLRenderStages::Vertex } else { MTLRenderStages::Fragment };
                for texture in &binds.used_textures {
                    raw.use_texture_resource(texture, MTLResourceUsage::Read, stages);
                }
            }
            for (slot, sampler) in &binds.samplers {
                let Some(at) = crate::bind_check::checked_sampler_slot(base.samplers, *slot) else {
                    rec.lock().shared_arc().report(
                        crate::types::ErrorFilter::Validation,
                        format!(
                            "render pass: sampler slot {} + {slot} exceeds Metal limit ({})",
                            base.samplers, crate::bind_check::MAX_STAGE_SAMPLERS,
                        ),
                    );
                    return false;
                };
                let addr = Retained::as_ptr(sampler).cast::<()>().addr();
                if stage_slots.bind_sampler(at, addr) {
                    if s == 0 {
                        raw.set_vertex_sampler_state(Some(sampler), at);
                    } else {
                        raw.set_fragment_sampler_state(Some(sampler), at);
                    }
                    #[cfg(test)]
                    super::note_slot_bind();
                }
            }
        }
    }
    true
}
