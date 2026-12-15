//! Compute pipelines and passes. As in render passes, bind groups apply at the next dispatch
//! against the pipeline bound then, and the sizes buffer and immediates travel as inline bytes.
//! A pass's timestamp writes sample at its start and end.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{MTLBinaryArchive, MTLCommandBuffer, MTLCommandEncoder, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLComputePipelineDescriptor, MTLComputePipelineState, MTLDevice, MTLSize};
use rune_core::sync::Mutex;
use wgpu::custom::*;


use super::binding::{BoundGroup, GROUPS, SmallU32, StageSlots, StoreCache, bind_group, bind_group_raw, recycle_pass_keep, set_immediates};
use super::derive::Use;
use super::encode::Rec;
use super::layout::{COMPUTE, Counts, GroupRaw, LayoutRaw, PipelineLayout};
use super::pipeline::{make_state_with_builtin_retry, report_pipeline_error, resolve_or_derive_layout};
use super::resource::MetalBuffer;
use super::shader::{ResourceBinding, ShaderStage, Stage, compile};
use super::store::SWAPS;
use super::submit::Keep;
use super::{Obj, Shared, query, send_sync};

pub(crate) struct ComputePipeline {
    pub(super) shared: Arc<Shared>,
    pub(super) raw: Arc<ComputeRaw>,
}

pub(crate) struct ComputeRaw {
    /// `None` when pipeline creation failed inside an active wgpu error scope: passes skip it.
    pub(super) state: Option<Obj<dyn MTLComputePipelineState>>,
    pub(super) layout: Arc<LayoutRaw>,
    /// The `(binding, array_index)` storage entries whose sizes the shader reads, in order.
    pub(super) sized: Vec<(ResourceBinding, u32)>,
    /// Byte lengths of each `var<workgroup>` parameter, rounded up to Metal's 16-byte alignment.
    pub(super) workgroup_memory: Box<[u32]>,
    pub(super) workgroup: MTLSize,
}
send_sync!(ComputeRaw);

pub(super) fn create(shared: &Arc<Shared>, desc: &wgpu::ComputePipelineDescriptor<'_>) -> ComputePipeline {
    let label = desc.label.unwrap_or("compute pipeline");
    let stage = Stage { module: desc.module, entry: desc.entry_point, constants: desc.compilation_options.constants, kind: ShaderStage::Compute };
    // A layout derived from the shaders can fail like the pipeline: both go to the error scope.
    let built = resolve_or_derive_layout(shared, desc.layout, [Use { module: desc.module, entry: desc.entry_point, kind: ShaderStage::Compute }]).and_then(|layout| {
        let Some(layout) = layout else { return Ok(None) };
        let mut cs = compile(shared, &stage, &layout, COMPUTE, false)?;
        let d = MTLComputePipelineDescriptor::new();
        d.setComputeFunction(Some(&cs.function));
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
        let state = make_state_with_builtin_retry(
            shared, desc.cache, cs.from_builtin,
            |archives| d.setBinaryArchives(Some(archives)),
            |archive| archive.addComputePipelineFunctionsWithDescriptor_error(&d).is_ok(),
            |options| shared.device.newComputePipelineStateWithDescriptor_options_reflection_error(&d, options, None),
            || { cs = compile(shared, &stage, &layout, COMPUTE, false)?; d.setComputeFunction(Some(&cs.function)); Ok(()) },
        )?;
        Ok(Some((state, cs, layout)))
    });
    // As render pipelines do: an error scope catches the failure, else it panics.
    let (state, sized, workgroup_memory, workgroup, layout) = match built {
        Ok(Some((state, cs, layout))) => {
            let [x, y, z] = cs.workgroup.map(|n| n as usize);
            let workgroup_memory = cs.workgroup_memory.into_iter().map(|size| size.next_multiple_of(16)).collect();
            (Some(state), cs.sized, workgroup_memory, MTLSize { width: x, height: y, depth: z }, layout)
        }
        Ok(None) => (None, Vec::new(), Box::default(), MTLSize { width: 1, height: 1, depth: 1 }, PipelineLayout::empty()),
        Err(error) => {
            report_pipeline_error(shared, label, error);
            (None, Vec::new(), Box::default(), MTLSize { width: 1, height: 1, depth: 1 }, PipelineLayout::empty())
        }
    };
    ComputePipeline { shared: shared.clone(), raw: Arc::new(ComputeRaw { state, layout, sized, workgroup_memory, workgroup }) }
}

