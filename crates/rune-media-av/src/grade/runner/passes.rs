//! Encode one scheduled render pass and manage the shared stride-aligned uniform slab.

use super::binds::{BindRef, LutBind, UniformBinding, uniform_entry};
use super::{GradeError, GradeInput, GradeRunner, ScheduledStep};
use crate::grade::lut::LutInterpolation;
use crate::grade::params::{GradeStage, GradingSpace};
use crate::grade::shader::{
    BuiltInPass, PassUniforms, TEMPORAL_UNIFORM_SIZE_BYTES, TemporalUniforms, UNIFORM_SIZE_BYTES,
};
use std::num::NonZeroU64;
use crate::grade::uniforms::{
    blur_uniforms, cdl_uniforms, grain_uniforms, ingest_uniforms, lut_uniforms, primary_uniforms,
    wipe_uniforms,
};

/// Minimum slot capacity allocated for the shared per-runner uniform slab.
pub(crate) const MIN_UNIFORM_SLOTS: usize = 4;

const UNIFORM_SIZE_USIZE: usize = UNIFORM_SIZE_BYTES as usize;

/// Destination attachment selector for a prepared fullscreen pass recorded after uniform upload.
#[derive(Clone, Copy)]
pub(super) enum PassDst {
    Output,
    Secondary,
    IngestCapture,
    PingPong(usize),
}

/// Shared temporal uniform slot and optional previous-frame views for one `encode_temporal` call.
#[derive(Clone, Copy)]
pub(super) struct TemporalPassInput<'a> {
    pub(super) slot: usize,
    pub(super) prev: Option<&'a rune_gpu::TextureView>,
    pub(super) prev2: Option<&'a rune_gpu::TextureView>,
}

/// Fully resolved render pass queued before flushing the uniform slab and opening render passes.
pub(super) struct PreparedPass {
    pub(super) label: &'static str,
    pub(super) dst: PassDst,
    pub(super) pipeline: rune_gpu::RenderPipeline,
    pub(super) bind: rune_gpu::BindGroup,
}

/// Destination attachment selector and uniform slot index for one prepared fullscreen pass.
#[derive(Clone, Copy)]
pub(super) struct PassTarget {
    pub(super) dst: PassDst,
    pub(super) format: rune_gpu::TextureFormat,
    pub(super) uniform_idx: usize,
}

/// Borrowed source views and output dimensions for one grading stage step.
#[derive(Clone, Copy)]
pub(super) struct PassInputs<'a> {
    pub(super) src_view: &'a rune_gpu::TextureView,
    pub(super) secondary_view: Option<&'a rune_gpu::TextureView>,
    pub(super) temporal: Option<TemporalPassInput<'a>>,
    pub(super) size: [u32; 2],
}

struct SinglePassSpec<'a> {
    pass: BuiltInPass,
    label: &'static str,
    uniforms: &'a PassUniforms,
}

/// Test-only snapshot of [`UniformSlab`] residency and CPU staging dimensions.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UniformSlabSnapshot {
    pub(crate) buffer_bytes: Option<u64>,
    pub(crate) slot_capacity: usize,
    pub(crate) stride: u64,
    pub(crate) staging_len: usize,
    pub(crate) staging_capacity: usize,
}

/// Computes the byte stride between consecutive uniform slots aligned to at least 16 bytes
/// (covering `rune_gpu::COPY_BUFFER_ALIGNMENT`) and `min_uniform_align`.
#[must_use]
pub(crate) const fn align_uniform_stride(min_uniform_align: u32) -> u64 {
    let min_align = if min_uniform_align < 16 { 16 } else { min_uniform_align as u64 };
    let align = min_align.next_multiple_of(rune_gpu::COPY_BUFFER_ALIGNMENT);
    UNIFORM_SIZE_BYTES.next_multiple_of(align)
}

