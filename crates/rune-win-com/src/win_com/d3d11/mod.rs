//! Direct3D 11 ABI types, COM wrappers, and System32 device helper.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

mod vtbl;
pub use vtbl::*;

#[cfg(test)]
mod tests;

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use rune_win32::Win32::Foundation::{HANDLE, HMODULE};
use rune_win32::Win32::Security::SECURITY_ATTRIBUTES;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use rune_win32::core::BOOL;

pub use crate::event_query::D3d11EventQueryStatus;
use crate::event_query::classify_event_query_getdata;
use crate::win_com::dxgi::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use crate::win_com::{
    ComResult, D3D_DRIVER_TYPE, D3D_FEATURE_LEVEL, DxWrapper, HResult, load_system_dll,
};

pub const D3D11_SDK_VERSION: u32 = 7;

dx_flags!(pub struct D3D11_CREATE_DEVICE_FLAG(pub u32););
pub const D3D11_CREATE_DEVICE_BGRA_SUPPORT: D3D11_CREATE_DEVICE_FLAG = D3D11_CREATE_DEVICE_FLAG(32);
pub const D3D11_CREATE_DEVICE_VIDEO_SUPPORT: D3D11_CREATE_DEVICE_FLAG = D3D11_CREATE_DEVICE_FLAG(2048);

dx_flags!(pub struct D3D11_BIND_FLAG(pub i32););
pub const D3D11_BIND_SHADER_RESOURCE: D3D11_BIND_FLAG = D3D11_BIND_FLAG(8);
pub const D3D11_BIND_RENDER_TARGET: D3D11_BIND_FLAG = D3D11_BIND_FLAG(32);
pub const D3D11_BIND_DECODER: D3D11_BIND_FLAG = D3D11_BIND_FLAG(512);

dx_flags!(pub struct D3D11_CPU_ACCESS_FLAG(pub i32););
pub const D3D11_CPU_ACCESS_READ: D3D11_CPU_ACCESS_FLAG = D3D11_CPU_ACCESS_FLAG(131072);

dx_flags!(pub struct D3D11_FENCE_FLAG(pub i32););
pub const D3D11_FENCE_FLAG_NONE: D3D11_FENCE_FLAG = D3D11_FENCE_FLAG(0);
pub const D3D11_FENCE_FLAG_SHARED: D3D11_FENCE_FLAG = D3D11_FENCE_FLAG(2);

dx_enum!(pub struct D3D11_MAP(pub i32););
pub const D3D11_MAP_READ: D3D11_MAP = D3D11_MAP(1);

dx_flags!(pub struct D3D11_RESOURCE_MISC_FLAG(pub i32););
pub const D3D11_RESOURCE_MISC_SHARED: D3D11_RESOURCE_MISC_FLAG = D3D11_RESOURCE_MISC_FLAG(2);
pub const D3D11_RESOURCE_MISC_SHARED_NTHANDLE: D3D11_RESOURCE_MISC_FLAG = D3D11_RESOURCE_MISC_FLAG(2048);

dx_enum!(pub struct D3D11_USAGE(pub i32););
pub const D3D11_USAGE_DEFAULT: D3D11_USAGE = D3D11_USAGE(0);
pub const D3D11_USAGE_STAGING: D3D11_USAGE = D3D11_USAGE(3);

dx_enum!(pub struct D3D11_QUERY(pub i32););
pub const D3D11_QUERY_EVENT: D3D11_QUERY = D3D11_QUERY(0);

dx_flags!(pub struct D3D11_QUERY_MISC_FLAG(pub u32););
pub const D3D11_QUERY_MISC_PREDICATEHINT: D3D11_QUERY_MISC_FLAG = D3D11_QUERY_MISC_FLAG(1);

