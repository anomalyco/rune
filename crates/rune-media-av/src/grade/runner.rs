//! GPU pass-chain runner: encodes ordered `Rgba16Float` grading & compositing chains over decoded
//! video frames without CPU readback, with pooled ping-pong intermediates, cached 3D LUT textures,
//! uniform-invariant pipeline caching, and single-turn external-texture execution.

mod binds;
mod passes;

use super::config::{GradeConfig, GradeError};
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, GradeStage, LutStage, PreviewBlur,
    PrimaryGrade, WipeComposite,
};
use super::pool::{LutTextureCache, TargetPool, TargetPoolStats};
use super::shader::{PipelineCache, PipelineCacheStats, validate_custom_defines};
use crate::native_surface::{
    ExternalSurface, ExternalTextureOptions, ImportedSurface, NativeSurface, SurfaceImporter,
};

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
    sampler_linear: rune_gpu::Sampler,
    sampler_lut: rune_gpu::Sampler,
    uniform_buffers: Vec<rune_staging::OwnedBuffer>,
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
            uniform_buffers: Vec::new(),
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

    /// Immediately releases all pooled intermediate textures and cached pass bind groups.
    pub fn clear_pool(&mut self) {
        self.pool.clear();
        self.bind_cache.clear();
        self.bind_cache.sync_pool_evictions(self.pool.stats().evictions);
    }

    #[cfg(test)]
    fn bind_cache_stats(&self) -> binds::BindCacheStats {
        self.bind_cache.stats
    }

    #[cfg(test)]
    fn bind_cache_counts(&self) -> binds::BindCacheCounts {
        self.bind_cache.counts()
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
        rune_staging::track_encoder(encoder);
        self.bind_cache.begin_frame(self.pool.stats().evictions);
        let res = self.encode_inner(device, queue, encoder, primary, secondary, chain, output);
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

        let slot_views: [Option<rune_gpu::TextureView>; 2] = [
            ping_pong[0].and_then(|s| self.pool.view(s).cloned()),
            ping_pong[1].and_then(|s| self.pool.view(s).cloned()),
        ];
        let sec_view_owned: Option<rune_gpu::TextureView> =
            sec_slot.and_then(|s| self.pool.view(s).cloned());
        let secondary_view_ref: Option<&rune_gpu::TextureView> = if let Some(v) = sec_view_owned.as_ref()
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
            let dst_view: &rune_gpu::TextureView = if is_last {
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
                    let src_view: &rune_gpu::TextureView = match read_ping {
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
}