/// Plans the uniform slab slot count for `needed` passes with floor [`MIN_UNIFORM_SLOTS`] and `4×`
/// shrink hysteresis.
///
/// Returns `Ok(None)` to reuse the existing slab, `Ok(Some(slots))` to allocate or resize, or
/// `Err(required_bytes)` when `needed` exceeds `max_buffer_size` or `isize::MAX`.
pub(crate) fn plan_uniform_slab_slots(
    current_slots: usize,
    needed: usize,
    stride: u64,
    max_buffer_size: u64,
) -> Result<Option<usize>, u64> {
    if needed == 0 {
        return Ok(None);
    }
    if stride < UNIFORM_SIZE_BYTES {
        return Err(u64::MAX);
    }
    let addressable_max = max_buffer_size.min(isize::MAX as u64);
    let min_bytes = (needed as u64).checked_mul(stride).ok_or(u64::MAX)?;
    if min_bytes > addressable_max {
        return Err(min_bytes);
    }
    let target = match needed.max(MIN_UNIFORM_SLOTS).checked_next_power_of_two() {
        Some(pow2) if (pow2 as u64).checked_mul(stride).is_some_and(|b| b <= addressable_max) => {
            pow2
        }
        _ => {
            let max_slots = usize::try_from(addressable_max / stride).unwrap_or(usize::MAX);
            needed.max(MIN_UNIFORM_SLOTS).min(max_slots)
        }
    };
    let should_resize = current_slots == 0
        || needed > current_slots
        || target.checked_mul(4).is_some_and(|lim| current_slots >= lim);
    Ok((should_resize && target != current_slots).then_some(target))
}

/// Single stride-aligned GPU uniform buffer paired with a reusable zero-padded CPU staging mirror.
pub(super) struct UniformSlab {
    buffer: Option<rune_staging::OwnedBuffer>,
    slot_capacity: usize,
    stride: u64,
    max_buffer_size: u64,
    staging: Vec<u8>,
}

impl UniformSlab {
    pub(super) fn new(device: &rune_gpu::Device) -> Self {
        let limits = device.limits();
        Self {
            buffer: None,
            slot_capacity: 0,
            stride: align_uniform_stride(limits.min_uniform_buffer_offset_alignment),
            max_buffer_size: limits.max_buffer_size,
            staging: Vec::new(),
        }
    }

    pub(super) const fn max_buffer_size(&self) -> u64 {
        self.max_buffer_size
    }

    pub(super) fn clear(&mut self) {
        self.buffer = None;
        self.slot_capacity = 0;
        self.staging = Vec::new();
    }

