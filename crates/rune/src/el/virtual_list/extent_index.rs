//! Chunked order-statistic B-tree (`RowExtentIndex`) mapping row indices to exact `f64`
//! cumulative extents, with run-length compressed default-height, uniform, and generation-tagged
//! spans.
//!
//! Storing subtree `(count, default_count, custom_extent, min_gen)` summaries with full leaf/node
//! recomputation along updated paths avoids incremental floating-point subtraction drift,
//! supports `O(1)` updates to `default_extent`, inter-row `gap`, and whole-list generation
//! invalidation, and keeps 10M+ uniform or sparsely measured lists to a tiny memory footprint
//! (zero heap allocations while uniform). All cumulative offsets and inverse lookups stay in
//! `f64`; callers rebase against the wide camera origin in `f64` before casting local coordinates
//! to `f32`.

use std::ops::Range;

mod gens;
mod tree;

use gens::{
    LeafGens, first_stale_in_node, last_stale_in_node, normalize_generations_in_node,
    raw_extent_and_gen,
};
use tree::{
    DEFAULT_SENTINEL, Node, Root, Run, Summary, build_tree_coalesced, checked_count_add,
    extend_first_if_same, extend_last_if_same, join_opt, normalize_extent, push_coalesced,
    root_from_coalesced, root_from_opt_node, set_run_in_node, split_tree,
};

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

/// Chunked order-statistic B-tree indexing variable row extents in wide `f64` precision.
///
/// Consecutive default-height and uniform-height rows are run-length compressed, so millions of
/// estimated or uniform rows occupy zero or negligible heap memory while supporting `O(log N)`
/// point updates ([`Self::set_extent`], [`Self::clear_extent`]), `O(log N + K)` mid-list splices
/// ([`Self::splice`], [`Self::splice_default`], [`Self::prepend`], [`Self::append`],
/// [`Self::replace_range_fresh`]), `O(log N)` prefix queries ([`Self::offset_of`],
/// [`Self::row_end`]), `O(log N)` inverse lookup ([`Self::index_at_offset`]), `O(1)` updates to
/// `default_extent` and inter-row `gap`, and `O(1)` generation-based whole-list invalidation
/// ([`Self::invalidate_generation`]) with `O(log N)` stale-block discovery.
#[derive(Clone, Debug, Default)]
pub(crate) struct RowExtentIndex {
    default_extent: f64,
    gap: f64,
    generation: u32,
    mutation_gen: u64,
    root: Root,
}

impl RowExtentIndex {
    /// Creates an index of `len` rows inheriting `default_extent` with zero inter-row gap.
    /// Allocates zero heap memory regardless of `len`.
    #[cfg(test)]
    pub(crate) fn new(len: usize, default_extent: f64) -> Self {
        Self::with_gap(len, default_extent, 0.0)
    }

    /// Creates an index of `len` rows inheriting `default_extent` and inter-row `gap`.
    /// Allocates zero heap memory regardless of `len`.
    pub(crate) fn with_gap(len: usize, default_extent: f64, gap: f64) -> Self {
        let root = if len == 0 { Root::Empty } else { Root::Single(Run::default_run(len), 0) };
        Self {
            default_extent: normalize_extent(default_extent),
            gap: normalize_extent(gap),
            generation: 0,
            mutation_gen: 0,
            root,
        }
    }

    /// Bulk-loads an index in `O(N)` from per-row optional extents (`None` inherits
    /// `default_extent`, `Some(h)` stores an explicit extent pinned against future
    /// [`Self::set_default_extent`] updates). Adjacent equal runs are coalesced automatically.
    #[cfg(test)]
    pub(crate) fn from_extents(
        default_extent: f64,
        gap: f64,
        extents: impl IntoIterator<Item = Option<f64>>,
    ) -> Self {
        let mut builder = ExtentBuilder::new();
        for ext in extents {
            builder.push(ext);
        }
        builder.finish(default_extent, gap)
    }

    fn from_coalesced_runs(default_extent: f64, gap: f64, runs: Vec<Run>) -> Self {
        Self {
            default_extent: normalize_extent(default_extent),
            gap: normalize_extent(gap),
            generation: 0,
            mutation_gen: 0,
            root: root_from_coalesced(runs, 0),
        }
    }

    #[inline]
    fn summary(&self) -> Summary {
        match &self.root {
            Root::Empty => Summary::ZERO,
            Root::Single(r, g) => r.summary_with_gen(*g),
            Root::Tree(n) => n.summary(),
        }
    }

