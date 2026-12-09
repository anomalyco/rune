//! Compute pipelines and passes. As in render passes, bind groups apply at the next dispatch
//! against the pipeline bound then, and the sizes buffer and immediates travel as inline bytes.
//! A pass's timestamp writes sample at its start and end.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{MTLBinaryArchive, MTLCommandEncoder, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLComputePipelineDescriptor, MTLComputePipelineState, MTLDevice, MTLPipelineOption, MTLSize};
use parking_lot::Mutex;
use wgpu::custom::*;
use wgpu::naga;

use super::cache::PipelineCache;
use super::derive::{self, Use};
use super::encode::Rec;
use super::layout::{COMPUTE, LayoutRaw, PipelineLayout};
use super::pass::{BoundGroup, GROUPS, SmallU32, bind_group, recycle_pass_keep, set_immediates};
use super::resource::MetalBuffer;
use super::shader::{CompileError, Stage, compile};
use super::store::SWAPS;
use super::submit::Keep;
use super::{Obj, Shared, query, send_sync};

#[derive(Debug)]
pub(crate) struct ComputePipeline {
    shared: Arc<Shared>,
    pub(super) raw: Arc<ComputeRaw>,
}

#[derive(Debug)]
pub(crate) struct ComputeRaw {
    /// `None` when pipeline creation failed inside an active wgpu error scope: passes skip it.
    state: Option<Obj<dyn MTLComputePipelineState>>,
    layout: Arc<LayoutRaw>,
    /// The `(binding, array_index)` storage entries whose sizes the shader reads, in order.
    sized: Vec<(naga::ResourceBinding, u32)>,
    /// Byte lengths of each `var<workgroup>` parameter, rounded up to Metal's 16-byte alignment.
    workgroup_memory: Box<[u32]>,
    workgroup: MTLSize,
}
send_sync!(ComputeRaw);