dx_flags!(pub struct D3D11_ASYNC_GETDATA_FLAG(pub u32););
pub const D3D11_ASYNC_GETDATA_DONOTFLUSH: D3D11_ASYNC_GETDATA_FLAG = D3D11_ASYNC_GETDATA_FLAG(1);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct D3D11_QUERY_DESC {
    pub Query: D3D11_QUERY,
    pub MiscFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D11_TEXTURE2D_DESC {
    pub Width: u32,
    pub Height: u32,
    pub MipLevels: u32,
    pub ArraySize: u32,
    pub Format: DXGI_FORMAT,
    pub SampleDesc: DXGI_SAMPLE_DESC,
    pub Usage: D3D11_USAGE,
    pub BindFlags: u32,
    pub CPUAccessFlags: u32,
    pub MiscFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D11_BOX {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3D11_SUBRESOURCE_DATA {
    pub pSysMem: *const c_void,
    pub SysMemPitch: u32,
    pub SysMemSlicePitch: u32,
}
impl Default for D3D11_SUBRESOURCE_DATA {
    fn default() -> Self { Self { pSysMem: ptr::null(), SysMemPitch: 0, SysMemSlicePitch: 0 } }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3D11_MAPPED_SUBRESOURCE {
    pub pData: *mut c_void,
    pub RowPitch: u32,
    pub DepthPitch: u32,
}
impl Default for D3D11_MAPPED_SUBRESOURCE {
    fn default() -> Self { Self { pData: ptr::null_mut(), RowPitch: 0, DepthPitch: 0 } }
}

dx_interface!(pub struct ID3D11DeviceChild : FreeThreaded, vtbl = ID3D11DeviceChildVtbl, iid = 0x1841e5c8_16b0_489b_bcc8_44cfb0d5deae);
dx_interface!(pub struct ID3D11Resource : FreeThreaded, vtbl = ID3D11ResourceVtbl, iid = 0xdc8e63f3_d12b_4952_b47b_5e45026a862d);
dx_interface!(pub struct ID3D11Texture2D : FreeThreaded, vtbl = ID3D11Texture2DVtbl, iid = 0x6f15aaf2_d208_4e89_9ab4_489535d34f9c);
dx_interface!(pub struct ID3D11View : FreeThreaded, vtbl = ID3D11ViewVtbl, iid = 0x839d1216_bb2e_412b_b7f4_a9dbebe08ed1);
dx_interface!(pub struct ID3D11RenderTargetView : FreeThreaded, vtbl = ID3D11RenderTargetViewVtbl, iid = 0xdfdba067_0b8d_4865_875b_d7b4516cc164);
dx_interface!(pub struct ID3D11Asynchronous : FreeThreaded, vtbl = ID3D11AsynchronousVtbl, iid = 0x4b35d0cd_1e15_4258_9c98_1b1333f6dd3b);
dx_interface!(pub struct ID3D11Query : FreeThreaded, vtbl = ID3D11QueryVtbl, iid = 0xd6c00747_87b7_425e_b84d_44d108560afd);
dx_interface!(pub struct ID3D11Fence : FreeThreaded, vtbl = ID3D11FenceVtbl, iid = 0xaffde9d1_1df7_4bb7_8a34_0f46251dab80);
dx_interface!(pub struct ID3D11Multithread : FreeThreaded, vtbl = ID3D11MultithreadVtbl, iid = 0x9b7e4e00_342c_4106_a19f_4f2704f689f0);
dx_interface!(pub struct ID3D11Device : FreeThreaded, vtbl = ID3D11DeviceVtbl, iid = 0xdb6f6ddb_ac77_4e88_8253_819df9bbf140);
dx_interface!(pub struct ID3D11Device1 : FreeThreaded, vtbl = ID3D11Device1Vtbl, iid = 0xa04bfb29_08ef_43d6_a49c_a9bdbdcbe686);
dx_interface!(pub struct ID3D11Device2 : FreeThreaded, vtbl = ID3D11Device2Vtbl, iid = 0x9d06dffa_d1e5_4d07_83a8_1bb123f2f841);
dx_interface!(pub struct ID3D11Device3 : FreeThreaded, vtbl = ID3D11Device3Vtbl, iid = 0xa05c8c37_d2c6_4732_b3a0_9ce0b0dc9ae6);
dx_interface!(pub struct ID3D11Device4 : FreeThreaded, vtbl = ID3D11Device4Vtbl, iid = 0x8992ab71_02e6_4b8d_ba48_b056dcda42c4);
dx_interface!(pub struct ID3D11Device5 : FreeThreaded, vtbl = ID3D11Device5Vtbl, iid = 0x8ffde202_a0e7_45df_9e01_e837801b5ea0);
dx_interface!(pub struct ID3D11DeviceContext, vtbl = ID3D11DeviceContextVtbl, iid = 0xc0bfa96c_e089_44fb_8eaf_26f8796190da);
dx_interface!(pub struct ID3D11DeviceContext1, vtbl = ID3D11DeviceContext1Vtbl, iid = 0xbb2c6faa_b5fb_4082_8e6b_388b8cfa90e1);
dx_interface!(pub struct ID3D11DeviceContext2, vtbl = ID3D11DeviceContext2Vtbl, iid = 0x420d5b32_b90c_4da4_bef0_359f6a24a83a);
dx_interface!(pub struct ID3D11DeviceContext3, vtbl = ID3D11DeviceContext3Vtbl, iid = 0xb4e3c01d_e79e_4637_91b2_510e9f4c9b8f);
dx_interface!(pub struct ID3D11DeviceContext4, vtbl = ID3D11DeviceContext4Vtbl, iid = 0x917600da_f58c_4c33_98d8_3e15b390fa24);

impl ID3D11Texture2D {
    pub unsafe fn GetDesc(&self, desc: *mut D3D11_TEXTURE2D_DESC) {
        unsafe { (self.vtbl().GetDesc)(self.as_raw(), desc) };
    }
    pub unsafe fn GetDevice(&self) -> ComResult<ID3D11Device> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().base.base.GetDevice)(self.as_raw(), &mut out) };
        unsafe { ID3D11Device::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
}

impl ID3D11Asynchronous {
    pub unsafe fn GetDevice(&self) -> ComResult<ID3D11Device> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().base.GetDevice)(self.as_raw(), &mut out) };
        unsafe { ID3D11Device::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn GetDataSize(&self) -> u32 {
        unsafe { (self.vtbl().GetDataSize)(self.as_raw()) }
    }
}

impl ID3D11Query {
    pub unsafe fn GetDevice(&self) -> ComResult<ID3D11Device> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().base.base.GetDevice)(self.as_raw(), &mut out) };
        unsafe { ID3D11Device::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn GetDataSize(&self) -> u32 {
        unsafe { (self.vtbl().base.GetDataSize)(self.as_raw()) }
    }
    pub unsafe fn GetDesc(&self, desc: *mut D3D11_QUERY_DESC) {
        unsafe { (self.vtbl().GetDesc)(self.as_raw(), desc) };
    }
}

impl ID3D11Fence {
    pub unsafe fn CreateSharedHandle(
        &self,
        attributes: Option<*const SECURITY_ATTRIBUTES>,
        access: u32,
        name: Option<*const u16>,
    ) -> ComResult<HANDLE> {
        let mut handle = ptr::null_mut();
        unsafe { (self.vtbl().CreateSharedHandle)(self.as_raw(), attributes.unwrap_or(ptr::null()), access, name.unwrap_or(ptr::null()), &mut handle) }.ok()?;
        Ok(handle)
    }
    pub unsafe fn GetCompletedValue(&self) -> u64 { unsafe { (self.vtbl().GetCompletedValue)(self.as_raw()) } }
    pub unsafe fn SetEventOnCompletion(&self, value: u64, event: HANDLE) -> ComResult<()> {
        unsafe { (self.vtbl().SetEventOnCompletion)(self.as_raw(), value, event) }.ok()
    }
}

impl ID3D11Multithread {
    pub unsafe fn SetMultithreadProtected(&self, enable: bool) -> bool {
        unsafe { (self.vtbl().SetMultithreadProtected)(self.as_raw(), i32::from(enable)) != 0 }
    }
}

impl ID3D11Device {
    pub unsafe fn CreateTexture2D(
        &self,
        desc: *const D3D11_TEXTURE2D_DESC,
        initial_data: Option<*const D3D11_SUBRESOURCE_DATA>,
        out: Option<&mut Option<ID3D11Texture2D>>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        let out_ptr = if out.is_some() { &mut raw } else { ptr::null_mut() };
        unsafe { (self.vtbl().CreateTexture2D)(self.as_raw(), desc, initial_data.unwrap_or(ptr::null()), out_ptr) }.ok()?;
        if let Some(slot) = out { *slot = unsafe { ID3D11Texture2D::from_raw_opt(raw) }; }
        Ok(())
    }
    pub unsafe fn CreateRenderTargetView(
        &self,
        resource: &impl DxWrapper,
        desc: Option<*const c_void>,
        out: Option<&mut Option<ID3D11RenderTargetView>>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        let out_ptr = if out.is_some() { &mut raw } else { ptr::null_mut() };
        unsafe { (self.vtbl().CreateRenderTargetView)(self.as_raw(), resource.as_raw(), desc.unwrap_or(ptr::null()), out_ptr) }.ok()?;
        if let Some(slot) = out { *slot = unsafe { ID3D11RenderTargetView::from_raw_opt(raw) }; }
        Ok(())
    }
    pub unsafe fn CreateQuery(
        &self,
        desc: *const D3D11_QUERY_DESC,
        out: Option<&mut Option<ID3D11Query>>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        let out_ptr = if out.is_some() { &mut raw } else { ptr::null_mut() };
        unsafe { (self.vtbl().CreateQuery)(self.as_raw(), desc, out_ptr) }.ok()?;
        if let Some(slot) = out { *slot = unsafe { ID3D11Query::from_raw_opt(raw) }; }
        Ok(())
    }
    pub unsafe fn GetDeviceRemovedReason(&self) -> ComResult<()> {
        unsafe { (self.vtbl().GetDeviceRemovedReason)(self.as_raw()) }.ok()
    }
}

impl ID3D11Device1 {
    pub unsafe fn OpenSharedResource1<T: DxWrapper>(&self, handle: HANDLE) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().OpenSharedResource1)(self.as_raw(), handle, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
}

impl ID3D11Device5 {
    pub unsafe fn OpenSharedFence<T: DxWrapper>(&self, handle: HANDLE, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().OpenSharedFence)(self.as_raw(), handle, &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
    pub unsafe fn CreateFence<T: DxWrapper>(&self, initial_value: u64, flags: D3D11_FENCE_FLAG, out: &mut Option<T>) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().CreateFence)(self.as_raw(), initial_value, flags, &T::IID, &mut raw) }.ok()?;
        *out = unsafe { T::from_raw_opt(raw) };
        Ok(())
    }
}

