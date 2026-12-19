//! Direct3D 12 COM vtables (25 interfaces) with MSVC x64 UDT-return hidden out-pointers (Rule 2)
//! and compile-time `size_of` / `offset_of!` locks on every called slot.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use rune_win32::Win32::Foundation::{HANDLE, LUID, RECT};
use rune_win32::core::BOOL;
use rune_win32::Win32::Security::SECURITY_ATTRIBUTES;

use super::consts::*;
use super::pso_types::*;
use super::root_types::*;
use super::types::*;
use super::view_types::*;
use crate::win_com::dxgi::DXGI_FORMAT;
use crate::win_com::{D3D_PRIMITIVE_TOPOLOGY, Guid, HResult, IUnknownVtbl};

#[repr(C)]
pub struct ID3D12ObjectVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_4: [usize; 2],
    pub SetPrivateDataInterface: unsafe extern "system" fn(this: *mut c_void, guid: *const Guid, data: *mut c_void) -> HResult,
    pub SetName: unsafe extern "system" fn(this: *mut c_void, name: *const u16) -> HResult,
}

#[repr(C)]
pub struct ID3D12DeviceChildVtbl {
    pub base: ID3D12ObjectVtbl,
    pub GetDevice: unsafe extern "system" fn(this: *mut c_void, riid: *const Guid, dev: *mut *mut c_void) -> HResult,
}

#[repr(C)] pub struct ID3D12PageableVtbl { pub base: ID3D12DeviceChildVtbl }
#[repr(C)] pub struct ID3D12RootSignatureVtbl { pub base: ID3D12DeviceChildVtbl }
#[repr(C)] pub struct ID3D12QueryHeapVtbl { pub base: ID3D12PageableVtbl }
#[repr(C)] pub struct ID3D12CommandSignatureVtbl { pub base: ID3D12PageableVtbl }

#[repr(C)]
pub struct ID3D12HeapVtbl {
    pub base: ID3D12PageableVtbl,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, out: *mut D3D12_HEAP_DESC) -> *mut D3D12_HEAP_DESC,
}

#[repr(C)]
pub struct ID3D12ResourceVtbl {
    pub base: ID3D12PageableVtbl,
    pub Map: unsafe extern "system" fn(this: *mut c_void, sub: u32, read_range: *const D3D12_RANGE, data: *mut *mut c_void) -> HResult,
    pub Unmap: unsafe extern "system" fn(this: *mut c_void, sub: u32, written_range: *const D3D12_RANGE),
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, out: *mut D3D12_RESOURCE_DESC) -> *mut D3D12_RESOURCE_DESC,
    pub GetGPUVirtualAddress: unsafe extern "system" fn(this: *mut c_void) -> u64,
    pub _pad_12_14: [usize; 3],
}

#[repr(C)]
pub struct ID3D12CommandAllocatorVtbl {
    pub base: ID3D12PageableVtbl,
    pub Reset: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

#[repr(C)]
pub struct ID3D12FenceVtbl {
    pub base: ID3D12PageableVtbl,
    pub GetCompletedValue: unsafe extern "system" fn(this: *mut c_void) -> u64,
    pub SetEventOnCompletion: unsafe extern "system" fn(this: *mut c_void, value: u64, event: HANDLE) -> HResult,
    pub Signal: unsafe extern "system" fn(this: *mut c_void, value: u64) -> HResult,
}

#[repr(C)]
pub struct ID3D12PipelineStateVtbl {
    pub base: ID3D12PageableVtbl,
    pub GetCachedBlob: unsafe extern "system" fn(this: *mut c_void, blob: *mut *mut c_void) -> HResult,
}

#[repr(C)]
pub struct ID3D12PipelineLibraryVtbl {
    pub base: ID3D12DeviceChildVtbl,
    pub StorePipeline: unsafe extern "system" fn(this: *mut c_void, name: *const u16, pipeline: *mut c_void) -> HResult,
    pub LoadGraphicsPipeline: unsafe extern "system" fn(this: *mut c_void, name: *const u16, desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC, riid: *const Guid, pipeline_state: *mut *mut c_void) -> HResult,
    pub LoadComputePipeline: unsafe extern "system" fn(this: *mut c_void, name: *const u16, desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC, riid: *const Guid, pipeline_state: *mut *mut c_void) -> HResult,
    pub GetSerializedSize: unsafe extern "system" fn(this: *mut c_void) -> usize,
    pub Serialize: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void, data_size_in_bytes: usize) -> HResult,
}

