//! Fail-closed verification and telemetry for skipping `Baseline::Shadow` block comparisons over
//! `PaintKeep`-certified, same-offset unchanged UI instance prefixes and suffixes while keeping
//! `Baseline::Shadow` intact for partial `Damage`, `arm_loop`, `arm_cycle`, and telemetry.

#![forbid(unsafe_code)]

use crate::{DeviceKey, Instance, Kind, Renderer};

use super::Uploads;
use super::block_hash::same;

const INSTANCE_BYTES: u64 = std::mem::size_of::<Instance>() as u64;

/// Process-unique monotonic epoch assigned to each [`Uploads`] counter interval.
#[inline]
pub(crate) fn next_upload_stats_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Process-unique monotonic stream gen (bit 63 set) for in-place `write_patched_slots` / `loop_step`.
#[inline]
pub fn next_patched_stream_gen() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    (1u64 << 63) | NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Certified proof from `PaintKeep` that leading `[0..prefix_len)` and optional trailing
/// `[new_len - suffix_len .. new_len)` instances match the prior UI stream bit-for-bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadPrefixProof {
    /// Baseline `RuntimeCore::paint_count()` copied from.
    pub base_paint: u64,
    /// Baseline stream generation (`0` = none).
    pub base_stream_gen: u64,
    /// Baseline instance count.
    pub base_len: usize,
    /// Monotonic stream generation assigned to the new UI `Vec<Instance>`.
    pub next_stream_gen: u64,
    /// Certified unchanged leading `[0..prefix_len)` instance count.
    pub prefix_len: usize,
    /// Certified unchanged trailing `[new_len - suffix_len .. new_len)` count (`new_len == base_len`).
    pub suffix_len: usize,
    /// Whether `[0..prefix_len)` may contain balanced `Kind::Layer..Kind::LayerEnd` scopes.
    pub prefix_has_layers: bool,
    /// Active scale (`f32::to_bits`).
    pub scale_bits: u32,
    /// Active physical paint viewport `[w, h]` (`f32::to_bits`).
    pub paint_vp_bits: [u32; 2],
    /// Active `TextSystem::emit_key()`.
    pub text_emit_key: u64,
    /// Open-ancestor box instances compared while building this proof.
    pub proof_compared_instances: u64,
    /// Force full bit-exact shadow assertion even outside debug builds.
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
    /// Device, buffer gen/capacity, reallocation, staging loss, or unsubmitted flush invalidated buffer.
    pub device_or_buffer_changed: u64,
    /// Glyph atlas reset, page count/rebind, LCD mode, `text_emit_key`, or `atlas_content_gen` changed.
    pub atlas_epoch_changed: u64,
    /// Image atlas `image_content_gen` changed (upload, refresh, resize, or prune).
    pub image_epoch_changed: u64,
    /// Viewport, scale, sRGB/fade mode, native surfaces, or custom layer draws changed.
    pub surface_or_env_changed: u64,
    /// Effect/BackdropBlur, unbalanced layers, or half-open layer crossing prefix/suffix boundary.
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
    pub last_custom_layer_draw_end: usize,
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
        suffix_len: usize,
        guard_compared: u64,
    },
    Rejected {
        reason: RejectReason,
        guard_compared: u64,
    },
}

/// Returns `true` when the exclusive split boundary `prefix_len` lies outside every sorted,
/// disjoint inclusive `(begin, end)` top-level layer scope (top-level layer depth `0`).
#[inline]
pub fn prefix_at_layer_depth_zero(scopes: &[(u32, u32)], prefix_len: usize) -> bool {
    let p = u32::try_from(prefix_len).unwrap_or(u32::MAX);
    let pos = scopes.partition_point(|&(_, end)| end < p);
    scopes.get(pos).is_none_or(|&(begin, _)| begin >= p)
}

/// Returns `true` when `slice` has no `Effect`/`BackdropBlur` and balanced `Layer`/`LayerEnd` pairs.
#[inline]
pub fn tail_layers_valid(slice: &[Instance]) -> bool {
    let mut depth = 0u32;
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next;
            }
            Some(Kind::Effect | Kind::BackdropBlur) => return false,
            _ => {}
        }
    }
    depth == 0
}

#[cold]
#[inline(never)]
fn panic_range_shadow_mismatch(
    label: &str,
    instances: &[Instance],
    held: &[Instance],
    start: usize,
    end: usize,
) -> ! {
    let bad = (start..end)
        .find(|&idx| !same(&instances[idx..=idx], &held[idx..=idx]))
        .unwrap_or(start);
    panic!(
        "rune-render: verified upload {label} mismatch at instance {bad}/{end}: \
         live={:?} shadow={:?}",
        instances[bad], held[bad]
    );
}

