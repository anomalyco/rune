//! Render passes. Bind groups are applied at the next draw, against the pipeline bound then, so
//! groups set before their pipeline land at the right slots; a pipeline with another layout
//! rebinds every group. The sizes buffer and immediates travel as inline bytes.

#![allow(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLClearColor, MTLCommandEncoder, MTLDepthClipMode, MTLIndexType, MTLLoadAction,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLScissorRect, MTLStoreAction, MTLViewport,
};
use parking_lot::Mutex;
use wgpu::custom::*;

use crate::bundle_check::{MAX_COLOR_ATTACHMENTS, PassContext};
use crate::indirect::IndirectDrawKind;
use crate::lazy_init::{Effect, Event, LoadKind, StoreKind, Subresource, SubresourceRange};
use crate::query_check::OcclusionTracker;
use super::binding::recycle_pass_keep;
use super::bundle::{DrawCheck, check_draw_state, check_indirect_draw};
use super::compute::{PassBindings, open_pass_encoder};
use super::encode::Rec;
use super::layout::{Counts, GroupRaw};
use super::pipeline::{PipelineRaw, RenderPipeline, vertex_slot};
use super::query;
use super::resource::{BufferRaw, MetalBuffer, MetalView, ViewRaw};
use super::store::Store;
use super::submit::Keep;
use super::{Obj, Shared, send_sync};

#[cfg(test)]
#[path = "pass_tests.rs"]
mod pass_tests;

