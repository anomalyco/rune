//! Single-pass direct DX12 command encoding with explicit `EncodingState`, `ListState`, and
//! vendor-aware `AllocatorTrimState` state machines, per-subresource local barrier tracking
//! reconciled at `submit()`, full GPU resource retention, validated copy footprints, and
//! pooled command allocators.

#![allow(unsafe_code)]

mod clear;
mod copy;
mod init;
pub(crate) mod pass;
pub(crate) mod pass_state;
#[cfg(test)]
mod pass_state_tests;
mod scratch;
mod state;
#[cfg(test)]
mod tests;
pub(crate) mod validate;

#[cfg(test)]
pub(crate) use clear::build_cube_array_srv;
pub(crate) use clear::{
    build_dsv_desc, build_rtv_desc, build_srv_desc, build_uav_desc, d3d12_plane_count,
    infer_view_dimension, srv_plane_slice,
};
pub(crate) use init::{
    LazyInitShadow, build_lazy_init_preamble, ensure_subresource_initialized_direct,
    lazy_init_plane_count,
};
pub use pass::{Dx12ComputePass, Dx12RenderPass};
pub(crate) use scratch::{Dx12EncoderScratch, RetainedResources};
use scratch::{RecordedBufferState, RecordedTextureStates, SubStates};
pub use state::{
    AllocatorPeak, AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, EncodingEffect,
    EncodingEvent, EncodingState, ListState, SubmissionStats,
};

use std::mem::ManuallyDrop;
use std::ops::Range;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_alloc::{SmallBuf, SmallVec};
use rune_win32::Win32::Foundation::RECT;
use crate::win_com::{SendCom, d3d12::*};

use crate::dx12::device::Dx12Device;
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView};
use crate::dx12::{Dx12Error, borrow_interface_temporarily, map_texture_format, set_debug_name};
use crate::types;

#[inline]
pub(crate) const fn is_pure_generic_read_state(state: D3D12_RESOURCE_STATES) -> bool {
    state.0 != 0 && (state.0 & !D3D12_RESOURCE_STATE_GENERIC_READ.0) == 0
}

#[inline]
pub(crate) const fn combine_buffer_state(
    prev: D3D12_RESOURCE_STATES,
    target: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_STATES {
    if is_pure_generic_read_state(prev) && is_pure_generic_read_state(target) {
        D3D12_RESOURCE_STATES(prev.0 | target.0)
    } else {
        target
    }
}

pub(crate) struct EncoderPendingMap {
    pub(crate) buffer: Dx12Buffer,
    pub(crate) mode: types::MapMode,
    pub(crate) range: Range<u64>,
    pub(crate) callback: Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::dx12::command) struct PendingBarrier<R = ID3D12Resource> {
    pub(in crate::dx12::command) resource: R,
    pub(in crate::dx12::command) subresource: u32,
    pub(in crate::dx12::command) before: D3D12_RESOURCE_STATES,
    pub(in crate::dx12::command) after: D3D12_RESOURCE_STATES,
    pub(in crate::dx12::command) is_uav: bool,
}

/// Concrete finished DX12 command buffer ready for `Dx12Queue::submit`.
pub struct Dx12CommandBuffer {
    pub(crate) list: Option<SendCom<ID3D12GraphicsCommandList>>,
    pub(crate) scratch: Box<Dx12EncoderScratch>,
    pub(crate) drain_marker: Option<(u32, u32)>,
    pub(crate) trim_state: Option<AllocatorTrimState>,
    pub(crate) stats: SubmissionStats,
    pub(crate) allocator: Option<SendCom<ID3D12CommandAllocator>>,
}

/// Concrete DX12 query heap (`Timestamp` or `Occlusion`).
#[derive(Clone)]
pub struct Dx12QuerySet {
    pub raw: ID3D12QueryHeap,
    pub ty: types::QueryType,
    pub count: u32,
    pub(crate) written: Arc<validate::QueryWriteBits>,
}

impl Dx12QuerySet {
    pub(crate) fn new(
        device: &ID3D12Device,
        desc: &types::QuerySetDescriptor<types::Label<'_>>,
    ) -> Result<Self, Dx12Error> {
        pass::validate_query_set_count(desc.count)?;
        let heap_ty = match desc.ty {
            types::QueryType::Occlusion => D3D12_QUERY_HEAP_TYPE_OCCLUSION,
            types::QueryType::Timestamp => D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
        };
        let qdesc = D3D12_QUERY_HEAP_DESC { Type: heap_ty, Count: desc.count, NodeMask: 0 };
        let mut raw: Option<ID3D12QueryHeap> = None;
        // SAFETY: valid query heap descriptor on live `ID3D12Device`.
        unsafe { device.CreateQueryHeap(&qdesc, &mut raw) }
            .map_err(|e| Dx12Error::from_win("CreateQueryHeap", &e))?;
        let raw = raw.ok_or_else(|| Dx12Error::OutOfMemory("CreateQueryHeap returned null".into()))?;
        set_debug_name(&raw, desc.label);
        Ok(Self {
            raw,
            ty: desc.ty,
            count: desc.count,
            written: Arc::new(validate::QueryWriteBits::new(desc.count)),
        })
    }
}

/// Color attachment descriptor for [`Dx12RenderPassDescriptor`].
pub struct Dx12RenderPassColorAttachment<'a> {
    pub view: &'a Dx12TextureView,
    pub resolve_target: Option<&'a Dx12TextureView>,
    pub ops: types::Operations<types::Color>,
}

