use super::super::blit_target::{BLIT_FS_ALPHA_SPV, BLIT_FS_OPAQUE_SPV, BLIT_VS_SPV};
use super::super::vulkan::vk_target_format;
use super::{BlitKey, YcbcrBlitCache};
use ash::vk;
use rune_gpu::hal::api::Vulkan;

impl BlitKey {
    fn component_mapping(&self) -> vk::ComponentMapping {
        vk::ComponentMapping {
            r: vk::ComponentSwizzle::from_raw(self.components[0]),
            g: vk::ComponentSwizzle::from_raw(self.components[1]),
            b: vk::ComponentSwizzle::from_raw(self.components[2]),
            a: vk::ComponentSwizzle::from_raw(self.components[3]),
        }
    }
}

pub(super) struct CachedBlitPipeline {
    key: BlitKey,
    pub(super) conversion: Option<vk::SamplerYcbcrConversion>,
    sampler: vk::Sampler,
    pub(super) set_layout: vk::DescriptorSetLayout,
    pub(super) pipeline_layout: vk::PipelineLayout,
    pub(super) pipeline: vk::Pipeline,
}

impl CachedBlitPipeline {
    pub(super) fn destroy(&self, raw: &ash::Device) {
        // SAFETY: called only during `YcbcrBlitCache::drop` after `ReadWorker::stop` has waited
        // for all in-flight blit submissions referencing these objects.
        unsafe {
            raw.destroy_pipeline(self.pipeline, None);
            raw.destroy_pipeline_layout(self.pipeline_layout, None);
            raw.destroy_descriptor_set_layout(self.set_layout, None);
            raw.destroy_sampler(self.sampler, None);
            if let Some(conv) = self.conversion {
                raw.destroy_sampler_ycbcr_conversion(conv, None);
            }
        }
    }
}

impl YcbcrBlitCache {
    fn ensure_shaders(
        &mut self,
    ) -> Result<(vk::ShaderModule, vk::ShaderModule, vk::ShaderModule), String> {
        if let (Some(vs), Some(fa), Some(fo)) = (self.vs, self.fs_alpha, self.fs_opaque) {
            return Ok((vs, fa, fo));
        }
        // SAFETY: borrows raw Vulkan device to create SPIR-V shader modules.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }
            .ok_or_else(|| "AHardwareBuffer blit needs wgpu's Vulkan backend".to_string())?;
        let raw = hal.raw_device();
        let make = |code: &[u32], label: &str| -> Result<vk::ShaderModule, String> {
            let info = vk::ShaderModuleCreateInfo::default().code(code);
            // SAFETY: `code` is validated Vulkan 1.0 SPIR-V with 4-byte alignment.
            unsafe { raw.create_shader_module(&info, None) }
                .map_err(|e| format!("create AHB {label} shader module: {e}"))
        };
        let vs = match self.vs {
            Some(m) => m,
            None => *self.vs.insert(make(BLIT_VS_SPV, "vertex")?),
        };
        let fa = match self.fs_alpha {
            Some(m) => m,
            None => *self.fs_alpha.insert(make(BLIT_FS_ALPHA_SPV, "alpha fragment")?),
        };
        let fo = match self.fs_opaque {
            Some(m) => m,
            None => *self.fs_opaque.insert(make(BLIT_FS_OPAQUE_SPV, "opaque fragment")?),
        };
        Ok((vs, fa, fo))
    }

