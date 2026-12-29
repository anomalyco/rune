//! GPU pass-chain runner: encodes ordered `Rgba16Float` grading & compositing chains over decoded
//! video frames without CPU readback, with pooled ping-pong intermediates, cached 3D LUT textures,
//! uniform-invariant pipeline caching, and single-turn external-texture execution.

mod binds;
mod passes;

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) use passes::{MIN_UNIFORM_SLOTS, align_uniform_stride, plan_uniform_slab_slots};
use passes::{
    PassDst, PassInputs, PassTarget, PreparedPass, TemporalPassInput, UniformSlab,
    record_fullscreen_pass,
};

use super::config::{GradeConfig, GradeError};
use super::params::{GradeChain, GradeStage, sanitize_clamped, sanitize_finite};
use super::pool::{LutTextureCache, TargetPool, TargetPoolStats};
use super::shader::{PipelineCache, PipelineCacheStats, TemporalUniforms, validate_custom_defines};
use crate::native_surface::{
    ExternalSurface, ExternalTextureOptions, ImportedSurface, NativeSurface, SurfaceImporter,
};

const MIN_STEP_SCRATCH_CAP: usize = 4;

/// Video or texture frame fed into [`GradeRunner::encode`].
pub enum GradeInput<'a> {
    /// A 2D texture view already in the desired grading color space.
    Texture2d { view: &'a rune_gpu::TextureView, size: [u32; 2] },
    /// A zero-copy decoded [`ImportedSurface`] (single-plane BGRA/Rgba16Float or biplanar
    /// NV12/P010); decoded directly on the GPU without CPU readback.
    Imported(&'a ImportedSurface),
    /// A [`rune_gpu::ExternalTexture`]-backed [`ExternalSurface`] sampled in a single frame turn.
    External(&'a ExternalSurface),
    /// A caller-managed `rune_gpu::ExternalTexture` (for example browser `importExternalTexture`).
    RawExternal { texture: &'a rune_gpu::ExternalTexture, size: [u32; 2] },
}

impl GradeInput<'_> {
    #[must_use]
    fn is_plain_texture_2d(&self) -> bool {
        matches!(self, Self::Texture2d { .. })
    }

    #[must_use]
    fn display_size(&self) -> [u32; 2] {
        match self {
            Self::Texture2d { size, .. } | Self::RawExternal { size, .. } => *size,
            Self::Imported(imp) => imp.display_size(),
            Self::External(ext) => ext.upright_size(),
        }
    }
}

/// Previous-frame history and timing metadata supplied to [`GradeRunner::encode_temporal`] for
/// [`CustomPass`](super::CustomPass) stages with `history_frames > 0`.
#[derive(Clone, Copy, Debug)]
pub struct GradeTemporalInput<'a> {
    /// Immediately preceding ingested frame (`t - 1`) in the chain's working color space.
    /// When `None`, `grade_sample_prev` falls back to the current stage input.
    pub prev: Option<&'a rune_gpu::TextureView>,
    /// Second-preceding ingested frame (`t - 2`) in the chain's working color space.
    /// When `None`, `grade_sample_prev2` falls back to `prev` (or the current stage input).
    pub prev2: Option<&'a rune_gpu::TextureView>,
    /// Number of valid previous frames available (`0..=2`, clamped to supplied views).
    pub history_count: u32,
    /// Decoded frame counter since playback start or the last history flush.
    pub frame_index: u32,
    /// Presentation timestamp of the current decoded frame, in seconds.
    pub pts: f32,
    /// Presentation timestamp of `prev` in seconds (`pts` when `history_count == 0`).
    pub prev_pts: f32,
    /// Nominal or observed duration of one decoded frame, in seconds (`>= 0.0`).
    pub frame_duration: f32,
    /// Interpolation phase in `[0.0, 1.0]` across `prev -> curr`.
    pub phase: f32,
}

impl Default for GradeTemporalInput<'_> {
    fn default() -> Self {
        Self {
            prev: None,
            prev2: None,
            history_count: 0,
            frame_index: 0,
            pts: 0.0,
            prev_pts: 0.0,
            frame_duration: 0.0,
            phase: 1.0,
        }
    }
}

