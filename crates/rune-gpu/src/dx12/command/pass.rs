//! Direct DX12 render pass and compute pass encoders with deferred root-signature, bind-group,
//! and vertex-stride flushing, declaration-order dynamic offset binding, full GPU resource
//! retention, and automatic UAV barriers between compute dispatches.

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::ops::Range;

use rune_alloc::SmallBuf;
use rune_win32::Win32::Foundation::RECT;
use crate::win_com::d3d12::*;
use crate::win_com::{D3D_PRIMITIVE_TOPOLOGY, DXGI_FORMAT, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

use super::{Dx12CommandEncoder, EncoderRecorder};
use super::pass_state::{GraphicsCommandSink, RootCommandSink};
use crate::dx12::device::CommandSignatures;
use crate::dx12::pipeline::{Dx12BindGroup, Dx12ComputePipeline, Dx12RenderPipeline};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::types;

pub(crate) struct ResolveEntry {
    pub(crate) src: Dx12Texture,
    pub(crate) src_mip: u32,
    pub(crate) src_base_layer: u32,
    pub(crate) dst: Dx12Texture,
    pub(crate) dst_mip: u32,
    pub(crate) dst_base_layer: u32,
    pub(crate) layer_count: u32,
    pub(crate) format: DXGI_FORMAT,
}

fn report_pass_error(hub: &crate::error_hub::ErrorHub, err: &Dx12Error) {
    match err {
        Dx12Error::OutOfMemory(msg) => hub.report_oom(msg.clone()),
        Dx12Error::InvalidArgument(msg) => hub.report_validation(msg.clone()),
        Dx12Error::DeviceLost(msg) => {
            hub.mark_lost_now(types::DeviceLostReason::Unknown, msg.clone());
        }
        Dx12Error::MissingLibrary(_)
        | Dx12Error::UnsupportedResourceBindingTier { .. }
        | Dx12Error::HResult { .. } => {
            hub.report_internal(err.to_string());
        }
    }
}

/// Clamps a scissor rectangle into D3D12's non-negative `i32` range without `u32` addition
/// overflow or signed wrap-around.
pub(crate) fn clamp_scissor_rect(x: u32, y: u32, w: u32, h: u32) -> RECT {
    let max = i32::MAX as u32;
    RECT {
        left: x.min(max) as i32,
        top: y.min(max) as i32,
        right: x.saturating_add(w).min(max) as i32,
        bottom: y.saturating_add(h).min(max) as i32,
    }
}

fn validate_buffer_slice(
    kind: &'static str,
    gpu_va: u64,
    buffer_size: u64,
    offset: u64,
    size: u64,
) -> Result<(u64, u32), Dx12Error> {
    if offset.checked_add(size).is_none_or(|end| end > buffer_size) {
        return Err(Dx12Error::InvalidArgument(format!("{kind} buffer slice exceeds buffer size")));
    }
    let addr = gpu_va
        .checked_add(offset)
        .ok_or_else(|| Dx12Error::InvalidArgument(format!("{kind} buffer offset overflow")))?;
    let size_u32 = u32::try_from(size)
        .map_err(|_| Dx12Error::InvalidArgument(format!("{kind} buffer slice exceeds u32::MAX")))?;
    Ok((addr, size_u32))
}

/// Validates that a vertex buffer includes [`types::BufferUsages::VERTEX`].
pub(crate) fn validate_vertex_usage(usage: types::BufferUsages) -> Result<(), Dx12Error> {
    if !usage.contains(types::BufferUsages::VERTEX) {
        return Err(Dx12Error::InvalidArgument("vertex buffer lacks VERTEX usage".into()));
    }
    Ok(())
}

/// Validates a vertex buffer slice bounds, GPU VA addition, and `u32` view byte size.
pub(crate) fn validate_vertex_slice(
    gpu_va: u64,
    buffer_size: u64,
    offset: u64,
    size: u64,
) -> Result<(u64, u32), Dx12Error> {
    validate_buffer_slice("vertex", gpu_va, buffer_size, offset, size)
}

/// Validates an index buffer slice alignment (`2` or `4` bytes), bounds, GPU VA addition, and
/// `u32` view byte size.
pub(crate) fn validate_index_slice(
    gpu_va: u64,
    buffer_size: u64,
    format: types::IndexFormat,
    offset: u64,
    size: u64,
) -> Result<(u64, u32), Dx12Error> {
    let align = u64::from(format.byte_size());
    if offset % align != 0 {
        return Err(Dx12Error::InvalidArgument(format!(
            "index buffer offset must be {align}-byte aligned"
        )));
    }
    validate_buffer_slice("index", gpu_va, buffer_size, offset, size)
}

/// Validates that a query set's count lies in `1..=QUERY_SET_MAX_QUERIES`.
pub(crate) fn validate_query_set_count(count: u32) -> Result<(), Dx12Error> {
    if count == 0 || count > types::QUERY_SET_MAX_QUERIES {
        return Err(Dx12Error::InvalidArgument(format!(
            "query set count {count} must be in 1..={}",
            types::QUERY_SET_MAX_QUERIES
        )));
    }
    Ok(())
}

/// Validates a timestamp write targets a `Timestamp` query set with `query_index < count`.
pub(crate) fn validate_timestamp_write(
    ty: types::QueryType,
    count: u32,
    query_index: u32,
) -> Result<(), Dx12Error> {
    if !matches!(ty, types::QueryType::Timestamp) {
        return Err(Dx12Error::InvalidArgument(
            "write_timestamp requires a Timestamp query set".into(),
        ));
    }
    if query_index >= count {
        return Err(Dx12Error::InvalidArgument(format!(
            "timestamp query index {query_index} out of range (count {count})"
        )));
    }
    Ok(())
}

/// Validates `resolve_query_set` range, destination usage/heap/alignment, and checked byte bounds,
/// returning the number of queries to resolve (`range.end - range.start`).
pub(crate) fn validate_query_resolve(
    query_set_count: u32,
    range: &Range<u32>,
    dst_usage: types::BufferUsages,
    dst_heap_type: D3D12_HEAP_TYPE,
    dst_size: u64,
    dst_offset: u64,
) -> Result<u32, Dx12Error> {
    if range.start > range.end || range.end > query_set_count {
        return Err(Dx12Error::InvalidArgument(format!(
            "query resolve range {}..{} out of range (count {query_set_count})",
            range.start, range.end
        )));
    }
    if !dst_usage.contains(types::BufferUsages::QUERY_RESOLVE) {
        return Err(Dx12Error::InvalidArgument(
            "resolve_query_set destination buffer lacks QUERY_RESOLVE usage".into(),
        ));
    }
    if dst_heap_type == D3D12_HEAP_TYPE_UPLOAD {
        return Err(Dx12Error::InvalidArgument(
            "resolve_query_set destination buffer cannot reside on an UPLOAD heap".into(),
        ));
    }
    if dst_offset % types::QUERY_RESOLVE_BUFFER_ALIGNMENT != 0 {
        return Err(Dx12Error::InvalidArgument(format!(
            "resolve_query_set destination offset {dst_offset} must be {}-byte aligned",
            types::QUERY_RESOLVE_BUFFER_ALIGNMENT
        )));
    }
    let count = range.end - range.start;
    let bytes = u64::from(count)
        .checked_mul(u64::from(types::QUERY_SIZE))
        .ok_or_else(|| Dx12Error::InvalidArgument("query resolve byte length overflow".into()))?;
    if dst_offset.checked_add(bytes).is_none_or(|end| end > dst_size) {
        return Err(Dx12Error::InvalidArgument(
            "resolve_query_set destination range exceeds buffer size".into(),
        ));
    }
    Ok(count)
}

struct Dx12GraphicsSink<'a> {
    encoder: EncoderRecorder<'a>,
}

