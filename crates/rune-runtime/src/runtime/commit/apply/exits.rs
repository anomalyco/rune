//! Planning hold-layout collapses and retiring nodes during `RuntimeCore::apply`.

use std::cell::RefCell;

use super::*;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_map, clear_shrink_set, map_cap_bytes,
    rest_slot, set_cap_bytes, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

#[doc(hidden)] pub mod handoff;
#[doc(hidden)] pub mod retire;

#[doc(hidden)] pub use handoff::{cancel_origin_springs, carry_live_bindings, sync_transition_motion};
#[doc(hidden)] pub use retire::retire_removed_nodes;

#[derive(Clone, Copy)]
struct FlexCollapse {
    horizontal: bool,
    #[doc(hidden)] pub reverse: bool,
    virtual_before: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct SurvivingSibling {
    #[doc(hidden)] pub old_idx: usize,
    #[doc(hidden)] pub new_idx: usize,
    #[doc(hidden)] pub old_start: f32,
    #[doc(hidden)] pub old_end: f32,
    #[doc(hidden)] pub new_start: f32,
    #[doc(hidden)] pub new_end: f32,
    #[doc(hidden)] pub mid: f32,
}

#[doc(hidden)] pub const SIBLING_INDEX_THRESHOLD: usize = 16;

#[inline]
fn consider_lo(lo: &mut Option<SurvivingSibling>, sib: SurvivingSibling, oi: usize) {
    if lo.is_none_or(|b| {
        sib.old_end > b.old_end
            || (sib.old_end == b.old_end
                && (sib.old_start > b.old_start
                    || (sib.old_start == b.old_start && sib.old_idx.abs_diff(oi) < b.old_idx.abs_diff(oi))))
    }) {
        *lo = Some(sib);
    }
}

#[inline]
fn consider_hi(hi: &mut Option<SurvivingSibling>, sib: SurvivingSibling, oi: usize) {
    if hi.is_none_or(|b| {
        sib.old_start < b.old_start
            || (sib.old_start == b.old_start
                && (sib.old_end < b.old_end
                    || (sib.old_end == b.old_end && sib.old_idx.abs_diff(oi) < b.old_idx.abs_diff(oi))))
    }) {
        *hi = Some(sib);
    }
}

#[doc(hidden)] pub enum SiblingIndex {
    Linear(Vec<SurvivingSibling>),
    Indexed {
        sorted: Vec<SurvivingSibling>,
        /// Per prefix `0..=k`: `(earliest_idx, tied)` maximizing `(old_end, old_start)`.
        pref_lo: Vec<(usize, bool)>,
        /// Per suffix `k..n`: `(earliest_idx, tied)` minimizing `(old_start, old_end)`.
        suff_hi: Vec<(usize, bool)>,
    },
}

