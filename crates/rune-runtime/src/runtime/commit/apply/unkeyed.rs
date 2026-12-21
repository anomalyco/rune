//! Unkeyed sibling shift detection: snaps reused unkeyed `Position::Absolute` siblings whose
//! layout rect jumped when their parent's unkeyed child count changed, and emits a one-time
//! per-parent debug / `key_warnings` diagnostic when an interactive reused unkeyed sibling shifts.

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
use std::collections::BTreeSet;

use super::*;

mod cold;

#[derive(Clone, Copy)]
pub(super) struct ShiftInputs<'a> {
    pub(super) old_nodes: &'a [Node],
    pub(super) nodes: &'a [Node],
    pub(super) old_geom: types::NodeGeom<'a>,
    pub(super) new_geom: types::NodeGeom<'a>,
    pub(super) reused: &'a [memo_reuse::ReusedSpan],
    pub(super) node_index: &'a NodeIndex,
    pub(super) taffy: &'a LayoutEngine,
}

pub(super) struct ShiftBufs<'a> {
    pub(super) old_unkeyed: &'a mut Vec<u32>,
    pub(super) new_unkeyed: &'a mut Vec<u32>,
    pub(super) touched: &'a mut Vec<usize>,
    pub(super) snap: &'a mut Vec<bool>,
}

#[inline]
pub(super) fn old_is_unkeyed(old: &Node, nodes: &[Node], node_index: &NodeIndex) -> bool {
    if old.is_moved_stub() {
        node_index
            .get(&old.id)
            .and_then(|&ni| nodes.get(ni))
            .is_some_and(|n| n.key.is_none())
    } else {
        old.key.is_none()
    }
}

/// Ordered, pairwise-disjoint interior ranges `start + 1 .. start + len` of `same_path`
/// [`memo_reuse::ReusedSpan`]s whose subtrees are identical between `old_nodes` and `nodes`.
/// Keeping the span root `start` unskipped preserves sibling counts and shift detection under
/// the span's parent outside the span.
#[doc(hidden)] pub enum SkipRanges<'a> {
    Inline {
        reused: &'a [memo_reuse::ReusedSpan],
        old_len: usize,
        new_len: usize,
        use_old: bool,
    },
    Sorted(Vec<(usize, usize)>),
}

impl<'a> SkipRanges<'a> {
    #[inline]
    pub(super) fn active(s: &memo_reuse::ReusedSpan, old_len: usize, new_len: usize) -> bool {
        s.same_path
            && s.len > 1
            && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
            && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
    }

    #[inline]
    fn inline_skip_end(
        reused: &[memo_reuse::ReusedSpan],
        old_len: usize,
        new_len: usize,
        use_old: bool,
        i: usize,
        cur: &mut usize,
    ) -> Option<usize> {
        while *cur < reused.len() {
            let s = &reused[*cur];
            if !Self::active(s, old_len, new_len) {
                *cur += 1;
                continue;
            }
            let end = (if use_old { s.old_start } else { s.new_start }) + s.len;
            if end <= i {
                *cur += 1;
                continue;
            }
            break;
        }
        let s = reused.get(*cur)?;
        let start = if use_old { s.old_start } else { s.new_start };
        let end = start + s.len;
        if i > start && i < end { Some(end) } else { None }
    }

