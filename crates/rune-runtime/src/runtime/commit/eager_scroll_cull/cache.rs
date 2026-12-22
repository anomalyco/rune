//! Cached row-slot & pin metadata for incremental [`super::EagerScrollCullState`] commits.
//!
//! When a subsequent commit preserves `slot_cap`, `present_count`, `list_idx`, `list_parent`,
//! `list_align`, and `web_focus`, [`resolve_list_rows`] reuses the previous commit's
//! `Rc<[RowSpan]>` with zero reallocation and re-validates style eligibility and static pin
//! status only for rows touched by [`types::CommitDelta`], merging dynamic focus / layout-read /
//! external-target pins on top.

use std::cell::RefCell;
use std::rc::Rc;

use rune_layout::MIN_SCROLL_CULL_ROWS;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use super::super::*;
use super::eligibility::{
    PinContext, child_row_style_eligible, node_pins_row, row_contains_live_focus_target,
    row_matches_reveal,
};
use super::EagerCullViewport;

#[inline(always)]
fn decode_topo(raw: u32) -> Option<usize> {
    (raw != types::TOPO_NONE).then_some(raw as usize)
}

#[inline]
pub(super) fn first_present_child(
    nodes: &[Node], topo: &[types::SlotTopo], slot: usize,
) -> Option<usize> {
    let mut child = decode_topo(topo[slot].first_child);
    while let Some(c) = child {
        if !nodes[c].geom_flags.is_exiting() { return Some(c); }
        child = decode_topo(topo[c].next_sibling);
    }
    None
}

/// Steps one slot forward in pre-order DFS among present (non-exiting) nodes inside `root`.
#[inline]
pub(super) fn next_present_in_subtree(
    nodes: &[Node], topo: &[types::SlotTopo], root: usize, mut cur: usize,
) -> Option<usize> {
    if let Some(c) = first_present_child(nodes, topo, cur) { return Some(c); }
    while cur != root {
        let mut sib = decode_topo(topo[cur].next_sibling);
        while let Some(s) = sib {
            if !nodes[s].geom_flags.is_exiting() { return Some(s); }
            sib = decode_topo(topo[s].next_sibling);
        }
        cur = nodes[cur].parent()?;
    }
    None
}

const EMPTY_LAYOUT_READS: layout_read::LayoutReads = Vec::new();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RowSpan {
    #[doc(hidden)] pub row_slot: u32,
}

/// Structural and static-pin cache carried on [`EagerCullViewport`] across commits.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct CachedRows {
    /// `TreeState::nodes_gen()` recorded when this cache snapshot was captured. Note that
    /// `finalize_apply` bumps `nodes_gen` before installing committed viewports (and
    /// `prune_exited` / compaction bump it without altering present rows), so freshness is gated
    /// by `indices_fresh`, `slot_cap`, `present_count`, `row_count`, and list slot/parent/id.
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub slot_cap: usize,
    #[doc(hidden)] pub present_count: usize,
    #[doc(hidden)] pub row_count: usize,
    #[doc(hidden)] pub vp_idx: usize,
    #[doc(hidden)] pub list_idx: usize,
    #[doc(hidden)] pub list_parent: Option<usize>,
    #[doc(hidden)] pub list_align: AlignItems,
    #[doc(hidden)] pub web_focus: bool,
    #[doc(hidden)] pub has_external_targets: bool,
    #[doc(hidden)] pub has_nested_virtual: bool,
    /// `true` when `rows` has strictly increasing `row_slot` values (enables `O(log R)` lookup).
    #[doc(hidden)] pub rows_slot_sorted: bool,
    /// `true` when `list_idx`'s entire present subtree occupies contiguous slots starting at
    /// `list_idx` in exact pre-order (required for dense `(start, end)` slot-range queries).
    #[doc(hidden)] pub dense_preorder: bool,
    /// `false` once an isolated splice (`Retained`/`Remount`) alters live counts or shifts
    /// `vp_idx`/`list_idx`/`list_parent`, preventing stale `RowSpan` slot reuse until rebuilt.
    #[doc(hidden)] pub indices_fresh: bool,
    #[doc(hidden)] pub row_ids_hash: u64,
    #[doc(hidden)] pub rows: Rc<[RowSpan]>,
    /// Row ordinals (`> 0`) pinned solely by node-intrinsic static properties.
    #[doc(hidden)] pub static_pinned: Rc<[u32]>,
}

