//! Direct Vulkan instance, `VK_LUNARG_direct_driver_loading` (Linux), and physical device
//! adapter discovery.
//!
//! Preserves Rune's hybrid-GPU power-saving direct driver loading (`EXCLUSIVE` mode,
//! `dlopen(..., RTLD_LAZY | RTLD_LOCAL | RTLD_NODELETE)`, ICD interface v7 validation, and
//! direct extension enumeration without triggering Vulkan-Loader's `loader_preload_icds`).

use core::ffi::{CStr, c_char};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;

use super::vk_ffi as vk;

use super::VulkanError;
use super::device::VulkanDevice;
use super::sync::VulkanQueue;
use super::surface::VulkanSurface;
use crate::types::{
    AdapterInfo, Backend, DeviceDescriptor, DeviceType, Features, InstanceFlags, Label, Limits,
    PowerPreference, PresentationTimestamp, TextureFormat, TextureFormatFeatures,
};

#[cfg(target_os = "linux")]
mod direct_drivers {
    use core::cell::RefCell;

    use core::ptr;
    use std::path::PathBuf;

    use crate::vulkan::VulkanError;
    use crate::vulkan::vk_ffi as vk;

    const MAX_DRIVER_EXTENSIONS: u32 = 4096;

    std::thread_local! {
        static PATHS: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
    }

    struct Guard(Option<Vec<PathBuf>>);

    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            PATHS.with(|cell| {
                *cell.borrow_mut() = prev;
            });
        }
    }

    pub(super) fn with<R>(paths: Vec<PathBuf>, f: impl FnOnce() -> R) -> R {
        let prev = PATHS.with(|cell| cell.borrow_mut().replace(paths));
        let _guard = Guard(prev);
        f()
    }

    pub(super) fn active_paths() -> Option<Vec<PathBuf>> {
        PATHS.with(|cell| cell.borrow().clone())
    }

    pub(super) struct LoadedDirectDrivers {
        pub(super) libraries: Vec<vk::DynLib>,
        pub(super) infos: Vec<vk::DirectDriverLoadingInfoLUNARG>,
        pub(super) extensions: Vec<vk::ExtensionProperties>,
    }

    /// Loads candidate ICD libraries with `RTLD_LAZY | RTLD_LOCAL | RTLD_NODELETE`, verifies ICD
    /// interface v7 entry points, and queries each driver's instance extensions directly without
    /// invoking `vkEnumerateInstanceExtensionProperties(NULL, ...)` on the loader.
    pub(super) unsafe fn load(paths: &[PathBuf]) -> Result<LoadedDirectDrivers, VulkanError> {
        let mut libraries = Vec::new();
        let mut infos = Vec::new();
        let mut extensions = Vec::new();

        for path in paths {
            // SAFETY: `RTLD_LAZY | RTLD_LOCAL | RTLD_NODELETE` matches Vulkan-Loader while
            // preventing `dlclose` from unmapping driver code or running `.fini_array` while
            // another thread or the loader could still call into it.
            let Some(lib) = (unsafe {
                vk::DynLib::open_path(path, libc::RTLD_LAZY | libc::RTLD_LOCAL | libc::RTLD_NODELETE)
            }) else {
                continue;
            };

            // SAFETY: resolves standard Vulkan ICD symbol `vk_icdGetInstanceProcAddr`.
            let Some(raw_sym) = (unsafe { lib.sym(c"vk_icdGetInstanceProcAddr") }) else {
                continue;
            };
            // SAFETY: `vk_icdGetInstanceProcAddr` matches `PFN_vkGetInstanceProcAddr`.
            let get_proc: vk::PFN_vkGetInstanceProcAddr = unsafe { core::mem::transmute(raw_sym) };

            let null = vk::InstanceHandle::null();
            // SAFETY: querying null-instance ICD v7 bootstrap entry points per Vulkan ICD spec.
            let has_negotiate =
                unsafe { get_proc(null, c"vk_icdNegotiateLoaderICDInterfaceVersion".as_ptr()) }.is_some();
            // SAFETY: querying null-instance `vkCreateInstance` symbol.
            let has_create = unsafe { get_proc(null, c"vkCreateInstance".as_ptr()) }.is_some();
            // SAFETY: querying null-instance `vkEnumerateInstanceExtensionProperties` symbol.
            let enum_ext_raw =
                unsafe { get_proc(null, c"vkEnumerateInstanceExtensionProperties".as_ptr()) };
            let (true, true, Some(enum_ext_fn)) = (has_negotiate, has_create, enum_ext_raw) else {
                continue;
            };

            // SAFETY: `enum_ext_fn` was returned for `vkEnumerateInstanceExtensionProperties`.
            let enum_ext: vk::PFN_vkEnumerateInstanceExtensionProperties =
                unsafe { core::mem::transmute(enum_ext_fn) };

            let mut count = 0u32;
            // SAFETY: standard two-call Vulkan extension enumeration with null layer name.
            let res = unsafe { enum_ext(ptr::null(), &mut count, ptr::null_mut()) };
            if res != vk::Result::SUCCESS || count > MAX_DRIVER_EXTENSIONS {
                continue;
            }
            let mut driver_exts = if count > 0 {
                let mut buf = vec![vk::ExtensionProperties::default(); count as usize];
                // SAFETY: `buf` has capacity `count` for `vkEnumerateInstanceExtensionProperties`.
                let res = unsafe { enum_ext(ptr::null(), &mut count, buf.as_mut_ptr()) };
                if res != vk::Result::SUCCESS && res != vk::Result::INCOMPLETE {
                    continue;
                }
                buf.truncate(count as usize);
                buf
            } else {
                Vec::new()
            };

            extensions.append(&mut driver_exts);
            infos.push(vk::DirectDriverLoadingInfoLUNARG {
                pfn_get_instance_proc_addr: Some(get_proc),
                ..Default::default()
            });
            libraries.push(lib);
        }

        if infos.is_empty() {
            return Err(VulkanError::Loader(
                "no direct Vulkan driver loaded with ICD interface v7".into(),
            ));
        }

        Ok(LoadedDirectDrivers {
            libraries,
            infos,
            extensions,
        })
    }
}

