//! Unkeyed sibling shift detection: snaps reused unkeyed `Position::Absolute` siblings whose
//! layout rect jumped when their parent's unkeyed child count changed, and emits a one-time
//! per-parent debug / `key_warnings` diagnostic when an interactive reused unkeyed sibling shifts.

#[cfg(debug_assertions)]
use std::collections::BTreeSet;
#[cfg(debug_assertions)]
use std::sync::Mutex;

use super::*;

#[cfg(debug_assertions)]
static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
rune_core::tls::thread_local! {
    static SCOPED_WARNED: std::cell::RefCell<Option<(BTreeSet<String>, usize)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(debug_assertions)]
fn mark_warned(parent_path: String) -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(inserted) = SCOPED_WARNED.with(|slot| {
        slot.borrow_mut().as_mut().map(|(set, count)| {
            let inserted = set.insert(parent_path.clone());
            if inserted {
                *count += 1;
            }
            inserted
        })
    }) {
        return inserted;
    }
    crate::sync::lock_unpoisoned(&WARNED).insert(parent_path)
}

#[inline]
fn rect_changed(a: MRect, b: MRect) -> bool {
    const EPS: f32 = 1.0 / 64.0;
    (a.x - b.x).abs() > EPS
        || (a.y - b.y).abs() > EPS
        || (a.w - b.w).abs() > EPS
        || (a.h - b.h).abs() > EPS
}

/// Bitmask of input-handling capabilities on a single live (non-inert) node.
fn input_handler_mask(n: &Node) -> u32 {
    if n.inert() {
        return 0;
    }
    let mut mask = 0u32;
    if n.input.is_some() { mask |= 1 << 0; }
    if n.focus.enabled { mask |= 1 << 1; }
    if let Some(h) = n.handlers.get() {
        if h.on_press.is_some() { mask |= 1 << 2; }
        if h.on_double_press.is_some() { mask |= 1 << 3; }
        if h.on_secondary_press.is_some() { mask |= 1 << 4; }
        if h.on_middle_press.is_some() { mask |= 1 << 5; }
        if h.on_hover.is_some() { mask |= 1 << 6; }
        if h.on_hover_change.is_some() { mask |= 1 << 7; }
        if h.on_pointer_move.is_some() { mask |= 1 << 8; }
        if h.pointer_lock.is_some() { mask |= 1 << 9; }
        if h.on_drag.is_some() { mask |= 1 << 10; }
        if h.drag_out.is_some() { mask |= 1 << 11; }
        if h.app_drag.is_some() { mask |= 1 << 12; }
        if h.edge_drags.is_some() { mask |= 1 << 13; }
        if h.drop.is_some() { mask |= 1 << 14; }
        if h.app_drop.is_some() { mask |= 1 << 15; }
        if h.modal.is_some() { mask |= 1 << 16; }
        if h.gestures.as_ref().is_some_and(|g| g.takes_gestures()) { mask |= 1 << 17; }
        if h.on_a11y_action.is_some() || h.on_a11y_text_action.is_some() || h.custom_a11y_actions.is_some() || h.on_magic_tap.is_some() { mask |= 1 << 18; }
        if h.key_layer.is_some() || h.on_escape.is_some() || h.on_back_gesture.is_some() || h.menu_bar_key.is_some() || h.menu_shortcut.is_some() || h.menu_shortcut_fallback.is_some() { mask |= 1 << 19; }
        if h.has_long_press() { mask |= 1 << 20; }
        if h.keymap.as_deref().is_some_and(|k| k.is_active()) { mask |= 1 << 21; }
        if h.has_modified_press() { mask |= 1 << 22; }
        if h.system_context_menu.is_some() { mask |= 1 << 23; }
        if h.selection_menu.is_some() { mask |= 1 << 24; }
    }
    mask
}

/// Whether any descendant of `root` in DFS-preorder `nodes` takes input.
fn subtree_takes_input(nodes: &[Node], root: usize) -> bool {
    nodes[root + 1..]
        .iter()
        .take_while(|n| n.parent() >= Some(root))
        .any(|n| input_handler_mask(n) != 0)
}

#[inline]
fn old_is_unkeyed(old: &Node, nodes: &[Node], node_index: &NodeIndex) -> bool {
    if old.is_moved_stub() {
        node_index
            .get(&old.id)
            .and_then(|&ni| nodes.get(ni))
            .is_some_and(|n| n.key.is_none())
    } else {
        old.key.is_none()
    }
}