    /// Number of indexed rows (`O(1)`).
    #[inline]
    pub(crate) fn len(&self) -> usize { self.summary().count }

    /// Whether the index holds zero rows (`O(1)`).
    #[inline]
    pub(crate) fn is_empty(&self) -> bool { matches!(self.root, Root::Empty) }

    /// Active generation counter (`O(1)`). Runs with generation `< self.generation()` are stale.
    #[inline]
    pub(crate) fn generation(&self) -> u32 { self.generation }

    /// Monotonic counter bumped on every extent, gap, default-extent, splice, or generation update.
    #[inline]
    pub(crate) fn extents_gen(&self) -> u64 { self.mutation_gen }

    /// Carries monotonic [`Self::extents_gen`] forward across a full `RowExtentIndex` rebuild.
    #[inline]
    pub(crate) fn advance_extents_gen_from(&mut self, prev: u64) {
        self.mutation_gen = prev.wrapping_add(1);
    }

    /// Whether any row in the index belongs to an older generation than [`Self::generation`] (`O(1)`).
    #[inline]
    pub(crate) fn has_stale(&self) -> bool {
        !self.is_empty() && self.summary().min_gen < self.generation
    }

    /// Advances the active generation in `O(1)` (zero tree traversal), marking all existing runs
    /// as old-generation blocks while preserving their prior extents as continuous placeholders.
    pub(crate) fn invalidate_generation(&mut self) -> u32 {
        if self.is_empty() {
            return self.generation;
        }
        if self.generation == u32::MAX {
            match &mut self.root {
                Root::Empty => {}
                Root::Single(_, g) => *g = u32::from(*g == u32::MAX),
                Root::Tree(n) => normalize_generations_in_node(n, u32::MAX),
            }
            self.generation = 2;
        } else {
            self.generation += 1;
        }
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        self.generation
    }

    /// Returns whether row `index` belongs to an older generation (`O(log N)`).
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_row_stale(&self, index: usize) -> bool {
        self.raw_extent_and_gen_of(index).is_some_and(|(_, g)| g < self.generation)
    }

    /// Returns the first contiguous stale run range and its generation intersecting `range`,
    /// in `O(log N)` (`O(1)` when no stale rows exist).
    pub(crate) fn first_stale_with_gen(&self, range: Range<usize>) -> Option<(Range<usize>, u32)> {
        let len = self.len();
        let lo = range.start.min(len);
        let hi = range.end.min(len);
        if lo >= hi || !self.has_stale() {
            return None;
        }
        match &self.root {
            Root::Empty => None,
            Root::Single(_, g) => (*g < self.generation).then_some((lo..hi, *g)),
            Root::Tree(n) => first_stale_in_node(n, 0, lo..hi, self.generation),
        }
    }

    /// Returns the first contiguous stale run range intersecting `range`, in `O(log N)` (`O(1)` when
    /// no stale rows exist).
    #[inline]
    pub(crate) fn first_stale_in(&self, range: Range<usize>) -> Option<Range<usize>> {
        self.first_stale_with_gen(range).map(|(r, _)| r)
    }