#[cfg(test)]
thread_local! {
    static VERTEX_BIND_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_vertex_bind() {
    VERTEX_BIND_CALLS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
use super::binding::{INLINE_U32, SmallU32};
pub(super) use super::binding::GROUPS;

/// WebGPU `max_vertex_buffers` (matches `wgpu::Limits::default()`), stored inline to avoid
/// per-pass heap allocation and support O(1) slot deduplication.
pub(super) const VERTEX_SLOTS: usize = 8;

/// The index buffer a pass draws from: its store, the storage bound then, the offset into it,
/// the index kind and an index's size in bytes.
type IndexBinding = (Arc<Store>, Arc<BufferRaw>, u64, MTLIndexType, u64);

#[derive(Debug)]
struct VertexSlot {
    store: Arc<Store>,
    /// The exact `MTLBuffer` wrapper currently bound on the encoder at `vertex_slot(slot)`.
    raw: Arc<BufferRaw>,
    offset: u64,
}

#[derive(Debug)]
pub(crate) struct MetalPass {
    rec: Arc<Mutex<Rec>>,
    /// `None` when any attachment/query set was invalid or Metal returned `nil` for the encoder.
    raw: Option<Obj<dyn MTLRenderCommandEncoder>>,
    context: PassContext,
    keep: Keep,
    pipeline: Option<Arc<PipelineRaw>>,
    pipeline_invalid: bool,
    bindings: PassBindings,
    index: Option<IndexBinding>,
    index_invalid: bool,
    vertex: [Option<VertexSlot>; VERTEX_SLOTS],
    /// Bit `i` is set while `vertex[i]` holds a bound buffer.
    vertex_mask: u8,
    /// Bit `i` is set while `vertex[i]` is bound to a failed buffer allocation.
    vertex_invalid: u8,
    /// Bit `i` is set if a bind-group vertex buffer or inline vertex bytes wrote to `vertex_slot(i)`,
    /// forcing the next `set_vertex_buffer` / `rebind` to re-emit the Metal call.
    vertex_clobbered: u8,
    /// Per-pass occlusion query tracker, allocated only when `occlusion_query_set` is set.
    occlusion: Option<Box<OcclusionTracker>>,
}
send_sync!(MetalPass);

fn view(view: &wgpu::TextureView) -> &MetalView { view.as_custom::<MetalView>().expect("a Metal texture view") }

fn load_action<V>(op: wgpu::LoadOp<V>, on_clear: impl FnOnce(V)) -> MTLLoadAction {
    match op {
        wgpu::LoadOp::Clear(v) => { on_clear(v); MTLLoadAction::Clear }
        wgpu::LoadOp::Load => MTLLoadAction::Load,
        wgpu::LoadOp::DontCare(_) => MTLLoadAction::DontCare,
    }
}

fn store_action(op: wgpu::StoreOp, resolve: bool) -> MTLStoreAction {
    match (op, resolve) {
        (wgpu::StoreOp::Store, true) => MTLStoreAction::StoreAndMultisampleResolve,
        (wgpu::StoreOp::Discard, true) => MTLStoreAction::MultisampleResolve,
        (wgpu::StoreOp::Store, false) => MTLStoreAction::Store,
        (wgpu::StoreOp::Discard, false) => MTLStoreAction::DontCare,
    }
}

fn retain_view(keep: &mut Keep, target: Arc<ViewRaw>) {
    if let Some(uses) = &target.uses { keep.use_texture(uses); }
    keep.push(target);
}

fn resolve_lazy_load_op<V>(
    target: &ViewRaw,
    mut load_op: wgpu::LoadOp<V>,
    store_op: wgpu::StoreOp,
    zero: V,
) -> wgpu::LoadOp<V> {
    if let Some(tex) = &target.texture && let Some(lazy) = &tex.lazy_init {
        let sub = Subresource { mip: target.range.base_mip, layer: target.range.base_layer };
        if lazy.has_uninit() {
            let load = match load_op {
                wgpu::LoadOp::Clear(_) => LoadKind::Clear,
                wgpu::LoadOp::Load => LoadKind::Load,
                wgpu::LoadOp::DontCare(_) => LoadKind::DontCare,
            };
            let store = match store_op {
                wgpu::StoreOp::Store => StoreKind::Store,
                wgpu::StoreOp::Discard => StoreKind::Discard,
            };
            let mut promote = false;
            for effect in lazy.step(Event::Attach { sub, load, store }) {
                if let Effect::PromoteLoadToClear = effect {
                    promote = true;
                }
            }
            if promote {
                load_op = wgpu::LoadOp::Clear(zero);
            }
        }
        if store_op == wgpu::StoreOp::Discard && tex.is_shared() {
            lazy.mark_discarded(sub);
        }
    }
    load_op
}

#[inline]
pub(super) fn note_vertex_slot_clobber(metal_slot: usize, vertex_clobbered: &mut u8) {
    let first_vertex = vertex_slot(VERTEX_SLOTS as u32 - 1);
    if metal_slot >= first_vertex && metal_slot < 31 {
        *vertex_clobbered |= 1u8 << (30 - metal_slot);
    }
}

impl MetalPass {
    fn invalid(rec: Arc<Mutex<Rec>>) -> Self {
        Self::new(rec, None, PassContext::default(), Keep::default(), None)
    }

    fn new(
        rec: Arc<Mutex<Rec>>,
        raw: Option<Obj<dyn MTLRenderCommandEncoder>>,
        context: PassContext,
        keep: Keep,
        occlusion: Option<Box<OcclusionTracker>>,
    ) -> Self {
        MetalPass {
            rec, raw, context, keep, pipeline: None, pipeline_invalid: false, bindings: PassBindings::new(),
            index: None, index_invalid: false, vertex: Default::default(), vertex_mask: 0, vertex_invalid: 0,
            vertex_clobbered: 0, occlusion,
        }
    }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.rec.lock().shared_arc() }
    pub(super) fn is_open(&self) -> bool { self.raw.is_some() }
    pub(super) fn pass_context(&self) -> &PassContext { &self.context }

    fn reset_depth_stencil(&mut self, enc: &Obj<dyn MTLRenderCommandEncoder>) -> bool {
        let shared = self.rec.lock().shared_arc();
        let Some(ds) = shared.default_depth_stencil() else { self.invalidate(); return false };
        enc.setDepthStencilState(Some(ds));
        enc.setDepthBias_slopeScale_clamp(0.0, 0.0, 0.0);
        true
    }

    fn reset_pipeline_hw(&mut self, enc: &Obj<dyn MTLRenderCommandEncoder>, prev: &PipelineRaw) {
        if prev.depth_stencil.is_some() && !self.reset_depth_stencil(enc) { return }
        if prev.depth_clip != MTLDepthClipMode::Clip { enc.setDepthClipMode(MTLDepthClipMode::Clip); }
    }

    /// Clears pipeline, bind-group, vertex, index, and immediate state before/after a bundle.
    /// Dynamic encoder state (viewport, scissor, blend constant, stencil ref) is preserved.
    pub(super) fn reset_bundle_state(&mut self) {
        if let (Some(enc), Some(prev)) = (self.raw.clone(), self.pipeline.take()) {
            self.reset_pipeline_hw(&enc, &prev);
        }
        self.pipeline_invalid = false;
        self.bindings.reset();
        self.index = None;
        self.index_invalid = false;
        self.vertex = Default::default();
        self.vertex_mask = 0;
        self.vertex_invalid = 0;
        self.vertex_clobbered = u8::MAX;
    }

    fn invalidate(&mut self) {
        if let Some(raw) = self.raw.take() {
            let _active = query::disable_active_occlusion(&raw, self.occlusion.as_deref_mut());
            raw.endEncoding();
        }
        self.pipeline = None;
    }

    pub(super) fn begin(rec: Arc<Mutex<Rec>>, desc: &wgpu::RenderPassDescriptor<'_>) -> Self {
        let shared = rec.lock().shared_arc();
        let max_color_attachments = shared.max_color_attachments;
        if desc.color_attachments.len() > max_color_attachments {
            super::unsupported_call!(shared, "more than {max_color_attachments} color attachments");
            return Self::invalid(rec);
        }
        let valid_colors = desc.color_attachments.iter().flatten().all(|a| {
            view(a.view).raw.raw.is_some() && a.resolve_target.is_none_or(|r| view(r).raw.raw.is_some())
        });
        let valid_ds = desc.depth_stencil_attachment.as_ref().is_none_or(|ds| view(ds.view).raw.raw.is_some());
        if !(valid_colors && valid_ds) { return Self::invalid(rec) }
        let d = MTLRenderPassDescriptor::new();
        let mut keep = shared.keep_list();
        let mut drawable = false;
        if !query::attach_render_timestamps(&shared, &d, &mut keep, desc.timestamp_writes.as_ref()) {
            shared.recycle(keep);
            return Self::invalid(rec);
        }
        let Ok(occlusion) = query::attach_render_occlusion(&shared, &d, &mut keep, desc.occlusion_query_set) else {
            shared.recycle(keep);
            return Self::invalid(rec);
        };
        let mut color_formats = [None; MAX_COLOR_ATTACHMENTS];
        let mut sample_count = None;
        for (i, attachment) in desc.color_attachments.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            let target = view(attachment.view).raw.clone();
            if i < MAX_COLOR_ATTACHMENTS { color_formats[i] = Some(target.format); }
            sample_count.get_or_insert(target.sample_count.max(1));
            let resolve = attachment.resolve_target.map(|r| view(r).raw.clone());
            // SAFETY: `i < desc.color_attachments.len() <= shared.max_color_attachments <= 8`, checked above.
            let color = unsafe { d.colorAttachments().objectAtIndexedSubscript(i) };
            color.setTexture(target.raw.as_deref());
            if let Some(slice) = attachment.depth_slice { color.setDepthPlane(slice as usize); }
            if let Some(resolve) = &resolve { color.setResolveTexture(resolve.raw.as_deref()); }
            let load_op = resolve_lazy_load_op(&target, attachment.ops.load, attachment.ops.store, wgpu::Color::TRANSPARENT);
            color.setLoadAction(load_action(load_op, |c| color.setClearColor(MTLClearColor { red: c.r, green: c.g, blue: c.b, alpha: c.a })));
            color.setStoreAction(store_action(attachment.ops.store, resolve.is_some()));
            drawable |= target.drawable;
            retain_view(&mut keep, target);
            if let Some(resolve) = resolve {
                if let Some(tex) = &resolve.texture && let Some(lazy) = &tex.lazy_init && lazy.has_uninit() {
                    let _ = lazy.step(Event::WriteFull(SubresourceRange {
                        base_mip: resolve.range.base_mip, mips: 1, base_layer: resolve.range.base_layer, layers: 1,
                    }));
                }
                drawable |= resolve.drawable;
                retain_view(&mut keep, resolve);
            }
        }
        let mut ds_format = None;
        let (mut depth_read_only, mut stencil_read_only) = (false, false);
        if let Some(ds) = &desc.depth_stencil_attachment {
            let target = view(ds.view).raw.clone();
            ds_format = Some(target.format);
            sample_count.get_or_insert(target.sample_count.max(1));
            depth_read_only = !target.format.has_depth_aspect() || ds.depth_ops.is_none();
            stencil_read_only = !target.format.has_stencil_aspect() || ds.stencil_ops.is_none();
            let has_depth = target.format.has_depth_aspect() && target.aspect != wgpu::TextureAspect::StencilOnly;
            let has_stencil = target.format.has_stencil_aspect() && target.aspect != wgpu::TextureAspect::DepthOnly;
            if has_depth {
                let (load_op, store_op) = ds.depth_ops.map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                let load_op = resolve_lazy_load_op(&target, load_op, store_op, 0.0);
                let depth = d.depthAttachment();
                depth.setTexture(target.raw.as_deref());
                depth.setLoadAction(load_action(load_op, |v| depth.setClearDepth(f64::from(v))));
                depth.setStoreAction(store_action(store_op, false));
            }
            if has_stencil {
                let (mut load_op, store_op) = ds.stencil_ops.map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                if !has_depth { load_op = resolve_lazy_load_op(&target, load_op, store_op, 0); }
                let stencil = d.stencilAttachment();
                stencil.setTexture(target.raw.as_deref());
                stencil.setLoadAction(load_action(load_op, |v| stencil.setClearStencil(v)));
                stencil.setStoreAction(store_action(store_op, false));
            }
            retain_view(&mut keep, target);
        }
        let Some((raw, keep)) = open_pass_encoder(&rec, &shared, keep, desc.label, "render", drawable, |cb| shared.render_encoder(cb, &d)) else {
            return Self::invalid(rec);
        };
        let context = PassContext::new(
            &color_formats[..desc.color_attachments.len().min(MAX_COLOR_ATTACHMENTS)],
            ds_format, sample_count.unwrap_or(1), desc.multiview_mask, depth_read_only, stencil_read_only,
        );
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(desc.label.unwrap_or("rune metal render pass"))));
        Self::new(rec, Some(raw), context, keep, occlusion)
    }

    /// Rebinds bound buffers whose storage a write swapped since they were bound.
    fn rebind(&mut self) {
        let Some(enc) = &self.raw else { return };
        if !self.bindings.sync_swaps() { return }
        let mut mask = self.vertex_mask;
        while mask != 0 {
            let slot = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some(bound) = &mut self.vertex[slot] else { continue };
            let Some(raw) = bound.store.current() else { continue };
            let bit = 1u8 << slot;
            if Arc::ptr_eq(&bound.raw, &raw) && (self.vertex_clobbered & bit) == 0 { continue }
            // SAFETY: as in `set_vertex_buffer`.
            unsafe { enc.setVertexBuffer_offset_atIndex(Some(&raw.raw), bound.offset as usize, vertex_slot(slot as u32)) };
            #[cfg(test)]
            note_vertex_bind();
            self.keep.push(raw.clone());
            bound.raw = raw;
            self.vertex_clobbered &= !bit;
        }
        if let Some((store, raw, ..)) = &mut self.index
            && let Some(current) = store.current()
            && !Arc::ptr_eq(raw, &current)
        {
            *raw = current;
            self.keep.push(raw.clone());
        }
    }

    /// Applies what changed since the last draw against the bound pipeline. Returns `false` when
    /// the pass or any bound bind group required by the pipeline is invalid.
    fn flush(&mut self) -> bool {
        self.rebind();
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return false };
        let layout = &pipeline.layout;
        let rec = &self.rec;
        self.bindings.flush(
            layout, &mut self.keep, &mut self.vertex_clobbered,
            |group, offsets, bases, keep, vc| apply(rec, enc, group, offsets, bases, keep, vc),
            |groups, scratch, keep, vc| pipeline.sized.iter().enumerate().all(|(s, sized)| {
                sized.is_empty() || layout.stages[s].sizes_buffer.is_none_or(|slot| {
                    super::arg_buffer::upload_render_sizes(rec, enc, s, slot, groups, sized, scratch, keep, vc)
                })
            }),
            |immediates, vc| for s in 0..2 {
                if let Some(slot) = layout.stages[s].immediates_buffer {
                    super::arg_buffer::set_render_bytes(enc, s, immediates, usize::from(slot), vc);
                }
            },
        )
    }
}

