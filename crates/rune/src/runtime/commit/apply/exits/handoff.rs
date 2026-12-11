//! Hand off live bindings and transition motion between commits.

use super::*;

/// Changing transform origin mid-flight invalidates any running offset/scale spring computed
/// for the previous pivot: land those tracks at their targets before new animations start.
pub(in crate::runtime::commit::apply) fn cancel_origin_springs(scene: &mut rune_motion::Scene, id: NodeId) {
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
pub(in crate::runtime::commit::apply) fn sync_transition_motion(scene: &mut rune_motion::Scene, id: NodeId, node: &Node) {
    match node.transition_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_motion(id, enter, exit),
        None => scene.clear_transition_motion(id),
    }
    match node.transition_opacity_motion.as_deref() {
        Some(&(enter, exit)) => scene.set_transition_opacity_motion(id, enter, exit),
        None => scene.clear_transition_opacity_motion(id),
    }
}

// Kept inlined into `RuntimeCore::apply` so the common path with no live bindings stays a
// tight scan without an extra call frame.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::commit::apply) fn carry_live_bindings(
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
        let Some(old_rare) = old.cold.get().and_then(|c| c.rare.get()) else { return };
        if old_rare.live.is_empty() && old_rare.retired_size_frac == 0 { return; }
        let Some(&i) = node_index.get(&old.id) else { return };
        let mut kept = paint_tracks::LiveColors::default();
        let mut kept_range = false;
        if !old_rare.live.is_empty()
            && let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            for bound in &mut rare.live {
                if let Some(previous) = old_rare.live.iter().find(|b| b.property == bound.property && Arc::ptr_eq(&b.source, &bound.source)) {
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
    });
}
