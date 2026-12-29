//! Opt-in per-[`Player`] GPU post-processing chain backed by [`GradeRunner`].
//!
//! When no [`Player`] has an active (non-identity) [`GradeChain`], [`any_grade_active`] is a single
//! atomic load returning `false` so surface rendering takes its untouched fast path with zero
//! allocations, zero locks, and zero extra GPU passes.

mod slot;
mod temporal;

#[cfg(test)]
pub(super) use slot::grader_factory_registered;
pub(super) use slot::GradeSlot;
pub use slot::{GraderSend, PlayerGraderBackend, any_grade_active, new_player_grader};
pub use temporal::{GradeCadence, MAX_GRADE_SUBFRAMES};
use temporal::{HistoryRing, PendingTemporal, max_ring_bytes};

use super::player::{Kind, Player};
use crate::grade::shader::validate_custom_defines;
use crate::grade::{
    DEFAULT_TARGET_POOL_BUDGET, GradeChain, GradeError, GradeInput, GradeOutput, GradeRunner,
    GradeStage, GradingSpace, target_byte_size,
};
use crate::native_surface::{
    ColorGamut, ColorInfo, Format, ImportedSurface, Matrix, NativeSurface, SurfaceFrameOverride,
    Transfer,
};
use rune_core::HashMap;
use std::sync::Arc;

/// Minimum allowed multiplier for [`Player::set_grade_output_scale`].
pub const MIN_GRADE_OUTPUT_SCALE: f32 = 0.25;

/// Maximum allowed multiplier for [`Player::set_grade_output_scale`].
pub const MAX_GRADE_OUTPUT_SCALE: f32 = 4.0;

/// Maximum number of concurrently cached graded output surfaces per renderer.
const MAX_GRADED_SURFACES: usize = 16;

/// Maximum total logical texel bytes across cached graded output surfaces per renderer (256 MiB,
/// enough for four 4K `Rgba16Float` outputs or sixteen 1080p outputs).
const MAX_GRADED_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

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
    /// - **Single-input & temporal history:** `Player` supplies no secondary comparison input;
    ///   chains with [`GradeChain::uses_secondary`] (such as
    ///   [`WipeComposite`](crate::WipeComposite)), invalid custom defines, or targets exceeding
    ///   the pool/output budget emit a degraded surface diagnostic once per revision and fall back
    ///   to the ungraded frame. [`CustomPass`](crate::CustomPass) stages requesting
    ///   `with_history_frames(1 | 2)` receive a bounded per-player ring of previous ingested
    ///   `Rgba16Float` decoded frames (at native resolution in `chain.space`, counted in the
    ///   residency budget) plus timing/phase WGSL helpers; see
    ///   [`set_grade_cadence`](Self::set_grade_cadence) for sub-frame interpolation wakes. History
    ///   is preserved across [`pause`](Self::pause) and flushed on seek, step, loop, rate change,
    ///   resolution/format/mirror/space change, chain clear, or player drop. OS-managed
    ///   Picture-in-Picture bypasses `El::video` grading.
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
    phase_bits: u32,
    discontinuity: u64,
}

