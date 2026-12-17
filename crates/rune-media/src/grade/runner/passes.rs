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
            GradeInput::Texture2d { view, size } => self.encode_single_pass(
                device,
                queue,
                encoder,
                BuiltInPass::Blit,
                "grade blit",
                &PassUniforms::default(),
                view,
                dst_view,
                dst_format,
                *size,
                uniform_idx,
            ),
            GradeInput::Imported(imported) => {
                self.write_uniform(
                    device,
                    queue,
                    uniform_idx,
                    &ingest_uniforms(imported, space),
                );
                let pipeline =
                    self.pipelines.get_builtin(device, BuiltInPass::Ingest, dst_format)?;
                let ubuf = &self.uniform_buffers[uniform_idx];
                let bind = self.bind_cache.ingest_bind_group(
                    device,
                    &self.pipelines.dual_bgl,
                    &self.sampler_linear,
                    uniform_idx,
                    ubuf,
                    imported,
                );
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
        self.write_uniform(device, queue, uniform_idx, &PassUniforms::default());
        let ubuf = &self.uniform_buffers[uniform_idx];
        // WebGPU external textures are valid only for the synchronous frame turn; never cache.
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
        size: [u32; 2],
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        self.write_uniform(device, queue, uniform_idx, uniforms);
        let pipe = self.pipelines.get_builtin(device, pass, dst_format)?;
        let ubuf = &self.uniform_buffers[uniform_idx];
        let bind = self.bind_cache.single_bind_group(
            device,
            &self.pipelines.single_bgl,
            &self.sampler_linear,
            uniform_idx,
            ubuf,
            src_view,
            size,
        );
        record_fullscreen_pass(encoder, label, dst_view, &pipe, bind);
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
                size,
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
                size,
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
                size,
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
                size,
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
                size,
                uniform_idx,
            ),
            ScheduledStep::Lut3d(stage) => {
                self.write_uniform(device, queue, uniform_idx, &lut_uniforms(stage));
                let lut_view =
                    self.lut_cache.get_or_upload(device, queue, &stage.lut, self.config.lut_format);
                if self.bind_cache.note_lut_evictions(self.lut_cache.evictions()) {
                    let lut_cache = &self.lut_cache;
                    self.bind_cache.retain_luts(|hash, fmt| lut_cache.contains(hash, fmt));
                }
                let pass = match stage.interpolation {
                    LutInterpolation::Trilinear => BuiltInPass::LutTrilinear,
                    LutInterpolation::Tetrahedral => BuiltInPass::LutTetrahedral,
                };
                let pipe = self.pipelines.get_builtin(device, pass, dst_format)?;
                let ubuf = &self.uniform_buffers[uniform_idx];
                let bind = self.bind_cache.lut_bind_group(
                    device,
                    &self.pipelines.lut_bgl,
                    &self.sampler_linear,
                    &self.sampler_lut,
                    uniform_idx,
                    ubuf,
                    src_view,
                    &lut_view,
                    stage.lut.content_hash(),
                    self.config.lut_format,
                    size,
                );
                record_fullscreen_pass(encoder, "grade lut3d", dst_view, &pipe, bind);
                Ok(())
            }
            ScheduledStep::Wipe(w) => {
                let sec = secondary_view.ok_or(GradeError::MissingSecondaryInput)?;
                self.write_uniform(device, queue, uniform_idx, &wipe_uniforms(w));
                let pipe = self.pipelines.get_builtin(device, BuiltInPass::Wipe, dst_format)?;
                let ubuf = &self.uniform_buffers[uniform_idx];
                let bind = self.bind_cache.dual_bind_group(
                    device,
                    &self.pipelines.dual_bgl,
                    &self.sampler_linear,
                    uniform_idx,
                    ubuf,
                    src_view,
                    sec,
                    size,
                );
                record_fullscreen_pass(encoder, "grade wipe", dst_view, &pipe, bind);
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
                self.write_uniform(device, queue, uniform_idx, &u);
                let pipe = self.pipelines.get_custom(device, custom, dst_format)?;
                let ubuf = &self.uniform_buffers[uniform_idx];
                let bind = self.bind_cache.dual_bind_group(
                    device,
                    &self.pipelines.dual_bgl,
                    &self.sampler_linear,
                    uniform_idx,
                    ubuf,
                    src_view,
                    sec,
                    size,
                );
                record_fullscreen_pass(encoder, "grade custom", dst_view, &pipe, bind);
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
    ) {
        while self.uniform_buffers.len() <= slot {
            self.uniform_buffers.push(device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("grade pass uniform"),
                size: UNIFORM_SIZE_BYTES,
                usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }).into());
        }
        queue.write_buffer(&self.uniform_buffers[slot], 0, bytemuck::bytes_of(&uniforms.to_words()));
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
