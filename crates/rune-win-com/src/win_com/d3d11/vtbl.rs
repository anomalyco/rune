//! Direct3D 11 core COM vtables (16 core interfaces + `ID3D11View`/`ID3D11RenderTargetView` +
//! `ID3D11Asynchronous`/`ID3D11Query`).

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

use rune_win32::Win32::Foundation::HANDLE;
use rune_win32::core::BOOL;
use rune_win32::Win32::Security::SECURITY_ATTRIBUTES;

use super::{
    D3D11_BOX, D3D11_FENCE_FLAG, D3D11_MAP, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
};
use crate::win_com::{Guid, HResult, IUnknownVtbl};

#[repr(C)]
pub struct ID3D11DeviceChildVtbl {
    pub base: IUnknownVtbl,
    pub GetDevice: unsafe extern "system" fn(this: *mut c_void, device: *mut *mut c_void),
    pub _pad_4_6: [usize; 3],
}

#[repr(C)]
pub struct ID3D11ResourceVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7_9: [usize; 3],
}

#[repr(C)]
pub struct ID3D11Texture2DVtbl {
    pub base: ID3D11ResourceVtbl,
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, desc: *mut D3D11_TEXTURE2D_DESC),
}

#[repr(C)]
pub struct ID3D11ViewVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7: usize,
}

#[repr(C)]
pub struct ID3D11RenderTargetViewVtbl {
    pub base: ID3D11ViewVtbl,
    pub _pad_8: usize,
}

#[repr(C)]
pub struct ID3D11AsynchronousVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub GetDataSize: unsafe extern "system" fn(this: *mut c_void) -> u32,
}

#[repr(C)]
pub struct ID3D11QueryVtbl {
    pub base: ID3D11AsynchronousVtbl,
    pub GetDesc: unsafe extern "system" fn(this: *mut c_void, desc: *mut D3D11_QUERY_DESC),
}

#[repr(C)]
pub struct ID3D11FenceVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub CreateSharedHandle: unsafe extern "system" fn(
        this: *mut c_void,
        attributes: *const SECURITY_ATTRIBUTES,
        access: u32,
        name: *const u16,
        handle: *mut HANDLE,
    ) -> HResult,
    pub GetCompletedValue: unsafe extern "system" fn(this: *mut c_void) -> u64,
    pub SetEventOnCompletion:
        unsafe extern "system" fn(this: *mut c_void, value: u64, event: HANDLE) -> HResult,
}

#[repr(C)]
pub struct ID3D11MultithreadVtbl {
    pub base: IUnknownVtbl,
    pub Enter: unsafe extern "system" fn(this: *mut c_void),
    pub Leave: unsafe extern "system" fn(this: *mut c_void),
    pub SetMultithreadProtected: unsafe extern "system" fn(this: *mut c_void, enable: BOOL) -> BOOL,
    pub GetMultithreadProtected: unsafe extern "system" fn(this: *mut c_void) -> BOOL,
}

#[repr(C)]
pub struct ID3D11DeviceVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_4: [usize; 2],
    pub CreateTexture2D: unsafe extern "system" fn(
        this: *mut c_void,
        desc: *const D3D11_TEXTURE2D_DESC,
        initial_data: *const D3D11_SUBRESOURCE_DATA,
        texture2d: *mut *mut c_void,
    ) -> HResult,
    pub _pad_6_8: [usize; 3],
    pub CreateRenderTargetView: unsafe extern "system" fn(
        this: *mut c_void,
        resource: *mut c_void,
        desc: *const c_void,
        rt_view: *mut *mut c_void,
    ) -> HResult,
    pub _pad_10_23: [usize; 14],
    pub CreateQuery: unsafe extern "system" fn(
        this: *mut c_void,
        desc: *const D3D11_QUERY_DESC,
        query: *mut *mut c_void,
    ) -> HResult,
    pub _pad_25_38: [usize; 14],
    pub GetDeviceRemovedReason: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_40_42: [usize; 3],
}

#[repr(C)]
pub struct ID3D11Device1Vtbl {
    pub base: ID3D11DeviceVtbl,
    pub _pad_43_47: [usize; 5],
    pub OpenSharedResource1: unsafe extern "system" fn(
        this: *mut c_void,
        handle: HANDLE,
        riid: *const Guid,
        resource: *mut *mut c_void,
    ) -> HResult,
    pub _pad_49: usize,
}

