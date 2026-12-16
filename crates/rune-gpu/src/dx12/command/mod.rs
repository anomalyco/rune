//! Single-pass direct DX12 command encoding with explicit `EncodingState`, `ListState`, and
//! vendor-aware `AllocatorTrimState` state machines, per-subresource local barrier tracking
//! reconciled at `submit()`, full GPU resource retention, validated copy footprints, and
//! pooled command allocators.

#![allow(unsafe_code)]

mod copy;
pub(crate) mod pass;
pub(crate) mod pass_state;
#[cfg(test)]
mod pass_state_tests;
mod state;
#[cfg(test)]
mod tests;

pub use pass::{Dx12ComputePass, Dx12RenderPass};
pub use state::{
    AllocatorPeak, AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, EncodingEffect,
    EncodingEvent, EncodingState, ListState, SubmissionStats,
};

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::ops::Range;
use std::ptr;

use windows_sys::Win32::Foundation::RECT;
use crate::win_com::{SendCom, d3d12::*};

use crate::dx12::device::Dx12Device;
use crate::dx12::pipeline::{Dx12BindGroup, Dx12ComputePipeline, Dx12RenderPipeline};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView, UploadSlabPin, UploadSlice};
use crate::dx12::{Dx12Error, borrow_interface_temporarily, map_texture_format, set_debug_name};
use crate::types;

const BARRIER_RETAIN_FLOOR: usize = 64;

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

/// Holds strong references to every GPU dependency referenced by a command buffer until its
/// submission fence completes on the GPU (preventing early `PlacedAllocation`, descriptor heap,
/// sampler-index buffer, PSO, and query heap UAFs).
#[derive(Default)]
pub(crate) struct RetainedResources {
    pub buffers: Vec<Dx12Buffer>,
    pub textures: Vec<Dx12Texture>,
    pub views: Vec<Dx12TextureView>,
    pub bind_groups: Vec<Dx12BindGroup>,
    pub render_pipelines: Vec<Dx12RenderPipeline>,
    pub compute_pipelines: Vec<Dx12ComputePipeline>,
    pub query_sets: Vec<Dx12QuerySet>,
    pub raw_resources: Vec<ID3D12Resource>,
    pub upload_slices: Vec<UploadSlice>,
    pub upload_slab_pins: Vec<UploadSlabPin>,
}

pub(crate) struct EncoderPendingMap {
    pub(crate) buffer: Dx12Buffer,
    pub(crate) mode: types::MapMode,
    pub(crate) range: Range<u64>,
    pub(crate) callback: Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>,
}

/// First-required and final local state of a texture's subresources recorded by one encoder.
pub(crate) struct RecordedTextureStates {
    pub texture: Dx12Texture,
    pub subs: Vec<Option<(D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)>>,
}

/// First-required and final local state of a `DEFAULT` buffer recorded by one encoder.
pub(crate) struct RecordedBufferState {
    pub buffer: Dx12Buffer,
    pub first_needed: D3D12_RESOURCE_STATES,
    pub final_state: D3D12_RESOURCE_STATES,
}

struct PendingBarrier {
    resource: ID3D12Resource,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
    is_uav: bool,
}

/// Concrete finished DX12 command buffer ready for `Dx12Queue::submit`.
pub struct Dx12CommandBuffer {
    pub(crate) list: Option<SendCom<ID3D12GraphicsCommandList>>,
    pub(crate) retained: RetainedResources,
    pub(crate) initial_tex_states: Vec<RecordedTextureStates>,
    pub(crate) initial_buf_states: Vec<RecordedBufferState>,
    pub(crate) pending_maps: Vec<EncoderPendingMap>,
    pub(crate) pending_work_done: Vec<Box<dyn FnOnce() + Send>>,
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
}