fn apply(rec: &Mutex<Rec>, raw: &Obj<dyn MTLRenderCommandEncoder>, group: &GroupRaw, offsets: &[u32], bases: &[Counts; 3], keep: &mut Keep, vertex_clobbered: &mut u8) -> bool {
    for (s, binds) in group.stages[..2].iter().enumerate() {
        let base = bases[s];
        for b in &binds.buffers {
            let Some(buffer) = b.store.current() else { return false };
            let dyn_off = match b.dynamic {
                Some(i) => match offsets.get(i) { Some(&v) => u64::from(v), None => return false },
                None => 0,
            };
            let Some(offset) = b.offset.checked_add(dyn_off).and_then(|o| usize::try_from(o).ok()) else { return false };
            super::arg_buffer::set_render_buffer(raw, s, &buffer.raw, offset, usize::from(base.buffers + b.slot), vertex_clobbered);
            keep.push(buffer);
        }
        // SAFETY: slots come from the pipeline layout the shaders were compiled against, and the
        // resources stay alive in the pass's keep list.
        unsafe {
            for (slot, texture) in &binds.textures {
                let at = usize::from(base.textures + slot);
                if s == 0 { raw.setVertexTexture_atIndex(Some(texture), at) } else { raw.setFragmentTexture_atIndex(Some(texture), at) }
            }
            for (slot, sampler) in &binds.samplers {
                let at = usize::from(base.samplers + slot);
                if s == 0 { raw.setVertexSamplerState_atIndex(Some(sampler), at) } else { raw.setFragmentSamplerState_atIndex(Some(sampler), at) }
            }
        }
        super::arg_buffer::apply_render(raw, s, base.buffers, &binds.arg_buffers, vertex_clobbered);
    }
    super::arg_buffer::use_render_resources(raw, &group.indirect_resources);
    super::ray_query::apply_render(rec, raw, group, bases, keep, vertex_clobbered)
}


