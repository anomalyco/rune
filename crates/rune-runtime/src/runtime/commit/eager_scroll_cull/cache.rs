//! Cached row-span & pin metadata for incremental [`super::EagerScrollCullState`] commits.
//!
//! When a subsequent commit preserves `nodes.len()` and `list_idx..list_end` (plus `list_align`
//! and `web_focus`), [`resolve_list_rows`] reuses the previous commit's `Rc<[RowSpan]>` with zero
//! reallocation and re-validates style eligibility and static pin status only for rows containing
//! any `NodeFlags::REBUILT` node, merging dynamic focus / layout-read / external-target pins on
//! top.

use std::cell::RefCell;
use std::rc::Rc;

use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use rune_layout::MIN_SCROLL_CULL_ROWS;

use super::super::*;
use super::eligibility::{
    PinContext, child_row_style_eligible, node_pins_row, row_contains_live_focus_target,
    row_matches_reveal,
};
use super::{EagerCullViewport, subtree_end};

const EMPTY_LAYOUT_READS: layout_read::LayoutReads = Vec::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RowSpan {
    #[doc(hidden)] pub start: u32,
    #[doc(hidden)] pub end: u32,
}

/// Structural and static-pin cache carried on [`EagerCullViewport`] across commits.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct CachedRows {
    #[doc(hidden)] pub nodes_len: usize,
    #[doc(hidden)] pub vp_idx: usize,
    #[doc(hidden)] pub list_idx: usize,
    #[doc(hidden)] pub list_end: usize,
    #[doc(hidden)] pub list_parent: Option<usize>,
    #[doc(hidden)] pub list_align: AlignItems,
    #[doc(hidden)] pub web_focus: bool,
    #[doc(hidden)] pub has_external_targets: bool,
    #[doc(hidden)] pub has_nested_virtual: bool,
    /// `false` once an isolated splice (`Retained`/`Remount`) alters node count or shifts
    /// `vp_idx`/`list_idx`/`list_parent`, preventing stale `RowSpan` index reuse until rebuilt.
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
        &self,
        nodes_len: usize,
        list_idx: usize,
        list_end: usize,
        list_parent: Option<usize>,
        list_align: AlignItems,
        web_focus: bool,
    ) -> bool {
        self.indices_fresh
            && self.nodes_len == nodes_len
            && self.list_idx == list_idx
            && self.list_end == list_end
            && self.list_parent == list_parent
            && self.list_align == list_align
            && self.web_focus == web_focus
            && self.rows.len() >= MIN_SCROLL_CULL_ROWS
    }
}

#[doc(hidden)] pub struct ResolvedRows {
    #[doc(hidden)] pub rows: Rc<[RowSpan]>,
    #[doc(hidden)] pub static_pinned: Rc<[u32]>,
    #[doc(hidden)] pub pinned_children: Vec<u32>,
    #[doc(hidden)] pub row_ids_hash: u64,
    #[doc(hidden)] pub has_external_targets: bool,
    #[doc(hidden)] pub has_nested_virtual: bool,
}

#[inline(always)]
fn mix_row_id(acc: u64, id: u64) -> u64 {
    (acc ^ id)
        .wrapping_mul(0x517c_c1b7_2722_0a95)
        .rotate_left(17)
}

#[inline(always)]
fn node_declares_external_target(n: &Node) -> bool {
    n.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.above.is_some() || r.above_boundary.is_some() || r.span_y_of.is_some())
}

#[inline]
fn can_skip_external_target_scan(nodes: &[Node], p: &EagerCullViewport) -> bool {
    let c = &p.cache;
    if !c.indices_fresh
        || c.has_external_targets
        || c.has_nested_virtual
        || p.list_id == NodeId(0)
        || c.nodes_len != nodes.len()
        || c.list_idx >= c.list_end
        || c.list_end > nodes.len()
    {
        return false;
    }
    let list_node = &nodes[c.list_idx];
    if list_node.id != p.list_id || list_node.parent() != c.list_parent || list_node.rebuilt() {
        return false;
    }
    let last_in_subtree = c.list_end == c.list_idx + 1
        || nodes[c.list_end - 1]
            .parent()
            .is_some_and(|pr| pr >= c.list_idx);
    let next_outside =
        c.list_end == nodes.len() || nodes[c.list_end].parent().is_none_or(|pr| pr < c.list_idx);
    last_in_subtree && next_outside
}