/// Depth/stencil attachment descriptor for [`Dx12RenderPassDescriptor`].
pub struct Dx12RenderPassDepthStencilAttachment<'a> {
    pub view: &'a Dx12TextureView,
    pub depth_ops: Option<types::Operations<f32>>,
    pub stencil_ops: Option<types::Operations<u32>>,
}

/// Render pass descriptor for [`Dx12CommandEncoder::begin_render_pass`].
pub struct Dx12RenderPassDescriptor<'a> {
    pub label: types::Label<'a>,
    pub color_attachments: &'a [Option<Dx12RenderPassColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<Dx12RenderPassDepthStencilAttachment<'a>>,
}

/// Compute pass descriptor for [`Dx12CommandEncoder::begin_compute_pass`].
#[derive(Default)]
pub struct Dx12ComputePassDescriptor<'a> {
    pub label: types::Label<'a>,
}

/// Concrete zero-vtable DX12 command encoder.
///
/// Tracks resource transitions locally per subresource without mutating shared resource state
/// until `Dx12Queue::submit()` so abandoned encoders never corrupt shared GPU state.
pub struct Dx12CommandEncoder {
    pub(super) list: Option<SendCom<ID3D12GraphicsCommandList>>,
    pub(super) scratch: Option<Box<Dx12EncoderScratch>>,
    local_queries: validate::LocalQueryWrites,
    pub(crate) graphics_state: pass_state::Dx12GraphicsPassState,
    pub(crate) compute_state: pass_state::Dx12ComputePassState,
    encoding: EncodingState,
    list_state: ListState,
    heaps_bound: bool,
    trim_state: AllocatorTrimState,
    pub(super) stats: SubmissionStats,
    allocator: Option<SendCom<ID3D12CommandAllocator>>,
    pub(super) device: Dx12Device,
}

/// Disjoint mutable view of [`Dx12CommandEncoder`] fields outside `graphics_state` and
/// `compute_state`, enabling zero-copy split borrows when flushing deferred pass state.
pub(super) struct EncoderRecorder<'a> {
    pub(super) list: &'a mut Option<SendCom<ID3D12GraphicsCommandList>>,
    pub(super) scratch: &'a mut Dx12EncoderScratch,
    pub(super) encoding: &'a mut EncodingState,
    pub(super) list_state: &'a mut ListState,
    pub(super) heaps_bound: &'a mut bool,
    pub(super) stats: &'a mut SubmissionStats,
    pub(super) allocator: &'a Option<SendCom<ID3D12CommandAllocator>>,
    pub(super) device: &'a Dx12Device,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn make_recorder<'a>(
    list: &'a mut Option<SendCom<ID3D12GraphicsCommandList>>,
    scratch: &'a mut Option<Box<Dx12EncoderScratch>>,
    encoding: &'a mut EncodingState,
    list_state: &'a mut ListState,
    heaps_bound: &'a mut bool,
    stats: &'a mut SubmissionStats,
    allocator: &'a Option<SendCom<ID3D12CommandAllocator>>,
    device: &'a Dx12Device,
) -> EncoderRecorder<'a> {
    EncoderRecorder {
        list,
        scratch: scratch.as_deref_mut().expect("scratch live before finish"),
        encoding,
        list_state,
        heaps_bound,
        stats,
        allocator,
        device,
    }
}

