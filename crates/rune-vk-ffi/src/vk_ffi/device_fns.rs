//! Loaded Vulkan logical device handle + 103 resolved device-level function pointers.
//!
//! Every `pub unsafe fn` wrapper on `Device` forwards directly to the matching Vulkan C entry point
//! and requires the caller to uphold that command's Vulkan specification VUIDs.

#![allow(unsafe_code, non_camel_case_types, clippy::missing_safety_doc)]

use core::ffi::{c_int, c_void};
use core::mem::{self, MaybeUninit};
use core::ptr;
use std::sync::Arc;

use super::loader::{enumerate_vec, load_dev_opt, load_dev_promoted, load_dev_req, vk_ok};
use super::*;

/// Loaded Vulkan logical device handle + 103 device-level function pointers resolved strictly from
/// the negotiated Vulkan `api_version` and enabled extensions.
///
/// Retains an `Arc<DynLib>` so cloned tables cannot outlive `libvulkan`.
#[derive(Clone)]
pub struct Device {
    _lib: Arc<DynLib>,
    handle: DeviceHandle,
    // Device & Queue (5)
    destroy_device: unsafe extern "system" fn(DeviceHandle, *const c_void),
    get_device_queue: unsafe extern "system" fn(DeviceHandle, u32, u32, *mut Queue),
    queue_submit: unsafe extern "system" fn(Queue, u32, *const SubmitInfo, Fence) -> Result,
    queue_wait_idle: unsafe extern "system" fn(Queue) -> Result,
    device_wait_idle: unsafe extern "system" fn(DeviceHandle) -> Result,
    // Memory (6)
    allocate_memory: unsafe extern "system" fn(DeviceHandle, *const MemoryAllocateInfo, *const c_void, *mut DeviceMemory) -> Result,
    free_memory: unsafe extern "system" fn(DeviceHandle, DeviceMemory, *const c_void),
    map_memory: unsafe extern "system" fn(DeviceHandle, DeviceMemory, DeviceSize, DeviceSize, MemoryMapFlags, *mut *mut c_void) -> Result,
    unmap_memory: unsafe extern "system" fn(DeviceHandle, DeviceMemory),
    flush_mapped_memory_ranges: unsafe extern "system" fn(DeviceHandle, u32, *const MappedMemoryRange) -> Result,
    invalidate_mapped_memory_ranges: unsafe extern "system" fn(DeviceHandle, u32, *const MappedMemoryRange) -> Result,
    // Buffers & Images (10)
    create_buffer: unsafe extern "system" fn(DeviceHandle, *const BufferCreateInfo, *const c_void, *mut Buffer) -> Result,
    destroy_buffer: unsafe extern "system" fn(DeviceHandle, Buffer, *const c_void),
    get_buffer_memory_requirements: unsafe extern "system" fn(DeviceHandle, Buffer, *mut MemoryRequirements),
    bind_buffer_memory: unsafe extern "system" fn(DeviceHandle, Buffer, DeviceMemory, DeviceSize) -> Result,
    create_image: unsafe extern "system" fn(DeviceHandle, *const ImageCreateInfo, *const c_void, *mut Image) -> Result,
    destroy_image: unsafe extern "system" fn(DeviceHandle, Image, *const c_void),
    get_image_memory_requirements: unsafe extern "system" fn(DeviceHandle, Image, *mut MemoryRequirements),
    get_image_memory_requirements2: Option<unsafe extern "system" fn(DeviceHandle, *const ImageMemoryRequirementsInfo2, *mut MemoryRequirements2)>,
    bind_image_memory: unsafe extern "system" fn(DeviceHandle, Image, DeviceMemory, DeviceSize) -> Result,
    bind_image_memory2: Option<unsafe extern "system" fn(DeviceHandle, u32, *const BindImageMemoryInfo) -> Result>,
    // Views, Samplers & YCbCr (6)
    create_image_view: unsafe extern "system" fn(DeviceHandle, *const ImageViewCreateInfo, *const c_void, *mut ImageView) -> Result,
    destroy_image_view: unsafe extern "system" fn(DeviceHandle, ImageView, *const c_void),
    create_sampler: unsafe extern "system" fn(DeviceHandle, *const SamplerCreateInfo, *const c_void, *mut Sampler) -> Result,
    destroy_sampler: unsafe extern "system" fn(DeviceHandle, Sampler, *const c_void),
    create_sampler_ycbcr_conversion: Option<unsafe extern "system" fn(DeviceHandle, *const SamplerYcbcrConversionCreateInfo, *const c_void, *mut SamplerYcbcrConversion) -> Result>,
    destroy_sampler_ycbcr_conversion: Option<unsafe extern "system" fn(DeviceHandle, SamplerYcbcrConversion, *const c_void)>,
    // Shaders, Pipelines & Passes (15)
    create_shader_module: unsafe extern "system" fn(DeviceHandle, *const ShaderModuleCreateInfo, *const c_void, *mut ShaderModule) -> Result,
    destroy_shader_module: unsafe extern "system" fn(DeviceHandle, ShaderModule, *const c_void),
    create_pipeline_cache: unsafe extern "system" fn(DeviceHandle, *const PipelineCacheCreateInfo, *const c_void, *mut PipelineCache) -> Result,
    destroy_pipeline_cache: unsafe extern "system" fn(DeviceHandle, PipelineCache, *const c_void),
    get_pipeline_cache_data: unsafe extern "system" fn(DeviceHandle, PipelineCache, *mut usize, *mut c_void) -> Result,
    merge_pipeline_caches: unsafe extern "system" fn(DeviceHandle, PipelineCache, u32, *const PipelineCache) -> Result,
    create_pipeline_layout: unsafe extern "system" fn(DeviceHandle, *const PipelineLayoutCreateInfo, *const c_void, *mut PipelineLayout) -> Result,
    destroy_pipeline_layout: unsafe extern "system" fn(DeviceHandle, PipelineLayout, *const c_void),
    create_graphics_pipelines: unsafe extern "system" fn(DeviceHandle, PipelineCache, u32, *const GraphicsPipelineCreateInfo, *const c_void, *mut Pipeline) -> Result,
    create_compute_pipelines: unsafe extern "system" fn(DeviceHandle, PipelineCache, u32, *const ComputePipelineCreateInfo, *const c_void, *mut Pipeline) -> Result,
    destroy_pipeline: unsafe extern "system" fn(DeviceHandle, Pipeline, *const c_void),
    create_render_pass: unsafe extern "system" fn(DeviceHandle, *const RenderPassCreateInfo, *const c_void, *mut RenderPass) -> Result,
    destroy_render_pass: unsafe extern "system" fn(DeviceHandle, RenderPass, *const c_void),
    create_framebuffer: unsafe extern "system" fn(DeviceHandle, *const FramebufferCreateInfo, *const c_void, *mut Framebuffer) -> Result,
    destroy_framebuffer: unsafe extern "system" fn(DeviceHandle, Framebuffer, *const c_void),
    // Descriptors (7)
    create_descriptor_set_layout: unsafe extern "system" fn(DeviceHandle, *const DescriptorSetLayoutCreateInfo, *const c_void, *mut DescriptorSetLayout) -> Result,
    destroy_descriptor_set_layout: unsafe extern "system" fn(DeviceHandle, DescriptorSetLayout, *const c_void),
    create_descriptor_pool: unsafe extern "system" fn(DeviceHandle, *const DescriptorPoolCreateInfo, *const c_void, *mut DescriptorPool) -> Result,
    destroy_descriptor_pool: unsafe extern "system" fn(DeviceHandle, DescriptorPool, *const c_void),
    allocate_descriptor_sets: unsafe extern "system" fn(DeviceHandle, *const DescriptorSetAllocateInfo, *mut DescriptorSet) -> Result,
    free_descriptor_sets: unsafe extern "system" fn(DeviceHandle, DescriptorPool, u32, *const DescriptorSet) -> Result,
    update_descriptor_sets: unsafe extern "system" fn(DeviceHandle, u32, *const WriteDescriptorSet, u32, *const CopyDescriptorSet),
    // Command Pools & Buffers (8)
    create_command_pool: unsafe extern "system" fn(DeviceHandle, *const CommandPoolCreateInfo, *const c_void, *mut CommandPool) -> Result,
    destroy_command_pool: unsafe extern "system" fn(DeviceHandle, CommandPool, *const c_void),
    reset_command_pool: unsafe extern "system" fn(DeviceHandle, CommandPool, CommandPoolResetFlags) -> Result,
    trim_command_pool: Option<unsafe extern "system" fn(DeviceHandle, CommandPool, CommandPoolTrimFlags)>,
    allocate_command_buffers: unsafe extern "system" fn(DeviceHandle, *const CommandBufferAllocateInfo, *mut CommandBuffer) -> Result,
    free_command_buffers: unsafe extern "system" fn(DeviceHandle, CommandPool, u32, *const CommandBuffer),
    begin_command_buffer: unsafe extern "system" fn(CommandBuffer, *const CommandBufferBeginInfo) -> Result,
    end_command_buffer: unsafe extern "system" fn(CommandBuffer) -> Result,
    // vkCmd* Recording (29)
    cmd_begin_render_pass: unsafe extern "system" fn(CommandBuffer, *const RenderPassBeginInfo, SubpassContents),
    cmd_end_render_pass: unsafe extern "system" fn(CommandBuffer),
    cmd_bind_pipeline: unsafe extern "system" fn(CommandBuffer, PipelineBindPoint, Pipeline),
    cmd_bind_descriptor_sets: unsafe extern "system" fn(CommandBuffer, PipelineBindPoint, PipelineLayout, u32, u32, *const DescriptorSet, u32, *const u32),
    cmd_bind_index_buffer: unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, IndexType),
    cmd_bind_vertex_buffers: unsafe extern "system" fn(CommandBuffer, u32, u32, *const Buffer, *const DeviceSize),
    cmd_push_constants: unsafe extern "system" fn(CommandBuffer, PipelineLayout, ShaderStageFlags, u32, u32, *const c_void),
    cmd_set_viewport: unsafe extern "system" fn(CommandBuffer, u32, u32, *const Viewport),
    cmd_set_scissor: unsafe extern "system" fn(CommandBuffer, u32, u32, *const Rect2D),
    cmd_set_blend_constants: unsafe extern "system" fn(CommandBuffer, *const [f32; 4]),
    cmd_set_stencil_reference: unsafe extern "system" fn(CommandBuffer, StencilFaceFlags, u32),
    cmd_draw: unsafe extern "system" fn(CommandBuffer, u32, u32, u32, u32),
    cmd_draw_indexed: unsafe extern "system" fn(CommandBuffer, u32, u32, u32, i32, u32),
    cmd_draw_indirect: unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, u32, u32),
    cmd_draw_indexed_indirect: unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, u32, u32),
    cmd_draw_indirect_count_khr: Option<unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, Buffer, DeviceSize, u32, u32)>,
    cmd_draw_indexed_indirect_count_khr: Option<unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, Buffer, DeviceSize, u32, u32)>,
    cmd_dispatch: unsafe extern "system" fn(CommandBuffer, u32, u32, u32),
    cmd_dispatch_indirect: unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize),
    cmd_copy_buffer: unsafe extern "system" fn(CommandBuffer, Buffer, Buffer, u32, *const BufferCopy),
    cmd_copy_image: unsafe extern "system" fn(CommandBuffer, Image, ImageLayout, Image, ImageLayout, u32, *const ImageCopy),
    cmd_copy_buffer_to_image: unsafe extern "system" fn(CommandBuffer, Buffer, Image, ImageLayout, u32, *const BufferImageCopy),
    cmd_copy_image_to_buffer: unsafe extern "system" fn(CommandBuffer, Image, ImageLayout, Buffer, u32, *const BufferImageCopy),
    cmd_clear_color_image: unsafe extern "system" fn(CommandBuffer, Image, ImageLayout, *const ClearColorValue, u32, *const ImageSubresourceRange),
    cmd_clear_depth_stencil_image: unsafe extern "system" fn(CommandBuffer, Image, ImageLayout, *const ClearDepthStencilValue, u32, *const ImageSubresourceRange),
    cmd_fill_buffer: unsafe extern "system" fn(CommandBuffer, Buffer, DeviceSize, DeviceSize, u32),
    cmd_pipeline_barrier: unsafe extern "system" fn(CommandBuffer, PipelineStageFlags, PipelineStageFlags, DependencyFlags, u32, *const MemoryBarrier, u32, *const BufferMemoryBarrier, u32, *const ImageMemoryBarrier),
    cmd_begin_query: unsafe extern "system" fn(CommandBuffer, QueryPool, u32, QueryControlFlags),
    cmd_end_query: unsafe extern "system" fn(CommandBuffer, QueryPool, u32),
    cmd_reset_query_pool: unsafe extern "system" fn(CommandBuffer, QueryPool, u32, u32),
    cmd_write_timestamp: unsafe extern "system" fn(CommandBuffer, PipelineStageFlags, QueryPool, u32),
    cmd_copy_query_pool_results: unsafe extern "system" fn(CommandBuffer, QueryPool, u32, u32, Buffer, DeviceSize, DeviceSize, QueryResultFlags),
    // Sync, Queries, Swapchain & External Memory/Semaphore (17)
    create_fence: unsafe extern "system" fn(DeviceHandle, *const FenceCreateInfo, *const c_void, *mut Fence) -> Result,
    destroy_fence: unsafe extern "system" fn(DeviceHandle, Fence, *const c_void),
    reset_fences: unsafe extern "system" fn(DeviceHandle, u32, *const Fence) -> Result,
    get_fence_status: unsafe extern "system" fn(DeviceHandle, Fence) -> Result,
    wait_for_fences: unsafe extern "system" fn(DeviceHandle, u32, *const Fence, Bool32, u64) -> Result,
    create_semaphore: unsafe extern "system" fn(DeviceHandle, *const SemaphoreCreateInfo, *const c_void, *mut Semaphore) -> Result,
    destroy_semaphore: unsafe extern "system" fn(DeviceHandle, Semaphore, *const c_void),
    get_semaphore_counter_value: Option<unsafe extern "system" fn(DeviceHandle, Semaphore, *mut u64) -> Result>,
    wait_semaphores: Option<unsafe extern "system" fn(DeviceHandle, *const SemaphoreWaitInfo, u64) -> Result>,
    create_query_pool: unsafe extern "system" fn(DeviceHandle, *const QueryPoolCreateInfo, *const c_void, *mut QueryPool) -> Result,
    destroy_query_pool: unsafe extern "system" fn(DeviceHandle, QueryPool, *const c_void),
    create_swapchain_khr: Option<unsafe extern "system" fn(DeviceHandle, *const SwapchainCreateInfoKHR, *const c_void, *mut SwapchainKHR) -> Result>,
    destroy_swapchain_khr: Option<unsafe extern "system" fn(DeviceHandle, SwapchainKHR, *const c_void)>,
    get_swapchain_images_khr: Option<unsafe extern "system" fn(DeviceHandle, SwapchainKHR, *mut u32, *mut Image) -> Result>,
    acquire_next_image_khr: Option<unsafe extern "system" fn(DeviceHandle, SwapchainKHR, u64, Semaphore, Fence, *mut u32) -> Result>,
    queue_present_khr: Option<unsafe extern "system" fn(Queue, *const PresentInfoKHR) -> Result>,
    get_memory_fd_properties_khr: Option<unsafe extern "system" fn(DeviceHandle, ExternalMemoryHandleTypeFlags, c_int, *mut MemoryFdPropertiesKHR) -> Result>,
    import_semaphore_fd_khr: Option<unsafe extern "system" fn(DeviceHandle, *const ImportSemaphoreFdInfoKHR) -> Result>,
    get_android_hardware_buffer_properties_android: Option<unsafe extern "system" fn(DeviceHandle, *const AHardwareBuffer, *mut AndroidHardwareBufferPropertiesANDROID) -> Result>,
    get_refresh_cycle_duration_google: Option<unsafe extern "system" fn(DeviceHandle, SwapchainKHR, *mut RefreshCycleDurationGOOGLE) -> Result>,
    get_past_presentation_timing_google: Option<unsafe extern "system" fn(DeviceHandle, SwapchainKHR, *mut u32, *mut PastPresentationTimingGOOGLE) -> Result>,
}

