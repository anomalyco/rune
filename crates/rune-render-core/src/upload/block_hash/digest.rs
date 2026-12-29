//! Per-[`BLOCK`] content and batch-key digests, and the shadow-free diff that compares them.

use rune_staging::Staging;

use super::super::image_fast::{self, SpanImageScan};
use super::super::{Instance, Kind, RunKind, occlude};
use super::{BLOCK, DiffOutcome};

/// Per-block presence bit: block contains at least one `Kind::Layer` instance.
pub(in crate::upload) const BLOCK_FLAG_LAYER: u8 = 1 << 0;
/// Per-block presence bit: block contains at least one `Kind::BackdropBlur` instance.
pub(in crate::upload) const BLOCK_FLAG_BACKDROP_BLUR: u8 = 1 << 1;
/// Per-block presence bit: block contains at least one `Kind::Glyph` instance (conservative
/// superset of `has_compact_glyph_candidate` so cross-block glyph runs are never missed).
pub(in crate::upload) const BLOCK_FLAG_COMPACT_GLYPH: u8 = 1 << 2;
/// Per-block presence bit: block contains a potential opaque `Kind::Rect` occluder
/// (`fill[3] == 1.0`, `w > 0.0`, `h > 0.0`, `w * h >= MIN_OCCLUDER_AREA`) or a non-inline
/// `Kind::Layer` marker (conservative superset of `occlude::tail_breaks_empty_occlusion`).
pub(in crate::upload) const BLOCK_FLAG_MAY_OCCLUDE: u8 = 1 << 3;

/// Minimum block count (`4 * 64 = 256` instances) required before adaptive bulk-dirty bypass skips
/// per-block content hashing (ensures the 2-block liveness probe hashes `<= 50%`).
pub(in crate::upload) const BULK_DIRTY_MIN_BLOCKS: usize = 4;
/// Consecutive frames with `> 50%` dirty blocks required before bypassing per-block hashing.
pub(in crate::upload) const BULK_DIRTY_THRESHOLD: u8 = 2;
/// Maximum consecutive bypassed frames before forcing one full re-hash frame so even edits
/// touching only the two probed blocks return to incremental diffing.
const BULK_DIRTY_MAX_BYPASS: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BulkDirtyProbe {
    blocks: usize,
    first: [u64; 2],
    mid: [u64; 2],
}

/// Adaptive state tracking sustained bulk-dirty (`> 50%` dirty blocks) `Baseline::Hashes` frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::upload) struct BulkDirtyState {
    streak: u8,
    bypassed: u8,
    probe: Option<BulkDirtyProbe>,
}

impl BulkDirtyState {
    /// Clears the bulk-dirty streak, bypass counter, and stored liveness probe.
    #[inline]
    pub(in crate::upload) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Result of diffing `instances` against `Baseline::Hashes` with parallel per-block flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::upload) struct HashDiffResult {
    pub(in crate::upload) outcome: DiffOutcome,
    /// Bitwise OR of `BLOCK_FLAG_*` across all live blocks in `instances`.
    pub(in crate::upload) frame_flags: u8,
}

/// 128-bit content hash plus 64-bit batch-key hash for one [`BLOCK`]-sized slice of instances.
///
/// Tightly packed at 24 bytes (zero padding); per-block `BLOCK_FLAG_*` bits live in a parallel
/// `Vec<u8>` on `Uploads` (`1 B` / block) rather than widening this struct to 32 bytes.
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
    assert!(std::mem::size_of::<Instance>() % 32 == 0);
};

#[inline(always)]
fn rect_may_occlude_flag(inst: &Instance) -> u8 {
    let [_, _, w, h] = inst.rect;
    if inst.fill[3] == 1.0 && w > 0.0 && h > 0.0 && w * h >= occlude::MIN_OCCLUDER_AREA {
        BLOCK_FLAG_MAY_OCCLUDE
    } else {
        0
    }
}

#[inline(always)]
fn layer_block_flag(inst: &Instance) -> u8 {
    if occlude::is_pure_inline_layer_marker(inst) {
        BLOCK_FLAG_LAYER
    } else {
        BLOCK_FLAG_LAYER | BLOCK_FLAG_MAY_OCCLUDE
    }
}