/// Scopes `VK_LUNARG_direct_driver_loading` (exclusive mode) to `paths` for any `VulkanInstance`
/// created on the current thread during `f`, restoring any previous scope on return or unwind.
#[cfg(target_os = "linux")]
pub fn with_direct_drivers<R>(paths: Vec<PathBuf>, f: impl FnOnce() -> R) -> R {
    direct_drivers::with(paths, f)
}

#[cfg(not(target_os = "linux"))]
pub fn with_direct_drivers<R>(_paths: Vec<PathBuf>, f: impl FnOnce() -> R) -> R {
    f()
}

/// Shared Vulkan instance state kept alive by adapters, surfaces, and devices.
///
/// Field drop order is significant: `Drop::drop` calls `vkDestroyInstance` first, then
/// `_direct_drivers` and `_keep_alive` drop before `entry` (`libvulkan.so`).
pub struct VulkanInstanceShared {
    pub raw: vk::Instance,
    pub api_version: u32,
    pub flags: InstanceFlags,
    pub enabled_extensions: Vec<&'static CStr>,
    pub(crate) owns_raw: bool,
    pub(crate) wayland_surface_cache: super::surface_cache::WaylandSurfaceCache,
    #[cfg(target_os = "linux")]
    pub(crate) _direct_drivers: Vec<vk::DynLib>,
    pub(crate) _keep_alive: Option<Box<dyn core::any::Any + Send + Sync>>,
    pub entry: vk::Entry,
}

impl Drop for VulkanInstanceShared {
    fn drop(&mut self) {
        // SAFETY: all child `VkSurfaceKHR` and `VkDevice` handles hold `Arc<VulkanInstanceShared>`,
        // so by the time this drops no child objects remain live; adopted instances stay caller-owned.
        if self.owns_raw { unsafe { self.raw.destroy_instance() }; }
    }
}

/// Direct static Vulkan instance handle.
#[derive(Clone)]
pub struct VulkanInstance {
    pub(crate) shared: Arc<VulkanInstanceShared>,
}

impl VulkanInstance {
    /// Loads `libvulkan` and creates a Vulkan instance.
    pub fn new(flags: InstanceFlags) -> Result<Self, VulkanError> {
        // SAFETY: delegates directly to `Entry::create_instance` with Rune's `InstanceCreateInfo`.
        unsafe {
            Self::new_with_create_inner(flags, vk::API_VERSION_1_3, None, |entry, info, ver, exts| {
                entry.create_instance(info, ver, exts)
            })
        }
    }

