//! Compute pipelines and passes. As in render passes, bind groups apply at the next dispatch
//! against the pipeline bound then, and the sizes buffer and immediates travel as inline bytes.
//! A pass's timestamp writes sample at its start and end.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{MTLBinaryArchive, MTLCommandBuffer, MTLCommandEncoder, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLComputePipelineDescriptor, MTLComputePipelineState, MTLDevice, MTLPipelineOption, MTLSize};
use objc2::rc::autoreleasepool;
use parking_lot::Mutex;
use wgpu::custom::*;
use wgpu::naga;

use crate::lazy_init::Event;
use super::cache::PipelineCache;
use super::derive::{self, Use};
use super::encode::Rec;
use super::layout::{COMPUTE, LayoutRaw, PipelineLayout};
use super::pass::{BoundGroup, SmallU32};
use super::resource::MetalBuffer;
use super::shader::{Stage, compile};
use super::store::SWAPS;
use super::submit::Keep;
use super::{Obj, Shared, query, send_sync};

const GROUPS: usize = 8;

#[derive(Debug)]
pub(crate) struct ComputePipeline {
    pub(super) raw: Arc<ComputeRaw>,
}

#[derive(Debug)]
pub(crate) struct ComputeRaw {
    /// `None` when pipeline creation failed inside an active wgpu error scope: passes skip it.
    state: Option<Obj<dyn MTLComputePipelineState>>,
    layout: Arc<LayoutRaw>,
    /// The storage bindings whose sizes the shader reads, in order.
    sized: Vec<naga::ResourceBinding>,
    /// Byte lengths of each `var<workgroup>` parameter, rounded up to Metal's 16-byte alignment.
    workgroup_memory: Box<[u32]>,
    workgroup: MTLSize,
}
send_sync!(ComputeRaw);

