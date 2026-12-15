//! Direct DX12 render pass and compute pass encoders with declaration-order dynamic offset
//! binding, full GPU resource retention, and automatic UAV barriers between compute dispatches.

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::ops::Range;
use std::sync::Arc;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

use super::Dx12CommandEncoder;
use crate::dx12::pipeline::{
    Dx12BindGroup, Dx12ComputePipeline, Dx12PipelineLayout, Dx12RenderPipeline, DynamicBufferEntry,
};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::types;

pub(crate) type ResolveEntry = (Dx12Texture, u32, Dx12Texture, u32, DXGI_FORMAT);

/// Concrete zero-vtable DX12 render pass encoder.
pub struct Dx12RenderPass<'a> {
    pub(crate) encoder: &'a mut Dx12CommandEncoder,
    pub(crate) layout: Option<Arc<Dx12PipelineLayout>>,
    pub(crate) vertex_strides: Vec<u32>,
    pub(crate) resolves: Vec<ResolveEntry>,
}

impl<'a> Dx12RenderPass<'a> {
    pub(super) fn new(encoder: &'a mut Dx12CommandEncoder, resolves: Vec<ResolveEntry>) -> Self {
        Self {
            encoder,
            layout: None,
            vertex_strides: Vec::new(),
            resolves,
        }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_ref().expect("render pass has open list")
    }

    pub fn set_pipeline(&mut self, pipeline: &Dx12RenderPipeline) {
        self.encoder.retained.render_pipelines.push(pipeline.clone());
        let list = self.list();
        // SAFETY: binding live root signature, PSO, and primitive topology on open list.
        unsafe {
            list.SetGraphicsRootSignature(&pipeline.layout.raw);
            list.SetPipelineState(&pipeline.raw);
            list.IASetPrimitiveTopology(pipeline.topology);
        }
        if let Some(root_idx) = pipeline.layout.sampler_heap_root {
            let base = self.encoder.device.heaps.samplers.gpu_base();
            // SAFETY: binding the global 2048-slot sampler heap table to `root_idx`.
            unsafe { list.SetGraphicsRootDescriptorTable(root_idx, base) };
        }
        self.layout = Some(Arc::clone(&pipeline.layout));
        self.vertex_strides.clear();
        self.vertex_strides.extend_from_slice(&pipeline.vertex_strides);
        self.encoder.stats.commands += 1;
    }

