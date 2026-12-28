//! Android `AHardwareBuffer` ABI constants, descriptor validation, memory-type selection, and
//! Vulkan barrier/filter planning shared by `native_surface::android` and cross-platform tests.

#[cfg(test)]
pub(crate) use crate::native_surface::dmabuf_barrier::{AccessMask, ImageLayout, PipelineStage};
pub(crate) use crate::native_surface::dmabuf_barrier::{
    BarrierSpec as AhbBarrierSpec, CacheLookup, ExternalQueueFamily, ExternalSlotRing, ReadTarget,
    TransferPhase, VK_QUEUE_FAMILY_EXTERNAL, VK_QUEUE_FAMILY_FOREIGN_EXT,
};
use crate::native_surface::{Format, Transfer};
use std::sync::Arc;

/// Maximum width or height (in pixels) accepted for an imported `AHardwareBuffer`.
pub(crate) const MAX_AHB_DIM: u32 = 16384;

/// Environment variable overriding PowerVR copy-preference detection for Android
/// `AHardwareBuffer` import (`"1"`/`"true"`/`"on"`/`"yes"` forces copy; `"0"`/`"false"`/`"off"`/
/// `"no"` disables forced copy).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) const AHB_FORCE_COPY_ENV: &str = "RUNE_AHB_FORCE_COPY";

/// Raw `VkFormat` values matched by [`direct_wgpu_format_for_vk_raw`] and
/// [`unorm_twin_vk_format_raw`] (statically asserted against `rune_gpu::vk::Format` on Android).
pub(crate) const VK_FORMAT_R8G8B8A8_UNORM: i32 = 37;
pub(crate) const VK_FORMAT_R8G8B8A8_SRGB: i32 = 43;
pub(crate) const VK_FORMAT_B8G8R8A8_UNORM: i32 = 44;
pub(crate) const VK_FORMAT_B8G8R8A8_SRGB: i32 = 50;
pub(crate) const VK_FORMAT_A2B10G10R10_UNORM_PACK32: i32 = 64;
pub(crate) const VK_FORMAT_R16G16B16A16_SFLOAT: i32 = 97;

/// `AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM` (`1`): 8-bit RGBA.
pub const AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM: u32 = 1;
/// `AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM` (`2`): 8-bit RGB with undefined alpha (forced to `1.0`).
pub const AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM: u32 = 2;
/// `AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM` (`3`): 24-bit packed RGB.
pub const AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM: u32 = 3;
/// `AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM` (`4`): 16-bit RGB565.
pub const AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM: u32 = 4;
/// `AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT` (`0x16`): 16-bit half-float RGBA.
pub const AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT: u32 = 0x16;
/// `AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM` (`0x2b`): 10-bit RGB + 2-bit alpha.
pub const AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM: u32 = 0x2b;
/// `AHARDWAREBUFFER_FORMAT_BLOB` (`0x21`): opaque linear byte buffer (not an image).
pub const AHARDWAREBUFFER_FORMAT_BLOB: u32 = 0x21;
/// `AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED` (`0x22`): vendor-defined gralloc format
/// (typically MediaCodec / Camera2 opaque tiled YUV imported via `VkExternalFormatANDROID`).
pub const AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED: u32 = 0x22;
/// `AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420` (`0x23`): flexible 8-bit 4:2:0 YCbCr
/// (`HAL_PIXEL_FORMAT_YCbCr_420_888`).
pub const AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420: u32 = 0x23;
/// `AHARDWAREBUFFER_FORMAT_YCbCr_P010` (`0x36`): 10-bit 4:2:0 YCbCr (`HAL_PIXEL_FORMAT_YCBCR_P010`).
pub const AHARDWAREBUFFER_FORMAT_YCBCR_P010: u32 = 0x36;

/// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE` (`1 << 8`): buffer may be sampled by the GPU.
pub const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
/// `AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER` (`1 << 9`): buffer may be rendered to by the GPU.
pub const AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER: u64 = 1 << 9;
/// `AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT` (`1 << 14`): DRM-protected buffer (unsupported on
/// non-protected Vulkan queues).
pub const AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT: u64 = 1 << 14;

