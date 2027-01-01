//! Hand off live bindings and transition motion between commits.

use super::*;

const REMOVED_TAG: u32 = 1u32 << 31;
const INDEX_MASK: u32 = !REMOVED_TAG;

/// Changing transform origin mid-flight invalidates any running offset/scale spring computed
/// for the previous pivot: land those tracks at their targets before new animations start.
#[doc(hidden)] pub fn cancel_origin_springs(scene: &mut rune_motion::Scene, id: NodeId) {
    if scene.store().is_animating(id, prop::OFFSET)
        && let Some(target) = scene.store().target(id, prop::OFFSET)
    {
        scene_access::snap_mounted(scene, id, prop::OFFSET, target);
    }
    if scene.store().is_animating(id, prop::SCALE)
        && let Some(target) = scene.store().target(id, prop::SCALE)
    {
        scene_access::snap_mounted(scene, id, prop::SCALE, target);
    }
    if scene.store().is_animating(id, P_SCALE)
        && let Some(target) = scene.store().target(id, P_SCALE)
    {
        scene_access::snap_mounted(scene, id, P_SCALE, target);
    }
}

/// Resolves `node`'s enter/exit transition against the view's `Cx::default_transition`.
///
/// An explicit `El::transition` always wins. An element that set `El::transition_motion` or
/// `El::transition_opacity_motion` without `El::transition` keeps falling back to
/// `Transition::opacity()` so a `Transition::none()` default does not silently disable it.
#[inline]
#[doc(hidden)] pub fn effective_transition(
    node: &Node,
    default_transition: Option<rune_motion::Transition>,
) -> rune_motion::Transition {
    if let Some(t) = node.transition() {
        return t;
    }
    if node.transition_motion.is_some() || node.transition_opacity_motion.is_some() {
        return rune_motion::Transition::opacity();
    }
    default_transition.unwrap_or_else(rune_motion::Transition::opacity)
}

