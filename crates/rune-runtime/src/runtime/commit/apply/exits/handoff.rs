//! Hand off live bindings and transition motion between commits.

use super::*;

/// Changing transform origin mid-flight invalidates any running offset/scale spring computed
/// for the previous pivot: land those tracks at their targets before new animations start.
#[doc(hidden)] pub fn cancel_origin_springs(scene: &mut rune_motion::Scene, id: NodeId) {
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
#[doc(hidden)] pub fn sync_transition_motion(scene: &mut rune_motion::Scene, id: NodeId, node: &Node) {
    match node.transition_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_motion(id, enter, exit),
        None => scene.clear_transition_motion(id),
    }
    match node.transition_opacity_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_opacity_motion(id, enter, exit),
        None => scene.clear_transition_opacity_motion(id),
    }
}

fn carry_declarative_live(
    bound: &mut crate::live::Bound,
    previous: &crate::live::Bound,
    old: &Node,
    old_size: (f32, f32),
    local_h: f32,
    scene: &mut Scene,
    tx: &Tx,
    collapse: &mut Option<bool>,
) {
    let is_height = bound.property == crate::live::Property::Height;
    let prop = if is_height { P_LIVE_H } else { P_LIVE_W };
    let sanitize = crate::runtime::commit::live_size::sanitize_live_size;
    let old_local = sanitize(if is_height { old_size.1 } else { old_size.0 });
    let lands_all = tx.commit.lands()
        || scene.store().reduced_motion()
        || bound.enter.is_none_or(|a| a.is_instant());
    let snap_change = lands_all || tx.commit == Commit::Instant;
    if bound.is_auto_open() {
        let measured = sanitize(local_h).unwrap_or(0.0);
        let was_anim = scene.store().is_animating(old.id, prop);
        bound.replace_target_f32(measured);
        if lands_all
            || (snap_change && !previous.is_auto_open())
            || (previous.is_auto_open() && !was_anim)
        {
            scene.snap(old.id, prop, measured);
            bound.mark_seen_current();
            *collapse = Some(false);
        } else {
            if scene.get(old.id, prop).is_none()
                && let Some(cur) = old_local
            {
                scene.snap(old.id, prop, cur);
            }
            bound.mark_pending_set();
            *collapse = Some(true);
        }
    } else if bound.mode() == crate::live::Bound::MODE_AUTO_CLOSED {
        *collapse = Some(true);
        let changed = previous.mode() != crate::live::Bound::MODE_AUTO_CLOSED;
        if lands_all || (snap_change && changed) {
            bound.seen = None;
        } else {
            let was_anim = scene.store().is_animating(old.id, prop);
            if (scene.get(old.id, prop).is_none() || (previous.is_auto_open() && !was_anim))
                && let Some(cur) = old_local
            {
                scene.snap(old.id, prop, cur);
            }
            if changed {
                bound.mark_pending_set();
            } else {
                bound.mark_seen_current();
            }
        }
    } else {
        let new_bits = bound.raw_value_bits();
        let prev_bits = previous.raw_value_bits();
        if f32::from_bits(new_bits as u32).is_nan() {
            bound.source = previous.source.clone();
            bound.seen = if lands_all { None } else { previous.seen };
        } else if lands_all || (snap_change && new_bits != prev_bits) {
            bound.seen = None;
        } else if new_bits == prev_bits {
            bound.mark_seen_current();
        } else {
            if scene.get(old.id, prop).is_none()
                && let Some(cur) = old_local
            {
                scene.snap(old.id, prop, cur);
            }
            bound.mark_pending_set();
        }
    }
}

