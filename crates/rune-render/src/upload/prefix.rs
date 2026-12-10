//! Fail-closed verification and telemetry for skipping `Baseline::Shadow` block comparisons over
//! a `PaintKeep`-certified, same-offset unchanged UI instance prefix (`[0..prefix_len)`).
//!
//! Keeps `Baseline::Shadow` (`Vec<Instance>`) completely intact for partial `Damage`, `arm_loop`,
//! `arm_cycle`, and draw telemetry while avoiding redundant word comparisons across unchanged
//! leading blocks when every device, buffer, stream, atlas, image, viewport, scale, blend, and
//! balanced top-level layer depth-`0` invariant holds.

#![forbid(unsafe_code)]

mod renderer;
mod verify;

use super::Uploads;
use crate::{DeviceKey, Instance};

pub use verify::{
    assert_prefix_matches_shadow, check_release_boundary_guard, prefix_at_layer_depth_zero,
    tail_layers_valid, validate_prefix_proof, validate_prefix_proof_with_mode,
};

const INSTANCE_BYTES: u64 = std::mem::size_of::<Instance>() as u64;

/// Process-unique monotonic epoch assigned to each [`Uploads`] counter interval (creation, park,
/// or explicit reset/take) so observers detect counter resets even on a reused `DeviceKey`.
#[inline]
pub(crate) fn next_upload_stats_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Process-unique monotonic stream generation for in-place `write_patched_slots` shadow updates.
/// Uses the top bit (`1 << 63`) so patched generations never collide with `RuntimeCore`'s
/// per-build stream generations (`1..`).
#[inline]
pub(crate) fn next_patched_stream_gen() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    (1u64 << 63) | NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Certified proof from `PaintKeep` that `[0..prefix_len)` in the upcoming UI `Instance` slice
/// was copied verbatim at identical `[0..prefix_len)` offsets from the prior UI stream
/// `(base_paint, base_stream_gen, base_len)` under unchanged inherited clip/transform/opacity and
/// window paint state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadPrefixProof {
    /// `RuntimeCore::paint_count()` of the baseline frame `PaintKeep` copied from.
    pub base_paint: u64,
    /// Monotonic per-runtime stream generation of the exact unmutated baseline `Vec<Instance>`
    /// swapped into `PaintKeep::instances` at the start of the paint pass (`0` = none).
    pub base_stream_gen: u64,
    /// Instance count of the baseline stream `PaintKeep` copied from.
    pub base_len: usize,
    /// Monotonic per-runtime stream generation assigned to the newly built UI `Vec<Instance>`.
    pub next_stream_gen: u64,
    /// Contiguous unshifted `[0..prefix_len)` instance count certified unchanged from baseline.
    pub prefix_len: usize,
    /// Whether `[0..prefix_len)` may contain balanced `Kind::Layer..Kind::LayerEnd` scopes.
    pub prefix_has_layers: bool,
    /// Device-pixel scale factor (`f32::to_bits`) active during the paint pass.
    pub scale_bits: u32,
    /// Physical device-pixel viewport `[width_px, height_px]` (`f32::to_bits`) painted against.
    pub paint_vp_bits: [u32; 2],
    /// `TextSystem::emit_key()` active during the paint pass.
    pub text_emit_key: u64,
    /// Open-ancestor pre-child box instances compared when constructing this proof.
    pub proof_compared_instances: u64,
    /// Force full bit-exact `[0..prefix_len)` shadow assertion even when `debug_assertions` is off.
    pub strict_verify: bool,
}

/// Snapshot of renderer-owned buffer, device, atlas, image, surface, and layer epochs recorded
/// when a clean UI `Baseline::Shadow` is installed on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowPrefixStamp {
    pub device_key: DeviceKey,
    pub buffer_gen: u64,
    pub buffer_size: u64,
    pub buffer_capacity: usize,
    pub stream_gen: u64,
    pub atlas_resets: u64,
    pub atlas_binding_gen: u64,
    pub atlas_page_count: usize,
    pub atlas_content_gen: u64,
    pub lcd_frame: bool,
    pub text_emit_key: u64,
    pub image_epoch: u64,
    pub scale_bits: u32,
    pub paint_vp_bits: [u32; 2],
    pub target_viewport: (u32, u32),
    pub srgb_mode: (bool, bool, [u32; 2]),
    pub nonlayered: bool,
    pub has_effect_or_backdrop: bool,
}

