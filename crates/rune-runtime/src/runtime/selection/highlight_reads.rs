//! Batched post-layout geometry reads for keyed [`TextHighlight`](crate::TextHighlight) ranges
//! mounted inside a vertical scroll viewport ([`Tx::read_highlights_after_layout`],
//! [`Tx::read_highlights_after_layout_with`]).
use std::cell::{Cell, RefCell};
use std::hash::BuildHasher;

use rune_core::tls::thread_local;

use super::*;
use crate::runtime::commit::apply::unkeyed::{PooledScratch, PooledScratchPool};
use crate::runtime::rest::{hash_usable_cap, shrink_clear, shrink_map};

#[doc(hidden)] pub mod types;

pub use types::*;

/// Returns the authored/model UTF-8 byte range preserved directly on `h` before any
/// `text_input` display transform / IME preedit or static [`TextSpec`] display projection
/// remapped its display `start..end`, so concealed-interior carets keep their exact authored byte.
#[inline]
fn authored_highlight_range(h: &crate::text::TextHighlight) -> std::ops::Range<usize> {
    h.authored_range()
}

/// Whether node `i` is inside scroll viewport `viewport` without crossing an `El::above` overlay
/// boundary.
fn in_viewport(tree: &crate::runtime::types::TreeState, i: usize, viewport: usize) -> bool {
    let mut cur = Some(i);
    while let Some(p) = cur {
        if p == viewport {
            return true;
        }
        if tree.node(p).above.is_some() {
            return false;
        }
        cur = tree.node(p).parent();
    }
    false
}

/// Whether a viewport-relative highlight bounding rect `[x, y, w, h]` intersects a viewport of
/// pre-commit size `(vp_w, vp_h)`.
#[inline]
#[doc(hidden)] pub fn rect_visible_in_viewport([x, y, w, h]: [f32; 4], vp_w: f32, vp_h: f32) -> bool {
    if !(vp_w > 0.0 && vp_h > 0.0 && h > 0.0 && y + h > 0.0 && y < vp_h) {
        return false;
    }
    if w > 0.0 {
        x + w > 0.0 && x < vp_w
    } else if w == 0.0 {
        x >= 0.0 && x <= vp_w
    } else {
        false
    }
}

const ACTIVE_TRIM_CAP: usize = 64;
const MAX_RETAINED_CAP: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TailEntry { hash: u64, q_idx: usize, tail_start: usize }

/// Strictly `'static`, epoch-guarded scratch reused across batched highlight layout reads.
/// Uses `std::collections::HashMap` (SipHash `RandomState`) so untrusted selector tails keep
/// hash-flooding protection, and verifies exact tail bytes on every bucket probe.
#[derive(Default)]
struct HighlightReadsScratch {
    tail_entries: Vec<TailEntry>,
    tail_buckets: std::collections::HashMap<u64, (usize, usize)>,
    node_hits: Vec<(usize, usize, usize)>,
    matched_queries: Vec<usize>,
    candidates: Vec<usize>,
}

#[inline]
fn shrink_vec_to<T>(v: &mut Vec<T>, cap: usize) {
    shrink_clear(v, cap);
    if v.capacity() > cap { *v = Vec::new(); }
}

impl HighlightReadsScratch {
    #[inline]
    fn clear_node(&mut self) { self.node_hits.clear(); self.matched_queries.clear(); }

    #[inline]
    fn hash_tail(&self, tail: &str) -> u64 { self.tail_buckets.hasher().hash_one(tail) }

    fn populate_tails(&mut self, keys: &[String]) {
        self.tail_entries.clear();
        {
            let hasher = self.tail_buckets.hasher();
            for (q_idx, sel) in keys.iter().enumerate() {
                if sel.is_empty() { continue; }
                for tail in super::key_index::tails(sel) {
                    self.tail_entries.push(TailEntry { hash: hasher.hash_one(tail), q_idx, tail_start: sel.len() - tail.len() });
                }
            }
        }
        self.finish_tail_buckets();
    }

