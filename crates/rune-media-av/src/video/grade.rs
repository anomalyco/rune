//! Opt-in per-[`Player`] GPU post-processing chain backed by [`GradeRunner`].
//!
//! When no [`Player`] has an active (non-identity) [`GradeChain`], [`any_grade_active`] is a single
//! atomic load returning `false` so surface rendering takes its untouched fast path with zero
//! allocations, zero locks, and zero extra GPU passes.

use super::control::Shared;
use super::player::{Kind, Player};
use crate::grade::shader::validate_custom_defines;
use crate::grade::{
    DEFAULT_TARGET_POOL_BUDGET, GradeChain, GradeError, GradeInput, GradeOutput, GradeRunner,
    GradeStage, GradingSpace, target_byte_size,
};
use crate::lock::lock;
use crate::native_surface::{
    ColorGamut, ColorInfo, Format, ImportedSurface, Matrix, NativeSurface, SurfaceFrameOverride,
    Transfer,
};
use rune_core::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Minimum allowed multiplier for [`Player::set_grade_output_scale`].
pub const MIN_GRADE_OUTPUT_SCALE: f32 = 0.25;

/// Maximum allowed multiplier for [`Player::set_grade_output_scale`].
pub const MAX_GRADE_OUTPUT_SCALE: f32 = 4.0;

/// Maximum number of concurrently cached graded output surfaces per renderer.
const MAX_GRADED_SURFACES: usize = 16;

/// Maximum total logical texel bytes across cached graded output surfaces per renderer (256 MiB,
/// enough for four 4K `Rgba16Float` outputs or sixteen 1080p outputs).
const MAX_GRADED_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