    #[doc(hidden)] pub fn build(reused: &'a [memo_reuse::ReusedSpan], old_len: usize, new_len: usize, use_old: bool) -> Self {
        let mut prev_end = 0usize;
        let mut ordered = true;
        for s in reused {
            if !Self::active(s, old_len, new_len) {
                continue;
            }
            let start = if use_old { s.old_start } else { s.new_start };
            if start < prev_end {
                ordered = false;
                break;
            }
            prev_end = start + s.len;
        }
        if ordered {
            return Self::Inline { reused, old_len, new_len, use_old };
        }
        cold::build_sorted_skip_ranges_cold(reused, old_len, new_len, use_old)
    }

    #[inline]
    #[doc(hidden)] pub fn for_each_index(&self, len: usize, mut f: impl FnMut(usize)) {
        self.for_each_index_dyn(len, &mut f);
    }

    #[inline(never)]
    pub(super) fn for_each_index_dyn(&self, len: usize, f: &mut dyn FnMut(usize)) {
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                let mut cur = 0usize;
                let mut i = 0usize;
                while i < len {
                    if let Some(end) = Self::inline_skip_end(reused, *old_len, *new_len, *use_old, i, &mut cur) {
                        i = end;
                        continue;
                    }
                    f(i);
                    i += 1;
                }
            }
            Self::Sorted(ranges) => cold::for_each_index_sorted_cold(ranges, len, f),
        }
    }

    #[inline(never)]
    fn for_each_sorted_outside(&self, sorted: &[usize], f: &mut dyn FnMut(usize)) {
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                let mut cur = 0usize;
                for &i in sorted {
                    if Self::inline_skip_end(reused, *old_len, *new_len, *use_old, i, &mut cur).is_some() {
                        continue;
                    }
                    f(i);
                }
            }
            Self::Sorted(ranges) => cold::for_each_sorted_outside_sorted_cold(ranges, sorted, f),
        }
    }

    /// Visits non-skipped indices in `start..len` until `f` returns `false`, advancing `cur`
    /// monotonically across calls. Returns the stopping index (or `len`).
    #[inline(never)]
    pub(super) fn for_each_in_range(
        &self,
        start: usize,
        len: usize,
        cur: &mut usize,
        f: &mut dyn FnMut(usize) -> bool,
    ) -> usize {
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                let mut i = start;
                while i < len {
                    if let Some(end) = Self::inline_skip_end(reused, *old_len, *new_len, *use_old, i, cur) {
                        i = end;
                        continue;
                    }
                    if !f(i) {
                        return i;
                    }
                    i += 1;
                }
                len
            }
            Self::Sorted(ranges) => cold::for_each_in_range_sorted_cold(ranges, start, len, cur, f),
        }
    }
}

/// Detects parents whose unkeyed child count changed since the previous commit:
/// - Marks reused unkeyed `Position::Absolute` siblings whose layout rect jumped in `snap` so
///   `apply` lands their `prop::FRAME` with `LayoutAnim::INSTANT` instead of sliding them across
///   their neighbour's box (leaving in-flow flex sibling animations untouched).
/// - In debug builds (and whenever `key_warnings` is enabled), emits a one-time warning per parent
///   when a reused unkeyed child at unkeyed index `< min(old_unkeyed, new_unkeyed)` takes input
///   and moved/resized or changed its role or handler-kind mask.
///
/// Interior nodes (`1..span.len`) of `same_path` reused memo subtrees have identical internal
/// children and keys between `old_nodes` and `nodes` and are skipped; each span root (`0`) stays
/// checked under its parent.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    snap: &mut Vec<bool>,
) {
    let mut touched = Vec::new();
    check_unkeyed_shifts_into(
        old_nodes, nodes, reused, node_index, old_layout, taffy, key_warnings, old_unkeyed,
        new_unkeyed, &mut touched, snap,
    );
}

/// Exercises the release-build (`!check_warn`) fast path directly under test builds.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    snap: &mut Vec<bool>,
) {
    check_unkeyed_shifts_release_with_abs(
        old_nodes, nodes, reused, node_index, old_layout, taffy, old_unkeyed, new_unkeyed, snap,
        true,
    );
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release_with_abs(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    snap: &mut Vec<bool>,
    has_unkeyed_abs: bool,
) {
    let mut touched = Vec::new();
    let mut no_warnings = None;
    let input = ShiftInputs {
        old_nodes,
        nodes,
        old_geom: types::NodeGeom::from_layout(old_layout),
        new_geom: types::NodeGeom::from_layout(taffy),
        reused,
        node_index,
        taffy,
    };
    let bufs = ShiftBufs { old_unkeyed, new_unkeyed, touched: &mut touched, snap };
    check_unkeyed_shifts_inner(input, bufs, &mut no_warnings, false, has_unkeyed_abs);
}

#[derive(Default)]
pub(super) struct UnkeyedScratch {
    pub(super) old_by_id: HashMap<NodeId, usize>,
    pub(super) seen_unkeyed: HashMap<usize, u32>,
    pub(super) parent_warned: HashSet<usize>,
    pub(super) abs_candidates: Vec<usize>,
    pub(super) abs_counts: Vec<(usize, u32, u32)>,
}

impl UnkeyedScratch {
    fn reset(&mut self) {
        self.old_by_id.clear();
        self.seen_unkeyed.clear();
        self.parent_warned.clear();
        self.abs_candidates.clear();
        self.abs_counts.clear();
        if self.old_by_id.capacity() > 256
            || self.seen_unkeyed.capacity() > 128
            || self.parent_warned.capacity() > 128
            || self.abs_candidates.capacity() > 128
            || self.abs_counts.capacity() > 128
        {
            self.shrink_cold();
        }
    }
}

rune_core::tls::thread_local! {
    static UNKEYED_SCRATCH: std::cell::RefCell<UnkeyedScratch> =
        std::cell::RefCell::new(UnkeyedScratch::default());
}

/// Whether `summary` recorded any unkeyed `Position::Absolute` node in `nodes`.
/// Runs in O(1) when `summary.unkeyed_out_of_flow` is empty (typical for in-flow trees).
#[inline]
#[doc(hidden)] pub fn has_unkeyed_abs(
    summary: &scan::TreeScanSummary,
    nodes: &[Node],
    taffy: &LayoutEngine,
) -> bool {
    summary
        .unkeyed_out_of_flow
        .iter()
        .any(|&i| taffy.style(nodes[i].taffy).position() == Position::Absolute)
}