pub(super) fn create(shared: &Arc<Shared>, desc: &wgpu::ComputePipelineDescriptor<'_>) -> ComputePipeline {
    let label = desc.label.unwrap_or("compute pipeline");
    // A layout derived from the shaders can fail like the pipeline: both go to the error scope.
    let layout = match desc.layout {
        Some(layout) => match layout.as_custom::<PipelineLayout>() {
            Some(pl) if pl.raw.invalid => {
                return ComputePipeline {
                    shared: shared.clone(),
                    raw: Arc::new(ComputeRaw {
                        state: None,
                        layout: PipelineLayout::empty(),
                        sized: Vec::new(),
                        workgroup_memory: Box::default(),
                        workgroup: MTLSize { width: 1, height: 1, depth: 1 },
                    }),
                };
            }
            Some(pl) => Ok(pl.raw.clone()),
            None => Err("pipeline layout does not belong to Rune's Metal backend".into()),
        },
        None => derive::layout(&[Use { module: desc.module, entry: desc.entry_point, kind: naga::ShaderStage::Compute }], shared.device_features, shared.binding_array_limits, shared.ray_query_limits),
    };
    let stage = Stage { module: desc.module, entry: desc.entry_point, constants: desc.compilation_options.constants,
        kind: naga::ShaderStage::Compute };
    let built = layout.map_err(CompileError::Validation).and_then(|layout| compile(shared, &stage, &layout, COMPUTE, false).and_then(|mut cs| {
        let d = MTLComputePipelineDescriptor::new();
        d.setComputeFunction(Some(&cs.function));
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
        let make_state = || {
            let make = |options| shared.device.newComputePipelineStateWithDescriptor_options_reflection_error(&d, options, None);
            match PipelineCache::of(desc.cache) {
                Some(cache) => cache.make(|archives| d.setBinaryArchives(Some(archives)), |archive| archive.addComputePipelineFunctionsWithDescriptor_error(&d).is_ok(), make),
                None => make(MTLPipelineOption::empty()),
            }.map_err(|e| CompileError::Internal(e.localizedDescription().to_string()))
        };
        let state = match make_state() {
            Ok(state) => state,
            Err(CompileError::Internal(err)) if cs.from_builtin => {
                shared.disable_builtin();
                cs = compile(shared, &stage, &layout, COMPUTE, false)?;
                d.setComputeFunction(Some(&cs.function));
                make_state().map_err(|retry_err| match retry_err {
                    CompileError::Validation(msg) => CompileError::Validation(msg),
                    CompileError::Internal(msg) => CompileError::Internal(format!("{msg} (after builtin metallib failed: {err})")),
                })?
            }
            Err(err) => return Err(err),
        };
        Ok((state, cs, layout))
    }));
    // As render pipelines do: an error scope catches the failure, else it panics.
    let (state, sized, workgroup_memory, workgroup, layout) = match built {
        Ok((state, cs, layout)) => {
            let [x, y, z] = cs.workgroup.map(|n| n as usize);
            let workgroup_memory = cs.workgroup_memory.into_iter().map(|size| size.next_multiple_of(16)).collect();
            (Some(state), cs.sized, workgroup_memory, MTLSize { width: x, height: y, depth: z }, layout)
        }
        Err(error) => {
            let (is_validation, text) = match error {
                CompileError::Validation(msg) => (true, msg),
                CompileError::Internal(msg) => (false, msg),
            };
            let msg = format!("{label}: {text}");
            if is_validation || !shared.capture_error(wgpu::ErrorFilter::Internal, msg.clone()) {
                shared.report(wgpu::ErrorFilter::Validation, msg);
            }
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

#[derive(Debug)]
pub(crate) struct MetalComputePass {
    rec: Arc<Mutex<Rec>>,
    /// `None` when timestamp query set was invalid or Metal returned `nil` for the encoder.
    raw: Option<Obj<dyn MTLComputeCommandEncoder>>,
    keep: Keep,
    pipeline: Option<Arc<ComputeRaw>>,
    groups: [BoundGroup; GROUPS],
    /// Groups to apply at the next dispatch, a bit each.
    dirty: u32,
    sizes_dirty: bool,
    sizes_scratch: SmallU32,
    immediates: Vec<u8>,
    immediates_dirty: bool,
    /// `SWAPS` when buffers were last bound: a swap since may have moved a bound buffer.
    swaps: u64,
}
send_sync!(MetalComputePass);

impl MetalComputePass {
    fn new(rec: Arc<Mutex<Rec>>, raw: Option<Obj<dyn MTLComputeCommandEncoder>>, keep: Keep) -> Self {
        MetalComputePass {
            rec, raw, keep, pipeline: None, groups: Default::default(), dirty: 0, sizes_dirty: false,
            sizes_scratch: SmallU32::default(), immediates: Vec::new(), immediates_dirty: false,
            swaps: SWAPS.load(Ordering::Relaxed),
        }
    }

    pub(super) fn begin(rec: Arc<Mutex<Rec>>, desc: &wgpu::ComputePassDescriptor<'_>) -> Self {
        let shared = rec.lock().shared_arc();
        let d = MTLComputePassDescriptor::new();
        let mut keep = shared.keep_list();
        if !query::attach_compute_timestamps(&shared, &d, &mut keep, desc.timestamp_writes.as_ref()) {
            shared.recycle(keep);
            return Self::new(rec, None, Keep::default());
        }
        let open = {
            let mut guard = rec.lock();
            match guard.pass_buffer() {
                None => Err(Some(guard.take_dispatch_lost())),
                Some(cb) => shared.compute_encoder(cb, &d).ok_or(None),
            }
        };
        let raw = match open {
            Ok(raw) => raw,
            Err(Some(dispatch)) => {
                shared.recycle(keep);
                if let Some(s) = dispatch { s.dispatch(); }
                return Self::new(rec, None, Keep::default());
            }
            Err(None) => {
                shared.recycle(keep);
                let msg = format!("{}: Metal could not create a compute command encoder", desc.label.unwrap_or("compute pass"));
                if !shared.capture_any_error(msg.clone()) {
                    let dispatch = { let mut g = rec.lock(); g.poison(&msg); g.take_dispatch_lost() };
                    if let Some(s) = dispatch { s.dispatch(); }
                }
                return Self::new(rec, None, Keep::default());
            }
        };
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(desc.label.unwrap_or("rune metal compute pass"))));
        Self::new(rec, Some(raw), keep)
    }

    fn bound(&self) -> u32 { self.groups.iter().enumerate().filter(|(_, g)| g.group.is_some()).fold(0, |m, (i, _)| m | 1 << i) }

    /// Applies what changed since the last dispatch against the bound pipeline. Returns `false`
    /// when the pass or any bound group required by the pipeline is invalid.
    fn flush(&mut self) -> bool {
        let swaps = SWAPS.load(Ordering::Relaxed);
        if swaps != self.swaps {
            self.swaps = swaps;
            self.dirty = self.bound();
        }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return false };
        let layout = &pipeline.layout;
        if (0..layout.bases.len().min(GROUPS)).any(|i| self.groups[i].group.as_ref().is_some_and(|g| g.invalid)) {
            return false;
        }
        while self.dirty != 0 {
            let index = self.dirty.trailing_zeros() as usize;
            self.dirty &= self.dirty - 1;
            let (Some(group), Some(bases)) = (&self.groups[index].group, layout.bases.get(index)) else { continue };
            let offsets = self.groups[index].offsets.as_slice();
            let base = bases[COMPUTE];
            let binds = &group.stages[COMPUTE];
            // SAFETY: slots come from the pipeline layout the shader was compiled against, and the
            // resources stay alive in the pass's keep list.
            unsafe {
                for b in &binds.buffers {
                    let Some(buffer) = b.store.current() else { return false };
                    let offset = (b.offset + b.dynamic.map_or(0, |i| u64::from(offsets[i]))) as usize;
                    enc.setBuffer_offset_atIndex(Some(&buffer.raw), offset, usize::from(base.buffers + b.slot));
                    self.keep.push(buffer);
                }
                for (slot, texture) in &binds.textures { enc.setTexture_atIndex(Some(texture), usize::from(base.textures + slot)); }
                for (slot, sampler) in &binds.samplers { enc.setSamplerState_atIndex(Some(sampler), usize::from(base.samplers + slot)); }
            }
            super::arg_buffer::apply_compute(enc, base.buffers, &binds.arg_buffers, &group.indirect_resources);
            if !super::ray_query::apply_compute(&self.rec, enc, group, base.buffers, &mut self.keep) {
                return false;
            }
            self.sizes_dirty = true;
        }
        if std::mem::take(&mut self.sizes_dirty) && let Some(slot) = layout.stages[COMPUTE].sizes_buffer && !pipeline.sized.is_empty()
            && !super::arg_buffer::upload_compute_sizes(&self.rec, enc, slot, &self.groups, &pipeline.sized, &mut self.sizes_scratch, &mut self.keep)
        {
            return false;
        }
        // No more than the layout declares, whatever `set_immediates` wrote past it.
        let immediates = &self.immediates[..self.immediates.len().min(layout.immediates as usize)];
        if std::mem::take(&mut self.immediates_dirty) && !immediates.is_empty()
            && let Some(slot) = layout.stages[COMPUTE].immediates_buffer {
            bytes(enc, immediates, slot);
        }
        true
    }
}

