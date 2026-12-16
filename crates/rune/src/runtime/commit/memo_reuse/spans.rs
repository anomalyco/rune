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
pub(crate) struct A11yReusedSpan {
    pub(crate) new_start: u32,
    pub(crate) old_start: u32,
    pub(crate) len: u32,
    pub(crate) box_clean: bool,
    pub(crate) local_xy_clean: bool,
}

#[cfg(any(target_arch = "wasm32", test))]
const WEB_SPAN_RING_CAP: usize = 8;

#[cfg(any(target_arch = "wasm32", test))]
#[derive(Default)]
struct WebSpanSlot {
    /// Earliest generation aliasing into `from_gen` via `on_identity_gen` (equals `from_gen` when
    /// none), so readers cached before a mid-commit focus-swap or retry still match after
    /// `on_identity_gen` or eviction of the preceding slot.
    from_base: u64,
    from_gen: u64,
    to_gen: u64,
    /// Latest generation reached from `to_gen` via `on_identity_gen` (equals `to_gen` initially).
    to_alias: u64,
    spans: Vec<A11yReusedSpan>,
}

#[cfg(any(target_arch = "wasm32", test))]
#[derive(Default)]
struct WebSpanRing {
    slots: [WebSpanSlot; WEB_SPAN_RING_CAP],
    head: usize,
    len: usize,
    /// Pending `(base, tip)` identity-generation chain awaiting the next `push`, including when
    /// the ring is empty after `rest()`/`clear()`.
    pending_id: Option<(u64, u64)>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl WebSpanRing {
    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.pending_id = None;
        for slot in &mut self.slots {
            slot.from_base = 0;
            slot.from_gen = 0;
            slot.to_gen = 0;
            slot.to_alias = 0;
            slot.spans.clear();
        }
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

    fn push(&mut self, from_gen: u64, to_gen: u64, step: &[A11yReusedSpan]) {
        let from_base = match self.pending_id.take() {
            Some((base, tip)) if tip == from_gen => base,
            _ => from_gen,
        };
        if self.len > 0 {
            let latest = (self.head + WEB_SPAN_RING_CAP - 1) % WEB_SPAN_RING_CAP;
            if self.slots[latest].to_alias != from_gen {
                self.clear();
            }
        }
        let slot = &mut self.slots[self.head];
        slot.from_base = from_base;
        slot.from_gen = from_gen;
        slot.to_gen = to_gen;
        slot.to_alias = to_gen;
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
        if self.len > 0 {
            let latest = (self.head + WEB_SPAN_RING_CAP - 1) % WEB_SPAN_RING_CAP;
            if self.slots[latest].to_alias == from_gen {
                self.slots[latest].to_alias = to_gen;
            }
        }
        self.pending_id = match self.pending_id {
            Some((base, tip)) if tip == from_gen => Some((base, to_gen)),
            _ => Some((from_gen, to_gen)),
        };
    }

    fn compose_into(&self, from_gen: u64, to_gen: u64, out: &mut Vec<A11yReusedSpan>) -> bool {
        out.clear();
        if self.len == 0 || from_gen == to_gen {
            return false;
        }
        let oldest = (self.head + WEB_SPAN_RING_CAP - self.len) % WEB_SPAN_RING_CAP;
        let Some(mut off) = (0..self.len).find(|&o| {
            let s = &self.slots[(oldest + o) % WEB_SPAN_RING_CAP];
            s.from_base == from_gen || s.from_gen == from_gen
        }) else {
            return false;
        };
        let first = &self.slots[(oldest + off) % WEB_SPAN_RING_CAP];
        out.extend_from_slice(&first.spans);
        let mut cur_alias = first.to_alias;
        off += 1;
        if first.to_gen == to_gen || cur_alias == to_gen {
            return true;
        }
        let mut tmp = Vec::with_capacity(out.len());
        while off < self.len {
            let slot = &self.slots[(oldest + off) % WEB_SPAN_RING_CAP];
            if slot.from_gen != cur_alias {
                out.clear();
                return false;
            }
            tmp.clear();
            compose_spans(out, &slot.spans, &mut tmp);
            std::mem::swap(out, &mut tmp);
            cur_alias = slot.to_alias;
            if slot.to_gen == to_gen || cur_alias == to_gen {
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
pub(in crate::runtime) struct A11yReusedTracker {
    from_nodes_gen: u64,
    to_nodes_gen: u64,
    /// `true` when this tracker represents the identity mapping on `from_nodes_gen == to_nodes_gen`.
    identity: bool,
    spans: Vec<A11yReusedSpan>,
    scratch: Vec<A11yReusedSpan>,
    #[cfg(any(target_arch = "wasm32", test))]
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

fn build_prune_spans(remap: &[Option<usize>], out: &mut Vec<A11yReusedSpan>) {
    let mut run_old = 0usize;
    let mut run_new = 0usize;
    let mut run_len = 0usize;
    for (old_i, &mapped) in remap.iter().enumerate() {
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
    pub(in crate::runtime) fn note_walk_gen(&mut self, nodes_gen: u64) {
        self.from_nodes_gen = nodes_gen;
        self.to_nodes_gen = nodes_gen;
        self.identity = true;
        self.spans.clear();
    }

    /// Advances `to_nodes_gen` across a temporary swap/restore or measurement generation bump
    /// that leaves the committed `tree.nodes` logically unchanged.
    #[inline]
    pub(crate) fn on_identity_gen(&mut self, from_gen: u64, to_gen: u64) {
        if self.to_nodes_gen == from_gen && (self.identity || !self.spans.is_empty()) {
            self.to_nodes_gen = to_gen;
        }
        #[cfg(any(target_arch = "wasm32", test))]
        self.web_ring.on_identity_gen(from_gen, to_gen);
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        let base = self
            .spans
            .capacity()
            .saturating_add(self.scratch.capacity())
            .saturating_mul(std::mem::size_of::<A11yReusedSpan>());
        #[cfg(any(target_arch = "wasm32", test))]
        {
            base.saturating_add(self.web_ring.heap_bytes())
        }
        #[cfg(not(any(target_arch = "wasm32", test)))]
        {
            base
        }
    }

    #[inline]
    pub(in crate::runtime) fn spans_for(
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
    #[cfg(any(target_arch = "wasm32", test))]
    #[inline]
    pub(in crate::runtime) fn compose_web_spans_into(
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
    pub(in crate::runtime) fn clear(&mut self) {
        self.clear_desktop();
        #[cfg(any(target_arch = "wasm32", test))]
        self.web_ring.clear();
    }

    pub(in crate::runtime) fn rest(&mut self) {
        self.clear_desktop();
        if self.spans.capacity() > 32 {
            self.spans.shrink_to(0);
        }
        self.scratch.clear();
        if self.scratch.capacity() > 32 {
            self.scratch.shrink_to(0);
        }
        #[cfg(any(target_arch = "wasm32", test))]
        self.web_ring.rest();
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn record_commit(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        old_nodes: &[Node],
        old_present_len: usize,
        nodes: &[Node],
        present_len: usize,
        reused: &[ReusedSpan],
        taffy: &LayoutEngine,
        text_epoch_unchanged: bool,
        no_reflow_widths: bool,
    ) {
        let desktop_active =
            self.to_nodes_gen == prev_nodes_gen && (self.identity || !self.spans.is_empty());
        if !desktop_active && !cfg!(any(target_arch = "wasm32", test)) {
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
                let clean = can_box_clean
                    && new_n.epoch() == old_n.epoch()
                    && !is_box_written(taffy, new_n.taffy)
                    && new_n.local.w.to_bits() == old_n.local.w.to_bits()
                    && new_n.local.h.to_bits() == old_n.local.h.to_bits()
                    && new_n.inset_idx == old_n.inset_idx
                    && new_n.inset_idx != types::NodeTables::OVERFLOW
                    && (new_n.target == [0.0; 4]) == (old_n.target == [0.0; 4])
                    && !new_n.text_spec().is_some_and(|t| t.cold.live.is_some());
                let xy_clean = new_n.local.x.to_bits() == old_n.local.x.to_bits()
                    && new_n.local.y.to_bits() == old_n.local.y.to_bits();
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
        #[cfg(any(target_arch = "wasm32", test))]
        self.web_ring.push(prev_nodes_gen, cur_nodes_gen, &self.scratch);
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

    pub(in crate::runtime) fn on_prune(
        &mut self,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        remap: &[Option<usize>],
    ) {
        let desktop_active =
            self.to_nodes_gen == prev_nodes_gen && (self.identity || !self.spans.is_empty());
        #[cfg(any(target_arch = "wasm32", test))]
        {
            self.scratch.clear();
            build_prune_spans(remap, &mut self.scratch);
            self.web_ring.push(prev_nodes_gen, cur_nodes_gen, &self.scratch);
        }
        if !desktop_active {
            self.clear_desktop();
            self.scratch.clear();
            return;
        }
        if self.identity {
            #[cfg(not(any(target_arch = "wasm32", test)))]
            {
                self.scratch.clear();
                build_prune_spans(remap, &mut self.scratch);
            }
            std::mem::swap(&mut self.spans, &mut self.scratch);
            self.scratch.clear();
            self.identity = false;
            self.to_nodes_gen = cur_nodes_gen;
            return;
        }
        self.scratch.clear();
        for &s in &self.spans {
            if s.len == 0 {
                continue;
            }
            let start = s.new_start as usize;
            let last = start + s.len as usize - 1;
            if let (Some(ns), Some(nl)) = (
                remap.get(start).copied().flatten(),
                remap.get(last).copied().flatten(),
            ) && nl + 1 == ns + s.len as usize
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
                if let Some(new_i) = remap.get(start + k).copied().flatten() {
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
