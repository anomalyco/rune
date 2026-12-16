//! DXGI COM vtables (24 interfaces) with compile-time `size_of` / `offset_of!` locks.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use windows_sys::Win32::Foundation::{HANDLE, HWND, LUID};
use windows_sys::core::BOOL;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

use super::formats::DXGI_FORMAT;
use super::types::{
    DXGI_ADAPTER_DESC1, DXGI_COLOR_SPACE_TYPE, DXGI_FEATURE, DXGI_FRAME_STATISTICS,
    DXGI_FRAME_STATISTICS_MEDIA, DXGI_GPU_PREFERENCE, DXGI_MWA_FLAGS, DXGI_OUTPUT_DESC,
    DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SWAP_CHAIN_DESC1,
};
use crate::win_com::{Guid, HResult, IUnknownVtbl};

#[repr(C)]
pub struct IDXGIObjectVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_5: [usize; 3],
    pub GetParent: unsafe extern "system" fn(this: *mut c_void, riid: *const Guid, parent: *mut *mut c_void) -> HResult,
}

#[repr(C)]
pub struct IDXGIDeviceSubObjectVtbl {
    pub base: IDXGIObjectVtbl,
    pub GetDevice: unsafe extern "system" fn(this: *mut c_void, riid: *const Guid, device: *mut *mut c_void) -> HResult,
}

#[repr(C)]
pub struct IDXGIResourceVtbl { pub base: IDXGIDeviceSubObjectVtbl, pub _pad_8_11: [usize; 4] }

#[repr(C)]
pub struct IDXGIResource1Vtbl {
    pub base: IDXGIResourceVtbl,
    pub _pad_12: usize,
    pub CreateSharedHandle: unsafe extern "system" fn(
        this: *mut c_void,
        attributes: *const SECURITY_ATTRIBUTES,
        access: u32,
        name: *const u16,
        handle: *mut HANDLE,
    ) -> HResult,
}

#[repr(C)]
pub struct IDXGIDeviceVtbl {
    pub base: IDXGIObjectVtbl,
    pub GetAdapter: unsafe extern "system" fn(this: *mut c_void, adapter: *mut *mut c_void) -> HResult,
    pub _pad_8_11: [usize; 4],
}

#[repr(C)]
pub struct IDXGIDevice1Vtbl { pub base: IDXGIDeviceVtbl, pub _pad_12_13: [usize; 2] }
#[repr(C)]
pub struct IDXGIDevice2Vtbl { pub base: IDXGIDevice1Vtbl, pub _pad_14_16: [usize; 3] }

#[repr(C)]
pub struct IDXGIDevice3Vtbl {
    pub base: IDXGIDevice2Vtbl,
    pub Trim: unsafe extern "system" fn(this: *mut c_void),
}

#[repr(C)]
pub struct IDXGIAdapterVtbl {
    pub base: IDXGIObjectVtbl,
    pub EnumOutputs: unsafe extern "system" fn(this: *mut c_void, output: u32, out: *mut *mut c_void) -> HResult,
    pub _pad_8: usize,
    pub CheckInterfaceSupport: unsafe extern "system" fn(this: *mut c_void, name: *const Guid, umd_version: *mut i64) -> HResult,
}

#[repr(C)]
pub struct IDXGIAdapter1Vtbl {
    pub base: IDXGIAdapterVtbl,
    pub GetDesc1: unsafe extern "system" fn(this: *mut c_void, desc: *mut DXGI_ADAPTER_DESC1) -> HResult,
}

#[repr(C)]
pub struct IDXGIOutputVtbl {
    pub base: IDXGIObjectVtbl,
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, desc: *mut DXGI_OUTPUT_DESC) -> HResult,
    pub _pad_8_9: [usize; 2],
    pub WaitForVBlank: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_11_18: [usize; 8],
}

#[repr(C)]
pub struct IDXGIFactoryVtbl {
    pub base: IDXGIObjectVtbl,
    pub _pad_7: usize,
    pub MakeWindowAssociation: unsafe extern "system" fn(this: *mut c_void, hwnd: HWND, flags: DXGI_MWA_FLAGS) -> HResult,
    pub _pad_9_11: [usize; 3],
}