impl GradeTemporalInput<'_> {
    fn to_uniforms(self) -> TemporalUniforms {
        let avail = u32::from(self.prev.is_some())
            + u32::from(self.prev.is_some() && self.prev2.is_some());
        let count = self.history_count.min(avail);
        let pts = sanitize_finite(self.pts, 0.0);
        let prev_pts = if count == 0 { pts } else { sanitize_finite(self.prev_pts, pts) };
        let frame_duration = sanitize_finite(self.frame_duration, 0.0).max(0.0);
        let phase = sanitize_clamped(self.phase, 0.0, 1.0, 1.0);
        TemporalUniforms {
            timing: [pts, prev_pts, frame_duration, phase],
            temporal_meta: [self.frame_index, count, 0, 0],
        }
    }
}

/// Final render target destination for [`GradeRunner::encode`].
pub struct GradeOutput<'a> {
    pub view: &'a rune_gpu::TextureView,
    pub format: rune_gpu::TextureFormat,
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
    pub intermediate_format: rune_gpu::TextureFormat,
    /// Pool residency and reuse counters after releasing frame leases.
    pub pool_stats: TargetPoolStats,
    /// Pipeline cache compile and hit counters.
    pub pipeline_stats: PipelineCacheStats,
}

#[derive(Clone, Copy)]
pub(super) enum ScheduledStep {
    IngestPrimary,
    Stage(usize),
    BlurH(usize),
    BlurV(usize),
}

/// Stateful per-device GPU grading and compositing pass-chain runner.
///
/// Owns a bounded [`TargetPool`] of `Rgba16Float` (or `Rgba8Unorm` fallback) ping-pong textures,
/// a uniform-invariant `(shader_hash, variant_hash, format)` pipeline cache, cached 3D LUT GPU
/// textures, and a single stride-aligned uniform slab uploaded once per frame so steady-state
/// playback allocates zero per-frame GPU buffers or textures and never recompiles pipelines on
/// uniform updates.
pub struct GradeRunner {
    config: GradeConfig,
    pool: TargetPool,
    pipelines: PipelineCache,
    sampler_linear: rune_gpu::Sampler,
    sampler_lut: rune_gpu::Sampler,
    uniforms: UniformSlab,
    scheduled_steps: Vec<ScheduledStep>,
    prepared_passes: Vec<PreparedPass>,
    lut_cache: LutTextureCache,
    bind_cache: binds::BindCache,
}

impl GradeRunner {
    /// Creates a grading runner with [`GradeConfig::default`] (`Rgba16Float` intermediates).
    #[must_use]
    pub fn new(device: &rune_gpu::Device) -> Self {
        Self::with_config(device, GradeConfig::default())
    }

    /// Creates a grading runner auto-probing `Rgba16Float` vs `Rgba8Unorm` support from `adapter`.
    #[must_use]
    pub fn for_adapter(adapter: &rune_gpu::Adapter, device: &rune_gpu::Device) -> Self {
        Self::with_config(device, GradeConfig::for_adapter(adapter))
    }

