//! Ergonomic method wrappers on `ID3D12GraphicsCommandList` and `ID3D12GraphicsCommandList2`.

#![allow(unsafe_code, non_snake_case, clippy::too_many_arguments)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use windows_sys::Win32::Foundation::RECT;

use super::consts::*;
use super::pso_types::D3D12_WRITEBUFFERIMMEDIATE_PARAMETER;
use super::root_types::{D3D12_INDEX_BUFFER_VIEW, D3D12_VERTEX_BUFFER_VIEW};
use super::types::*;
use super::{
    ID3D12CommandAllocator, ID3D12CommandSignature, ID3D12DescriptorHeap,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList2, ID3D12PipelineState, ID3D12QueryHeap,
    ID3D12Resource, ID3D12RootSignature,
};
use crate::win_com::dxgi::DXGI_FORMAT;
use crate::win_com::{ComArg, ComResult, D3D_PRIMITIVE_TOPOLOGY, DxWrapper};

const _: () = {
    assert!(size_of::<Option<ID3D12DescriptorHeap>>() == size_of::<*mut c_void>());
};

impl ID3D12GraphicsCommandList {
    pub unsafe fn Close(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Close)(self.as_raw()) }.ok()
    }
    pub unsafe fn Reset(&self, alloc: &ID3D12CommandAllocator, pso: Option<&ID3D12PipelineState>) -> ComResult<()> {
        unsafe { (self.vtbl().Reset)(self.as_raw(), alloc.as_raw(), pso.as_com_ptr()) }.ok()
    }
    pub unsafe fn DrawInstanced(&self, vtx: u32, inst: u32, start_vtx: u32, start_inst: u32) {
        unsafe { (self.vtbl().DrawInstanced)(self.as_raw(), vtx, inst, start_vtx, start_inst) };
    }
    pub unsafe fn DrawIndexedInstanced(&self, idx: u32, inst: u32, start_idx: u32, base_vtx: i32, start_inst: u32) {
        unsafe { (self.vtbl().DrawIndexedInstanced)(self.as_raw(), idx, inst, start_idx, base_vtx, start_inst) };
    }
    pub unsafe fn Dispatch(&self, x: u32, y: u32, z: u32) {
        unsafe { (self.vtbl().Dispatch)(self.as_raw(), x, y, z) };
    }
    pub unsafe fn CopyBufferRegion(&self, dst: &ID3D12Resource, dst_off: u64, src: &ID3D12Resource, src_off: u64, bytes: u64) {
        unsafe { (self.vtbl().CopyBufferRegion)(self.as_raw(), dst.as_raw(), dst_off, src.as_raw(), src_off, bytes) };
    }
    pub unsafe fn CopyTextureRegion(
        &self,
        dst: *const D3D12_TEXTURE_COPY_LOCATION,
        dst_x: u32,
        dst_y: u32,
        dst_z: u32,
        src: *const D3D12_TEXTURE_COPY_LOCATION,
        src_box: Option<*const D3D12_BOX>,
    ) {
        unsafe { (self.vtbl().CopyTextureRegion)(self.as_raw(), dst, dst_x, dst_y, dst_z, src, src_box.unwrap_or(ptr::null())) };
    }
    pub unsafe fn ResolveSubresource(&self, dst: &ID3D12Resource, dst_sub: u32, src: &ID3D12Resource, src_sub: u32, fmt: DXGI_FORMAT) {
        unsafe { (self.vtbl().ResolveSubresource)(self.as_raw(), dst.as_raw(), dst_sub, src.as_raw(), src_sub, fmt) };
    }
    pub unsafe fn IASetPrimitiveTopology(&self, topo: D3D_PRIMITIVE_TOPOLOGY) {
        unsafe { (self.vtbl().IASetPrimitiveTopology)(self.as_raw(), topo) };
    }
    pub unsafe fn RSSetViewports(&self, viewports: &[D3D12_VIEWPORT]) {
        unsafe { (self.vtbl().RSSetViewports)(self.as_raw(), viewports.len() as u32, viewports.as_ptr()) };
    }
    pub unsafe fn RSSetScissorRects(&self, rects: &[RECT]) {
        unsafe { (self.vtbl().RSSetScissorRects)(self.as_raw(), rects.len() as u32, rects.as_ptr()) };
    }
    pub unsafe fn OMSetBlendFactor(&self, factor: Option<&[f32; 4]>) {
        unsafe { (self.vtbl().OMSetBlendFactor)(self.as_raw(), factor.map_or(ptr::null(), |f| f.as_ptr())) };
    }
    pub unsafe fn OMSetStencilRef(&self, stencil_ref: u32) {
        unsafe { (self.vtbl().OMSetStencilRef)(self.as_raw(), stencil_ref) };
    }
    pub unsafe fn SetPipelineState(&self, pso: &ID3D12PipelineState) {
        unsafe { (self.vtbl().SetPipelineState)(self.as_raw(), pso.as_raw()) };
    }
    pub unsafe fn ResourceBarrier(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        unsafe { (self.vtbl().ResourceBarrier)(self.as_raw(), barriers.len() as u32, barriers.as_ptr()) };
    }
    pub unsafe fn SetDescriptorHeaps(&self, heaps: &[Option<ID3D12DescriptorHeap>]) {
        unsafe { (self.vtbl().SetDescriptorHeaps)(self.as_raw(), heaps.len() as u32, heaps.as_ptr().cast()) };
    }
    pub unsafe fn SetComputeRootSignature(&self, sig: &ID3D12RootSignature) {
        unsafe { (self.vtbl().SetComputeRootSignature)(self.as_raw(), sig.as_raw()) };
    }
    pub unsafe fn SetGraphicsRootSignature(&self, sig: &ID3D12RootSignature) {
        unsafe { (self.vtbl().SetGraphicsRootSignature)(self.as_raw(), sig.as_raw()) };
    }
    pub unsafe fn SetComputeRootDescriptorTable(&self, idx: u32, base: D3D12_GPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().SetComputeRootDescriptorTable)(self.as_raw(), idx, base) };
    }
    pub unsafe fn SetGraphicsRootDescriptorTable(&self, idx: u32, base: D3D12_GPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().SetGraphicsRootDescriptorTable)(self.as_raw(), idx, base) };
    }
    pub unsafe fn SetComputeRoot32BitConstants(&self, idx: u32, num: u32, data: *const c_void, dest_off: u32) {
        unsafe { (self.vtbl().SetComputeRoot32BitConstants)(self.as_raw(), idx, num, data, dest_off) };
    }
    pub unsafe fn SetGraphicsRoot32BitConstants(&self, idx: u32, num: u32, data: *const c_void, dest_off: u32) {
        unsafe { (self.vtbl().SetGraphicsRoot32BitConstants)(self.as_raw(), idx, num, data, dest_off) };
    }
    pub unsafe fn SetComputeRootConstantBufferView(&self, idx: u32, va: u64) {
        unsafe { (self.vtbl().SetComputeRootConstantBufferView)(self.as_raw(), idx, va) };
    }
    pub unsafe fn SetGraphicsRootConstantBufferView(&self, idx: u32, va: u64) {
        unsafe { (self.vtbl().SetGraphicsRootConstantBufferView)(self.as_raw(), idx, va) };
    }
    pub unsafe fn IASetIndexBuffer(&self, view: Option<*const D3D12_INDEX_BUFFER_VIEW>) {
        unsafe { (self.vtbl().IASetIndexBuffer)(self.as_raw(), view.unwrap_or(ptr::null())) };
    }
    pub unsafe fn IASetVertexBuffers(&self, start_slot: u32, views: Option<&[D3D12_VERTEX_BUFFER_VIEW]>) {
        let (n, p) = views.map_or((0, ptr::null()), |s| (s.len() as u32, s.as_ptr()));
        unsafe { (self.vtbl().IASetVertexBuffers)(self.as_raw(), start_slot, n, p) };
    }
    pub unsafe fn OMSetRenderTargets(
        &self,
        num_rtvs: u32,
        rtvs: Option<*const D3D12_CPU_DESCRIPTOR_HANDLE>,
        single_handle: bool,
        dsv: Option<*const D3D12_CPU_DESCRIPTOR_HANDLE>,
    ) {
        unsafe {
            (self.vtbl().OMSetRenderTargets)(
                self.as_raw(),
                num_rtvs,
                rtvs.unwrap_or(ptr::null()),
                i32::from(single_handle),
                dsv.unwrap_or(ptr::null()),
            )
        };
    }
    pub unsafe fn ClearDepthStencilView(&self, dsv: D3D12_CPU_DESCRIPTOR_HANDLE, flags: D3D12_CLEAR_FLAGS, depth: f32, stencil: u8, rects: Option<&[RECT]>) {
        let (n, p) = rects.map_or((0, ptr::null()), |s| (s.len() as u32, s.as_ptr()));
        unsafe { (self.vtbl().ClearDepthStencilView)(self.as_raw(), dsv, flags, depth, stencil, n, p) };
    }
    pub unsafe fn ClearRenderTargetView(&self, rtv: D3D12_CPU_DESCRIPTOR_HANDLE, rgba: &[f32; 4], rects: Option<&[RECT]>) {
        let (n, p) = rects.map_or((0, ptr::null()), |s| (s.len() as u32, s.as_ptr()));
        unsafe { (self.vtbl().ClearRenderTargetView)(self.as_raw(), rtv, rgba.as_ptr(), n, p) };
    }
    pub unsafe fn EndQuery(&self, heap: &ID3D12QueryHeap, ty: D3D12_QUERY_TYPE, index: u32) {
        unsafe { (self.vtbl().EndQuery)(self.as_raw(), heap.as_raw(), ty, index) };
    }
    pub unsafe fn ResolveQueryData(&self, heap: &ID3D12QueryHeap, ty: D3D12_QUERY_TYPE, start: u32, count: u32, dst: &ID3D12Resource, dst_off: u64) {
        unsafe { (self.vtbl().ResolveQueryData)(self.as_raw(), heap.as_raw(), ty, start, count, dst.as_raw(), dst_off) };
    }
    pub unsafe fn ExecuteIndirect(
        &self,
        sig: &ID3D12CommandSignature,
        max_count: u32,
        arg_buf: &ID3D12Resource,
        arg_off: u64,
        count_buf: Option<&ID3D12Resource>,
        count_off: u64,
    ) {
        unsafe {
            (self.vtbl().ExecuteIndirect)(
                self.as_raw(),
                sig.as_raw(),
                max_count,
                arg_buf.as_raw(),
                arg_off,
                count_buf.as_com_ptr(),
                count_off,
            )
        };
    }
}

impl ID3D12GraphicsCommandList2 {
    pub unsafe fn WriteBufferImmediate(
        &self,
        count: u32,
        params: *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER,
        modes: Option<*const D3D12_WRITEBUFFERIMMEDIATE_MODE>,
    ) {
        unsafe { (self.vtbl().WriteBufferImmediate)(self.as_raw(), count, params, modes.unwrap_or(ptr::null())) };
    }
}
