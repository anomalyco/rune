//! Live-binding handoff and retiring/concealing removed nodes during `RuntimeCore::apply`.
use super::*;

/// Changing transform origin mid-flight invalidates any running offset/scale spring computed
/// for the previous pivot: land those tracks at their targets before new animations start.
pub(super) fn cancel_origin_springs(scene: &mut rune_motion::Scene, id: NodeId) {
    if scene.store().is_animating(id, prop::OFFSET)
        && let Some(target) = scene.store().target(id, prop::OFFSET)
    {
        scene.snap(id, prop::OFFSET, target);
    }
    if scene.store().is_animating(id, prop::SCALE)
        && let Some(target) = scene.store().target(id, prop::SCALE)
    {
        scene.snap(id, prop::SCALE, target);
    }
    if scene.store().is_animating(id, P_SCALE)
        && let Some(target) = scene.store().target(id, P_SCALE)
    {
        scene.snap(id, P_SCALE, target);
    }
}

#[inline]
pub(super) fn sync_transition_motion(scene: &mut rune_motion::Scene, id: NodeId, node: &Node) {
    match node.transition_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_motion(id, enter, exit),
        None => scene.clear_transition_motion(id),
    }
    match node.transition_opacity_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_opacity_motion(id, enter, exit),
        None => scene.clear_transition_opacity_motion(id),
    }
}

