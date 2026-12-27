//! Per-block content and batch-key digests and incremental instance-buffer diffing.
//!
//! Active UI frames stay in `Baseline::Shadow` (zero block hashing per frame; exact per-instance
//! spans and `Damage`/`arm_loop` baselines). When transitioning to visible idle rest or non-UI
//! uploads, replacing the `Vec<Instance>` (`128 B/instance`) CPU shadow with one 24-byte
//! [`BlockDigest`] per [`BLOCK`] (64) instances cuts retained tracking from multi-megabyte
//! shadows to a few kilobytes (`0.375 B/instance`) while preserving partial GPU uploads and
//! exact rebatch detection.

use bytemuck::Zeroable;
use rune_staging::Staging;

use super::image_fast::{self, SpanImageScan};
pub use super::state::HashesWake;
use super::{INSTANCE_WORDS, Instance, Kind, occlude};

mod classify;
mod digest;
#[cfg(test)]
mod flags_tests;

use classify::classify_patched_span_tracked;
pub(super) use classify::classify_shadow_span_tracked;
#[cfg(test)]
pub(super) use classify::classify_shadow_span_counted;
pub use classify::{classify_patched_span, classify_shadow_span};
#[cfg(test)]
pub(super) use digest::{BULK_DIRTY_MIN_BLOCKS, classify_block_flags, hash_block_batch_and_flags};
pub(super) use digest::{
    BLOCK_FLAG_BACKDROP_BLUR, BLOCK_FLAG_COMPACT_GLYPH, BLOCK_FLAG_LAYER, BLOCK_FLAG_MAY_OCCLUDE,
    BulkDirtyState, diff_with_hashes_spans,
};
pub use digest::{
    BlockDigest, diff_with_hashes, diff_with_hashes_with, digest_all, digest_block, hash_block_batch,
    hash_block_batch_and_images, hash_block_bytes,
};

/// Outcome of diffing `instances` against a live `Baseline::Shadow` or `write_patched_slots`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffOutcome {
    /// Whether `Renderer::batch` must rerun (`kind`, atlas page, `RunKind`, or length changed).
    pub rebatch: bool,
    /// Whether layer scope structure may have changed (length changed, no valid scope cache, or
    /// any slot transitioned into/out of `Kind::Layer`, `Kind::LayerEnd`, `Kind::Effect`, or
    /// `Kind::BackdropBlur`), requiring a full layer scan instead of scanning cached `top_scopes`.
    pub layer_structure_changed: bool,
    /// Whether `Occlusion` must be invalidated and rebuilt.
    pub invalidate_occlusion: bool,
    /// Whether any changed instance overlapped a cached top-level layer scope or touched a
    /// `Kind::Layer` / `Kind::LayerEnd` record (or length changed / no valid scope cache).
    pub layers_touched: bool,
    /// Contiguous instance spans written to the GPU buffer.
    pub uploaded_spans: u64,
    /// Total instances written to the GPU buffer.
    pub uploaded_instances: u64,
    /// Conservative lower bound on the first differing index from the prior shadow (exact on
    /// shadow diffs; minimum dirty slot index on `write_patched_slots`), proving `[0..fc)` unchanged.
    pub first_changed: Option<usize>,
}

impl DiffOutcome {
    /// Conservative outcome for non-shadow paths (`Baseline::Empty` / `Baseline::Hashes`).
    #[inline]
    pub const fn full(invalidate_occlusion: bool, rebatch: bool, uploaded_spans: u64, uploaded_instances: u64) -> Self {
        Self { rebatch, layer_structure_changed: true, invalidate_occlusion, layers_touched: true, uploaded_spans, uploaded_instances, first_changed: None }
    }
}

/// Per-consumer earliest dirty indices collected alongside [`DiffOutcome`] so `write_instances`
/// can resume batching, occlusion, and compact glyph packing past unrelated earlier mutations
/// (for example a root-quad resize at slot `0`) without altering [`DiffOutcome`]'s public layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::upload) struct ConsumerFirstDirty {
    /// Earliest slot where `params`, `RunKind`, or an `Effect`/`BackdropBlur` instance changed
    /// (or `shared` when `prev_len != new_len`).
    pub(in crate::upload) first_batch_changed: Option<usize>,
    /// Earliest slot where `!occlude::preserves_occlusion(old, new)` (or `shared` on length change,
    /// or `Some(0)` when the baseline occlusion map was already invalid).
    pub(in crate::upload) first_occ_changed: Option<usize>,
    /// Earliest slot `idx > 0` where `!occlude::preserves_occlusion(old, new)` (or `shared.max(1)`
    /// on length change, or `Some(1)` when invalid).
    pub(in crate::upload) first_occ_changed_after_zero: Option<usize>,
    /// Earliest slot altering compact glyph packing, skipping `Kind::Layer -> Kind::Layer` slots
    /// with unchanged `(layer_is_compact_inline, layer_blend_mode().is_normal())`.
    pub(in crate::upload) first_compact_changed: Option<usize>,
}

