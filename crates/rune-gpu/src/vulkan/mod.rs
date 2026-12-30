//! Direct static Vulkan backend for Linux and Android (first-party `vk_ffi`).
//!
//! Zero-vtable concrete `Vulkan*` handles with a custom two-tier memory allocator (lowest-address
//! TLSF slabs `< 256 KiB` + capped `VkMemoryDedicatedAllocateInfo` allocations `>= 256 KiB`),
//! persistently mapped upload rings with slab lease pinning, generation-tagged mapped-range lease
//! guards, timeline-semaphore progress tracking with waiter-pinned `VkFence` ring fallback,
//! immediate `vkDestroyShaderModule` after pipeline creation (zero retained shader IR/SPIR-V),
//! cycle-free resource retirement, and full parity with Rune's Vulkan platform patches.

#![allow(unsafe_code)]

pub mod allocator;
pub mod buffer;
pub(crate) mod buffer_hazard;
pub mod command;
pub(crate) mod copy_check;
pub mod descriptors;
pub(crate) mod display_timing;
pub(crate) mod drm;
pub mod device;
#[cfg(target_os = "linux")]
pub(crate) mod icd_pin;
#[cfg(all(test, target_os = "linux"))]
mod icd_pin_tests;
pub(crate) mod indirect;
pub mod instance;
pub mod exports;
pub(crate) mod external_barrier;
pub(crate) mod format_features;
#[cfg(test)]
mod format_features_tests;
pub(crate) mod multiview;
#[cfg(test)]
mod multiview_tests;
pub(crate) mod pass_state;
#[cfg(test)]
#[path = "command_soundness_tests.rs"]
mod command_soundness_tests;
#[cfg(test)]
mod command_query_tests;
#[cfg(test)]
mod pass_state_tests;
pub mod pipeline;
pub(crate) mod pipeline_check;
#[cfg(test)]
mod pipeline_check_tests;
pub(crate) mod shader_f16;
#[cfg(test)]
mod shader_f16_tests;
pub(crate) mod spv_entry;
#[cfg(test)]
mod spv_entry_tests;
pub(crate) mod subgroup;
#[cfg(test)]
mod subgroup_tests;
pub mod query;
pub mod readback;
pub mod surface;
pub(crate) mod surface_cache;
pub mod swapchain;
pub mod sync;
pub mod texture;
pub use rune_vk_ffi as vk_ffi;

/// Standalone `rune-gpu` API types (bit-for-bit `wgpu-types` compatible, zero `wgpu` dependency).
pub mod types {
    pub use crate::types::*;
}

pub use allocator::{
    AllocationKind, AllocatorStats, DEDICATED_THRESHOLD, MAX_DEDICATED_DEVICE_IMAGES,
    MAX_DEDICATED_HOST_BUFFERS, MemoryClass, TlsfPool, VulkanAllocation, VulkanAllocator,
    compute_non_coherent_range, dedicated_device_image_cap, dedicated_host_buffer_cap,
};
pub use buffer::{UploadRef, UploadRing, UploadSliceGuard, VulkanBuffer};
pub use command::{
    ColorAttachment, DepthStencilAttachment, RenderPassDesc, VulkanCommandBuffer,
    VulkanCommandEncoder, VulkanComputePass, VulkanRenderPass,
};
pub use descriptors::{
    DescriptorArena, VulkanBindGroup, VulkanBindGroupEntry, VulkanBindGroupLayout,
    VulkanBindResource, VulkanPipelineLayout, VulkanSampler, VulkanTextureView,
};
pub use device::{
    DeviceKey, ImageAccessState, TextureMemoryKind, VulkanDevice, VulkanDeviceShared, VulkanTexture,
};
pub use instance::{
    VulkanAdapter, VulkanAdapterInfo, VulkanInstance, VulkanInstanceShared,
    VulkanPhysicalProperties, with_direct_drivers,
};
pub use pipeline::{
    COMMAND_SHRINK_FACTOR, COMMAND_SPIKE_MIN, COOLDOWN_RESETS, ColorTargetDesc,
    ComputePipelineDesc, PoolTrimEffect, PoolTrimEvent, PoolTrimState, RenderPassKey,
    RenderPipelineDesc, ShaderError, VertexBufferDesc, VulkanComputePipeline,
    VulkanPipelineCache, VulkanRenderPipeline, VulkanShaderModule,
};
pub use query::{VulkanExternalTexture, VulkanQuerySet};
pub use readback::{BufferMapState, MapGeneration, MappedLease, MappedLeaseMut};
pub use surface::VulkanSurface;
pub use swapchain::{
    AcquireOutcome, PresentRects, PresentRectsMode, VulkanSurfaceTexture, VulkanSwapchain,
    clamp_present_rect,
};
pub use sync::{RetainedObject, RetainedResources, VulkanQueue, VulkanQueueWait, VulkanSync};

#[inline]
pub(crate) fn lock_unpoison<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
pub(crate) fn try_lock_unpoison<T>(
    mutex: &std::sync::Mutex<T>,
) -> Option<std::sync::MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[inline]
pub(crate) fn check_same_device(
    a: &std::sync::Arc<VulkanDeviceShared>,
    b: &std::sync::Arc<VulkanDeviceShared>,
) -> Result<(), VulkanError> {
    if std::sync::Arc::ptr_eq(a, b) {
        Ok(())
    } else {
        Err(VulkanError::InvalidArgument("cross-device Vulkan resource"))
    }
}

