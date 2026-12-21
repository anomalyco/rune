//! Outlined cold prune-span composition and multi-span history merging for [`super`].

#![forbid(unsafe_code)]

use super::*;

#[inline]
fn push_run(out: &mut Vec<A11yReusedSpan>, new_start: u32, old_start: u32, len: u32, clean: (bool, bool)) {
    push_merged(out, A11yReusedSpan { new_start, old_start, len, box_clean: clean.0, local_xy_clean: clean.1 });
}

#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
fn build_prune_spans(prefix_identity: usize, tail_remap: &[Option<usize>], out: &mut Vec<A11yReusedSpan>) {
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
                    push_run(out, run_new as u32, run_old as u32, run_len as u32, (true, true));
                }
                run_old = old_i;
                run_new = new_i;
                run_len = 1;
            }
        } else if run_len > 0 {
            push_run(out, run_new as u32, run_old as u32, run_len as u32, (true, true));
            run_len = 0;
        }
    }
    if run_len > 0 {
        push_run(out, run_new as u32, run_old as u32, run_len as u32, (true, true));
    }
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl WebSpanRing {
    #[cold]
    #[inline(never)]
    pub(super) fn compose_multi_slot(
        &self, oldest: usize, mut off: usize, mut cur_gen: u64, to_gen: u64, out: &mut Vec<A11yReusedSpan>,
    ) -> bool {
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

impl A11yReusedTracker {
    #[cold]
    #[inline(never)]
    pub(super) fn compose_pending(&mut self, cur_nodes_gen: u64) {
        let mut composed = Vec::with_capacity(self.scratch.len());
        compose_spans(&self.spans, &self.scratch, &mut composed);
        self.spans = composed;
        self.scratch.clear();
        self.to_nodes_gen = cur_nodes_gen;
    }

    #[cold]
    #[inline(never)]
    pub(super) fn on_prune_with(
        &mut self, prev_nodes_gen: u64, cur_nodes_gen: u64, prefix_identity: usize, tail_remap: &[Option<usize>],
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
                push_run(&mut self.scratch, ns as u32, s.old_start, s.len, (s.box_clean, s.local_xy_clean));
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
                            push_run(&mut self.scratch, run_new as u32, s.old_start + run_k as u32, run_len as u32, (s.box_clean, s.local_xy_clean));
                        }
                        run_k = k;
                        run_new = new_i;
                        run_len = 1;
                    }
                } else if run_len > 0 {
                    push_run(&mut self.scratch, run_new as u32, s.old_start + run_k as u32, run_len as u32, (s.box_clean, s.local_xy_clean));
                    run_len = 0;
                }
            }
            if run_len > 0 {
                push_run(&mut self.scratch, run_new as u32, s.old_start + run_k as u32, run_len as u32, (s.box_clean, s.local_xy_clean));
            }
        }
        std::mem::swap(&mut self.spans, &mut self.scratch);
        self.scratch.clear();
        self.to_nodes_gen = cur_nodes_gen;
    }
}