    pub(crate) unsafe fn new_with_create_inner(
        flags: InstanceFlags,
        max_api_version: u32,
        keep_alive: Option<Box<dyn core::any::Any + Send + Sync>>,
        create: impl FnOnce(&vk::Entry, &vk::InstanceCreateInfo, u32, vk::InstanceExtensions) -> vk::VkResult<vk::Instance>,
    ) -> Result<Self, VulkanError> {
        if max_api_version < vk::API_VERSION_1_0 {
            return Err(VulkanError::InvalidArgument("max_api_version must be at least Vulkan 1.0"));
        }
        // SAFETY: loads the platform Vulkan loader (`libvulkan.so.1` / `libvulkan.so`).
        let entry = unsafe { vk::Entry::load() }
            .map_err(|e| VulkanError::Loader(format!("failed to load Vulkan loader: {e}")))?;

        // SAFETY: queries loader-supported instance API version (defaults to 1.0 if absent).
        let loader_version = unsafe { entry.try_enumerate_instance_version() }
            .map_err(|e| VulkanError::from_vk("vkEnumerateInstanceVersion", e))?
            .unwrap_or(vk::API_VERSION_1_0);
        let api_version = loader_version.min(vk::API_VERSION_1_3).min(max_api_version);

        #[cfg(target_os = "linux")]
        let direct_drivers = if !flags.intersects(
            InstanceFlags::DEBUG | InstanceFlags::VALIDATION | InstanceFlags::GPU_BASED_VALIDATION,
        ) {
            match direct_drivers::active_paths() {
                Some(paths) if !paths.is_empty() => {
                    // SAFETY: candidate ICD paths provided by caller via `with_direct_drivers`.
                    Some(unsafe { direct_drivers::load(&paths) }?)
                }
                _ => None,
            }
        } else {
            None
        };

        #[cfg(target_os = "linux")]
        let extensions = if let Some(loaded) = direct_drivers.as_ref() {
            let mut exts = filter_desired_instance_extensions(&loaded.extensions, api_version, flags);
            exts.push(vk::LUNARG_DIRECT_DRIVER_LOADING_NAME);
            exts
        } else {
            let avail = enumerate_instance_extensions(&entry)?;
            filter_desired_instance_extensions(&avail, api_version, flags)
        };
        #[cfg(not(target_os = "linux"))]
        let extensions = {
            let avail = enumerate_instance_extensions(&entry)?;
            filter_desired_instance_extensions(&avail, api_version, flags)
        };

        let ext_ptrs: Vec<*const c_char> = extensions.iter().map(|c| c.as_ptr()).collect();
        let app_info = vk::ApplicationInfo {
            p_application_name: c"Rune".as_ptr(),
            p_engine_name: c"rune-gpu".as_ptr(),
            api_version,
            ..Default::default()
        };

        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut create_info = vk::InstanceCreateInfo {
            p_application_info: &app_info,
            enabled_extension_count: ext_ptrs.len() as u32,
            pp_enabled_extension_names: ext_ptrs.as_ptr(),
            ..Default::default()
        };

        #[cfg(target_os = "linux")]
        let mut direct_driver_list = direct_drivers.as_ref().map(|loaded| {
            vk::DirectDriverLoadingListLUNARG {
                mode: vk::DirectDriverLoadingModeLUNARG::EXCLUSIVE,
                driver_count: loaded.infos.len() as u32,
                p_drivers: loaded.infos.as_ptr(),
                ..Default::default()
            }
        });
        #[cfg(target_os = "linux")]
        if let Some(list) = direct_driver_list.as_mut() {
            // SAFETY: both structs have Vulkan `s_type`/`p_next` headers and stay live across `vkCreateInstance`.
            unsafe { vk::push_next(&mut create_info, list) };
        }

        let inst_exts = vk::InstanceExtensions::from_enabled(&extensions);
        let raw = create(&entry, &create_info, api_version, inst_exts)
            .map_err(|e| VulkanError::from_vk("vkCreateInstance", e))?;

        #[cfg(target_os = "linux")]
        let direct_driver_libs = direct_drivers
            .map_or_else(|| { super::icd_pin::pin_loaded_icds(); Vec::new() }, |l| l.libraries);

        Ok(Self {
            shared: Arc::new(VulkanInstanceShared {
                raw,
                api_version,
                flags,
                enabled_extensions: extensions, owns_raw: true,
                wayland_surface_cache: super::surface_cache::WaylandSurfaceCache::new(),
                #[cfg(target_os = "linux")]
                _direct_drivers: direct_driver_libs,
                _keep_alive: keep_alive,
                entry,
            }),
        })
    }

    #[must_use] pub fn api_version(&self) -> u32 { self.shared.api_version }
    #[must_use] pub fn raw(&self) -> &vk::Instance { &self.shared.raw }
    #[must_use] pub fn supports_extension(&self, name: &CStr) -> bool { self.shared.enabled_extensions.contains(&name) }

