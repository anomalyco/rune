//! DXGI COM wrappers (24 interfaces) and System32 dynamic factory constructors.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

mod formats;
mod types;
mod vtbl;

pub use formats::*;
pub use types::*;
pub use vtbl::*;

use core::ffi::c_void;
use core::ptr;

use windows_sys::Win32::Foundation::{HANDLE, HWND, LUID};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

use crate::d3d11_interop::load_system_dll;
use crate::win_com::{ComArg, ComResult, DxWrapper, Guid, HResult};

// ── Wrappers & Methods ────────────────────────────────────────────────────────────────────────

dx_interface!(pub struct IDXGIObject : FreeThreaded, vtbl = IDXGIObjectVtbl, iid = 0xaec22fb8_76f3_4639_9be0_28eb43a67a2e);
dx_interface!(pub struct IDXGIDeviceSubObject : FreeThreaded, vtbl = IDXGIDeviceSubObjectVtbl, iid = 0x3d3e0379_f9de_4d58_bb6c_18d62992f1a6);
dx_interface!(pub struct IDXGIResource : FreeThreaded, vtbl = IDXGIResourceVtbl, iid = 0x035f3ab4_482e_4e50_b41f_8a7f8bd8960b);
dx_interface!(pub struct IDXGIResource1 : FreeThreaded, vtbl = IDXGIResource1Vtbl, iid = 0x30961379_4609_4a41_998e_54fe567ee0c1);
dx_interface!(pub struct IDXGIDevice : FreeThreaded, vtbl = IDXGIDeviceVtbl, iid = 0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);
dx_interface!(pub struct IDXGIDevice1 : FreeThreaded, vtbl = IDXGIDevice1Vtbl, iid = 0x77db970f_6276_48ba_ba28_070143b4392c);
dx_interface!(pub struct IDXGIDevice2 : FreeThreaded, vtbl = IDXGIDevice2Vtbl, iid = 0x05008617_fbfd_4051_a790_144884b4f6a9);
dx_interface!(pub struct IDXGIDevice3 : FreeThreaded, vtbl = IDXGIDevice3Vtbl, iid = 0x6007896c_3244_4afd_bf18_a6d3beda5023);
dx_interface!(pub struct IDXGIAdapter : FreeThreaded, vtbl = IDXGIAdapterVtbl, iid = 0x2411e7e1_12ac_4ccf_bd14_9798e8534dc0);
dx_interface!(pub struct IDXGIAdapter1 : FreeThreaded, vtbl = IDXGIAdapter1Vtbl, iid = 0x29038f61_3839_4626_91fd_086879011a05);
dx_interface!(pub struct IDXGIOutput : FreeThreaded, vtbl = IDXGIOutputVtbl, iid = 0xae02eedb_c735_4690_8d52_5a8dc20213aa);
dx_interface!(pub struct IDXGIFactory : FreeThreaded, vtbl = IDXGIFactoryVtbl, iid = 0x7b7166ec_21c7_44ae_b21a_c9ae321ae369);
dx_interface!(pub struct IDXGIFactory1 : FreeThreaded, vtbl = IDXGIFactory1Vtbl, iid = 0x770aae78_f26f_4dba_a829_253c83d1b387);
dx_interface!(pub struct IDXGIFactory2 : FreeThreaded, vtbl = IDXGIFactory2Vtbl, iid = 0x50c83a1c_e072_4c48_87b0_3630fa36a6d0);
dx_interface!(pub struct IDXGIFactory3 : FreeThreaded, vtbl = IDXGIFactory3Vtbl, iid = 0x25483823_cd46_4c7d_86ca_47aa95b837bd);
dx_interface!(pub struct IDXGIFactory4 : FreeThreaded, vtbl = IDXGIFactory4Vtbl, iid = 0x1bc6ea02_ef36_464f_bf0c_21ca39e5168a);
dx_interface!(pub struct IDXGIFactory5 : FreeThreaded, vtbl = IDXGIFactory5Vtbl, iid = 0x7632e1f5_ee65_4dca_87fd_84cd75f8838d);
dx_interface!(pub struct IDXGIFactory6 : FreeThreaded, vtbl = IDXGIFactory6Vtbl, iid = 0xc1b6694f_ff09_44a9_b03c_77900a0a1d17);
dx_interface!(pub struct IDXGISwapChain : FreeThreaded, vtbl = IDXGISwapChainVtbl, iid = 0x310d36a0_d2e7_4c0a_aa04_6a9d23b8886a);
dx_interface!(pub struct IDXGISwapChain1 : FreeThreaded, vtbl = IDXGISwapChain1Vtbl, iid = 0x790a45f7_0d42_4876_983a_0a55cfe6f4aa);
dx_interface!(pub struct IDXGISwapChain2 : FreeThreaded, vtbl = IDXGISwapChain2Vtbl, iid = 0xa8be2ac4_199f_4946_b331_79599fb98de7);
dx_interface!(pub struct IDXGISwapChain3 : FreeThreaded, vtbl = IDXGISwapChain3Vtbl, iid = 0x94d99bdb_f1f8_4ab0_b236_7da0170edab1);
dx_interface!(pub struct IDXGIFactoryMedia : FreeThreaded, vtbl = IDXGIFactoryMediaVtbl, iid = 0x41e7d1f2_a591_4f7b_a2e5_fa9c843e1c12);
dx_interface!(pub struct IDXGISwapChainMedia : FreeThreaded, vtbl = IDXGISwapChainMediaVtbl, iid = 0xdd95b90b_f05f_4f6a_bd65_25bfb264bd84);