/// Inline WGSL fullscreen triangle forcing alpha to `1.0` for `R8G8B8X8_UNORM` direct copies
/// (paired with `rune_gpu::ColorWrites::ALPHA` so copied RGB texels stay untouched).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) const ALPHA_FILL_WGSL: &str = "\
@vertex fn vs_fill(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {\n\
    let x = f32((vi & 1u) << 2u) - 1.0;\n\
    let y = f32((vi & 2u) << 1u) - 1.0;\n\
    return vec4<f32>(x, y, 0.0, 1.0);\n\
}\n\
@fragment fn fs_alpha_one() -> @location(0) vec4<f32> {\n\
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);\n\
}\n";

/// Android NDK `AHardwareBuffer_Desc` (`<android/hardware_buffer.h>`, API 26+).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AHardwareBufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    pub stride: u32,
    pub rfu0: u32,
    pub rfu1: u64,
}

const _: () = {
    assert!(std::mem::size_of::<AHardwareBufferDesc>() == 40);
    // `AHardwareBuffer_Desc` has no explicit alignment attribute in `<android/hardware_buffer.h>`,
    // so its C alignment follows `uint64_t` ABI alignment: 4 bytes under SysV i386 (such as
    // `i686-linux-android`) and 8 bytes on all other Android ABIs (`armv7`, `aarch64`, `x86_64`,
    // `riscv64`) as well as 32-bit Windows test hosts.
    let expected_align = if cfg!(all(target_arch = "x86", not(target_os = "windows"))) {
        4
    } else {
        8
    };
    assert!(std::mem::align_of::<u64>() == expected_align);
    assert!(std::mem::align_of::<AHardwareBufferDesc>() == expected_align);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, width) == 0);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, height) == 4);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, layers) == 8);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, format) == 12);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, usage) == 16);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, stride) == 24);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, rfu0) == 28);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, rfu1) == 32);
};

/// Runtime Vulkan capabilities probed from a Rune `rune_gpu::Device` for Android `AHardwareBuffer`
/// import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportCapabilities {
    /// `VK_ANDROID_external_memory_android_hardware_buffer` is enabled on the device.
    pub external_memory_ahb: bool,
    /// `VK_KHR_external_semaphore_fd` is enabled (GPU-side `sync_file` acquire waits; when false,
    /// Rune falls back to off-UI-thread `poll(2)` deferral).
    pub external_semaphore_fd: bool,
    /// `PhysicalDeviceSamplerYcbcrConversionFeatures::sampler_ycbcr_conversion` is enabled
    /// (required for `VK_FORMAT_UNDEFINED` external formats and YCbCr MediaCodec buffers).
    pub sampler_ycbcr_conversion: bool,
    /// `VK_EXT_queue_family_foreign` is enabled for foreign queue-family ownership transfers.
    pub queue_family_foreign: bool,
    /// Prefer copying standard RGB `AHardwareBuffer`s into an owned pooled texture when
    /// `TRANSFER_SRC` is advertised instead of directly sampling the imported image.
    ///
    /// Automatically enabled on Imagination PowerVR GPUs (where direct sampling of GLES-written
    /// buffers corrupts the image) and overridable via `RUNE_AHB_FORCE_COPY`.
    pub prefer_copy: bool,
}

impl ImportCapabilities {
    /// True when the device can import `AHardwareBuffer` frames via Vulkan.
    pub const fn can_import(self) -> bool {
        self.external_memory_ahb
    }

    /// True when the device can directly sample standard `SAMPLED_IMAGE` RGB `AHardwareBuffer`s
    /// without an intermediate copy or blit (and [`Self::prefer_copy`] is not set).
    pub const fn can_direct_sample(self) -> bool {
        self.external_memory_ahb && !self.prefer_copy
    }

    /// True when the device can import opaque/vendor-tiled MediaCodec YUV buffers via
    /// `VkExternalFormatANDROID` + `VkSamplerYcbcrConversion`.
    pub const fn can_import_external_ycbcr(self) -> bool {
        self.external_memory_ahb && self.sampler_ycbcr_conversion
    }
}

/// Classification of an `AHardwareBuffer`'s pixel format before Vulkan property inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AhbFormatClass {
    Rgba8,
    Rgbx8,
    Rgba16Float,
    Rgb10a2,
    Yuv8,
    YuvP010,
    ExternalOpaque,
}

