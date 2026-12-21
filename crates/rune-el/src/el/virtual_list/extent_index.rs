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
mod query;
mod tree;

use gens::{
    LeafGens, first_stale_in_node, last_stale_in_node, normalize_generations_in_node,
    raw_extent_and_gen,
};
use tree::{
    DEFAULT_SENTINEL, MAX_LEAF, Node, Root, Run, Summary, build_tree_coalesced, checked_count_add,
    extend_first_if_same, extend_last_if_same, join_opt, normalize_extent, push_coalesced,
    root_from_coalesced, root_from_coalesced_vec, root_from_opt_node, set_run_in_node, split_tree,
};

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
#[doc(hidden)] pub struct RowExtentIndex {
    default_extent: f64,
    gap: f64,
    generation: u32,
    mutation_gen: u64,
    root: Root,
}

impl RowExtentIndex {
    /// Creates an index of `len` rows inheriting `default_extent` with zero inter-row gap.
    /// Allocates zero heap memory regardless of `len`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn new(len: usize, default_extent: f64) -> Self {
        Self::with_gap(len, default_extent, 0.0)
    }

    /// Creates an index of `len` rows inheriting `default_extent` and inter-row `gap`.
    /// Allocates zero heap memory regardless of `len`.
    #[doc(hidden)] pub fn with_gap(len: usize, default_extent: f64, gap: f64) -> Self {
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn from_extents(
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
            root: root_from_coalesced_vec(runs, 0),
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
    #[doc(hidden)] pub fn len(&self) -> usize { self.summary().count }

    /// Whether the index holds zero rows (`O(1)`).
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { matches!(self.root, Root::Empty) }

    /// Active generation counter (`O(1)`). Runs with generation `< self.generation()` are stale.
    #[inline]
    #[doc(hidden)] pub fn generation(&self) -> u32 { self.generation }

    /// Monotonic counter bumped on every extent, gap, default-extent, splice, or generation update.
    #[inline]
    #[doc(hidden)] pub fn extents_gen(&self) -> u64 { self.mutation_gen }

    /// Carries monotonic [`Self::extents_gen`] forward across a full `RowExtentIndex` rebuild.
    #[inline]
    #[doc(hidden)] pub fn advance_extents_gen_from(&mut self, prev: u64) {
        self.mutation_gen = prev.wrapping_add(1);
    }

    /// Restores [`Self::extents_gen`] after a delta rollback reverts every extent mutation back to
    /// its pre-pass state, keeping retained paint generation checks valid.
    #[inline]
    pub(crate) fn set_mutation_gen(&mut self, mutation_gen: u64) {
        self.mutation_gen = mutation_gen;
    }

    /// Whether any row in the index belongs to an older generation than [`Self::generation`] (`O(1)`).
    #[inline]
    #[doc(hidden)] pub fn has_stale(&self) -> bool {
        !self.is_empty() && self.summary().min_gen < self.generation
    }

    /// Advances the active generation in `O(1)` (zero tree traversal), marking all existing runs
    /// as old-generation blocks while preserving their prior extents as continuous placeholders.
    #[doc(hidden)] pub fn invalidate_generation(&mut self) -> u32 {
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_row_stale(&self, index: usize) -> bool {
        self.raw_extent_and_gen_of(index).is_some_and(|(_, g)| g < self.generation)
    }

    /// Returns the first contiguous stale run range and its generation intersecting `range`,
    /// in `O(log N)` (`O(1)` when no stale rows exist).
    #[doc(hidden)] pub fn first_stale_with_gen(&self, range: Range<usize>) -> Option<(Range<usize>, u32)> {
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
    #[doc(hidden)] pub fn first_stale_in(&self, range: Range<usize>) -> Option<Range<usize>> {
        self.first_stale_with_gen(range).map(|(r, _)| r)
    }

    /// Sets the active generation directly for testing `u32::MAX` wraparound normalization.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_generation_for_test(&mut self, generation: u32) {
        self.generation = generation;
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    /// Returns the last contiguous stale run range intersecting `range`, in `O(log N)` (`O(1)` when
    /// no stale rows exist).
    #[doc(hidden)] pub fn last_stale_in(&self, range: Range<usize>) -> Option<Range<usize>> {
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
    #[doc(hidden)] pub fn has_stale_in(&self, range: Range<usize>) -> bool {
        self.first_stale_in(range).is_some()
    }

    /// Number of rows currently inheriting [`Self::default_extent`] (`O(1)`).
    #[inline]
    #[doc(hidden)] pub fn default_count(&self) -> usize { self.summary().default_count }

    /// Number of rows currently carrying an explicit extent (`O(1)`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn explicit_count(&self) -> usize {
        let s = self.summary();
        s.count - s.default_count
    }

    /// Fallback extent applied to every default (unmeasured) row, in logical points.
    #[inline]
    #[doc(hidden)] pub fn default_extent(&self) -> f64 { self.default_extent }

    /// Updates the fallback extent for all default rows in `O(1)`. Rows with explicit extents
    /// set via [`Self::set_extent`] keep their values unchanged. Returns `true` when at least one
    /// default row exists and the value changed.
    #[inline]
    #[doc(hidden)] pub fn set_default_extent(&mut self, extent: f64) -> bool {
        let next = normalize_extent(extent);
        if next.to_bits() == self.default_extent.to_bits() {
            return false;
        }
        self.default_extent = next;
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
        self.default_count() > 0
    }

    /// Inter-row gap between adjacent rows, in logical points.
    #[inline]
    #[doc(hidden)] pub fn gap(&self) -> f64 { self.gap }

    /// Updates the inter-row gap in `O(1)`. Returns `true` when the gap changed and at least two
    /// rows exist.
    #[inline]
    #[doc(hidden)] pub fn set_gap(&mut self, gap: f64) -> bool {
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
    #[doc(hidden)] pub fn reset_all_to_default(&mut self) {
        let len = self.len();
        self.root = if len == 0 {
            Root::Empty
        } else {
            Root::Single(Run::default_run(len), self.generation)
        };
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    /// Total content extent of all rows including inter-row gaps (no trailing gap), in `O(1)`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn total_extent(&self) -> f64 {
        let s = self.summary();
        if s.count == 0 { 0.0 } else { s.extent(self.default_extent) + ((s.count - 1) as f64) * self.gap }
    }

    /// Number of compressed runs currently stored.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn run_count(&self) -> usize {
        match &self.root {
            Root::Empty => 0,
            Root::Single(..) => 1,
            Root::Tree(n) => n.run_count(),
        }
    }

    /// Current B-tree height (`0` for empty, single-run, or root leaf).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn tree_height(&self) -> u8 {
        match &self.root {
            Root::Empty | Root::Single(..) => 0,
            Root::Tree(n) => n.height(),
        }
    }

    /// Approximate heap bytes retained by B-tree nodes and run buffers (`0` while empty or uniform).
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        match &self.root {
            Root::Empty | Root::Single(..) => 0,
            Root::Tree(n) => std::mem::size_of::<Node>().saturating_add(n.heap_bytes()),
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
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
    #[doc(hidden)] pub fn extent_of(&self, index: usize) -> Option<f64> {
        let (raw, _) = self.raw_extent_and_gen_of(index)?;
        Some(if raw < 0.0 { self.default_extent } else { raw })
    }

    /// Explicit per-row extent of `index` in `O(log N)`, or `None` if it inherits the default.
    #[inline]
    #[doc(hidden)] pub fn explicit_extent_of(&self, index: usize) -> Option<f64> {
        let (raw, _) = self.raw_extent_and_gen_of(index)?;
        (raw >= 0.0).then_some(raw)
    }

    /// Whether row `index` carries an explicit extent rather than inheriting
    /// [`Self::default_extent`], in `O(log N)`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_explicit(&self, index: usize) -> bool {
        self.raw_extent_and_gen_of(index).is_some_and(|(raw, _)| raw >= 0.0)
    }

    /// Sets an explicit extent for row `index` at the current generation in `O(log N)`.
    /// Returns `true` when the resolved numeric extent changed.
    #[doc(hidden)] pub fn set_extent(&mut self, index: usize, extent: f64) -> bool {
        self.set_raw(index, normalize_extent(extent))
    }

    /// Reverts row `index` to inherit [`Self::default_extent`] at the current generation in
    /// `O(log N)`. Returns `true` when the resolved numeric extent changed.
    #[doc(hidden)] pub fn clear_extent(&mut self, index: usize) -> bool {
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
                    let (has_left, has_right) = (index > 0, index + 1 < orig.count);
                    let cap = usize::from(has_left) + 1 + usize::from(has_right);
                    let mut runs = Vec::with_capacity(cap);
                    if has_left {
                        runs.push(Run { count: index, extent: orig.extent });
                    }
                    runs.push(Run { count: 1, extent: target_raw });
                    if has_right {
                        runs.push(Run { count: orig.count - index - 1, extent: orig.extent });
                    }
                    let leaf = if orig_gen == target_gen {
                        Node::leaf_uniform(runs, target_gen)
                    } else {
                        let mut gens = Vec::with_capacity(runs.len());
                        if has_left { gens.push(orig_gen); }
                        gens.push(target_gen);
                        if has_right { gens.push(orig_gen); }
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
    #[doc(hidden)] pub fn replace_range_fresh(
        &mut self,
        range: Range<usize>,
        replacement: impl IntoIterator<Item = Option<f64>>,
    ) {
        let mut runs = Vec::new();
        for ext in replacement {
            push_coalesced(&mut runs, Run::from_opt(1, ext));
        }
        if range.start == 0 && range.end == self.len() {
            if range.end == 0 && runs.is_empty() {
                return;
            }
            self.mutation_gen = self.mutation_gen.wrapping_add(1);
            self.root = root_from_coalesced_vec(runs, self.generation);
            return;
        }
        self.splice_coalesced_with_gen(range, &runs, self.generation);
    }

    /// Replaces `range` with `replacement` extents in `O(log N + K)` using B-tree split and join.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn splice(&mut self, range: Range<usize>, replacement: impl IntoIterator<Item = Option<f64>>) {
        self.replace_range_fresh(range, replacement);
    }

    /// Replaces `range` with `insert_count` default-height rows as a single compressed run in `O(log N)`.
    #[doc(hidden)] pub fn splice_default(&mut self, range: Range<usize>, insert_count: usize) {
        let run = [Run::default_run(insert_count)];
        let runs: &[Run] = if insert_count == 0 { &[] } else { &run };
        self.splice_coalesced_with_gen(range, runs, self.generation);
    }

    /// Appends `extents` at the end of the index in `O(log N + K)`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn append(&mut self, extents: impl IntoIterator<Item = Option<f64>>) {
        let end = self.len();
        self.splice(end..end, extents);
    }

    /// Appends `count` default-height rows at the end in `O(log N)` (`O(1)` while empty/uniform).
    #[doc(hidden)] pub fn append_default(&mut self, count: usize) {
        if count == 0 { return; }
        let end = self.len();
        self.splice_coalesced_with_gen(end..end, &[Run::default_run(count)], self.generation);
    }

    /// Appends `count` default-height rows tagged as stale (`generation - 1`) while lazy
    /// reconciliation is pending so the newly appended rows are reconciled before use.
    #[doc(hidden)] pub fn append_stale(&mut self, count: usize) {
        if count == 0 { return; }
        let end = self.len();
        let stale_gen = self.generation.saturating_sub(1);
        self.splice_coalesced_with_gen(end..end, &[Run::default_run(count)], stale_gen);
    }

    /// Prepends `extents` at index `0` in `O(log N + K)`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn prepend(&mut self, extents: impl IntoIterator<Item = Option<f64>>) {
        self.splice(0..0, extents);
    }

    /// Prepends `count` default-height rows at index `0` in `O(log N)` (`O(1)` while empty/uniform).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn prepend_default(&mut self, count: usize) {
        if count == 0 { return; }
        self.splice_coalesced_with_gen(0..0, &[Run::default_run(count)], self.generation);
    }

    /// Prepends `count` default-height rows tagged as stale (`generation - 1`) while lazy
    /// reconciliation is pending so the newly prepended rows are reconciled before use.
    #[doc(hidden)] pub fn prepend_stale(&mut self, count: usize) {
        if count == 0 { return; }
        let stale_gen = self.generation.saturating_sub(1);
        self.splice_coalesced_with_gen(0..0, &[Run::default_run(count)], stale_gen);
    }

    fn splice_coalesced_with_gen(&mut self, range: Range<usize>, new_runs: &[Run], target_gen: u32) {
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
                if orig_gen == target_gen && new_runs.len() <= INLINE_SINGLE_SPLICE_RUNS {
                    let mut buf = [Run::default_run(0); INLINE_SINGLE_SPLICE_RUNS + 2];
                    let mut buf_len = 0usize;
                    if start > 0 {
                        push_coalesced_buf(
                            &mut buf,
                            &mut buf_len,
                            Run { count: start, extent: orig.extent },
                        );
                    }
                    for &r in new_runs {
                        push_coalesced_buf(&mut buf, &mut buf_len, r);
                    }
                    if end < orig.count {
                        push_coalesced_buf(
                            &mut buf,
                            &mut buf_len,
                            Run { count: orig.count - end, extent: orig.extent },
                        );
                    }
                    self.root = root_from_coalesced(&buf[..buf_len], target_gen);
                } else if orig_gen == target_gen {
                    let cap = new_runs.len() + usize::from(start > 0) + usize::from(end < orig.count);
                    let mut combined = Vec::with_capacity(cap);
                    if start > 0 { push_coalesced(&mut combined, Run { count: start, extent: orig.extent }); }
                    for &r in new_runs { push_coalesced(&mut combined, r); }
                    if end < orig.count {
                        push_coalesced(&mut combined, Run { count: orig.count - end, extent: orig.extent });
                    }
                    self.root = root_from_coalesced_vec(combined, target_gen);
                } else if new_runs.is_empty() {
                    let rem = orig.count - (end - start);
                    self.root = if rem == 0 {
                        Root::Empty
                    } else {
                        Root::Single(Run { count: rem, extent: orig.extent }, orig_gen)
                    };
                } else {
                    let has_left = start > 0;
                    let has_right = end < orig.count;
                    let total = new_runs.len() + usize::from(has_left) + usize::from(has_right);
                    if total <= MAX_LEAF {
                        let mut runs = Vec::with_capacity(total);
                        let mut gens = Vec::with_capacity(total);
                        if has_left {
                            runs.push(Run { count: start, extent: orig.extent });
                            gens.push(orig_gen);
                        }
                        runs.extend_from_slice(new_runs);
                        gens.resize(runs.len(), target_gen);
                        if has_right {
                            runs.push(Run { count: orig.count - end, extent: orig.extent });
                            gens.push(orig_gen);
                        }
                        self.root = root_from_opt_node(Some(Node::leaf_with_gens(
                            runs,
                            LeafGens::Mixed(gens),
                        )));
                    } else {
                        let left = has_left.then(|| Node::leaf_uniform(vec![Run { count: start, extent: orig.extent }], orig_gen));
                        let mid = build_tree_coalesced(new_runs, target_gen);
                        let right = has_right.then(|| Node::leaf_uniform(vec![Run { count: orig.count - end, extent: orig.extent }], orig_gen));
                        self.root = root_from_opt_node(join_opt(join_opt(left, mid), right));
                    }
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

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn assert_invariants(&self) {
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

const INLINE_SINGLE_SPLICE_RUNS: usize = 16;

#[inline]
fn push_coalesced_buf(buf: &mut [Run], len: &mut usize, run: Run) {
    if run.count == 0 {
        return;
    }
    if *len > 0 && buf[*len - 1].same_extent(run) {
        buf[*len - 1].count = checked_count_add(buf[*len - 1].count, run.count);
    } else {
        buf[*len] = run;
        *len += 1;
    }
}

/// Zero-allocation builder for uniform sequences; allocates a coalesced `Vec<Run>` only once an
/// explicit row extent is pushed.
#[doc(hidden)] pub struct ExtentBuilder {
    len: usize,
    runs: Vec<Run>,
}

impl ExtentBuilder {
    #[inline]
    #[doc(hidden)] pub const fn new() -> Self { Self { len: 0, runs: Vec::new() } }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.len = 0;
        self.runs.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn push(&mut self, extent: Option<f64>) {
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
    #[doc(hidden)] pub fn push_default_run(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        if !self.runs.is_empty() {
            push_coalesced(&mut self.runs, Run::default_run(count));
        }
        self.len = checked_count_add(self.len, count);
    }

    #[inline]
    #[doc(hidden)] pub fn finish(self, default_extent: f64, gap: f64) -> RowExtentIndex {
        if self.runs.is_empty() {
            RowExtentIndex::with_gap(self.len, default_extent, gap)
        } else {
            RowExtentIndex::from_coalesced_runs(default_extent, gap, self.runs)
        }
    }
}