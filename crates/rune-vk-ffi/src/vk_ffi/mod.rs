//! Minimal zero-dependency Vulkan 1.0–1.3 + extension FFI replacing `ash`.

#![allow(unsafe_code, non_camel_case_types)]

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

mod device_fns;
pub mod enums;
pub mod loader;
pub mod structs;
#[cfg(test)]
mod tests;

pub use enums::*;
pub use loader::{Device, DeviceExtensions, DynLib, Entry, Instance, InstanceExtensions};
pub use structs::*;

pub type Bool32 = u32;
pub type DeviceSize = u64;
pub type SampleMask = u32;
pub type Flags = u32;
pub type AHardwareBuffer = c_void;
pub type VkResult<T> = core::result::Result<T, Result>;

pub const TRUE: Bool32 = 1;
pub const FALSE: Bool32 = 0;
pub const ATTACHMENT_UNUSED: u32 = !0;
pub const SUBPASS_EXTERNAL: u32 = !0;
pub const QUEUE_FAMILY_IGNORED: u32 = !0;
pub const QUEUE_FAMILY_EXTERNAL: u32 = !0 - 1;
pub const QUEUE_FAMILY_FOREIGN_EXT: u32 = !0 - 2;
pub const WHOLE_SIZE: u64 = !0;
pub const MAX_EXTENSION_NAME_SIZE: usize = 256;
pub const MAX_PHYSICAL_DEVICE_NAME_SIZE: usize = 256;
pub const UUID_SIZE: usize = 16;
pub const LUID_SIZE: usize = 8;
pub const MAX_MEMORY_TYPES: usize = 32;
pub const MAX_MEMORY_HEAPS: usize = 16;

#[inline]
#[must_use]
pub const fn make_api_version(variant: u32, major: u32, minor: u32, patch: u32) -> u32 {
    (variant << 29) | (major << 22) | (minor << 12) | patch
}

pub const API_VERSION_1_0: u32 = make_api_version(0, 1, 0, 0);
pub const API_VERSION_1_1: u32 = make_api_version(0, 1, 1, 0);
pub const API_VERSION_1_2: u32 = make_api_version(0, 1, 2, 0);
pub const API_VERSION_1_3: u32 = make_api_version(0, 1, 3, 0);

// Instance extension names (9)
pub const KHR_SURFACE_NAME: &CStr = c"VK_KHR_surface";
pub const KHR_WAYLAND_SURFACE_NAME: &CStr = c"VK_KHR_wayland_surface";
pub const KHR_XCB_SURFACE_NAME: &CStr = c"VK_KHR_xcb_surface";
pub const KHR_XLIB_SURFACE_NAME: &CStr = c"VK_KHR_xlib_surface";
pub const KHR_ANDROID_SURFACE_NAME: &CStr = c"VK_KHR_android_surface";
pub const KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME: &CStr =
    c"VK_KHR_get_physical_device_properties2";
pub const EXT_SWAPCHAIN_COLORSPACE_NAME: &CStr = c"VK_EXT_swapchain_colorspace";
pub const EXT_DEBUG_UTILS_NAME: &CStr = c"VK_EXT_debug_utils";
pub const LUNARG_DIRECT_DRIVER_LOADING_NAME: &CStr = c"VK_LUNARG_direct_driver_loading";

