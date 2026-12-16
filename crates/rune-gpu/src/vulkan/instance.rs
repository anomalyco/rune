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

use ash::{ext, khr, vk};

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
    use core::ffi::c_char;
    use core::ptr;
    use std::path::PathBuf;

    use ash::vk;

    use crate::vulkan::VulkanError;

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
        pub(super) libraries: Vec<libloading::Library>,
        pub(super) infos: Vec<vk::DirectDriverLoadingInfoLUNARG<'static>>,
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
            let lib = match unsafe {
                libloading::os::unix::Library::open(
                    Some(path),
                    libc::RTLD_LAZY | libc::RTLD_LOCAL | libc::RTLD_NODELETE,
                )
            } {
                Ok(lib) => libloading::Library::from(lib),
                Err(_) => continue,
            };

            // SAFETY: resolves standard Vulkan ICD symbol `vk_icdGetInstanceProcAddr`.
            let get_proc: unsafe extern "system" fn(
                vk::Instance,
                *const c_char,
            ) -> vk::PFN_vkVoidFunction = match unsafe {
                lib.get::<unsafe extern "system" fn(
                    vk::Instance,
                    *const c_char,
                ) -> vk::PFN_vkVoidFunction>(b"vk_icdGetInstanceProcAddr\0")
            } {
                Ok(sym) => *sym,
                Err(_) => continue,
            };

            // SAFETY: querying null-instance ICD v7 bootstrap entry points per Vulkan ICD spec.
            let has_negotiate = unsafe {
                get_proc(
                    vk::Instance::null(),
                    c"vk_icdNegotiateLoaderICDInterfaceVersion".as_ptr(),
                )
            }
            .is_some();
            // SAFETY: querying null-instance `vkCreateInstance` symbol.
            let has_create =
                unsafe { get_proc(vk::Instance::null(), c"vkCreateInstance".as_ptr()) }.is_some();
            // SAFETY: querying null-instance `vkEnumerateInstanceExtensionProperties` symbol.
            let enum_ext_raw = unsafe {
                get_proc(
                    vk::Instance::null(),
                    c"vkEnumerateInstanceExtensionProperties".as_ptr(),
                )
            };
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
            infos.push(
                vk::DirectDriverLoadingInfoLUNARG::default()
                    .pfn_get_instance_proc_addr(Some(get_proc)),
            );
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
/// `_direct_drivers` drops before `entry` (`libvulkan.so`).
pub struct VulkanInstanceShared {
    pub raw: ash::Instance,
    pub api_version: u32,
    pub flags: InstanceFlags,
    pub enabled_extensions: Vec<&'static CStr>,
    pub surface_loader: Option<khr::surface::Instance>,
    pub get_props2_loader: Option<khr::get_physical_device_properties2::Instance>,
    pub debug_utils_loader: Option<ext::debug_utils::Instance>,
    #[cfg(target_os = "linux")]
    _direct_drivers: Vec<libloading::Library>,
    pub entry: ash::Entry,
}

impl Drop for VulkanInstanceShared {
    fn drop(&mut self) {
        // SAFETY: all child `VkSurfaceKHR` and `VkDevice` handles hold `Arc<VulkanInstanceShared>`,
        // so by the time this drops no child objects remain live.
        unsafe { self.raw.destroy_instance(None) };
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
        // SAFETY: loads the platform Vulkan loader (`libvulkan.so.1` / `libvulkan.so`).
        let entry = unsafe { ash::Entry::load() }
            .map_err(|e| VulkanError::Loader(format!("failed to load Vulkan loader: {e}")))?;

        // SAFETY: queries loader-supported instance API version (defaults to 1.0 if absent).
        let loader_version = unsafe { entry.try_enumerate_instance_version() }
            .map_err(|e| VulkanError::from_vk("vkEnumerateInstanceVersion", e))?
            .unwrap_or(vk::API_VERSION_1_0);
        let api_version = loader_version.min(vk::API_VERSION_1_3);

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
        let app_info = vk::ApplicationInfo::default()
            .application_name(c"Rune")
            .engine_name(c"rune-gpu")
            .api_version(api_version);

        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&ext_ptrs);