    /// Sets the active generation directly for testing `u32::MAX` wraparound normalization.
    #[cfg(test)]
    pub(crate) fn set_generation_for_test(&mut self, generation: u32) {
        self.generation = generation;
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    /// Returns the last contiguous stale run range intersecting `range`, in `O(log N)` (`O(1)` when
    /// no stale rows exist).
    pub(crate) fn last_stale_in(&self, range: Range<usize>) -> Option<Range<usize>> {
        let len = self.len();
        let lo = range.start.min(len);
        let hi = range.end.min(len);
        if lo >= hi || !self.has_stale() {
            return None;
        }
        match &self.root {
            Root::Empty => None,
            Root::Single(_, g) => (*g < self.generation).then_some(lo..hi),
            Root::Tree(n) => last_stale_in_node(n, 0, lo..hi, self.generation),
        }
    }

    /// Whether any row in `range` belongs to an older generation (`O(log N)`, `O(1)` when clean).
    #[inline]
    pub(crate) fn has_stale_in(&self, range: Range<usize>) -> bool {
        self.first_stale_in(range).is_some()
    }

    /// Number of rows currently inheriting [`Self::default_extent`] (`O(1)`).
    #[inline]
    pub(crate) fn default_count(&self) -> usize { self.summary().default_count }

    /// Number of rows currently carrying an explicit extent (`O(1)`).
    #[cfg(test)]
    #[inline]
    pub(crate) fn explicit_count(&self) -> usize {
        let s = self.summary();
        s.count - s.default_count
    }

    /// Fallback extent applied to every default (unmeasured) row, in logical points.
    #[cfg(test)]
    #[inline]
    pub(crate) fn default_extent(&self) -> f64 { self.default_extent }

    /// Updates the fallback extent for all default rows in `O(1)`. Rows with explicit extents
    /// set via [`Self::set_extent`] keep their values unchanged. Returns `true` when at least one
    /// default row exists and the value changed.
    #[inline]
    pub(crate) fn set_default_extent(&mut self, extent: f64) -> bool {
        let next = normalize_extent(extent);
        if next.to_bits() == self.default_extent.to_bits() {
            return false;
        }
        self.default_extent = next;
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        self.default_count() > 0
    }

    /// Inter-row gap between adjacent rows, in logical points.
    #[cfg(test)]
    #[inline]
    pub(crate) fn gap(&self) -> f64 { self.gap }

    /// Updates the inter-row gap in `O(1)`. Returns `true` when the gap changed and at least two
    /// rows exist.
    #[inline]
    pub(crate) fn set_gap(&mut self, gap: f64) -> bool {
        let next = normalize_extent(gap);
        if next.to_bits() == self.gap.to_bits() {
            return false;
        }
        self.gap = next;
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        self.len() > 1
    }


    /// Reverts all rows to inherit [`Self::default_extent`] in `O(1)`, keeping [`Self::len`] and
    /// releasing all tree heap allocations.
    #[inline]
    pub(crate) fn reset_all_to_default(&mut self) {
        let len = self.len();
        self.root = if len == 0 {
            Root::Empty
        } else {
            Root::Single(Run::default_run(len), self.generation)
        };
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    /// Total content extent of all rows including inter-row gaps (no trailing gap), in `O(1)`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn total_extent(&self) -> f64 {
        let s = self.summary();
        if s.count == 0 { 0.0 } else { s.extent(self.default_extent) + ((s.count - 1) as f64) * self.gap }
    }

    /// Number of compressed runs currently stored.
    #[cfg(test)]
    pub(crate) fn run_count(&self) -> usize {
        match &self.root {
            Root::Empty => 0,
            Root::Single(..) => 1,
            Root::Tree(n) => n.run_count(),
        }
    }

    /// Current B-tree height (`0` for empty, single-run, or root leaf).
    #[cfg(test)]
    pub(crate) fn tree_height(&self) -> u8 {
        match &self.root {
            Root::Empty | Root::Single(..) => 0,
            Root::Tree(n) => n.height(),
        }
    }

    /// Approximate heap bytes retained by B-tree nodes and run buffers (`0` while empty or uniform).
    pub(crate) fn estimated_bytes(&self) -> usize {
        match &self.root {
            Root::Empty | Root::Single(..) => 0,
            Root::Tree(n) => std::mem::size_of::<Node>().saturating_add(n.heap_bytes()),
        }
    }

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.estimated_bytes()
    }

    fn raw_extent_and_gen_of(&self, index: usize) -> Option<(f64, u32)> {
        match &self.root {
            Root::Empty => None,
            Root::Single(r, g) => (index < r.count).then_some((r.extent, *g)),
            Root::Tree(n) if index >= n.summary().count => None,
            Root::Tree(n) => raw_extent_and_gen(n, index),
        }
    }

    /// Resolved extent of row `index` in `O(log N)`, or `None` if `index >= self.len()`.
    #[inline]
    pub(crate) fn extent_of(&self, index: usize) -> Option<f64> {
        let (raw, _) = self.raw_extent_and_gen_of(index)?;
        Some(if raw < 0.0 { self.default_extent } else { raw })
    }