    pub(super) fn ensure_render_pass(&mut self, format: rune_gpu::TextureFormat) -> Result<vk::RenderPass, String> {
        if let Some((_, rp)) = self.render_passes.iter().find(|(f, _)| *f == format) {
            return Ok(*rp);
        }
        let vk_fmt = vk_target_format(format)?;
        // SAFETY: borrows raw Vulkan device to create one color-only render pass.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }
            .ok_or_else(|| "AHardwareBuffer blit needs wgpu's Vulkan backend".to_string())?;
        let raw = hal.raw_device();

        let attachments = [vk::AttachmentDescription::default()
            .format(vk_fmt)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let color_refs = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpasses = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_refs)];
        let deps = [
            vk::SubpassDependency {
                src_subpass: vk::SUBPASS_EXTERNAL,
                dst_subpass: 0,
                src_stage_mask: vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                dst_stage_mask: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                src_access_mask: vk::AccessFlags::SHADER_READ,
                dst_access_mask: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                dependency_flags: vk::DependencyFlags::BY_REGION,
            },
            vk::SubpassDependency {
                src_subpass: 0,
                dst_subpass: vk::SUBPASS_EXTERNAL,
                src_stage_mask: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                dst_stage_mask: vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COMPUTE_SHADER,
                src_access_mask: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                dst_access_mask: vk::AccessFlags::SHADER_READ,
                dependency_flags: vk::DependencyFlags::BY_REGION,
            },
        ];
        let rp_info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses)
            .dependencies(&deps);
        // SAFETY: valid single-subpass render pass targeting `vk_fmt`.
        let rp = unsafe { raw.create_render_pass(&rp_info, None) }
            .map_err(|e| format!("create AHB blit render pass: {e}"))?;
        self.render_passes.push((format, rp));
        Ok(rp)
    }

    pub(super) fn ensure_pipeline(
        &mut self,
        key: BlitKey,
        render_pass: vk::RenderPass,
    ) -> Result<usize, String> {
        if let Some(i) = self.pipelines.iter().position(|p| p.key == key) {
            return Ok(i);
        }
        let (vs, fs_alpha, fs_opaque) = self.ensure_shaders()?;
        let fs = if key.opaque_alpha { fs_opaque } else { fs_alpha };
        // SAFETY: borrows raw Vulkan device to create YCbCr conversion, sampler, and pipeline.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }
            .ok_or_else(|| "AHardwareBuffer blit needs wgpu's Vulkan backend".to_string())?;
        let raw = hal.raw_device();

        let filter = if key.linear_filter { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let conversion = if key.needs_ycbcr {
            let mut ext_fmt =
                vk::ExternalFormatANDROID::default().external_format(key.external_format);
            let mut conv_info = vk::SamplerYcbcrConversionCreateInfo::default()
                .format(key.vk_format)
                .ycbcr_model(key.ycbcr_model)
                .ycbcr_range(key.ycbcr_range)
                .components(key.component_mapping())
                .x_chroma_offset(key.x_chroma_offset)
                .y_chroma_offset(key.y_chroma_offset)
                .chroma_filter(filter)
                .force_explicit_reconstruction(false);
            if key.external_format != 0 {
                conv_info = conv_info.push_next(&mut ext_fmt);
            }
            // SAFETY: Vulkan 1.1+ `sampler_ycbcr_conversion` feature was verified enabled;
            // `ext_fmt` stays pinned on the stack across `create_sampler_ycbcr_conversion`.
            let conv = unsafe { raw.create_sampler_ycbcr_conversion(&conv_info, None) }
                .map_err(|e| format!("create VkSamplerYcbcrConversion: {e}"))?;
            Some(conv)
        } else {
            None
        };

        let mut ycbcr_info = vk::SamplerYcbcrConversionInfo::default();
        let mut sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .mip_lod_bias(0.0)
            .anisotropy_enable(false)
            .compare_enable(false)
            .min_lod(0.0)
            .max_lod(0.0)
            .unnormalized_coordinates(false);
        if let Some(conv) = conversion {
            ycbcr_info = ycbcr_info.conversion(conv);
            sampler_info = sampler_info.push_next(&mut ycbcr_info);
        }
        // SAFETY: `ycbcr_info` stays pinned on stack and all YCbCr sampler VUIDs hold.
        let sampler = match unsafe { raw.create_sampler(&sampler_info, None) } {
            Ok(s) => s,
            Err(e) => {
                if let Some(conv) = conversion {
                    // SAFETY: destroys freshly created unreferenced conversion on error.
                    unsafe { raw.destroy_sampler_ycbcr_conversion(conv, None) };
                }
                return Err(format!("create AHB immutable sampler: {e}"));
            }
        };

        let immutable = [sampler];
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .immutable_samplers(&immutable)];
        let dsl_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: `immutable` and `bindings` live on stack across `create_descriptor_set_layout`.
        let set_layout = match unsafe { raw.create_descriptor_set_layout(&dsl_info, None) } {
            Ok(l) => l,
            Err(e) => {
                // SAFETY: destroys unreferenced sampler and conversion on error.
                unsafe {
                    raw.destroy_sampler(sampler, None);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv, None);
                    }
                }
                return Err(format!("create AHB descriptor set layout: {e}"));
            }
        };

        let set_layouts = [set_layout];
        let pl_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
        // SAFETY: `set_layouts` lives on stack.
        let pipeline_layout = match unsafe { raw.create_pipeline_layout(&pl_info, None) } {
            Ok(pl) => pl,
            Err(e) => {
                // SAFETY: destroys unreferenced set layout, sampler, and conversion on error.
                unsafe {
                    raw.destroy_descriptor_set_layout(set_layout, None);
                    raw.destroy_sampler(sampler, None);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv, None);
                    }
                }
                return Err(format!("create AHB pipeline layout: {e}"));
            }
        };

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vs)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fs)
                .name(c"main"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport_state =
            vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_attachments = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(false)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let gp_info = [vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterizer)
            .multisample_state(&multisample)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(pipeline_layout)
            .render_pass(render_pass)
            .subpass(0)];
        // SAFETY: all referenced structs, shaders, layout, and render pass are live on `raw`.
        let pipeline = match unsafe {
            raw.create_graphics_pipelines(vk::PipelineCache::null(), &gp_info, None)
        } {
            Ok(pipes) => pipes[0],
            Err((pipes, e)) => {
                // SAFETY: cleans up any partial pipelines and unreferenced layout/sampler/conversion.
                unsafe {
                    for p in pipes {
                        if p != vk::Pipeline::null() {
                            raw.destroy_pipeline(p, None);
                        }
                    }
                    raw.destroy_pipeline_layout(pipeline_layout, None);
                    raw.destroy_descriptor_set_layout(set_layout, None);
                    raw.destroy_sampler(sampler, None);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv, None);
                    }
                }
                return Err(format!("create AHB blit graphics pipeline: {e}"));
            }
        };

        self.pipelines.push(CachedBlitPipeline {
            key,
            conversion,
            sampler,
            set_layout,
            pipeline_layout,
            pipeline,
        });
        Ok(self.pipelines.len() - 1)
    }
}