/// Validated metadata derived from an `AHardwareBuffer_Desc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedAhbDesc {
    pub(crate) size: [u32; 2],
    pub(crate) class: AhbFormatClass,
    pub(crate) surface_format: Format,
    pub(crate) target_wgpu_format: rune_gpu::TextureFormat,
    pub(crate) default_transfer: Transfer,
    pub(crate) opaque_alpha: bool,
}

impl AhbFormatClass {
    pub(crate) const fn surface_format(self) -> Format {
        match self {
            Self::Rgba16Float => Format::Rgba16Float,
            Self::Rgba8 | Self::Rgbx8 | Self::Rgb10a2 | Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque => {
                Format::Bgra
            }
        }
    }

    /// Pooled `rune_gpu::TextureFormat` used as the blit/copy target when importing this format class.
    pub(crate) const fn target_wgpu_format(self) -> rune_gpu::TextureFormat {
        match self {
            Self::Rgba16Float => rune_gpu::TextureFormat::Rgba16Float,
            Self::Rgb10a2 | Self::YuvP010 => rune_gpu::TextureFormat::Rgb10a2Unorm,
            Self::Rgba8 | Self::Rgbx8 | Self::Yuv8 | Self::ExternalOpaque => {
                rune_gpu::TextureFormat::Rgba8Unorm
            }
        }
    }

    pub(crate) const fn default_transfer(self) -> Transfer {
        match self {
            Self::Rgba16Float => Transfer::Linear,
            Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque => Transfer::Bt709,
            Self::Rgba8 | Self::Rgbx8 | Self::Rgb10a2 => Transfer::Srgb,
        }
    }

    pub(crate) const fn opaque_alpha(self) -> bool {
        matches!(self, Self::Rgbx8 | Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque)
    }
}

/// Case-insensitive ASCII substring search without allocation (matches `rune-gpu::present_policy`).
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Whether `adapter_name` or `vendor_id` identifies an Imagination PowerVR GPU.
pub(crate) fn is_powervr_adapter(adapter_name: &str, vendor_id: u32) -> bool {
    vendor_id == rune_gpu::present_policy::IMAGINATION_VENDOR_ID
        || contains_ascii_ignore_case(adapter_name, "powervr")
}

/// Parses an explicit boolean env override (`1`/`true`/`on`/`yes` or `0`/`false`/`off`/`no`,
/// ASCII case-insensitive, trimmed) and falls back to `is_powervr` when unset or unrecognized.
pub(crate) fn resolve_prefer_copy(override_env: Option<&str>, is_powervr: bool) -> bool {
    let Some(trimmed) = override_env.map(str::trim) else {
        return is_powervr;
    };
    if trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        true
    } else if trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        false
    } else {
        is_powervr
    }
}

/// Maps a raw Vulkan `VkFormat` reported for an `AHardwareBuffer` to the `rune_gpu::TextureFormat`
/// Rune samples.
///
/// The 8-bit `*_SRGB` twins map to their UNORM counterparts because `video.wgsl` already decodes
/// `Transfer::Srgb`; sampling through an `*_SRGB` view would hardware-decode a second time.
pub(crate) const fn direct_wgpu_format_for_vk_raw(
    vk_format: i32,
) -> Option<rune_gpu::TextureFormat> {
    match vk_format {
        VK_FORMAT_R8G8B8A8_UNORM | VK_FORMAT_R8G8B8A8_SRGB => {
            Some(rune_gpu::TextureFormat::Rgba8Unorm)
        }
        VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB => {
            Some(rune_gpu::TextureFormat::Bgra8Unorm)
        }
        VK_FORMAT_A2B10G10R10_UNORM_PACK32 => Some(rune_gpu::TextureFormat::Rgb10a2Unorm),
        VK_FORMAT_R16G16B16A16_SFLOAT => Some(rune_gpu::TextureFormat::Rgba16Float),
        _ => None,
    }
}

