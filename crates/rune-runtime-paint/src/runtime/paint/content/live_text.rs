//! In-place instance splicing for fixed-box (zero-layout) `El::live_text` and non-reflowing
//! `El::live_text_reflow` updates.
//!
//! When a quiet ordinary frame wakes solely because one or more present, fixed-box `LiveText`
//! nodes changed without triggering layout reflow, inline-box placement, or any other visual
//! `Live` binding, this module re-emits only the dirty text leaves through
//! [`super::text::paint_leaf_text_with`] and splices their replacement glyph instances directly
//! into `RuntimeCore::instances`, bypassing `RuntimeCore::build` and its O(N) `PaintKeep` scan.
//!
//! Same-length updates (such as tabular-digit counters) overwrite in place with zero offset
//! shifting in O(dirty glyphs + depth). Length-changing updates reuse the side-table and
//! `PaintKeep` record shifting helpers from [`super::shape_patch::splice`].
//!
//! `PaintRec::epoch` is intentionally left at the last full-build epoch (`slot.rec_epoch`) while
//! `Node::epoch` advances in `latch_live`. Consecutive `LiveText` splices still match
//! `slot.rec_epoch == rec.epoch`, and the next full `build()` repaints only the spliced leaf (so
//! its recorded `RANGE_GLYPHS` count, `k.pages` texel totals, and `text_elided` flag stay exact
//! under `PaintKeep` strict verification) while copying every unchanged sibling from its shifted
//! range.
//!
//! Any glyph-atlas reset/eviction, new overflow page, capacity miss, outline glyph, font-epoch
//! change, size/reflow change, rounded-clip isolation transition, mixed `truncate_fade`, layer,
//! cache, rotation, blur, color filter, selection/mark, or unsupported text effect fails closed
//! cleanly to an ordinary `RuntimeCore::build()` without mutating `RuntimeCore::instances`.

#![forbid(unsafe_code)]

use std::iter::repeat_n;

use crate::render::Kind;
use crate::runtime::paint::keep as retained_keep;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::shape_patch::splice::{
    shift_keep_recs_nonempty, shift_splice_tables, shift_u32, splits_dot_cycle,
};
use super::shape_patch::{slice_overlaps_host_carets, slice_overlaps_host_dot_cycles};
use super::*;

/// Post-paint clip, fade, rounded-clip, and marker arguments captured in `finish_node_paint`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct LiveTextPost {
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_paint_exact: [f32; 4],
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub rounded: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub mark: u32,
}

/// In-flight capture recorded by `paint_content` and finalized by `finish_node_paint`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PendingLiveText {
    node_idx: usize,
    node_id: NodeId,
    abs_inst: [u32; 2],
    leaf_box: LeafBox,
    group: f32,
}

/// Cached slot descriptor for a fixed-box `El::live_text` leaf node.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct LiveTextSlot {
    /// `PaintRec::epoch` from the full `build()` that recorded this slot (kept fixed across
    /// in-place splices so the next full `build()` refreshes `glyphs` and `pages`).
    rec_epoch: u32,
    own: u64,
    inh: u64,
    scale_bits: u32,
    srgb: bool,
    emit_key: u64,
    drawn_bits: [u32; 4],
    presented_hash: u64,
    rel_inst: [u32; 2],
    leaf_box: LeafBox,
    group: f32,
    post: LiveTextPost,
}

struct PreparedTextSplice {
    node_idx: usize,
    node_id: NodeId,
    abs_start: usize,
    abs_end: usize,
    scratch_start: usize,
    scratch_end: usize,
    mark: u32,
}

#[inline]
fn can_record_pending(rt: &RuntimeCore) -> bool {
    !rt.paint.is_snapshot()
        && !rt.paint.fast.get().is_some_and(|f| f.isolated_scale_ratio.is_some())
        && rt.paint.keep.get().is_some_and(|k| k.recording && !k.in_lifted && !k.cycles.has_open_cycle())
}

#[inline]
fn is_plain_atlas_glyphs(slice: &[Instance]) -> bool {
    slice.iter().all(|q| q.kind() == Some(Kind::Glyph) && q.radii[3] == 0.0)
}