    /// Ensures the GPU slab and CPU staging buffer hold `pass_count` stride-aligned slots.
    ///
    /// Returns `Ok(true)` when the backing GPU buffer was created, grown, or shrunk so callers can
    /// drop cached bind groups referencing the previous slab.
    pub(super) fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        pass_count: usize,
    ) -> Result<bool, GradeError> {
        let next = plan_uniform_slab_slots(
            self.slot_capacity,
            pass_count,
            self.stride,
            self.max_buffer_size,
        )
        .map_err(|required| GradeError::PoolBudgetExceeded {
            required,
            budget: self.max_buffer_size,
        })?;
        let reallocated = if let Some(new_slots) = next {
            let byte_size = (new_slots as u64) * self.stride;
            self.buffer = Some(
                device
                    .create_buffer(&rune_gpu::BufferDescriptor {
                        label: Some("grade pass uniform slab"),
                        size: byte_size,
                        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                    .into(),
            );
            self.slot_capacity = new_slots;
            true
        } else {
            false
        };
        if pass_count > 0 {
            let stride = self.stride as usize;
            let slab_bytes = self.slot_capacity * stride;
            let used_bytes = pass_count * stride;
            if self.staging.len() < used_bytes {
                // Zero new tail bytes once so inter-slot padding stays deterministic across frames.
                self.staging.resize(used_bytes, 0);
            } else if self.staging.len() > slab_bytes {
                self.staging.truncate(slab_bytes);
            }
            if slab_bytes.checked_mul(4).is_some_and(|lim| self.staging.capacity() >= lim) {
                self.staging.shrink_to(slab_bytes);
            }
        }
        Ok(reallocated)
    }

    fn write_slot(
        &mut self,
        slot: usize,
        uniforms: &PassUniforms,
    ) -> Result<UniformBinding<'_>, GradeError> {
        let buffer = self.buffer.as_deref().ok_or(GradeError::PoolBudgetExceeded {
            required: (slot.saturating_add(1) as u64).saturating_mul(self.stride),
            budget: self.max_buffer_size,
        })?;
        let offset_u64 = (slot as u64) * self.stride;
        let offset = offset_u64 as usize;
        let dst = self.staging.get_mut(offset..offset + UNIFORM_SIZE_USIZE).ok_or(
            GradeError::PoolBudgetExceeded {
                required: offset_u64.saturating_add(UNIFORM_SIZE_BYTES),
                budget: self.max_buffer_size,
            },
        )?;
        dst.copy_from_slice(bytemuck::bytes_of(&uniforms.to_words()));
        Ok(UniformBinding { slot, buffer, offset: offset_u64 })
    }

    pub(super) fn write_temporal_slot(
        &mut self,
        slot: usize,
        uniforms: &TemporalUniforms,
    ) -> Result<(), GradeError> {
        let offset_u64 = (slot as u64) * self.stride;
        let offset = offset_u64 as usize;
        let len = TEMPORAL_UNIFORM_SIZE_BYTES as usize;
        let dst = self.staging.get_mut(offset..offset + len).ok_or(
            GradeError::PoolBudgetExceeded {
                required: offset_u64.saturating_add(TEMPORAL_UNIFORM_SIZE_BYTES),
                budget: self.max_buffer_size,
            },
        )?;
        dst.copy_from_slice(bytemuck::bytes_of(&uniforms.to_words()));
        Ok(())
    }

    fn slot_binding(&self, slot: usize) -> Result<UniformBinding<'_>, GradeError> {
        let buffer = self.buffer.as_deref().ok_or(GradeError::PoolBudgetExceeded {
            required: (slot.saturating_add(1) as u64).saturating_mul(self.stride),
            budget: self.max_buffer_size,
        })?;
        Ok(UniformBinding { slot, buffer, offset: (slot as u64) * self.stride })
    }

    /// Uploads slots `0..pass_count` to the GPU slab in a single `Queue::write_buffer` call.
    ///
    /// Must run before recording the first render pass referencing the slab so Metal can take its
    /// direct idle-write or spare-storage-swap path instead of allocating a per-frame staging
    /// buffer and blit once a recorded pass retains the slab.
    pub(super) fn flush(&self, queue: &rune_gpu::Queue, pass_count: usize) {
        if pass_count == 0 {
            return;
        }
        let Some(buffer) = self.buffer.as_deref() else { return };
        let used_bytes = pass_count * (self.stride as usize);
        let Some(src) = self.staging.get(..used_bytes) else { return };
        queue.write_buffer(buffer, 0, src);
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn snapshot(&self) -> UniformSlabSnapshot {
        UniformSlabSnapshot {
            buffer_bytes: self.buffer.as_deref().map(rune_gpu::Buffer::size),
            slot_capacity: self.slot_capacity,
            stride: self.stride,
            staging_len: self.staging.len(),
            staging_capacity: self.staging.capacity(),
        }
    }
}

impl GradeRunner {
    pub(super) fn prepare_input_pass(
        &mut self,
        device: &rune_gpu::Device,
        input: &GradeInput<'_>,
        space: GradingSpace,
        target: PassTarget,
    ) -> Result<PreparedPass, GradeError> {
        match input {
            GradeInput::Texture2d { view, size } => {
                let uniforms = PassUniforms::default();
                self.prepare_single_pass(
                    device,
                    SinglePassSpec { pass: BuiltInPass::Blit, label: "grade blit", uniforms: &uniforms },
                    view,
                    *size,
                    target,
                )
            }
            GradeInput::Imported(imported) => {
                let uniform =
                    self.uniforms.write_slot(target.uniform_idx, &ingest_uniforms(imported, space))?;
                let pipeline =
                    self.pipelines.get_builtin(device, BuiltInPass::Ingest, target.format)?;
                let bind = match self.bind_cache.ingest_bind_group(
                    device,
                    &self.pipelines.dual_bgl,
                    &self.sampler_linear,
                    uniform,
                    imported,
                ) {
                    BindRef::Cached(bg) => bg.clone(),
                    BindRef::Owned(bg) => bg,
                };
                Ok(PreparedPass { label: "grade ingest", dst: target.dst, pipeline, bind })
            }
            GradeInput::External(ext) => {
                self.prepare_external_resource(device, ext.binding_resource(), target)
            }
            GradeInput::RawExternal { texture, .. } => self.prepare_external_resource(
                device,
                rune_gpu::BindingResource::ExternalTexture(texture),
                target,
            ),
        }
    }

