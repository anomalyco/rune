//! Windows camera permission and device enumeration via Media Foundation `MFEnumDeviceSources`.
//!
//! Loads `mfplat.dll` and `mf.dll` dynamically from System32 so no Media Foundation DLL enters
//! the executable import table (Windows N editions without the Media Feature Pack degrade cleanly
//! to an empty camera list).

#![allow(unsafe_code)]

use super::{CameraDevice, CameraPosition, MediaPermission, clean_device_string};
use crate::audio::wasapi::ComGuard;
use crate::win_com::mf::{
    IMFActivate, IMFAttributes, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
};
use crate::win_com::{DxWrapper, HResult};
use rune_win32::Win32::Foundation::HMODULE;
use rune_win32::Win32::System::Com::CoTaskMemFree;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

pub(super) const IS_SUPPORTED: bool = true;

/// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION` (`mfapi.h`).
const MF_VERSION: u32 = 0x0002_0070;
/// `MFSTARTUP_FULL` (`mfapi.h`).
const MFSTARTUP_FULL: u32 = 0;

type MfStartupFn = unsafe extern "system" fn(u32, u32) -> HResult;
type MfShutdownFn = unsafe extern "system" fn() -> HResult;
type MfCreateAttributesFn = unsafe extern "system" fn(*mut *mut c_void, u32) -> HResult;
type MfEnumDeviceSourcesFn =
    unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> HResult;

struct CameraMfApi {
    startup: MfStartupFn,
    shutdown: MfShutdownFn,
    create_attributes: MfCreateAttributesFn,
    enum_device_sources: MfEnumDeviceSourcesFn,
}

static CAMERA_MF_API: OnceLock<Option<CameraMfApi>> = OnceLock::new();

/// Resolves `name` from a process-cached Win32 module handle as function pointer `F`.
///
/// # Safety
/// `F` must match the exact ABI signature of the exported symbol `name`.
unsafe fn lookup_symbol<F: Copy>(module: HMODULE, name: &CStr) -> Option<F> {
    // SAFETY: `module` is a live process-cached `HMODULE` and `name` is NUL-terminated.
    let proc = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&proc));
    // SAFETY: Caller guarantees `F` matches the exported symbol's ABI signature.
    Some(unsafe { std::mem::transmute_copy(&proc) })
}

impl CameraMfApi {
    fn get() -> Option<&'static Self> {
        CAMERA_MF_API.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        let plat = rune_gpu::d3d11_interop::load_system_dll("mfplat.dll")?;
        let mf = rune_gpu::d3d11_interop::load_system_dll("mf.dll")?;
        // SAFETY: Every symbol name and function pointer type matches `mfapi.h` / `mfidl.h`;
        // System32 DLL handles returned by `load_system_dll` stay loaded for the process lifetime.
        unsafe {
            Some(Self {
                startup: lookup_symbol(plat, c"MFStartup")?,
                shutdown: lookup_symbol(plat, c"MFShutdown")?,
                create_attributes: lookup_symbol(plat, c"MFCreateAttributes")?,
                enum_device_sources: lookup_symbol(mf, c"MFEnumDeviceSources")?,
            })
        }
    }

    fn create_vidcap_filter(&self) -> Option<IMFAttributes> {
        let mut raw = ptr::null_mut();
        // SAFETY: `MFCreateAttributes` writes one owned `IMFAttributes` pointer into `raw` on success.
        unsafe { (self.create_attributes)(&mut raw, 1) }.ok().ok()?;
        // SAFETY: `raw` is null or an owned `IMFAttributes` COM pointer returned above.
        let attrs = unsafe { IMFAttributes::from_raw_opt(raw) }?;
        // SAFETY: `attrs` is a live `IMFAttributes` store; both GUIDs are static references.
        unsafe {
            attrs.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
        }
        .ok()?;
        Some(attrs)
    }
}

/// RAII guard pairing one successful `MFStartup` call with a matching `MFShutdown` on drop.
struct MfGuard {
    shutdown: MfShutdownFn,
}

impl MfGuard {
    fn startup(api: &CameraMfApi) -> Option<Self> {
        // SAFETY: `MFStartup` is safe to call after COM is initialized and is reference-counted.
        let hr = unsafe { (api.startup)(MF_VERSION, MFSTARTUP_FULL) };
        if hr.is_err() {
            return None;
        }
        Some(Self { shutdown: api.shutdown })
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        // SAFETY: Matches the single successful `MFStartup` call in `MfGuard::startup`; all Media
        // Foundation COM objects are declared after this guard so they release before shutdown.
        let _ = unsafe { (self.shutdown)() };
    }
}

struct CoTaskMemGuard(*mut c_void);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an array buffer allocated by `MFEnumDeviceSources` via COM.
            unsafe { CoTaskMemFree(self.0) };
        }
    }
}

pub(super) fn permission() -> MediaPermission {
    MediaPermission::Granted
}

pub(super) fn request_permission(callback: Box<dyn FnOnce(MediaPermission) + Send>) {
    callback(MediaPermission::Granted);
}

pub(super) fn list_devices() -> Vec<CameraDevice> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    let Some(api) = CameraMfApi::get() else {
        return Vec::new();
    };
    let Some(_mf) = MfGuard::startup(api) else {
        return Vec::new();
    };
    let Some(filter) = api.create_vidcap_filter() else {
        return Vec::new();
    };

    let mut sources: *mut *mut c_void = ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: `filter` is a live `IMFAttributes`; `sources` and `count` are valid out-pointers.
    let hr = unsafe { (api.enum_device_sources)(filter.as_raw(), &mut sources, &mut count) };
    if hr.is_err() || sources.is_null() {
        return Vec::new();
    }
    let _array_guard = CoTaskMemGuard(sources.cast());

    // Wrap every returned `IMFActivate *` before reading attributes so every COM pointer is
    // released even if an early exit or unwind occurs mid-loop.
    let mut activates = Vec::with_capacity(count as usize);
    for idx in 0..count as usize {
        // SAFETY: `MFEnumDeviceSources` wrote `count` `IMFActivate *` slots into `sources`.
        let raw = unsafe { *sources.add(idx) };
        // SAFETY: `raw` is null or an owned `IMFActivate` COM pointer transferred to the caller.
        if let Some(activate) = unsafe { IMFActivate::from_raw_opt(raw) } {
            activates.push(activate);
        }
    }

    let mut devices = Vec::with_capacity(activates.len());
    for activate in &activates {
        // SAFETY: `activate` is a live `IMFActivate` COM instance.
        let id_raw = unsafe {
            activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
        };
        let Some(id) = id_raw
            .ok()
            .map(|s| clean_device_string(&s))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        // SAFETY: `activate` is a live `IMFActivate` COM instance.
        let name = unsafe { activate.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) }
            .unwrap_or_default();
        let is_default = devices.is_empty();
        devices.push(CameraDevice::new(id, name, is_default, CameraPosition::Unknown));
    }
    devices
}