#[inline]
fn live_text_node_eligible(rt: &RuntimeCore, i: usize) -> bool {
    let Some(n) = rt.tree.get_node(i) else { return false };
    if n.geom_flags.is_exiting()
        || n.input.is_some() || n.ime_cursor() || n.vis.icon.is_some() || n.vis.grid.is_some()
        || n.material.is_some() || n.looping.is_some() || n.vis_flags.raise()
        || n.above.is_some() || n.matched.is_some() || n.collapsing()
        || n.vis.layer_opacity < 1.0 || n.vis.glide_wrap || n.calibrate_baseline()
        || n.vis.cold.get().is_some_and(|vc| vc.shape_builder.is_some())
        || n.vis.cold.rare_extra_get().is_some_and(|e| e.dot_cycle.is_some())
        || !retained_keep::scan::static_ok(n)
    {
        return false;
    }
    let Some(spec) = n.text() else { return false };
    if !matches!(n.text_layout(), Some(TextLayout::Single(_))) { return false; }
    let tc = &spec.cold;
    if tc.live.is_none()
        || !spec.spans.is_empty() || spec.has_glyph_effects() || spec.has_text_gradient()
        || spec.has_text_path() || spec.positioned().is_some() || spec.redacted
        || !tc.inline_boxes.is_empty() || !tc.pills.is_empty() || !tc.highlights.is_empty()
        || !tc.links.is_empty() || !tc.helps.is_empty() || !tc.span_hovers.is_empty()
        || !tc.line_widgets.is_empty() || tc.advance_in.is_some()
        || tc.ellipsis_el.is_some() || tc.on_hover_offset.is_some()
        || (spec.selectable && rt.edit.selectable.phase.selection().is_some())
    {
        return false;
    }
    let id = n.id;
    rt.motion.reveal_fade(id).is_none()
        && !rt.motion.wrap_glides.contains_key(&id)
        && !rt.text.is_landing_text(id.0)
}