impl ComputePipelineInterface for ComputePipeline {
    fn get_bind_group_layout(&self, index: u32) -> DispatchBindGroupLayout {
        self.raw.layout.group(&self.shared, index)
    }
}

/// Opens a Metal render or compute command encoder on `rec`, recycling `keep` and poisoning `rec`
/// (or capturing into an active error scope) if command-buffer or encoder creation fails.
pub(super) fn open_pass_encoder<T>(
    rec: &Mutex<Rec>, shared: &Shared, keep: Keep, label: Option<&str>, kind: &str, drawable: bool,
    make: impl FnOnce(&ProtocolObject<dyn MTLCommandBuffer>) -> Option<T>,
) -> Option<(T, Keep)> {
    let open = {
        let mut guard = rec.lock();
        match guard.pass_buffer() {
            None => Err(Some(guard.take_dispatch_lost())),
            Some(cb) => match make(cb) {
                Some(raw) => { guard.drawable |= drawable; Ok(raw) }
                None => Err(None),
            },
        }
    };
    match open {
        Ok(raw) => Some((raw, keep)),
        Err(Some(dispatch)) => { shared.recycle(keep); if let Some(s) = dispatch { s.dispatch(); } None }
        Err(None) => {
            shared.recycle(keep);
            let fallback = format!("{kind} pass");
            let msg = format!("{}: Metal could not create a {kind} command encoder", label.unwrap_or(&fallback));
            if !shared.capture_any_error(msg.clone()) {
                let dispatch = { let mut g = rec.lock(); g.poison(&msg); g.take_dispatch_lost() };
                if let Some(s) = dispatch { s.dispatch(); }
            }
            None
        }
    }
}

/// Bind-group, `_mslBufferSizes`, immediate-data, and buffer-swap tracking shared by render and
/// compute passes.
#[derive(Debug)]
pub(super) struct PassBindings {
    groups: [BoundGroup; GROUPS],
    store_cache: StoreCache,
    /// Groups to apply at the next draw or dispatch, a bit each.
    dirty: u32,
    sizes_dirty: bool,
    sizes_scratch: SmallU32,
    immediates: Vec<u8>,
    immediates_dirty: bool,
    /// `SWAPS` when buffers were last bound: a swap since may have moved a bound buffer.
    swaps: u64,
}