impl Dx12GraphicsSink<'_> {
    #[inline]
    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_deref().expect("render pass has open list")
    }
}

impl RootCommandSink<Dx12RenderPipeline, Dx12BindGroup> for Dx12GraphicsSink<'_> {
    fn set_root_signature(&mut self, pipeline: &Dx12RenderPipeline) {
        // SAFETY: binding live graphics root signature on open command list.
        unsafe { self.list().SetGraphicsRootSignature(&pipeline.layout.raw) };
        self.encoder.stats.commands += 1;
    }

    fn set_pipeline_state(&mut self, pipeline: &Dx12RenderPipeline) {
        self.encoder.retained_mut().retain_render_pipeline(pipeline);
        // SAFETY: binding live graphics PSO on open command list.
        unsafe { self.list().SetPipelineState(&pipeline.raw) };
        self.encoder.stats.commands += 1;
    }

    fn set_sampler_heap(&mut self, root_index: u32) {
        let base = self.encoder.device.heaps.samplers.gpu_base();
        // SAFETY: binding the global 2048-slot sampler heap table to `root_index`.
        unsafe { self.list().SetGraphicsRootDescriptorTable(root_index, base) };
        self.encoder.stats.commands += 1;
    }

    fn prepare_bind_group(&mut self, group: &Dx12BindGroup) -> Result<(), Dx12Error> {
        let id = group.identity();
        if self.encoder.scratch().pass_read_only_groups.contains(id) {
            return Ok(());
        }
        for (tv, _) in group.views_to_bind.iter() {
            self.encoder.record_view_use(tv)?;
        }
        self.encoder.retained_mut().retain_bind_group(group);
        for (buf, state) in group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
        }
        for (tv, state) in group.views_to_bind.iter() {
            self.encoder.queue_texture_view(tv, *state);
        }
        self.encoder.scratch_mut().record_graphics_bind_group(id, group);
        Ok(())
    }

    fn flush_barriers(&mut self) {
        self.encoder.flush_pending_barriers();
    }

    fn set_descriptor_table(&mut self, root_index: u32, gpu_ptr: u64) {
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_ptr };
        // SAFETY: `handle` is a valid slice inside the currently bound `GeneralHeap`.
        unsafe { self.list().SetGraphicsRootDescriptorTable(root_index, handle) };
        self.encoder.stats.commands += 1;
    }

    fn set_root_cbv(&mut self, root_index: u32, gpu_va: u64) {
        // SAFETY: `gpu_va` is a validated, 256-byte-aligned, in-bounds dynamic uniform buffer VA.
        unsafe { self.list().SetGraphicsRootConstantBufferView(root_index, gpu_va) };
        self.encoder.stats.commands += 1;
    }

    fn set_root_constants(&mut self, root_index: u32, dest_offset_dwords: u32, values: &[u32]) {
        // SAFETY: `values` holds `values.len()` 32-bit constants matching the validated root param.
        unsafe {
            self.list().SetGraphicsRoot32BitConstants(
                root_index,
                values.len() as u32,
                values.as_ptr().cast(),
                dest_offset_dwords,
            );
        }
        self.encoder.stats.commands += 1;
    }
}