    /// Whether this instance was created via `VK_LUNARG_direct_driver_loading` exclusive mode.
    #[must_use]
    pub fn is_direct_driver_instance(&self) -> bool {
        self.shared.enabled_extensions.contains(&vk::LUNARG_DIRECT_DRIVER_LOADING_NAME)
    }

    /// Enumerates all Vulkan physical devices exposing a graphics-capable queue family.
    pub fn enumerate_adapters(&self) -> Result<Vec<VulkanAdapter>, VulkanError> {
        // SAFETY: `self.shared.raw` is a live `VkInstance`.
        let devices = unsafe { self.shared.raw.enumerate_physical_devices() }
            .map_err(|e| VulkanError::from_vk("vkEnumeratePhysicalDevices", e))?;

        let mut adapters = Vec::with_capacity(devices.len());
        for phd in devices {
            if let Some(adapter) = VulkanAdapter::probe(Arc::clone(&self.shared), phd)? {
                adapters.push(adapter);
            }
        }
        Ok(adapters)
    }

    /// Picks the best adapter matching `power` and optional `compatible_surface`.
    pub fn request_adapter(&self, power: PowerPreference, compatible_surface: Option<&VulkanSurface>) -> Result<Option<VulkanAdapter>, VulkanError> {
        self.request_adapter_with_fallback(power, false, compatible_surface)
    }

    pub(crate) fn request_adapter_with_fallback(&self, power: PowerPreference, force_fallback: bool, compatible_surface: Option<&VulkanSurface>) -> Result<Option<VulkanAdapter>, VulkanError> {
        let mut candidates = self.enumerate_adapters()?;
        if let Some(surface) = compatible_surface {
            candidates.retain(|a| surface.is_adapter_supported(a));
        }
        Ok(select_adapter(candidates, power, force_fallback, |a| a.info.device_type))
    }
}

pub(crate) fn select_adapter<A>(candidates: impl IntoIterator<Item = A>, power: PowerPreference, force_fallback: bool, device_type: impl Fn(&A) -> DeviceType) -> Option<A> {
    // `min_by_key` returns the first minimum, preserving driver enumeration order on ties.
    candidates.into_iter().filter(|a| !force_fallback || device_type(a) == DeviceType::Cpu).min_by_key(|a| adapter_rank(device_type(a), power))
}

fn adapter_rank(ty: DeviceType, power: PowerPreference) -> u8 {
    let high = matches!(power, PowerPreference::HighPerformance);
    match ty {
        DeviceType::DiscreteGpu => u8::from(!high),
        DeviceType::IntegratedGpu => u8::from(high),
        DeviceType::VirtualGpu => 2,
        DeviceType::Other => 3,
        DeviceType::Cpu => 4,
    }
}

fn enumerate_instance_extensions(
    entry: &vk::Entry,
) -> Result<Vec<vk::ExtensionProperties>, VulkanError> {
    // SAFETY: queries global Vulkan loader instance extension properties.
    unsafe { entry.enumerate_instance_extension_properties(None) }
        .map_err(|e| VulkanError::from_vk("vkEnumerateInstanceExtensionProperties", e))
}

/// Pure extension filter used both by the normal loader path and direct-driver loading.
pub(crate) fn filter_desired_instance_extensions(
    available: &[vk::ExtensionProperties],
    _api_version: u32,
    flags: InstanceFlags,
) -> Vec<&'static CStr> {
    let has = |target: &CStr| {
        available.iter().any(|prop| {
            // SAFETY: `extension_name` is a NUL-terminated Vulkan string buffer.
            let name = unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) };
            name == target
        })
    };

    let mut desired: Vec<&'static CStr> = vec![
        vk::KHR_SURFACE_NAME,
        vk::EXT_SWAPCHAIN_COLORSPACE_NAME,
        vk::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME,
    ];
    #[cfg(target_os = "linux")]
    {
        desired.push(vk::KHR_WAYLAND_SURFACE_NAME);
        desired.push(vk::KHR_XCB_SURFACE_NAME);
        desired.push(vk::KHR_XLIB_SURFACE_NAME);
    }
    #[cfg(target_os = "android")]
    {
        desired.push(vk::KHR_ANDROID_SURFACE_NAME);
    }
    if flags.intersects(InstanceFlags::DEBUG | InstanceFlags::VALIDATION) {
        desired.push(vk::EXT_DEBUG_UTILS_NAME);
    }
    desired.into_iter().filter(|ext| has(ext)).collect()
}