/// Asserts `[0..prefix_len)` is bit-for-bit identical to `Baseline::Shadow`.
#[inline]
pub fn assert_prefix_matches_shadow(instances: &[Instance], held: &[Instance], prefix_len: usize) {
    if prefix_len > 0 && !same(&instances[..prefix_len], &held[..prefix_len]) {
        panic_range_shadow_mismatch("prefix", instances, held, 0, prefix_len);
    }
}

/// Asserts `[len - suffix_len .. len)` is bit-for-bit identical to `Baseline::Shadow`.
#[inline]
pub fn assert_suffix_matches_shadow(instances: &[Instance], held: &[Instance], suffix_len: usize) {
    let end = instances.len();
    let start = end.saturating_sub(suffix_len);
    if suffix_len > 0 && !same(&instances[start..end], &held[start..end]) {
        panic_range_shadow_mismatch("suffix", instances, held, start, end);
    }
}

#[inline]
fn check_release_range_guard(
    instances: &[Instance],
    held: &[Instance],
    start: usize,
    len: usize,
) -> (bool, u64) {
    if len == 0 {
        return (true, 0);
    }
    let pts = [start, start + len / 2, start + len - 1];
    let mut compared = 0u64;
    for (k, &idx) in pts.iter().enumerate() {
        if pts[..k].contains(&idx) {
            continue;
        }
        compared += 1;
        if !same(&instances[idx..=idx], &held[idx..=idx]) {
            return (false, compared);
        }
    }
    (true, compared)
}

/// Cheap `O(1)` release boundary spot-check (`0`, `prefix_len / 2`, `prefix_len - 1`) returning
/// `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_boundary_guard(
    instances: &[Instance],
    held: &[Instance],
    prefix_len: usize,
) -> (bool, u64) {
    check_release_range_guard(instances, held, 0, prefix_len)
}

/// Cheap `O(1)` release suffix spot-check (`start`, `start + suffix_len / 2`, `len - 1`)
/// returning `(all_matched, instances_compared)`.
#[inline]
pub fn check_release_suffix_guard(
    instances: &[Instance],
    held: &[Instance],
    suffix_len: usize,
) -> (bool, u64) {
    if suffix_len == 0 {
        return (true, 0);
    }
    if instances.len() != held.len() || suffix_len > instances.len() {
        return (false, 0);
    }
    check_release_range_guard(instances, held, instances.len() - suffix_len, suffix_len)
}

/// Validates `proof` fail-closed against `held`, `held_paint`, `shadow_stamp`, and `env`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn validate_prefix_proof(
    proof: Option<&UploadPrefixProof>,
    is_ui: bool,
    shadow: Option<(&[Instance], Option<u64>)>,
    shadow_stamp: Option<&ShadowPrefixStamp>,
    env: &PrefixEnv,
    baseline_top_scopes: Option<&[(u32, u32)]>,
    instances: &[Instance],
    strict_check: bool,
) -> PrefixDecision {
    let full = cfg!(debug_assertions) || strict_check || proof.is_some_and(|p| p.strict_verify);
    validate_prefix_proof_with_mode(
        proof,
        is_ui,
        shadow,
        shadow_stamp,
        env,
        baseline_top_scopes,
        instances,
        full,
    )
}

