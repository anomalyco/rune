//! Platform-specific typed interop stubs on `Noop*` handles so downstream crates (`rune-gpu`,
//! `rune-render`, `rune-media`, `rune`) compile uniformly under `--features test-gpu-noop` and
//! headless `direct_noop` targets with zero `as_hal` backdoors or `#[cfg(test-gpu-noop)]` clutter.

#![allow(unsafe_code)]

impl crate::noop::NoopAdapter {
    #[must_use]
    pub const fn drm_node_ids(&self) -> Option<crate::types::DrmNodeIds> {
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod vulkan_stubs {
    use crate::vulkan::vk_ffi as vk;

    use crate::noop::command::NoopCommandEncoder;
    use crate::noop::{NoopAdapter, NoopDevice, NoopInstance, NoopQueue};
    use crate::noop::exports::{
        BindGroupLayout, BindGroupLayoutDescriptor, CommandBuffer, RenderPass,
        RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor, ShaderModule, Texture,
        TextureDescriptor,
    };
    use core::any::Any;

    use crate::types::{
        DeviceDescriptor, InstanceDescriptor, Label, RequestDeviceError, SubmissionIndex,
    };
    use crate::vulkan::exports::{
        ExternalBarrierOp, VkAdoptDeviceDesc, VkAdoptInstanceDesc, VkCreateInstanceError, VkExternalSignal, VkExternalWait,
        VkFragmentDensityMap, VkFragmentDensityMapDesc, VkSubmitError, VkYcbcrConversionDesc,
        VkYcbcrSampler,
    };

    impl NoopInstance {
        #[must_use]
        pub const fn is_direct_driver_instance(&self) -> bool {
            false
        }

        /// # Safety
        /// No-op stub; never invokes `_create` and always returns `Err`.
        pub unsafe fn new_with_vk_create(
            _desc: InstanceDescriptor,
            _max_api_version: u32,
            _keep_alive: Option<Box<dyn Any + Send + Sync>>,
            _create: impl FnOnce(
                vk::PFN_vkGetInstanceProcAddr,
                &vk::InstanceCreateInfo,
            ) -> Result<vk::InstanceHandle, vk::Result>,
        ) -> Result<Self, VkCreateInstanceError> {
            Err(VkCreateInstanceError::Unavailable(
                "external Vulkan instance creation is unavailable on the noop backend".to_owned(),
            ))
        }

        #[must_use]
        pub const fn try_raw_vk_instance(&self) -> Option<&vk::Instance> {
            None
        }

        #[must_use]
        pub const fn try_raw_vk_get_instance_proc_addr(&self) -> Option<vk::PFN_vkGetInstanceProcAddr> {
            None
        }

        /// # Safety
        /// No-op stub; always returns `None`.
        #[must_use]
        pub unsafe fn adapter_from_vk_physical_device(
            &self,
            _physical_device: vk::PhysicalDevice,
        ) -> Option<NoopAdapter> {
            None
        }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn from_raw_vk_instance(
            _desc: &VkAdoptInstanceDesc<'_>,
            _keep_alive: Option<Box<dyn Any + Send + Sync>>,
        ) -> Result<Self, VkCreateInstanceError> {
            Err(VkCreateInstanceError::Unavailable(
                "external Vulkan instance adoption is unavailable on the noop backend".to_owned(),
            ))
        }

        #[must_use]
        pub const fn try_raw_vk_instance_handle(&self) -> Option<u64> {
            None
        }

        /// # Safety
        /// No-op stub; always returns `None`.
        #[must_use]
        pub unsafe fn adapter_from_raw_vk_physical_device(
            &self,
            _raw_physical_device: u64,
        ) -> Option<NoopAdapter> {
            None
        }
    }

    impl NoopAdapter {
        #[must_use]
        pub const fn pipeline_cache_props(&self) -> (u32, u32, [u8; 16]) {
            (0, 0, [0u8; 16])
        }

        #[must_use]
        pub const fn try_raw_physical_device(&self) -> Option<vk::PhysicalDevice> {
            None
        }

        /// # Safety
        /// No-op stub; never invokes `_create` and always returns `Err`.
        pub unsafe fn request_device_with_vk_create(
            &self,
            _desc: &DeviceDescriptor<Label<'_>>,
            _create: impl FnOnce(
                vk::PFN_vkGetInstanceProcAddr,
                vk::PhysicalDevice,
                &vk::DeviceCreateInfo,
            ) -> Result<vk::DeviceHandle, vk::Result>,
        ) -> Result<(NoopDevice, NoopQueue), RequestDeviceError> {
            Err(RequestDeviceError::from_message(
                "external Vulkan device creation is unavailable on the noop backend",
            ))
        }

        #[must_use]
        pub const fn try_raw_vk_physical_device_handle(&self) -> Option<u64> {
            None
        }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn adopt_raw_vk_device(
            &self,
            _adopt: &VkAdoptDeviceDesc<'_>,
            _desc: &DeviceDescriptor<Label<'_>>,
            _keep_alive: Option<Box<dyn Any + Send + Sync>>,
        ) -> Result<(NoopDevice, NoopQueue), RequestDeviceError> {
            Err(RequestDeviceError::from_message(
                "external Vulkan device adoption is unavailable on the noop backend",
            ))
        }
    }

    impl NoopDevice {
        #[must_use] pub const fn is_hardware_lost(&self) -> bool { false }
        #[must_use] pub const fn is_externally_created_vk_device(&self) -> bool { false }
        #[must_use] pub const fn try_raw_vk_get_instance_proc_addr(&self) -> Option<vk::PFN_vkGetInstanceProcAddr> { None }
        #[must_use] pub const fn try_raw_vk_instance(&self) -> Option<&vk::Instance> { None }
        #[must_use] pub const fn try_raw_physical_device(&self) -> Option<vk::PhysicalDevice> { None }
        #[must_use] pub const fn try_raw_vk_device(&self) -> Option<&vk::Device> { None }
        #[must_use] pub const fn try_graphics_queue_family(&self) -> Option<u32> { None }
        #[must_use] pub const fn instance_api_version(&self) -> u32 { 0 }
        #[must_use] pub const fn raw_vk_device_api_version(&self) -> u32 { 0 }
        #[must_use] pub const fn uses_timeline_semaphore(&self) -> bool { false }
        #[must_use] pub const fn has_queue_family_foreign(&self) -> bool { false }
        #[must_use] pub const fn has_external_semaphore_fd(&self) -> bool { false }
        #[must_use] pub const fn has_external_fence_fd(&self) -> bool { false }
        #[must_use] pub const fn has_external_memory_dma_buf(&self) -> bool { false }
        #[must_use] pub const fn has_image_drm_format_modifier(&self) -> bool { false }
        #[must_use] pub const fn has_image_format_list(&self) -> bool { false }
        #[must_use] pub const fn has_android_hardware_buffer(&self) -> bool { false }
        #[must_use] pub const fn has_sampler_ycbcr_conversion(&self) -> bool { false }
        #[must_use] pub const fn has_vk_fragment_density_map_non_subsampled_images(&self) -> bool { false }
        #[must_use] pub const fn has_vk_fragment_density_map_dynamic(&self) -> bool { false }
        #[must_use] pub const fn has_vk_fragment_density_map_deferred(&self) -> bool { false }

        /// # Safety
        /// No-op stub; always returns `Err` without invoking `_drop_callback`.
        pub unsafe fn create_vk_fragment_density_map(
            &self,
            _raw_image: vk::Image,
            _desc: &VkFragmentDensityMapDesc,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        ) -> Result<VkFragmentDensityMap, String> {
            Err("Vulkan fragment density maps are unavailable on the noop backend".to_owned())
        }

        #[must_use]
        pub fn create_vk_subsampled_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
            self.create_texture(desc)
        }

        #[must_use]
        pub fn create_render_pipeline_with_vk_fragment_density_map(
            &self,
            desc: &RenderPipelineDescriptor<'_>,
            _density_map_format: vk::Format,
        ) -> RenderPipeline {
            self.create_render_pipeline(desc)
        }

        /// # Safety
        /// No-op stub; returns a headless dummy texture.
        pub unsafe fn texture_from_vk_image(
            &self,
            _raw_image: vk::Image,
            desc: &TextureDescriptor<'_>,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        ) -> Texture {
            self.create_texture(desc)
        }

        /// # Safety
        /// No-op stub; returns a headless dummy texture.
        pub unsafe fn texture_from_vk_image_with_components(
            &self,
            _raw_image: vk::Image,
            desc: &TextureDescriptor<'_>,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
            _view_components: vk::ComponentMapping,
            _initial_layout: vk::ImageLayout,
        ) -> Texture {
            self.create_texture(desc)
        }

        /// # Safety
        /// No-op stub; returns a headless dummy texture.
        pub unsafe fn texture_from_vk_image_plane(
            &self,
            _raw_image: vk::Image,
            desc: &TextureDescriptor<'_>,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
            _plane_aspect: vk::ImageAspectFlags,
            _initial_layout: vk::ImageLayout,
        ) -> Texture {
            self.create_texture(desc)
        }

        pub fn create_vk_ycbcr_sampler(
            &self,
            _desc: &VkYcbcrConversionDesc,
        ) -> Result<VkYcbcrSampler, String> {
            Err("Vulkan YCbCr samplers are unavailable on the noop backend".to_owned())
        }

        pub fn create_bind_group_layout_with_ycbcr_sampler(
            &self,
            _desc: &BindGroupLayoutDescriptor<'_>,
            _binding: u32,
            _sampler: &VkYcbcrSampler,
        ) -> Result<BindGroupLayout, String> {
            Err("Vulkan YCbCr bind group layouts are unavailable on the noop backend".to_owned())
        }

        /// # Safety
        /// No-op stub; always returns `Err` without invoking `_drop_callback`.
        pub unsafe fn texture_from_vk_image_ycbcr(
            &self,
            _raw_image: vk::Image,
            _desc: &TextureDescriptor<'_>,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
            _sampler: &VkYcbcrSampler,
            _initial_layout: vk::ImageLayout,
        ) -> Result<Texture, String> {
            Err("Vulkan YCbCr textures are unavailable on the noop backend".to_owned())
        }

        pub fn try_create_shader_spv(&self, _spirv: &[u32]) -> Result<ShaderModule, String> {
            Err("raw SPIR-V shaders are unavailable on the noop backend".to_owned())
        }

        #[must_use]
        pub const fn try_raw_vk_device_handle(&self) -> Option<u64> {
            None
        }

        /// # Safety
        /// No-op stub; always returns `Err` without invoking `_drop_callback`.
        pub unsafe fn texture_from_raw_vk_image(
            &self,
            _raw_image: u64,
            _desc: &TextureDescriptor<'_>,
            _initial_layout: u32,
            _drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        ) -> Result<Texture, String> {
            Err("raw Vulkan image import is unavailable on the noop backend".to_owned())
        }
    }

    impl Texture {
        #[must_use]
        pub const fn try_raw_vk_image_handle(&self) -> Option<u64> {
            None
        }
    }

    impl NoopQueue {
        pub fn add_vk_wait_semaphore(
            &self,
            _semaphore: vk::Semaphore,
            _value: Option<u64>,
            _stage_mask: vk::PipelineStageFlags,
        ) {
        }

        /// # Safety
        /// No-op stub; rejects non-empty external Vulkan sync handles and forwards empty-sync
        /// submissions to [`Self::submit`].
        pub unsafe fn submit_with_vk_sync<I>(
            &self,
            command_buffers: I,
            waits: &[VkExternalWait],
            signals: &[VkExternalSignal],
            fence_raw: Option<u64>,
        ) -> Result<SubmissionIndex, VkSubmitError>
        where
            I: IntoIterator<Item = CommandBuffer>,
        {
            if !waits.is_empty() || !signals.is_empty() || fence_raw.is_some() {
                return Err(VkSubmitError::PreSubmitRejected(
                    "external Vulkan sync is unavailable on the noop backend".to_owned(),
                ));
            }
            Ok(self.submit(command_buffers))
        }

        /// # Safety
        /// No-op stub; never invokes `_f` because no Vulkan queue exists.
        pub unsafe fn with_vk_queue_locked<R>(&self, _f: impl FnOnce(vk::Queue) -> R) -> Option<R> {
            None
        }

        /// # Safety
        /// No-op stub; never invokes `_f` because no Vulkan queue exists.
        pub unsafe fn with_raw_vk_queue_locked<R>(&self, _f: impl FnOnce(u64) -> R) -> Option<R> {
            None
        }

        pub fn wait_idle(&self) -> Result<(), VkSubmitError> {
            Ok(())
        }

        #[must_use]
        pub const fn submitted_batch_count(&self) -> u64 {
            0
        }
    }

    impl NoopCommandEncoder {
        /// # Safety
        /// No-op stub; never invokes `f` because no Vulkan command buffer exists.
        pub unsafe fn with_raw_vk_cmd<R>(
            &mut self,
            _f: impl FnOnce(&vk::Device, vk::CommandBuffer) -> R,
        ) -> Option<R> {
            None
        }

        /// # Safety
        /// No-op stub; no Vulkan command buffer exists on the noop backend.
        pub unsafe fn record_external_image_barrier(
            &mut self,
            _texture: &Texture,
            _op: ExternalBarrierOp,
        ) {
        }

        pub fn begin_render_pass_with_vk_fragment_density_map<'a>(
            &'a mut self,
            desc: &RenderPassDescriptor<'_>,
            _density_map: &VkFragmentDensityMap,
        ) -> RenderPass<'a> {
            self.begin_render_pass(desc)
        }
    }
}