impl GraphicsCommandSink<Dx12RenderPipeline, Dx12BindGroup> for Dx12GraphicsSink<'_> {
    fn set_primitive_topology(&mut self, topology: D3D_PRIMITIVE_TOPOLOGY) {
        // SAFETY: `topology` comes from a valid `Dx12RenderPipeline` on an open command list.
        unsafe { self.list().IASetPrimitiveTopology(topology) };
        self.encoder.stats.commands += 1;
    }

    fn set_vertex_buffer(&mut self, slot: u32, gpu_va: u64, size: u32, stride: u32) {
        let view = D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: gpu_va,
            SizeInBytes: size,
            StrideInBytes: stride,
        };
        // SAFETY: valid retained vertex buffer view with active pipeline stride on open list.
        unsafe { self.list().IASetVertexBuffers(slot, Some(&[view])) };
        self.encoder.stats.commands += 1;
    }
}

struct Dx12ComputeSink<'a> {
    encoder: EncoderRecorder<'a>,
    uav_resources: &'a mut SmallBuf<ID3D12Resource, 4>,
}

impl Dx12ComputeSink<'_> {
    #[inline]
    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_deref().expect("compute pass has open list")
    }
}

impl RootCommandSink<Dx12ComputePipeline, Dx12BindGroup> for Dx12ComputeSink<'_> {
    fn set_root_signature(&mut self, pipeline: &Dx12ComputePipeline) {
        // SAFETY: binding live compute root signature on open command list.
        unsafe { self.list().SetComputeRootSignature(&pipeline.layout.raw) };
        self.encoder.stats.commands += 1;
    }

    fn set_pipeline_state(&mut self, pipeline: &Dx12ComputePipeline) {
        self.encoder.retained_mut().retain_compute_pipeline(pipeline);
        // SAFETY: binding live compute PSO on open command list.
        unsafe { self.list().SetPipelineState(&pipeline.raw) };
        self.encoder.stats.commands += 1;
    }

    fn set_sampler_heap(&mut self, root_index: u32) {
        let base = self.encoder.device.heaps.samplers.gpu_base();
        // SAFETY: binding the global 2048-slot sampler heap table to `root_index`.
        unsafe { self.list().SetComputeRootDescriptorTable(root_index, base) };
        self.encoder.stats.commands += 1;
    }

    fn prepare_bind_group(&mut self, group: &Dx12BindGroup) -> Result<(), Dx12Error> {
        for (tv, _) in group.views_to_bind.iter() {
            self.encoder.record_view_use(tv)?;
        }
        self.encoder.retained_mut().retain_bind_group(group);
        for (buf, state) in group.buffers_to_bind.iter() {
            self.encoder.queue_buffer_transition(buf, *state);
            if *state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                && !self.uav_resources.iter().any(|r| r == &buf.resource)
            {
                self.uav_resources.push(buf.resource.clone());
            }
        }
        for (tv, state) in group.views_to_bind.iter() {
            self.encoder.queue_texture_view(tv, *state);
            if *state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                && !self.uav_resources.iter().any(|r| r == &tv.texture.resource)
            {
                self.uav_resources.push(tv.texture.resource.clone());
            }
        }
        Ok(())
    }

    fn flush_barriers(&mut self) {
        self.encoder.flush_pending_barriers();
    }

    fn set_descriptor_table(&mut self, root_index: u32, gpu_ptr: u64) {
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_ptr };
        // SAFETY: `handle` is a valid slice inside the currently bound `GeneralHeap`.
        unsafe { self.list().SetComputeRootDescriptorTable(root_index, handle) };
        self.encoder.stats.commands += 1;
    }

    fn set_root_cbv(&mut self, root_index: u32, gpu_va: u64) {
        // SAFETY: `gpu_va` is a validated, 256-byte-aligned, in-bounds dynamic uniform buffer VA.
        unsafe { self.list().SetComputeRootConstantBufferView(root_index, gpu_va) };
        self.encoder.stats.commands += 1;
    }

    fn set_root_constants(&mut self, root_index: u32, dest_offset_dwords: u32, values: &[u32]) {
        // SAFETY: `values` holds `values.len()` 32-bit constants matching the validated root param.
        unsafe {
            self.list().SetComputeRoot32BitConstants(
                root_index,
                values.len() as u32,
                values.as_ptr().cast(),
                dest_offset_dwords,
            );
        }
        self.encoder.stats.commands += 1;
    }
}

