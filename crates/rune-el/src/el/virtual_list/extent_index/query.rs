//! Prefix sums ([`RowExtentIndex::offset_of`], [`RowExtentIndex::row_end`]) and inverse offset
//! lookups ([`RowExtentIndex::index_at_offset_with_pad`] and the `first_*_with_pad` partitions)
//! over a [`RowExtentIndex`], all in wide `f64` precision.

use super::RowExtentIndex;
use super::tree::{Node, Root};

#[derive(Clone, Copy)]
enum PartitionKind {
    /// Smallest `r` with `pad + sum(r + 1) + (r + 1) * gap > y`.
    StepLe,
    /// Smallest `r` with `pad + sum(r + 1) + r * gap > y` (`row_end(r + 1) > y`).
    RowEndLe,
    /// Smallest `r` with `pad + sum(r) + r * gap >= y` (`offset_of(r) >= y`).
    RowStartLt,
}

impl PartitionKind {
    #[inline]
    fn skip_span(self, pad: f64, y: f64, end_raw: f64, end_idx: usize, gap: f64) -> bool {
        match self {
            Self::StepLe => pad + (end_raw + (end_idx as f64) * gap) <= y,
            Self::RowEndLe => pad + (end_raw + ((end_idx - 1) as f64) * gap) <= y,
            Self::RowStartLt => pad + (end_raw + (end_idx as f64) * gap) < y,
        }
    }

    #[inline]
    fn search_run(self, pad: f64, y: f64, idx: usize, raw_sum: f64, r_ext: f64, count: usize, gap: f64) -> usize {
        let (mut lo, mut hi) = (0usize, count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let advance = match self {
                Self::StepLe => {
                    let step = (raw_sum + ((mid + 1) as f64) * r_ext) + ((idx + mid + 1) as f64) * gap;
                    pad + step <= y
                }
                Self::RowEndLe => {
                    let end = (raw_sum + ((mid + 1) as f64) * r_ext) + ((idx + mid) as f64) * gap;
                    pad + end <= y
                }
                Self::RowStartLt => {
                    let start = (raw_sum + (mid as f64) * r_ext) + ((idx + mid) as f64) * gap;
                    pad + start < y
                }
            };
            if advance { lo = mid + 1; } else { hi = mid; }
        }
        idx + lo
    }
}

impl RowExtentIndex {
    fn sum_extents(&self, count: usize) -> f64 {
        let len = self.len();
        let mut rem = count.min(len);
        if rem == 0 { return 0.0; }
        if rem == len { return self.summary().extent(self.default_extent); }
        match &self.root {
            Root::Empty => 0.0,
            Root::Single(r, _) => (rem as f64) * r.resolved(self.default_extent),
            Root::Tree(root) => {
                let (mut cur, mut acc) = (root.as_ref(), 0.0_f64);
                loop {
                    match cur {
                        Node::Leaf { runs, .. } => {
                            for &r in runs {
                                let take = rem.min(r.count);
                                acc += (take as f64) * r.resolved(self.default_extent);
                                rem -= take;
                                if rem == 0 { break; }
                            }
                            return acc;
                        }
                        Node::Internal { children, .. } => {
                            let mut next = None;
                            for c in children {
                                let cs = c.summary();
                                if rem >= cs.count {
                                    acc += cs.extent(self.default_extent);
                                    rem -= cs.count;
                                    if rem == 0 { return acc; }
                                } else {
                                    next = Some(c);
                                    break;
                                }
                            }
                            let Some(child) = next else { return acc };
                            cur = child;
                        }
                    }
                }
            }
        }
    }