    /// Binds `bind_group` to group `index`, consuming `dynamic_offsets` strictly in binding
    /// declaration order (matching `wgpu-hal`'s interleaved dynamic uniform/storage ABI).
    pub fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &Dx12BindGroup,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        let Some(layout) = self.layout.as_ref() else {
            return Err(Dx12Error::InvalidArgument("set_bind_group called before set_pipeline".into()));
        };
        let Some(info) = layout.bind_groups.get(index as usize).copied().flatten() else {
            return Err(Dx12Error::InvalidArgument(format!("bind group index {index} out of layout bounds")));
        };
        if dynamic_offsets.len() != bind_group.dynamic_buffers.len() {
            return Err(Dx12Error::InvalidArgument(format!(
                "dynamic_offsets len {} != bind group dynamic buffer count {}",
                dynamic_offsets.len(),
                bind_group.dynamic_buffers.len()
            )));
        }
        self.encoder.retained.bind_groups.push(bind_group.clone());
        for (buf, state) in bind_group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
        }
        for (tv, state) in bind_group.views_to_bind.iter() {
            self.encoder.queue_texture_view(tv, *state);
        }
        self.encoder.flush_pending_barriers();

        let list = self.list();
        if let (Some(root_idx), Some(table)) = (info.view_table_root_index, bind_group.view_table) {
            // SAFETY: `table.gpu` is a valid slice inside the currently bound `GeneralHeap`.
            unsafe { list.SetGraphicsRootDescriptorTable(root_idx, table.gpu) };
        }
        let mut dyn_ubo_slot = 0u32;
        let mut storage_offsets = Vec::new();
        for (entry, &off) in bind_group.dynamic_buffers.iter().zip(dynamic_offsets.iter()) {
            match *entry {
                DynamicBufferEntry::Uniform(base_va) => {
                    if dyn_ubo_slot >= info.dynamic_uniform_count {
                        return Err(Dx12Error::InvalidArgument("dynamic uniform count exceeds layout".into()));
                    }
                    // SAFETY: valid root CBV GPU virtual address.
                    unsafe {
                        list.SetGraphicsRootConstantBufferView(
                            info.dynamic_uniform_base_root + dyn_ubo_slot,
                            base_va + u64::from(off),
                        );
                    }
                    dyn_ubo_slot += 1;
                }
                DynamicBufferEntry::Storage => storage_offsets.push(off),
            }
        }
        if let Some((root_idx, expected)) = info.dynamic_storage_offsets_root {
            if storage_offsets.len() != expected as usize {
                return Err(Dx12Error::InvalidArgument("dynamic storage offset count mismatch".into()));
            }
            if !storage_offsets.is_empty() {
                // SAFETY: `storage_offsets` holds `u32` dynamic storage offsets matching root constants.
                unsafe {
                    list.SetGraphicsRoot32BitConstants(
                        root_idx,
                        storage_offsets.len() as u32,
                        storage_offsets.as_ptr().cast(),
                        0,
                    );
                }
            }
        }
        self.encoder.stats.commands += 1;
        Ok(())
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        let Some((root_idx, _)) = self.layout.as_ref().and_then(|l| l.immediates_root) else {
            return;
        };
        let dwords = (data.len() / 4) as u32;
        if dwords == 0 {
            return;
        }
        // SAFETY: `data` has at least `dwords * 4` bytes for `SetGraphicsRoot32BitConstants`.
        unsafe {
            self.list()
                .SetGraphicsRoot32BitConstants(root_idx, dwords, data.as_ptr().cast(), offset / 4);
        }
        self.encoder.stats.commands += 1;
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: &Dx12Buffer, offset: u64, size: u64) {
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
        self.encoder.flush_pending_barriers();
        self.encoder.retained.buffers.push(buffer.clone());
        let stride = self.vertex_strides.get(slot as usize).copied().unwrap_or(0);
        let view = D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_va + offset,
            SizeInBytes: size as u32,
            StrideInBytes: stride,
        };
        // SAFETY: valid vertex buffer view on open command list.
        unsafe { self.list().IASetVertexBuffers(slot, Some(&[view])) };
        self.encoder.stats.commands += 1;
    }

    pub fn set_index_buffer(
        &mut self,
        buffer: &Dx12Buffer,
        format: types::IndexFormat,
        offset: u64,
        size: u64,
    ) {
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDEX_BUFFER);
        self.encoder.flush_pending_barriers();
        self.encoder.retained.buffers.push(buffer.clone());
        let view = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_va + offset,
            SizeInBytes: size as u32,
            Format: match format {
                types::IndexFormat::Uint16 => DXGI_FORMAT_R16_UINT,
                types::IndexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
            },
        };
        // SAFETY: valid index buffer view on open command list.
        unsafe { self.list().IASetIndexBuffer(Some(&view)) };
        self.encoder.stats.commands += 1;
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        let vp = D3D12_VIEWPORT {
            TopLeftX: x,
            TopLeftY: y,
            Width: w,
            Height: h,
            MinDepth: min_depth,
            MaxDepth: max_depth,
        };
        // SAFETY: setting viewport on open command list.
        unsafe { self.list().RSSetViewports(&[vp]) };
    }

    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let r = RECT {
            left: x as i32,
            top: y as i32,
            right: (x + w) as i32,
            bottom: (y + h) as i32,
        };
        // SAFETY: setting scissor rect on open command list.
        unsafe { self.list().RSSetScissorRects(&[r]) };
    }

    pub fn set_blend_constant(&mut self, color: types::Color) {
        let f = [color.r as f32, color.g as f32, color.b as f32, color.a as f32];
        // SAFETY: setting blend factor on open command list.
        unsafe { self.list().OMSetBlendFactor(Some(&f)) };
    }

    pub fn set_stencil_reference(&mut self, reference: u32) {
        // SAFETY: setting stencil reference on open command list.
        unsafe { self.list().OMSetStencilRef(reference) };
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if let Some(layout) = self.layout.as_ref() {
            let special = [vertices.start, instances.start, 0u32];
            // SAFETY: sets the 3-dword SpecialConstants root parameter.
            unsafe {
                self.list().SetGraphicsRoot32BitConstants(
                    layout.special_constants_root,
                    3,
                    special.as_ptr().cast(),
                    0,
                );
            }
        }
        // SAFETY: draw call on open command list with bound pipeline and render targets.
        unsafe {
            self.list().DrawInstanced(
                vertices.end.saturating_sub(vertices.start),
                instances.end.saturating_sub(instances.start),
                vertices.start,
                instances.start,
            );
        }
        self.encoder.stats.commands += 1;
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if let Some(layout) = self.layout.as_ref() {
            let special = [base_vertex as u32, instances.start, 0u32];
            // SAFETY: sets the 3-dword SpecialConstants root parameter.
            unsafe {
                self.list().SetGraphicsRoot32BitConstants(
                    layout.special_constants_root,
                    3,
                    special.as_ptr().cast(),
                    0,
                );
            }
        }
        // SAFETY: indexed draw call on open command list.
        unsafe {
            self.list().DrawIndexedInstanced(
                indices.end.saturating_sub(indices.start),
                instances.end.saturating_sub(instances.start),
                indices.start,
                base_vertex,
                instances.start,
            );
        }
        self.encoder.stats.commands += 1;
    }

    pub fn draw_indirect(&mut self, buffer: &Dx12Buffer, offset: u64) -> Result<(), Dx12Error> {
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        self.encoder.flush_pending_barriers();
        self.encoder.retained.buffers.push(buffer.clone());
        let sig = self.encoder.device.command_signatures()?.draw.clone();
        // SAFETY: `sig` is a live `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW` command signature.
        unsafe { self.list().ExecuteIndirect(&sig, 1, &buffer.resource, offset, None, 0) };
        self.encoder.stats.commands += 1;
        Ok(())
    }

    pub fn draw_indexed_indirect(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
    ) -> Result<(), Dx12Error> {
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        self.encoder.flush_pending_barriers();
        self.encoder.retained.buffers.push(buffer.clone());
        let sig = self.encoder.device.command_signatures()?.draw_indexed.clone();
        // SAFETY: `sig` is a live `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED` command signature.
        unsafe { self.list().ExecuteIndirect(&sig, 1, &buffer.resource, offset, None, 0) };
        self.encoder.stats.commands += 1;
        Ok(())
    }
}