/// Concrete zero-vtable DX12 render pass encoder.
///
/// Deferred pipeline, bind-group, immediate, and vertex-buffer state lives on
/// `encoder.graphics_state` so it persists across `dx12::exports` transient `with_raw_pass` calls.
pub struct Dx12RenderPass<'a> {
    pub(crate) encoder: &'a mut Dx12CommandEncoder,
    pub(crate) resolves: SmallBuf<ResolveEntry, 2>,
}

impl<'a> Dx12RenderPass<'a> {
    pub(super) fn new(
        encoder: &'a mut Dx12CommandEncoder,
        resolves: SmallBuf<ResolveEntry, 2>,
    ) -> Self {
        encoder.scratch_mut().pass_read_only_groups.clear();
        Self { encoder, resolves }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_deref().expect("render pass has open list")
    }

    fn flush_before_draw(&mut self, special: [u32; 3]) -> Result<(), Dx12Error> {
        let (state, encoder) = self.encoder.split_graphics();
        let mut sink = Dx12GraphicsSink { encoder };
        state.flush_before_draw(special, &mut sink)
    }

    pub fn set_pipeline(&mut self, pipeline: &Dx12RenderPipeline) {
        self.encoder.graphics_state.set_pipeline(pipeline);
    }

    pub(crate) fn clear_pipeline(&mut self) {
        self.encoder.graphics_state.clear_pipeline();
    }

    #[cfg(not(feature = "test-gpu-noop"))]
    pub(crate) fn reset_bundle_state(&mut self) {
        self.encoder.graphics_state.reset();
        if let Some(list) = self.encoder.list.as_deref() {
            // SAFETY: `list` is an open graphics command list; `None` unbinds the IA index buffer.
            unsafe { list.IASetIndexBuffer(None) };
        }
    }

