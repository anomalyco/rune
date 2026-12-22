//! Reverse-scanned scroll-background safety mask and draw-chunk lookup helpers.

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use rune_paint::{Instance, MAX_SPATIAL_NODES, SpatialNode};
use rune_runtime::runtime::paint::damage_emit::{
    EMPTY_LOCAL_BOUNDS, UNBOUNDED_LOCAL_BOUNDS, bg_safe_set, exact_int_clip,
    try_chunk_world_rect, vp_to_size,
};
use rune_runtime::runtime::paint::spatial::{DrawChunk, PrevDrawChunk, SpatialEntry};

use super::{OPEN_EDGE, accumulate_inst_local_bounds, is_flat_rect_base};

const MAX_BG_INSPECT_INSTANCES: usize = 1024;
const HASH_K0: u64 = 0x9e37_79b9_7f4a_7c15;
const HASH_K1: u64 = 0x517c_c1b7_2722_0a95;
const ID_SET_INLINE: usize = 256;
const ID_SET_INLINE_MAX: usize = ID_SET_INLINE / 2;
const PREV_INLINE: usize = 256;
const PREV_INLINE_MAX: usize = PREV_INLINE / 2;
const PREV_LINEAR_MAX: usize = 8;
const PREV_BUILD_AFTER_MISSES: u8 = 2;

#[inline(always)] const fn mix_u64(x: u64) -> u64 { let h = (x ^ (x >> 30)).wrapping_mul(HASH_K0); h ^ (h >> 32) }
#[inline(always)] const fn prev_key_hash(chunk_id: u64, sid: u16, len: usize) -> usize {
    mix_u64(chunk_id ^ (len as u64).wrapping_mul(HASH_K1) ^ (sid as u64)) as usize
}
#[inline(always)] fn is_int_f32(v: f32) -> bool { v.is_finite() && v.trunc() == v }

/// Stack-first open-addressed `u64` set for unique `DrawChunk::chunk_id` assignment (`0` sentinel
/// tracked via `has_zero`; spills to the heap only once `128` distinct non-zero IDs are stored).
pub(super) struct ChunkIdSet { inline: [u64; ID_SET_INLINE], heap: Vec<u64>, len: usize, has_zero: bool }

impl ChunkIdSet {
    #[inline] pub(super) const fn new() -> Self {
        Self { inline: [0; ID_SET_INLINE], heap: Vec::new(), len: 0, has_zero: false }
    }
    #[inline] pub(super) fn claim(&mut self, mut id: u64) -> u64 {
        while !self.insert(id) { id = id.wrapping_add(1).max(1); }
        id
    }
    #[inline] fn insert(&mut self, id: u64) -> bool {
        if id == 0 {
            if self.has_zero { return false; }
            self.has_zero = true;
            return true;
        }
        if self.heap.is_empty() {
            if self.len < ID_SET_INLINE_MAX { return insert_u64_slot(&mut self.inline, id, &mut self.len); }
            self.grow(ID_SET_INLINE * 2);
        } else if self.len.saturating_mul(2) >= self.heap.len() {
            self.grow(self.heap.len() * 2);
        }
        insert_u64_slot(&mut self.heap, id, &mut self.len)
    }
    #[cold] #[inline(never)] fn grow(&mut self, new_cap: usize) {
        let mut next = vec![0u64; new_cap];
        let mut next_len = 0usize;
        let src: &[u64] = if self.heap.is_empty() { &self.inline } else { &self.heap };
        for &v in src { if v != 0 { insert_u64_slot(&mut next, v, &mut next_len); } }
        (self.heap, self.len) = (next, next_len);
    }
}

#[inline] fn insert_u64_slot(table: &mut [u64], id: u64, len: &mut usize) -> bool {
    let mask = table.len() - 1;
    let mut idx = (mix_u64(id) as usize) & mask;
    loop {
        let slot = &mut table[idx];
        if *slot == 0 { *slot = id; *len += 1; return true; }
        if *slot == id { return false; }
        idx = (idx + 1) & mask;
    }
}

/// Lazy open-addressed index over `prev_draw_chunks` keyed by `(chunk_id, spatial_id, len)`.
/// Inserted in ascending `prev` index order without deletion so linear probing preserves exact
/// `prev.iter().find` first-match order on duplicate keys.
pub(super) struct PrevChunkIndex { inline: [u8; PREV_INLINE], heap: Vec<usize>, misses: u8, built: bool }