// Shared across non-Apple Unix (Linux, Android, FreeBSD, etc.); uses no Vulkan FFI types and
// stays disjoint from dx12_stubs::set_present_rects(&[RECT]) on Windows.
#[cfg(all(unix, not(target_vendor = "apple")))]
mod unix_surface_stubs {
    use std::time::Duration;

    use crate::noop::NoopSurface;

    impl NoopSurface<'_> {
        #[must_use] pub const fn presents_rects(&self) -> bool { false }
        pub fn set_present_rects(&self, _rects: &[[i32; 4]]) {}
        #[must_use] pub const fn set_next_acquire_timeout(&self, _timeout: Option<Duration>) -> bool { false }
        #[must_use] pub const fn supports_display_timing(&self) -> bool { false }
        pub fn set_next_present_id(&self, _id: u32) {}
        #[must_use] pub const fn refresh_cycle_duration_ns(&self) -> Option<u64> { None }
        pub fn take_past_presentation_timings(&self, _out: &mut Vec<crate::types::PastPresentationTiming>) {}
    }
}

#[cfg(target_os = "windows")]
mod dx12_stubs {
    use rune_win32::Win32::Foundation::{HANDLE, LUID, RECT};
    use crate::win_com::{
        D3D12_RESOURCE_STATES, DXGI_FRAME_STATISTICS, ID3D12CommandQueue, ID3D12Device,
        ID3D12Fence, ID3D12Resource,
        IDXGIAdapter1, IDXGIFactory4, IDXGISwapChain3,
    };

