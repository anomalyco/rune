//! Raw Vulkan `VkSamplerYcbcrConversion` fullscreen blit pass for Android `AHardwareBuffer`
//! external formats (`VK_FORMAT_UNDEFINED` + `VkExternalFormatANDROID`) and YCbCr MediaCodec
//! buffers.

#![allow(unsafe_code)]

mod pipeline;

use super::abi::{AhbBarrierSpec, ExternalQueueFamily, ReadTarget, TransferPhase};
use super::blit_target::{BlitTarget, create_blit_target};
use super::vulkan::encode_barrier_into;
use ash::vk;
use pipeline::CachedBlitPipeline;
use std::sync::{Arc, Mutex};
use rune_gpu::hal::api::Vulkan;

/// Cache key identifying a unique immutable-sampler + YCbCr conversion + target-format pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlitKey {
    pub(super) target_format: rune_gpu::TextureFormat,
    pub(super) opaque_alpha: bool,
    pub(super) needs_ycbcr: bool,
    pub(super) vk_format: vk::Format,
    pub(super) external_format: u64,
    pub(super) ycbcr_model: vk::SamplerYcbcrModelConversion,
    pub(super) ycbcr_range: vk::SamplerYcbcrRange,
    pub(super) components: [i32; 4],
    pub(super) x_chroma_offset: vk::ChromaLocation,
    pub(super) y_chroma_offset: vk::ChromaLocation,
    pub(super) linear_filter: bool,
}

struct DescriptorPoolGuard {
    device: rune_gpu::Device,
    pool: Mutex<vk::DescriptorPool>,
}

impl Drop for DescriptorPoolGuard {
    fn drop(&mut self) {
        let pool = *crate::lock::lock(&self.pool);
        if pool == vk::DescriptorPool::null() {
            return;
        }
        // SAFETY: `self.device` is alive and all `BlitInFlight` sets referencing this pool have
        // dropped before `Arc<DescriptorPoolGuard>` reaches 0.
        if let Some(hal) = unsafe { self.device.as_hal::<Vulkan>() } {
            // SAFETY: `pool` belongs to `hal.raw_device()` and has no remaining live sets.
            unsafe { hal.raw_device().destroy_descriptor_pool(pool, None) };
        }
    }
}

enum DescOwnership {
    Shared { guard: Arc<DescriptorPoolGuard>, set: vk::DescriptorSet },
    OneShot(vk::DescriptorPool),
}

/// Reusable imported Vulkan source (`VkImage` + `VkDeviceMemory` + `VkImageView`) for a YCbCr or
/// external-format `AHardwareBuffer`, cached across `ImageReader` ring cycles.
///
/// Destroyed automatically when the last `Arc` drops (either on cache eviction/clear when idle, or
/// after an in-flight blit retires on `ReadWorker`). `Importer` drops `reads` and `blit_sources`
/// before `ycbcr`, so any referenced `VkSamplerYcbcrConversion` always outlives `view`.
pub(super) struct CachedBlitSource {
    device: rune_gpu::Device,
    pub(super) image: vk::Image,
    memory: vk::DeviceMemory,
    pub(super) view: vk::ImageView,
    pub(super) key: BlitKey,
}

impl Drop for CachedBlitSource {
    fn drop(&mut self) {
        // SAFETY: borrows raw Vulkan device while `self.device` is kept alive; all GPU blits
        // referencing this source have finished before the last `Arc<CachedBlitSource>` drops.
        if let Some(hal) = unsafe { self.device.as_hal::<Vulkan>() } {
            let raw = hal.raw_device();
            // SAFETY: destroys `VkImageView`, `VkImage`, then frees imported `VkDeviceMemory`
            // (releasing Vulkan's internal `AHardwareBuffer` reference).
            unsafe {
                raw.destroy_image_view(self.view, None);
                raw.destroy_image(self.image, None);
                raw.free_memory(self.memory, None);
            }
        }
    }
}

/// Per-frame temporary Vulkan objects owned by one in-flight YCbCr blit until its GPU submission
/// finishes.
pub(super) struct BlitInFlight {
    src: Arc<CachedBlitSource>,
    desc: DescOwnership,
}