#[repr(C)]
pub struct ID3D12DescriptorHeapVtbl {
    pub base: ID3D12PageableVtbl,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, out: *mut D3D12_DESCRIPTOR_HEAP_DESC) -> *mut D3D12_DESCRIPTOR_HEAP_DESC,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetCPUDescriptorHandleForHeapStart: unsafe extern "system" fn(this: *mut c_void, out: *mut D3D12_CPU_DESCRIPTOR_HANDLE) -> *mut D3D12_CPU_DESCRIPTOR_HANDLE,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetGPUDescriptorHandleForHeapStart: unsafe extern "system" fn(this: *mut c_void, out: *mut D3D12_GPU_DESCRIPTOR_HANDLE) -> *mut D3D12_GPU_DESCRIPTOR_HANDLE,
}

#[repr(C)]
pub struct ID3D12CommandListVtbl {
    pub base: ID3D12DeviceChildVtbl,
    pub GetType: unsafe extern "system" fn(this: *mut c_void) -> D3D12_COMMAND_LIST_TYPE,
}

#[repr(C)]
pub struct ID3D12GraphicsCommandListVtbl {
    pub base: ID3D12CommandListVtbl,
    pub Close: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub Reset: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
    pub ClearState: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub DrawInstanced: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32),
    pub DrawIndexedInstanced: unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32),
    pub Dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32),
    pub CopyBufferRegion: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64),
    pub CopyTextureRegion: unsafe extern "system" fn(*mut c_void, *const D3D12_TEXTURE_COPY_LOCATION, u32, u32, u32, *const D3D12_TEXTURE_COPY_LOCATION, *const D3D12_BOX),
    pub CopyResource: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void),
    pub _pad_18: usize,
    pub ResolveSubresource: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u32, DXGI_FORMAT),
    pub IASetPrimitiveTopology: unsafe extern "system" fn(*mut c_void, D3D_PRIMITIVE_TOPOLOGY),
    pub RSSetViewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT),
    pub RSSetScissorRects: unsafe extern "system" fn(*mut c_void, u32, *const RECT),
    pub OMSetBlendFactor: unsafe extern "system" fn(*mut c_void, *const f32),
    pub OMSetStencilRef: unsafe extern "system" fn(*mut c_void, u32),
    pub SetPipelineState: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub ResourceBarrier: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER),
    pub _pad_27: usize,
    pub SetDescriptorHeaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void),
    pub SetComputeRootSignature: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub SetGraphicsRootSignature: unsafe extern "system" fn(*mut c_void, *mut c_void),
    pub SetComputeRootDescriptorTable: unsafe extern "system" fn(*mut c_void, u32, D3D12_GPU_DESCRIPTOR_HANDLE),
    pub SetGraphicsRootDescriptorTable: unsafe extern "system" fn(*mut c_void, u32, D3D12_GPU_DESCRIPTOR_HANDLE),
    pub _pad_33_34: [usize; 2],
    pub SetComputeRoot32BitConstants: unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void, u32),
    pub SetGraphicsRoot32BitConstants: unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void, u32),
    pub SetComputeRootConstantBufferView: unsafe extern "system" fn(*mut c_void, u32, u64),
    pub SetGraphicsRootConstantBufferView: unsafe extern "system" fn(*mut c_void, u32, u64),
    pub _pad_39_42: [usize; 4],
    pub IASetIndexBuffer: unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW),
    pub IASetVertexBuffers: unsafe extern "system" fn(*mut c_void, u32, u32, *const D3D12_VERTEX_BUFFER_VIEW),
    pub _pad_45: usize,
    pub OMSetRenderTargets: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_CPU_DESCRIPTOR_HANDLE, BOOL, *const D3D12_CPU_DESCRIPTOR_HANDLE),
    pub ClearDepthStencilView: unsafe extern "system" fn(*mut c_void, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CLEAR_FLAGS, f32, u8, u32, *const RECT),
    pub ClearRenderTargetView: unsafe extern "system" fn(*mut c_void, D3D12_CPU_DESCRIPTOR_HANDLE, *const f32, u32, *const RECT),
    pub _pad_49_51: [usize; 3],
    pub BeginQuery: unsafe extern "system" fn(*mut c_void, *mut c_void, D3D12_QUERY_TYPE, u32),
    pub EndQuery: unsafe extern "system" fn(*mut c_void, *mut c_void, D3D12_QUERY_TYPE, u32),
    pub ResolveQueryData: unsafe extern "system" fn(*mut c_void, *mut c_void, D3D12_QUERY_TYPE, u32, u32, *mut c_void, u64),
    pub _pad_55_58: [usize; 4],
    pub ExecuteIndirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64),
}