impl IDXGIResource1 {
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
}

impl IDXGIDevice {
    pub unsafe fn GetAdapter(&self) -> ComResult<IDXGIAdapter> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().GetAdapter)(self.as_raw(), &mut raw) }.ok()?;
        unsafe { IDXGIAdapter::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
    }
}

impl IDXGIDevice3 {
    pub unsafe fn Trim(&self) { unsafe { (self.vtbl().Trim)(self.as_raw()) }; }
}

impl IDXGIAdapter {
    pub unsafe fn GetParent<T: DxWrapper>(&self) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().base.GetParent)(self.as_raw(), &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn EnumOutputs(&self, index: u32) -> ComResult<IDXGIOutput> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().EnumOutputs)(self.as_raw(), index, &mut raw) }.ok()?;
        unsafe { IDXGIOutput::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
    }
}

impl IDXGIAdapter1 {
    pub unsafe fn EnumOutputs(&self, index: u32) -> ComResult<IDXGIOutput> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().base.EnumOutputs)(self.as_raw(), index, &mut raw) }.ok()?;
        unsafe { IDXGIOutput::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CheckInterfaceSupport(&self, iid: &Guid) -> ComResult<i64> {
        let mut ver = 0i64;
        unsafe { (self.vtbl().base.CheckInterfaceSupport)(self.as_raw(), iid, &mut ver) }.ok()?;
        Ok(ver)
    }
    pub unsafe fn GetDesc1(&self) -> ComResult<DXGI_ADAPTER_DESC1> {
        let mut desc = DXGI_ADAPTER_DESC1::default();
        unsafe { (self.vtbl().GetDesc1)(self.as_raw(), &mut desc) }.ok()?;
        Ok(desc)
    }
}

impl IDXGIOutput {
    pub unsafe fn GetDesc(&self) -> ComResult<DXGI_OUTPUT_DESC> {
        let mut desc = DXGI_OUTPUT_DESC::default();
        unsafe { (self.vtbl().GetDesc)(self.as_raw(), &mut desc) }.ok()?;
        Ok(desc)
    }
    pub unsafe fn WaitForVBlank(&self) -> ComResult<()> {
        unsafe { (self.vtbl().WaitForVBlank)(self.as_raw()) }.ok()
    }
}