use core::fmt;

use self::vk_ffi as vk;

use crate::types::{
    AddressMode, Extent3d, Origin3d, AstcBlock, AstcChannel, BlendFactor, BlendOperation, BufferUsages,
    CompareFunction, Face, FilterMode, FrontFace, IndexFormat, MipmapFilterMode, PolygonMode,
    PrimitiveTopology, SamplerBorderColor, ShaderStages, StencilOperation, TextureAspect,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDimension, VertexFormat,
};

/// Unified error type returned by Rune's direct Vulkan backend.
#[derive(Debug)]
pub enum VulkanError {
    Loader(String),
    Vulkan { op: &'static str, code: vk::Result },
    DeviceLost,
    OutOfMemory,
    BufferMapped,
    InvalidArgument(&'static str),
    Shader(ShaderError),
    Surface(String),
    Unsupported(&'static str),
    WrongSubmissionIndex { requested: u64, last: u64 },
}

impl VulkanError {
    #[inline]
    pub fn from_vk(op: &'static str, code: vk::Result) -> Self {
        match code {
            vk::Result::ERROR_DEVICE_LOST => Self::DeviceLost,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => {
                Self::OutOfMemory
            }
            _ => Self::Vulkan { op, code },
        }
    }

    /// Whether this error confirms that no usable Vulkan loader or compatible driver exists
    /// (permanent absence) rather than a transient initialization, enumeration, or device failure.
    #[must_use]
    pub fn is_permanent_absence(&self) -> bool {
        match self {
            Self::Loader(_) => true,
            Self::Vulkan { code, .. } => *code == vk::Result::ERROR_INCOMPATIBLE_DRIVER,
            Self::DeviceLost
            | Self::OutOfMemory
            | Self::BufferMapped
            | Self::InvalidArgument(_)
            | Self::Shader(_)
            | Self::Surface(_)
            | Self::Unsupported(_)
            | Self::WrongSubmissionIndex { .. } => false,
        }
    }
}

impl fmt::Display for VulkanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loader(msg) => write!(f, "Vulkan loader error: {msg}"),
            Self::Vulkan { op, code } => write!(f, "Vulkan {op} failed: {code:?}"),
            Self::DeviceLost => f.write_str("Vulkan device lost"),
            Self::OutOfMemory => f.write_str("Vulkan out of memory"),
            Self::BufferMapped => f.write_str("buffer is mapped or pending map during submission"),
            Self::InvalidArgument(msg) => write!(f, "invalid Vulkan argument: {msg}"),
            Self::Shader(err) => write!(f, "Vulkan shader error: {err}"),
            Self::Surface(msg) => write!(f, "Vulkan surface error: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported Vulkan feature: {msg}"),
            Self::WrongSubmissionIndex { requested, last } => {
                write!(f, "wrong submission index {requested} (last submitted: {last})")
            }
        }
    }
}

impl core::error::Error for VulkanError {}

impl From<ShaderError> for VulkanError {
    fn from(err: ShaderError) -> Self { Self::Shader(err) }
}