impl Drop for MetalPass {
    fn drop(&mut self) {
        let unclosed = self.raw.as_deref().and_then(|raw| {
            let active = query::disable_active_occlusion(raw, self.occlusion.as_deref_mut());
            raw.endEncoding();
            active
        });
        recycle_pass_keep(&self.rec, &mut self.keep);
        if let Some(index) = unclosed && !std::thread::panicking() {
            let shared = self.rec.lock().shared_arc();
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("RenderPass ended with active occlusion query {index} (missing end_occlusion_query)"),
            );
        }
    }
}

impl MetalPass {
    pub(super) fn set_pipeline_raw(&mut self, next: &Arc<PipelineRaw>) {
        let Some(enc) = self.raw.clone() else { return };
        if self.pipeline.as_ref().is_some_and(|p| Arc::ptr_eq(p, next)) { return }
        let Some(state) = &next.state else {
            self.pipeline_invalid = true;
            if let Some(prev) = self.pipeline.take() { self.reset_pipeline_hw(&enc, &prev); }
            return;
        };
        let relayout = self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout));
        if let Some((ds, bias)) = &next.depth_stencil {
            enc.setDepthStencilState(Some(ds));
            enc.setDepthBias_slopeScale_clamp(bias.constant as f32, bias.slope_scale, bias.clamp);
        } else if self.pipeline.as_ref().is_some_and(|p| p.depth_stencil.is_some()) && !self.reset_depth_stencil(&enc) {
            return;
        }
        enc.setRenderPipelineState(state);
        enc.setCullMode(next.cull);
        enc.setFrontFacingWinding(next.winding);
        enc.setTriangleFillMode(next.fill);
        let prev_clip = self.pipeline.as_ref().map_or(MTLDepthClipMode::Clip, |p| p.depth_clip);
        if next.depth_clip != prev_clip { enc.setDepthClipMode(next.depth_clip); }
        self.bindings.on_pipeline_change(relayout, next.layout.immediates);
        self.pipeline_invalid = false;
        self.keep.push(next.clone());
        self.pipeline = Some(next.clone());
    }

    pub(super) fn set_bind_group_raw(&mut self, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_some() { self.bindings.set_bind_group_raw(&self.rec, &mut self.keep, index, group, offsets); }
    }

    pub(super) fn set_index_buffer_raw(&mut self, store: &Arc<Store>, format: wgpu::IndexFormat, offset: wgpu::BufferAddress) {
        if self.raw.is_none() { return }
        let Some(raw) = store.current() else { self.index = None; self.index_invalid = true; return; };
        let (kind, stride) = match format {
            wgpu::IndexFormat::Uint16 => (MTLIndexType::UInt16, 2),
            wgpu::IndexFormat::Uint32 => (MTLIndexType::UInt32, 4),
        };
        self.keep.push(raw.clone());
        self.index = Some((store.clone(), raw, offset, kind, stride));
        self.index_invalid = false;
    }

    pub(super) fn set_vertex_buffer_raw(&mut self, slot: u32, store: Option<&Arc<Store>>, offset: wgpu::BufferAddress) {
        if self.raw.is_none() { return }
        let slot_idx = slot as usize;
        if slot_idx >= VERTEX_SLOTS {
            return super::unsupported_call!(self.rec.lock().shared_arc(), "vertex buffer slot {slot}");
        }
        let Some(enc) = &self.raw else { return };
        let bit = 1u8 << slot_idx;
        let Some(store) = store else {
            self.vertex_invalid &= !bit;
            if self.vertex[slot_idx].is_none() && (self.vertex_clobbered & bit) == 0 { return }
            // SAFETY: the slot is one the pipeline's vertex descriptor reads.
            unsafe { enc.setVertexBuffer_offset_atIndex(None, offset as usize, vertex_slot(slot)) };
            #[cfg(test)]
            note_vertex_bind();
            self.vertex[slot_idx] = None;
            self.vertex_mask &= !bit;
            self.vertex_clobbered &= !bit;
            return;
        };
        if (self.vertex_clobbered & bit) == 0 && (self.vertex_invalid & bit) == 0
            && let Some(bound) = &self.vertex[slot_idx]
            && Arc::ptr_eq(&bound.store, store) && bound.offset == offset
            && self.bindings.swaps_unchanged()
        { return }
        let Some(raw) = store.current() else {
            self.vertex[slot_idx] = None;
            self.vertex_mask &= !bit;
            self.vertex_invalid |= bit;
            return;
        };
        self.vertex_invalid &= !bit;
        if (self.vertex_clobbered & bit) == 0
            && let Some(bound) = &self.vertex[slot_idx]
            && Arc::ptr_eq(&bound.raw, &raw) && bound.offset == offset
        { return }
        // SAFETY: the slot is one the pipeline's vertex descriptor reads; the buffer stays alive in keep.
        unsafe { enc.setVertexBuffer_offset_atIndex(Some(&raw.raw), offset as usize, vertex_slot(slot)) };
        #[cfg(test)]
        note_vertex_bind();
        self.keep.push(raw.clone());
        self.vertex[slot_idx] = Some(VertexSlot { store: store.clone(), raw, offset });
        self.vertex_mask |= bit;
        self.vertex_clobbered &= !bit;
    }

    pub(super) fn set_immediates_raw(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_some() { self.bindings.set_immediates(offset, data); }
    }

    pub(super) fn draw_raw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if vertices.is_empty() || instances.is_empty() || self.vertex_invalid != 0 || !self.flush() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        // SAFETY: wgpu validated the draw against the bound pipeline and buffers.
        unsafe {
            enc.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                pipeline.primitive, vertices.start as usize, vertices.len(), instances.len(), instances.start as usize,
            )
        }
    }

    pub(super) fn draw_indexed_raw(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if indices.is_empty() || instances.is_empty() || self.vertex_invalid != 0 || self.index_invalid || !self.flush() { return }
        let (Some(enc), Some(pipeline), Some((_, buffer, offset, kind, stride))) = (&self.raw, &self.pipeline, &self.index) else { return };
        // SAFETY: wgpu validated the draw against the bound pipeline and buffers.
        unsafe {
            enc.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount_baseVertex_baseInstance(
                pipeline.primitive, indices.len(), *kind, &buffer.raw, (offset + u64::from(indices.start) * stride) as usize,
                instances.len(), base_vertex as isize, instances.start as usize,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_indirect_raw(
        &mut self, call_name: &str, kind: IndirectDrawKind, store: &Arc<Store>,
        usage: wgpu::BufferUsages, device_id: usize, offset: wgpu::BufferAddress, count: u32,
    ) {
        if self.raw.is_none() { return }
        let shared = self.rec.lock().shared_arc();
        let raw = store.current();
        let base = match check_indirect_draw(&shared, call_name, kind, Some((usage, device_id, raw.as_ref().map(|r| r.size))), offset, count) {
            Ok(Some(base)) => base,
            Ok(None) => return,
            Err(err) => return shared.report(wgpu::ErrorFilter::Validation, err),
        };
        let Some(raw) = raw else { return };
        match check_draw_state(call_name, kind == IndirectDrawKind::DrawIndexed, self.pipeline.is_some(), self.pipeline_invalid, self.index.is_some(), self.index_invalid) {
            DrawCheck::Ready => {}
            DrawCheck::Skip => return,
            DrawCheck::Error(err) => return shared.report(wgpu::ErrorFilter::Validation, *err),
        }
        if count == 0 || self.vertex_invalid != 0 || !self.flush() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let stride = kind.stride() as usize;
        match kind {
            IndirectDrawKind::Draw => for i in 0..count as usize {
                // SAFETY: `validate_draw` verified `BufferUsages::INDIRECT`, 4-byte alignment, and
                // `base + count * 16 <= raw.size <= usize::MAX`; `raw` is retained in `self.keep`.
                unsafe { enc.drawPrimitives_indirectBuffer_indirectBufferOffset(pipeline.primitive, &raw.raw, base + i * stride) };
            },
            IndirectDrawKind::DrawIndexed => {
                let Some((_, ibuf, ioff, ikind, _)) = &self.index else { return };
                let Ok(ioff) = usize::try_from(*ioff) else { return };
                for i in 0..count as usize {
                    // SAFETY: `validate_draw` verified `BufferUsages::INDIRECT`, 4-byte alignment, and
                    // `base + count * 20 <= raw.size <= usize::MAX`; `ibuf` and `raw` stay in `self.keep`.
                    unsafe {
                        enc.drawIndexedPrimitives_indexType_indexBuffer_indexBufferOffset_indirectBuffer_indirectBufferOffset(
                            pipeline.primitive, *ikind, &ibuf.raw, ioff, &raw.raw, base + i * stride,
                        );
                    }
                }
            }
        }
        self.keep.push(raw);
    }

    fn report_foreign(&self, call: &str, what: &str) {
        self.shared_arc().report(wgpu::ErrorFilter::Validation, format!("{call}: {what} does not belong to Rune's Metal backend"));
    }

    fn draw_indirect_dispatch(&mut self, call_name: &str, kind: IndirectDrawKind, buffer: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) {
        if self.raw.is_none() { return }
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else { return self.report_foreign(call_name, "indirect buffer") };
        self.draw_indirect_raw(call_name, kind, &mb.store, mb.usage, mb.shared.device_id(), offset, count);
    }
}

impl RenderPassInterface for MetalPass {
    fn set_pipeline(&mut self, pipeline: &DispatchRenderPipeline) {
        let Some(rp) = pipeline.as_custom::<RenderPipeline>() else { return self.report_foreign("set_pipeline", "pipeline") };
        self.set_pipeline_raw(&rp.raw);
    }
    fn set_bind_group(&mut self, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_some() { self.bindings.set_bind_group(&self.rec, &mut self.keep, index, group, offsets); }
    }
    fn set_index_buffer(&mut self, buffer: &DispatchBuffer, format: wgpu::IndexFormat, offset: wgpu::BufferAddress, _: Option<wgpu::BufferSize>) {
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else { return self.report_foreign("set_index_buffer", "buffer") };
        self.set_index_buffer_raw(&mb.store, format, offset);
    }
    fn set_vertex_buffer(&mut self, slot: u32, buffer: Option<&DispatchBuffer>, offset: wgpu::BufferAddress, _: Option<wgpu::BufferSize>) {
        let store = match buffer {
            Some(b) => match b.as_custom::<MetalBuffer>() {
                Some(mb) => Some(&mb.store),
                None => return self.report_foreign("set_vertex_buffer", "buffer"),
            },
            None => None,
        };
        self.set_vertex_buffer_raw(slot, store, offset);
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) { self.set_immediates_raw(offset, data); }
    fn set_blend_constant(&mut self, c: wgpu::Color) {
        if let Some(enc) = &self.raw { enc.setBlendColorRed_green_blue_alpha(c.r as f32, c.g as f32, c.b as f32, c.a as f32); }
    }
    fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if let Some(enc) = &self.raw { enc.setScissorRect(MTLScissorRect { x: x as usize, y: y as usize, width: width as usize, height: height as usize }); }
    }
    fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        if let Some(enc) = &self.raw {
            enc.setViewport(MTLViewport { originX: x.into(), originY: y.into(), width: width.into(), height: height.into(), znear: min_depth.into(), zfar: max_depth.into() });
        }
    }
    fn set_stencil_reference(&mut self, reference: u32) { if let Some(enc) = &self.raw { enc.setStencilReferenceValue(reference); } }
    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) { self.draw_raw(vertices, instances); }
    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) { self.draw_indexed_raw(indices, base_vertex, instances); }
    fn draw_mesh_tasks(&mut self, _: u32, _: u32, _: u32) { super::unsupported_call!(self.shared_arc(), "mesh shaders") }
    fn draw_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress) { self.draw_indirect_dispatch("draw_indirect", IndirectDrawKind::Draw, buf, offset, 1); }
    fn draw_indexed_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress) { self.draw_indirect_dispatch("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, buf, offset, 1); }
    fn draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress) { super::unsupported_call!(self.shared_arc(), "mesh shaders") }
    fn multi_draw_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) { self.draw_indirect_dispatch("multi_draw_indirect", IndirectDrawKind::Draw, buf, offset, count); }
    fn multi_draw_indexed_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) { self.draw_indirect_dispatch("multi_draw_indexed_indirect", IndirectDrawKind::DrawIndexed, buf, offset, count); }
    fn multi_draw_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { super::unsupported_call!(self.shared_arc(), "indirect count draws (MULTI_DRAW_INDIRECT_COUNT)") }
    fn multi_draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { super::unsupported_call!(self.shared_arc(), "mesh shaders") }
    fn multi_draw_indexed_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { super::unsupported_call!(self.shared_arc(), "indirect count draws (MULTI_DRAW_INDIRECT_COUNT)") }
    fn multi_draw_mesh_tasks_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { super::unsupported_call!(self.shared_arc(), "mesh shaders") }
    fn insert_debug_marker(&mut self, _: &str) {}
    fn push_debug_group(&mut self, _: &str) {}
    fn pop_debug_group(&mut self) {}
    fn write_timestamp(&mut self, set: &DispatchQuerySet, query_index: u32) { query::encode_render_pass_timestamp(&self.rec, self.raw.as_deref(), &mut self.keep, set, query_index); }
    fn begin_occlusion_query(&mut self, query_index: u32) { query::begin_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut(), query_index); }
    fn end_occlusion_query(&mut self) { query::end_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut()); }
    fn begin_pipeline_statistics_query(&mut self, _: &DispatchQuerySet, _: u32) { super::unsupported_call!(self.shared_arc(), "query sets") }
    fn end_pipeline_statistics_query(&mut self) { super::unsupported_call!(self.shared_arc(), "query sets") }
    fn execute_bundles(&mut self, bundles: &mut dyn Iterator<Item = &DispatchRenderBundle>) { super::bundle::execute_bundles(self, bundles); }
}