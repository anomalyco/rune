//! Render passes. Bind groups are applied at the next draw, against the pipeline bound then, so
//! groups set before their pipeline land at the right slots; a pipeline with another layout
//! rebinds every group. The sizes buffer and immediates travel as inline bytes.

#![allow(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use rune_objc::Retained;
use rune_objc::metal::{
    MTLCullMode, MTLDepthClipMode, MTLIndexType, MTLRenderCommandEncoder, MTLScissorRect,
    MTLTriangleFillMode, MTLViewport, MTLWinding,
};
use rune_core::sync::Mutex;

pub(super) mod context;
use context::DynamicState;
pub(super) use context::{MAX_COLOR_ATTACHMENTS, PassContext};
use crate::query_check::OcclusionTracker;
use super::binding::{BoundGroup, PassDeviceInfo, StageSlots, StoreCache, run_clean_check};
use super::compute::PassBindings;
use super::encode::Rec;
use super::layout::{Counts, GroupRaw};
use super::pipeline::{CompactColorTargets, PipelineRaw, vertex_slot};
use super::query;
use super::resource::{BufferRaw, MetalBuffer};
use super::store::Store;
use super::submit::Keep;
use super::{Obj, Shared, send_sync};

pub(super) mod begin;
mod indirect;


#[cfg(test)]
thread_local! {
    static VERTEX_BIND_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RASTER_STATE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SLOT_BIND_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_vertex_bind() {
    VERTEX_BIND_CALLS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn note_raster_set() {
    RASTER_STATE_CALLS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn note_slot_bind() {
    SLOT_BIND_CALLS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
pub(super) fn slot_binds() -> usize {
    SLOT_BIND_CALLS.with(std::cell::Cell::get)
}

/// WebGPU `max_vertex_buffers` (matches `crate::types::Limits::default()`), stored inline to avoid
/// per-pass heap allocation and support O(1) slot deduplication.
pub(super) const VERTEX_SLOTS: usize = 8;

/// The index buffer a pass draws from: its store, the storage bound then, the byte offset,
/// the bound slice length in bytes, the index kind and an index's size in bytes.
type IndexBinding = (Arc<Store>, Arc<BufferRaw>, u64, u64, MTLIndexType, u64);

#[derive(Debug)]
struct VertexSlot {
    store: Arc<Store>,
    /// The exact `MTLBuffer` wrapper currently bound on the encoder at `vertex_slot(slot)`.
    raw: Arc<BufferRaw>,
    offset: u64,
}

/// Hardware rasterizer state currently programmed on `MTLRenderCommandEncoder`.
///
/// Initialized to Metal's documented per-encoder defaults (`MTLCullMode::None`,
/// `MTLWinding::Clockwise`, `MTLTriangleFillMode::Fill`, `MTLDepthClipMode::Clip`) and
/// preserved across `self.pipeline = None` (bundle boundaries or broken pipelines) because Metal
/// keeps encoder rasterizer state until explicitly overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RasterState {
    cull: MTLCullMode,
    winding: MTLWinding,
    fill: MTLTriangleFillMode,
    depth_clip: MTLDepthClipMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RasterDiff {
    cull: Option<MTLCullMode>,
    winding: Option<MTLWinding>,
    fill: Option<MTLTriangleFillMode>,
    depth_clip: Option<MTLDepthClipMode>,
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
    fn transition(&mut self, next: Self) -> RasterDiff {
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

/// Mutable per-pass binding state shared between bind-group application, sizes/immediate uploads,
/// and direct vertex buffer tracking.
#[derive(Debug, Default)]
struct PassBindState {
    /// Bit `i` is set if a bind-group vertex buffer or inline vertex bytes wrote to
    /// `vertex_slot(i)`, forcing the next `set_vertex_buffer` / `rebind` to re-emit the Metal
    /// call.
    vertex_clobbered: u8,
    /// Inline hardware binding cache for vertex (`[0]`) and fragment (`[1]`) stages.
    slots: [StageSlots; 2],
}

impl PassBindState {
    #[inline]
    fn reset_for_bundle(&mut self) {
        self.vertex_clobbered = u8::MAX;
        self.slots[0].reset();
        self.slots[1].reset();
    }
}

pub(crate) struct MetalPass {
    rec: Arc<Mutex<Rec>>,
    device: PassDeviceInfo,
    /// `None` when any attachment/query set was invalid or Metal returned `nil` for the encoder.
    pub(super) raw: Option<Obj<MTLRenderCommandEncoder>>,
    context: PassContext,
    /// Effective render-target attachment extent `(width, height)` for scissor validation.
    rt_extent: (u32, u32),
    compact_xr: CompactColorTargets,
    keep: Keep,
    pipeline: Option<Arc<PipelineRaw>>,
    pipeline_invalid: bool,
    raster: RasterState,
    dynamic: DynamicState,
    bindings: PassBindings,
    index: Option<IndexBinding>,
    index_invalid: bool,
    vertex: [Option<VertexSlot>; VERTEX_SLOTS],
    /// Bit `i` is set while `vertex[i]` holds a bound buffer.
    vertex_mask: u8,
    /// Bit `i` is set while `vertex[i]` is bound to a failed buffer allocation.
    vertex_invalid: u8,
    bind_state: PassBindState,
    /// `true` once the active pipeline, required vertex slots, and bindings were validated and
    /// flushed with no subsequent pass-state mutation (callers still check
    /// `bindings.swaps_unchanged()` before skipping).
    graphics_clean: bool,
    /// Per-pass occlusion query tracker, allocated only when `occlusion_query_set` is set.
    occlusion: Option<Box<OcclusionTracker>>,
}
send_sync!(MetalPass);
super::shader::debug_stub!(MetalPass);

#[inline]
pub(super) fn note_vertex_slot_clobber(metal_slot: usize, vertex_clobbered: &mut u8) {
    let first_vertex = vertex_slot(VERTEX_SLOTS as u32 - 1);
    if metal_slot >= first_vertex && metal_slot < 31 {
        *vertex_clobbered |= 1u8 << (30 - metal_slot);
    }
}

impl MetalPass {
    fn invalid(rec: Arc<Mutex<Rec>>) -> Self {
        Self::new(rec, PassDeviceInfo::default(), None, PassContext::default(), (0, 0), [None; MAX_COLOR_ATTACHMENTS], Keep::default(), PassBindings::new(), None)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        rec: Arc<Mutex<Rec>>,
        device: PassDeviceInfo,
        raw: Option<Obj<MTLRenderCommandEncoder>>,
        context: PassContext,
        rt_extent: (u32, u32),
        compact_xr: CompactColorTargets,
        keep: Keep,
        bindings: PassBindings,
        occlusion: Option<Box<OcclusionTracker>>,
    ) -> Self {
        MetalPass {
            rec, device, raw, context, rt_extent, compact_xr, keep, pipeline: None, pipeline_invalid: false,
            raster: RasterState::default(), dynamic: DynamicState::default(), bindings,
            index: None, index_invalid: false, vertex: Default::default(), vertex_mask: 0, vertex_invalid: 0,
            bind_state: PassBindState::default(), graphics_clean: false, occlusion,
        }
    }

    pub(super) fn shared_arc(&self) -> Arc<Shared> { self.rec.lock().shared_arc() }
    pub(super) fn is_open(&self) -> bool { self.raw.is_some() }
    pub(super) fn pass_context(&self) -> &PassContext { &self.context }

    #[cfg(not(feature = "test-gpu-noop"))]
    pub(super) fn bundle_target(&self) -> Option<(crate::types::DeviceKey, crate::bundle::PassContext)> {
        if !self.is_open() { return None; }
        let c = self.pass_context();
        Some((
            self.shared_arc().key,
            crate::bundle::PassContext::new(
                c.color_formats(),
                c.depth_stencil,
                c.sample_count,
                c.multiview,
                c.depth_read_only,
                c.stencil_read_only,
            ),
        ))
    }

    fn reset_pipeline_hw(&mut self, prev: &PipelineRaw) {
        let needs_invalidate = {
            let Some(enc) = self.raw.as_ref() else { return };
            if prev.depth_stencil.is_some() && !try_reset_depth_stencil(&self.rec, enc) {
                true
            } else {
                if self.raster.depth_clip != MTLDepthClipMode::Clip {
                    enc.set_depth_clip_mode(MTLDepthClipMode::Clip);
                    #[cfg(test)]
                    note_raster_set();
                    self.raster.depth_clip = MTLDepthClipMode::Clip;
                }
                false
            }
        };
        if needs_invalidate {
            self.invalidate();
        }
    }

    fn clear_vertex_buffers(&mut self) {
        if let Some(enc) = self.raw.as_ref() {
            let mut mask = self.vertex_mask;
            while mask != 0 {
                let slot = mask.trailing_zeros();
                mask &= mask - 1;
                let metal_slot = vertex_slot(slot);
                // SAFETY: `slot < VERTEX_SLOTS` maps to a valid Metal vertex buffer index; `None` unbinds it.
                unsafe { enc.set_vertex_buffer(None, 0, metal_slot) };
                self.bind_state.slots[0].invalidate_buffer(metal_slot);
            }
        }
        self.vertex = Default::default();
        self.vertex_mask = 0;
        self.vertex_invalid = 0;
        self.bind_state.vertex_clobbered = u8::MAX;
        self.graphics_clean = false;
    }

    pub(super) fn clear_pipeline_raw(&mut self) {
        self.pipeline_invalid = true;
        self.graphics_clean = false;
        if let Some(prev) = self.pipeline.take() {
            self.reset_pipeline_hw(&prev);
        }
        self.clear_vertex_buffers();
    }

    fn check_vertex_buffers(&self, call_name: &str) -> bool {
        let Some(pipeline) = self.pipeline.as_ref() else { return false };
        if let Err(err) = indirect::check_vertex_slots(
            call_name,
            pipeline.required_vertex_slots,
            u32::from(self.vertex_mask),
        ) {
            self.shared_arc().report(crate::types::ErrorFilter::Validation, err);
            return false;
        }
        true
    }

    /// Clears pipeline, bind-group, vertex, index, and immediate state before/after a bundle.
    /// Dynamic encoder state (viewport, scissor, blend constant, stencil ref) is preserved.
    pub(super) fn reset_bundle_state(&mut self) {
        if let Some(prev) = self.pipeline.take() {
            self.reset_pipeline_hw(&prev);
        }
        self.pipeline_invalid = false;
        self.bindings.reset();
        self.index = None;
        self.index_invalid = false;
        self.clear_vertex_buffers();
        self.bind_state.reset_for_bundle();
        self.dynamic.reset();
        self.graphics_clean = false;
    }

    fn invalidate(&mut self) {
        if let Some(raw) = self.raw.take() {
            let _active = query::disable_active_occlusion(&raw, self.occlusion.as_deref_mut());
            // SAFETY: `self.raw.take()` ensures this active encoder is ended at most once.
            unsafe { raw.end_encoding() };
        }
        self.pipeline = None;
        self.index = None;
        self.index_invalid = false;
        self.dynamic.reset();
        self.graphics_clean = false;
    }

    #[inline]
    fn ensure_draw_ready(&mut self, call_name: &str) -> bool {
        let mut clean = self.graphics_clean;
        let swaps_unchanged = self.bindings.swaps_unchanged();
        if !clean || !swaps_unchanged {
            self.graphics_clean = false;
        }
        let ok = run_clean_check(&mut clean, swaps_unchanged, || self.ensure_draw_ready_slow(call_name));
        self.graphics_clean = clean;
        ok
    }

    #[inline(never)]
    fn ensure_draw_ready_slow(&mut self, call_name: &str) -> bool {
        self.vertex_invalid == 0 && self.check_vertex_buffers(call_name) && self.flush()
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
            if Arc::ptr_eq(&bound.raw, &raw) && (self.bind_state.vertex_clobbered & bit) == 0 { continue }
            let metal_slot = vertex_slot(slot as u32);
            // SAFETY: as in `set_vertex_buffer`.
            unsafe { enc.set_vertex_buffer(Some(&raw.raw), bound.offset as usize, metal_slot) };
            #[cfg(test)]
            note_vertex_bind();
            self.bind_state.slots[0].invalidate_buffer(metal_slot);
            self.keep.retain(&raw);
            bound.raw = raw;
            self.bind_state.vertex_clobbered &= !bit;
        }
        if let Some((store, raw, ..)) = &mut self.index
            && let Some(current) = store.current()
            && !Arc::ptr_eq(raw, &current)
        {
            *raw = current;
            self.keep.retain(raw);
        }
    }

    /// Applies what changed since the last draw against the bound pipeline. Returns `false` when
    /// the pass or any bound bind group required by the pipeline is invalid.
    fn flush(&mut self) -> bool {
        self.rebind();
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return false };
        let layout = &pipeline.layout;
        let rec = &self.rec;
        let device = self.device;
        self.bindings.flush(
            layout, &mut self.keep, &mut self.bind_state,
            |msg| {
                rec.lock().shared_arc().report(
                    crate::types::ErrorFilter::Validation,
                    format!("render pass: {msg}"),
                );
            },
            |bound, store_cache, bases, keep, state| apply(rec, device, enc, bound, store_cache, bases, keep, state),
            |groups, scratch, keep, state| pipeline.sized.iter().enumerate().all(|(s, sized)| {
                sized.is_empty() || layout.stages[s].sizes_buffer.is_none_or(|slot| {
                    state.slots[s].invalidate_buffer(usize::from(slot));
                    context::upload_render_sizes(rec, enc, s, slot, groups, sized, scratch, keep, &mut state.vertex_clobbered)
                })
            }),
            |immediates, state| for s in 0..2 {
                if let Some(slot) = layout.stages[s].immediates_buffer {
                    state.slots[s].invalidate_buffer(usize::from(slot));
                    context::set_render_bytes(enc, s, immediates, usize::from(slot), &mut state.vertex_clobbered);
                }
            },
        )
    }
}

fn try_reset_depth_stencil(rec: &Mutex<Rec>, enc: &Obj<MTLRenderCommandEncoder>) -> bool {
    let shared = rec.lock().shared_arc();
    let Some(ds) = shared.default_depth_stencil() else { return false };
    enc.set_depth_stencil_state(Some(ds));
    enc.set_depth_bias(0.0, 0.0, 0.0);
    true
}

#[allow(clippy::too_many_arguments)]
fn apply(
    rec: &Mutex<Rec>,
    device: PassDeviceInfo,
    raw: &Obj<MTLRenderCommandEncoder>,
    bound: &mut BoundGroup,
    store_cache: &mut StoreCache,
    bases: &[Counts; 3],
    keep: &mut Keep,
    state: &mut PassBindState,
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
                context::set_render_buffer(raw, s, &buffer.raw, offset, at, &mut state.vertex_clobbered);
                #[cfg(test)]
                note_slot_bind();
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
                    note_slot_bind();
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
                    note_slot_bind();
                }
            }
        }
    }
    true
}