macro_rules! vk_create {
    ($fn_name:ident, $field:ident, $info:ty, $ret:ty) => {
        pub unsafe fn $fn_name(&self, info: &$info) -> VkResult<$ret> {
            let mut out = <$ret>::null();
            // SAFETY: `self.handle` is a live `VkDevice` and `info`/`out` are valid.
            vk_ok(unsafe { (self.$field)(self.handle, info, ptr::null(), &mut out) })?;
            Ok(out)
        }
    };
}

macro_rules! vk_destroy {
    ($fn_name:ident, $field:ident, $arg:ty) => {
        pub unsafe fn $fn_name(&self, obj: $arg) {
            // SAFETY: caller guarantees `obj` is idle and owned by `self.handle`.
            unsafe { (self.$field)(self.handle, obj, ptr::null()) };
        }
    };
}

impl Device {
    #[allow(clippy::missing_transmute_annotations)]
    pub(crate) unsafe fn load(
        lib: Arc<DynLib>,
        gdpa: PFN_vkGetDeviceProcAddr,
        h: DeviceHandle,
        api_version: u32,
        exts: DeviceExtensions,
    ) -> Option<Self> {
        let core11 = api_version >= API_VERSION_1_1;
        let core12 = api_version >= API_VERSION_1_2;
        Some(Self {
            _lib: lib,
            handle: h,
            destroy_device: load_dev_req!(gdpa, h, c"vkDestroyDevice", _),
            get_device_queue: load_dev_req!(gdpa, h, c"vkGetDeviceQueue", _),
            queue_submit: load_dev_req!(gdpa, h, c"vkQueueSubmit", _),
            queue_wait_idle: load_dev_req!(gdpa, h, c"vkQueueWaitIdle", _),
            device_wait_idle: load_dev_req!(gdpa, h, c"vkDeviceWaitIdle", _),
            allocate_memory: load_dev_req!(gdpa, h, c"vkAllocateMemory", _),
            free_memory: load_dev_req!(gdpa, h, c"vkFreeMemory", _),
            map_memory: load_dev_req!(gdpa, h, c"vkMapMemory", _),
            unmap_memory: load_dev_req!(gdpa, h, c"vkUnmapMemory", _),
            flush_mapped_memory_ranges: load_dev_req!(gdpa, h, c"vkFlushMappedMemoryRanges", _),
            invalidate_mapped_memory_ranges: load_dev_req!(gdpa, h, c"vkInvalidateMappedMemoryRanges", _),
            create_buffer: load_dev_req!(gdpa, h, c"vkCreateBuffer", _),
            destroy_buffer: load_dev_req!(gdpa, h, c"vkDestroyBuffer", _),
            get_buffer_memory_requirements: load_dev_req!(gdpa, h, c"vkGetBufferMemoryRequirements", _),
            bind_buffer_memory: load_dev_req!(gdpa, h, c"vkBindBufferMemory", _),
            create_image: load_dev_req!(gdpa, h, c"vkCreateImage", _),
            destroy_image: load_dev_req!(gdpa, h, c"vkDestroyImage", _),
            get_image_memory_requirements: load_dev_req!(gdpa, h, c"vkGetImageMemoryRequirements", _),
            get_image_memory_requirements2: load_dev_promoted!(gdpa, h, core11, c"vkGetImageMemoryRequirements2", exts.khr_get_memory_requirements2, c"vkGetImageMemoryRequirements2KHR", _),
            bind_image_memory: load_dev_req!(gdpa, h, c"vkBindImageMemory", _),
            bind_image_memory2: load_dev_promoted!(gdpa, h, core11, c"vkBindImageMemory2", exts.khr_bind_memory2, c"vkBindImageMemory2KHR", _),
            create_image_view: load_dev_req!(gdpa, h, c"vkCreateImageView", _),
            destroy_image_view: load_dev_req!(gdpa, h, c"vkDestroyImageView", _),
            create_sampler: load_dev_req!(gdpa, h, c"vkCreateSampler", _),
            destroy_sampler: load_dev_req!(gdpa, h, c"vkDestroySampler", _),
            create_sampler_ycbcr_conversion: load_dev_promoted!(gdpa, h, core11, c"vkCreateSamplerYcbcrConversion", exts.khr_sampler_ycbcr_conversion, c"vkCreateSamplerYcbcrConversionKHR", _),
            destroy_sampler_ycbcr_conversion: load_dev_promoted!(gdpa, h, core11, c"vkDestroySamplerYcbcrConversion", exts.khr_sampler_ycbcr_conversion, c"vkDestroySamplerYcbcrConversionKHR", _),
            create_shader_module: load_dev_req!(gdpa, h, c"vkCreateShaderModule", _),
            destroy_shader_module: load_dev_req!(gdpa, h, c"vkDestroyShaderModule", _),
            create_pipeline_cache: load_dev_req!(gdpa, h, c"vkCreatePipelineCache", _),
            destroy_pipeline_cache: load_dev_req!(gdpa, h, c"vkDestroyPipelineCache", _),
            get_pipeline_cache_data: load_dev_req!(gdpa, h, c"vkGetPipelineCacheData", _),
            merge_pipeline_caches: load_dev_req!(gdpa, h, c"vkMergePipelineCaches", _),
            create_pipeline_layout: load_dev_req!(gdpa, h, c"vkCreatePipelineLayout", _),
            destroy_pipeline_layout: load_dev_req!(gdpa, h, c"vkDestroyPipelineLayout", _),
            create_graphics_pipelines: load_dev_req!(gdpa, h, c"vkCreateGraphicsPipelines", _),
            create_compute_pipelines: load_dev_req!(gdpa, h, c"vkCreateComputePipelines", _),
            destroy_pipeline: load_dev_req!(gdpa, h, c"vkDestroyPipeline", _),
            create_render_pass: load_dev_req!(gdpa, h, c"vkCreateRenderPass", _),
            destroy_render_pass: load_dev_req!(gdpa, h, c"vkDestroyRenderPass", _),
            create_framebuffer: load_dev_req!(gdpa, h, c"vkCreateFramebuffer", _),
            destroy_framebuffer: load_dev_req!(gdpa, h, c"vkDestroyFramebuffer", _),
            create_descriptor_set_layout: load_dev_req!(gdpa, h, c"vkCreateDescriptorSetLayout", _),
            destroy_descriptor_set_layout: load_dev_req!(gdpa, h, c"vkDestroyDescriptorSetLayout", _),
            create_descriptor_pool: load_dev_req!(gdpa, h, c"vkCreateDescriptorPool", _),
            destroy_descriptor_pool: load_dev_req!(gdpa, h, c"vkDestroyDescriptorPool", _),
            allocate_descriptor_sets: load_dev_req!(gdpa, h, c"vkAllocateDescriptorSets", _),
            free_descriptor_sets: load_dev_req!(gdpa, h, c"vkFreeDescriptorSets", _),
            update_descriptor_sets: load_dev_req!(gdpa, h, c"vkUpdateDescriptorSets", _),
            create_command_pool: load_dev_req!(gdpa, h, c"vkCreateCommandPool", _),
            destroy_command_pool: load_dev_req!(gdpa, h, c"vkDestroyCommandPool", _),
            reset_command_pool: load_dev_req!(gdpa, h, c"vkResetCommandPool", _),
            trim_command_pool: load_dev_promoted!(gdpa, h, core11, c"vkTrimCommandPool", exts.khr_maintenance1, c"vkTrimCommandPoolKHR", _),
            allocate_command_buffers: load_dev_req!(gdpa, h, c"vkAllocateCommandBuffers", _),
            free_command_buffers: load_dev_req!(gdpa, h, c"vkFreeCommandBuffers", _),
            begin_command_buffer: load_dev_req!(gdpa, h, c"vkBeginCommandBuffer", _),
            end_command_buffer: load_dev_req!(gdpa, h, c"vkEndCommandBuffer", _),
            cmd_begin_render_pass: load_dev_req!(gdpa, h, c"vkCmdBeginRenderPass", _),
            cmd_end_render_pass: load_dev_req!(gdpa, h, c"vkCmdEndRenderPass", _),
            cmd_bind_pipeline: load_dev_req!(gdpa, h, c"vkCmdBindPipeline", _),
            cmd_bind_descriptor_sets: load_dev_req!(gdpa, h, c"vkCmdBindDescriptorSets", _),
            cmd_bind_index_buffer: load_dev_req!(gdpa, h, c"vkCmdBindIndexBuffer", _),
            cmd_bind_vertex_buffers: load_dev_req!(gdpa, h, c"vkCmdBindVertexBuffers", _),
            cmd_push_constants: load_dev_req!(gdpa, h, c"vkCmdPushConstants", _),
            cmd_set_viewport: load_dev_req!(gdpa, h, c"vkCmdSetViewport", _),
            cmd_set_scissor: load_dev_req!(gdpa, h, c"vkCmdSetScissor", _),
            cmd_set_blend_constants: load_dev_req!(gdpa, h, c"vkCmdSetBlendConstants", _),
            cmd_set_stencil_reference: load_dev_req!(gdpa, h, c"vkCmdSetStencilReference", _),
            cmd_draw: load_dev_req!(gdpa, h, c"vkCmdDraw", _),
            cmd_draw_indexed: load_dev_req!(gdpa, h, c"vkCmdDrawIndexed", _),
            cmd_draw_indirect: load_dev_req!(gdpa, h, c"vkCmdDrawIndirect", _),
            cmd_draw_indexed_indirect: load_dev_req!(gdpa, h, c"vkCmdDrawIndexedIndirect", _),
            cmd_dispatch: load_dev_req!(gdpa, h, c"vkCmdDispatch", _),
            cmd_draw_indirect_count_khr: load_dev_opt!(gdpa, h, exts.khr_draw_indirect_count, c"vkCmdDrawIndirectCountKHR", _),
            cmd_draw_indexed_indirect_count_khr: load_dev_opt!(gdpa, h, exts.khr_draw_indirect_count, c"vkCmdDrawIndexedIndirectCountKHR", _),
            cmd_dispatch_indirect: load_dev_req!(gdpa, h, c"vkCmdDispatchIndirect", _),
            cmd_copy_buffer: load_dev_req!(gdpa, h, c"vkCmdCopyBuffer", _),
            cmd_copy_image: load_dev_req!(gdpa, h, c"vkCmdCopyImage", _),
            cmd_copy_buffer_to_image: load_dev_req!(gdpa, h, c"vkCmdCopyBufferToImage", _),
            cmd_copy_image_to_buffer: load_dev_req!(gdpa, h, c"vkCmdCopyImageToBuffer", _),
            cmd_clear_color_image: load_dev_req!(gdpa, h, c"vkCmdClearColorImage", _),
            cmd_clear_depth_stencil_image: load_dev_req!(gdpa, h, c"vkCmdClearDepthStencilImage", _),
            cmd_fill_buffer: load_dev_req!(gdpa, h, c"vkCmdFillBuffer", _),
            cmd_pipeline_barrier: load_dev_req!(gdpa, h, c"vkCmdPipelineBarrier", _),
            cmd_begin_query: load_dev_req!(gdpa, h, c"vkCmdBeginQuery", _),
            cmd_end_query: load_dev_req!(gdpa, h, c"vkCmdEndQuery", _),
            cmd_reset_query_pool: load_dev_req!(gdpa, h, c"vkCmdResetQueryPool", _),
            cmd_write_timestamp: load_dev_req!(gdpa, h, c"vkCmdWriteTimestamp", _),
            cmd_copy_query_pool_results: load_dev_req!(gdpa, h, c"vkCmdCopyQueryPoolResults", _),
            create_fence: load_dev_req!(gdpa, h, c"vkCreateFence", _),
            destroy_fence: load_dev_req!(gdpa, h, c"vkDestroyFence", _),
            reset_fences: load_dev_req!(gdpa, h, c"vkResetFences", _),
            get_fence_status: load_dev_req!(gdpa, h, c"vkGetFenceStatus", _),
            wait_for_fences: load_dev_req!(gdpa, h, c"vkWaitForFences", _),
            create_semaphore: load_dev_req!(gdpa, h, c"vkCreateSemaphore", _),
            destroy_semaphore: load_dev_req!(gdpa, h, c"vkDestroySemaphore", _),
            get_semaphore_counter_value: load_dev_promoted!(gdpa, h, core12, c"vkGetSemaphoreCounterValue", exts.khr_timeline_semaphore, c"vkGetSemaphoreCounterValueKHR", _),
            wait_semaphores: load_dev_promoted!(gdpa, h, core12, c"vkWaitSemaphores", exts.khr_timeline_semaphore, c"vkWaitSemaphoresKHR", _),
            create_query_pool: load_dev_req!(gdpa, h, c"vkCreateQueryPool", _),
            destroy_query_pool: load_dev_req!(gdpa, h, c"vkDestroyQueryPool", _),
            create_swapchain_khr: load_dev_opt!(gdpa, h, exts.khr_swapchain, c"vkCreateSwapchainKHR", _),
            destroy_swapchain_khr: load_dev_opt!(gdpa, h, exts.khr_swapchain, c"vkDestroySwapchainKHR", _),
            get_swapchain_images_khr: load_dev_opt!(gdpa, h, exts.khr_swapchain, c"vkGetSwapchainImagesKHR", _),
            acquire_next_image_khr: load_dev_opt!(gdpa, h, exts.khr_swapchain, c"vkAcquireNextImageKHR", _),
            queue_present_khr: load_dev_opt!(gdpa, h, exts.khr_swapchain, c"vkQueuePresentKHR", _),
            get_memory_fd_properties_khr: load_dev_opt!(gdpa, h, exts.khr_external_memory_fd, c"vkGetMemoryFdPropertiesKHR", _),
            import_semaphore_fd_khr: load_dev_opt!(gdpa, h, exts.khr_external_semaphore_fd, c"vkImportSemaphoreFdKHR", _),
            get_android_hardware_buffer_properties_android: load_dev_opt!(gdpa, h, exts.android_external_memory_ahb, c"vkGetAndroidHardwareBufferPropertiesANDROID", _),
            get_refresh_cycle_duration_google: load_dev_opt!(gdpa, h, exts.google_display_timing, c"vkGetRefreshCycleDurationGOOGLE", _),
            get_past_presentation_timing_google: load_dev_opt!(gdpa, h, exts.google_display_timing, c"vkGetPastPresentationTimingGOOGLE", _),
        })
    }