/// Per-reason counters for candidate prefix proofs (`prefix_len > 0`) that failed closed to full
/// `diff_with_shadow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadPrefixRejectReasons {
    /// Non-UI upload or `Uploads::baseline` was `Empty` / `Hashes` (or had no installed stamp).
    pub no_shadow_baseline: u64,
    /// `held_paint`, `stream_gen`, `base_len`, or `prefix_len` bounds did not match the shadow.
    pub stream_or_paint_mismatch: u64,
    /// Device key, buffer generation/capacity, buffer reallocation/trim, staging loss, or an
    /// unsubmitted encoder flush invalidated the GPU buffer proof.
    pub device_or_buffer_changed: u64,
    /// Glyph atlas reset, page count/growth/rebind, LCD mode, `text_emit_key`, or external
    /// `atlas_content_gen` changed.
    pub atlas_epoch_changed: u64,
    /// Image atlas `image_content_gen` changed (upload, in-place refresh, page resize, or prune).
    pub image_epoch_changed: u64,
    /// Viewport, scale, sRGB/byte-source/fade-stops mode, native video surfaces, or custom layer
    /// shaders/masks/blurs changed.
    pub surface_or_env_changed: u64,
    /// Baseline or tail contained `Kind::Effect` / `Kind::BackdropBlur`, unbalanced layers, or a
    /// half-open top-level layer crossing `prefix_len`.
    pub layer_or_effect_active: u64,
    /// Release boundary sentinel spot-check found a difference and fell back to full diff.
    pub guard_mismatch: u64,
}

impl UploadPrefixRejectReasons {
    pub const fn new() -> Self {
        Self {
            no_shadow_baseline: 0,
            stream_or_paint_mismatch: 0,
            device_or_buffer_changed: 0,
            atlas_epoch_changed: 0,
            image_epoch_changed: 0,
            surface_or_env_changed: 0,
            layer_or_effect_active: 0,
            guard_mismatch: 0,
        }
    }
}

/// Cumulative telemetry for UI instance-buffer diffing and verified same-offset prefix skipping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadPrefixStats {
    /// Total `Renderer::write_instances` calls observed.
    pub frames_total: u64,
    /// Subset of `frames_total` handled via `write_patched_slots` (loop-only frames).
    pub patched_frames: u64,
    /// Frames where a verified non-empty `[0..prefix_len)` skipped shadow diffing.
    pub prefix_hits: u64,
    /// Frames where a candidate `prefix_len > 0` failed closed to full `diff_with_shadow`.
    pub prefix_fallbacks: u64,
    /// Total `[0..prefix_len)` instances whose shadow block/slot comparison was skipped.
    pub skipped_prefix_instances: u64,
    /// Total bytes corresponding to `skipped_prefix_instances` (`* 128`).
    pub skipped_prefix_bytes: u64,
    /// Total instances scanned by shadow/hash/full upload paths (excluding skipped prefix).
    pub scanned_instances: u64,
    /// Total bytes corresponding to `scanned_instances` (`* 128`).
    pub scanned_bytes: u64,
    /// Exact `Instance` pairs compared via `same()`, including proof and guard overhead.
    pub compared_instances: u64,
    /// Subset of `compared_instances` spent on ancestor-box proof construction and release guards.
    pub proof_compared_instances: u64,
    /// Total contiguous spans written to `Staging`.
    pub uploaded_spans: u64,
    /// Total instances written to the GPU instance buffer.
    pub uploaded_instances: u64,
    /// Total bytes written to the GPU instance buffer (`uploaded_instances * 128`).
    pub uploaded_bytes: u64,
    /// Breakdown of fail-closed fallbacks when `prefix_len > 0` was rejected.
    pub reject_reasons: UploadPrefixRejectReasons,
}

impl UploadPrefixStats {
    pub const fn new() -> Self {
        Self {
            frames_total: 0,
            patched_frames: 0,
            prefix_hits: 0,
            prefix_fallbacks: 0,
            skipped_prefix_instances: 0,
            skipped_prefix_bytes: 0,
            scanned_instances: 0,
            scanned_bytes: 0,
            compared_instances: 0,
            proof_compared_instances: 0,
            uploaded_spans: 0,
            uploaded_instances: 0,
            uploaded_bytes: 0,
            reject_reasons: UploadPrefixRejectReasons::new(),
        }
    }
}