#[cold]
#[inline(never)]
fn emit_warning(
    parent_path: &str,
    child_path: &str,
    old_count: u32,
    new_count: u32,
    key_warnings: &mut Option<Vec<String>>,
) {
    let message = || {
        format!(
            "unkeyed sibling shift under {parent_path:?} ({old_count} -> {new_count} unkeyed \
             children; reused {child_path:?}): inserting or removing ahead of unkeyed siblings \
             reassigns their identity; give dynamic siblings .key(...)"
        )
    };
    if let Some(out) = key_warnings.as_mut() {
        out.push(message());
    }
    #[cfg(debug_assertions)]
    if mark_warned(parent_path.to_owned()) {
        eprintln!("rune: {} (debug builds only)", message());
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
    fn active(s: &memo_reuse::ReusedSpan, old_len: usize, new_len: usize) -> bool {
        s.same_path
            && s.len > 1
            && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
            && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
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
        let mut ranges: Vec<(usize, usize)> = reused
            .iter()
            .filter(|s| Self::active(s, old_len, new_len))
            .map(|s| {
                let start = if use_old { s.old_start } else { s.new_start };
                (start + 1, start + s.len)
            })
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a.0 < b.0);
        Self::Sorted(ranges)
    }

    #[doc(hidden)] pub fn for_each_index(&self, len: usize, mut f: impl FnMut(usize)) {
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                let mut cur = 0usize;
                let mut i = 0usize;
                while i < len {
                    while cur < reused.len() {
                        let s = &reused[cur];
                        if !Self::active(s, *old_len, *new_len) {
                            cur += 1;
                            continue;
                        }
                        let end = (if *use_old { s.old_start } else { s.new_start }) + s.len;
                        if end <= i {
                            cur += 1;
                            continue;
                        }
                        break;
                    }
                    if let Some(s) = reused.get(cur) {
                        let start = if *use_old { s.old_start } else { s.new_start };
                        if i > start && i < start + s.len {
                            i = start + s.len;
                            continue;
                        }
                    }
                    f(i);
                    i += 1;
                }
            }
            Self::Sorted(ranges) => {
                let mut cur = 0usize;
                let mut i = 0usize;
                while i < len {
                    while cur < ranges.len() && ranges[cur].1 <= i {
                        cur += 1;
                    }
                    if let Some(&(lo, hi)) = ranges.get(cur)
                        && i >= lo
                        && i < hi
                    {
                        i = hi;
                        continue;
                    }
                    f(i);
                    i += 1;
                }
            }
        }
    }

    fn for_each_sorted_outside(&self, sorted: &[usize], mut f: impl FnMut(usize)) {
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                let mut cur = 0usize;
                for &i in sorted {
                    while cur < reused.len() {
                        let s = &reused[cur];
                        if !Self::active(s, *old_len, *new_len) {
                            cur += 1;
                            continue;
                        }
                        let end = (if *use_old { s.old_start } else { s.new_start }) + s.len;
                        if end <= i {
                            cur += 1;
                            continue;
                        }
                        break;
                    }
                    if let Some(s) = reused.get(cur) {
                        let start = if *use_old { s.old_start } else { s.new_start };
                        if i > start && i < start + s.len {
                            continue;
                        }
                    }
                    f(i);
                }
            }
            Self::Sorted(ranges) => {
                let mut cur = 0usize;
                for &i in sorted {
                    while cur < ranges.len() && ranges[cur].1 <= i {
                        cur += 1;
                    }
                    if ranges.get(cur).is_some_and(|&(lo, hi)| i >= lo && i < hi) {
                        continue;
                    }
                    f(i);
                }
            }
        }
    }

    /// Visits non-skipped indices in `start..len` until `f` returns `false`, advancing `cur`
    /// monotonically across calls. Returns the stopping index (or `len`).
    fn for_each_in_range(
        &self,
        start: usize,
        len: usize,
        cur: &mut usize,
        mut f: impl FnMut(usize) -> bool,
    ) -> usize {
        let mut i = start;
        match self {
            Self::Inline { reused, old_len, new_len, use_old } => {
                while i < len {
                    while *cur < reused.len() {
                        let s = &reused[*cur];
                        if !Self::active(s, *old_len, *new_len) {
                            *cur += 1;
                            continue;
                        }
                        let end = (if *use_old { s.old_start } else { s.new_start }) + s.len;
                        if end <= i {
                            *cur += 1;
                            continue;
                        }
                        break;
                    }
                    if let Some(s) = reused.get(*cur) {
                        let s_start = if *use_old { s.old_start } else { s.new_start };
                        if i > s_start && i < s_start + s.len {
                            i = s_start + s.len;
                            continue;
                        }
                    }
                    if !f(i) {
                        return i;
                    }
                    i += 1;
                }
            }
            Self::Sorted(ranges) => {
                while i < len {
                    while *cur < ranges.len() && ranges[*cur].1 <= i {
                        *cur += 1;
                    }
                    if let Some(&(lo, hi)) = ranges.get(*cur)
                        && i >= lo
                        && i < hi
                    {
                        i = hi;
                        continue;
                    }
                    if !f(i) {
                        return i;
                    }
                    i += 1;
                }
            }
        }
        len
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
    let old_geom = types::NodeGeom::from_layout(old_layout);
    let new_geom = types::NodeGeom::from_layout(taffy);
    check_unkeyed_shifts_inner(
        old_nodes, nodes, old_geom, new_geom, reused, node_index, taffy, &mut no_warnings, old_unkeyed, new_unkeyed,
        &mut touched, snap, false, has_unkeyed_abs,
    );
}