impl CachedRows {
    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.rows.len() * std::mem::size_of::<RowSpan>()
            + self.static_pinned.len() * std::mem::size_of::<u32>()
    }

    #[inline]
    fn matches_frame(
        &self, slot_cap: usize, present_count: usize, list_idx: usize,
        list_parent: Option<usize>, list_align: AlignItems, web_focus: bool,
    ) -> bool {
        self.indices_fresh
            && self.slot_cap == slot_cap
            && self.present_count == present_count
            && self.row_count == self.rows.len()
            && self.list_idx == list_idx
            && self.list_parent == list_parent
            && self.list_align == list_align
            && self.web_focus == web_focus
            && self.rows.len() >= MIN_SCROLL_CULL_ROWS
    }

    /// Remaps persisted slot indices in place after compaction. Returns `(keep_viewport, changed)`.
    pub(super) fn remap_for_compaction(&mut self, remap: &[u32], new_slot_cap: usize) -> (bool, bool) {
        let map_slot = |old: usize| remap.get(old).copied().filter(|&r| r != u32::MAX).map(|r| r as usize);
        let mut changed = std::mem::take(&mut self.dense_preorder);
        if !self.indices_fresh {
            if let Some(nv) = map_slot(self.vp_idx) { self.vp_idx = nv; }
            if let Some(nl) = map_slot(self.list_idx) { self.list_idx = nl; }
            self.slot_cap = new_slot_cap;
            return (true, true);
        }
        let (Some(new_vp), Some(new_list)) = (map_slot(self.vp_idx), map_slot(self.list_idx)) else {
            return (false, true);
        };
        let new_parent = match self.list_parent {
            Some(p) => match map_slot(p) {
                Some(np) => Some(np),
                None => return (false, true),
            },
            None => None,
        };
        changed |= self.vp_idx != new_vp || self.list_idx != new_list
            || self.list_parent != new_parent || self.slot_cap != new_slot_cap;
        self.vp_idx = new_vp;
        self.list_idx = new_list;
        self.list_parent = new_parent;
        self.slot_cap = new_slot_cap;
        let (mut rows_moved, mut all_valid) = (false, true);
        for r in self.rows.iter() {
            match map_slot(r.row_slot as usize) {
                Some(ns) => rows_moved |= ns != r.row_slot as usize,
                None => { all_valid = false; break; }
            }
        }
        if !all_valid {
            self.indices_fresh = false;
            self.rows_slot_sorted = false;
            changed = true;
        } else if rows_moved {
            let (mut sorted, mut prev_slot) = (true, None);
            let remapped: Vec<RowSpan> = self.rows.iter().map(|r| {
                let ns = remap[r.row_slot as usize];
                if let Some(ps) = prev_slot && ns <= ps { sorted = false; }
                prev_slot = Some(ns);
                RowSpan { row_slot: ns }
            }).collect();
            self.rows = Rc::from(remapped);
            self.rows_slot_sorted = sorted;
            changed = true;
        }
        (true, changed)
    }
}

#[doc(hidden)] pub struct ResolvedRows {
    #[doc(hidden)] pub rows: Rc<[RowSpan]>,
    #[doc(hidden)] pub static_pinned: Rc<[u32]>,
    #[doc(hidden)] pub pinned_children: Vec<u32>,
    #[doc(hidden)] pub row_ids_hash: u64,
    #[doc(hidden)] pub has_external_targets: bool,
    #[doc(hidden)] pub has_nested_virtual: bool,
    #[doc(hidden)] pub rows_slot_sorted: bool,
    #[doc(hidden)] pub dense_preorder: bool,
    /// `None` = all rows must be checked by `defer_offscreen_row`; `Some(v)` = sorted, deduplicated
    /// `row_slot`s touched by `CommitDelta` this commit (empty = all rows untouched).
    #[doc(hidden)] pub dirty_row_slots: Option<Vec<u32>>,
}

#[inline(always)]
fn mix_row_id(acc: u64, id: u64) -> u64 {
    (acc ^ id).wrapping_mul(0x517c_c1b7_2722_0a95).rotate_left(17)
}

#[inline(always)]
fn node_declares_external_target(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get())
        .is_some_and(|r| r.above.is_some() || r.above_boundary.is_some() || r.span_y_of.is_some())
}

