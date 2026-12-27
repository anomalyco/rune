//! Dynamic 2D occupancy bitset for CSS Grid §8.5 auto-placement.

use crate::length::MAX_GRID_TRACKS;

const MAX_OCC_WORDS: usize = (MAX_GRID_TRACKS * MAX_GRID_TRACKS).div_ceil(64);
const COL_ANY_WORDS: usize = MAX_GRID_TRACKS.div_ceil(64);

/// Dynamic 2D occupancy grid stored in `scratch.grid_occ` (row-major: `r * stride + c`).
pub(crate) struct Occupancy<'a> {
    bits: &'a mut Vec<u64>,
    /// Bit `c` is set iff column `c` has at least one occupied cell in `0..rows`.
    col_any: [u64; COL_ANY_WORDS],
    stride: usize,
    rows: usize,
}

fn reserve_occ_words(bits: &mut Vec<u64>, words: usize) {
    let cap = bits.capacity();
    if words > cap {
        let target = words.max(cap.saturating_mul(2)).min(MAX_OCC_WORDS);
        bits.reserve_exact(target - bits.len());
    }
}

/// Returns `(w0, w1, first_mask, last_mask)` for `start..end` (`start < end <= bits.len() * 64`).
/// Shift counts remain in `0..=63`.
#[inline]
fn range_masks(start: usize, end: usize) -> (usize, usize, u64, u64) {
    let last = end - 1;
    (start >> 6, last >> 6, !0u64 << (start & 63), !0u64 >> (63 - (last & 63)))
}

#[inline]
pub(super) fn range_is_clear(bits: &[u64], start: usize, end: usize) -> bool {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        return (bits[w0] & first & last) == 0;
    }
    (bits[w0] & first) == 0 && (bits[w1] & last) == 0 && bits[w0 + 1..w1].iter().all(|&w| w == 0)
}

#[inline]
fn range_set(bits: &mut [u64], start: usize, end: usize) {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        bits[w0] |= first & last;
        return;
    }
    bits[w0] |= first;
    bits[w0 + 1..w1].fill(!0u64);
    bits[w1] |= last;
}

#[inline]
fn range_is_full(bits: &[u64], start: usize, end: usize) -> bool {
    let (w0, w1, first, last) = range_masks(start, end);
    if w0 == w1 {
        let mask = first & last;
        return (bits[w0] & mask) == mask;
    }
    // Check the trailing word first so left-to-right fills reject in one word until complete.
    (bits[w1] & last) == last
        && (bits[w0] & first) == first
        && bits[w0 + 1..w1].iter().all(|&w| w == !0u64)
}

impl<'a> Occupancy<'a> {
    pub(crate) fn new(bits: &'a mut Vec<u64>, cols: usize, rows: usize) -> Self {
        bits.clear();
        let stride = cols.clamp(1, MAX_GRID_TRACKS);
        let rows = rows.min(MAX_GRID_TRACKS);
        let words = stride.saturating_mul(rows).div_ceil(64);
        if bits.capacity() > MAX_OCC_WORDS {
            *bits = Vec::new();
        }
        reserve_occ_words(bits, words);
        bits.resize(words, 0);
        Self { bits, col_any: [0u64; COL_ANY_WORDS], stride, rows }
    }

    pub(crate) fn ensure(&mut self, need_cols: usize, need_rows: usize) {
        let (need_cols, need_rows) = (need_cols.min(MAX_GRID_TRACKS), need_rows.min(MAX_GRID_TRACKS));
        if need_cols > self.stride {
            let (old_stride, old_rows) = (self.stride, self.rows);
            let new_stride = need_cols.max(old_stride.saturating_mul(2)).min(MAX_GRID_TRACKS);
            let new_rows = old_rows.max(need_rows);
            let new_words = new_stride.saturating_mul(new_rows).div_ceil(64);
            debug_assert!(new_stride > old_stride);
            if new_words > self.bits.len() {
                reserve_occ_words(self.bits, new_words);
                self.bits.resize(new_words, 0);
            }
            // Row 0 keeps identical indices; for `r >= 1`, `ni > oi`, so clearing each masked word
            // and scattering set bits in reverse word and bit order preserves unread source bits.
            if old_rows > 1 {
                let (w0, w1, first, last) = range_masks(old_stride, old_rows * old_stride);
                let delta = new_stride - old_stride;
                for w in (w0..=w1).rev() {
                    let mut mask = if w == w0 { first } else { !0u64 };
                    if w == w1 { mask &= last; }
                    let mut word = self.bits[w] & mask;
                    if word == 0 { continue; }
                    self.bits[w] &= !word;
                    while word != 0 {
                        let bit = 63 - word.leading_zeros() as usize;
                        word &= !(1u64 << bit);
                        let oi = (w << 6) + bit;
                        let ni = oi + (oi / old_stride) * delta;
                        self.bits[ni >> 6] |= 1u64 << (ni & 63);
                    }
                }
            }
            (self.stride, self.rows) = (new_stride, new_rows);
        } else if need_rows > self.rows {
            self.rows = need_rows;
            let words = self.stride.saturating_mul(self.rows).div_ceil(64);
            if words > self.bits.len() {
                reserve_occ_words(self.bits, words);
                self.bits.resize(words, 0);
            }
        }
    }

    #[inline]
    pub(crate) fn is_free(&self, c0: usize, c1: usize, r0: usize, r1: usize) -> bool {
        let (c_end, r_end) = (c1.min(self.stride), r1.min(self.rows));
        if c0 >= c_end || r0 >= r_end || range_is_clear(&self.col_any, c0, c_end) {
            return true;
        }
        if r0 == 0 && r_end == self.rows {
            return false;
        }
        (r0..r_end)
            .all(|r| range_is_clear(self.bits, r * self.stride + c0, r * self.stride + c_end))
    }