/// Returns the UNORM twin raw `VkFormat` for 8-bit `*_SRGB` formats (same texel layout), or
/// `vk_format` unchanged otherwise.
pub(crate) const fn unorm_twin_vk_format_raw(vk_format: i32) -> i32 {
    match vk_format {
        VK_FORMAT_R8G8B8A8_SRGB => VK_FORMAT_R8G8B8A8_UNORM,
        VK_FORMAT_B8G8R8A8_SRGB => VK_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

/// Planned Vulkan image-creation and view-aliasing parameters for an imported `AHardwareBuffer`.
///
/// `image_vk_format` always stays equal to the driver-reported `VkFormat` (satisfying
/// `VUID-VkMemoryAllocateInfo-pNext-02387`, which requires a dedicated AHB image to use
/// `VK_FORMAT_UNDEFINED` or the exact `VkAndroidHardwareBufferFormatPropertiesANDROID::format`).
/// When the driver reports an 8-bit `*_SRGB` format on a path that creates a sampled
/// `VkImageView` (`DirectSample` or non-external `YcbcrBlit`), `mutable_format` is set
/// (`VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT`, satisfying `VUID-VkImageViewCreateInfo-image-01762`)
/// and `view_vk_format` selects the UNORM twin so `video.wgsl` does not decode sRGB twice.
///
/// On `DirectCopy`, no `VkImageView` is created on the imported image (`vkCmdCopyImage` between
/// size-compatible `*_SRGB` and `*_UNORM` images is spec-legal without `MUTABLE_FORMAT`), so
/// `mutable_format` remains `false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AhbImageFormatPlan {
    pub(crate) image_vk_format: i32,
    pub(crate) view_vk_format: i32,
    pub(crate) mutable_format: bool,
}

/// Chooses the Vulkan `VkImage` format, `MUTABLE_FORMAT` flag, and `VkImageView` format for
/// `reported_vk_format` under `mode`.
pub(crate) const fn plan_ahb_image_format(
    reported_vk_format: i32,
    mode: ImportMode,
) -> AhbImageFormatPlan {
    let twin = unorm_twin_vk_format_raw(reported_vk_format);
    let needs_unorm_view_alias = twin != reported_vk_format
        && matches!(
            mode,
            ImportMode::DirectSample { .. } | ImportMode::YcbcrBlit { needs_ycbcr: false, .. }
        );
    if needs_unorm_view_alias {
        AhbImageFormatPlan {
            image_vk_format: reported_vk_format,
            view_vk_format: twin,
            mutable_format: true,
        }
    } else {
        AhbImageFormatPlan {
            image_vk_format: reported_vk_format,
            view_vk_format: reported_vk_format,
            mutable_format: false,
        }
    }
}

/// Validates `desc` from `AHardwareBuffer_describe` before importing into Vulkan.
pub(crate) fn validate_desc(desc: &AHardwareBufferDesc) -> Result<ValidatedAhbDesc, String> {
    if desc.width == 0 || desc.height == 0 || desc.width > MAX_AHB_DIM || desc.height > MAX_AHB_DIM {
        return Err("video size must be 1..16384".into());
    }
    if desc.layers != 1 {
        return Err(format!("AHardwareBuffer must have layers == 1 (got {})", desc.layers));
    }
    if desc.format == 0 {
        return Err("AHardwareBuffer has invalid format 0".into());
    }
    if desc.format == AHARDWAREBUFFER_FORMAT_BLOB {
        return Err("AHardwareBuffer blob format cannot be imported as a texture".into());
    }
    if (desc.usage & AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE) == 0 {
        return Err(
            "AHardwareBuffer missing AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE usage flag".into(),
        );
    }
    if (desc.usage & AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT) != 0 {
        return Err("protected AHardwareBuffer content is not supported".into());
    }
    let class = match desc.format {
        AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM => AhbFormatClass::Rgba8,
        AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM => AhbFormatClass::Rgbx8,
        AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT => AhbFormatClass::Rgba16Float,
        AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM => AhbFormatClass::Rgb10a2,
        AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420 => AhbFormatClass::Yuv8,
        AHARDWAREBUFFER_FORMAT_YCBCR_P010 => AhbFormatClass::YuvP010,
        AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM
        | AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM
        | AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED => AhbFormatClass::ExternalOpaque,
        // Vendor gralloc / MediaCodec HAL formats (e.g. Qualcomm UBWC / Venus YUV) are imported
        // through `VkAndroidHardwareBufferFormatPropertiesANDROID::external_format` +
        // `VkSamplerYcbcrConversion` when Vulkan reports `SAMPLED_IMAGE`.
        _ => AhbFormatClass::ExternalOpaque,
    };
    Ok(ValidatedAhbDesc {
        size: [desc.width, desc.height],
        class,
        surface_format: class.surface_format(),
        target_wgpu_format: class.target_wgpu_format(),
        default_transfer: class.default_transfer(),
        opaque_alpha: class.opaque_alpha(),
    })
}

/// Picks a compatible Vulkan memory type index from `memory_type_bits` returned by
/// `vkGetAndroidHardwareBufferPropertiesANDROID`.
///
/// Prefers a memory type carrying `device_local_bit`, falling back to the lowest-index set bit
/// within `memory_types.len()` (at most 32).
pub(crate) fn select_memory_type(
    memory_type_bits: u32,
    memory_type_flags: &[u32],
    device_local_bit: u32,
) -> Option<u32> {
    let count = memory_type_flags.len().min(32);
    let mut fallback = None;
    for (i, &flags) in memory_type_flags.iter().take(count).enumerate() {
        if (memory_type_bits & (1u32 << i)) == 0 {
            continue;
        }
        if (flags & device_local_bit) != 0 {
            return Some(i as u32);
        }
        if fallback.is_none() {
            fallback = Some(i as u32);
        }
    }
    fallback
}

/// Returns `true` when `LINEAR` filtering may be used uniformly for `minFilter`, `magFilter`, and
/// `VkSamplerYcbcrConversionCreateInfo::chromaFilter` (satisfying
/// `VUID-VkSamplerCreateInfo-minFilter-01645` and `VUID-VkSamplerYcbcrConversionCreateInfo-chromaFilter-01657`).
pub(crate) const fn select_ycbcr_linear_filter(
    has_sampled_image_filter_linear: bool,
    has_ycbcr_linear_filter: bool,
) -> bool {
    has_sampled_image_filter_linear && has_ycbcr_linear_filter
}

/// Selected Vulkan import strategy for an `AHardwareBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportMode {
    /// Sample the imported `VkImage` directly in `SHADER_READ_ONLY_OPTIMAL`
    /// (`rune_gpu::TextureUses::RESOURCE`) with zero intermediate copy or blit.
    DirectSample {
        wgpu_format: rune_gpu::TextureFormat,
        opaque_alpha: bool,
    },
    /// Fallback for `TRANSFER_SRC`-only standard RGB formats lacking linear-filterable
    /// `SAMPLED_IMAGE`: copy into a 3-slot pooled `rune_gpu::Texture`.
    DirectCopy {
        wgpu_format: rune_gpu::TextureFormat,
        opaque_alpha: bool,
    },
    /// External (`VK_FORMAT_UNDEFINED` + `VkExternalFormatANDROID`), YCbCr, or non-wgpu RGB
    /// format: fullscreen Vulkan blit into a 3-slot pooled `BlitTarget`.
    YcbcrBlit {
        needs_ycbcr: bool,
        opaque_alpha: bool,
    },
}