impl EncoderRecorder<'_> {
    #[inline]
    pub(super) fn scratch(&self) -> &Dx12EncoderScratch {
        self.scratch
    }

    #[inline]
    pub(super) fn scratch_mut(&mut self) -> &mut Dx12EncoderScratch {
        self.scratch
    }

    #[inline]
    pub(super) fn retained_mut(&mut self) -> &mut RetainedResources {
        &mut self.scratch.retained
    }

    fn accept_resource_state(&self, target: D3D12_RESOURCE_STATES) -> bool {
        let Err(err) = validate::validate_resource_state(target) else { return true };
        self.device.error_hub.report_validation(err.to_string());
        false
    }

    pub(super) fn queue_texture_subresource(
        &mut self,
        texture: &Dx12Texture,
        subresource: u32,
        target: D3D12_RESOURCE_STATES,
    ) {
        if !self.accept_resource_state(target) {
            return;
        }
        let idx = subresource as usize;
        let sub_count = texture.subresource_count();
        if idx >= sub_count {
            return;
        }
        let scratch = &mut *self.scratch;
        let entry = scratch
            .local_tex_states
            .entry(texture.identity())
            .or_insert_with(|| RecordedTextureStates {
                texture: texture.clone(),
                subs: SubStates::new(sub_count),
            });
        let Some(slot) = entry.subs.get_mut(idx) else {
            return;
        };
        match *slot {
            None => {
                // Speculatively fold `pred -> target` into this list when no staged upload or lazy
                // zero-init is pending so `build_state_preamble` skips its extra list at submit.
                // `PRESENT` aliases `COMMON` (`0`), so `0` stays eligible (e.g. backbuffer
                // `PRESENT -> RENDER_TARGET`); keeping `final_state = target` preserves exact
                // preamble semantics, and any concurrent `pred -> X` simply emits `X -> pred`.
                let first = if !self.device.sync.upload_ring.has_staged()
                    && !texture.lazy_init.as_ref().is_some_and(|l| l.has_uninit())
                {
                    texture.committed_subresource_state(subresource)
                } else {
                    target
                };
                *slot = Some((first, target));
                if first != target {
                    clear::coalesce_transition_entry(
                        &mut scratch.pending_barriers,
                        &texture.resource,
                        subresource,
                        first,
                        target,
                    );
                }
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
            Some((first, prev)) => {
                let next = clear::combine_texture_state(prev, target);
                if prev == next {
                    if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                        scratch.pending_barriers.push(PendingBarrier {
                            resource: texture.resource.clone(),
                            subresource,
                            before: target,
                            after: target,
                            is_uav: true,
                        });
                        let _ = self.encoding.step(EncodingEvent::QueueBarrier);
                    }
                    return;
                }
                *slot = Some((first, next));
                if clear::coalesce_transition_entry(
                    &mut scratch.pending_barriers,
                    &texture.resource,
                    subresource,
                    prev,
                    next,
                ) {
                    let _ = self.encoding.step(EncodingEvent::QueueBarrier);
                }
            }
        }
    }

    pub(super) fn queue_texture_view(
        &mut self,
        view: &Dx12TextureView,
        target: D3D12_RESOURCE_STATES,
    ) {
        if !self.accept_resource_state(target) {
            return;
        }
        let tex = &view.texture;
        let (planes, len) = clear::view_transition_planes(
            tex.format,
            view.format,
            view.aspect,
            tex.plane_slice,
            tex.plane_count(),
            target,
        );
        let mips = clear::view_mip_range(view);
        for layer in clear::view_layer_range(view) {
            for mip in mips.clone() {
                for &plane in &planes[..len] {
                    self.queue_texture_subresource(
                        tex,
                        tex.calc_subresource_plane(mip, layer, plane),
                        target,
                    );
                }
            }
        }
    }

    pub(super) fn queue_buffer_transition(
        &mut self,
        buffer: &Dx12Buffer,
        target: D3D12_RESOURCE_STATES,
    ) {
        if !self.accept_resource_state(target) {
            return;
        }
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let id = buffer.identity();
        let scratch = &mut *self.scratch;
        if let Some(rec) = scratch.local_buf_states.get_mut(&id) {
            let prev = rec.final_state;
            let next = combine_buffer_state(prev, target);
            if prev == next {
                if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                    scratch.pending_barriers.push(PendingBarrier {
                        resource: buffer.resource.clone(),
                        subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        before: target,
                        after: target,
                        is_uav: true,
                    });
                    let _ = self.encoding.step(EncodingEvent::QueueBarrier);
                }
                return;
            }
            rec.final_state = next;
            if clear::coalesce_transition_entry(
                &mut scratch.pending_barriers,
                &buffer.resource,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                prev,
                next,
            ) {
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
        } else {
            let first = if !self.device.sync.upload_ring.has_staged()
                && !buffer.needs_zero_init.load(Ordering::Acquire)
            {
                buffer.committed_state()
            } else {
                target
            };
            scratch.local_buf_states.insert(
                id,
                RecordedBufferState { buffer: buffer.clone(), first_needed: first, final_state: target },
            );
            if first != target {
                clear::coalesce_transition_entry(
                    &mut scratch.pending_barriers,
                    &buffer.resource,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    first,
                    target,
                );
            }
            let _ = self.encoding.step(EncodingEvent::QueueBarrier);
        }
    }

    pub(super) fn ensure_list(&mut self) -> Result<(), Dx12Error> {
        let eff = self.encoding.step(EncodingEvent::RecordCommand);
        if (eff == EncodingEffect::OpenListAndFlushBarriers || *self.list_state == ListState::Closed)
            && self.list.is_none()
        {
            let alloc = self.allocator.as_deref().expect("allocator live before finish");
            let list = self.device.sync.acquire_command_list(alloc).map_err(|e| {
                let _ = self.encoding.step(EncodingEvent::Fail);
                e
            })?;
            *self.list = Some(list);
            *self.list_state = ListState::Open;
            *self.heaps_bound = false;
            self.stats.lists += 1;
        }
        self.flush_pending_barriers();
        Ok(())
    }

    pub(super) fn flush_pending_barriers(&mut self) {
        let Some(list) = self.list.as_ref() else { return };
        let scratch = &mut *self.scratch;
        let used = scratch.prepare_raw_barriers();
        if used == 0 {
            return;
        }
        for b in &scratch.pending_barriers {
            if b.is_uav {
                scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            // SAFETY: `b.resource` outlives `ResourceBarrier` and is kept in `retained`.
                            pResource: unsafe { borrow_interface_temporarily(&b.resource) },
                        }),
                    },
                });
            } else {
                scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                            // SAFETY: `b.resource` outlives `ResourceBarrier` and is kept in `retained`.
                            pResource: unsafe { borrow_interface_temporarily(&b.resource) },
                            Subresource: b.subresource,
                            StateBefore: b.before,
                            StateAfter: b.after,
                        }),
                    },
                });
            }
            scratch.retained.raw_resources.push(b.resource.clone());
        }
        // SAFETY: `raw_barriers` slice and all borrowed resources remain live during `ResourceBarrier`.
        unsafe { list.ResourceBarrier(&scratch.raw_barriers) };
        scratch.finish_barrier_flush(used);
    }
}

