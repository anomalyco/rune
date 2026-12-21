//! Outside-span visitors over `old_nodes`, thread-local sparse-index scratch, and sorted-span
//! cursor helpers for [`super`].

#![forbid(unsafe_code)]

use super::*;

fn any_outside_sorted_spans(
    old_len: usize,
    spans: impl IntoIterator<Item = (usize, usize)>,
    mut f: impl FnMut(usize) -> bool,
) -> bool {
    let mut cur = 0usize;
    for (start, end) in spans {
        if (cur..start).any(&mut f) {
            return true;
        }
        cur = cur.max(end);
    }
    (cur..old_len).any(f)
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s, stopping early if `f`
/// returns `true`. When `only_moved` is true, skips only spans where every old slot is a
/// `Node::moved_stub`; otherwise skips every `same_path` span. Fast-paths ordered spans with
/// zero allocation; falls back to sorting into `spans_scratch` only when spans arrive out of
/// `old_start` order.
#[doc(hidden)] pub fn any_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    f: impl FnMut(usize) -> bool,
) -> bool {
    if old_len == 0 {
        return false;
    }
    let active = |s: &ReusedSpan| -> bool {
        let ok = if only_moved { s.moved } else { s.same_path };
        ok && s.len > 0
            && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
            && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
    };
    let mut prev_end = 0usize;
    let mut ordered = true;
    let mut any_span = false;
    for s in reused {
        if !active(s) {
            continue;
        }
        any_span = true;
        if s.old_start < prev_end {
            ordered = false;
            break;
        }
        prev_end = s.old_start + s.len;
    }
    if !any_span {
        return any_outside_sorted_spans(old_len, std::iter::empty(), f);
    }
    let active_ranges = reused
        .iter()
        .filter(|s| active(s))
        .map(|s| (s.old_start, s.old_start + s.len));
    if ordered {
        return any_outside_sorted_spans(old_len, active_ranges, f);
    }
    spans_scratch.clear();
    spans_scratch.extend(active_ranges);
    rune_core::sort::small_sort_unstable_by(spans_scratch, |a, b| a.0 < b.0);
    any_outside_sorted_spans(old_len, spans_scratch.iter().copied(), f)
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s.
#[inline]
#[doc(hidden)] pub fn for_each_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    mut f: impl FnMut(usize),
) {
    any_outside_old_spans(old_len, new_len, reused, only_moved, spans_scratch, |oi| {
        f(oi);
        false
    });
}

#[derive(Clone, Copy)]
pub(super) struct SparseFlags {
    pub(super) dirty: bool,
    pub(super) entering: bool,
    pub(super) flying: bool,
    pub(super) any_animating: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct SparseSets<'a> {
    pub(super) dirty: Option<&'a [usize]>,
    pub(super) entering: Option<&'a [usize]>,
    pub(super) flying: Option<&'a [usize]>,
}

#[derive(Default)]
pub(super) struct CleanDirtyScratch {
    dirty: Vec<usize>,
    entering: Vec<usize>,
    flying: Vec<usize>,
}

impl CleanDirtyScratch {
    pub(super) fn populate(&mut self, input: &CleanInput<'_>, flags: SparseFlags) {
        self.dirty.clear();
        self.entering.clear();
        self.flying.clear();
        let node_index = &input.tree.node_index;
        let nodes = input.nodes;
        if flags.dirty {
            if flags.any_animating {
                for (id, _) in input.scene.store().active() {
                    push_node_index(node_index, nodes, &mut self.dirty, id);
                }
            }
            for &id in input.live_rows.keys() {
                push_node_index(node_index, nodes, &mut self.dirty, id);
            }
            for &id in input.motion.retreating_shadows.keys() {
                push_node_index(node_index, nodes, &mut self.dirty, id);
            }
            for &id in &input.tree.aspect_snap {
                push_node_index(node_index, nodes, &mut self.dirty, id);
            }
            finalize_sorted_indices(&mut self.dirty);
        }
        if flags.entering {
            for &id in input.entering_ids {
                push_node_index(node_index, nodes, &mut self.entering, id);
            }
            finalize_sorted_indices(&mut self.entering);
        }
        if flags.flying {
            for &(id, _) in &input.motion.flying {
                push_node_index(node_index, nodes, &mut self.flying, id);
            }
            finalize_sorted_indices(&mut self.flying);
        }
    }

    pub(super) fn sets(&self, flags: SparseFlags) -> SparseSets<'_> {
        SparseSets {
            dirty: flags.dirty.then_some(self.dirty.as_slice()),
            entering: flags.entering.then_some(self.entering.as_slice()),
            flying: flags.flying.then_some(self.flying.as_slice()),
        }
    }

    pub(super) fn reset(&mut self) {
        self.dirty.clear();
        self.entering.clear();
        self.flying.clear();
        if self.dirty.capacity() > 256 {
            self.dirty.shrink_to(256);
        }
        if self.entering.capacity() > 256 {
            self.entering.shrink_to(256);
        }
        if self.flying.capacity() > 256 {
            self.flying.shrink_to(256);
        }
    }
}

rune_core::tls::thread_local! {
    pub(super) static CLEAN_DIRTY_SCRATCH: std::cell::RefCell<CleanDirtyScratch> =
        std::cell::RefCell::new(CleanDirtyScratch::default());
}

#[inline(always)]
pub(super) fn cursor_hits(sorted: &[usize], cur: &mut usize, ni: usize) -> bool {
    while *cur < sorted.len() && sorted[*cur] < ni {
        *cur += 1;
    }
    *cur < sorted.len() && sorted[*cur] == ni
}

#[inline(always)]
pub(super) fn sparse_slice_for_span(
    sparse: Option<&[usize]>,
    start: usize,
    end: usize,
) -> (usize, &[usize]) {
    if let Some(s) = sparse {
        let lo = s.partition_point(|&i| i < start);
        if lo < s.len() && s[lo] < end {
            return (lo, s);
        }
    }
    (0, &[])
}

fn finalize_sorted_indices(v: &mut Vec<usize>) {
    if v.len() > 1 {
        rune_core::sort::small_sort_unstable_by(v, |a, b| a < b);
        v.dedup();
    }
}

fn push_node_index(
    node_index: &crate::runtime::node_index::NodeIndex,
    nodes: &[Node],
    out: &mut Vec<usize>,
    id: NodeId,
) {
    if let Some(&idx) = node_index.get(&id)
        && idx < nodes.len()
        && nodes[idx].id == id
    {
        out.push(idx);
    }
}

pub(super) fn push_clean_span(
    out: &mut Vec<CleanApplySpan>,
    new_start: usize,
    old_start: usize,
    len: usize,
) {
    if let Some(last) = out.last_mut()
        && last.new_start + last.len == new_start
        && last.old_start + last.len == old_start
    {
        last.len += len;
    } else {
        out.push(CleanApplySpan {
            new_start,
            old_start,
            len,
        });
    }
}
