//! Compact `u64`-packed bit vector for per-node paint flags (`seen`, `cache_*_scratch`) and
//! lazy accessors for `PaintState`'s growth-row (`row_dy`, `row_h`, `row_mask`) and `drawn_scale`
//! buffers.

use std::ops::Index;

use super::*;

static TRUE: bool = true;
static FALSE: bool = false;

/// Compact `u64`-word bit vector storing 1 bit per node (`0.125 B/node`, 8× smaller and faster
/// to clear than `Vec<bool>`). Invariant: `words.len() == len.div_ceil(64)` and every trailing
/// padding bit `>= len` in the final word is `0`, so derived `PartialEq` and `iter_ones()` stay
/// exact without masking on reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) struct BitVec {
    words: Vec<u64>,
    len: usize,
}

/// Ascending iterator over set bit indices in a [`BitVec`].
pub(in crate::runtime) struct BitVecOnes<'a> {
    words: &'a [u64],
    word_idx: usize,
    cur: u64,
}

impl Iterator for BitVecOnes<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        while self.cur == 0 {
            if self.word_idx >= self.words.len() {
                return None;
            }
            self.cur = self.words[self.word_idx];
            self.word_idx += 1;
        }
        let tz = self.cur.trailing_zeros() as usize;
        self.cur &= self.cur - 1;
        Some(((self.word_idx - 1) << 6) | tz)
    }
}

impl BitVec {
    #[inline]
    pub(in crate::runtime) const fn new() -> Self {
        Self { words: Vec::new(), len: 0 }
    }

