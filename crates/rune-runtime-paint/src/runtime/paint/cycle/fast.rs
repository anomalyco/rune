//! In-place `loop_step` opacity-slot recording, validation, and patching for `AnimSource::TRACKS`
//! (`prop::OPACITY` springs/tweens, including `Live::smooth` / `Live::smooth_with` springs) and
//! active `AnimSource::LIVE` `Tween::linear` opacity tracks.
//!
//! External shared-wake publishers (`live_wake()` / `live_notifier()`, used by direct `Live::set`,
//! `LiveText`, `rune-spell`, and LCD `render/variant.rs`) are never drained by `loop_step`: any
//! `visible_pending()` wake returns `Err("a live value")` so zero wakes can ever be swallowed.
//! Settling, delayed-start, visibility-crossing (`0.001`), primitive-cull-crossing (`0.0005`),
//! `flat_base` translucency-crossing, and layer un-isolation (`1.0`) frames fall back to an
//! ordinary paint for bit-exact parity.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::live::{LatchOp, LiveValue, Property};
use crate::render::Kind;

use super::*;

pub(super) const VIS_MARGIN: f32 = 1e-5;
const CULL_MARGIN: f32 = 1e-6;

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum OpacitySource {
    /// Active `prop::OPACITY` spring/tween in `Scene::store()` (including `Live::smooth` springs).
    Track,
    /// Linear `Tween<f32>` `Property::Opacity` binding (`is_tween() && enter.is_none() && leave.is_none()`).
    LiveTween,
}

#[doc(hidden)] pub struct OpenTrackLayer {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub end: usize,
    #[doc(hidden)] pub layer_start: usize,
    #[doc(hidden)] pub source: OpacitySource,
    #[doc(hidden)] pub layer_opacity: f32,
    #[doc(hidden)] pub pinh_paint_opacity: f32,
    #[doc(hidden)] pub pinh_opacity: f32,
    #[doc(hidden)] pub painted_v: f32,
    #[doc(hidden)] pub counts: [usize; 15],
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub disqualified: bool,
}

#[derive(Clone, Copy)]
pub(super) struct LeafAlphaGuard {
    pub(super) fill_base_a: f32,
    pub(super) border_base_a: f32,
    pub(super) fill_above: bool,
    pub(super) border_above: bool,
}

#[doc(hidden)] pub struct OpacityTrackSlot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub end: usize,
    #[doc(hidden)] pub source: OpacitySource,
    layer_opacity: f32,
    pinh_paint_opacity: f32,
    pinh_opacity: f32,
    hairline_alpha: f32,
    fold_scale: f32,
    from_folded_layer: bool,
    must_stay_isolated: bool,
    o_side_lock: Option<bool>,
    leaf_alpha: Option<LeafAlphaGuard>,
    hit_scale: f32,
    scales_paint_opacity: bool,
    #[doc(hidden)] pub kind: SlotKind,
    descendants: Vec<(usize, f32, f32, bool)>,
    pub(super) invalidated_keep: bool,
    #[doc(hidden)] pub has_rewind_target: bool,
    pub(super) rewind_exact: bool,
}

#[derive(Default)]
#[doc(hidden)] pub struct OpacityPlan {
    #[doc(hidden)] pub track_updates: Vec<(usize, f32)>,
    #[doc(hidden)] pub live_updates: Vec<(usize, f32)>,
    #[doc(hidden)] pub fill_updates: Vec<(usize, [f32; 4])>,
    #[doc(hidden)] pub any_live_active: bool,
    #[doc(hidden)] pub touched_live_lane: bool,
}

impl OpacityPlan {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.track_updates.clear(); self.live_updates.clear(); self.fill_updates.clear();
        self.any_live_active = false; self.touched_live_lane = false;
    }
}

#[inline]
#[doc(hidden)] pub fn opacity_slot_source(scene: &rune_motion::Scene, n: &Node) -> Option<OpacitySource> {
    if n.looping.is_some() || n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) { return None; }
    let store = scene.store();
    let has_active = store.active_len() > 0;
    if !has_active && n.live.is_empty() { return None; }
    if has_active && (store.is_animating(n.id, rune_motion::prop::PRESENCE) || store.is_animating(n.id, rune_motion::prop::PRESENCE_OPACITY)) { return None; }
    let track_active = has_active && store.is_animating(n.id, rune_motion::prop::OPACITY);
    if !track_active {
        let mut tween_count = 0u8;
        for b in &n.live {
            if b.property == Property::Opacity {
                if !b.is_tween() || b.enter.is_some() || b.leave.is_some() { return None; }
                tween_count = tween_count.saturating_add(1);
            }
        }
        if tween_count != 1 { return None; }
    }
    if scene.presented(n.id)?.phase != rune_motion::Phase::Present { return None; }
    Some(if track_active { OpacitySource::Track } else { OpacitySource::LiveTween })
}

#[inline]
pub(super) fn alpha_same_side(base_a: f32, o: f32, was_above: bool) -> bool {
    if base_a <= 0.0 { return !was_above; }
    let a = base_a * o;
    if was_above { a > 0.0005 + CULL_MARGIN } else { a < 0.0005 - CULL_MARGIN }
}

#[inline]
fn decode_opacity_op(op: LatchOp) -> f32 {
    let bits = match op {
        LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
    };
    f32::decode(bits).clamp(0.0, 1.0)
}

