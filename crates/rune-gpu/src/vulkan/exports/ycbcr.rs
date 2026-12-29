//! Vulkan `VkSamplerYcbcrConversion` + immutable `COMBINED_IMAGE_SAMPLER` interop on
//! `vulkan::exports::Device` for zero-copy external/YCbCr frame sampling (Android
//! `AHardwareBuffer` / `VkExternalFormatANDROID` and future Linux multi-planar YCbCr).

#![allow(unsafe_code)]

use core::sync::atomic::AtomicU64;
use std::sync::Arc;

use crate::vulkan::descriptors::{
    VulkanBindGroupLayout, VulkanSampler, VulkanSamplerInner, VulkanYcbcrConversionInner,
};
use crate::vulkan::texture::VulkanTexture;
use crate::vulkan::{check_same_device, vk_ffi as vk};

use super::descriptors::BindGroupLayoutDescriptor;
use super::resources::{BindGroupLayout, ShaderModule, Texture};
use super::{Device, TextureDescriptor};

/// Parameters for creating a paired `VkSamplerYcbcrConversion` and immutable `VkSampler`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkYcbcrConversionDesc {
    /// Vulkan image format (`vk::Format::UNDEFINED` when `external_format != 0`).
    pub format: vk::Format,
    /// Android `VkExternalFormatANDROID::externalFormat`, or `0` for standard Vulkan YCbCr formats.
    pub external_format: u64,
    pub ycbcr_model: vk::SamplerYcbcrModelConversion,
    pub ycbcr_range: vk::SamplerYcbcrRange,
    /// Raw `VkComponentSwizzle` discriminants `[r, g, b, a]`.
    pub components: [i32; 4],
    pub x_chroma_offset: vk::ChromaLocation,
    pub y_chroma_offset: vk::ChromaLocation,
    /// Enables `LINEAR` uniformly for `minFilter`, `magFilter`, and `chromaFilter` when `true`
    /// (`NEAREST` otherwise). Callers must gate on both `SAMPLED_IMAGE_FILTER_LINEAR` and
    /// `SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER`.
    pub linear_filter: bool,
}

/// Owned, GPU-retirement-tracked Vulkan `VkSampler` paired with its `VkSamplerYcbcrConversion`.
///
/// Cloning is cheap and keeps both handles alive until every referencing bind-group layout,
/// texture view, and GPU submission has retired.
#[derive(Clone)]
pub struct VkYcbcrSampler {
    pub(crate) sampler: VulkanSampler,
    pub(crate) conversion: Arc<VulkanYcbcrConversionInner>,
    id: u64,
}

impl core::fmt::Debug for VkYcbcrSampler {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VkYcbcrSampler").field("id", &self.id).finish()
    }
}

impl VkYcbcrSampler {
    /// Process-unique monotonic identifier distinguishing recreated conversions with identical
    /// descriptors (safe to use as a pipeline/layout cache key).
    #[inline]
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }
}

static NEXT_YCBCR_SAMPLER_ID: AtomicU64 = AtomicU64::new(1);