impl SiblingIndex {
    #[doc(hidden)] pub fn new(mut siblings: Vec<SurvivingSibling>) -> Self {
        if siblings.len() <= SIBLING_INDEX_THRESHOLD
            || !siblings.iter().all(|s| s.old_start.is_finite() && s.old_end.is_finite() && s.mid.is_finite())
        {
            return Self::Linear(siblings);
        }
        // Stable sort preserves original `push_sib` order among equal `mid` values; normalize
        // `-0.0` to `+0.0` so signed zeros share the same key (matching `partial_cmp`).
        rune_core::sort::sort_by_u64_key_stable(&mut siblings, |s| {
            u64::from(rune_core::sort::f32_sort_key(s.mid + 0.0))
        });
        let n = siblings.len();
        let mut pref_lo = Vec::with_capacity(n);
        pref_lo.push((0, false));
        for k in 1..n {
            let (prev_i, prev_tied) = pref_lo[k - 1];
            let (cur, best) = (siblings[k], siblings[prev_i]);
            let next = if cur.old_end > best.old_end
                || (cur.old_end == best.old_end && cur.old_start > best.old_start)
            {
                (k, false)
            } else if cur.old_end == best.old_end && cur.old_start == best.old_start {
                (prev_i, true)
            } else {
                (prev_i, prev_tied)
            };
            pref_lo.push(next);
        }
        let mut suff_hi = vec![(n - 1, false); n];
        for k in (0..n - 1).rev() {
            let (next_i, next_tied) = suff_hi[k + 1];
            let (cur, best) = (siblings[k], siblings[next_i]);
            suff_hi[k] = if cur.old_start < best.old_start
                || (cur.old_start == best.old_start && cur.old_end < best.old_end)
            {
                (k, false)
            } else if cur.old_start == best.old_start && cur.old_end == best.old_end {
                // Keep the smaller index so equal-`mid` tie walks start in original order.
                (k, true)
            } else {
                (next_i, next_tied)
            };
        }
        Self::Indexed { sorted: siblings, pref_lo, suff_hi }
    }

    #[doc(hidden)] pub fn neighbors(
        &self,
        oi: usize,
        o_start: f32,
        o_mid: f32,
        is_exiting: bool,
        reverse: bool,
    ) -> (Option<SurvivingSibling>, Option<SurvivingSibling>) {
        match self {
            Self::Linear(siblings) => Self::scan(siblings, oi, o_start, o_mid, is_exiting, reverse),
            Self::Indexed { sorted, .. } if !o_mid.is_finite() => {
                Self::scan(sorted, oi, o_start, o_mid, is_exiting, reverse)
            }
            Self::Indexed { sorted, pref_lo, suff_hi } => {
                let n = sorted.len();
                let tie_start = sorted.partition_point(|s| (s.mid - o_mid).abs() > 1e-4 && s.mid < o_mid);
                let tie_end = sorted.partition_point(|s| !((s.mid - o_mid).abs() > 1e-4 && s.mid > o_mid));
                let (mut lo, mut hi) = (None, None);
                if tie_start > 0 {
                    let (first, tied) = pref_lo[tie_start - 1];
                    if !tied {
                        lo = Some(sorted[first]);
                    } else {
                        let target_mid = sorted[first].mid;
                        for &sib in &sorted[first..tie_start] {
                            if sib.mid != target_mid { break; }
                            consider_lo(&mut lo, sib, oi);
                        }
                    }
                }
                if tie_end < n {
                    let (first, tied) = suff_hi[tie_end];
                    if !tied {
                        hi = Some(sorted[first]);
                    } else {
                        let target_mid = sorted[first].mid;
                        for &sib in &sorted[first..n] {
                            if sib.mid != target_mid { break; }
                            consider_hi(&mut hi, sib, oi);
                        }
                    }
                }
                for &sib in &sorted[tie_start..tie_end] {
                    let is_lo = if !is_exiting {
                        if reverse { sib.old_idx > oi } else { sib.old_idx < oi }
                    } else {
                        sib.old_end <= o_start
                    };
                    if is_lo {
                        consider_lo(&mut lo, sib, oi);
                    } else {
                        consider_hi(&mut hi, sib, oi);
                    }
                }
                (lo, hi)
            }
        }
    }

    #[doc(hidden)] pub fn scan(
        siblings: &[SurvivingSibling],
        oi: usize,
        o_start: f32,
        o_mid: f32,
        is_exiting: bool,
        reverse: bool,
    ) -> (Option<SurvivingSibling>, Option<SurvivingSibling>) {
        let (mut lo, mut hi) = (None, None);
        for &sib in siblings {
            let is_lo = if (sib.mid - o_mid).abs() > 1e-4 {
                sib.mid < o_mid
            } else if !is_exiting {
                if reverse { sib.old_idx > oi } else { sib.old_idx < oi }
            } else {
                sib.old_end <= o_start
            };
            if is_lo {
                consider_lo(&mut lo, sib, oi);
            } else {
                consider_hi(&mut hi, sib, oi);
            }
        }
        (lo, hi)
    }
}