    use crate::noop::resources::{NoopShaderModule, NoopTexture};
    use crate::noop::{NoopAdapter, NoopDevice, NoopInstance, NoopQueue, NoopSurface};
    use core::ffi::c_void;
    use crate::noop::exports::{Texture, TextureDescriptor};
    use crate::types::{DeviceDescriptor, InstanceDescriptor, Label, RequestDeviceError};

    impl NoopInstance {
        #[must_use] pub const fn is_current(&self) -> bool { true }
        #[must_use] pub const fn raw_factory(&self) -> Option<&IDXGIFactory4> { None }
        #[must_use] pub fn expose_dxgi_adapter(&self, _raw: IDXGIAdapter1) -> Option<NoopAdapter> { None }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn from_raw_dxgi_factory(
            _raw_factory: *mut c_void,
            _desc: InstanceDescriptor,
        ) -> Result<Self, String> {
            Err("external DXGI factory adoption is unavailable on the noop backend".to_owned())
        }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn adopt_raw_d3d12_device(
            &self,
            _raw_device: *mut c_void,
            _raw_queue: *mut c_void,
            _desc: &DeviceDescriptor<Label<'_>>,
        ) -> Result<(NoopAdapter, NoopDevice, NoopQueue), RequestDeviceError> {
            Err(RequestDeviceError::from_message(
                "external D3D12 device adoption is unavailable on the noop backend",
            ))
        }
        #[cfg(feature = "dx12-backend")]
        #[allow(dead_code)]
        pub(crate) fn try_expose_dxgi_adapter(&self, _raw: IDXGIAdapter1) -> Result<NoopAdapter, crate::dx12::Dx12Error> {
            Err(crate::dx12::Dx12Error::MissingLibrary("DX12 noop instance"))
        }
    }

    impl NoopAdapter {
        #[must_use] pub const fn luid(&self) -> LUID { LUID { LowPart: 0, HighPart: 0 } }
        #[cfg(feature = "dx12-backend")]
        #[allow(dead_code)]
        pub(crate) fn qualify_tier2(&self) -> Result<(), crate::dx12::Dx12Error> {
            Err(crate::dx12::Dx12Error::MissingLibrary("DX12 noop adapter"))
        }
    }

    impl NoopDevice {
        #[must_use] pub const fn try_raw_d3d12_device(&self) -> Option<&ID3D12Device> { None }
        #[must_use] pub const fn try_raw_d3d12_device_ptr(&self) -> Option<*mut c_void> { None }
        #[must_use] pub const fn try_adapter_luid(&self) -> Option<LUID> { None }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn texture_from_raw_d3d12(
            &self,
            _raw_resource: *mut c_void,
            _desc: &TextureDescriptor<'_>,
            _initial_state: i32,
        ) -> Result<Texture, String> {
            Err("raw D3D12 texture import is unavailable on the noop backend".to_owned())
        }

        #[must_use]
        pub fn texture_from_d3d12(
            &self,
            _resource: ID3D12Resource,
            desc: &TextureDescriptor<'_>,
            _initial_state: D3D12_RESOURCE_STATES,
        ) -> Texture {
            self.create_texture(desc)
        }

        #[must_use]
        pub fn texture_from_d3d12_plane(
            &self,
            _resource: ID3D12Resource,
            desc: &TextureDescriptor<'_>,
            _initial_state: D3D12_RESOURCE_STATES,
            _plane_slice: u32,
        ) -> Texture {
            self.create_texture(desc)
        }

        #[must_use]
        pub fn create_shader_dxbc(&self, _label: Label<'_>, _bytecode: &[u8]) -> NoopShaderModule {
            self.create_shader_module(crate::types::ShaderModuleDescriptor {
                label: None,
                source: crate::types::ShaderSource::Wgsl(std::borrow::Cow::Borrowed("")),
            })
        }

        #[doc(hidden)]
        #[must_use]
        pub fn create_shader_dxbc_static(&self, label: Label<'_>, bytecode: &'static [u8]) -> NoopShaderModule {
            self.create_shader_dxbc(label, bytecode)
        }
    }

    impl NoopQueue {
        pub fn wait_d3d12_fence(&self, _fence: &ID3D12Fence, _value: u64) -> Result<(), String> {
            Err("noop queue does not support D3D12 fences".into())
        }

        pub fn signal_d3d12_fence(&self, _fence: &ID3D12Fence, _value: u64) -> Result<(), String> {
            Err("noop queue does not support D3D12 fences".into())
        }

        #[must_use]
        pub const fn try_raw_d3d12_queue(&self) -> Option<&ID3D12CommandQueue> {
            None
        }

        #[must_use]
        pub const fn try_raw_d3d12_queue_ptr(&self) -> Option<*mut c_void> {
            None
        }
    }

    impl NoopSurface<'_> {
        #[must_use] pub const fn buffer_count(&self) -> Option<u32> { None }
        #[must_use] pub const fn waitable_handle(&self) -> Option<HANDLE> { None }
        #[must_use] pub const fn swap_chain(&self) -> Option<IDXGISwapChain3> { None }
        #[must_use] pub const fn last_present_count(&self) -> Option<u32> { None }
        #[must_use] pub const fn frame_statistics(&self) -> Option<DXGI_FRAME_STATISTICS> { None }
        pub fn set_present_rects(&self, _rects: &[RECT]) {}
        pub fn set_prefer_flip_discard(&self, _prefer: bool) {}
        #[must_use] pub const fn take_present_count_untracked(&self) -> bool { false }
        #[must_use] pub const fn uses_composition_swapchain(&self) -> bool { false }
    }

    impl NoopTexture {
        #[cfg(feature = "dx12-backend")]
        #[must_use]
        pub const fn raw_dx12(&self) -> Option<&crate::dx12::upload::Dx12Texture> {
            None
        }
        #[must_use] pub const fn try_raw_d3d12_resource_ptr(&self) -> Option<*mut c_void> { None }
        #[must_use] pub const fn set_next_copy_subrects(&self, _rects: &[[u32; 4]]) -> bool { false }
    }
}