/// Invalidates `PaintKeep` reuse records for `node..end` and every ancestor of `node` so the next
/// ordinary frame never copies instances mutated in place by `loop_step`.
#[inline] fn invalidate_keep_ancestors(tree: &crate::runtime::types::TreeState, recs: &mut [PaintRec], node: usize) {
    let mut cur = tree.parent_of(node); while let Some(p) = cur { if let Some(rec) = recs.get_mut(p) { rec.set_keep(false); } cur = tree.node(p).parent(); }
}
#[doc(hidden)] pub fn invalidate_keep_subtree(tree: &crate::runtime::types::TreeState, recs: &mut [PaintRec], node: usize) {
    let mut sub = crate::runtime::paint::helpers::SameBandSubtree::new(tree, node);
    while let Some(j) = sub.next(tree) { if let Some(rec) = recs.get_mut(j) { rec.set_keep(false); } }
    invalidate_keep_ancestors(tree, recs, node);
}
#[doc(hidden)] pub fn invalidate_keep_chain(tree: &crate::runtime::types::TreeState, recs: &mut [PaintRec], node: usize, end: usize) {
    if tree.topo_is_synced() && end > node + 1 { invalidate_keep_subtree(tree, recs, node); return; }
    if let Some(slice) = recs.get_mut(node..end) { for rec in slice { rec.set_keep(false); } }
    invalidate_keep_ancestors(tree, recs, node);
}

