//! Compact per-frame sticky-frame band table owned by scroll and paint state.

#![forbid(unsafe_code)]

use crate::runtime::scroll::sticky::UNBOUNDED;

use super::BitVec;
use super::scratch::{reserve_twin_headroom, shrink_live_vec, shrink_tight_clear};

#[inline(always)]
fn frame_bits_eq(a: [f32; 8], b: [f32; 8]) -> bool {
    (0..8).all(|k| a[k].to_bits() == b[k].to_bits())
}

#[inline(always)]
fn is_pure_viewport_band(f: &[f32; 8]) -> bool {
    f[2].to_bits() == f32::NEG_INFINITY.to_bits()
        && f[3].to_bits() == f32::INFINITY.to_bits()
        && f[6].to_bits() == f32::NEG_INFINITY.to_bits()
        && f[7].to_bits() == f32::INFINITY.to_bits()
}

/// Compact per-frame sticky-frame table replacing dense `n_nodes × 32 B` `Vec<[f32; 8]>` twins.
///
/// Non-ancestor nodes only inherit their enclosing scroll viewport's 4-float band (1–4 distinct
/// entries per window); only ancestors of sticky/held nodes also store their own content box.
/// Distinct `[f32; 8]` entries live in `frames` indexed by 1-based `idx: Vec<u16>` (`0` =
/// `UNBOUNDED`, `u16::MAX` = sparse overflow in `overflow`).
#[derive(Clone, Default)]
#[doc(hidden)] pub struct StickyFrameTable {
    frames: Vec<[f32; 8]>,
    idx: Vec<u16>,
    overflow: Vec<(u32, u32)>,
    ancestors: BitVec,
    sticky_x_ancestors: BitVec,
    sticky_y_ancestors: BitVec,
    ancestors_gen: Option<(u64, u64)>,
    has_below_sticky_x: bool,
    has_below_sticky_y: bool,
}

/// Iterator yielding `&[f32; 8]` per node in a [`StickyFrameTable`].
#[doc(hidden)] pub struct StickyFrameIter<'a> {
    table: &'a StickyFrameTable,
    pos: usize,
}

