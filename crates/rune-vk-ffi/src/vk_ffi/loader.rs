//! Direct `libc::dlopen`/`dlsym` Vulkan loader (`DynLib`, `Entry`, `Instance`, `Device`).
//!
//! Every `pub unsafe fn` wrapper on `Entry` / `Instance` forwards directly to the matching Vulkan C
//! entry point and requires the caller to uphold that command's Vulkan specification VUIDs.

#![allow(unsafe_code, non_camel_case_types, clippy::missing_safety_doc)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{self, MaybeUninit};
use core::ptr::{self, NonNull};
use std::ffi::CString;
use std::path::Path;
use std::sync::Arc;

use super::*;

#[inline]
pub(crate) fn vk_ok(r: Result) -> VkResult<()> {
    if r == Result::SUCCESS { Ok(()) } else { Err(r) }
}

/// Two-call Vulkan enumeration loop handling `VK_INCOMPLETE` retries.
pub(crate) unsafe fn enumerate_vec<T: Clone + Default>(
    mut call: impl FnMut(*mut u32, *mut T) -> Result,
) -> VkResult<Vec<T>> {
    loop {
        let mut count = 0u32;
        vk_ok(call(&mut count, ptr::null_mut()))?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut out = vec![T::default(); count as usize];
        let res = call(&mut count, out.as_mut_ptr());
        if res == Result::SUCCESS {
            out.truncate(count as usize);
            return Ok(out);
        }
        if res != Result::INCOMPLETE {
            return Err(res);
        }
    }
}

/// Thin `libc::dlopen`/`dlsym`/`dlclose` wrapper replacing `libloading`.
pub struct DynLib {
    handle: NonNull<c_void>,
}

// SAFETY: POSIX `dlopen` handles are process-global and thread-safe for `dlsym`/`dlclose`.
unsafe impl Send for DynLib {}
// SAFETY: POSIX `dlopen` handles are safe to share across threads for concurrent `dlsym`.
unsafe impl Sync for DynLib {}

impl DynLib {
    /// Opens a shared library by NUL-terminated name/path with `flags`.
    ///
    /// # Safety
    /// Executing the target library's constructors (`.init_array`) must be sound.
    #[must_use]
    pub unsafe fn open(name: &CStr, flags: c_int) -> Option<Self> {
        // SAFETY: `name` is a valid NUL-terminated C string; `flags` are caller-supplied `RTLD_*`.
        let ptr = unsafe { libc::dlopen(name.as_ptr(), flags) };
        NonNull::new(ptr).map(|handle| Self { handle })
    }

    /// Opens a shared library at `path` with `flags`.
    ///
    /// # Safety
    /// Executing the target library's constructors (`.init_array`) must be sound.
    #[must_use]
    pub unsafe fn open_path(path: &Path, flags: c_int) -> Option<Self> {
        let c_path = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: `c_path` is a valid NUL-terminated path and caller guarantees `dlopen` soundness.
        unsafe { Self::open(&c_path, flags) }
    }

    /// Resolves symbol `name` inside this library.
    ///
    /// # Safety
    /// Caller must cast the returned pointer only to the exact ABI signature of `name`.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn open_self() -> Self {
        // SAFETY: `dlopen(NULL, RTLD_LAZY)` opens the current process image handle safely.
        let handle = NonNull::new(unsafe { libc::dlopen(ptr::null(), libc::RTLD_LAZY) })
            .expect("dlopen(NULL) returned null");
        Self { handle }
    }

    pub unsafe fn sym(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: `self.handle` is a live `dlopen` handle and `name` is NUL-terminated.
        let p = unsafe { libc::dlsym(self.handle.as_ptr(), name.as_ptr()) };
        (!p.is_null()).then_some(p)
    }
}

impl Drop for DynLib {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was returned by `libc::dlopen` and is closed exactly once.
        unsafe { libc::dlclose(self.handle.as_ptr()) };
    }
}

/// Enabled instance extensions that gate instance-level entry point resolution.
#[derive(Clone, Copy, Default, Debug)]
pub struct InstanceExtensions {
    pub khr_surface: bool,
    pub khr_get_physical_device_properties2: bool,
    #[cfg(target_os = "linux")]
    pub khr_wayland_surface: bool,
    #[cfg(target_os = "linux")]
    pub khr_xcb_surface: bool,
    #[cfg(target_os = "linux")]
    pub khr_xlib_surface: bool,
    #[cfg(target_os = "android")]
    pub khr_android_surface: bool,
}

impl InstanceExtensions {
    #[must_use]
    pub fn from_enabled(exts: &[&CStr]) -> Self {
        let has = |name: &CStr| exts.contains(&name);
        Self {
            khr_surface: has(KHR_SURFACE_NAME),
            khr_get_physical_device_properties2: has(KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME),
            #[cfg(target_os = "linux")]
            khr_wayland_surface: has(KHR_WAYLAND_SURFACE_NAME),
            #[cfg(target_os = "linux")]
            khr_xcb_surface: has(KHR_XCB_SURFACE_NAME),
            #[cfg(target_os = "linux")]
            khr_xlib_surface: has(KHR_XLIB_SURFACE_NAME),
            #[cfg(target_os = "android")]
            khr_android_surface: has(KHR_ANDROID_SURFACE_NAME),
        }
    }
}