/// Applies `Cx::default_transition` to a mounted node before it exits or re-enters when it
/// declares no explicit transition or transition motion.
#[inline]
#[doc(hidden)] pub fn sync_default_exit_transition(
    scene: &mut rune_motion::Scene,
    node: &Node,
    default_transition: Option<rune_motion::Transition>,
) {
    if let Some(dt) = default_transition
        && node.transition().is_none()
        && node.transition_motion.is_none()
        && node.transition_opacity_motion.is_none()
    {
        scene.set_transition(node.id, dt);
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
    // A transition armed by an earlier commit that has not yet been latched by a frame is still
    // pending: preserve its latch state across back-to-back commits with the same target.
    let prev_pending_set = previous.is_pending_set();
    if bound.is_auto_open() {
        let measured = sanitize(local_h).unwrap_or(0.0);
        let was_anim = scene.store().is_animating(old.id, prop) || prev_pending_set;
        bound.replace_target_f32(measured);
        if lands_all
            || (snap_change && !previous.is_auto_open())
            || (previous.is_auto_open() && !was_anim)
        {
            scene_access::snap_mounted(scene, old.id, prop, measured);
            bound.mark_seen_current();
            *collapse = Some(false);
        } else {
            if scene_access::get_custom(scene, old.id, prop).is_none()
                && let Some(cur) = old_local
            {
                scene_access::snap_mounted(scene, old.id, prop, cur);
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
            let was_anim = scene.store().is_animating(old.id, prop) || prev_pending_set;
            if (scene_access::get_custom(scene, old.id, prop).is_none() || (previous.is_auto_open() && !was_anim))
                && let Some(cur) = old_local
            {
                scene_access::snap_mounted(scene, old.id, prop, cur);
            }
            if changed {
                bound.mark_pending_set();
            } else if previous.is_seen_current() {
                bound.mark_seen_current();
            } else {
                bound.seen = previous.seen;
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
            if previous.is_seen_current() {
                bound.mark_seen_current();
            } else {
                bound.seen = previous.seen;
            }
        } else {
            if scene_access::get_custom(scene, old.id, prop).is_none()
                && let Some(cur) = old_local
            {
                scene_access::snap_mounted(scene, old.id, prop, cur);
            }
            bound.mark_pending_set();
        }
    }
}

#[inline]
fn clear_node_seen(n: &mut Node) {
    if n.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.live.iter().any(|b| b.seen.is_some()))
        && let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
    {
        rare.live.iter_mut().for_each(|b| b.seen = None);
    }
}

/// Carries live-binding latches, colors, and range values from mutated/removed pre-commit nodes in
/// `undo` to their surviving present counterparts in `tree`, and clears stale latches across
/// `next_live` on landing commits.
///
/// Untouched slots remain in place in `tree` with their latches intact, so only slots recorded in
/// `undo.updated_nodes` and `undo.removed` (first entry per slot) are inspected.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn carry_live_bindings(
    tree: &mut types::TreeState,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    taffy: &LayoutEngine,
    scene: &mut Scene,
    tx: &Tx,
    next_live: Option<&[usize]>,
) {
    // A node reused from the last commit keeps its bindings' latches, which a commit that
    // lands drops as a rebuilt node's are (below).
    if tx.commit.lands() {
        if let Some(live) = next_live {
            for &i in live {
                if let Some(n) = tree.get_node_mut(i) {
                    clear_node_seen(n);
                }
            }
            #[cfg(debug_assertions)]
            debug_assert!(
                tree.iter_present_nodes().all(|n| n
                    .cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_none_or(|r| r.live.iter().all(|b| b.seen.is_none()))),
                "carry_live_bindings: next_live missed a node with live bindings on landing commit",
            );
        } else {
            tree.for_each_node_mut(|n| {
                if !n.geom_flags.is_exiting() {
                    clear_node_seen(n);
                }
            });
        }
    }
    if undo.updated_nodes.is_empty() && undo.removed.is_empty() {
        return;
    }

    // Collect `(tagged_undo_idx, dst_slot, [old_w, old_h])` while `OldTreeView` borrows `tree`,
    // then drop `OldTreeView` so `tree.node_mut(dst_slot)` and `&undo.*` stay disjoint.
    let mut work: rune_core::SmallVec<(u32, usize, [f32; 2]), 8> = rune_core::SmallVec::new();
    {
        let old_view = tree.old_tree_view(old_scratch, undo);
        let old_geom = tree.prev_geom(taffy);
        let total = undo.updated_nodes.len().saturating_add(undo.removed.len());
        let mut seen_small: rune_core::SmallVec<usize, 32> = rune_core::SmallVec::new();
        let mut seen_set: Option<HashSet<usize>> = (total > 32).then(|| {
            HashSet::with_capacity_and_hasher(total, Default::default())
        });
        let mut mark_seen = |oi: usize| -> bool {
            if let Some(set) = seen_set.as_mut() {
                set.insert(oi)
            } else if seen_small.contains(&oi) {
                false
            } else {
                seen_small.push(oi);
                true
            }
        };
        let mut inspect = |oi: usize, old_n: &Node, tag: u32| {
            if !old_view.was_alive(oi) || !mark_seen(oi) {
                return;
            }
            let Some(old_rare) = old_n.cold.get().and_then(|c| c.rare.get()) else { return };
            let old_exiting_cutouts = old_n.geom_flags.is_exiting()
                && old_n.vis.cold.rare_extra_get().is_some_and(|e| !e.cutouts.is_empty());
            if old_rare.live.is_empty() && old_rare.retired_size_frac == 0 && !old_exiting_cutouts {
                return;
            }
            let Some(i) = tree.index_of_id(old_n.id).filter(|&i| tree.is_present(i)) else { return };
            if !tx.commit.lands()
                && oi == i
                && types::NodeColdSlot::cold_ptr_eq(&old_n.cold, &tree.node(i).cold)
                && old_rare.retired_size_frac == 0
                && !old_exiting_cutouts
            {
                return;
            }
            let (ow, oh) = old_geom.size_old(&old_view, old_n);
            work.push((tag, i, [ow, oh]));
        };
        for (idx, (oi, old_n)) in undo.updated_nodes.iter().enumerate() {
            debug_assert!(idx < INDEX_MASK as usize);
            inspect(*oi, old_n, idx as u32);
        }
        for (idx, (oi, old_n, _, _, _)) in undo.removed.iter().enumerate() {
            debug_assert!(idx < INDEX_MASK as usize);
            inspect(*oi, old_n, (idx as u32) | REMOVED_TAG);
        }
    }

    for &(tag, i, [ow, oh]) in work.as_slice() {
        let idx = (tag & INDEX_MASK) as usize;
        let old = if (tag & REMOVED_TAG) != 0 {
            &undo.removed[idx].1
        } else {
            &undo.updated_nodes[idx].1
        };
        let Some(old_rare) = old.cold.get().and_then(|c| c.rare.get()) else { continue };
        let local_h = types::NodeGeom::curr(
            taffy,
            &tree.local_overrides,
            &tree.exiting_boxes,
            &[],
            &tree.root_origins,
        )
        .h(tree.node(i));
        let new_n = tree.node_mut(i);
        let mut kept = paint_tracks::LiveColors::default();
        let mut kept_range = false;
        let old_size = (ow, oh);
        let mut collapse: Option<bool> = None;
        if !old_rare.live.is_empty()
            && let Some(rare) = new_n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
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
        if let Some(c) = collapse { new_n.set_collapsing(c); }
        // A kept colour binding keeps the colour it last latched until it publishes again.
        kept.carry(old, new_n);
        // So does a kept live range value, over the number the view built with.
        if kept_range
            && let Some(v) = old.a11y.more.as_deref().and_then(|m| m.range).map(|r| r.value)
            && new_n
                .cold
                .get()
                .and_then(|c| c.a11y.more.as_ref())
                .is_some_and(|m| m.range.is_some_and(|r| r.value != v))
            && let Some(r) = new_n.cold.get_mut_if_some().and_then(|c| c.a11y.more.as_deref_mut()).and_then(|m| m.range.as_mut())
        {
            r.value = v;
        }
        // Removing a binding restores the normal property immediately, cancelling any in-flight
        // spring even if it was already moving toward that value.
        for previous in &old_rare.live {
            if !new_n.live.iter().any(|b| b.property == previous.property) {
                match previous.property {
                    crate::live::Property::Offset => scene_access::snap_mounted(scene, old.id, prop::OFFSET, rune_motion::Vec2::new(new_n.vis.offset[0], new_n.vis.offset[1])),
                    crate::live::Property::Scale => scene_access::snap_mounted(scene, old.id, prop::SCALE, 1.0),
                    crate::live::Property::Opacity => scene_access::snap_mounted(scene, old.id, prop::OPACITY, new_n.vis.opacity),
                    crate::live::Property::Rotation => scene_access::snap_mounted(scene, old.id, prop::ROTATION, new_n.vis.rotate),
                    crate::live::Property::RotateY => scene_access::snap_mounted(scene, old.id, P_ROTATE_Y, new_n.vis.rotate_y),
                    crate::live::Property::RotateX => scene_access::snap_mounted(scene, old.id, P_ROTATE_X, new_n.vis.rotate_x),
                    crate::live::Property::Blur => scene_access::snap_mounted(scene, old.id, prop::BLUR, new_n.vis.blur),
                    crate::live::Property::Trim => { scene.store_mut().remove(old.id, P_TRIM); }
                    crate::live::Property::MotionBlur => { scene.store_mut().remove(old.id, P_MOTION_BLUR); }
                    crate::live::Property::MotionBlurAffine => { scene.store_mut().remove(old.id, P_MOTION_BLUR_AFFINE); }
                    crate::live::Property::IconProgress => { scene.store_mut().remove(old.id, P_ICON_PROGRESS); }
                    crate::live::Property::ConicAngle => { scene.store_mut().remove(old.id, P_CONIC_ANGLE); }
                    crate::live::Property::DashPhase => { scene.store_mut().remove(old.id, P_DASH_PHASE); }
                    crate::live::Property::EffectData(lane) => { scene.store_mut().remove(old.id, P_EFFECT_DATA[usize::from(lane & 3)]); }
                    crate::live::Property::CutoutCircle(slot) => { scene.store_mut().remove(old.id, crate::runtime::motion::props::p_cutout_circle(slot)); }
                    crate::live::Property::ShaderF32(off) => { scene.store_mut().remove(old.id, crate::runtime::motion::props::p_shader_f32(off)); }
                    crate::live::Property::ShaderVec2(off) => { scene.store_mut().remove(old.id, crate::runtime::motion::props::p_shader_vec2(off)); }
                    crate::live::Property::ShaderVec4(off) => { scene.store_mut().remove(old.id, crate::runtime::motion::props::p_shader_vec4(off)); }
                    crate::live::Property::ShaderColor(off) => { scene.store_mut().remove(old.id, crate::runtime::motion::props::p_shader_color(off)); }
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
            && !new_n.live.iter().any(|b| b.property == crate::live::Property::WidthFrac)
        {
            scene.store_mut().remove(old.id, P_W_FRAC);
        }
        if (old_rare.retired_size_frac & types::NodeRare::RETIRED_H_FRAC) != 0
            && !new_n.live.iter().any(|b| b.property == crate::live::Property::HeightFrac)
        {
            scene.store_mut().remove(old.id, P_H_FRAC);
        }
        // Likewise drop retained live-cutout tracks when resurrecting an exiting node whose
        // `live` list was cleared on retire, if the new node no longer binds that slot.
        if old.geom_flags.is_exiting()
            && let Some(e) = old.vis.cold.rare_extra_get()
            && !e.cutouts.is_empty()
        {
            for slot in 0..e.cutouts.len().min(crate::live::MAX_LIVE_CUTOUTS) {
                let slot = slot as u8;
                if !new_n.live.iter().any(|b| b.property == crate::live::Property::CutoutCircle(slot)) {
                    scene.store_mut().remove(old.id, crate::runtime::motion::props::p_cutout_circle(slot));
                }
            }
        }
    }
}