#[cfg(target_vendor = "apple")]
mod metal_stubs {
    use core::any::Any;
    use core::ffi::c_void;
    use std::sync::Arc;
    use crate::noop::command::NoopCommandEncoder;
    use crate::noop::resources::{NoopShaderModule, NoopTexture};
    use crate::noop::{NoopAdapter, NoopDevice, NoopInstance, NoopQueue, NoopSurface};
    use crate::types::{DeviceDescriptor, Label, RequestDeviceError};

    impl NoopInstance {
        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn adopt_raw_metal_queue(
            &self,
            _raw_queue: *mut c_void,
            _desc: &DeviceDescriptor<Label<'_>>,
        ) -> Result<(NoopAdapter, NoopDevice, NoopQueue), RequestDeviceError> {
            Err(RequestDeviceError::from_message(
                "external Metal queue adoption is unavailable on the noop backend",
            ))
        }
    }

    impl NoopQueue {
        #[must_use]
        pub const fn try_raw_metal_queue_ptr(&self) -> Option<*mut c_void> {
            None
        }
    }

    impl NoopDevice {
        #[must_use] pub const fn current_allocated_size(&self) -> Option<u64> { None }
        #[must_use] pub const fn try_raw_metal_device_ptr(&self) -> Option<*mut c_void> { None }