#[derive(Clone, Copy)]
struct CollapsePlan {
    #[doc(hidden)] pub local: MRect,
    #[doc(hidden)] pub scene: MRect,
    anim: LayoutAnim,
    retarget: bool,
}

#[inline]
fn axis_edges(r: MRect, horizontal: bool) -> (f32, f32) {
    if horizontal { (r.x, r.x + r.w) } else { (r.y, r.y + r.h) }
}

fn collapse_container(
    parent_idx: usize,
    nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
) -> Option<FlexCollapse> {
    let parent = &nodes[parent_idx];
    if parent.growth.is_some() || parent.virtual_list() || parent.text().is_some() {
        return None;
    }
    let style = taffy.style(parent.taffy);
    if style.display() != Display::Flex || style.flex_wrap() != FlexWrap::NoWrap {
        return None;
    }
    let dir = style.flex_direction();
    let horizontal = matches!(dir, FlexDirection::Row | FlexDirection::RowReverse);
    let reverse = match dir {
        FlexDirection::Row => parent.flow() == crate::el::Flow::Rtl,
        FlexDirection::RowReverse => parent.flow() == crate::el::Flow::Ltr,
        FlexDirection::Column => false,
        FlexDirection::ColumnReverse => true,
    };
    let virtual_before = if virtuals.is_empty() {
        0.0
    } else {
        virtuals.get(parent.path.as_str()).map_or(0.0, |v| {
            if v.uses_growth_rows() { v.scene_before() } else { f64::from(v.taffy_before()) }
        })
    };
    Some(FlexCollapse { horizontal, reverse, virtual_before })
}

