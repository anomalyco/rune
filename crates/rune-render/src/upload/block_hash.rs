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
use super::{INSTANCE_WORDS, Instance, Kind, RunKind, occlude};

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
    /// shadow diffs; first dirty span start on `write_patched_slots`), proving `[0..fc)` unchanged.
    pub first_changed: Option<usize>,
}

impl DiffOutcome {
    /// Conservative outcome for non-shadow paths (`Baseline::Empty` / `Baseline::Hashes`).
    #[inline]
    pub const fn full(invalidate_occlusion: bool, rebatch: bool, uploaded_spans: u64, uploaded_instances: u64) -> Self {
        Self { rebatch, layer_structure_changed: true, invalidate_occlusion, layers_touched: true, uploaded_spans, uploaded_instances, first_changed: None }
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
#[cfg(not(target_arch = "wasm32"))]
pub const SHADOW_QUIET_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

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
        #[cfg(not(target_arch = "wasm32"))]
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
            #[cfg(not(target_arch = "wasm32"))]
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

    #[cfg(not(target_arch = "wasm32"))]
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

    /// Shrinks active `Shadow`/`Hashes` during sustained drawing: frees empty vecs and trims
    /// shadow slack past `max(50%, 256)` over `len.max(256)` down to 25% warm headroom.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shrink_if_oversized(&mut self) -> bool {
        match self {
            Self::Shadow { instances, .. } if instances.is_empty() && instances.capacity() > 0 => { *instances = Vec::new(); true }
            Self::Shadow { instances, .. } if !instances.is_empty() => {
                let target = instances.len().max(256);
                if instances.capacity() <= target.saturating_add((target / 2).max(256)) { return false; }
                instances.shrink_to(target.saturating_add(target / 4));
                true
            }
            Self::Hashes { .. } => self.shrink_digests(),
            _ => false,
        }
    }

    /// Demotes `Shadow` -> `Hashes` when no UI upload has touched the shadow for at least
    /// [`SHADOW_QUIET_AFTER`], leaving active streaming or animating frames untouched.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn demote_if_quiet(&mut self, now: rune_core::time::Instant) -> bool {
        let quiet = matches!(
            self,
            Self::Shadow { last_used, .. } if now.saturating_duration_since(*last_used) >= SHADOW_QUIET_AFTER
        );
        quiet && self.demote_to_hashes()
    }

    pub fn diff_non_ui(
        &mut self,
        buffer: &wgpu::Buffer,
        promoted: &mut Vec<Instance>,
        staging: &Staging,
        instances: &[Instance],
        batched: bool,
    ) -> DiffOutcome {
        self.demote_to_hashes();
        let (mut digests, prev_len) = match std::mem::take(self) {
            Self::Hashes { digests, gpu_len, .. } => (digests, gpu_len),
            Self::Empty => (Vec::new(), 0),
            Self::Shadow { .. } => unreachable!(),
        };
        let mut res = diff_with_hashes(buffer, &mut digests, promoted, staging, instances, prev_len);
        if !batched { res.rebatch = true; }
        *self = Self::Hashes { digests, gpu_len: instances.len(), wake: HashesWake::Fresh };
        res
    }
}

/// Instances compared or hashed as one upload block (`64 * 128 B = 8 KiB`).
pub const BLOCK: usize = 64;

/// 128-bit content hash plus 64-bit batch-key hash for one [`BLOCK`]-sized slice of instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockDigest {
    /// 128-bit digest of the block's raw bytes and length.
    pub bytes: [u64; 2],
    /// 64-bit digest of the block's batch-relevant fields (`kind`, bound atlas page, LCD glyph flag).
    pub batch: u64,
}

impl BlockDigest {
    pub const ZERO: Self = Self { bytes: [0, 0], batch: 0 };
}

const _: () = {
    assert!(std::mem::size_of::<BlockDigest>() == 24);
    assert!(INSTANCE_WORDS % 4 == 0);
};

#[inline]
fn mix64(mut x: u64, k: u64) -> u64 {
    x = x.wrapping_mul(k);
    x ^ (x >> 31)
}