        /// # Safety
        /// No-op stub; always returns `Err`.
        pub unsafe fn texture_from_raw_metal(
            &self,
            _raw_texture: *mut c_void,
            _desc: &crate::noop::exports::TextureDescriptor<'_>,
            _keep_alive: Option<Arc<dyn Any + Send + Sync>>,
        ) -> Result<NoopTexture, String> {
            Err("raw Metal texture import is unavailable on the noop backend".to_owned())
        }

        #[cfg(feature = "metal-backend")]
        #[must_use]
        pub const fn try_raw_metal_device(
            &self,
        ) -> Option<&rune_objc::metal::MTLDevice> {
            None
        }

        #[cfg(feature = "metal-backend")]
        #[must_use]
        pub fn texture_from_metal(
            &self,
            _raw: rune_objc::Retained<rune_objc::metal::MTLTexture>,
            desc: &crate::noop::exports::TextureDescriptor<'_>,
            _owner: crate::metal::Owner,
        ) -> NoopTexture {
            self.create_texture(desc)
        }

        pub fn create_shader_metallib(
            &self,
            _label: Label<'_>,
            _bytes: &[u8],
            _entry_points: &[(&str, [u32; 3])],
        ) -> Result<NoopShaderModule, String> {
            Err("noop device does not support Metal libraries".into())
        }
    }

    impl NoopShaderModule {
        #[must_use] pub const fn ready(&self) -> bool { false }
    }

    impl NoopTexture {
        #[must_use] pub const fn try_raw_metal_texture_ptr(&self) -> Option<*mut c_void> { None }
        #[must_use] pub const fn set_purgeable(&self, _state: crate::PurgeableState) -> bool { false }
    }

    impl NoopCommandEncoder {
        #[cfg(feature = "metal-backend")]
        pub fn wait_for_metal_event(
            &mut self,
            _event: &rune_objc::metal::MTLEvent,
            _value: u64,
        ) {
        }

        #[cfg(feature = "metal-backend")]
        pub fn signal_metal_event_on_finish(
            &mut self,
            _event: &rune_objc::metal::MTLEvent,
            _value: u64,
        ) {
        }
    }

    impl NoopSurface<'_> {
        #[must_use]
        pub const fn layer(&self) -> Option<&rune_objc::AnyObject> {
            None
        }
    }
}