// Kept inlined into `RuntimeCore::apply` so the common path with no live bindings stays a
// tight scan without an extra call frame.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn carry_live_bindings(
    node_index: &NodeIndex,
    scene: &mut Scene,
    nodes: &mut [Node],
    old_nodes: &[Node],
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    reused: &[memo_reuse::ReusedSpan],
    spans_scratch: &mut Vec<(usize, usize)>,
    tx: &Tx,
    prev_live: Option<(&[usize], usize)>,
    next_live: Option<&[usize]>,
) {
    // A node reused from the last commit keeps its bindings' latches, which a commit that
    // lands drops as a rebuilt node's are (below).
    if tx.commit.lands() {
        let clear_seen = |n: &mut Node| {
            if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| !r.live.is_empty())
                && let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
            {
                rare.live.iter_mut().for_each(|b| b.seen = None);
            }
        };
        if let Some(live) = next_live {
            for &i in live {
                if let Some(n) = nodes.get_mut(i) {
                    clear_seen(n);
                }
            }
            #[cfg(debug_assertions)]
            debug_assert!(
                nodes.iter().all(|n| n
                    .cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_none_or(|r| r.live.iter().all(|b| b.seen.is_none()))),
                "carry_live_bindings: next_live missed a node with live bindings on landing commit",
            );
        } else {
            for n in nodes.iter_mut() {
                clear_seen(n);
            }
        }
    }
    let old_len = old_nodes.len();
    let new_len = nodes.len();
    let mut handle_old = |oi: usize| {
        let old = &old_nodes[oi];
        let Some(old_rare) = old.cold.get().and_then(|c| c.rare.get()) else { return };
        if old_rare.live.is_empty() && old_rare.retired_size_frac == 0 { return; }
        let Some(&i) = node_index.get(&old.id) else { return };
        let mut kept = paint_tracks::LiveColors::default();
        let mut kept_range = false;
        let local_h = new_geom.h(&nodes[i]);
        let old_size = old_geom.size(old);
        let mut collapse: Option<bool> = None;
        if !old_rare.live.is_empty()
            && let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            for bound in &mut rare.live {
                if let Some(previous) = old_rare.live.iter().find(|b| b.same_identity(bound)) {
                    if bound.is_declarative() {
                        carry_declarative_live(
                            bound, previous, old, old_size, local_h, scene, tx, &mut collapse,
                        );
                    } else {
                        // Tweens on layout size clear `seen` so even unseeded contexts (e.g. fitted roots)
                        // re-apply the current or finished tween value on the upcoming latch pass.
                        bound.seen = if tx.commit.lands() || (bound.property.is_layout_size() && bound.is_tween()) { None } else { previous.seen };
                        kept_range |= bound.property == crate::live::Property::RangeValue;
                    }
                    kept.add(bound.property);
                }
            }
        }
        if let Some(c) = collapse { nodes[i].set_collapsing(c); }
        // A kept colour binding keeps the colour it last latched until it publishes again.
        kept.carry(old, &mut nodes[i]);
        // So does a kept live range value, over the number the view built with.
        if kept_range
            && let Some(v) = old.a11y.more.as_deref().and_then(|m| m.range).map(|r| r.value)
            && nodes[i]
                .cold
                .get()
                .and_then(|c| c.a11y.more.as_ref())
                .is_some_and(|m| m.range.is_some_and(|r| r.value != v))
            && let Some(r) = nodes[i].cold.get_mut_if_some().and_then(|c| c.a11y.more.as_deref_mut()).and_then(|m| m.range.as_mut())
        {
            r.value = v;
        }
        // Removing a binding restores the normal property immediately, cancelling any in-flight
        // spring even if it was already moving toward that value.
        for previous in &old_rare.live {
            if !nodes[i].live.iter().any(|b| b.property == previous.property) {
                match previous.property {
                    crate::live::Property::Offset => scene.snap(old.id, prop::OFFSET, rune_motion::Vec2::new(nodes[i].vis.offset[0], nodes[i].vis.offset[1])),
                    crate::live::Property::Scale => scene.snap(old.id, prop::SCALE, 1.0),
                    crate::live::Property::Opacity => scene.snap(old.id, prop::OPACITY, nodes[i].vis.opacity),
                    crate::live::Property::Rotation => scene.snap(old.id, prop::ROTATION, nodes[i].vis.rotate),
                    crate::live::Property::RotateY => scene.snap(old.id, P_ROTATE_Y, nodes[i].vis.rotate_y),
                    crate::live::Property::RotateX => scene.snap(old.id, P_ROTATE_X, nodes[i].vis.rotate_x),
                    crate::live::Property::Blur => scene.snap(old.id, prop::BLUR, nodes[i].vis.blur),
                    crate::live::Property::Trim => { scene.store_mut().remove(old.id, P_TRIM); }
                    crate::live::Property::MotionBlur => { scene.store_mut().remove(old.id, P_MOTION_BLUR); }
                    crate::live::Property::MotionBlurAffine => { scene.store_mut().remove(old.id, P_MOTION_BLUR_AFFINE); }
                    crate::live::Property::IconProgress => { scene.store_mut().remove(old.id, P_ICON_PROGRESS); }
                    crate::live::Property::ConicAngle => { scene.store_mut().remove(old.id, P_CONIC_ANGLE); }
                    crate::live::Property::DashPhase => { scene.store_mut().remove(old.id, P_DASH_PHASE); }
                    crate::live::Property::WidthFrac => { scene.store_mut().remove(old.id, P_W_FRAC); }
                    crate::live::Property::HeightFrac => { scene.store_mut().remove(old.id, P_H_FRAC); }
                    crate::live::Property::Width => { scene.store_mut().remove(old.id, P_LIVE_W); }
                    crate::live::Property::Height => { scene.store_mut().remove(old.id, P_LIVE_H); }
                    _ => {}
                }
            }
        }
        // Resurrecting an exiting node without its prior size-fraction binding must drop the
        // retained track so it returns to its laid-out size immediately.
        if (old_rare.retired_size_frac & types::NodeRare::RETIRED_W_FRAC) != 0
            && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::WidthFrac)
        {
            scene.store_mut().remove(old.id, P_W_FRAC);
        }
        if (old_rare.retired_size_frac & types::NodeRare::RETIRED_H_FRAC) != 0
            && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::HeightFrac)
        {
            scene.store_mut().remove(old.id, P_H_FRAC);
        }
    };
    if let Some((live, old_present_len)) = prev_live {
        let present_end = old_present_len.min(old_len);
        #[cfg(debug_assertions)]
        {
            debug_assert!(live.windows(2).all(|w| w[0] < w[1]), "prev_live must be strictly sorted");
            let mut cur = 0usize;
            for (oi, old) in old_nodes[..present_end].iter().enumerate() {
                if live.get(cur) == Some(&oi) {
                    cur += 1;
                    continue;
                }
                debug_assert!(
                    old.cold
                        .get()
                        .and_then(|c| c.rare.get())
                        .is_none_or(|r| r.live.is_empty() && r.retired_size_frac == 0),
                    "carry_live_bindings: prev_live missed old present node {oi}",
                );
            }
        }
        if live.is_empty() && present_end == old_len {
            return;
        }
        let is_moved = |s: &memo_reuse::ReusedSpan| -> bool {
            s.moved
                && s.len > 0
                && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
                && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
        };
        let mut prev_end = 0usize;
        let mut ordered = true;
        let mut any_moved = false;
        for s in reused {
            if !is_moved(s) {
                continue;
            }
            any_moved = true;
            if s.old_start < prev_end {
                ordered = false;
                break;
            }
            prev_end = s.old_start + s.len;
        }
        // Exiting nodes at `present_end..old_len` are not indexed in `prev_summary.node_lists.live`
        // and may carry `retired_size_frac`, so scan that tail after the sparse present list.
        let candidates = live
            .iter()
            .copied()
            .take_while(|&oi| oi < present_end)
            .chain(present_end..old_len);
        if !any_moved {
            for oi in candidates {
                handle_old(oi);
            }
        } else if ordered {
            let mut span_cur = 0usize;
            for oi in candidates {
                while span_cur < reused.len() {
                    let s = &reused[span_cur];
                    if !is_moved(s) || s.old_start + s.len <= oi {
                        span_cur += 1;
                        continue;
                    }
                    break;
                }
                if reused
                    .get(span_cur)
                    .is_some_and(|s| oi >= s.old_start && oi < s.old_start + s.len)
                {
                    continue;
                }
                handle_old(oi);
            }
        } else {
            spans_scratch.clear();
            spans_scratch.extend(
                reused
                    .iter()
                    .filter(|s| is_moved(s))
                    .map(|s| (s.old_start, s.old_start + s.len)),
            );
            rune_core::sort::small_sort_unstable_by(spans_scratch, |a, b| a.0 < b.0);
            let mut span_cur = 0usize;
            for oi in candidates {
                while span_cur < spans_scratch.len() && spans_scratch[span_cur].1 <= oi {
                    span_cur += 1;
                }
                if spans_scratch.get(span_cur).is_some_and(|&(lo, hi)| oi >= lo && oi < hi) {
                    continue;
                }
                handle_old(oi);
            }
        }
    } else {
        memo_reuse::for_each_outside_old_spans(old_len, new_len, reused, true, spans_scratch, handle_old);
    }
}
