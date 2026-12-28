//! Opacity-only `LoopKind::Sequence` slot recording, planning, and in-place patching for
//! `loop_step` and `try_patch_quiet_loops`.
//!
//! Sequences are sampled on each node's animation clock via `LoopTrack::pose` (the exact helper
//! `RuntimeCore::build` calls through `LoopTrack::sample_at`). Repeating, active finite
//! (one-shot), and pending-start (delayed, holding beat-0 / `rest()` pose while waiting) sequences
//! stay on the fast path; delay-start and finite-end transitions, finished, warming-while-pending,
//! held, disabled, moving (`Sequence::moves`), scaling (`pose.scale != 1.0`), screen-reader-visible,
//! or threshold-crossing sequences fail closed to an ordinary `build()`.

use crate::render::Kind;
use crate::runtime::motion::props::P_FILL;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::fast::{LeafAlphaGuard, VIS_MARGIN, alpha_same_side};
use super::*;

#[doc(hidden)]
pub struct OpenSequence {
    pub(super) node: usize,
    node_id: NodeId,
    pub(super) end: usize,
    pub(super) layer_start: usize,
    base_own: f32,
    pinh_opacity: f32,
    pinh_paint_opacity: f32,
    painted_v: f32,
    counts: [usize; 15],
    rect: [f32; 4],
    was_pending: bool,
    pending_wake: bool,
    pub(super) disqualified: bool,
}

#[doc(hidden)]
pub struct SequenceSlot {
    #[doc(hidden)]
    pub node: usize,
    #[doc(hidden)]
    pub node_id: NodeId,
    pub(super) end: usize,
    base_own: f32,
    pinh_opacity: f32,
    pinh_paint_opacity: f32,
    hairline_alpha: f32,
    fold_scale: f32,
    from_folded_layer: bool,
    must_stay_isolated: bool,
    o_side_lock: Option<bool>,
    leaf_alpha: Option<LeafAlphaGuard>,
    hit_scale: f32,
    hit_scale_base: f32,
    scales_paint_opacity: bool,
    pub(super) kind: SlotKind,
    descendants: Vec<(usize, f32, f32, bool)>,
    pub(super) has_rewind_target: bool,
    pub(super) rewind_exact: bool,
    pub(super) was_pending: bool,
    pub(super) pending_wake: bool,
}

impl SequenceSlot {
    #[inline]
    pub(super) fn holds(&self, instances: &[Instance]) -> bool {
        match &self.kind {
            SlotKind::Rect { at, rect, .. } => instances
                .get(*at)
                .is_some_and(|q| q.rect == *rect && q.kind() == Some(Kind::Rect)),
            SlotKind::Layer { at, end, rect } => {
                instances
                    .get(*at)
                    .is_some_and(|q| q.rect == *rect && q.kind() == Some(Kind::Layer))
                    && instances
                        .get(*end)
                        .is_some_and(|q| q.kind() == Some(Kind::LayerEnd))
            }
            SlotKind::Instances(items) => items.iter().all(|it| {
                instances
                    .get(it.at)
                    .is_some_and(|q| q.rect == it.rect && q.kind() == Kind::from_f32(it.kind))
            }),
        }
    }

    #[inline]
    pub(super) fn layer_folded(&mut self, start: usize, opacity: f32) {
        match &mut self.kind {
            SlotKind::Rect { at, .. } if *at > start => {
                *at -= 1;
                self.fold_scale *= opacity;
            }
            SlotKind::Instances(items)
                if !items.is_empty() && items.iter().all(|it| it.at > start) =>
            {
                for it in items.iter_mut() {
                    it.at -= 1;
                    if !it.scale_params_w
                        && Kind::from_f32(it.kind).is_some_and(|k| k.opacity_fields().params_w)
                    {
                        it.params_w *= opacity;
                    }
                }
                self.fold_scale *= opacity;
            }
            _ => {}
        }
    }