    fn finish_tail_buckets(&mut self) {
        self.tail_buckets.clear();
        self.tail_entries.sort_unstable_by_key(|e| (e.hash, e.q_idx, e.tail_start));
        let (mut i, n) = (0usize, self.tail_entries.len());
        while i < n {
            let (hash, start) = (self.tail_entries[i].hash, i);
            i += 1;
            while i < n && self.tail_entries[i].hash == hash { i += 1; }
            self.tail_buckets.insert(hash, (start, i - start));
        }
    }

    fn push_node_hit(&mut self, h_idx: usize, hkey: &str, hash: u64, node_path: &str, keys: &[String]) {
        let Some(&(start, len)) = self.tail_buckets.get(&hash) else { return };
        let q_start = self.matched_queries.len();
        for &entry in &self.tail_entries[start..start + len] {
            let sel = keys[entry.q_idx].as_str();
            if sel.as_bytes().get(entry.tail_start..) == Some(hkey.as_bytes())
                && crate::flight::selects_under(sel, node_path, hkey)
            {
                self.matched_queries.push(entry.q_idx);
            }
        }
        let q_len = self.matched_queries.len() - q_start;
        if q_len > 0 { self.node_hits.push((h_idx, q_start, q_len)); }
    }

    fn shrink_to(&mut self, cap: usize) -> bool {
        self.clear();
        shrink_vec_to(&mut self.tail_entries, cap);
        shrink_map(&mut self.tail_buckets, cap);
        if self.tail_buckets.capacity() > hash_usable_cap(cap) { self.tail_buckets = std::collections::HashMap::new(); }
        shrink_vec_to(&mut self.node_hits, cap);
        shrink_vec_to(&mut self.matched_queries, cap);
        shrink_vec_to(&mut self.candidates, cap);
        self.has_capacity()
    }
}

impl PooledScratch for HighlightReadsScratch {
    #[inline]
    fn clear(&mut self) {
        self.tail_entries.clear(); self.tail_buckets.clear(); self.clear_node(); self.candidates.clear();
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.tail_entries.capacity() > 0
            || self.tail_buckets.capacity() > 0
            || self.node_hits.capacity() > 0
            || self.matched_queries.capacity() > 0
            || self.candidates.capacity() > 0
    }

    fn cap(&mut self) -> bool { self.shrink_to(MAX_RETAINED_CAP) }
    fn trim(&mut self) -> bool { self.shrink_to(ACTIVE_TRIM_CAP) }
}