impl OpacityTrackSlot {
    #[inline]
    #[doc(hidden)] pub fn holds(&self, instances: &[Instance]) -> bool {
        match &self.kind {
            SlotKind::Rect { at, rect, .. } => instances.get(*at).is_some_and(|q| q.rect == *rect && q.kind() == Some(Kind::Rect)),
            SlotKind::Layer { at, end, rect } => {
                instances.get(*at).is_some_and(|q| q.rect == *rect && q.kind() == Some(Kind::Layer))
                    && instances.get(*end).is_some_and(|q| q.kind() == Some(Kind::LayerEnd))
            }
            SlotKind::Instances(items) => items.iter().all(|it| instances.get(it.at).is_some_and(|q| q.rect == it.rect && q.kind() == Kind::from_f32(it.kind))),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn layer_folded(&mut self, start: usize, opacity: f32) -> bool {
        match &mut self.kind {
            SlotKind::Rect { at, .. } if *at > start => {
                *at -= 1;
                self.fold_scale *= opacity;
                true
            }
            SlotKind::Instances(items) if !items.is_empty() && items.iter().all(|it| it.at > start) => {
                for it in items.iter_mut() {
                    it.at -= 1;
                    if !it.scale_params_w && Kind::from_f32(it.kind).is_some_and(|k| k.opacity_fields().params_w) {
                        it.params_w *= opacity;
                    }
                }
                self.fold_scale *= opacity;
                true
            }
            _ => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn accepts(&self, v: f32) -> bool {
        if !v.is_finite() || v <= 0.001 + VIS_MARGIN || v > 1.0 { return false; }
        if (v * self.pinh_opacity).clamp(0.0, 1.0) <= 0.001 + VIS_MARGIN { return false; }
        let paint_own = v * self.layer_opacity;
        if paint_own <= 0.001 + VIS_MARGIN || (self.must_stay_isolated && paint_own >= 1.0) { return false; }
        let layer_o = paint_own * self.pinh_paint_opacity;
        if layer_o <= 0.001 + VIS_MARGIN { return false; }
        if self.o_side_lock.is_some() || self.leaf_alpha.is_some() {
            let o = layer_o.clamp(0.0, 1.0) * self.hairline_alpha;
            if let Some(was_below) = self.o_side_lock && (o < 1.0) != was_below { return false; }
            if let Some(g) = self.leaf_alpha
                && (!alpha_same_side(g.fill_base_a, o, g.fill_above) || !alpha_same_side(g.border_base_a, o, g.border_above))
            {
                return false;
            }
        }
        self.descendants.iter().all(|&(_, op_scale, _, was_shown)| {
            let c_eff = (v * op_scale).clamp(0.0, 1.0);
            if was_shown { c_eff > 0.001 + VIS_MARGIN } else { c_eff <= 0.001 - VIS_MARGIN }
        })
    }

    #[inline]
    #[doc(hidden)] pub fn apply(&self, v: f32, instances: &mut [Instance]) {
        match &self.kind {
            SlotKind::Layer { at, .. } => {
                instances[*at].fill[3] = ((v * self.layer_opacity) * self.pinh_paint_opacity).clamp(0.0, 1.0);
            }
            SlotKind::Rect { at, ink, .. } => {
                let o = (v * self.pinh_paint_opacity).clamp(0.0, 1.0) * self.hairline_alpha;
                let (mut fill, mut pw) = (ink.map(|c| c * o), o);
                if self.fold_scale != 1.0 {
                    fill = fill.map(|c| c * self.fold_scale);
                    pw *= self.fold_scale;
                }
                let q = &mut instances[*at];
                q.fill = fill;
                q.params[3] = pw;
            }
            SlotKind::Instances(items) => {
                let a = if self.from_folded_layer {
                    ((v * self.layer_opacity) * self.pinh_paint_opacity).clamp(0.0, 1.0) * self.fold_scale
                } else {
                    (v * self.pinh_paint_opacity).clamp(0.0, 1.0) * self.hairline_alpha * self.fold_scale
                };
                for item in items { item.apply(&mut instances[item.at], a); }
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_indices(&self, out: &mut Vec<u32>) {
        match &self.kind {
            SlotKind::Rect { at, .. } | SlotKind::Layer { at, .. } => out.push(*at as u32),
            SlotKind::Instances(items) => out.extend(items.iter().map(|it| it.at as u32)),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn sync_hit_scale(&mut self, effective_opacity: f32, hit_opacity: f32) {
        let ratio = if effective_opacity > 0.0 { hit_opacity / effective_opacity } else { 1.0 };
        let next = self.pinh_opacity * ratio;
        if next.is_finite() { self.hit_scale = next; }
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn push_rewind_nodes(&self, tree: &crate::runtime::types::TreeState, out: &mut Vec<usize>) {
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

impl PaintStateCycleFastExt for paint_state::PaintState {
    #[allow(clippy::too_many_arguments)]
    fn finish_track_layer(
        &mut self,
        tree: &crate::runtime::types::TreeState,
        instances: &[Instance],
        surfaces_len: usize,
        start: usize,
        before: usize,
        primitives: usize,
        folded: bool,
        unscaled: Option<([Instance; 8], usize)>,
    ) {
        let Some(ot) = self.keep.or_insert().cycles.open_track.take() else { return };
        let c = &self.keep.or_init().cycles;
        let now_counts = [
            c.icons.len(), c.slots.len() + c.sequences.len(), c.rotations.len(), c.slides.len(),
            c.track_slots.len(), surfaces_len, self.materials.len(), self.element_shaders.len(), self.layer_masks.len(), self.layer_motion_blurs.len(), self.layer_scroll_fade_blurs.len(), self.layer_drop_shadows.len(), self.layer_render_effects.len(), self.backdrop_filters.len(), self.effect_backdrops.len(),
        ];
        if ot.disqualified || now_counts != ot.counts { return; }
        let mut has_rewind_target = tree.node(ot.node).key.is_some() || tree.node(ot.node).trace_name.is_some();
        let mut descendants = Vec::with_capacity(ot.end.saturating_sub(ot.node + 1));
        let mut sub = crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, ot.node);
        while let Some(j) = sub.next(tree) { let m = tree.node(j);
            if m.looping.is_some() || m.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
                || m.vis_flags.raise() || m.above.is_some() || m.matched.is_some()
                || self.is_lifted_anchor(j) || node_blocks_cycle(m)
            {
                return;
            }
            let inh = self.inh_scratch[j];
            let im = self.inh_mod_of(&inh);
            if inh.in_cache() || inh.skip_paint() || im.turn != 0 || self.inh_cold_of(&inh).blur != 0.0 {
                return;
            }
            let op_scale = inh.opacity / ot.painted_v;
            let hit_scale = if im.hit_opacity == inh.opacity { op_scale } else { im.hit_opacity / ot.painted_v };
            if !op_scale.is_finite() || !hit_scale.is_finite() { return; }
            has_rewind_target |= m.key.is_some() || m.trace_name.is_some();
            descendants.push((j, op_scale, hit_scale, !inh.anchor_hidden() && inh.opacity > 0.001));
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
            let ok = instances.get(start).is_some_and(|q| q.kind() == Some(Kind::Layer))
                && instances.get(before).is_some_and(|q| q.kind() == Some(Kind::LayerEnd))
                && instances[start + 1..before].iter().all(|q| match q.kind() {
                    Some(Kind::Effect | Kind::BackdropBlur) | None => false,
                    Some(Kind::Layer) => q.params[3] == 0.0 && q.params[2] == 0.0 && q.border[1] == 0.0,
                    Some(_) => true,
                });
            if !ok { return; }
            (SlotKind::Layer { at: start, end: before, rect: ot.rect }, false)
        };
        let root_inh = self.inh_scratch[ot.node];
        let root_hit_op = self.inh_mod_of(&root_inh).hit_opacity;
        let hit_scale = if root_hit_op == root_inh.opacity { ot.pinh_opacity } else { root_hit_op / ot.painted_v };
        if !hit_scale.is_finite() { return; }
        let rewind_exact = !has_rewind_target
            || (ot.pinh_opacity == 1.0
                && descendants.iter().all(|&(j, op_scale, _, _)| {
                    !(tree.node(j).key.is_some() || tree.node(j).trace_name.is_some()) || op_scale == 1.0
                }));
        self.keep.or_insert().cycles.track_slots.push(OpacityTrackSlot {
            node: ot.node, node_id: ot.node_id, end: ot.end, source: ot.source,
            layer_opacity: ot.layer_opacity, pinh_paint_opacity: ot.pinh_paint_opacity,
            pinh_opacity: ot.pinh_opacity, hairline_alpha: 1.0, fold_scale: 1.0,
            from_folded_layer, must_stay_isolated: ot.layer_opacity >= 1.0,
            o_side_lock: None, leaf_alpha: None, hit_scale, scales_paint_opacity: false,
            kind, descendants, invalidated_keep: false, has_rewind_target, rewind_exact,
        });
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateCycleFastExt {
    fn finish_track_layer(&mut self, tree: &crate::runtime::types::TreeState, instances: &[Instance], surfaces_len: usize, start: usize, before: usize, primitives: usize, folded: bool, unscaled: Option<([Instance; 8], usize)>);
}

impl PaintCycleFastCoreExt for RuntimeCore {
    #[inline]
    fn wants_leaf_opacity_slot(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        if let Some(l) = n.looping.as_deref() {
            return matches!(
                l.kind,
                rune_motion::LoopKind::OpacityCycle(_) | rune_motion::LoopKind::Sequence(_)
            );
        }
        if n.live.is_empty() && self.scene.store().active_len() == 0 {
            return false;
        }
        opacity_slot_source(&self.scene, n).is_some()
    }

    fn maybe_open_track_layer(&mut self, info: &CycleLayerOpen) {
        let n = self.tree.node(info.node);
        let Some(source) = opacity_slot_source(&self.scene, n) else { return };
        if self.paint.keep.or_init().cycles.open_cycle.is_some()
            || self.paint.keep.or_init().cycles.open_sequence.is_some()
        {
            self.paint.keep.or_insert().cycles.disqualify_open("a cycle with a nested track");
            return;
        }
        if let Some(ot) = self.paint.keep.or_insert().cycles.open_track.as_mut() {
            if ot.node != info.node { ot.disqualified = true; }
            return;
        }
        if self.reduced_motion || !info.visible || !info.loop_vis || info.blocked_layer
            || self.paint.keep.or_init().cycles.open.is_some() || !self.motion.flying.is_empty()
            || !self.scene.exiting().is_empty() || n.vis.paint_alpha != 1.0
            || n.vis.layer_opacity <= 0.0 || node_blocks_cycle(n)
        {
            return;
        }
        let raw_v = self.scene_get(n.id, rune_motion::prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0);
        if !(raw_v > 0.001 + VIS_MARGIN && raw_v.is_finite() && info.base_own.to_bits() == raw_v.to_bits()) { return; }
        let expected_fill = ((raw_v * n.vis.layer_opacity) * info.pinh_paint_opacity).clamp(0.0, 1.0);
        if self.instances.get(info.layer_start).is_none_or(|q| q.fill[3].to_bits() != expected_fill.to_bits()) { return; }
        let Some(end) = layers::dense_subtree_end(self, info.node) else { return };
        let c = &self.paint.keep.or_init().cycles;
        let counts = [
            c.icons.len(), c.slots.len() + c.sequences.len(), c.rotations.len(), c.slides.len(),
            c.track_slots.len(), self.surfaces.len(), self.paint.materials.len(), self.paint.element_shaders.len(), self.paint.layer_masks.len(), self.paint.layer_motion_blurs.len(), self.paint.layer_scroll_fade_blurs.len(), self.paint.layer_drop_shadows.len(), self.paint.layer_render_effects.len(), self.paint.backdrop_filters.len(), self.paint.effect_backdrops.len(),
        ];
        self.paint.keep.or_insert().cycles.open_track = Some(OpenTrackLayer {
            node: info.node, node_id: n.id, end, layer_start: info.layer_start, source,
            layer_opacity: n.vis.layer_opacity, pinh_paint_opacity: info.pinh_paint_opacity,
            pinh_opacity: info.pinh_opacity, painted_v: raw_v, counts, rect: info.rect, disqualified: false,
        });
    }

    fn maybe_record_leaf_track(&mut self, info: &LeafCycleInfo) {
        // Never record a parent whose children were `.raise()`d / lifted into a separate paint slot.
        if crate::runtime::paint::helpers::tree_has_child(&self.tree, info.node) { return; }
        let n = self.tree.node(info.node);
        let Some(source) = opacity_slot_source(&self.scene, n) else { return };
        if self.paint.keep.or_init().cycles.open_cycle.is_some()
            || self.paint.keep.or_init().cycles.open_sequence.is_some()
        {
            self.paint.keep.or_insert().cycles.disqualify_open("a cycle with a nested track");
            return;
        }
        if let Some(ot) = self.paint.keep.or_insert().cycles.open_track.as_mut() {
            if ot.node != info.node { ot.disqualified = true; }
            return;
        }
        if !info.eligible || self.reduced_motion || self.paint.keep.or_init().cycles.open.is_some()
            || !self.motion.flying.is_empty() || !self.scene.exiting().is_empty()
            || self.paint.node_animated_icon || self.paint.keep.or_init().cycles.icons.len() != info.icon_start
            || n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0 || n.vis.slant != 0.0 || n.vis.has_layer_affine() || presented_press_scale_xy(&self.scene, n, self.node_target(info.node)).is_some() || has_presented_3d(&self.scene, n)
            || !n.vis.shadows.is_empty() || self.motion.has_retreating_shadows(n.id) || n.vis.outline.is_some() || n.vis.has_shape()
            || n.vis.grid.is_some() || n.input.is_some() || node_blocks_cycle(n)
            || n.text_spec().is_some_and(|t| t.positioned().is_some())
        {
            return;
        }
        let raw_v = self.scene_get(n.id, rune_motion::prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0);
        if !(raw_v > 0.001 + VIS_MARGIN && raw_v.is_finite() && info.base_own.to_bits() == raw_v.to_bits()) {
            return;
        }
        let expected_o = (raw_v * info.pinh_paint_opacity).clamp(0.0, 1.0) * info.hairline_alpha;
        if !(info.o > 0.0 && info.o.to_bits() == expected_o.to_bits()) { return; }
        let inst_end = self.instances.len();
        let plain_rect = info.has_area && n.vis.border_width() == 0.0 && info.border_base_a == 0.0
            && inst_end == info.primitive_start + 1 && info.content_start == inst_end
            && {
                let q = &self.instances[info.primitive_start];
                q.kind() == Some(Kind::Rect) && q.params[0] == 0.0
                    && q.params[3].to_bits() == info.o.to_bits()
                    && q.fill.map(f32::to_bits) == info.fill_base.map(|c| (c * info.o).to_bits())
            };
        let kind = if plain_rect {
            SlotKind::Rect { at: info.primitive_start, ink: info.fill_base, ink_opaque: info.fill_base, rect: self.instances[info.primitive_start].rect }
        } else {
            let mut items = Vec::with_capacity(inst_end.saturating_sub(info.primitive_start));
            for idx in info.primitive_start..inst_end {
                let inst = &self.instances[idx];
                let is_box_ring = idx < info.content_start;
                let scale_params_w = is_box_ring || inst.params[0] > 0.0;
                let Some(saved) = SavedInst::from_scaled(idx, inst, info.o, scale_params_w, is_box_ring) else { return };
                items.push(saved);
            }
            SlotKind::Instances(items)
        };
        let o_side_lock = (self.paint.srgb_blend && info.has_area && n.vis.border_width() == 0.0 && info.fill_base[3] >= 1.0)
            .then_some(info.o < 1.0);
        let leaf_alpha = info.has_area.then_some(LeafAlphaGuard {
            fill_base_a: info.fill_base[3], border_base_a: info.border_base_a,
            fill_above: info.fill_base[3] * info.o > 0.0005, border_above: info.border_base_a * info.o > 0.0005,
        });
        let pinh_opacity = if info.base_own > 0.0 { info.base_opacity / info.base_own } else { return };
        if !pinh_opacity.is_finite() { return; }
        let has_rewind_target = n.key.is_some() || n.trace_name.is_some();
        let rewind_exact = !has_rewind_target || pinh_opacity == 1.0;
        self.paint.keep.or_insert().cycles.track_slots.push(OpacityTrackSlot {
            node: info.node, node_id: n.id, end: info.node + 1, source, layer_opacity: 1.0,
            pinh_paint_opacity: info.pinh_paint_opacity, pinh_opacity, hairline_alpha: info.hairline_alpha,
            fold_scale: 1.0, from_folded_layer: false, must_stay_isolated: false,
            o_side_lock, leaf_alpha, hit_scale: pinh_opacity, scales_paint_opacity: true,
            kind, descendants: Vec::new(), invalidated_keep: false, has_rewind_target, rewind_exact,
        });
    }

    #[inline]
    fn has_live_opacity_slots(&self) -> bool {
        self.paint.keep.or_init().cycles.track_slots.iter().any(|s| s.source == OpacitySource::LiveTween)
    }

    fn waiting_work_for_loop_step(&self, allow_live_slots: bool) -> Option<&'static str> {
        match self.waiting_work() {
            Some("a live value") if allow_live_slots => self.waiting_work_after_live(),
            Some("a native surface") if !self.has_pull_video_surface() => self.waiting_work_after_live(),
            other => other,
        }
    }

    fn waiting_work_after_live(&self) -> Option<&'static str> {
        if self.has_pending_after_presented() { Some("an after_presented callback") }
        else if self.text.async_fallbacks_ready() { Some("async system font fallbacks") }
        else if self.has_pull_video_surface() { Some("a native surface") }
        else if self.frame.next_wake_deadline(self.clock).is_some_and(|t| t <= self.clock) { Some("a poll that steps every frame") }
        else if self.reveal_fps() > 0.0 && self.time_scale > 0.0 && self.motion.has_fading_reveals(&self.scene) { Some("a reveal") }
        else { None }
    }

    fn plan_opacity_slots_into(&mut self, wall: f64, t: f64, want_live_tween: bool, plan: &mut OpacityPlan, offset_plan: &mut offset::OffsetPlan) -> Result<(), &'static str> {
        plan.clear(); offset_plan.track_updates.clear(); offset_plan.live_updates.clear();
        let mut lookup = SlotLookup::take(&mut self.paint.keep);
        let res: Result<(), &'static str> = (|| {
            let has_track_src = (self.motion.anim_sources() & AnimSource::TRACKS) != 0;
            let running = self.scene.store().running();
            if self.scene.store().has_pending_sets() { return Err("motion: a track"); }
            if running || has_track_src {
                let (slots, offsets, fill_slots) = { let c = &self.paint.keep.or_init().cycles; (&c.track_slots, &c.offsets, &c.fill_slots) };
                if self.frame.live_size_springs || !self.motion.flying.is_empty() || !self.scene.exiting().is_empty()
                    || (slots.is_empty() && offsets.is_empty() && fill_slots.is_empty())
                { return Err("motion: a track"); }
                let store = self.scene.store();
                let multi = store.active_len() > 1;
                for (node_id, prop_id) in store.active() {
                    if prop_id == rune_motion::prop::OPACITY.id {
                        let idx = lookup.find(0, slots, multi, (0, node_id.0), |s| (s.source == OpacitySource::Track).then_some((0, s.node_id.0))).ok_or("motion: a track")?;
                        let v = store.sample_if_moving_at(node_id, rune_motion::prop::OPACITY, t).ok_or("motion: a track")?.clamp(0.0, 1.0);
                        if !slots[idx].accepts(v) { return Err("motion: a track"); }
                        plan.track_updates.push((idx, v));
                    } else if prop_id == rune_motion::prop::OFFSET.id {
                        let idx = lookup.find(1, offsets, multi, (0, node_id.0), |s| (s.source == offset::OffsetSource::Track).then_some((0, s.node_id.0))).ok_or("motion: a track")?;
                        let raw = store.sample_if_moving_at(node_id, rune_motion::prop::OFFSET, t).ok_or("motion: a track")?;
                        offset_plan.track_updates.push(self.plan_offset_step(idx, [raw.x, raw.y]).ok_or("motion: a track")?);
                    } else if prop_id == crate::runtime::motion::props::P_FILL.id {
                        let idx = lookup.find(2, fill_slots, multi, (0, node_id.0), |s| Some((0, s.node_id.0))).ok_or("motion: a track")?;
                        let fs = &fill_slots[idx];
                        if fs.overlaps_host_dots(self) { return Err("motion: a track"); }
                        let color = store.sample_if_moving_at(node_id, crate::runtime::motion::props::P_FILL, t).ok_or("motion: a track")?;
                        plan.fill_updates.push((idx, fs.plan_color(color, self.paint.srgb_blend).ok_or("motion: a track")?));
                    } else { return Err("motion: a track"); }
                }
                if running && plan.track_updates.is_empty() && offset_plan.track_updates.is_empty() && plan.fill_updates.is_empty() { return Err("motion: a track"); }
            }
            if want_live_tween {
                // Never drain external `live_wake()` publishers (spell-check, LCD pipelines, video,
                // direct `Live::set`, `LiveText`, etc.): refuse whenever the shared atomic is set.
                if self.frame.live.waker().visible_pending() || !self.frame.live.dirty()
                    || self.tree.has_live_pixels || self.tree.has_pixel_aspect || self.frame.live_size_springs
                    || !self.frame.has_live_subscriptions() || !self.motion.flying.is_empty() || !self.scene.exiting().is_empty()
                    || (!self.has_live_opacity_slots() && !self.has_live_offset_slots())
                { return Err("a live value"); }
                let lists = self.node_lists();
                let (slots, offsets) = { let c = &self.paint.keep.or_init().cycles; (&c.track_slots, &c.offsets) };
                let live_multi = lists.live.len() > 1;
                for &i in &lists.live {
                    let node = self.tree.node(i);
                    if let Some(lt) = node.text().and_then(|t| t.cold.live.as_ref())
                        && lt.is_dirty(node.cold.get().and_then(|c| c.live_text_seen))
                        && !crate::runtime::selectable::freeze::has_frozen_live_node(&self.edit.selectable.frozen_texts, node)
                    { return Err("a live value"); }
                    if node.vis.cold.get().and_then(|vc| vc.shader.as_ref()).is_some_and(|sh| sh.live_sources().next().is_some()) {
                        return Err("a live value");
                    }
                    let multi = live_multi || node.live.len() > 2;
                    for bound in &node.live {
                        let (op, active) = bound.peek_read(&self.frame.live_clock, wall);
                        if op.is_none() && !active { continue; }
                        let (is_opacity, is_offset) = (bound.property == Property::Opacity, bound.property == Property::Offset);
                        if !self.scene_contains(node.id) || (!is_opacity && !is_offset)
                            || !bound.is_tween() || bound.enter.is_some() || bound.leave.is_some() || bound.seen.is_none() || !active
                        { return Err("a live value"); }
                        plan.any_live_active = true;
                        if is_opacity {
                            let idx = lookup.find(3, slots, multi, (i, 0), |s| (s.source == OpacitySource::LiveTween).then_some((s.node, 0))).ok_or("a live value")?;
                            if let Some(op) = op {
                                let v = decode_opacity_op(op);
                                if !slots[idx].accepts(v) { return Err("a live value"); }
                                plan.live_updates.push((idx, v));
                            }
                        } else {
                            let idx = lookup.find(4, offsets, multi, (i, 0), |s| (s.source == offset::OffsetSource::LiveTween).then_some((s.node, 0))).ok_or("a live value")?;
                            if let Some(op) = op {
                                let off = offset::decode_offset_op(op);
                                offset_plan.live_updates.push(self.plan_offset_step(idx, off).ok_or("a live value")?);
                            }
                        }
                    }
                }
                if !plan.any_live_active { return Err("a live value"); }
                plan.touched_live_lane = true;
            }
            if (!plan.track_updates.is_empty() || !plan.live_updates.is_empty()) && self.tree.has_drawn_layout() {
                let lists = self.node_lists();
                let keep = self.paint.keep.or_init();
                let (dense, slots) = (keep.cur_dense_preorder, &keep.cycles.track_slots);
                if !lists.on_visible.is_empty() {
                    for &(idx, _) in plan.track_updates.iter().chain(&plan.live_updates) {
                        let s = &slots[idx];
                        if layers::list_has_in_range(&lists.on_visible, dense, s.node, s.end) {
                            return Err(if s.source == OpacitySource::LiveTween { "a live value" } else { "motion: a track" });
                        }
                    }
                }
            }
            if (!plan.track_updates.is_empty() || !plan.live_updates.is_empty()) && self.motion.rewind_recording() {
                let slots = &self.paint.keep.or_init().cycles.track_slots;
                for &(idx, _) in plan.track_updates.iter().chain(&plan.live_updates) {
                    if slots[idx].has_rewind_target && !slots[idx].rewind_exact { return Err("rewind: keyed opacity"); }
                }
            }
            Ok(())
        })();
        lookup.restore(&mut self.paint.keep);
        res
    }

    fn predict_opacity_plan(&self, plan: &OpacityPlan, predicted: &mut [Instance]) {
        let c = &self.paint.keep.or_init().cycles;
        for &(idx, v) in plan.track_updates.iter().chain(&plan.live_updates) {
            c.track_slots[idx].apply(v, predicted);
        }
        for &(idx, fill) in &plan.fill_updates {
            predicted[c.fill_slots[idx].at].fill = fill;
        }
    }

    fn apply_opacity_plan(&mut self, plan: &OpacityPlan, offset_plan: &offset::OffsetPlan, wall: f64, patched: &mut Vec<u32>) {
        let mut applied_live = false;
        let mut offset_commits: Vec<offset::OffsetStep> = Vec::new();
        if plan.touched_live_lane {
            // Never call `take_live_wake()`: leave the shared external `Wake` atomic untouched.
            let began = self.frame.live.latch_begin(false, self.frame.has_live_subscriptions());
            let mut active_now = plan.any_live_active;
            let mut need_rearm = false;
            for &(idx, _) in &plan.live_updates {
                if self.frame.live.waker().visible_pending() {
                    need_rearm = true;
                    break;
                }
                let (node_idx, node_id) = {
                    let s = &self.paint.keep.or_init().cycles.track_slots[idx];
                    (s.node, s.node_id)
                };
                let mut v_commit = None;
                if let Some(rare) = self.tree.node_mut(node_idx).cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                    for bound in &mut rare.live {
                        if bound.property == Property::Opacity && bound.is_tween() && bound.enter.is_none() && bound.leave.is_none() {
                            let prev_seen = bound.seen;
                            let (op, act) = bound.read(&self.frame.live_clock, wall);
                            if let Some(op) = op {
                                let v_actual = decode_opacity_op(op);
                                if act && self.paint.keep.or_init().cycles.track_slots[idx].accepts(v_actual) {
                                    v_commit = Some(v_actual);
                                    active_now = true;
                                } else {
                                    // Do not apply an unaccepted/finishing value: restore `seen`
                                    // and re-arm strictly after `latch_end` so the next frame
                                    // takes an ordinary paint cleanly.
                                    bound.seen = prev_seen;
                                    need_rearm = true;
                                }
                            } else if act {
                                active_now = true;
                            } else {
                                need_rearm = true;
                            }
                            break;
                        }
                    }
                }
                if let Some(v_apply) = v_commit {
                    self.scene_set_at(node_idx, node_id, rune_motion::prop::OPACITY, v_apply);
                    self.apply_single_opacity_slot(idx, v_apply, patched);
                    applied_live = true;
                }
            }
            for &step in &offset_plan.live_updates {
                if self.frame.live.waker().visible_pending() { need_rearm = true; break; }
                let (node_idx, node_id) = {
                    let s = &self.paint.keep.or_init().cycles.offsets[step.slot_idx];
                    (s.node, s.node_id)
                };
                let mut commit = false;
                if let Some(rare) = self.tree.node_mut(node_idx).cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                    for bound in &mut rare.live {
                        if bound.property == Property::Offset && bound.is_tween() && bound.enter.is_none() && bound.leave.is_none() {
                            let prev_seen = bound.seen;
                            let (op, act) = bound.read(&self.frame.live_clock, wall);
                            if let Some(op) = op {
                                if act && offset::decode_offset_op(op).map(f32::to_bits) == step.next_off.map(f32::to_bits) {
                                    commit = true;
                                    active_now = true;
                                } else {
                                    bound.seen = prev_seen;
                                    need_rearm = true;
                                }
                            } else if act { active_now = true; } else { need_rearm = true; }
                            break;
                        }
                    }
                }
                if commit {
                    self.scene_snap_at(node_idx, node_id, rune_motion::prop::OFFSET, rune_motion::Vec2::new(step.next_off[0], step.next_off[1]));
                    offset_commits.push(step);
                    applied_live = true;
                }
            }
            if self.frame.live.waker().visible_pending() {
                need_rearm = true;
            }
            let keep_live = active_now || need_rearm;
            let still_live = if began { self.frame.live.latch_end(keep_live) } else { keep_live };
            if need_rearm {
                self.frame.live.set();
            }
            let mut sources = self.motion.anim_sources() & !AnimSource::LIVE;
            if still_live || need_rearm { sources |= AnimSource::LIVE; }
            self.motion.set_anim_sources(sources);
        }
        let has_offset_tracks = !offset_plan.track_updates.is_empty();
        let has_fill_tracks = !plan.fill_updates.is_empty();
        if !plan.track_updates.is_empty() || has_offset_tracks || has_fill_tracks || applied_live {
            let _exited_empty = self.scene.frame().exited.is_empty();
            debug_assert!(_exited_empty, "loop_step must never retire exiting nodes");
            self.paint.record_moved(self.scene.paint_changed().iter().copied());
            crate::runtime::hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        }
        for &(idx, v) in &plan.track_updates {
            let id = self.paint.keep.or_init().cycles.track_slots[idx].node_id;
            let actual = self.scene_get(id, rune_motion::prop::OPACITY).map_or(v, |x| x.clamp(0.0, 1.0));
            debug_assert_eq!(actual.to_bits(), v.to_bits(), "sample_if_moving_at must match tick bit-for-bit");
            self.apply_single_opacity_slot(idx, actual, patched);
        }
        for &(idx, fill) in &plan.fill_updates {
            #[cfg(debug_assertions)]
            {
                let fs = &self.paint.keep.or_init().cycles.fill_slots[idx];
                if let Some(actual) = self.scene_get(fs.node_id, crate::runtime::motion::props::P_FILL)
                    && let Some(expected) = fs.plan_color(actual, self.paint.srgb_blend)
                {
                    debug_assert_eq!(expected.map(f32::to_bits), fill.map(f32::to_bits), "sample_if_moving_at must match tick bit-for-bit");
                }
            }
            fill::apply_single(self, idx, fill, patched, true);
        }
        for step in offset_commits { self.apply_single_offset_slot(step, patched); }
        for &step in &offset_plan.track_updates {
            #[cfg(debug_assertions)]
            {
                let id = self.paint.keep.or_init().cycles.offsets[step.slot_idx].node_id;
                let actual = self.scene_get(id, rune_motion::prop::OFFSET).map_or(step.next_off, |v| [v.x, v.y]);
                debug_assert_eq!(actual.map(f32::to_bits), step.next_off.map(f32::to_bits), "sample_if_moving_at must match tick bit-for-bit");
            }
            self.apply_single_offset_slot(step, patched);
        }
        if !plan.track_updates.is_empty() || has_offset_tracks || has_fill_tracks || plan.touched_live_lane {
            let mut sources = self.motion.anim_sources();
            if self.scene.store().running() && self.scene.store().waiting_until().is_none() {
                sources |= AnimSource::TRACKS;
            } else {
                sources &= !AnimSource::TRACKS;
            }
            self.motion.set_anim_sources(sources);
            self.animating = sources != 0 && self.time_scale > 0.0;
        }
    }

    fn apply_single_opacity_slot(&mut self, idx: usize, v: f32, patched: &mut Vec<u32>) {
        let s = &mut self.paint.keep.or_insert().cycles.track_slots[idx];
        s.apply(v, &mut self.instances);
        s.push_indices(patched);
        let (node, end, pinh_op, scales_po, pinh_po, hit_sc) =
            (s.node, s.end, s.pinh_opacity, s.scales_paint_opacity, s.pinh_paint_opacity, s.hit_scale);
        let need_inval = !s.invalidated_keep;
        s.invalidated_keep = true;
        self.paint.inh_scratch[node].opacity = (v * pinh_op).clamp(0.0, 1.0);
        self.paint.update_inh_mod_at_anim(node, |m| {
            if scales_po { m.paint_opacity = (v * pinh_po).clamp(0.0, 1.0); }
            m.hit_opacity = (v * hit_sc).clamp(0.0, 1.0);
        });
        let desc_len = self.paint.keep.or_init().cycles.track_slots[idx].descendants.len();
        for di in 0..desc_len {
            let (child, op_scale, hit_scale, _) = self.paint.keep.or_init().cycles.track_slots[idx].descendants[di];
            self.paint.inh_scratch[child].opacity = (v * op_scale).clamp(0.0, 1.0);
            self.paint.update_inh_mod_at_anim(child, |m| m.hit_opacity = (v * hit_scale).clamp(0.0, 1.0));
        }
        if need_inval { invalidate_keep_chain(&self.tree, &mut self.paint.keep.or_insert().recs, node, end); }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleFastCoreExt {
    fn wants_leaf_opacity_slot(&self, i: usize) -> bool;
    fn maybe_open_track_layer(&mut self, info: &CycleLayerOpen);
    fn maybe_record_leaf_track(&mut self, info: &LeafCycleInfo);
    fn has_live_opacity_slots(&self) -> bool;
    fn waiting_work_for_loop_step(&self, allow_live_slots: bool) -> Option<&'static str>;
    fn waiting_work_after_live(&self) -> Option<&'static str>;
    fn plan_opacity_slots_into(&mut self, wall: f64, t: f64, want_live_tween: bool, plan: &mut OpacityPlan, offset_plan: &mut offset::OffsetPlan) -> Result<(), &'static str>;
    fn predict_opacity_plan(&self, plan: &OpacityPlan, predicted: &mut [Instance]);
    fn apply_opacity_plan(&mut self, plan: &OpacityPlan, offset_plan: &offset::OffsetPlan, wall: f64, patched: &mut Vec<u32>);
    fn apply_single_opacity_slot(&mut self, idx: usize, v: f32, patched: &mut Vec<u32>);
}
