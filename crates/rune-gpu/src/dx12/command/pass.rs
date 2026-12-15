//! Direct DX12 render pass and compute pass encoders.

#![allow(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

use super::Dx12CommandEncoder;
use crate::dx12::Dx12Error;
use crate::dx12::pipeline::{Dx12BindGroup, Dx12ComputePipeline, Dx12PipelineLayout, Dx12RenderPipeline};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture};
use crate::types;

pub(super) type ResolveEntry = (Dx12Texture, u32, Dx12Texture, u32, DXGI_FORMAT);

/// Concrete zero-vtable DX12 render pass encoder.
pub struct Dx12RenderPass<'a> {
    encoder: &'a mut Dx12CommandEncoder,
    layout: Option<Arc<Dx12PipelineLayout>>,
    vertex_strides: Vec<u32>,
    resolves: Vec<ResolveEntry>,
}

impl<'a> Dx12RenderPass<'a> {
    pub(super) fn new(encoder: &'a mut Dx12CommandEncoder, resolves: Vec<ResolveEntry>) -> Self {
        Self { encoder, layout: None, vertex_strides: Vec::new(), resolves }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_ref().expect("render pass has open list")
    }

    pub fn set_pipeline(&mut self, pipeline: &Dx12RenderPipeline) {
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

    pub fn set_bind_group(&mut self, index: u32, bind_group: &Dx12BindGroup, dynamic_offsets: &[u32]) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let Some(info) = layout.bind_groups.get(index as usize).copied().flatten() else {
            return;
        };
        // Transition bound resources into shader-visible states.
        for (buf, state) in bind_group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
            self.encoder.keep.push(buf.resource.clone());
        }
        for (tv, state) in bind_group.views_to_bind.iter() {
            self.encoder.queue_texture_transition(&tv.texture, *state);
            self.encoder.keep.push(tv.texture.resource.clone());
        }
        self.encoder.flush_pending_barriers();
        let list = self.list();
        if let (Some(root_idx), Some(table)) = (info.view_table_root_index, bind_group.view_table) {
            // SAFETY: `table.gpu` is a valid slice inside the currently bound `GeneralHeap`.
            unsafe { list.SetGraphicsRootDescriptorTable(root_idx, table.gpu) };
        }
        let mut dyn_cursor = 0usize;
        for (i, ubo) in bind_group.dynamic_uniforms.iter().enumerate() {
            let off = dynamic_offsets.get(dyn_cursor).copied().unwrap_or(0);
            dyn_cursor += 1;
            // SAFETY: valid root CBV GPU virtual address.
            unsafe {
                list.SetGraphicsRootConstantBufferView(
                    info.dynamic_uniform_base_root + i as u32,
                    ubo.base_gpu_va + u64::from(off),
                );
            }
        }
        if let Some((root_idx, count)) = info.dynamic_storage_offsets_root {
            let slice = &dynamic_offsets[dyn_cursor..dynamic_offsets.len().min(dyn_cursor + count as usize)];
            if !slice.is_empty() {
                // SAFETY: `slice` holds `u32` dynamic storage offsets matching root constant count.
                unsafe {
                    list.SetGraphicsRoot32BitConstants(
                        root_idx,
                        slice.len() as u32,
                        slice.as_ptr().cast(),
                        0,
                    );
                }
            }
        }
        self.encoder.stats.commands += 1;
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
        self.encoder.keep.push(buffer.resource.clone());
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
        self.encoder.keep.push(buffer.resource.clone());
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
        self.encoder.keep.push(buffer.resource.clone());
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
        self.encoder.keep.push(buffer.resource.clone());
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
            self.encoder
                .queue_texture_transition(&src, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
            self.encoder
                .queue_texture_transition(&dst, D3D12_RESOURCE_STATE_RESOLVE_DEST);
            self.encoder.flush_pending_barriers();
            if let Some(list) = self.encoder.list.as_ref() {
                // SAFETY: resolving MSAA `src` into single-sample `dst` in resolve states.
                unsafe {
                    list.ResolveSubresource(
                        &dst.resource,
                        dst.calc_subresource(dst_mip, 0),
                        &src.resource,
                        src.calc_subresource(src_mip, 0),
                        fmt,
                    );
                }
            }
        }
    }
}

/// Concrete zero-vtable DX12 compute pass encoder.
pub struct Dx12ComputePass<'a> {
    encoder: &'a mut Dx12CommandEncoder,
    layout: Option<Arc<Dx12PipelineLayout>>,
}

impl<'a> Dx12ComputePass<'a> {
    pub(super) fn new(encoder: &'a mut Dx12CommandEncoder) -> Self {
        Self { encoder, layout: None }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_ref().expect("compute pass has open list")
    }

    pub fn set_pipeline(&mut self, pipeline: &Dx12ComputePipeline) {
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

    pub fn set_bind_group(&mut self, index: u32, bind_group: &Dx12BindGroup, dynamic_offsets: &[u32]) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let Some(info) = layout.bind_groups.get(index as usize).copied().flatten() else {
            return;
        };
        for (buf, state) in bind_group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
            self.encoder.keep.push(buf.resource.clone());
        }
        for (tv, state) in bind_group.views_to_bind.iter() {
            self.encoder.queue_texture_transition(&tv.texture, *state);
            self.encoder.keep.push(tv.texture.resource.clone());
        }
        self.encoder.flush_pending_barriers();
        let list = self.list();
        if let (Some(root_idx), Some(table)) = (info.view_table_root_index, bind_group.view_table) {
            // SAFETY: `table.gpu` is a valid slice inside the bound `GeneralHeap`.
            unsafe { list.SetComputeRootDescriptorTable(root_idx, table.gpu) };
        }
        let mut dyn_cursor = 0usize;
        for (i, ubo) in bind_group.dynamic_uniforms.iter().enumerate() {
            let off = dynamic_offsets.get(dyn_cursor).copied().unwrap_or(0);
            dyn_cursor += 1;
            // SAFETY: valid root CBV GPU virtual address.
            unsafe {
                list.SetComputeRootConstantBufferView(
                    info.dynamic_uniform_base_root + i as u32,
                    ubo.base_gpu_va + u64::from(off),
                );
            }
        }
        if let Some((root_idx, count)) = info.dynamic_storage_offsets_root {
            let slice = &dynamic_offsets[dyn_cursor..dynamic_offsets.len().min(dyn_cursor + count as usize)];
            if !slice.is_empty() {
                // SAFETY: `slice` holds `u32` dynamic storage offsets.
                unsafe {
                    list.SetComputeRoot32BitConstants(
                        root_idx,
                        slice.len() as u32,
                        slice.as_ptr().cast(),
                        0,
                    );
                }
            }
        }
        self.encoder.stats.commands += 1;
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
        self.encoder.stats.commands += 1;
    }

    pub fn dispatch_workgroups_indirect(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
    ) -> Result<(), Dx12Error> {
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        self.encoder.flush_pending_barriers();
        self.encoder.keep.push(buffer.resource.clone());
        let sig = self.encoder.device.command_signatures()?.dispatch.clone();
        // SAFETY: `sig` is a live `D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH` command signature.
        unsafe { self.list().ExecuteIndirect(&sig, 1, &buffer.resource, offset, None, 0) };
        self.encoder.stats.commands += 1;
        Ok(())
    }
}