#[derive(Clone, Copy)]
struct FlexCollapse {
    horizontal: bool,
    reverse: bool,
    virtual_before: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SurvivingSibling {
    old_idx: usize,
    new_idx: usize,
    old_start: f32,
    old_end: f32,
    new_start: f32,
    new_end: f32,
    mid: f32,
}

const SIBLING_INDEX_THRESHOLD: usize = 16;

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

enum SiblingIndex {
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
    fn new(mut siblings: Vec<SurvivingSibling>) -> Self {
        if siblings.len() <= SIBLING_INDEX_THRESHOLD
            || !siblings.iter().all(|s| s.old_start.is_finite() && s.old_end.is_finite() && s.mid.is_finite())
        {
            return Self::Linear(siblings);
        }
        // Stable sort preserves original `push_sib` order among equal `mid` values (including
        // `-0.0 == +0.0` via `partial_cmp`), keeping exact tie-breaking semantics.
        siblings.sort_by(|a, b| a.mid.partial_cmp(&b.mid).unwrap_or(std::cmp::Ordering::Equal));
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

    fn neighbors(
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

    fn scan(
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
    local: MRect,
    scene: MRect,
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
    flying: &[(NodeId, MRect)],
    reduced_motion: bool,
    nodes: &[Node],
    old_nodes: &[Node],
    old_ids: &[NodeId],
    old_present_len: usize,
    present_len: usize,
    tx: &Tx,
    instant: bool,
    drew_nothing: &[bool],
    exit_parents: &HashSet<NodeId>,
) -> HashMap<usize, CollapsePlan> {
    let mut plans = HashMap::default();
    if tx.commit.lands() || reduced_motion {
        return plans;
    }
    let live_end = old_present_len.min(old_nodes.len());
    let mut tail_by_parent: Option<HashMap<usize, Vec<usize>>> = None;
    let mut siblings_by_parent: HashMap<usize, SiblingIndex> = HashMap::default();
    for (oi, old) in old_nodes.iter().enumerate() {
        if old.is_moved_stub() || !old.in_flow() || node_index.contains_key(&old.id) || !scene.contains(old.id) {
            continue;
        }
        if !flying.is_empty() && flying.iter().any(|f| f.0 == old.id) {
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
                .or_else(|| old.transition.as_deref().copied())
                .unwrap_or_else(Transition::opacity);
            !tr.pop_layout
        };
        if !holds {
            continue;
        }

        let siblings = siblings_by_parent.entry(old_parent_idx).or_insert_with(|| {
            let mut out = Vec::new();
            let mut push_sib = |k: usize, s: &Node| {
                if s.parent() != Some(old_parent_idx) || !s.in_flow() {
                    return;
                }
                let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) else { return };
                if !nodes[new_idx].in_flow() || nodes[new_idx].parent() != Some(parent_idx) {
                    return;
                }
                let (old_start, old_end) = axis_edges(s.local, flex.horizontal);
                let (new_start, new_end) = axis_edges(nodes[new_idx].local, flex.horizontal);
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
                let tail = tail_by_parent.get_or_insert_with(|| {
                    let mut grouped: HashMap<usize, Vec<usize>> = HashMap::default();
                    for (offset, s) in old_nodes[live_end..].iter().enumerate() {
                        if let Some(p) = s.parent()
                            && s.in_flow()
                            && node_index.get(&s.id).is_some_and(|&idx| idx < present_len)
                        {
                            grouped.entry(p).or_default().push(live_end + offset);
                        }
                    }
                    grouped
                });
                if let Some(indices) = tail.get(&old_parent_idx) {
                    for &k in indices {
                        push_sib(k, &old_nodes[k]);
                    }
                }
            }
            SiblingIndex::new(out)
        });

        let (o_start, o_end) = axis_edges(old.local, flex.horizontal);
        let o_mid = 0.5 * (o_start + o_end);
        let (lo, hi) = siblings.neighbors(oi, o_start, o_mid, is_exiting, flex.reverse);

        let seam = match (lo, hi) {
            (Some(l), Some(h)) => 0.5 * (l.new_end + h.new_start),
            (None, Some(h)) => h.new_start,
            (Some(l), None) => l.new_end,
            (None, None) => if flex.reverse { o_end } else { o_start },
        };
        let local = if flex.horizontal {
            MRect::new(seam, old.local.y, 0.0, old.local.h)
        } else {
            MRect::new(old.local.x, seam, old.local.w, 0.0)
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
            if let Some(&anim) = sib.and_then(|s| s.frame_motion.as_deref()) {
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
    plans
}

// Kept inlined into `RuntimeCore::apply` so the common path with no live bindings stays a
// tight scan without an extra call frame.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn carry_live_bindings(
    node_index: &NodeIndex,
    scene: &mut Scene,
    nodes: &mut [Node],
    old_nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
    tx: &Tx,
) {
    // A node reused from the last commit keeps its bindings' latches, which a commit that
    // lands drops as a rebuilt node's are (below).
    if tx.commit.lands() {
        for n in nodes.iter_mut().filter(|n| n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| !r.live.is_empty())) {
            if let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                rare.live.iter_mut().for_each(|b| b.seen = None);
            }
        }
    }
    memo_reuse::for_each_outside_old_spans(old_nodes.len(), nodes.len(), reused, true, spans_scratch, |oi| {
        let old = &old_nodes[oi];
        if old.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.live.is_empty()) { return; }
        let Some(&i) = node_index.get(&old.id) else { return };
        let mut kept = paint_tracks::LiveColors::default();
        let mut kept_range = false;
        if let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
            for bound in &mut rare.live {
                if let Some(previous) = old.live.iter().find(|b| b.property == bound.property && Arc::ptr_eq(&b.source, &bound.source)) {
                    // Tweens on layout size clear `seen` so even unseeded contexts (e.g. fitted roots)
                    // re-apply the current or finished tween value on the upcoming latch pass.
                    bound.seen = if tx.commit.lands() || (bound.property.is_layout_size() && bound.is_tween()) { None } else { previous.seen };
                    kept.add(bound.property);
                    kept_range |= bound.property == crate::live::Property::RangeValue;
                }
            }
        }
        // A kept colour binding keeps the colour it last latched until it publishes again.
        kept.carry(old, &mut nodes[i]);
        // So does a kept live range value, over the number the view built with.
        if kept_range
            && let Some(v) = old.a11y.more.as_deref().and_then(|m| m.range).map(|r| r.value)
            && let Some(r) = nodes[i].cold.get_mut_if_some().and_then(|c| c.a11y.more.as_deref_mut()).and_then(|m| m.range.as_mut())
        {
            r.value = v;
        }
        // Removing a binding restores the normal property immediately, cancelling any in-flight
        // spring even if it was already moving toward that value.
        for previous in &old.live {
            if !nodes[i].live.iter().any(|b| b.property == previous.property) {
                match previous.property {
                    crate::live::Property::Offset => scene.snap(old.id, prop::OFFSET, rune_motion::Vec2::new(nodes[i].vis.offset[0], nodes[i].vis.offset[1])),
                    crate::live::Property::Scale => scene.snap(old.id, prop::SCALE, 1.0),
                    crate::live::Property::Opacity => scene.snap(old.id, prop::OPACITY, nodes[i].vis.opacity),
                    crate::live::Property::Rotation => scene.snap(old.id, prop::ROTATION, nodes[i].vis.rotate),
                    crate::live::Property::RotateY => scene.snap(old.id, P_ROTATE_Y, nodes[i].vis.rotate_y),
                    crate::live::Property::Blur => scene.snap(old.id, prop::BLUR, nodes[i].vis.blur),
                    crate::live::Property::Trim => { scene.store_mut().remove(old.id, P_TRIM); }
                    crate::live::Property::MotionBlur => { scene.store_mut().remove(old.id, P_MOTION_BLUR); }
                    crate::live::Property::MotionBlurAffine => { scene.store_mut().remove(old.id, P_MOTION_BLUR_AFFINE); }
                    crate::live::Property::IconProgress => { scene.store_mut().remove(old.id, P_ICON_PROGRESS); }
                    crate::live::Property::WidthFrac => { scene.store_mut().remove(old.id, P_W_FRAC); }
                    crate::live::Property::HeightFrac => { scene.store_mut().remove(old.id, P_H_FRAC); }
                    crate::live::Property::Width => { scene.store_mut().remove(old.id, P_LIVE_W); }
                    crate::live::Property::Height => { scene.store_mut().remove(old.id, P_LIVE_H); }
                    _ => {}
                }
            }
        }
    });
}

#[inline]
fn sibling_rank_key(n: &Node, has_sticky: bool) -> (i16, u8) {
    let place = if !has_sticky { 0 }
        else if n.above.is_some() || n.handlers.get().is_some_and(|h| h.modal.is_some()) || n.portal_meta().is_some() { 2 }
        else if n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.sticky.as_deref()).is_some_and(crate::el::Sticky::has_edge) { 1 }
        else { 0 };
    (n.vis.paint_order, place)
}