/// Physical device identification and cache-key properties (matching `VkPhysicalDeviceProperties`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VulkanPhysicalProperties {
    pub api_version: u32,
    pub driver_version: u32,
    pub pipeline_cache_uuid: [u8; 16],
    pub vendor_id: u32,
    pub device_id: u32,
    pub max_memory_allocation_count: u32,
    pub min_uniform_buffer_offset_alignment: u64,
    pub min_storage_buffer_offset_alignment: u64,
    pub non_coherent_atom_size: u64,
    pub timestamp_period: f32,
}

/// High-level adapter metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VulkanAdapterInfo {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: DeviceType,
    pub backend: Backend,
    pub device_pci_bus_id: String,
}

/// Formats `VK_EXT_pci_bus_info` as lowercase `dddd:bb:dd.f`, returning empty only when both
/// bus and device are zero (preserving Intel iGPUs at `0000:00:02.0`).
#[must_use]
pub(crate) fn format_pci_bus_id(pci: &vk::PhysicalDevicePCIBusInfoPropertiesEXT) -> String {
    if pci.pci_bus == 0 && pci.pci_device == 0 {
        return String::new();
    }
    format!("{:04x}:{:02x}:{:02x}.{:x}", pci.pci_domain, pci.pci_bus, pci.pci_device, pci.pci_function)
}

#[inline]
pub(crate) fn props2_query<F: FnOnce(&mut vk::PhysicalDeviceProperties2)>(f: F) -> F { f }

/// Queries `VK_EXT_pci_bus_info` via core 1.1 iff `device_api_version >= 1.1`, else `query_khr`.
#[must_use]
pub(crate) fn query_pci_bus_id_with<F11, FKhr>(
    has_pci_bus_info: bool,
    device_api_version: u32,
    query_core11: F11,
    query_khr: Option<FKhr>,
) -> String
where
    F11: FnOnce(&mut vk::PhysicalDeviceProperties2),
    FKhr: FnOnce(&mut vk::PhysicalDeviceProperties2),
{
    if !has_pci_bus_info { return String::new(); }
    let mut pci_info = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default();
    // SAFETY: `props2` and `pci_info` have Vulkan `s_type`/`p_next` headers and live on stack.
    unsafe { vk::push_next(&mut props2, &mut pci_info) };
    if device_api_version >= vk::API_VERSION_1_1 {
        query_core11(&mut props2);
    } else if let Some(query_khr) = query_khr {
        query_khr(&mut props2);
    } else {
        return String::new();
    }
    format_pci_bus_id(&pci_info)
}

/// Concrete Vulkan physical device adapter.
#[derive(Clone)]
pub struct VulkanAdapter {
    pub(crate) instance: Arc<VulkanInstanceShared>,
    pub(crate) physical_device: vk::PhysicalDevice,
    pub(crate) graphics_queue_family: u32,
    pub(crate) device_api_version: u32,
    pub(crate) info: VulkanAdapterInfo,
    pub(crate) physical_properties: VulkanPhysicalProperties,
    pub(crate) pipeline_limits: super::pipeline_check::VulkanPipelineLimits,
    pub(crate) limits: Limits,
    pub(crate) features: Features,
    pub(crate) shader_f16_support: super::shader_f16::VulkanShaderF16Support,
    pub(crate) subgroup_support: super::subgroup::VulkanSubgroupSupport,
    pub(crate) fdm_support: super::exports::density_map::VulkanFragmentDensityMapSupport,
    pub(crate) indirect_caps: super::indirect::VulkanIndirectCaps,
    pub(crate) supported_extensions: Vec<CString>,
    pub(crate) memory_properties: vk::PhysicalDeviceMemoryProperties,
    pub(crate) drm_node_ids: Option<crate::types::DrmNodeIds>,
}

/// Whether a Vulkan graphics queue family advertises usable GPU timestamp queries.
#[inline]
pub(crate) const fn vulkan_supports_timestamp_query(timestamp_valid_bits: u32, timestamp_period: f32) -> bool {
    timestamp_valid_bits > 0 && timestamp_period.is_finite() && timestamp_period > 0.0
}