impl ConsumerFirstDirty {
    #[inline]
    pub(in crate::upload) fn new(occ_valid: bool, prev_len: usize, new_len: usize) -> Self {
        let shared = prev_len.min(new_len);
        let same_len = prev_len == new_len;
        Self {
            first_batch_changed: (!same_len).then_some(shared),
            first_occ_changed: if !occ_valid { Some(0) } else if !same_len { Some(shared) } else { None },
            first_occ_changed_after_zero: if !occ_valid { Some(1) } else if !same_len { Some(shared.max(1)) } else { None },
            first_compact_changed: (!same_len).then_some(shared),
        }
    }

    #[inline]
    pub(in crate::upload) fn needs_batch(&self, idx: usize) -> bool {
        self.first_batch_changed.is_none_or(|cur| idx < cur)
    }

    #[inline]
    pub(in crate::upload) fn needs_occ(&self, idx: usize) -> bool {
        self.first_occ_changed.is_none_or(|cur| idx < cur)
            || self.first_occ_changed_after_zero.is_none_or(|cur| idx.max(1) < cur)
    }

    #[inline]
    pub(in crate::upload) fn needs_compact(&self, idx: usize) -> bool {
        self.first_compact_changed.is_none_or(|cur| idx < cur)
    }

    #[inline]
    pub(in crate::upload) fn needs_any(&self, idx: usize) -> bool {
        self.needs_batch(idx) || self.needs_occ(idx) || self.needs_compact(idx)
    }

    #[inline]
    pub(in crate::upload) fn note_batch(&mut self, idx: usize) {
        self.first_batch_changed = Some(self.first_batch_changed.map_or(idx, |cur| cur.min(idx)));
    }

    #[inline]
    pub(in crate::upload) fn note_occ(&mut self, idx: usize) {
        self.first_occ_changed = Some(self.first_occ_changed.map_or(idx, |cur| cur.min(idx)));
        if idx > 0 {
            self.first_occ_changed_after_zero =
                Some(self.first_occ_changed_after_zero.map_or(idx, |cur| cur.min(idx)));
        }
    }

    #[inline]
    pub(in crate::upload) fn note_compact(&mut self, idx: usize) {
        self.first_compact_changed = Some(self.first_compact_changed.map_or(idx, |cur| cur.min(idx)));
    }
}

/// Whether `kind` participates in layer scope or compositor-effect boundaries.
#[inline]
const fn is_layer_structural_kind(kind: Option<Kind>) -> bool {
    matches!(kind, Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur))
}

/// Whether replacing `old` with `new` alters layer scope or effect/blur boundaries.
///
/// Same-kind classification changes (such as a `Kind::Rect` crossing `LARGE_IMAGE_MIN_AREA`
/// between `RunKind::Rect` and `RunKind::RectLarge`, or `Kind::Image` / `Kind::Glyph` fast-path
/// and LCD mode changes) still trigger draw-span rebatching without invalidating cached layer
/// scopes.
#[inline]
pub const fn changes_layer_structure(old: &Instance, new: &Instance) -> bool {
    old.params[1].to_bits() != new.params[1].to_bits()
        && (is_layer_structural_kind(old.kind()) || is_layer_structural_kind(new.kind()))
}

/// Returns `true` when `idx` falls inside any sorted, disjoint inclusive `(begin, end)` scope.
#[inline]
pub fn index_in_scopes(idx: u32, scopes: &[(u32, u32)]) -> bool {
    let pos = scopes.partition_point(|&(_, end)| end < idx);
    pos < scopes.len() && scopes[pos].0 <= idx
}