/// Inner validation entry point parameterized over `full_assert` (`true` for debug/strict bit-exact
/// `[0..prefix_len)` assertion; `false` for the 3-point release boundary guard).
#[allow(clippy::too_many_arguments)]
pub fn validate_prefix_proof_with_mode(
    proof: Option<&UploadPrefixProof>,
    is_ui: bool,
    shadow: Option<(&[Instance], Option<u64>)>,
    shadow_stamp: Option<&ShadowPrefixStamp>,
    env: &PrefixEnv,
    baseline_top_scopes: Option<&[(u32, u32)]>,
    instances: &[Instance],
    full_assert: bool,
) -> PrefixDecision {
    let rej = |reason| PrefixDecision::Rejected {
        reason,
        guard_compared: 0,
    };
    let Some(proof) = proof.filter(|p| p.prefix_len > 0 || p.suffix_len > 0) else {
        return PrefixDecision::NoCandidate;
    };
    if !is_ui {
        return rej(RejectReason::NoShadowBaseline);
    }
    if env.buffer_reallocated || env.staging_lost || env.unsubmitted_flush || env.host_lost {
        return rej(RejectReason::DeviceOrBufferChanged);
    }
    let (Some((held, held_paint)), Some(stamp)) = (shadow, shadow_stamp) else {
        return rej(RejectReason::NoShadowBaseline);
    };
    if env.device_key != stamp.device_key
        || env.buffer_gen != stamp.buffer_gen
        || env.buffer_size != stamp.buffer_size
        || env.buffer_capacity != stamp.buffer_capacity
    {
        return rej(RejectReason::DeviceOrBufferChanged);
    }
    if proof.base_stream_gen == 0
        || held_paint != Some(proof.base_paint)
        || stamp.stream_gen != proof.base_stream_gen
        || held.len() != proof.base_len
        || proof.prefix_len > instances.len().min(held.len())
        || (proof.suffix_len > 0
            && (instances.len() != held.len()
                || proof.prefix_len.saturating_add(proof.suffix_len) > instances.len()))
    {
        return rej(RejectReason::StreamOrPaintMismatch);
    }
    let suffix_start = instances.len() - proof.suffix_len;
    if env.target_viewport != stamp.target_viewport
        || proof.paint_vp_bits != stamp.paint_vp_bits
        || proof.scale_bits != stamp.scale_bits
        || env.srgb_mode != stamp.srgb_mode
        || env.has_surfaces
        || env.first_custom_layer_draw < proof.prefix_len
        || (proof.suffix_len > 0 && env.last_custom_layer_draw_end > suffix_start)
    {
        return rej(RejectReason::SurfaceOrEnvChanged);
    }
    if env.atlas_reset_or_rebound
        || env.atlas_gen_before != stamp.atlas_content_gen
        || env.atlas_resets != stamp.atlas_resets
        || env.atlas_binding_gen != stamp.atlas_binding_gen
        || env.atlas_page_count != stamp.atlas_page_count
        || env.lcd_frame != stamp.lcd_frame
        || proof.text_emit_key != stamp.text_emit_key
    {
        return rej(RejectReason::AtlasEpochChanged);
    }
    if env.image_epoch != stamp.image_epoch {
        return rej(RejectReason::ImageEpochChanged);
    }
    let baseline_layered = !stamp.nonlayered || !env.baseline_nonlayered;
    let layer_ok = !stamp.has_effect_or_backdrop
        && !env.baseline_has_effect_or_backdrop
        && (!baseline_layered
            || baseline_top_scopes.is_some_and(|scopes| {
                !scopes.is_empty()
                    && prefix_at_layer_depth_zero(scopes, proof.prefix_len)
                    && (proof.suffix_len == 0 || prefix_at_layer_depth_zero(scopes, suffix_start))
                    && (proof.prefix_has_layers
                        || scopes
                            .first()
                            .is_none_or(|&(begin, _)| (begin as usize) >= proof.prefix_len))
            }))
        && tail_layers_valid(&instances[proof.prefix_len..suffix_start]);
    if !layer_ok {
        return rej(RejectReason::LayerOrEffectActive);
    }
    let guard_compared = if full_assert {
        assert_prefix_matches_shadow(instances, held, proof.prefix_len);
        assert_suffix_matches_shadow(instances, held, proof.suffix_len);
        0
    } else {
        let (p_ok, p_cmp) = check_release_boundary_guard(instances, held, proof.prefix_len);
        let (ok, total_cmp) = if p_ok {
            let (s_ok, s_cmp) = check_release_suffix_guard(instances, held, proof.suffix_len);
            (s_ok, p_cmp + s_cmp)
        } else {
            (false, p_cmp)
        };
        if !ok {
            return PrefixDecision::Rejected {
                reason: RejectReason::GuardMismatch,
                guard_compared: total_cmp,
            };
        }
        total_cmp
    };
    PrefixDecision::Admitted {
        prefix_len: proof.prefix_len,
        suffix_len: proof.suffix_len,
        guard_compared,
    }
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
                suffix_len,
                guard_compared,
            } => {
                s.prefix_hits += 1;
                ((prefix_len + suffix_len) as u64, guard_compared)
            }
            PrefixDecision::Rejected {
                reason,
                guard_compared,
            } => {
                s.prefix_fallbacks += 1;
                let r = &mut s.reject_reasons;
                match reason {
                    RejectReason::NoShadowBaseline => r.no_shadow_baseline += 1,
                    RejectReason::StreamOrPaintMismatch => r.stream_or_paint_mismatch += 1,
                    RejectReason::DeviceOrBufferChanged => r.device_or_buffer_changed += 1,
                    RejectReason::AtlasEpochChanged => r.atlas_epoch_changed += 1,
                    RejectReason::ImageEpochChanged => r.image_epoch_changed += 1,
                    RejectReason::SurfaceOrEnvChanged => r.surface_or_env_changed += 1,
                    RejectReason::LayerOrEffectActive => r.layer_or_effect_active += 1,
                    RejectReason::GuardMismatch => r.guard_mismatch += 1,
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

impl Renderer {
    /// Tags the next `prepare` / `prepare_ui` matching `instances`'s `(ptr, len)` as live UI
    /// `paint`, attaching an optional loop-only `patched` slot list or a certified [`UploadPrefixProof`].
    #[doc(hidden)]
    pub fn next_instances_with_prefix(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        prefix: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) {
        let id = (instances.as_ptr().addr(), instances.len());
        self.uploads.next = Some((paint, patched, id));
        self.uploads.next_prefix = prefix.map(|p| (p, id));
        crate::damaged::lock(&self.damage)
            .scratch
            .clear_pending_verified_prefix();
    }

    /// Cumulative telemetry for verified same-offset prefix skipping and shadow diffing.
    #[inline]
    pub fn upload_prefix_stats(&self) -> UploadPrefixStats {
        self.uploads.prefix_stats
    }

    /// Monotonic producer epoch for [`Self::upload_prefix_stats`].
    #[inline]
    pub fn upload_stats_epoch(&self) -> u64 {
        self.uploads.stats_epoch
    }

    /// Atomically returns and zeroes [`Self::upload_prefix_stats`].
    #[inline]
    pub fn take_upload_prefix_stats(&mut self) -> UploadPrefixStats {
        self.uploads.stats_epoch = next_upload_stats_epoch();
        std::mem::take(&mut self.uploads.prefix_stats)
    }

    /// Resets [`Self::upload_prefix_stats`] to zero.
    #[inline]
    pub fn reset_upload_prefix_stats(&mut self) {
        self.uploads.stats_epoch = next_upload_stats_epoch();
        self.uploads.prefix_stats = UploadPrefixStats::new();
    }

    /// Forces full bit-exact shadow comparison whenever a prefix/suffix skip fires.
    #[inline]
    pub fn set_strict_upload_prefix_check(&mut self, strict: bool) {
        self.uploads.strict_prefix_check = strict;
    }

    /// Returns the certified unchanged leading instance count `[0..skip_prefix)` shared between
    /// [`Self::last_instances`] and `instances` when `proof` matches the renderer's currently
    /// held UI shadow generation, or `0` otherwise.
    #[inline]
    pub fn damage_skip_prefix(
        &self,
        proof: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) -> usize {
        let id = (instances.as_ptr().addr(), instances.len());
        let Some(proof) = proof else {
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
            return 0;
        };
        let verified = match (&self.uploads.baseline, self.uploads.shadow_stamp.as_ref()) {
            (
                super::Baseline::Shadow {
                    instances: held,
                    held_paint,
                    ..
                },
                Some(stamp),
            ) if proof.prefix_len > 0
                && proof.base_stream_gen != 0
                && *held_paint == Some(proof.base_paint)
                && stamp.stream_gen == proof.base_stream_gen
                && held.len() == proof.base_len
                && proof.prefix_len <= instances.len().min(held.len())
                && proof.scale_bits == stamp.scale_bits
                && proof.paint_vp_bits == stamp.paint_vp_bits
                && proof.text_emit_key == stamp.text_emit_key =>
            {
                if cfg!(debug_assertions) || self.uploads.strict_prefix_check || proof.strict_verify
                {
                    assert_prefix_matches_shadow(instances, held, proof.prefix_len);
                    proof.prefix_len
                } else if check_release_boundary_guard(instances, held, proof.prefix_len).0 {
                    proof.prefix_len
                } else {
                    0
                }
            }
            _ => 0,
        };
        let base_gen = if verified > 0 {
            proof.base_stream_gen
        } else {
            0
        };
        crate::damaged::lock(&self.damage)
            .scratch
            .set_pending_verified_prefix(base_gen, proof.next_stream_gen, id, verified);
        verified
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_prefix_env(
        &self,
        target_viewport: (u32, u32),
        srgb_mode: (bool, bool, [u32; 2]),
        buffer_reallocated: bool,
        staging_lost: bool,
        unsubmitted_flush: bool,
        host_lost: bool,
        atlas_reset_or_rebound: bool,
        atlas_gen_before: u64,
    ) -> PrefixEnv {
        let has_surfaces = self.has_any_surfaces();
        let mut first_custom_layer_draw = usize::MAX;
        let mut last_custom_layer_draw_end = 0usize;
        let mut note_custom = |start: usize, end_excl: usize| {
            first_custom_layer_draw = first_custom_layer_draw.min(start);
            last_custom_layer_draw_end = last_custom_layer_draw_end.max(end_excl);
        };
        for l in &self.layers.plan {
            if l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.scroll_fade_blur.is_some()
                || l.drop_shadow.is_some()
            {
                note_custom(l.begin as usize, l.end as usize + 1);
            }
        }
        let mut note_idx = |idx: u32| note_custom(idx as usize, idx as usize + 1);
        let ly = &self.layers;
        for d in &ly.pending_shaders {
            note_idx(d.layer_instance);
        }
        for d in &ly.pending_masks {
            note_idx(d.layer_instance);
        }
        for d in &ly.pending_motion_blurs {
            note_idx(d.layer_instance);
        }
        for d in &ly.pending_scroll_fade_blurs {
            note_idx(d.layer_instance);
        }
        for d in &ly.pending_drop_shadows {
            note_idx(d.layer_instance);
        }
        for d in &ly.pending_backdrop_filters {
            note_idx(d.instance);
        }
        let baseline_has_effect_or_backdrop = !self.effects.is_empty() || self.backdrop_used;
        let baseline_nonlayered = !self.uploads.has_layers
            && !baseline_has_effect_or_backdrop
            && self.layers.plan_is_empty();
        PrefixEnv {
            device_key: self.device_key,
            buffer_gen: self.uploads.buffer_gen,
            buffer_size: self.instances.buffer().size(),
            buffer_capacity: self.instances.capacity(),
            buffer_reallocated,
            staging_lost,
            unsubmitted_flush,
            host_lost,
            atlas_reset_or_rebound,
            atlas_gen_before,
            atlas_resets: self.uploads.atlas_resets,
            atlas_binding_gen: self.layers.binding_generation(),
            atlas_page_count: self.atlas_pages.len(),
            lcd_frame: self.lcd_frame,
            image_epoch: self.layers.image_content_gen,
            target_viewport,
            srgb_mode,
            has_surfaces,
            first_custom_layer_draw,
            last_custom_layer_draw_end,
            baseline_nonlayered,
            baseline_has_effect_or_backdrop,
        }
    }

    pub(super) fn finalize_shadow_prefix_stamp(
        &mut self,
        installed_proof: Option<UploadPrefixProof>,
        target_viewport: (u32, u32),
        srgb_mode: (bool, bool, [u32; 2]),
    ) {
        crate::damaged::lock(&self.damage)
            .scratch
            .clear_pending_verified_prefix();
        let Some(proof) = installed_proof.filter(|p| {
            p.next_stream_gen != 0
                && matches!(self.uploads.baseline, super::Baseline::Shadow { .. })
        }) else {
            self.uploads.shadow_stamp = None;
            return;
        };
        let has_effect_or_backdrop = !self.effects.is_empty() || self.backdrop_used;
        let nonlayered = !self.uploads.has_layers
            && !has_effect_or_backdrop
            && self.layers.plan_is_empty()
            && !self.has_any_surfaces()
            && self.layers.pending_shaders.is_empty()
            && self.layers.pending_masks.is_empty()
            && self.layers.pending_motion_blurs.is_empty()
            && self.layers.pending_scroll_fade_blurs.is_empty()
            && self.layers.pending_drop_shadows.is_empty()
            && self.layers.pending_backdrop_filters.is_empty();
        self.uploads.shadow_stamp = Some(ShadowPrefixStamp {
            device_key: self.device_key,
            buffer_gen: self.uploads.buffer_gen,
            buffer_size: self.instances.buffer().size(),
            buffer_capacity: self.instances.capacity(),
            stream_gen: proof.next_stream_gen,
            atlas_resets: self.uploads.atlas_resets,
            atlas_binding_gen: self.layers.binding_generation(),
            atlas_page_count: self.atlas_pages.len(),
            atlas_content_gen: self.layers.atlas_content_gen,
            lcd_frame: self.lcd_frame,
            text_emit_key: proof.text_emit_key,
            image_epoch: self.layers.image_content_gen,
            scale_bits: proof.scale_bits,
            paint_vp_bits: proof.paint_vp_bits,
            target_viewport,
            srgb_mode,
            nonlayered,
            has_effect_or_backdrop,
        });
    }
}