impl VulkanAdapter {
    pub(crate) fn probe(
        instance: Arc<VulkanInstanceShared>,
        physical_device: vk::PhysicalDevice,
    ) -> Result<Option<Self>, VulkanError> {
        // SAFETY: `physical_device` was enumerated from `instance.raw`.
        let qfamilies = unsafe {
            instance
                .raw
                .get_physical_device_queue_family_properties(physical_device)
        };
        let Some(graphics_queue_family) = qfamilies.iter().enumerate().find_map(|(idx, q)| {
            (q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .then_some(idx as u32)
        }) else {
            return Ok(None);
        };

        // SAFETY: `physical_device` is valid on `instance.raw`.
        let props = unsafe { instance.raw.get_physical_device_properties(physical_device) };
        // SAFETY: `physical_device` is valid on `instance.raw`.
        let memory_properties =
            unsafe { instance.raw.get_physical_device_memory_properties(physical_device) };
        // SAFETY: `physical_device` is valid on `instance.raw`.
        let raw_exts = unsafe {
            instance
                .raw
                .enumerate_device_extension_properties(physical_device)
        }
        .map_err(|e| VulkanError::from_vk("vkEnumerateDeviceExtensionProperties", e))?;

        let supported_extensions: Vec<CString> = raw_exts
            .iter()
            .map(|e| {
                // SAFETY: Vulkan guarantees `extension_name` is NUL-terminated.
                unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }.to_owned()
            })
            .collect();

        // SAFETY: `device_name` is a NUL-terminated C string from Vulkan.
        let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let device_type = match props.device_type {
            vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceType::IntegratedGpu,
            vk::PhysicalDeviceType::DISCRETE_GPU => DeviceType::DiscreteGpu,
            vk::PhysicalDeviceType::VIRTUAL_GPU => DeviceType::VirtualGpu,
            vk::PhysicalDeviceType::CPU => DeviceType::Cpu,
            _ => DeviceType::Other,
        };
        let device_api_version = props.api_version.min(instance.api_version);
        if device_api_version < vk::API_VERSION_1_1
            && !supported_extensions
                .iter()
                .any(|e| e.as_c_str() == vk::KHR_MAINTENANCE1_NAME)
        {
            return Ok(None);
        }

        let has_pci_bus_info = supported_extensions.iter().any(|e| e.as_c_str() == vk::EXT_PCI_BUS_INFO_NAME);
        let has_khr_props2 = instance.enabled_extensions.contains(&vk::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME)
            && instance.raw.has_props2_khr();
        let device_pci_bus_id = query_pci_bus_id_with(
            has_pci_bus_info,
            device_api_version,
            |props2| {
                // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceProperties2`.
                unsafe { instance.raw.get_physical_device_properties2(physical_device, props2) };
            },
            has_khr_props2.then(|| {
                props2_query(|props2| {
                    // SAFETY: `VK_KHR_get_physical_device_properties2` entry point is loaded on `instance.raw`.
                    unsafe { instance.raw.get_physical_device_properties2_khr(physical_device, props2) };
                })
            }),
        );

        let drm_node_ids = super::drm::query_drm_node_ids(&instance, physical_device, device_api_version, &supported_extensions);
        let physical_properties = VulkanPhysicalProperties {
            api_version: props.api_version,
            driver_version: props.driver_version,
            pipeline_cache_uuid: props.pipeline_cache_uuid,
            vendor_id: props.vendor_id,
            device_id: props.device_id,
            max_memory_allocation_count: props.limits.max_memory_allocation_count,
            min_uniform_buffer_offset_alignment: props.limits.min_uniform_buffer_offset_alignment,
            min_storage_buffer_offset_alignment: props.limits.min_storage_buffer_offset_alignment,
            non_coherent_atom_size: props.limits.non_coherent_atom_size,
            timestamp_period: props.limits.timestamp_period,
        };

        let mut limits = Limits::defaults();
        limits.max_texture_dimension_1d = props.limits.max_image_dimension1_d;
        limits.max_texture_dimension_2d = props.limits.max_image_dimension2_d;
        limits.max_texture_dimension_3d = props.limits.max_image_dimension3_d;
        limits.max_texture_array_layers = props.limits.max_image_array_layers;
        limits.max_uniform_buffer_binding_size =
            u64::from(props.limits.max_uniform_buffer_range);
        limits.max_storage_buffer_binding_size =
            u64::from(props.limits.max_storage_buffer_range);
        limits.min_uniform_buffer_offset_alignment =
            u32::try_from(props.limits.min_uniform_buffer_offset_alignment).unwrap_or(256);
        limits.min_storage_buffer_offset_alignment =
            u32::try_from(props.limits.min_storage_buffer_offset_alignment).unwrap_or(256);
        limits.max_compute_workgroup_size_x = props.limits.max_compute_work_group_size[0];
        limits.max_compute_workgroup_size_y = props.limits.max_compute_work_group_size[1];
        limits.max_compute_workgroup_size_z = props.limits.max_compute_work_group_size[2];
        limits.max_compute_invocations_per_workgroup =
            props.limits.max_compute_work_group_invocations;
        super::pipeline_check::clamp_pipeline_limits(&mut limits, &props.limits);
        limits.max_immediate_size = props.limits.max_push_constants_size;

        // SAFETY: `physical_device` is valid on `instance.raw`.
        let vk_features = unsafe { instance.raw.get_physical_device_features(physical_device) };
        let mut features = super::pipeline_check::probe_raster_features(&vk_features)
            | super::pipeline_check::probe_immediate_features(props.limits.max_push_constants_size);
        if vk_features.dual_src_blend == vk::TRUE { features |= Features::DUAL_SOURCE_BLENDING; }
        if vk_features.texture_compression_bc == vk::TRUE { features |= Features::TEXTURE_COMPRESSION_BC; }
        if vk_features.texture_compression_etc2 == vk::TRUE { features |= Features::TEXTURE_COMPRESSION_ETC2; }
        if vk_features.texture_compression_astc_ldr == vk::TRUE { features |= Features::TEXTURE_COMPRESSION_ASTC; }
        if device_api_version >= vk::API_VERSION_1_1 && supported_extensions.iter().any(|e| e.as_c_str() == vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME)
            && supported_extensions.iter().any(|e| e.as_c_str() == vk::KHR_EXTERNAL_MEMORY_FD_NAME)
        {
            features |= Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        }
        if qfamilies
            .get(graphics_queue_family as usize)
            .is_some_and(|q| vulkan_supports_timestamp_query(q.timestamp_valid_bits, props.limits.timestamp_period))
        {
            features |= Features::TIMESTAMP_QUERY | Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        }
        let shader_f16_support = super::shader_f16::query_support_with(
            device_api_version,
            supported_extensions.iter().any(|e| e.as_c_str() == vk::KHR_SHADER_FLOAT16_INT8_NAME),
            instance.raw.has_props2(),
            |f2| {
                // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceFeatures2`.
                unsafe { instance.raw.get_physical_device_features2(physical_device, f2) };
            },
        );
        features |= shader_f16_support.adapter_features();
        super::multiview::probe_adapter(&instance, physical_device, device_api_version, &mut features, &mut limits);
        let subgroup_support = super::subgroup::probe_adapter(&instance, physical_device, device_api_version, &mut features);
        let fdm_support = super::exports::density_map::probe(&instance, physical_device, device_api_version, &supported_extensions);
        features |= fdm_support.adapter_features();
        features |= super::format_features::probe(&instance, physical_device, device_api_version, &supported_extensions);
        let (indirect_features, indirect_caps) = super::indirect::probe_adapter(&instance, physical_device, device_api_version, &vk_features, &supported_extensions, props.limits.max_draw_indirect_count);
        features |= indirect_features | Features::PIPELINE_CACHE;

        Ok(Some(Self {
            instance,
            physical_device,
            graphics_queue_family,
            device_api_version,
            info: VulkanAdapterInfo {
                name,
                vendor: props.vendor_id,
                device: props.device_id,
                device_type,
                backend: Backend::Vulkan,
                device_pci_bus_id,
            },
            physical_properties,
            pipeline_limits: super::pipeline_check::VulkanPipelineLimits::from_vk_limits(&props.limits),
            limits,
            features,
            shader_f16_support,
            subgroup_support,
            fdm_support,
            indirect_caps,
            supported_extensions,
            memory_properties,
            drm_node_ids,
        }))
    }