macro_rules! impl_d3d11_ctx_methods {
    ($ty:ty $(, $base:ident)*) => {
        impl $ty {
            #[inline] fn ctx_vtbl(&self) -> &ID3D11DeviceContextVtbl { &self.vtbl()$(.$base)* }
            pub unsafe fn GetDevice(&self) -> ComResult<ID3D11Device> {
                let mut out = ptr::null_mut();
                unsafe { (self.ctx_vtbl().base.GetDevice)(self.as_raw(), &mut out) };
                unsafe { ID3D11Device::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
            }
            pub unsafe fn Map(&self, resource: &impl DxWrapper, sub: u32, map_type: D3D11_MAP, flags: u32, mapped: Option<*mut D3D11_MAPPED_SUBRESOURCE>) -> ComResult<()> {
                unsafe { (self.ctx_vtbl().Map)(self.as_raw(), resource.as_raw(), sub, map_type, flags, mapped.unwrap_or(ptr::null_mut())) }.ok()
            }
            pub unsafe fn Unmap(&self, resource: &impl DxWrapper, sub: u32) {
                unsafe { (self.ctx_vtbl().Unmap)(self.as_raw(), resource.as_raw(), sub) };
            }
            pub unsafe fn Begin(&self, async_obj: &impl DxWrapper) {
                unsafe { (self.ctx_vtbl().Begin)(self.as_raw(), async_obj.as_raw()) };
            }
            pub unsafe fn End(&self, async_obj: &impl DxWrapper) {
                unsafe { (self.ctx_vtbl().End)(self.as_raw(), async_obj.as_raw()) };
            }
            /// Returns the raw `HResult` so callers distinguish `HResult::S_OK` (data ready),
            /// `HResult::S_FALSE` (work still pending), and negative error codes.
            #[must_use]
            pub unsafe fn GetData(
                &self,
                async_obj: &impl DxWrapper,
                data: Option<*mut c_void>,
                data_size: u32,
                flags: u32,
            ) -> HResult {
                unsafe {
                    (self.ctx_vtbl().GetData)(
                        self.as_raw(),
                        async_obj.as_raw(),
                        data.unwrap_or(ptr::null_mut()),
                        data_size,
                        flags,
                    )
                }
            }
            /// Polls a `D3D11_QUERY_EVENT` query once with caller-chosen `GetData` flags
            /// (`0` to allow an implicit flush, or `D3D11_ASYNC_GETDATA_DONOTFLUSH.0`).
            ///
            /// Returns `Ok(D3d11EventQueryStatus::Completed)` only when `GetData` returns
            /// `HResult::S_OK` and writes a non-zero `BOOL`; `HResult::S_FALSE` (or zero `BOOL`)
            /// stays `Ok(D3d11EventQueryStatus::Pending)`, and failed `HRESULT`s return `Err(hr)`.
            pub unsafe fn poll_event_query(
                &self,
                query: &ID3D11Query,
                flags: u32,
            ) -> ComResult<D3d11EventQueryStatus> {
                let mut done: BOOL = 0;
                let hr = unsafe {
                    self.GetData(
                        query,
                        Some((&raw mut done).cast()),
                        size_of::<BOOL>() as u32,
                        flags,
                    )
                };
                classify_event_query_getdata(hr.0, done).map_err(HResult)
            }
            pub unsafe fn CopySubresourceRegion(&self, dst: &impl DxWrapper, dst_sub: u32, dst_x: u32, dst_y: u32, dst_z: u32, src: &impl DxWrapper, src_sub: u32, src_box: Option<*const D3D11_BOX>) {
                unsafe { (self.ctx_vtbl().CopySubresourceRegion)(self.as_raw(), dst.as_raw(), dst_sub, dst_x, dst_y, dst_z, src.as_raw(), src_sub, src_box.unwrap_or(ptr::null())) };
            }
            pub unsafe fn CopyResource(&self, dst: &impl DxWrapper, src: &impl DxWrapper) {
                unsafe { (self.ctx_vtbl().CopyResource)(self.as_raw(), dst.as_raw(), src.as_raw()) };
            }
            pub unsafe fn UpdateSubresource(&self, dst: &impl DxWrapper, dst_sub: u32, dst_box: Option<*const D3D11_BOX>, src_data: *const c_void, row_pitch: u32, depth_pitch: u32) {
                unsafe { (self.ctx_vtbl().UpdateSubresource)(self.as_raw(), dst.as_raw(), dst_sub, dst_box.unwrap_or(ptr::null()), src_data, row_pitch, depth_pitch) };
            }
            pub unsafe fn ClearRenderTargetView(&self, rtv: &ID3D11RenderTargetView, color: &[f32; 4]) {
                unsafe { (self.ctx_vtbl().ClearRenderTargetView)(self.as_raw(), rtv.as_raw(), color.as_ptr()) };
            }
            pub unsafe fn ClearState(&self) { unsafe { (self.ctx_vtbl().ClearState)(self.as_raw()) }; }
            pub unsafe fn Flush(&self) { unsafe { (self.ctx_vtbl().Flush)(self.as_raw()) }; }
        }
    };
}

impl_d3d11_ctx_methods!(ID3D11DeviceContext);
impl_d3d11_ctx_methods!(ID3D11DeviceContext4, base, base, base, base);

impl ID3D11DeviceContext4 {
    pub unsafe fn Signal(&self, fence: &ID3D11Fence, value: u64) -> ComResult<()> {
        unsafe { (self.vtbl().Signal)(self.as_raw(), fence.as_raw(), value) }.ok()
    }
    pub unsafe fn Wait(&self, fence: &ID3D11Fence, value: u64) -> ComResult<()> {
        unsafe { (self.vtbl().Wait)(self.as_raw(), fence.as_raw(), value) }.ok()
    }
}

/// Calls System32 `d3d11.dll!D3D11CreateDevice` without adding a static DLL import.
pub unsafe fn D3D11CreateDevice(
    adapter: Option<&impl DxWrapper>,
    driver_type: D3D_DRIVER_TYPE,
    software: HMODULE,
    flags: D3D11_CREATE_DEVICE_FLAG,
    feature_levels: Option<&[D3D_FEATURE_LEVEL]>,
    sdk_version: u32,
    device: Option<&mut Option<ID3D11Device>>,
    feature_level: Option<*mut D3D_FEATURE_LEVEL>,
    context: Option<&mut Option<ID3D11DeviceContext>>,
) -> ComResult<()> {
    type FnTy = unsafe extern "system" fn(
        *mut c_void, D3D_DRIVER_TYPE, HMODULE, u32, *const D3D_FEATURE_LEVEL, u32, u32,
        *mut *mut c_void, *mut D3D_FEATURE_LEVEL, *mut *mut c_void,
    ) -> HResult;
    let d3d11 = load_system_dll("d3d11.dll").ok_or(HResult::E_FAIL)?;
    let sym = unsafe { GetProcAddress(d3d11, c"D3D11CreateDevice".as_ptr().cast()) }.ok_or(HResult::E_FAIL)?;
    let func: FnTy = unsafe { core::mem::transmute_copy(&sym) };
    let (fl_ptr, fl_len) = feature_levels.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len() as u32));
    let (mut raw_dev, mut raw_ctx) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        func(
            adapter.map_or(ptr::null_mut(), DxWrapper::as_raw),
            driver_type, software, flags.0, fl_ptr, fl_len, sdk_version,
            if device.is_some() { &mut raw_dev } else { ptr::null_mut() },
            feature_level.unwrap_or(ptr::null_mut()),
            if context.is_some() { &mut raw_ctx } else { ptr::null_mut() },
        )
    }
    .ok()?;
    if let Some(slot) = device { *slot = unsafe { ID3D11Device::from_raw_opt(raw_dev) }; }
    if let Some(slot) = context { *slot = unsafe { ID3D11DeviceContext::from_raw_opt(raw_ctx) }; }
    Ok(())
}
