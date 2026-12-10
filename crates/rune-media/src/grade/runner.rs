//! GPU pass-chain runner: encodes ordered `Rgba16Float` grading & compositing chains over decoded
//! video frames without CPU readback, with pooled ping-pong intermediates, cached 3D LUT textures,
//! uniform-invariant pipeline caching, and single-turn external-texture execution.

use super::config::{GradeConfig, GradeError};
use super::lut::LutInterpolation;
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, GradeStage, GradingSpace, LutStage, PreviewBlur,
    PrimaryGrade, WipeComposite,
};
use super::pool::{LutTextureCache, TargetPool, TargetPoolStats};
use super::shader::{
    BuiltInPass, PassUniforms, PipelineCache, PipelineCacheStats, UNIFORM_SIZE_BYTES,
    validate_custom_defines,
};
use super::uniforms::{
    blur_uniforms, cdl_uniforms, grain_uniforms, ingest_uniforms, lut_uniforms, primary_uniforms,
    wipe_uniforms,
};
use crate::native_surface::{
    ExternalSurface, ExternalTextureOptions, ImportedSurface, NativeSurface, SurfaceImporter,
};

/// Video or texture frame fed into [`GradeRunner::encode`].
pub enum GradeInput<'a> {
    /// A 2D texture view already in the desired grading color space.
    Texture2d { view: &'a wgpu::TextureView, size: [u32; 2] },
    /// A zero-copy decoded [`ImportedSurface`] (single-plane BGRA/Rgba16Float or biplanar
    /// NV12/P010); decoded directly on the GPU without CPU readback.
    Imported(&'a ImportedSurface),
    /// A [`wgpu::ExternalTexture`]-backed [`ExternalSurface`] sampled in a single frame turn.
    External(&'a ExternalSurface),
    /// A caller-managed `wgpu::ExternalTexture` (for example browser `importExternalTexture`).
    RawExternal { texture: &'a wgpu::ExternalTexture, size: [u32; 2] },
}

impl GradeInput<'_> {
    #[must_use]
    fn is_plain_texture_2d(&self) -> bool {
        matches!(self, Self::Texture2d { .. })
    }
}

/// Final render target destination for [`GradeRunner::encode`].
pub struct GradeOutput<'a> {
    pub view: &'a wgpu::TextureView,
    pub format: wgpu::TextureFormat,
    pub size: [u32; 2],
}

/// Diagnostic summary returned from [`GradeRunner::encode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GradePassReport {
    /// Total GPU render passes encoded into the command encoder.
    pub passes_executed: usize,
    /// `true` when every stage in the [`GradeChain`] was identity and bypassed.
    pub bypassed: bool,
    /// Intermediate texture format configured on the runner.
    pub intermediate_format: wgpu::TextureFormat,
    /// Pool residency and reuse counters after releasing frame leases.
    pub pool_stats: TargetPoolStats,
    /// Pipeline cache compile and hit counters.
    pub pipeline_stats: PipelineCacheStats,
}

enum ScheduledStep {
    IngestPrimary,
    Primary(PrimaryGrade),
    Cdl(AscCdl),
    Lut3d(LutStage),
    Grain(FilmGrain),
    BlurH(PreviewBlur),
    BlurV(PreviewBlur),
    Wipe(WipeComposite),
    Custom(CustomPass),
}

/// Stateful per-device GPU grading and compositing pass-chain runner.
///
/// Owns a bounded [`TargetPool`] of `Rgba16Float` (or `Rgba8Unorm` fallback) ping-pong textures,
/// a uniform-invariant `(shader_hash, variant_hash, format)` pipeline cache, cached 3D LUT GPU
/// textures, and reusable uniform buffers so steady-state 60 fps playback allocates zero per-frame
/// GPU buffers or textures and never recompiles pipelines on uniform updates.
pub struct GradeRunner {
    config: GradeConfig,
    pool: TargetPool,
    pipelines: PipelineCache,
    sampler_linear: wgpu::Sampler,
    sampler_lut: wgpu::Sampler,
    uniform_buffers: Vec<wgpu::Buffer>,
    lut_cache: LutTextureCache,
}

impl GradeRunner {
    /// Creates a grading runner with [`GradeConfig::default`] (`Rgba16Float` intermediates).
    #[must_use]
    pub fn new(device: &wgpu::Device) -> Self {
        Self::with_config(device, GradeConfig::default())
    }