impl PassBindings {
    pub(super) fn new() -> Self {
        Self {
            groups: Default::default(),
            store_cache: StoreCache::default(),
            dirty: 0,
            sizes_dirty: false,
            sizes_scratch: SmallU32::default(),
            immediates: Vec::new(),
            immediates_dirty: false,
            swaps: SWAPS.load(Ordering::Acquire),
        }
    }
    pub(super) fn swaps_unchanged(&self) -> bool { SWAPS.load(Ordering::Acquire) == self.swaps }
    fn bound(&self) -> u32 { self.groups.iter().enumerate().filter(|(_, g)| g.group.is_some()).fold(0, |m, (i, _)| m | 1 << i) }
    /// Advances `swaps` if any buffer storage swapped since the last check, invalidating cached
    /// resolved buffers and marking bound groups dirty.
    pub(super) fn sync_swaps(&mut self) -> bool {
        let swaps = SWAPS.load(Ordering::Acquire);
        if swaps == self.swaps { return false }
        self.swaps = swaps;
        self.store_cache.clear();
        for g in &mut self.groups { g.invalidate_buffers(); }
        self.dirty = self.bound();
        true
    }
    pub(super) fn on_pipeline_change(&mut self, relayout: bool, immediate_size: u32) {
        if relayout {
            self.dirty = self.bound();
            // Zeroed for a new layout, as wgpu-core does.
            self.immediates.clear();
            self.immediates.resize(immediate_size as usize, 0);
            self.immediates_dirty = true;
        }
        self.sizes_dirty = true;
    }
    pub(super) fn reset(&mut self) {
        for g in &mut self.groups { g.clear(); }
        self.store_cache.clear();
        self.dirty = 0;
        self.sizes_dirty = false;
        self.immediates.clear();
        self.immediates_dirty = false;
    }
    pub(super) fn set_bind_group(&mut self, rec: &Mutex<Rec>, keep: &mut Keep, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        bind_group(rec, &mut self.groups, keep, &mut self.dirty, index, group, offsets);
    }
    pub(super) fn set_bind_group_raw(&mut self, rec: &Mutex<Rec>, keep: &mut Keep, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[wgpu::DynamicOffset]) {
        bind_group_raw(rec, &mut self.groups, keep, &mut self.dirty, index, group, offsets);
    }
    pub(super) fn set_immediates(&mut self, offset: u32, data: &[u8]) { set_immediates(&mut self.immediates, &mut self.immediates_dirty, offset, data); }
    pub(super) fn flush<S>(
        &mut self, layout: &LayoutRaw, keep: &mut Keep, state: &mut S,
        mut apply_group: impl FnMut(&mut BoundGroup, &mut StoreCache, &[Counts; 3], &mut Keep, &mut S) -> bool,
        upload_sizes: impl FnOnce(&[BoundGroup], &mut SmallU32, &mut Keep, &mut S) -> bool,
        upload_immediates: impl FnOnce(&[u8], &mut S),
    ) -> bool {
        if (0..layout.bases.len().min(GROUPS)).any(|i| self.groups[i].group.as_ref().is_some_and(|g| g.invalid)) { return false }
        while self.dirty != 0 {
            let index = self.dirty.trailing_zeros() as usize;
            let bit = 1u32 << index;
            let Some(bases) = layout.bases.get(index) else { self.dirty &= !bit; continue };
            if self.groups[index].group.is_none() { self.dirty &= !bit; continue }
            if !apply_group(&mut self.groups[index], &mut self.store_cache, bases, keep, state) { return false }
            self.dirty &= !bit;
            self.sizes_dirty = true;
        }
        if std::mem::take(&mut self.sizes_dirty) && !upload_sizes(&self.groups, &mut self.sizes_scratch, keep, state) { return false }
        // No more than the layout declares, whatever `set_immediates` wrote past it.
        let immediates = &self.immediates[..self.immediates.len().min(layout.immediates as usize)];
        if std::mem::take(&mut self.immediates_dirty) && !immediates.is_empty() { upload_immediates(immediates, state); }
        true
    }
}

pub(crate) struct MetalComputePass {
    rec: Arc<Mutex<Rec>>,
    /// `None` when timestamp query set was invalid or Metal returned `nil` for the encoder.
    raw: Option<Obj<dyn MTLComputeCommandEncoder>>,
    keep: Keep,
    pipeline: Option<Arc<ComputeRaw>>,
    bindings: PassBindings,
    slots: StageSlots,
}
send_sync!(MetalComputePass);
super::shader::debug_stub!(ComputePipeline, ComputeRaw, MetalComputePass);

impl MetalComputePass {
    fn new(rec: Arc<Mutex<Rec>>, raw: Option<Obj<dyn MTLComputeCommandEncoder>>, keep: Keep) -> Self {
        MetalComputePass { rec, raw, keep, pipeline: None, bindings: PassBindings::new(), slots: StageSlots::default() }
    }