macro_rules! impl_dxgi_factory1 {
    ($ty:ty $(, $base:ident)*) => {
        impl $ty {
            #[inline] fn f1_vtbl(&self) -> &IDXGIFactory1Vtbl { &self.vtbl()$(.$base)* }
            pub unsafe fn MakeWindowAssociation(&self, hwnd: HWND, flags: DXGI_MWA_FLAGS) -> ComResult<()> {
                unsafe { (self.f1_vtbl().base.MakeWindowAssociation)(self.as_raw(), hwnd, flags) }.ok()
            }
            pub unsafe fn EnumAdapters1(&self, index: u32) -> ComResult<IDXGIAdapter1> {
                let mut raw = ptr::null_mut();
                unsafe { (self.f1_vtbl().EnumAdapters1)(self.as_raw(), index, &mut raw) }.ok()?;
                unsafe { IDXGIAdapter1::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
            }
            pub unsafe fn IsCurrent(&self) -> bool {
                unsafe { (self.f1_vtbl().IsCurrent)(self.as_raw()) != 0 }
            }
        }
    };
}

macro_rules! impl_dxgi_factory2 {
    ($ty:ty $(, $base:ident)*) => {
        impl $ty {
            #[inline] fn f2_vtbl(&self) -> &IDXGIFactory2Vtbl { &self.vtbl()$(.$base)* }
            pub unsafe fn CreateSwapChainForHwnd(
                &self,
                device: &impl DxWrapper,
                hwnd: HWND,
                desc: *const DXGI_SWAP_CHAIN_DESC1,
                fullscreen: Option<*const c_void>,
                restrict_output: Option<&IDXGIOutput>,
            ) -> ComResult<IDXGISwapChain1> {
                let mut raw = ptr::null_mut();
                unsafe {
                    (self.f2_vtbl().CreateSwapChainForHwnd)(
                        self.as_raw(),
                        device.as_raw(),
                        hwnd,
                        desc,
                        fullscreen.unwrap_or(ptr::null()),
                        restrict_output.as_com_ptr(),
                        &mut raw,
                    )
                }
                .ok()?;
                unsafe { IDXGISwapChain1::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
            }
            pub unsafe fn CreateSwapChainForComposition(
                &self,
                device: &impl DxWrapper,
                desc: *const DXGI_SWAP_CHAIN_DESC1,
                restrict_output: Option<&IDXGIOutput>,
            ) -> ComResult<IDXGISwapChain1> {
                let mut raw = ptr::null_mut();
                unsafe {
                    (self.f2_vtbl().CreateSwapChainForComposition)(
                        self.as_raw(),
                        device.as_raw(),
                        desc,
                        restrict_output.as_com_ptr(),
                        &mut raw,
                    )
                }
                .ok()?;
                unsafe { IDXGISwapChain1::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
            }
        }
    };
}

impl_dxgi_factory1!(IDXGIFactory1);
impl_dxgi_factory1!(IDXGIFactory2, base);
impl_dxgi_factory2!(IDXGIFactory2);
impl_dxgi_factory1!(IDXGIFactory4, base, base, base);
impl_dxgi_factory2!(IDXGIFactory4, base, base);

impl IDXGIFactory4 {
    pub unsafe fn EnumAdapterByLuid<T: DxWrapper>(&self, luid: LUID) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().EnumAdapterByLuid)(self.as_raw(), luid, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
    pub unsafe fn EnumWarpAdapter<T: DxWrapper>(&self) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().EnumWarpAdapter)(self.as_raw(), &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
}

impl IDXGIFactory5 {
    pub unsafe fn CheckFeatureSupport(&self, feature: DXGI_FEATURE, data: *mut c_void, data_size: u32) -> ComResult<()> {
        unsafe { (self.vtbl().CheckFeatureSupport)(self.as_raw(), feature, data, data_size) }.ok()
    }
}

impl IDXGIFactory6 {
    pub unsafe fn EnumAdapterByGpuPreference<T: DxWrapper>(&self, adapter: u32, pref: DXGI_GPU_PREFERENCE) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        unsafe { (self.vtbl().EnumAdapterByGpuPreference)(self.as_raw(), adapter, pref, &T::IID, &mut raw) }.ok()?;
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
    }
}

macro_rules! impl_dxgi_swapchain1 {
    ($ty:ty $(, $base:ident)*) => {
        impl $ty {
            #[inline] fn sc1_vtbl(&self) -> &IDXGISwapChain1Vtbl { &self.vtbl()$(.$base)* }
            pub unsafe fn Present(&self, sync_interval: u32, flags: DXGI_PRESENT) -> HResult {
                unsafe { (self.sc1_vtbl().base.Present)(self.as_raw(), sync_interval, flags) }
            }
            pub unsafe fn GetBuffer<T: DxWrapper>(&self, buffer: u32) -> ComResult<T> {
                let mut raw = ptr::null_mut();
                unsafe { (self.sc1_vtbl().base.GetBuffer)(self.as_raw(), buffer, &T::IID, &mut raw) }.ok()?;
                unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
            }
            pub unsafe fn ResizeBuffers(&self, count: u32, w: u32, h: u32, format: DXGI_FORMAT, flags: DXGI_SWAP_CHAIN_FLAG) -> ComResult<()> {
                unsafe { (self.sc1_vtbl().base.ResizeBuffers)(self.as_raw(), count, w, h, format, flags.0 as u32) }.ok()
            }
            pub unsafe fn GetFrameStatistics(&self, stats: *mut DXGI_FRAME_STATISTICS) -> ComResult<()> {
                unsafe { (self.sc1_vtbl().base.GetFrameStatistics)(self.as_raw(), stats) }.ok()
            }
            pub unsafe fn GetLastPresentCount(&self) -> ComResult<u32> {
                let mut count = 0u32;
                unsafe { (self.sc1_vtbl().base.GetLastPresentCount)(self.as_raw(), &mut count) }.ok()?;
                Ok(count)
            }
            pub unsafe fn Present1(&self, sync_interval: u32, flags: DXGI_PRESENT, params: *const DXGI_PRESENT_PARAMETERS) -> HResult {
                unsafe { (self.sc1_vtbl().Present1)(self.as_raw(), sync_interval, flags, params) }
            }
        }
    };
}

impl_dxgi_swapchain1!(IDXGISwapChain1);
impl_dxgi_swapchain1!(IDXGISwapChain3, base, base);

impl IDXGISwapChain3 {
    pub unsafe fn SetMaximumFrameLatency(&self, max_latency: u32) -> ComResult<()> {
        unsafe { (self.vtbl().base.SetMaximumFrameLatency)(self.as_raw(), max_latency) }.ok()
    }
    pub unsafe fn GetFrameLatencyWaitableObject(&self) -> HANDLE {
        unsafe { (self.vtbl().base.GetFrameLatencyWaitableObject)(self.as_raw()) }
    }
    pub unsafe fn GetCurrentBackBufferIndex(&self) -> u32 {
        unsafe { (self.vtbl().GetCurrentBackBufferIndex)(self.as_raw()) }
    }
    pub unsafe fn SetColorSpace1(&self, color_space: DXGI_COLOR_SPACE_TYPE) -> ComResult<()> {
        unsafe { (self.vtbl().SetColorSpace1)(self.as_raw(), color_space) }.ok()
    }
}

impl IDXGIFactoryMedia {
    pub unsafe fn CreateSwapChainForCompositionSurfaceHandle(
        &self,
        device: &impl DxWrapper,
        surface: HANDLE,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        restrict_output: Option<&IDXGIOutput>,
    ) -> ComResult<IDXGISwapChain1> {
        let mut raw = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateSwapChainForCompositionSurfaceHandle)(
                self.as_raw(),
                device.as_raw(),
                surface,
                desc,
                restrict_output.as_com_ptr(),
                &mut raw,
            )
        }
        .ok()?;
        unsafe { IDXGISwapChain1::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
    }
}

impl IDXGISwapChainMedia {
    pub unsafe fn GetFrameStatisticsMedia(&self, stats: *mut DXGI_FRAME_STATISTICS_MEDIA) -> ComResult<()> {
        unsafe { (self.vtbl().GetFrameStatisticsMedia)(self.as_raw(), stats) }.ok()
    }
}

/// Calls System32 `dxgi.dll!CreateDXGIFactory1` without adding a static DLL import.
pub unsafe fn CreateDXGIFactory1<T: DxWrapper>() -> ComResult<T> {
    type FnTy = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> HResult;
    let dxgi = load_system_dll("dxgi.dll").ok_or(HResult::E_FAIL)?;
    let sym = unsafe { GetProcAddress(dxgi, c"CreateDXGIFactory1".as_ptr().cast()) }.ok_or(HResult::E_FAIL)?;
    let func: FnTy = unsafe { core::mem::transmute_copy(&sym) };
    let mut raw = ptr::null_mut();
    unsafe { func(&T::IID, &mut raw) }.ok()?;
    unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
}

/// Calls System32 `dxgi.dll!CreateDXGIFactory2` without adding a static DLL import.
pub unsafe fn CreateDXGIFactory2<T: DxWrapper>(flags: DXGI_CREATE_FACTORY_FLAGS) -> ComResult<T> {
    type FnTy = unsafe extern "system" fn(u32, *const Guid, *mut *mut c_void) -> HResult;
    let dxgi = load_system_dll("dxgi.dll").ok_or(HResult::E_FAIL)?;
    let sym = unsafe { GetProcAddress(dxgi, c"CreateDXGIFactory2".as_ptr().cast()) }.ok_or(HResult::E_FAIL)?;
    let func: FnTy = unsafe { core::mem::transmute_copy(&sym) };
    let mut raw = ptr::null_mut();
    unsafe { func(flags.0, &T::IID, &mut raw) }.ok()?;
    unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_NOINTERFACE)
}
