//! Cross-commit reused-span tracking for incremental accessibility walks (`a11y/tree/cache/skip.rs`
//! and `web/a11y/tree/cache/skip.rs`).
//!
//! Records `same_path` [`ReusedSpan`]s across commits (splitting each span into maximal sub-runs
//! tagged with `box_clean` and `local_xy_clean` when Taffy did not rewrite the node's box and its
//! local geometry/inset/target stayed bit-identical), composes spans across consecutive commits and
//! `prune_exited` compactions, retains a multi-consumer ring for `&self` web mirror readers, and
//! resets the desktop tracker to identity whenever `walk_cached` finishes on the current `nodes_gen`.

#![forbid(unsafe_code)]

use super::*;

#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool {
    taffy.boxes_clean_since_apply()
}

#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_layout::SlotId) -> bool {
    taffy.is_box_written(slot)
}

/// One contiguous, sorted, disjoint span mapping `old_start..old_start + len` (in the previous
/// accessibility walk's `nodes`) to `new_start..new_start + len` (in the current `nodes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct A11yReusedSpan {
    #[doc(hidden)] pub new_start: u32,
    #[doc(hidden)] pub old_start: u32,
    #[doc(hidden)] pub len: u32,
    #[doc(hidden)] pub box_clean: bool,
    #[doc(hidden)] pub local_xy_clean: bool,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
const WEB_SPAN_RING_CAP: usize = 8;

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
const WEB_ID_HOP_CAP: usize = 32;

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Default)]
struct WebSpanSlot {
    from_gen: u64,
    to_gen: u64,
    spans: Vec<A11yReusedSpan>,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Default)]