/// Enabled device extensions that gate device-level entry point resolution.
#[derive(Clone, Copy, Default, Debug)]
pub struct DeviceExtensions {
    pub khr_swapchain: bool,
    pub khr_maintenance1: bool,
    pub khr_get_memory_requirements2: bool,
    pub khr_bind_memory2: bool,
    pub khr_sampler_ycbcr_conversion: bool,
    pub khr_timeline_semaphore: bool,
    pub khr_draw_indirect_count: bool,
    pub khr_external_memory_fd: bool,
    pub khr_external_semaphore_fd: bool,
    pub android_external_memory_ahb: bool,
    pub google_display_timing: bool,
}

impl DeviceExtensions {
    #[must_use]
    pub fn from_enabled(exts: &[&CStr]) -> Self {
        let has = |name: &CStr| exts.contains(&name);
        Self {
            khr_swapchain: has(KHR_SWAPCHAIN_NAME),
            khr_maintenance1: has(KHR_MAINTENANCE1_NAME),
            khr_get_memory_requirements2: has(KHR_GET_MEMORY_REQUIREMENTS2_NAME),
            khr_bind_memory2: has(KHR_BIND_MEMORY2_NAME),
            khr_sampler_ycbcr_conversion: has(KHR_SAMPLER_YCBCR_CONVERSION_NAME),
            khr_timeline_semaphore: has(KHR_TIMELINE_SEMAPHORE_NAME),
            khr_draw_indirect_count: has(KHR_DRAW_INDIRECT_COUNT_NAME),
            khr_external_memory_fd: has(KHR_EXTERNAL_MEMORY_FD_NAME),
            khr_external_semaphore_fd: has(KHR_EXTERNAL_SEMAPHORE_FD_NAME),
            android_external_memory_ahb: has(ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_NAME),
            google_display_timing: has(GOOGLE_DISPLAY_TIMING_NAME),
        }
    }
}

macro_rules! load_inst_req {
    ($get:expr, $h:expr, $name:literal, $ty:ty) => {{
        // SAFETY: resolves required Vulkan instance entry point with exact C ABI signature.
        let Some(p) = (unsafe { ($get)($h, $name.as_ptr()) }) else {
            return Err(Result::ERROR_INITIALIZATION_FAILED);
        };
        // SAFETY: `p` was returned by `vkGetInstanceProcAddr` for the matching symbol name.
        unsafe { mem::transmute::<unsafe extern "system" fn(), $ty>(p) }
    }};
}

macro_rules! load_inst_opt {
    ($get:expr, $h:expr, $enabled:expr, $name:literal, $ty:ty) => {{
        if $enabled {
            // SAFETY: caller enabled the command's Vulkan version/extension; exact C ABI signature.
            unsafe { ($get)($h, $name.as_ptr()) }.map(|p| {
                // SAFETY: `p` was returned for `$name` with matching C ABI signature.
                unsafe { mem::transmute::<unsafe extern "system" fn(), $ty>(p) }
            })
        } else {
            None
        }
    }};
}

macro_rules! load_inst_promoted {
    ($get:expr, $h:expr, $core_ok:expr, $core:literal, $khr_ok:expr, $khr:literal, $ty:ty) => {
        load_inst_opt!($get, $h, $core_ok, $core, $ty)
            .or_else(|| load_inst_opt!($get, $h, $khr_ok, $khr, $ty))
    };
}

macro_rules! load_dev_req {
    ($get:expr, $h:expr, $name:literal, $ty:ty) => {{
        // SAFETY: resolves required Vulkan device entry point with exact C ABI signature.
        let p = (unsafe { ($get)($h, $name.as_ptr()) })?;
        // SAFETY: `p` was returned by `vkGetDeviceProcAddr` for the matching symbol name.
        unsafe { mem::transmute::<unsafe extern "system" fn(), $ty>(p) }
    }};
}

macro_rules! load_dev_opt {
    ($get:expr, $h:expr, $enabled:expr, $name:literal, $ty:ty) => {{
        if $enabled {
            // SAFETY: caller enabled the command's Vulkan version/extension; exact C ABI signature.
            unsafe { ($get)($h, $name.as_ptr()) }.map(|p| {
                // SAFETY: `p` was returned for `$name` with matching C ABI signature.
                unsafe { mem::transmute::<unsafe extern "system" fn(), $ty>(p) }
            })
        } else {
            None
        }
    }};
}

macro_rules! load_dev_promoted {
    ($get:expr, $h:expr, $core_ok:expr, $core:literal, $khr_ok:expr, $khr:literal, $ty:ty) => {
        load_dev_opt!($get, $h, $core_ok, $core, $ty)
            .or_else(|| load_dev_opt!($get, $h, $khr_ok, $khr, $ty))
    };
}