/// Process-wide count of live [`Player`] instances holding a non-identity [`GradeChain`].
static ACTIVE_GRADED_PLAYERS: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` when at least one live [`Player`] currently has a non-identity [`GradeChain`].
#[doc(hidden)]
#[inline]
pub fn any_grade_active() -> bool {
    ACTIVE_GRADED_PLAYERS.load(Ordering::Acquire) > 0
}

#[inline]
pub(super) fn sanitize_output_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(MIN_GRADE_OUTPUT_SCALE, MAX_GRADE_OUTPUT_SCALE)
    } else {
        1.0
    }
}

#[inline]
pub(super) fn scaled_output_size(src: [u32; 2], scale: f32, max_dim: u32) -> [u32; 2] {
    let cap = f64::from(max_dim.max(1));
    let s = f64::from(sanitize_output_scale(scale));
    let w = (f64::from(src[0]) * s).round().clamp(1.0, cap) as u32;
    let h = (f64::from(src[1]) * s).round().clamp(1.0, cap) as u32;
    [w, h]
}

struct GradeSlotInner {
    chain: Option<Arc<GradeChain>>,
    output_scale: f32,
    revision: u64,
}

impl Default for GradeSlotInner {
    fn default() -> Self {
        Self { chain: None, output_scale: 1.0, revision: 0 }
    }
}

#[derive(Clone)]
pub(super) struct ActiveGrade {
    pub(super) chain: Arc<GradeChain>,
    pub(super) output_scale: f32,
    pub(super) revision: u64,
}

/// Per-player storage for an optional [`GradeChain`] with a lock-free active flag.
#[derive(Default)]
pub(super) struct GradeSlot {
    active: AtomicBool,
    inner: Mutex<GradeSlotInner>,
}

impl GradeSlot {
    #[inline]
    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn set_chain(&self, chain: Option<GradeChain>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.chain.as_deref() == chain.as_ref() {
            return false;
        }
        let next_active = chain.as_ref().is_some_and(|c| !c.is_identity());
        inner.chain = chain.map(Arc::new);
        inner.revision = inner.revision.wrapping_add(1);
        let prev_active = self.active.swap(next_active, Ordering::AcqRel);
        match (prev_active, next_active) {
            (false, true) => {
                ACTIVE_GRADED_PLAYERS.fetch_add(1, Ordering::AcqRel);
            }
            (true, false) => {
                ACTIVE_GRADED_PLAYERS.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
        true
    }

    fn chain(&self) -> Option<GradeChain> {
        lock(&self.inner).chain.as_deref().cloned()
    }

    fn set_output_scale(&self, scale: f32) -> bool {
        let clean = sanitize_output_scale(scale);
        let mut inner = lock(&self.inner);
        if inner.output_scale.to_bits() == clean.to_bits() {
            return false;
        }
        inner.output_scale = clean;
        inner.revision = inner.revision.wrapping_add(1);
        self.active.load(Ordering::Acquire)
    }

    fn output_scale(&self) -> f32 {
        lock(&self.inner).output_scale
    }

    pub(super) fn active_snapshot(&self) -> Option<ActiveGrade> {
        if !self.is_active() {
            return None;
        }
        let inner = lock(&self.inner);
        let chain = inner.chain.as_ref().filter(|c| !c.is_identity())?.clone();
        Some(ActiveGrade {
            chain,
            output_scale: inner.output_scale,
            revision: inner.revision,
        })
    }
}

impl Drop for GradeSlot {
    fn drop(&mut self) {
        if *self.active.get_mut() {
            ACTIVE_GRADED_PLAYERS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Shared {
    /// Returns `true` when this player currently has a non-identity [`GradeChain`] attached.
    #[doc(hidden)]
    #[inline]
    pub fn has_active_grade(&self) -> bool {
        self.grade.is_active()
    }
}

impl Player {
    /// Attaches (or clears with `None`) an opt-in GPU post-processing [`GradeChain`] executed on
    /// each decoded video frame before `El::video` presents it, without CPU readback.
    ///
    /// - **Zero-cost bypass:** When `None` (the default) or when [`GradeChain::is_identity`] is
    ///   `true`, no grading runner is created and no extra GPU passes run.
    /// - **Runtime updates & caching:** Calling `set_grade_chain` updates uniforms, LUTs, or
    ///   toggles passes on/off without recreating the `Player` (including while paused). Pipelines
    ///   are cached per device by `(shader_hash, variant_hash, format)`, so changing
    ///   [`CustomPass::params`](crate::CustomPass::params) or built-in stage parameters never
    ///   recompiles shaders. Passing an equal chain is a no-op.
    /// - **Output dimensions:** The chain renders into a pooled `Rgba16Float` target sized to the
    ///   decoded frame's upright display size multiplied by
    ///   [`grade_output_scale`](Self::grade_output_scale) (clamped to the device's
    ///   `max_texture_dimension_2d`). [`natural_size`](Self::natural_size) continues reporting the
    ///   source stream's dimensions. For a single active stage (such as a custom WGSL upscaler),
    ///   the ingest pass stays at native decoded resolution when smaller than the output target so
    ///   `grade_sample` / `grade_source_size()` read un-upscaled texels.
    /// - **Color metadata:** [`GradingSpace::Linear`] outputs extended linear sRGB
    ///   (`Transfer::Linear`, `ColorGamut::Srgb`) without re-running `video.wgsl`'s PQ/HLG tone
    ///   mapper, so HDR chains control their own tone mapping. [`GradingSpace::SourceEncoded`]
    ///   preserves the source frame's transfer, gamut, and HDR peak metadata for presentation.
    /// - **Single-input & temporal scope:** `Player` supplies one frame at a time with no
    ///   secondary comparison input. Chains with [`GradeChain::uses_secondary`] (such as
    ///   [`WipeComposite`](crate::WipeComposite)), invalid custom defines, or targets exceeding
    ///   the pool budget emit a degraded surface diagnostic once per revision and fall back to the
    ///   ungraded frame. Temporal filters (such as multi-frame interpolation) require a future
    ///   multi-frame input API.
    /// - **Windows layering:** While a non-identity chain is active, the clip stays on UI GPU
    ///   drawing instead of promoting to a DirectComposition video layer; clearing the chain lets
    ///   it layer again.
    ///
    /// No-op for audio players ([`Player::audio`]).
    pub fn set_grade_chain(&self, chain: Option<GradeChain>) {
        if self.shared.kind != Kind::Video {
            return;
        }
        if self.shared.grade.set_chain(chain) {
            self.surface.bump_revision();
            self.shared.wake_windows();
        }
    }

    /// Returns a clone of the [`GradeChain`] last passed to
    /// [`set_grade_chain`](Self::set_grade_chain), or `None` when unset (always `None` for audio
    /// players).
    #[must_use]
    pub fn grade_chain(&self) -> Option<GradeChain> {
        if self.shared.kind != Kind::Video {
            return None;
        }
        self.shared.grade.chain()
    }

    /// Sets the output resolution multiplier applied when a non-identity [`GradeChain`] runs on
    /// this video player (defaults to `1.0`, for example `2.0` for a 2x custom WGSL upscaler).
    ///
    /// Finite positive values are clamped to `[0.25, 4.0]`; non-finite or non-positive values
    /// reset to `1.0`. Has no effect while no active (non-identity) chain is attached. No-op for
    /// audio players.
    pub fn set_grade_output_scale(&self, scale: f32) {
        if self.shared.kind != Kind::Video {
            return;
        }
        if self.shared.grade.set_output_scale(scale) {
            self.surface.bump_revision();
            self.shared.wake_windows();
        }
    }

    /// Returns the configured grading output resolution multiplier (defaults to `1.0`).
    #[must_use]
    pub fn grade_output_scale(&self) -> f32 {
        if self.shared.kind != Kind::Video {
            return 1.0;
        }
        self.shared.grade.output_scale()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GradeStamp {
    source_revision: u64,
    grade_revision: u64,
    out_size: [u32; 2],
    space: GradingSpace,
}

struct GradedEntry {
    texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    size: [u32; 2],
    format: rune_gpu::TextureFormat,
    byte_size: u64,
    last_seen_gen: u64,
    committed: Option<GradeStamp>,
    queued_stamp: Option<GradeStamp>,
}

impl GradedEntry {
    fn new(device: &rune_gpu::Device, size: [u32; 2], format: rune_gpu::TextureFormat, frame_gen: u64) -> Self {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(
            &rune_gpu::TextureDescriptor {
                label: Some("player graded output"),
                size: rune_gpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        ));
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            size,
            format,
            byte_size: target_byte_size(size[0], size[1], format),
            last_seen_gen: frame_gen,
            committed: None,
            queued_stamp: None,
        }
    }

    fn make_override(&self, imported: &ImportedSurface, space: GradingSpace) -> SurfaceFrameOverride {
        let (color, hdr_peak_nits, premultiplied_alpha) = match space {
            GradingSpace::Linear => (
                ColorInfo {
                    matrix: Matrix::Bt709,
                    transfer: Transfer::Linear,
                    gamut: ColorGamut::Srgb,
                },
                None,
                false,
            ),
            GradingSpace::SourceEncoded => (
                imported.color(),
                imported.hdr_peak_nits(),
                imported.premultiplied_alpha(),
            ),
        };
        SurfaceFrameOverride {
            texture: self.texture.as_ref().clone(),
            size: self.size,
            format: Format::Rgba16Float,
            color,
            hdr_peak_nits,
            premultiplied_alpha,
        }
    }
}

struct PendingGrade {
    key: usize,
    stamp: GradeStamp,
    imported: ImportedSurface,
    chain: Arc<GradeChain>,
    view: rune_gpu::TextureView,
    format: rune_gpu::TextureFormat,
    out_size: [u32; 2],
}

fn validate_single_input(
    chain: &GradeChain,
    src_size: [u32; 2],
    out_size: [u32; 2],
    format: rune_gpu::TextureFormat,
) -> Result<(), GradeError> {
    if out_size[0] == 0 || out_size[1] == 0 {
        return Err(GradeError::ZeroDimensions);
    }
    if chain.uses_secondary() {
        return Err(GradeError::MissingSecondaryInput);
    }
    for stage in chain.active_stages() {
        if let GradeStage::Custom(custom) = stage {
            validate_custom_defines(&custom.defines)?;
        }
    }
    let out_bytes = target_byte_size(out_size[0], out_size[1], format);
    if out_bytes > MAX_GRADED_OUTPUT_BYTES {
        return Err(GradeError::PoolBudgetExceeded {
            required: out_bytes,
            budget: MAX_GRADED_OUTPUT_BYTES,
        });
    }
    let total_steps = 1usize.saturating_add(chain.total_gpu_passes());
    let inter_bytes = if total_steps <= 1 {
        0
    } else if total_steps == 2 {
        let [iw, ih] = if src_size[0] > 0
            && src_size[1] > 0
            && src_size[0] <= out_size[0]
            && src_size[1] <= out_size[1]
        {
            src_size
        } else {
            out_size
        };
        target_byte_size(iw, ih, format)
    } else {
        out_bytes.saturating_mul(2)
    };
    if inter_bytes > DEFAULT_TARGET_POOL_BUDGET {
        return Err(GradeError::PoolBudgetExceeded {
            required: inter_bytes,
            budget: DEFAULT_TARGET_POOL_BUDGET,
        });
    }
    Ok(())
}

/// Lazy per-device coordinator bridging [`Player::set_grade_chain`] and `SurfaceRenderer`.
///
/// Queues grading jobs during `prepare`, encodes them into the host's frame command encoder right
/// after staging uploads and producer acquire-fence waits (one [`GradeRunner`] per concurrently
/// encoded surface in a frame so their uniform slabs never overwrite each other before submit),
/// and promotes cached output stamps only after submission.
#[doc(hidden)]
pub struct PlayerGrader {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    runners: Vec<GradeRunner>,
    entries: HashMap<usize, GradedEntry>,
    output_bytes: u64,
    pending: Vec<PendingGrade>,
    encoded_this_frame: Vec<(usize, GradeStamp)>,
    reported_errors: HashMap<usize, (u64, [u32; 2], u64)>,
    frame_gen: u64,
    #[cfg(test)]
    encode_count: u64,
}

impl PlayerGrader {
    #[must_use]
    pub fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            runners: Vec::new(),
            entries: HashMap::default(),
            output_bytes: 0,
            pending: Vec::new(),
            encoded_this_frame: Vec::new(),
            reported_errors: HashMap::default(),
            frame_gen: 0,
            #[cfg(test)]
            encode_count: 0,
        }
    }

    pub fn begin_prepare(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
        if &self.device != device {
            self.runners.clear();
            self.entries.clear();
            self.output_bytes = 0;
            self.reported_errors.clear();
            self.device = device.clone();
        }
        self.queue = queue.clone();
        self.pending.clear();
        self.encoded_this_frame.clear();
        self.frame_gen = self.frame_gen.wrapping_add(1);
    }

    pub fn prepare_surface(
        &mut self,
        surface: &NativeSurface,
        imported: &ImportedSurface,
    ) -> Option<SurfaceFrameOverride> {
        let shared = super::surface_shared(surface)?;
        let snapshot = shared.grade.active_snapshot()?;
        let src_size = imported.display_size();
        if src_size[0] == 0 || src_size[1] == 0 {
            return None;
        }
        let max_dim = self.device.limits().max_texture_dimension_2d;
        let out_size = scaled_output_size(src_size, snapshot.output_scale, max_dim);
        let format = rune_gpu::TextureFormat::Rgba16Float;
        let key = surface.key();

        if let Err(err) = validate_single_input(&snapshot.chain, src_size, out_size, format) {
            self.report_error_once(key, snapshot.revision, out_size, &err);
            return None;
        }

        let stamp = GradeStamp {
            source_revision: imported.revision(),
            grade_revision: snapshot.revision,
            out_size,
            space: snapshot.chain.space,
        };

        // Deduplicate multiple draws of the same player within one frame.
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.last_seen_gen == self.frame_gen
            && entry.size == out_size
            && entry.format == format
            && (entry.queued_stamp == Some(stamp) || entry.committed == Some(stamp))
        {
            return Some(entry.make_override(imported, snapshot.chain.space));
        }

        let needs_alloc = self
            .entries
            .get(&key)
            .is_none_or(|e| e.size != out_size || e.format != format);
        if needs_alloc {
            if let Some(old) = self.entries.remove(&key) {
                self.output_bytes = self.output_bytes.saturating_sub(old.byte_size);
            }
            let needed = target_byte_size(out_size[0], out_size[1], format);
            self.evict_unseen_for(needed);
            if self.entries.len() >= MAX_GRADED_SURFACES
                || self.output_bytes.saturating_add(needed) > MAX_GRADED_OUTPUT_BYTES
            {
                let err = GradeError::PoolBudgetExceeded {
                    required: self.output_bytes.saturating_add(needed),
                    budget: MAX_GRADED_OUTPUT_BYTES,
                };
                self.report_error_once(key, snapshot.revision, out_size, &err);
                return None;
            }
            let entry = GradedEntry::new(&self.device, out_size, format, self.frame_gen);
            self.output_bytes = self.output_bytes.saturating_add(entry.byte_size);
            self.entries.insert(key, entry);
        }

        let entry = self.entries.get_mut(&key)?;
        entry.last_seen_gen = self.frame_gen;
        entry.queued_stamp = None;
        if entry.committed != Some(stamp) {
            entry.queued_stamp = Some(stamp);
            self.pending.push(PendingGrade {
                key,
                stamp,
                imported: imported.clone(),
                chain: snapshot.chain.clone(),
                view: entry.view.clone(),
                format,
                out_size,
            });
        }
        Some(entry.make_override(imported, snapshot.chain.space))
    }

    pub fn end_prepare(&mut self) {
        let cur = self.frame_gen;
        let mut freed = 0u64;
        self.entries.retain(|_, entry| {
            if entry.last_seen_gen == cur {
                true
            } else {
                freed = freed.saturating_add(entry.byte_size);
                false
            }
        });
        self.output_bytes = self.output_bytes.saturating_sub(freed);
        self.reported_errors.retain(|_, &mut (_, _, seen)| seen == cur);
    }

    pub fn clear_entries(&mut self) {
        self.pending.clear();
        self.encoded_this_frame.clear();
        self.entries.clear();
        self.output_bytes = 0;
        self.reported_errors.clear();
    }

    /// Encodes all pending grading chains for the current frame once, right after staging uploads
    /// and producer acquire-fence waits. Subsequent calls in the same frame are no-ops.
    pub fn encode(&mut self, encoder: &mut rune_gpu::CommandEncoder) {
        if self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        while self.runners.len() < pending.len() {
            self.runners.push(GradeRunner::new(&self.device));
        }
        for (idx, job) in pending.into_iter().enumerate() {
            let output = GradeOutput {
                view: &job.view,
                format: job.format,
                size: job.out_size,
            };
            let res = self.runners[idx].encode(
                &self.device,
                &self.queue,
                encoder,
                GradeInput::Imported(&job.imported),
                None,
                &job.chain,
                output,
            );
            match res {
                Ok(_) => {
                    #[cfg(test)]
                    {
                        self.encode_count = self.encode_count.saturating_add(1);
                    }
                    self.encoded_this_frame.push((job.key, job.stamp));
                }
                Err(err) => {
                    if let Some(entry) = self.entries.get_mut(&job.key) {
                        entry.committed = None;
                        entry.queued_stamp = None;
                    }
                    self.report_error_once(job.key, job.stamp.grade_revision, job.out_size, &err);
                }
            }
        }
    }

    /// Marks grading passes encoded for the current frame as committed after queue submission.
    pub fn note_submitted(&mut self) {
        self.pending.clear();
        for (key, stamp) in self.encoded_this_frame.drain(..) {
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.committed = Some(stamp);
                entry.queued_stamp = None;
            }
        }
    }

    /// Releases idle intermediate target pools and extra concurrent runners while keeping the
    /// primary runner's compiled pipeline cache warm.
    pub fn trim_unused(&mut self) {
        let keep = self.entries.len().max(1);
        if self.runners.len() > keep {
            self.runners.truncate(keep);
        }
        for runner in &mut self.runners {
            runner.clear_pool();
        }
        self.pending.shrink_to_fit();
        self.encoded_this_frame.shrink_to_fit();
    }

    /// Returns `(used_output_bytes, evictable_pool_bytes, texture_allocations)`.
    #[must_use]
    pub fn residency(&self) -> (u64, u64, u32) {
        let mut evictable = 0u64;
        let mut allocs = self.entries.len() as u32;
        for runner in &self.runners {
            let stats = runner.pool_stats();
            evictable = evictable.saturating_add(stats.allocated_bytes);
            allocs = allocs.saturating_add(stats.total_textures.min(u32::MAX as usize) as u32);
        }
        (self.output_bytes, evictable, allocs)
    }

    fn evict_unseen_for(&mut self, needed: u64) {
        let cur = self.frame_gen;
        while self.entries.len() >= MAX_GRADED_SURFACES
            || self.output_bytes.saturating_add(needed) > MAX_GRADED_OUTPUT_BYTES
        {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(_, e)| e.last_seen_gen != cur)
                .min_by_key(|(_, e)| e.last_seen_gen)
                .map(|(&k, _)| k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.output_bytes = self.output_bytes.saturating_sub(removed.byte_size);
            }
        }
    }

    fn report_error_once(&mut self, key: usize, grade_rev: u64, out_size: [u32; 2], err: &GradeError) {
        if let Some(slot) = self.reported_errors.get_mut(&key)
            && slot.0 == grade_rev
            && slot.1 == out_size
        {
            slot.2 = self.frame_gen;
            return;
        }
        if self.reported_errors.len() >= MAX_GRADED_SURFACES {
            self.reported_errors.clear();
        }
        self.reported_errors.insert(key, (grade_rev, out_size, self.frame_gen));
        let msg = format!("video grade chain bypassed, showing ungraded frame: {err}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
            None,
            &msg,
        );
    }

    #[cfg(test)]
    pub(super) fn encode_count(&self) -> u64 {
        self.encode_count
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn output_size(&self, surface: &NativeSurface) -> Option<[u32; 2]> {
        self.entries.get(&surface.key()).map(|e| e.size)
    }

    #[cfg(test)]
    pub(super) fn primary_pipeline_stats(&self) -> Option<crate::grade::PipelineCacheStats> {
        self.runners.first().map(GradeRunner::pipeline_stats)
    }
}
