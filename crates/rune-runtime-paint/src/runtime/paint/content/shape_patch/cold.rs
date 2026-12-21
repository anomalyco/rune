//! Outlined `#[cold] #[inline(never)]` helpers for `content::shape_patch`:
//! `PaintFastState` rest/release/accounting, staged-shape spare recycling, versioned-slot
//! finalization and pruning, and `plan_loop_shape_splices_impl` validation/emission/abort paths.

#![forbid(unsafe_code)]

use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::retained::latch::PaintStateRetainedLatchExt;
use crate::runtime::paint::state::PaintState;
use super::*;

/// Maximum `Shape::ops` capacity retained per node in `PaintFastState::staged_shape_spares`
/// (~768 KiB at `size_of::<Op>() == 48`) so oversized one-off paths do not stay pinned.
const MAX_STAGED_SHAPE_SPARE_OPS: usize = 16_384;

pub(super) struct PlanCtx {
    pub(super) mode: crate::el::PassiveShapeMode, pub(super) s: f32, pub(super) scale_bits: u32,
    pub(super) srgb: bool, pub(super) retained_active: bool, pub(super) base_len: usize, pub(super) inst_len: usize,
}

pub(super) struct PlanBufs {
    pub(super) scratch: Vec<Instance>, pub(super) spares: HashMap<NodeId, std::rc::Rc<crate::Shape>>,
}