impl PrevChunkIndex {
    #[inline] pub(super) const fn new() -> Self {
        Self { inline: [0; PREV_INLINE], heap: Vec::new(), misses: 0, built: false }
    }
    #[inline] pub(super) fn find_revision(
        &mut self, prev: &[PrevDrawChunk], ci: usize, chunk_id: u64, sid: u16, len: usize, digest: [u64; 2],
    ) -> Option<u64> {
        let is_match = |p: &PrevDrawChunk| {
            p.chunk_id == chunk_id && p.spatial_id == sid && p.len == len && p.digest == digest
        };
        if let Some(p) = prev.get(ci) && is_match(p) { return Some(p.revision); }
        if !self.built {
            if prev.len() <= PREV_LINEAR_MAX || self.misses < PREV_BUILD_AFTER_MISSES {
                self.misses = self.misses.saturating_add(1);
                return prev.iter().find(|p| is_match(*p)).map(|p| p.revision);
            }
            self.build(prev);
        }
        probe_prev(prev, prev_key_hash(chunk_id, sid, len), &self.inline, &self.heap, is_match)
    }
    #[cold] #[inline(never)] fn build(&mut self, prev: &[PrevDrawChunk]) {
        self.built = true;
        if prev.len() <= PREV_INLINE_MAX {
            for (i, p) in prev.iter().enumerate() {
                let mut idx = prev_key_hash(p.chunk_id, p.spatial_id, p.len) & (PREV_INLINE - 1);
                while self.inline[idx] != 0 { idx = (idx + 1) & (PREV_INLINE - 1); }
                self.inline[idx] = (i + 1) as u8;
            }
            return;
        }
        let cap = prev.len().saturating_mul(2).next_power_of_two();
        let (mut heap, mask) = (vec![0usize; cap], cap - 1);
        for (i, p) in prev.iter().enumerate() {
            let mut idx = prev_key_hash(p.chunk_id, p.spatial_id, p.len) & mask;
            while heap[idx] != 0 { idx = (idx + 1) & mask; }
            heap[idx] = i + 1;
        }
        self.heap = heap;
    }
}

#[inline] fn probe_prev(
    prev: &[PrevDrawChunk], hash: usize, inline: &[u8; PREV_INLINE], heap: &[usize],
    is_match: impl Fn(&PrevDrawChunk) -> bool,
) -> Option<u64> {
    if heap.is_empty() {
        let mut idx = hash & (PREV_INLINE - 1);
        while inline[idx] != 0 {
            let p = &prev[usize::from(inline[idx] - 1)];
            if is_match(p) { return Some(p.revision); }
            idx = (idx + 1) & (PREV_INLINE - 1);
        }
        return None;
    }
    let (mask, mut idx) = (heap.len() - 1, hash & (heap.len() - 1));
    while heap[idx] != 0 {
        let p = &prev[heap[idx] - 1];
        if is_match(p) { return Some(p.revision); }
        idx = (idx + 1) & mask;
    }
    None
}

/// Finds `prev[i]` with `start == src` (`src < usize::MAX`). `rebuild_spatial_draw_chunks_inner`
/// emits strictly ascending `start` values (`len >= 1`), while `LoopSpatialPatch::finish` may
/// overwrite invalidated slots with `start = usize::MAX`.
#[inline] pub(super) fn find_prev_by_start(prev: &[PrevDrawChunk], src: usize) -> Option<&PrevDrawChunk> {
    if src == usize::MAX { return None; }
    let (mut lo, mut hi) = (0usize, prev.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut probe = mid;
        while probe < hi && prev[probe].start == usize::MAX { probe += 1; }
        if probe == hi { hi = mid; continue; }
        match prev[probe].start.cmp(&src) {
            Ordering::Less => lo = probe + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(&prev[probe]),
        }
    }
    None
}

