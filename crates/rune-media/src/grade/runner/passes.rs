//! Encode one scheduled render pass, including its input bindings and uniforms.

use super::{GradeError, GradeInput, GradeRunner, ScheduledStep};
use crate::grade::lut::LutInterpolation;
use crate::grade::params::GradingSpace;
use crate::grade::shader::{BuiltInPass, PassUniforms, UNIFORM_SIZE_BYTES};
use crate::grade::uniforms::{
    blur_uniforms, cdl_uniforms, grain_uniforms, ingest_uniforms, lut_uniforms, primary_uniforms,
    wipe_uniforms,
};

impl GradeRunner {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_input_pass(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        input: &GradeInput<'_>,
        space: GradingSpace,
        dst_view: &rune_gpu::TextureView,
        dst_format: rune_gpu::TextureFormat,
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        match input {
            GradeInput::Texture2d { view, .. } => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Blit,
                "grade blit",
                &PassUniforms::default(),
                view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            GradeInput::Imported(imported) => {
                let ubuf = self.write_uniform(
                    device,
                    queue,
                    uniform_idx,
                    &ingest_uniforms(imported, space),
                );
                let plane0 = imported.texture().create_view(&rune_gpu::TextureViewDescriptor::default());
                let plane1 = imported
                    .chroma()
                    .map(|c| c.create_view(&rune_gpu::TextureViewDescriptor::default()));
                let plane1_ref = plane1.as_ref().unwrap_or(&plane0);
                let bind = self.make_dual_bg(device, &ubuf, &plane0, plane1_ref);
                let pipeline =
                    self.pipelines.get_builtin(device, BuiltInPass::Ingest, dst_format)?;
                record_fullscreen_pass(encoder, "grade ingest", dst_view, &pipeline, &bind);
                Ok(())
            }
            GradeInput::External(ext) => self.encode_external_resource(
                device,
                queue,
                encoder,
                ext.binding_resource(),
                dst_view,
                dst_format,
                uniform_idx,
            ),
            GradeInput::RawExternal { texture, .. } => self.encode_external_resource(
                device,
                queue,
                encoder,
                rune_gpu::BindingResource::ExternalTexture(texture),
                dst_view,
                dst_format,
                uniform_idx,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_external_resource(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        resource: rune_gpu::BindingResource<'_>,
        dst_view: &rune_gpu::TextureView,
        dst_format: rune_gpu::TextureFormat,
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        let (bgl, pipeline) = self.pipelines.get_external(device, dst_format)?;
        let ubuf = self.write_uniform(device, queue, uniform_idx, &PassUniforms::default());
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("grade external bg"),
            layout: &bgl,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                rune_gpu::BindGroupEntry { binding: 1, resource },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        });
        record_fullscreen_pass(encoder, "grade external", dst_view, &pipeline, &bind);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_single_pass(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        pass: BuiltInPass,
        label: &str,
        uniforms: &PassUniforms,
        src_view: &rune_gpu::TextureView,
        dst_view: &rune_gpu::TextureView,
        dst_format: rune_gpu::TextureFormat,
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        let ubuf = self.write_uniform(device, queue, uniform_idx, uniforms);
        let bind = self.make_single_bg(device, &ubuf, src_view);
        let pipe = self.pipelines.get_builtin(device, pass, dst_format)?;
        record_fullscreen_pass(encoder, label, dst_view, &pipe, &bind);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_stage_step(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        step: &ScheduledStep,
        src_view: &rune_gpu::TextureView,
        secondary_view: Option<&rune_gpu::TextureView>,
        dst_view: &rune_gpu::TextureView,
        dst_format: rune_gpu::TextureFormat,
        size: [u32; 2],
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        match step {
            ScheduledStep::IngestPrimary => Ok(()),
            ScheduledStep::Primary(p) => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Primary,
                "grade primary",
                &primary_uniforms(p),
                src_view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            ScheduledStep::Cdl(c) => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Cdl,
                "grade cdl",
                &cdl_uniforms(c),
                src_view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            ScheduledStep::Grain(g) => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Grain,
                "grade grain",
                &grain_uniforms(g, size),
                src_view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            ScheduledStep::BlurH(b) => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Blur,
                "grade blur H",
                &blur_uniforms(b, size, true),
                src_view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            ScheduledStep::BlurV(b) => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Blur,
                "grade blur V",
                &blur_uniforms(b, size, false),
                src_view,
                dst_view,
                dst_format,
                uniform_idx,
            ),
            ScheduledStep::Lut3d(stage) => {
                let ubuf = self.write_uniform(device, queue, uniform_idx, &lut_uniforms(stage));
                let lut_view =
                    self.lut_cache.get_or_upload(device, queue, &stage.lut, self.config.lut_format);
                let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                    label: Some("grade lut bg"),
                    layout: &self.pipelines.lut_bgl,
                    entries: &[
                        rune_gpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                        rune_gpu::BindGroupEntry {
                            binding: 1,
                            resource: rune_gpu::BindingResource::TextureView(src_view),
                        },
                        rune_gpu::BindGroupEntry {
                            binding: 2,
                            resource: rune_gpu::BindingResource::Sampler(&self.sampler_linear),
                        },
                        rune_gpu::BindGroupEntry {
                            binding: 3,
                            resource: rune_gpu::BindingResource::TextureView(&lut_view),
                        },
                        rune_gpu::BindGroupEntry {
                            binding: 4,
                            resource: rune_gpu::BindingResource::Sampler(&self.sampler_lut),
                        },
                    ],
                });
                let pass = match stage.interpolation {
                    LutInterpolation::Trilinear => BuiltInPass::LutTrilinear,
                    LutInterpolation::Tetrahedral => BuiltInPass::LutTetrahedral,
                };
                let pipe = self.pipelines.get_builtin(device, pass, dst_format)?;
                record_fullscreen_pass(encoder, "grade lut3d", dst_view, &pipe, &bind);
                Ok(())
            }
            ScheduledStep::Wipe(w) => {
                let sec = secondary_view.ok_or(GradeError::MissingSecondaryInput)?;
                let ubuf = self.write_uniform(device, queue, uniform_idx, &wipe_uniforms(w));
                let bind = self.make_dual_bg(device, &ubuf, src_view, sec);
                let pipe = self.pipelines.get_builtin(device, BuiltInPass::Wipe, dst_format)?;
                record_fullscreen_pass(encoder, "grade wipe", dst_view, &pipe, &bind);
                Ok(())
            }
            ScheduledStep::Custom(custom) => {
                let sec = secondary_view.unwrap_or(src_view);
                let u = PassUniforms {
                    v0: custom.params[0],
                    v1: custom.params[1],
                    v2: custom.params[2],
                    v3: custom.params[3],
                    u0: [size[0], size[1], uniform_idx as u32, 0],
                };
                let ubuf = self.write_uniform(device, queue, uniform_idx, &u);
                let bind = self.make_dual_bg(device, &ubuf, src_view, sec);
                let pipe = self.pipelines.get_custom(device, custom, dst_format)?;
                record_fullscreen_pass(encoder, "grade custom", dst_view, &pipe, &bind);
                Ok(())
            }
        }
    }