    pub(super) fn begin(rec: Arc<Mutex<Rec>>, desc: &wgpu::ComputePassDescriptor<'_>) -> Self {
        let shared = rec.lock().shared_arc();
        let d = MTLComputePassDescriptor::new();
        let mut keep = shared.keep_list();
        if !query::attach_compute_timestamps(&shared, &d, &mut keep, desc.timestamp_writes.as_ref()) {
            shared.recycle(keep);
            return Self::new(rec, None, Keep::default());
        }
        if !super::clear::flush_pass_pending_discards(&rec, |_, _| false) {
            shared.recycle(keep);
            return Self::new(rec, None, Keep::default());
        }
        let Some((raw, keep)) = open_pass_encoder(&rec, &shared, keep, desc.label, "compute", false, |cb| {
            shared.compute_encoder(cb, &d)
        }) else {
            return Self::new(rec, None, Keep::default());
        };
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(desc.label.unwrap_or("rune metal compute pass"))));
        Self::new(rec, Some(raw), keep)
    }

    /// Direct zero-vtable compute pass opener forwarding timestamp_writes for metal::exports.
    pub(super) fn begin_direct(
        rec: Arc<Mutex<Rec>>,
        label: Option<&str>,
        timestamp_writes: Option<(&query::QuerySet, Option<u32>, Option<u32>)>,
    ) -> Self {
        let shared = rec.lock().shared_arc();
        let d = MTLComputePassDescriptor::new();
        let mut keep = shared.keep_list();
        if !query::attach_compute_timestamps_direct(&shared, &d, &mut keep, timestamp_writes) {
            shared.recycle(keep);
            return Self::new(rec, None, Keep::default());
        }
        if !super::clear::flush_pass_pending_discards(&rec, |_, _| false) {
            shared.recycle(keep);
            return Self::new(rec, None, Keep::default());
        }
        let Some((raw, keep)) = open_pass_encoder(&rec, &shared, keep, label, "compute", false, |cb| {
            shared.compute_encoder(cb, &d)
        }) else {
            return Self::new(rec, None, Keep::default());
        };
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(label.unwrap_or("rune metal compute pass"))));
        Self::new(rec, Some(raw), keep)
    }

    /// Applies what changed since the last dispatch against the bound pipeline. Returns `false`
    /// when the pass or any bound group required by the pipeline is invalid.
    fn flush(&mut self) -> bool {
        self.bindings.sync_swaps();
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return false };
        let layout = &pipeline.layout;
        let rec = &self.rec;
        self.bindings.flush(
            layout,
            &mut self.keep,
            &mut self.slots,
            |bound, store_cache, bases, keep, slots| {
                if !bound.ensure_buffers(COMPUTE..COMPUTE + 1, store_cache) { return false }
                let Some(group) = bound.group.as_deref() else { return false };
                let offsets = bound.offsets.as_slice();
                if offsets.len() != group.dynamic_count {
                    rec.lock().shared_arc().report(
                        wgpu::ErrorFilter::Validation,
                        format!(
                            "compute pass: bind group expects {} dynamic offsets, got {}",
                            group.dynamic_count,
                            offsets.len(),
                        ),
                    );
                    return false;
                }
                let mut buffers = bound.resolved_buffers().iter();
                let base = bases[COMPUTE];
                let binds = &group.stages[COMPUTE];
                // SAFETY: slots come from the pipeline layout the shader was compiled against, and the
                // resources stay alive in the pass's keep list.
                unsafe {
                    for b in &binds.buffers {
                        let Some(buffer) = buffers.next() else { return false };
                        let dyn_off = match b.dynamic {
                            Some(i) => match offsets.get(i) { Some(&v) => u64::from(v), None => return false },
                            None => 0,
                        };
                        let Some(offset) = b.offset.checked_add(dyn_off).and_then(|o| usize::try_from(o).ok()) else { return false };
                        let at = usize::from(base.buffers + b.slot);
                        let addr = Retained::as_ptr(&buffer.raw).cast::<()>().addr();
                        if slots.bind_buffer(at, addr, offset) {
                            enc.setBuffer_offset_atIndex(Some(&buffer.raw), offset, at);
                            keep.retain(buffer);
                        }
                    }
                    for (slot, texture) in &binds.textures {
                        let at = usize::from(base.textures + slot);
                        let addr = Retained::as_ptr(texture).cast::<()>().addr();
                        if slots.bind_texture(at, addr) {
                            enc.setTexture_atIndex(Some(texture), at);
                        }
                    }
                    for (slot, sampler) in &binds.samplers {
                        let at = usize::from(base.samplers + slot);
                        let addr = Retained::as_ptr(sampler).cast::<()>().addr();
                        if slots.bind_sampler(at, addr) {
                            enc.setSamplerState_atIndex(Some(sampler), at);
                        }
                    }
                }
                if !binds.arg_buffers.is_empty() || !group.indirect_resources.is_empty() {
                    for (slot, _) in &binds.arg_buffers {
                        slots.invalidate_buffer(usize::from(base.buffers + slot));
                    }
                    super::arg_buffer::apply_compute(enc, base.buffers, &binds.arg_buffers, &group.indirect_resources);
                }
                #[cfg(feature = "metal-ray-query")]
                {
                    for (slot, _) in &binds.acceleration_structures {
                        slots.invalidate_buffer(usize::from(base.buffers + slot));
                    }
                    super::ray_query::apply_compute(rec, enc, group, base.buffers, keep)
                }
                #[cfg(not(feature = "metal-ray-query"))]
                {
                    let _ = (rec, keep);
                    true
                }
            },
            |groups, scratch, keep, slots| {
                let Some(slot) = layout.stages[COMPUTE].sizes_buffer else { return true };
                if pipeline.sized.is_empty() { return true }
                slots.invalidate_buffer(usize::from(slot));
                super::arg_buffer::upload_compute_sizes(rec, enc, slot, groups, &pipeline.sized, scratch, keep)
            },
            |immediates, slots| {
                if let Some(slot) = layout.stages[COMPUTE].immediates_buffer {
                    slots.invalidate_buffer(usize::from(slot));
                    super::arg_buffer::set_compute_bytes(enc, immediates, usize::from(slot));
                }
            },
        )
    }
}

