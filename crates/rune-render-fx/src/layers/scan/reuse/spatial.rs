//! Per-slot spatial dependency mask and 4-hop `fade_parent` hashing for isolated layer reuse.

#![forbid(unsafe_code)]

use crate::{MAX_SPATIAL_NODES, SpatialNode, hash_bits};

pub(super) type SpatialMask = [u64; 4];
pub(super) const EMPTY_MASK: SpatialMask = [0; 4];
const MAX_CHAIN_HOPS: usize = 4;

const _: () = {
    assert!(MAX_SPATIAL_NODES == 256);
    assert!(std::mem::size_of::<SpatialNode>() == 48);
    assert!(std::mem::align_of::<SpatialNode>() == 4);
};

#[inline]
pub(super) const fn is_empty(mask: &SpatialMask) -> bool {
    (mask[0] | mask[1] | mask[2] | mask[3]) == 0
}

/// Records `raw_sid` and up to 4 `fade_parent` hops (`(meta >> 8) & 0xFF`, matching WGSL
/// `eval_spatial`) into `mask`. Returns `false` if any visited slot lies outside `active` or
/// `MAX_SPATIAL_NODES`. Already-set slots are still walked up to 4 hops so a shorter path
/// starting at an earlier-seen ancestor cannot miss a node beyond a prior 4-hop cutoff.
#[inline]
pub(super) fn record_chain(raw_sid: u16, active: &[SpatialNode], mask: &mut SpatialMask) -> bool {
    let mut cur = usize::from(raw_sid);
    if cur == 0 { return true; }
    let limit = active.len().min(MAX_SPATIAL_NODES);
    for _ in 0..MAX_CHAIN_HOPS {
        if cur >= limit { return false; }
        mask[cur >> 6] |= 1u64 << (cur & 63);
        let parent = ((active[cur].meta >> 8) & 0xFF) as usize;
        if parent == 0 { break; }
        cur = parent;
    }
    true
}

#[inline]
fn for_each_slot(mask: &SpatialMask, mut f: impl FnMut(usize)) {
    for (word_idx, &word) in mask.iter().enumerate() {
        let (mut bits, base) = (word, word_idx << 6);
        while bits != 0 {
            f(base + bits.trailing_zeros() as usize);
            bits &= bits - 1;
        }
    }
}

/// Non-zero fold of `(sid, slot_gens[sid])` across every set bit in `mask` (`0` when empty).
#[inline]
pub(super) fn hash_slot_gens(mask: &SpatialMask, slot_gens: &[u32; MAX_SPATIAL_NODES]) -> u32 {
    if is_empty(mask) { return 0; }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for_each_slot(mask, |sid| {
        h = ((h ^ (sid as u64)).wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(slot_gens[sid]))
            .wrapping_mul(0x0000_0100_0000_01b3);
    });
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    ((h ^ (h >> 32)) as u32).max(1)
}

/// Mixes `opening_sid` and each distinct referenced [`SpatialNode`]'s raw 48-byte words into
/// `(h1, h2)` in ascending slot order, returning [`hash_slot_gens`].
pub(super) fn mix_and_hash(
    opening_sid: u16, mask: &SpatialMask, active: &[SpatialNode],
    slot_gens: &[u32; MAX_SPATIAL_NODES], h1: &mut u64, h2: &mut u64,
) -> u32 {
    if opening_sid == 0 && is_empty(mask) { return 0; }
    hash_bits::mix_words(h1, h2, &[u32::from(opening_sid)]);
    for_each_slot(mask, |sid| {
        hash_bits::mix_words(h1, h2, &[sid as u32]);
        hash_bits::mix_words(h1, h2, bytemuck::cast_slice::<SpatialNode, u32>(std::slice::from_ref(&active[sid])));
    });
    hash_slot_gens(mask, slot_gens)
}

/// Returns `true` when `t` recorded spatial dependencies whose `slot_gen` fold no longer matches
/// `rendered_sig` (`O(1)` when `rendered_spatial_mask` is empty).
#[inline]
pub(crate) fn target_spatial_stale(renderer: &crate::Renderer, t: &crate::layers::Target) -> bool {
    !is_empty(&t.rendered_spatial_mask)
        && t.rendered_sig.is_none_or(|sig| {
            sig.spatial_hash != hash_slot_gens(&t.rendered_spatial_mask, renderer.spatial_slot_gens())
        })
}
