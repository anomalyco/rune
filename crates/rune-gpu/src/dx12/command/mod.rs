//! Single-pass direct DX12 command encoding with explicit `EncodingState`, `ListState`, and
//! vendor-aware `AllocatorTrimState` state machines, deferred-open barrier coalescing,
//! `set_next_copy_subrects` support, lazy `CommandSignatures`, and `4x/2x` scratch hysteresis.

#![allow(unsafe_code)]

mod pass;
mod state;

pub use pass::{Dx12ComputePass, Dx12RenderPass};
pub use state::{
    AllocatorPeak, AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, EncodingEffect,
    EncodingEvent, EncodingState, ListState, SubmissionStats,
};

use std::mem::ManuallyDrop;
use std::ops::Range;
use std::ptr;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;

use crate::dx12::device::Dx12Device;
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, Dx12TextureView};
use crate::dx12::{Dx12Error, borrow_interface_temporarily, map_texture_format, set_debug_name};
use crate::types;

const BARRIER_RETAIN_FLOOR: usize = 64;

/// Coalesced deferred transition barrier recorded before the command list is opened.
struct PendingBarrier {
    resource: ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
    is_uav: bool,
}

/// Concrete finished DX12 command buffer ready for `Dx12Queue::submit`.
pub struct Dx12CommandBuffer {
    pub(crate) _allocator: Option<ID3D12CommandAllocator>,
    pub(crate) list: Option<ID3D12GraphicsCommandList>,
    pub(crate) drain_marker: Option<(u32, u32)>,
    pub(crate) _keep: Vec<ID3D12Resource>,
}

/// Concrete DX12 query heap (`Timestamp` or `Occlusion`).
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
            types::QueryType::PipelineStatistics(_) => D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS,
        };
        let qdesc = D3D12_QUERY_HEAP_DESC {
            Type: heap_ty,
            Count: desc.count,
            NodeMask: 0,
        };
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
pub struct Dx12CommandEncoder {
    pub(super) device: Dx12Device,
    allocator: ID3D12CommandAllocator,
    pub(super) list: Option<ID3D12GraphicsCommandList>,
    encoding: EncodingState,
    list_state: ListState,
    trim_state: AllocatorTrimState,
    pub(super) stats: SubmissionStats,
    pending_barriers: Vec<PendingBarrier>,
    pub(super) keep: Vec<ID3D12Resource>,
}