#[repr(C)]
pub struct IDXGIFactory1Vtbl {
    pub base: IDXGIFactoryVtbl,
    pub EnumAdapters1: unsafe extern "system" fn(this: *mut c_void, index: u32, adapter: *mut *mut c_void) -> HResult,
    pub IsCurrent: unsafe extern "system" fn(this: *mut c_void) -> BOOL,
}

#[repr(C)]
pub struct IDXGIFactory2Vtbl {
    pub base: IDXGIFactory1Vtbl,
    pub _pad_14: usize,
    pub CreateSwapChainForHwnd: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        hwnd: HWND,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        fullscreen_desc: *const c_void,
        restrict_output: *mut c_void,
        swap_chain: *mut *mut c_void,
    ) -> HResult,
    pub _pad_16_23: [usize; 8],
    pub CreateSwapChainForComposition: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        restrict_output: *mut c_void,
        swap_chain: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub struct IDXGIFactory3Vtbl { pub base: IDXGIFactory2Vtbl, pub _pad_25: usize }

#[repr(C)]
pub struct IDXGIFactory4Vtbl {
    pub base: IDXGIFactory3Vtbl,
    pub EnumAdapterByLuid: unsafe extern "system" fn(this: *mut c_void, luid: LUID, riid: *const Guid, adapter: *mut *mut c_void) -> HResult,
    pub EnumWarpAdapter: unsafe extern "system" fn(this: *mut c_void, riid: *const Guid, adapter: *mut *mut c_void) -> HResult,
}

#[repr(C)]
pub struct IDXGIFactory5Vtbl {
    pub base: IDXGIFactory4Vtbl,
    pub CheckFeatureSupport: unsafe extern "system" fn(this: *mut c_void, feature: DXGI_FEATURE, data: *mut c_void, data_size: u32) -> HResult,
}