pub(super) fn create(shared: &Shared, desc: &wgpu::ComputePipelineDescriptor<'_>) -> ComputePipeline {
    let label = desc.label.unwrap_or("compute pipeline");
    // A layout derived from the shaders can fail like the pipeline: both go to the error scope.
    let layout = match desc.layout {
        Some(layout) => Ok(layout.as_custom::<PipelineLayout>().expect("a Metal pipeline layout").raw.clone()),
        None => derive::layout(label, &[Use { module: desc.module, entry: desc.entry_point, kind: naga::ShaderStage::Compute }]),
    };
    let stage = Stage { module: desc.module, entry: desc.entry_point, constants: desc.compilation_options.constants,
        kind: naga::ShaderStage::Compute };
    let built = layout.and_then(|layout| compile(shared, &stage, &layout.stages[COMPUTE], false).and_then(|cs| {
        let d = MTLComputePipelineDescriptor::new();
        d.setComputeFunction(Some(&cs.function));
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
        let make = |options| shared.device.newComputePipelineStateWithDescriptor_options_reflection_error(&d, options, None);
        let state = match PipelineCache::of(desc.cache) {
            Some(cache) => cache.make(|archives| d.setBinaryArchives(Some(archives)), |archive| archive.addComputePipelineFunctionsWithDescriptor_error(&d).is_ok(), make),
            None => make(MTLPipelineOption::empty()),
        }.map_err(|e| e.localizedDescription().to_string())?;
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
            let msg = format!("{label}: {error}");
            if !shared.capture_error(wgpu::ErrorFilter::Internal, msg.clone()) {
                shared.report(wgpu::ErrorFilter::Validation, msg);
            }
            (None, Vec::new(), Box::default(), MTLSize { width: 1, height: 1, depth: 1 }, PipelineLayout::empty())
        }
    };
    ComputePipeline { raw: Arc::new(ComputeRaw { state, layout, sized, workgroup_memory, workgroup }) }
}

impl ComputePipelineInterface for ComputePipeline {
    fn get_bind_group_layout(&self, index: u32) -> DispatchBindGroupLayout {
        self.raw.layout.group(index)
    }
}

#[derive(Debug)]
pub(crate) struct MetalComputePass {
    rec: Arc<Mutex<Rec>>,
    raw: Obj<dyn MTLComputeCommandEncoder>,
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
    pub(super) fn begin(rec: Arc<Mutex<Rec>>, desc: &wgpu::ComputePassDescriptor<'_>) -> Self {
        let d = MTLComputePassDescriptor::new();
        let mut keep = rec.lock().shared().keep_list();
        if let Some(ts) = &desc.timestamp_writes {
            let set = ts.query_set.as_custom::<query::QuerySet>().expect("a Metal query set").raw.clone();
            // SAFETY: attachment 0 exists on every descriptor; the indices are within the query set, as wgpu validated.
            unsafe {
                let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
                attachment.setSampleBuffer(Some(&set.0));
                attachment.setStartOfEncoderSampleIndex(query::index(ts.beginning_of_pass_write_index));
                attachment.setEndOfEncoderSampleIndex(query::index(ts.end_of_pass_write_index));
            }
            keep.push(set);
        }
        let raw = {
            let mut rec = rec.lock();
            let cb = rec.pass_buffer();
            autoreleasepool(|_| cb.computeCommandEncoderWithDescriptor(&d)).expect("a Metal compute encoder")
        };
        #[cfg(debug_assertions)]
        {
            let label = desc.label.unwrap_or("rune metal compute pass");
            raw.setLabel(Some(&NSString::from_str(label)));
        }
        MetalComputePass {
            rec,
            raw,
            keep,
            pipeline: None,
            groups: Default::default(),
            dirty: 0,
            sizes_dirty: false,
            sizes_scratch: SmallU32::default(),
            immediates: Vec::new(),
            immediates_dirty: false,
            swaps: SWAPS.load(Ordering::Relaxed),
        }
    }

    fn bound(&self) -> u32 { self.groups.iter().enumerate().filter(|(_, g)| g.group.is_some()).fold(0, |m, (i, _)| m | 1 << i) }

    /// Applies what changed since the last dispatch against the bound pipeline.
    fn flush(&mut self) {
        let swaps = SWAPS.load(Ordering::Relaxed);
        if swaps != self.swaps {
            self.swaps = swaps;
            self.dirty = self.bound();
        }
        let Some(pipeline) = &self.pipeline else { return };
        let layout = &pipeline.layout;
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
                    let offset = (b.offset + b.dynamic.map_or(0, |i| u64::from(offsets[i]))) as usize;
                    let buffer = b.store.current();
                    self.raw.setBuffer_offset_atIndex(Some(&buffer.raw), offset, usize::from(base.buffers + b.slot));
                    self.keep.push(buffer);
                }
                for (slot, texture) in &binds.textures { self.raw.setTexture_atIndex(Some(texture), usize::from(base.textures + slot)); }
                for (slot, sampler) in &binds.samplers { self.raw.setSamplerState_atIndex(Some(sampler), usize::from(base.samplers + slot)); }
            }
            self.sizes_dirty = true;
        }
        if std::mem::take(&mut self.sizes_dirty) && let Some(slot) = layout.stages[COMPUTE].sizes_buffer && !pipeline.sized.is_empty() {
            self.sizes_scratch.clear();
            for b in &pipeline.sized {
                let size = self
                    .groups
                    .get(b.group as usize)
                    .and_then(|slot| slot.group.as_ref())
                    .and_then(|g| g.sizes.iter().find(|(at, _)| *at == b.binding))
                    .map_or(0, |&(_, size)| size);
                self.sizes_scratch.push(size);
            }
            bytes(&self.raw, self.sizes_scratch.as_slice(), slot);
        }
        // No more than the layout declares, whatever `set_immediates` wrote past it.
        let immediates = &self.immediates[..self.immediates.len().min(layout.immediates as usize)];
        if std::mem::take(&mut self.immediates_dirty) && !immediates.is_empty()
            && let Some(slot) = layout.stages[COMPUTE].immediates_buffer {
            bytes(&self.raw, immediates, slot);
        }
    }
}

/// Sets `data` inline at buffer `slot`.
fn bytes<T: Copy>(raw: &Obj<dyn MTLComputeCommandEncoder>, data: &[T], slot: u8) {
    // SAFETY: Metal copies the bytes before returning.
    unsafe { raw.setBytes_length_atIndex(NonNull::from(data).cast(), std::mem::size_of_val(data), slot as usize) }
}

impl Drop for MetalComputePass {
    fn drop(&mut self) {
        self.raw.endEncoding();
        let mut rec = self.rec.lock();
        rec.keep.append(&mut self.keep);
        rec.shared().recycle(std::mem::take(&mut self.keep));
    }
}