impl Dx12CommandEncoder {
    pub(crate) fn new(device: &Dx12Device, label: types::Label<'_>) -> Result<Self, Dx12Error> {
        device.sync.try_reap_idle_buffers();
        let (allocator, trim_state) = device.sync.acquire_allocator(device.vendor_id)?;
        let scratch = device.sync.cmd_pool.acquire_scratch();
        set_debug_name(&*allocator, label);
        let mut encoding = EncodingState::Idle;
        let _ = encoding.step(EncodingEvent::Begin);
        Ok(Self {
            device: device.clone(),
            allocator: Some(allocator),
            list: None,
            scratch: Some(scratch),
            encoding,
            list_state: ListState::Closed,
            heaps_bound: false,
            trim_state,
            stats: SubmissionStats::default(),
            local_queries: validate::LocalQueryWrites::default(),
            graphics_state: pass_state::Dx12GraphicsPassState::new(),
            compute_state: pass_state::Dx12ComputePassState::new(),
        })
    }

    #[inline]
    pub(crate) fn device_key(&self) -> crate::types::DeviceKey { self.device.key() }

    #[inline]
    pub(super) fn scratch(&self) -> &Dx12EncoderScratch {
        self.scratch.as_deref().expect("scratch live before finish")
    }

    #[inline]
    pub(super) fn scratch_mut(&mut self) -> &mut Dx12EncoderScratch {
        self.scratch.as_deref_mut().expect("scratch live before finish")
    }

    #[inline]
    pub(super) fn retained_mut(&mut self) -> &mut RetainedResources {
        &mut self.scratch_mut().retained
    }

