//! Outlined cold diagnostics and structural-mismatch paths for [`super`] unkeyed sibling shift
//! detection, plus unsorted [`SkipRanges::Sorted`] visitors and scratch shrinking.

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
            if inserted { *count += 1; }
            inserted
        })
    }) {
        return inserted;
    }
    crate::sync::lock_unpoisoned(&WARNED).insert(parent_path)
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn enter_scope() -> Option<(BTreeSet<String>, usize)> {
    SCOPED_WARNED.with(|slot| slot.borrow_mut().replace((BTreeSet::new(), 0)))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn exit_scope(prev: Option<(BTreeSet<String>, usize)>) {
    SCOPED_WARNED.with(|slot| *slot.borrow_mut() = prev);
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn warned_at(needle: &str) -> bool {
    if let Some(found) = SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map(|(set, _)| set.iter().any(|site| site.contains(needle)))) {
        return found;
    }
    crate::sync::lock_unpoisoned(&WARNED).iter().any(|site| site.contains(needle))
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
pub(super) fn warn_count() -> usize {
    SCOPED_WARNED.with(|slot| slot.borrow().as_ref().map_or(0, |(_, count)| *count))
}

#[inline]
fn rect_changed(a: MRect, b: MRect) -> bool {
    const EPS: f32 = 1.0 / 64.0;
    (a.x - b.x).abs() > EPS || (a.y - b.y).abs() > EPS || (a.w - b.w).abs() > EPS || (a.h - b.h).abs() > EPS
}

/// Bitmask of input-handling capabilities on a single live (non-inert) node.
#[cold] #[inline(never)]
fn input_handler_mask(n: &Node) -> u32 {
    if n.inert() { return 0; }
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
#[cold] #[inline(never)]
fn subtree_takes_input(nodes: &[Node], root: usize) -> bool {
    nodes[root + 1..].iter().take_while(|n| n.parent() >= Some(root)).any(|n| input_handler_mask(n) != 0)
}

#[cold] #[inline(never)]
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

#[cold] #[inline(never)]
pub(super) fn build_sorted_skip_ranges_cold(
    reused: &[memo_reuse::ReusedSpan],
    old_len: usize,
    new_len: usize,
    use_old: bool,
) -> SkipRanges<'_> {
    let mut ranges: Vec<(usize, usize)> = reused
        .iter()
        .filter(|s| SkipRanges::active(s, old_len, new_len))
        .map(|s| {
            let start = if use_old { s.old_start } else { s.new_start };
            (start + 1, start + s.len)
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a.0 < b.0);
    SkipRanges::Sorted(ranges)
}

#[inline]
fn sorted_skip_end(ranges: &[(usize, usize)], i: usize, cur: &mut usize) -> Option<usize> {
    while *cur < ranges.len() && ranges[*cur].1 <= i { *cur += 1; }
    let &(lo, hi) = ranges.get(*cur)?;
    if i >= lo && i < hi { Some(hi) } else { None }
}

#[cold] #[inline(never)]
pub(super) fn for_each_index_sorted_cold(ranges: &[(usize, usize)], len: usize, f: &mut dyn FnMut(usize)) {
    let (mut cur, mut i) = (0usize, 0usize);
    while i < len {
        if let Some(hi) = sorted_skip_end(ranges, i, &mut cur) { i = hi; continue; }
        f(i);
        i += 1;
    }
}

#[cold] #[inline(never)]
pub(super) fn for_each_sorted_outside_sorted_cold(ranges: &[(usize, usize)], sorted: &[usize], f: &mut dyn FnMut(usize)) {
    let mut cur = 0usize;
    for &i in sorted {
        if sorted_skip_end(ranges, i, &mut cur).is_none() { f(i); }
    }
}

#[cold] #[inline(never)]
pub(super) fn for_each_in_range_sorted_cold(
    ranges: &[(usize, usize)], start: usize, len: usize, cur: &mut usize, f: &mut dyn FnMut(usize) -> bool,
) -> usize {
    let mut i = start;
    while i < len {
        if let Some(hi) = sorted_skip_end(ranges, i, cur) { i = hi; continue; }
        if !f(i) { return i; }
        i += 1;
    }
    len
}

impl UnkeyedScratch {
    #[cold] #[inline(never)]
    pub(super) fn shrink_cold(&mut self) {
        if self.old_by_id.capacity() > 256 { self.old_by_id.shrink_to(256); }
        if self.seen_unkeyed.capacity() > 128 { self.seen_unkeyed.shrink_to(128); }
        if self.parent_warned.capacity() > 128 { self.parent_warned.shrink_to(128); }
        if self.abs_candidates.capacity() > 128 { self.abs_candidates.shrink_to(128); }
        if self.abs_counts.capacity() > 128 { self.abs_counts.shrink_to(128); }
    }
}

#[inline]
fn snap_if_moved_abs(input: ShiftInputs<'_>, old_by_id: &HashMap<NodeId, usize>, i: usize, p: usize, snap: &mut Vec<bool>) {
    let n = &input.nodes[i];
    let Some(&o) = old_by_id.get(&n.id) else { return };
    let old = &input.old_nodes[o];
    if old.parent().and_then(|op| input.old_nodes.get(op)).is_none_or(|op| op.id != input.nodes[p].id) {
        return;
    }
    if input.old_geom.local_of(input.old_nodes, old) != input.new_geom.local_of(input.nodes, n) {
        if snap.is_empty() { snap.resize(input.nodes.len(), false); }
        snap[i] = true;
    }
}

#[cold] #[inline(never)]
pub(super) fn snap_release_abs_shifts_cold(
    input: ShiftInputs<'_>, old_skip: &SkipRanges<'_>, scratch: &mut UnkeyedScratch, snap: &mut Vec<bool>,
) {
    let UnkeyedScratch { old_by_id, abs_candidates, abs_counts, .. } = scratch;
    old_by_id.clear();
    let (mut scanned_end, mut old_cur, mut idx) = (0usize, 0usize, 0usize);
    while idx < abs_counts.len() {
        let (root_p, oc, nc) = abs_counts[idx];
        idx += 1;
        if oc == 0 || nc == 0 || oc == nc || root_p < scanned_end { continue; }
        scanned_end = old_skip.for_each_in_range(root_p + 1, input.old_nodes.len(), &mut old_cur, &mut |o| {
            let old = &input.old_nodes[o];
            let Some(op) = old.parent() else { return false };
            if op < root_p { return false; }
            if let Some(slot) = find_parent_slot(abs_counts, op) {
                let (_, poc, pnc) = abs_counts[slot];
                if poc > 0 && pnc > 0 && poc != pnc && old_is_unkeyed(old, input.nodes, input.node_index) {
                    old_by_id.insert(old.id, o);
                }
            }
            true
        });
    }
    if old_by_id.is_empty() { return; }
    for &i in abs_candidates.iter() {
        let Some(p) = input.nodes[i].parent() else { continue };
        let Some(slot) = find_parent_slot(abs_counts, p) else { continue };
        let (_, oc, nc) = abs_counts[slot];
        if oc == 0 || nc == 0 || oc == nc { continue; }
        snap_if_moved_abs(input, old_by_id, i, p, snap);
    }
}

#[cold] #[inline(never)]
pub(super) fn populate_old_by_id_cold(
    input: ShiftInputs<'_>, old_skip: &SkipRanges<'_>, old_unkeyed: &[u32], new_unkeyed: &[u32],
    old_by_id: &mut HashMap<NodeId, usize>,
) {
    old_by_id.clear();
    old_skip.for_each_index_dyn(input.old_nodes.len(), &mut |o| {
        let old = &input.old_nodes[o];
        let Some(op) = old.parent() else { return };
        let Some(old_parent) = input.old_nodes.get(op) else { return };
        let Some(&new_p) = input.node_index.get(&old_parent.id).filter(|&&p| p < input.nodes.len()) else { return };
        let (oc, nc) = (old_unkeyed[new_p], new_unkeyed[new_p]);
        if oc == nc || oc == 0 || nc == 0 { return; }
        if old_is_unkeyed(old, input.nodes, input.node_index) {
            old_by_id.insert(old.id, o);
        }
    });
}

#[cold] #[inline(never)]
pub(super) fn snap_full_abs_shifts_cold(
    input: ShiftInputs<'_>, old_unkeyed: &[u32], new_unkeyed: &[u32], scratch: &UnkeyedScratch, snap: &mut Vec<bool>,
) {
    for &i in &scratch.abs_candidates {
        let Some(p) = input.nodes[i].parent() else { continue };
        if old_unkeyed[p] == new_unkeyed[p] { continue; }
        snap_if_moved_abs(input, &scratch.old_by_id, i, p, snap);
    }
}

#[cold] #[inline(never)]
pub(super) fn check_and_warn_unkeyed_shifts_cold(
    input: ShiftInputs<'_>,
    new_skip: &SkipRanges<'_>,
    old_unkeyed: &[u32],
    new_unkeyed: &[u32],
    scratch: &mut UnkeyedScratch,
    snap: &mut Vec<bool>,
    key_warnings: &mut Option<Vec<String>>,
) {
    let UnkeyedScratch { old_by_id, seen_unkeyed, parent_warned, .. } = scratch;
    seen_unkeyed.clear();
    parent_warned.clear();
    new_skip.for_each_index_dyn(input.nodes.len(), &mut |i| {
        let n = &input.nodes[i];
        let Some(p) = n.parent() else { return };
        if n.key.is_some() { return; }
        let Some(&oc) = old_unkeyed.get(p) else { return };
        let nc = new_unkeyed[p];
        if oc == nc || oc == 0 || nc == 0 { return; }
        let counter = seen_unkeyed.entry(p).or_insert(0);
        let ord = *counter;
        *counter += 1;

        let Some(&o) = old_by_id.get(&n.id) else { return };
        let old = &input.old_nodes[o];
        if old.parent().and_then(|op| input.old_nodes.get(op)).is_none_or(|op| op.id != input.nodes[p].id) {
            return;
        }
        if input.taffy.style(n.taffy).position() == Position::Absolute
            && input.old_geom.local_of(input.old_nodes, old) != input.new_geom.local_of(input.nodes, n)
        {
            if snap.is_empty() { snap.resize(input.nodes.len(), false); }
            snap[i] = true;
        }
        if ord < oc.min(nc) && !parent_warned.contains(&p) {
            let new_mask = input_handler_mask(n);
            let (old_role, old_mask) = if old.is_moved_stub() {
                (n.role(), new_mask)
            } else {
                (old.role(), input_handler_mask(old))
            };
            let changed = rect_changed(input.old_geom.local_of(input.old_nodes, old), input.new_geom.local_of(input.nodes, n))
                || old_role != n.role()
                || old_mask != new_mask;
            if changed
                && (new_mask != 0
                    || old_mask != 0
                    || subtree_takes_input(input.nodes, i)
                    || (!old.is_moved_stub() && subtree_takes_input(input.old_nodes, o)))
            {
                parent_warned.insert(p);
                emit_warning(&input.nodes[p].path, &n.path, oc, nc, key_warnings);
            }
        }
    });
}