impl PaintFastState {
    #[cold] #[inline(never)]
    pub(super) fn rest_cold(&mut self, idle_rest: bool, tree: &types::TreeState) {
        if idle_rest { self.idle_stamp = None; }
        self.upload_prefix.invalidate();
        self.pending_shape_slot = None;
        self.shape_slots.retain(|id, _| tree.node_index.contains_key(id));
        self.painted_revs.retain(|id, _| tree.node_index.contains_key(id));
        self.staged_shape_spares.clear();
        crate::runtime::rest::shrink_map(&mut self.staged_shape_spares, 0);
        crate::runtime::rest::shrink_clear(&mut self.splice_scratch, 32);
        if self.idle_stamp.is_some() && self.headless_geom_only {
            crate::runtime::rest::shrink_vec(&mut self.headless_pixels, 16);
            crate::runtime::rest::shrink_vec(&mut self.headless_shape_revs, 16);
        } else {
            crate::runtime::rest::shrink_clear(&mut self.headless_pixels, 16);
            crate::runtime::rest::shrink_clear(&mut self.headless_shape_revs, 16);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn release_hidden_cold(&mut self) {
        self.idle_stamp = None; self.upload_prefix.invalidate(); self.pending_shape_slot = None;
        self.shape_slots = HashMap::default(); self.painted_revs = HashMap::default();
        self.staged_shape_spares = HashMap::default(); self.splice_scratch = Vec::new();
        self.headless_pixels = Vec::new(); self.headless_shape_revs = Vec::new();
    }

    #[cold] #[inline(never)]
    pub(super) fn retained_bytes_cold(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let spare_shapes = self.staged_shape_spares.values().fold(0usize, |acc, rc| {
            acc.saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of::<crate::Shape>())
                .saturating_add(rc.retained_bytes())
        });
        self.shape_slots.capacity().saturating_mul(std::mem::size_of::<(NodeId, VersionedShapeSlot)>() + 1)
            .saturating_add(self.painted_revs.capacity().saturating_mul(std::mem::size_of::<(NodeId, (u32, u64))>() + 1))
            .saturating_add(self.staged_shape_spares.capacity().saturating_mul(std::mem::size_of::<(NodeId, std::rc::Rc<crate::Shape>)>() + 1))
            .saturating_add(spare_shapes)
            .saturating_add(self.splice_scratch.capacity().saturating_mul(std::mem::size_of::<Instance>()))
    }
}

/// Clears `rc` and returns it only when uniquely owned (no other strong or weak references)
/// with a non-empty, bounded `ops` buffer worth recycling on the next staged resolve.
#[cold] #[inline(never)]
pub(super) fn take_recyclable_shape_spare(mut rc: std::rc::Rc<crate::Shape>) -> Option<std::rc::Rc<crate::Shape>> {
    let sh = std::rc::Rc::get_mut(&mut rc)?;
    sh.clear();
    let cap = sh.ops.capacity();
    (cap > 0 && cap <= MAX_STAGED_SHAPE_SPARE_OPS).then_some(rc)
}

#[cold] #[inline(never)]
fn recycle_staged_shape(spares: &mut HashMap<NodeId, std::rc::Rc<crate::Shape>>, node_id: NodeId, shape: Option<std::rc::Rc<crate::Shape>>) {
    if let Some(rc) = shape.and_then(take_recyclable_shape_spare) { spares.insert(node_id, rc); }
}

#[cold] #[inline(never)]
pub(super) fn finish_versioned_shape_slot_cold(
    rt: &mut RuntimeCore, i: usize, pending: Option<PendingShapeSlot>,
    post: ShapePostArgs, (isolate, own_faded, in_open_layer): (bool, bool, bool),
) {
    let n = rt.tree.node(i);
    let (node_id, node_epoch, layer_opacity, has_loop) =
        (n.id, n.epoch, n.vis.layer_opacity, n.looping.is_some());
    if rt.paint.keep.or_init().in_lifted {
        if let Some(fast) = rt.paint.fast.get_mut() { fast.shape_slots.remove(&node_id); }
        return;
    }
    let Some((rec_inst0, rec_inh)) = rt.paint.keep.or_init().recording_header(i) else {
        if let Some(fast) = rt.paint.fast.get_mut() { fast.shape_slots.remove(&node_id); }
        return;
    };
    let in_open_cycle = rt.paint.keep.or_init().cycles.has_open_cycle();
    let in_retained_capture = rt.paint.is_capturing_retained();
    let isolate_sensitive = isolate || own_faded || layer_opacity < 1.0 || has_loop;
    let slot = match pending.filter(|p| p.node_idx == i && p.node_id == node_id) {
        Some(p) if p.abs_inst[0] >= rec_inst0 && p.abs_inst[1] >= p.abs_inst[0] => VersionedShapeSlot {
            epoch: node_epoch, inh: rec_inh, scale_bits: rt.env.scale.to_bits(),
            srgb: rt.paint.srgb_blend, painted: true,
            rel_inst: [p.abs_inst[0] - rec_inst0, p.abs_inst[1] - rec_inst0],
            had_overlaps: p.had_overlaps, isolate_sensitive, in_open_layer,
            in_open_cycle, in_retained_capture, emit: p.emit, post,
        },
        _ => VersionedShapeSlot {
            epoch: node_epoch, inh: rec_inh, scale_bits: rt.env.scale.to_bits(),
            srgb: rt.paint.srgb_blend, painted: false, rel_inst: [0, 0],
            had_overlaps: false, isolate_sensitive, in_open_layer,
            in_open_cycle, in_retained_capture,
            emit: ShapeEmitArgs::default(), post: ShapePostArgs::default(),
        },
    };
    rt.paint.fast.or_insert().shape_slots.insert(node_id, slot);
}

#[cold] #[inline(never)]
pub(super) fn prune_versioned_shape_slots(rt: &mut RuntimeCore) {
    if !rt.tree.has_versioned_shapes() {
        if let Some(fast) = rt.paint.fast.get_mut() {
            fast.shape_slots.clear(); fast.painted_revs.clear(); fast.staged_shape_spares.clear();
        }
        return;
    }
    let tree = &rt.tree;
    let is_mounted_versioned = |id: &NodeId| {
        tree.node_index.get(id).and_then(|&i| tree.get_node(i)).and_then(|n| n.vis.cold.get())
            .and_then(|vc| vc.shape_builder.as_ref()).is_some_and(|sb| sb.is_versioned())
    };
    if let Some(fast) = rt.paint.fast.get_mut() {
        fast.shape_slots.retain(|id, _| is_mounted_versioned(id));
        fast.painted_revs.retain(|id, _| is_mounted_versioned(id));
        fast.staged_shape_spares.retain(|id, _| is_mounted_versioned(id));
    }
}

#[cold] #[inline(never)]
pub(super) fn retained_base_len(paint: &PaintState, track_marks: bool) -> Option<usize> {
    let bridge = paint.present.as_deref()?;
    if track_marks && bridge.base_marks.as_ref().is_none_or(|m| m.len() != bridge.base_instances.len()) { return None; }
    Some(bridge.base_instances.len())
}

#[cold] #[inline(never)]
pub(super) fn take_plan_buffers(paint: &mut PaintState) -> PlanBufs {
    let (mut scratch, spares) = match paint.fast.get_mut() {
        Some(fast) => (std::mem::take(&mut fast.splice_scratch), std::mem::take(&mut fast.staged_shape_spares)),
        None => (Vec::new(), HashMap::default()),
    };
    scratch.clear();
    PlanBufs { scratch, spares }
}

#[cold] #[inline(never)]
fn resolve_retained_range(paint: &PaintState, base_start: usize, base_end: usize, old_len: usize, inst_len: usize) -> Option<(usize, usize)> {
    let bridge = paint.present.as_deref()?;
    if old_len == 0 { return Some((0, 0)); }
    if !bridge.shifts.range_is_contiguous(base_start, base_end) { return None; }
    let cs = bridge.shifts.offset_for(base_start as u32) as usize;
    let ce = cs.saturating_add(old_len);
    (ce <= inst_len).then_some((cs, ce))
}

#[cold] #[inline(never)]
pub(super) fn plan_dirty_shape_node(
    rt: &RuntimeCore, i: usize, n: &Node, sb: &crate::el::ShapeBuilder, ctx: &PlanCtx, bufs: &mut PlanBufs,
) -> Option<LoopShapePatch> {
    let (rec_id, rec_end, rec_inst, rec_inh, rec_keep) = rt.paint.keep.or_init().leaf_splice_info(i)?;
    let &slot = rt.paint.fast.get().and_then(|fast| fast.shape_slots.get(&n.id))?;
    let inh = rt.paint.inh_scratch.get(i).copied()?;
    let in_cached_subtree = rt.tree.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(true);
    // `slot.in_open_layer` is safe for zero-shift overwrites: turned, blurred, cached,
    // retained, open-cycle, and self-isolated layers are rejected in this condition,
    // folded ancestor layers clear `rec_keep` via `unmark_after`, `slot.emit`/`slot.post`
    // replay exact post-layer clip/fade/rounded/`layer_round`, and `arm_loop_inline` /
    // `prepare_ui` re-render plain touched layer scopes (or fall back to `Damage::plan`
    // for shader/mask/motion-blur/scroll-fade-blur scopes).
    if rec_id != n.id || rec_end as usize != i + 1 || !slot.painted || !rec_keep
        || slot.epoch != n.epoch || slot.inh != rec_inh || slot.scale_bits != ctx.scale_bits
        || slot.srgb != ctx.srgb || slot.in_open_cycle
        || slot.in_retained_capture || slot.isolate_sensitive
        || slot.emit.direct_turn.is_some() || !slot.emit.cover_is_none
        || rt.paint.inh_mod_of(&inh).turn != 0 || inh.in_cache() || inh.skip_paint() || inh.anchor_hidden()
        || rt.paint.inh_cold_of(&inh).blur != 0.0 || in_cached_subtree
        || !rt.scene.presented(n.id).is_some_and(|p| p.draw.to_bits() == slot.emit.draw.to_bits())
        || rt.scene.get(n.id, P_TRIM) != slot.emit.trim
    {
        return None;
    }
    let base_start = rec_inst[0].checked_add(slot.rel_inst[0])? as usize;
    let base_end = rec_inst[0].checked_add(slot.rel_inst[1])? as usize;
    if base_start > base_end || base_end > rec_inst[1] as usize || rec_inst[1] as usize > ctx.base_len { return None; }
    let old_len = base_end - base_start;
    let (abs_start, abs_end) = if ctx.retained_active {
        resolve_retained_range(&rt.paint, base_start, base_end, old_len, ctx.inst_len)?
    } else { (base_start, base_end) };
    if rt.paint.spatial.cur_sid_of(i) != 0
        || rt.paint.keep.or_init().cycles.shape_conflicts_with_step_slots(i, abs_start, abs_end)
    { return None; }
    let base_insts = if ctx.retained_active {
        rt.paint.present.as_deref().map_or(rt.instances.as_slice(), |b| b.base_instances.as_slice())
    } else {
        rt.instances.as_slice()
    };
    // Reject a lone primitive directly wrapped by `KIND_LAYER..KIND_LAYER_END` because
    // `apply_rounded_clip_to_instance` (`residual_clip_radii`) can flip `inst.fade[3]`
    // between zero and non-zero, changing `end_layer`'s `primitives == 1` fold decision.
    // Multi-primitive (`old_len >= 2`) layers never fold on `delta == 0`.
    let wrapped_single_in_layer = old_len == 1
        && base_start > 0
        && base_insts.get(base_start - 1).is_some_and(|q| q.kind() == Some(crate::render::Kind::Layer))
        && base_insts.get(base_end).is_some_and(|q| q.kind() == Some(crate::render::Kind::LayerEnd));
    if wrapped_single_in_layer { return None; }
    let spare = bufs.spares.remove(&n.id);
    let (spliced_rev, new_shape) = sb.resolve_staged_into(slot.emit.shape_size, ctx.s, ctx.mode, spare);
    if new_shape.as_deref().is_some_and(shape_uses_outlines) { recycle_staged_shape(&mut bufs.spares, n.id, new_shape); return None; }
    let new_overlaps = new_shape.as_deref().is_some_and(crate::Shape::overlaps);
    let scratch_start = bufs.scratch.len();
    let shape_flags = new_shape.as_deref().map_or_else(Default::default, |shape| {
        emit_shape_instances(&mut bufs.scratch, shape, &slot.emit, ctx.s, ctx.srgb, None)
    });
    let scratch_end = bufs.scratch.len();
    let has_outline_glyph = bufs.scratch[scratch_start..scratch_end].iter()
        .any(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.radii[3] > 0.0);
    if has_outline_glyph || scratch_end - scratch_start != old_len { recycle_staged_shape(&mut bufs.spares, n.id, new_shape); return None; }
    apply_shape_post(&mut bufs.scratch[scratch_start..scratch_end], &slot.post, ctx.srgb);
    if slice_overlaps_host_dot_cycles(&bufs.scratch[scratch_start..scratch_end], rt.paint.host_dot_cycles())
        || slice_overlaps_host_carets(&bufs.scratch[scratch_start..scratch_end], rt.paint.host_carets())
    { recycle_staged_shape(&mut bufs.spares, n.id, new_shape); return None; }
    Some(LoopShapePatch {
        node_idx: i, node_id: n.id, node_epoch: n.epoch, rev: spliced_rev,
        shape_size: slot.emit.shape_size, staged_shape: new_shape, new_overlaps,
        shape_flags, abs_start, abs_end, scratch_start, scratch_end, mark: slot.post.mark,
    })
}

#[cold] #[inline(never)]
pub(super) fn abort_loop_shape_plan(paint: &mut PaintState, patches: Vec<LoopShapePatch>, mut bufs: PlanBufs) -> &'static str {
    for p in patches { recycle_staged_shape(&mut bufs.spares, p.node_id, p.staged_shape); }
    bufs.scratch.clear();
    if bufs.scratch.capacity() > 0 || bufs.spares.capacity() > 0 {
        let fast = paint.fast.or_insert();
        if bufs.scratch.capacity() > 0 { fast.splice_scratch = bufs.scratch; }
        if bufs.spares.capacity() > 0 { fast.staged_shape_spares = bufs.spares; }
    }
    "versioned shape changed"
}

#[cold] #[inline(never)]
pub(super) fn predict_loop_shape_splices(rt: &mut RuntimeCore, mut plan: LoopShapePlan, predicted: &mut [Instance]) {
    for p in plan.patches {
        let new_slice = &plan.scratch[p.scratch_start..p.scratch_end];
        if !new_slice.is_empty() { predicted[p.abs_start..p.abs_end].copy_from_slice(new_slice); }
        if let Some(rc) = p.staged_shape.and_then(take_recyclable_shape_spare) {
            rt.paint.fast.or_insert().staged_shape_spares.insert(p.node_id, rc);
        }
    }
    plan.scratch.clear();
    if plan.scratch.capacity() > 0 { rt.paint.fast.or_insert().splice_scratch = plan.scratch; }
}