/// Maps `TextureFormat` to its Vulkan `vk::Format`.
#[must_use]
pub const fn texture_format_to_vk(format: TextureFormat) -> vk::Format {
    match format {
        TextureFormat::R8Unorm => vk::Format::R8_UNORM,
        TextureFormat::R8Snorm => vk::Format::R8_SNORM,
        TextureFormat::R8Uint => vk::Format::R8_UINT,
        TextureFormat::R8Sint => vk::Format::R8_SINT,
        TextureFormat::R16Uint => vk::Format::R16_UINT,
        TextureFormat::R16Sint => vk::Format::R16_SINT,
        TextureFormat::R16Unorm => vk::Format::R16_UNORM,
        TextureFormat::R16Snorm => vk::Format::R16_SNORM,
        TextureFormat::R16Float => vk::Format::R16_SFLOAT,
        TextureFormat::Rg8Unorm => vk::Format::R8G8_UNORM,
        TextureFormat::Rg8Snorm => vk::Format::R8G8_SNORM,
        TextureFormat::Rg8Uint => vk::Format::R8G8_UINT,
        TextureFormat::Rg8Sint => vk::Format::R8G8_SINT,
        TextureFormat::R32Uint => vk::Format::R32_UINT,
        TextureFormat::R32Sint => vk::Format::R32_SINT,
        TextureFormat::R32Float => vk::Format::R32_SFLOAT,
        TextureFormat::Rg16Uint => vk::Format::R16G16_UINT,
        TextureFormat::Rg16Sint => vk::Format::R16G16_SINT,
        TextureFormat::Rg16Unorm => vk::Format::R16G16_UNORM,
        TextureFormat::Rg16Snorm => vk::Format::R16G16_SNORM,
        TextureFormat::Rg16Float => vk::Format::R16G16_SFLOAT,
        TextureFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
        TextureFormat::Rgba8UnormSrgb => vk::Format::R8G8B8A8_SRGB,
        TextureFormat::Rgba8Snorm => vk::Format::R8G8B8A8_SNORM,
        TextureFormat::Rgba8Uint => vk::Format::R8G8B8A8_UINT,
        TextureFormat::Rgba8Sint => vk::Format::R8G8B8A8_SINT,
        TextureFormat::Bgra8Unorm => vk::Format::B8G8R8A8_UNORM,
        TextureFormat::Bgra8UnormSrgb => vk::Format::B8G8R8A8_SRGB,
        TextureFormat::Rgb9e5Ufloat => vk::Format::E5B9G9R9_UFLOAT_PACK32,
        TextureFormat::Rgb10a2Uint => vk::Format::A2B10G10R10_UINT_PACK32,
        TextureFormat::Rgb10a2Unorm => vk::Format::A2B10G10R10_UNORM_PACK32,
        TextureFormat::Rg11b10Ufloat => vk::Format::B10G11R11_UFLOAT_PACK32,
        TextureFormat::R64Uint => vk::Format::R64_UINT,
        TextureFormat::Rg32Uint => vk::Format::R32G32_UINT,
        TextureFormat::Rg32Sint => vk::Format::R32G32_SINT,
        TextureFormat::Rg32Float => vk::Format::R32G32_SFLOAT,
        TextureFormat::Rgba16Uint => vk::Format::R16G16B16A16_UINT,
        TextureFormat::Rgba16Sint => vk::Format::R16G16B16A16_SINT,
        TextureFormat::Rgba16Unorm => vk::Format::R16G16B16A16_UNORM,
        TextureFormat::Rgba16Snorm => vk::Format::R16G16B16A16_SNORM,
        TextureFormat::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
        TextureFormat::Rgba32Uint => vk::Format::R32G32B32A32_UINT,
        TextureFormat::Rgba32Sint => vk::Format::R32G32B32A32_SINT,
        TextureFormat::Rgba32Float => vk::Format::R32G32B32A32_SFLOAT,
        TextureFormat::Stencil8 => vk::Format::S8_UINT,
        TextureFormat::Depth16Unorm => vk::Format::D16_UNORM,
        TextureFormat::Depth24Plus => vk::Format::D32_SFLOAT,
        TextureFormat::Depth24PlusStencil8 => vk::Format::D24_UNORM_S8_UINT,
        TextureFormat::Depth32Float => vk::Format::D32_SFLOAT,
        TextureFormat::Depth32FloatStencil8 => vk::Format::D32_SFLOAT_S8_UINT,
        TextureFormat::NV12 => vk::Format::G8_B8R8_2PLANE_420_UNORM,
        TextureFormat::P010 => vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
        TextureFormat::AYUV => vk::Format::R8G8B8A8_UNORM,
        TextureFormat::Y410 => vk::Format::A2B10G10R10_UNORM_PACK32,
        TextureFormat::Bc1RgbaUnorm => vk::Format::BC1_RGBA_UNORM_BLOCK,
        TextureFormat::Bc1RgbaUnormSrgb => vk::Format::BC1_RGBA_SRGB_BLOCK,
        TextureFormat::Bc2RgbaUnorm => vk::Format::BC2_UNORM_BLOCK,
        TextureFormat::Bc2RgbaUnormSrgb => vk::Format::BC2_SRGB_BLOCK,
        TextureFormat::Bc3RgbaUnorm => vk::Format::BC3_UNORM_BLOCK,
        TextureFormat::Bc3RgbaUnormSrgb => vk::Format::BC3_SRGB_BLOCK,
        TextureFormat::Bc4RUnorm => vk::Format::BC4_UNORM_BLOCK,
        TextureFormat::Bc4RSnorm => vk::Format::BC4_SNORM_BLOCK,
        TextureFormat::Bc5RgUnorm => vk::Format::BC5_UNORM_BLOCK,
        TextureFormat::Bc5RgSnorm => vk::Format::BC5_SNORM_BLOCK,
        TextureFormat::Bc6hRgbUfloat => vk::Format::BC6H_UFLOAT_BLOCK,
        TextureFormat::Bc6hRgbFloat => vk::Format::BC6H_SFLOAT_BLOCK,
        TextureFormat::Bc7RgbaUnorm => vk::Format::BC7_UNORM_BLOCK,
        TextureFormat::Bc7RgbaUnormSrgb => vk::Format::BC7_SRGB_BLOCK,
        TextureFormat::Etc2Rgb8Unorm => vk::Format::ETC2_R8G8B8_UNORM_BLOCK,
        TextureFormat::Etc2Rgb8UnormSrgb => vk::Format::ETC2_R8G8B8_SRGB_BLOCK,
        TextureFormat::Etc2Rgb8A1Unorm => vk::Format::ETC2_R8G8B8A1_UNORM_BLOCK,
        TextureFormat::Etc2Rgb8A1UnormSrgb => vk::Format::ETC2_R8G8B8A1_SRGB_BLOCK,
        TextureFormat::Etc2Rgba8Unorm => vk::Format::ETC2_R8G8B8A8_UNORM_BLOCK,
        TextureFormat::Etc2Rgba8UnormSrgb => vk::Format::ETC2_R8G8B8A8_SRGB_BLOCK,
        TextureFormat::EacR11Unorm => vk::Format::EAC_R11_UNORM_BLOCK,
        TextureFormat::EacR11Snorm => vk::Format::EAC_R11_SNORM_BLOCK,
        TextureFormat::EacRg11Unorm => vk::Format::EAC_R11G11_UNORM_BLOCK,
        TextureFormat::EacRg11Snorm => vk::Format::EAC_R11G11_SNORM_BLOCK,
        TextureFormat::Astc { block, channel } => astc_format_to_vk(block, channel),
    }
}