struct GradedEntry {
    texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    size: [u32; 2],
    format: rune_gpu::TextureFormat,
    byte_size: u64,
    history: Option<HistoryRing>,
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
            history: None,
            last_seen_gen: frame_gen,
            committed: None,
            queued_stamp: None,
        }
    }

    #[inline]
    fn total_bytes(&self) -> u64 {
        self.byte_size.saturating_add(self.history.as_ref().map_or(0, HistoryRing::byte_size))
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
    temporal: Option<PendingTemporal>,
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
    let depth = chain.history_frames();
    let out_bytes = target_byte_size(out_size[0], out_size[1], format);
    let resident_bytes = out_bytes.saturating_add(max_ring_bytes(src_size, depth));
    if resident_bytes > MAX_GRADED_OUTPUT_BYTES {
        return Err(GradeError::PoolBudgetExceeded {
            required: resident_bytes,
            budget: MAX_GRADED_OUTPUT_BYTES,
        });
    }
    let stage_passes = chain.total_gpu_passes();
    let inter_bytes = if depth > 0 {
        match stage_passes {
            0 | 1 => 0,
            2 => out_bytes,
            _ => out_bytes.saturating_mul(2),
        }
    } else {
        let total_steps = 1usize.saturating_add(stage_passes);
        if total_steps <= 1 {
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
        }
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
        if !self.pending.is_empty() || !self.encoded_this_frame.is_empty() {
            for entry in self.entries.values_mut() {
                if let Some(h) = &mut entry.history {
                    h.discard_pending();
                }
            }
        }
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

        let depth = snapshot.chain.history_frames();
        let sample =
            (depth > 0).then(|| shared.sample_temporal_playback(snapshot.flush_epoch, snapshot.phase));
        let stamp = GradeStamp {
            source_revision: imported.revision(),
            grade_revision: snapshot.revision,
            out_size,
            space: snapshot.chain.space,
            phase_bits: sample.map_or(1.0f32.to_bits(), |s| s.phase.to_bits()),
            discontinuity: sample.map_or(0, |s| s.discontinuity),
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
                self.output_bytes = self.output_bytes.saturating_sub(old.total_bytes());
            }
            let needed = target_byte_size(out_size[0], out_size[1], format);
            self.evict_unseen_for(needed, true);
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

        let space = snapshot.chain.space;
        let (needs_encode, slot_needed) = {
            let entry = self.entries.get_mut(&key)?;
            entry.last_seen_gen = self.frame_gen;
            entry.queued_stamp = None;
            let slot_needed = if let Some(sample) = sample {
                let src_fmt = imported.format();
                let mirrored = imported.mirrored();
                if entry.history.as_ref().is_some_and(|h| !h.matches_stream(src_size, src_fmt, mirrored, space))
                    && let Some(old) = entry.history.take()
                {
                    self.output_bytes = self.output_bytes.saturating_sub(old.byte_size());
                }
                let ring = entry.history.get_or_insert_with(|| {
                    HistoryRing::new(src_size, src_fmt, mirrored, space, sample.discontinuity)
                });
                let freed = ring.shrink_to_depth(depth);
                self.output_bytes = self.output_bytes.saturating_sub(freed);
                if entry.committed != Some(stamp) {
                    ring.needed_alloc_bytes(depth, imported, sample)
                } else {
                    0
                }
            } else {
                if let Some(old) = entry.history.take() {
                    self.output_bytes = self.output_bytes.saturating_sub(old.byte_size());
                }
                0
            };
            (entry.committed != Some(stamp), slot_needed)
        };

        if slot_needed > 0 {
            self.evict_unseen_for(slot_needed, false);
            if self.output_bytes.saturating_add(slot_needed) > MAX_GRADED_OUTPUT_BYTES {
                let err = GradeError::PoolBudgetExceeded {
                    required: self.output_bytes.saturating_add(slot_needed),
                    budget: MAX_GRADED_OUTPUT_BYTES,
                };
                self.report_error_once(key, snapshot.revision, out_size, &err);
                return None;
            }
        }

        let entry = self.entries.get_mut(&key)?;
        if needs_encode {
            let temporal = if let (Some(sample), Some(ring)) = (sample, entry.history.as_mut()) {
                let (plan, added) = ring.plan(&self.device, depth, imported, sample);
                self.output_bytes = self.output_bytes.saturating_add(added);
                Some(plan)
            } else {
                None
            };
            entry.queued_stamp = Some(stamp);
            self.pending.push(PendingGrade {
                key,
                stamp,
                imported: imported.clone(),
                chain: snapshot.chain.clone(),
                view: entry.view.clone(),
                format,
                out_size,
                temporal,
            });
        }
        Some(entry.make_override(imported, space))
    }

    pub fn end_prepare(&mut self) {
        let cur = self.frame_gen;
        let mut freed = 0u64;
        self.entries.retain(|_, entry| {
            if entry.last_seen_gen == cur {
                true
            } else {
                freed = freed.saturating_add(entry.total_bytes());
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
            let res = if let Some(t) = &job.temporal {
                let (primary, capture) = if t.needs_ingest {
                    (GradeInput::Imported(&job.imported), Some(&t.curr_view))
                } else {
                    (GradeInput::Texture2d { view: &t.curr_view, size: t.src_size }, None)
                };
                self.runners[idx].encode_with_capture(
                    &self.device,
                    &self.queue,
                    encoder,
                    primary,
                    None,
                    Some(t.as_input()),
                    capture,
                    &job.chain,
                    output,
                )
            } else {
                self.runners[idx].encode(
                    &self.device,
                    &self.queue,
                    encoder,
                    GradeInput::Imported(&job.imported),
                    None,
                    &job.chain,
                    output,
                )
            };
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
                        if let Some(h) = &mut entry.history {
                            h.discard_pending();
                        }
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
                if let Some(h) = &mut entry.history {
                    h.commit_pending();
                }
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
        for entry in self.entries.values() {
            if let Some(h) = &entry.history {
                allocs = allocs.saturating_add(h.alloc_count());
            }
        }
        for runner in &self.runners {
            let stats = runner.pool_stats();
            evictable = evictable.saturating_add(stats.allocated_bytes);
            allocs = allocs.saturating_add(stats.total_textures.min(u32::MAX as usize) as u32);
        }
        (self.output_bytes, evictable, allocs)
    }

    fn evict_unseen_for(&mut self, needed: u64, check_count: bool) {
        let cur = self.frame_gen;
        while (check_count && self.entries.len() >= MAX_GRADED_SURFACES)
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
                self.output_bytes = self.output_bytes.saturating_sub(removed.total_bytes());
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

pub(super) fn new_boxed_player_grader(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
) -> Box<dyn PlayerGraderBackend> {
    Box::new(PlayerGrader::new(device, queue))
}

impl PlayerGraderBackend for PlayerGrader {
    fn begin_prepare(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
        PlayerGrader::begin_prepare(self, device, queue);
    }

    fn prepare_surface(
        &mut self,
        surface: &NativeSurface,
        imported: &ImportedSurface,
    ) -> Option<SurfaceFrameOverride> {
        PlayerGrader::prepare_surface(self, surface, imported)
    }

    fn end_prepare(&mut self) {
        PlayerGrader::end_prepare(self);
    }

    fn clear_entries(&mut self) {
        PlayerGrader::clear_entries(self);
    }

    fn encode(&mut self, encoder: &mut rune_gpu::CommandEncoder) {
        PlayerGrader::encode(self, encoder);
    }

    fn note_submitted(&mut self) {
        PlayerGrader::note_submitted(self);
    }

    fn trim_unused(&mut self) {
        PlayerGrader::trim_unused(self);
    }

    fn residency(&self) -> (u64, u64, u32) {
        PlayerGrader::residency(self)
    }
}