/// Quiet duration after the last UI upload before `Renderer::trim_unused` demotes
/// `Baseline::Shadow` (`128 B/instance`) to compact `Baseline::Hashes` (`24 B` / 64 instances).
pub const SHADOW_QUIET_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// Minimum `Baseline::Shadow` capacity (in instances) above which active-frame hysteresis shrinks
/// unused slack, matching `Damage::Scratch` (`SCRATCH_MIN_CAP`).
pub(super) const SHADOW_SHRINK_MIN_CAP: usize = 2_048;

/// Consecutive active UI frames with `len * 4 < capacity` (above [`SHADOW_SHRINK_MIN_CAP`])
/// required before shrinking an oversized `Baseline::Shadow` in place, matching `Damage::Scratch`.
pub(super) const SHADOW_SHRINK_FRAMES: u8 = 64;

/// Explicit CPU tracking state for what the GPU instance buffer currently holds.
///
/// Active UI frames stay in [`Baseline::Shadow`] (zero block hashing per frame; exact per-instance
/// spans and `Damage` / `arm_loop` baselines). Visible idle rest (`give_back(false)`), periodic
/// active trims (`trim_unused`) after `SHADOW_QUIET_AFTER` without a UI upload, UI baseline
/// invalidation, and non-UI uploads transition once to [`Baseline::Hashes`] (`24 B` per 64
/// instances, `0 B` `Vec<Instance>`) so subsequent frames still skip unchanged GPU blocks.
#[derive(Default)]
pub enum Baseline {
    /// GPU instance buffer contents are unknown (initial, forgotten, or hidden rest).
    #[default]
    Empty,
    /// Active UI frame: exact last-uploaded instances for `Damage` / `arm_loop`, zero hashing.
    Shadow {
        instances: Vec<Instance>,
        held_paint: Option<u64>,
        last_used: rune_core::time::Instant,
    },
    /// Compact per-64-instance digests of what the GPU instance buffer holds (`0 B` shadow).
    Hashes { digests: Vec<BlockDigest>, gpu_len: usize, wake: HashesWake },
}

impl Baseline {
    pub fn shadow(instances: Vec<Instance>, held_paint: Option<u64>) -> Self {
        Self::Shadow {
            instances,
            held_paint,
            last_used: rune_core::time::now(),
        }
    }

    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Shadow { instances, .. } => instances.capacity() * std::mem::size_of::<Instance>(),
            Self::Hashes { digests, .. } => digests.capacity() * std::mem::size_of::<BlockDigest>(),
        }
    }

    /// Transitions `Shadow` -> `Hashes` lazily (computing per-64-instance digests once and freeing
    /// the `Vec<Instance>` shadow); leaves `Empty` and `Hashes` intact.
    pub fn demote_to_hashes(&mut self) -> bool {
        if let Self::Shadow { instances, .. } = self {
            let gpu_len = instances.len();
            let digests = digest_all(instances);
            *self = Self::Hashes { digests, gpu_len, wake: HashesWake::Fresh };
            return true;
        }
        false
    }

    #[inline]
    pub fn shadow_instances(&self) -> Option<&[Instance]> {
        match self {
            Self::Shadow { instances, .. } => Some(&instances[..]),
            Self::Empty | Self::Hashes { .. } => None,
        }
    }

    pub fn shrink_digests(&mut self) -> bool {
        let Self::Hashes { digests, .. } = self else { return false };
        if digests.is_empty() {
            if digests.capacity() == 0 { return false; }
            *digests = Vec::new();
            return true;
        }
        let target = digests.len().max(16);
        if digests.capacity() <= target.saturating_add(target / 2) { return false; }
        digests.shrink_to(target);
        true
    }

    /// Shrinks active `Shadow` in place toward `min_capacity` (at least `instances.len()`),
    /// preserving live elements, `held_paint`, and `last_used`. Returns `true` when capacity
    /// strictly decreased.
    pub(super) fn shrink_shadow_to(&mut self, min_capacity: usize) -> bool {
        let Self::Shadow { instances, .. } = self else {
            return false;
        };
        let before = instances.capacity();
        let target = min_capacity.max(instances.len());
        if before <= target {
            return false;
        }
        instances.shrink_to(target);
        instances.capacity() < before
    }

    /// Shrinks active `Shadow`/`Hashes` during sustained drawing: frees empty vecs and trims
    /// shadow slack past 15% over `len.max(256)` down to 6.25% (`1.0625×`) warm headroom.
    pub fn shrink_if_oversized(&mut self) -> bool {
        let shadow_target = match self {
            Self::Shadow { instances, .. } if instances.is_empty() && instances.capacity() > 0 => {
                *instances = Vec::new();
                return true;
            }
            Self::Shadow { instances, .. } if !instances.is_empty() => {
                let target = instances.len().max(256);
                let max_cap = target.saturating_add(target.saturating_mul(3) / 20);
                (instances.capacity() > max_cap).then_some(target.saturating_add(target >> 4))
            }
            Self::Hashes { .. } => return self.shrink_digests(),
            _ => None,
        };
        shadow_target.is_some_and(|min_cap| self.shrink_shadow_to(min_cap))
    }

    /// Demotes `Shadow` -> `Hashes` when no UI upload has touched the shadow for at least
    /// [`SHADOW_QUIET_AFTER`], leaving active streaming or animating frames untouched.
    pub fn demote_if_quiet(&mut self, now: rune_core::time::Instant) -> bool {
        let quiet = matches!(
            self,
            Self::Shadow { last_used, .. } if now.saturating_duration_since(*last_used) >= SHADOW_QUIET_AFTER
        );
        quiet && self.demote_to_hashes()
    }

    pub fn diff_non_ui_with(
        &mut self,
        promoted: &mut Vec<Instance>,
        instances: &[Instance],
        batched: bool,
        write_span: impl FnMut(u64, &[u8]),
    ) -> DiffOutcome {
        self.demote_to_hashes();
        let (mut digests, prev_len) = match std::mem::take(self) {
            Self::Hashes { digests, gpu_len, .. } => (digests, gpu_len),
            Self::Empty => (Vec::new(), 0),
            Self::Shadow { .. } => unreachable!(),
        };
        let mut res = diff_with_hashes_with(&mut digests, promoted, instances, prev_len, write_span);
        if !batched { res.rebatch = true; }
        *self = Self::Hashes { digests, gpu_len: instances.len(), wake: HashesWake::Fresh };
        res
    }

    pub fn diff_non_ui(
        &mut self,
        buffer: &rune_gpu::Buffer,
        promoted: &mut Vec<Instance>,
        staging: &Staging,
        instances: &[Instance],
        batched: bool,
    ) -> DiffOutcome {
        self.diff_non_ui_with(promoted, instances, batched, |offset, bytes| {
            staging.write_buffer(buffer, offset, bytes);
        })
    }
}