const fn astc_format_to_vk(block: AstcBlock, channel: AstcChannel) -> vk::Format {
    use AstcBlock as B;
    use AstcChannel as C;
    match (block, channel) {
        (B::B4x4, C::Unorm) => vk::Format::ASTC_4X4_UNORM_BLOCK,
        (B::B4x4, C::UnormSrgb) => vk::Format::ASTC_4X4_SRGB_BLOCK,
        (B::B4x4, C::Hdr) => vk::Format::ASTC_4X4_SFLOAT_BLOCK,
        (B::B5x4, C::Unorm) => vk::Format::ASTC_5X4_UNORM_BLOCK,
        (B::B5x4, C::UnormSrgb) => vk::Format::ASTC_5X4_SRGB_BLOCK,
        (B::B5x4, C::Hdr) => vk::Format::ASTC_5X4_SFLOAT_BLOCK,
        (B::B5x5, C::Unorm) => vk::Format::ASTC_5X5_UNORM_BLOCK,
        (B::B5x5, C::UnormSrgb) => vk::Format::ASTC_5X5_SRGB_BLOCK,
        (B::B5x5, C::Hdr) => vk::Format::ASTC_5X5_SFLOAT_BLOCK,
        (B::B6x5, C::Unorm) => vk::Format::ASTC_6X5_UNORM_BLOCK,
        (B::B6x5, C::UnormSrgb) => vk::Format::ASTC_6X5_SRGB_BLOCK,
        (B::B6x5, C::Hdr) => vk::Format::ASTC_6X5_SFLOAT_BLOCK,
        (B::B6x6, C::Unorm) => vk::Format::ASTC_6X6_UNORM_BLOCK,
        (B::B6x6, C::UnormSrgb) => vk::Format::ASTC_6X6_SRGB_BLOCK,
        (B::B6x6, C::Hdr) => vk::Format::ASTC_6X6_SFLOAT_BLOCK,
        (B::B8x5, C::Unorm) => vk::Format::ASTC_8X5_UNORM_BLOCK,
        (B::B8x5, C::UnormSrgb) => vk::Format::ASTC_8X5_SRGB_BLOCK,
        (B::B8x5, C::Hdr) => vk::Format::ASTC_8X5_SFLOAT_BLOCK,
        (B::B8x6, C::Unorm) => vk::Format::ASTC_8X6_UNORM_BLOCK,
        (B::B8x6, C::UnormSrgb) => vk::Format::ASTC_8X6_SRGB_BLOCK,
        (B::B8x6, C::Hdr) => vk::Format::ASTC_8X6_SFLOAT_BLOCK,
        (B::B8x8, C::Unorm) => vk::Format::ASTC_8X8_UNORM_BLOCK,
        (B::B8x8, C::UnormSrgb) => vk::Format::ASTC_8X8_SRGB_BLOCK,
        (B::B8x8, C::Hdr) => vk::Format::ASTC_8X8_SFLOAT_BLOCK,
        (B::B10x5, C::Unorm) => vk::Format::ASTC_10X5_UNORM_BLOCK,
        (B::B10x5, C::UnormSrgb) => vk::Format::ASTC_10X5_SRGB_BLOCK,
        (B::B10x5, C::Hdr) => vk::Format::ASTC_10X5_SFLOAT_BLOCK,
        (B::B10x6, C::Unorm) => vk::Format::ASTC_10X6_UNORM_BLOCK,
        (B::B10x6, C::UnormSrgb) => vk::Format::ASTC_10X6_SRGB_BLOCK,
        (B::B10x6, C::Hdr) => vk::Format::ASTC_10X6_SFLOAT_BLOCK,
        (B::B10x8, C::Unorm) => vk::Format::ASTC_10X8_UNORM_BLOCK,
        (B::B10x8, C::UnormSrgb) => vk::Format::ASTC_10X8_SRGB_BLOCK,
        (B::B10x8, C::Hdr) => vk::Format::ASTC_10X8_SFLOAT_BLOCK,
        (B::B10x10, C::Unorm) => vk::Format::ASTC_10X10_UNORM_BLOCK,
        (B::B10x10, C::UnormSrgb) => vk::Format::ASTC_10X10_SRGB_BLOCK,
        (B::B10x10, C::Hdr) => vk::Format::ASTC_10X10_SFLOAT_BLOCK,
        (B::B12x10, C::Unorm) => vk::Format::ASTC_12X10_UNORM_BLOCK,
        (B::B12x10, C::UnormSrgb) => vk::Format::ASTC_12X10_SRGB_BLOCK,
        (B::B12x10, C::Hdr) => vk::Format::ASTC_12X10_SFLOAT_BLOCK,
        (B::B12x12, C::Unorm) => vk::Format::ASTC_12X12_UNORM_BLOCK,
        (B::B12x12, C::UnormSrgb) => vk::Format::ASTC_12X12_SRGB_BLOCK,
        (B::B12x12, C::Hdr) => vk::Format::ASTC_12X12_SFLOAT_BLOCK,
    }
}

