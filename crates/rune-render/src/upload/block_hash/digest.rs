//! Per-[`BLOCK`] content and batch-key digests, and the shadow-free diff that compares them.

use rune_staging::Staging;

use super::super::image_fast::{self, SpanImageScan};
use super::super::{INSTANCE_WORDS, Instance, Kind, RunKind};
use super::{BLOCK, DiffOutcome};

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