    #[must_use]
    pub fn info(&self) -> &VulkanAdapterInfo {
        &self.info
    }

    /// Full `types::AdapterInfo` matching the unified backend facade.
    #[must_use]
    pub fn get_info(&self) -> AdapterInfo {
        let mut info = AdapterInfo::new(self.info.device_type, Backend::Vulkan);
        info.name = self.info.name.clone();
        info.vendor = self.info.vendor;
        info.device = self.info.device;
        info.device_pci_bus_id = self.info.device_pci_bus_id.clone();
        info.driver = "Vulkan".to_owned();
        self.subgroup_support.apply_to_info(&mut info);
        info
    }

    /// Returns `(vendor_id, device_id, pipeline_cache_uuid)` for disk pipeline-cache keying.
    #[must_use]
    pub const fn pipeline_cache_props(&self) -> (u32, u32, [u8; 16]) {
        (
            self.physical_properties.vendor_id,
            self.physical_properties.device_id,
            self.physical_properties.pipeline_cache_uuid,
        )
    }

    #[must_use]
    pub fn is_surface_supported(&self, surface: &VulkanSurface) -> bool {
        surface.is_adapter_supported(self)
    }

    #[must_use]
    pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        super::format_features::texture_format_features(self, format)
    }

    #[must_use]
    pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp::INVALID_TIMESTAMP
    }

    #[must_use] pub fn physical_properties(&self) -> &VulkanPhysicalProperties { &self.physical_properties }
    #[must_use] pub fn limits(&self) -> &Limits { &self.limits }
    #[must_use] pub fn features(&self) -> Features { self.features }
    #[must_use] pub fn graphics_queue_family(&self) -> u32 { self.graphics_queue_family }
    #[must_use] pub fn raw_physical_device(&self) -> vk::PhysicalDevice { self.physical_device }

    #[must_use]
    pub fn supports_extension(&self, name: &CStr) -> bool {
        self.supported_extensions
            .iter()
            .any(|ext| ext.as_c_str() == name)
    }

    /// Opens a logical `VulkanDevice` and its primary `VulkanQueue`.
    pub fn open(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Result<(VulkanDevice, VulkanQueue), VulkanError> {
        VulkanDevice::open(self, desc)
    }
}

