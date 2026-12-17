use super::super::blit_target::{BLIT_FS_ALPHA_SPV, BLIT_FS_OPAQUE_SPV, BLIT_VS_SPV};
use super::super::vulkan::vk_target_format;
use super::{BlitKey, YcbcrBlitCache};
use rune_gpu::vk;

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
    pub(super) fn destroy(&self, raw: &vk::Device) {
        // SAFETY: called only during `YcbcrBlitCache::drop` after `ReadWorker::stop` has waited
        // for all in-flight blit submissions referencing these objects.
        unsafe {
            raw.destroy_pipeline(self.pipeline);
            raw.destroy_pipeline_layout(self.pipeline_layout);
            raw.destroy_descriptor_set_layout(self.set_layout);
            raw.destroy_sampler(self.sampler);
            if let Some(conv) = self.conversion {
                raw.destroy_sampler_ycbcr_conversion(conv);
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
        let raw = self
            .device
            .try_raw_vk_device()
            .ok_or_else(|| "AHardwareBuffer blit needs Rune's Vulkan backend".to_string())?;
        let make = |code: &[u32], label: &str| -> Result<vk::ShaderModule, String> {
            let info = vk::ShaderModuleCreateInfo {
                code_size: std::mem::size_of_val(code),
                p_code: code.as_ptr(),
                ..Default::default()
            };
            // SAFETY: `code` is validated Vulkan 1.0 SPIR-V with 4-byte alignment.
            unsafe { raw.create_shader_module(&info) }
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
        let raw = self
            .device
            .try_raw_vk_device()
            .ok_or_else(|| "AHardwareBuffer blit needs Rune's Vulkan backend".to_string())?;

        let attachments = [vk::AttachmentDescription {
            format: vk_fmt,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::DONT_CARE,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            initial_layout: vk::ImageLayout::UNDEFINED,
            final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ..Default::default()
        }];
        let color_refs = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpasses = [vk::SubpassDescription {
            pipeline_bind_point: vk::PipelineBindPoint::GRAPHICS,
            color_attachment_count: color_refs.len() as u32,
            p_color_attachments: color_refs.as_ptr(),
            ..Default::default()
        }];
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
        let rp_info = vk::RenderPassCreateInfo {
            attachment_count: attachments.len() as u32,
            p_attachments: attachments.as_ptr(),
            subpass_count: subpasses.len() as u32,
            p_subpasses: subpasses.as_ptr(),
            dependency_count: deps.len() as u32,
            p_dependencies: deps.as_ptr(),
            ..Default::default()
        };
        // SAFETY: valid single-subpass render pass targeting `vk_fmt`.
        let rp = unsafe { raw.create_render_pass(&rp_info) }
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
        let raw = self
            .device
            .try_raw_vk_device()
            .ok_or_else(|| "AHardwareBuffer blit needs Rune's Vulkan backend".to_string())?;

        let filter = if key.linear_filter { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let conversion = if key.needs_ycbcr {
            let mut ext_fmt = vk::ExternalFormatANDROID {
                external_format: key.external_format,
                ..Default::default()
            };
            let mut conv_info = vk::SamplerYcbcrConversionCreateInfo {
                format: key.vk_format,
                ycbcr_model: key.ycbcr_model,
                ycbcr_range: key.ycbcr_range,
                components: key.component_mapping(),
                x_chroma_offset: key.x_chroma_offset,
                y_chroma_offset: key.y_chroma_offset,
                chroma_filter: filter,
                force_explicit_reconstruction: vk::FALSE,
                ..Default::default()
            };
            // SAFETY: Vulkan 1.1+ `sampler_ycbcr_conversion` feature was verified enabled;
            // `ext_fmt` stays pinned on the stack across `create_sampler_ycbcr_conversion`.
            let conv = unsafe {
                if key.external_format != 0 {
                    vk::push_next(&mut conv_info, &mut ext_fmt);
                }
                raw.create_sampler_ycbcr_conversion(&conv_info)
            }
            .map_err(|e| format!("create VkSamplerYcbcrConversion: {e}"))?;
            Some(conv)
        } else {
            None
        };

        let mut ycbcr_info = vk::SamplerYcbcrConversionInfo::default();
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
        // SAFETY: `ycbcr_info` stays pinned on stack and all YCbCr sampler VUIDs hold.
        let sampler = match unsafe {
            if let Some(conv) = conversion {
                ycbcr_info.conversion = conv;
                vk::push_next(&mut sampler_info, &mut ycbcr_info);
            }
            raw.create_sampler(&sampler_info)
        } {
            Ok(s) => s,
            Err(e) => {
                if let Some(conv) = conversion {
                    // SAFETY: destroys freshly created unreferenced conversion on error.
                    unsafe { raw.destroy_sampler_ycbcr_conversion(conv) };
                }
                return Err(format!("create AHB immutable sampler: {e}"));
            }
        };

        let immutable = [sampler];
        let bindings = [vk::DescriptorSetLayoutBinding {
            binding: 0,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            p_immutable_samplers: immutable.as_ptr(),
        }];
        let dsl_info = vk::DescriptorSetLayoutCreateInfo {
            binding_count: bindings.len() as u32,
            p_bindings: bindings.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `immutable` and `bindings` live on stack across `create_descriptor_set_layout`.
        let set_layout = match unsafe { raw.create_descriptor_set_layout(&dsl_info) } {
            Ok(l) => l,
            Err(e) => {
                // SAFETY: destroys unreferenced sampler and conversion on error.
                unsafe {
                    raw.destroy_sampler(sampler);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv);
                    }
                }
                return Err(format!("create AHB descriptor set layout: {e}"));
            }
        };

        let set_layouts = [set_layout];
        let pl_info = vk::PipelineLayoutCreateInfo {
            set_layout_count: set_layouts.len() as u32,
            p_set_layouts: set_layouts.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `set_layouts` lives on stack.
        let pipeline_layout = match unsafe { raw.create_pipeline_layout(&pl_info) } {
            Ok(pl) => pl,
            Err(e) => {
                // SAFETY: destroys unreferenced set layout, sampler, and conversion on error.
                unsafe {
                    raw.destroy_descriptor_set_layout(set_layout);
                    raw.destroy_sampler(sampler);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv);
                    }
                }
                return Err(format!("create AHB pipeline layout: {e}"));
            }
        };

        let stages = [
            vk::PipelineShaderStageCreateInfo {
                stage: vk::ShaderStageFlags::VERTEX,
                module: vs,
                p_name: c"main".as_ptr(),
                ..Default::default()
            },
            vk::PipelineShaderStageCreateInfo {
                stage: vk::ShaderStageFlags::FRAGMENT,
                module: fs,
                p_name: c"main".as_ptr(),
                ..Default::default()
            },
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo {
            topology: vk::PrimitiveTopology::TRIANGLE_LIST,
            ..Default::default()
        };
        let viewport_state = vk::PipelineViewportStateCreateInfo {
            viewport_count: 1,
            scissor_count: 1,
            ..Default::default()
        };
        let rasterizer = vk::PipelineRasterizationStateCreateInfo {
            polygon_mode: vk::PolygonMode::FILL,
            cull_mode: vk::CullModeFlags::NONE,
            front_face: vk::FrontFace::COUNTER_CLOCKWISE,
            line_width: 1.0,
            ..Default::default()
        };
        let multisample = vk::PipelineMultisampleStateCreateInfo {
            rasterization_samples: vk::SampleCountFlags::TYPE_1,
            ..Default::default()
        };
        let blend_attachments = [vk::PipelineColorBlendAttachmentState {
            blend_enable: vk::FALSE,
            color_write_mask: vk::ColorComponentFlags::RGBA,
            ..Default::default()
        }];
        let color_blend = vk::PipelineColorBlendStateCreateInfo {
            attachment_count: blend_attachments.len() as u32,
            p_attachments: blend_attachments.as_ptr(),
            ..Default::default()
        };
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state = vk::PipelineDynamicStateCreateInfo {
            dynamic_state_count: dynamic_states.len() as u32,
            p_dynamic_states: dynamic_states.as_ptr(),
            ..Default::default()
        };

        let gp_info = [vk::GraphicsPipelineCreateInfo {
            stage_count: stages.len() as u32,
            p_stages: stages.as_ptr(),
            p_vertex_input_state: &vertex_input,
            p_input_assembly_state: &input_assembly,
            p_viewport_state: &viewport_state,
            p_rasterization_state: &rasterizer,
            p_multisample_state: &multisample,
            p_color_blend_state: &color_blend,
            p_dynamic_state: &dynamic_state,
            layout: pipeline_layout,
            render_pass,
            subpass: 0,
            ..Default::default()
        }];
        // SAFETY: all referenced structs, shaders, layout, and render pass are live on `raw`.
        let pipeline = match unsafe {
            raw.create_graphics_pipelines(vk::PipelineCache::null(), &gp_info)
        } {
            Ok(pipes) => pipes[0],
            Err((pipes, e)) => {
                // SAFETY: cleans up any partial pipelines and unreferenced layout/sampler/conversion.
                unsafe {
                    for p in pipes {
                        if p != vk::Pipeline::null() {
                            raw.destroy_pipeline(p);
                        }
                    }
                    raw.destroy_pipeline_layout(pipeline_layout);
                    raw.destroy_descriptor_set_layout(set_layout);
                    raw.destroy_sampler(sampler);
                    if let Some(conv) = conversion {
                        raw.destroy_sampler_ycbcr_conversion(conv);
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