#[repr(C)]
pub struct ID3D12GraphicsCommandList1Vtbl {
    pub base: ID3D12GraphicsCommandListVtbl,
    pub _pad_60_65: [usize; 6],
}

#[repr(C)]
pub struct ID3D12GraphicsCommandList2Vtbl {
    pub base: ID3D12GraphicsCommandList1Vtbl,
    pub WriteBufferImmediate: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER, *const D3D12_WRITEBUFFERIMMEDIATE_MODE),
}

#[repr(C)]
pub struct ID3D12CommandQueueVtbl {
    pub base: ID3D12PageableVtbl,
    pub _pad_8_9: [usize; 2],
    pub ExecuteCommandLists: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void),
    pub _pad_11_13: [usize; 3],
    pub Signal: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> HResult,
    pub Wait: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> HResult,
    pub GetTimestampFrequency: unsafe extern "system" fn(*mut c_void, *mut u64) -> HResult,
    pub _pad_17: usize,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetDesc: unsafe extern "system" fn(*mut c_void, *mut D3D12_COMMAND_QUEUE_DESC) -> *mut D3D12_COMMAND_QUEUE_DESC,
}

#[repr(C)]
pub struct ID3D12DeviceVtbl {
    pub base: ID3D12ObjectVtbl,
    pub GetNodeCount: unsafe extern "system" fn(*mut c_void) -> u32,
    pub CreateCommandQueue: unsafe extern "system" fn(*mut c_void, *const D3D12_COMMAND_QUEUE_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateCommandAllocator: unsafe extern "system" fn(*mut c_void, D3D12_COMMAND_LIST_TYPE, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateGraphicsPipelineState: unsafe extern "system" fn(*mut c_void, *const D3D12_GRAPHICS_PIPELINE_STATE_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateComputePipelineState: unsafe extern "system" fn(*mut c_void, *const D3D12_COMPUTE_PIPELINE_STATE_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateCommandList: unsafe extern "system" fn(*mut c_void, u32, D3D12_COMMAND_LIST_TYPE, *mut c_void, *mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub CheckFeatureSupport: unsafe extern "system" fn(*mut c_void, D3D12_FEATURE, *mut c_void, u32) -> HResult,
    pub CreateDescriptorHeap: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub GetDescriptorHandleIncrementSize: unsafe extern "system" fn(*mut c_void, D3D12_DESCRIPTOR_HEAP_TYPE) -> u32,
    pub CreateRootSignature: unsafe extern "system" fn(*mut c_void, u32, *const c_void, usize, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateConstantBufferView: unsafe extern "system" fn(*mut c_void, *const D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CreateShaderResourceView: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CreateUnorderedAccessView: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CreateRenderTargetView: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_RENDER_TARGET_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CreateDepthStencilView: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CreateSampler: unsafe extern "system" fn(*mut c_void, *const D3D12_SAMPLER_DESC, D3D12_CPU_DESCRIPTOR_HANDLE),
    pub CopyDescriptors: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_CPU_DESCRIPTOR_HANDLE, *const u32, u32, *const D3D12_CPU_DESCRIPTOR_HANDLE, *const u32, D3D12_DESCRIPTOR_HEAP_TYPE),
    pub CopyDescriptorsSimple: unsafe extern "system" fn(*mut c_void, u32, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_TYPE),
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetResourceAllocationInfo: unsafe extern "system" fn(*mut c_void, *mut D3D12_RESOURCE_ALLOCATION_INFO, u32, u32, *const D3D12_RESOURCE_DESC) -> *mut D3D12_RESOURCE_ALLOCATION_INFO,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetCustomHeapProperties: unsafe extern "system" fn(*mut c_void, *mut D3D12_HEAP_PROPERTIES, u32, D3D12_HEAP_TYPE) -> *mut D3D12_HEAP_PROPERTIES,
    pub CreateCommittedResource: unsafe extern "system" fn(*mut c_void, *const D3D12_HEAP_PROPERTIES, D3D12_HEAP_FLAGS, *const D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, *const D3D12_CLEAR_VALUE, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateHeap: unsafe extern "system" fn(*mut c_void, *const D3D12_HEAP_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub CreatePlacedResource: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *const D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, *const D3D12_CLEAR_VALUE, *const Guid, *mut *mut c_void) -> HResult,
    pub _pad_30: usize,
    pub CreateSharedHandle: unsafe extern "system" fn(*mut c_void, *mut c_void, *const SECURITY_ATTRIBUTES, u32, *const u16, *mut HANDLE) -> HResult,
    pub OpenSharedHandle: unsafe extern "system" fn(*mut c_void, HANDLE, *const Guid, *mut *mut c_void) -> HResult,
    pub OpenSharedHandleByName: unsafe extern "system" fn(*mut c_void, *const u16, u32, *mut HANDLE) -> HResult,
    pub _pad_34_35: [usize; 2],
    pub CreateFence: unsafe extern "system" fn(*mut c_void, u64, D3D12_FENCE_FLAGS, *const Guid, *mut *mut c_void) -> HResult,
    pub GetDeviceRemovedReason: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub _pad_38: usize,
    pub CreateQueryHeap: unsafe extern "system" fn(*mut c_void, *const D3D12_QUERY_HEAP_DESC, *const Guid, *mut *mut c_void) -> HResult,
    pub _pad_40: usize,
    pub CreateCommandSignature: unsafe extern "system" fn(*mut c_void, *const D3D12_COMMAND_SIGNATURE_DESC, *mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub _pad_42: usize,
    /// Rule 2: MSVC x64 C++ UDT-return hidden `RDX` out-pointer (returns `out` in `RAX`).
    pub GetAdapterLuid: unsafe extern "system" fn(*mut c_void, *mut LUID) -> *mut LUID,
}

#[repr(C)]
pub struct ID3D12Device1Vtbl {
    pub base: ID3D12DeviceVtbl,
    pub CreatePipelineLibrary: unsafe extern "system" fn(this: *mut c_void, library_blob: *const c_void, blob_length: usize, riid: *const Guid, pipeline_library: *mut *mut c_void) -> HResult,
    pub _pad_45_46: [usize; 2],
}
#[repr(C)] pub struct ID3D12Device2Vtbl { pub base: ID3D12Device1Vtbl, pub _pad_47: usize }
#[repr(C)] pub struct ID3D12Device3Vtbl { pub base: ID3D12Device2Vtbl, pub _pad_48_50: [usize; 3] }
#[repr(C)] pub struct ID3D12Device4Vtbl { pub base: ID3D12Device3Vtbl, pub _pad_51_56: [usize; 6] }

#[repr(C)]
pub struct ID3D12Device5Vtbl {
    pub base: ID3D12Device4Vtbl,
    pub _pad_57: usize,
    pub RemoveDevice: unsafe extern "system" fn(this: *mut c_void),
    pub _pad_59_64: [usize; 6],
}

#[repr(C)]
pub struct ID3D12DebugVtbl {
    pub base: IUnknownVtbl,
    pub EnableDebugLayer: unsafe extern "system" fn(this: *mut c_void),
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<ID3D12ObjectVtbl>() == 7 * PTR);
    assert!(offset_of!(ID3D12ObjectVtbl, SetPrivateDataInterface) == 5 * PTR);
    assert!(offset_of!(ID3D12ObjectVtbl, SetName) == 6 * PTR);
    assert!(size_of::<ID3D12DeviceChildVtbl>() == 8 * PTR);
    assert!(offset_of!(ID3D12DeviceChildVtbl, GetDevice) == 7 * PTR);
    assert!(size_of::<ID3D12HeapVtbl>() == 9 * PTR);
    assert!(offset_of!(ID3D12HeapVtbl, GetDesc) == 8 * PTR);
    assert!(size_of::<ID3D12ResourceVtbl>() == 15 * PTR);
    assert!(offset_of!(ID3D12ResourceVtbl, Map) == 8 * PTR);
    assert!(offset_of!(ID3D12ResourceVtbl, Unmap) == 9 * PTR);
    assert!(offset_of!(ID3D12ResourceVtbl, GetDesc) == 10 * PTR);
    assert!(offset_of!(ID3D12ResourceVtbl, GetGPUVirtualAddress) == 11 * PTR);
    assert!(size_of::<ID3D12CommandAllocatorVtbl>() == 9 * PTR);
    assert!(offset_of!(ID3D12CommandAllocatorVtbl, Reset) == 8 * PTR);
    assert!(size_of::<ID3D12FenceVtbl>() == 11 * PTR);
    assert!(offset_of!(ID3D12FenceVtbl, GetCompletedValue) == 8 * PTR);
    assert!(offset_of!(ID3D12FenceVtbl, SetEventOnCompletion) == 9 * PTR);
    assert!(offset_of!(ID3D12FenceVtbl, Signal) == 10 * PTR);
    assert!(size_of::<ID3D12PipelineStateVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D12PipelineLibraryVtbl>() == 13 * PTR);
    assert!(offset_of!(ID3D12PipelineLibraryVtbl, StorePipeline) == 8 * PTR);
    assert!(offset_of!(ID3D12PipelineLibraryVtbl, LoadGraphicsPipeline) == 9 * PTR);
    assert!(offset_of!(ID3D12PipelineLibraryVtbl, LoadComputePipeline) == 10 * PTR);
    assert!(offset_of!(ID3D12PipelineLibraryVtbl, GetSerializedSize) == 11 * PTR);
    assert!(offset_of!(ID3D12PipelineLibraryVtbl, Serialize) == 12 * PTR);
    assert!(size_of::<ID3D12DescriptorHeapVtbl>() == 11 * PTR);
    assert!(offset_of!(ID3D12DescriptorHeapVtbl, GetDesc) == 8 * PTR);
    assert!(offset_of!(ID3D12DescriptorHeapVtbl, GetCPUDescriptorHandleForHeapStart) == 9 * PTR);
    assert!(offset_of!(ID3D12DescriptorHeapVtbl, GetGPUDescriptorHandleForHeapStart) == 10 * PTR);
    assert!(size_of::<ID3D12CommandListVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D12GraphicsCommandListVtbl>() == 60 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, Close) == 9 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, Reset) == 10 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, DrawInstanced) == 12 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, DrawIndexedInstanced) == 13 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, Dispatch) == 14 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, CopyBufferRegion) == 15 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, CopyTextureRegion) == 16 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ResolveSubresource) == 19 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, IASetPrimitiveTopology) == 20 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, RSSetViewports) == 21 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, RSSetScissorRects) == 22 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, OMSetBlendFactor) == 23 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, OMSetStencilRef) == 24 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetPipelineState) == 25 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ResourceBarrier) == 26 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetDescriptorHeaps) == 28 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetComputeRootSignature) == 29 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRootSignature) == 30 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetComputeRootDescriptorTable) == 31 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRootDescriptorTable) == 32 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetComputeRoot32BitConstants) == 35 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRoot32BitConstants) == 36 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetComputeRootConstantBufferView) == 37 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRootConstantBufferView) == 38 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, IASetIndexBuffer) == 43 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, IASetVertexBuffers) == 44 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, OMSetRenderTargets) == 46 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ClearDepthStencilView) == 47 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ClearRenderTargetView) == 48 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, EndQuery) == 53 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ResolveQueryData) == 54 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandListVtbl, ExecuteIndirect) == 59 * PTR);
    assert!(size_of::<ID3D12GraphicsCommandList1Vtbl>() == 66 * PTR);
    assert!(size_of::<ID3D12GraphicsCommandList2Vtbl>() == 67 * PTR);
    assert!(offset_of!(ID3D12GraphicsCommandList2Vtbl, WriteBufferImmediate) == 66 * PTR);
    assert!(size_of::<ID3D12CommandQueueVtbl>() == 19 * PTR);
    assert!(offset_of!(ID3D12CommandQueueVtbl, ExecuteCommandLists) == 10 * PTR);
    assert!(offset_of!(ID3D12CommandQueueVtbl, Signal) == 14 * PTR);
    assert!(offset_of!(ID3D12CommandQueueVtbl, Wait) == 15 * PTR);
    assert!(offset_of!(ID3D12CommandQueueVtbl, GetTimestampFrequency) == 16 * PTR);
    assert!(offset_of!(ID3D12CommandQueueVtbl, GetDesc) == 18 * PTR);
    assert!(size_of::<ID3D12DeviceVtbl>() == 44 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateCommandQueue) == 8 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateCommandAllocator) == 9 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateGraphicsPipelineState) == 10 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateComputePipelineState) == 11 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateCommandList) == 12 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CheckFeatureSupport) == 13 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateDescriptorHeap) == 14 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, GetDescriptorHandleIncrementSize) == 15 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateRootSignature) == 16 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateConstantBufferView) == 17 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateShaderResourceView) == 18 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateUnorderedAccessView) == 19 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateRenderTargetView) == 20 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateDepthStencilView) == 21 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateSampler) == 22 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CopyDescriptors) == 23 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, GetResourceAllocationInfo) == 25 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, GetCustomHeapProperties) == 26 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateCommittedResource) == 27 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateHeap) == 28 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreatePlacedResource) == 29 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateSharedHandle) == 31 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, OpenSharedHandle) == 32 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, OpenSharedHandleByName) == 33 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateFence) == 36 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, GetDeviceRemovedReason) == 37 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateQueryHeap) == 39 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, CreateCommandSignature) == 41 * PTR);
    assert!(offset_of!(ID3D12DeviceVtbl, GetAdapterLuid) == 43 * PTR);
    assert!(size_of::<ID3D12Device1Vtbl>() == 47 * PTR);
    assert!(offset_of!(ID3D12Device1Vtbl, CreatePipelineLibrary) == 44 * PTR);
    assert!(size_of::<ID3D12Device2Vtbl>() == 48 * PTR);
    assert!(size_of::<ID3D12Device3Vtbl>() == 51 * PTR);
    assert!(size_of::<ID3D12Device4Vtbl>() == 57 * PTR);
    assert!(size_of::<ID3D12Device5Vtbl>() == 65 * PTR);
    assert!(offset_of!(ID3D12Device5Vtbl, RemoveDevice) == 58 * PTR);
    assert!(size_of::<ID3D12DebugVtbl>() == 4 * PTR);
    assert!(offset_of!(ID3D12DebugVtbl, EnableDebugLayer) == 3 * PTR);
};