impl Drop for Dx12RenderPass<'_> {
    fn drop(&mut self) {
        if self.resolves.is_empty() {
            return;
        }
        let resolves = std::mem::take(&mut self.resolves);
        for (src, src_mip, dst, dst_mip, fmt) in resolves {
            let src_sub = src.calc_subresource(src_mip, 0);
            let dst_sub = dst.calc_subresource(dst_mip, 0);
            self.encoder
                .queue_texture_subresource(&src, src_sub, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
            self.encoder
                .queue_texture_subresource(&dst, dst_sub, D3D12_RESOURCE_STATE_RESOLVE_DEST);
            self.encoder.flush_pending_barriers();
            if let Some(list) = self.encoder.list.as_ref() {
                // SAFETY: resolving MSAA `src` into single-sample `dst` in resolve states.
                unsafe {
                    list.ResolveSubresource(&dst.resource, dst_sub, &src.resource, src_sub, fmt);
                }
            }
        }
    }
}

/// Concrete zero-vtable DX12 compute pass encoder with automatic inter-dispatch UAV barriers.
pub struct Dx12ComputePass<'a> {
    pub(crate) encoder: &'a mut Dx12CommandEncoder,
    pub(crate) layout: Option<Arc<Dx12PipelineLayout>>,
    pub(crate) uav_resources: Vec<ID3D12Resource>,
    pub(crate) had_dispatch: bool,
}

impl<'a> Dx12ComputePass<'a> {
    pub(super) fn new(encoder: &'a mut Dx12CommandEncoder) -> Self {
        Self {
            encoder,
            layout: None,
            uav_resources: Vec::new(),
            had_dispatch: false,
        }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_ref().expect("compute pass has open list")
    }