    fn prepare_external_resource(
        &mut self,
        device: &rune_gpu::Device,
        resource: rune_gpu::BindingResource<'_>,
        target: PassTarget,
    ) -> Result<PreparedPass, GradeError> {
        let (bgl, pipeline) = self.pipelines.get_external(device, target.format)?;
        let uniform = self.uniforms.write_slot(target.uniform_idx, &PassUniforms::default())?;
        // WebGPU external textures are valid only for the synchronous frame turn; never cache.
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("grade external bg"),
            layout: &bgl,
            entries: &[
                uniform_entry(0, uniform),
                rune_gpu::BindGroupEntry { binding: 1, resource },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        });
        Ok(PreparedPass { label: "grade external", dst: target.dst, pipeline, bind })
    }

    fn prepare_single_pass(
        &mut self,
        device: &rune_gpu::Device,
        spec: SinglePassSpec<'_>,
        src_view: &rune_gpu::TextureView,
        size: [u32; 2],
        target: PassTarget,
    ) -> Result<PreparedPass, GradeError> {
        let uniform = self.uniforms.write_slot(target.uniform_idx, spec.uniforms)?;
        let pipeline = self.pipelines.get_builtin(device, spec.pass, target.format)?;
        let bind = self
            .bind_cache
            .single_bind_group(
                device,
                &self.pipelines.single_bgl,
                &self.sampler_linear,
                uniform,
                src_view,
                size,
            )
            .clone();
        Ok(PreparedPass { label: spec.label, dst: target.dst, pipeline, bind })
    }

    pub(super) fn prepare_stage_step(
        &mut self,
        gpu: (&rune_gpu::Device, &rune_gpu::Queue),
        step: ScheduledStep,
        stages: &[GradeStage],
        inputs: PassInputs<'_>,
        target: PassTarget,
    ) -> Result<Option<PreparedPass>, GradeError> {
        let (device, queue) = gpu;
        let (src_view, secondary_view, size) = (inputs.src_view, inputs.secondary_view, inputs.size);
        match step {
            ScheduledStep::IngestPrimary => Ok(None),
            ScheduledStep::BlurH(idx) | ScheduledStep::BlurV(idx) => {
                let Some(GradeStage::Blur(b)) = stages.get(idx) else { return Ok(None) };
                let horizontal = matches!(step, ScheduledStep::BlurH(_));
                let uniforms = blur_uniforms(b, size, horizontal);
                let label = if horizontal { "grade blur H" } else { "grade blur V" };
                self.prepare_single_pass(
                    device,
                    SinglePassSpec { pass: BuiltInPass::Blur, label, uniforms: &uniforms },
                    src_view,
                    size,
                    target,
                )
                .map(Some)
            }
            ScheduledStep::Stage(idx) => {
                let Some(stage) = stages.get(idx) else { return Ok(None) };
                match stage {
                    GradeStage::Primary(p) => {
                        let uniforms = primary_uniforms(p);
                        self.prepare_single_pass(
                            device,
                            SinglePassSpec {
                                pass: BuiltInPass::Primary,
                                label: "grade primary",
                                uniforms: &uniforms,
                            },
                            src_view,
                            size,
                            target,
                        )
                        .map(Some)
                    }
                    GradeStage::Cdl(c) => {
                        let uniforms = cdl_uniforms(c);
                        self.prepare_single_pass(
                            device,
                            SinglePassSpec {
                                pass: BuiltInPass::Cdl,
                                label: "grade cdl",
                                uniforms: &uniforms,
                            },
                            src_view,
                            size,
                            target,
                        )
                        .map(Some)
                    }
                    GradeStage::Grain(g) => {
                        let uniforms = grain_uniforms(g, size);
                        self.prepare_single_pass(
                            device,
                            SinglePassSpec {
                                pass: BuiltInPass::Grain,
                                label: "grade grain",
                                uniforms: &uniforms,
                            },
                            src_view,
                            size,
                            target,
                        )
                        .map(Some)
                    }
                    GradeStage::Blur(_) => Ok(None),
                    GradeStage::Lut3d(stage) => {
                        let uniform =
                            self.uniforms.write_slot(target.uniform_idx, &lut_uniforms(stage))?;
                        let lut_view = self.lut_cache.get_or_upload(
                            device,
                            queue,
                            &stage.lut,
                            self.config.lut_format,
                        );
                        if self.bind_cache.note_lut_evictions(self.lut_cache.evictions()) {
                            let lut_cache = &self.lut_cache;
                            self.bind_cache.retain_luts(|hash, fmt| lut_cache.contains(hash, fmt));
                        }
                        let pass = match stage.interpolation {
                            LutInterpolation::Trilinear => BuiltInPass::LutTrilinear,
                            LutInterpolation::Tetrahedral => BuiltInPass::LutTetrahedral,
                        };
                        let pipeline = self.pipelines.get_builtin(device, pass, target.format)?;
                        let bind = self
                            .bind_cache
                            .lut_bind_group(
                                device,
                                &self.pipelines.lut_bgl,
                                uniform,
                                LutBind {
                                    sampler_linear: &self.sampler_linear,
                                    sampler_lut: &self.sampler_lut,
                                    src_view,
                                    lut_view: &lut_view,
                                    lut_hash: stage.lut.content_hash(),
                                    lut_format: self.config.lut_format,
                                    size,
                                },
                            )
                            .clone();
                        Ok(Some(PreparedPass { label: "grade lut3d", dst: target.dst, pipeline, bind }))
                    }
                    GradeStage::Wipe(w) => {
                        let sec = secondary_view.ok_or(GradeError::MissingSecondaryInput)?;
                        let uniform =
                            self.uniforms.write_slot(target.uniform_idx, &wipe_uniforms(w))?;
                        let pipeline =
                            self.pipelines.get_builtin(device, BuiltInPass::Wipe, target.format)?;
                        let bind = self
                            .bind_cache
                            .dual_bind_group(
                                device,
                                &self.pipelines.dual_bgl,
                                &self.sampler_linear,
                                uniform,
                                [src_view, sec],
                                size,
                            )
                            .clone();
                        Ok(Some(PreparedPass { label: "grade wipe", dst: target.dst, pipeline, bind }))
                    }
                    GradeStage::Custom(custom) => {
                        let sec = secondary_view.unwrap_or(src_view);
                        let u = PassUniforms {
                            v0: custom.params[0],
                            v1: custom.params[1],
                            v2: custom.params[2],
                            v3: custom.params[3],
                            u0: [size[0], size[1], target.uniform_idx as u32, 0],
                        };
                        let _ = self.uniforms.write_slot(target.uniform_idx, &u)?;
                        let uniform = self.uniforms.slot_binding(target.uniform_idx)?;
                        // `GradeRunner::encode_inner` validates every active custom stage once up front.
                        if custom.is_temporal() {
                            let t = inputs.temporal.ok_or(GradeError::ZeroDimensions)?;
                            let t_uniform = self.uniforms.slot_binding(t.slot)?;
                            let (bgl, pipeline) = self.pipelines.get_custom_temporal(
                                device,
                                custom,
                                target.format,
                                true,
                            )?;
                            let prev = t.prev.unwrap_or(src_view);
                            let prev2 = if custom.clamped_history_frames() >= 2 {
                                t.prev2.unwrap_or(prev)
                            } else {
                                prev
                            };
                            let view_entry = |binding, view| rune_gpu::BindGroupEntry {
                                binding,
                                resource: rune_gpu::BindingResource::TextureView(view),
                            };
                            let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                                label: Some("grade custom temporal bg"),
                                layout: &bgl,
                                entries: &[
                                    uniform_entry(0, uniform),
                                    view_entry(1, src_view),
                                    view_entry(2, sec),
                                    rune_gpu::BindGroupEntry {
                                        binding: 3,
                                        resource: rune_gpu::BindingResource::Sampler(
                                            &self.sampler_linear,
                                        ),
                                    },
                                    view_entry(4, prev),
                                    view_entry(5, prev2),
                                    rune_gpu::BindGroupEntry {
                                        binding: 6,
                                        resource: rune_gpu::BindingResource::Buffer(
                                            rune_gpu::BufferBinding {
                                                buffer: t_uniform.buffer,
                                                offset: t_uniform.offset,
                                                size: NonZeroU64::new(TEMPORAL_UNIFORM_SIZE_BYTES),
                                            },
                                        ),
                                    },
                                ],
                            });
                            return Ok(Some(PreparedPass {
                                label: "grade custom temporal",
                                dst: target.dst,
                                pipeline,
                                bind,
                            }));
                        }
                        let pipeline =
                            self.pipelines.get_custom(device, custom, target.format, true)?;
                        let bind = self
                            .bind_cache
                            .dual_bind_group(
                                device,
                                &self.pipelines.dual_bgl,
                                &self.sampler_linear,
                                uniform,
                                [src_view, sec],
                                size,
                            )
                            .clone();
                        Ok(Some(PreparedPass { label: "grade custom", dst: target.dst, pipeline, bind }))
                    }
                }
            }
        }
    }
}

pub(super) fn record_fullscreen_pass(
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