#[derive(Default)]
struct UnkeyedScratch {
    old_by_id: HashMap<NodeId, usize>,
    seen_unkeyed: HashMap<usize, u32>,
    parent_warned: HashSet<usize>,
    abs_candidates: Vec<usize>,
    abs_counts: Vec<(usize, u32, u32)>,
}

impl UnkeyedScratch {
    fn reset(&mut self) {
        self.old_by_id.clear();
        self.seen_unkeyed.clear();
        self.parent_warned.clear();
        self.abs_candidates.clear();
        self.abs_counts.clear();
        if self.old_by_id.capacity() > 256 {
            self.old_by_id.shrink_to(256);
        }
        if self.seen_unkeyed.capacity() > 128 {
            self.seen_unkeyed.shrink_to(128);
        }
        if self.parent_warned.capacity() > 128 {
            self.parent_warned.shrink_to(128);
        }
        if self.abs_candidates.capacity() > 128 {
            self.abs_candidates.shrink_to(128);
        }
        if self.abs_counts.capacity() > 128 {
            self.abs_counts.shrink_to(128);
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
fn find_parent_slot(abs_counts: &[(usize, u32, u32)], p: usize) -> Option<usize> {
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
    let old_geom = types::NodeGeom::from_layout(old_layout);
    let new_geom = types::NodeGeom::from_layout(taffy);
    check_unkeyed_shifts_release_inner(
        old_nodes,
        nodes,
        old_geom,
        new_geom,
        reused,
        node_index,
        taffy,
        old_unkeyed,
        new_unkeyed,
        &mut touched,
        snap,
        unkeyed_out_of_flow,
        new_preorder,
        old_preorder,
    );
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
    let check_warn = cfg!(debug_assertions) || key_warnings.is_some();
    if !check_warn {
        check_unkeyed_shifts_release_inner(
            old_nodes,
            nodes,
            old_geom,
            new_geom,
            reused,
            node_index,
            taffy,
            old_unkeyed,
            new_unkeyed,
            touched,
            snap,
            unkeyed_out_of_flow,
            new_preorder,
            old_preorder,
        );
        return;
    }
    check_unkeyed_shifts_inner(
        old_nodes,
        nodes,
        old_geom,
        new_geom,
        reused,
        node_index,
        taffy,
        key_warnings,
        old_unkeyed,
        new_unkeyed,
        touched,
        snap,
        true,
        true,
    );
}

/// Release fast path (`!check_warn`): filters `unkeyed_out_of_flow` against `new_skip` first so
/// unkeyed `Position::Absolute` nodes inside reused subtrees return immediately without touching
/// `old_nodes`, `nodes`, or the per-node count buffers. When non-skipped candidates remain and
/// their parents stayed in place in preorder trees, counts unkeyed children only inside those
/// unique parent subtrees (skipping reused interiors) instead of scanning the full tree.
#[allow(clippy::too_many_arguments)]
fn check_unkeyed_shifts_release_inner(
    old_nodes: &[Node],
    nodes: &[Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    reused: &[memo_reuse::ReusedSpan],
    node_index: &NodeIndex,
    taffy: &LayoutEngine,
    old_unkeyed: &mut Vec<u32>,
    new_unkeyed: &mut Vec<u32>,
    touched: &mut Vec<usize>,
    snap: &mut Vec<bool>,
    unkeyed_out_of_flow: &[usize],
    new_preorder: bool,
    old_preorder: bool,
) {
    snap.clear();
    if old_nodes.is_empty() || nodes.is_empty() || unkeyed_out_of_flow.is_empty() {
        return;
    }
    let new_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), false);
    let need_fallback = UNKEYED_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.abs_candidates.clear();
        sc.abs_counts.clear();
        new_skip.for_each_sorted_outside(unkeyed_out_of_flow, |i| {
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
        let UnkeyedScratch { old_by_id, abs_candidates, abs_counts, .. } = &mut *sc;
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
            sc.reset();
            return true;
        }
        let old_skip = SkipRanges::build(reused, old_nodes.len(), nodes.len(), true);
        // Count old unkeyed direct children for each candidate parent (skipping reused interiors
        // and skipping parents nested inside an already-scanned ancestor).
        let mut scanned_end = 0usize;
        let mut old_cur = 0usize;
        let mut idx = 0usize;
        while idx < abs_counts.len() {
            let root_p = abs_counts[idx].0;
            idx += 1;
            if root_p < scanned_end {
                continue;
            }
            scanned_end = old_skip.for_each_in_range(root_p + 1, old_nodes.len(), &mut old_cur, |o| {
                let old = &old_nodes[o];
                let Some(op) = old.parent() else { return false };
                if op < root_p {
                    return false;
                }
                if let Some(slot) = find_parent_slot(abs_counts, op)
                    && old_is_unkeyed(old, nodes, node_index)
                {
                    abs_counts[slot].1 = abs_counts[slot].1.saturating_add(1);
                }
                true
            });
        }
        if abs_counts.iter().all(|&(_, oc, _)| oc == 0) {
            sc.reset();
            return false;
        }
        // Count new unkeyed direct children only for parents that had `oc > 0`.
        let mut scanned_end = 0usize;
        let mut new_cur = 0usize;
        let mut idx = 0usize;
        while idx < abs_counts.len() {
            let (root_p, oc, _) = abs_counts[idx];
            idx += 1;
            if oc == 0 || root_p < scanned_end {
                continue;
            }
            scanned_end = new_skip.for_each_in_range(root_p + 1, nodes.len(), &mut new_cur, |j| {
                let n = &nodes[j];
                let Some(parent) = n.parent() else { return false };
                if parent < root_p {
                    return false;
                }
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
        if need_diff {
            old_by_id.clear();
            let mut scanned_end = 0usize;
            let mut old_cur = 0usize;
            let mut idx = 0usize;
            while idx < abs_counts.len() {
                let (root_p, oc, nc) = abs_counts[idx];
                idx += 1;
                if oc == 0 || nc == 0 || oc == nc || root_p < scanned_end {
                    continue;
                }
                scanned_end = old_skip.for_each_in_range(root_p + 1, old_nodes.len(), &mut old_cur, |o| {
                    let old = &old_nodes[o];
                    let Some(op) = old.parent() else { return false };
                    if op < root_p {
                        return false;
                    }
                    if let Some(slot) = find_parent_slot(abs_counts, op) {
                        let (_, poc, pnc) = abs_counts[slot];
                        if poc > 0 && pnc > 0 && poc != pnc && old_is_unkeyed(old, nodes, node_index) {
                            old_by_id.insert(old.id, o);
                        }
                    }
                    true
                });
            }
            if !old_by_id.is_empty() {
                for &i in abs_candidates.iter() {
                    let n = &nodes[i];
                    let Some(p) = n.parent() else { continue };
                    let Some(slot) = find_parent_slot(abs_counts, p) else { continue };
                    let (_, oc, nc) = abs_counts[slot];
                    if oc == 0 || nc == 0 || oc == nc {
                        continue;
                    }
                    let Some(&o) = old_by_id.get(&n.id) else { continue };
                    let old = &old_nodes[o];
                    if old
                        .parent()
                        .and_then(|op| old_nodes.get(op))
                        .is_none_or(|op| op.id != nodes[p].id)
                    {
                        continue;
                    }
                    if old_geom.local_of(old_nodes, old) != new_geom.local_of(nodes, n) {
                        if snap.is_empty() {
                            snap.resize(nodes.len(), false);
                        }
                        snap[i] = true;
                    }
                }
            }
        }
        sc.reset();
        false
    });
    if need_fallback {
        let mut no_warnings = None;
        check_unkeyed_shifts_inner(
            old_nodes,
            nodes,
            old_geom,
            new_geom,
            reused,
            node_index,
            taffy,
            &mut no_warnings,
            old_unkeyed,
            new_unkeyed,
            touched,
            snap,
            false,
            true,
        );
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
    let old_geom = types::NodeGeom::from_layout(old_layout);
    let new_geom = types::NodeGeom::from_layout(taffy);
    check_unkeyed_shifts_inner(
        old_nodes, nodes, old_geom, new_geom, reused, node_index, taffy, key_warnings, old_unkeyed, new_unkeyed,
        touched, snap, check_warn, has_unkeyed_abs,
    );
}

#[allow(clippy::too_many_arguments)]
fn check_unkeyed_shifts_inner(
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
    check_warn: bool,
    has_unkeyed_abs: bool,
) {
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

    old_skip.for_each_index(old_nodes.len(), |o| {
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
            new_skip.for_each_index(nodes.len(), |i| {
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
            new_skip.for_each_index(nodes.len(), |i| {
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
            let UnkeyedScratch {
                old_by_id,
                seen_unkeyed,
                parent_warned,
                abs_candidates,
                ..
            } = &mut *sc;
            old_by_id.clear();
            old_skip.for_each_index(old_nodes.len(), |o| {
                let old = &old_nodes[o];
                let Some(op) = old.parent() else { return };
                let Some(old_parent) = old_nodes.get(op) else { return };
                let Some(&new_p) = node_index.get(&old_parent.id).filter(|&&p| p < nodes.len()) else { return };
                let (oc, nc) = (old_unkeyed[new_p], new_unkeyed[new_p]);
                if oc == nc || oc == 0 || nc == 0 {
                    return;
                }
                if old_is_unkeyed(old, nodes, node_index) {
                    old_by_id.insert(old.id, o);
                }
            });

            if !old_by_id.is_empty() {
                if !check_warn {
                    for &i in abs_candidates.iter() {
                        let n = &nodes[i];
                        let Some(p) = n.parent() else { continue };
                        if old_unkeyed[p] == new_unkeyed[p] {
                            continue;
                        }
                        let Some(&o) = old_by_id.get(&n.id) else { continue };
                        let old = &old_nodes[o];
                        if old
                            .parent()
                            .and_then(|op| old_nodes.get(op))
                            .is_none_or(|op| op.id != nodes[p].id)
                        {
                            continue;
                        }
                        if old_geom.local_of(old_nodes, old) != new_geom.local_of(nodes, n) {
                            if snap.is_empty() {
                                snap.resize(nodes.len(), false);
                            }
                            snap[i] = true;
                        }
                    }
                } else {
                    seen_unkeyed.clear();
                    parent_warned.clear();
                    new_skip.for_each_index(nodes.len(), |i| {
                        let n = &nodes[i];
                        let Some(p) = n.parent() else { return };
                        if n.key.is_some() {
                            return;
                        }
                        let Some(&oc) = old_unkeyed.get(p) else { return };
                        let nc = new_unkeyed[p];
                        if oc == nc || oc == 0 || nc == 0 {
                            return;
                        }
                        let counter = seen_unkeyed.entry(p).or_insert(0);
                        let ord = *counter;
                        *counter += 1;

                        let Some(&o) = old_by_id.get(&n.id) else { return };
                        let old = &old_nodes[o];
                        if old.parent().and_then(|op| old_nodes.get(op)).is_none_or(|op| op.id != nodes[p].id) {
                            return;
                        }

                        if taffy.style(n.taffy).position() == Position::Absolute && old_geom.local_of(old_nodes, old) != new_geom.local_of(nodes, n) {
                            if snap.is_empty() {
                                snap.resize(nodes.len(), false);
                            }
                            snap[i] = true;
                        }

                        if ord < oc.min(nc) && !parent_warned.contains(&p) {
                            let new_mask = input_handler_mask(n);
                            let (old_role, old_mask) = if old.is_moved_stub() {
                                (n.role(), new_mask)
                            } else {
                                (old.role(), input_handler_mask(old))
                            };
                            let changed = rect_changed(old_geom.local_of(old_nodes, old), new_geom.local_of(nodes, n)) || old_role != n.role() || old_mask != new_mask;
                            if changed
                                && (new_mask != 0
                                    || old_mask != 0
                                    || subtree_takes_input(nodes, i)
                                    || (!old.is_moved_stub() && subtree_takes_input(old_nodes, o)))
                            {
                                parent_warned.insert(p);
                                emit_warning(&nodes[p].path, &n.path, oc, nc, key_warnings);
                            }
                        }
                    });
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
        SCOPED_WARNED.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn scope() -> WarningScope {
    WarningScope(SCOPED_WARNED.with(|slot| slot.borrow_mut().replace((BTreeSet::new(), 0))))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warned_at(needle: &str) -> bool {
    if let Some(found) = SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map(|(set, _)| set.iter().any(|site| site.contains(needle)))) {
        return found;
    }
    crate::sync::lock_unpoisoned(&WARNED).iter().any(|site| site.contains(needle))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub fn warn_count() -> usize {
    SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map_or(0, |(_, count)| *count))
}