#[inline(always)]
fn instance_block_flag(inst: &Instance) -> u8 {
    match inst.kind() {
        Some(Kind::Rect) => rect_may_occlude_flag(inst),
        Some(Kind::Glyph) => BLOCK_FLAG_COMPACT_GLYPH,
        Some(Kind::Layer) => layer_block_flag(inst),
        Some(Kind::BackdropBlur) => BLOCK_FLAG_BACKDROP_BLUR,
        _ => 0,
    }
}

/// Computes the `BLOCK_FLAG_*` bitmask for a single block (used only to backfill flags when an
/// unchanged block hits a digest created without parallel flags, such as after idle demotion).
#[inline]
pub(in crate::upload) fn classify_block_flags(block: &[Instance]) -> u8 {
    let mut flags = 0u8;
    for inst in block {
        flags |= instance_block_flag(inst);
    }
    flags
}

/// Single-pass classification of frame-wide `BLOCK_FLAG_*` and promotable 1:1 `Kind::Image` bounds
/// used when adaptive bulk-dirty bypass skips per-block content hashing.
fn scan_all_flags_and_images(instances: &[Instance]) -> (u8, SpanImageScan) {
    let mut flags = 0u8;
    let mut scan = SpanImageScan::ProvenNone;
    for (offset, inst) in instances.iter().enumerate() {
        match inst.kind() {
            Some(Kind::Rect) => flags |= rect_may_occlude_flag(inst),
            Some(Kind::Image) => {
                if image_fast::is_promotable_unit_image(inst) {
                    scan.record_promotable(offset);
                }
            }
            Some(Kind::Glyph) => flags |= BLOCK_FLAG_COMPACT_GLYPH,
            Some(Kind::Layer) => flags |= layer_block_flag(inst),
            Some(Kind::BackdropBlur) => flags |= BLOCK_FLAG_BACKDROP_BLUR,
            _ => {}
        }
    }
    (flags, scan)
}