#[allow(clippy::too_many_arguments)]
fn plan_hold_layout_collapses(
    node_index: &NodeIndex,
    tables: &types::NodeTables,
    scene: &Scene,
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    flying: &super::flying::FlyingIndex,
    reduced_motion: bool,
    nodes: &[Node],
    old_nodes: &[Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    old_ids: &[NodeId],
    old_present_len: usize,
    present_len: usize,
    tx: &Tx,
    instant: bool,
    drew_nothing: &[bool],
    exit_parents: &HashSet<NodeId>,
    exits: &mut ExitsScratch,
) {
    let ExitsScratch { plans, siblings_by_parent, tail_by_parent, sibling_bufs, .. } = exits;
    plans.clear();
    siblings_by_parent.clear();
    tail_by_parent.clear();
    if tx.commit.lands() || reduced_motion {
        return;
    }
    let live_end = old_present_len.min(old_nodes.len());
    let mut tail_built = false;
    for (oi, old) in old_nodes.iter().enumerate() {
        if old.is_moved_stub() || !old.in_flow() || node_index.contains_key(&old.id) || !scene.contains(old.id) {
            continue;
        }
        if flying.contains(old.id) {
            continue;
        }
        let Some(old_parent_idx) = old.parent() else { continue };
        let Some(&old_parent_id) = old_ids.get(old_parent_idx) else { continue };
        let Some(&parent_idx) = node_index.get(&old_parent_id).filter(|&&p| p < present_len) else { continue };
        let Some(flex) = collapse_container(parent_idx, nodes, taffy, virtuals) else { continue };
        let parent_now_instant = nodes[parent_idx].instant_changes();
        let kept_its_exit = old.animated_changes() && !old.instant_changes();
        let node_instant = instant || (parent_now_instant && !kept_its_exit);
        let rides_parent = exit_parents.contains(&old_parent_id);
        let is_exiting = matches!(scene.phase(old.id), Some(PresencePhase::Exiting { .. }));
        if ((node_instant || tx.unprompted) && !rides_parent && !is_exiting)
            || drew_nothing.get(oi).copied().unwrap_or(false)
        {
            continue;
        }
        let holds = if is_exiting {
            old.collapsing()
        } else if node_instant || tx.unprompted || old.vis.exit_delay > 0.0 {
            false
        } else {
            let tr = nodes[parent_idx]
                .vis
                .child_exit
                .as_deref()
                .copied()
                .or_else(|| old.transition())
                .unwrap_or_else(Transition::opacity);
            !tr.pop_layout
        };
        if !holds {
            continue;
        }

        let siblings = siblings_by_parent.entry(old_parent_idx).or_insert_with(|| {
            let mut out = sibling_bufs.pop().unwrap_or_default();
            out.clear();
            let mut push_sib = |k: usize, s: &Node| {
                if s.parent() != Some(old_parent_idx) || !s.in_flow() {
                    return;
                }
                let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) else { return };
                if !nodes[new_idx].in_flow() || nodes[new_idx].parent() != Some(parent_idx) {
                    return;
                }
                let (old_start, old_end) = axis_edges(old_geom.local(old_nodes, k), flex.horizontal);
                let (new_start, new_end) = axis_edges(new_geom.local(nodes, new_idx), flex.horizontal);
                out.push(SurvivingSibling {
                    old_idx: k,
                    new_idx,
                    old_start,
                    old_end,
                    new_start,
                    new_end,
                    mid: 0.5 * (old_start + old_end),
                });
            };
            if old_parent_idx < live_end {
                for (offset, s) in old_nodes[old_parent_idx + 1..live_end].iter().enumerate() {
                    if s.parent().is_none_or(|p| p < old_parent_idx) {
                        break;
                    }
                    push_sib(old_parent_idx + 1 + offset, s);
                }
            }
            // Retained exiting nodes are appended past `old_present_len` and are not contiguous
            // under their parent; group that tail once by `old_parent_idx` only when non-empty.
            if live_end < old_nodes.len() {
                if !tail_built {
                    tail_built = true;
                    for (offset, s) in old_nodes[live_end..].iter().enumerate() {
                        if let Some(p) = s.parent()
                            && s.in_flow()
                            && node_index.get(&s.id).is_some_and(|&idx| idx < present_len)
                        {
                            tail_by_parent.entry(p).or_default().push(live_end + offset);
                        }
                    }
                }
                if let Some(indices) = tail_by_parent.get(&old_parent_idx) {
                    for &k in indices {
                        push_sib(k, &old_nodes[k]);
                    }
                }
            }
            SiblingIndex::new(out)
        });

        let old_local = old_geom.local(old_nodes, oi);
        let (o_start, o_end) = axis_edges(old_local, flex.horizontal);
        let o_mid = 0.5 * (o_start + o_end);
        let (lo, hi) = siblings.neighbors(oi, o_start, o_mid, is_exiting, flex.reverse);

        let seam = match (lo, hi) {
            (Some(l), Some(h)) => 0.5 * (l.new_end + h.new_start),
            (None, Some(h)) => h.new_start,
            (Some(l), None) => l.new_end,
            (None, None) => if flex.reverse { o_end } else { o_start },
        };
        let local = if flex.horizontal {
            MRect::new(seam, old_local.y, 0.0, old_local.h)
        } else {
            MRect::new(old_local.x, seam, old_local.w, 0.0)
        };
        let mut scene_rect = local;
        if flex.virtual_before != 0.0 {
            scene_rect.y = (f64::from(scene_rect.y) - flex.virtual_before) as f32;
        }
        let prev_target = scene.store().target(old.id, prop::FRAME).or_else(|| scene.get(old.id, prop::FRAME));
        let retarget = !is_exiting || prev_target != Some(scene_rect);
        let anim = if is_exiting && (node_instant || tx.relayout || tx.window_step) {
            LayoutAnim::INSTANT
        } else {
            let sib = hi.or(lo).map(|s| &nodes[s.new_idx]);
            if let Some(anim) = sib.and_then(Node::frame_motion) {
                LayoutAnim::new(anim)
            } else {
                let anim_l = tx.motion.map_or_else(
                    || tables.node_motion(sib.unwrap_or(old)).into(),
                    MotionSource::anim,
                );
                let mut la = LayoutAnim::new(anim_l);
                if tx.motion.is_none() {
                    if let Some((lead, trail)) = sib.and_then(|s| s.lead).or(old.lead) {
                        la = la.lead(lead, trail);
                    } else if sib.map_or(old.width_leads(), |s| s.width_leads()) {
                        la = la.width_leads();
                    }
                }
                la
            }
        };
        plans.insert(oi, CollapsePlan { local, scene: scene_rect, anim, retarget });
    }
}