#[cfg(test)]
#[path = "instance_tests.rs"]
mod tests;
/// Collects optional device extensions while enforcing Vulkan extension dependency chains (P1-9).
pub(crate) fn collect_device_extensions(adapter: &VulkanAdapter) -> Vec<&'static CStr> {
    collect_device_extensions_with(adapter.device_api_version, |ext| adapter.supports_extension(ext))
}

pub(crate) fn collect_device_extensions_with(dev_ver: u32, supports: impl Fn(&CStr) -> bool) -> Vec<&'static CStr> {
    let mut exts = Vec::new();
    let mut push_if = |ext: &'static CStr| {
        if supports(ext) && !exts.contains(&ext) { exts.push(ext); }
    };
    let has_format_list = dev_ver >= vk::API_VERSION_1_2 || supports(vk::KHR_IMAGE_FORMAT_LIST_NAME);

    push_if(vk::KHR_SWAPCHAIN_NAME);
    if has_format_list && supports(vk::KHR_SWAPCHAIN_MUTABLE_FORMAT_NAME) {
        if dev_ver < vk::API_VERSION_1_2 { push_if(vk::KHR_IMAGE_FORMAT_LIST_NAME); }
        push_if(vk::KHR_SWAPCHAIN_MUTABLE_FORMAT_NAME);
    }
    push_if(vk::KHR_INCREMENTAL_PRESENT_NAME);
    push_if(vk::GOOGLE_DISPLAY_TIMING_NAME);
    push_if(vk::EXT_MEMORY_BUDGET_NAME);

    if dev_ver < vk::API_VERSION_1_1 {
        push_if(vk::KHR_MAINTENANCE1_NAME);
        push_if(vk::KHR_GET_MEMORY_REQUIREMENTS2_NAME);
        push_if(vk::KHR_DEDICATED_ALLOCATION_NAME);
        push_if(vk::KHR_SAMPLER_YCBCR_CONVERSION_NAME);
    }
    if dev_ver < vk::API_VERSION_1_2 {
        push_if(vk::KHR_TIMELINE_SEMAPHORE_NAME);
        push_if(vk::EXT_DESCRIPTOR_INDEXING_NAME);
    }
    if dev_ver >= vk::API_VERSION_1_1 {
        push_if(vk::EXT_QUEUE_FAMILY_FOREIGN_NAME);
        push_if(vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME);
        push_if(vk::KHR_EXTERNAL_FENCE_FD_NAME);
        // P1-9: `VK_EXT_external_memory_dma_buf` requires `VK_KHR_external_memory_fd`.
        if supports(vk::KHR_EXTERNAL_MEMORY_FD_NAME) && supports(vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME) {
            push_if(vk::KHR_EXTERNAL_MEMORY_FD_NAME);
            push_if(vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME);
        }
        // P1-9: `VK_EXT_image_drm_format_modifier` requires `VK_KHR_image_format_list` pre-1.2.
        if has_format_list && supports(vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME) {
            if dev_ver < vk::API_VERSION_1_2 { push_if(vk::KHR_IMAGE_FORMAT_LIST_NAME); }
            push_if(vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME);
        }
        if supports(vk::EXT_QUEUE_FAMILY_FOREIGN_NAME) {
            push_if(vk::ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_NAME);
        }
    }
    exts
}