    /// Creates a grading runner auto-probing `Rgba16Float` vs `Rgba8Unorm` support from `adapter`.
    #[must_use]
    pub fn for_adapter(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        Self::with_config(device, GradeConfig::for_adapter(adapter))
    }

    /// Creates a grading runner with explicit [`GradeConfig`].
    #[must_use]
    pub fn with_config(device: &wgpu::Device, config: GradeConfig) -> Self {
        let make_sampler = |label| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                ..Default::default()
            })
        };
        Self {
            pool: TargetPool::new(config.pool_budget_bytes),
            pipelines: PipelineCache::new(device, config.max_cached_pipelines),
            sampler_linear: make_sampler("grade linear sampler"),
            sampler_lut: make_sampler("grade 3d lut sampler"),
            uniform_buffers: Vec::new(),
            lut_cache: LutTextureCache::new(config.max_cached_luts),
            config,
        }
    }

    /// Configured intermediate ping-pong target format (`Rgba16Float` or fallback `Rgba8Unorm`).
    #[must_use]
    pub const fn intermediate_format(&self) -> wgpu::TextureFormat {
        self.config.intermediate_format
    }

    /// Current intermediate target pool statistics.
    #[must_use]
    pub fn pool_stats(&self) -> TargetPoolStats {
        self.pool.stats()
    }

    /// Current pipeline cache compile and hit statistics.
    #[must_use]
    pub fn pipeline_stats(&self) -> PipelineCacheStats {
        self.pipelines.stats()
    }

    /// Number of 3D LUT GPU textures currently resident in cache.
    #[must_use]
    pub fn cached_lut_count(&self) -> usize {
        self.lut_cache.len()
    }

    /// Updates the intermediate target pool byte budget, evicting idle textures above the new cap.
    pub fn set_pool_budget_bytes(&mut self, budget_bytes: u64) {
        self.config.pool_budget_bytes = budget_bytes;
        self.pool.set_budget_bytes(budget_bytes);
    }

    /// Immediately releases all pooled intermediate textures.
    pub fn clear_pool(&mut self) {
        self.pool.clear();
    }

    /// Encodes the ordered grading and compositing chain into `encoder` without CPU readback.
    ///
    /// When `chain.is_identity()` is `true`, intermediate targets are completely bypassed and a
    /// single blit/ingest pass writes straight into `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        primary: GradeInput<'_>,
        secondary: Option<GradeInput<'_>>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<GradePassReport, GradeError> {
        let res = self.encode_inner(device, queue, encoder, primary, secondary, chain, output);
        self.pool.release_all();
        res.map(|(passes_executed, bypassed)| GradePassReport {
            passes_executed,
            bypassed,
            intermediate_format: self.config.intermediate_format,
            pool_stats: self.pool.stats(),
            pipeline_stats: self.pipelines.stats(),
        })
    }

    /// Single-turn external-texture grading helper: imports `primary` (and optional `secondary`)
    /// via `wgpu::ExternalTexture` (falling back cleanly to [`ImportedSurface`] when external
    /// textures are unavailable or unsupported for HDR transfers), encodes the entire pass chain,
    /// and submits on `queue` within one synchronous frame turn so WebGPU external textures never
    /// expire before submission.
    ///
    /// Returns `Ok(None)` when `primary` currently holds no video frame.
    #[allow(clippy::too_many_arguments)]
    pub fn run_external_single_turn(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        importer: &mut SurfaceImporter,
        primary: &NativeSurface,
        secondary: Option<&NativeSurface>,
        options: ExternalTextureOptions,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<Option<(GradePassReport, wgpu::SubmissionIndex)>, GradeError> {
        enum ResolvedInput {
            External(ExternalSurface),
            Imported(ImportedSurface),
        }

        let resolve = |importer: &mut SurfaceImporter,
                       surface: &NativeSurface|
         -> Result<Option<ResolvedInput>, GradeError> {
            match importer.import_external_with(queue, surface, options) {
                Ok(Some(ext)) => Ok(Some(ResolvedInput::External(ext))),
                Ok(None) => Ok(None),
                Err(_) => match importer.import(queue, surface) {
                    Ok(Some(imp)) => Ok(Some(ResolvedInput::Imported(imp))),
                    Ok(None) => Ok(None),
                    Err(err) => Err(GradeError::ExternalTextureFailed(err)),
                },
            }
        };

        let Some(prim_resolved) = resolve(importer, primary)? else {
            return Ok(None);
        };
        let sec_resolved = match secondary {
            Some(sec) => resolve(importer, sec)?,
            None => None,
        };

        let prim_input = match &prim_resolved {
            ResolvedInput::External(e) => GradeInput::External(e),
            ResolvedInput::Imported(i) => GradeInput::Imported(i),
        };
        let sec_input = sec_resolved.as_ref().map(|r| match r {
            ResolvedInput::External(e) => GradeInput::External(e),
            ResolvedInput::Imported(i) => GradeInput::Imported(i),
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("grade single-turn encoder"),
        });
        importer.encode_waits(&mut encoder);
        let report =
            self.encode(device, queue, &mut encoder, prim_input, sec_input, chain, output)?;
        let submission = importer.submit(queue, encoder);
        Ok(Some((report, submission)))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_inner(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        primary: GradeInput<'_>,
        secondary: Option<GradeInput<'_>>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<(usize, bool), GradeError> {
        let [out_w, out_h] = output.size;
        if out_w == 0 || out_h == 0 {
            return Err(GradeError::ZeroDimensions);
        }

        let needs_secondary = chain.uses_secondary();
        if needs_secondary && secondary.is_none() {
            return Err(GradeError::MissingSecondaryInput);
        }

        for stage in chain.active_stages() {
            if let GradeStage::Custom(custom) = stage {
                validate_custom_defines(&custom.defines)?;
            }
        }

        if chain.is_identity() {
            self.encode_input_pass(
                device,
                queue,
                encoder,
                &primary,
                chain.space,
                output.view,
                output.format,
                0,
            )?;
            return Ok((1, true));
        }

        let mut steps = Vec::with_capacity(chain.total_gpu_passes() + 1);
        if !primary.is_plain_texture_2d() {
            steps.push(ScheduledStep::IngestPrimary);
        }
        for stage in chain.active_stages() {
            match stage {
                GradeStage::Primary(p) => steps.push(ScheduledStep::Primary(*p)),
                GradeStage::Cdl(c) => steps.push(ScheduledStep::Cdl(*c)),
                GradeStage::Lut3d(l) => steps.push(ScheduledStep::Lut3d(l.clone())),
                GradeStage::Grain(g) => steps.push(ScheduledStep::Grain(*g)),
                GradeStage::Blur(b) => {
                    steps.push(ScheduledStep::BlurH(*b));
                    steps.push(ScheduledStep::BlurV(*b));
                }
                GradeStage::Wipe(w) => steps.push(ScheduledStep::Wipe(*w)),
                GradeStage::Custom(c) => steps.push(ScheduledStep::Custom(c.clone())),
            }
        }

        let total_steps = steps.len();
        let inter_fmt = self.config.intermediate_format;
        let mut uniform_idx = 0usize;

        let sec_slot: Option<usize> = if needs_secondary {
            match secondary.as_ref() {
                Some(sec) if !sec.is_plain_texture_2d() => {
                    let slot = self.pool.acquire_one(device, out_w, out_h, inter_fmt)?;
                    let dst_view = self.pool.view(slot).ok_or(GradeError::ZeroDimensions)?.clone();
                    self.encode_input_pass(
                        device,
                        queue,
                        encoder,
                        sec,
                        chain.space,
                        &dst_view,
                        inter_fmt,
                        uniform_idx,
                    )?;
                    uniform_idx += 1;
                    Some(slot)
                }
                _ => None,
            }
        } else {
            None
        };

        let ping_pong: [Option<usize>; 2] = if total_steps <= 1 {
            [None, None]
        } else if total_steps == 2 {
            [Some(self.pool.acquire_one(device, out_w, out_h, inter_fmt)?), None]
        } else {
            let [a, b] = self.pool.acquire_pair(device, out_w, out_h, inter_fmt)?;
            [Some(a), Some(b)]
        };

        let slot_views: [Option<wgpu::TextureView>; 2] = [
            ping_pong[0].and_then(|s| self.pool.view(s).cloned()),
            ping_pong[1].and_then(|s| self.pool.view(s).cloned()),
        ];
        let sec_view_owned: Option<wgpu::TextureView> =
            sec_slot.and_then(|s| self.pool.view(s).cloned());
        let secondary_view_ref: Option<&wgpu::TextureView> = if let Some(v) = sec_view_owned.as_ref()
        {
            Some(v)
        } else if let Some(GradeInput::Texture2d { view, .. }) = secondary.as_ref() {
            Some(*view)
        } else {
            None
        };

        let mut read_ping: Option<usize> = None;
        let mut next_write_ping: usize = 0;

        for (step_idx, step) in steps.iter().enumerate() {
            let is_last = step_idx + 1 == total_steps;
            let dst_format = if is_last { output.format } else { inter_fmt };
            let write_ping = next_write_ping;
            let dst_view: &wgpu::TextureView = if is_last {
                output.view
            } else {
                slot_views[write_ping].as_ref().ok_or(GradeError::ZeroDimensions)?
            };

            match step {
                ScheduledStep::IngestPrimary => {
                    self.encode_input_pass(
                        device,
                        queue,
                        encoder,
                        &primary,
                        chain.space,
                        dst_view,
                        dst_format,
                        uniform_idx,
                    )?;
                }
                _ => {
                    let src_view: &wgpu::TextureView = match read_ping {
                        Some(idx) => slot_views[idx].as_ref().ok_or(GradeError::ZeroDimensions)?,
                        None => match &primary {
                            GradeInput::Texture2d { view, .. } => view,
                            _ => return Err(GradeError::ZeroDimensions),
                        },
                    };
                    self.encode_stage_step(
                        device,
                        queue,
                        encoder,
                        step,
                        src_view,
                        secondary_view_ref,
                        dst_view,
                        dst_format,
                        output.size,
                        uniform_idx,
                    )?;
                }
            }

            uniform_idx += 1;
            if !is_last {
                read_ping = Some(write_ping);
                if ping_pong[1].is_some() {
                    next_write_ping = 1 - write_ping;
                }
            }
        }

        Ok((uniform_idx, false))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_input_pass(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        input: &GradeInput<'_>,
        space: GradingSpace,
        dst_view: &wgpu::TextureView,
        dst_format: wgpu::TextureFormat,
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
                let plane0 = imported.texture().create_view(&wgpu::TextureViewDescriptor::default());
                let plane1 = imported
                    .chroma()
                    .map(|c| c.create_view(&wgpu::TextureViewDescriptor::default()));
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
                wgpu::BindingResource::ExternalTexture(texture),
                dst_view,
                dst_format,
                uniform_idx,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_external_resource(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        resource: wgpu::BindingResource<'_>,
        dst_view: &wgpu::TextureView,
        dst_format: wgpu::TextureFormat,
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        let (bgl, pipeline) = self.pipelines.get_external(device, dst_format)?;
        let ubuf = self.write_uniform(device, queue, uniform_idx, &PassUniforms::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grade external bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        });
        record_fullscreen_pass(encoder, "grade external", dst_view, &pipeline, &bind);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_single_pass(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        pass: BuiltInPass,
        label: &str,
        uniforms: &PassUniforms,
        src_view: &wgpu::TextureView,
        dst_view: &wgpu::TextureView,
        dst_format: wgpu::TextureFormat,
        uniform_idx: usize,
    ) -> Result<(), GradeError> {
        let ubuf = self.write_uniform(device, queue, uniform_idx, uniforms);
        let bind = self.make_single_bg(device, &ubuf, src_view);
        let pipe = self.pipelines.get_builtin(device, pass, dst_format)?;
        record_fullscreen_pass(encoder, label, dst_view, &pipe, &bind);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_stage_step(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        step: &ScheduledStep,
        src_view: &wgpu::TextureView,
        secondary_view: Option<&wgpu::TextureView>,
        dst_view: &wgpu::TextureView,
        dst_format: wgpu::TextureFormat,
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
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("grade lut bg"),
                    layout: &self.pipelines.lut_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(src_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::TextureView(&lut_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: wgpu::BindingResource::Sampler(&self.sampler_lut),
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
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot: usize,
        uniforms: &PassUniforms,
    ) -> wgpu::Buffer {
        while self.uniform_buffers.len() <= slot {
            self.uniform_buffers.push(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("grade pass uniform"),
                size: UNIFORM_SIZE_BYTES,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buf = &self.uniform_buffers[slot];
        queue.write_buffer(buf, 0, bytemuck::bytes_of(uniforms));
        buf.clone()
    }

    fn make_single_bg(
        &self,
        device: &wgpu::Device,
        ubuf: &wgpu::Buffer,
        src_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grade single bg"),
            layout: &self.pipelines.single_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        })
    }

    fn make_dual_bg(
        &self,
        device: &wgpu::Device,
        ubuf: &wgpu::Buffer,
        a_view: &wgpu::TextureView,
        b_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grade dual bg"),
            layout: &self.pipelines.dual_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(a_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(b_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        })
    }
}

fn record_fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    dst_view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind_group: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: dst_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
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