    #[inline] #[must_use] pub const fn handle(&self) -> DeviceHandle { self.handle }
    #[inline] #[must_use] pub const fn has_timeline_semaphore(&self) -> bool {
        self.get_semaphore_counter_value.is_some() && self.wait_semaphores.is_some()
    }
    #[inline] #[must_use] pub const fn has_draw_indirect_count(&self) -> bool {
        self.cmd_draw_indirect_count_khr.is_some() && self.cmd_draw_indexed_indirect_count_khr.is_some()
    }
    #[inline] #[must_use] pub const fn has_display_timing(&self) -> bool {
        self.get_refresh_cycle_duration_google.is_some() && self.get_past_presentation_timing_google.is_some()
    }
    #[inline] #[must_use] pub const fn has_get_image_memory_requirements2(&self) -> bool { self.get_image_memory_requirements2.is_some() }
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn has_trim_command_pool(&self) -> bool { self.trim_command_pool.is_some() }
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn has_swapchain(&self) -> bool { self.create_swapchain_khr.is_some() }
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn has_bind_image_memory2(&self) -> bool { self.bind_image_memory2.is_some() }

    pub unsafe fn destroy_device(&self) {
        // SAFETY: caller guarantees zero live child objects remain on `self.handle`.
        unsafe { (self.destroy_device)(self.handle, ptr::null()) };
    }
    pub unsafe fn get_device_queue(&self, family: u32, index: u32) -> Queue {
        let mut q = Queue::null();
        // SAFETY: `family`/`index` were requested in `vkCreateDevice`.
        unsafe { (self.get_device_queue)(self.handle, family, index, &mut q) };
        q
    }
    pub unsafe fn queue_submit(&self, queue: Queue, submits: &[SubmitInfo], fence: Fence) -> VkResult<()> {
        // SAFETY: `queue`, `submits`, and `fence` are valid for `vkQueueSubmit`.
        vk_ok(unsafe { (self.queue_submit)(queue, submits.len() as u32, submits.as_ptr(), fence) })
    }
    pub unsafe fn queue_wait_idle(&self, queue: Queue) -> VkResult<()> {
        // SAFETY: `queue` belongs to `self.handle`.
        vk_ok(unsafe { (self.queue_wait_idle)(queue) })
    }
    pub unsafe fn device_wait_idle(&self) -> VkResult<()> {
        // SAFETY: `self.handle` is a live `VkDevice`.
        vk_ok(unsafe { (self.device_wait_idle)(self.handle) })
    }

    vk_create!(allocate_memory, allocate_memory, MemoryAllocateInfo, DeviceMemory);
    vk_destroy!(free_memory, free_memory, DeviceMemory);
    pub unsafe fn map_memory(&self, mem: DeviceMemory, offset: DeviceSize, size: DeviceSize, flags: MemoryMapFlags) -> VkResult<*mut c_void> {
        let mut ptr = ptr::null_mut();
        // SAFETY: `mem` is host-visible memory owned by `self.handle`.
        vk_ok(unsafe { (self.map_memory)(self.handle, mem, offset, size, flags, &mut ptr) })?;
        Ok(ptr)
    }
    pub unsafe fn unmap_memory(&self, mem: DeviceMemory) {
        // SAFETY: `mem` is currently mapped on `self.handle`.
        unsafe { (self.unmap_memory)(self.handle, mem) };
    }
    pub unsafe fn flush_mapped_memory_ranges(&self, ranges: &[MappedMemoryRange]) -> VkResult<()> {
        // SAFETY: `ranges` describe mapped ranges on `self.handle`.
        vk_ok(unsafe { (self.flush_mapped_memory_ranges)(self.handle, ranges.len() as u32, ranges.as_ptr()) })
    }
    pub unsafe fn invalidate_mapped_memory_ranges(&self, ranges: &[MappedMemoryRange]) -> VkResult<()> {
        // SAFETY: `ranges` describe mapped ranges on `self.handle`.
        vk_ok(unsafe { (self.invalidate_mapped_memory_ranges)(self.handle, ranges.len() as u32, ranges.as_ptr()) })
    }

    vk_create!(create_buffer, create_buffer, BufferCreateInfo, Buffer);
    vk_destroy!(destroy_buffer, destroy_buffer, Buffer);
    pub unsafe fn get_buffer_memory_requirements(&self, buffer: Buffer) -> MemoryRequirements {
        let mut req = MaybeUninit::<MemoryRequirements>::zeroed();
        // SAFETY: `buffer` is live on `self.handle`.
        unsafe { (self.get_buffer_memory_requirements)(self.handle, buffer, req.as_mut_ptr()); req.assume_init() }
    }
    pub unsafe fn bind_buffer_memory(&self, buffer: Buffer, mem: DeviceMemory, offset: DeviceSize) -> VkResult<()> {
        // SAFETY: `buffer` and `mem` belong to `self.handle`.
        vk_ok(unsafe { (self.bind_buffer_memory)(self.handle, buffer, mem, offset) })
    }

    vk_create!(create_image, create_image, ImageCreateInfo, Image);
    vk_destroy!(destroy_image, destroy_image, Image);
    pub unsafe fn get_image_memory_requirements(&self, image: Image) -> MemoryRequirements {
        let mut req = MaybeUninit::<MemoryRequirements>::zeroed();
        // SAFETY: `image` is live on `self.handle`.
        unsafe { (self.get_image_memory_requirements)(self.handle, image, req.as_mut_ptr()); req.assume_init() }
    }
    pub unsafe fn get_image_memory_requirements2(&self, info: &ImageMemoryRequirementsInfo2, out: &mut MemoryRequirements2) {
        if let Some(f) = self.get_image_memory_requirements2 {
            // SAFETY: caller guarantees valid `p_next` chains on `info` and `out`.
            unsafe { f(self.handle, info, out) };
        }
    }
    pub unsafe fn bind_image_memory(&self, image: Image, mem: DeviceMemory, offset: DeviceSize) -> VkResult<()> {
        // SAFETY: `image` and `mem` belong to `self.handle`.
        vk_ok(unsafe { (self.bind_image_memory)(self.handle, image, mem, offset) })
    }
    pub unsafe fn bind_image_memory2(&self, infos: &[BindImageMemoryInfo]) -> VkResult<()> {
        let Some(f) = self.bind_image_memory2 else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `infos` and any chained structs outlive `vkBindImageMemory2`.
        vk_ok(unsafe { f(self.handle, infos.len() as u32, infos.as_ptr()) })
    }

    vk_create!(create_image_view, create_image_view, ImageViewCreateInfo, ImageView);
    vk_destroy!(destroy_image_view, destroy_image_view, ImageView);
    vk_create!(create_sampler, create_sampler, SamplerCreateInfo, Sampler);
    vk_destroy!(destroy_sampler, destroy_sampler, Sampler);
    pub unsafe fn create_sampler_ycbcr_conversion(&self, info: &SamplerYcbcrConversionCreateInfo) -> VkResult<SamplerYcbcrConversion> {
        let Some(f) = self.create_sampler_ycbcr_conversion else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut out = SamplerYcbcrConversion::null();
        // SAFETY: `info` is valid and YCbCr conversion is enabled on `self.handle`.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut out) })?;
        Ok(out)
    }
    pub unsafe fn destroy_sampler_ycbcr_conversion(&self, conv: SamplerYcbcrConversion) {
        if let Some(f) = self.destroy_sampler_ycbcr_conversion {
            // SAFETY: `conv` is idle and owned by `self.handle`.
            unsafe { f(self.handle, conv, ptr::null()) };
        }
    }

    vk_create!(create_shader_module, create_shader_module, ShaderModuleCreateInfo, ShaderModule);
    vk_destroy!(destroy_shader_module, destroy_shader_module, ShaderModule);
    vk_create!(create_pipeline_cache, create_pipeline_cache, PipelineCacheCreateInfo, PipelineCache);
    vk_destroy!(destroy_pipeline_cache, destroy_pipeline_cache, PipelineCache);
    pub unsafe fn get_pipeline_cache_data(&self, cache: PipelineCache) -> VkResult<Vec<u8>> {
        loop {
            let mut len = 0usize;
            // SAFETY: two-call query on live `cache`.
            vk_ok(unsafe { (self.get_pipeline_cache_data)(self.handle, cache, &mut len, ptr::null_mut()) })?;
            if len == 0 { return Ok(Vec::new()); }
            let cap = len;
            let mut out = Vec::<u8>::with_capacity(cap);
            // SAFETY: `out` has `cap` writable uninitialized bytes (`cap == len > 0`) on live `cache`.
            let res = unsafe { (self.get_pipeline_cache_data)(self.handle, cache, &mut len, out.as_mut_ptr().cast()) };
            if res == Result::SUCCESS {
                if len > cap { return Err(Result::ERROR_UNKNOWN); }
                // SAFETY: `vkGetPipelineCacheData` returned `SUCCESS` and initialized `len <= cap` bytes.
                unsafe { out.set_len(len); }
                return Ok(out);
            }
            if res != Result::INCOMPLETE { return Err(res); }
        }
    }
    pub unsafe fn merge_pipeline_caches(&self, dst: PipelineCache, srcs: &[PipelineCache]) -> VkResult<()> {
        // SAFETY: `dst` and `srcs` are live caches on `self.handle`.
        vk_ok(unsafe { (self.merge_pipeline_caches)(self.handle, dst, srcs.len() as u32, srcs.as_ptr()) })
    }
    vk_create!(create_pipeline_layout, create_pipeline_layout, PipelineLayoutCreateInfo, PipelineLayout);
    vk_destroy!(destroy_pipeline_layout, destroy_pipeline_layout, PipelineLayout);
    pub unsafe fn create_graphics_pipelines(
        &self,
        cache: PipelineCache,
        infos: &[GraphicsPipelineCreateInfo],
    ) -> core::result::Result<Vec<Pipeline>, (Vec<Pipeline>, Result)> {
        let mut out = vec![Pipeline::null(); infos.len()];
        // SAFETY: `infos` and `out` have matching length on `self.handle`.
        let res = unsafe { (self.create_graphics_pipelines)(self.handle, cache, infos.len() as u32, infos.as_ptr(), ptr::null(), out.as_mut_ptr()) };
        if res == Result::SUCCESS { Ok(out) } else { Err((out, res)) }
    }
    pub unsafe fn create_compute_pipelines(
        &self,
        cache: PipelineCache,
        infos: &[ComputePipelineCreateInfo],
    ) -> core::result::Result<Vec<Pipeline>, (Vec<Pipeline>, Result)> {
        let mut out = vec![Pipeline::null(); infos.len()];
        // SAFETY: `infos` and `out` have matching length on `self.handle`.
        let res = unsafe { (self.create_compute_pipelines)(self.handle, cache, infos.len() as u32, infos.as_ptr(), ptr::null(), out.as_mut_ptr()) };
        if res == Result::SUCCESS { Ok(out) } else { Err((out, res)) }
    }
    vk_destroy!(destroy_pipeline, destroy_pipeline, Pipeline);
    vk_create!(create_render_pass, create_render_pass, RenderPassCreateInfo, RenderPass);
    vk_destroy!(destroy_render_pass, destroy_render_pass, RenderPass);
    vk_create!(create_framebuffer, create_framebuffer, FramebufferCreateInfo, Framebuffer);
    vk_destroy!(destroy_framebuffer, destroy_framebuffer, Framebuffer);

    vk_create!(create_descriptor_set_layout, create_descriptor_set_layout, DescriptorSetLayoutCreateInfo, DescriptorSetLayout);
    vk_destroy!(destroy_descriptor_set_layout, destroy_descriptor_set_layout, DescriptorSetLayout);
    vk_create!(create_descriptor_pool, create_descriptor_pool, DescriptorPoolCreateInfo, DescriptorPool);
    vk_destroy!(destroy_descriptor_pool, destroy_descriptor_pool, DescriptorPool);
    pub unsafe fn allocate_descriptor_sets_into(&self, info: &DescriptorSetAllocateInfo, out: &mut [DescriptorSet]) -> VkResult<()> {
        assert_eq!(out.len(), info.descriptor_set_count as usize, "out length must match descriptor_set_count");
        if out.is_empty() { return Ok(()); }
        // SAFETY: `out.len()` equals `info.descriptor_set_count` and caller upholds Vulkan VUIDs.
        vk_ok(unsafe { (self.allocate_descriptor_sets)(self.handle, info, out.as_mut_ptr()) })
    }
    pub unsafe fn allocate_descriptor_sets(&self, info: &DescriptorSetAllocateInfo) -> VkResult<Vec<DescriptorSet>> {
        let mut out = vec![DescriptorSet::null(); info.descriptor_set_count as usize];
        // SAFETY: `out.len()` equals `info.descriptor_set_count` and caller upholds Vulkan VUIDs.
        unsafe { self.allocate_descriptor_sets_into(info, &mut out) }?;
        Ok(out)
    }
    pub unsafe fn free_descriptor_sets(&self, pool: DescriptorPool, sets: &[DescriptorSet]) -> VkResult<()> {
        // SAFETY: `sets` were allocated from `pool` on `self.handle`.
        vk_ok(unsafe { (self.free_descriptor_sets)(self.handle, pool, sets.len() as u32, sets.as_ptr()) })
    }
    pub unsafe fn update_descriptor_sets(&self, writes: &[WriteDescriptorSet], copies: &[CopyDescriptorSet]) {
        // SAFETY: all referenced descriptor sets, buffers, and image views are live.
        unsafe { (self.update_descriptor_sets)(self.handle, writes.len() as u32, writes.as_ptr(), copies.len() as u32, copies.as_ptr()) };
    }

    vk_create!(create_command_pool, create_command_pool, CommandPoolCreateInfo, CommandPool);
    vk_destroy!(destroy_command_pool, destroy_command_pool, CommandPool);
    pub unsafe fn reset_command_pool(&self, pool: CommandPool, flags: CommandPoolResetFlags) -> VkResult<()> {
        // SAFETY: all command buffers from `pool` are idle.
        vk_ok(unsafe { (self.reset_command_pool)(self.handle, pool, flags) })
    }
    pub unsafe fn trim_command_pool(&self, pool: CommandPool, flags: CommandPoolTrimFlags) {
        if let Some(f) = self.trim_command_pool {
            // SAFETY: `pool` is owned by `self.handle`.
            unsafe { f(self.handle, pool, flags) };
        }
    }
    pub unsafe fn allocate_command_buffers_into(&self, info: &CommandBufferAllocateInfo, out: &mut [CommandBuffer]) -> VkResult<()> {
        assert_eq!(out.len(), info.command_buffer_count as usize, "out length must match command_buffer_count");
        if out.is_empty() { return Ok(()); }
        // SAFETY: `out.len()` equals `info.command_buffer_count` and caller upholds Vulkan VUIDs.
        vk_ok(unsafe { (self.allocate_command_buffers)(self.handle, info, out.as_mut_ptr()) })
    }
    pub unsafe fn allocate_command_buffers(&self, info: &CommandBufferAllocateInfo) -> VkResult<Vec<CommandBuffer>> {
        let mut out = vec![CommandBuffer::null(); info.command_buffer_count as usize];
        // SAFETY: `out.len()` equals `info.command_buffer_count` and caller upholds Vulkan VUIDs.
        unsafe { self.allocate_command_buffers_into(info, &mut out) }?;
        Ok(out)
    }
    pub unsafe fn free_command_buffers(&self, pool: CommandPool, bufs: &[CommandBuffer]) {
        // SAFETY: `bufs` are idle and owned by `pool`.
        unsafe { (self.free_command_buffers)(self.handle, pool, bufs.len() as u32, bufs.as_ptr()) };
    }
    pub unsafe fn begin_command_buffer(&self, cmd: CommandBuffer, info: &CommandBufferBeginInfo) -> VkResult<()> {
        // SAFETY: `cmd` is allocated on `self.handle`.
        vk_ok(unsafe { (self.begin_command_buffer)(cmd, info) })
    }
    pub unsafe fn end_command_buffer(&self, cmd: CommandBuffer) -> VkResult<()> {
        // SAFETY: `cmd` is in recording state.
        vk_ok(unsafe { (self.end_command_buffer)(cmd) })
    }

    // vkCmd* recording methods
    pub unsafe fn cmd_begin_render_pass(&self, cmd: CommandBuffer, info: &RenderPassBeginInfo, contents: SubpassContents) {
        // SAFETY: `cmd` is recording and `info` references live pass/framebuffer.
        unsafe { (self.cmd_begin_render_pass)(cmd, info, contents) };
    }
    pub unsafe fn cmd_end_render_pass(&self, cmd: CommandBuffer) {
        // SAFETY: `cmd` has an active render pass.
        unsafe { (self.cmd_end_render_pass)(cmd) };
    }
    pub unsafe fn cmd_bind_pipeline(&self, cmd: CommandBuffer, bp: PipelineBindPoint, pipe: Pipeline) {
        // SAFETY: `cmd` is recording and `pipe` matches `bp`.
        unsafe { (self.cmd_bind_pipeline)(cmd, bp, pipe) };
    }
    pub unsafe fn cmd_bind_descriptor_sets(&self, cmd: CommandBuffer, bp: PipelineBindPoint, layout: PipelineLayout, first: u32, sets: &[DescriptorSet], offsets: &[u32]) {
        // SAFETY: `cmd` is recording and `sets` match `layout`.
        unsafe { (self.cmd_bind_descriptor_sets)(cmd, bp, layout, first, sets.len() as u32, sets.as_ptr(), offsets.len() as u32, offsets.as_ptr()) };
    }
    pub unsafe fn cmd_bind_index_buffer(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize, ty: IndexType) {
        // SAFETY: `cmd` is recording and `buf` is a valid index buffer.
        unsafe { (self.cmd_bind_index_buffer)(cmd, buf, offset, ty) };
    }
    pub unsafe fn cmd_bind_vertex_buffers(&self, cmd: CommandBuffer, first: u32, bufs: &[Buffer], offsets: &[DeviceSize]) {
        debug_assert_eq!(bufs.len(), offsets.len());
        // SAFETY: `cmd` is recording and `bufs`/`offsets` have equal length.
        unsafe { (self.cmd_bind_vertex_buffers)(cmd, first, bufs.len() as u32, bufs.as_ptr(), offsets.as_ptr()) };
    }
    pub unsafe fn cmd_push_constants(&self, cmd: CommandBuffer, layout: PipelineLayout, stages: ShaderStageFlags, offset: u32, data: &[u8]) {
        // SAFETY: `cmd` is recording and `data` range lies within `layout`'s push-constant ranges.
        unsafe { (self.cmd_push_constants)(cmd, layout, stages, offset, data.len() as u32, data.as_ptr().cast()) };
    }
    pub unsafe fn cmd_set_viewport(&self, cmd: CommandBuffer, first: u32, viewports: &[Viewport]) {
        // SAFETY: `cmd` is recording.
        unsafe { (self.cmd_set_viewport)(cmd, first, viewports.len() as u32, viewports.as_ptr()) };
    }
    pub unsafe fn cmd_set_scissor(&self, cmd: CommandBuffer, first: u32, scissors: &[Rect2D]) {
        // SAFETY: `cmd` is recording.
        unsafe { (self.cmd_set_scissor)(cmd, first, scissors.len() as u32, scissors.as_ptr()) };
    }
    pub unsafe fn cmd_set_blend_constants(&self, cmd: CommandBuffer, constants: &[f32; 4]) {
        // SAFETY: `cmd` is recording.
        unsafe { (self.cmd_set_blend_constants)(cmd, constants) };
    }
    pub unsafe fn cmd_set_stencil_reference(&self, cmd: CommandBuffer, face: StencilFaceFlags, reference: u32) {
        // SAFETY: `cmd` is recording.
        unsafe { (self.cmd_set_stencil_reference)(cmd, face, reference) };
    }
    pub unsafe fn cmd_draw(&self, cmd: CommandBuffer, vtx: u32, inst: u32, first_vtx: u32, first_inst: u32) {
        // SAFETY: `cmd` is inside a render pass with a bound graphics pipeline.
        unsafe { (self.cmd_draw)(cmd, vtx, inst, first_vtx, first_inst) };
    }
    pub unsafe fn cmd_draw_indexed(&self, cmd: CommandBuffer, idx: u32, inst: u32, first_idx: u32, vtx_off: i32, first_inst: u32) {
        // SAFETY: `cmd` is inside a render pass with bound pipeline and index buffer.
        unsafe { (self.cmd_draw_indexed)(cmd, idx, inst, first_idx, vtx_off, first_inst) };
    }
    pub unsafe fn cmd_draw_indirect(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize, count: u32, stride: u32) {
        // SAFETY: `cmd` is inside a render pass and `buf` holds indirect draw commands.
        unsafe { (self.cmd_draw_indirect)(cmd, buf, offset, count, stride) };
    }
    pub unsafe fn cmd_draw_indexed_indirect(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize, count: u32, stride: u32) {
        // SAFETY: `cmd` is inside a render pass and `buf` holds indexed indirect commands.
        unsafe { (self.cmd_draw_indexed_indirect)(cmd, buf, offset, count, stride) };
    }
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn cmd_draw_indirect_count(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize, count_buf: Buffer, count_offset: DeviceSize, max_count: u32, stride: u32) {
        if let Some(f) = self.cmd_draw_indirect_count_khr {
            // SAFETY: caller verified `VK_KHR_draw_indirect_count` is enabled and both buffers are valid.
            unsafe { f(cmd, buf, offset, count_buf, count_offset, max_count, stride) };
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn cmd_draw_indexed_indirect_count(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize, count_buf: Buffer, count_offset: DeviceSize, max_count: u32, stride: u32) {
        if let Some(f) = self.cmd_draw_indexed_indirect_count_khr {
            // SAFETY: caller verified `VK_KHR_draw_indirect_count` is enabled and both buffers are valid.
            unsafe { f(cmd, buf, offset, count_buf, count_offset, max_count, stride) };
        }
    }
    pub unsafe fn cmd_dispatch(&self, cmd: CommandBuffer, x: u32, y: u32, z: u32) {
        // SAFETY: `cmd` has a bound compute pipeline.
        unsafe { (self.cmd_dispatch)(cmd, x, y, z) };
    }
    pub unsafe fn cmd_dispatch_indirect(&self, cmd: CommandBuffer, buf: Buffer, offset: DeviceSize) {
        // SAFETY: `cmd` has a bound compute pipeline and `buf` holds indirect dispatch args.
        unsafe { (self.cmd_dispatch_indirect)(cmd, buf, offset) };
    }
    pub unsafe fn cmd_copy_buffer(&self, cmd: CommandBuffer, src: Buffer, dst: Buffer, regions: &[BufferCopy]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_copy_buffer)(cmd, src, dst, regions.len() as u32, regions.as_ptr()) };
    }
    pub unsafe fn cmd_copy_image(&self, cmd: CommandBuffer, src: Image, src_l: ImageLayout, dst: Image, dst_l: ImageLayout, regions: &[ImageCopy]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_copy_image)(cmd, src, src_l, dst, dst_l, regions.len() as u32, regions.as_ptr()) };
    }
    pub unsafe fn cmd_copy_buffer_to_image(&self, cmd: CommandBuffer, src: Buffer, dst: Image, dst_l: ImageLayout, regions: &[BufferImageCopy]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_copy_buffer_to_image)(cmd, src, dst, dst_l, regions.len() as u32, regions.as_ptr()) };
    }
    pub unsafe fn cmd_copy_image_to_buffer(&self, cmd: CommandBuffer, src: Image, src_l: ImageLayout, dst: Buffer, regions: &[BufferImageCopy]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_copy_image_to_buffer)(cmd, src, src_l, dst, regions.len() as u32, regions.as_ptr()) };
    }
    pub unsafe fn cmd_clear_color_image(&self, cmd: CommandBuffer, img: Image, layout: ImageLayout, color: &ClearColorValue, ranges: &[ImageSubresourceRange]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_clear_color_image)(cmd, img, layout, color, ranges.len() as u32, ranges.as_ptr()) };
    }
    pub unsafe fn cmd_clear_depth_stencil_image(&self, cmd: CommandBuffer, img: Image, layout: ImageLayout, val: &ClearDepthStencilValue, ranges: &[ImageSubresourceRange]) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_clear_depth_stencil_image)(cmd, img, layout, val, ranges.len() as u32, ranges.as_ptr()) };
    }
    pub unsafe fn cmd_fill_buffer(&self, cmd: CommandBuffer, dst: Buffer, offset: DeviceSize, size: DeviceSize, data: u32) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_fill_buffer)(cmd, dst, offset, size, data) };
    }
    pub unsafe fn cmd_pipeline_barrier(
        &self,
        cmd: CommandBuffer,
        src: PipelineStageFlags,
        dst: PipelineStageFlags,
        dep: DependencyFlags,
        mem_b: &[MemoryBarrier],
        buf_b: &[BufferMemoryBarrier],
        img_b: &[ImageMemoryBarrier],
    ) {
        // SAFETY: `cmd` is recording and barrier slices hold valid live handles.
        unsafe {
            (self.cmd_pipeline_barrier)(
                cmd, src, dst, dep,
                mem_b.len() as u32, mem_b.as_ptr(),
                buf_b.len() as u32, buf_b.as_ptr(),
                img_b.len() as u32, img_b.as_ptr(),
            );
        }
    }
    pub unsafe fn cmd_begin_query(&self, cmd: CommandBuffer, pool: QueryPool, query: u32, flags: QueryControlFlags) {
        // SAFETY: `cmd` is recording and `query` is in bounds of `pool`.
        unsafe { (self.cmd_begin_query)(cmd, pool, query, flags) };
    }
    pub unsafe fn cmd_end_query(&self, cmd: CommandBuffer, pool: QueryPool, query: u32) {
        // SAFETY: `query` was begun in `cmd`.
        unsafe { (self.cmd_end_query)(cmd, pool, query) };
    }
    pub unsafe fn cmd_reset_query_pool(&self, cmd: CommandBuffer, pool: QueryPool, first: u32, count: u32) {
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { (self.cmd_reset_query_pool)(cmd, pool, first, count) };
    }
    pub unsafe fn cmd_write_timestamp(&self, cmd: CommandBuffer, stage: PipelineStageFlags, pool: QueryPool, query: u32) {
        // SAFETY: `cmd` is recording and `query` is in bounds of `pool`.
        unsafe { (self.cmd_write_timestamp)(cmd, stage, pool, query) };
    }
    pub unsafe fn cmd_copy_query_pool_results(&self, cmd: CommandBuffer, pool: QueryPool, first: u32, count: u32, dst: Buffer, offset: DeviceSize, stride: DeviceSize, flags: QueryResultFlags) {
        // SAFETY: `cmd` is recording outside a render pass and `dst` has sufficient space.
        unsafe { (self.cmd_copy_query_pool_results)(cmd, pool, first, count, dst, offset, stride, flags) };
    }

    // Sync, Queries, Swapchain & External Memory/Semaphore
    vk_create!(create_fence, create_fence, FenceCreateInfo, Fence);
    vk_destroy!(destroy_fence, destroy_fence, Fence);
    pub unsafe fn reset_fences(&self, fences: &[Fence]) -> VkResult<()> {
        // SAFETY: `fences` are not in flight on any queue.
        vk_ok(unsafe { (self.reset_fences)(self.handle, fences.len() as u32, fences.as_ptr()) })
    }
    pub unsafe fn get_fence_status(&self, fence: Fence) -> VkResult<bool> {
        // SAFETY: `fence` is live on `self.handle`.
        match unsafe { (self.get_fence_status)(self.handle, fence) } {
            Result::SUCCESS => Ok(true),
            Result::NOT_READY => Ok(false),
            err => Err(err),
        }
    }
    pub unsafe fn wait_for_fences(&self, fences: &[Fence], wait_all: bool, timeout: u64) -> VkResult<()> {
        // SAFETY: `fences` are live on `self.handle`.
        vk_ok(unsafe { (self.wait_for_fences)(self.handle, fences.len() as u32, fences.as_ptr(), Bool32::from(wait_all), timeout) })
    }
    vk_create!(create_semaphore, create_semaphore, SemaphoreCreateInfo, Semaphore);
    vk_destroy!(destroy_semaphore, destroy_semaphore, Semaphore);
    pub unsafe fn get_semaphore_counter_value(&self, sem: Semaphore) -> VkResult<u64> {
        let Some(f) = self.get_semaphore_counter_value else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut val = 0u64;
        // SAFETY: `sem` is a live timeline semaphore on `self.handle`.
        vk_ok(unsafe { f(self.handle, sem, &mut val) })?;
        Ok(val)
    }
    pub unsafe fn wait_semaphores(&self, info: &SemaphoreWaitInfo, timeout: u64) -> VkResult<()> {
        let Some(f) = self.wait_semaphores else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `info` references live timeline semaphores on `self.handle`.
        vk_ok(unsafe { f(self.handle, info, timeout) })
    }
    vk_create!(create_query_pool, create_query_pool, QueryPoolCreateInfo, QueryPool);
    vk_destroy!(destroy_query_pool, destroy_query_pool, QueryPool);

    pub unsafe fn create_swapchain(&self, info: &SwapchainCreateInfoKHR) -> VkResult<SwapchainKHR> {
        let Some(f) = self.create_swapchain_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut out = SwapchainKHR::null();
        // SAFETY: `info` references a live `VkSurfaceKHR` and valid swapchain parameters.
        vk_ok(unsafe { f(self.handle, info, ptr::null(), &mut out) })?;
        Ok(out)
    }
    pub unsafe fn destroy_swapchain(&self, sc: SwapchainKHR) {
        if let Some(f) = self.destroy_swapchain_khr {
            // SAFETY: all submissions referencing `sc` have completed.
            unsafe { f(self.handle, sc, ptr::null()) };
        }
    }
    pub unsafe fn get_swapchain_images(&self, sc: SwapchainKHR) -> VkResult<Vec<Image>> {
        let Some(f) = self.get_swapchain_images_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `sc` is live on `self.handle`.
        unsafe { enumerate_vec(|c, p| f(self.handle, sc, c, p)) }
    }
    pub unsafe fn acquire_next_image(&self, sc: SwapchainKHR, timeout: u64, sem: Semaphore, fence: Fence) -> VkResult<(u32, bool)> {
        let Some(f) = self.acquire_next_image_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut idx = 0u32;
        // SAFETY: `sc`, `sem`, and `fence` belong to `self.handle`.
        match unsafe { f(self.handle, sc, timeout, sem, fence, &mut idx) } {
            Result::SUCCESS => Ok((idx, false)),
            Result::SUBOPTIMAL_KHR => Ok((idx, true)),
            err => Err(err),
        }
    }
    pub unsafe fn queue_present(&self, queue: Queue, info: &PresentInfoKHR) -> VkResult<bool> {
        let Some(f) = self.queue_present_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `queue` and swapchains/semaphores in `info` belong to `self.handle`.
        match unsafe { f(queue, info) } {
            Result::SUCCESS => Ok(false),
            Result::SUBOPTIMAL_KHR => Ok(true),
            err => Err(err),
        }
    }
    pub unsafe fn get_memory_fd_properties(
        &self,
        handle_type: ExternalMemoryHandleTypeFlags,
        fd: c_int,
        out: &mut MemoryFdPropertiesKHR,
    ) -> VkResult<()> {
        let Some(f) = self.get_memory_fd_properties_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `fd` is a valid open file descriptor of kind `handle_type`.
        vk_ok(unsafe { f(self.handle, handle_type, fd, out) })
    }
    pub unsafe fn import_semaphore_fd(&self, info: &ImportSemaphoreFdInfoKHR) -> VkResult<()> {
        let Some(f) = self.import_semaphore_fd_khr else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `info` references a live semaphore and open fd on `self.handle`.
        vk_ok(unsafe { f(self.handle, info) })
    }
    pub unsafe fn get_android_hardware_buffer_properties(
        &self,
        buffer: *const AHardwareBuffer,
        out: &mut AndroidHardwareBufferPropertiesANDROID,
    ) -> VkResult<()> {
        let Some(f) = self.get_android_hardware_buffer_properties_android else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        // SAFETY: `buffer` is a valid live `AHardwareBuffer*` and `out` has a valid `p_next` chain.
        vk_ok(unsafe { f(self.handle, buffer, out) })
    }
    pub unsafe fn get_refresh_cycle_duration_google(&self, sc: SwapchainKHR) -> VkResult<u64> {
        let Some(f) = self.get_refresh_cycle_duration_google else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        let mut props = RefreshCycleDurationGOOGLE::default();
        // SAFETY: `sc` is live on `self.handle` and `props` is valid writable storage.
        vk_ok(unsafe { f(self.handle, sc, &mut props) })?;
        Ok(props.refresh_duration)
    }
    pub unsafe fn drain_past_presentation_timing_google(
        &self,
        sc: SwapchainKHR,
        buf: &mut [PastPresentationTimingGOOGLE],
    ) -> VkResult<(usize, bool)> {
        let Some(f) = self.get_past_presentation_timing_google else { return Err(Result::ERROR_EXTENSION_NOT_PRESENT); };
        if buf.is_empty() { return Ok((0, false)); }
        let mut count = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: `sc` is live on `self.handle` and `buf` holds `count` writable entries.
        match unsafe { f(self.handle, sc, &mut count, buf.as_mut_ptr()) } {
            Result::SUCCESS => Ok(((count as usize).min(buf.len()), false)),
            Result::INCOMPLETE => Ok(((count as usize).min(buf.len()), true)),
            err => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dummy_dev() -> Device {
        unsafe extern "system" fn nop() {}
        unsafe extern "system" fn gdpa(_: DeviceHandle, _: *const core::ffi::c_char) -> PFN_vkVoidFunction { Some(nop) }
        // SAFETY: `nop` is never invoked; tests exit via empty-slice fast path or mismatch panic.
        unsafe { Device::load(Arc::new(DynLib::open_self()), gdpa, DeviceHandle::from_raw(1), API_VERSION_1_0, DeviceExtensions::default()) }.unwrap()
    }
    #[test]
    fn allocate_into_handles_empty_and_rejects_len_mismatch() {
        let dev = dummy_dev();
        // SAFETY: zero-length slice returns `Ok(())` before calling FFI.
        let ds_empty = unsafe { dev.allocate_descriptor_sets_into(&DescriptorSetAllocateInfo::default(), &mut []) };
        // SAFETY: zero-length slice returns `Ok(())` before calling FFI.
        let cb_empty = unsafe { dev.allocate_command_buffers_into(&CommandBufferAllocateInfo::default(), &mut []) };
        let ds_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: mismatched length panics before calling FFI.
            unsafe { dev.allocate_descriptor_sets_into(&DescriptorSetAllocateInfo { descriptor_set_count: 1, ..Default::default() }, &mut [DescriptorSet::null(); 2]) }
        }));
        let cb_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: mismatched length panics before calling FFI.
            unsafe { dev.allocate_command_buffers_into(&CommandBufferAllocateInfo { command_buffer_count: 2, ..Default::default() }, &mut [CommandBuffer::null(); 1]) }
        }));
        assert!(ds_empty.is_ok() && cb_empty.is_ok() && ds_err.is_err() && cb_err.is_err());
    }
    #[test]
    fn get_pipeline_cache_data_handles_empty_shrink_incomplete_overflow_and_error() {
        use core::sync::atomic::{AtomicUsize, Ordering};
        static RETRIES: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn fake_get(
            _: DeviceHandle,
            cache: PipelineCache,
            size: *mut usize,
            data: *mut c_void,
        ) -> Result {
            if data.is_null() {
                let n = match cache.as_raw() {
                    0 => 0,
                    1 => 5,
                    2 => 8,
                    3 => if RETRIES.load(Ordering::Relaxed) == 0 { 3 } else { 6 },
                    4 => 4,
                    5 => 4,
                    _ => return Result::ERROR_DEVICE_LOST,
                };
                // SAFETY: caller passes a valid writable `size` out-pointer.
                unsafe { *size = n; }
                return Result::SUCCESS;
            }
            // SAFETY: caller passes `size` initialized to `data`'s writable byte capacity.
            let cap = unsafe { *size };
            let src: &[u8] = match cache.as_raw() {
                1 => b"abcde",
                2 => b"xyz",
                3 => {
                    if RETRIES.fetch_add(1, Ordering::Relaxed) == 0 { return Result::INCOMPLETE; }
                    b"123456"
                }
                4 => {
                    // SAFETY: `size` is a valid writable out-pointer; simulate buggy `len > cap`.
                    unsafe { *size = cap + 1; }
                    return Result::SUCCESS;
                }
                5 => return Result::ERROR_OUT_OF_HOST_MEMORY,
                _ => return Result::ERROR_DEVICE_LOST,
            };
            if cap < src.len() { return Result::ERROR_INITIALIZATION_FAILED; }
            // SAFETY: `data` points to `cap >= src.len()` writable bytes disjoint from `src`.
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr(), data.cast::<u8>(), src.len());
                *size = src.len();
            }
            Result::SUCCESS
        }
        RETRIES.store(0, Ordering::Relaxed);
        let mut dev = dummy_dev();
        dev.get_pipeline_cache_data = fake_get;
        // SAFETY: `fake_get` implements the two-call `vkGetPipelineCacheData` contract for modes 0..=6.
        unsafe {
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(0)), Ok(Vec::new()));
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(1)), Ok(b"abcde".to_vec()));
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(2)), Ok(b"xyz".to_vec()));
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(3)), Ok(b"123456".to_vec()));
            assert_eq!(RETRIES.load(Ordering::Relaxed), 2);
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(4)), Err(Result::ERROR_UNKNOWN));
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(5)), Err(Result::ERROR_OUT_OF_HOST_MEMORY));
            assert_eq!(dev.get_pipeline_cache_data(PipelineCache::from_raw(6)), Err(Result::ERROR_DEVICE_LOST));
        }
    }
}