// Device extension names (24)
pub const KHR_SWAPCHAIN_NAME: &CStr = c"VK_KHR_swapchain";
pub const KHR_16BIT_STORAGE_NAME: &CStr = c"VK_KHR_16bit_storage";
pub const KHR_SHADER_FLOAT16_INT8_NAME: &CStr = c"VK_KHR_shader_float16_int8";
pub const KHR_SWAPCHAIN_MUTABLE_FORMAT_NAME: &CStr = c"VK_KHR_swapchain_mutable_format";
pub const KHR_IMAGE_FORMAT_LIST_NAME: &CStr = c"VK_KHR_image_format_list";
pub const KHR_INCREMENTAL_PRESENT_NAME: &CStr = c"VK_KHR_incremental_present";
pub const GOOGLE_DISPLAY_TIMING_NAME: &CStr = c"VK_GOOGLE_display_timing";
pub const KHR_MAINTENANCE1_NAME: &CStr = c"VK_KHR_maintenance1";
pub const KHR_GET_MEMORY_REQUIREMENTS2_NAME: &CStr = c"VK_KHR_get_memory_requirements2";
pub const KHR_BIND_MEMORY2_NAME: &CStr = c"VK_KHR_bind_memory2";
pub const KHR_DEDICATED_ALLOCATION_NAME: &CStr = c"VK_KHR_dedicated_allocation";
pub const KHR_SAMPLER_YCBCR_CONVERSION_NAME: &CStr = c"VK_KHR_sampler_ycbcr_conversion";
pub const KHR_TIMELINE_SEMAPHORE_NAME: &CStr = c"VK_KHR_timeline_semaphore";
pub const KHR_DRAW_INDIRECT_COUNT_NAME: &CStr = c"VK_KHR_draw_indirect_count";
pub const KHR_EXTERNAL_MEMORY_FD_NAME: &CStr = c"VK_KHR_external_memory_fd";
pub const KHR_EXTERNAL_SEMAPHORE_FD_NAME: &CStr = c"VK_KHR_external_semaphore_fd";
pub const KHR_EXTERNAL_FENCE_FD_NAME: &CStr = c"VK_KHR_external_fence_fd";
pub const EXT_DESCRIPTOR_INDEXING_NAME: &CStr = c"VK_EXT_descriptor_indexing";
pub const EXT_MEMORY_BUDGET_NAME: &CStr = c"VK_EXT_memory_budget";
pub const EXT_PCI_BUS_INFO_NAME: &CStr = c"VK_EXT_pci_bus_info";
pub const EXT_QUEUE_FAMILY_FOREIGN_NAME: &CStr = c"VK_EXT_queue_family_foreign";
pub const EXT_EXTERNAL_MEMORY_DMA_BUF_NAME: &CStr = c"VK_EXT_external_memory_dma_buf";
pub const EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME: &CStr = c"VK_EXT_image_drm_format_modifier";
pub const EXT_PHYSICAL_DEVICE_DRM_NAME: &CStr = c"VK_EXT_physical_device_drm";
pub const EXT_FRAGMENT_DENSITY_MAP_NAME: &CStr = c"VK_EXT_fragment_density_map";
pub const EXT_FRAGMENT_DENSITY_MAP_2_NAME: &CStr = c"VK_EXT_fragment_density_map2";
pub const ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_NAME: &CStr =
    c"VK_ANDROID_external_memory_android_hardware_buffer";

pub type PFN_vkVoidFunction = Option<unsafe extern "system" fn()>;
pub type PFN_vkGetInstanceProcAddr =
    unsafe extern "system" fn(InstanceHandle, *const c_char) -> PFN_vkVoidFunction;
pub type PFN_vkGetDeviceProcAddr =
    unsafe extern "system" fn(DeviceHandle, *const c_char) -> PFN_vkVoidFunction;
pub type PFN_vkEnumerateInstanceExtensionProperties =
    unsafe extern "system" fn(*const c_char, *mut u32, *mut ExtensionProperties) -> Result;

/// `VkBaseOutStructure` header layout shared by every chainable Vulkan struct.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BaseOutStructure {
    pub s_type: StructureType,
    pub p_next: *mut BaseOutStructure,
}

/// Prepends `next` onto `head.p_next` without phantom lifetimes on struct types.
///
/// # Safety
/// Both `head` and `next` must begin with `(s_type: StructureType, p_next: *const/*mut c_void)`,
/// and `next` must remain live and pinned at its address for the duration of any Vulkan FFI call
/// reading or writing through `head`.
#[inline]
pub unsafe fn push_next<H, N>(head: &mut H, next: &mut N) {
    let h = ptr::from_mut(head).cast::<BaseOutStructure>();
    let n = ptr::from_mut(next).cast::<BaseOutStructure>();
    // SAFETY: caller upholds `VkBaseOutStructure` prefix layout and lifetime on `H` and `N`.
    unsafe {
        (*n).p_next = (*h).p_next;
        (*h).p_next = n;
    }
}