thread_local! {
    static HIGHLIGHT_READS_SCRATCH: RefCell<Option<HighlightReadsScratch>> = const { RefCell::new(None) };
    static HIGHLIGHT_READS_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static HIGHLIGHT_READS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn trim_highlight_reads_scratch() { highlight_reads_pool().trim(); }
fn release_highlight_reads_scratch() { highlight_reads_pool().release(); }

#[inline(always)]
fn highlight_reads_pool() -> PooledScratchPool<HighlightReadsScratch> {
    PooledScratchPool {
        slot: &HIGHLIGHT_READS_SCRATCH,
        epoch: &HIGHLIGHT_READS_REST_EPOCH,
        registered: &HIGHLIGHT_READS_HOOKS_REGISTERED,
        on_trim: trim_highlight_reads_scratch,
        on_rest: release_highlight_reads_scratch,
    }
}

#[inline]
fn with_highlight_reads_scratch<R>(f: impl FnOnce(&mut HighlightReadsScratch) -> R) -> R {
    let mut guard = highlight_reads_pool().checkout();
    let out = f(&mut guard);
    drop(guard);
    out
}

impl RuntimeCore {
    fn is_live_vertical_viewport(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        n.scroll.is_some()
            && n.scroll_axes.y()
            && !self.subtree_exiting(i)
            && !self.subtree_unmounted(i)
    }

    fn live_vertical_scroll_viewport(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        selector: &str,
    ) -> Option<usize> {
        if selector.is_empty() {
            return None;
        }
        if let Some(ix) = index
            && let Some(i) = ix.first_in_tree(&self.tree, None, selector)
            && self.is_live_vertical_viewport(i)
        {
            return Some(i);
        }
        let has_slash = selector.contains('/');
        self.tree.walk_present().find(|&i| {
            self.live_node_matches(i, selector, has_slash) && self.is_live_vertical_viewport(i)
        })
    }

    /// Internal horizontal scroll offset (in logical points) for a single-line `text_input` node,
    /// matching [`Self::highlight_caret_box`]. Range queries via [`Self::span_boxes_indexed`] do
    /// not subtract this offset themselves.
    #[inline]
    fn single_line_field_scroll(&self, n: &Node, spec: &TextSpec) -> f32 {
        if spec.positioned().is_none()
            && let Some(inp) = n.input.as_deref()
            && inp.single_line
        {
            self.edit.single_line_scroll(&n.path)
        } else {
            0.0
        }
    }

    fn highlight_anchor_in(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        viewport: usize,
        key: &str,
    ) -> Option<HighlightAnchor> {
        if key.is_empty() {
            return None;
        }
        let vp_win = self.placed_tree(viewport, true);
        let mut first_match: Option<(NodeId, std::ops::Range<usize>)> = None;
        let mut win_union: Option<[f32; 4]> = None;

        let mut visit = |i: usize| {
            let n = self.tree.node(i);
            let Some(spec) = n.text_spec() else { return };
            if spec.cold.highlights.is_empty()
                || n.is_secure()
                || self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !in_viewport(&self.tree, i, viewport)
            {
                return;
            }
            let len = super::links::layout_len(n, spec);
            let mut ranges = Vec::new();
            let mut carets = Vec::new();
            for h in &spec.cold.highlights {
                if !h.is_caret() && h.start >= h.end {
                    continue;
                }
                let Some(hkey) = h.key.as_deref() else { continue };
                if !crate::flight::selects_under(key, &n.path, hkey) {
                    continue;
                }
                if h.is_caret() {
                    let live = if let Some(pt) = spec.positioned() {
                        pt.caret(h.start as usize).is_some()
                    } else {
                        let content = spec.display_str(n.input.as_deref());
                        let clamped = content.floor_char_boundary((h.start as usize).min(content.len()));
                        n.elided.is_none_or(|e| e.caret_byte(clamped, content.len()).is_some())
                    };
                    if !live {
                        continue;
                    }
                    first_match.get_or_insert_with(|| (n.id, authored_highlight_range(h)));
                    carets.push(h);
                } else {
                    let (da, db) = super::links::drawn(n, h.start, h.end);
                    if (da as usize).min(len) >= (db as usize).min(len) {
                        continue;
                    }
                    first_match.get_or_insert_with(|| (n.id, authored_highlight_range(h)));
                    ranges.push((0usize, h.start, h.end));
                }
            }
            if ranges.is_empty() && carets.is_empty() {
                return;
            }
            let nt = self.node_target(i);
            let node_win = self.placed_tree(i, true);
            let dx = node_win[0] - nt[0];
            let dy = node_win[1] - nt[1];
            let field_scroll_x = self.single_line_field_scroll(n, spec);
            let mut absorb = |r: [f32; 4], extra_dx: f32| {
                let wx0 = r[0] + dx + extra_dx;
                let wy0 = r[1] + dy;
                let wx1 = r[2] + dx + extra_dx;
                let wy1 = r[3] + dy;
                win_union = Some(win_union.map_or([wx0, wy0, wx1, wy1], |u| {
                    [u[0].min(wx0), u[1].min(wy0), u[2].max(wx1), u[3].max(wy1)]
                }));
            };
            if !ranges.is_empty() {
                for (_, r) in self.span_boxes_indexed(n, nt, 1.0, ranges) {
                    absorb(r, -field_scroll_x);
                }
            }
            for h in carets {
                if let Some(r) = self.highlight_caret_box(n, spec, nt, 1.0, h) {
                    absorb(r, 0.0);
                }
            }
        };

        match index {
            Some(ix) => ix.marked(key).into_iter().for_each(&mut visit),
            None => self.tree.walk_nodes().for_each(|(i, _)| visit(i)),
        }

        let (node, range) = first_match?;
        let Some([x0, y0, x1, y1]) = win_union else {
            return Some(HighlightAnchor::from_parts(node, range, None, None, false));
        };
        let (w, h) = (x1 - x0, y1 - y0);
        let window_rect = [x0, y0, w, h];
        let viewport_rect = [x0 - vp_win[0], y0 - vp_win[1], w, h];
        let visible = rect_visible_in_viewport(viewport_rect, vp_win[2], vp_win[3]);
        Some(HighlightAnchor::from_parts(node, range, Some(window_rect), Some(viewport_rect), visible))
    }

    /// Captures pre-commit `previous_key` anchors for any uncaptured post-layout highlight reads
    /// queued on `tx`, against the current (pre-commit) node tree.
    #[doc(hidden)] pub fn capture_highlight_read_anchors(&mut self, tx: &mut Tx) {
        let Some(cold) = tx.cold() else { return };
        if cold.highlight_reads.is_empty() {
            return;
        }
        let mut uncaptured = 0usize;
        let mut anchor_lookups = 0usize;
        for read in &cold.highlight_reads {
            if matches!(read.anchor, AnchorState::Uncaptured) {
                uncaptured += 1;
                if read.query.previous_key.as_deref().is_some_and(|k| !k.is_empty()) {
                    anchor_lookups += 1;
                }
            }
        }
        if uncaptured == 0 {
            return;
        }
        if anchor_lookups > 0 && !self.tree.is_empty() {
            self.tree.prepare_key_index(self.commit.commit_gen(), anchor_lookups * 2);
        }
        let Some(cold) = tx.cold.as_deref_mut() else { return };
        let index = self.key_index();
        for read in &mut cold.highlight_reads {
            if !matches!(read.anchor, AnchorState::Uncaptured) {
                continue;
            }
            let captured = read
                .query
                .previous_key
                .as_deref()
                .filter(|k| !k.is_empty())
                .and_then(|prev_key| {
                    let vp = self.live_vertical_scroll_viewport(index, &read.query.viewport)?;
                    self.highlight_anchor_in(index, vp, prev_key)
                });
            read.anchor = AnchorState::Captured(captured);
        }
    }

    /// Resolves one batched highlight layout query against the current post-layout, post-scroll
    /// tree using `index` when available.
    #[doc(hidden)] pub fn resolve_highlight_layout_batch(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        query: &HighlightLayoutQuery,
        previous_anchor: Option<HighlightAnchor>,
    ) -> HighlightLayoutBatch {
        let Some(v) = self.live_vertical_scroll_viewport(index, &query.viewport) else {
            return HighlightLayoutBatch::from_parts(None, [0.0, 0.0], [0.0, 0.0], previous_anchor, None, vec![None; query.keys.len()]);
        };
        let vp_win = self.placed_tree(v, true);
        let st = self.scroll.scrolls.get(&self.tree.node(v).id);
        let scroll_offset = st.map_or([0.0, 0.0], |s| [s.x.shift() as f32, s.offset as f32]);
        let scroll_max = st.map_or([0.0, 0.0], |s| [s.x.max as f32, s.max as f32]);
        if query.keys.iter().all(String::is_empty) {
            return HighlightLayoutBatch::from_parts(Some(vp_win), scroll_offset, scroll_max, previous_anchor, None, vec![None; query.keys.len()]);
        }

        struct Accum {
            node: NodeId,
            range: std::ops::Range<usize>,
            win_union: [f32; 4],
            lines: Vec<[f32; 4]>,
            matched_anchor: bool,
        }

        let mut accum: Vec<Option<Accum>> = (0..query.keys.len()).map(|_| None).collect();
        with_highlight_reads_scratch(|scratch| {
            scratch.populate_tails(&query.keys);
            let mut visit = |scratch: &mut HighlightReadsScratch, i: usize| {
                let n = self.tree.node(i);
                let Some(spec) = n.text_spec() else { return };
                if spec.cold.highlights.is_empty()
                    || n.is_secure()
                    || self.subtree_exiting(i)
                    || self.subtree_unmounted(i)
                    || !in_viewport(&self.tree, i, v)
                {
                    return;
                }
                scratch.clear_node();
                for (h_idx, h) in spec.cold.highlights.iter().enumerate() {
                    let Some(hkey) = h.key.as_deref() else { continue };
                    let hash = scratch.hash_tail(hkey);
                    scratch.push_node_hit(h_idx, hkey, hash, &n.path, &query.keys);
                }
                if scratch.node_hits.is_empty() {
                    scratch.clear_node();
                    return;
                }
                let nt = self.node_target(i);
                let node_win = self.placed_tree(i, true);
                let (dx, dy) = (node_win[0] - nt[0], node_win[1] - nt[1]);
                let field_scroll_x = self.single_line_field_scroll(n, spec);
                let mut boxes = self.span_boxes_indexed(
                    n,
                    nt,
                    1.0,
                    scratch.node_hits.iter().enumerate().filter_map(|(slot, &(h_idx, _, _))| {
                        let h = &spec.cold.highlights[h_idx];
                        (!h.is_caret()).then_some((slot, h.start, h.end))
                    }),
                );
                if field_scroll_x != 0.0 {
                    for (_, r) in &mut boxes {
                        r[0] -= field_scroll_x;
                        r[2] -= field_scroll_x;
                    }
                }
                for (slot, &(h_idx, _, _)) in scratch.node_hits.iter().enumerate() {
                    let h = &spec.cold.highlights[h_idx];
                    if h.is_caret() && let Some(r) = self.highlight_caret_box(n, spec, nt, 1.0, h) {
                        boxes.push((slot, r));
                    }
                }
                for (slot, r) in boxes {
                    let (h_idx, q_start, q_len) = scratch.node_hits[slot];
                    let range = authored_highlight_range(&spec.cold.highlights[h_idx]);
                    let (wx0, wy0, wx1, wy1) = (r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy);
                    let vp_line = [wx0 - vp_win[0], wy0 - vp_win[1], wx1 - wx0, wy1 - wy0];
                    let is_anchor = previous_anchor
                        .as_ref()
                        .is_some_and(|a| a.node == n.id && a.range.start == range.start);
                    for &q_idx in &scratch.matched_queries[q_start..q_start + q_len] {
                        match &mut accum[q_idx] {
                            Some(acc) => {
                                acc.win_union = [
                                    acc.win_union[0].min(wx0), acc.win_union[1].min(wy0),
                                    acc.win_union[2].max(wx1), acc.win_union[3].max(wy1),
                                ];
                                acc.lines.push(vp_line);
                                acc.matched_anchor |= is_anchor;
                            }
                            slot_acc @ None => {
                                *slot_acc = Some(Accum {
                                    node: n.id, range: range.clone(),
                                    win_union: [wx0, wy0, wx1, wy1],
                                    lines: vec![vp_line], matched_anchor: is_anchor,
                                });
                            }
                        }
                    }
                }
                scratch.clear_node();
            };

            match index {
                Some(ix) => {
                    scratch.candidates.clear();
                    for sel in &query.keys {
                        if !sel.is_empty() { ix.extend_marked(sel, &mut scratch.candidates); }
                    }
                    rune_core::sort::sort_usize(&mut scratch.candidates);
                    scratch.candidates.dedup();
                    for ci in 0..scratch.candidates.len() {
                        let i = scratch.candidates[ci];
                        visit(scratch, i);
                    }
                }
                None => {
                    for (i, _) in self.tree.walk_nodes() { visit(scratch, i); }
                }
            }
        });

        let mut matched_previous = None;
        let highlights = accum
            .into_iter()
            .enumerate()
            .map(|(idx, acc)| {
                let acc = acc?;
                if matched_previous.is_none() && acc.matched_anchor {
                    matched_previous = Some(idx);
                }
                let [x0, y0, x1, y1] = acc.win_union;
                let (w, h) = (x1 - x0, y1 - y0);
                Some(HighlightLayout::from_parts(acc.node, acc.range, [x0, y0, w, h], [x0 - vp_win[0], y0 - vp_win[1], w, h], acc.lines))
            })
            .collect();

        HighlightLayoutBatch::from_parts(Some(vp_win), scroll_offset, scroll_max, previous_anchor, matched_previous, highlights)
    }

    /// Resolves and delivers batched post-layout highlight reads queued on `tx` after the current
    /// frame's commit, layout, and scroll pass. Mutations and requests made by callbacks take
    /// effect on the next frame.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn run_post_layout_highlight_reads(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
    ) {
        let reads = tx.take_cold(|cold| &mut cold.highlight_reads);
        if reads.is_empty() {
            return;
        }
        let active: Vec<(HighlightLayoutQuery, Option<HighlightAnchor>, HighlightReadFn)> = reads
            .into_iter()
            .filter_map(|r| {
                let f = r.f.take()?;
                let anchor = match r.anchor {
                    AnchorState::Captured(a) => a,
                    AnchorState::Uncaptured => None,
                };
                Some((r.query, anchor, f))
            })
            .collect();
        if active.is_empty() {
            return;
        }
        let lookups: usize = active.iter().map(|(q, _, _)| q.keys.len() + 1).sum();
        if !self.tree.is_empty() {
            self.tree.prepare_key_index(self.commit.commit_gen(), lookups);
        }
        let resolved: Vec<(HighlightReadFn, HighlightLayoutBatch)> = {
            let index = self.key_index();
            active
                .into_iter()
                .map(|(query, anchor, f)| {
                    let batch = self.resolve_highlight_layout_batch(index, &query, anchor);
                    (f, batch)
                })
                .collect()
        };
        let mut ran_shared = false;
        for (f, batch) in resolved {
            let mut one = self.transaction(app);
            let ok = self.run_guarded_handler(app, &mut one, |_this, app, out| {
                f(app.states(), batch, out);
            });
            if !ok {
                self.commit.dirty = true;
                self.commit.note_state_mutated();
                ran_shared = true;
                break;
            }
            let live_only = std::mem::take(&mut one.live_only);
            let stayed_local = live_only || one.local_only;
            if live_only {
                one.strip_live_only_motion();
            } else {
                self.commit.dirty = true;
                self.commit.note_state_mutated();
            }
            if !stayed_local {
                ran_shared = true;
            }
            self.capture_highlight_read_anchors(&mut one);
            self.latch_after_picks(app, &mut one);
            if live_only && !self.commit.dirty && !one.frame_work() {
                let rechecks = one.take_cold(|cold| &mut cold.recheck_held_drag);
                if !rechecks.is_empty() {
                    self.arm_recheck_held_drags(rechecks);
                }
            }
            if std::mem::take(&mut one.request_poll) {
                one.wakes.push(std::time::Duration::ZERO);
            }
            self.schedule_tx_wakes(&mut one);
            merge(&mut self.frame.pending, one);
        }
        if ran_shared {
            app.notify_state_changed();
        }
    }
}

#[cfg(test)]
#[path = "highlights_fast_tests.rs"]
mod fast_tests;