    #[inline]
    pub(super) fn recorder(&mut self) -> EncoderRecorder<'_> {
        make_recorder(
            &mut self.list,
            &mut self.scratch,
            &mut self.encoding,
            &mut self.list_state,
            &mut self.heaps_bound,
            &mut self.stats,
            &self.allocator,
            &self.device,
        )
    }

    #[inline]
    pub(super) fn split_graphics(
        &mut self,
    ) -> (&mut pass_state::Dx12GraphicsPassState, EncoderRecorder<'_>) {
        (
            &mut self.graphics_state,
            make_recorder(
                &mut self.list,
                &mut self.scratch,
                &mut self.encoding,
                &mut self.list_state,
                &mut self.heaps_bound,
                &mut self.stats,
                &self.allocator,
                &self.device,
            ),
        )
    }

    #[inline]
    pub(super) fn split_compute(
        &mut self,
    ) -> (&mut pass_state::Dx12ComputePassState, EncoderRecorder<'_>) {
        (
            &mut self.compute_state,
            make_recorder(
                &mut self.list,
                &mut self.scratch,
                &mut self.encoding,
                &mut self.list_state,
                &mut self.heaps_bound,
                &mut self.stats,
                &self.allocator,
                &self.device,
            ),
        )
    }

    pub fn encoding_state(&self) -> EncodingState {
        self.encoding
    }

    pub fn list_state(&self) -> ListState {
        self.list_state
    }

    pub fn trim_state(&self) -> AllocatorTrimState {
        self.trim_state
    }

    /// Records a local per-subresource transition without mutating shared `Dx12Texture` state.
    pub fn queue_texture_subresource(
        &mut self,
        texture: &Dx12Texture,
        subresource: u32,
        target: D3D12_RESOURCE_STATES,
    ) {
        self.recorder().queue_texture_subresource(texture, subresource, target);
    }

    /// Records transitions for a texture view's `(mip, layer)` subresource range across the D3D12
    /// plane(s) selected by its aspect and target state.
    pub fn queue_texture_view(&mut self, view: &Dx12TextureView, target: D3D12_RESOURCE_STATES) {
        self.recorder().queue_texture_view(view, target);
    }

    /// Records transitions across all subresources of `texture`.
    pub fn queue_texture_transition(
        &mut self,
        texture: &Dx12Texture,
        target: D3D12_RESOURCE_STATES,
    ) {
        let mut rec = self.recorder();
        if !rec.accept_resource_state(target) {
            return;
        }
        for sub in 0..(texture.subresource_count() as u32) {
            rec.queue_texture_subresource(texture, sub, target);
        }
    }

    /// Records a local buffer transition without mutating shared `Dx12Buffer` state.
    pub fn queue_buffer_transition(&mut self, buffer: &Dx12Buffer, target: D3D12_RESOURCE_STATES) {
        self.recorder().queue_buffer_transition(buffer, target);
    }

    pub(super) fn ensure_list(&mut self) -> Result<&ID3D12GraphicsCommandList, Dx12Error> {
        self.recorder().ensure_list()?;
        Ok(self.list.as_deref().expect("list opened above"))
    }

    fn ensure_descriptor_heaps(&mut self) {
        if self.heaps_bound {
            return;
        }
        let Some(list) = self.list.as_ref() else { return };
        let heaps = [
            Some(self.device.heaps.general.raw.clone()),
            Some(self.device.heaps.samplers.raw.clone()),
        ];
        // SAFETY: binding the device's two shader-visible descriptor heaps on open command list.
        unsafe { list.SetDescriptorHeaps(&heaps) };
        self.heaps_bound = true;
    }

    pub(super) fn flush_pending_barriers(&mut self) {
        self.recorder().flush_pending_barriers();
    }

    pub fn write_timestamp(&mut self, query_set: &Dx12QuerySet, query_index: u32) -> Result<(), Dx12Error> {
        pass::validate_timestamp_write(query_set.ty, query_set.count, query_index)?;
        let list = self.ensure_list()?;
        // SAFETY: `query_set.raw` is a live timestamp query heap kept in `self.retained.query_sets`.
        unsafe { list.EndQuery(&query_set.raw, D3D12_QUERY_TYPE_TIMESTAMP, query_index) };
        self.retained_mut().query_sets.push(query_set.clone());
        self.local_queries.record_write(&query_set.written, query_index);
        self.stats.commands += 1;
        Ok(())
    }

    pub fn resolve_query_set(
        &mut self,
        query_set: &Dx12QuerySet,
        range: Range<u32>,
        destination: &Dx12Buffer,
        destination_offset: u64,
    ) -> Result<(), Dx12Error> {
        let count = pass::validate_query_resolve(
            query_set.count, &range, destination.usage(), destination.heap_type,
            destination.size(), destination_offset,
        )?;
        if count == 0 {
            return Ok(());
        }
        self.local_queries.validate_written(&query_set.written, &range)?;
        self.queue_buffer_transition(destination, D3D12_RESOURCE_STATE_COPY_DEST);
        let retained = self.retained_mut();
        retained.query_sets.push(query_set.clone());
        retained.buffers.push(destination.clone());
        let list = self.ensure_list()?;
        let qtype = match query_set.ty {
            types::QueryType::Timestamp => D3D12_QUERY_TYPE_TIMESTAMP,
            types::QueryType::Occlusion => D3D12_QUERY_TYPE_OCCLUSION,
        };
        // SAFETY: resolving queries into live `destination` buffer in `COPY_DEST`.
        unsafe {
            list.ResolveQueryData(
                &query_set.raw,
                qtype,
                range.start,
                count,
                &destination.resource,
                destination_offset,
            );
        }
        self.stats.commands += 1;
        Ok(())
    }

    /// Stages `buffer` to be mapped once THIS encoder's submission finishes on the GPU (P1-8).
    /// Abandoned encoders never register or fire staged callbacks against unrelated submissions.
    pub fn map_buffer_on_submit(
        &mut self,
        buffer: &Dx12Buffer,
        mode: types::MapMode,
        range: core::ops::Range<u64>,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        self.scratch_mut().pending_maps.push(EncoderPendingMap {
            buffer: buffer.clone(),
            mode,
            range,
            callback: Box::new(callback),
        });
    }

    /// Stages `callback` to run once THIS encoder's submission finishes on the GPU (P1-8).
    pub fn on_submitted_work_done(&mut self, callback: impl FnOnce() + Send + 'static) {
        self.scratch_mut().pending_work_done.push(Box::new(callback));
    }

    /// Transitions a texture into `PRESENT` state prior to `Dx12SurfaceTexture::present`.
    pub fn transition_for_present(&mut self, texture: &Dx12Texture) {
        self.retained_mut().textures.push(texture.clone());
        self.queue_texture_transition(texture, D3D12_RESOURCE_STATE_PRESENT);
    }

    pub fn begin_render_pass<'a>(
        &'a mut self,
        desc: &Dx12RenderPassDescriptor<'_>,
    ) -> Result<Dx12RenderPass<'a>, Dx12Error> {
        self.begin_render_pass_with_timestamp(desc, None)
    }

    pub(crate) fn begin_render_pass_with_timestamp<'a>(
        &'a mut self,
        desc: &Dx12RenderPassDescriptor<'_>,
        begin_ts: Option<(&Dx12QuerySet, u32)>,
    ) -> Result<Dx12RenderPass<'a>, Dx12Error> {
        let active_len = validate::validate_render_pass_views(desc)?;
        if let Some((qs, idx)) = begin_ts {
            pass::validate_timestamp_write(qs.ty, qs.count, idx)?;
        }
        let mut validated_colors = SmallBuf::<_, 8>::with_capacity(active_len);
        let mut resolves = SmallBuf::new();
        let mut pending_lazy = init::PendingLazyBuf::new();
        let (mut vp_w, mut vp_h) = (0u32, 0u32);

        for ca in desc.color_attachments[..active_len].iter().flatten() {
            let rtv = ca.view.rtv().expect("validated color attachment RTV");
            init::push_color_attachment_lazy_init(&mut pending_lazy, ca.view, ca.ops);
            if vp_w == 0 {
                let ext = ca.view.texture.size.mip_level_size(ca.view.base_mip, ca.view.texture.dimension);
                (vp_w, vp_h) = (ext.width, ext.height);
            }
            if let Some(res_target) = ca.resolve_target {
                let src_layers = clear::view_layer_range(ca.view);
                let dst_layers = clear::view_layer_range(res_target);
                for layer in dst_layers.clone() {
                    init::push_subresource_lazy_init(
                        &mut pending_lazy,
                        &res_target.texture,
                        res_target.base_mip,
                        layer,
                    );
                }
                resolves.push(pass::ResolveEntry {
                    src: ca.view.texture.clone(),
                    src_mip: ca.view.base_mip,
                    src_base_layer: src_layers.start,
                    dst: res_target.texture.clone(),
                    dst_mip: res_target.base_mip,
                    dst_base_layer: dst_layers.start,
                    layer_count: src_layers.end - src_layers.start,
                    format: map_texture_format(res_target.format),
                });
            }
            validated_colors.push((ca, rtv));
        }

        let validated_ds = if let Some(ref ds) = desc.depth_stencil_attachment {
            let (depth_included, stencil_included) =
                clear::dsv_included_planes(ds.view.format, ds.view.aspect);
            let (dsv_flags, ds_planes) = clear::plan_dsv_attachment(
                ds.view.format, ds.view.aspect, ds.depth_ops.is_some(), ds.stencil_ops.is_some(),
            );
            let dsv = ds
                .view
                .dsv_with_flags(dsv_flags)?
                .ok_or_else(|| Dx12Error::InvalidArgument("depth attachment lacks DSV".into()))?;
            let (depth_ops, stencil_ops) =
                clear::writable_dsv_ops(ds.view.format, dsv_flags, ds.depth_ops, ds.stencil_ops);
            init::push_depth_stencil_lazy_init(
                &mut pending_lazy, ds.view, depth_included, stencil_included, depth_ops,
                stencil_ops,
            );
            if vp_w == 0 {
                vp_w = (ds.view.texture.size.width >> ds.view.base_mip).max(1);
                vp_h = (ds.view.texture.size.height >> ds.view.base_mip).max(1);
            }
            Some((ds, dsv, ds_planes, depth_ops, stencil_ops))
        } else {
            None
        };

        let inline_clears = validate::stage_pass_begin(
            self,
            |enc| {
                let clears = enc.recorder().prepare_inline_clears(&pending_lazy)?;
                let _ = enc.ensure_list()?;
                Ok(clears)
            },
            |enc| begin_ts.map_or(Ok(()), |(qs, idx)| enc.write_timestamp(qs, idx)),
        )?;
        self.ensure_descriptor_heaps();
        self.recorder().commit_prepared_lazy_init(inline_clears, &pending_lazy);

        let mut raw_rtvs = SmallVec::<_, 8>::with_capacity(validated_colors.len());
        for &(ca, rtv) in &validated_colors {
            self.queue_texture_view(ca.view, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let retained = self.retained_mut();
            retained.views.push(ca.view.clone());
            retained.textures.push(ca.view.texture.clone());
            if let Some(res_target) = ca.resolve_target {
                retained.views.push(res_target.clone());
                retained.textures.push(res_target.texture.clone());
            }
            raw_rtvs.push(rtv);
        }
        let dsv_info = validated_ds.map(|(ds, dsv, ds_planes, depth_ops, stencil_ops)| {
            self.queue_dsv_attachment_planes(ds.view, ds_planes);
            let retained = self.retained_mut();
            retained.views.push(ds.view.clone());
            retained.textures.push(ds.view.texture.clone());
            (dsv, depth_ops, stencil_ops)
        });

        self.flush_pending_barriers();
        let list = self.list.as_deref().expect("list opened above");
        let dsv_raw = dsv_info.map(|(h, _, _)| h);
        // SAFETY: all RTV/DSV handles belong to live views retained until fence completion.
        unsafe {
            list.OMSetRenderTargets(
                raw_rtvs.len() as u32,
                if raw_rtvs.is_empty() { None } else { Some(raw_rtvs.as_ptr()) },
                false,
                dsv_raw.as_ref().map(ptr::from_ref),
            );
        }
        for (ca, rtv) in validated_colors {
            if let types::LoadOp::Clear(c) = ca.ops.load {
                let rgba = [c.r as f32, c.g as f32, c.b as f32, c.a as f32];
                // SAFETY: `rtv` is bound in `RENDER_TARGET` state.
                unsafe { list.ClearRenderTargetView(rtv, &rgba, None) };
            }
        }
        if let Some((dsv, d_ops, s_ops)) = dsv_info {
            let mut flags = D3D12_CLEAR_FLAGS(0);
            let mut depth = 1.0f32;
            let mut stencil = 0u8;
            if let Some(ops) = d_ops
                && let types::LoadOp::Clear(v) = ops.load
            {
                flags |= D3D12_CLEAR_FLAG_DEPTH;
                depth = v;
            }
            if let Some(ops) = s_ops
                && let types::LoadOp::Clear(v) = ops.load
            {
                flags |= D3D12_CLEAR_FLAG_STENCIL;
                stencil = v as u8;
            }
            if flags.0 != 0 {
                // SAFETY: `writable_dsv_ops` only yields `Some` for writable, aspect-present
                // planes transitioned to `DEPTH_WRITE` (never marked read-only on `dsv`).
                unsafe { list.ClearDepthStencilView(dsv, flags, depth, stencil, None) };
            }
        }
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: vp_w as f32,
            Height: vp_h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let scissor = RECT { left: 0, top: 0, right: vp_w as i32, bottom: vp_h as i32 };
        // SAFETY: setting default viewport & scissor matching attachment dimensions.
        unsafe {
            list.RSSetViewports(&[vp]);
            list.RSSetScissorRects(&[scissor]);
        }
        self.stats.commands += 1;

        self.graphics_state.reset();
        Ok(Dx12RenderPass::new(self, resolves))
    }

    pub fn begin_compute_pass<'a>(
        &'a mut self,
        _desc: &Dx12ComputePassDescriptor<'_>,
    ) -> Result<Dx12ComputePass<'a>, Dx12Error> {
        let _ = self.ensure_list()?;
        self.ensure_descriptor_heaps();
        self.compute_state.reset();
        Ok(Dx12ComputePass::new(self))
    }

    /// Flushes any trailing pending barriers (e.g. `transition_for_present`), records a WARP
    /// `DrainTracker` marker when active, closes the list, and returns [`Dx12CommandBuffer`].
    pub fn finish(mut self) -> Result<Dx12CommandBuffer, Dx12Error> {
        let has_trailing = !self.scratch().pending_barriers.is_empty();
        let eff = self.encoding.step(EncodingEvent::Finish);
        if has_trailing {
            if self.list.is_none() {
                let _ = self.ensure_list()?;
            } else {
                self.flush_pending_barriers();
            }
        } else if eff == EncodingEffect::OpenListAndFlushBarriers && self.list.is_some() {
            self.flush_pending_barriers();
        }

        {
            let scratch = self.scratch.as_deref_mut().expect("scratch live before finish");
            scratch.finalize_local_states();
            self.local_queries.drain_into(&mut scratch.retained.query_writes);
        }

        if self.list.is_none() {
            // Return unused allocator to the pool immediately!
            if let Some(allocator) = self.allocator.take() {
                self.device.sync.release_allocator(allocator, self.trim_state, SubmissionStats::default());
            }
            return Ok(Dx12CommandBuffer {
                allocator: None,
                trim_state: None,
                stats: SubmissionStats::default(),
                list: None,
                drain_marker: None,
                scratch: self.scratch.take().expect("scratch live before finish"),
            });
        }
        let list = self.list.take().expect("list present");
        let drain_marker = self.device.sync.drain.record(&list);
        // SAFETY: closing an open direct command list prior to `ExecuteCommandLists`.
        if let Err(e) = unsafe { list.Close() } {
            self.list_state = ListState::Closed;
            drop(list);
            if let Some(allocator) = self.allocator.take() {
                self.device.sync.release_allocator(allocator, self.trim_state, SubmissionStats::default());
            }
            return Err(Dx12Error::from_win("ID3D12GraphicsCommandList::Close", &e));
        }
        self.list_state = ListState::Closed;
        Ok(Dx12CommandBuffer {
            allocator: self.allocator.take(),
            trim_state: Some(self.trim_state),
            stats: self.stats,
            list: Some(list),
            drain_marker,
            scratch: self.scratch.take().expect("scratch live before finish"),
        })
    }
}

impl Drop for Dx12CommandEncoder {
    fn drop(&mut self) {
        match (self.list.take(), self.allocator.take()) {
            (Some(list), Some(allocator)) if self.list_state == ListState::Open => {
                self.device.sync.release_abandoned_open(list, allocator, self.trim_state);
            }
            (Some(list), Some(allocator)) => {
                self.device.sync.cmd_pool.release_command_list(list);
                self.device.sync.release_allocator(allocator, self.trim_state, SubmissionStats::default());
            }
            (Some(list), None) => {
                if self.list_state == ListState::Open {
                    // SAFETY: close an abandoned open command list before releasing it.
                    if unsafe { list.Close() }.is_ok() {
                        self.device.sync.cmd_pool.release_command_list(list);
                    } else {
                        drop(list);
                    }
                } else {
                    self.device.sync.cmd_pool.release_command_list(list);
                }
            }
            (None, Some(allocator)) => {
                self.device.sync.release_allocator(allocator, self.trim_state, SubmissionStats::default());
            }
            (None, None) => {}
        }
        if let Some(scratch) = self.scratch.take() {
            self.device.sync.cmd_pool.release_scratch(scratch);
        }
    }
}