#[inline] fn is_uniform_cover_rect(inst: &Instance, target: [f32; 4]) -> bool {
    if !is_flat_rect_base(inst) || !inst.fill.iter().all(|v| v.is_finite()) || inst.clip.iter().any(|v| v.is_nan()) {
        return false;
    }
    let edge_ok = |lo: f32, hi: f32, t0: f32, t1: f32| {
        let lo_ok = if lo <= -OPEN_EDGE { true } else if is_int_f32(lo) { lo <= t0 } else { lo + 1.0 <= t0 };
        let hi_ok = if hi >= OPEN_EDGE { true } else if is_int_f32(hi) { hi >= t1 } else { hi - 1.0 >= t1 };
        lo_ok && hi_ok
    };
    let [rx, ry, rw, rh] = inst.rect;
    edge_ok(rx, rx + rw, target[0], target[2]) && edge_ok(ry, ry + rh, target[1], target[3])
        && edge_ok(inst.clip[0], inst.clip[2], target[0], target[2])
        && edge_ok(inst.clip[1], inst.clip[3], target[1], target[3])
}

#[inline] fn is_disjoint_i32(b: [i32; 4], t: [i32; 4]) -> bool {
    b != UNBOUNDED_LOCAL_BOUNDS
        && (b[2] <= b[0] || b[3] <= b[1] || b[2] <= t[0] || b[0] >= t[2] || b[3] <= t[1] || b[1] >= t[3])
}

fn is_scroll_bg_safe(instances: &[Instance], prefix: &[DrawChunk], nodes: &[SpatialNode], size: (u32, u32), clip_u: [u32; 4]) -> bool {
    let target = [clip_u[0] as f32, clip_u[1] as f32, clip_u[2] as f32, clip_u[3] as f32];
    let target_i = [clip_u[0] as i32, clip_u[1] as i32, clip_u[2] as i32, clip_u[3] as i32];
    let mut inspected = 0usize;
    for ch in prefix.iter().rev() {
        if ch.spatial_id != 0 {
            let overlaps = nodes.get(usize::from(ch.spatial_id))
                .and_then(|n| try_chunk_world_rect(ch.local_bounds, n, size))
                .is_none_or(|opt| opt.is_some_and(|b| b[0] < clip_u[2] && clip_u[0] < b[2] && b[1] < clip_u[3] && clip_u[1] < b[3]));
            if overlaps { return false; }
            continue;
        }
        if is_disjoint_i32(ch.local_bounds, target_i) { continue; }
        for inst in instances[ch.range.clone()].iter().rev() {
            inspected += 1;
            if inspected > MAX_BG_INSPECT_INSTANCES { return false; }
            if is_uniform_cover_rect(inst, target) {
                if inst.fill[3] >= 1.0 { return true; }
            } else {
                let mut b = EMPTY_LOCAL_BOUNDS;
                accumulate_inst_local_bounds(&mut b, inst);
                if !is_disjoint_i32(b, target_i) { return false; }
            }
        }
    }
    true
}

const _: () = assert!(MAX_SPATIAL_NODES <= 256);

/// Maps each spatial slot `s` in `0..entries.len().min(MAX_SPATIAL_NODES)` to its owning root
/// scrollport (`1 <= owner < entries.len()`, `is_scroll()`, `parent == 0`), or `0` when unowned
/// (`512 B` stack, `0 B` heap).
///
/// `Scroll` entries inherit only through contiguous `Scroll` ancestors with `parent < s`
/// (rejecting non-preorder/cyclic `parent >= s` as `0`, matching `SpatialTree::push_entry`'s
/// pre-order invariant and `LoopSpatialPatch::finish`). `Sticky` and `RigidTranslate` entries
/// belong solely to a direct root-scroll parent, never a nested scrollport or non-scroll node.
pub(super) fn build_root_scroll_owners(entries: &[SpatialEntry]) -> [u16; MAX_SPATIAL_NODES] {
    let mut owners = [0u16; MAX_SPATIAL_NODES];
    let len = entries.len().min(MAX_SPATIAL_NODES);
    for (s, entry) in entries[..len].iter().enumerate().skip(1) {
        let p = usize::from(entry.parent);
        if entry.is_scroll() {
            if p == 0 {
                owners[s] = s as u16;
            } else if p < s && entries[p].is_scroll() {
                owners[s] = owners[p];
            }
        } else if (entry.is_sticky() || entry.is_rigid_translate())
            && p != 0
            && p < len
            && entries[p].is_scroll()
            && entries[p].parent == 0
        {
            owners[s] = entry.parent;
        }
    }
    owners
}