/// Computes `subtree_end(nodes, root)` in `O(spans)` by jumping across `same_path && moved`
/// [`memo_reuse::ReusedSpan`]s whose root is already inside `root`'s subtree.
#[inline]
#[doc(hidden)] pub fn subtree_end_reused(
    nodes: &[Node],
    root: usize,
    reused: &[memo_reuse::ReusedSpan],
) -> usize {
    if reused.is_empty() {
        return subtree_end(nodes, root);
    }
    let n = nodes.len();
    let mut end = root + 1;
    let mut span_idx = reused.partition_point(|s| s.new_start + s.len <= end);
    while end < n {
        if !nodes[end].parent().is_some_and(|p| p >= root) {
            break;
        }
        while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= end {
            span_idx += 1;
        }
        if let Some(s) = reused.get(span_idx)
            && s.same_path
            && s.moved
            && s.new_start == end
            && s.len > 1
            && end + s.len <= n
        {
            // Every node inside a `ReusedSpan` has `parent >= s.new_start > root` or shares
            // `nodes[s.new_start].parent() >= Some(root)` (coalesced siblings), so the entire
            // span lies strictly inside `root`'s subtree.
            end += s.len;
            span_idx += 1;
            continue;
        }
        end += 1;
    }
    #[cfg(debug_assertions)]
    debug_assert_eq!(end, subtree_end(nodes, root));
    end
}

/// Collects all external anchor / span targets across `nodes`, skipping unchanged cached lists
/// and `same_path && moved` `ReusedSpan`s coming from previous culled lists with zero external
/// targets.
#[doc(hidden)] pub fn collect_external_targets<'a>(
    nodes: &'a [Node],
    prev_eager_culls: &[EagerCullViewport],
    reused: &[memo_reuse::ReusedSpan],
    old_nodes_len: usize,
) -> Vec<&'a str> {
    let mut external_targets: Vec<&'a str> = Vec::new();
    let has_skippable = prev_eager_culls
        .iter()
        .any(|p| can_skip_external_target_scan(nodes, p));
    let has_clean_prev = !reused.is_empty()
        && prev_eager_culls.iter().any(|p| {
            p.cache.indices_fresh
                && !p.cache.has_external_targets
                && p.cache.nodes_len == old_nodes_len
        });
    let mut span_idx = 0usize;
    let mut i = 0usize;
    while i < nodes.len() {
        if has_skippable
            && let Some(skip_end) = prev_eager_culls.iter().find_map(|p| {
                (p.cache.list_idx == i && can_skip_external_target_scan(nodes, p))
                    .then_some(p.cache.list_end)
            })
        {
            i = skip_end;
            continue;
        }
        if has_clean_prev {
            while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= i {
                span_idx += 1;
            }
            if let Some(s) = reused.get(span_idx)
                && s.same_path
                && s.moved
                && s.new_start == i
                && s.len > 1
                && i + s.len <= nodes.len()
                && prev_eager_culls.iter().any(|p| {
                    p.cache.indices_fresh
                        && !p.cache.has_external_targets
                        && p.cache.nodes_len == old_nodes_len
                        && p.cache.list_idx <= s.old_start
                        && s.old_start + s.len <= p.cache.list_end
                })
            {
                #[cfg(debug_assertions)]
                debug_assert!(
                    nodes[i..i + s.len]
                        .iter()
                        .all(|n| !node_declares_external_target(n)),
                    "skipped ReusedSpan unexpectedly declared an external target"
                );
                i += s.len;
                span_idx += 1;
                continue;
            }
        }
        if let Some(r) = nodes[i].cold.get().and_then(|c| c.rare.get()) {
            if let Some(a) = r.above.as_ref() && !a.key.is_empty() {
                external_targets.push(a.key.as_str());
            }
            if let Some(b) = r.above_boundary.as_deref() {
                external_targets.push(b);
            }
            if let Some(s) = r.span_y_of.as_deref() {
                external_targets.push(s);
            }
        }
        i += 1;
    }
    external_targets
}