#[must_use]
pub const fn vk_format_to_texture_format(format: vk::Format) -> Option<TextureFormat> {
    match format {
        vk::Format::B8G8R8A8_UNORM => Some(TextureFormat::Bgra8Unorm),
        vk::Format::B8G8R8A8_SRGB => Some(TextureFormat::Bgra8UnormSrgb),
        vk::Format::R8G8B8A8_UNORM => Some(TextureFormat::Rgba8Unorm),
        vk::Format::R8G8B8A8_SRGB => Some(TextureFormat::Rgba8UnormSrgb),
        vk::Format::R16G16B16A16_SFLOAT => Some(TextureFormat::Rgba16Float),
        vk::Format::A2B10G10R10_UNORM_PACK32 => Some(TextureFormat::Rgb10a2Unorm),
        _ => None,
    }
}

#[must_use]
pub const fn vertex_format_to_vk(format: VertexFormat) -> vk::Format {
    match format {
        VertexFormat::Uint8 => vk::Format::R8_UINT,
        VertexFormat::Uint8x2 => vk::Format::R8G8_UINT,
        VertexFormat::Uint8x4 => vk::Format::R8G8B8A8_UINT,
        VertexFormat::Sint8 => vk::Format::R8_SINT,
        VertexFormat::Sint8x2 => vk::Format::R8G8_SINT,
        VertexFormat::Sint8x4 => vk::Format::R8G8B8A8_SINT,
        VertexFormat::Unorm8 => vk::Format::R8_UNORM,
        VertexFormat::Unorm8x2 => vk::Format::R8G8_UNORM,
        VertexFormat::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
        VertexFormat::Snorm8 => vk::Format::R8_SNORM,
        VertexFormat::Snorm8x2 => vk::Format::R8G8_SNORM,
        VertexFormat::Snorm8x4 => vk::Format::R8G8B8A8_SNORM,
        VertexFormat::Uint16 => vk::Format::R16_UINT,
        VertexFormat::Uint16x2 => vk::Format::R16G16_UINT,
        VertexFormat::Uint16x4 => vk::Format::R16G16B16A16_UINT,
        VertexFormat::Sint16 => vk::Format::R16_SINT,
        VertexFormat::Sint16x2 => vk::Format::R16G16_SINT,
        VertexFormat::Sint16x4 => vk::Format::R16G16B16A16_SINT,
        VertexFormat::Unorm16 => vk::Format::R16_UNORM,
        VertexFormat::Unorm16x2 => vk::Format::R16G16_UNORM,
        VertexFormat::Unorm16x4 => vk::Format::R16G16B16A16_UNORM,
        VertexFormat::Snorm16 => vk::Format::R16_SNORM,
        VertexFormat::Snorm16x2 => vk::Format::R16G16_SNORM,
        VertexFormat::Snorm16x4 => vk::Format::R16G16B16A16_SNORM,
        VertexFormat::Float16 => vk::Format::R16_SFLOAT,
        VertexFormat::Float16x2 => vk::Format::R16G16_SFLOAT,
        VertexFormat::Float16x4 => vk::Format::R16G16B16A16_SFLOAT,
        VertexFormat::Float32 => vk::Format::R32_SFLOAT,
        VertexFormat::Float32x2 => vk::Format::R32G32_SFLOAT,
        VertexFormat::Float32x3 => vk::Format::R32G32B32_SFLOAT,
        VertexFormat::Float32x4 => vk::Format::R32G32B32A32_SFLOAT,
        VertexFormat::Uint32 => vk::Format::R32_UINT,
        VertexFormat::Uint32x2 => vk::Format::R32G32_UINT,
        VertexFormat::Uint32x3 => vk::Format::R32G32B32_UINT,
        VertexFormat::Uint32x4 => vk::Format::R32G32B32A32_UINT,
        VertexFormat::Sint32 => vk::Format::R32_SINT,
        VertexFormat::Sint32x2 => vk::Format::R32G32_SINT,
        VertexFormat::Sint32x3 => vk::Format::R32G32B32_SINT,
        VertexFormat::Sint32x4 => vk::Format::R32G32B32A32_SINT,
        VertexFormat::Float64 => vk::Format::R64_SFLOAT,
        VertexFormat::Float64x2 => vk::Format::R64G64_SFLOAT,
        VertexFormat::Float64x3 => vk::Format::R64G64B64_SFLOAT,
        VertexFormat::Float64x4 => vk::Format::R64G64B64A64_SFLOAT,
        VertexFormat::Unorm10_10_10_2 => vk::Format::A2B10G10R10_UNORM_PACK32,
        VertexFormat::Unorm8x4Bgra => vk::Format::B8G8R8A8_UNORM,
    }
}