/// Global Vulkan loader entry points loaded from `libvulkan.so.1` / `libvulkan.so`.
#[derive(Clone)]
pub struct Entry {
    _lib: Arc<DynLib>,
    get_instance_proc_addr: PFN_vkGetInstanceProcAddr,
    enumerate_instance_version: Option<unsafe extern "system" fn(*mut u32) -> Result>,
    enumerate_instance_extension_properties: PFN_vkEnumerateInstanceExtensionProperties,
    create_instance:
        unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut InstanceHandle) -> Result,
}

impl Entry {
    /// Dynamically loads `libvulkan.so.1` (falling back to `libvulkan.so`) and resolves the 4
    /// global bootstrap functions.
    ///
    /// # Safety
    /// Loading the system Vulkan loader shared library must be sound in this process.
    pub unsafe fn load() -> core::result::Result<Self, String> {
        // Keep `libvulkan` mapped on Linux so `dlclose` cannot unmap loader/ICD code ahead of
        // process-exit `atexit` or TLS destructors (matching direct-driver loading).
        #[cfg(target_os = "linux")]
        let flags = libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NODELETE;
        #[cfg(not(target_os = "linux"))]
        let flags = libc::RTLD_NOW | libc::RTLD_LOCAL;
        // SAFETY: standard system Vulkan loader library names.
        let lib = unsafe { DynLib::open(c"libvulkan.so.1", flags) }
            .or_else(|| {
                // SAFETY: fallback standard Vulkan loader library name.
                unsafe { DynLib::open(c"libvulkan.so", flags) }
            })
            .ok_or_else(|| "could not open libvulkan.so.1 or libvulkan.so".to_owned())?;
        // SAFETY: `vkGetInstanceProcAddr` is the mandatory Vulkan bootstrap symbol.
        let raw_gipa = unsafe { lib.sym(c"vkGetInstanceProcAddr") }
            .ok_or_else(|| "missing vkGetInstanceProcAddr in libvulkan".to_owned())?;
        // SAFETY: `raw_gipa` is `PFN_vkGetInstanceProcAddr`.
        let gipa: PFN_vkGetInstanceProcAddr = unsafe { mem::transmute(raw_gipa) };
        let null = InstanceHandle::null();
        // SAFETY: querying global (null-instance) entry points per Vulkan spec.
        let enum_ver = unsafe { gipa(null, c"vkEnumerateInstanceVersion".as_ptr()) }
            .map(|p| {
            // SAFETY: `vkEnumerateInstanceVersion` matches `fn(*mut u32) -> Result`.
            unsafe { mem::transmute::<_, unsafe extern "system" fn(*mut u32) -> Result>(p) }
        });
        // SAFETY: querying global `vkEnumerateInstanceExtensionProperties` bootstrap symbol.
        let enum_ext_p = unsafe { gipa(null, c"vkEnumerateInstanceExtensionProperties".as_ptr()) }
            .ok_or_else(|| "missing vkEnumerateInstanceExtensionProperties".to_owned())?;
        // SAFETY: querying global `vkCreateInstance` bootstrap symbol.
        let create_inst_p = unsafe { gipa(null, c"vkCreateInstance".as_ptr()) }
            .ok_or_else(|| "missing vkCreateInstance".to_owned())?;
        Ok(Self {
            _lib: Arc::new(lib),
            get_instance_proc_addr: gipa,
            enumerate_instance_version: enum_ver,
            // SAFETY: symbol names match exact C ABI typedefs.
            enumerate_instance_extension_properties: unsafe {
                mem::transmute::<unsafe extern "system" fn(), PFN_vkEnumerateInstanceExtensionProperties>(enum_ext_p)
            },
            // SAFETY: symbol names match exact C ABI typedefs.
            create_instance: unsafe {
                mem::transmute::<
                    unsafe extern "system" fn(),
                    unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut InstanceHandle) -> Result,
                >(create_inst_p)
            },
        })
    }

    #[cfg(test)]
    pub(crate) fn from_raw_for_test(
        lib: Arc<DynLib>,
        get_instance_proc_addr: PFN_vkGetInstanceProcAddr,
        enumerate_instance_extension_properties: PFN_vkEnumerateInstanceExtensionProperties,
        create_instance: unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut InstanceHandle) -> Result,
    ) -> Self {
        Self {
            _lib: lib,
            get_instance_proc_addr,
            enumerate_instance_version: None,
            enumerate_instance_extension_properties,
            create_instance,
        }
    }

    /// Returns the loader's resolved `vkGetInstanceProcAddr` entry point.
    #[inline]
    #[must_use]
    pub const fn get_instance_proc_addr(&self) -> PFN_vkGetInstanceProcAddr {
        self.get_instance_proc_addr
    }

    /// Queries the loader's Vulkan instance API version (`Ok(None)` on Vulkan 1.0 loaders).
    ///
    /// # Safety
    /// Loader must remain live across the call.
    pub unsafe fn try_enumerate_instance_version(&self) -> VkResult<Option<u32>> {
        let Some(f) = self.enumerate_instance_version else { return Ok(None); };
        let mut ver = 0u32;
        // SAFETY: `ver` is a valid writable `u32` out-pointer.
        vk_ok(unsafe { f(&mut ver) })?;
        Ok(Some(ver))
    }

    /// Enumerates global instance extensions.
    ///
    /// # Safety
    /// `layer` (if `Some`) must be a valid NUL-terminated layer name.
    pub unsafe fn enumerate_instance_extension_properties(
        &self,
        layer: Option<&CStr>,
    ) -> VkResult<Vec<ExtensionProperties>> {
        let lp = layer.map_or(ptr::null(), CStr::as_ptr);
        // SAFETY: two-call Vulkan enumeration with valid buffer pointers.
        unsafe { enumerate_vec(|c, p| (self.enumerate_instance_extension_properties)(lp, c, p)) }
    }

    /// Loads the 23 instance-level function pointers for an existing `VkInstance` handle.
    ///
    /// Does not destroy `handle` if loading fails.
    ///
    /// # Safety
    /// `handle` must be a live, non-null `VkInstance` created through this loader with at least
    /// `api_version` and every extension marked enabled in `exts`.
    pub unsafe fn load_instance(
        &self,
        handle: InstanceHandle,
        api_version: u32,
        exts: InstanceExtensions,
    ) -> VkResult<Instance> {
        if handle.is_null() {
            return Err(Result::ERROR_INITIALIZATION_FAILED);
        }
        // SAFETY: caller guarantees `handle` is live with `api_version` and `exts`.
        unsafe {
            Instance::load(Arc::clone(&self._lib), self.get_instance_proc_addr, handle, api_version, exts)
        }
    }

    /// Creates a Vulkan instance via `create` and loads its 23 instance-level function pointers,
    /// destroying the returned handle if function-table loading fails.
    ///
    /// # Safety
    /// `info` and all structs/strings reachable from it must remain valid during `create`. On
    /// `Ok(handle)`, `create` must return a newly created `VkInstance` compatible with `info`,
    /// `api_version`, and `exts`, allocated with the default (`NULL`) allocator and owned
    /// exclusively by the caller.
    pub unsafe fn create_instance_with(
        &self,
        info: &InstanceCreateInfo,
        api_version: u32,
        exts: InstanceExtensions,
        create: impl FnOnce(PFN_vkGetInstanceProcAddr, &InstanceCreateInfo) -> VkResult<InstanceHandle>,
    ) -> VkResult<Instance> {
        let handle = create(self.get_instance_proc_addr, info)?;
        if handle.is_null() {
            return Err(Result::ERROR_INITIALIZATION_FAILED);
        }
        // SAFETY: `handle` was just created by `create` with `api_version` and `exts`.
        match unsafe { self.load_instance(handle, api_version, exts) } {
            Ok(inst) => Ok(inst),
            Err(e) => {
                // SAFETY: resolving `vkDestroyInstance` to clean up `handle` on load failure.
                if let Some(p) = unsafe { (self.get_instance_proc_addr)(handle, c"vkDestroyInstance".as_ptr()) } {
                    // SAFETY: `p` is `vkDestroyInstance` for the just-created `handle`.
                    let destroy: unsafe extern "system" fn(InstanceHandle, *const c_void) =
                        unsafe { mem::transmute(p) };
                    // SAFETY: `handle` has no live child objects.
                    unsafe { destroy(handle, ptr::null()) };
                }
                Err(e)
            }
        }
    }

    /// Creates a Vulkan instance and loads its 23 instance-level function pointers.
    ///
    /// # Safety
    /// `info` and all structs/strings reachable from it must remain valid during `vkCreateInstance`.
    pub unsafe fn create_instance(
        &self,
        info: &InstanceCreateInfo,
        api_version: u32,
        exts: InstanceExtensions,
    ) -> VkResult<Instance> {
        // SAFETY: `info` stays valid across `vkCreateInstance`, which returns a fresh owned handle.
        unsafe {
            self.create_instance_with(info, api_version, exts, |_, ci| {
                let mut handle = InstanceHandle::null();
                vk_ok((self.create_instance)(ci, ptr::null(), &mut handle))?;
                Ok(handle)
            })
        }
    }
}