#[inline]
fn push_node_external_targets<'a>(n: &'a Node, out: &mut Vec<&'a str>) {
    if let Some(r) = n.cold.get().and_then(|c| c.rare.get()) {
        if let Some(a) = r.above.as_ref() && !a.key.is_empty() { out.push(a.key.as_str()); }
        if let Some(b) = r.above_boundary.as_deref() { out.push(b); }
        if let Some(s) = r.span_y_of.as_deref() { out.push(s); }
    }
}

#[inline]
pub(super) fn find_row_ordinal(rows: &[RowSpan], sorted: bool, row_slot: u32) -> Option<usize> {
    if sorted {
        rows.binary_search_by_key(&row_slot, |r| r.row_slot).ok()
    } else {
        rows.iter().position(|r| r.row_slot == row_slot)
    }
}

#[inline]
fn enclosing_row(tree: &types::TreeState, list_idx: usize, mut cur: usize) -> Option<usize> {
    if !tree.is_present(cur) || cur == list_idx { return None; }
    loop {
        let p = tree.node(cur).parent()?;
        if p == list_idx { return Some(cur); }
        if !tree.is_present(p) { return None; }
        cur = p;
    }
}

enum ListDirty {
    Clean,
    Rows { list_topo_changed: bool, list_updated: bool, any_row_root_dirty: bool, rows: Vec<u32> },
    All,
}

fn collect_list_dirty(
    tree: &types::TreeState, list_idx: usize, delta: &types::CommitDelta, row_limit: usize,
) -> ListDirty {
    if delta.is_empty() { return ListDirty::Clean; }
    let total = delta.inserted.len() + delta.updated.len() + delta.removed.len()
        + delta.topo_changed.len() + delta.parked.len() + delta.unparked.len();
    if total >= row_limit
        || delta.unparked.iter().any(|&u| u == list_idx || tree.contains_descendant(u, list_idx))
        || delta.inserted.contains(&list_idx)
        || delta.removed.contains(&list_idx)
        || delta.parked.contains(&list_idx)
    {
        return ListDirty::All;
    }
    let (mut list_topo_changed, mut list_updated, mut any_row_root_dirty) = (false, false, false);
    let mut rows: Vec<u32> = Vec::new();
    let mut mark_slot = |s: usize, check_root: bool| {
        if let Some(r) = enclosing_row(tree, list_idx, s) {
            any_row_root_dirty |= check_root && s == r;
            rows.push(r as u32);
        }
    };
    for &s in &delta.topo_changed {
        if s == list_idx { list_topo_changed = true; } else { mark_slot(s, false); }
    }
    for &s in &delta.updated {
        if s == list_idx { list_updated = true; } else { mark_slot(s, true); }
    }
    for &s in delta.inserted.iter().chain(&delta.unparked) { mark_slot(s, true); }
    if rows.len() > 1 {
        rune_core::sort::sort_u32(&mut rows);
        rows.dedup();
    }
    if !list_topo_changed && !list_updated && rows.is_empty() {
        ListDirty::Clean
    } else {
        ListDirty::Rows { list_topo_changed, list_updated, any_row_root_dirty, rows }
    }
}

/// Collects all external anchor / span targets across `tree`'s present nodes, skipping unchanged
/// cached lists (or visiting only rows touched by `delta` when the list's direct children are
/// unchanged) whose previous commit held zero external targets.
#[doc(hidden)] pub fn collect_external_targets<'a>(
    tree: &'a types::TreeState, prev_eager_culls: &[EagerCullViewport], delta: &types::CommitDelta,
) -> Vec<&'a str> {
    let mut external_targets: Vec<&'a str> = Vec::new();
    let (slot_cap, present_count) = (tree.slot_cap(), tree.present_count());
    let mut skippable: Vec<(usize, bool, Vec<u32>)> = Vec::new();
    for p in prev_eager_culls {
        let c = &p.cache;
        if !c.indices_fresh || c.has_external_targets || c.has_nested_virtual
            || p.list_id == NodeId(0) || c.slot_cap != slot_cap
            || c.present_count != present_count || !tree.is_present(c.list_idx)
        {
            continue;
        }
        let ln = tree.node(c.list_idx);
        if ln.id != p.list_id || ln.parent() != c.list_parent { continue; }
        match collect_list_dirty(tree, c.list_idx, delta, c.rows.len()) {
            ListDirty::Clean => skippable.push((c.list_idx, false, Vec::new())),
            ListDirty::Rows { list_topo_changed: false, list_updated, rows, .. } => {
                skippable.push((c.list_idx, list_updated, rows));
            }
            ListDirty::Rows { list_topo_changed: true, .. } | ListDirty::All => {}
        }
    }
    if skippable.is_empty() {
        for s in tree.walk_present() {
            push_node_external_targets(tree.node(s), &mut external_targets);
        }
        return external_targets;
    }
    let mut cursor = tree.walk_present_skip();
    while let Some(i) = cursor.next() {
        if let Some((_, list_updated, dirty_rows)) = skippable.iter().find(|e| e.0 == i) {
            if *list_updated {
                push_node_external_targets(tree.node(i), &mut external_targets);
            }
            for &r in dirty_rows {
                for s in tree.walk_present_from(r as usize) {
                    push_node_external_targets(tree.node(s), &mut external_targets);
                }
            }
            cursor.skip_subtree(i);
            continue;
        }
        push_node_external_targets(tree.node(i), &mut external_targets);
    }
    external_targets
}