#[inline]
fn row_has_static_pin(nodes: &[Node], start: usize, end: usize, web_focus: bool) -> bool {
    let static_ctx = PinContext {
        focused: None,
        web_focus,
        layout_reads: &EMPTY_LAYOUT_READS,
        external_targets: &[],
    };
    (start..end).any(|j| node_pins_row(nodes, start, j, &static_ctx))
}

#[inline]
fn path_matches_focus(path: &str, focused: &str) -> bool {
    path == focused
        || (focused.len() > path.len()
            && focused.starts_with(path)
            && focused.as_bytes()[path.len()] == b'/')
}

fn merge_dynamic_pins(
    nodes: &[Node],
    list_idx: usize,
    rows: &[RowSpan],
    static_pinned: &[u32],
    pin_ctx: &PinContext<'_>,
) -> Vec<u32> {
    if pin_ctx.layout_reads.is_empty() && pin_ctx.external_targets.is_empty() {
        let list_path = nodes[list_idx].path.as_str();
        let focus_in_list = pin_ctx
            .focused
            .filter(|fp| list_path.is_empty() || path_matches_focus(list_path, fp));
        let Some(fp) = focus_in_list else {
            return static_pinned.to_vec();
        };
        let mut pinned = static_pinned.to_vec();
        for (ord, row) in rows.iter().enumerate().skip(1) {
            let start = row.start as usize;
            let end = row.end as usize;
            if path_matches_focus(nodes[start].path.as_str(), fp)
                && row_contains_live_focus_target(nodes, start, end, fp, pin_ctx.web_focus)
            {
                let ord_u32 = ord as u32;
                if let Err(pos) = pinned.binary_search(&ord_u32) {
                    pinned.insert(pos, ord_u32);
                }
            }
        }
        return pinned;
    }

    let mut pinned = static_pinned.to_vec();
    let mut added = false;
    for (ord, row) in rows.iter().enumerate().skip(1) {
        let ord_u32 = ord as u32;
        if static_pinned.binary_search(&ord_u32).is_ok() {
            continue;
        }
        let start = row.start as usize;
        let end = row.end as usize;
        let dyn_pin = (start..end).any(|j| node_pins_row(nodes, start, j, pin_ctx));
        if dyn_pin {
            pinned.push(ord_u32);
            added = true;
        }
    }
    if added {
        rune_core::sort::sort_u32(&mut pinned);
    }
    pinned
}