/// Vulkan format properties queried from `vkGetAndroidHardwareBufferPropertiesANDROID` used to
/// select an [`ImportMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VulkanAhbFormatInfo {
    pub(crate) is_external: bool,
    pub(crate) external_format: u64,
    pub(crate) direct_wgpu_format: Option<rune_gpu::TextureFormat>,
    pub(crate) is_ycbcr_format: bool,
    pub(crate) has_sampled_image: bool,
    pub(crate) has_sampled_filter_linear: bool,
    pub(crate) has_transfer_src: bool,
}

/// Chooses the lowest-cost legal Vulkan import path for an `AHardwareBuffer`:
/// 0. [`ImportMode::DirectCopy`] when `caps.prefer_copy` is set (PowerVR or `RUNE_AHB_FORCE_COPY`)
///    and a standard format advertises `TRANSFER_SRC`, avoiding PowerVR direct-sample corruption.
/// 1. [`ImportMode::DirectSample`] when a standard `rune_gpu::TextureFormat` supports both
///    `SAMPLED_IMAGE` and `SAMPLED_IMAGE_FILTER_LINEAR` (zero copy, zero blit; `R8G8B8X8_UNORM`
///    forces alpha to `1.0` via `VkImageView` component swizzle).
/// 2. [`ImportMode::DirectCopy`] when a standard format supports `TRANSFER_SRC` without
///    linear-filterable `SAMPLED_IMAGE`.
/// 3. [`ImportMode::YcbcrBlit`] for external/vendor YUV, YCbCr, or non-wgpu RGB formats.
pub(crate) fn plan_import_mode(
    validated: ValidatedAhbDesc,
    vk: VulkanAhbFormatInfo,
    caps: ImportCapabilities,
) -> Result<ImportMode, String> {
    if !vk.is_external
        && let Some(wgpu_format) = vk.direct_wgpu_format
    {
        if caps.prefer_copy && vk.has_transfer_src {
            return Ok(ImportMode::DirectCopy {
                wgpu_format,
                opaque_alpha: validated.opaque_alpha,
            });
        }
        if vk.has_sampled_image && vk.has_sampled_filter_linear {
            return Ok(ImportMode::DirectSample {
                wgpu_format,
                opaque_alpha: validated.opaque_alpha,
            });
        }
        if vk.has_transfer_src {
            return Ok(ImportMode::DirectCopy {
                wgpu_format,
                opaque_alpha: validated.opaque_alpha,
            });
        }
    }
    if !vk.has_sampled_image {
        return Err("AHardwareBuffer format does not support Vulkan SAMPLED_IMAGE".into());
    }
    if vk.is_external && vk.external_format == 0 {
        return Err("AHardwareBuffer reported VK_FORMAT_UNDEFINED with externalFormat == 0".into());
    }
    let needs_ycbcr = vk.is_external || vk.is_ycbcr_format;
    if needs_ycbcr && !caps.sampler_ycbcr_conversion {
        return Err(
            "Vulkan samplerYcbcrConversion feature is required to import external/YCbCr AHardwareBuffer"
                .into(),
        );
    }
    Ok(ImportMode::YcbcrBlit {
        needs_ycbcr,
        opaque_alpha: validated.opaque_alpha || needs_ycbcr,
    })
}