/// Loaded Vulkan instance handle + 23 resolved instance/props2/surface function pointers.
///
/// Retains an `Arc<DynLib>` so cloned tables cannot outlive `libvulkan`.
#[derive(Clone)]
pub struct Instance {
    _lib: Arc<DynLib>,
    handle: InstanceHandle,
    destroy_instance: unsafe extern "system" fn(InstanceHandle, *const c_void),
    get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    enumerate_physical_devices:
        unsafe extern "system" fn(InstanceHandle, *mut u32, *mut PhysicalDevice) -> Result,
    get_physical_device_properties:
        unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties),
    get_physical_device_features:
        unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceFeatures),
    get_physical_device_memory_properties:
        unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceMemoryProperties),
    get_physical_device_queue_family_properties:
        unsafe extern "system" fn(PhysicalDevice, *mut u32, *mut QueueFamilyProperties),
    enumerate_device_extension_properties:
        unsafe extern "system" fn(PhysicalDevice, *const c_char, *mut u32, *mut ExtensionProperties) -> Result,
    create_device:
        unsafe extern "system" fn(PhysicalDevice, *const DeviceCreateInfo, *const c_void, *mut DeviceHandle) -> Result,
    get_physical_device_features2:
        Option<unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceFeatures2)>,
    get_physical_device_properties2:
        Option<unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties2)>,
    get_physical_device_properties2_khr:
        Option<unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties2)>,
    get_physical_device_format_properties2:
        Option<unsafe extern "system" fn(PhysicalDevice, Format, *mut FormatProperties2)>,
    get_physical_device_image_format_properties2: Option<
        unsafe extern "system" fn(PhysicalDevice, *const PhysicalDeviceImageFormatInfo2, *mut ImageFormatProperties2) -> Result,
    >,
    destroy_surface_khr: Option<unsafe extern "system" fn(InstanceHandle, SurfaceKHR, *const c_void)>,
    get_surface_support_khr:
        Option<unsafe extern "system" fn(PhysicalDevice, u32, SurfaceKHR, *mut Bool32) -> Result>,
    get_surface_capabilities_khr:
        Option<unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut SurfaceCapabilitiesKHR) -> Result>,
    get_surface_formats_khr:
        Option<unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut SurfaceFormatKHR) -> Result>,
    get_surface_present_modes_khr:
        Option<unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut PresentModeKHR) -> Result>,
    #[cfg(target_os = "linux")]
    create_wayland_surface_khr: Option<
        unsafe extern "system" fn(InstanceHandle, *const WaylandSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result,
    >,
    #[cfg(target_os = "linux")]
    create_xcb_surface_khr: Option<
        unsafe extern "system" fn(InstanceHandle, *const XcbSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result,
    >,
    #[cfg(target_os = "linux")]
    create_xlib_surface_khr: Option<
        unsafe extern "system" fn(InstanceHandle, *const XlibSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result,
    >,
    #[cfg(target_os = "android")]
    create_android_surface_khr: Option<
        unsafe extern "system" fn(InstanceHandle, *const AndroidSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result,
    >,
}

impl Instance {
    pub(crate) unsafe fn load(
        lib: Arc<DynLib>,
        gipa: PFN_vkGetInstanceProcAddr,
        h: InstanceHandle,
        api_version: u32,
        exts: InstanceExtensions,
    ) -> VkResult<Self> {
        let core11 = api_version >= API_VERSION_1_1;
        let p2_ext = exts.khr_get_physical_device_properties2;
        let surf = exts.khr_surface;
        let p2_khr = load_inst_opt!(gipa, h, p2_ext, c"vkGetPhysicalDeviceProperties2KHR", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties2));
        Ok(Self {
            _lib: lib,
            handle: h,
            destroy_instance: load_inst_req!(gipa, h, c"vkDestroyInstance", unsafe extern "system" fn(InstanceHandle, *const c_void)),
            get_device_proc_addr: load_inst_req!(gipa, h, c"vkGetDeviceProcAddr", PFN_vkGetDeviceProcAddr),
            enumerate_physical_devices: load_inst_req!(gipa, h, c"vkEnumeratePhysicalDevices", unsafe extern "system" fn(InstanceHandle, *mut u32, *mut PhysicalDevice) -> Result),
            get_physical_device_properties: load_inst_req!(gipa, h, c"vkGetPhysicalDeviceProperties", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties)),
            get_physical_device_features: load_inst_req!(gipa, h, c"vkGetPhysicalDeviceFeatures", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceFeatures)),
            get_physical_device_memory_properties: load_inst_req!(gipa, h, c"vkGetPhysicalDeviceMemoryProperties", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceMemoryProperties)),
            get_physical_device_queue_family_properties: load_inst_req!(gipa, h, c"vkGetPhysicalDeviceQueueFamilyProperties", unsafe extern "system" fn(PhysicalDevice, *mut u32, *mut QueueFamilyProperties)),
            enumerate_device_extension_properties: load_inst_req!(gipa, h, c"vkEnumerateDeviceExtensionProperties", unsafe extern "system" fn(PhysicalDevice, *const c_char, *mut u32, *mut ExtensionProperties) -> Result),
            create_device: load_inst_req!(gipa, h, c"vkCreateDevice", unsafe extern "system" fn(PhysicalDevice, *const DeviceCreateInfo, *const c_void, *mut DeviceHandle) -> Result),
            get_physical_device_features2: load_inst_promoted!(gipa, h, core11, c"vkGetPhysicalDeviceFeatures2", p2_ext, c"vkGetPhysicalDeviceFeatures2KHR", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceFeatures2)),
            get_physical_device_properties2: load_inst_opt!(gipa, h, core11, c"vkGetPhysicalDeviceProperties2", unsafe extern "system" fn(PhysicalDevice, *mut PhysicalDeviceProperties2)).or(p2_khr),
            get_physical_device_properties2_khr: p2_khr,
            get_physical_device_format_properties2: load_inst_promoted!(gipa, h, core11, c"vkGetPhysicalDeviceFormatProperties2", p2_ext, c"vkGetPhysicalDeviceFormatProperties2KHR", unsafe extern "system" fn(PhysicalDevice, Format, *mut FormatProperties2)),
            get_physical_device_image_format_properties2: load_inst_promoted!(gipa, h, core11, c"vkGetPhysicalDeviceImageFormatProperties2", p2_ext, c"vkGetPhysicalDeviceImageFormatProperties2KHR", unsafe extern "system" fn(PhysicalDevice, *const PhysicalDeviceImageFormatInfo2, *mut ImageFormatProperties2) -> Result),
            destroy_surface_khr: load_inst_opt!(gipa, h, surf, c"vkDestroySurfaceKHR", unsafe extern "system" fn(InstanceHandle, SurfaceKHR, *const c_void)),
            get_surface_support_khr: load_inst_opt!(gipa, h, surf, c"vkGetPhysicalDeviceSurfaceSupportKHR", unsafe extern "system" fn(PhysicalDevice, u32, SurfaceKHR, *mut Bool32) -> Result),
            get_surface_capabilities_khr: load_inst_opt!(gipa, h, surf, c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR", unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut SurfaceCapabilitiesKHR) -> Result),
            get_surface_formats_khr: load_inst_opt!(gipa, h, surf, c"vkGetPhysicalDeviceSurfaceFormatsKHR", unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut SurfaceFormatKHR) -> Result),
            get_surface_present_modes_khr: load_inst_opt!(gipa, h, surf, c"vkGetPhysicalDeviceSurfacePresentModesKHR", unsafe extern "system" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut PresentModeKHR) -> Result),
            #[cfg(target_os = "linux")]
            create_wayland_surface_khr: load_inst_opt!(gipa, h, surf && exts.khr_wayland_surface, c"vkCreateWaylandSurfaceKHR", unsafe extern "system" fn(InstanceHandle, *const WaylandSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result),
            #[cfg(target_os = "linux")]
            create_xcb_surface_khr: load_inst_opt!(gipa, h, surf && exts.khr_xcb_surface, c"vkCreateXcbSurfaceKHR", unsafe extern "system" fn(InstanceHandle, *const XcbSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result),
            #[cfg(target_os = "linux")]
            create_xlib_surface_khr: load_inst_opt!(gipa, h, surf && exts.khr_xlib_surface, c"vkCreateXlibSurfaceKHR", unsafe extern "system" fn(InstanceHandle, *const XlibSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result),
            #[cfg(target_os = "android")]
            create_android_surface_khr: load_inst_opt!(gipa, h, surf && exts.khr_android_surface, c"vkCreateAndroidSurfaceKHR", unsafe extern "system" fn(InstanceHandle, *const AndroidSurfaceCreateInfoKHR, *const c_void, *mut SurfaceKHR) -> Result),
        })
    }

    #[inline] #[must_use] pub const fn handle(&self) -> InstanceHandle { self.handle }
    #[inline] #[must_use] pub const fn has_surface(&self) -> bool { self.destroy_surface_khr.is_some() }
    #[inline] #[must_use] pub const fn has_props2(&self) -> bool { self.get_physical_device_features2.is_some() }
    #[inline] #[must_use] pub const fn has_props2_khr(&self) -> bool { self.get_physical_device_properties2_khr.is_some() }

    pub unsafe fn destroy_instance(&self) {
        // SAFETY: caller guarantees no child objects remain live on `self.handle`.
        unsafe { (self.destroy_instance)(self.handle, ptr::null()) };
    }

    pub unsafe fn enumerate_physical_devices(&self) -> VkResult<Vec<PhysicalDevice>> {
        // SAFETY: `self.handle` is a live `VkInstance`.
        unsafe { enumerate_vec(|c, p| (self.enumerate_physical_devices)(self.handle, c, p)) }
    }

    pub unsafe fn get_physical_device_properties(&self, phd: PhysicalDevice) -> PhysicalDeviceProperties {
        let mut out = MaybeUninit::<PhysicalDeviceProperties>::zeroed();
        // SAFETY: `phd` belongs to `self.handle` and `out` is writable.
        unsafe { (self.get_physical_device_properties)(phd, out.as_mut_ptr()); out.assume_init() }
    }

    pub unsafe fn get_physical_device_features(&self, phd: PhysicalDevice) -> PhysicalDeviceFeatures {
        let mut out = MaybeUninit::<PhysicalDeviceFeatures>::zeroed();
        // SAFETY: `phd` belongs to `self.handle` and `out` is writable.
        unsafe { (self.get_physical_device_features)(phd, out.as_mut_ptr()); out.assume_init() }
    }

    pub unsafe fn get_physical_device_memory_properties(&self, phd: PhysicalDevice) -> PhysicalDeviceMemoryProperties {
        let mut out = MaybeUninit::<PhysicalDeviceMemoryProperties>::zeroed();
        // SAFETY: `phd` belongs to `self.handle` and `out` is writable.
        unsafe { (self.get_physical_device_memory_properties)(phd, out.as_mut_ptr()); out.assume_init() }
    }

    pub unsafe fn get_physical_device_queue_family_properties(&self, phd: PhysicalDevice) -> Vec<QueueFamilyProperties> {
        let mut count = 0u32;
        // SAFETY: two-call query on valid `phd`.
        unsafe { (self.get_physical_device_queue_family_properties)(phd, &mut count, ptr::null_mut()) };
        let mut out = vec![QueueFamilyProperties::default(); count as usize];
        if count > 0 {
            // SAFETY: `out` has capacity `count`.
            unsafe { (self.get_physical_device_queue_family_properties)(phd, &mut count, out.as_mut_ptr()) };
            out.truncate(count as usize);
        }
        out
    }

    pub unsafe fn enumerate_device_extension_properties(&self, phd: PhysicalDevice) -> VkResult<Vec<ExtensionProperties>> {
        // SAFETY: `phd` belongs to `self.handle`.
        unsafe { enumerate_vec(|c, p| (self.enumerate_device_extension_properties)(phd, ptr::null(), c, p)) }
    }

    /// Loads the device-level function pointers for an existing `VkDevice` handle.
    ///
    /// Does not destroy `handle` if loading fails.
    ///
    /// # Safety
    /// `handle` must be a live, non-null `VkDevice` created from a physical device of this
    /// instance with at least `api_version` and every extension marked enabled in `exts`.
    pub unsafe fn load_device(
        &self,
        handle: DeviceHandle,
        api_version: u32,
        exts: DeviceExtensions,
    ) -> VkResult<Device> {
        if handle.is_null() {
            return Err(Result::ERROR_INITIALIZATION_FAILED);
        }
        // SAFETY: caller guarantees `handle` is live with `api_version` and `exts`.
        unsafe {
            Device::load(Arc::clone(&self._lib), self.get_device_proc_addr, handle, api_version, exts)
        }
        .ok_or(Result::ERROR_INITIALIZATION_FAILED)
    }

    /// Creates a Vulkan logical device via `create` and loads its device-level function pointers,
    /// destroying the returned handle if function-table loading fails.
    ///
    /// # Safety
    /// `phd` must belong to this instance and `info` (plus its `p_next` chain and strings) must
    /// remain valid during `create`. On `Ok(handle)`, `create` must return a newly created
    /// `VkDevice` compatible with `phd`, `info`, `api_version`, and `exts`, allocated with the
    /// default (`NULL`) allocator and owned exclusively by the caller.
    pub unsafe fn create_device_with(
        &self,
        phd: PhysicalDevice,
        info: &DeviceCreateInfo,
        api_version: u32,
        exts: DeviceExtensions,
        create: impl FnOnce(PhysicalDevice, &DeviceCreateInfo) -> VkResult<DeviceHandle>,
    ) -> VkResult<Device> {
        let dev = create(phd, info)?;
        if dev.is_null() {
            return Err(Result::ERROR_INITIALIZATION_FAILED);
        }
        // SAFETY: `dev` was just created by `create` with `api_version` and `exts`.
        match unsafe { self.load_device(dev, api_version, exts) } {
            Ok(loaded) => Ok(loaded),
            Err(e) => {
                // SAFETY: resolving `vkDestroyDevice` to clean up `dev` on load failure.
                if let Some(p) = unsafe { (self.get_device_proc_addr)(dev, c"vkDestroyDevice".as_ptr()) } {
                    // SAFETY: `p` is `vkDestroyDevice` for the just-created `dev`.
                    let destroy: unsafe extern "system" fn(DeviceHandle, *const c_void) =
                        unsafe { mem::transmute(p) };
                    // SAFETY: `dev` has no live child objects.
                    unsafe { destroy(dev, ptr::null()) };
                }
                Err(e)
            }
        }
    }

    pub unsafe fn create_device(
        &self,
        phd: PhysicalDevice,
        info: &DeviceCreateInfo,
        api_version: u32,
        exts: DeviceExtensions,
    ) -> VkResult<Device> {
        // SAFETY: `phd` and `info` stay valid across `vkCreateDevice`, returning a fresh handle.
        unsafe {
            self.create_device_with(phd, info, api_version, exts, |p, ci| {
                let mut dev = DeviceHandle::null();
                vk_ok((self.create_device)(p, ci, ptr::null(), &mut dev))?;
                Ok(dev)
            })
        }
    }

    pub unsafe fn get_physical_device_features2(&self, phd: PhysicalDevice, features: &mut PhysicalDeviceFeatures2) {
        if let Some(f) = self.get_physical_device_features2 {
            // SAFETY: caller guarantees valid `p_next` chain on `features`.
            unsafe { f(phd, features) };
        }
    }

    pub unsafe fn get_physical_device_properties2(&self, phd: PhysicalDevice, props: &mut PhysicalDeviceProperties2) {
        if let Some(f) = self.get_physical_device_properties2 {
            // SAFETY: caller guarantees valid `p_next` chain on `props`.
            unsafe { f(phd, props) };
        }
    }

    pub unsafe fn get_physical_device_properties2_khr(&self, phd: PhysicalDevice, props: &mut PhysicalDeviceProperties2) {
        if let Some(f) = self.get_physical_device_properties2_khr {
            // SAFETY: caller guarantees valid `p_next` chain on `props`.
            unsafe { f(phd, props) };
        }
    }

    pub unsafe fn get_physical_device_format_properties2(&self, phd: PhysicalDevice, format: Format, props: &mut FormatProperties2) {
        if let Some(f) = self.get_physical_device_format_properties2 {
            // SAFETY: caller guarantees valid `p_next` chain on `props`.
            unsafe { f(phd, format, props) };
        }
    }

    pub unsafe fn get_physical_device_image_format_properties2(
        &self,
        phd: PhysicalDevice,
        info: &PhysicalDeviceImageFormatInfo2,
        props: &mut ImageFormatProperties2,
    ) -> VkResult<()> {
        let Some(f) = self.get_physical_device_image_format_properties2 else {
            return Err(Result::ERROR_EXTENSION_NOT_PRESENT);
        };
        // SAFETY: `info` and `props` have valid `p_next` chains on stack.
        vk_ok(unsafe { f(phd, info, props) })
    }

    pub unsafe fn destroy_surface(&self, surface: SurfaceKHR) {
        if let Some(f) = self.destroy_surface_khr {
            // SAFETY: caller guarantees no live swapchains reference `surface`.
            unsafe { f(self.handle, surface, ptr::null()) };
        }
    }

    pub unsafe fn get_physical_device_surface_support(&self, phd: PhysicalDevice, family: u32, surface: SurfaceKHR) -> VkResult<bool> {
        let Some(f) = self.get_surface_support_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut supported = FALSE;
        // SAFETY: `phd` and `surface` belong to `self.handle`.
        vk_ok(unsafe { f(phd, family, surface, &mut supported) })?;
        Ok(supported == TRUE)
    }

    pub unsafe fn get_physical_device_surface_capabilities(&self, phd: PhysicalDevice, surface: SurfaceKHR) -> VkResult<SurfaceCapabilitiesKHR> {
        let Some(f) = self.get_surface_capabilities_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut out = MaybeUninit::<SurfaceCapabilitiesKHR>::zeroed();
        // SAFETY: `phd` and `surface` belong to `self.handle`.
        vk_ok(unsafe { f(phd, surface, out.as_mut_ptr()) })?;
        // SAFETY: driver populated `out` on `VK_SUCCESS`.
        Ok(unsafe { out.assume_init() })
    }

    pub unsafe fn get_physical_device_surface_formats(&self, phd: PhysicalDevice, surface: SurfaceKHR) -> VkResult<Vec<SurfaceFormatKHR>> {
        let Some(f) = self.get_surface_formats_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `phd` and `surface` belong to `self.handle`.
        unsafe { enumerate_vec(|c, p| f(phd, surface, c, p)) }
    }

    pub unsafe fn get_physical_device_surface_present_modes(&self, phd: PhysicalDevice, surface: SurfaceKHR) -> VkResult<Vec<PresentModeKHR>> {
        let Some(f) = self.get_surface_present_modes_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `phd` and `surface` belong to `self.handle`.
        unsafe { enumerate_vec(|c, p| f(phd, surface, c, p)) }
    }

    #[cfg(target_os = "linux")]
    pub unsafe fn create_wayland_surface(&self, info: &WaylandSurfaceCreateInfoKHR) -> VkResult<SurfaceKHR> {
        let Some(f) = self.create_wayland_surface_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut s = SurfaceKHR::null();
        // SAFETY: caller guarantees live Wayland display/surface pointers in `info`.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut s) })?;
        Ok(s)
    }

    #[cfg(target_os = "linux")]
    pub unsafe fn create_xcb_surface(&self, info: &XcbSurfaceCreateInfoKHR) -> VkResult<SurfaceKHR> {
        let Some(f) = self.create_xcb_surface_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut s = SurfaceKHR::null();
        // SAFETY: caller guarantees live XCB connection/window handles in `info`.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut s) })?;
        Ok(s)
    }

    #[cfg(target_os = "linux")]
    pub unsafe fn create_xlib_surface(&self, info: &XlibSurfaceCreateInfoKHR) -> VkResult<SurfaceKHR> {
        let Some(f) = self.create_xlib_surface_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut s = SurfaceKHR::null();
        // SAFETY: caller guarantees live Xlib Display/Window handles in `info`.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut s) })?;
        Ok(s)
    }

    #[cfg(target_os = "android")]
    pub unsafe fn create_android_surface(&self, info: &AndroidSurfaceCreateInfoKHR) -> VkResult<SurfaceKHR> {
        let Some(f) = self.create_android_surface_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut s = SurfaceKHR::null();
        // SAFETY: caller guarantees live `ANativeWindow*` in `info`.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut s) })?;
        Ok(s)
    }
}

pub(crate) use {load_dev_opt, load_dev_promoted, load_dev_req};
pub use super::device_fns::Device;