    fn partition(&self, kind: PartitionKind, pad: f64, y: f64) -> usize {
        let n = self.len();
        if n == 0 || y.is_nan() || y == f64::NEG_INFINITY { return 0; }
        if y == f64::INFINITY { return n; }
        let (default, gap) = (self.default_extent, self.gap);
        match &self.root {
            Root::Empty => 0,
            Root::Single(r, _) => kind.search_run(pad, y, 0, 0.0, r.resolved(default), r.count, gap),
            Root::Tree(root) => {
                let (mut cur, mut idx, mut raw_sum) = (root.as_ref(), 0usize, 0.0_f64);
                loop {
                    match cur {
                        Node::Leaf { runs, .. } => {
                            for &r in runs {
                                let r_ext = r.resolved(default);
                                let span = (r.count as f64) * r_ext;
                                if kind.skip_span(pad, y, raw_sum + span, idx + r.count, gap) {
                                    raw_sum += span;
                                    idx += r.count;
                                } else {
                                    return kind.search_run(pad, y, idx, raw_sum, r_ext, r.count, gap);
                                }
                            }
                            return idx;
                        }
                        Node::Internal { children, .. } => {
                            let mut next = None;
                            for c in children {
                                let cs = c.summary();
                                let span = cs.extent(default);
                                if kind.skip_span(pad, y, raw_sum + span, idx + cs.count, gap) {
                                    raw_sum += span;
                                    idx += cs.count;
                                } else {
                                    next = Some(c);
                                    break;
                                }
                            }
                            let Some(child) = next else { return idx };
                            cur = child;
                        }
                    }
                }
            }
        }
    }

    /// Logical start offset (`f64`) of row `index` in `O(log N)`. For `index >= self.len()`,
    /// returns [`Self::total_extent`] (without a trailing gap after the last row).
    #[inline]
    #[doc(hidden)] pub fn offset_of(&self, index: usize) -> f64 {
        let n = self.len();
        let k = index.min(n);
        if k == 0 {
            0.0
        } else if k < n {
            self.sum_extents(k) + (k as f64) * self.gap
        } else {
            self.sum_extents(n) + ((n - 1) as f64) * self.gap
        }
    }

    /// Logical end offset (`f64`) of the first `count` rows (trailing edge of row `count - 1`,
    /// excluding the gap after it), in `O(log N)`.
    #[inline]
    #[doc(hidden)] pub fn row_end(&self, count: usize) -> f64 {
        let k = count.min(self.len());
        if k == 0 { 0.0 } else { self.sum_extents(k) + ((k - 1) as f64) * self.gap }
    }

    #[inline]
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn index_at_offset(&self, y: f64) -> (usize, f64) {
        self.index_at_offset_with_pad(0.0, y)
    }

    /// Like [`Self::index_at_offset`], with leading padding `pad` included in `f64` comparisons.
    #[doc(hidden)] pub fn index_at_offset_with_pad(&self, pad: f64, y: f64) -> (usize, f64) {
        let n = self.len();
        if n == 0 || y.is_nan() { return (0, 0.0); }
        if !y.is_finite() {
            return if y.is_sign_positive() {
                (n - 1, self.extent_of(n - 1).unwrap_or(0.0))
            } else {
                (0, 0.0)
            };
        }
        let row = self.partition(PartitionKind::StepLe, pad, y).min(n - 1);
        (row, (y - (pad + self.offset_of(row))).max(0.0))
    }

    #[inline]
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn first_ending_after(&self, y: f64) -> usize {
        self.first_ending_after_with_pad(0.0, y)
    }

    #[inline]
    #[doc(hidden)] pub fn first_ending_after_with_pad(&self, pad: f64, y: f64) -> usize {
        self.partition(PartitionKind::RowEndLe, pad, y)
    }

    #[inline]
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn first_starting_at_or_after(&self, y: f64) -> usize {
        self.first_starting_at_or_after_with_pad(0.0, y)
    }

    #[inline]
    #[doc(hidden)] pub fn first_starting_at_or_after_with_pad(&self, pad: f64, y: f64) -> usize {
        self.partition(PartitionKind::RowStartLt, pad, y)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn visible_range(&self, camera_origin: f64, viewport_extent: f64) -> std::ops::Range<usize> {
        if self.is_empty() || !camera_origin.is_finite() || !viewport_extent.is_finite() {
            return 0..0;
        }
        let start = self.first_ending_after(camera_origin);
        let end = self.first_starting_at_or_after(camera_origin + viewport_extent.max(0.0)).max(start);
        start..end
    }

    #[inline]
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn local_bounds(&self, index: usize, camera_origin: f64) -> Option<(f32, f32)> {
        let ext = self.extent_of(index)?;
        let start = self.offset_of(index);
        Some(((start - camera_origin) as f32, (start + ext - camera_origin) as f32))
    }
}