    /// Stages `bind_group` at group `index`, consuming `dynamic_offsets` strictly in binding
    /// declaration order when flushed before the next draw.
    pub fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &Dx12BindGroup,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        self.encoder.graphics_state.set_bind_group(index, bind_group, dynamic_offsets)
    }

    pub(crate) fn clear_bind_group(
        &mut self,
        index: u32,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        self.encoder.graphics_state.clear_bind_group(index, dynamic_offsets)
    }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), Dx12Error> {
        self.encoder.graphics_state.poison_bind_group(index)
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if let Err(err) = self.encoder.graphics_state.try_set_immediates(offset, data) {
            report_pass_error(&self.encoder.device.error_hub, &err);
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: &Dx12Buffer, offset: u64, size: u64) {
        let (gpu_va, size_u32) = match buffer
            .check_device(&self.encoder.device.sync, "vertex")
            .and_then(|()| validate_vertex_usage(buffer.usage()))
            .and_then(|()| validate_vertex_slice(buffer.gpu_va, buffer.size(), offset, size))
        {
            Ok(v) => v,
            Err(err) => {
                self.encoder.graphics_state.clear_vertex_buffer(slot);
                report_pass_error(&self.encoder.device.error_hub, &err);
                return;
            }
        };
        if let Err(err) = self.encoder.graphics_state.set_vertex_buffer(slot, gpu_va, size_u32) {
            self.encoder.device.error_hub.report_validation(err.to_string());
            return;
        }
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
        self.encoder.retained_mut().retain_buffer(buffer);
    }

    pub fn set_index_buffer(
        &mut self,
        buffer: &Dx12Buffer,
        format: types::IndexFormat,
        offset: u64,
        size: u64,
    ) {
        self.encoder.graphics_state.clear_index_buffer();
        let (gpu_va, size_u32) = match buffer
            .check_pass_input(&self.encoder.device.sync, types::BufferUsages::INDEX, "index", "INDEX")
            .and_then(|()| validate_index_slice(buffer.gpu_va, buffer.size(), format, offset, size))
        {
            Ok(v) => v,
            Err(err) => {
                report_pass_error(&self.encoder.device.error_hub, &err);
                return;
            }
        };
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDEX_BUFFER);
        self.encoder.flush_pending_barriers();
        self.encoder.retained_mut().retain_buffer(buffer);
        let view = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: gpu_va,
            SizeInBytes: size_u32,
            Format: match format {
                types::IndexFormat::Uint16 => DXGI_FORMAT_R16_UINT,
                types::IndexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
            },
        };
        // SAFETY: valid index buffer view on open command list.
        unsafe { self.list().IASetIndexBuffer(Some(&view)) };
        self.encoder.graphics_state.set_index_buffer();
        self.encoder.stats.commands += 1;
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        let vp = match super::validate::validate_viewport(x, y, w, h, min_depth, max_depth) {
            Ok(vp) => vp,
            Err(err) => {
                report_pass_error(&self.encoder.device.error_hub, &err);
                return;
            }
        };
        // SAFETY: `vp` was validated as finite and within D3D12 viewport and depth bounds.
        unsafe { self.list().RSSetViewports(&[vp]) };
    }

    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let r = clamp_scissor_rect(x, y, w, h);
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
        if let Err(err) = self.flush_before_draw([vertices.start, instances.start, 0]) {
            report_pass_error(&self.encoder.device.error_hub, &err);
            return;
        }
        // SAFETY: draw call on open command list after validated deferred state flush.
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
        if let Err(err) = self.encoder.graphics_state.validate_index_buffer() {
            report_pass_error(&self.encoder.device.error_hub, &err);
            return;
        }
        if let Err(err) = self.flush_before_draw([base_vertex as u32, instances.start, 0]) {
            report_pass_error(&self.encoder.device.error_hub, &err);
            return;
        }
        // SAFETY: indexed draw call on open command list after validated deferred state flush.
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

    fn execute_indirect_draw(
        &mut self,
        indexed: bool,
        buffer: &Dx12Buffer,
        offset: u64,
        count_buf: Option<(&Dx12Buffer, u64)>,
        max_count: u32,
    ) -> Result<(), Dx12Error> {
        let stride = if indexed { CommandSignatures::DRAW_INDEXED_STRIDE } else { CommandSignatures::DRAW_STRIDE };
        let total = u64::from(stride) * u64::from(max_count);
        super::validate::validate_indirect_range(buffer, &self.encoder.device.sync, offset, total)?;
        if let Some((cb, coff)) = count_buf {
            if !self.encoder.device.features().contains(types::Features::MULTI_DRAW_INDIRECT_COUNT) {
                return Err(Dx12Error::InvalidArgument("multi_draw_indirect_count requires Features::MULTI_DRAW_INDIRECT_COUNT".into()));
            }
            super::validate::validate_indirect_range(cb, &self.encoder.device.sync, coff, 4)?;
        }
        if indexed {
            self.encoder.graphics_state.validate_index_buffer()?;
        }
        self.flush_before_draw([0, 0, 0])?;
        if max_count == 0 {
            return Ok(());
        }
        self.encoder.queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        if let Some((cb, _)) = count_buf {
            self.encoder.queue_buffer_transition(cb, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        }
        self.encoder.flush_pending_barriers();
        self.encoder.retained_mut().retain_buffer(buffer);
        if let Some((cb, _)) = count_buf {
            self.encoder.retained_mut().retain_buffer(cb);
        }
        let sigs = self.encoder.device.command_signatures()?;
        let sig = if indexed { sigs.draw_indexed.clone() } else { sigs.draw.clone() };
        let (c_res, c_off) = count_buf.map_or((None, 0), |(cb, coff)| (Some(&cb.resource), cb.base_offset + coff));
        // SAFETY: `sig` matches `indexed` (16 B / 20 B); argument and optional count ranges are validated and retained.
        unsafe { self.list().ExecuteIndirect(&sig, max_count, &buffer.resource, buffer.base_offset + offset, c_res, c_off) };
        self.encoder.stats.commands += 1;
        Ok(())
    }

    pub fn draw_indirect(&mut self, buffer: &Dx12Buffer, offset: u64) -> Result<(), Dx12Error> { self.execute_indirect_draw(false, buffer, offset, None, 1) }
    pub fn draw_indexed_indirect(&mut self, buffer: &Dx12Buffer, offset: u64) -> Result<(), Dx12Error> { self.execute_indirect_draw(true, buffer, offset, None, 1) }
    pub fn multi_draw_indirect(&mut self, buffer: &Dx12Buffer, offset: u64, count: u32) -> Result<(), Dx12Error> { self.execute_indirect_draw(false, buffer, offset, None, count) }
    pub fn multi_draw_indexed_indirect(&mut self, buffer: &Dx12Buffer, offset: u64, count: u32) -> Result<(), Dx12Error> { self.execute_indirect_draw(true, buffer, offset, None, count) }
    pub fn multi_draw_indirect_count(&mut self, buffer: &Dx12Buffer, offset: u64, count_buffer: &Dx12Buffer, count_offset: u64, max_count: u32) -> Result<(), Dx12Error> { self.execute_indirect_draw(false, buffer, offset, Some((count_buffer, count_offset)), max_count) }
    pub fn multi_draw_indexed_indirect_count(&mut self, buffer: &Dx12Buffer, offset: u64, count_buffer: &Dx12Buffer, count_offset: u64, max_count: u32) -> Result<(), Dx12Error> { self.execute_indirect_draw(true, buffer, offset, Some((count_buffer, count_offset)), max_count) }
}