#[inline]
fn row_has_static_pin(tree: &types::TreeState, row_slot: usize, web_focus: bool) -> bool {
    let static_ctx = PinContext {
        focused: None, web_focus, layout_reads: &EMPTY_LAYOUT_READS, external_targets: &[],
    };
    tree.walk_present_from(row_slot).any(|j| node_pins_row(tree, row_slot, j, &static_ctx))
}

#[inline]
fn path_matches_focus(path: &str, focused: &str) -> bool {
    path == focused
        || (focused.len() > path.len()
            && focused.starts_with(path)
            && focused.as_bytes()[path.len()] == b'/')
}

fn merge_dynamic_pins(
    tree: &types::TreeState, list_idx: usize, rows: &[RowSpan],
    static_pinned: &[u32], pin_ctx: &PinContext<'_>,
) -> Vec<u32> {
    if pin_ctx.layout_reads.is_empty() && pin_ctx.external_targets.is_empty() {
        let list_path = tree.node(list_idx).path.as_str();
        let Some(fp) = pin_ctx.focused.filter(|fp| list_path.is_empty() || path_matches_focus(list_path, fp)) else {
            return static_pinned.to_vec();
        };
        let mut pinned = static_pinned.to_vec();
        for (ord, row) in rows.iter().enumerate().skip(1) {
            let rs = row.row_slot as usize;
            if path_matches_focus(tree.node(rs).path.as_str(), fp)
                && row_contains_live_focus_target(tree, rs, fp, pin_ctx.web_focus)
            {
                let ord_u32 = ord as u32;
                if let Err(pos) = pinned.binary_search(&ord_u32) { pinned.insert(pos, ord_u32); }
            }
        }
        return pinned;
    }

    let mut pinned = static_pinned.to_vec();
    let mut added = false;
    for (ord, row) in rows.iter().enumerate().skip(1) {
        let ord_u32 = ord as u32;
        if static_pinned.binary_search(&ord_u32).is_ok() { continue; }
        let rs = row.row_slot as usize;
        if tree.walk_present_from(rs).any(|j| node_pins_row(tree, rs, j, pin_ctx)) {
            pinned.push(ord_u32);
            added = true;
        }
    }
    if added { rune_core::sort::sort_u32(&mut pinned); }
    pinned
}

/// Merges row ordinals (`> 0`) targeted by active `Keep`, `Reveal`, and `GlideRevealState`
/// requests on viewport `vp_path` into `pinned_children` (kept sorted and deduplicated), leaving
/// cached `static_pinned` metadata untouched.
///
/// Callers guard this behind `scroll_requests.owns(vp_path)` so steady-state commits pay zero cost.
#[doc(hidden)] pub fn merge_scroll_request_pins(
    tree: &types::TreeState, list_idx: usize, rows: &[RowSpan], vp_path: &str,
    scroll_requests: &crate::runtime::scroll::requests::Requests, pinned_children: &mut Vec<u32>,
) {
    let list_path = tree.node(list_idx).path.as_str();
    let in_list = |p: &str| list_path.is_empty() || path_matches_focus(list_path, p);

    let mut keep_paths: Vec<&str> = Vec::new();
    for k in scroll_requests.keeps() {
        if k.viewport != vp_path { continue; }
        if in_list(k.path.as_str()) { keep_paths.push(k.path.as_str()); }
        if let Some(ref hold) = k.hold && in_list(hold.path.as_str()) {
            keep_paths.push(hold.path.as_str());
        }
        for fb in &k.fallbacks {
            if in_list(fb.path.as_str()) { keep_paths.push(fb.path.as_str()); }
        }
    }

    let mut reveals: Vec<(Option<&str>, &str, Option<&str>)> = Vec::new();
    for r in scroll_requests.reveals() {
        if r.viewport == vp_path {
            reveals.push((r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref()));
        }
    }
    if scroll_requests.glide_reveal().viewport() == Some(vp_path)
        && let Some(gr) = scroll_requests.glide_reveal_request()
    {
        reveals.push((gr.scope.as_deref(), gr.key.as_str(), gr.highlight.as_deref()));
    }
    if keep_paths.is_empty() && reveals.is_empty() { return; }

    let initial_len = pinned_children.len();
    let mut added = false;
    for (ord, row) in rows.iter().enumerate().skip(1) {
        let ord_u32 = ord as u32;
        if pinned_children[..initial_len].binary_search(&ord_u32).is_ok() { continue; }
        let rs = row.row_slot as usize;
        let row_path = tree.node(rs).path.as_str();
        let pin_for_keep = keep_paths.iter().any(|&p| path_matches_focus(row_path, p));
        let pin_for_reveal = !pin_for_keep
            && reveals.iter().any(|&(scope, key, hl)| row_matches_reveal(tree, rs, scope, key, hl));
        if pin_for_keep || pin_for_reveal {
            pinned_children.push(ord_u32);
            added = true;
        }
    }
    if added { rune_core::sort::sort_u32(pinned_children); }
}