        #[cfg(target_os = "linux")]
        let mut direct_driver_list = direct_drivers.as_ref().map(|loaded| {
            vk::DirectDriverLoadingListLUNARG::default()
                .mode(vk::DirectDriverLoadingModeLUNARG::EXCLUSIVE)
                .drivers(&loaded.infos)
        });
        #[cfg(target_os = "linux")]
        if let Some(list) = direct_driver_list.as_mut() {
            create_info = create_info.push_next(list);
        }

        // SAFETY: `create_info` and any chained `DirectDriverLoadingListLUNARG` remain live across
        // `vkCreateInstance`, and all extension pointers are static C strings.
        let raw = unsafe { entry.create_instance(&create_info, None) }
            .map_err(|e| VulkanError::from_vk("vkCreateInstance", e))?;

        let surface_loader = extensions
            .contains(&khr::surface::NAME)
            .then(|| khr::surface::Instance::new(&entry, &raw));
        let get_props2_loader = (api_version < vk::API_VERSION_1_1
            && extensions.contains(&khr::get_physical_device_properties2::NAME))
        .then(|| khr::get_physical_device_properties2::Instance::new(&entry, &raw));
        let debug_utils_loader = extensions
            .contains(&ext::debug_utils::NAME)
            .then(|| ext::debug_utils::Instance::new(&entry, &raw));

        #[cfg(target_os = "linux")]
        let direct_driver_libs = direct_drivers
            .map(|loaded| loaded.libraries)
            .unwrap_or_default();

        Ok(Self {
            shared: Arc::new(VulkanInstanceShared {
                raw,
                api_version,
                flags,
                enabled_extensions: extensions,
                surface_loader,
                get_props2_loader,
                debug_utils_loader,
                #[cfg(target_os = "linux")]
                _direct_drivers: direct_driver_libs,
                entry,
            }),
        })
    }

    #[must_use]
    pub fn api_version(&self) -> u32 {
        self.shared.api_version
    }

    #[must_use]
    pub fn raw(&self) -> &ash::Instance {
        &self.shared.raw
    }

    #[must_use]
    pub fn supports_extension(&self, name: &CStr) -> bool {
        self.shared.enabled_extensions.contains(&name)
    }

    /// Whether this instance was created via `VK_LUNARG_direct_driver_loading` exclusive mode.
    #[must_use]
    pub fn is_direct_driver_instance(&self) -> bool {
        self.shared
            .enabled_extensions
            .contains(&vk::LUNARG_DIRECT_DRIVER_LOADING_NAME)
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
    pub fn request_adapter(
        &self,
        power: PowerPreference,
        compatible_surface: Option<&VulkanSurface>,
    ) -> Result<Option<VulkanAdapter>, VulkanError> {
        let mut candidates = self.enumerate_adapters()?;
        if let Some(surface) = compatible_surface {
            candidates.retain(|a| surface.is_adapter_supported(a));
        }
        candidates.sort_by_key(|a| adapter_rank(a.info.device_type, power));
        Ok(candidates.into_iter().next())
    }
}

fn adapter_rank(ty: DeviceType, power: PowerPreference) -> u8 {
    match power {
        PowerPreference::HighPerformance => match ty {
            DeviceType::DiscreteGpu => 0,
            DeviceType::IntegratedGpu => 1,
            DeviceType::VirtualGpu => 2,
            DeviceType::Other => 3,
            DeviceType::Cpu => 4,
        },
        PowerPreference::LowPower | PowerPreference::None => match ty {
            DeviceType::IntegratedGpu => 0,
            DeviceType::DiscreteGpu => 1,
            DeviceType::VirtualGpu => 2,
            DeviceType::Other => 3,
            DeviceType::Cpu => 4,
        },
    }
}