impl Drop for Dx12RenderPass<'_> {
    fn drop(&mut self) {
        self.encoder.graphics_state.reset();
        self.encoder.scratch_mut().pass_read_only_groups.clear();
        if self.resolves.is_empty() {
            return;
        }
        let resolves = std::mem::take(&mut self.resolves);
        for entry in resolves {
            let src_max = entry.src.array_layer_count.saturating_sub(entry.src_base_layer);
            let dst_max = entry.dst.array_layer_count.saturating_sub(entry.dst_base_layer);
            let count = entry.layer_count.min(src_max).min(dst_max);
            for i in 0..count {
                let src_sub = entry.src.calc_subresource(entry.src_mip, entry.src_base_layer + i);
                let dst_sub = entry.dst.calc_subresource(entry.dst_mip, entry.dst_base_layer + i);
                self.encoder
                    .queue_texture_subresource(&entry.src, src_sub, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
                self.encoder
                    .queue_texture_subresource(&entry.dst, dst_sub, D3D12_RESOURCE_STATE_RESOLVE_DEST);
            }
            self.encoder.flush_pending_barriers();
            if let Some(list) = self.encoder.list.as_ref() {
                for i in 0..count {
                    let src_sub = entry.src.calc_subresource(entry.src_mip, entry.src_base_layer + i);
                    let dst_sub = entry.dst.calc_subresource(entry.dst_mip, entry.dst_base_layer + i);
                    // SAFETY: resolving MSAA `src` slice into single-sample `dst` slice in resolve states.
                    unsafe {
                        list.ResolveSubresource(
                            &entry.dst.resource,
                            dst_sub,
                            &entry.src.resource,
                            src_sub,
                            entry.format,
                        );
                    }
                }
            }
        }
    }
}