/// Sets `data` inline at buffer `slot`.
fn bytes<T: Copy>(raw: &Obj<dyn MTLComputeCommandEncoder>, data: &[T], slot: u8) {
    // SAFETY: Metal copies the bytes before returning.
    unsafe { raw.setBytes_length_atIndex(NonNull::from(data).cast(), std::mem::size_of_val(data), slot as usize) }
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
        if self.pipeline.as_ref().is_none_or(|p| !Arc::ptr_eq(&p.layout, &next.layout)) {
            self.dirty = self.bound();
            // Zeroed for a new layout, as wgpu-core does.
            self.immediates.clear();
            self.immediates.resize(next.layout.immediates as usize, 0);
            self.immediates_dirty = true;
        }
        enc.setComputePipelineState(state);
        for (index, &size) in next.workgroup_memory.iter().enumerate() {
            // SAFETY: `index` and 16-byte-aligned `size` match the `threadgroup` arguments Naga
            // emitted for this compute function.
            unsafe { enc.setThreadgroupMemoryLength_atIndex(size as usize, index) };
        }
        self.sizes_dirty = true;
        self.keep.push(next.clone());
        self.pipeline = Some(next.clone());
    }
    fn set_bind_group(&mut self, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_none() { return }
        bind_group(&self.rec, &mut self.groups, &mut self.keep, &mut self.dirty, index, group, offsets);
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if self.raw.is_none() { return }
        set_immediates(&mut self.immediates, &mut self.immediates_dirty, offset, data);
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
        if !shared.supports_indirect {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "dispatch_workgroups_indirect: Metal device does not support indirect dispatch execution".into(),
            );
            return;
        }
        let Some(buffer) = indirect_buffer.as_custom::<MetalBuffer>() else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "dispatch_workgroups_indirect: buffer does not belong to Rune's Metal backend".into(),
            );
            return;
        };
        if buffer.shared.device_id() != shared.device_id() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "dispatch_workgroups_indirect: indirect buffer belongs to a different device".into(),
            );
            return;
        }
        let Some(raw) = buffer.raw() else { return };
        let offset = match crate::indirect::validate_dispatch(buffer.usage, indirect_offset, raw.size) {
            Ok(offset) => offset,
            Err(error) => {
                shared.report(wgpu::ErrorFilter::Validation, error);
                return;
            }
        };
        if !self.flush() { return }
        let (Some(enc), Some(workgroup)) = (&self.raw, self.pipeline.as_ref().map(|p| p.workgroup)) else { return };
        // SAFETY: `offset` is 4-byte aligned and `offset..offset + 12` fits within `raw.size`
        // (validated above), `raw` stays alive in `self.keep` until the command buffer completes,
        // and `workgroup` matches the bound compute pipeline's entry point.
        unsafe {
            enc.dispatchThreadgroupsWithIndirectBuffer_indirectBufferOffset_threadsPerThreadgroup(
                &raw.raw,
                offset,
                workgroup,
            );
        }
        self.keep.push(raw);
    }
    fn transition_resources<'a>(&mut self, _: &mut dyn Iterator<Item = wgpu::wgt::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = wgpu::wgt::TextureTransition<&'a DispatchTextureView>>) {}
}