    /// Creates a grading runner with explicit [`GradeConfig`].
    #[must_use]
    pub fn with_config(device: &rune_gpu::Device, config: GradeConfig) -> Self {
        let make_sampler = |label| {
            device.create_sampler(&rune_gpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: rune_gpu::AddressMode::ClampToEdge,
                address_mode_v: rune_gpu::AddressMode::ClampToEdge,
                address_mode_w: rune_gpu::AddressMode::ClampToEdge,
                mag_filter: rune_gpu::FilterMode::Linear,
                min_filter: rune_gpu::FilterMode::Linear,
                mipmap_filter: rune_gpu::MipmapFilterMode::Nearest,
                ..Default::default()
            })
        };
        Self {
            pool: TargetPool::new(config.pool_budget_bytes),
            pipelines: PipelineCache::new(device, config.max_cached_pipelines),
            sampler_linear: make_sampler("grade linear sampler"),
            sampler_lut: make_sampler("grade 3d lut sampler"),
            uniforms: UniformSlab::new(device),
            scheduled_steps: Vec::new(),
            prepared_passes: Vec::new(),
            lut_cache: LutTextureCache::new(config.max_cached_luts),
            bind_cache: binds::BindCache::new(),
            config,
        }
    }

    /// Configured intermediate ping-pong target format (`Rgba16Float` or fallback `Rgba8Unorm`).
    #[must_use]
    pub const fn intermediate_format(&self) -> rune_gpu::TextureFormat {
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
        self.bind_cache.sync_pool_evictions(self.pool.stats().evictions);
    }

    /// Immediately releases all pooled intermediate textures, the uniform slab, scratch storage,
    /// and cached pass bind groups.
    pub fn clear_pool(&mut self) {
        self.pool.clear();
        self.uniforms.clear();
        self.scheduled_steps = Vec::new();
        self.prepared_passes = Vec::new();
        self.bind_cache.clear();
        self.bind_cache.sync_pool_evictions(self.pool.stats().evictions);
    }

    #[cfg(test)]
    pub(super) fn bind_cache_stats(&self) -> binds::BindCacheStats {
        self.bind_cache.stats
    }

    #[cfg(test)]
    pub(super) fn bind_cache_counts(&self) -> binds::BindCacheCounts {
        self.bind_cache.counts()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn uniform_slab_snapshot(&self) -> (passes::UniformSlabSnapshot, usize) {
        (self.uniforms.snapshot(), self.scheduled_steps.capacity())
    }

    fn prepare_uniform_slab(
        &mut self,
        device: &rune_gpu::Device,
        pass_count: usize,
    ) -> Result<(), GradeError> {
        if self.uniforms.prepare(device, pass_count)? {
            self.bind_cache.clear_uniform_binds();
        }
        Ok(())
    }

    /// Encodes the ordered grading and compositing chain into `encoder` without CPU readback.
    ///
    /// When `chain.is_identity()` is `true`, intermediate targets are completely bypassed and a
    /// single blit/ingest pass writes straight into `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        primary: GradeInput<'_>,
        secondary: Option<GradeInput<'_>>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<GradePassReport, GradeError> {
        self.encode_with_capture(device, queue, encoder, primary, secondary, None, None, chain, output)
    }

    /// Encodes `chain` like [`Self::encode`], supplying optional previous-frame history and timing
    /// metadata to temporal [`CustomPass`](super::CustomPass) stages (`history_frames > 0`).
    ///
    /// When `chain` has no active temporal stage, `temporal` is ignored with zero extra GPU
    /// allocations or uniform slots.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_temporal(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        primary: GradeInput<'_>,
        secondary: Option<GradeInput<'_>>,
        temporal: Option<GradeTemporalInput<'_>>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<GradePassReport, GradeError> {
        self.encode_with_capture(
            device, queue, encoder, primary, secondary, temporal, None, chain, output,
        )
    }

    /// Encodes `chain` while optionally directing the primary decoded-surface ingest pass straight
    /// into a caller-owned `intermediate_format` texture view (used by `PlayerGrader`'s temporal
    /// history ring to avoid an extra copy/blit pass or a second uniform-slab upload).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_with_capture(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        primary: GradeInput<'_>,
        secondary: Option<GradeInput<'_>>,
        temporal: Option<GradeTemporalInput<'_>>,
        capture_ingest: Option<&rune_gpu::TextureView>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<GradePassReport, GradeError> {
        rune_staging::track_encoder(encoder);
        self.bind_cache.begin_frame(self.pool.stats().evictions);
        let res = self.encode_inner(
            device,
            queue,
            encoder,
            (primary, secondary),
            temporal,
            capture_ingest,
            chain,
            output,
        );
        self.prepared_passes.clear();
        shrink_scratch(&mut self.prepared_passes, res.as_ref().map_or(0, |(n, _)| *n));
        self.pool.release_all();
        self.bind_cache.end_frame(self.pool.stats().evictions);
        res.map(|(passes_executed, bypassed)| GradePassReport {
            passes_executed,
            bypassed,
            intermediate_format: self.config.intermediate_format,
            pool_stats: self.pool.stats(),
            pipeline_stats: self.pipelines.stats(),
        })
    }

    /// Single-turn external-texture grading helper: imports `primary` (and optional `secondary`)
    /// via `rune_gpu::ExternalTexture` (falling back cleanly to [`ImportedSurface`] when external
    /// textures are unavailable or unsupported for HDR transfers), encodes the entire pass chain,
    /// and submits on `queue` within one synchronous frame turn so WebGPU external textures never
    /// expire before submission.
    ///
    /// Returns `Ok(None)` when `primary` currently holds no video frame.
    #[allow(clippy::too_many_arguments)]
    pub fn run_external_single_turn(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        importer: &mut SurfaceImporter,
        primary: &NativeSurface,
        secondary: Option<&NativeSurface>,
        options: ExternalTextureOptions,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<Option<(GradePassReport, rune_gpu::SubmissionIndex)>, GradeError> {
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

        let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        inputs: (GradeInput<'_>, Option<GradeInput<'_>>),
        temporal: Option<GradeTemporalInput<'_>>,
        capture_ingest: Option<&rune_gpu::TextureView>,
        chain: &GradeChain,
        output: GradeOutput<'_>,
    ) -> Result<(usize, bool), GradeError> {
        let (primary, secondary) = inputs;
        let [out_w, out_h] = output.size;
        if out_w == 0 || out_h == 0 {
            return Err(GradeError::ZeroDimensions);
        }

        let primary_is_plain = primary.is_plain_texture_2d();
        let mut needs_secondary = false;
        let mut needs_temporal = false;
        let mut first_invalid: Option<GradeError> = None;
        self.scheduled_steps.clear();
        if !primary_is_plain {
            self.scheduled_steps.push(ScheduledStep::IngestPrimary);
        }
        for (stage_idx, stage) in chain.stages.iter().enumerate() {
            if stage.is_identity() {
                continue;
            }
            match stage {
                GradeStage::Primary(_)
                | GradeStage::Cdl(_)
                | GradeStage::Lut3d(_)
                | GradeStage::Grain(_) => {
                    self.scheduled_steps.push(ScheduledStep::Stage(stage_idx));
                }
                GradeStage::Blur(_) => {
                    self.scheduled_steps.push(ScheduledStep::BlurH(stage_idx));
                    self.scheduled_steps.push(ScheduledStep::BlurV(stage_idx));
                }
                GradeStage::Wipe(_) => {
                    needs_secondary = true;
                    self.scheduled_steps.push(ScheduledStep::Stage(stage_idx));
                }
                GradeStage::Custom(custom) => {
                    needs_secondary |= custom.uses_secondary;
                    needs_temporal |= custom.is_temporal();
                    if first_invalid.is_none()
                        && let Err(err) = validate_custom_defines(&custom.defines)
                    {
                        first_invalid = Some(err);
                    }
                    self.scheduled_steps.push(ScheduledStep::Stage(stage_idx));
                }
            }
        }
        if needs_secondary && secondary.is_none() {
            self.scheduled_steps.clear();
            shrink_scratch(&mut self.scheduled_steps, 0);
            return Err(GradeError::MissingSecondaryInput);
        }
        if let Some(err) = first_invalid {
            self.scheduled_steps.clear();
            shrink_scratch(&mut self.scheduled_steps, 0);
            return Err(err);
        }

        let total_steps = self.scheduled_steps.len();
        shrink_scratch(&mut self.scheduled_steps, total_steps);
        if total_steps <= usize::from(!primary_is_plain) {
            self.prepare_uniform_slab(device, 1)?;
            let pass = self.prepare_input_pass(
                device,
                &primary,
                chain.space,
                PassTarget { dst: PassDst::Output, format: output.format, uniform_idx: 0 },
            )?;
            self.uniforms.flush(queue, 1);
            record_fullscreen_pass(encoder, pass.label, output.view, &pass.pipeline, &pass.bind);
            return Ok((1, true));
        }

        let inter_fmt = self.config.intermediate_format;
        let needs_sec_ingest =
            needs_secondary && secondary.as_ref().is_some_and(|sec| !sec.is_plain_texture_2d());
        let total_passes = total_steps.checked_add(usize::from(needs_sec_ingest)).ok_or(
            GradeError::PoolBudgetExceeded {
                required: u64::MAX,
                budget: self.uniforms.max_buffer_size(),
            },
        )?;

        let temporal_slot = needs_temporal.then_some(total_passes);
        let total_uniform_slots =
            total_passes.checked_add(usize::from(needs_temporal)).ok_or(
                GradeError::PoolBudgetExceeded {
                    required: u64::MAX,
                    budget: self.uniforms.max_buffer_size(),
                },
            )?;
        let use_capture = !primary_is_plain && capture_ingest.is_some();

        let sec_slot: Option<usize> = if needs_sec_ingest {
            Some(self.pool.acquire_one(device, out_w, out_h, inter_fmt)?)
        } else {
            None
        };
        let ping_pong: [Option<usize>; 2] = if use_capture {
            let stage_steps = total_steps - 1;
            if stage_steps <= 1 {
                [None, None]
            } else if stage_steps == 2 {
                [Some(self.pool.acquire_one(device, out_w, out_h, inter_fmt)?), None]
            } else {
                let [a, b] = self.pool.acquire_pair(device, out_w, out_h, inter_fmt)?;
                [Some(a), Some(b)]
            }
        } else if total_steps <= 1 {
            [None, None]
        } else if total_steps == 2 {
            // Keep a single-stage decoded-surface ingest at native resolution when upscaling so
            // spatial/upscaler passes sample un-upscaled source texels and save pool memory.
            let [iw, ih] = if !primary_is_plain {
                let [sw, sh] = primary.display_size();
                if sw > 0 && sh > 0 && sw <= out_w && sh <= out_h { [sw, sh] } else { [out_w, out_h] }
            } else {
                [out_w, out_h]
            };
            [Some(self.pool.acquire_one(device, iw, ih, inter_fmt)?), None]
        } else {
            let [a, b] = self.pool.acquire_pair(device, out_w, out_h, inter_fmt)?;
            [Some(a), Some(b)]
        };

        self.prepare_uniform_slab(device, total_uniform_slots)?;
        let temporal_input = if let Some(slot) = temporal_slot {
            let t = temporal.unwrap_or_default();
            self.uniforms.write_temporal_slot(slot, &t.to_uniforms())?;
            Some(TemporalPassInput { slot, prev: t.prev, prev2: t.prev2 })
        } else {
            None
        };

        let slot_views: [Option<rune_gpu::TextureView>; 2] = [
            ping_pong[0].and_then(|s| self.pool.view(s).cloned()),
            ping_pong[1].and_then(|s| self.pool.view(s).cloned()),
        ];
        let sec_view_owned: Option<rune_gpu::TextureView> = sec_slot
            .map(|slot| self.pool.view(slot).cloned().ok_or(GradeError::ZeroDimensions))
            .transpose()?;

        self.prepared_passes.clear();
        let mut uniform_idx = 0usize;
        if let Some(sec) = secondary.as_ref()
            && sec_view_owned.is_some()
        {
            let pass = self.prepare_input_pass(
                device,
                sec,
                chain.space,
                PassTarget { dst: PassDst::Secondary, format: inter_fmt, uniform_idx },
            )?;
            self.prepared_passes.push(pass);
            uniform_idx += 1;
        }

        let secondary_view_ref: Option<&rune_gpu::TextureView> =
            if let Some(v) = sec_view_owned.as_ref() {
                Some(v)
            } else if let Some(GradeInput::Texture2d { view, .. }) = secondary.as_ref() {
                Some(*view)
            } else {
                None
            };

        #[derive(Clone, Copy)]
        enum ReadSrc {
            Primary,
            Capture,
            PingPong(usize),
        }
        let mut read_src = ReadSrc::Primary;
        let mut next_write_ping: usize = 0;

        for step_idx in 0..total_steps {
            let step = self.scheduled_steps[step_idx];
            let is_last = step_idx + 1 == total_steps;
            let is_captured_ingest = use_capture && matches!(step, ScheduledStep::IngestPrimary);
            let dst_format = if is_last { output.format } else { inter_fmt };
            let write_ping = next_write_ping;
            let dst = if is_last {
                PassDst::Output
            } else if is_captured_ingest {
                PassDst::IngestCapture
            } else {
                if slot_views[write_ping].is_none() {
                    return Err(GradeError::ZeroDimensions);
                }
                PassDst::PingPong(write_ping)
            };
            let target = PassTarget { dst, format: dst_format, uniform_idx };

            let prepared = match step {
                ScheduledStep::IngestPrimary => {
                    Some(self.prepare_input_pass(device, &primary, chain.space, target)?)
                }
                _ => {
                    let src_view: &rune_gpu::TextureView = match read_src {
                        ReadSrc::PingPong(idx) => {
                            slot_views[idx].as_ref().ok_or(GradeError::ZeroDimensions)?
                        }
                        ReadSrc::Capture => capture_ingest.ok_or(GradeError::ZeroDimensions)?,
                        ReadSrc::Primary => match &primary {
                            GradeInput::Texture2d { view, .. } => view,
                            _ => return Err(GradeError::ZeroDimensions),
                        },
                    };
                    self.prepare_stage_step(
                        (device, queue),
                        step,
                        &chain.stages,
                        PassInputs {
                            src_view,
                            secondary_view: secondary_view_ref,
                            temporal: temporal_input,
                            size: output.size,
                        },
                        target,
                    )?
                }
            };

            if let Some(pass) = prepared {
                self.prepared_passes.push(pass);
                uniform_idx += 1;
            }
            if !is_last {
                if is_captured_ingest {
                    read_src = ReadSrc::Capture;
                } else {
                    read_src = ReadSrc::PingPong(write_ping);
                    if ping_pong[1].is_some() {
                        next_write_ping = 1 - write_ping;
                    }
                }
            }
        }

        debug_assert_eq!(uniform_idx, total_passes);
        debug_assert_eq!(self.prepared_passes.len(), uniform_idx);
        // Upload once after all fallible pass preparation succeeds and before recording the first
        // render pass so Metal keeps its direct idle-write / spare-storage-swap path.
        self.uniforms.flush(queue, total_uniform_slots);
        for pass in self.prepared_passes.drain(..) {
            let dst_view = match pass.dst {
                PassDst::Output => output.view,
                PassDst::Secondary => {
                    let Some(v) = sec_view_owned.as_ref() else { continue };
                    v
                }
                PassDst::IngestCapture => {
                    let Some(v) = capture_ingest else { continue };
                    v
                }
                PassDst::PingPong(idx) => {
                    let Some(v) = slot_views.get(idx).and_then(Option::as_ref) else { continue };
                    v
                }
            };
            record_fullscreen_pass(encoder, pass.label, dst_view, &pass.pipeline, &pass.bind);
        }
        Ok((uniform_idx, false))
    }
}

fn shrink_scratch<T>(buf: &mut Vec<T>, used: usize) {
    let floor = used.max(MIN_STEP_SCRATCH_CAP);
    if floor.checked_mul(4).is_some_and(|lim| buf.capacity() >= lim) {
        buf.shrink_to(floor);
    }
}