/// Instances compared or hashed as one upload block (`64 * 128 B = 8 KiB`).
pub const BLOCK: usize = 64;

/// Maximum unchanged gap (in instances) bridged between two adjacent dirty shadow spans
/// (`8 * 128 B = 1 KiB`).
///
/// `Staging::write_batch` already amortizes staging-ring locking to once per frame, whereas
/// [`BLOCK`] (`64` instances, `8 KiB`) re-copied up to `8 KiB` of unchanged instances between
/// nearby dirty spans and bridged across unchanged `wide_skipped` compact-glyph runs.
pub const MAX_COALESCE_GAP: u32 = 8;

/// Returns `true` when `open` and `span` should coalesce into one dirty upload span.
///
/// Adjacent or overlapping spans (`span.start <= open.end`) always coalesce because there is no
/// clean gap between them. Strictly separated spans coalesce only when the gap length is at most
/// [`MAX_COALESCE_GAP`] and does not overlap any sorted, disjoint range in `wide_skipped`.
#[inline]
pub(in crate::upload) fn should_coalesce_shadow_span(
    open: &std::ops::Range<usize>,
    span: &std::ops::Range<usize>,
    wide_skipped: &[std::ops::Range<u32>],
) -> bool {
    if span.start <= open.end {
        return true;
    }
    span.start - open.end <= MAX_COALESCE_GAP as usize
        && !crate::draw::compact_glyph::span_overlaps_ranges(wide_skipped, &(open.end..span.start))
}

/// Whether two equally long instance lists hold the same bytes. Folds over words into one
/// accumulator per word of an instance, which vectorizes, at about half the cost of a `memcmp`.
/// Words are `u32`, `Instance`'s own alignment, so any list casts.
pub fn same(a: &[Instance], b: &[Instance]) -> bool {
    let words = |l| bytemuck::cast_slice::<Instance, [u32; INSTANCE_WORDS]>(l);
    let mut acc = [0u32; INSTANCE_WORDS];
    for (x, y) in words(a).iter().zip(words(b)) {
        for ((dst, &wx), &wy) in acc.iter_mut().zip(x).zip(y) { *dst |= wx ^ wy; }
    }
    acc.iter().fold(0, |s, w| s | w) == 0
}