pub(super) fn compute_scroll_bg_safe_mask(instances: &[Instance], chunks: &[DrawChunk], entries: &[SpatialEntry], nodes: &[SpatialNode], vp: [f32; 4]) -> [u64; 4] {
    let mut mask = [0u64; 4];
    let Some(size) = vp_to_size(vp) else { return mask; };
    let len = entries.len().min(nodes.len()).min(MAX_SPATIAL_NODES);
    let (mut first_own, mut remaining) = ([0usize; MAX_SPATIAL_NODES], 0usize);
    for sid in 1..len {
        if entries[sid].is_scroll() && entries[sid].parent == 0 && exact_int_clip(nodes[sid].clip, size).is_some() {
            first_own[sid] = usize::MAX;
            remaining += 1;
        }
    }
    if remaining == 0 { return mask; }
    let owners = build_root_scroll_owners(&entries[..len]);
    for (ci, ch) in chunks.iter().enumerate() {
        let csid = usize::from(ch.spatial_id);
        if csid >= len { continue; }
        let owner = usize::from(owners[csid]);
        if owner != 0 && first_own[owner] == usize::MAX {
            first_own[owner] = ci;
            remaining -= 1;
            if remaining == 0 { break; }
        }
    }
    for sid in 1..len {
        if !entries[sid].is_scroll() || entries[sid].parent != 0 { continue; }
        let Some(clip_u) = exact_int_clip(nodes[sid].clip, size) else { continue; };
        if is_scroll_bg_safe(instances, &chunks[..first_own[sid].min(chunks.len())], nodes, size, clip_u) {
            bg_safe_set(&mut mask, sid);
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;
    use rune_motion::NodeId;
    use rune_paint::{Kind, NO_CLIP, pack_kind_spatial};
    use rune_runtime::runtime::paint::damage_emit::bg_safe_get;
    use rune_runtime::runtime::paint::spatial::SpatialKind;

    use super::{
        ChunkIdSet, DrawChunk, Instance, MAX_BG_INSPECT_INSTANCES, PrevChunkIndex, PrevDrawChunk,
        SpatialEntry, SpatialNode, compute_scroll_bg_safe_mask, find_prev_by_start, is_int_f32,
    };

    fn rect(sid: u16, r: [f32; 4], alpha: f32) -> Instance {
        let mut i = Instance::zeroed();
        i.params[1] = pack_kind_spatial(Kind::Rect, sid);
        (i.rect, i.fill, i.clip) = (r, [1.0, 1.0, 1.0, alpha], NO_CLIP);
        i
    }

    fn prev_entry(chunk_id: u64, revision: u64, start: usize, len: usize, d0: u64) -> PrevDrawChunk {
        PrevDrawChunk { chunk_id, revision, spatial_id: 1, start, len, digest: [d0, 0], local_bounds: [0, 0, 1, 1] }
    }

    #[test]
    fn bg_safe_reverse_scan_and_int_checks() {
        assert!(is_int_f32(0.0) && is_int_f32(-0.0) && is_int_f32(7.0));
        assert!(!is_int_f32(1.5) && !is_int_f32(f32::NAN) && !is_int_f32(f32::INFINITY) && !is_int_f32(f32::NEG_INFINITY));
        let entries = [
            SpatialEntry::IDENTITY,
            SpatialEntry { node_id: NodeId(1), kind: SpatialKind::Scroll, ..SpatialEntry::IDENTITY },
            SpatialEntry { node_id: NodeId(2), kind: SpatialKind::LiveRect, ..SpatialEntry::IDENTITY },
            SpatialEntry { parent: 1, node_id: NodeId(3), kind: SpatialKind::Sticky, ..SpatialEntry::IDENTITY },
        ];
        let mut nodes = [SpatialNode::IDENTITY; 4];
        nodes[1].clip = [10.0, 10.0, 50.0, 50.0];
        let vp = [0.0, 0.0, 100.0, 100.0];
        let (cover, tint) = (rect(0, [0.0, 0.0, 100.0, 100.0], 1.0), rect(0, [0.0, 0.0, 100.0, 100.0], 0.5));
        let (partial, disjoint) = (rect(0, [20.0, 20.0, 10.0, 10.0], 1.0), rect(0, [60.0, 60.0, 10.0, 10.0], 1.0));
        let own = DrawChunk { chunk_id: 9, revision: 1, spatial_id: 1, range: 0..0, local_bounds: [10, 10, 50, 50] };
        let sticky = DrawChunk { chunk_id: 8, revision: 1, spatial_id: 3, range: 0..0, local_bounds: [10, 10, 50, 20] };
        let bg = |end: usize| DrawChunk { chunk_id: 1, revision: 1, spatial_id: 0, range: 0..end, local_bounds: [0, 0, 100, 100] };

        assert!(bg_safe_get(compute_scroll_bg_safe_mask(&[], &[], &entries, &nodes, vp), 1));
        assert!(bg_safe_get(compute_scroll_bg_safe_mask(&[partial, cover, tint], &[bg(3), own.clone()], &entries, &nodes, vp), 1));
        assert!(!bg_safe_get(compute_scroll_bg_safe_mask(&[cover, partial], &[bg(2), own.clone()], &entries, &nodes, vp), 1));
        let other = DrawChunk { chunk_id: 2, revision: 1, spatial_id: 2, range: 0..0, local_bounds: [15, 15, 25, 25] };
        assert!(!bg_safe_get(compute_scroll_bg_safe_mask(&[cover], &[bg(1), other, own.clone()], &entries, &nodes, vp), 1));
        assert!(bg_safe_get(compute_scroll_bg_safe_mask(&[partial], &[sticky, bg(1)], &entries, &nodes, vp), 1));

        let mut many = vec![disjoint; MAX_BG_INSPECT_INSTANCES];
        assert!(bg_safe_get(compute_scroll_bg_safe_mask(&many, &[bg(many.len()), own.clone()], &entries, &nodes, vp), 1));
        many.push(disjoint);
        assert!(!bg_safe_get(compute_scroll_bg_safe_mask(&many, &[bg(many.len()), own.clone()], &entries, &nodes, vp), 1));
        many.push(cover);
        assert!(bg_safe_get(compute_scroll_bg_safe_mask(&many, &[bg(many.len()), own], &entries, &nodes, vp), 1));
    }

    #[test]
    fn id_set_and_prev_lookups_preserve_order_and_tombstones() {
        let mut ids = ChunkIdSet::new();
        assert_eq!((ids.claim(0), ids.claim(0), ids.claim(u64::MAX), ids.claim(u64::MAX)), (0, 1, u64::MAX, 2));
        for k in 10..300u64 { assert_eq!(ids.claim(k), k); }
        assert_eq!(ids.claim(10), 300);

        let tomb = [
            prev_entry(1, 10, 0, 2, 1),
            prev_entry(2, 20, usize::MAX, usize::MAX, 2),
            prev_entry(3, 30, usize::MAX, usize::MAX, 3),
            prev_entry(4, 40, 5, 3, 4),
        ];
        assert_eq!(find_prev_by_start(&tomb, 0).map(|p| p.revision), Some(10));
        assert_eq!(find_prev_by_start(&tomb, 2), None);
        assert_eq!(find_prev_by_start(&tomb, 5).map(|p| p.revision), Some(40));
        assert_eq!(find_prev_by_start(&tomb, usize::MAX), None);
        assert_eq!(find_prev_by_start(&tomb[1..3], 0), None);

        for total in [12usize, 140usize] {
            let mut prev: Vec<PrevDrawChunk> = (0..total).map(|i| prev_entry(i as u64 + 100, i as u64 + 1, i * 2, 2, i as u64)).collect();
            prev.push(prev_entry(105, 999, total * 2, 2, 5));
            prev.push(prev_entry(105, 777, total * 2 + 2, 2, 55));
            let mut idx = PrevChunkIndex::new();
            for miss in 0..4u64 { assert_eq!(idx.find_revision(&prev, 0, 999_999 + miss, 1, 2, [0, 0]), None); }
            assert_eq!(idx.find_revision(&prev, 0, 105, 1, 2, [5, 0]), Some(6));
            assert_eq!(idx.find_revision(&prev, 0, 105, 1, 2, [55, 0]), Some(777));
            assert_eq!(idx.find_revision(&prev, 5, 105, 1, 2, [5, 0]), Some(6));
        }
    }
}