struct WebSpanRing {
    slots: [WebSpanSlot; WEB_SPAN_RING_CAP],
    head: usize,
    len: usize,
    /// Bounded FIFO ring of `(from_gen, to_gen)` identity-generation hops emitted by
    /// `on_identity_gen`, retaining intermediate endpoints across multi-hop chains, slot
    /// evictions, and empty rings (including after `clear()`/`rest()`).
    id_hops: [(u64, u64); WEB_ID_HOP_CAP],
    id_head: usize,
    id_len: usize,
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl WebSpanRing {
    fn clear_slots(&mut self) {
        self.head = 0;
        self.len = 0;
        for slot in &mut self.slots {
            slot.from_gen = 0;
            slot.to_gen = 0;
            slot.spans.clear();
        }
    }

    fn clear(&mut self) {
        self.clear_slots();
        self.id_head = 0;
        self.id_len = 0;
        self.id_hops.fill((0, 0));
    }

    fn rest(&mut self) {
        self.clear();
        for slot in &mut self.slots {
            if slot.spans.capacity() > 32 {
                slot.spans.shrink_to(0);
            }
        }
    }

    fn heap_bytes(&self) -> usize {
        self.slots
            .iter()
            .fold(0usize, |acc, s| acc.saturating_add(s.spans.capacity()))
            .saturating_mul(std::mem::size_of::<A11yReusedSpan>())
    }

    /// Advances `g` along retained `(from, to)` identity hops (preferring the newest matching hop
    /// if a generation were ever reused), stopping once `stop_at` is reached or after at most
    /// `id_len` steps so cycles cannot loop.
    #[inline]
    fn resolve_alias(&self, mut g: u64, stop_at: u64) -> u64 {
        if self.id_len == 0 || g == stop_at {
            return g;
        }
        let oldest = (self.id_head + WEB_ID_HOP_CAP - self.id_len) % WEB_ID_HOP_CAP;
        for _ in 0..self.id_len {
            let Some(next) = (0..self.id_len).rev().find_map(|off| {
                let (from, to) = self.id_hops[(oldest + off) % WEB_ID_HOP_CAP];
                (from == g).then_some(to)
            }) else {
                break;
            };
            g = next;
            if g == stop_at {
                break;
            }
        }
        g
    }

    fn push(&mut self, from_gen: u64, to_gen: u64, step: &[A11yReusedSpan]) {
        if self.len > 0 {
            let latest = (self.head + WEB_SPAN_RING_CAP - 1) % WEB_SPAN_RING_CAP;
            let latest_to = self.slots[latest].to_gen;
            if self.resolve_alias(latest_to, from_gen) != from_gen {
                // Keep retained `id_hops` so hops leading into `from_gen` after an unaliased gap
                // still resolve for the newly pushed slot.
                self.clear_slots();
            }
        }
        let slot = &mut self.slots[self.head];
        slot.from_gen = from_gen;
        slot.to_gen = to_gen;
        slot.spans.clear();
        slot.spans.extend_from_slice(step);
        self.head = (self.head + 1) % WEB_SPAN_RING_CAP;
        if self.len < WEB_SPAN_RING_CAP {
            self.len += 1;
        }
    }

    #[inline]
    fn on_identity_gen(&mut self, from_gen: u64, to_gen: u64) {
        if from_gen == to_gen {
            return;
        }
        self.id_hops[self.id_head] = (from_gen, to_gen);
        self.id_head = (self.id_head + 1) % WEB_ID_HOP_CAP;
        if self.id_len < WEB_ID_HOP_CAP {
            self.id_len += 1;
        }
    }

    /// Composes retained span slots and identity-generation hops from `from_gen` to `to_gen` into
    /// `out`. Returns `true` with an empty `out` when `from_gen != to_gen` is linked solely by
    /// retained identity hops, and `false` (with `out` cleared) when `from_gen == to_gen` or when
    /// an unaliased bump or eviction breaks the chain.
    fn compose_into(&self, from_gen: u64, to_gen: u64, out: &mut Vec<A11yReusedSpan>) -> bool {
        out.clear();
        if from_gen == to_gen {
            return false;
        }
        if self.resolve_alias(from_gen, to_gen) == to_gen {
            return true;
        }
        if self.len == 0 {
            return false;
        }
        let oldest = (self.head + WEB_SPAN_RING_CAP - self.len) % WEB_SPAN_RING_CAP;
        let Some(mut off) = (0..self.len).find(|&o| {
            let s = &self.slots[(oldest + o) % WEB_SPAN_RING_CAP];
            self.resolve_alias(from_gen, s.from_gen) == s.from_gen
        }) else {
            return false;
        };
        let first = &self.slots[(oldest + off) % WEB_SPAN_RING_CAP];
        out.extend_from_slice(&first.spans);
        let mut cur_gen = first.to_gen;
        off += 1;
        if self.resolve_alias(cur_gen, to_gen) == to_gen {
            return true;
        }
        let mut tmp = Vec::with_capacity(out.len());
        while off < self.len {
            let slot = &self.slots[(oldest + off) % WEB_SPAN_RING_CAP];
            if self.resolve_alias(cur_gen, slot.from_gen) != slot.from_gen {
                out.clear();
                return false;
            }
            tmp.clear();
            compose_spans(out, &slot.spans, &mut tmp);
            std::mem::swap(out, &mut tmp);
            cur_gen = slot.to_gen;
            if self.resolve_alias(cur_gen, to_gen) == to_gen {
                return true;
            }
            off += 1;
        }
        out.clear();
        false
    }
}

/// Tracks composed `same_path` reused spans from the last accessibility walk's `nodes_gen` to the
/// current `TreeState::nodes_gen()`.
#[derive(Default)]
#[doc(hidden)] pub struct A11yReusedTracker {
    from_nodes_gen: u64,
    to_nodes_gen: u64,
    /// `true` when this tracker represents the identity mapping on `from_nodes_gen == to_nodes_gen`.
    identity: bool,
    spans: Vec<A11yReusedSpan>,
    scratch: Vec<A11yReusedSpan>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    web_ring: WebSpanRing,
}