/// 128-bit content digest over `block`'s raw bytes and length.
///
/// Reads `u32` words (matching `Instance`'s 4-byte alignment) so any validly aligned
/// `&[Instance]` hashes with zero `unsafe`.
pub fn hash_block_bytes(block: &[Instance]) -> [u64; 2] {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    const K2: u64 = 0x94D0_49BB_1331_11EB;
    const K3: u64 = 0xA076_1D64_78BD_642F;

    let len = block.len() as u64;
    let mut h0 = len.wrapping_mul(K0) ^ 0x243F_6A88_85A3_08D3;
    let mut h1 = len.wrapping_mul(K1) ^ 0x1319_8A2E_0370_7344;

    let words = bytemuck::cast_slice::<Instance, [u32; INSTANCE_WORDS]>(block);
    for inst in words {
        for &[a, b, c, d] in inst.as_chunks::<4>().0 {
            let w0 = u64::from(a) | (u64::from(b) << 32);
            let w1 = u64::from(c) | (u64::from(d) << 32);
            h0 = mix64(h0 ^ w0.wrapping_mul(K2), K0).rotate_left(27).wrapping_add(h1);
            h1 = mix64(h1 ^ w1.wrapping_mul(K3), K1).rotate_left(31).wrapping_add(h0);
        }
    }

    h0 = mix64(h0 ^ h1.rotate_left(29), K2);
    h1 = mix64(h1 ^ h0.rotate_left(33), K3);
    [h0, h1]
}

/// Computes the 64-bit batch-key digest for `block` while simultaneously recording the exact
/// promotable 1:1 `Kind::Image` bounds in the same pass (zero extra work on non-image records).
pub fn hash_block_batch_and_images(block: &[Instance]) -> (u64, SpanImageScan) {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    const K2: u64 = 0x94D0_49BB_1331_11EB;

    let mut h = (block.len() as u64).wrapping_mul(K0) ^ 0x517C_C1B7_2722_0A95;
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, inst) in block.iter().enumerate() {
        let kind_bits = inst.params[1].to_bits();
        let (page_bits, mode_bits) = match inst.kind() {
            Some(Kind::Rect) => (0u32, RunKind::of(inst) as u32),
            Some(Kind::Image) => {
                if image_fast::is_promotable_unit_image(inst) {
                    scan.record_promotable(offset);
                }
                (inst.params[0].to_bits(), RunKind::of(inst) as u32)
            }
            Some(Kind::Glyph) => (inst.params[2].to_bits(), RunKind::of(inst) as u32),
            _ => (0u32, 0u32),
        };
        let packed = u64::from(kind_bits) | (u64::from(page_bits) << 32);
        h = mix64(h ^ packed.wrapping_mul(K1) ^ u64::from(mode_bits).wrapping_mul(K2), K0).rotate_left(19);
    }
    (mix64(h, K2), scan)
}

/// 64-bit digest of the fields `Renderer::batch` inspects (`kind`, bound image/glyph atlas page,
/// and LCD glyph pipeline mode). Changes to position, colour, clip, or grayscale glyph rotation
/// leave this digest unchanged so existing draw batches stay valid.
pub fn hash_block_batch(block: &[Instance]) -> u64 {
    hash_block_batch_and_images(block).0
}

#[inline]
pub fn digest_block(block: &[Instance]) -> BlockDigest {
    BlockDigest { bytes: hash_block_bytes(block), batch: hash_block_batch(block) }
}