macro_rules! define_dispatchable_handle {
    ($($name:ident),* $(,)?) => {$(
        #[repr(transparent)]
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
        pub struct $name(pub usize);
        impl $name {
            #[inline] #[must_use] pub const fn null() -> Self { Self(0) }
            #[inline] #[must_use] pub const fn is_null(self) -> bool { self.0 == 0 }
            #[inline] #[must_use] pub const fn as_raw(self) -> u64 { self.0 as u64 }
            #[inline] #[must_use] pub const fn from_raw(raw: u64) -> Self { Self(raw as usize) }
        }
    )*};
}

macro_rules! define_nondispatchable_handle {
    ($($name:ident),* $(,)?) => {$(
        #[repr(transparent)]
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
        pub struct $name(pub u64);
        impl $name {
            #[inline] #[must_use] pub const fn null() -> Self { Self(0) }
            #[inline] #[must_use] pub const fn is_null(self) -> bool { self.0 == 0 }
            #[inline] #[must_use] pub const fn as_raw(self) -> u64 { self.0 }
            #[inline] #[must_use] pub const fn from_raw(raw: u64) -> Self { Self(raw) }
        }
    )*};
}

define_dispatchable_handle!(
    InstanceHandle,
    PhysicalDevice,
    DeviceHandle,
    Queue,
    CommandBuffer,
);

define_nondispatchable_handle!(
    Buffer,
    DeviceMemory,
    Image,
    ImageView,
    Sampler,
    SamplerYcbcrConversion,
    ShaderModule,
    Pipeline,
    PipelineCache,
    PipelineLayout,
    RenderPass,
    Framebuffer,
    DescriptorSetLayout,
    DescriptorPool,
    DescriptorSet,
    CommandPool,
    Fence,
    Semaphore,
    QueryPool,
    SurfaceKHR,
    SwapchainKHR,
);

macro_rules! define_enum {
    ($name:ident { $($variant:ident = $val:expr),* $(,)? }) => {
        #[repr(transparent)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
        pub struct $name(pub i32);
        impl $name {
            #[inline] #[must_use] pub const fn from_raw(x: i32) -> Self { Self(x) }
            #[inline] #[must_use] pub const fn as_raw(self) -> i32 { self.0 }
            $(pub const $variant: Self = Self($val);)*
        }
    };
}

macro_rules! define_bitflags {
    ($name:ident { $($bit:ident = $val:expr),* $(,)? }) => {
        #[repr(transparent)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
        pub struct $name(pub u32);
        impl $name {
            #[inline] #[must_use] pub const fn empty() -> Self { Self(0) }
            #[inline] #[must_use] pub const fn from_raw(x: u32) -> Self { Self(x) }
            #[inline] #[must_use] pub const fn as_raw(self) -> u32 { self.0 }
            #[inline] #[must_use] pub const fn is_empty(self) -> bool { self.0 == 0 }
            #[inline] #[must_use] pub const fn intersects(self, other: Self) -> bool { (self.0 & other.0) != 0 }
            #[inline] #[must_use] pub const fn contains(self, other: Self) -> bool { (self.0 & other.0) == other.0 }
            $(pub const $bit: Self = Self($val);)*
        }
        impl core::ops::BitOr for $name {
            type Output = Self;
            #[inline] fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl core::ops::BitOrAssign for $name {
            #[inline] fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl core::ops::BitAnd for $name {
            type Output = Self;
            #[inline] fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
        impl core::ops::BitAndAssign for $name {
            #[inline] fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; }
        }
        impl core::ops::Not for $name {
            type Output = Self;
            #[inline] fn not(self) -> Self { Self(!self.0) }
        }
    };
}

pub(crate) use {define_bitflags, define_enum};