    #[inline]
    pub(super) fn sync_hit_scale(&mut self, effective_opacity: f32, hit_opacity: f32) {
        let ratio = if effective_opacity > 0.0 {
            hit_opacity / effective_opacity
        } else {
            1.0
        };
        let next = self.hit_scale_base * ratio;
        if next.is_finite() {
            self.hit_scale = next;
        }
    }

    #[inline]
    pub(super) fn accepts(&self, v: f32) -> bool {
        if !v.is_finite() || v <= 0.001 + VIS_MARGIN || v > 1.0 {
            return false;
        }
        let own = self.base_own * v;
        if (own * self.pinh_opacity).clamp(0.0, 1.0) <= 0.001 + VIS_MARGIN {
            return false;
        }
        if own <= 0.001 + VIS_MARGIN || (self.must_stay_isolated && own >= 1.0) {
            return false;
        }
        let layer_o = own * self.pinh_paint_opacity;
        if layer_o <= 0.001 + VIS_MARGIN {
            return false;
        }
        if self.o_side_lock.is_some() || self.leaf_alpha.is_some() {
            let o = layer_o.clamp(0.0, 1.0) * self.hairline_alpha;
            if let Some(was_below) = self.o_side_lock
                && (o < 1.0) != was_below
            {
                return false;
            }
            if let Some(g) = self.leaf_alpha
                && (!alpha_same_side(g.fill_base_a, o, g.fill_above)
                    || !alpha_same_side(g.border_base_a, o, g.border_above))
            {
                return false;
            }
        }
        self.descendants.iter().all(|&(_, op_scale, _, was_shown)| {
            let c_eff = (v * op_scale).clamp(0.0, 1.0);
            if was_shown {
                c_eff > 0.001 + VIS_MARGIN
            } else {
                c_eff <= 0.001 - VIS_MARGIN
            }
        })
    }

    #[inline]
    pub(super) fn apply(&self, v: f32, instances: &mut [Instance]) {
        let changed = self.apply_changed(v, instances);
        let _ = changed;
    }

    #[inline]
    pub(super) fn apply_changed(&self, v: f32, instances: &mut [Instance]) -> bool {
        let layer_o = (self.base_own * v) * self.pinh_paint_opacity;
        match &self.kind {
            SlotKind::Layer { at, .. } => {
                let next = layer_o.clamp(0.0, 1.0);
                let dst = &mut instances[*at].fill[3];
                let changed = dst.to_bits() != next.to_bits();
                if changed {
                    *dst = next;
                }
                changed
            }
            SlotKind::Rect {
                at,
                ink,
                ink_opaque,
                ..
            } => {
                let o = layer_o.clamp(0.0, 1.0) * self.hairline_alpha;
                let base = if ink[3] * o < 1.0 { ink } else { ink_opaque };
                let (mut fill, mut pw) = (base.map(|c| c * o), o);
                if self.fold_scale != 1.0 {
                    fill = fill.map(|c| c * self.fold_scale);
                    pw *= self.fold_scale;
                }
                let q = &mut instances[*at];
                let changed = q.fill.map(f32::to_bits) != fill.map(f32::to_bits)
                    || q.params[3].to_bits() != pw.to_bits();
                if changed {
                    q.fill = fill;
                    q.params[3] = pw;
                }
                changed
            }
            SlotKind::Instances(items) => {
                let a = if self.from_folded_layer {
                    layer_o.clamp(0.0, 1.0) * self.fold_scale
                } else {
                    layer_o.clamp(0.0, 1.0) * self.hairline_alpha * self.fold_scale
                };
                items.iter().fold(false, |c, it| {
                    c | it.apply_changed(&mut instances[it.at], a)
                })
            }
        }
    }

    #[inline]
    pub(super) fn push_indices(&self, out: &mut Vec<u32>) {
        match &self.kind {
            SlotKind::Rect { at, .. } | SlotKind::Layer { at, .. } => out.push(*at as u32),
            SlotKind::Instances(items) => out.extend(items.iter().map(|it| it.at as u32)),
        }
    }