    #[inline(always)]
    pub(in crate::runtime) fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn word_capacity(&self) -> usize {
        self.words.capacity()
    }

    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        self.words.clear();
        self.len = 0;
    }

    /// Clears every bit and resizes the vector to `len` zeroed bits, reusing existing word
    /// capacity across frames.
    #[inline]
    pub(in crate::runtime) fn clear_and_resize(&mut self, len: usize) {
        self.len = len;
        let n_words = len.div_ceil(64);
        self.words.clear();
        self.words.resize(n_words, 0);
    }

    #[inline(always)]
    pub(in crate::runtime) fn get(&self, idx: usize) -> Option<&'static bool> {
        if idx < self.len {
            Some(if (self.words[idx >> 6] & (1u64 << (idx & 63))) != 0 { &TRUE } else { &FALSE })
        } else {
            None
        }
    }

    #[inline(always)]
    #[track_caller]
    pub(in crate::runtime) fn set(&mut self, idx: usize, val: bool) {
        assert!(idx < self.len, "BitVec index {idx} out of bounds for len {}", self.len);
        let mask = 1u64 << (idx & 63);
        let word = &mut self.words[idx >> 6];
        if val {
            *word |= mask;
        } else {
            *word &= !mask;
        }
    }

    #[inline(always)]
    #[track_caller]
    pub(in crate::runtime) fn or_assign(&mut self, idx: usize, val: bool) {
        assert!(idx < self.len, "BitVec index {idx} out of bounds for len {}", self.len);
        self.words[idx >> 6] |= u64::from(val) << (idx & 63);
    }

    /// True when every bit in `0..self.len` is `1` (word-at-a-time scan).
    #[inline]
    pub(in crate::runtime) fn all_ones(&self) -> bool {
        if self.len == 0 {
            return true;
        }
        let full = self.len >> 6;
        if self.words[..full].iter().any(|&w| w != u64::MAX) {
            return false;
        }
        let rem = self.len & 63;
        rem == 0 || self.words[full] == ((1u64 << rem) - 1)
    }

    /// True when every bit in `0..self.len` is `0` (word-at-a-time scan).
    #[inline]
    pub(in crate::runtime) fn all_zeros(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    /// True when any bit in `start..end` is `1` (word-at-a-time scan).
    #[inline]
    pub(in crate::runtime) fn any_in_range(&self, start: usize, end: usize) -> bool {
        let end = end.min(self.len);
        if start >= end {
            return false;
        }
        let first_word = start >> 6;
        let last_word = (end - 1) >> 6;
        let lo_mask = !0u64 << (start & 63);
        let hi_shift = end & 63;
        let hi_mask = if hi_shift == 0 { !0u64 } else { (1u64 << hi_shift) - 1 };
        if first_word == last_word {
            return (self.words[first_word] & lo_mask & hi_mask) != 0;
        }
        if (self.words[first_word] & lo_mask) != 0 {
            return true;
        }
        if self.words[first_word + 1..last_word].iter().any(|&w| w != 0) {
            return true;
        }
        (self.words[last_word] & hi_mask) != 0
    }

    #[inline]
    pub(in crate::runtime) fn iter_ones(&self) -> BitVecOnes<'_> {
        BitVecOnes { words: &self.words, word_idx: 0, cur: 0 }
    }

    #[inline]
    pub(in crate::runtime) fn extend_bools_into(&self, out: &mut Vec<bool>) {
        out.reserve(self.len);
        for i in 0..self.len {
            out.push((self.words[i >> 6] & (1u64 << (i & 63))) != 0);
        }
    }

    /// Copies `len` bits from `src[src_start..src_start + len]` into `self[dst..dst + len]`.
    #[track_caller]
    pub(in crate::runtime) fn copy_range_from(
        &mut self,
        dst: usize,
        src: &Self,
        src_start: usize,
        len: usize,
    ) {
        assert!(
            dst.saturating_add(len) <= self.len,
            "BitVec dst range {dst}..+{len} out of bounds for len {}",
            self.len,
        );
        assert!(
            src_start.saturating_add(len) <= src.len,
            "BitVec src range {src_start}..+{len} out of bounds for len {}",
            src.len,
        );
        if len == 0 {
            return;
        }
        // Identical intra-word alignment (unshifted `PaintKeep` copy): copy whole 64-bit words
        // directly with masked head/tail words.
        if (dst & 63) == (src_start & 63) {
            let mut rem = len;
            let mut d_bit = dst;
            let mut s_bit = src_start;
            let head_off = d_bit & 63;
            if head_off != 0 {
                let take = rem.min(64 - head_off);
                let mask = ((1u64 << take) - 1) << head_off;
                let dw = &mut self.words[d_bit >> 6];
                *dw = (*dw & !mask) | (src.words[s_bit >> 6] & mask);
                d_bit += take;
                s_bit += take;
                rem -= take;
            }
            let full_words = rem >> 6;
            if full_words > 0 {
                let dw0 = d_bit >> 6;
                let sw0 = s_bit >> 6;
                self.words[dw0..dw0 + full_words]
                    .copy_from_slice(&src.words[sw0..sw0 + full_words]);
                d_bit += full_words << 6;
                s_bit += full_words << 6;
                rem &= 63;
            }
            if rem > 0 {
                let mask = (1u64 << rem) - 1;
                let dw = &mut self.words[d_bit >> 6];
                *dw = (*dw & !mask) | (src.words[s_bit >> 6] & mask);
            }
            return;
        }
        for k in 0..len {
            let s = src_start + k;
            let d = dst + k;
            let on = (src.words[s >> 6] & (1u64 << (s & 63))) != 0;
            let mask = 1u64 << (d & 63);
            let dw = &mut self.words[d >> 6];
            if on {
                *dw |= mask;
            } else {
                *dw &= !mask;
            }
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub(in crate::runtime) fn range_eq(&self, a: usize, other: &Self, b: usize, len: usize) -> bool {
        if a.saturating_add(len) > self.len || b.saturating_add(len) > other.len {
            return false;
        }
        (0..len).all(|k| {
            let x = (self.words[(a + k) >> 6] & (1u64 << ((a + k) & 63))) != 0;
            let y = (other.words[(b + k) >> 6] & (1u64 << ((b + k) & 63))) != 0;
            x == y
        })
    }

    #[inline]
    pub(in crate::runtime) fn heap_bytes(&self) -> usize {
        self.words.capacity().saturating_mul(std::mem::size_of::<u64>())
    }

    #[inline]
    pub(in crate::runtime::paint) fn shrink_tight(&mut self, bit_floor: usize) {
        let word_floor = bit_floor.div_ceil(64);
        let target = self.words.len().saturating_add(self.words.len() / 2).max(word_floor);
        if self.words.capacity() > target {
            self.words.shrink_to(target);
        }
    }

    #[inline]
    pub(in crate::runtime::paint) fn shrink_tight_clear(&mut self, bit_floor: usize) {
        let word_floor = bit_floor.div_ceil(64);
        self.clear();
        if self.words.capacity() > word_floor {
            self.words.shrink_to(word_floor);
        }
    }
}

impl Index<usize> for BitVec {
    type Output = bool;

    #[inline(always)]
    #[track_caller]
    fn index(&self, idx: usize) -> &bool {
        assert!(idx < self.len, "BitVec index {idx} out of bounds for len {}", self.len);
        if (self.words[idx >> 6] & (1u64 << (idx & 63))) != 0 { &TRUE } else { &FALSE }
    }
}

impl PaintState {
    /// Per-node growth row vertical shift (`0.0` when no `GrowthSpec` track is active this frame).
    #[inline(always)]
    pub(in crate::runtime) fn row_dy_at(&self, i: usize) -> f32 {
        self.row_dy.get(i).copied().unwrap_or(0.0)
    }

    /// Per-node growth row height override (`-1.0` when inactive / no `GrowthSpec` track active).
    #[inline(always)]
    pub(in crate::runtime) fn row_h_at(&self, i: usize) -> f32 {
        self.row_h.get(i).copied().unwrap_or(-1.0)
    }

    /// Per-node growth row bottom feather mask (`-1.0` when inactive / no `GrowthSpec` track active).
    #[inline(always)]
    pub(in crate::runtime) fn row_mask_at(&self, i: usize) -> f32 {
        self.row_mask.get(i).copied().unwrap_or(-1.0)
    }

    /// Materializes `row_dy`, `row_h`, and `row_mask` for `n_nodes` on the first active growth
    /// stack in the frame; stays empty (`len == 0`, unallocated until first use) otherwise.
    #[inline]
    pub(in crate::runtime) fn ensure_growth_rows(&mut self, n_nodes: usize) {
        if self.row_dy.is_empty() && n_nodes > 0 {
            self.row_dy.resize(n_nodes, 0.0);
            self.row_h.resize(n_nodes, -1.0);
            self.row_mask.resize(n_nodes, -1.0);
        }
    }

    /// Per-node causal pinned-growth prefix phase in points (`0.0` when inactive).
    #[inline(always)]
    pub(in crate::runtime) fn row_phase_pt_at(&self, i: usize) -> f64 {
        self.row_phase_pt.get(i).copied().unwrap_or(0.0)
    }

    /// Per-node causal pinned-growth post-row phase in points (`0.0` when inactive).
    #[inline(always)]
    pub(in crate::runtime) fn row_after_phase_pt_at(&self, i: usize) -> f64 {
        self.row_after_phase_pt.get(i).copied().unwrap_or(0.0)
    }

    /// Per-node exact `f64` growth row vertical shift (`0.0` when inactive).
    #[inline(always)]
    pub(in crate::runtime) fn row_dy_exact_at(&self, i: usize) -> f64 {
        self.row_dy_exact.get(i).copied().unwrap_or(0.0)
    }

    /// Materializes `row_phase_pt`, `row_after_phase_pt`, and `row_dy_exact` lazily when any
    /// stack has non-zero `row_dy` or pinned causal prefix phase.
    #[inline]
    pub(in crate::runtime) fn ensure_row_phases(&mut self, n_nodes: usize) {
        if self.row_phase_pt.is_empty() && n_nodes > 0 {
            self.row_phase_pt.resize(n_nodes, 0.0);
            self.row_after_phase_pt.resize(n_nodes, 0.0);
            self.row_dy_exact.resize(n_nodes, 0.0);
        }
    }

    /// Per-node painted scale (`1.0` when no non-unit scale was painted this frame).
    #[inline(always)]
    pub(crate) fn drawn_scale_at(&self, i: usize) -> f32 {
        self.drawn_scale.get(i).copied().unwrap_or(1.0)
    }

    /// Records node `i`'s painted scale, lazily materializing `[1.0; n_nodes]` on the first
    /// non-unit scale (`sc != 1.0`) in the frame.
    #[inline]
    pub(in crate::runtime) fn set_drawn_scale(&mut self, i: usize, sc: f32, n_nodes: usize) {
        if !self.drawn_scale.is_empty() {
            self.drawn_scale[i] = sc;
        } else if sc.to_bits() != 1.0_f32.to_bits() {
            self.drawn_scale.resize(n_nodes, 1.0);
            self.drawn_scale[i] = sc;
        }
    }

    /// Copies `keep.drawn_scale[o..o + len]` into `self.drawn_scale[i..i + len]` while keeping
    /// `self.drawn_scale` empty whenever all copied and current scales are `1.0`.
    #[inline]
    pub(in crate::runtime::paint) fn copy_kept_drawn_scale(&mut self, i: usize, o: usize, len: usize) {
        if len == 0 {
            return;
        }
        let prev = &self.keep.drawn_scale;
        if prev.is_empty() {
            if !self.drawn_scale.is_empty() {
                self.drawn_scale[i..i + len].fill(1.0);
            }
            return;
        }
        let src = &prev[o..o + len];
        if self.drawn_scale.is_empty() {
            if !src.iter().any(|&v| v.to_bits() != 1.0_f32.to_bits()) {
                return;
            }
            self.drawn_scale.resize(self.drawn.len(), 1.0);
        }
        self.drawn_scale[i..i + len].copy_from_slice(src);
    }

    /// Copies `keep.seen[o..o + len]` into `self.seen[i..i + len]`.
    #[inline]
    pub(in crate::runtime::paint) fn copy_kept_seen(&mut self, i: usize, o: usize, len: usize) {
        self.seen.copy_range_from(i, &self.keep.seen, o, len);
        self.keep.copy_scene_stamps(i, o, len);
    }

    /// Debug self-check: compares `self.drawn_scale[r..r + len]` with `keep.drawn_scale[o..o + len]`,
    /// treating empty lazy buffers as all `1.0`.
    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime::paint) fn kept_drawn_scale_eq(&self, r: usize, o: usize, len: usize) -> bool {
        let cur = &self.drawn_scale;
        let prev = &self.keep.drawn_scale;
        match (cur.is_empty(), prev.is_empty()) {
            (true, true) => true,
            (true, false) => prev[o..o + len].iter().all(|&v| v == 1.0),
            (false, true) => cur[r..r + len].iter().all(|&v| v == 1.0),
            (false, false) => cur[r..r + len] == prev[o..o + len],
        }
    }

    /// Debug self-check: compares `self.seen[r..r + len]` with `keep.seen[o..o + len]`.
    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime::paint) fn kept_seen_eq(&self, r: usize, o: usize, len: usize) -> bool {
        self.seen.range_eq(r, &self.keep.seen, o, len)
    }
}