#[must_use]
pub fn texture_aspect_flags(format: TextureFormat, aspect: TextureAspect) -> vk::ImageAspectFlags {
    match aspect {
        TextureAspect::All => {
            let mut flags = vk::ImageAspectFlags::empty();
            if format.has_depth_aspect() { flags |= vk::ImageAspectFlags::DEPTH; }
            if format.has_stencil_aspect() { flags |= vk::ImageAspectFlags::STENCIL; }
            if flags.is_empty() { vk::ImageAspectFlags::COLOR } else { flags }
        }
        TextureAspect::DepthOnly => vk::ImageAspectFlags::DEPTH,
        TextureAspect::StencilOnly => vk::ImageAspectFlags::STENCIL,
        TextureAspect::Plane0 => vk::ImageAspectFlags::PLANE_0,
        TextureAspect::Plane1 => vk::ImageAspectFlags::PLANE_1,
        TextureAspect::Plane2 => vk::ImageAspectFlags::PLANE_2,
    }
}

#[must_use]
pub fn buffer_usage_to_vk(usage: BufferUsages) -> vk::BufferUsageFlags {
    let mut flags = vk::BufferUsageFlags::empty();
    if usage.contains(BufferUsages::COPY_SRC) { flags |= vk::BufferUsageFlags::TRANSFER_SRC; }
    if usage.contains(BufferUsages::COPY_DST) { flags |= vk::BufferUsageFlags::TRANSFER_DST; }
    if usage.contains(BufferUsages::INDEX) { flags |= vk::BufferUsageFlags::INDEX_BUFFER; }
    if usage.contains(BufferUsages::VERTEX) { flags |= vk::BufferUsageFlags::VERTEX_BUFFER; }
    if usage.contains(BufferUsages::UNIFORM) { flags |= vk::BufferUsageFlags::UNIFORM_BUFFER; }
    if usage.contains(BufferUsages::STORAGE) { flags |= vk::BufferUsageFlags::STORAGE_BUFFER; }
    if usage.contains(BufferUsages::INDIRECT) { flags |= vk::BufferUsageFlags::INDIRECT_BUFFER; }
    if usage.contains(BufferUsages::QUERY_RESOLVE) { flags |= vk::BufferUsageFlags::TRANSFER_DST; }
    if flags.is_empty() {
        flags = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
    }
    flags
}

#[must_use]
pub fn texture_usage_to_vk(usage: TextureUsages, format: TextureFormat) -> vk::ImageUsageFlags {
    let mut flags = vk::ImageUsageFlags::empty();
    if usage.contains(TextureUsages::COPY_SRC) { flags |= vk::ImageUsageFlags::TRANSFER_SRC; }
    if usage.contains(TextureUsages::COPY_DST) { flags |= vk::ImageUsageFlags::TRANSFER_DST; }
    if usage.contains(TextureUsages::TEXTURE_BINDING) { flags |= vk::ImageUsageFlags::SAMPLED; }
    if usage.contains(TextureUsages::STORAGE_BINDING) { flags |= vk::ImageUsageFlags::STORAGE; }
    if usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        flags |= if format.is_depth_stencil_format() {
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
        } else {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        };
    }
    if usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) { flags |= vk::ImageUsageFlags::TRANSIENT_ATTACHMENT; }
    flags
}

#[must_use]
pub const fn texture_dim_to_vk(dim: TextureDimension) -> vk::ImageType {
    match dim {
        TextureDimension::D1 => vk::ImageType::TYPE_1D,
        TextureDimension::D2 => vk::ImageType::TYPE_2D,
        TextureDimension::D3 => vk::ImageType::TYPE_3D,
    }
}

#[must_use]
pub const fn texture_view_dim_to_vk(dim: TextureViewDimension) -> vk::ImageViewType {
    match dim {
        TextureViewDimension::D1 => vk::ImageViewType::TYPE_1D,
        TextureViewDimension::D2 => vk::ImageViewType::TYPE_2D,
        TextureViewDimension::D2Array => vk::ImageViewType::TYPE_2D_ARRAY,
        TextureViewDimension::Cube => vk::ImageViewType::CUBE,
        TextureViewDimension::CubeArray => vk::ImageViewType::CUBE_ARRAY,
        TextureViewDimension::D3 => vk::ImageViewType::TYPE_3D,
    }
}

#[must_use]
pub fn shader_stages_to_vk(stages: ShaderStages) -> vk::ShaderStageFlags {
    let mut flags = vk::ShaderStageFlags::empty();
    if stages.contains(ShaderStages::VERTEX) { flags |= vk::ShaderStageFlags::VERTEX; }
    if stages.contains(ShaderStages::FRAGMENT) { flags |= vk::ShaderStageFlags::FRAGMENT; }
    if stages.contains(ShaderStages::COMPUTE) { flags |= vk::ShaderStageFlags::COMPUTE; }
    flags
}