impl MetalComputePass {
    pub(super) fn set_pipeline_direct(&mut self, pipeline: &ComputePipeline) {
        let Some(enc) = &self.raw else { return };
        let next = &pipeline.raw;
        if self.pipeline.as_ref().is_some_and(|p| Arc::ptr_eq(p, next)) { return }
        let Some(state) = &next.state else {
            self.pipeline = None;
            return;
        };
        let relayout = self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout));
        enc.setComputePipelineState(state);
        for (index, &size) in next.workgroup_memory.iter().enumerate() {
            // SAFETY: `index` and 16-byte-aligned `size` match the `threadgroup` arguments.
            unsafe { enc.setThreadgroupMemoryLength_atIndex(size as usize, index) };
        }
        self.bindings.on_pipeline_change(relayout, next.layout.immediates);
        self.keep.retain(next);
        self.pipeline = Some(Arc::clone(next));
    }

    pub(super) fn set_bind_group_direct(&mut self, index: u32, group: Option<&Arc<GroupRaw>>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_some() {
            self.bindings.set_bind_group_raw(&self.rec, &mut self.keep, index, group, offsets);
        }
    }

    pub(super) fn set_immediates_direct(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_some() { self.bindings.set_immediates(offset, data); }
    }

    pub(super) fn dispatch_workgroups_direct(&mut self, x: u32, y: u32, z: u32) {
        if x == 0 || y == 0 || z == 0 || !self.flush() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let groups = MTLSize { width: x as usize, height: y as usize, depth: z as usize };
        enc.dispatchThreadgroups_threadsPerThreadgroup(groups, pipeline.workgroup);
    }

    pub(super) fn dispatch_workgroups_indirect_direct(&mut self, buffer: &MetalBuffer, indirect_offset: wgpu::BufferAddress) {
        if self.raw.is_none() { return }
        let shared = self.rec.lock().shared_arc();
        let validated = (|| -> Result<Option<(_, usize)>, String> {
            if !shared.supports_indirect { return Err("dispatch_workgroups_indirect: Metal device does not support indirect dispatch execution".into()) }
            if buffer.shared.device_id() != shared.device_id() { return Err("dispatch_workgroups_indirect: indirect buffer belongs to a different device".into()) }
            let Some(raw) = buffer.raw() else { return Ok(None) };
            crate::indirect::validate_dispatch(buffer.usage, indirect_offset, raw.size).map(|offset| Some((raw, offset)))
        })();
        let (raw, offset) = match validated {
            Ok(Some(v)) => v,
            Ok(None) => return,
            Err(error) => return shared.report(wgpu::ErrorFilter::Validation, error),
        };
        if !self.flush() { return }
        let (Some(enc), Some(workgroup)) = (&self.raw, self.pipeline.as_ref().map(|p| p.workgroup)) else { return };
        // SAFETY: `offset` is 4-byte aligned and `offset..offset + 12` fits within `raw.size`.
        unsafe { enc.dispatchThreadgroupsWithIndirectBuffer_indirectBufferOffset_threadsPerThreadgroup(&raw.raw, offset, workgroup) };
        self.keep.push(raw);
    }
}

impl Drop for MetalComputePass {
    fn drop(&mut self) {
        if let Some(raw) = &self.raw { raw.endEncoding(); }
        recycle_pass_keep(&self.rec, &mut self.keep);
    }
}