#[repr(C)]
pub struct IDXGIFactory6Vtbl {
    pub base: IDXGIFactory5Vtbl,
    pub EnumAdapterByGpuPreference: unsafe extern "system" fn(
        this: *mut c_void,
        adapter: u32,
        gpu_preference: DXGI_GPU_PREFERENCE,
        riid: *const Guid,
        out_adapter: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub struct IDXGISwapChainVtbl {
    pub base: IDXGIDeviceSubObjectVtbl,
    pub Present: unsafe extern "system" fn(this: *mut c_void, sync_interval: u32, flags: DXGI_PRESENT) -> HResult,
    pub GetBuffer: unsafe extern "system" fn(this: *mut c_void, buffer: u32, riid: *const Guid, surface: *mut *mut c_void) -> HResult,
    pub _pad_10_12: [usize; 3],
    pub ResizeBuffers: unsafe extern "system" fn(this: *mut c_void, count: u32, w: u32, h: u32, format: DXGI_FORMAT, flags: u32) -> HResult,
    pub _pad_14_15: [usize; 2],
    pub GetFrameStatistics: unsafe extern "system" fn(this: *mut c_void, stats: *mut DXGI_FRAME_STATISTICS) -> HResult,
    pub GetLastPresentCount: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HResult,
}

#[repr(C)]
pub struct IDXGISwapChain1Vtbl {
    pub base: IDXGISwapChainVtbl,
    pub _pad_18_21: [usize; 4],
    pub Present1: unsafe extern "system" fn(this: *mut c_void, sync_interval: u32, flags: DXGI_PRESENT, params: *const DXGI_PRESENT_PARAMETERS) -> HResult,
    pub _pad_23_28: [usize; 6],
}

#[repr(C)]
pub struct IDXGISwapChain2Vtbl {
    pub base: IDXGISwapChain1Vtbl,
    pub _pad_29_30: [usize; 2],
    pub SetMaximumFrameLatency: unsafe extern "system" fn(this: *mut c_void, max_latency: u32) -> HResult,
    pub _pad_32: usize,
    pub GetFrameLatencyWaitableObject: unsafe extern "system" fn(this: *mut c_void) -> HANDLE,
    pub _pad_34_35: [usize; 2],
}

#[repr(C)]
pub struct IDXGISwapChain3Vtbl {
    pub base: IDXGISwapChain2Vtbl,
    pub GetCurrentBackBufferIndex: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub _pad_37: usize,
    pub SetColorSpace1: unsafe extern "system" fn(this: *mut c_void, color_space: DXGI_COLOR_SPACE_TYPE) -> HResult,
    pub _pad_39: usize,
}

#[repr(C)]
pub struct IDXGIFactoryMediaVtbl {
    pub base: IUnknownVtbl,
    pub CreateSwapChainForCompositionSurfaceHandle: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        surface: HANDLE,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        restrict_output: *mut c_void,
        swap_chain: *mut *mut c_void,
    ) -> HResult,
    pub _pad_4: usize,
}

#[repr(C)]
pub struct IDXGISwapChainMediaVtbl {
    pub base: IUnknownVtbl,
    pub GetFrameStatisticsMedia: unsafe extern "system" fn(this: *mut c_void, stats: *mut DXGI_FRAME_STATISTICS_MEDIA) -> HResult,
    pub _pad_4_5: [usize; 2],
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<IDXGIObjectVtbl>() == 7 * PTR);
    assert!(size_of::<IDXGIDeviceSubObjectVtbl>() == 8 * PTR);
    assert!(size_of::<IDXGIResourceVtbl>() == 12 * PTR);
    assert!(size_of::<IDXGIResource1Vtbl>() == 14 * PTR);
    assert!(offset_of!(IDXGIResource1Vtbl, CreateSharedHandle) == 13 * PTR);
    assert!(size_of::<IDXGIDeviceVtbl>() == 12 * PTR);
    assert!(size_of::<IDXGIDevice3Vtbl>() == 18 * PTR);
    assert!(offset_of!(IDXGIDevice3Vtbl, Trim) == 17 * PTR);
    assert!(size_of::<IDXGIAdapterVtbl>() == 10 * PTR);
    assert!(size_of::<IDXGIAdapter1Vtbl>() == 11 * PTR);
    assert!(size_of::<IDXGIOutputVtbl>() == 19 * PTR);
    assert!(offset_of!(IDXGIOutputVtbl, WaitForVBlank) == 10 * PTR);
    assert!(size_of::<IDXGIFactoryVtbl>() == 12 * PTR);
    assert!(size_of::<IDXGIFactory1Vtbl>() == 14 * PTR);
    assert!(size_of::<IDXGIFactory2Vtbl>() == 25 * PTR);
    assert!(offset_of!(IDXGIFactory2Vtbl, CreateSwapChainForHwnd) == 15 * PTR);
    assert!(offset_of!(IDXGIFactory2Vtbl, CreateSwapChainForComposition) == 24 * PTR);
    assert!(size_of::<IDXGIFactory3Vtbl>() == 26 * PTR);
    assert!(size_of::<IDXGIFactory4Vtbl>() == 28 * PTR);
    assert!(offset_of!(IDXGIFactory4Vtbl, EnumAdapterByLuid) == 26 * PTR);
    assert!(size_of::<IDXGIFactory5Vtbl>() == 29 * PTR);
    assert!(size_of::<IDXGIFactory6Vtbl>() == 30 * PTR);
    assert!(size_of::<IDXGISwapChainVtbl>() == 18 * PTR);
    assert!(size_of::<IDXGISwapChain1Vtbl>() == 29 * PTR);
    assert!(offset_of!(IDXGISwapChain1Vtbl, Present1) == 22 * PTR);
    assert!(size_of::<IDXGISwapChain2Vtbl>() == 36 * PTR);
    assert!(offset_of!(IDXGISwapChain2Vtbl, GetFrameLatencyWaitableObject) == 33 * PTR);
    assert!(size_of::<IDXGISwapChain3Vtbl>() == 40 * PTR);
    assert!(offset_of!(IDXGISwapChain3Vtbl, GetCurrentBackBufferIndex) == 36 * PTR);
    assert!(offset_of!(IDXGISwapChain3Vtbl, SetColorSpace1) == 38 * PTR);
    assert!(size_of::<IDXGIFactoryMediaVtbl>() == 5 * PTR);
    assert!(size_of::<IDXGISwapChainMediaVtbl>() == 6 * PTR);
};
