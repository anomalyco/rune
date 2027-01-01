//! Direct3D 12 COM wrappers (25 interfaces), ergonomic methods, and System32 device helper.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

mod cmd_list;
mod consts;
mod pso_types;
mod root_types;
mod types;
mod view_types;
mod vtbl;

pub use consts::*;
pub use pso_types::*;
pub use root_types::*;
pub use types::*;
pub use view_types::*;
pub use vtbl::*;

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::sync::Mutex;

use rune_win32::Win32::Foundation::{HANDLE, LUID};
use rune_win32::Win32::Security::SECURITY_ATTRIBUTES;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;

use crate::win_com::{
    ComArg, ComPtr, ComResult, D3D_FEATURE_LEVEL, DxWrapper, Guid, HResult, IUnknown,
    load_system_dll,
};

pub const D3D12_ERROR_ADAPTER_NOT_FOUND: HResult = HResult(0x887E_0001_u32 as i32);
pub const D3D12_ERROR_DRIVER_VERSION_MISMATCH: HResult = HResult(0x887E_0002_u32 as i32);

dx_interface!(pub struct ID3D12Object : FreeThreaded, vtbl = ID3D12ObjectVtbl, iid = 0xc4fec28f_7966_4e95_9f94_f431cb56c3b8);
dx_interface!(pub struct ID3D12DeviceChild : FreeThreaded, vtbl = ID3D12DeviceChildVtbl, iid = 0x905db94b_a00c_4140_9df5_2b64ca9ea357);
dx_interface!(pub struct ID3D12Pageable : FreeThreaded, vtbl = ID3D12PageableVtbl, iid = 0x63ee58fb_1268_4835_86da_f008ce62f0d6);
dx_interface!(pub struct ID3D12RootSignature : FreeThreaded, vtbl = ID3D12RootSignatureVtbl, iid = 0xc54a6b66_72df_4ee8_8be5_a946a1429214);
dx_interface!(pub struct ID3D12Heap : FreeThreaded, vtbl = ID3D12HeapVtbl, iid = 0x6b3b2502_6e51_45b3_90ee_9884265e8df3);
dx_interface!(pub struct ID3D12Resource : FreeThreaded, vtbl = ID3D12ResourceVtbl, iid = 0x696442be_a72e_4059_bc79_5b5c98040fad);
dx_interface!(pub struct ID3D12CommandAllocator, vtbl = ID3D12CommandAllocatorVtbl, iid = 0x6102dee4_af59_4b09_b999_b44d73f09b24);
dx_interface!(pub struct ID3D12Fence : FreeThreaded, vtbl = ID3D12FenceVtbl, iid = 0x0a753dcf_c4d8_4b91_adf6_be5a60d95a76);
dx_interface!(pub struct ID3D12PipelineState : FreeThreaded, vtbl = ID3D12PipelineStateVtbl, iid = 0x765a30f3_f624_4c6f_a828_ace948622445);
dx_interface!(pub struct ID3D12PipelineLibrary : FreeThreaded, vtbl = ID3D12PipelineLibraryVtbl, iid = 0xc64226a8_9201_46af_b4cc_53fb9ff7414f);
dx_interface!(pub struct ID3D12DescriptorHeap : FreeThreaded, vtbl = ID3D12DescriptorHeapVtbl, iid = 0x8efb471d_616c_4f49_90f7_127bb763fa51);
dx_interface!(pub struct ID3D12QueryHeap : FreeThreaded, vtbl = ID3D12QueryHeapVtbl, iid = 0x0d9658ae_ed45_469e_a61d_970ec583cab4);
dx_interface!(pub struct ID3D12CommandSignature : FreeThreaded, vtbl = ID3D12CommandSignatureVtbl, iid = 0xc36a797c_ec80_4f0a_8985_a7b2475082d1);
dx_interface!(pub struct ID3D12CommandList, vtbl = ID3D12CommandListVtbl, iid = 0x7116d91c_e7e4_47ce_b8c6_ec8168f437e5);
dx_interface!(pub struct ID3D12GraphicsCommandList, vtbl = ID3D12GraphicsCommandListVtbl, iid = 0x5b160d0f_ac1b_4185_8ba8_b3ae42a5a455);
dx_interface!(pub struct ID3D12GraphicsCommandList1, vtbl = ID3D12GraphicsCommandList1Vtbl, iid = 0x553103fb_1fe7_4557_bb38_946d7d0e7ca7);
dx_interface!(pub struct ID3D12GraphicsCommandList2, vtbl = ID3D12GraphicsCommandList2Vtbl, iid = 0x38c3e585_ff17_412c_9150_4fc6f9d72a28);
dx_interface!(pub struct ID3D12CommandQueue : FreeThreaded, vtbl = ID3D12CommandQueueVtbl, iid = 0x0ec870a6_5d7e_4c22_8cfc_5baae07616ed);
dx_interface!(pub struct ID3D12Device : FreeThreaded, vtbl = ID3D12DeviceVtbl, iid = 0x189819f1_1db6_4b57_be54_1821339b85f7);
dx_interface!(pub struct ID3D12Device1 : FreeThreaded, vtbl = ID3D12Device1Vtbl, iid = 0x77acce80_638e_4e65_8895_c1f23386863e);
dx_interface!(pub struct ID3D12Device2 : FreeThreaded, vtbl = ID3D12Device2Vtbl, iid = 0x30baa41e_b15b_475c_a0bb_1af5c5b64328);
dx_interface!(pub struct ID3D12Device3 : FreeThreaded, vtbl = ID3D12Device3Vtbl, iid = 0x81dadc15_2bad_4392_93c5_101345c4aa98);
dx_interface!(pub struct ID3D12Device4 : FreeThreaded, vtbl = ID3D12Device4Vtbl, iid = 0xe865df17_a9ee_46f9_a463_3098315aa2e5);
dx_interface!(pub struct ID3D12Device5 : FreeThreaded, vtbl = ID3D12Device5Vtbl, iid = 0x8b4f173b_2fea_4b80_8f58_4307191ab95d);
dx_interface!(pub struct ID3D12Debug : FreeThreaded, vtbl = ID3D12DebugVtbl, iid = 0x344488b7_6846_474b_b989_f027448245e0);