#[allow(clippy::too_many_arguments)]
fn plan_exit_slots(
    node_index: &NodeIndex, scene: &Scene, nodes: &[Node], old_nodes: &[Node], old_ids: &[NodeId],
    old_present_len: usize, present_len: usize, has_sticky: bool, had_slots: bool,
) -> HashMap<NodeId, NodeId> {
    let mut live_slots = HashMap::default();
    let live_end = old_present_len.min(old_nodes.len());
    let mut parents: Vec<(usize, usize)> = Vec::new();
    for old in &old_nodes[..live_end] {
        if old.is_moved_stub() || node_index.contains_key(&old.id) || (!had_slots && !scene.contains(old.id)) { continue; }
        let Some(old_parent_idx) = old.parent() else { continue };
        let Some(&parent_idx) = old_ids.get(old_parent_idx).and_then(|pid| node_index.get(pid)).filter(|&&p| p < present_len) else { continue };
        if parents.last().is_none_or(|&(p, _)| p != old_parent_idx) { parents.push((old_parent_idx, parent_idx)); }
    }
    if parents.is_empty() { return live_slots; }
    parents.sort_unstable_by_key(|&(p, _)| p);
    parents.dedup_by_key(|p| p.0);
    if parents.len() == 1 {
        let (old_parent_idx, parent_idx) = parents[0];
        let start = old_parent_idx + 1;
        let mut end = start;
        while end < live_end && old_nodes[end].parent().is_some_and(|p| p >= old_parent_idx) { end += 1; }
        let (mut next_default, mut next_ranked): (Option<NodeId>, Vec<((i16, u8), NodeId)>) = (None, Vec::new());
        for s in old_nodes[start..end].iter().rev() {
            if s.parent() != Some(old_parent_idx) { continue; }
            if let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) {
                if nodes[new_idx].parent() != Some(parent_idx) { continue; }
                let rk = sibling_rank_key(&nodes[new_idx], has_sticky);
                if rk == (0, 0) { next_default = Some(s.id); }
                else if let Some(slot) = next_ranked.iter_mut().find(|(r, _)| *r == rk) { slot.1 = s.id; }
                else { next_ranked.push((rk, s.id)); }
            } else if !s.is_moved_stub() {
                let rk = sibling_rank_key(s, has_sticky);
                let before = if rk == (0, 0) { next_default } else { next_ranked.iter().find(|&&(r, _)| r == rk).map(|&(_, id)| id) };
                if let Some(before_id) = before { live_slots.insert(s.id, before_id); }
            }
        }
    } else {
        let parent_map: HashMap<usize, usize> = parents.into_iter().collect();
        let mut next_by_parent: HashMap<(usize, (i16, u8)), NodeId> = HashMap::default();
        for s in old_nodes[..live_end].iter().rev() {
            let Some(old_parent_idx) = s.parent() else { continue };
            let Some(&parent_idx) = parent_map.get(&old_parent_idx) else { continue };
            if let Some(&new_idx) = node_index.get(&s.id).filter(|&&idx| idx < present_len) {
                if nodes[new_idx].parent() != Some(parent_idx) { continue; }
                next_by_parent.insert((old_parent_idx, sibling_rank_key(&nodes[new_idx], has_sticky)), s.id);
            } else if !s.is_moved_stub()
                && let Some(&before_id) = next_by_parent.get(&(old_parent_idx, sibling_rank_key(s, has_sticky)))
            {
                live_slots.insert(s.id, before_id);
            }
        }
    }
    live_slots
}