impl ComputePassInterface for MetalComputePass {
    fn set_pipeline(&mut self, pipeline: &DispatchComputePipeline) {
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
        self.raw.setComputePipelineState(state);
        for (index, &size) in next.workgroup_memory.iter().enumerate() {
            // SAFETY: `index` and 16-byte-aligned `size` match the `threadgroup` arguments Naga
            // emitted for this compute function.
            unsafe { self.raw.setThreadgroupMemoryLength_atIndex(size as usize, index) };
        }
        self.sizes_dirty = true;
        self.keep.push(next.clone());
        self.pipeline = Some(next.clone());
    }
    fn set_bind_group(&mut self, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        let index = index as usize;
        if index >= GROUPS { return super::unsupported_call!(self.rec.lock().shared_arc(), "bind group {index}") }
        let Some(group) = group else {
            self.groups[index].group = None;
            self.groups[index].offsets.clear();
            return;
        };
        let group = &group.as_custom::<super::layout::BindGroup>().expect("a Metal bind group").raw;
        if self.groups[index].group.as_ref().is_some_and(|bound| Arc::ptr_eq(bound, group))
            && self.groups[index].offsets.as_slice() == offsets
        {
            return;
        }
        for (tex, range) in &group.lazy_views {
            if let Some(lazy) = &tex.lazy_init && lazy.has_uninit() {
                let effects = lazy.step(Event::Read(*range));
                if !effects.is_empty() {
                    let shared = self.rec.lock().shared_arc();
                    shared.clear_effects(tex, effects);
                }
            }
        }
        self.keep.push(group.clone());
        for uses in &group.texture_uses { self.keep.use_texture(uses); }
        self.groups[index].group = Some(group.clone());
        self.groups[index].offsets.set_slice(offsets);
        self.dirty |= 1 << index;
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        let at = offset as usize;
        let Some(end) = at.checked_add(data.len()).filter(|&end| end <= super::MAX_IMMEDIATE_SIZE as usize) else { return };
        if self.immediates.len() < end { self.immediates.resize(end, 0); }
        self.immediates[at..end].copy_from_slice(data);
        self.immediates_dirty = true;
    }
    fn insert_debug_marker(&mut self, _: &str) {}
    fn push_debug_group(&mut self, _: &str) {}
    fn pop_debug_group(&mut self) {}
    fn write_timestamp(&mut self, _: &DispatchQuerySet, _: u32) { super::unsupported_call!(self.rec.lock().shared_arc(), "timestamps inside passes") }
    fn begin_pipeline_statistics_query(&mut self, _: &DispatchQuerySet, _: u32) { super::unsupported_call!(self.rec.lock().shared_arc(), "query sets") }
    fn end_pipeline_statistics_query(&mut self) { super::unsupported_call!(self.rec.lock().shared_arc(), "query sets") }
    fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        if x == 0 || y == 0 || z == 0 { return }
        self.flush();
        let Some(pipeline) = &self.pipeline else { return };
        let groups = MTLSize { width: x as usize, height: y as usize, depth: z as usize };
        self.raw.dispatchThreadgroups_threadsPerThreadgroup(groups, pipeline.workgroup);
    }
    fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &DispatchBuffer, indirect_offset: wgpu::BufferAddress) {
        let buffer = indirect_buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        let raw = buffer.raw();
        let offset = match crate::indirect::validate_dispatch(buffer.usage, indirect_offset, raw.size) {
            Ok(offset) => offset,
            Err(error) => {
                let shared = self.rec.lock().shared_arc();
                shared.report(wgpu::ErrorFilter::Validation, error);
                return;
            }
        };
        self.flush();
        let Some(workgroup) = self.pipeline.as_ref().map(|p| p.workgroup) else { return };
        // SAFETY: `offset` is 4-byte aligned and `offset..offset + 12` fits within `raw.size`
        // (validated above), `raw` stays alive in `self.keep` until the command buffer completes,
        // and `workgroup` matches the bound compute pipeline's entry point.
        unsafe {
            self.raw.dispatchThreadgroupsWithIndirectBuffer_indirectBufferOffset_threadsPerThreadgroup(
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