/// Computes exact-capacity per-[`BLOCK`] digests once when transitioning out of `Baseline::Shadow`.
pub fn digest_all(instances: &[Instance]) -> Vec<BlockDigest> {
    instances.chunks(BLOCK).map(digest_block).collect()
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
    diff_shadow_spans_from(held, instances, occ_valid, false, layer_scopes, skip_prefix, &mut |span, scan| {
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
    diff_shadow_spans_from(held, instances, occ_valid, false, layer_scopes, skip_prefix, &mut |span, _| {
        emit_span(span.start, &instances[span]);
    })
}

/// Like [`diff_with_shadow`], skipping block and slot comparisons over a certified unchanged
/// same-offset prefix `[0..skip_prefix)` and returning `(outcome, compared_instances)`.
#[allow(clippy::too_many_arguments)]
pub fn diff_with_shadow_from(
    buffer: &wgpu::Buffer, held: &mut Vec<Instance>, scratch: &mut Vec<Instance>, staging: &Staging,
    instances: &[Instance], occ_valid: bool, layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize,
) -> (DiffOutcome, u64) {
    diff_with_shadow_from_with(held, scratch, instances, occ_valid, layer_scopes, skip_prefix, |off, bytes| {
        staging.write_buffer(buffer, off, bytes);
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn diff_with_shadow_from_occ_spans(
    held: &mut Vec<Instance>, instances: &[Instance], occ_valid: bool, occ_empty_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>, skip_prefix: usize,
    mut flush_span: impl FnMut(std::ops::Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    diff_shadow_spans_from(held, instances, occ_valid, occ_empty_valid, layer_scopes, skip_prefix, &mut flush_span)
}

/// Diffs `instances` against a live `Baseline::Shadow` with zero block hashing, writing exact
/// changed spans, updating `held`, and returning a [`DiffOutcome`] tracking rebatch, occlusion,
/// and layer-scope impact.
pub fn diff_with_shadow(
    buffer: &wgpu::Buffer, held: &mut Vec<Instance>, scratch: &mut Vec<Instance>, staging: &Staging,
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
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) -> (DiffOutcome, u64) {
    let prev_len = held.len();
    let shared = instances.len().min(prev_len);
    let prefix = skip_prefix.min(shared);
    let same_len = instances.len() == prev_len;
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
        join_shadow_span(held, instances, &mut open, first..last, scopes, &mut outcome, compared, flush_span);
    };

    let aligned_block = (prefix / BLOCK) * BLOCK;
    let first_full_block = if prefix > aligned_block {
        let block_end = (aligned_block + BLOCK).min(shared);
        scan_subblock(prefix, block_end, &mut compared);
        aligned_block + BLOCK
    } else {
        aligned_block
    };
    for start in (first_full_block..shared).step_by(BLOCK) {
        scan_subblock(start, (start + BLOCK).min(shared), &mut compared);
    }
    if !same_len {
        note_first_changed(shared, prev_len, held, instances, &mut outcome, &mut keep_empty_occ);
    }
    held.resize(instances.len(), Instance::zeroed());
    if instances.len() > shared {
        join_shadow_span(held, instances, &mut open, shared..instances.len(), scopes, &mut outcome, &mut compared, flush_span);
    }
    if let Some(span) = open {
        write_shadow_span(held, instances, span, scopes, &mut outcome, &mut compared, flush_span);
    }
    if keep_empty_occ {
        outcome.invalidate_occlusion = false;
    }
    (outcome, compared)
}

/// Diffs `instances` purely via per-[`BLOCK`] `hashes` (zero `Vec<Instance>` shadow), emitting
/// only changed blocks (merging contiguous changed blocks) to `write_span` and returning a
/// conservative [`DiffOutcome`].
pub fn diff_with_hashes_with(
    hashes: &mut Vec<BlockDigest>,
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    prev_gpu_len: usize,
    mut write_span: impl FnMut(u64, &[u8]),
) -> DiffOutcome {
    diff_with_hashes_dyn(hashes, scratch, instances, prev_gpu_len, &mut write_span)
}

fn diff_with_hashes_dyn(
    hashes: &mut Vec<BlockDigest>,
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    prev_gpu_len: usize,
    write_span: &mut dyn FnMut(u64, &[u8]),
) -> DiffOutcome {
    let new_blocks = instances.len().div_ceil(BLOCK);
    let mut rebatch = instances.len() != prev_gpu_len;
    let mut changed = rebatch;
    let (mut spans, mut written) = (0u64, 0u64);
    let shared_blocks = new_blocks.min(hashes.len());
    hashes.resize(new_blocks, BlockDigest::ZERO);
    let mut open: Option<(std::ops::Range<usize>, SpanImageScan)> = None;
    for (b, (block, slot)) in instances.chunks(BLOCK).zip(hashes.iter_mut()).enumerate() {
        let start = b * BLOCK;
        let end = start + block.len();
        let bytes_hash = hash_block_bytes(block);
        if b < shared_blocks && slot.bytes == bytes_hash {
            if let Some((span, scan)) = open.take() {
                spans += 1;
                written += span.len() as u64;
                image_fast::write_promoted_with_scan_dyn(scratch, span.start, &instances[span], scan, write_span);
            }
            continue;
        }
        let (batch_hash, block_scan) = hash_block_batch_and_images(block);
        if b >= shared_blocks || slot.batch != batch_hash { rebatch = true; }
        *slot = BlockDigest { bytes: bytes_hash, batch: batch_hash };
        changed = true;
        match &mut open {
            Some((o, scan)) if o.end == start => {
                scan.merge_shifted(o.len(), block_scan);
                o.end = end;
            }
            _ => {
                if let Some((span, scan)) = open.replace((start..end, block_scan)) {
                    spans += 1;
                    written += span.len() as u64;
                    image_fast::write_promoted_with_scan_dyn(scratch, span.start, &instances[span], scan, write_span);
                }
            }
        }
    }
    if let Some((span, scan)) = open {
        spans += 1;
        written += span.len() as u64;
        image_fast::write_promoted_with_scan_dyn(scratch, span.start, &instances[span], scan, write_span);
    }
    DiffOutcome::full(changed, rebatch, spans, written)
}

/// Diffs `instances` purely via per-[`BLOCK`] `hashes` (zero `Vec<Instance>` shadow), writing only
/// changed blocks (merging contiguous changed blocks) and returning a conservative [`DiffOutcome`].
pub fn diff_with_hashes(
    buffer: &wgpu::Buffer,
    hashes: &mut Vec<BlockDigest>,
    scratch: &mut Vec<Instance>,
    staging: &Staging,
    instances: &[Instance],
    prev_gpu_len: usize,
) -> DiffOutcome {
    diff_with_hashes_with(hashes, scratch, instances, prev_gpu_len, |offset, bytes| {
        staging.write_buffer(buffer, offset, bytes);
    })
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
    write_patched_slots_dyn(held, scratch, instances, patched, occ_valid, layer_scopes, &mut write_span)
}

fn write_patched_slots_dyn(
    held: &mut [Instance],
    scratch: &mut Vec<Instance>,
    instances: &[Instance],
    patched: &[u32],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    write_span: &mut dyn FnMut(u64, &[u8]),
) -> DiffOutcome {
    debug_assert!(
        held.iter().zip(instances).enumerate().all(|(n, (h, i))| patched.binary_search(&(n as u32)).is_ok() || same(std::slice::from_ref(h), std::slice::from_ref(i))),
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
    let mut k = 0;
    while k < patched.len() {
        let start = patched[k] as usize;
        let mut end = start + 1;
        while k + 1 < patched.len() && patched[k + 1] as usize == end { k += 1; end += 1; }
        k += 1;
        if end > instances.len() || same(&instances[start..end], &held[start..end]) { continue; }
        if outcome.first_changed.is_none() { outcome.first_changed = Some(start); }
        let scan = classify_patched_span(held, instances, start, end, scopes, &mut outcome);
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
    buffer: &wgpu::Buffer,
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

#[inline]
const fn all_outcome_flags_set(outcome: &DiffOutcome) -> bool {
    outcome.invalidate_occlusion
        && outcome.layers_touched
        && outcome.rebatch
        && outcome.layer_structure_changed
}

/// Walks a dirty patched span `start..end` to update `outcome` flags while simultaneously
/// classifying promotable 1:1 `Kind::Image` instances. Preserves the early exit once all four
/// flags are set, returning [`SpanImageScan::Unknown`] or [`SpanImageScan::Prefix`].
pub fn classify_patched_span(
    held: &[Instance],
    instances: &[Instance],
    start: usize,
    end: usize,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
) -> SpanImageScan {
    if all_outcome_flags_set(outcome) {
        return SpanImageScan::Unknown;
    }
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[start..end].iter().zip(&instances[start..end]).enumerate() {
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        if !outcome.rebatch && (
            h.params[1] != i.params[1]
                || (i.kind() == Some(Kind::Image) && h.params[0] != i.params[0])
                || (i.kind() == Some(Kind::Glyph) && h.params[2] != i.params[2])
                || (matches!(i.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph)) && RunKind::of(h) != RunKind::of(i))
        ) {
            outcome.rebatch = true;
        }
        if outcome.invalidate_occlusion && outcome.layers_touched {
            if outcome.rebatch && outcome.layer_structure_changed {
                return scan.truncated_at(offset);
            }
            scan.observe(offset, i);
            continue;
        }
        scan.observe(offset, i);
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot((start + offset) as u32, h, i, scopes, outcome);
    }
    scan
}

/// Walks a dirty shadow span to update `outcome` flags while simultaneously classifying promotable
/// 1:1 `Kind::Image` instances. Preserves the early exit once all four flags are set, returning
/// [`SpanImageScan::Unknown`] or [`SpanImageScan::Prefix`].
pub fn classify_shadow_span(
    held: &[Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
) -> SpanImageScan {
    let mut ignored = 0u64;
    classify_shadow_span_counted(held, instances, span, scopes, outcome, &mut ignored)
}

fn classify_shadow_span_counted(
    held: &[Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
) -> SpanImageScan {
    if all_outcome_flags_set(outcome) {
        return SpanImageScan::Unknown;
    }
    let params = |i: &Instance| bytemuck::cast::<[f32; 4], u128>(i.params);
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, (h, i)) in held[span.clone()].iter().zip(&instances[span.clone()]).enumerate() {
        if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
            outcome.layer_structure_changed = true;
        }
        if !outcome.rebatch
            && (params(h) != params(i)
                || (matches!(i.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph)) && RunKind::of(h) != RunKind::of(i)))
        {
            outcome.rebatch = true;
        }
        if outcome.invalidate_occlusion && outcome.layers_touched {
            if outcome.rebatch && outcome.layer_structure_changed {
                return scan.truncated_at(offset);
            }
            scan.observe(offset, i);
            continue;
        }
        scan.observe(offset, i);
        *compared += 1;
        if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
            continue;
        }
        note_changed_slot((span.start + offset) as u32, h, i, scopes, outcome);
    }
    scan
}

#[inline]
fn note_changed_slot(idx: u32, old: &Instance, new: &Instance, scopes: &[(u32, u32)], outcome: &mut DiffOutcome) {
    if !outcome.invalidate_occlusion && !occlude::preserves_occlusion(old, new) {
        outcome.invalidate_occlusion = true;
    }
    if !outcome.layers_touched
        && (matches!(old.kind(), Some(Kind::Layer | Kind::LayerEnd))
            || matches!(new.kind(), Some(Kind::Layer | Kind::LayerEnd))
            || index_in_scopes(idx, scopes))
    {
        outcome.layers_touched = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn join_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    open: &mut Option<std::ops::Range<usize>>,
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) {
    match open {
        Some(o) if span.start <= o.end + BLOCK => o.end = span.end,
        _ => {
            if let Some(o) = open.replace(span) {
                write_shadow_span(held, instances, o, scopes, outcome, compared, flush_span);
            }
        }
    }
}

fn write_shadow_span(
    held: &mut [Instance],
    instances: &[Instance],
    span: std::ops::Range<usize>,
    scopes: &[(u32, u32)],
    outcome: &mut DiffOutcome,
    compared: &mut u64,
    flush_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) {
    let scan = classify_shadow_span_counted(held, instances, span.clone(), scopes, outcome, compared);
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
    diff_shadow_spans_from(held, instances, occ_valid, occ_empty_valid, layer_scopes, skip_prefix, &mut |_, _| {})
}