impl<'a> Iterator for StickyFrameIter<'a> {
    type Item = &'a [f32; 8];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let i = self.pos;
        if i < self.table.idx.len() {
            self.pos = i + 1;
            Some(&self.table[i])
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.table.idx.len().saturating_sub(self.pos);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for StickyFrameIter<'_> {}

impl<'a> IntoIterator for &'a StickyFrameTable {
    type Item = &'a [f32; 8];
    type IntoIter = StickyFrameIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl std::ops::Index<usize> for StickyFrameTable {
    type Output = [f32; 8];

    #[inline(always)]
    fn index(&self, i: usize) -> &[f32; 8] {
        match self.idx[i] {
            0 => &UNBOUNDED,
            u16::MAX => {
                let key = i as u32;
                let pos = self
                    .overflow
                    .binary_search_by_key(&key, |&(k, _)| k)
                    .expect("sticky_frame overflow entry missing");
                &self.frames[self.overflow[pos].1 as usize]
            }
            id => &self.frames[(id - 1) as usize],
        }
    }
}

impl PartialEq for StickyFrameTable {
    fn eq(&self, other: &Self) -> bool {
        self.idx.len() == other.idx.len() && (0..self.idx.len()).all(|i| self[i] == other[i])
    }
}

impl std::fmt::Debug for StickyFrameTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl StickyFrameTable {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self::default()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.idx.len()
    }


    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.frames.clear();
        self.idx.clear();
        self.overflow.clear();
        self.ancestors.clear();
        self.sticky_x_ancestors.clear();
        self.sticky_y_ancestors.clear();
        self.ancestors_gen = None;
        self.has_below_sticky_x = false;
        self.has_below_sticky_y = false;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_below_sticky_x(&mut self) {
        self.has_below_sticky_x = true;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_below_sticky_x(&self) -> bool {
        self.has_below_sticky_x
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_below_sticky_y(&mut self) {
        self.has_below_sticky_y = true;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_below_sticky_y(&self) -> bool {
        self.has_below_sticky_y
    }

    #[inline(always)]
    #[doc(hidden)] pub fn raw_idx(&self, i: usize) -> u16 {
        self.idx[i]
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_ancestor(&mut self, i: usize) {
        self.ancestors.set(i, true);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_ancestor(&self, i: usize) -> bool {
        self.ancestors.get(i).copied().unwrap_or(false)
    }

    #[inline]
    fn mark_axis_ancestor(anc: &mut BitVec, i: usize, side: usize, n_nodes: usize) -> bool {
        let bits = n_nodes * 2;
        if anc.len() != bits {
            anc.clear_and_resize(bits);
        }
        let bit = i * 2 + side;
        if anc[bit] {
            return true;
        }
        anc.set(bit, true);
        false
    }

    #[inline(always)]
    fn axis_ancestor_mask(anc: &BitVec, i: usize) -> u8 {
        let bit = i * 2;
        if bit + 1 >= anc.len() {
            return 0;
        }
        u8::from(anc[bit]) | (u8::from(anc[bit + 1]) << 1)
    }

    /// Marks node `i` as a strict ancestor (strictly beneath its enclosing horizontal scroll
    /// viewport) of a horizontal sticky node pinned to `side` (`0` = physical Left, `1` = physical
    /// Right). Lazily allocates `2 * n_nodes` bits only when a horizontal sticky node exists, and
    /// returns `true` when that `(i, side)` bit was already set.
    #[inline]
    #[doc(hidden)] pub fn mark_sticky_x_ancestor(&mut self, i: usize, side: usize, n_nodes: usize) -> bool {
        Self::mark_axis_ancestor(&mut self.sticky_x_ancestors, i, side, n_nodes)
    }

    /// Two-bit physical-side mask (`1` = Left, `2` = Right) of horizontal sticky descendants
    /// strictly beneath node `i` owned by `i`'s nearest enclosing horizontal scroll viewport.
    #[inline(always)]
    #[doc(hidden)] pub fn sticky_x_ancestor_mask(&self, i: usize) -> u8 {
        Self::axis_ancestor_mask(&self.sticky_x_ancestors, i)
    }

    /// Marks node `i` as a strict ancestor (strictly beneath its enclosing vertical scroll
    /// viewport) of a vertical sticky or held node pinned to `side` (`0` = Top, `1` = Bottom).
    /// Lazily allocates `2 * n_nodes` bits only when a vertical sticky/held node exists, and
    /// returns `true` when that `(i, side)` bit was already set.
    #[inline]
    #[doc(hidden)] pub fn mark_sticky_y_ancestor(&mut self, i: usize, side: usize, n_nodes: usize) -> bool {
        Self::mark_axis_ancestor(&mut self.sticky_y_ancestors, i, side, n_nodes)
    }

    /// Two-bit side mask (`1` = Top, `2` = Bottom) of vertical sticky or held descendants
    /// strictly beneath node `i` owned by `i`'s nearest enclosing vertical scroll viewport.
    #[inline(always)]
    #[doc(hidden)] pub fn sticky_y_ancestor_mask(&self, i: usize) -> u8 {
        Self::axis_ancestor_mask(&self.sticky_y_ancestors, i)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get(&self, i: usize) -> Option<&[f32; 8]> {
        (i < self.idx.len()).then(|| &self[i])
    }

    #[inline]
    #[doc(hidden)] pub fn iter(&self) -> StickyFrameIter<'_> {
        StickyFrameIter { table: self, pos: 0 }
    }

    #[inline]
    #[doc(hidden)] pub fn frames_len(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    #[doc(hidden)] pub fn has_overflow(&self) -> bool {
        !self.overflow.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn truncate_frames(&mut self, len: usize) {
        if self.overflow.is_empty() && self.frames.len() > len {
            self.frames.truncate(len);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn distinct_bands(&self) -> usize {
        self.frames.len()
    }

    /// Resets the table for `n` nodes, sizing `idx` with `1.125×` headroom to avoid 2× doubling.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn prepare(&mut self, n: usize) {
        self.prepare_reusing_ancestors(n, None);
    }

    /// Resets per-frame bands for `n` nodes while reusing the cached `ancestors` bitmap when
    /// `nodes_gen` matches the previous pass on this twin. Returns `true` if `ancestors` must be
    /// populated by the caller.
    #[inline]
    #[doc(hidden)] pub fn prepare_reusing_ancestors(&mut self, n: usize, nodes_gen: Option<u64>) -> bool {
        self.prepare_reusing_ancestors_keyed(n, nodes_gen.map(|g| (g, 0)))
    }

    /// Resets per-frame bands for `n` nodes while reusing the cached `ancestors` bitmap when
    /// `key` (`(nodes_gen, holds_sig)`) matches the previous pass on this twin. Returns `true`
    /// if `ancestors` must be populated by the caller.
    #[inline]
    #[doc(hidden)] pub fn prepare_reusing_ancestors_keyed(
        &mut self,
        n: usize,
        key: Option<(u64, u64)>,
    ) -> bool {
        self.frames.clear();
        self.overflow.clear();
        self.idx.clear();
        self.has_below_sticky_x = false;
        self.has_below_sticky_y = false;
        reserve_twin_headroom(&mut self.idx, n, 64);
        self.idx.resize(n, 0);
        if let Some(expected_key) = key
            && self.ancestors_gen == Some(expected_key)
            && self.ancestors.len() == n
        {
            return false;
        }
        self.ancestors.clear_and_resize(n);
        self.sticky_x_ancestors.clear();
        self.sticky_y_ancestors.clear();
        self.ancestors_gen = key;
        true
    }

    /// Replays a scroll-shifted sticky frame for node `dst` from `prev[src]` using a local
    /// `(last_old_id, last_new_id)` cache, fast-pathing `UNBOUNDED` (`0`) and pure-viewport
    /// bands (`±INFINITY` content bounds) so shifted subtrees avoid redundant `intern_frame` scans.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn copy_shifted_one(
        &mut self,
        dst: usize,
        src: usize,
        prev: &Self,
        ddx: f32,
        ddy: f32,
        last: &mut (u16, u16),
    ) {
        let old_id = prev.idx[src];
        if old_id == 0 {
            self.idx[dst] = 0;
            return;
        }
        if old_id != u16::MAX && old_id == last.0 {
            self.idx[dst] = last.1;
            return;
        }
        let sf = prev[src];
        let shifted = if is_pure_viewport_band(&sf) {
            sf
        } else {
            [
                sf[0],
                sf[1],
                sf[2] + ddy,
                sf[3] + ddy,
                sf[4],
                sf[5],
                sf[6] + ddx,
                sf[7] + ddx,
            ]
        };
        let new_id = Self::intern_frame(&mut self.frames, &mut self.overflow, dst, shifted);
        self.idx[dst] = new_id;
        if old_id != u16::MAX && new_id != u16::MAX {
            *last = (old_id, new_id);
        }
    }