#[inline]
fn list_has_external_targets(
    tree: &types::TreeState, list_idx: usize, external_targets: &[&str],
) -> bool {
    !external_targets.is_empty()
        && tree.walk_present_from(list_idx).any(|s| node_declares_external_target(tree.node(s)))
}

#[inline]
fn scan_row_virtual_and_dense(
    tree: &types::TreeState, row_slot: usize,
    dense_preorder: &mut bool, expected_slot: &mut usize, has_nested_virtual: &mut bool,
) {
    for s in tree.walk_present_from(row_slot) {
        if *dense_preorder {
            if s != *expected_slot { *dense_preorder = false; }
            *expected_slot += 1;
        }
        let n = tree.node(s);
        *has_nested_virtual |= n.virtual_list() || n.virtual_items();
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn apply_pin_update(
    prev_pins: &[u32], pin_cursor: &mut usize, prev_cursor: usize,
    ord_u32: u32, was_pinned: bool, now_pinned: bool,
    out: &mut Option<Vec<u32>>, copy_skipped: bool,
) {
    if let Some(v) = out.as_mut() {
        if copy_skipped { v.extend_from_slice(&prev_pins[prev_cursor..*pin_cursor]); }
        if now_pinned { v.push(ord_u32); }
    } else if now_pinned != was_pinned {
        let mut v = prev_pins[..*pin_cursor].to_vec();
        if now_pinned { v.push(ord_u32); }
        *out = Some(v);
    }
    if copy_skipped && was_pinned { *pin_cursor += 1; }
}

enum IncrementalTry { Resolved(ResolvedRows), Ineligible, FallbackFullScan }

#[allow(clippy::too_many_arguments)]
fn try_sparse_dirty_rows(
    tree: &types::TreeState, taffy: &LayoutEngine, list_idx: usize, list_align: AlignItems,
    pin_ctx: &PinContext<'_>, prev: &CachedRows, list_updated: bool,
    any_row_root_dirty: bool, dirty_slots: Vec<u32>,
) -> IncrementalTry {
    let mut dirty_ords: Vec<(usize, usize)> = Vec::with_capacity(dirty_slots.len());
    for &rs_u32 in &dirty_slots {
        let Some(ord) = find_row_ordinal(&prev.rows, prev.rows_slot_sorted, rs_u32) else {
            return IncrementalTry::FallbackFullScan;
        };
        dirty_ords.push((ord, rs_u32 as usize));
    }
    if !prev.rows_slot_sorted && dirty_ords.len() > 1 {
        dirty_ords.sort_unstable_by_key(|&(ord, _)| ord);
    }
    let prev_pins = &prev.static_pinned;
    let mut pin_cursor = 0usize;
    let mut new_static_pinned: Option<Vec<u32>> = None;
    let mut has_nested_virtual = false;
    let mut dense_preorder = prev.dense_preorder;
    for &(ord, row_slot) in &dirty_ords {
        if !child_row_style_eligible(tree, taffy, row_slot, list_align) {
            return IncrementalTry::Ineligible;
        }
        let mut sub_expected = row_slot;
        scan_row_virtual_and_dense(tree, row_slot, &mut dense_preorder, &mut sub_expected, &mut has_nested_virtual);
        if dense_preorder
            && ((ord == 0 && row_slot != list_idx + 1)
                || (ord + 1 < prev.rows.len() && sub_expected != prev.rows[ord + 1].row_slot as usize))
        {
            dense_preorder = false;
        }
        let ord_u32 = ord as u32;
        let prev_cursor = pin_cursor;
        while pin_cursor < prev_pins.len() && prev_pins[pin_cursor] < ord_u32 { pin_cursor += 1; }
        let was_pinned = pin_cursor < prev_pins.len() && prev_pins[pin_cursor] == ord_u32;
        let now_pinned = ord_u32 != 0 && row_has_static_pin(tree, row_slot, pin_ctx.web_focus);
        apply_pin_update(prev_pins, &mut pin_cursor, prev_cursor, ord_u32, was_pinned, now_pinned, &mut new_static_pinned, true);
    }
    if let Some(ref mut v) = new_static_pinned { v.extend_from_slice(&prev_pins[pin_cursor..]); }
    let row_ids_hash = if any_row_root_dirty {
        prev.rows.iter().fold(0u64, |acc, r| mix_row_id(acc, tree.node(r.row_slot as usize).id.0))
    } else {
        prev.row_ids_hash
    };
    let rows = Rc::clone(&prev.rows);
    let static_pinned = new_static_pinned.map_or_else(|| Rc::clone(&prev.static_pinned), Rc::from);
    let pinned_children = merge_dynamic_pins(tree, list_idx, &rows, &static_pinned, pin_ctx);
    let has_external_targets = if prev.has_external_targets {
        list_has_external_targets(tree, list_idx, pin_ctx.external_targets)
    } else if !pin_ctx.external_targets.is_empty() {
        (list_updated && node_declares_external_target(tree.node(list_idx)))
            || dirty_ords.iter().any(|&(_, rs)| {
                tree.walk_present_from(rs).any(|s| node_declares_external_target(tree.node(s)))
            })
    } else {
        false
    };
    IncrementalTry::Resolved(ResolvedRows {
        rows, static_pinned, pinned_children, row_ids_hash, has_external_targets,
        has_nested_virtual, rows_slot_sorted: prev.rows_slot_sorted, dense_preorder,
        dirty_row_slots: Some(dirty_slots),
    })
}

#[allow(clippy::too_many_arguments)]
fn try_incremental_rows(
    tree: &types::TreeState, taffy: &LayoutEngine, list_idx: usize, list_align: AlignItems,
    pin_ctx: &PinContext<'_>, prev: &CachedRows, delta: &types::CommitDelta,
) -> IncrementalTry {
    if prev.has_nested_virtual
        || !prev.matches_frame(
            tree.slot_cap(), tree.present_count(), list_idx,
            tree.node(list_idx).parent(), list_align, pin_ctx.web_focus,
        )
    {
        return IncrementalTry::FallbackFullScan;
    }

    let dirty_slots = match collect_list_dirty(tree, list_idx, delta, prev.rows.len()) {
        ListDirty::Clean => {
            let rows = Rc::clone(&prev.rows);
            let static_pinned = Rc::clone(&prev.static_pinned);
            let pinned_children = merge_dynamic_pins(tree, list_idx, &rows, &static_pinned, pin_ctx);
            let has_external_targets = prev.has_external_targets
                && list_has_external_targets(tree, list_idx, pin_ctx.external_targets);
            return IncrementalTry::Resolved(ResolvedRows {
                rows, static_pinned, pinned_children, row_ids_hash: prev.row_ids_hash,
                has_external_targets, has_nested_virtual: false,
                rows_slot_sorted: prev.rows_slot_sorted, dense_preorder: prev.dense_preorder,
                dirty_row_slots: Some(Vec::new()),
            });
        }
        ListDirty::Rows { list_topo_changed: false, list_updated, any_row_root_dirty, rows } => {
            return try_sparse_dirty_rows(
                tree, taffy, list_idx, list_align, pin_ctx, prev,
                list_updated, any_row_root_dirty, rows,
            );
        }
        ListDirty::Rows { rows, .. } => Some(rows),
        ListDirty::All => None,
    };

    let (prev_rows, prev_pins) = (&prev.rows, &prev.static_pinned);
    let mut child_iter = tree.children(list_idx).filter(|&c| tree.is_present(c));
    let mut expected_slot = list_idx + 1;
    let mut dense_preorder = prev.dense_preorder;
    let (mut cur_hash, mut has_zero_id, mut all_rows_checked) = (0u64, false, true);
    let (mut has_nested_virtual, mut pin_cursor) = (false, 0usize);
    let mut new_static_pinned: Option<Vec<u32>> = None;

    for (ord, span) in prev_rows.iter().enumerate() {
        let Some(row_slot) = child_iter.next() else { return IncrementalTry::FallbackFullScan; };
        if row_slot != span.row_slot as usize { return IncrementalTry::FallbackFullScan; }
        let row_dirty = dirty_slots.as_ref().is_none_or(|d| d.binary_search(&span.row_slot).is_ok());
        if row_dirty {
            let (mut sub_expected, mut sub_dense) = (row_slot, dense_preorder);
            scan_row_virtual_and_dense(tree, row_slot, &mut sub_dense, &mut sub_expected, &mut has_nested_virtual);
            dense_preorder = sub_dense && row_slot == expected_slot;
            expected_slot = sub_expected;
        } else if dense_preorder {
            if row_slot != expected_slot {
                dense_preorder = false;
            } else if ord + 1 < prev_rows.len() {
                let next_rs = prev_rows[ord + 1].row_slot as usize;
                if next_rs <= row_slot { dense_preorder = false; } else { expected_slot = next_rs; }
            }
        }
        let id = tree.node(row_slot).id;
        has_zero_id |= id == NodeId(0);
        cur_hash = mix_row_id(cur_hash, id.0);
        all_rows_checked &= row_dirty;

        let ord_u32 = ord as u32;
        while pin_cursor < prev_pins.len() && prev_pins[pin_cursor] < ord_u32 { pin_cursor += 1; }
        let was_pinned = pin_cursor < prev_pins.len() && prev_pins[pin_cursor] == ord_u32;
        if row_dirty {
            if !child_row_style_eligible(tree, taffy, row_slot, list_align) {
                return IncrementalTry::Ineligible;
            }
            let now_pinned = ord_u32 != 0 && row_has_static_pin(tree, row_slot, pin_ctx.web_focus);
            let cur_pin = pin_cursor;
            apply_pin_update(prev_pins, &mut pin_cursor, cur_pin, ord_u32, was_pinned, now_pinned, &mut new_static_pinned, false);
        } else if let Some(ref mut v) = new_static_pinned && was_pinned {
            v.push(ord_u32);
        }
    }
    if child_iter.next().is_some() { return IncrementalTry::FallbackFullScan; }

    let rows = Rc::clone(&prev.rows);
    let static_pinned = if !all_rows_checked && (has_zero_id || cur_hash != prev.row_ids_hash) {
        let mut rebuilt_pins = Vec::new();
        for (ord, span) in rows.iter().enumerate() {
            let rs = span.row_slot as usize;
            if !child_row_style_eligible(tree, taffy, rs, list_align) {
                return IncrementalTry::Ineligible;
            }
            if ord != 0 && row_has_static_pin(tree, rs, pin_ctx.web_focus) {
                rebuilt_pins.push(ord as u32);
            }
        }
        if rebuilt_pins.as_slice() == prev.static_pinned.as_ref() {
            Rc::clone(&prev.static_pinned)
        } else {
            Rc::from(rebuilt_pins)
        }
    } else {
        new_static_pinned.map_or_else(|| Rc::clone(&prev.static_pinned), Rc::from)
    };
    let pinned_children = merge_dynamic_pins(tree, list_idx, &rows, &static_pinned, pin_ctx);
    let has_external_targets = list_has_external_targets(tree, list_idx, pin_ctx.external_targets);
    IncrementalTry::Resolved(ResolvedRows {
        rows, static_pinned, pinned_children, row_ids_hash: cur_hash, has_external_targets,
        has_nested_virtual, rows_slot_sorted: prev.rows_slot_sorted, dense_preorder,
        dirty_row_slots: dirty_slots,
    })
}

/// Resolves row slots and pinned row ordinals for `list_idx`'s direct present children, reusing
/// `prev`'s cached `RowSpan` table incrementally whenever the list structure matches.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_list_rows(
    tree: &types::TreeState, taffy: &LayoutEngine, list_idx: usize, list_align: AlignItems,
    pin_ctx: &PinContext<'_>, prev: Option<&EagerCullViewport>, delta: &types::CommitDelta,
) -> Option<ResolvedRows> {
    if let Some(prev) = prev {
        match try_incremental_rows(tree, taffy, list_idx, list_align, pin_ctx, &prev.cache, delta) {
            IncrementalTry::Resolved(res) => return Some(res),
            IncrementalTry::Ineligible => return None,
            IncrementalTry::FallbackFullScan => {}
        }
    }
    let (mut rows, mut static_pinned) = (Vec::new(), Vec::new());
    let (mut cur_hash, mut has_nested_virtual) = (0u64, false);
    let (mut rows_slot_sorted, mut dense_preorder) = (true, true);
    let (mut prev_slot, mut expected_slot) = (None, list_idx + 1);
    for cur in tree.children(list_idx) {
        if !tree.is_present(cur) { continue; }
        if !child_row_style_eligible(tree, taffy, cur, list_align) { return None; }
        let cur_u32 = cur as u32;
        if let Some(ps) = prev_slot && cur_u32 <= ps { rows_slot_sorted = false; }
        prev_slot = Some(cur_u32);
        cur_hash = mix_row_id(cur_hash, tree.node(cur).id.0);
        scan_row_virtual_and_dense(tree, cur, &mut dense_preorder, &mut expected_slot, &mut has_nested_virtual);
        let row_ord = rows.len() as u32;
        if row_ord != 0 && row_has_static_pin(tree, cur, pin_ctx.web_focus) {
            static_pinned.push(row_ord);
        }
        rows.push(RowSpan { row_slot: cur_u32 });
    }
    if rows.len() < MIN_SCROLL_CULL_ROWS { return None; }
    let rows: Rc<[RowSpan]> = Rc::from(rows);
    let static_pinned: Rc<[u32]> = Rc::from(static_pinned);
    let pinned_children = merge_dynamic_pins(tree, list_idx, &rows, &static_pinned, pin_ctx);
    let has_external_targets = list_has_external_targets(tree, list_idx, pin_ctx.external_targets);
    Some(ResolvedRows {
        rows, static_pinned, pinned_children, row_ids_hash: cur_hash, has_external_targets,
        has_nested_virtual, rows_slot_sorted, dense_preorder, dirty_row_slots: None,
    })
}

#[inline(always)]
pub(super) fn ensure_node_text_shape(n: &mut Node, scale_bits: u32, scale: f32) {
    let needs_key = n.input.is_none()
        && n.cold.text_ref().is_some_and(|tn| {
            !tn.spec.redacted
                && tn.spec.positioned().is_none()
                && tn.spec.shape().is_none_or(|(sb, _)| sb != scale_bits)
        });
    if needs_key && let Some(tn) = n.cold.text_mut() {
        tn.spec.key_shape_with(None, scale);
    }
}

/// Ensures every non-redacted, non-positioned present text leaf in `row_slot`'s subtree has its
/// `shape_key` populated at `scale` before Taffy measurement, text layout, or un-deferring.
#[inline]
#[doc(hidden)] pub fn ensure_row_text_shapes(
    nodes: &mut [Node], topo: &[types::SlotTopo], row_slot: usize, scale: f32,
) {
    if row_slot >= nodes.len() || row_slot >= topo.len() || nodes[row_slot].geom_flags.is_exiting() {
        return;
    }
    let scale_bits = scale.to_bits();
    let mut cur = Some(row_slot);
    while let Some(s) = cur {
        cur = next_present_in_subtree(nodes, topo, row_slot, s);
        ensure_node_text_shape(&mut nodes[s], scale_bits, scale);
    }
}

impl ScratchBuf for Vec<Option<rune_layout::ScrollCullResult>> {
    #[inline] fn clear(&mut self) { Vec::clear(self); }
    fn cap(&mut self) { shrink_clear(self, 32); }
    fn trim(&mut self) { shrink_clear(self, 8); }
    #[inline] fn retained_bytes(&self) -> usize { vec_cap_bytes(self) }
}

rune_core::tls::thread_local! {
    static CULL_RESULTS_SCRATCH: RefCell<ScratchSlot<Vec<Option<rune_layout::ScrollCullResult>>>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_cull_results_scratch() { rest_slot(&CULL_RESULTS_SCRATCH); }
fn trim_cull_results_scratch() { trim_slot(&CULL_RESULTS_SCRATCH); }

#[inline]
pub(super) fn take_cull_results() -> ScratchGuard<Vec<Option<rune_layout::ScrollCullResult>>> {
    take_slot(&CULL_RESULTS_SCRATCH, rest_cull_results_scratch, trim_cull_results_scratch)
}