impl Drop for MetalPass {
    fn drop(&mut self) {
        let had_raw = self.raw.is_some();
        let unclosed = self.raw.take().and_then(|raw| {
            let active = query::disable_active_occlusion(&raw, self.occlusion.as_deref_mut());
            // SAFETY: `self.raw.take()` ensures this active encoder is ended at most once.
            unsafe { raw.end_encoding() };
            active
        });
        let shared = {
            let mut rec = self.rec.lock();
            if !rec.is_poisoned() {
                rec.keep.append(&mut self.keep);
            }
            rec.shared_arc()
        };
        shared.recycle(std::mem::take(&mut self.keep));
        if had_raw {
            let bindings = std::mem::replace(&mut self.bindings, PassBindings::new());
            shared.pool.recycle_pass_bindings(bindings);
        }
        if let Some(index) = unclosed && !std::thread::panicking() {
            shared.report(
                crate::types::ErrorFilter::Validation,
                format!("RenderPass ended with active occlusion query {index} (missing end_occlusion_query)"),
            );
        }
    }
}

impl MetalPass {
    pub(super) fn set_pipeline_raw(&mut self, next: &Arc<PipelineRaw>) {
        if self.raw.is_none() { return }
        if self.pipeline.as_ref().is_some_and(|p| Arc::ptr_eq(p, next)) { return }
        let Some(state) = next.state_for_target(|| self.rec.lock().shared_arc(), self.compact_xr) else {
            self.clear_pipeline_raw();
            return;
        };
        let relayout = self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout));
        let had_ds = self.pipeline.as_ref().is_some_and(|p| p.depth_stencil.is_some());
        if next.depth_stencil.is_none() && had_ds {
            let ok = self.raw.as_ref().is_some_and(|enc| try_reset_depth_stencil(&self.rec, enc));
            if !ok {
                self.invalidate();
                return;
            }
        }
        let Some(enc) = self.raw.as_ref() else { return };
        if let Some((ds, bias)) = &next.depth_stencil {
            enc.set_depth_stencil_state(Some(ds));
            enc.set_depth_bias(bias.constant as f32, bias.slope_scale, bias.clamp);
        }
        enc.set_render_pipeline_state(&state);
        let diff = self.raster.transition(RasterState {
            cull: next.cull,
            winding: next.winding,
            fill: next.fill,
            depth_clip: next.depth_clip,
        });
        if let Some(cull) = diff.cull {
            enc.set_cull_mode(cull);
            #[cfg(test)]
            note_raster_set();
        }
        if let Some(winding) = diff.winding {
            enc.set_front_facing_winding(winding);
            #[cfg(test)]
            note_raster_set();
        }
        if let Some(fill) = diff.fill {
            enc.set_triangle_fill_mode(fill);
            #[cfg(test)]
            note_raster_set();
        }
        if let Some(depth_clip) = diff.depth_clip {
            enc.set_depth_clip_mode(depth_clip);
            #[cfg(test)]
            note_raster_set();
        }
        self.bindings.on_pipeline_change(relayout, next.layout.immediates);
        self.pipeline_invalid = false;
        self.keep.retain(next);
        self.pipeline = Some(Arc::clone(next));
        self.graphics_clean = false;
    }

    pub(super) fn set_bind_group_raw(&mut self, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[crate::types::DynamicOffset]) {
        if self.raw.is_some()
            && self.bindings.set_bind_group_raw(&self.rec, self.device, &mut self.keep, index, group, offsets)
        {
            self.graphics_clean = false;
        }
    }

    pub(super) fn set_index_buffer_raw(
        &mut self,
        buffer: &MetalBuffer,
        format: crate::types::IndexFormat,
        offset: crate::types::BufferAddress,
        size: crate::types::BufferAddress,
    ) {
        if self.raw.is_none() { return }
        let kind = match format {
            crate::types::IndexFormat::Uint16 => MTLIndexType::UInt16,
            crate::types::IndexFormat::Uint32 => MTLIndexType::UInt32,
        };
        if !self.index_invalid
            && let Some((store, _, cur_off, cur_size, cur_kind, _)) = &self.index
            && Arc::ptr_eq(store, &buffer.store)
            && *cur_off == offset && *cur_size == size && *cur_kind == kind
            && self.bindings.swaps_unchanged()
        { return }
        self.graphics_clean = false;
        let shared = self.rec.lock().shared_arc();
        let raw = buffer.store.current();
        let stride = match indirect::check_index_buffer(
            &shared,
            buffer.usage,
            buffer.shared.device_id(),
            format,
            offset,
            size,
            raw.as_ref().map(|r| r.size),
        ) {
            Ok(Some(stride)) => stride,
            Ok(None) => { self.index = None; self.index_invalid = true; return; }
            Err(err) => {
                self.index = None;
                self.index_invalid = true;
                return shared.report(crate::types::ErrorFilter::Validation, err);
            }
        };
        let Some(raw) = raw else { self.index = None; self.index_invalid = true; return; };
        self.keep.retain(&raw);
        self.index = Some((buffer.store.clone(), raw, offset, size, kind, stride));
        self.index_invalid = false;
    }

    pub(super) fn set_vertex_buffer_raw(&mut self, slot: u32, buffer: Option<&MetalBuffer>, offset: crate::types::BufferAddress) {
        if self.raw.is_none() { return }
        let slot_idx = slot as usize;
        if slot_idx >= VERTEX_SLOTS {
            return super::unsupported_call!(self.rec.lock().shared_arc(), "vertex buffer slot {slot}");
        }
        let usage_err = buffer.and_then(|b| indirect::check_vertex_usage(b.usage).err());
        let store = if usage_err.is_some() { None } else { buffer.map(|b| &b.store) };
        let Some(enc) = &self.raw else { return };
        let bit = 1u8 << slot_idx;
        let metal_slot = vertex_slot(slot);
        let Some(store) = store else {
            let was_invalid = (self.vertex_invalid & bit) != 0;
            self.vertex_invalid &= !bit;
            if self.vertex[slot_idx].is_some() || (self.bind_state.vertex_clobbered & bit) != 0 {
                let bind_offset = if usage_err.is_some() { 0 } else { offset as usize };
                // SAFETY: the slot is one the pipeline's vertex descriptor reads.
                unsafe { enc.set_vertex_buffer(None, bind_offset, metal_slot) };
                #[cfg(test)]
                note_vertex_bind();
                self.bind_state.slots[0].invalidate_buffer(metal_slot);
                self.vertex[slot_idx] = None;
                self.vertex_mask &= !bit;
                self.bind_state.vertex_clobbered &= !bit;
                self.graphics_clean = false;
            } else if was_invalid || usage_err.is_some() {
                self.graphics_clean = false;
            }
            if let Some(err) = usage_err {
                self.shared_arc().report(crate::types::ErrorFilter::Validation, err);
            }
            return;
        };
        if (self.bind_state.vertex_clobbered & bit) == 0 && (self.vertex_invalid & bit) == 0
            && let Some(bound) = &self.vertex[slot_idx]
            && Arc::ptr_eq(&bound.store, store) && bound.offset == offset
            && self.bindings.swaps_unchanged()
        { return }
        let Some(raw) = store.current() else {
            self.vertex[slot_idx] = None;
            self.vertex_mask &= !bit;
            self.vertex_invalid |= bit;
            self.graphics_clean = false;
            return;
        };
        if (self.vertex_invalid & bit) != 0 {
            self.vertex_invalid &= !bit;
            self.graphics_clean = false;
        }
        if (self.bind_state.vertex_clobbered & bit) == 0
            && let Some(bound) = &self.vertex[slot_idx]
            && Arc::ptr_eq(&bound.raw, &raw) && bound.offset == offset
        { return }
        // SAFETY: the slot is one the pipeline's vertex descriptor reads; the buffer stays alive in keep.
        unsafe { enc.set_vertex_buffer(Some(&raw.raw), offset as usize, metal_slot) };
        #[cfg(test)]
        note_vertex_bind();
        self.bind_state.slots[0].invalidate_buffer(metal_slot);
        self.keep.retain(&raw);
        self.vertex[slot_idx] = Some(VertexSlot { store: store.clone(), raw, offset });
        self.vertex_mask |= bit;
        self.bind_state.vertex_clobbered &= !bit;
        self.graphics_clean = false;
    }

    pub(super) fn set_immediates_raw(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_some() && self.bindings.set_immediates(offset, data) {
            self.graphics_clean = false;
        }
    }

    pub(super) fn set_blend_constant_raw(&mut self, c: crate::types::Color) {
        let Some(enc) = &self.raw else { return };
        let (r, g, b, a) = (c.r as f32, c.g as f32, c.b as f32, c.a as f32);
        if self.dynamic.set_blend_color(r, g, b, a) {
            enc.set_blend_color(r, g, b, a);
            self.graphics_clean = false;
        }
    }

    pub(super) fn set_scissor_rect_raw(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if self.raw.is_none() { return }
        if let Err(err) = crate::pass_validate::validate_scissor_rect(x, y, width, height, self.rt_extent) {
            self.shared_arc().report(crate::types::ErrorFilter::Validation, err);
            return;
        }
        let Some(enc) = &self.raw else { return };
        if self.dynamic.set_scissor(x, y, width, height) {
            // SAFETY: `validate_scissor_rect` verified no overflow and bounds within `self.rt_extent`; `enc` is active.
            unsafe { enc.set_scissor_rect(MTLScissorRect { x: x as usize, y: y as usize, width: width as usize, height: height as usize }) };
            self.graphics_clean = false;
        }
    }

    pub(super) fn set_viewport_raw(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        if self.raw.is_none() { return }
        if let Err(err) = crate::pass_validate::validate_viewport(x, y, width, height, min_depth, max_depth) {
            self.shared_arc().report(crate::types::ErrorFilter::Validation, err);
            return;
        }
        let Some(enc) = &self.raw else { return };
        if self.dynamic.set_viewport(x, y, width, height, min_depth, max_depth) {
            // SAFETY: `validate_viewport` verified finite coords, non-negative size, and `0 <= min <= max <= 1`; `enc` is active.
            unsafe { enc.set_viewport(MTLViewport {
                originX: f64::from(x), originY: f64::from(y), width: f64::from(width), height: f64::from(height),
                znear: f64::from(min_depth), zfar: f64::from(max_depth),
            }) };
            self.graphics_clean = false;
        }
    }

    pub(super) fn set_stencil_reference_raw(&mut self, reference: u32) {
        let Some(enc) = &self.raw else { return };
        if self.dynamic.set_stencil_ref(reference) {
            enc.set_stencil_reference_value(reference);
            self.graphics_clean = false;
        }
    }

    pub(super) fn draw_raw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if vertices.is_empty() || instances.is_empty() || !self.ensure_draw_ready("RenderPass::draw") { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        // SAFETY: wgpu validated the draw against the bound pipeline and buffers.
        unsafe {
            enc.draw_primitives(
                pipeline.primitive, vertices.start as usize, vertices.len(), instances.len(), instances.start as usize,
            )
        }
    }

    pub(super) fn draw_indexed_raw(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if indices.is_empty() || instances.is_empty() || self.index_invalid || !self.ensure_draw_ready("RenderPass::draw_indexed") { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let Some((_, buffer, offset, size, kind, stride)) = &self.index else {
            self.shared_arc().report(crate::types::ErrorFilter::Validation, "RenderPass::draw_indexed: no index buffer bound".into());
            return;
        };
        let byte_start = match indirect::check_index_range(&indices, *offset, *size, *stride, buffer.size) {
            Ok(byte_start) => byte_start,
            Err(err) => {
                self.shared_arc().report(crate::types::ErrorFilter::Validation, err);
                return;
            }
        };
        let Some(byte_offset) = offset.checked_add(byte_start).and_then(|o| usize::try_from(o).ok()) else { return };
        // SAFETY: `set_index_buffer_raw` verified INDEX usage, same-device ownership, and
        // `*stride`-byte alignment; `byte_end <= *size` and `offset + byte_end <= buffer.size`
        // hold above; `buffer` stays retained in `self.keep`.
        unsafe {
            enc.draw_indexed_primitives(
                pipeline.primitive, indices.len(), *kind, &buffer.raw, byte_offset,
                instances.len(), base_vertex as isize, instances.start as usize,
            )
        }
    }

    pub(super) fn begin_occlusion_query_raw(&mut self, query_index: u32) {
        if self.raw.is_some() { self.graphics_clean = false; }
        super::query::begin_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut(), query_index);
    }

    pub(super) fn end_occlusion_query_raw(&mut self) {
        if self.raw.is_some() { self.graphics_clean = false; }
        super::query::end_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut());
    }

    fn report_foreign(&self, call: &str, what: &str) {
        self.shared_arc().report(crate::types::ErrorFilter::Validation, format!("{call}: {what} does not belong to Rune's Metal backend"));
    }
}

#[cfg(test)]
mod dirty_tests;