/// Per-frame renderer state sampled in `prepare_inner_impl` before `write_instances`.
#[derive(Clone, Copy, Debug)]
pub struct PrefixEnv {
    pub device_key: DeviceKey,
    pub buffer_gen: u64,
    pub buffer_size: u64,
    pub buffer_capacity: usize,
    pub buffer_reallocated: bool,
    pub staging_lost: bool,
    pub unsubmitted_flush: bool,
    pub host_lost: bool,
    pub atlas_reset_or_rebound: bool,
    pub atlas_gen_before: u64,
    pub atlas_resets: u64,
    pub atlas_binding_gen: u64,
    pub atlas_page_count: usize,
    pub lcd_frame: bool,
    pub image_epoch: u64,
    pub target_viewport: (u32, u32),
    pub srgb_mode: (bool, bool, [u32; 2]),
    pub has_surfaces: bool,
    pub first_custom_layer_draw: usize,
    pub baseline_nonlayered: bool,
    pub baseline_has_effect_or_backdrop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    NoShadowBaseline,
    StreamOrPaintMismatch,
    DeviceOrBufferChanged,
    AtlasEpochChanged,
    ImageEpochChanged,
    SurfaceOrEnvChanged,
    LayerOrEffectActive,
    GuardMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefixDecision {
    NoCandidate,
    Admitted {
        prefix_len: usize,
        guard_compared: u64,
    },
    Rejected {
        reason: RejectReason,
        guard_compared: u64,
    },
}

impl Uploads {
    pub fn record_patched_upload_stats(
        &mut self,
        uploaded_spans: u64,
        uploaded_instances: u64,
        patched_slots: u64,
    ) {
        let s = &mut self.prefix_stats;
        s.frames_total += 1;
        s.patched_frames += 1;
        s.scanned_instances += patched_slots;
        s.scanned_bytes += patched_slots * INSTANCE_BYTES;
        s.compared_instances += patched_slots;
        s.uploaded_spans += uploaded_spans;
        s.uploaded_instances += uploaded_instances;
        s.uploaded_bytes += uploaded_instances * INSTANCE_BYTES;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_prefix_upload_stats(
        &mut self,
        decision: PrefixDecision,
        total_instances: usize,
        diff_compared: u64,
        proof_compared: u64,
        uploaded_spans: u64,
        uploaded_instances: u64,
    ) {
        let s = &mut self.prefix_stats;
        s.frames_total += 1;
        let (skipped, guard_compared) = match decision {
            PrefixDecision::NoCandidate => (0u64, 0u64),
            PrefixDecision::Admitted {
                prefix_len,
                guard_compared,
            } => {
                s.prefix_hits += 1;
                (prefix_len as u64, guard_compared)
            }
            PrefixDecision::Rejected {
                reason,
                guard_compared,
            } => {
                s.prefix_fallbacks += 1;
                match reason {
                    RejectReason::NoShadowBaseline => s.reject_reasons.no_shadow_baseline += 1,
                    RejectReason::StreamOrPaintMismatch => {
                        s.reject_reasons.stream_or_paint_mismatch += 1;
                    }
                    RejectReason::DeviceOrBufferChanged => {
                        s.reject_reasons.device_or_buffer_changed += 1;
                    }
                    RejectReason::AtlasEpochChanged => s.reject_reasons.atlas_epoch_changed += 1,
                    RejectReason::ImageEpochChanged => s.reject_reasons.image_epoch_changed += 1,
                    RejectReason::SurfaceOrEnvChanged => {
                        s.reject_reasons.surface_or_env_changed += 1;
                    }
                    RejectReason::LayerOrEffectActive => {
                        s.reject_reasons.layer_or_effect_active += 1;
                    }
                    RejectReason::GuardMismatch => s.reject_reasons.guard_mismatch += 1,
                }
                (0u64, guard_compared)
            }
        };
        let scanned = (total_instances as u64).saturating_sub(skipped);
        let proof_total = proof_compared.saturating_add(guard_compared);
        s.skipped_prefix_instances += skipped;
        s.skipped_prefix_bytes += skipped * INSTANCE_BYTES;
        s.scanned_instances += scanned;
        s.scanned_bytes += scanned * INSTANCE_BYTES;
        s.proof_compared_instances += proof_total;
        s.compared_instances += diff_compared.saturating_add(proof_total);
        s.uploaded_spans += uploaded_spans;
        s.uploaded_instances += uploaded_instances;
        s.uploaded_bytes += uploaded_instances * INSTANCE_BYTES;
    }
}