#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_into(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
) {
    check_unkeyed_shifts_with_abs(
        old_nodes, nodes, reused, node_index, old_layout, taffy, key_warnings, old_unkeyed,
        new_unkeyed, touched, snap, true,
    );
}

#[inline]
pub(super) fn find_parent_slot(abs_counts: &[(usize, u32, u32)], p: usize) -> Option<usize> {
    if abs_counts.len() == 1 {
        (abs_counts[0].0 == p).then_some(0)
    } else {
        abs_counts.binary_search_by_key(&p, |&(pk, _, _)| pk).ok()
    }
}

/// Sparse release-build entry point driven by `TreeScanSummary::unkeyed_out_of_flow`.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_release_sparse(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    snap: &mut Vec<bool>,
    unkeyed_out_of_flow: &[usize],
    new_preorder: bool,
    old_preorder: bool,
) {
    let mut touched = Vec::new();
    let input = ShiftInputs {
        old_nodes,
        nodes,
        old_geom: types::NodeGeom::from_layout(old_layout),
        new_geom: types::NodeGeom::from_layout(taffy),
        reused,
        node_index,
        taffy,
    };
    let bufs = ShiftBufs { old_unkeyed, new_unkeyed, touched: &mut touched, snap };
    check_unkeyed_shifts_release_inner(input, bufs, unkeyed_out_of_flow, new_preorder, old_preorder);
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_with_summary(
    old_nodes: &[Node],
    nodes: &[Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    unkeyed_out_of_flow: &[usize],
    new_preorder: bool,
    old_preorder: bool,
) {
    let input = ShiftInputs { old_nodes, nodes, old_geom, new_geom, reused, node_index, taffy };
    let bufs = ShiftBufs { old_unkeyed, new_unkeyed, touched, snap };
    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    if !check_warn {
        check_unkeyed_shifts_release_inner(input, bufs, unkeyed_out_of_flow, new_preorder, old_preorder);
        return;
    }
    check_unkeyed_shifts_inner(input, bufs, key_warnings, true, true);
}

/// Release fast path (`!check_warn`): filters `unkeyed_out_of_flow` against `new_skip` first so
/// unkeyed `Position::Absolute` nodes inside reused subtrees return immediately without touching
/// `old_nodes`, `nodes`, or the per-node count buffers. When non-skipped candidates remain and
/// their parents stayed in place in preorder trees, counts unkeyed children only inside those
/// unique parent subtrees (skipping reused interiors) instead of scanning the full tree.
fn check_unkeyed_shifts_release_inner(
    input: ShiftInputs<'_>,
    bufs: ShiftBufs<'_>,
    unkeyed_out_of_flow: &[usize],
    new_preorder: bool,
    old_preorder: bool,
) {
    let ShiftInputs { old_nodes, nodes, reused, node_index, taffy, .. } = input;
    let ShiftBufs { old_unkeyed, new_unkeyed, touched, snap } = bufs;
    snap.clear();
    if old_nodes.is_empty() || nodes.is_empty() || unkeyed_out_of_flow.is_empty() {
        return;
    }
    let new_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), false);
    let need_fallback = UNKEYED_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.abs_candidates.clear();
        sc.abs_counts.clear();
        new_skip.for_each_sorted_outside(unkeyed_out_of_flow, &mut |i| {
            let Some(n) = nodes.get(i) else { return };
            if n.parent().is_some_and(|p| p < nodes.len())
                && n.key.is_none()
                && !n.in_flow()
                && taffy.style(n.taffy).position() == Position::Absolute
            {
                sc.abs_candidates.push(i);
            }
        });
        if sc.abs_candidates.is_empty() {
            sc.reset();
            return false;
        }
        let (all_in_place, old_skip) = {
            let UnkeyedScratch { abs_candidates, abs_counts, .. } = &mut *sc;
            for &i in abs_candidates.iter() {
                if let Some(p) = nodes[i].parent() {
                    abs_counts.push((p, 0, 0));
                }
            }
            if abs_counts.len() > 1 {
                rune_core::sort::small_sort_unstable_by(abs_counts, |a, b| a.0 < b.0);
                abs_counts.dedup_by_key(|entry| entry.0);
            }
            let all_in_place = new_preorder
                && old_preorder
                && abs_counts
                    .iter()
                    .all(|&(p, _, _)| old_nodes.get(p).is_some_and(|o| o.id == nodes[p].id));
            if !all_in_place {
                (false, None)
            } else {
                let old_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), true);
                // Count old unkeyed direct children for each candidate parent (skipping reused
                // interiors and skipping parents nested inside an already-scanned ancestor).
                let (mut scanned_end, mut old_cur, mut idx) = (0usize, 0usize, 0usize);
                while idx < abs_counts.len() {
                    let root_p = abs_counts[idx].0;
                    idx += 1;
                    if root_p < scanned_end { continue; }
                    scanned_end = old_skip.for_each_in_range(root_p + 1, old_nodes.len(), &mut old_cur, &mut |o| {
                        let old = &old_nodes[o];
                        let Some(op) = old.parent() else { return false };
                        if op < root_p { return false; }
                        if let Some(slot) = find_parent_slot(abs_counts, op)
                            && old_is_unkeyed(old, nodes, node_index)
                        {
                            abs_counts[slot].1 = abs_counts[slot].1.saturating_add(1);
                        }
                        true
                    });
                }
                if abs_counts.iter().all(|&(_, oc, _)| oc == 0) {
                    (true, None)
                } else {
                    // Count new unkeyed direct children only for parents that had `oc > 0`.
                    let (mut scanned_end, mut new_cur, mut idx) = (0usize, 0usize, 0usize);
                    while idx < abs_counts.len() {
                        let (root_p, oc, _) = abs_counts[idx];
                        idx += 1;
                        if oc == 0 || root_p < scanned_end { continue; }
                        scanned_end = new_skip.for_each_in_range(root_p + 1, nodes.len(), &mut new_cur, &mut |j| {
                            let n = &nodes[j];
                            let Some(parent) = n.parent() else { return false };
                            if parent < root_p { return false; }
                            if n.key.is_none()
                                && let Some(slot) = find_parent_slot(abs_counts, parent)
                                && abs_counts[slot].1 > 0
                            {
                                abs_counts[slot].2 = abs_counts[slot].2.saturating_add(1);
                            }
                            true
                        });
                    }
                    let need_diff = abs_counts.iter().any(|&(_, oc, nc)| oc > 0 && nc > 0 && oc != nc);
                    (true, if need_diff { Some(old_skip) } else { None })
                }
            }
        };
        if !all_in_place {
            sc.reset();
            return true;
        }
        if let Some(old_skip) = old_skip {
            cold::snap_release_abs_shifts_cold(input, &old_skip, &mut sc, &mut *snap);
        }
        sc.reset();
        false
    });
    if need_fallback {
        let mut no_warnings = None;
        let bufs = ShiftBufs { old_unkeyed, new_unkeyed, touched, snap };
        check_unkeyed_shifts_inner(input, bufs, &mut no_warnings, false, true);
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_unkeyed_shifts_with_abs(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    old_layout: &LayoutEngine,
    taffy: &LayoutEngine,
    key_warnings: &mut Option<Vec<String>>,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    has_unkeyed_abs: bool,
) {
    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    let input = ShiftInputs {
        old_nodes,
        nodes,
        old_geom: types::NodeGeom::from_layout(old_layout),
        new_geom: types::NodeGeom::from_layout(taffy),
        reused,
        node_index,
        taffy,
    };
    let bufs = ShiftBufs { old_unkeyed, new_unkeyed, touched, snap };
    check_unkeyed_shifts_inner(input, bufs, key_warnings, check_warn, has_unkeyed_abs);
}

#[cold]
#[inline(never)]
fn check_unkeyed_shifts_inner(
    input: ShiftInputs<'_>,
    bufs: ShiftBufs<'_>,
    key_warnings: &mut Option<Vec<String>>,
    check_warn: bool,
    has_unkeyed_abs: bool,
) {
    let ShiftInputs { old_nodes, nodes, reused, node_index, taffy, .. } = input;
    let ShiftBufs { old_unkeyed, new_unkeyed, touched, snap } = bufs;
    snap.clear();
    if old_nodes.is_empty() || nodes.is_empty() || (!check_warn && !has_unkeyed_abs) {
        return;
    }

    if old_unkeyed.len() < nodes.len() {
        old_unkeyed.resize(nodes.len(), 0);
    }
    if new_unkeyed.len() < nodes.len() {
        new_unkeyed.resize(nodes.len(), 0);
    }
    debug_assert!(old_unkeyed[..nodes.len()].iter().all(|&c| c == 0));
    debug_assert!(new_unkeyed[..nodes.len()].iter().all(|&c| c == 0));
    touched.clear();

    let old_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), true);

    old_skip.for_each_index_dyn(old_nodes.len(), &mut |o| {
        let old = &old_nodes[o];
        let Some(op) = old.parent() else { return };
        if !old_is_unkeyed(old, nodes, node_index) {
            return;
        }
        let Some(old_parent) = old_nodes.get(op) else { return };
        if let Some(&new_p) = node_index.get(&old_parent.id)
            && new_p < nodes.len()
        {
            if old_unkeyed[new_p] == 0 {
                touched.push(new_p);
            }
            old_unkeyed[new_p] = old_unkeyed[new_p].saturating_add(1);
        }
    });

    // If zero surviving parents had unkeyed children in `old_nodes`, neither debug warnings
    // (`o > 0 && n > 0`) nor release `Position::Absolute` snaps (`old_unkeyed[p] > 0`) can fire.
    if touched.is_empty() {
        return;
    }

    let new_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), false);

    UNKEYED_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.abs_candidates.clear();

        if check_warn {
            new_skip.for_each_index_dyn(nodes.len(), &mut |i| {
                let n = &nodes[i];
                let Some(p) = n.parent() else { return };
                if n.key.is_none() && p < nodes.len() && old_unkeyed[p] > 0 {
                    new_unkeyed[p] = new_unkeyed[p].saturating_add(1);
                }
            });
        } else {
            // Release fast path: only `Position::Absolute` unkeyed children under surviving
            // parents with `old_unkeyed[p] > 0` can snap. Guarding both the count increment and
            // `taffy.style(n.taffy)` behind `old_unkeyed[p] > 0` skips newly mounted parents.
            new_skip.for_each_index_dyn(nodes.len(), &mut |i| {
                let n = &nodes[i];
                let Some(p) = n.parent() else { return };
                if n.key.is_none() && p < nodes.len() && old_unkeyed[p] > 0 {
                    new_unkeyed[p] = new_unkeyed[p].saturating_add(1);
                    if !n.in_flow() && taffy.style(n.taffy).position() == Position::Absolute {
                        sc.abs_candidates.push(i);
                    }
                }
            });
        }

        let need_diff = if check_warn {
            touched.iter().any(|&p| {
                let (o, n) = (old_unkeyed[p], new_unkeyed[p]);
                o != n && o > 0 && n > 0
            })
        } else {
            sc.abs_candidates.iter().any(|&i| {
                nodes[i]
                    .parent()
                    .is_some_and(|p| old_unkeyed[p] != new_unkeyed[p])
            })
        };

        if need_diff {
            cold::populate_old_by_id_cold(input, &old_skip, old_unkeyed, new_unkeyed, &mut sc.old_by_id);
            if !sc.old_by_id.is_empty() {
                if !check_warn {
                    cold::snap_full_abs_shifts_cold(input, old_unkeyed, new_unkeyed, &sc, snap);
                } else {
                    cold::check_and_warn_unkeyed_shifts_cold(
                        input, &new_skip, old_unkeyed, new_unkeyed, &mut sc, snap, key_warnings,
                    );
                }
            }
        }

        sc.reset();
    });

    for &p in touched.iter() {
        old_unkeyed[p] = 0;
        new_unkeyed[p] = 0;
    }
    touched.clear();
}

/// Isolates unkeyed-shift debug warn-once tracking on the current thread for the duration of a test.
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub struct WarningScope(Option<(BTreeSet<String>, usize)>);

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl Drop for WarningScope {
    fn drop(&mut self) {
        cold::exit_scope(self.0.take());
    }
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn scope() -> WarningScope {
    WarningScope(cold::enter_scope())
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warned_at(needle: &str) -> bool {
    cold::warned_at(needle)
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warn_count() -> usize {
    cold::warn_count()
}