#[repr(C)]
pub struct ID3D11Device2Vtbl { pub base: ID3D11Device1Vtbl, pub _pad_50_53: [usize; 4] }
#[repr(C)]
pub struct ID3D11Device3Vtbl { pub base: ID3D11Device2Vtbl, pub _pad_54_64: [usize; 11] }
#[repr(C)]
pub struct ID3D11Device4Vtbl { pub base: ID3D11Device3Vtbl, pub _pad_65_66: [usize; 2] }

#[repr(C)]
pub struct ID3D11Device5Vtbl {
    pub base: ID3D11Device4Vtbl,
    pub OpenSharedFence: unsafe extern "system" fn(
        this: *mut c_void,
        handle: HANDLE,
        riid: *const Guid,
        fence: *mut *mut c_void,
    ) -> HResult,
    pub CreateFence: unsafe extern "system" fn(
        this: *mut c_void,
        initial_value: u64,
        flags: D3D11_FENCE_FLAG,
        riid: *const Guid,
        fence: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub struct ID3D11DeviceContextVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7_13: [usize; 7],
    pub Map: unsafe extern "system" fn(
        this: *mut c_void,
        resource: *mut c_void,
        subresource: u32,
        map_type: D3D11_MAP,
        map_flags: u32,
        mapped: *mut D3D11_MAPPED_SUBRESOURCE,
    ) -> HResult,
    pub Unmap: unsafe extern "system" fn(this: *mut c_void, resource: *mut c_void, subresource: u32),
    pub _pad_16_26: [usize; 11],
    pub Begin: unsafe extern "system" fn(this: *mut c_void, async_obj: *mut c_void),
    pub End: unsafe extern "system" fn(this: *mut c_void, async_obj: *mut c_void),
    pub GetData: unsafe extern "system" fn(
        this: *mut c_void,
        async_obj: *mut c_void,
        data: *mut c_void,
        data_size: u32,
        flags: u32,
    ) -> HResult,
    pub _pad_30_45: [usize; 16],
    pub CopySubresourceRegion: unsafe extern "system" fn(
        this: *mut c_void,
        dst: *mut c_void,
        dst_sub: u32,
        dst_x: u32,
        dst_y: u32,
        dst_z: u32,
        src: *mut c_void,
        src_sub: u32,
        src_box: *const D3D11_BOX,
    ),
    pub CopyResource:
        unsafe extern "system" fn(this: *mut c_void, dst: *mut c_void, src: *mut c_void),
    pub UpdateSubresource: unsafe extern "system" fn(
        this: *mut c_void,
        dst: *mut c_void,
        dst_sub: u32,
        dst_box: *const D3D11_BOX,
        src_data: *const c_void,
        src_row_pitch: u32,
        src_depth_pitch: u32,
    ),
    pub _pad_49: usize,
    pub ClearRenderTargetView:
        unsafe extern "system" fn(this: *mut c_void, rtv: *mut c_void, color_rgba: *const f32),
    pub _pad_51_109: [usize; 59],
    pub ClearState: unsafe extern "system" fn(this: *mut c_void),
    pub Flush: unsafe extern "system" fn(this: *mut c_void),
    pub _pad_112_114: [usize; 3],
}

#[repr(C)]
pub struct ID3D11DeviceContext1Vtbl { pub base: ID3D11DeviceContextVtbl, pub _pad_115_133: [usize; 19] }
#[repr(C)]
pub struct ID3D11DeviceContext2Vtbl { pub base: ID3D11DeviceContext1Vtbl, pub _pad_134_143: [usize; 10] }
#[repr(C)]
pub struct ID3D11DeviceContext3Vtbl { pub base: ID3D11DeviceContext2Vtbl, pub _pad_144_146: [usize; 3] }

#[repr(C)]
pub struct ID3D11DeviceContext4Vtbl {
    pub base: ID3D11DeviceContext3Vtbl,
    pub Signal: unsafe extern "system" fn(this: *mut c_void, fence: *mut c_void, value: u64) -> HResult,
    pub Wait: unsafe extern "system" fn(this: *mut c_void, fence: *mut c_void, value: u64) -> HResult,
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<D3D11_QUERY_DESC>() == 8);
    assert!(align_of::<D3D11_QUERY_DESC>() == 4);
    assert!(offset_of!(D3D11_QUERY_DESC, Query) == 0);
    assert!(offset_of!(D3D11_QUERY_DESC, MiscFlags) == 4);
    assert!(size_of::<ID3D11DeviceChildVtbl>() == 7 * PTR);
    assert!(offset_of!(ID3D11DeviceChildVtbl, GetDevice) == 3 * PTR);
    assert!(size_of::<ID3D11ResourceVtbl>() == 10 * PTR);
    assert!(size_of::<ID3D11Texture2DVtbl>() == 11 * PTR);
    assert!(offset_of!(ID3D11Texture2DVtbl, GetDesc) == 10 * PTR);
    assert!(size_of::<ID3D11ViewVtbl>() == 8 * PTR);
    assert!(size_of::<ID3D11RenderTargetViewVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D11AsynchronousVtbl>() == 8 * PTR);
    assert!(offset_of!(ID3D11AsynchronousVtbl, GetDataSize) == 7 * PTR);
    assert!(size_of::<ID3D11QueryVtbl>() == 9 * PTR);
    assert!(offset_of!(ID3D11QueryVtbl, GetDesc) == 8 * PTR);
    assert!(size_of::<ID3D11FenceVtbl>() == 10 * PTR);
    assert!(offset_of!(ID3D11FenceVtbl, CreateSharedHandle) == 7 * PTR);
    assert!(size_of::<ID3D11MultithreadVtbl>() == 7 * PTR);
    assert!(offset_of!(ID3D11MultithreadVtbl, SetMultithreadProtected) == 5 * PTR);
    assert!(size_of::<ID3D11DeviceVtbl>() == 43 * PTR);
    assert!(offset_of!(ID3D11DeviceVtbl, CreateTexture2D) == 5 * PTR);
    assert!(offset_of!(ID3D11DeviceVtbl, CreateRenderTargetView) == 9 * PTR);
    assert!(offset_of!(ID3D11DeviceVtbl, CreateQuery) == 24 * PTR);
    assert!(offset_of!(ID3D11DeviceVtbl, GetDeviceRemovedReason) == 39 * PTR);
    assert!(size_of::<ID3D11Device1Vtbl>() == 50 * PTR);
    assert!(offset_of!(ID3D11Device1Vtbl, OpenSharedResource1) == 48 * PTR);
    assert!(size_of::<ID3D11Device2Vtbl>() == 54 * PTR);
    assert!(size_of::<ID3D11Device3Vtbl>() == 65 * PTR);
    assert!(size_of::<ID3D11Device4Vtbl>() == 67 * PTR);
    assert!(size_of::<ID3D11Device5Vtbl>() == 69 * PTR);
    assert!(offset_of!(ID3D11Device5Vtbl, OpenSharedFence) == 67 * PTR);
    assert!(offset_of!(ID3D11Device5Vtbl, CreateFence) == 68 * PTR);
    assert!(size_of::<ID3D11DeviceContextVtbl>() == 115 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, Map) == 14 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, Begin) == 27 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, End) == 28 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, GetData) == 29 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, CopySubresourceRegion) == 46 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, CopyResource) == 47 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, ClearRenderTargetView) == 50 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, ClearState) == 110 * PTR);
    assert!(offset_of!(ID3D11DeviceContextVtbl, Flush) == 111 * PTR);
    assert!(size_of::<ID3D11DeviceContext1Vtbl>() == 134 * PTR);
    assert!(size_of::<ID3D11DeviceContext2Vtbl>() == 144 * PTR);
    assert!(size_of::<ID3D11DeviceContext3Vtbl>() == 147 * PTR);
    assert!(size_of::<ID3D11DeviceContext4Vtbl>() == 149 * PTR);
    assert!(offset_of!(ID3D11DeviceContext4Vtbl, Signal) == 147 * PTR);
    assert!(offset_of!(ID3D11DeviceContext4Vtbl, Wait) == 148 * PTR);
};