    #[inline]
    fn intern_frame(
        frames: &mut Vec<[f32; 8]>,
        overflow: &mut Vec<(u32, u32)>,
        i: usize,
        frame: [f32; 8],
    ) -> u16 {
        if frame_bits_eq(frame, UNBOUNDED) {
            return 0;
        }
        let max_inline = u16::MAX as usize - 1;
        let scan_from = frames.len().saturating_sub(32);
        for (off, &entry) in frames[scan_from..].iter().enumerate() {
            let pos = scan_from + off;
            if pos < max_inline && frame_bits_eq(entry, frame) {
                return (pos + 1) as u16;
            }
        }
        let pos = frames.len();
        frames.push(frame);
        if pos < max_inline {
            (pos + 1) as u16
        } else {
            let (key, val) = (i as u32, pos as u32);
            match overflow.last() {
                Some(&(last_k, _)) if last_k < key => overflow.push((key, val)),
                None => overflow.push((key, val)),
                _ => match overflow.binary_search_by_key(&key, |&(k, _)| k) {
                    Ok(at) => overflow[at].1 = val,
                    Err(at) => overflow.insert(at, (key, val)),
                },
            }
            u16::MAX
        }
    }

    /// Interns `frame` and records it for node `i`.
    #[inline]
    #[doc(hidden)] pub fn set(&mut self, i: usize, frame: [f32; 8]) {
        self.idx[i] = Self::intern_frame(&mut self.frames, &mut self.overflow, i, frame);
    }

    /// Fast path for non-scroll, non-sticky-ancestor nodes: inherits only the enclosing viewport
    /// band `[up[0], up[1], -inf, +inf, up[4], up[5], -inf, +inf]` in O(1).
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn set_from_parent_band(&mut self, i: usize, parent: Option<usize>) {
        let Some(pr) = parent else {
            self.idx[i] = 0;
            return;
        };
        let pid = self.idx[pr];
        if pid == 0 {
            self.idx[i] = 0;
            return;
        }
        if pid != u16::MAX {
            let up = &self.frames[(pid - 1) as usize];
            if is_pure_viewport_band(up) {
                self.idx[i] = pid;
                return;
            }
            let band = [
                up[0],
                up[1],
                f32::NEG_INFINITY,
                f32::INFINITY,
                up[4],
                up[5],
                f32::NEG_INFINITY,
                f32::INFINITY,
            ];
            self.set(i, band);
            return;
        }
        let up = self[pr];
        self.set(
            i,
            [
                up[0],
                up[1],
                f32::NEG_INFINITY,
                f32::INFINITY,
                up[4],
                up[5],
                f32::NEG_INFINITY,
                f32::INFINITY,
            ],
        );
    }

    /// Copies `len` entries from `prev[src..src + len]` into `self[dst..dst + len]`, caching the
    /// last remapped band handle so copied subtrees run in O(len) integer copies.
    #[doc(hidden)] pub fn copy_range_from(
        &mut self,
        dst: usize,
        src: usize,
        len: usize,
        prev: &Self,
    ) {
        self.copy_range_from_cached(dst, src, len, prev, &mut []);
    }

    /// Like [`Self::copy_range_from`], reusing per-frame `prev -> cur` band handle remaps in
    /// `remap` across sibling kept subtrees so each distinct band interns once per frame.
    #[doc(hidden)] pub fn copy_range_from_cached(
        &mut self,
        dst: usize,
        src: usize,
        len: usize,
        prev: &Self,
        remap: &mut [u16],
    ) {
        let dst_idx = &mut self.idx[dst..dst + len];
        if prev.frames.is_empty() && prev.overflow.is_empty() {
            dst_idx.fill(0);
            return;
        }
        let src_idx = &prev.idx[src..src + len];
        let mut last = (0u16, 0u16);
        for (d, (dst_slot, &old_id)) in dst_idx.iter_mut().zip(src_idx).enumerate() {
            if old_id == 0 {
                *dst_slot = 0;
            } else if old_id != u16::MAX && old_id == last.0 {
                *dst_slot = last.1;
            } else if old_id != u16::MAX
                && let Some(&mapped) = remap.get((old_id - 1) as usize)
                && mapped != 0
            {
                *dst_slot = mapped;
                last = (old_id, mapped);
            } else {
                let frame = prev[src + d];
                let new_id = Self::intern_frame(&mut self.frames, &mut self.overflow, dst + d, frame);
                *dst_slot = new_id;
                if old_id != u16::MAX && new_id != u16::MAX {
                    if let Some(slot) = remap.get_mut((old_id - 1) as usize) {
                        *slot = new_id;
                    }
                    last = (old_id, new_id);
                }
            }
        }
    }

    /// Clones logical entries for `range` into a standalone compact [`StickyFrameTable`].
    #[doc(hidden)] pub fn slice_clone(&self, range: std::ops::Range<usize>) -> Self {
        let len = range.end.saturating_sub(range.start);
        let mut out = Self::default();
        if len > 0 {
            out.idx.resize(len, 0);
            out.copy_range_from(0, range.start, len, self);
        }
        out
    }

    /// Shrinks live table buffers symmetrically (`1.125×` on active trim, exact `1.0×` / floor on
    /// idle rest).
    #[doc(hidden)] pub fn rest(&mut self, floor: usize, idle_rest: bool) {
        shrink_live_vec(&mut self.frames, 16, idle_rest);
        shrink_live_vec(&mut self.idx, floor, idle_rest);
        shrink_live_vec(&mut self.overflow, 0, idle_rest);
        self.ancestors.shrink_tight(floor);
        let sticky_x_floor = if self.sticky_x_ancestors.len() == 0 { 0 } else { floor * 2 };
        self.sticky_x_ancestors.shrink_tight(sticky_x_floor);
        let sticky_y_floor = if self.sticky_y_ancestors.len() == 0 { 0 } else { floor * 2 };
        self.sticky_y_ancestors.shrink_tight(sticky_y_floor);
    }

    /// Remaps slot-indexed sticky frame bands and ancestor bitmaps using `table`
    /// (`table[old_slot] = new_slot`, `u32::MAX` = removed/dead) and clears `ancestors_gen`.
    #[doc(hidden)] pub fn remap_slots(
        &mut self,
        table: &[u32],
        new_len: usize,
        is_alive: impl Fn(usize) -> bool,
    ) {
        self.ancestors_gen = None;
        if self.idx.is_empty() && self.ancestors.len() == 0 {
            return;
        }
        if new_len == 0 {
            self.clear();
            return;
        }
        let map = |old: usize| -> Option<usize> {
            let raw = *table.get(old)?;
            let new_s = raw as usize;
            (raw != u32::MAX && new_s < new_len && is_alive(new_s)).then_some(new_s)
        };
        if !self.idx.is_empty() {
            let mut next_idx = vec![0u16; new_len];
            for (old, &id) in self.idx.iter().enumerate() {
                if id != 0
                    && let Some(new_s) = map(old)
                {
                    next_idx[new_s] = id;
                }
            }
            self.idx = next_idx;
        }
        if !self.overflow.is_empty() {
            self.overflow.retain_mut(|(k, _)| {
                if let Some(new_s) = map(*k as usize)
                    && let Ok(nk) = u32::try_from(new_s)
                {
                    *k = nk;
                    true
                } else {
                    false
                }
            });
            self.overflow.sort_unstable_by_key(|&(k, _)| k);
        }
        if self.ancestors.len() > 0 {
            let mut next = BitVec::new();
            next.clear_and_resize(new_len);
            for old in self.ancestors.iter_ones() {
                if let Some(new_s) = map(old) {
                    next.set(new_s, true);
                }
            }
            self.ancestors = next;
        }
        for bits in [&mut self.sticky_x_ancestors, &mut self.sticky_y_ancestors] {
            if bits.len() > 0 {
                let mut next = BitVec::new();
                next.clear_and_resize(new_len * 2);
                for bit in bits.iter_ones() {
                    if let Some(new_s) = map(bit >> 1) {
                        next.set((new_s << 1) | (bit & 1), true);
                    }
                }
                *bits = next;
            }
        }
    }

    /// Clears all entries and shrinks capacities down to `node_floor` / `frames_floor`.
    #[doc(hidden)] pub fn shrink_clear(&mut self, node_floor: usize, frames_floor: usize) {
        shrink_tight_clear(&mut self.frames, frames_floor);
        shrink_tight_clear(&mut self.idx, node_floor);
        shrink_tight_clear(&mut self.overflow, 0);
        self.ancestors.shrink_tight_clear(node_floor);
        self.sticky_x_ancestors.shrink_tight_clear(0);
        self.sticky_y_ancestors.shrink_tight_clear(0);
        self.ancestors_gen = None;
        self.has_below_sticky_x = false;
        self.has_below_sticky_y = false;
    }

    /// O(1) retained heap bytes of all backing buffers in this table.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.frames.capacity().saturating_mul(std::mem::size_of::<[f32; 8]>())
            + self.idx.capacity().saturating_mul(std::mem::size_of::<u16>())
            + self.overflow.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>())
            + self.ancestors.heap_bytes()
            + self.sticky_x_ancestors.heap_bytes()
            + self.sticky_y_ancestors.heap_bytes()
    }
}