#[derive(Default)]
struct ExitsScratch {
    plans: HashMap<usize, CollapsePlan>,
    siblings_by_parent: HashMap<usize, SiblingIndex>,
    tail_by_parent: HashMap<usize, Vec<usize>>,
    sibling_bufs: Vec<Vec<SurvivingSibling>>,
    retiring_boxes: HashMap<NodeId, rune_layout::BoxLayout>,
    cut_unmounted: HashSet<NodeId>,
}

impl ScratchBuf for ExitsScratch {
    fn clear(&mut self) {
        self.plans.clear();
        for (_, idx) in self.siblings_by_parent.drain() {
            if self.sibling_bufs.len() < 8 {
                let mut v = match idx {
                    SiblingIndex::Linear(v) | SiblingIndex::Indexed { sorted: v, .. } => v,
                };
                shrink_clear(&mut v, 128);
                if v.capacity() > 0 {
                    self.sibling_bufs.push(v);
                }
            }
        }
        self.tail_by_parent.clear();
        self.retiring_boxes.clear();
        self.cut_unmounted.clear();
    }
    fn cap(&mut self) {
        clear_shrink_map(&mut self.plans, 128);
        clear_shrink_map(&mut self.siblings_by_parent, 64);
        clear_shrink_map(&mut self.tail_by_parent, 32);
        self.sibling_bufs.truncate(8);
        for v in &mut self.sibling_bufs {
            shrink_clear(v, 128);
        }
        if self.sibling_bufs.capacity() > 8 {
            self.sibling_bufs.shrink_to(8);
        }
        clear_shrink_map(&mut self.retiring_boxes, 256);
        clear_shrink_set(&mut self.cut_unmounted, 128);
    }
    fn trim(&mut self) {
        clear_shrink_map(&mut self.plans, 16);
        clear_shrink_map(&mut self.siblings_by_parent, 16);
        clear_shrink_map(&mut self.tail_by_parent, 16);
        self.sibling_bufs.truncate(4);
        for v in &mut self.sibling_bufs {
            shrink_clear(v, 32);
        }
        if self.sibling_bufs.capacity() > 4 {
            self.sibling_bufs.shrink_to(4);
        }
        clear_shrink_map(&mut self.retiring_boxes, 32);
        clear_shrink_set(&mut self.cut_unmounted, 16);
    }
    fn retained_bytes(&self) -> usize {
        let sib_inner: usize = self.sibling_bufs.iter().map(vec_cap_bytes).sum();
        map_cap_bytes(&self.plans)
            .saturating_add(map_cap_bytes(&self.siblings_by_parent))
            .saturating_add(map_cap_bytes(&self.tail_by_parent))
            .saturating_add(vec_cap_bytes(&self.sibling_bufs))
            .saturating_add(sib_inner)
            .saturating_add(map_cap_bytes(&self.retiring_boxes))
            .saturating_add(set_cap_bytes(&self.cut_unmounted))
    }
}

rune_core::tls::thread_local! {
    static EXITS_SCRATCH: RefCell<ScratchSlot<ExitsScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_exits_scratch() { rest_slot(&EXITS_SCRATCH); }
fn trim_exits_scratch() { trim_slot(&EXITS_SCRATCH); }

#[inline]
fn take_exits_scratch() -> ScratchGuard<ExitsScratch> {
    take_slot(&EXITS_SCRATCH, rest_exits_scratch, trim_exits_scratch)
}