impl BlitInFlight {
    /// Releases the temporary descriptor set and drops this submission's reference to the cached
    /// (or one-shot) AHB source strictly after GPU completion.
    pub(super) fn destroy(self, device: &rune_gpu::Device) {
        // SAFETY: borrows the raw Vulkan device while `device` is kept alive by the caller.
        if let Some(hal) = unsafe { device.as_hal::<Vulkan>() } {
            let raw = hal.raw_device();
            match self.desc {
                DescOwnership::Shared { guard, set } => {
                    let pool = crate::lock::lock(&guard.pool);
                    if *pool != vk::DescriptorPool::null() {
                        // SAFETY: `pool` was created with `FREE_DESCRIPTOR_SET`, serialized by
                        // `guard.pool`, and the submission using `set` has finished.
                        unsafe { raw.free_descriptor_sets(*pool, &[set]) }.ok();
                    }
                }
                DescOwnership::OneShot(pool) => {
                    // SAFETY: one-shot pool owned exclusively by this `BlitInFlight`.
                    unsafe { raw.destroy_descriptor_pool(pool, None) };
                }
            }
        }
        // Drop the source `Arc` after freeing the descriptor set that referenced `src.view`.
        drop(self.src);
    }
}

/// Device-scoped cache of YCbCr conversion samplers, render passes, shader modules, and blit
/// pipelines. Dropped only after `ReadWorker::stop()` joins all in-flight blits.
pub(super) struct YcbcrBlitCache {
    device: rune_gpu::Device,
    vs: Option<vk::ShaderModule>,
    fs_alpha: Option<vk::ShaderModule>,
    fs_opaque: Option<vk::ShaderModule>,
    render_passes: Vec<(rune_gpu::TextureFormat, vk::RenderPass)>,
    pipelines: Vec<CachedBlitPipeline>,
    shared_pool: Option<Arc<DescriptorPoolGuard>>,
}

impl Drop for YcbcrBlitCache {
    fn drop(&mut self) {
        self.shared_pool = None;
        // SAFETY: borrows raw Vulkan device during `Importer::drop`, after `ReadWorker::stop`.
        let Some(hal) = (unsafe { self.device.as_hal::<Vulkan>() }) else {
            return;
        };
        let raw = hal.raw_device();
        for pipe in self.pipelines.drain(..) {
            pipe.destroy(raw);
        }
        for (_, rp) in self.render_passes.drain(..) {
            // SAFETY: all framebuffers and pipelines referencing `rp` have been retired/destroyed.
            unsafe { raw.destroy_render_pass(rp, None) };
        }
        for module in
            [self.vs.take(), self.fs_alpha.take(), self.fs_opaque.take()].into_iter().flatten()
        {
            // SAFETY: pipelines using these shader modules were already destroyed above.
            unsafe { raw.destroy_shader_module(module, None) };
        }
    }
}

impl YcbcrBlitCache {
    pub(super) fn new(device: rune_gpu::Device) -> Self {
        Self {
            device,
            vs: None,
            fs_alpha: None,
            fs_opaque: None,
            render_passes: Vec::new(),
            pipelines: Vec::new(),
            shared_pool: None,
        }
    }

    pub(super) fn create_target(
        &mut self,
        size: [u32; 2],
        format: rune_gpu::TextureFormat,
    ) -> Result<BlitTarget, String> {
        let render_pass = self.ensure_render_pass(format)?;
        create_blit_target(&self.device, render_pass, size, format)
    }