fn enumerate_instance_extensions(
    entry: &ash::Entry,
) -> Result<Vec<vk::ExtensionProperties>, VulkanError> {
    // SAFETY: queries global Vulkan loader instance extension properties.
    unsafe { entry.enumerate_instance_extension_properties(None) }
        .map_err(|e| VulkanError::from_vk("vkEnumerateInstanceExtensionProperties", e))
}

/// Pure extension filter used both by the normal loader path and direct-driver loading.
pub(crate) fn filter_desired_instance_extensions(
    available: &[vk::ExtensionProperties],
    api_version: u32,
    flags: InstanceFlags,
) -> Vec<&'static CStr> {
    let has = |target: &CStr| {
        available.iter().any(|prop| {
            // SAFETY: `extension_name` is a NUL-terminated Vulkan string buffer.
            let name = unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) };
            name == target
        })
    };

    let mut desired: Vec<&'static CStr> = vec![khr::surface::NAME, ext::swapchain_colorspace::NAME];
    #[cfg(target_os = "linux")]
    {
        desired.push(khr::wayland_surface::NAME);
        desired.push(khr::xcb_surface::NAME);
        desired.push(khr::xlib_surface::NAME);
    }
    #[cfg(target_os = "android")]
    {
        desired.push(khr::android_surface::NAME);
    }
    if api_version < vk::API_VERSION_1_1 {
        desired.push(khr::get_physical_device_properties2::NAME);
    }
    if flags.intersects(InstanceFlags::DEBUG | InstanceFlags::VALIDATION) {
        desired.push(ext::debug_utils::NAME);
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
pub(crate) fn format_pci_bus_id(pci: &vk::PhysicalDevicePCIBusInfoPropertiesEXT<'_>) -> String {
    if pci.pci_bus == 0 && pci.pci_device == 0 {
        return String::new();
    }
    format!("{:04x}:{:02x}:{:02x}.{:x}", pci.pci_domain, pci.pci_bus, pci.pci_device, pci.pci_function)
}

#[inline]
pub(crate) fn props2_query<F: FnOnce(&mut vk::PhysicalDeviceProperties2<'_>)>(f: F) -> F { f }

/// Queries `VK_EXT_pci_bus_info` via core 1.1 iff `device_api_version >= 1.1`, else `query_khr`.
#[must_use]
pub(crate) fn query_pci_bus_id_with<F11, FKhr>(
    has_pci_bus_info: bool,
    device_api_version: u32,
    query_core11: F11,
    query_khr: Option<FKhr>,
) -> String
where
    F11: FnOnce(&mut vk::PhysicalDeviceProperties2<'_>),
    FKhr: FnOnce(&mut vk::PhysicalDeviceProperties2<'_>),
{
    if !has_pci_bus_info { return String::new(); }
    let mut pci_info = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
    {
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut pci_info);
        if device_api_version >= vk::API_VERSION_1_1 {
            query_core11(&mut props2);
        } else if let Some(query_khr) = query_khr {
            query_khr(&mut props2);
        } else {
            return String::new();
        }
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
    pub(crate) limits: Limits,
    pub(crate) features: Features,
    pub(crate) supported_extensions: Vec<CString>,
    pub(crate) memory_properties: vk::PhysicalDeviceMemoryProperties,
}

impl VulkanAdapter {
    fn probe(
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
                .any(|e| e.as_c_str() == khr::maintenance1::NAME)
        {
            return Ok(None);
        }

        let has_pci_bus_info = supported_extensions.iter().any(|e| e.as_c_str() == ext::pci_bus_info::NAME);
        let device_pci_bus_id = query_pci_bus_id_with(
            has_pci_bus_info,
            device_api_version,
            |props2| {
                // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceProperties2`.
                unsafe { instance.raw.get_physical_device_properties2(physical_device, props2) };
            },
            instance.get_props2_loader.as_ref().map(|loader| {
                props2_query(move |props2| {
                    // SAFETY: `VK_KHR_get_physical_device_properties2` loader is live on `instance`.
                    unsafe { loader.get_physical_device_properties2(physical_device, props2) };
                })
            }),
        );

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
        limits.max_immediate_size = props.limits.max_push_constants_size;

        // SAFETY: `physical_device` is valid on `instance.raw`.
        let vk_features = unsafe { instance.raw.get_physical_device_features(physical_device) };
        let mut features = Features::empty();
        if vk_features.dual_src_blend == vk::TRUE {
            features |= Features::DUAL_SOURCE_BLENDING;
        }
        if vk_features.texture_compression_bc == vk::TRUE {
            features |= Features::TEXTURE_COMPRESSION_BC;
        }
        if vk_features.texture_compression_etc2 == vk::TRUE {
            features |= Features::TEXTURE_COMPRESSION_ETC2;
        }
        if vk_features.texture_compression_astc_ldr == vk::TRUE {
            features |= Features::TEXTURE_COMPRESSION_ASTC;
        }
        if supported_extensions.iter().any(|e| e.as_c_str() == ext::external_memory_dma_buf::NAME)
            && supported_extensions.iter().any(|e| e.as_c_str() == khr::external_memory_fd::NAME)
        {
            features |= Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        }
        features |= Features::PIPELINE_CACHE;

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
            limits,
            features,
            supported_extensions,
            memory_properties,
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
        format.guaranteed_format_features(self.features)
    }

    #[must_use]
    pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp::INVALID_TIMESTAMP
    }

    #[must_use]
    pub fn physical_properties(&self) -> &VulkanPhysicalProperties {
        &self.physical_properties
    }

    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[must_use]
    pub fn features(&self) -> Features {
        self.features
    }

    #[must_use]
    pub fn graphics_queue_family(&self) -> u32 {
        self.graphics_queue_family
    }

    #[must_use]
    pub fn raw_physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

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
    let mut exts = Vec::new();
    let mut push_if = |ext: &'static CStr| {
        if adapter.supports_extension(ext) && !exts.contains(&ext) {
            exts.push(ext);
        }
    };
    let dev_ver = adapter.device_api_version;
    let has_format_list = dev_ver >= vk::API_VERSION_1_2
        || adapter.supports_extension(khr::image_format_list::NAME);

    push_if(khr::swapchain::NAME);
    if has_format_list && adapter.supports_extension(khr::swapchain_mutable_format::NAME) {
        if dev_ver < vk::API_VERSION_1_2 { push_if(khr::image_format_list::NAME); }
        push_if(khr::swapchain_mutable_format::NAME);
    }
    push_if(khr::incremental_present::NAME);
    push_if(ext::memory_budget::NAME);

    if dev_ver < vk::API_VERSION_1_1 {
        push_if(khr::maintenance1::NAME);
        push_if(khr::get_memory_requirements2::NAME);
        push_if(khr::dedicated_allocation::NAME);
        push_if(khr::sampler_ycbcr_conversion::NAME);
    }
    if dev_ver < vk::API_VERSION_1_2 {
        push_if(khr::timeline_semaphore::NAME);
        push_if(ext::descriptor_indexing::NAME);
    }
    if dev_ver >= vk::API_VERSION_1_1 {
        push_if(ext::queue_family_foreign::NAME);
        push_if(khr::external_semaphore_fd::NAME);
        // P1-9: `VK_EXT_external_memory_dma_buf` requires `VK_KHR_external_memory_fd`.
        if adapter.supports_extension(khr::external_memory_fd::NAME)
            && adapter.supports_extension(ext::external_memory_dma_buf::NAME)
        {
            push_if(khr::external_memory_fd::NAME);
            push_if(ext::external_memory_dma_buf::NAME);
        }
        // P1-9: `VK_EXT_image_drm_format_modifier` requires `VK_KHR_image_format_list` pre-1.2.
        if has_format_list && adapter.supports_extension(ext::image_drm_format_modifier::NAME) {
            if dev_ver < vk::API_VERSION_1_2 { push_if(khr::image_format_list::NAME); }
            push_if(ext::image_drm_format_modifier::NAME);
        }
        if adapter.supports_extension(ext::queue_family_foreign::NAME) {
            push_if(ash::android::external_memory_android_hardware_buffer::NAME);
        }
    }
    exts
}

