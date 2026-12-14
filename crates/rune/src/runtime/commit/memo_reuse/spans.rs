//! Cross-commit reused-span tracking for incremental accessibility walks (`a11y/tree/cache/skip.rs`).
//!
//! Records `same_path` [`ReusedSpan`]s across commits (splitting each span into maximal sub-runs
//! tagged with `box_clean` when Taffy did not rewrite the node's box and its local size/inset/target
//! stayed bit-identical), composes spans across consecutive commits and `prune_exited` compactions,
//! and resets to identity whenever `walk_cached` finishes on the current `nodes_gen`.

#![forbid(unsafe_code)]

use super::*;

#[cfg(not(feature = "baseline-taffy"))]
#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool {
    taffy.boxes_clean_since_apply()
}

#[cfg(feature = "baseline-taffy")]
#[inline(always)]
fn boxes_clean_since_apply(_taffy: &LayoutEngine) -> bool {
    false
}

#[cfg(not(feature = "baseline-taffy"))]
#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_taffy::SlotId) -> bool {
    taffy.is_box_written(slot)
}

#[cfg(feature = "baseline-taffy")]
#[inline(always)]
fn is_box_written(_taffy: &LayoutEngine, _slot: rune_taffy::SlotId) -> bool {
    true
}

/// One contiguous, sorted, disjoint span mapping `old_start..old_start + len` (in the previous
/// accessibility walk's `nodes`) to `new_start..new_start + len` (in the current `nodes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct A11yReusedSpan {
    pub(crate) new_start: u32,
    pub(crate) old_start: u32,
    pub(crate) len: u32,
    pub(crate) box_clean: bool,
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

impl A11yReusedTracker {
    #[inline]
    pub(in crate::runtime) fn note_walk_gen(&mut self, nodes_gen: u64) {
        self.from_nodes_gen = nodes_gen;
        self.to_nodes_gen = nodes_gen;
        self.identity = true;
        self.spans.clear();
    }

    /// Advances `to_nodes_gen` across an in-place measurement or retry-restore generation bump
    /// that left the committed `tree.nodes` logically unchanged.
    #[inline]
    pub(in crate::runtime) fn advance_to_gen(&mut self, prev_gen: u64, next_gen: u64) {
        if self.to_nodes_gen == prev_gen && (self.identity || !self.spans.is_empty()) {
            self.to_nodes_gen = next_gen;
        }
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.spans
            .capacity()
            .saturating_add(self.scratch.capacity())
            .saturating_mul(std::mem::size_of::<A11yReusedSpan>())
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

    #[inline]
    pub(in crate::runtime) fn clear(&mut self) {
        self.from_nodes_gen = 0;
        self.to_nodes_gen = 0;
        self.identity = false;
        self.spans.clear();
    }

    pub(in crate::runtime) fn rest(&mut self) {
        self.clear();
        if self.spans.capacity() > 32 {
            self.spans.shrink_to(0);
        }
        self.scratch.clear();
        if self.scratch.capacity() > 32 {
            self.scratch.shrink_to(0);
        }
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
        if self.to_nodes_gen != prev_nodes_gen || (!self.identity && self.spans.is_empty()) {
            self.clear();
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
                if !in_run {
                    run_k = k;
                    run_clean = clean;
                    in_run = true;
                } else if clean != run_clean {
                    push_merged(
                        &mut self.scratch,
                        A11yReusedSpan {
                            new_start: (span.new_start + run_k) as u32,
                            old_start: (span.old_start + run_k) as u32,
                            len: (k - run_k) as u32,
                            box_clean: run_clean,
                        },
                    );
                    run_k = k;
                    run_clean = clean;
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
                    },
                );
            }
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
        if self.to_nodes_gen != prev_nodes_gen || (!self.identity && self.spans.is_empty()) {
            self.clear();
            return;
        }
        self.scratch.clear();
        if self.identity {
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
                                &mut self.scratch,
                                A11yReusedSpan {
                                    new_start: run_new as u32,
                                    old_start: run_old as u32,
                                    len: run_len as u32,
                                    box_clean: true,
                                },
                            );
                        }
                        run_old = old_i;
                        run_new = new_i;
                        run_len = 1;
                    }
                } else if run_len > 0 {
                    push_merged(
                        &mut self.scratch,
                        A11yReusedSpan {
                            new_start: run_new as u32,
                            old_start: run_old as u32,
                            len: run_len as u32,
                            box_clean: true,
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
                        old_start: run_old as u32,
                        len: run_len as u32,
                        box_clean: true,
                    },
                );
            }
            std::mem::swap(&mut self.spans, &mut self.scratch);
            self.scratch.clear();
            self.identity = false;
            self.to_nodes_gen = cur_nodes_gen;
            return;
        }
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
                    },
                );
            }
        }
        std::mem::swap(&mut self.spans, &mut self.scratch);
        self.scratch.clear();
        self.to_nodes_gen = cur_nodes_gen;
    }
}