    /// Creates a reusable `CachedBlitSource` (`VkImageView` paired with `src_image`/`src_memory`
    /// and its cached `VkSamplerYcbcrConversion`). Always destroys `src_image` and `src_memory` on
    /// `Err`.
    pub(super) fn create_source(
        &mut self,
        src_image: vk::Image,
        src_memory: vk::DeviceMemory,
        key: BlitKey,
    ) -> Result<Arc<CachedBlitSource>, String> {
        let destroy_src = |device: &rune_gpu::Device| {
            // SAFETY: borrows raw Vulkan device to free unsubmitted source handles on error.
            if let Some(hal) = unsafe { device.as_hal::<Vulkan>() } {
                let raw = hal.raw_device();
                // SAFETY: `src_image` and `src_memory` were never submitted to any queue.
                unsafe {
                    raw.destroy_image(src_image, None);
                    raw.free_memory(src_memory, None);
                }
            }
        };
        let render_pass = match self.ensure_render_pass(key.target_format) {
            Ok(rp) => rp,
            Err(e) => {
                destroy_src(&self.device);
                return Err(e);
            }
        };
        let pipe_idx = match self.ensure_pipeline(key, render_pass) {
            Ok(i) => i,
            Err(e) => {
                destroy_src(&self.device);
                return Err(e);
            }
        };
        let conversion = self.pipelines[pipe_idx].conversion;
        // SAFETY: borrows raw Vulkan device to create view for `src_image`.
        let Some(hal) = (unsafe { self.device.as_hal::<Vulkan>() }) else {
            destroy_src(&self.device);
            return Err("AHardwareBuffer blit needs wgpu's Vulkan backend".into());
        };
        let raw = hal.raw_device();
        // Per `VUID-VkImageViewCreateInfo-pNext-01970`, `VkImageViewCreateInfo::components`
        // must be `IDENTITY` when `VkSamplerYcbcrConversionInfo` / `externalFormat` is active.
        let mut ycbcr_info = vk::SamplerYcbcrConversionInfo::default();
        let mut view_info = vk::ImageViewCreateInfo::default()
            .image(src_image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(key.vk_format)
            .components(vk::ComponentMapping::default())
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        if let Some(conv) = conversion {
            ycbcr_info = ycbcr_info.conversion(conv);
            view_info = view_info.push_next(&mut ycbcr_info);
        }
        // SAFETY: `src_image` is bound; `view_info` and `ycbcr_info` stay pinned on stack.
        let view = match unsafe { raw.create_image_view(&view_info, None) } {
            Ok(v) => v,
            Err(e) => {
                drop(hal);
                destroy_src(&self.device);
                return Err(format!("create AHB source image view: {e}"));
            }
        };
        drop(hal);
        Ok(Arc::new(CachedBlitSource {
            device: self.device.clone(),
            image: src_image,
            memory: src_memory,
            view,
            key,
        }))
    }

    /// Records the acquire barrier, YCbCr/sampled fullscreen blit render pass, and release barrier
    /// onto a fresh `rune_gpu::CommandBuffer`, retaining `source` until GPU completion.
    pub(super) fn record_blit(
        &mut self,
        source: Arc<CachedBlitSource>,
        size: [u32; 2],
        target: &BlitTarget,
        external_queue_family: ExternalQueueFamily,
        queue_family_index: u32,
    ) -> Result<(rune_gpu::CommandBuffer, BlitInFlight), String> {
        let render_pass = self.ensure_render_pass(source.key.target_format)?;
        let pipe_idx = self.ensure_pipeline(source.key, render_pass)?;
        let (set_layout, pipeline_layout, pipeline) = {
            let p = &self.pipelines[pipe_idx];
            (p.set_layout, p.pipeline_layout, p.pipeline)
        };
        let (desc_ownership, desc_set) = self.allocate_descriptor_set(set_layout)?;

        // SAFETY: borrows raw Vulkan device to write `source.view` into the immutable-sampler set.
        if let Some(hal) = unsafe { self.device.as_hal::<Vulkan>() } {
            let img_info = [vk::DescriptorImageInfo::default()
                .image_view(source.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = [vk::WriteDescriptorSet::default()
                .dst_set(desc_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)];
            // SAFETY: `desc_set` was allocated from `set_layout` with immutable sampler binding 0.
            unsafe { hal.raw_device().update_descriptor_sets(&write, &[]) };
        }

        let src_image = source.image;
        let in_flight = BlitInFlight { src: source, desc: desc_ownership };
        let mut encoder = self.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("ahb ycbcr blit"),
        });
        let acquire_spec = AhbBarrierSpec::plan_for(
            TransferPhase::Acquire,
            ReadTarget::ShaderRead,
            external_queue_family,
            queue_family_index,
        );
        let release_spec = AhbBarrierSpec::plan_for(
            TransferPhase::Release,
            ReadTarget::ShaderRead,
            external_queue_family,
            queue_family_index,
        );

        let mut recorded = false;
        // SAFETY: borrows raw Vulkan device solely to record barrier + fullscreen render pass into
        // `encoder`'s command buffer without ending or destroying it.
        if let Some(hal_device) = unsafe { self.device.as_hal::<Vulkan>() } {
            let raw = hal_device.raw_device();
            // SAFETY: `encoder` is fresh; `src_image`, `target.framebuffer`, `render_pass`,
            // `pipeline`, and `desc_set` are live on `raw` and stay alive until GPU completion.
            unsafe {
                encoder.as_hal_mut::<Vulkan, _, _>(|hal_enc| {
                    if let Some(hal_enc) = hal_enc {
                        let cmd = hal_enc.raw_handle();
                        encode_barrier_into(raw, cmd, acquire_spec, &[src_image]);
                        let render_area = vk::Rect2D {
                            offset: vk::Offset2D { x: 0, y: 0 },
                            extent: vk::Extent2D { width: size[0], height: size[1] },
                        };
                        let rp_begin = vk::RenderPassBeginInfo::default()
                            .render_pass(render_pass)
                            .framebuffer(target.framebuffer)
                            .render_area(render_area);
                        raw.cmd_begin_render_pass(cmd, &rp_begin, vk::SubpassContents::INLINE);
                        raw.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
                        let viewport = [vk::Viewport {
                            x: 0.0,
                            y: 0.0,
                            width: size[0] as f32,
                            height: size[1] as f32,
                            min_depth: 0.0,
                            max_depth: 1.0,
                        }];
                        raw.cmd_set_viewport(cmd, 0, &viewport);
                        raw.cmd_set_scissor(cmd, 0, &[render_area]);
                        raw.cmd_bind_descriptor_sets(
                            cmd,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline_layout,
                            0,
                            &[desc_set],
                            &[],
                        );
                        raw.cmd_draw(cmd, 3, 1, 0, 0);
                        raw.cmd_end_render_pass(cmd);
                        encode_barrier_into(raw, cmd, release_spec, &[src_image]);
                        recorded = true;
                    }
                });
            }
        }
        if !recorded {
            in_flight.destroy(&self.device);
            return Err("failed to record AHardwareBuffer YCbCr blit command buffer".into());
        }
        Ok((encoder.finish(), in_flight))
    }

    fn allocate_descriptor_set(
        &mut self,
        layout: vk::DescriptorSetLayout,
    ) -> Result<(DescOwnership, vk::DescriptorSet), String> {
        // SAFETY: borrows raw Vulkan device to allocate one `COMBINED_IMAGE_SAMPLER` descriptor.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }
            .ok_or_else(|| "AHardwareBuffer blit needs wgpu's Vulkan backend".to_string())?;
        let raw = hal.raw_device();

        if self.shared_pool.is_none() {
            let pool_sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                descriptor_count: 64,
            }];
            let pool_info = vk::DescriptorPoolCreateInfo::default()
                .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                .max_sets(64)
                .pool_sizes(&pool_sizes);
            // SAFETY: valid descriptor pool creation on `raw`.
            if let Ok(pool) = unsafe { raw.create_descriptor_pool(&pool_info, None) } {
                self.shared_pool = Some(Arc::new(DescriptorPoolGuard {
                    device: self.device.clone(),
                    pool: Mutex::new(pool),
                }));
            }
        }