/// Merges row ordinals (`> 0`) targeted by active `Keep`, `Reveal`, and `GlideRevealState`
/// requests on viewport `vp_path` into `pinned_children` (kept sorted and deduplicated), leaving
/// cached `static_pinned` metadata untouched.
///
/// Callers guard this behind `scroll_requests.owns(vp_path)` so steady-state commits pay zero cost.
#[doc(hidden)] pub fn merge_scroll_request_pins(
    nodes: &[Node],
    list_idx: usize,
    rows: &[RowSpan],
    vp_path: &str,
    scroll_requests: &crate::runtime::scroll::requests::Requests,
    pinned_children: &mut Vec<u32>,
) {
    let list_path = nodes[list_idx].path.as_str();
    let in_list = |p: &str| list_path.is_empty() || path_matches_focus(list_path, p);

    let mut keep_paths: Vec<&str> = Vec::new();
    for k in scroll_requests.keeps() {
        if k.viewport != vp_path {
            continue;
        }
        if in_list(k.path.as_str()) {
            keep_paths.push(k.path.as_str());
        }
        if let Some(ref hold) = k.hold
            && in_list(hold.path.as_str())
        {
            keep_paths.push(hold.path.as_str());
        }
        for fb in &k.fallbacks {
            if in_list(fb.path.as_str()) {
                keep_paths.push(fb.path.as_str());
            }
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

    if keep_paths.is_empty() && reveals.is_empty() {
        return;
    }

    let initial_len = pinned_children.len();
    let mut added = false;
    for (ord, row) in rows.iter().enumerate().skip(1) {
        let ord_u32 = ord as u32;
        if pinned_children[..initial_len].binary_search(&ord_u32).is_ok() {
            continue;
        }
        let start = row.start as usize;
        let end = row.end as usize;
        let row_path = nodes[start].path.as_str();
        let pin_for_keep = keep_paths.iter().any(|&p| path_matches_focus(row_path, p));
        let pin_for_reveal = !pin_for_keep
            && reveals
                .iter()
                .any(|&(scope, key, hl)| row_matches_reveal(nodes, start, end, scope, key, hl));
        if pin_for_keep || pin_for_reveal {
            pinned_children.push(ord_u32);
            added = true;
        }
    }
    if added {
        rune_core::sort::sort_u32(pinned_children);
    }
}

#[inline]
fn list_has_external_targets(
    nodes: &[Node],
    list_idx: usize,
    list_end: usize,
    external_targets: &[&str],
) -> bool {
    !external_targets.is_empty()
        && nodes[list_idx..list_end]
            .iter()
            .any(node_declares_external_target)
}

enum IncrementalTry {
    Resolved(ResolvedRows),
    Ineligible,
    FallbackFullScan,
}

#[allow(clippy::too_many_arguments)]
fn try_incremental_rows(
    nodes: &[Node],
    taffy: &LayoutEngine,
    list_idx: usize,
    list_end: usize,
    list_align: AlignItems,
    pin_ctx: &PinContext<'_>,
    prev: &CachedRows,
    reused: &[memo_reuse::ReusedSpan],
) -> IncrementalTry {
    if prev.has_nested_virtual
        || !prev.matches_frame(
            nodes.len(),
            list_idx,
            list_end,
            nodes[list_idx].parent(),
            list_align,
            pin_ctx.web_focus,
        )
    {
        return IncrementalTry::FallbackFullScan;
    }

    // Fast path 1: list container itself was reused verbatim (`!rebuilt()`) and contains no nested
    // virtual list or virtual items that `remount::emit` could splice inside an unrebuilt ancestor.
    if !nodes[list_idx].rebuilt() {
        let rows = Rc::clone(&prev.rows);
        let static_pinned = Rc::clone(&prev.static_pinned);
        let pinned_children = merge_dynamic_pins(nodes, list_idx, &rows, &static_pinned, pin_ctx);
        let has_external_targets = if prev.has_external_targets {
            list_has_external_targets(nodes, list_idx, list_end, pin_ctx.external_targets)
        } else {
            false
        };
        return IncrementalTry::Resolved(ResolvedRows {
            rows,
            static_pinned,
            pinned_children,
            row_ids_hash: prev.row_ids_hash,
            has_external_targets,
            has_nested_virtual: false,
        });
    }

    // Fast path 2: container rebuilt (e.g. partial row mutation or same-shape rebuild). Verify
    // row spans in place and re-validate style & static pins only on rows with any `REBUILT` node.
    let prev_rows = &prev.rows;
    let prev_pins = &prev.static_pinned;
    let mut expected_start = list_idx + 1;
    let mut cur_hash = 0u64;
    let mut has_zero_id = false;
    let mut all_rows_rebuilt = true;
    let mut has_nested_virtual = false;
    let mut pin_cursor = 0usize;
    let mut new_static_pinned: Option<Vec<u32>> = None;
    let mut reused_idx = reused.partition_point(|s| s.new_start + s.len <= expected_start);

    for (ord, span) in prev_rows.iter().enumerate() {
        let start = span.start as usize;
        let end = span.end as usize;
        if start != expected_start
            || start >= end
            || end > list_end
            || nodes[start].parent() != Some(list_idx)
        {
            return IncrementalTry::FallbackFullScan;
        }
        while reused_idx < reused.len()
            && reused[reused_idx].new_start + reused[reused_idx].len <= start
        {
            reused_idx += 1;
        }
        // Plain-reused rows carry `NodeFlags::REBUILT = true` from `take_reused_node`, even though
        // their entire `start..end` subtree was moved verbatim from `old_nodes[start..end]` with
        // identical styles, children, cold metadata, and handlers. Skip interior scans, style
        // eligibility, and static-pin checks in O(1) when a `same_path && moved` `ReusedSpan`
        // covers `start..end` at unchanged indices.
        let plain_reused_row = reused.get(reused_idx).is_some_and(|s| {
            s.same_path
                && s.moved
                && s.new_start <= start
                && end <= s.new_start + s.len
                && s.old_start + (start - s.new_start) == start
        });
        let row_rebuilt = if plain_reused_row {
            #[cfg(debug_assertions)]
            {
                debug_assert!(!nodes[start].virtual_list() && !nodes[start].virtual_items());
                for n in &nodes[(start + 1)..end] {
                    debug_assert!(n.parent().is_some_and(|p| p >= start));
                    debug_assert!(!n.virtual_list() && !n.virtual_items());
                }
                debug_assert!(child_row_style_eligible(nodes, taffy, start, end, list_align));
            }
            false
        } else {
            let mut rebuilt = nodes[start].rebuilt();
            has_nested_virtual |= nodes[start].virtual_list() || nodes[start].virtual_items();
            for n in &nodes[(start + 1)..end] {
                if !n.parent().is_some_and(|p| p >= start) {
                    return IncrementalTry::FallbackFullScan;
                }
                rebuilt |= n.rebuilt();
                has_nested_virtual |= n.virtual_list() || n.virtual_items();
            }
            rebuilt
        };
        expected_start = end;

        let id = nodes[start].id;
        has_zero_id |= id == NodeId(0);
        cur_hash = mix_row_id(cur_hash, id.0);
        all_rows_rebuilt &= row_rebuilt;

        let ord_u32 = ord as u32;
        while pin_cursor < prev_pins.len() && prev_pins[pin_cursor] < ord_u32 {
            pin_cursor += 1;
        }
        let was_pinned = pin_cursor < prev_pins.len() && prev_pins[pin_cursor] == ord_u32;

        if row_rebuilt {
            if !child_row_style_eligible(nodes, taffy, start, end, list_align) {
                return IncrementalTry::Ineligible;
            }
            let now_pinned =
                ord_u32 != 0 && row_has_static_pin(nodes, start, end, pin_ctx.web_focus);
            if let Some(ref mut v) = new_static_pinned {
                if now_pinned {
                    v.push(ord_u32);
                }
            } else if now_pinned != was_pinned {
                let mut v = prev_pins[..pin_cursor].to_vec();
                if now_pinned {
                    v.push(ord_u32);
                }
                new_static_pinned = Some(v);
            }
        } else if let Some(ref mut v) = new_static_pinned
            && was_pinned
        {
            v.push(ord_u32);
        }
    }
    if expected_start != list_end {
        return IncrementalTry::FallbackFullScan;
    }

    let rows = Rc::clone(&prev.rows);
    let static_pinned = if !all_rows_rebuilt && (has_zero_id || cur_hash != prev.row_ids_hash) {
        // Reused rows may have shifted or swapped ordinals without setting `REBUILT`: re-validate
        // styles and static pins across `rows` while still reusing `Rc<[RowSpan]>`.
        let mut rebuilt_pins = Vec::new();
        for (ord, span) in rows.iter().enumerate() {
            let start = span.start as usize;
            let end = span.end as usize;
            if !child_row_style_eligible(nodes, taffy, start, end, list_align) {
                return IncrementalTry::Ineligible;
            }
            if ord != 0 && row_has_static_pin(nodes, start, end, pin_ctx.web_focus) {
                rebuilt_pins.push(ord as u32);
            }
        }
        if rebuilt_pins.as_slice() == prev.static_pinned.as_ref() {
            Rc::clone(&prev.static_pinned)
        } else {
            Rc::from(rebuilt_pins)
        }
    } else {
        match new_static_pinned {
            Some(v) => Rc::from(v),
            None => Rc::clone(&prev.static_pinned),
        }
    };

    let pinned_children = merge_dynamic_pins(nodes, list_idx, &rows, &static_pinned, pin_ctx);
    let has_external_targets =
        list_has_external_targets(nodes, list_idx, list_end, pin_ctx.external_targets);
    IncrementalTry::Resolved(ResolvedRows {
        rows,
        static_pinned,
        pinned_children,
        row_ids_hash: cur_hash,
        has_external_targets,
        has_nested_virtual,
    })
}

/// Resolves row spans and pinned row ordinals for `list_idx..list_end`, reusing `prev`'s cached
/// `RowSpan` table incrementally whenever the list structure matches.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_list_rows(
    nodes: &[Node],
    taffy: &LayoutEngine,
    list_idx: usize,
    list_end: usize,
    list_align: AlignItems,
    pin_ctx: &PinContext<'_>,
    prev: Option<&EagerCullViewport>,
    reused: &[memo_reuse::ReusedSpan],
) -> Option<ResolvedRows> {
    if let Some(prev) = prev {
        match try_incremental_rows(
            nodes,
            taffy,
            list_idx,
            list_end,
            list_align,
            pin_ctx,
            &prev.cache,
            reused,
        ) {
            IncrementalTry::Resolved(res) => return Some(res),
            IncrementalTry::Ineligible => return None,
            IncrementalTry::FallbackFullScan => {}
        }
    }

    let mut rows = Vec::new();
    let mut static_pinned = Vec::new();
    let mut cur_hash = 0u64;
    let mut has_nested_virtual = false;
    let mut cur = list_idx + 1;
    while cur < list_end {
        if nodes[cur].parent() != Some(list_idx) {
            return None;
        }
        let row_end = subtree_end(nodes, cur);
        if !child_row_style_eligible(nodes, taffy, cur, row_end, list_align) {
            return None;
        }
        cur_hash = mix_row_id(cur_hash, nodes[cur].id.0);
        has_nested_virtual |= nodes[cur..row_end]
            .iter()
            .any(|n| n.virtual_list() || n.virtual_items());
        let row_ord = rows.len() as u32;
        if row_ord != 0 && row_has_static_pin(nodes, cur, row_end, pin_ctx.web_focus) {
            static_pinned.push(row_ord);
        }
        rows.push(RowSpan {
            start: cur as u32,
            end: row_end as u32,
        });
        cur = row_end;
    }
    if rows.len() < MIN_SCROLL_CULL_ROWS {
        return None;
    }
    let rows: Rc<[RowSpan]> = Rc::from(rows);
    let static_pinned: Rc<[u32]> = Rc::from(static_pinned);
    let pinned_children = merge_dynamic_pins(nodes, list_idx, &rows, &static_pinned, pin_ctx);
    let has_external_targets =
        list_has_external_targets(nodes, list_idx, list_end, pin_ctx.external_targets);
    Some(ResolvedRows {
        rows,
        static_pinned,
        pinned_children,
        row_ids_hash: cur_hash,
        has_external_targets,
        has_nested_virtual,
    })
}

/// Ensures every non-redacted, non-positioned text leaf in `nodes[start..end]` has its
/// `shape_key` populated at `scale` before Taffy measurement, text layout, or un-deferring.
#[inline]
#[doc(hidden)] pub fn ensure_row_text_shapes(nodes: &mut [Node], start: usize, end: usize, scale: f32) {
    let scale_bits = scale.to_bits();
    for n in &mut nodes[start..end] {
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
}

impl ScratchBuf for Vec<Option<rune_layout::ScrollCullResult>> {
    #[inline]
    fn clear(&mut self) { Vec::clear(self); }
    fn cap(&mut self) { shrink_clear(self, 32); }
    fn trim(&mut self) { shrink_clear(self, 8); }
    #[inline]
    fn retained_bytes(&self) -> usize { vec_cap_bytes(self) }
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