/// Concrete zero-vtable DX12 compute pass encoder with automatic inter-dispatch UAV barriers.
pub struct Dx12ComputePass<'a> {
    pub(crate) encoder: &'a mut Dx12CommandEncoder,
    pub(crate) uav_resources: SmallBuf<ID3D12Resource, 4>,
    pub(crate) had_dispatch: bool,
}

impl<'a> Dx12ComputePass<'a> {
    pub(super) fn new(encoder: &'a mut Dx12CommandEncoder) -> Self {
        Self { encoder, uav_resources: SmallBuf::new(), had_dispatch: false }
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        self.encoder.list.as_deref().expect("compute pass has open list")
    }

    fn flush_before_dispatch(&mut self, special: [u32; 3]) -> Result<(), Dx12Error> {
        let (state, encoder) = self.encoder.split_compute();
        let mut sink = Dx12ComputeSink { encoder, uav_resources: &mut self.uav_resources };
        state.flush_before_dispatch(special, &mut sink)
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
        self.encoder.compute_state.set_pipeline(pipeline);
    }

    pub(crate) fn clear_pipeline(&mut self) {
        self.encoder.compute_state.clear_pipeline();
    }

    pub fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: &Dx12BindGroup,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        self.encoder.compute_state.set_bind_group(index, bind_group, dynamic_offsets)
    }

    pub(crate) fn clear_bind_group(
        &mut self,
        index: u32,
        dynamic_offsets: &[u32],
    ) -> Result<(), Dx12Error> {
        self.encoder.compute_state.clear_bind_group(index, dynamic_offsets)
    }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), Dx12Error> {
        self.encoder.compute_state.poison_bind_group(index)
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if let Err(err) = self.encoder.compute_state.try_set_immediates(offset, data) {
            report_pass_error(&self.encoder.device.error_hub, &err);
        }
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        if let Err(err) = self.encoder.compute_state.validate_ready() {
            self.encoder.device.error_hub.report_validation(err.to_string());
            return;
        }
        self.emit_inter_dispatch_uav_barriers();
        if let Err(err) = self.flush_before_dispatch([x, y, z]) {
            report_pass_error(&self.encoder.device.error_hub, &err);
            return;
        }
        // SAFETY: compute dispatch on open command list after validated deferred state flush.
        unsafe { self.list().Dispatch(x, y, z) };
        self.had_dispatch = true;
        self.encoder.stats.commands += 1;
    }

    pub fn dispatch_workgroups_indirect(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
    ) -> Result<(), Dx12Error> {
        super::validate::validate_indirect_buffer(buffer, &self.encoder.device.sync, offset, CommandSignatures::DISPATCH_STRIDE)?;
        self.encoder.compute_state.validate_ready()?;
        self.emit_inter_dispatch_uav_barriers();
        self.flush_before_dispatch([0, 0, 0])?;
        self.encoder
            .queue_buffer_transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        self.encoder.flush_pending_barriers();
        self.encoder.retained_mut().retain_buffer(buffer);
        let sig = self.encoder.device.command_signatures()?.dispatch.clone();
        // SAFETY: `sig` is a live 12-byte `D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH` signature.
        unsafe { self.list().ExecuteIndirect(&sig, 1, &buffer.resource, buffer.base_offset + offset, None, 0) };
        self.had_dispatch = true;
        self.encoder.stats.commands += 1;
        Ok(())
    }
}

impl Drop for Dx12ComputePass<'_> {
    fn drop(&mut self) {
        self.encoder.compute_state.reset();
    }
}