#[inline]
fn mix64(mut x: u64, k: u64) -> u64 {
    x = x.wrapping_mul(k);
    x ^ (x >> 31)
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// 128-bit content digest over `block`'s raw bytes and length.
///
/// Casts to 1-byte-aligned `[u8; 32]` chunks (`size_of::<Instance>() == 128`, 4-byte aligned) and
/// accumulates four independent `u64` multiply-xor-rotate lanes with zero `unsafe`.
pub fn hash_block_bytes(block: &[Instance]) -> [u64; 2] {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    const K2: u64 = 0x94D0_49BB_1331_11EB;
    const K3: u64 = 0xA076_1D64_78BD_642F;

    let len = block.len() as u64;
    let mut h0 = len.wrapping_mul(K0) ^ 0x243F_6A88_85A3_08D3;
    let mut h1 = len.wrapping_mul(K1) ^ 0x1319_8A2E_0370_7344;
    let mut h2 = len.wrapping_mul(K2) ^ 0xA409_3822_299F_31D0;
    let mut h3 = len.wrapping_mul(K3) ^ 0x082E_FA98_EC4E_6C89;

    for chunk in bytemuck::cast_slice::<Instance, [u8; 32]>(block) {
        let &[b0, b1, b2, b3] = bytemuck::cast_ref::<[u8; 32], [[u8; 8]; 4]>(chunk);
        h0 = (h0 ^ u64::from_ne_bytes(b0)).wrapping_mul(K0).rotate_left(27);
        h1 = (h1 ^ u64::from_ne_bytes(b1)).wrapping_mul(K1).rotate_left(31);
        h2 = (h2 ^ u64::from_ne_bytes(b2)).wrapping_mul(K2).rotate_left(29);
        h3 = (h3 ^ u64::from_ne_bytes(b3)).wrapping_mul(K3).rotate_left(33);
    }

    let m0 = splitmix64(h0);
    let m1 = splitmix64(h1);
    let m2 = splitmix64(h2);
    let m3 = splitmix64(h3);
    let lo = splitmix64(
        m0 ^ m1.rotate_left(17) ^ m2.rotate_left(31) ^ m3.rotate_left(47) ^ len.wrapping_mul(K2),
    );
    let hi = splitmix64(
        m0.wrapping_add(m1.rotate_left(13))
            .wrapping_add(m2.rotate_left(29))
            .wrapping_add(m3.rotate_left(43))
            ^ lo
            ^ len.wrapping_mul(K3),
    );
    [lo, hi]
}

/// Computes the 64-bit batch-key digest, exact promotable 1:1 `Kind::Image` bounds, and
/// `BLOCK_FLAG_*` bitmask for `block` in a single pass.
pub(in crate::upload) fn hash_block_batch_and_flags(block: &[Instance]) -> (u64, SpanImageScan, u8) {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    const K2: u64 = 0x94D0_49BB_1331_11EB;

    let mut h = (block.len() as u64).wrapping_mul(K0) ^ 0x517C_C1B7_2722_0A95;
    let mut scan = SpanImageScan::ProvenNone;
    let mut flags = 0u8;
    for (offset, inst) in block.iter().enumerate() {
        let kind_bits = inst.params[1].to_bits();
        let (page_bits, mode_bits) = match inst.kind() {
            Some(Kind::Rect) => {
                flags |= rect_may_occlude_flag(inst);
                (0u32, RunKind::of(inst) as u32)
            }
            Some(Kind::Image) => {
                if image_fast::is_promotable_unit_image(inst) {
                    scan.record_promotable(offset);
                }
                (inst.params[0].to_bits(), RunKind::of(inst) as u32)
            }
            Some(Kind::Glyph) => {
                flags |= BLOCK_FLAG_COMPACT_GLYPH;
                (inst.params[2].to_bits(), RunKind::of(inst) as u32)
            }
            Some(Kind::Gradient) => (0u32, RunKind::of(inst) as u32),
            Some(Kind::Layer) => {
                flags |= layer_block_flag(inst);
                (0u32, 0u32)
            }
            Some(Kind::BackdropBlur) => {
                flags |= BLOCK_FLAG_BACKDROP_BLUR;
                (0u32, 0u32)
            }
            _ => (0u32, 0u32),
        };
        let packed = u64::from(kind_bits) | (u64::from(page_bits) << 32);
        h = mix64(h ^ packed.wrapping_mul(K1) ^ u64::from(mode_bits).wrapping_mul(K2), K0)
            .rotate_left(19);
    }
    (mix64(h, K2), scan, flags)
}

/// Computes the 64-bit batch-key digest for `block` while simultaneously recording the exact
/// promotable 1:1 `Kind::Image` bounds in the same pass (zero extra work on non-image records).
#[inline]
pub fn hash_block_batch_and_images(block: &[Instance]) -> (u64, SpanImageScan) {
    let (batch, scan, _) = hash_block_batch_and_flags(block);
    (batch, scan)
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
    diff_with_hashes_spans_dyn(hashes, None, None, instances, prev_gpu_len, &mut |span, scan| {
        image_fast::write_promoted_with_scan_dyn(
            scratch,
            span.start,
            &instances[span],
            scan,
            &mut write_span,
        );
    })
    .outcome
}

/// Diffs `instances` against `hashes` while updating parallel per-block `flags` and optional
/// adaptive bulk-dirty bypass state, emitting merged dirty `(Range<usize>, SpanImageScan)` spans.
pub(in crate::upload) fn diff_with_hashes_spans(
    hashes: &mut Vec<BlockDigest>,
    flags: &mut Vec<u8>,
    bulk_dirty: Option<&mut BulkDirtyState>,
    instances: &[Instance],
    prev_gpu_len: usize,
    mut emit_span: impl FnMut(std::ops::Range<usize>, SpanImageScan),
) -> HashDiffResult {
    diff_with_hashes_spans_dyn(hashes, Some(flags), bulk_dirty, instances, prev_gpu_len, &mut emit_span)
}

fn diff_with_hashes_spans_dyn(
    hashes: &mut Vec<BlockDigest>,
    mut flags: Option<&mut Vec<u8>>,
    mut bulk_dirty: Option<&mut BulkDirtyState>,
    instances: &[Instance],
    prev_gpu_len: usize,
    emit_span: &mut dyn FnMut(std::ops::Range<usize>, SpanImageScan),
) -> HashDiffResult {
    let new_blocks = instances.len().div_ceil(BLOCK);
    if let Some(bulk) = bulk_dirty.as_deref_mut()
        && bulk.streak >= BULK_DIRTY_THRESHOLD
        && bulk.bypassed < BULK_DIRTY_MAX_BYPASS
        && instances.len() == prev_gpu_len
        && new_blocks >= BULK_DIRTY_MIN_BLOCKS
        && let Some(probe) = bulk.probe
        && probe.blocks == new_blocks
    {
        let h_first = hash_block_bytes(&instances[..BLOCK]);
        if h_first != probe.first {
            let mid_start = (new_blocks / 2) * BLOCK;
            let mid_end = (mid_start + BLOCK).min(instances.len());
            let h_mid = hash_block_bytes(&instances[mid_start..mid_end]);
            if h_mid != probe.mid {
                bulk.bypassed = bulk.bypassed.saturating_add(1);
                bulk.probe = Some(BulkDirtyProbe { blocks: new_blocks, first: h_first, mid: h_mid });
                hashes.clear();
                if let Some(f) = flags.as_deref_mut() {
                    f.clear();
                }
                let (frame_flags, scan) = scan_all_flags_and_images(instances);
                emit_span(0..instances.len(), scan);
                return HashDiffResult {
                    outcome: DiffOutcome::full(true, true, 1, instances.len() as u64),
                    frame_flags,
                };
            }
        }
        bulk.reset();
    }

    let mut rebatch = instances.len() != prev_gpu_len;
    let mut changed = rebatch;
    let (mut spans, mut written) = (0u64, 0u64);
    let shared_blocks = new_blocks.min(hashes.len());
    let prev_flags_len = match flags.as_deref() {
        Some(f) if f.len() == hashes.len() => shared_blocks,
        _ => 0,
    };
    hashes.resize(new_blocks, BlockDigest::ZERO);
    let flag_slice: &mut [u8] = match flags {
        Some(f) => {
            f.resize(new_blocks, 0);
            f.as_mut_slice()
        }
        None => &mut [],
    };
    let mut frame_flags = 0u8;
    let mut dirty_blocks = 0usize;
    let mut first_changed: Option<usize> = None;
    let mut open: Option<(std::ops::Range<usize>, SpanImageScan)> = None;
    for (b, (block, slot)) in instances.chunks(BLOCK).zip(hashes.iter_mut()).enumerate() {
        let start = b * BLOCK;
        let end = start + block.len();
        let bytes_hash = hash_block_bytes(block);
        if b < shared_blocks && slot.bytes == bytes_hash {
            if let Some(flag_slot) = flag_slice.get_mut(b) {
                if b >= prev_flags_len {
                    *flag_slot = classify_block_flags(block);
                }
                frame_flags |= *flag_slot;
            }
            if let Some((span, scan)) = open.take() {
                spans += 1;
                written += span.len() as u64;
                emit_span(span, scan);
            }
            continue;
        }
        if first_changed.is_none() {
            first_changed = Some(start);
        }
        let (batch_hash, block_scan, block_flags) = hash_block_batch_and_flags(block);
        if b >= shared_blocks || slot.batch != batch_hash {
            rebatch = true;
        }
        *slot = BlockDigest { bytes: bytes_hash, batch: batch_hash };
        if let Some(flag_slot) = flag_slice.get_mut(b) {
            *flag_slot = block_flags;
        }
        frame_flags |= block_flags;
        dirty_blocks += 1;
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
                    emit_span(span, scan);
                }
            }
        }
    }
    if let Some((span, scan)) = open {
        spans += 1;
        written += span.len() as u64;
        emit_span(span, scan);
    }
    if let Some(bulk) = bulk_dirty {
        if shared_blocks >= BULK_DIRTY_MIN_BLOCKS && dirty_blocks * 2 > new_blocks {
            bulk.streak = bulk.streak.saturating_add(1).min(BULK_DIRTY_THRESHOLD);
            bulk.bypassed = 0;
            bulk.probe = (bulk.streak >= BULK_DIRTY_THRESHOLD).then(|| BulkDirtyProbe {
                blocks: new_blocks,
                first: hashes[0].bytes,
                mid: hashes[new_blocks / 2].bytes,
            });
        } else {
            bulk.reset();
        }
    }
    let shared = instances.len().min(prev_gpu_len);
    let mut outcome = DiffOutcome::full(changed, rebatch, spans, written);
    outcome.first_changed = first_changed
        .map(|fc| fc.min(shared))
        .or_else(|| (instances.len() != prev_gpu_len).then_some(shared));
    HashDiffResult { outcome, frame_flags }
}

/// Diffs `instances` purely via per-[`BLOCK`] `hashes` (zero `Vec<Instance>` shadow), writing only
/// changed blocks (merging contiguous changed blocks) and returning a conservative [`DiffOutcome`].
pub fn diff_with_hashes(
    buffer: &rune_gpu::Buffer,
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