impl Dx12QuerySet {
    pub(crate) fn new(
        device: &ID3D12Device,
        desc: &types::QuerySetDescriptor<types::Label<'_>>,
    ) -> Result<Self, Dx12Error> {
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
        Ok(Self { raw, ty: desc.ty, count: desc.count })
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
    pub(super) retained: RetainedResources,
    pending_barriers: Vec<PendingBarrier>,
    local_tex_states: HashMap<usize, RecordedTextureStates>,
    local_buf_states: HashMap<usize, RecordedBufferState>,
    pub(crate) graphics_state: pass_state::Dx12GraphicsPassState,
    pub(crate) compute_state: pass_state::Dx12ComputePassState,
    pending_maps: Vec<EncoderPendingMap>,
    pending_work_done: Vec<Box<dyn FnOnce() + Send>>,
    encoding: EncodingState,
    list_state: ListState,
    trim_state: AllocatorTrimState,
    pub(super) stats: SubmissionStats,
    allocator: Option<SendCom<ID3D12CommandAllocator>>,
    pub(super) device: Dx12Device,
}

impl Dx12CommandEncoder {
    pub(crate) fn new(device: &Dx12Device, label: types::Label<'_>) -> Result<Self, Dx12Error> {
        let (allocator, trim_state) = device.sync.acquire_allocator(device.vendor_id)?;
        set_debug_name(&*allocator, label);
        let mut encoding = EncodingState::Idle;
        let _ = encoding.step(EncodingEvent::Begin);
        Ok(Self {
            device: device.clone(),
            allocator: Some(allocator),
            list: None,
            encoding,
            list_state: ListState::Closed,
            trim_state,
            stats: SubmissionStats::default(),
            pending_barriers: Vec::new(),
            local_tex_states: HashMap::new(),
            local_buf_states: HashMap::new(),
            retained: RetainedResources::default(),
            graphics_state: pass_state::Dx12GraphicsPassState::new(),
            compute_state: pass_state::Dx12ComputePassState::new(),
            pending_maps: Vec::new(),
            pending_work_done: Vec::new(),
        })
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
        let idx = subresource as usize;
        let sub_count = texture.subresource_count();
        if idx >= sub_count {
            return;
        }
        let entry = self
            .local_tex_states
            .entry(texture.identity())
            .or_insert_with(|| RecordedTextureStates {
                texture: texture.clone(),
                subs: vec![None; sub_count],
            });
        match entry.subs[idx] {
            None => {
                // First use in this encoder: submit-time preamble will emit `shared -> target`.
                entry.subs[idx] = Some((target, target));
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
            Some((first, prev)) => {
                if prev == target {
                    if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                        self.pending_barriers.push(PendingBarrier {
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
                entry.subs[idx] = Some((first, target));
                if let Some(last) = self.pending_barriers.last_mut() {
                    if !last.is_uav
                        && last.resource == texture.resource
                        && last.subresource == subresource
                        && last.after == prev
                    {
                        last.after = target;
                        if last.before == last.after {
                            self.pending_barriers.pop();
                        }
                        return;
                    }
                }
                self.pending_barriers.push(PendingBarrier {
                    resource: texture.resource.clone(),
                    subresource,
                    before: prev,
                    after: target,
                    is_uav: false,
                });
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
        }
    }

    /// Records transitions for a texture view's `(mip, layer)` subresource range.
    pub fn queue_texture_view(
        &mut self,
        view: &Dx12TextureView,
        target: D3D12_RESOURCE_STATES,
    ) {
        for layer in view.base_layer..(view.base_layer + view.layer_count) {
            for mip in view.base_mip..(view.base_mip + view.mip_count) {
                let sub = view.texture.calc_subresource(mip, layer);
                self.queue_texture_subresource(&view.texture, sub, target);
            }
        }
    }

    /// Records transitions across all subresources of `texture`.
    pub fn queue_texture_transition(&mut self, texture: &Dx12Texture, target: D3D12_RESOURCE_STATES) {
        for sub in 0..(texture.subresource_count() as u32) {
            self.queue_texture_subresource(texture, sub, target);
        }
    }

    /// Records a local buffer transition without mutating shared `Dx12Buffer` state.
    pub fn queue_buffer_transition(&mut self, buffer: &Dx12Buffer, target: D3D12_RESOURCE_STATES) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let id = buffer.identity();
        if let Some(rec) = self.local_buf_states.get_mut(&id) {
            let prev = rec.final_state;
            let next = combine_buffer_state(prev, target);
            if prev == next {
                if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                    self.pending_barriers.push(PendingBarrier {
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
            if let Some(last) = self.pending_barriers.last_mut() {
                if !last.is_uav
                    && last.resource == buffer.resource
                    && last.subresource == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES
                    && last.after == prev
                {
                    last.after = next;
                    if last.before == last.after {
                        self.pending_barriers.pop();
                    }
                    return;
                }
            }
            self.pending_barriers.push(PendingBarrier {
                resource: buffer.resource.clone(),
                subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                before: prev,
                after: next,
                is_uav: false,
            });
            let _ = self.encoding.step(EncodingEvent::QueueBarrier);
        } else {
            self.local_buf_states.insert(
                id,
                RecordedBufferState {
                    buffer: buffer.clone(),
                    first_needed: target,
                    final_state: target,
                },
            );
            let _ = self.encoding.step(EncodingEvent::QueueBarrier);
        }
    }

    pub(super) fn ensure_list(&mut self) -> Result<&ID3D12GraphicsCommandList, Dx12Error> {
        let eff = self.encoding.step(EncodingEvent::RecordCommand);
        if eff == EncodingEffect::OpenListAndFlushBarriers || self.list_state == ListState::Closed {
            if self.list.is_none() {
                let alloc = self.allocator.as_deref().expect("allocator live before finish");
                // SAFETY: create an open direct command list using `self.allocator`.
                let list: ID3D12GraphicsCommandList = unsafe {
                    self.device.raw.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc, None)
                }
                .map_err(|e| {
                    let _ = self.encoding.step(EncodingEvent::Fail);
                    Dx12Error::from_win("CreateCommandList", &e)
                })?;
                // SAFETY: command list is exclusively owned by this encoder and never aliased.
                self.list = Some(unsafe { SendCom::from_wrapper(list) });
                self.list_state = ListState::Open;
                self.stats.lists += 1;
            }
            self.bind_descriptor_heaps();
        }
        self.flush_pending_barriers();
        Ok(self.list.as_deref().expect("list opened above"))
    }

    fn bind_descriptor_heaps(&self) {
        let Some(list) = self.list.as_ref() else { return };
        let heaps = [
            Some(self.device.heaps.general.raw.clone()),
            Some(self.device.heaps.samplers.raw.clone()),
        ];
        // SAFETY: binding the device's two shader-visible descriptor heaps on open command list.
        unsafe { list.SetDescriptorHeaps(&heaps) };
    }

    pub(super) fn flush_pending_barriers(&mut self) {
        if self.pending_barriers.is_empty() {
            return;
        }
        let Some(list) = self.list.as_ref() else { return };
        let used = self.pending_barriers.len();
        let mut raw_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(used);
        for b in &self.pending_barriers {
            if b.is_uav {
                raw_barriers.push(D3D12_RESOURCE_BARRIER {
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
                raw_barriers.push(D3D12_RESOURCE_BARRIER {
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
            self.retained.raw_resources.push(b.resource.clone());
        }
        // SAFETY: `raw_barriers` slice and all borrowed resources remain live during `ResourceBarrier`.
        unsafe { list.ResourceBarrier(&raw_barriers) };
        self.pending_barriers.clear();
        let cap = self.pending_barriers.capacity();
        if cap > used.saturating_mul(4).max(BARRIER_RETAIN_FLOOR) {
            self.pending_barriers
                .shrink_to(used.saturating_mul(2).max(BARRIER_RETAIN_FLOOR));
        }
    }

    pub fn write_timestamp(&mut self, query_set: &Dx12QuerySet, query_index: u32) -> Result<(), Dx12Error> {
        self.retained.query_sets.push(query_set.clone());
        let list = self.ensure_list()?;
        // SAFETY: `query_set.raw` is a live timestamp query heap kept in `self.retained.query_sets`.
        unsafe { list.EndQuery(&query_set.raw, D3D12_QUERY_TYPE_TIMESTAMP, query_index) };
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
        self.queue_buffer_transition(destination, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained.query_sets.push(query_set.clone());
        self.retained.buffers.push(destination.clone());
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
                range.end.saturating_sub(range.start),
                &destination.resource,
                destination_offset,
            );
        }
        self.stats.commands += 1;
        Ok(())
    }

    /// Zero-fills a subrange of `buffer` via the device upload ring.
    pub fn clear_buffer(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), Dx12Error> {
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        if len == 0 {
            return Ok(());
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Dx12Error::InvalidArgument("clear_buffer range overflow".into()))?;
        if end > buffer.size() {
            return Err(Dx12Error::InvalidArgument("clear_buffer range out of bounds".into()));
        }
        let mut slice = self
            .device
            .sync
            .upload_ring
            .alloc_upload_slice(&self.device.raw, len, 4)?;
        slice.as_mut_slice().fill(0);
        let src_res = slice.upload_ref.resource.clone();
        let src_offset = slice.upload_ref.offset;
        // P0-4: retain `slice` (keeping its upload slab lease pinned) until GPU fence completion!
        self.retained.upload_slices.push(slice);
        self.queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained.buffers.push(buffer.clone());
        let list = self.ensure_list()?;
        // SAFETY: validated zero-filled upload slice retained through submit completion.
        unsafe {
            list.CopyBufferRegion(&buffer.resource, offset, &src_res, src_offset, len);
        }
        self.stats.commands += 1;
        Ok(())
    }

    /// Zero-clears subresources of `texture` (RTV/DSV clear when supported).
    pub fn clear_texture(
        &mut self,
        texture: &Dx12Texture,
        range: &types::ImageSubresourceRange,
    ) -> Result<(), Dx12Error> {
        let mips = range.mip_range(texture.mip_level_count);
        let layers = range.layer_range(texture.array_layer_count);
        for layer in layers {
            for mip in mips.clone() {
                if let Ok(view) = texture.create_view(&types::TextureViewDescriptor {
                    label: None,
                    format: Some(texture.format),
                    dimension: Some(types::TextureViewDimension::D2),
                    usage: None,
                    aspect: range.aspect,
                    base_mip_level: mip,
                    mip_level_count: Some(1),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                }) {
                    if let Some(rtv) = view.rtv() {
                        self.queue_texture_view(&view, D3D12_RESOURCE_STATE_RENDER_TARGET);
                        self.retained.views.push(view);
                        let list = self.ensure_list()?;
                        // SAFETY: valid RTV handle in `RENDER_TARGET` state.
                        unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
                        self.stats.commands += 1;
                    } else if let Some(dsv) = view.dsv() {
                        self.queue_texture_view(&view, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                        self.retained.views.push(view);
                        let list = self.ensure_list()?;
                        // SAFETY: valid DSV handle in `DEPTH_WRITE` state.
                        unsafe {
                            list.ClearDepthStencilView(
                                dsv,
                                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                                0.0,
                                0,
                                Some(&[]),
                            );
                        }
                        self.stats.commands += 1;
                    }
                }
            }
        }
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
        self.pending_maps.push(EncoderPendingMap {
            buffer: buffer.clone(),
            mode,
            range,
            callback: Box::new(callback),
        });
    }

    /// Stages `callback` to run once THIS encoder's submission finishes on the GPU (P1-8).
    pub fn on_submitted_work_done(&mut self, callback: impl FnOnce() + Send + 'static) {
        self.pending_work_done.push(Box::new(callback));
    }

    /// Transitions a texture into `PRESENT` state prior to `Dx12SurfaceTexture::present`.
    pub fn transition_for_present(&mut self, texture: &Dx12Texture) {
        self.retained.textures.push(texture.clone());
        self.queue_texture_transition(texture, D3D12_RESOURCE_STATE_PRESENT);
    }

    pub fn begin_render_pass<'a>(
        &'a mut self,
        desc: &Dx12RenderPassDescriptor<'_>,
    ) -> Result<Dx12RenderPass<'a>, Dx12Error> {
        let mut rtv_handles = Vec::with_capacity(desc.color_attachments.len());
        let mut resolves = Vec::new();
        let mut vp_w = 0u32;
        let mut vp_h = 0u32;

        for opt_ca in desc.color_attachments {
            let Some(ca) = opt_ca else { continue };
            self.queue_texture_view(ca.view, D3D12_RESOURCE_STATE_RENDER_TARGET);
            self.retained.views.push(ca.view.clone());
            self.retained.textures.push(ca.view.texture.clone());
            let rtv = ca
                .view
                .rtv()
                .ok_or_else(|| Dx12Error::InvalidArgument("color attachment lacks RTV".into()))?;
            rtv_handles.push((rtv, ca.ops.load));
            if vp_w == 0 {
                vp_w = (ca.view.texture.size.width >> ca.view.base_mip).max(1);
                vp_h = (ca.view.texture.size.height >> ca.view.base_mip).max(1);
            }
            if let Some(res_target) = ca.resolve_target {
                self.retained.views.push(res_target.clone());
                self.retained.textures.push(res_target.texture.clone());
                resolves.push((
                    ca.view.texture.clone(),
                    ca.view.base_mip,
                    res_target.texture.clone(),
                    res_target.base_mip,
                    map_texture_format(res_target.format),
                ));
            }
        }

        let dsv_info = if let Some(ref ds) = desc.depth_stencil_attachment {
            self.queue_texture_view(ds.view, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            self.retained.views.push(ds.view.clone());
            self.retained.textures.push(ds.view.texture.clone());
            let dsv = ds
                .view
                .dsv()
                .ok_or_else(|| Dx12Error::InvalidArgument("depth attachment lacks DSV".into()))?;
            if vp_w == 0 {
                vp_w = (ds.view.texture.size.width >> ds.view.base_mip).max(1);
                vp_h = (ds.view.texture.size.height >> ds.view.base_mip).max(1);
            }
            Some((dsv, ds.depth_ops, ds.stencil_ops))
        } else {
            None
        };

        let list = self.ensure_list()?;
        let raw_rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = rtv_handles.iter().map(|(h, _)| *h).collect();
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
        for (rtv, load) in rtv_handles {
            if let types::LoadOp::Clear(c) = load {
                let rgba = [c.r as f32, c.g as f32, c.b as f32, c.a as f32];
                // SAFETY: `rtv` is bound in `RENDER_TARGET` state.
                unsafe { list.ClearRenderTargetView(rtv, &rgba, None) };
            }
        }
        if let Some((dsv, d_ops, s_ops)) = dsv_info {
            let mut flags = D3D12_CLEAR_FLAGS(0);
            let mut depth = 1.0f32;
            let mut stencil = 0u8;
            if let Some(ops) = d_ops {
                if let types::LoadOp::Clear(v) = ops.load {
                    flags |= D3D12_CLEAR_FLAG_DEPTH;
                    depth = v;
                }
            }
            if let Some(ops) = s_ops {
                if let types::LoadOp::Clear(v) = ops.load {
                    flags |= D3D12_CLEAR_FLAG_STENCIL;
                    stencil = v as u8;
                }
            }
            if flags.0 != 0 {
                // SAFETY: `dsv` is bound in `DEPTH_WRITE` state.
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
        self.compute_state.reset();
        Ok(Dx12ComputePass::new(self))
    }

    /// Flushes any trailing pending barriers (e.g. `transition_for_present`), records a WARP
    /// `DrainTracker` marker when active, closes the list, and returns [`Dx12CommandBuffer`].
    pub fn finish(mut self) -> Result<Dx12CommandBuffer, Dx12Error> {
        let has_trailing = !self.pending_barriers.is_empty();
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

        let initial_tex_states: Vec<RecordedTextureStates> =
            core::mem::take(&mut self.local_tex_states).into_values().collect();
        let initial_buf_states: Vec<RecordedBufferState> =
            core::mem::take(&mut self.local_buf_states).into_values().collect();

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
                initial_tex_states,
                initial_buf_states,
                retained: core::mem::take(&mut self.retained),
                pending_maps: core::mem::take(&mut self.pending_maps),
                pending_work_done: core::mem::take(&mut self.pending_work_done),
            });
        }
        let list = self.list.take().expect("list present");
        let drain_marker = self.device.sync.drain.record(&list);
        // SAFETY: closing an open direct command list prior to `ExecuteCommandLists`.
        unsafe { list.Close() }
            .map_err(|e| Dx12Error::from_win("ID3D12GraphicsCommandList::Close", &e))?;
        self.list_state = ListState::Closed;
        Ok(Dx12CommandBuffer {
            allocator: self.allocator.take(),
            trim_state: Some(self.trim_state),
            stats: self.stats,
            list: Some(list),
            drain_marker,
            initial_tex_states,
            initial_buf_states,
            retained: core::mem::take(&mut self.retained),
            pending_maps: core::mem::take(&mut self.pending_maps),
            pending_work_done: core::mem::take(&mut self.pending_work_done),
        })
    }
}

impl Drop for Dx12CommandEncoder {
    fn drop(&mut self) {
        if self.list_state == ListState::Open {
            if let Some(list) = self.list.as_ref() {
                // SAFETY: close an abandoned open command list before field drop releases list then allocator.
                unsafe { list.Close() }.ok();
            }
        }
    }
}