#[must_use]
pub const fn compare_fn_to_vk(func: CompareFunction) -> vk::CompareOp {
    match func {
        CompareFunction::Never => vk::CompareOp::NEVER,
        CompareFunction::Less => vk::CompareOp::LESS,
        CompareFunction::Equal => vk::CompareOp::EQUAL,
        CompareFunction::LessEqual => vk::CompareOp::LESS_OR_EQUAL,
        CompareFunction::Greater => vk::CompareOp::GREATER,
        CompareFunction::NotEqual => vk::CompareOp::NOT_EQUAL,
        CompareFunction::GreaterEqual => vk::CompareOp::GREATER_OR_EQUAL,
        CompareFunction::Always => vk::CompareOp::ALWAYS,
    }
}

#[must_use]
pub const fn stencil_op_to_vk(op: StencilOperation) -> vk::StencilOp {
    match op {
        StencilOperation::Keep => vk::StencilOp::KEEP,
        StencilOperation::Zero => vk::StencilOp::ZERO,
        StencilOperation::Replace => vk::StencilOp::REPLACE,
        StencilOperation::Invert => vk::StencilOp::INVERT,
        StencilOperation::IncrementClamp => vk::StencilOp::INCREMENT_AND_CLAMP,
        StencilOperation::DecrementClamp => vk::StencilOp::DECREMENT_AND_CLAMP,
        StencilOperation::IncrementWrap => vk::StencilOp::INCREMENT_AND_WRAP,
        StencilOperation::DecrementWrap => vk::StencilOp::DECREMENT_AND_WRAP,
    }
}

#[must_use]
pub const fn blend_factor_to_vk(factor: BlendFactor) -> vk::BlendFactor {
    match factor {
        BlendFactor::Zero => vk::BlendFactor::ZERO,
        BlendFactor::One => vk::BlendFactor::ONE,
        BlendFactor::Src => vk::BlendFactor::SRC_COLOR,
        BlendFactor::OneMinusSrc => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        BlendFactor::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        BlendFactor::Dst => vk::BlendFactor::DST_COLOR,
        BlendFactor::OneMinusDst => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        BlendFactor::DstAlpha => vk::BlendFactor::DST_ALPHA,
        BlendFactor::OneMinusDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        BlendFactor::SrcAlphaSaturated => vk::BlendFactor::SRC_ALPHA_SATURATE,
        BlendFactor::Constant => vk::BlendFactor::CONSTANT_COLOR,
        BlendFactor::OneMinusConstant => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        BlendFactor::Src1 => vk::BlendFactor::SRC1_COLOR,
        BlendFactor::OneMinusSrc1 => vk::BlendFactor::ONE_MINUS_SRC1_COLOR,
        BlendFactor::Src1Alpha => vk::BlendFactor::SRC1_ALPHA,
        BlendFactor::OneMinusSrc1Alpha => vk::BlendFactor::ONE_MINUS_SRC1_ALPHA,
    }
}

#[must_use]
pub const fn blend_op_to_vk(op: BlendOperation) -> vk::BlendOp {
    match op {
        BlendOperation::Add => vk::BlendOp::ADD,
        BlendOperation::Subtract => vk::BlendOp::SUBTRACT,
        BlendOperation::ReverseSubtract => vk::BlendOp::REVERSE_SUBTRACT,
        BlendOperation::Min => vk::BlendOp::MIN,
        BlendOperation::Max => vk::BlendOp::MAX,
    }
}

#[must_use]
pub const fn topology_to_vk(topology: PrimitiveTopology) -> vk::PrimitiveTopology {
    match topology {
        PrimitiveTopology::PointList => vk::PrimitiveTopology::POINT_LIST,
        PrimitiveTopology::LineList => vk::PrimitiveTopology::LINE_LIST,
        PrimitiveTopology::LineStrip => vk::PrimitiveTopology::LINE_STRIP,
        PrimitiveTopology::TriangleList => vk::PrimitiveTopology::TRIANGLE_LIST,
        PrimitiveTopology::TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
    }
}

#[must_use]
pub const fn polygon_mode_to_vk(mode: PolygonMode) -> vk::PolygonMode {
    match mode {
        PolygonMode::Fill => vk::PolygonMode::FILL,
        PolygonMode::Line => vk::PolygonMode::LINE,
        PolygonMode::Point => vk::PolygonMode::POINT,
    }
}

#[must_use]
pub const fn cull_mode_to_vk(face: Option<Face>) -> vk::CullModeFlags {
    match face {
        None => vk::CullModeFlags::NONE,
        Some(Face::Front) => vk::CullModeFlags::FRONT,
        Some(Face::Back) => vk::CullModeFlags::BACK,
    }
}

#[must_use]
pub const fn front_face_to_vk(face: FrontFace) -> vk::FrontFace {
    match face {
        FrontFace::Ccw => vk::FrontFace::COUNTER_CLOCKWISE,
        FrontFace::Cw => vk::FrontFace::CLOCKWISE,
    }
}

#[must_use]
pub const fn index_format_to_vk(fmt: IndexFormat) -> vk::IndexType {
    match fmt {
        IndexFormat::Uint16 => vk::IndexType::UINT16,
        IndexFormat::Uint32 => vk::IndexType::UINT32,
    }
}

#[must_use]
pub const fn filter_to_vk(mode: FilterMode) -> vk::Filter {
    match mode {
        FilterMode::Nearest => vk::Filter::NEAREST,
        FilterMode::Linear => vk::Filter::LINEAR,
    }
}