impl ComputePassInterface for MetalComputePass {
    fn set_pipeline(&mut self, pipeline: &DispatchComputePipeline) {
        let Some(enc) = &self.raw else { return };
        let next = &pipeline.as_custom::<ComputePipeline>().expect("a Metal compute pipeline").raw;
        if self.pipeline.as_ref().is_some_and(|p| Arc::ptr_eq(p, next)) { return }
        // A pipeline an error scope caught has no state: the pass dispatches nothing until a
        // valid one is set, as wgpu-core invalidates the pass.
        let Some(state) = &next.state else {
            self.pipeline = None;
            return;
        };
        let relayout = self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout));
        enc.setComputePipelineState(state);
        for (index, &size) in next.workgroup_memory.iter().enumerate() {
            // SAFETY: `index` and 16-byte-aligned `size` match the `threadgroup` arguments Naga
            // emitted for this compute function.
            unsafe { enc.setThreadgroupMemoryLength_atIndex(size as usize, index) };
        }
        self.bindings.on_pipeline_change(relayout, next.layout.immediates);
        self.keep.retain(next);
        self.pipeline = Some(Arc::clone(next));
    }
    fn set_bind_group(&mut self, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_some() { self.bindings.set_bind_group(&self.rec, &mut self.keep, index, group, offsets); }
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_some() { self.bindings.set_immediates(offset, data); }
    }
    fn insert_debug_marker(&mut self, _: &str) {}
    fn push_debug_group(&mut self, _: &str) {}
    fn pop_debug_group(&mut self) {}
    fn write_timestamp(&mut self, set: &DispatchQuerySet, query_index: u32) {
        query::encode_compute_pass_timestamp(&self.rec, self.raw.as_deref(), &mut self.keep, set, query_index);
    }
    fn begin_pipeline_statistics_query(&mut self, _: &DispatchQuerySet, _: u32) { super::unsupported_call!(self.rec.lock().shared_arc(), "query sets") }
    fn end_pipeline_statistics_query(&mut self) { super::unsupported_call!(self.rec.lock().shared_arc(), "query sets") }
    fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        if x == 0 || y == 0 || z == 0 || !self.flush() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let groups = MTLSize { width: x as usize, height: y as usize, depth: z as usize };
        enc.dispatchThreadgroups_threadsPerThreadgroup(groups, pipeline.workgroup);
    }
    fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &DispatchBuffer, indirect_offset: wgpu::BufferAddress) {
        if self.raw.is_none() { return }
        let shared = self.rec.lock().shared_arc();
        let validated = (|| -> Result<Option<(_, usize)>, String> {
            if !shared.supports_indirect { return Err("dispatch_workgroups_indirect: Metal device does not support indirect dispatch execution".into()) }
            let Some(buffer) = indirect_buffer.as_custom::<MetalBuffer>() else { return Err("dispatch_workgroups_indirect: buffer does not belong to Rune's Metal backend".into()) };
            if buffer.shared.device_id() != shared.device_id() { return Err("dispatch_workgroups_indirect: indirect buffer belongs to a different device".into()) }
            let Some(raw) = buffer.raw() else { return Ok(None) };
            crate::indirect::validate_dispatch(buffer.usage, indirect_offset, raw.size).map(|offset| Some((raw, offset)))
        })();
        let (raw, offset) = match validated {
            Ok(Some(v)) => v,
            Ok(None) => return,
            Err(error) => return shared.report(wgpu::ErrorFilter::Validation, error),
        };
        if !self.flush() { return }
        let (Some(enc), Some(workgroup)) = (&self.raw, self.pipeline.as_ref().map(|p| p.workgroup)) else { return };
        // SAFETY: `offset` is 4-byte aligned and `offset..offset + 12` fits within `raw.size`
        // (validated above), `raw` stays alive in `self.keep` until the command buffer completes,
        // and `workgroup` matches the bound compute pipeline's entry point.
        unsafe { enc.dispatchThreadgroupsWithIndirectBuffer_indirectBufferOffset_threadsPerThreadgroup(&raw.raw, offset, workgroup) };
        self.keep.push(raw);
    }
    fn transition_resources<'a>(&mut self, _: &mut dyn Iterator<Item = wgpu::wgt::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = wgpu::wgt::TextureTransition<&'a DispatchTextureView>>) {}
}