        if let Some(guard) = &self.shared_pool {
            let pool = crate::lock::lock(&guard.pool);
            if *pool != vk::DescriptorPool::null() {
                let layouts = [layout];
                let alloc = vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(*pool)
                    .set_layouts(&layouts);
                // SAFETY: `pool` is serialized by `guard.pool` mutex.
                if let Ok(sets) = unsafe { raw.allocate_descriptor_sets(&alloc) }
                    && let Some(&set) = sets.first()
                {
                    drop(pool);
                    return Ok((DescOwnership::Shared { guard: guard.clone(), set }, set));
                }
            }
        }

        let pool_sizes = [vk::DescriptorPoolSize {
            ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
        }];
        let pool_info =
            vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&pool_sizes);
        // SAFETY: creates a fallback one-shot pool for one descriptor set.
        let pool = unsafe { raw.create_descriptor_pool(&pool_info, None) }
            .map_err(|e| format!("create AHB descriptor pool: {e}"))?;
        let layouts = [layout];
        let alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        // SAFETY: `pool` was freshly created for 1 `COMBINED_IMAGE_SAMPLER` set.
        let sets = match unsafe { raw.allocate_descriptor_sets(&alloc) } {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: destroys freshly created empty one-shot pool on error.
                unsafe { raw.destroy_descriptor_pool(pool, None) };
                return Err(format!("allocate AHB descriptor set: {e}"));
            }
        };
        Ok((DescOwnership::OneShot(pool), sets[0]))
    }
}