const _: () = {
    assert!(size_of::<Option<ID3D12CommandList>>() == size_of::<*mut c_void>());
    assert!(size_of::<Option<ID3D12Resource>>() == size_of::<*mut c_void>());
    assert!(size_of::<Option<ID3D12RootSignature>>() == size_of::<*mut c_void>());
};

impl ID3D12Object {
    pub unsafe fn SetPrivateDataInterface(&self, guid: &Guid, data: Option<&ComPtr<IUnknown>>) -> ComResult<()> {
        unsafe { (self.vtbl().SetPrivateDataInterface)(self.as_raw(), guid, data.map_or(ptr::null_mut(), ComPtr::as_raw)) }.ok()
    }
    pub unsafe fn SetName(&self, name: *const u16) -> ComResult<()> {
        unsafe { (self.vtbl().SetName)(self.as_raw(), name) }.ok()
    }
}

impl ID3D12PipelineLibrary {
    pub unsafe fn StorePipeline(&self, name: *const u16, pipeline: &ID3D12PipelineState) -> ComResult<()> {
        unsafe { (self.vtbl().StorePipeline)(self.as_raw(), name, pipeline.as_raw()) }.ok()
    }
    pub unsafe fn LoadGraphicsPipeline<T: DxWrapper>(&self, name: *const u16, desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().LoadGraphicsPipeline)(self.as_raw(), name, desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn LoadComputePipeline<T: DxWrapper>(&self, name: *const u16, desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().LoadComputePipeline)(self.as_raw(), name, desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn GetSerializedSize(&self) -> usize {
        unsafe { (self.vtbl().GetSerializedSize)(self.as_raw()) }
    }
    pub unsafe fn Serialize(&self, data: &mut [u8]) -> ComResult<()> {
        let ptr = if data.is_empty() { ptr::null_mut() } else { data.as_mut_ptr().cast() };
        unsafe { (self.vtbl().Serialize)(self.as_raw(), ptr, data.len()) }.ok()
    }
}

impl ID3D12Resource {
    pub unsafe fn GetDevice<T: DxWrapper>(&self, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().base.base.GetDevice)(self.as_raw(), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn Map(&self, sub: u32, read_range: Option<*const D3D12_RANGE>, data: Option<*mut *mut c_void>) -> ComResult<()> {
        unsafe { (self.vtbl().Map)(self.as_raw(), sub, read_range.unwrap_or(ptr::null()), data.unwrap_or(ptr::null_mut())) }.ok()
    }
    pub unsafe fn Unmap(&self, sub: u32, written_range: Option<*const D3D12_RANGE>) {
        unsafe { (self.vtbl().Unmap)(self.as_raw(), sub, written_range.unwrap_or(ptr::null())) };
    }
    pub unsafe fn GetDesc(&self) -> D3D12_RESOURCE_DESC {
        let mut out = D3D12_RESOURCE_DESC::default();
        let _ = unsafe { (self.vtbl().GetDesc)(self.as_raw(), &mut out) };
        out
    }
    pub unsafe fn GetGPUVirtualAddress(&self) -> u64 {
        unsafe { (self.vtbl().GetGPUVirtualAddress)(self.as_raw()) }
    }
}

impl ID3D12CommandAllocator {
    pub unsafe fn Reset(&self) -> ComResult<()> { unsafe { (self.vtbl().Reset)(self.as_raw()) }.ok() }
}

impl ID3D12Fence {
    pub unsafe fn GetDevice<T: DxWrapper>(&self, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().base.base.GetDevice)(self.as_raw(), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn GetCompletedValue(&self) -> u64 { unsafe { (self.vtbl().GetCompletedValue)(self.as_raw()) } }
    pub unsafe fn SetEventOnCompletion(&self, value: u64, event: HANDLE) -> ComResult<()> {
        unsafe { (self.vtbl().SetEventOnCompletion)(self.as_raw(), value, event) }.ok()
    }
    pub unsafe fn Signal(&self, value: u64) -> ComResult<()> {
        unsafe { (self.vtbl().Signal)(self.as_raw(), value) }.ok()
    }
}

impl ID3D12DescriptorHeap {
    pub unsafe fn GetCPUDescriptorHandleForHeapStart(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut out = D3D12_CPU_DESCRIPTOR_HANDLE::default();
        let _ = unsafe { (self.vtbl().GetCPUDescriptorHandleForHeapStart)(self.as_raw(), &mut out) };
        out
    }
    pub unsafe fn GetGPUDescriptorHandleForHeapStart(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut out = D3D12_GPU_DESCRIPTOR_HANDLE::default();
        let _ = unsafe { (self.vtbl().GetGPUDescriptorHandleForHeapStart)(self.as_raw(), &mut out) };
        out
    }
}

impl ID3D12CommandQueue {
    pub unsafe fn ExecuteCommandLists(&self, lists: &[Option<ID3D12CommandList>]) {
        unsafe { (self.vtbl().ExecuteCommandLists)(self.as_raw(), lists.len() as u32, lists.as_ptr().cast()) };
    }
    pub unsafe fn Signal(&self, fence: &ID3D12Fence, value: u64) -> ComResult<()> {
        unsafe { (self.vtbl().Signal)(self.as_raw(), fence.as_raw(), value) }.ok()
    }
    pub unsafe fn Wait(&self, fence: &ID3D12Fence, value: u64) -> ComResult<()> {
        unsafe { (self.vtbl().Wait)(self.as_raw(), fence.as_raw(), value) }.ok()
    }
    pub unsafe fn GetTimestampFrequency(&self) -> ComResult<u64> {
        let mut freq = 0u64;
        unsafe { (self.vtbl().GetTimestampFrequency)(self.as_raw(), &mut freq) }.ok()?;
        Ok(freq)
    }
    pub unsafe fn GetDevice<T: DxWrapper>(&self, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().base.base.GetDevice)(self.as_raw(), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn GetDesc(&self) -> D3D12_COMMAND_QUEUE_DESC {
        let mut out = D3D12_COMMAND_QUEUE_DESC::default();
        let _ = unsafe { (self.vtbl().GetDesc)(self.as_raw(), &mut out) };
        out
    }
}

impl ID3D12Device {
    pub unsafe fn CreateCommandQueue<T: DxWrapper>(&self, desc: *const D3D12_COMMAND_QUEUE_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateCommandQueue)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CreateCommandAllocator<T: DxWrapper>(&self, ty: D3D12_COMMAND_LIST_TYPE) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateCommandAllocator)(self.as_raw(), ty, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CreateGraphicsPipelineState<T: DxWrapper>(&self, desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateGraphicsPipelineState)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CreateComputePipelineState<T: DxWrapper>(&self, desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateComputePipelineState)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CreateCommandList<T: DxWrapper>(&self, mask: u32, ty: D3D12_COMMAND_LIST_TYPE, alloc: &ID3D12CommandAllocator, pso: Option<&ID3D12PipelineState>) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateCommandList)(self.as_raw(), mask, ty, alloc.as_raw(), pso.as_com_ptr(), &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CheckFeatureSupport(&self, feature: D3D12_FEATURE, data: *mut c_void, size: u32) -> ComResult<()> {
        unsafe { (self.vtbl().CheckFeatureSupport)(self.as_raw(), feature, data, size) }.ok()
    }
    pub unsafe fn CreateDescriptorHeap<T: DxWrapper>(&self, desc: *const D3D12_DESCRIPTOR_HEAP_DESC) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateDescriptorHeap)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn GetDescriptorHandleIncrementSize(&self, ty: D3D12_DESCRIPTOR_HEAP_TYPE) -> u32 {
        unsafe { (self.vtbl().GetDescriptorHandleIncrementSize)(self.as_raw(), ty) }
    }
    pub unsafe fn CreateRootSignature<T: DxWrapper>(&self, mask: u32, blob: &[u8]) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateRootSignature)(self.as_raw(), mask, blob.as_ptr().cast(), blob.len(), &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn CreateConstantBufferView(&self, desc: Option<*const D3D12_CONSTANT_BUFFER_VIEW_DESC>, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateConstantBufferView)(self.as_raw(), desc.unwrap_or(ptr::null()), dest) };
    }
    pub unsafe fn CreateShaderResourceView(&self, res: &ID3D12Resource, desc: Option<*const D3D12_SHADER_RESOURCE_VIEW_DESC>, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateShaderResourceView)(self.as_raw(), res.as_raw(), desc.unwrap_or(ptr::null()), dest) };
    }
    pub unsafe fn CreateUnorderedAccessView(&self, res: &ID3D12Resource, counter: Option<&ID3D12Resource>, desc: Option<*const D3D12_UNORDERED_ACCESS_VIEW_DESC>, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateUnorderedAccessView)(self.as_raw(), res.as_raw(), counter.as_com_ptr(), desc.unwrap_or(ptr::null()), dest) };
    }
    pub unsafe fn CreateRenderTargetView(&self, res: &ID3D12Resource, desc: Option<*const D3D12_RENDER_TARGET_VIEW_DESC>, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateRenderTargetView)(self.as_raw(), res.as_raw(), desc.unwrap_or(ptr::null()), dest) };
    }
    pub unsafe fn CreateDepthStencilView(&self, res: &ID3D12Resource, desc: Option<*const D3D12_DEPTH_STENCIL_VIEW_DESC>, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateDepthStencilView)(self.as_raw(), res.as_raw(), desc.unwrap_or(ptr::null()), dest) };
    }
    pub unsafe fn CreateSampler(&self, desc: *const D3D12_SAMPLER_DESC, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        unsafe { (self.vtbl().CreateSampler)(self.as_raw(), desc, dest) };
    }
    pub unsafe fn CopyDescriptors(
        &self,
        num_dst: u32,
        dst_starts: *const D3D12_CPU_DESCRIPTOR_HANDLE,
        dst_sizes: Option<*const u32>,
        num_src: u32,
        src_starts: *const D3D12_CPU_DESCRIPTOR_HANDLE,
        src_sizes: Option<*const u32>,
        ty: D3D12_DESCRIPTOR_HEAP_TYPE,
    ) {
        unsafe { (self.vtbl().CopyDescriptors)(self.as_raw(), num_dst, dst_starts, dst_sizes.unwrap_or(ptr::null()), num_src, src_starts, src_sizes.unwrap_or(ptr::null()), ty) };
    }
    pub unsafe fn GetResourceAllocationInfo(&self, mask: u32, descs: &[D3D12_RESOURCE_DESC]) -> D3D12_RESOURCE_ALLOCATION_INFO {
        let mut out = D3D12_RESOURCE_ALLOCATION_INFO::default();
        let _ = unsafe { (self.vtbl().GetResourceAllocationInfo)(self.as_raw(), &mut out, mask, descs.len() as u32, descs.as_ptr()) };
        out
    }
    pub unsafe fn CreateCommittedResource<T: DxWrapper>(
        &self,
        heap: *const D3D12_HEAP_PROPERTIES,
        flags: D3D12_HEAP_FLAGS,
        desc: *const D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
        clear: Option<*const D3D12_CLEAR_VALUE>,
        out: &mut Option<T>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateCommittedResource)(self.as_raw(), heap, flags, desc, state, clear.unwrap_or(ptr::null()), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn CreateHeap<T: DxWrapper>(&self, desc: *const D3D12_HEAP_DESC, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateHeap)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn CreatePlacedResource<T: DxWrapper>(
        &self,
        heap: &ID3D12Heap,
        offset: u64,
        desc: *const D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
        clear: Option<*const D3D12_CLEAR_VALUE>,
        out: &mut Option<T>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreatePlacedResource)(self.as_raw(), heap.as_raw(), offset, desc, state, clear.unwrap_or(ptr::null()), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn CreateSharedHandle(
        &self,
        object: &impl DxWrapper,
        attributes: Option<*const SECURITY_ATTRIBUTES>,
        access: u32,
        name: Option<*const u16>,
    ) -> ComResult<HANDLE> {
        let mut handle = ptr::null_mut();
        unsafe { (self.vtbl().CreateSharedHandle)(self.as_raw(), object.as_raw(), attributes.unwrap_or(ptr::null()), access, name.unwrap_or(ptr::null()), &mut handle) }.ok()?;
        Ok(handle)
    }
    pub unsafe fn OpenSharedHandle<T: DxWrapper>(&self, handle: HANDLE, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().OpenSharedHandle)(self.as_raw(), handle, &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn OpenSharedHandleByName(&self, name: *const u16, access: u32) -> ComResult<HANDLE> {
        let mut handle = ptr::null_mut();
        unsafe { (self.vtbl().OpenSharedHandleByName)(self.as_raw(), name, access, &mut handle) }.ok()?;
        Ok(handle)
    }
    pub unsafe fn CreateFence<T: DxWrapper>(&self, initial: u64, flags: D3D12_FENCE_FLAGS) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateFence)(self.as_raw(), initial, flags, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn GetDeviceRemovedReason(&self) -> ComResult<()> {
        unsafe { (self.vtbl().GetDeviceRemovedReason)(self.as_raw()) }.ok()
    }
    pub unsafe fn CreateQueryHeap<T: DxWrapper>(&self, desc: *const D3D12_QUERY_HEAP_DESC, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateQueryHeap)(self.as_raw(), desc, &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn CreateCommandSignature<T: DxWrapper>(&self, desc: *const D3D12_COMMAND_SIGNATURE_DESC, root_sig: Option<&ID3D12RootSignature>, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateCommandSignature)(self.as_raw(), desc, root_sig.as_com_ptr(), &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn GetAdapterLuid(&self) -> LUID {
        let mut luid = LUID { LowPart: 0, HighPart: 0 };
        let _ = unsafe { (self.vtbl().GetAdapterLuid)(self.as_raw(), &mut luid) };
        luid
    }
}

impl ID3D12Device1 {
    pub unsafe fn CreatePipelineLibrary<T: DxWrapper>(&self, blob: &[u8]) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        // Pass NULL rather than Rust's dangling non-null empty-slice pointer per D3D12 contract.
        let data = if blob.is_empty() { ptr::null() } else { blob.as_ptr().cast() };
        unsafe { (self.vtbl().CreatePipelineLibrary)(self.as_raw(), data, blob.len(), &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
}

impl ID3D12Device5 {
    pub unsafe fn RemoveDevice(&self) { unsafe { (self.vtbl().RemoveDevice)(self.as_raw()) }; }
}

impl ID3D12Debug {
    pub unsafe fn EnableDebugLayer(&self) { unsafe { (self.vtbl().EnableDebugLayer)(self.as_raw()) }; }
}

/// Process-wide lifecycle state for `ID3D12Debug::EnableDebugLayer`.
///
/// Enabling the D3D12 debug layer after a device exists resets active devices with
/// `DXGI_ERROR_DEVICE_REMOVED`, so it may run at most once before the first device is created.
/// Shared across `D3D12CreateDevice` and `dx12::device::D3d12Lib`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DebugLayerState {
    #[default]
    Unattempted,
    Attempted,
    DeviceCreated,
}

static DEBUG_LAYER_STATE: Mutex<DebugLayerState> = Mutex::new(DebugLayerState::Unattempted);

/// Claims the single process-wide chance to invoke `ID3D12Debug::EnableDebugLayer`.
#[doc(hidden)]
pub fn claim_debug_layer_enable(state: &mut DebugLayerState) -> bool {
    if *state == DebugLayerState::Unattempted {
        *state = DebugLayerState::Attempted;
        true
    } else {
        false
    }
}

#[doc(hidden)]
pub fn try_enable_debug_layer_once_in(
    lock: &Mutex<DebugLayerState>,
    enable: impl FnOnce(),
) -> bool {
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    if !claim_debug_layer_enable(&mut state) {
        return false;
    }
    enable();
    true
}

/// Runs `enable` at most once per process while holding the shared `DebugLayerState` lock,
/// strictly before any D3D12 device has been created.
#[doc(hidden)]
pub fn try_enable_debug_layer_once(enable: impl FnOnce()) {
    let _ = try_enable_debug_layer_once_in(&DEBUG_LAYER_STATE, enable);
}

#[doc(hidden)]
pub fn with_device_creation_guard_in<T>(
    lock: &Mutex<DebugLayerState>,
    create: impl FnOnce() -> T,
    created: impl FnOnce(&T) -> bool,
) -> T {
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    let result = create();
    if created(&result) {
        *state = DebugLayerState::DeviceCreated;
    }
    result
}

/// Serializes a `D3D12CreateDevice` call against `try_enable_debug_layer_once` and records
/// `DebugLayerState::DeviceCreated` only when `created` reports a real device was returned.
#[doc(hidden)]
pub fn with_device_creation_guard<T>(
    create: impl FnOnce() -> T,
    created: impl FnOnce(&T) -> bool,
) -> T {
    with_device_creation_guard_in(&DEBUG_LAYER_STATE, create, created)
}

/// Calls System32 `d3d12.dll!D3D12CreateDevice` without adding a static DLL import.
///
/// Serializes against `D3d12Lib::enable_debug_layer` via the process-wide debug-layer lifecycle
/// lock and marks a device created only when the call succeeds with a non-null device pointer.
pub unsafe fn D3D12CreateDevice<T: DxWrapper>(
    adapter: Option<&impl DxWrapper>,
    min_level: D3D_FEATURE_LEVEL,
    out: &mut Option<T>,
) -> ComResult<()> {
    type FnTy = unsafe extern "system" fn(*mut c_void, D3D_FEATURE_LEVEL, *const Guid, *mut *mut c_void) -> HResult;
    let d3d12 = load_system_dll("d3d12.dll").ok_or(HResult::E_FAIL)?;
    let sym = unsafe { GetProcAddress(d3d12, c"D3D12CreateDevice".as_ptr().cast()) }.ok_or(HResult::E_FAIL)?;
    let func: FnTy = unsafe { core::mem::transmute_copy(&sym) };
    let (hr, raw) = with_device_creation_guard(
        || {
            let mut raw = ptr::null_mut();
            // SAFETY: caller upholds `adapter` validity; `D3D12CreateDevice` writes an owned `T` or null.
            let hr = unsafe {
                func(adapter.map_or(ptr::null_mut(), DxWrapper::as_raw), min_level, &T::IID, &mut raw)
            };
            (hr, raw)
        },
        |&(hr, raw)| hr.is_ok() && !raw.is_null(),
    );
    hr.ok()?;
    // SAFETY: `D3D12CreateDevice` succeeded, so `raw` is either null or an owned `T`.
    *out = unsafe { T::from_raw_opt(raw) };
    Ok(())
}