impl Dx12CommandEncoder {
    pub(crate) fn new(device: &Dx12Device, label: types::Label<'_>) -> Result<Self, Dx12Error> {
        // SAFETY: create a direct command allocator on the live `ID3D12Device`.
        let allocator: ID3D12CommandAllocator =
            unsafe { device.raw.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| Dx12Error::from_win("CreateCommandAllocator", &e))?;
        set_debug_name(&allocator, label);
        let mut encoding = EncodingState::Idle;
        let _ = encoding.step(EncodingEvent::Begin);
        Ok(Self {
            device: device.clone(),
            allocator,
            list: None,
            encoding,
            list_state: ListState::Closed,
            trim_state: AllocatorTrimState::for_vendor(device.vendor_id),
            stats: SubmissionStats::default(),
            pending_barriers: Vec::new(),
            keep: Vec::new(),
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

    /// Queues a texture transition barrier, coalescing adjacent transitions on the same resource.
    pub fn queue_texture_transition(&mut self, texture: &Dx12Texture, target: D3D12_RESOURCE_STATES) {
        let mut cur = texture.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == target {
            if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                self.pending_barriers.push(PendingBarrier {
                    resource: texture.resource.clone(),
                    before: target,
                    after: target,
                    is_uav: true,
                });
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
            return;
        }
        let before = *cur;
        *cur = target;
        drop(cur);
        // Coalesce with previous queued transition on the same resource if present.
        if let Some(prev) = self.pending_barriers.last_mut() {
            if !prev.is_uav && prev.resource == texture.resource && prev.after == before {
                prev.after = target;
                if prev.before == prev.after {
                    self.pending_barriers.pop();
                }
                return;
            }
        }
        self.pending_barriers.push(PendingBarrier {
            resource: texture.resource.clone(),
            before,
            after: target,
            is_uav: false,
        });
        let _ = self.encoding.step(EncodingEvent::QueueBarrier);
    }

    /// Queues a buffer transition barrier (no-op for committed `UPLOAD`/`READBACK` buffers).
    pub fn queue_buffer_transition(&mut self, buffer: &Dx12Buffer, target: D3D12_RESOURCE_STATES) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let mut cur = buffer.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == target {
            if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                self.pending_barriers.push(PendingBarrier {
                    resource: buffer.resource.clone(),
                    before: target,
                    after: target,
                    is_uav: true,
                });
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
            return;
        }
        let before = *cur;
        *cur = target;
        drop(cur);
        self.pending_barriers.push(PendingBarrier {
            resource: buffer.resource.clone(),
            before,
            after: target,
            is_uav: false,
        });
        let _ = self.encoding.step(EncodingEvent::QueueBarrier);
    }

    fn ensure_list(&mut self) -> Result<&ID3D12GraphicsCommandList, Dx12Error> {
        let eff = self.encoding.step(EncodingEvent::RecordCommand);
        if eff == EncodingEffect::OpenListAndFlushBarriers || self.list_state == ListState::Closed
        {
            if self.list.is_none() {
                // SAFETY: create an open direct command list using `self.allocator`.
                let list: ID3D12GraphicsCommandList = unsafe {
                    self.device.raw.CreateCommandList(
                        0,
                        D3D12_COMMAND_LIST_TYPE_DIRECT,
                        &self.allocator,
                        None,
                    )
                }
                .map_err(|e| {
                    let _ = self.encoding.step(EncodingEvent::Fail);
                    Dx12Error::from_win("CreateCommandList", &e)
                })?;
                self.list = Some(list);
                self.list_state = ListState::Open;
                self.stats.lists += 1;
            }
            self.bind_descriptor_heaps();
        }
        self.flush_pending_barriers();
        Ok(self.list.as_ref().expect("list opened above"))
    }

    fn bind_descriptor_heaps(&self) {
        let Some(list) = self.list.as_ref() else {
            return;
        };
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
        let Some(list) = self.list.as_ref() else {
            return;
        };
        let used = self.pending_barriers.len();
        let mut raw_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(used);
        for b in &self.pending_barriers {
            if b.is_uav {
                raw_barriers.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            // SAFETY: `b.resource` outlives `ResourceBarrier` and is pushed to `self.keep`.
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
                            // SAFETY: `b.resource` outlives `ResourceBarrier` and is pushed to `self.keep`.
                            pResource: unsafe { borrow_interface_temporarily(&b.resource) },
                            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                            StateBefore: b.before,
                            StateAfter: b.after,
                        }),
                    },
                });
            }
            self.keep.push(b.resource.clone());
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

    pub fn copy_buffer_to_buffer(
        &mut self,
        src: &Dx12Buffer,
        src_offset: u64,
        dst: &Dx12Buffer,
        dst_offset: u64,
        size: u64,
    ) -> Result<(), Dx12Error> {
        if size == 0 {
            return Ok(());
        }
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.queue_buffer_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.keep.push(src.resource.clone());
        self.keep.push(dst.resource.clone());
        let list = self.ensure_list()?;
        // SAFETY: valid buffer copy region on open command list.
        unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, &src.resource, src_offset, size) };
        self.stats.commands += 1;
        Ok(())
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        src: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        dst: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.queue_texture_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.queue_buffer_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.keep.push(src.resource.clone());
        self.keep.push(dst.resource.clone());
        let bpb = src.format.block_copy_size(None).unwrap_or(4);
        let row_pitch = layout.bytes_per_row.unwrap_or(size.width * bpb);
        let list = self.ensure_list()?;
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `src.resource` was pushed to `self.keep` and outlives `CopyTextureRegion`.
            pResource: unsafe { borrow_interface_temporarily(&src.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: src.calc_subresource(mip_level, origin.z),
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `dst.resource` was pushed to `self.keep` and outlives `CopyTextureRegion`.
            pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: layout.offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: map_texture_format(src.format),
                        Width: size.width,
                        Height: size.height,
                        Depth: size.depth_or_array_layers,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let src_box = D3D12_BOX {
            left: origin.x,
            top: origin.y,
            front: 0,
            right: origin.x + size.width,
            bottom: origin.y + size.height,
            back: size.depth_or_array_layers,
        };
        // SAFETY: valid texture-to-buffer region copy on open command list.
        unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box)) };
        self.stats.commands += 1;
        Ok(())
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        src: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.queue_texture_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.keep.push(src.resource.clone());
        self.keep.push(dst.resource.clone());
        let bpb = dst.format.block_copy_size(None).unwrap_or(4);
        let row_pitch = layout.bytes_per_row.unwrap_or(size.width * bpb);
        let list = self.ensure_list()?;
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `src.resource` was pushed to `self.keep` and outlives `CopyTextureRegion`.
            pResource: unsafe { borrow_interface_temporarily(&src.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: layout.offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: map_texture_format(dst.format),
                        Width: size.width,
                        Height: size.height,
                        Depth: size.depth_or_array_layers,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `dst.resource` was pushed to `self.keep` and outlives `CopyTextureRegion`.
            pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: dst.calc_subresource(mip_level, origin.z),
            },
        };
        // SAFETY: valid buffer-to-texture region copy on open command list.
        unsafe { list.CopyTextureRegion(&dst_loc, origin.x, origin.y, 0, &src_loc, None) };
        self.stats.commands += 1;
        Ok(())
    }

    /// Copies texture regions, honoring any `set_next_copy_subrects` staged on `dst`.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_texture(
        &mut self,
        src: &Dx12Texture,
        src_mip: u32,
        src_origin: types::Origin3d,
        dst: &Dx12Texture,
        dst_mip: u32,
        dst_origin: types::Origin3d,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        let subrects = dst.take_copy_subrects();
        self.queue_texture_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.queue_texture_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.keep.push(src.resource.clone());
        self.keep.push(dst.resource.clone());
        let list = self.ensure_list()?;
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `src.resource` was pushed to `self.keep`.
            pResource: unsafe { borrow_interface_temporarily(&src.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: src.calc_subresource(src_mip, src_origin.z),
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: `dst.resource` was pushed to `self.keep`.
            pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: dst.calc_subresource(dst_mip, dst_origin.z),
            },
        };
        let use_subrects = !subrects.is_empty()
            && src_mip == 0
            && dst_mip == 0
            && src_origin == types::Origin3d::ZERO
            && dst_origin == types::Origin3d::ZERO
            && size.depth_or_array_layers == 1
            && size.width == dst.size.width
            && size.height == dst.size.height
            && subrects
                .iter()
                .all(|&[x, y, w, h]| w > 0 && h > 0 && x + w <= size.width && y + h <= size.height);
        if use_subrects {
            let count = subrects.len() as u32;
            for [x, y, w, h] in subrects {
                let b = D3D12_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + w,
                    bottom: y + h,
                    back: 1,
                };
                // SAFETY: validated subrect inside `src` and `dst`.
                unsafe { list.CopyTextureRegion(&dst_loc, x, y, 0, &src_loc, Some(&b)) };
            }
            self.stats.commands += count;
        } else {
            let b = D3D12_BOX {
                left: src_origin.x,
                top: src_origin.y,
                front: 0,
                right: src_origin.x + size.width,
                bottom: src_origin.y + size.height,
                back: size.depth_or_array_layers,
            };
            // SAFETY: valid texture-to-texture region copy on open command list.
            unsafe {
                list.CopyTextureRegion(&dst_loc, dst_origin.x, dst_origin.y, 0, &src_loc, Some(&b));
            }
            self.stats.commands += 1;
        }
        Ok(())
    }

    pub fn write_timestamp(&mut self, query_set: &Dx12QuerySet, query_index: u32) -> Result<(), Dx12Error> {
        let list = self.ensure_list()?;
        // SAFETY: `query_set.raw` is a live timestamp query heap and `query_index < count`.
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
        self.keep.push(destination.resource.clone());
        let list = self.ensure_list()?;
        let qtype = match query_set.ty {
            types::QueryType::Timestamp => D3D12_QUERY_TYPE_TIMESTAMP,
            types::QueryType::Occlusion => D3D12_QUERY_TYPE_OCCLUSION,
            types::QueryType::PipelineStatistics(_) => D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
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

    /// Transitions a texture explicitly into `PRESENT` state prior to `Dx12SurfaceTexture::present`.
    pub fn transition_for_present(&mut self, texture: &Dx12Texture) {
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
            self.queue_texture_transition(&ca.view.texture, D3D12_RESOURCE_STATE_RENDER_TARGET);
            self.keep.push(ca.view.texture.resource.clone());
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
                self.keep.push(res_target.texture.resource.clone());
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
            self.queue_texture_transition(&ds.view.texture, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            self.keep.push(ds.view.texture.resource.clone());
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
        // SAFETY: all RTV/DSV handles belong to live textures transitioned into RT/DS states.
        unsafe {
            list.OMSetRenderTargets(
                raw_rtvs.len() as u32,
                if raw_rtvs.is_empty() {
                    None
                } else {
                    Some(raw_rtvs.as_ptr())
                },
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
        let scissor = RECT {
            left: 0,
            top: 0,
            right: vp_w as i32,
            bottom: vp_h as i32,
        };
        // SAFETY: setting default viewport & scissor matching attachment dimensions.
        unsafe {
            list.RSSetViewports(&[vp]);
            list.RSSetScissorRects(&[scissor]);
        }
        self.stats.commands += 1;

        Ok(Dx12RenderPass::new(
            self, resolves))
    }

    pub fn begin_compute_pass<'a>(
        &'a mut self,
        _desc: &Dx12ComputePassDescriptor<'_>,
    ) -> Result<Dx12ComputePass<'a>, Dx12Error> {
        let _ = self.ensure_list()?;
        Ok(Dx12ComputePass::new(self))
    }

    /// Closes the command list (recording a WARP `DrainTracker` marker when active) and returns
    /// the finished [`Dx12CommandBuffer`]. Empty encoders skip opening/closing completely!
    pub fn finish(mut self) -> Result<Dx12CommandBuffer, Dx12Error> {
        let eff = self.encoding.step(EncodingEvent::Finish);
        if eff == EncodingEffect::OpenListAndFlushBarriers {
            let _ = self.ensure_list()?;
        }
        if eff == EncodingEffect::SkipEmpty || self.list.is_none() {
            return Ok(Dx12CommandBuffer {
                _allocator: None,
                list: None,
                drain_marker: None,
                _keep: Vec::new(),
            });
        }
        let list = self.list.take().expect("list present");
        let drain_marker = self.device.sync.drain.record(&list);
        // SAFETY: closing an open direct command list prior to `ExecuteCommandLists`.
        unsafe { list.Close() }.map_err(|e| Dx12Error::from_win("ID3D12GraphicsCommandList::Close", &e))?;
        self.list_state = ListState::Closed;
        Ok(Dx12CommandBuffer {
            _allocator: Some(self.allocator),
            list: Some(list),
            drain_marker,
            _keep: self.keep,
        })
    }
}