/// Allocation identity key for caching imported Vulkan `VkImage` / `VkDeviceMemory` handles across
/// `ImageReader` / `AImageReader` buffer ring cycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AhbCacheKey {
    /// System-wide unique buffer ID from `AHardwareBuffer_getId` (API 31+), if available.
    pub(crate) buffer_id: Option<u64>,
    /// Raw `AHardwareBuffer*` pointer value (cannot ABA-alias while cached `VkDeviceMemory`
    /// holds Vulkan's internal `AHardwareBuffer` reference).
    pub(crate) raw_ptr: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Row stride in pixels from `AHardwareBuffer_describe`; prevents API < 31 cache aliasing if a
    /// buffer is reallocated at the same address with different row padding.
    pub(crate) stride: u32,
    pub(crate) ahb_format: u32,
    pub(crate) usage: u64,
}

/// Maximum cached AHB Vulkan imports kept per active surface (covers typical 3–6 buffer
/// `ImageReader` / `AImageReader` / `SurfaceTexture` rings with headroom).
pub(crate) const MAX_CACHED_AHBS: usize = 8;

/// Bounded per-surface LRU ring of cached AHB Vulkan imports keyed by [`AhbCacheKey`].
///
/// Each entry tracks active GPU/frame usage with a `Weak<()>` lease so an in-flight buffer is
/// never concurrently reused or evicted from under an active submission.
pub(crate) type AhbSlotRing<T> = ExternalSlotRing<AhbCacheKey, T>;

impl<T: Clone> ExternalSlotRing<AhbCacheKey, T> {
    pub(crate) fn new() -> Self {
        Self::with_budget(MAX_CACHED_AHBS, u64::MAX)
    }

    /// Looks up `key` matching `predicate`. Promotes an idle hit to MRU and returns a fresh lease.
    /// If `key` exists with a mismatched `predicate` and is idle (for example, color override
    /// changed), evicts the stale entry and returns [`CacheLookup::Miss`]; if `key` is still
    /// leased, returns [`CacheLookup::InUse`].
    pub(crate) fn lookup<P: Fn(&T) -> bool>(
        &mut self,
        key: AhbCacheKey,
        predicate: P,
    ) -> CacheLookup<T> {
        self.lookup_by(|k| *k == key, predicate)
    }

    /// Inserts `(key, value)` as MRU and returns its lease, evicting the oldest idle entry when
    /// at [`MAX_CACHED_AHBS`]. Returns `None` without inserting if all slots are currently leased
    /// (caller treats the import as one-shot without exceeding the bound).
    pub(crate) fn insert(&mut self, key: AhbCacheKey, value: T) -> Option<Arc<()>> {
        self.insert_with_bytes(key, 0, value)
    }
}