    fn emit_inter_dispatch_uav_barriers(&mut self) {
        if !self.had_dispatch || self.uav_resources.is_empty() {
            return;
        }
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = self
            .uav_resources
            .iter()
            .map(|res| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        // SAFETY: `res` is kept alive in `self.uav_resources` and `self.encoder.retained`.
                        pResource: unsafe { borrow_interface_temporarily(res) },
                    }),
                },
            })
            .collect();
        // SAFETY: valid UAV barrier slice synchronizing successive compute dispatches.
        unsafe { self.list().ResourceBarrier(&barriers) };
    }

    pub fn set_pipeline(&mut self, pipeline: &Dx12ComputePipeline) {
        self.encoder.retained.compute_pipelines.push(pipeline.clone());
        let list = self.list();
        // SAFETY: binding live compute root signature and PSO on open command list.
        unsafe {
            list.SetComputeRootSignature(&pipeline.layout.raw);
            list.SetPipelineState(&pipeline.raw);
        }
        if let Some(root_idx) = pipeline.layout.sampler_heap_root {
            let base = self.encoder.device.heaps.samplers.gpu_base();
            // SAFETY: binding the global 2048-slot sampler heap table to `root_idx`.
            unsafe { list.SetComputeRootDescriptorTable(root_idx, base) };
        }
        self.layout = Some(Arc::clone(&pipeline.layout));
        self.encoder.stats.commands += 1;
    }

    pub fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &Dx12BindGroup,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        let Some(layout) = self.layout.as_ref() else {
            return Err(Dx12Error::InvalidArgument("set_bind_group called before set_pipeline".into()));
        };
        let Some(info) = layout.bind_groups.get(index as usize).copied().flatten() else {
            return Err(Dx12Error::InvalidArgument(format!("bind group index {index} out of layout bounds")));
        };
        if dynamic_offsets.len() != bind_group.dynamic_buffers.len() {
            return Err(Dx12Error::InvalidArgument(format!(
                "dynamic_offsets len {} != bind group dynamic buffer count {}",
                dynamic_offsets.len(),
                bind_group.dynamic_buffers.len()
            )));
        }
        self.encoder.retained.bind_groups.push(bind_group.clone());
        for (buf, state) in bind_group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
            if *state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                && !self.uav_resources.contains(&buf.resource)
            {
                self.uav_resources.push(buf.resource.clone());
            }
        }
        for (tv, state) in bind_group.views_to_bind.iter() {
            self.encoder.queue_texture_view(tv, *state);
            if *state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                && !self.uav_resources.contains(&tv.texture.resource)
            {
                self.uav_resources.push(tv.texture.resource.clone());
            }
        }
        self.encoder.flush_pending_barriers();

        let list = self.list();
        if let (Some(root_idx), Some(table)) = (info.view_table_root_index, bind_group.view_table) {
            // SAFETY: `table.gpu` is a valid slice inside the bound `GeneralHeap`.
            unsafe { list.SetComputeRootDescriptorTable(root_idx, table.gpu) };
        }
        let mut dyn_ubo_slot = 0u32;
        let mut storage_offsets = Vec::new();
        for (entry, &off) in bind_group.dynamic_buffers.iter().zip(dynamic_offsets.iter()) {
            match *entry {
                DynamicBufferEntry::Uniform(base_va) => {
                    if dyn_ubo_slot >= info.dynamic_uniform_count {
                        return Err(Dx12Error::InvalidArgument("dynamic uniform count exceeds layout".into()));
                    }
                    // SAFETY: valid root CBV GPU virtual address.
                    unsafe {
                        list.SetComputeRootConstantBufferView(
                            info.dynamic_uniform_base_root + dyn_ubo_slot,
                            base_va + u64::from(off),
                        );
                    }
                    dyn_ubo_slot += 1;
                }
                DynamicBufferEntry::Storage => storage_offsets.push(off),
            }
        }
        if let Some((root_idx, expected)) = info.dynamic_storage_offsets_root {
            if storage_offsets.len() != expected as usize {
                return Err(Dx12Error::InvalidArgument("dynamic storage offset count mismatch".into()));
            }
            if !storage_offsets.is_empty() {
                // SAFETY: `storage_offsets` holds `u32` dynamic storage offsets.
                unsafe {
                    list.SetComputeRoot32BitConstants(
                        root_idx,
                        storage_offsets.len() as u32,
                        storage_offsets.as_ptr().cast(),
                        0,
                    );
                }
            }
        }
        self.encoder.stats.commands += 1;
        Ok(())
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        let Some((root_idx, _)) = self.layout.as_ref().and_then(|l| l.immediates_root) else {
            return;
        };
        let dwords = (data.len() / 4) as u32;
        if dwords == 0 {
            return;
        }
        // SAFETY: `data` has at least `dwords * 4` bytes.
        unsafe {
            self.list()
                .SetComputeRoot32BitConstants(root_idx, dwords, data.as_ptr().cast(), offset / 4);
        }
        self.encoder.stats.commands += 1;
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        self.emit_inter_dispatch_uav_barriers();
        if let Some(layout) = self.layout.as_ref() {
            let special = [x, y, z];
            // SAFETY: populates `num_workgroups` in the 3-dword SpecialConstants root parameter.
            unsafe {
                self.list().SetComputeRoot32BitConstants(
                    layout.special_constants_root,
                    3,
                    special.as_ptr().cast(),
                    0,
                );
            }
        }
        // SAFETY: compute dispatch on open command list.
        unsafe { self.list().Dispatch(x, y, z) };
        self.had_dispatch = true;
        self.encoder.stats.commands += 1;
    }

    pub fn dispatch_workgroups_indirect(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
    ) -> Result<(), Dx12Error> {
        self.emit_inter_dispatch_uav_barriers();
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        self.encoder.flush_pending_barriers();
        self.encoder.retained.buffers.push(buffer.clone());
        let sig = if let Some(layout) = self.layout.as_ref() {
            layout
                .indirect_command_signatures_with_specials(&self.encoder.device.raw)?
                .dispatch
                .clone()
        } else {
            self.encoder.device.command_signatures()?.dispatch.clone()
        };
        // SAFETY: `sig` is a live `D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH` command signature.
        unsafe { self.list().ExecuteIndirect(&sig, 1, &buffer.resource, offset, None, 0) };
        self.had_dispatch = true;
        self.encoder.stats.commands += 1;
        Ok(())
    }
}