#[inline]
fn push_merged(out: &mut Vec<A11yReusedSpan>, span: A11yReusedSpan) {
    if span.len == 0 {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.new_start + last.len == span.new_start
        && last.old_start + last.len == span.old_start
        && last.box_clean == span.box_clean
        && last.local_xy_clean == span.local_xy_clean
    {
        last.len += span.len;
        return;
    }
    out.push(span);
}

fn compose_spans(s1: &[A11yReusedSpan], s2: &[A11yReusedSpan], out: &mut Vec<A11yReusedSpan>) {
    let mut hint = 0usize;
    for b in s2 {
        let b_old_start = b.old_start;
        let b_old_end = b.old_start + b.len;
        let mut j = if hint < s1.len()
            && s1[hint].new_start <= b_old_start
            && (hint == 0 || s1[hint - 1].new_start + s1[hint - 1].len <= b_old_start)
        {
            let mut k = hint;
            while k < s1.len() && s1[k].new_start + s1[k].len <= b_old_start {
                k += 1;
            }
            k
        } else {
            s1.partition_point(|a| a.new_start + a.len <= b_old_start)
        };
        while j < s1.len() {
            let a = s1[j];
            if a.new_start >= b_old_end {
                break;
            }
            let mid_lo = a.new_start.max(b_old_start);
            let mid_hi = (a.new_start + a.len).min(b_old_end);
            if mid_hi > mid_lo {
                push_merged(
                    out,
                    A11yReusedSpan {
                        new_start: b.new_start + (mid_lo - b_old_start),
                        old_start: a.old_start + (mid_lo - a.new_start),
                        len: mid_hi - mid_lo,
                        box_clean: a.box_clean && b.box_clean,
                        local_xy_clean: a.local_xy_clean && b.local_xy_clean,
                    },
                );
            }
            if a.new_start + a.len <= b_old_end {
                j += 1;
            } else {
                break;
            }
        }
        hint = j;
    }
}

fn build_prune_spans(
    prefix_identity: usize,
    tail_remap: &[Option<usize>],
    out: &mut Vec<A11yReusedSpan>,
) {
    let mut run_old = 0usize;
    let mut run_new = 0usize;
    let mut run_len = prefix_identity;
    for (k, &mapped) in tail_remap.iter().enumerate() {
        let old_i = prefix_identity + k;
        if let Some(new_i) = mapped {
            if run_len > 0 && old_i == run_old + run_len && new_i == run_new + run_len {
                run_len += 1;
            } else {
                if run_len > 0 {
                    push_merged(
                        out,
                        A11yReusedSpan {
                            new_start: run_new as u32,
                            old_start: run_old as u32,
                            len: run_len as u32,
                            box_clean: true,
                            local_xy_clean: true,
                        },
                    );
                }
                run_old = old_i;
                run_new = new_i;
                run_len = 1;
            }
        } else if run_len > 0 {
            push_merged(
                out,
                A11yReusedSpan {
                    new_start: run_new as u32,
                    old_start: run_old as u32,
                    len: run_len as u32,
                    box_clean: true,
                    local_xy_clean: true,
                },
            );
            run_len = 0;
        }
    }
    if run_len > 0 {
        push_merged(
            out,
            A11yReusedSpan {
                new_start: run_new as u32,
                old_start: run_old as u32,
                len: run_len as u32,
                box_clean: true,
                local_xy_clean: true,
            },
        );
    }
}

impl A11yReusedTracker {
    #[inline]
    #[doc(hidden)] pub fn note_walk_gen(&mut self, nodes_gen: u64) {
        self.from_nodes_gen = nodes_gen;
        self.to_nodes_gen = nodes_gen;
        self.identity = true;
        self.spans.clear();
    }

    /// Advances `to_nodes_gen` across a temporary swap/restore or measurement generation bump
    /// that leaves the committed `tree.nodes` logically unchanged.
    #[inline]
    #[doc(hidden)] pub fn on_identity_gen(&mut self, from_gen: u64, to_gen: u64) {
        if self.to_nodes_gen == from_gen && (self.identity || !self.spans.is_empty()) {
            self.to_nodes_gen = to_gen;
        }
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        self.web_ring.on_identity_gen(from_gen, to_gen);
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        let base = self
            .spans
            .capacity()
            .saturating_add(self.scratch.capacity())
            .saturating_mul(std::mem::size_of::<A11yReusedSpan>());
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        {
            base.saturating_add(self.web_ring.heap_bytes())
        }
        #[cfg(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))))]
        {
            base
        }
    }

    #[inline]
    #[doc(hidden)] pub fn spans_for(
        &self,
        from_nodes_gen: u64,
        to_nodes_gen: u64,
    ) -> &[A11yReusedSpan] {
        if !self.identity
            && self.from_nodes_gen == from_nodes_gen
            && self.to_nodes_gen == to_nodes_gen
        {
            &self.spans
        } else {
            &[]
        }
    }

    /// Composes per-commit reused spans from `from_gen` to `to_gen` into `out` for `&self` web
    /// mirror consumers without mutating the desktop tracker.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn compose_web_spans_into(
        &self,
        from_gen: u64,
        to_gen: u64,
        out: &mut Vec<A11yReusedSpan>,
    ) -> bool {
        self.web_ring.compose_into(from_gen, to_gen, out)
    }

    #[inline]
    fn clear_desktop(&mut self) {
        self.from_nodes_gen = 0;
        self.to_nodes_gen = 0;
        self.identity = false;
        self.spans.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.clear_desktop();
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        self.web_ring.clear();
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.clear_desktop();
        if self.spans.capacity() > 32 {
            self.spans.shrink_to(0);
        }
        self.scratch.clear();
        if self.scratch.capacity() > 32 {
            self.scratch.shrink_to(0);
        }
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        self.web_ring.rest();
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn record_commit(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        old_nodes: &[Node],
        old_present_len: usize,
        nodes: &[Node],
        present_len: usize,
        reused: &[ReusedSpan],
        taffy: &LayoutEngine,
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        text_epoch_unchanged: bool,
        no_reflow_widths: bool,
    ) {
        let desktop_active =
            self.to_nodes_gen == prev_nodes_gen && (self.identity || !self.spans.is_empty());
        if !desktop_active && !cfg!(any(target_arch = "wasm32", any(test, feature = "test-helpers"))) {
            self.clear_desktop();
            return;
        }
        let can_box_clean =
            boxes_clean_since_apply(taffy) && text_epoch_unchanged && no_reflow_widths;
        let old_limit = old_present_len.min(old_nodes.len());
        let new_limit = present_len.min(nodes.len());
        self.scratch.clear();
        for span in reused {
            if !span.same_path
                || span.len == 0
                || span.old_start.checked_add(span.len).is_none_or(|e| e > old_limit)
                || span.new_start.checked_add(span.len).is_none_or(|e| e > new_limit)
            {
                continue;
            }
            let mut run_k = 0usize;
            let mut run_clean = false;
            let mut run_xy = false;
            let mut in_run = false;
            for k in 0..span.len {
                let ni = span.new_start + k;
                let oi = span.old_start + k;
                let new_n = &nodes[ni];
                let old_n = &old_nodes[oi];
                if new_n.id != old_n.id {
                    if in_run {
                        push_merged(
                            &mut self.scratch,
                            A11yReusedSpan {
                                new_start: (span.new_start + run_k) as u32,
                                old_start: (span.old_start + run_k) as u32,
                                len: (k - run_k) as u32,
                                box_clean: run_clean,
                                local_xy_clean: run_xy,
                            },
                        );
                        in_run = false;
                    }
                    continue;
                }
                let nl = new_geom.local(nodes, ni);
                let ol = old_geom.local(old_nodes, oi);
                let clean = can_box_clean
                    && new_n.epoch() == old_n.epoch()
                    && !is_box_written(taffy, new_n.taffy)
                    && nl.w.to_bits() == ol.w.to_bits()
                    && nl.h.to_bits() == ol.h.to_bits()
                    && types::inset_bits_eq(new_geom.inset(new_n), old_geom.inset(old_n))
                    && (new_geom.target(nodes, ni) == [0.0; 4]) == (old_geom.target(old_nodes, oi) == [0.0; 4])
                    && !new_n.text_spec().is_some_and(|t| t.cold.live.is_some());
                let xy_clean = nl.x.to_bits() == ol.x.to_bits()
                    && nl.y.to_bits() == ol.y.to_bits();
                if !in_run {
                    run_k = k;
                    run_clean = clean;
                    run_xy = xy_clean;
                    in_run = true;
                } else if clean != run_clean || xy_clean != run_xy {
                    push_merged(
                        &mut self.scratch,
                        A11yReusedSpan {
                            new_start: (span.new_start + run_k) as u32,
                            old_start: (span.old_start + run_k) as u32,
                            len: (k - run_k) as u32,
                            box_clean: run_clean,
                            local_xy_clean: run_xy,
                        },
                    );
                    run_k = k;
                    run_clean = clean;
                    run_xy = xy_clean;
                }
            }
            if in_run {
                push_merged(
                    &mut self.scratch,
                    A11yReusedSpan {
                        new_start: (span.new_start + run_k) as u32,
                        old_start: (span.old_start + run_k) as u32,
                        len: (span.len - run_k) as u32,
                        box_clean: run_clean,
                        local_xy_clean: run_xy,
                    },
                );
            }
        }
        self.finish_record(prev_nodes_gen, cur_nodes_gen, desktop_active);
    }

    /// `O(|inner_reused|)` variant of [`Self::record_commit`] for a same-size in-place retained
    /// splice whose exterior prefixes/suffixes (`0..container_idx` and `end..present_len`) stayed
    /// untouched in `nodes`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn record_in_place_commit(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        old_interior: &[Node],
        container_idx: usize,
        start: usize,
        end: usize,
        nodes: &[Node],
        present_len: usize,
        inner_reused: &[ReusedSpan],
        taffy: &LayoutEngine,
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        text_epoch_unchanged: bool,
        no_reflow_widths: bool,
        exterior_box_clean: bool,
    ) {
        let desktop_active =
            self.to_nodes_gen == prev_nodes_gen && (self.identity || !self.spans.is_empty());
        if !desktop_active && !cfg!(any(target_arch = "wasm32", any(test, feature = "test-helpers"))) {
            self.clear_desktop();
            return;
        }
        let can_box_clean =
            boxes_clean_since_apply(taffy) && text_epoch_unchanged && no_reflow_widths;
        let ext_clean = can_box_clean && exterior_box_clean;
        let new_limit = present_len.min(nodes.len());
        let cid = container_idx.min(new_limit);
        let body_end = end.min(new_limit);
        self.scratch.clear();
        if cid > 0 {
            push_merged(
                &mut self.scratch,
                A11yReusedSpan {
                    new_start: 0,
                    old_start: 0,
                    len: cid as u32,
                    box_clean: ext_clean,
                    local_xy_clean: true,
                },
            );
        }
        if cid < new_limit && cid < start {
            let cn = &nodes[cid];
            let c_clean = can_box_clean
                && !is_box_written(taffy, cn.taffy)
                && !cn.text_spec().is_some_and(|t| t.cold.live.is_some());
            push_merged(
                &mut self.scratch,
                A11yReusedSpan {
                    new_start: cid as u32,
                    old_start: cid as u32,
                    len: 1,
                    box_clean: c_clean,
                    local_xy_clean: true,
                },
            );
        }
        for span in inner_reused {
            if !span.same_path
                || span.len == 0
                || span.old_start < start
                || span
                    .old_start
                    .checked_add(span.len)
                    .is_none_or(|e| e > body_end || e - start > old_interior.len())
                || span.new_start.checked_add(span.len).is_none_or(|e| e > new_limit)
            {
                continue;
            }
            let mut run_k = 0usize;
            let mut run_clean = false;
            let mut run_xy = false;
            let mut in_run = false;
            for k in 0..span.len {
                let ni = span.new_start + k;
                let oi = span.old_start - start + k;
                let new_n = &nodes[ni];
                let old_n = &old_interior[oi];
                if new_n.id != old_n.id {
                    if in_run {
                        push_merged(
                            &mut self.scratch,
                            A11yReusedSpan {
                                new_start: (span.new_start + run_k) as u32,
                                old_start: (span.old_start + run_k) as u32,
                                len: (k - run_k) as u32,
                                box_clean: run_clean,
                                local_xy_clean: run_xy,
                            },
                        );
                        in_run = false;
                    }
                    continue;
                }
                let nl = new_geom.local(nodes, ni);
                let old_parent = old_n.parent().and_then(|p| if p >= start { old_interior.get(p - start) } else { nodes.get(p) });
                let ol = old_geom.local_with_parent(old_n, old_parent);
                let clean = can_box_clean
                    && new_n.epoch() == old_n.epoch()
                    && !is_box_written(taffy, new_n.taffy)
                    && nl.w.to_bits() == ol.w.to_bits()
                    && nl.h.to_bits() == ol.h.to_bits()
                    && types::inset_bits_eq(new_geom.inset(new_n), old_geom.inset(old_n))
                    && (new_geom.target(nodes, ni) == [0.0; 4]) == (old_geom.target(old_interior, oi) == [0.0; 4])
                    && !new_n.text_spec().is_some_and(|t| t.cold.live.is_some());
                let xy_clean = nl.x.to_bits() == ol.x.to_bits()
                    && nl.y.to_bits() == ol.y.to_bits();
                if !in_run {
                    run_k = k;
                    run_clean = clean;
                    run_xy = xy_clean;
                    in_run = true;
                } else if clean != run_clean || xy_clean != run_xy {
                    push_merged(
                        &mut self.scratch,
                        A11yReusedSpan {
                            new_start: (span.new_start + run_k) as u32,
                            old_start: (span.old_start + run_k) as u32,
                            len: (k - run_k) as u32,
                            box_clean: run_clean,
                            local_xy_clean: run_xy,
                        },
                    );
                    run_k = k;
                    run_clean = clean;
                    run_xy = xy_clean;
                }
            }
            if in_run {
                push_merged(
                    &mut self.scratch,
                    A11yReusedSpan {
                        new_start: (span.new_start + run_k) as u32,
                        old_start: (span.old_start + run_k) as u32,
                        len: (span.len - run_k) as u32,
                        box_clean: run_clean,
                        local_xy_clean: run_xy,
                    },
                );
            }
        }
        if body_end < new_limit {
            push_merged(
                &mut self.scratch,
                A11yReusedSpan {
                    new_start: body_end as u32,
                    old_start: body_end as u32,
                    len: (new_limit - body_end) as u32,
                    box_clean: ext_clean,
                    local_xy_clean: true,
                },
            );
        }
        self.finish_record(prev_nodes_gen, cur_nodes_gen, desktop_active);
    }

    fn finish_record(&mut self, prev_nodes_gen: u64, cur_nodes_gen: u64, desktop_active: bool) {
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        self.web_ring.push(prev_nodes_gen, cur_nodes_gen, &self.scratch);
        #[cfg(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))))]
        let _ = prev_nodes_gen;
        if !desktop_active {
            self.clear_desktop();
            self.scratch.clear();
            return;
        }
        if self.identity {
            std::mem::swap(&mut self.spans, &mut self.scratch);
            self.scratch.clear();
            self.identity = false;
            self.to_nodes_gen = cur_nodes_gen;
        } else {
            let mut composed = Vec::with_capacity(self.scratch.len());
            compose_spans(&self.spans, &self.scratch, &mut composed);
            self.spans = composed;
            self.scratch.clear();
            self.to_nodes_gen = cur_nodes_gen;
        }
    }

    #[doc(hidden)] pub fn on_prune(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        remap: &[Option<usize>],
    ) {
        self.on_prune_with(prev_nodes_gen, cur_nodes_gen, 0, remap);
    }

    /// Like [`Self::on_prune`] when `0..present_len` stayed at identical indices and only
    /// `present_len..` was compacted according to `tail_remap`.
    #[doc(hidden)] pub fn on_prune_tail(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        present_len: usize,
        tail_remap: &[Option<usize>],
    ) {
        self.on_prune_with(prev_nodes_gen, cur_nodes_gen, present_len, tail_remap);
    }

    fn on_prune_with(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        prefix_identity: usize,
        tail_remap: &[Option<usize>],
    ) {
        let desktop_active =
            self.to_nodes_gen == prev_nodes_gen && (self.identity || !self.spans.is_empty());
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
        {
            self.scratch.clear();
            build_prune_spans(prefix_identity, tail_remap, &mut self.scratch);
            self.web_ring.push(prev_nodes_gen, cur_nodes_gen, &self.scratch);
        }
        if !desktop_active {
            self.clear_desktop();
            self.scratch.clear();
            return;
        }
        if self.identity {
            #[cfg(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))))]
            {
                self.scratch.clear();
                build_prune_spans(prefix_identity, tail_remap, &mut self.scratch);
            }
            std::mem::swap(&mut self.spans, &mut self.scratch);
            self.scratch.clear();
            self.identity = false;
            self.to_nodes_gen = cur_nodes_gen;
            return;
        }
        let map_idx = |i: usize| -> Option<usize> {
            if i < prefix_identity {
                Some(i)
            } else {
                tail_remap.get(i - prefix_identity).copied().flatten()
            }
        };
        self.scratch.clear();
        for &s in &self.spans {
            if s.len == 0 {
                continue;
            }
            let start = s.new_start as usize;
            let last = start + s.len as usize - 1;
            if let (Some(ns), Some(nl)) = (map_idx(start), map_idx(last))
                && nl + 1 == ns + s.len as usize
            {
                push_merged(
                    &mut self.scratch,
                    A11yReusedSpan {
                        new_start: ns as u32,
                        old_start: s.old_start,
                        len: s.len,
                        box_clean: s.box_clean,
                        local_xy_clean: s.local_xy_clean,
                    },
                );
                continue;
            }
            let mut run_k = 0usize;
            let mut run_new = 0usize;
            let mut run_len = 0usize;
            for k in 0..s.len as usize {
                if let Some(new_i) = map_idx(start + k) {
                    if run_len > 0 && k == run_k + run_len && new_i == run_new + run_len {
                        run_len += 1;
                    } else {
                        if run_len > 0 {
                            push_merged(
                                &mut self.scratch,
                                A11yReusedSpan {
                                    new_start: run_new as u32,
                                    old_start: s.old_start + run_k as u32,
                                    len: run_len as u32,
                                    box_clean: s.box_clean,
                                    local_xy_clean: s.local_xy_clean,
                                },
                            );
                        }
                        run_k = k;
                        run_new = new_i;
                        run_len = 1;
                    }
                } else if run_len > 0 {
                    push_merged(
                        &mut self.scratch,
                        A11yReusedSpan {
                            new_start: run_new as u32,
                            old_start: s.old_start + run_k as u32,
                            len: run_len as u32,
                            box_clean: s.box_clean,
                            local_xy_clean: s.local_xy_clean,
                        },
                    );
                    run_len = 0;
                }
            }
            if run_len > 0 {
                push_merged(
                    &mut self.scratch,
                    A11yReusedSpan {
                        new_start: run_new as u32,
                        old_start: s.old_start + run_k as u32,
                        len: run_len as u32,
                        box_clean: s.box_clean,
                        local_xy_clean: s.local_xy_clean,
                    },
                );
            }
        }
        std::mem::swap(&mut self.spans, &mut self.scratch);
        self.scratch.clear();
        self.to_nodes_gen = cur_nodes_gen;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(new_start: u32, old_start: u32, len: u32) -> A11yReusedSpan {
        A11yReusedSpan {
            new_start,
            old_start,
            len,
            box_clean: true,
            local_xy_clean: true,
        }
    }

    #[test]
    fn multi_hop_alias_retains_intermediate_endpoints_and_composes() {
        let mut ring = WebSpanRing::default();
        let s1 = span(2, 0, 4);
        let s2 = span(5, 3, 3);
        let mut out = Vec::new();

        ring.on_identity_gen(10, 12);
        ring.on_identity_gen(12, 14);
        ring.push(14, 15, &[s1]);

        assert!(ring.compose_into(10, 15, &mut out));
        assert_eq!(out, [s1]);
        assert!(ring.compose_into(12, 15, &mut out));
        assert_eq!(out, [s1]);
        assert!(ring.compose_into(14, 15, &mut out));
        assert_eq!(out, [s1]);

        ring.on_identity_gen(15, 17);
        ring.on_identity_gen(17, 19);
        ring.push(19, 20, &[s2]);

        assert!(ring.compose_into(10, 17, &mut out));
        assert_eq!(out, [s1]);
        assert!(ring.compose_into(12, 20, &mut out));
        assert_eq!(out, [span(5, 1, 3)]);
        assert!(ring.compose_into(17, 20, &mut out));
        assert_eq!(out, [s2]);
    }

    #[test]
    fn identity_only_composition_on_empty_and_non_empty_rings() {
        let mut ring = WebSpanRing::default();
        let mut out = vec![span(0, 0, 1)];

        assert!(!ring.compose_into(10, 10, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(10, 12, &mut out));
        assert!(out.is_empty());

        ring.on_identity_gen(10, 12);
        ring.on_identity_gen(12, 14);

        out.push(span(0, 0, 1));
        assert!(ring.compose_into(10, 12, &mut out));
        assert!(out.is_empty());
        out.push(span(0, 0, 1));
        assert!(ring.compose_into(10, 14, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(12, 14, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(14, 10, &mut out));
        assert!(!ring.compose_into(10, 10, &mut out));

        let s = span(1, 0, 2);
        ring.push(14, 15, &[s]);
        ring.on_identity_gen(15, 17);

        out.push(s);
        assert!(ring.compose_into(10, 12, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(10, 14, &mut out));
        assert!(out.is_empty());
        out.push(s);
        assert!(ring.compose_into(15, 17, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(14, 17, &mut out));
        assert_eq!(out, [s]);

        ring.clear();
        assert!(!ring.compose_into(10, 12, &mut out));
        assert!(!ring.compose_into(14, 15, &mut out));
    }

    #[test]
    fn hop_and_slot_eviction_fail_closed() {
        let mut ring = WebSpanRing::default();
        let mut out = Vec::new();
        for i in 0..=WEB_ID_HOP_CAP as u64 {
            ring.on_identity_gen(100 + i, 101 + i);
        }
        let hop_tip = 101 + WEB_ID_HOP_CAP as u64;
        assert!(!ring.compose_into(100, hop_tip, &mut out));
        assert!(!ring.compose_into(100, 101, &mut out));
        assert!(ring.compose_into(101, hop_tip, &mut out));
        assert!(out.is_empty());

        let mut ring = WebSpanRing::default();
        let s = span(0, 0, 2);
        for i in 0..=WEB_SPAN_RING_CAP as u64 {
            ring.push(10 + i, 11 + i, &[s]);
        }
        let slot_tip = 11 + WEB_SPAN_RING_CAP as u64;
        assert!(!ring.compose_into(10, slot_tip, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(11, slot_tip, &mut out));
        assert_eq!(out, [s]);

        // Evicting a hop linking two retained slots breaks composition across them.
        let mut ring = WebSpanRing::default();
        ring.push(1, 2, &[s]);
        ring.on_identity_gen(2, 4);
        ring.push(4, 5, &[s]);
        assert!(ring.compose_into(1, 5, &mut out));
        for i in 0..WEB_ID_HOP_CAP as u64 {
            ring.on_identity_gen(5 + i, 6 + i);
        }
        assert!(!ring.compose_into(1, 5, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(4, 5 + WEB_ID_HOP_CAP as u64, &mut out));
        assert_eq!(out, [s]);
    }

    #[test]
    fn unaliased_bump_discontinuity_and_cycles_fail_closed() {
        let mut ring = WebSpanRing::default();
        let mut out = Vec::new();
        let s = span(0, 0, 3);

        ring.on_identity_gen(10, 12);
        ring.on_identity_gen(12, 14);
        ring.push(14, 15, &[s]);

        assert!(!ring.compose_into(10, 16, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(11, 15, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(10, 13, &mut out));
        assert!(out.is_empty());

        // Unaliased gap 15 -> 16 drops prior slots while retaining hop 16 -> 18 for the new slot.
        ring.on_identity_gen(16, 18);
        ring.push(18, 19, &[s]);
        assert!(!ring.compose_into(10, 19, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(14, 19, &mut out));
        assert!(out.is_empty());
        assert!(!ring.compose_into(15, 19, &mut out));
        assert!(out.is_empty());
        assert!(ring.compose_into(16, 19, &mut out));
        assert_eq!(out, [s]);
        assert!(ring.compose_into(18, 19, &mut out));
        assert_eq!(out, [s]);

        ring.on_identity_gen(19, 19);
        assert!(!ring.compose_into(19, 19, &mut out));
        ring.on_identity_gen(20, 22);
        ring.on_identity_gen(22, 20);
        assert!(!ring.compose_into(20, 25, &mut out));
        assert!(out.is_empty());

        ring.rest();
        assert!(!ring.compose_into(16, 19, &mut out));
        assert!(!ring.compose_into(16, 18, &mut out));
    }

    #[test]
    fn on_prune_tail_matches_on_prune_for_identity_spans_and_web_ring() {
        let cases: &[(usize, &[Option<usize>], &[Option<usize>])] = &[
            (0, &[], &[]),
            (4, &[], &[]),
            (4, &[None, Some(4), Some(5)], &[None, Some(4)]),
            (4, &[Some(4), None, Some(5)], &[Some(4), None]),
            (4, &[None, None], &[]),
        ];
        for &(present_len, tail1, tail2) in cases {
            let full1: Vec<_> = (0..present_len).map(Some).chain(tail1.iter().copied()).collect();
            let full2: Vec<_> = (0..present_len).map(Some).chain(tail2.iter().copied()).collect();
            let mut full = A11yReusedTracker::default();
            let mut tail = A11yReusedTracker::default();
            full.note_walk_gen(10);
            tail.note_walk_gen(10);
            full.on_prune(10, 11, &full1);
            tail.on_prune_tail(10, 11, present_len, tail1);
            assert_eq!(tail.spans_for(10, 11), full.spans_for(10, 11));
            full.on_prune(11, 12, &full2);
            tail.on_prune_tail(11, 12, present_len, tail2);
            assert_eq!(tail.spans_for(10, 12), full.spans_for(10, 12));
            let (mut web_full, mut web_tail) = (Vec::new(), Vec::new());
            assert_eq!(
                tail.compose_web_spans_into(10, 12, &mut web_tail),
                full.compose_web_spans_into(10, 12, &mut web_full),
            );
            assert_eq!(web_tail, web_full);
        }
    }
}