    /// Returns the largest row `r` in `r0..r1` with an occupied cell in `c0..c1`, or `None` if
    /// the rectangle is completely free. Callers scanning downward can jump to `r + 1`.
    #[inline]
    pub(super) fn last_occupied_row(&self, c0: usize, c1: usize, r0: usize, r1: usize) -> Option<usize> {
        let (c_end, r_end) = (c1.min(self.stride), r1.min(self.rows));
        if c0 >= c_end || r0 >= r_end || range_is_clear(&self.col_any, c0, c_end) {
            return None;
        }
        (r0..r_end)
            .rev()
            .find(|&r| !range_is_clear(self.bits, r * self.stride + c0, r * self.stride + c_end))
    }

    /// Smallest column in `start_c..limit_c` with no occupied cell in `0..self.rows`
    /// (or `limit_c` if every column in that range is non-empty).
    #[inline]
    pub(super) fn next_empty_col(&self, start_c: usize, limit_c: usize) -> usize {
        if start_c >= limit_c || start_c >= self.stride {
            return start_c.min(limit_c);
        }
        let end = limit_c.min(self.stride);
        let (mut w, end_w, mut mask) = (start_c >> 6, (end - 1) >> 6, !0u64 << (start_c & 63));
        while w <= end_w {
            let free = (!self.col_any[w]) & mask;
            if free != 0 {
                return ((w << 6) + free.trailing_zeros() as usize).min(end);
            }
            w += 1;
            mask = !0u64;
        }
        end
    }

    #[inline]
    pub(crate) fn mark(&mut self, c0: usize, c1: usize, r0: usize, r1: usize) {
        if c0 >= c1 || r0 >= r1 {
            return;
        }
        self.ensure(c1, r1);
        let (c_end, r_end) = (c1.min(self.stride), r1.min(self.rows));
        if c0 < c_end && r0 < r_end {
            range_set(&mut self.col_any, c0, c_end);
            for r in r0..r_end {
                range_set(self.bits, r * self.stride + c0, r * self.stride + c_end);
            }
        }
    }

    /// Smallest free column in `start_c..limit_c` for row `r` (or `limit_c` if all are occupied;
    /// `start_c` when `r >= self.rows` or `start_c >= self.stride` and `start_c < limit_c`).
    #[inline]
    pub(super) fn next_free_in_row(&self, r: usize, start_c: usize, limit_c: usize) -> usize {
        if start_c >= limit_c || r >= self.rows || start_c >= self.stride {
            return start_c.min(limit_c);
        }
        let base = r * self.stride;
        let (start, end) = (base + start_c, base + limit_c.min(self.stride));
        let (mut w, end_w, mut mask) = (start >> 6, (end - 1) >> 6, !0u64 << (start & 63));
        while w <= end_w {
            let free = (!self.bits[w]) & mask;
            if free != 0 {
                return ((w << 6) + free.trailing_zeros() as usize).min(end) - base;
            }
            w += 1;
            mask = !0u64;
        }
        end - base
    }

    #[inline]
    pub(super) fn find_free_col(&self, mut c: usize, max_c: usize, sp_c: usize, r0: usize, r1: usize) -> usize {
        while c < max_c {
            c = self.next_free_in_row(r0, c, max_c);
            if c >= max_c || (sp_c == 1 && r1 == r0 + 1) || self.is_free(c, c + sp_c, r0, r1) {
                break;
            }
            c += 1;
        }
        c
    }

    #[inline]
    pub(super) fn is_row_full(&self, r: usize, limit_c: usize) -> bool {
        limit_c == 0
            || (r < self.rows
                && limit_c <= self.stride
                && range_is_full(self.bits, r * self.stride, r * self.stride + limit_c))
    }

    /// Advances `col_first_free` after marking `(cols, rows)`; skips `r0 > col_first_free[c]`
    /// so interior holes left by multi-track spans remain reachable.
    #[inline]
    pub(super) fn advance_col_free(&self, cf: &mut Vec<usize>, cols: (usize, usize), rows: (usize, usize)) {
        let (c0, c_end) = (cols.0, cols.1.min(self.stride));
        let (r0, r_end) = (rows.0, rows.1.min(self.rows));
        if c0 >= c_end || r0 >= r_end { return; }
        if r0 == 0 && cf.len() < c_end { cf.resize(c_end, 0); }
        for c in c0..c_end.min(cf.len()) {
            if r0 > cf[c] { continue; }
            let mut r = cf[c].max(r_end);
            let mut idx = r * self.stride + c;
            while r < self.rows && (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0 {
                (r, idx) = (r + 1, idx + self.stride);
            }
            cf[c] = r;
        }
    }

    #[inline]
    pub(super) fn sync_open(&self, cur: &mut usize, lim: &mut usize, target: usize, span: (usize, usize), cf: Option<&[usize]>) {
        if target > *lim { (*cur, *lim) = (0, target); }
        let pos = *cur;
        if !(span.0..span.1).contains(&pos) { return; }
        let cap = if cf.is_some() { self.stride } else { self.rows };
        while *cur < cap && cf.map_or_else(|| self.is_row_full(*cur, *lim), |s| s.get(*cur).copied().unwrap_or(0) >= *lim) {
            *cur += 1;
        }
    }

    #[inline]
    pub(super) fn col_stride(&self) -> usize {
        self.stride
    }

    #[inline]
    pub(super) fn row_count(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub(crate) fn stride(&self) -> usize {
        self.stride
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    #[cfg(test)]
    pub(crate) fn bits(&self) -> &[u64] {
        self.bits
    }
}