#[must_use]
pub const fn mipmap_filter_to_vk(mode: MipmapFilterMode) -> vk::SamplerMipmapMode {
    match mode {
        MipmapFilterMode::Nearest => vk::SamplerMipmapMode::NEAREST,
        MipmapFilterMode::Linear => vk::SamplerMipmapMode::LINEAR,
    }
}

#[must_use]
pub const fn address_mode_to_vk(mode: AddressMode) -> vk::SamplerAddressMode {
    match mode {
        AddressMode::ClampToEdge => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        AddressMode::Repeat => vk::SamplerAddressMode::REPEAT,
        AddressMode::MirrorRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
        AddressMode::ClampToBorder => vk::SamplerAddressMode::CLAMP_TO_BORDER,
    }
}

#[must_use]
pub const fn border_color_to_vk(color: SamplerBorderColor) -> vk::BorderColor {
    match color {
        SamplerBorderColor::TransparentBlack | SamplerBorderColor::Zero => {
            vk::BorderColor::FLOAT_TRANSPARENT_BLACK
        }
        SamplerBorderColor::OpaqueBlack => vk::BorderColor::FLOAT_OPAQUE_BLACK,
        SamplerBorderColor::OpaqueWhite => vk::BorderColor::FLOAT_OPAQUE_WHITE,
    }
}

/// Maps a supported Vulkan power-of-two sample count (`1, 2, 4, 8, 16`) to `vk::SampleCountFlags`.
#[must_use]
pub const fn try_sample_count_to_vk(count: u32) -> Option<vk::SampleCountFlags> {
    match count {
        1 => Some(vk::SampleCountFlags::TYPE_1),
        2 => Some(vk::SampleCountFlags::TYPE_2),
        4 => Some(vk::SampleCountFlags::TYPE_4),
        8 => Some(vk::SampleCountFlags::TYPE_8),
        16 => Some(vk::SampleCountFlags::TYPE_16),
        _ => None,
    }
}

#[must_use]
pub const fn sample_count_to_vk(count: u32) -> vk::SampleCountFlags {
    match try_sample_count_to_vk(count) {
        Some(flag) => flag,
        None => vk::SampleCountFlags::TYPE_1,
    }
}
pub(crate) fn validate_buffer_span(buf_size: u64, offset: u64, size: u64) -> Result<(), VulkanError> {
    if offset.checked_add(size).is_none_or(|end| end > buf_size) {
        return Err(VulkanError::InvalidArgument("buffer copy range out of bounds"));
    }
    Ok(())
}

/// Validates copy bounds and computes texel-unit `buffer_row_length` (P1-8).
#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn build_buf_img_copy(
    buf_size: u64,
    buffer_offset: u64,
    bytes_per_row: u32,
    rows_per_image: u32,
    tex: &VulkanTexture,
    mip_level: u32,
    origin: Origin3d,
    extent: Extent3d,
) -> Result<vk::BufferImageCopy, VulkanError> {
    copy_check::build_buf_img_copy_checked(
        buf_size,
        buffer_offset,
        bytes_per_row,
        rows_per_image,
        copy_check::CopyTextureMeta::from_texture(tex),
        mip_level,
        origin,
        extent,
        TextureAspect::All,
    )?
    .ok_or(VulkanError::InvalidArgument("copy texture extent must be non-zero"))
}

pub(crate) const fn state_for_layout(layout: vk::ImageLayout) -> ImageAccessState {
    match layout {
        vk::ImageLayout::UNDEFINED => ImageAccessState::UNDEFINED,
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::TRANSFER,
            access: vk::AccessFlags::TRANSFER_READ,
        },
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::TRANSFER,
            access: vk::AccessFlags::TRANSFER_WRITE,
        },
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            access: vk::AccessFlags::from_raw(
                vk::AccessFlags::COLOR_ATTACHMENT_READ.as_raw()
                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE.as_raw(),
            ),
        },
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::from_raw(
                vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS.as_raw()
                    | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS.as_raw(),
            ),
            access: vk::AccessFlags::from_raw(
                vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ.as_raw()
                    | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE.as_raw(),
            ),
        },
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::from_raw(
                vk::PipelineStageFlags::VERTEX_SHADER.as_raw()
                    | vk::PipelineStageFlags::FRAGMENT_SHADER.as_raw()
                    | vk::PipelineStageFlags::COMPUTE_SHADER.as_raw(),
            ),
            access: vk::AccessFlags::SHADER_READ,
        },
        vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT,
            access: vk::AccessFlags::FRAGMENT_DENSITY_MAP_READ_EXT,
        },
        vk::ImageLayout::PRESENT_SRC_KHR => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            access: vk::AccessFlags::empty(),
        },
        _ => ImageAccessState {
            layout,
            stage: vk::PipelineStageFlags::ALL_COMMANDS,
            access: vk::AccessFlags::from_raw(
                vk::AccessFlags::SHADER_READ.as_raw()
                    | vk::AccessFlags::SHADER_WRITE.as_raw()
                    | vk::AccessFlags::MEMORY_READ.as_raw()
                    | vk::AccessFlags::MEMORY_WRITE.as_raw(),
            ),
        },
    }
}