    fn write_uniform(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        slot: usize,
        uniforms: &PassUniforms,
    ) -> rune_gpu::Buffer {
        while self.uniform_buffers.len() <= slot {
            self.uniform_buffers.push(device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("grade pass uniform"),
                size: UNIFORM_SIZE_BYTES,
                usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }).into());
        }
        let buf = &self.uniform_buffers[slot];
        queue.write_buffer(buf, 0, bytemuck::bytes_of(&uniforms.to_words()));
        buf.clone_handle()
    }

    fn make_single_bg(
        &self,
        device: &rune_gpu::Device,
        ubuf: &rune_gpu::Buffer,
        src_view: &rune_gpu::TextureView,
    ) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("grade single bg"),
            layout: &self.pipelines.single_bgl,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: rune_gpu::BindingResource::TextureView(src_view),
                },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        })
    }

    fn make_dual_bg(
        &self,
        device: &rune_gpu::Device,
        ubuf: &rune_gpu::Buffer,
        a_view: &rune_gpu::TextureView,
        b_view: &rune_gpu::TextureView,
    ) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("grade dual bg"),
            layout: &self.pipelines.dual_bgl,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: rune_gpu::BindingResource::TextureView(a_view),
                },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::TextureView(b_view),
                },
                rune_gpu::BindGroupEntry {
                    binding: 3,
                    resource: rune_gpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        })
    }
}

fn record_fullscreen_pass(
    encoder: &mut rune_gpu::CommandEncoder,
    label: &str,
    dst_view: &rune_gpu::TextureView,
    pipeline: &rune_gpu::RenderPipeline,
    bind_group: &rune_gpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: dst_view,
            depth_slice: None,
            resolve_target: None,
            ops: rune_gpu::Operations {
                load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                store: rune_gpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
}