impl Device {
    /// Creates a `VkSamplerYcbcrConversion` and matching immutable `VkSampler` on this device.
    pub fn create_vk_ycbcr_sampler(
        &self,
        desc: &VkYcbcrConversionDesc,
    ) -> Result<VkYcbcrSampler, String> {
        let shared = &self.0.shared;
        if !shared.has_sampler_ycbcr_conversion {
            return Err("Vulkan samplerYcbcrConversion feature is not enabled".into());
        }
        if desc.external_format != 0 {
            if !shared.has_android_hardware_buffer {
                return Err(
                    "VkExternalFormatANDROID requires VK_ANDROID_external_memory_android_hardware_buffer"
                        .into(),
                );
            }
            if desc.format != vk::Format::UNDEFINED {
                return Err("VkExternalFormatANDROID requires VK_FORMAT_UNDEFINED".into());
            }
        } else if desc.format == vk::Format::UNDEFINED {
            return Err("YCbCr conversion with VK_FORMAT_UNDEFINED requires external_format != 0".into());
        }

        let filter = if desc.linear_filter { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let mut ext_fmt = vk::ExternalFormatANDROID {
            external_format: desc.external_format,
            ..Default::default()
        };
        let mut conv_info = vk::SamplerYcbcrConversionCreateInfo {
            format: desc.format,
            ycbcr_model: desc.ycbcr_model,
            ycbcr_range: desc.ycbcr_range,
            components: vk::ComponentMapping {
                r: vk::ComponentSwizzle::from_raw(desc.components[0]),
                g: vk::ComponentSwizzle::from_raw(desc.components[1]),
                b: vk::ComponentSwizzle::from_raw(desc.components[2]),
                a: vk::ComponentSwizzle::from_raw(desc.components[3]),
            },
            x_chroma_offset: desc.x_chroma_offset,
            y_chroma_offset: desc.y_chroma_offset,
            chroma_filter: filter,
            force_explicit_reconstruction: vk::FALSE,
            ..Default::default()
        };
        // SAFETY: `samplerYcbcrConversion` is enabled and `ext_fmt` stays pinned on the stack.
        let raw_conv = unsafe {
            if desc.external_format != 0 {
                vk::push_next(&mut conv_info, &mut ext_fmt);
            }
            shared.raw.create_sampler_ycbcr_conversion(&conv_info)
        }
        .map_err(|e| format!("create VkSamplerYcbcrConversion: {e}"))?;

        let mut ycbcr_info =
            vk::SamplerYcbcrConversionInfo { conversion: raw_conv, ..Default::default() };
        let mut sampler_info = vk::SamplerCreateInfo {
            mag_filter: filter,
            min_filter: filter,
            mipmap_mode: vk::SamplerMipmapMode::NEAREST,
            address_mode_u: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            address_mode_v: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            address_mode_w: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            mip_lod_bias: 0.0,
            anisotropy_enable: vk::FALSE,
            compare_enable: vk::FALSE,
            min_lod: 0.0,
            max_lod: 0.0,
            unnormalized_coordinates: vk::FALSE,
            ..Default::default()
        };
        // SAFETY: `ycbcr_info` stays pinned on the stack and all YCbCr sampler VUIDs hold.
        let raw_sampler = match unsafe {
            vk::push_next(&mut sampler_info, &mut ycbcr_info);
            shared.raw.create_sampler(&sampler_info)
        } {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: destroys freshly created, unreferenced conversion on error.
                unsafe { shared.raw.destroy_sampler_ycbcr_conversion(raw_conv) };
                return Err(format!("create YCbCr immutable VkSampler: {e}"));
            }
        };

        let conversion = Arc::new(VulkanYcbcrConversionInner {
            shared: Arc::clone(shared),
            raw: raw_conv,
            vk_format: desc.format,
            last_used_serial: AtomicU64::new(0),
        });
        let sampler = VulkanSampler {
            inner: Arc::new(VulkanSamplerInner {
                shared: Arc::clone(shared),
                raw: raw_sampler,
                ycbcr: Some(Arc::clone(&conversion)),
                last_used_serial: AtomicU64::new(0),
            }),
        };
        let id = NEXT_YCBCR_SAMPLER_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Ok(VkYcbcrSampler { sampler, conversion, id })
    }

    /// Creates a [`BindGroupLayout`] where `binding` (declared as a non-array
    /// `BindingType::Texture`) is lowered to `VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER` with
    /// `sampler` attached as its immutable sampler.
    pub fn create_bind_group_layout_with_ycbcr_sampler(
        &self,
        desc: &BindGroupLayoutDescriptor<'_>,
        binding: u32,
        sampler: &VkYcbcrSampler,
    ) -> Result<BindGroupLayout, String> {
        let layout = VulkanBindGroupLayout::new_with_immutable_samplers(
            &self.0.shared,
            desc.entries,
            &[(binding, sampler.sampler.clone())],
        )
        .map_err(|e| e.to_string())?;
        Ok(BindGroupLayout { raw: Some(Arc::new(layout)) })
    }

    /// Wraps an external YCbCr or `VkExternalFormatANDROID` `VkImage` whose default 2D
    /// [`Texture::create_view`] chains `sampler`'s `VkSamplerYcbcrConversionInfo` with identity
    /// component swizzle and `sampler`'s Vulkan format (including `VK_FORMAT_UNDEFINED`).
    ///
    /// On `Err`, `drop_callback` is **not** invoked so the caller retains ownership of `raw_image`.
    ///
    /// # Safety
    /// `raw_image` must be a live single-mip, single-layer 2D `VkImage` on this device created with
    /// the format (and `VkExternalFormatANDROID`, if any) matching `sampler`, `desc.size` must
    /// match `raw_image`'s extent, `initial_layout` must match the layout entering the first
    /// submission, and `raw_image` must stay alive until `drop_callback` runs.
    pub unsafe fn texture_from_vk_image_ycbcr(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<'_>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        sampler: &VkYcbcrSampler,
        initial_layout: vk::ImageLayout,
    ) -> Result<Texture, String> {
        check_same_device(&self.0.shared, &sampler.conversion.shared).map_err(|e| e.to_string())?;
        // SAFETY: caller upholds `raw_image`, `desc`, `sampler` format match, and `initial_layout`.
        let raw = unsafe {
            VulkanTexture::from_raw_external(
                &self.0.shared,
                raw_image,
                desc,
                drop_callback,
                vk::ComponentMapping::default(),
                None,
                Some(Arc::clone(&sampler.conversion)),
                initial_layout,
            )
        };
        Ok(Texture::valid(raw))
    }

    /// Fallible variant of [`Self::create_shader_spv`] that returns an error instead of reporting
    /// to the device error hub, letting callers fail closed to a fallback path.
    pub fn try_create_shader_spv(&self, spirv: &[u32]) -> Result<ShaderModule, String> {
        self.0
            .create_shader_spv(spirv)
            .map(ShaderModule::from_raw_spv)
            .map_err(|e| e.to_string())
    }
}