fn finish_exit_slots(node_index: &NodeIndex, exit_slots: &mut HashMap<NodeId, NodeId>, live_slots: &HashMap<NodeId, NodeId>, nodes: &[Node], present_len: usize) {
    if nodes.len() == present_len { exit_slots.clear(); return; }
    if live_slots.is_empty() && exit_slots.is_empty() { return; }
    let old_slots = std::mem::take(exit_slots);
    let limit = live_slots.len() + old_slots.len();
    for n in &nodes[present_len..] {
        let Some(&first) = live_slots.get(&n.id).or_else(|| old_slots.get(&n.id)) else { continue };
        let (mut target, mut steps) = (first, 0usize);
        while !node_index.contains_key(&target) {
            let Some(&next) = live_slots.get(&target).or_else(|| old_slots.get(&target)) else { break };
            steps += 1;
            if next == n.id || steps > limit { target = n.id; break; }
            target = next;
        }
        if target != n.id && node_index.get(&target).is_some_and(|&ti| nodes[ti].parent() == n.parent()) {
            exit_slots.insert(n.id, target);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn retire_removed_nodes(
    node_index: &mut NodeIndex,
    exit_slots: &mut HashMap<NodeId, NodeId>,
    tables: &types::NodeTables,
    scene: &mut Scene,
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    flying: &[(NodeId, MRect)],
    text: &mut TextSystem,
    scale: f32,
    reduced_motion: bool,
    has_sticky: bool,
    nodes: &mut Vec<Node>,
    old_nodes: &mut Vec<Node>,
    old_present_len: usize,
    present_len: usize,
    tx: &Tx,
    instant: bool,
    drew_nothing: &[bool],
    exit_parents: &HashSet<NodeId>,
    scratch: &mut apply_scratch::ApplyScratch,
    pruned: &mut Vec<Node>,
    mut landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    scratch.old_ids.clear();
    scratch.old_ids.extend(old_nodes.iter().map(|n| n.id));
    let old_ids = &scratch.old_ids;
    let live_slots = plan_exit_slots(
        node_index, scene, nodes, old_nodes, old_ids, old_present_len, present_len, has_sticky, !exit_slots.is_empty(),
    );
    let collapses = plan_hold_layout_collapses(
        node_index, tables, scene, taffy, virtuals, flying, reduced_motion,
        nodes, old_nodes, old_ids, old_present_len, present_len, tx, instant, drew_nothing, exit_parents,
    );
    let declared_cut_old = if landed.is_some() {
        crate::runtime::motion::landed::collect_cut_declared(old_nodes, old_ids, nodes, present_len, node_index)
    } else { HashSet::default() };
    let mut cut_unmounted: HashSet<NodeId> = HashSet::default();
    // Only the nodes that left are moved out; the rest drop where they are.
    for (oi, mut old) in old_nodes.drain(..).enumerate() {
        if old.is_moved_stub() {
            std::mem::forget(old);
            continue;
        }
        if node_index.contains_key(&old.id) {
            continue;
        }
        let old_parent_id = old.parent().and_then(|p| old_ids.get(p).copied());
        if !scene.contains(old.id) {
            if let Some(l) = landed.as_mut() && old_parent_id.is_some_and(|pid| cut_unmounted.contains(&pid)) {
                l.note_gone(old.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
                cut_unmounted.insert(old.id);
            }
            pruned.push(old);
            continue;
        }
        let parent_remained_present =
            old_parent_id.is_none_or(|pid| node_index.get(&pid).is_some_and(|&i| i < present_len));
        let mut collapse = None;
        if parent_remained_present {
            let parent_now_instant = old_parent_id.and_then(|pid| node_index.get(&pid)).is_some_and(|&p| nodes[p].instant_changes());
            let kept_its_exit = old.animated_changes() && !old.instant_changes();
            let instant_cut = parent_now_instant && !kept_its_exit;
            let instant = instant || instant_cut;
            let rides_parent = old_parent_id.is_some_and(|p| exit_parents.contains(&p));
            let is_exiting = matches!(scene.phase(old.id), Some(PresencePhase::Exiting { .. }));
            let unseen_cut = drew_nothing.get(oi).copied().unwrap_or(false);
            if tx.commit.lands() || ((instant || tx.unprompted) && !rides_parent && !is_exiting) || unseen_cut {
                if let Some(l) = landed.as_mut() && ((instant_cut && !rides_parent && !is_exiting) || unseen_cut || declared_cut_old.contains(&old.id)) {
                    l.note_gone(old.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
                    cut_unmounted.insert(old.id);
                }
                scene.unmount(old.id);
            } else {
                if let Some(vis) = old_parent_id.and_then(|pid| node_index.get(&pid)).map(|&p| &nodes[p].vis) {
                    if let Some(t) = vis.child_exit.as_deref().copied() {
                        scene.set_transition(old.id, t);
                    }
                    if !is_exiting
                        && let Some(exit) = vis.child_exit_motion.as_deref().copied()
                    {
                        let enter = old.transition_motion.as_deref().map_or_else(
                            || {
                                let t = vis
                                    .child_exit
                                    .as_deref()
                                    .copied()
                                    .or_else(|| old.transition.as_deref().copied())
                                    .unwrap_or_else(Transition::opacity);
                                Anim::from(t.springs.enter)
                            },
                            |&(enter, _)| enter,
                        );
                        scene.set_transition_motion(old.id, enter, exit);
                    }
                    if !is_exiting
                        && let Some(exit) = vis.child_exit_opacity_motion.as_deref().copied()
                    {
                        let enter = old
                            .transition_opacity_motion
                            .as_deref()
                            .or_else(|| old.transition_motion.as_deref())
                            .map_or_else(
                                || {
                                    let t = vis
                                        .child_exit
                                        .as_deref()
                                        .copied()
                                        .or_else(|| old.transition.as_deref().copied())
                                        .unwrap_or_else(Transition::opacity);
                                    Anim::from(t.springs.enter)
                                },
                                |&(enter, _)| enter,
                            );
                        scene.set_transition_opacity_motion(old.id, enter, exit);
                    }
                }
                scene.remove_delayed(old.id, old.vis.exit_delay);
                if let Some(plan) = collapses.get(&oi).copied() && scene.contains(old.id) {
                    if plan.retarget {
                        scene.set_frame(old.id, plan.scene, plan.anim);
                    }
                    collapse = Some(plan.local);
                }
            }
        } else if !tx.commit.lands() && !old.vis.flight_in_place && flying.iter().any(|f| f.0 == old.id) {
            // A lifted flight paints outside its ancestors, so it can't fade with an exiting one.
            scene.remove(old.id);
        }
        old.set_parent(old_parent_id.and_then(|pid| node_index.get(&pid).copied()));
        if let Some(rare) = old.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
            rare.live.clear();
            rare.native_view = None;
        }
        let old_ins = tables.node_inset(&old);
        // Exit visuals outlive their model. Never call an accessor captured by
        // a deleted row while normalizing a later focus change.
        if old.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
            if let Some(ex) = old.cold.extra_mut() {
                let cold = &mut *ex.cold;
                if let Some(input) = cold.rare.get_mut_if_some().and_then(|r| r.input.as_deref_mut()) {
                    let was_revealed = input.edit.masking() == crate::edit::Masking::Shown;
                    input.access = None;
                    input.key = None;
                    input.change = None;
                    input.selection_change = None;
                    input.on_pill_press = None;
                    input.on_pill_secondary = None;
                    input.on_input_press = None;
                    input.field_menu = None;
                    input.edit.focused = false;
                    input.edit.cancel_composition();
                    input.edit.conceal();
                    if was_revealed && let Some(tn) = ex.text.as_mut() {
                        let spec = &mut tn.spec;
                        spec.replace_content(input.edit.display().0.into());
                        if input.edit.is_hidden_multiline() { spec.wrap = false; }
                        let w = (old.local.w - old_ins[0] - old_ins[2]).max(0.0);
                        let wrap = spec.wrap.then_some(w * scale);
                        tn.layout = Some(TextLayout::Single(text.layout_for_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec))));
                        cold.elided = None;
                        tn.epoch = text.text_epoch();
                    }
                }
            }
        } else if let Some(tn) = old.cold.text_mut()
            && tn.spec.redacted
            && tn.spec.cold.secure_revealed
        {
            let spec = &mut tn.spec;
            spec.conceal();
            let w = (old.local.w - old_ins[0] - old_ins[2]).max(0.0);
            let wrap = spec.wrap.then_some(w * scale);
            let mut layout = text.layout_for_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec));
            let mut elided = None;
            if spec.truncate && layout.full_width() > w * scale + 0.5
                && let Some((cut, e)) = truncated(text, spec, spec.content_str(), scale, w * scale)
            {
                (layout, elided) = (cut, Some(e));
            }
            tn.layout = Some(TextLayout::Single(layout));
            tn.epoch = text.text_epoch();
            old.set_elided(elided);
        }
        // A resize that laid the tree out again took the text layouts before the view ran.
        if old.text_layout().is_none() { relayout::lay_out_text_in_place(text, &mut old, tables, scale); }
        if let Some(collapsed_local) = collapse {
            old.local = collapsed_local;
            old.set_collapsing(true);
        }
        node_index.insert(old.id, nodes.len());
        nodes.push(old);
    }
    finish_exit_slots(node_index, exit_slots, &live_slots, nodes, present_len);
}

#[cfg(test)]
#[path = "exits_tests.rs"]
mod tests;