/// Diffs `instances` against a live `Baseline::Shadow` with zero block hashing, emitting exact
/// `(byte_offset, bytes)` spans to `write_span`, updating `held`, and returning a [`DiffOutcome`]
/// tracking rebatch, occlusion, and layer-scope impact.
pub fn diff_with_shadow_with(
    held: &mut Vec<Instance>,
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    write_span: impl FnMut(u64, &[u8]),
) -> DiffOutcome {
    diff_with_shadow_from_with(held, scratch, instances, occ_valid, layer_scopes, 0, write_span).0
}

/// Like [`diff_with_shadow_with`], skipping block and slot comparisons over a certified unchanged
/// same-offset prefix `[0..skip_prefix)` (clamped to `instances.len().min(held.len())`) and
/// returning `(outcome, compared_instances)`.
pub fn diff_with_shadow_from_with(
    held: &mut Vec<Instance>, scratch: &mut Vec<Instance>, instances: &[Instance],
    occ_valid: bool, layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize,
    mut write_span: impl FnMut(u64, &[u8]),
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, false, layer_scopes, skip_prefix, 0, &[], None, &mut |span, scan| {
        image_fast::write_promoted_with_scan_dyn(scratch, span.start, &instances[span], scan, &mut write_span);
    })
}

/// Pure shadow-diff engine parameterized over unpromoted `(start_index, slice)` spans for
/// deterministic CPU equivalence testing alongside [`diff_with_shadow_from_with`].
pub fn diff_shadow_with(
    held: &mut Vec<Instance>, instances: &[Instance], occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize,
    mut emit_span: impl FnMut(usize, &[Instance]),
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, false, layer_scopes, skip_prefix, 0, &[], None, &mut |span, _| {
        emit_span(span.start, &instances[span]);
    })
}

/// Like [`diff_shadow_with`], also skipping a certified unchanged same-offset trailing suffix
/// `[len - skip_suffix .. len)` when `instances.len() == held.len()`.
#[allow(clippy::too_many_arguments)]
pub fn diff_shadow_with_edges(
    held: &mut Vec<Instance>, instances: &[Instance], occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize, skip_suffix: usize,
    mut emit_span: impl FnMut(usize, &[Instance]),
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, false, layer_scopes, skip_prefix, skip_suffix, &[], None, &mut |span, _| {
        emit_span(span.start, &instances[span]);
    })
}