#[inline]
fn rounded_text_clip_status(
    rt: &RuntimeCore, i: usize, post: &LiveTextPost, mask: [f32; 4], radii: [f32; 4],
) -> (bool, bool) {
    let text_clip = rt.text_clip(i, (post.r, post.r_paint_exact), post.sc, post.clip);
    let trunc_clip = text_clip
        .is_none()
        .then(|| rt.truncate_clip(i, (post.r, post.r_paint_exact), post.sc, post.clip))
        .flatten();
    let clear = if let Some(tc) = text_clip.map(|(tc, ..)| tc).or(trunc_clip) {
        tc == post.clip
            || inside_rounded(rt.text_ink_bounds(i, (post.r, post.r_paint_exact), post.sc, tc), mask, radii)
    } else {
        false
    };
    (clear, (text_clip.is_some() || trunc_clip.is_some()) && !clear)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_record_pending_live_text(
    rt: &mut RuntimeCore, i: usize, b: &LeafBox, group: f32, text_start: Option<usize>,
    lfx_empty: bool, missed_before: u64, sel_ranges: super::SelRanges<'_>,
    mark_ranges: &[(usize, usize, usize)],
) {
    let Some(ts) = text_start.filter(|_| can_record_pending(rt)) else { return };
    let end = rt.instances.len();
    if ts > end || !lfx_empty || rt.text.atlas.missed() != missed_before
        || sel_ranges.range_in(i).is_some() || mark_ranges.iter().any(|&(ni, _, _)| ni == i)
        || b.cover.is_some() || b.scale_motion != ScaleMotion::Still || b.moving_to_one
        || b.gliding || b.pos_gliding || b.rigid_gliding[0] || b.rigid_gliding[1]
        || b.rotated || b.direct_turn.is_some() || b.press_to.is_some() || b.loop_value.is_some()
        || !b.loop_vis || b.ca_caret_eligible || (!b.snaps && rt.text.outline_gliding())
        || !is_plain_atlas_glyphs(&rt.instances[ts..end]) || !live_text_node_eligible(rt, i)
    {
        return;
    }
    let node_id = rt.tree.node(i).id;
    rt.paint.fast.or_insert().pending_live_text = Some(PendingLiveText {
        node_idx: i, node_id, abs_inst: [ts as u32, end as u32], leaf_box: *b, group,
    });
}

#[cold]
#[inline(never)]
fn finish_live_text_slot_cold(rt: &mut RuntimeCore, i: usize, ok: bool, post: LiveTextPost) {
    let pending = rt.paint.fast.get_mut().and_then(|fast| fast.pending_live_text.take());
    if rt.paint.is_snapshot() || rt.paint.fast.get().is_some_and(|f| f.isolated_scale_ratio.is_some()) {
        return;
    }
    let node_id = rt.tree.node(i).id;
    let remove = |rt: &mut RuntimeCore| {
        if let Some(fast) = rt.paint.fast.get_mut() { fast.live_text_slots.remove(&node_id); }
    };
    let Some(p) = pending.filter(|p| ok && p.node_idx == i && p.node_id == node_id) else {
        return remove(rt);
    };
    let Some(drawn) = rt.paint.drawn.get(i).copied() else { return remove(rt) };
    let Some(presented) = rt.scene_presented_at(i, node_id).filter(|pr| {
        pr.phase == rune_motion::Phase::Present && pr.blur == 0.0 && pr.mask.is_none()
    }) else {
        return remove(rt);
    };
    let Some((rec_inst0, rec_epoch, rec_own, rec_inh, scan_flags)) =
        rt.paint.keep.get().and_then(|k| {
            if !k.recording || k.in_lifted || k.cycles.has_open_cycle() { return None; }
            let rec = k.recs.get(i)?;
            if rec.id != node_id || rec.capture_slot() != 0 || rec.has_marker() { return None; }
            Some((rec.inst_start, rec.epoch, rec.own, rec.inh, k.scan_flags.get(i).copied().unwrap_or(0)))
        })
    else {
        return remove(rt);
    };
    let inst_end = rt.instances.len() as u32;
    if p.abs_inst[0] < rec_inst0 || p.abs_inst[1] < p.abs_inst[0] || p.abs_inst[1] > inst_end
        || rt.scene_exact_rest(node_id).is_some()
        || !retained_keep::scan::dynamic_ok(rt, i, scan_flags)
        || rt.subtree_exiting(i)
    {
        return remove(rt);
    }
    rt.paint.fast.or_insert().live_text_slots.insert(node_id, LiveTextSlot {
        rec_epoch,
        own: rec_own,
        inh: rec_inh,
        scale_bits: rt.env.scale.to_bits(),
        srgb: rt.paint.srgb_blend,
        emit_key: rt.text.emit_key(),
        drawn_bits: drawn.map(f32::to_bits),
        presented_hash: super::live_fill::presented_non_fill_hash(&presented),
        rel_inst: [p.abs_inst[0] - rec_inst0, p.abs_inst[1] - rec_inst0],
        leaf_box: p.leaf_box,
        group: p.group,
        post,
    });
}

#[cold]
#[inline(never)]
fn prune_live_text_slots_cold(rt: &mut RuntimeCore) {
    let tree = &rt.tree;
    if let Some(fast) = rt.paint.fast.get_mut() {
        fast.live_text_slots.retain(|&id, _| {
            tree.slot_of_id(id)
                .and_then(|i| tree.get_node(i))
                .and_then(|n| n.text())
                .and_then(|t| t.cold.get())
                .is_some_and(|c| c.live.is_some())
        });
    }
}

struct SpliceEnv {
    srgb: bool,
    scale_bits: u32,
    base_len: usize,
    resets: u64,
    global_clock: u64,
    missed: u64,
    page_gens: [u64; crate::text::MAX_OVERFLOW_PAGES],
    outlines_gen: u64,
    text_epoch: u64,
    emit_key: u64,
    had_scale_frame: bool,
    image_wake: Option<(f64, f64)>,
    has_help_overlay: bool,
}

fn prepare_one(
    rt: &mut RuntimeCore, i: usize, node_id: NodeId, env: &SpliceEnv,
    scratch: &mut Vec<Instance>, any_spatial: &mut bool,
) -> Option<PreparedTextSplice> {
    let slot = rt.paint.fast.get().and_then(|f| f.live_text_slots.get(&node_id).copied())?;
    let spec_color = rt.tree.get_node(i).and_then(|n| {
        if n.id != node_id { return None; }
        let tn = n.cold.text_ref()?;
        (tn.epoch == env.text_epoch).then_some(tn.spec.color)
    })?;
    if rt.paint.seen.get(i).copied() != Some(true)
        || rt.paint.drawn.get(i).map(|d| d.map(f32::to_bits)) != Some(slot.drawn_bits)
        || slot.scale_bits != env.scale_bits || slot.srgb != env.srgb
        || slot.emit_key != env.emit_key || rt.scene_exact_rest(node_id).is_some()
        || rt.subtree_exiting(i) || !live_text_node_eligible(rt, i)
    {
        return None;
    }
    let (rec_inst, scan_flags) = rt.paint.keep.get().and_then(|k| {
        let (rec_id, rec_len, rec_inst, rec_inh, rec_keep) = k.leaf_splice_info(i)?;
        let rec = k.recs.get(i)?;
        if rec_id != node_id || rec_len != 1 || !rec_keep || rec.capture_slot() != 0
            || rec.has_marker() || rec.epoch != slot.rec_epoch || rec.own != slot.own
            || rec_inh != slot.inh
        {
            return None;
        }
        Some((rec_inst, k.scan_flags.get(i).copied().unwrap_or(0)))
    })?;
    if !retained_keep::scan::dynamic_ok(rt, i, scan_flags) { return None; }
    let pres = rt.scene_presented_at(i, node_id)?;
    let inh = rt.paint.inh_scratch.get(i).copied()?;
    let in_cached = rt.tree.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(true);
    if pres.phase != rune_motion::Phase::Present || pres.blur != 0.0 || !pres.mask.is_none()
        || super::live_fill::presented_non_fill_hash(&pres) != slot.presented_hash
        || inh.in_cache() || inh.skip_paint() || inh.anchor_hidden()
        || rt.paint.inh_mod_of(&inh).turn != 0 || rt.paint.inh_cold_of(&inh).blur != 0.0
        || in_cached
    {
        return None;
    }
    let abs_start = rec_inst[0].saturating_add(slot.rel_inst[0]) as usize;
    let abs_end = rec_inst[0].saturating_add(slot.rel_inst[1]) as usize;
    if abs_start > abs_end || abs_end > rec_inst[1] as usize || rec_inst[1] as usize > env.base_len {
        return None;
    }
    let cur_sid = rt.paint.spatial.cur_sid_of(i);
    if cur_sid != 0 && (rt.paint.spatial.has_chained_fade(cur_sid) || rt.text.outline_gliding()) {
        return None;
    }
    let post = &slot.post;
    let has_fade = post.fade != [0.0; 4];
    if has_fade && rt.text_truncate_fade_mixed(
        i, (post.r, post.r_paint_exact), post.sc, post.clip, post.fade, post.fade_origin,
    ) {
        return None;
    }
    let glyphs_clear = match post.rounded {
        Some((mask, radii)) => {
            let (clear, isolate) = rounded_text_clip_status(rt, i, post, mask, radii);
            if isolate { return None; }
            clear
        }
        None => false,
    };
    let lfx = rt.link_fx(i);
    if !lfx.is_empty() { return None; }
    let tc = rt.color(node_id, P_TEXT, spec_color);
    let mut emitted_glyphs = 0usize;
    let emit_start = rt.instances.len();
    debug_assert_eq!(emit_start, env.base_len);
    let ts = super::text::paint_leaf_text_with(
        rt, i, &slot.leaf_box, slot.group, tc, lfx,
        super::SelRanges::Unsorted(&[]), &[], &mut emitted_glyphs,
    );
    if rt.instances.len() > emit_start {
        if has_fade {
            let packed = crate::render::pack_fade(post.fade, post.fade_origin, post.clip);
            for inst in &mut rt.instances[emit_start..] {
                inst.fade = if inst.clip == post.clip {
                    packed
                } else {
                    crate::render::pack_fade(post.fade, post.fade_origin, inst.clip)
                };
            }
        }
        if ts.is_some() {
            rt.clip_text_instances(
                i, ts, (post.r, post.r_paint_exact), post.sc, post.clip, post.fade, post.fade_origin,
            );
        }
        if post.rounded.is_some() {
            super::clip::apply_node_rounded_clip(
                &mut rt.instances[emit_start..], &mut [], post.clip, post.rounded, None,
                glyphs_clear, ts.and_then(|t| t.checked_sub(emit_start)),
            );
        }
    }
    let scratch_start = scratch.len();
    scratch.extend(rt.instances.drain(emit_start..));
    let scratch_end = scratch.len();

    if rt.text.atlas.resets() != env.resets
        || rt.text.atlas.global_clock() != env.global_clock
        || rt.text.atlas.missed() != env.missed
        || rt.text.atlas.page_gens() != env.page_gens
        || rt.text.atlas.outlines.generation() != env.outlines_gen
        || rt.text.text_epoch() != env.text_epoch
        || rt.text.is_landing_text(node_id.0)
        || rt.paint.scale_frame.is_some() != env.had_scale_frame
        || rt.motion.image_wake() != env.image_wake
        || !is_plain_atlas_glyphs(&scratch[scratch_start..scratch_end])
    {
        return None;
    }
    if cur_sid != 0 {
        let (sx, sy) = (slot.leaf_box.shown_x, slot.leaf_box.shown);
        let in_band = scratch[scratch_start..scratch_end].iter().all(|q| {
            q.rect[0] >= sx[0] && q.rect[0] + q.rect[2] <= sx[1]
                && q.rect[1] >= sy[0] && q.rect[1] + q.rect[3] <= sy[1]
        });
        if !in_band { return None; }
        let tagged = rune_paint::pack_kind_spatial(Kind::Glyph, cur_sid);
        for inst in &mut scratch[scratch_start..scratch_end] { inst.params[1] = tagged; }
        *any_spatial = true;
    }
    let (old_len, new_len) = (abs_end - abs_start, scratch_end - scratch_start);
    if new_len != old_len {
        let out_of_preorder = rt.paint.fast.get().is_some_and(|f| f.last_build_tree_order)
            || rt.tree.has_raise || rt.paint.has_lifted_anchors();
        if env.has_help_overlay || !rt.is_unlifted_shape_leaf(i)
            || (old_len == 0 && (out_of_preorder || !rt.surfaces.is_empty()))
            || rt.paint.keep.or_init().cycles.shape_conflicts_with_step_slots(i, abs_start, abs_end)
            || splits_dot_cycle(rt, abs_start, abs_end)
        {
            return None;
        }
    }
    let (host_dots, host_carets) = (rt.paint.host_dot_cycles(), rt.paint.host_carets());
    let (new_slice, old_slice) = (&scratch[scratch_start..scratch_end], &rt.instances[abs_start..abs_end]);
    if slice_overlaps_host_dot_cycles(new_slice, host_dots)
        || slice_overlaps_host_carets(new_slice, host_carets)
        || slice_overlaps_host_dot_cycles(old_slice, host_dots)
        || slice_overlaps_host_carets(old_slice, host_carets)
    {
        return None;
    }
    Some(PreparedTextSplice {
        node_idx: i, node_id, abs_start, abs_end, scratch_start, scratch_end, mark: post.mark,
    })
}

impl PaintContentLiveTextCoreExt for RuntimeCore {
    #[inline]
    fn finish_live_text_slot(&mut self, i: usize, ok: bool, post: LiveTextPost) {
        finish_live_text_slot_cold(self, i, ok, post);
    }

    #[inline]
    fn prune_live_text_slots(&mut self) {
        let empty = match self.paint.fast.get_mut() {
            Some(fast) => { fast.pending_live_text = None; fast.live_text_slots.is_empty() }
            None => return,
        };
        if empty || self.paint.is_snapshot()
            || self.paint.fast.get().is_some_and(|f| f.isolated_scale_ratio.is_some())
        {
            return;
        }
        prune_live_text_slots_cold(self);
    }

    fn try_splice_live_texts_impl(&mut self) -> bool {
        if self.frame.live.text_latch.nodes.is_empty()
            || self.paint.is_snapshot() || self.paint.has_custom_layer_draws()
            || self.paint.fast.get().is_none_or(|f| f.headless_geom_only || f.live_text_slots.is_empty())
            || !self.splice_frame_preconditions() || !self.images.all_shown_current()
            || !self.paint.keep.get().is_some_and(|k| !k.off_once && k.moved.is_empty() && !k.cycles.has_open_cycle())
        {
            return false;
        }
        let srgb = self.paint.srgb_blend;
        let (_paint_time, _blend) = (
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint),
            crate::theme::scope(srgb),
        );
        let scale_frame_before = self.paint.scale_frame;
        let (help_start, help_end) = self.pointer.help_instance_range();
        let env = SpliceEnv {
            srgb,
            scale_bits: self.env.scale.to_bits(),
            base_len: self.instances.len(),
            resets: self.text.atlas.resets(),
            global_clock: self.text.atlas.global_clock(),
            missed: self.text.atlas.missed(),
            page_gens: self.text.atlas.page_gens(),
            outlines_gen: self.text.atlas.outlines.generation(),
            text_epoch: self.text.text_epoch(),
            emit_key: self.text.emit_key(),
            had_scale_frame: scale_frame_before.is_some(),
            image_wake: self.motion.image_wake(),
            has_help_overlay: help_start != help_end,
        };
        let latched = std::mem::take(&mut self.frame.live.text_latch.nodes);
        let mut scratch = self.paint.fast.get_mut()
            .map_or_else(Vec::new, |f| std::mem::take(&mut f.splice_scratch));
        scratch.clear();
        let mut patches = Vec::with_capacity(latched.len());
        let (mut ok, mut any_spatial) = (true, false);
        for &(i, node_id) in &latched {
            match prepare_one(self, i, node_id, &env, &mut scratch, &mut any_spatial) {
                Some(p) => patches.push(p),
                None => { ok = false; break; }
            }
        }
        if !ok || patches.is_empty() || !self.images.all_shown_current() {
            self.paint.scale_frame = scale_frame_before;
            scratch.clear();
            if scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = scratch; }
            self.frame.live.text_latch.nodes = latched;
            return false;
        }

        let (pre_paint, pre_len) = (self.paint_count(), self.instances.len());
        // Apply highest instance offset first so earlier spans stay valid across length changes.
        rune_core::sort::small_sort_unstable_by(&mut patches, |a, b| {
            (b.abs_start, b.node_idx) < (a.abs_start, a.node_idx)
        });
        let (mut any_delta, mut dirty_min, mut dirty_max_end) = (false, pre_len, 0usize);
        let text_flags = crate::runtime::paint::shape::ShapeEmitFlags {
            clip_culled: true, ..Default::default()
        };
        for p in &patches {
            let new_slice = &scratch[p.scratch_start..p.scratch_end];
            let (old_len, new_len) = (p.abs_end - p.abs_start, new_slice.len());
            let delta = new_len as isize - old_len as isize;
            if old_len > 0 || new_len > 0 {
                any_delta |= delta != 0;
                dirty_min = dirty_min.min(p.abs_start);
                if !any_delta { dirty_max_end = dirty_max_end.max(p.abs_end); }
            }
            if delta == 0 {
                if !new_slice.is_empty() {
                    self.instances[p.abs_start..p.abs_end].copy_from_slice(new_slice);
                    if self.track_marks { self.marks[p.abs_start..p.abs_end].fill(p.mark); }
                }
            } else {
                self.instances.splice(p.abs_start..p.abs_end, new_slice.iter().copied());
                if self.track_marks {
                    self.marks.splice(p.abs_start..p.abs_end, repeat_n(p.mark, new_len));
                }
                let _ = shift_splice_tables(self, p.node_idx, old_len, p.abs_end, p.abs_end, delta);
                if let Some(slot) = self.paint.fast.get_mut().and_then(|f| f.live_text_slots.get_mut(&p.node_id)) {
                    slot.rel_inst[1] = shift_u32(slot.rel_inst[1], delta);
                }
            }
            if self.track_marks && p.mark != 0 && new_len > 0 {
                self.paint.has_compositor_markers = true;
            }
            if delta != 0 && old_len > 0 {
                shift_keep_recs_nonempty(self, p.node_idx, p.abs_end, delta);
                self.apply_keep_leaf_splice(p.node_idx, 0, new_slice, 0, text_flags);
            } else {
                self.apply_keep_leaf_splice(p.node_idx, delta, new_slice, 0, text_flags);
            }
            self.paint.keep.or_insert().direct_fill_slots.remove(&p.node_id);
        }
        if any_delta { dirty_max_end = usize::MAX; }
        self.paint.dirty_epochs_clean = false;
        self.paint.dirty_epochs_clean_gen = None;
        if any_spatial || (any_delta && !self.paint.spatial.draw_chunks.is_empty()) {
            self.paint.spatial.clear_draw_chunks(true);
        }
        {
            let k = self.paint.keep.or_insert();
            k.clear_same_id_topo();
            k.cycles.begin(self.commit.commits);
        }
        self.finish_upload_prefix_splice((pre_paint, pre_len), (dirty_min, dirty_max_end), any_delta, false, false);
        let total = self.tree.live_len();
        let misses = patches.len().min(total);
        {
            let k = self.paint.keep.or_insert();
            k.frame_hits = (total - misses).min(u32::MAX as usize) as u32;
            k.frame_misses = misses.min(u32::MAX as usize) as u32;
            k.record_shape_splice();
        }
        scratch.clear();
        {
            let fast = self.paint.fast.or_insert();
            if scratch.capacity() > 0 { fast.splice_scratch = scratch; }
            #[cfg(any(test, feature = "test-helpers"))]
            { fast.live_text_splices = fast.live_text_splices.saturating_add(1); }
        }
        self.frame.live.text_latch.nodes = latched;
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintContentLiveTextCoreExt {
    fn finish_live_text_slot(&mut self, i: usize, ok: bool, post: LiveTextPost);
    fn prune_live_text_slots(&mut self);
    fn try_splice_live_texts_impl(&mut self) -> bool;
}