    #[cfg_attr(
        not(any(
            feature = "devtools",
            all(debug_assertions, feature = "json"),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    pub(super) fn push_rewind_nodes(&self, tree: &crate::runtime::types::TreeState, out: &mut Vec<usize>) {
        if !self.has_rewind_target {
            return;
        }
        let n = tree.node(self.node);
        if n.key.is_some() || n.trace_name.is_some() {
            out.push(self.node);
        }
        for &(child, _, _, _) in &self.descendants {
            let m = tree.node(child);
            if m.key.is_some() || m.trace_name.is_some() {
                out.push(child);
            }
        }
    }
}

#[inline]
fn active_opacity_sequence_value(
    rt: &RuntimeCore,
    node_id: NodeId,
    seq: rune_motion::Sequence,
    loop_value: Option<f32>,
) -> Option<(f32, bool)> {
    if seq.moves() {
        return None;
    }
    let track = rt.motion.loop_track(node_id)?;
    if !matches!(track.spec().kind, rune_motion::LoopKind::Sequence(_))
        || !track.is_enabled()
        || track.held(rt.reduced_motion)
    {
        return None;
    }
    let lnow = rt.scene.store().node_time(node_id);
    if !lnow.is_finite() || track.dwell_remaining(lnow).is_some() {
        return None;
    }
    let is_active = track.active(lnow);
    let is_pending = track.pending_start(lnow).is_some();
    // Accept strictly active or strictly pending-start tracks; finished (`false, false`) and
    // warming-while-pending (`true, true`) tracks fail closed to an ordinary `build()`.
    if is_active == is_pending {
        return None;
    }
    let pose = track.pose(lnow, rt.reduced_motion)?;
    if pose.scale != 1.0 || pose.translate != [0.0; 2] || pose.rotate != 0.0 {
        return None;
    }
    let v = pose.opacity;
    if !(v.is_finite()
        && v > 0.001 + VIS_MARGIN
        && v <= 1.0
        && loop_value.is_some_and(|lv| lv.to_bits() == v.to_bits()))
    {
        return None;
    }
    Some((v, is_pending))
}

#[inline]
fn layer_counts(paint: &paint_state::PaintState, surfaces_len: usize) -> [usize; 15] {
    let c = &paint.keep.or_init().cycles;
    [
        c.icons.len(),
        c.slots.len() + c.sequences.len(),
        c.rotations.len(),
        c.slides.len(),
        c.track_slots.len(),
        surfaces_len,
        paint.materials.len(),
        paint.element_shaders.len(),
        paint.layer_masks.len(),
        paint.layer_motion_blurs.len(),
        paint.layer_scroll_fade_blurs.len(),
        paint.layer_drop_shadows.len(),
        paint.layer_render_effects.len(),
        paint.backdrop_filters.len(),
        paint.effect_backdrops.len(),
    ]
}

pub(super) fn maybe_open_layer(
    rt: &mut RuntimeCore,
    info: &CycleLayerOpen,
    seq: rune_motion::Sequence,
) {
    let n = rt.tree.node(info.node);
    let node_id = n.id;
    if !n.a11y.hidden
        || !info.visible
        || !info.loop_vis
        || info.blocked_layer
        || rt.paint.keep.or_init().cycles.open.is_some()
        || !rt.motion.flying.is_empty()
        || !rt.scene.exiting().is_empty()
        || !n.live.is_empty()
        || n.vis.layer_opacity != 1.0
        || n.vis.paint_alpha != 1.0
        || node_takes_input(n)
        || node_blocks_cycle(n)
        || rt.scene.store().is_node_animating(node_id)
    {
        return;
    }
    let Some((v, was_pending)) = active_opacity_sequence_value(rt, node_id, seq, info.loop_value)
    else {
        return;
    };
    if !(info.base_own > 0.0
        && info.base_own <= 1.0
        && info.pinh_opacity > 0.0
        && info.pinh_paint_opacity > 0.0
        && info.base_own * v < 1.0)
    {
        return;
    }
    let expected_fill = ((info.base_own * v) * info.pinh_paint_opacity).clamp(0.0, 1.0);
    if rt
        .instances
        .get(info.layer_start)
        .is_none_or(|q| q.fill[3].to_bits() != expected_fill.to_bits())
    {
        return;
    }
    let Some(end) = layers::dense_subtree_end(rt, info.node) else { return };
    let counts = layer_counts(&rt.paint, rt.surfaces.len());
    rt.paint.keep.or_insert().cycles.open_sequence = Some(OpenSequence {
        node: info.node,
        node_id,
        end,
        layer_start: info.layer_start,
        base_own: info.base_own,
        pinh_opacity: info.pinh_opacity,
        pinh_paint_opacity: info.pinh_paint_opacity,
        painted_v: v,
        counts,
        rect: info.rect,
        was_pending,
        pending_wake: was_pending && info.base_opacity >= 1.0 / 255.0,
        disqualified: false,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_layer(
    paint: &mut paint_state::PaintState,
    tree: &crate::runtime::types::TreeState,
    instances: &[Instance],
    surfaces_len: usize,
    start: usize,
    before: usize,
    primitives: usize,
    folded: bool,
    unscaled: Option<([Instance; 8], usize)>,
) {
    let Some(os) = paint.keep.or_insert().cycles.open_sequence.take() else {
        return;
    };
    if os.disqualified || layer_counts(paint, surfaces_len) != os.counts {
        return;
    }
    let mut has_rewind_target = tree.node(os.node).key.is_some() || tree.node(os.node).trace_name.is_some();
    let mut descendants = Vec::with_capacity(os.end.saturating_sub(os.node + 1));
    let mut sub = crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, os.node);
    while let Some(j) = sub.next(tree) { let m = tree.node(j);
        if m.looping.is_some()
            || m.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
            || m.vis_flags.raise()
            || m.above.is_some()
            || m.matched.is_some()
            || paint.is_lifted_anchor(j)
            || node_takes_input(m)
            || node_blocks_cycle(m)
        {
            return;
        }
        let inh = paint.inh_scratch[j];
        let im = paint.inh_mod_of(&inh);
        if inh.in_cache() || inh.skip_paint() || im.turn != 0 || paint.inh_cold_of(&inh).blur != 0.0
        {
            return;
        }
        let op_scale = inh.opacity / os.painted_v;
        let hit_scale = if im.hit_opacity == inh.opacity {
            op_scale
        } else {
            im.hit_opacity / os.painted_v
        };
        if !op_scale.is_finite() || !hit_scale.is_finite() {
            return;
        }
        has_rewind_target |= m.key.is_some() || m.trace_name.is_some();
        descendants.push((
            j,
            op_scale,
            hit_scale,
            !inh.anchor_hidden() && inh.opacity > 0.001,
        ));
    }
    let (kind, from_folded_layer) = if folded {
        if primitives == 0 {
            (SlotKind::Instances(Vec::new()), true)
        } else if let Some((buf, count)) = unscaled {
            let Some(items) = buf[..count]
                .iter()
                .enumerate()
                .map(|(k, u)| SavedInst::from_unscaled(start + k, u))
                .collect::<Option<Vec<_>>>()
            else {
                return;
            };
            (SlotKind::Instances(items), true)
        } else {
            return;
        }
    } else {
        let ok = instances
            .get(start)
            .is_some_and(|q| q.kind() == Some(Kind::Layer))
            && instances
                .get(before)
                .is_some_and(|q| q.kind() == Some(Kind::LayerEnd))
            && instances[start + 1..before].iter().all(|q| match q.kind() {
                Some(Kind::Effect | Kind::BackdropBlur) | None => false,
                Some(Kind::Layer) => q.params[3] == 0.0 && q.params[2] == 0.0 && q.border[1] == 0.0,
                Some(_) => true,
            });
        if !ok {
            return;
        }
        (
            SlotKind::Layer {
                at: start,
                end: before,
                rect: os.rect,
            },
            false,
        )
    };
    let root_inh = paint.inh_scratch[os.node];
    let root_hit_op = paint.inh_mod_of(&root_inh).hit_opacity;
    let hit_scale_base = os.base_own * os.pinh_opacity;
    let hit_scale = if root_hit_op == root_inh.opacity {
        hit_scale_base
    } else {
        root_hit_op / os.painted_v
    };
    if !hit_scale.is_finite() {
        return;
    }
    let rewind_exact = !has_rewind_target
        || (os.base_own == 1.0
            && descendants.iter().all(|&(j, op_scale, _, _)| {
                !(tree.node(j).key.is_some() || tree.node(j).trace_name.is_some()) || op_scale == 1.0
            }));
    let cycles = &mut paint.keep.or_insert().cycles;
    cycles.has_keyed_cycle |= has_rewind_target;
    cycles.has_inexact_rewind_cycle |= !rewind_exact;
    cycles.sequences.push(SequenceSlot {
        node: os.node,
        node_id: os.node_id,
        end: os.end,
        base_own: os.base_own,
        pinh_opacity: os.pinh_opacity,
        pinh_paint_opacity: os.pinh_paint_opacity,
        hairline_alpha: 1.0,
        fold_scale: 1.0,
        from_folded_layer,
        must_stay_isolated: true,
        o_side_lock: None,
        leaf_alpha: None,
        hit_scale,
        hit_scale_base,
        scales_paint_opacity: false,
        kind,
        descendants,
        has_rewind_target,
        rewind_exact,
        was_pending: os.was_pending,
        pending_wake: os.pending_wake,
    });
}

#[cold]
#[inline(never)]
pub(super) fn maybe_record_leaf(
    rt: &mut RuntimeCore,
    info: &LeafCycleInfo,
    seq: rune_motion::Sequence,
) {
    if crate::runtime::paint::helpers::tree_has_child(&rt.tree, info.node) {
        return;
    }
    let n = rt.tree.node(info.node);
    let node_id = n.id;
    if !info.eligible
        || !n.a11y.hidden
        || rt.paint.keep.or_init().cycles.open.is_some()
        || !rt.motion.flying.is_empty()
        || !n.live.is_empty()
        || rt.paint.node_animated_icon
        || rt.paint.keep.or_init().cycles.icons.len() != info.icon_start
        || n.vis.layer_opacity != 1.0
        || n.vis.paint_alpha != 1.0
        || n.vis.slant != 0.0
        || n.vis.has_layer_affine()
        || presented_press_scale_xy(&rt.scene, n, rt.node_target(info.node)).is_some()
        || has_presented_3d(&rt.scene, n)
        || !n.vis.shadows.is_empty()
        || rt.motion.has_retreating_shadows(node_id)
        || n.vis.outline.is_some()
        || n.vis.has_shape()
        || n.vis.grid.is_some()
        || n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
        || n.input.is_some()
        || node_takes_input(n)
        || node_blocks_cycle(n)
        || n.text_spec().is_some_and(|t| t.positioned().is_some())
        || rt.scene.store().is_node_animating(node_id)
    {
        return;
    }
    let Some((v, was_pending)) = active_opacity_sequence_value(rt, node_id, seq, info.loop_value)
    else {
        return;
    };
    if !(info.base_own > 0.0
        && info.base_own <= 1.0
        && info.pinh_paint_opacity > 0.0
        && info.hairline_alpha > 0.0)
    {
        return;
    }
    let expected_o =
        ((info.base_own * v) * info.pinh_paint_opacity).clamp(0.0, 1.0) * info.hairline_alpha;
    if !(info.o > 0.0 && info.o.to_bits() == expected_o.to_bits()) {
        return;
    }
    let pinh_opacity = if info.base_own == 1.0 {
        info.base_opacity
    } else {
        info.base_opacity / info.base_own
    };
    if !(pinh_opacity > 0.0 && pinh_opacity.is_finite()) {
        return;
    }
    let inst_end = rt.instances.len();
    let plain_rect = info.has_area
        && n.vis.border_width() == 0.0
        && info.border_base_a == 0.0
        && inst_end == info.primitive_start + 1
        && info.content_start == inst_end
        && {
            let q = &rt.instances[info.primitive_start];
            q.kind() == Some(Kind::Rect)
                && q.params[0] == 0.0
                && q.params[3].to_bits() == info.o.to_bits()
                && q.fill.map(f32::to_bits) == info.fill_base.map(|c| (c * info.o).to_bits())
        };
    let (kind, o_side_lock) = if plain_rect {
        let (ink, ink_opaque, lock) = if rt.paint.srgb_blend && info.fill_base[3] >= 1.0 {
            let rf = rt.color(node_id, P_FILL, n.vis.fill);
            let trans = blend::flat_base(rf, true, true);
            let opaq = blend::flat_base(rf, true, false);
            let expected = if info.o < 1.0 { trans } else { opaq };
            if n.vis.hover_fill.is_none()
                && n.vis.press_fill.is_none()
                && n.vis.cold.get().is_none_or(|c| c.group_fill.is_none())
                && rf.a.to_bits() == info.fill_base[3].to_bits()
                && expected.map(f32::to_bits) == info.fill_base.map(f32::to_bits)
            {
                (trans, opaq, None)
            } else {
                (info.fill_base, info.fill_base, Some(info.o < 1.0))
            }
        } else {
            (info.fill_base, info.fill_base, None)
        };
        (
            SlotKind::Rect {
                at: info.primitive_start,
                ink,
                ink_opaque,
                rect: rt.instances[info.primitive_start].rect,
            },
            lock,
        )
    } else {
        let mut items = Vec::with_capacity(inst_end.saturating_sub(info.primitive_start));
        for idx in info.primitive_start..inst_end {
            let inst = &rt.instances[idx];
            let is_box_ring = idx < info.content_start;
            let scale_params_w = is_box_ring || inst.params[0] > 0.0;
            let Some(saved) =
                SavedInst::from_scaled(idx, inst, info.o, scale_params_w, is_box_ring)
            else {
                return;
            };
            items.push(saved);
        }
        let lock = (rt.paint.srgb_blend
            && info.has_area
            && n.vis.border_width() == 0.0
            && info.fill_base[3] >= 1.0)
            .then_some(info.o < 1.0);
        (SlotKind::Instances(items), lock)
    };
    let leaf_alpha = info.has_area.then_some(LeafAlphaGuard {
        fill_base_a: info.fill_base[3],
        border_base_a: info.border_base_a,
        fill_above: info.fill_base[3] * info.o > 0.0005,
        border_above: info.border_base_a * info.o > 0.0005,
    });
    let has_rewind_target = n.key.is_some() || n.trace_name.is_some();
    let rewind_exact = !has_rewind_target || info.base_own == 1.0;
    let cycles = &mut rt.paint.keep.or_insert().cycles;
    cycles.has_keyed_cycle |= has_rewind_target;
    cycles.has_inexact_rewind_cycle |= !rewind_exact;
    cycles.sequences.push(SequenceSlot {
        node: info.node,
        node_id,
        end: info.node + 1,
        base_own: info.base_own,
        pinh_opacity,
        pinh_paint_opacity: info.pinh_paint_opacity,
        hairline_alpha: info.hairline_alpha,
        fold_scale: 1.0,
        from_folded_layer: false,
        must_stay_isolated: false,
        o_side_lock,
        leaf_alpha,
        hit_scale: info.base_opacity,
        hit_scale_base: info.base_opacity,
        scales_paint_opacity: true,
        kind,
        descendants: Vec::new(),
        has_rewind_target,
        rewind_exact,
        was_pending,
        pending_wake: was_pending && info.base_opacity >= 1.0 / 255.0,
    });
}

pub(super) fn plan_opacities_into(
    rt: &RuntimeCore,
    t: f64,
    values: &mut Vec<f32>,
) -> Result<(), &'static str> {
    values.clear();
    let sequences = &rt.paint.keep.or_init().cycles.sequences;
    if sequences.is_empty() {
        return Ok(());
    }
    let store = rt.scene.store();
    values.reserve(sequences.len());
    for s in sequences {
        let track = rt
            .motion
            .loop_track(s.node_id)
            .ok_or("a sequence stopped")?;
        if !track.is_enabled() || track.held(rt.reduced_motion) {
            return Err("a sequence stopped");
        }
        let node_t = store.node_time(s.node_id);
        let time = if t == rt.t {
            node_t
        } else {
            let scale = store.node_time_scale(s.node_id);
            if scale == 1.0 && node_t.to_bits() == rt.t.to_bits() {
                t
            } else {
                node_t + (t - rt.t) * f64::from(scale)
            }
        };
        if !time.is_finite() {
            return Err("a sequence stopped");
        }
        let is_active = track.active(time);
        let is_pending = track.pending_start(time).is_some();
        if s.was_pending {
            if !is_pending || is_active {
                return Err("a sequence started");
            }
        } else if !is_active || is_pending {
            return Err("a sequence stopped");
        }
        let pose = track
            .pose(time, rt.reduced_motion)
            .ok_or("a sequence stopped")?;
        if pose.scale != 1.0 {
            return Err("a sequence that scales");
        }
        if pose.translate != [0.0; 2] || pose.rotate != 0.0 {
            return Err("a sequence that moves");
        }
        let v = pose.opacity;
        if !s.accepts(v) {
            return Err("a sequence crossing visibility");
        }
        values.push(v);
    }
    Ok(())
}

pub(super) fn apply_opacities(
    rt: &mut RuntimeCore,
    values: &[f32],
    patched: &mut Vec<u32>,
    include_prior_dirty: bool,
) {
    for (idx, &v) in values.iter().enumerate() {
        let (node, base_own, pinh_op, scales_po, pinh_po, hit_sc, changed, desc_len) = {
            let s = &rt.paint.keep.or_init().cycles.sequences[idx];
            let changed = s.apply_changed(v, &mut rt.instances);
            (
                s.node,
                s.base_own,
                s.pinh_opacity,
                s.scales_paint_opacity,
                s.pinh_paint_opacity,
                s.hit_scale,
                changed,
                s.descendants.len(),
            )
        };
        let own = base_own * v;
        rt.paint.inh_scratch[node].opacity = (own * pinh_op).clamp(0.0, 1.0);
        rt.paint.update_inh_mod_at_anim(node, |m| {
            if scales_po {
                m.paint_opacity = (own * pinh_po).clamp(0.0, 1.0);
            }
            m.hit_opacity = (v * hit_sc).clamp(0.0, 1.0);
        });
        for di in 0..desc_len {
            let (child, op_scale, hit_scale, _) =
                rt.paint.keep.or_init().cycles.sequences[idx].descendants[di];
            rt.paint.inh_scratch[child].opacity = (v * op_scale).clamp(0.0, 1.0);
            rt.paint.update_inh_mod_at_anim(child, |m| {
                m.hit_opacity = (v * hit_scale).clamp(0.0, 1.0);
            });
        }
        let cyc = &mut rt.paint.keep.or_insert().cycles;
        if changed {
            if idx < 64 {
                cyc.sequences_dirty |= 1u64 << idx;
            } else {
                cyc.sequences_dirty_overflow = true;
            }
        }
        let was_dirty = if idx < 64 {
            (cyc.sequences_dirty & (1u64 << idx)) != 0
        } else {
            cyc.sequences_dirty_overflow
        };
        if changed || (include_prior_dirty && was_dirty) {
            cyc.sequences[idx].push_indices(patched);
        }
    }
}