/// Like [`diff_with_shadow`], skipping block and slot comparisons over a certified unchanged
/// same-offset prefix `[0..skip_prefix)` and returning `(outcome, compared_instances)`.
#[allow(clippy::too_many_arguments)]
pub fn diff_with_shadow_from(
    buffer: &rune_gpu::Buffer, held: &mut Vec<Instance>, scratch: &mut Vec<Instance>, staging: &Staging,
    instances: &[Instance], occ_valid: bool, layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize,
) -> (DiffOutcome, u64) {
    diff_with_shadow_from_with(held, scratch, instances, occ_valid, layer_scopes, skip_prefix, |off, bytes| {
        staging.write_buffer(buffer, off, bytes);
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn diff_with_shadow_from_occ_spans(
    held: &mut Vec<Instance>, instances: &[Instance], occ_valid: bool, occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize, skip_suffix: usize,
    wide_skipped: &[std::ops::Range<u32>],
    tracked: &mut ConsumerFirstDirty,
    mut flush_span: impl FnMut(std::ops::Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, occ_empty_valid, layer_scopes, skip_prefix, skip_suffix, wide_skipped, Some(tracked), &mut flush_span)
}

/// Diffs `instances` against a live `Baseline::Shadow` with zero block hashing, writing exact
/// changed spans, updating `held`, and returning a [`DiffOutcome`] tracking rebatch, occlusion,
/// and layer-scope impact.
pub fn diff_with_shadow(
    buffer: &rune_gpu::Buffer, held: &mut Vec<Instance>, scratch: &mut Vec<Instance>, staging: &Staging,
    instances: &[Instance], occ_valid: bool, layer_scopes: Option<&[(u32, u32)]>,
) -> DiffOutcome {
    diff_with_shadow_from(buffer, held, scratch, staging, instances, occ_valid, layer_scopes, 0).0
}

#[inline]
fn note_first_changed(fc: usize, prev_len: usize, held: &[Instance], instances: &[Instance], outcome: &mut DiffOutcome, keep_empty_occ: &mut bool) {
    if outcome.first_changed.is_none() {
        outcome.first_changed = Some(fc);
        if *keep_empty_occ
            && (held[fc..prev_len].iter().any(occlude::tail_breaks_empty_occlusion)
                || instances[fc..].iter().any(occlude::tail_breaks_empty_occlusion))
        {
            *keep_empty_occ = false;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_shadow_spans_from(
    held: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    skip_prefix: usize,
    skip_suffix: usize,
    wide_skipped: &[std::ops::Range<u32>],
    mut tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    let prev_len = held.len();
    let shared = instances.len().min(prev_len);
    let prefix = skip_prefix.min(shared);
    let same_len = instances.len() == prev_len;
    let suffix = if same_len {
        skip_suffix.min(shared - prefix)
    } else {
        0
    };
    let scan_end = shared - suffix;
    let mut outcome = DiffOutcome {
        rebatch: !same_len,
        layer_structure_changed: !same_len || layer_scopes.is_none(),
        invalidate_occlusion: !same_len || !occ_valid,
        layers_touched: !same_len || layer_scopes.is_none(),
        uploaded_spans: 0,
        uploaded_instances: 0,
        first_changed: None,
    };
    let scopes = layer_scopes.unwrap_or(&[]);
    let mut keep_empty_occ = occ_empty_valid;
    let mut open: Option<std::ops::Range<usize>> = None;
    let mut compared = 0u64;

    let mut scan_subblock = |sub_start: usize, end: usize, compared: &mut u64| {
        if sub_start >= end {
            return;
        }
        *compared += 1;
        let first = if !same(&instances[sub_start..=sub_start], &held[sub_start..=sub_start]) {
            sub_start
        } else if sub_start + 1 >= end {
            return;
        } else {
            *compared += (end - (sub_start + 1)) as u64;
            if same(&instances[sub_start + 1..end], &held[sub_start + 1..end]) {
                return;
            }
            (sub_start + 1..end)
                .find(|&i| { *compared += 1; !same(&instances[i..=i], &held[i..=i]) })
                .unwrap_or(sub_start + 1)
        };
        let last = (first + 1..end)
            .rfind(|&i| { *compared += 1; !same(&instances[i..=i], &held[i..=i]) })
            .map_or(first + 1, |i| i + 1);
        note_first_changed(first, prev_len, held, instances, &mut outcome, &mut keep_empty_occ);
        join_shadow_span(held, instances, &mut open, first..last, wide_skipped, scopes, &mut outcome, compared, tracked.as_deref_mut(), flush_span);
    };

    if prefix < scan_end {
        let aligned_block = (prefix / BLOCK) * BLOCK;
        let first_full_block = if prefix > aligned_block {
            let block_end = (aligned_block + BLOCK).min(scan_end);
            scan_subblock(prefix, block_end, &mut compared);
            aligned_block + BLOCK
        } else {
            aligned_block
        };
        for start in (first_full_block..scan_end).step_by(BLOCK) {
            scan_subblock(start, (start + BLOCK).min(scan_end), &mut compared);
        }
    }
    if !same_len {
        note_first_changed(shared, prev_len, held, instances, &mut outcome, &mut keep_empty_occ);
    }
    held.resize(instances.len(), Instance::zeroed());
    if instances.len() > shared {
        join_shadow_span(held, instances, &mut open, shared..instances.len(), wide_skipped, scopes, &mut outcome, &mut compared, tracked.as_deref_mut(), flush_span);
    }
    if let Some(span) = open {
        write_shadow_span(held, instances, span, scopes, &mut outcome, &mut compared, tracked, flush_span);
    }
    if keep_empty_occ {
        outcome.invalidate_occlusion = false;
    }
    (outcome, compared)
}

/// Emits only `patched` (ascending) loop-only slots against `held` to `write_span` with zero block
/// hashing, updating `held` and returning a [`DiffOutcome`].
pub fn write_patched_slots_with(
    held: &mut [Instance],
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    patched: &[u32],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    mut write_span: impl FnMut(u64, &[u8]),
) -> DiffOutcome {
    write_patched_slots_dyn(held, scratch, instances, patched, occ_valid, layer_scopes, None, &mut write_span)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_patched_slots_tracked(
    held: &mut [Instance],
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    patched: &[u32],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    tracked: &mut ConsumerFirstDirty,
    mut write_span: impl FnMut(u64, &[u8]),
) -> DiffOutcome {
    write_patched_slots_dyn(held, scratch, instances, patched, occ_valid, layer_scopes, Some(tracked), &mut write_span)
}

#[allow(clippy::too_many_arguments)]
fn write_patched_slots_dyn(
    held: &mut [Instance],
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    patched: &[u32],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    mut tracked: Option<&mut ConsumerFirstDirty>,
    write_span: &mut dyn FnMut(u64, &[u8]),
) -> DiffOutcome {
    debug_assert!(
        {
            let sorted = patched.is_sorted();
            held.iter().zip(instances).enumerate().all(|(n, (h, i))| {
                let s = n as u32;
                (if sorted { patched.binary_search(&s).is_ok() } else { patched.contains(&s) })
                    || same(std::slice::from_ref(h), std::slice::from_ref(i))
            })
        },
        "a loop-only frame changed an instance that isn't one of its slots"
    );
    let mut outcome = DiffOutcome {
        rebatch: false,
        layer_structure_changed: layer_scopes.is_none(),
        invalidate_occlusion: !occ_valid,
        layers_touched: layer_scopes.is_none(),
        uploaded_spans: 0,
        uploaded_instances: 0,
        first_changed: None,
    };
    let scopes = layer_scopes.unwrap_or(&[]);
    let shared = instances.len().min(held.len());
    let mut k = 0;
    while k < patched.len() {
        let start = patched[k] as usize;
        let Some(mut end) = start.checked_add(1) else {
            k += 1;
            continue;
        };
        let mut overflow = false;
        while k + 1 < patched.len() && patched[k + 1] as usize == end {
            k += 1;
            if let Some(next_end) = end.checked_add(1) {
                end = next_end;
            } else {
                overflow = true;
                break;
            }
        }
        k += 1;
        if overflow || end > shared || same(&instances[start..end], &held[start..end]) {
            continue;
        }
        outcome.first_changed = Some(outcome.first_changed.map_or(start, |prev| prev.min(start)));
        let scan = classify_patched_span_tracked(held, instances, start, end, scopes, &mut outcome, tracked.as_deref_mut());
        held[start..end].copy_from_slice(&instances[start..end]);
        outcome.uploaded_spans += 1;
        outcome.uploaded_instances += (end - start) as u64;
        image_fast::write_promoted_with_scan_dyn(scratch, start, &instances[start..end], scan, write_span);
    }
    outcome
}

/// Writes only `patched` (ascending) loop-only slots against `held` with zero block hashing,
/// updating `held` and returning a [`DiffOutcome`].
#[allow(clippy::too_many_arguments)]
pub fn write_patched_slots(
    buffer: &rune_gpu::Buffer,
    held: &mut [Instance],
    scratch: &mut Vec<Instance>,
    staging: &Staging,
    instances: &[Instance],
    patched: &[u32],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
) -> DiffOutcome {
    write_patched_slots_with(held, scratch, instances, patched, occ_valid, layer_scopes, |offset, bytes| {
        staging.write_buffer(buffer, offset, bytes);
    })
}

#[allow(clippy::too_many_arguments)]
fn join_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    open: &mut Option<std::ops::Range<usize>>,
    span: std::ops::Range<usize>,
    wide_skipped: &[std::ops::Range<u32>],
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
    tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) {
    match open {
        Some(o) if should_coalesce_shadow_span(o, &span, wide_skipped) => {
            o.end = o.end.max(span.end);
        }
        _ => {
            if let Some(o) = open.replace(span) {
                write_shadow_span(held, instances, o, scopes, outcome, compared, tracked, flush_span);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
    tracked: Option<&mut ConsumerFirstDirty>,
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) {
    let scan = classify_shadow_span_tracked(held, instances, span.clone(), scopes, outcome, compared, tracked);
    held[span.clone()].copy_from_slice(&instances[span.clone()]);
    outcome.uploaded_spans += 1;
    outcome.uploaded_instances += span.len() as u64;
    flush_span(span, scan);
}

#[cfg(test)]
pub(super) fn diff_shadow_with_occ(
    held: &mut Vec<Instance>,
    instances: &[Instance],
    occ_valid: bool,
    occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    skip_prefix: usize,
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, occ_empty_valid, layer_scopes, skip_prefix, 0, &[], None, &mut |_, _| {})
}