    /// Whether row `index` carries an explicit extent rather than inheriting
    /// [`Self::default_extent`], in `O(log N)`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_explicit(&self, index: usize) -> bool {
        self.raw_extent_and_gen_of(index).is_some_and(|(raw, _)| raw >= 0.0)
    }

    /// Sets an explicit extent for row `index` at the current generation in `O(log N)`.
    /// Returns `true` when the resolved numeric extent changed.
    pub(crate) fn set_extent(&mut self, index: usize, extent: f64) -> bool {
        self.set_raw(index, normalize_extent(extent))
    }

    /// Reverts row `index` to inherit [`Self::default_extent`] at the current generation in
    /// `O(log N)`. Returns `true` when the resolved numeric extent changed.
    pub(crate) fn clear_extent(&mut self, index: usize) -> bool {
        self.set_raw(index, DEFAULT_SENTINEL)
    }

    fn set_raw(&mut self, index: usize, target_raw: f64) -> bool {
        let target_gen = self.generation;
        let target_resolved = if target_raw < 0.0 { self.default_extent } else { target_raw };
        let old_raw = match &mut self.root {
            Root::Empty => return false,
            Root::Single(run, run_gen) => {
                if index >= run.count { return false; }
                let orig = *run;
                let orig_gen = *run_gen;
                if orig.extent.to_bits() == target_raw.to_bits() && orig_gen == target_gen {
                    return false;
                }
                if orig.count == 1 {
                    run.extent = target_raw;
                    *run_gen = target_gen;
                } else {
                    let mut runs = Vec::with_capacity(3);
                    if index > 0 {
                        runs.push(Run { count: index, extent: orig.extent });
                    }
                    runs.push(Run { count: 1, extent: target_raw });
                    if index + 1 < orig.count {
                        runs.push(Run { count: orig.count - index - 1, extent: orig.extent });
                    }
                    let leaf = if orig_gen == target_gen {
                        Node::leaf_uniform(runs, target_gen)
                    } else {
                        let mut gens = Vec::with_capacity(runs.len());
                        if index > 0 { gens.push(orig_gen); }
                        gens.push(target_gen);
                        if index + 1 < orig.count { gens.push(orig_gen); }
                        Node::leaf_with_gens(runs, LeafGens::Mixed(gens))
                    };
                    self.root = Root::Tree(Box::new(leaf));
                }
                orig.extent
            }
            Root::Tree(node) => {
                if index >= node.summary().count { return false; }
                let (old_raw, split) = set_run_in_node(node, index, target_raw, target_gen, true);
                if let Some(right) = split {
                    let old_root = std::mem::replace(&mut self.root, Root::Empty);
                    if let Root::Tree(left) = old_root {
                        let h = left.height() + 1;
                        self.root = Root::Tree(Box::new(Node::internal(h, vec![*left, right])));
                    }
                } else if let Node::Leaf { runs, gens, .. } = node.as_ref()
                    && runs.len() == 1
                {
                    self.root = Root::Single(runs[0], gens.first());
                }
                old_raw
            }
        };
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        let old_resolved = if old_raw < 0.0 { self.default_extent } else { old_raw };
        old_resolved.to_bits() != target_resolved.to_bits()
    }

    /// Replaces `range` with fresh coalesced runs tagged at [`Self::generation`] in `O(log N + K)`.
    pub(crate) fn replace_range_fresh(
        &mut self,
        range: Range<usize>,
        replacement: impl IntoIterator<Item = Option<f64>>,
    ) {
        let mut runs = Vec::new();
        for ext in replacement {
            push_coalesced(&mut runs, Run::from_opt(1, ext));
        }
        self.splice_coalesced_with_gen(range, runs, self.generation);
    }

    /// Replaces `range` with `replacement` extents in `O(log N + K)` using B-tree split and join.
    #[cfg(test)]
    pub(crate) fn splice(&mut self, range: Range<usize>, replacement: impl IntoIterator<Item = Option<f64>>) {
        self.replace_range_fresh(range, replacement);
    }

    /// Replaces `range` with `insert_count` default-height rows as a single compressed run in `O(log N)`.
    #[cfg(test)]
    pub(crate) fn splice_default(&mut self, range: Range<usize>, insert_count: usize) {
        let runs = if insert_count == 0 { Vec::new() } else { vec![Run::default_run(insert_count)] };
        self.splice_coalesced_with_gen(range, runs, self.generation);
    }

    /// Appends `extents` at the end of the index in `O(log N + K)`.
    #[cfg(test)]
    pub(crate) fn append(&mut self, extents: impl IntoIterator<Item = Option<f64>>) {
        let end = self.len();
        self.splice(end..end, extents);
    }

    /// Appends `count` default-height rows at the end in `O(log N)` (`O(1)` while empty/uniform).
    pub(crate) fn append_default(&mut self, count: usize) {
        if count == 0 { return; }
        let end = self.len();
        self.splice_coalesced_with_gen(end..end, vec![Run::default_run(count)], self.generation);
    }

    /// Appends `count` default-height rows tagged as stale (`generation - 1`) while lazy
    /// reconciliation is pending so the newly appended rows are reconciled before use.
    pub(crate) fn append_stale(&mut self, count: usize) {
        if count == 0 { return; }
        let end = self.len();
        let stale_gen = self.generation.saturating_sub(1);
        self.splice_coalesced_with_gen(end..end, vec![Run::default_run(count)], stale_gen);
    }

    /// Prepends `extents` at index `0` in `O(log N + K)`.
    #[cfg(test)]
    pub(crate) fn prepend(&mut self, extents: impl IntoIterator<Item = Option<f64>>) {
        self.splice(0..0, extents);
    }

    /// Prepends `count` default-height rows at index `0` in `O(log N)` (`O(1)` while empty/uniform).
    #[cfg(test)]
    pub(crate) fn prepend_default(&mut self, count: usize) {
        if count == 0 { return; }
        self.splice_coalesced_with_gen(0..0, vec![Run::default_run(count)], self.generation);
    }

    fn splice_coalesced_with_gen(&mut self, range: Range<usize>, new_runs: Vec<Run>, target_gen: u32) {
        let len = self.len();
        assert!(
            range.start <= range.end && range.end <= len,
            "RowExtentIndex::splice range {range:?} out of bounds for len {len}"
        );
        let (start, end) = (range.start, range.end);
        if start == end && new_runs.is_empty() { return; }
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        let inserted = new_runs.iter().fold(0usize, |acc, r| checked_count_add(acc, r.count));
        let _ = checked_count_add(len - (end - start), inserted);
        if start == 0 && end == len {
            self.root = root_from_coalesced(new_runs, target_gen);
            return;
        }
        if start == len && new_runs.len() == 1 && self.try_extend_edge(new_runs[0], target_gen, true) {
            return;
        }
        if end == 0 && new_runs.len() == 1 && self.try_extend_edge(new_runs[0], target_gen, false) {
            return;
        }
        let old = std::mem::replace(&mut self.root, Root::Empty);
        match old {
            Root::Empty => self.root = root_from_coalesced(new_runs, target_gen),
            Root::Single(orig, orig_gen) => {
                if orig_gen == target_gen {
                    let mut combined = Vec::with_capacity(new_runs.len() + 2);
                    if start > 0 { push_coalesced(&mut combined, Run { count: start, extent: orig.extent }); }
                    for r in new_runs { push_coalesced(&mut combined, r); }
                    if end < orig.count {
                        push_coalesced(&mut combined, Run { count: orig.count - end, extent: orig.extent });
                    }
                    self.root = root_from_coalesced(combined, target_gen);
                } else {
                    let left = (start > 0).then(|| Node::leaf_uniform(vec![Run { count: start, extent: orig.extent }], orig_gen));
                    let mid = build_tree_coalesced(&new_runs, target_gen);
                    let right = (end < orig.count).then(|| Node::leaf_uniform(vec![Run { count: orig.count - end, extent: orig.extent }], orig_gen));
                    self.root = root_from_opt_node(join_opt(join_opt(left, mid), right));
                }
            }
            Root::Tree(boxed) => {
                let (mut left, mid_right) = split_tree(*boxed, start);
                let (_removed, mut right) = match mid_right {
                    Some(mr) => split_tree(mr, end - start),
                    None => (None, None),
                };
                let (mut lo, mut hi) = (0usize, new_runs.len());
                if lo < hi && let Some(l) = left.as_mut() && extend_last_if_same(l, new_runs[lo], target_gen) {
                    lo += 1;
                }
                if lo < hi && let Some(r) = right.as_mut() && extend_first_if_same(r, new_runs[hi - 1], target_gen) {
                    hi -= 1;
                }
                let mid = (lo < hi).then(|| build_tree_coalesced(&new_runs[lo..hi], target_gen)).flatten();
                self.root = root_from_opt_node(join_opt(join_opt(left, mid), right));
            }
        }
    }

    fn try_extend_edge(&mut self, run: Run, target_gen: u32, back: bool) -> bool {
        match &mut self.root {
            Root::Empty => { self.root = Root::Single(run, target_gen); true }
            Root::Single(r, g) if r.same_extent(run) && *g == target_gen => {
                r.count = checked_count_add(r.count, run.count);
                true
            }
            Root::Tree(n) => if back {
                extend_last_if_same(n, run, target_gen)
            } else {
                extend_first_if_same(n, run, target_gen)
            },
            Root::Single(..) => false,
        }
    }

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
    pub(crate) fn offset_of(&self, index: usize) -> f64 {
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
    pub(crate) fn row_end(&self, count: usize) -> f64 {
        let k = count.min(self.len());
        if k == 0 { 0.0 } else { self.sum_extents(k) + ((k - 1) as f64) * self.gap }
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn index_at_offset(&self, y: f64) -> (usize, f64) {
        self.index_at_offset_with_pad(0.0, y)
    }

    /// Like [`Self::index_at_offset`], with leading padding `pad` included in `f64` comparisons.
    pub(crate) fn index_at_offset_with_pad(&self, pad: f64, y: f64) -> (usize, f64) {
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
    #[cfg(test)]
    pub(crate) fn first_ending_after(&self, y: f64) -> usize {
        self.first_ending_after_with_pad(0.0, y)
    }

    #[inline]
    pub(crate) fn first_ending_after_with_pad(&self, pad: f64, y: f64) -> usize {
        self.partition(PartitionKind::RowEndLe, pad, y)
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn first_starting_at_or_after(&self, y: f64) -> usize {
        self.first_starting_at_or_after_with_pad(0.0, y)
    }

    #[inline]
    pub(crate) fn first_starting_at_or_after_with_pad(&self, pad: f64, y: f64) -> usize {
        self.partition(PartitionKind::RowStartLt, pad, y)
    }

    #[cfg(test)]
    pub(crate) fn visible_range(&self, camera_origin: f64, viewport_extent: f64) -> Range<usize> {
        if self.is_empty() || !camera_origin.is_finite() || !viewport_extent.is_finite() {
            return 0..0;
        }
        let start = self.first_ending_after(camera_origin);
        let end = self.first_starting_at_or_after(camera_origin + viewport_extent.max(0.0)).max(start);
        start..end
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn local_bounds(&self, index: usize, camera_origin: f64) -> Option<(f32, f32)> {
        let ext = self.extent_of(index)?;
        let start = self.offset_of(index);
        Some(((start - camera_origin) as f32, (start + ext - camera_origin) as f32))
    }

    #[cfg(test)]
    pub(crate) fn assert_invariants(&self) {
        assert!(self.default_extent.is_finite() && self.default_extent >= 0.0);
        assert!(self.gap.is_finite() && self.gap >= 0.0);
        match &self.root {
            Root::Empty => {}
            Root::Single(r, g) => {
                assert!(r.count > 0, "single root must be non-empty");
                assert!(*g <= self.generation, "single root gen {g} > current {}", self.generation);
                if !r.is_default() {
                    assert!(r.extent.is_finite() && r.extent >= 0.0);
                }
            }
            Root::Tree(n) => {
                if let Node::Leaf { runs, .. } = n.as_ref() {
                    assert!(runs.len() >= 2, "single-run root leaf should collapse to Root::Single");
                }
                let (_, summary) = n.assert_invariants(true);
                assert!(summary.min_gen <= self.generation);
            }
        }
    }
}

/// Zero-allocation builder for uniform sequences; allocates a coalesced `Vec<Run>` only once an
/// explicit row extent is pushed.
pub(super) struct ExtentBuilder {
    len: usize,
    runs: Vec<Run>,
}

impl ExtentBuilder {
    #[inline]
    pub(super) const fn new() -> Self { Self { len: 0, runs: Vec::new() } }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.len = 0;
        self.runs.clear();
    }

    #[inline]
    pub(super) fn push(&mut self, extent: Option<f64>) {
        if self.runs.is_empty() {
            match extent {
                None => { self.len = checked_count_add(self.len, 1); return; }
                Some(h) => {
                    if self.len > 0 { self.runs.push(Run::default_run(self.len)); }
                    self.runs.push(Run::fixed(1, h));
                    self.len = checked_count_add(self.len, 1);
                    return;
                }
            }
        }
        push_coalesced(&mut self.runs, Run::from_opt(1, extent));
        self.len = checked_count_add(self.len, 1);
    }

    #[inline]
    pub(super) fn finish(self, default_extent: f64, gap: f64) -> RowExtentIndex {
        if self.runs.is_empty() {
            RowExtentIndex::with_gap(self.len, default_extent, gap)
        } else {
            RowExtentIndex::from_coalesced_runs(default_extent, gap, self.runs)
        }
    }
}