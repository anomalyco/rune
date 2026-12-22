//! Reads, adjusts, and verifies the subtree spans recorded by paint keep.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::{Instance, Node, NodeId, PaintKeep, RuntimeCore, own_key_with, shift};
#[cfg(debug_assertions)]
use super::{PaintRec, inh_key};
#[cfg(debug_assertions)]
use crate::render::Kind;
#[cfg(debug_assertions)]
use crate::runtime::paint::keep::slices::prev_paint_slices;

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn classify_unfit_node(n: &Node) -> crate::frame::stage::PaintKeepMissReason {
    use crate::frame::stage::PaintKeepMissReason;
    if !n.live.is_empty() {
        return PaintKeepMissReason::LiveBinding;
    }
    if n.vis.has_surface()
        || n.vis.pixels.is_some()
        || n.vis.cold.get().is_some_and(|vc| vc.web_image.is_some())
    {
        return PaintKeepMissReason::ImageOrMedia;
    }
    if n.vis_flags.cache()
        || n.vis_flags.raise()
        || n.scroll_edges.fade_style.has_blur()
        || n.vis.cold.get().is_some_and(|vc| {
            vc.backdrop_blur > 0.0
                || vc.effect.is_some_and(|e| e.backdrop_bounded)
                || vc.shader.is_some()
                || vc.mask.is_some()
                || vc.motion_blur.is_some()
                || vc.alpha_cast != 0
        })
        || n.cold.get().is_some_and(|c| {
            c.material.is_some()
                || c.native_view.is_some()
                || c.above.is_some()
                || c.help_open
        })
    {
        return PaintKeepMissReason::EffectOrLayer;
    }
    if n.vis.cold.get().is_some_and(|vc| vc.clip_in_scroll || vc.clip_fade_while_moving) {
        return PaintKeepMissReason::ClipChanged;
    }
    if n.static_scale != 1.0 || n.scale_track() {
        return PaintKeepMissReason::OpacityOrTransform;
    }
    if n.input.is_some() || n.ime_cursor() || n.text().is_some() {
        return PaintKeepMissReason::TextOrSelection;
    }
    if n.growth.is_some()
        || n.cold.get().is_some_and(|c| c.looping.is_some())
    {
        return PaintKeepMissReason::MotionActive;
    }
    if n.cold.get().is_some_and(|c| c.scroll.is_some() || c.scroll_axes.x() || c.sticky.is_some()) {
        return PaintKeepMissReason::ScrollShiftBlocked;
    }
    PaintKeepMissReason::Other
}

/// A layer opened by node `owner` at instance `start` folded into its one primitive and took its
/// marker out: what its subtree recorded after the marker moves down one. Only nodes recorded
/// after `owner` this paint can have, all below `hi`.
///
/// Any descendant whose recorded range contains that folded primitive now points at an instance
/// mutated by `owner`'s clip, fade or opacity, so it cannot be copied independently of `owner`
/// on a later paint (including scroll-shifted reuse when `owner` itself cannot shift).
#[doc(hidden)] pub fn unmark_after(tree: &crate::runtime::types::TreeState, k: &mut PaintKeep, owner: usize, start: usize, owner_slot: u8, layer_opacity: f32) {
    let hi = k.hi.max(owner + 1);
    let has_direct_fills = !k.direct_fill_slots.is_empty();
    let mut visit = |j: usize| {
        let Some(rec) = k.recs.get_mut(j) else { return };
        if rec.capture_slot() != owner_slot { return; }
        rec.unmark_inst_after(&mut k.rec_extras, start);
        if has_direct_fills && !rec.keep() {
            let inst = rec.inst(&k.rec_extras);
            if inst[0] < inst[1] && (inst[1] as usize) > start {
                k.direct_fill_slots.remove(&rec.id);
            }
        }
    };
    if tree.topo_is_synced() {
        for j in tree.walk_preorder(owner).skip(1) { visit(j); }
    } else {
        for j in owner + 1..hi.min(tree.slot_cap()) { if tree.is_alive(j) { visit(j); } }
    }
    RuntimeCore::unmark_dot_cycles_after(k, start, owner_slot, layer_opacity);
    #[cfg(any(test, feature = "test-helpers"))]
    { k.unmarked += 1; }
    // Only check slots at/past `hi` (unopened this paint): an earlier resident `.cache()`
    // truncation in `close_cached_layer` may leave its already-closed descendants below `hi`
    // with stale pre-truncation `inst` indices above a later sibling layer's `start`.
    #[cfg(any(test, feature = "test-helpers"))]
    assert!(
        k.recs[hi.min(k.recs.len())..].iter().all(|r| r.inst(&k.rec_extras).iter().all(|&v| v as usize <= start)),
        "paint keep: a record past {hi} follows layer {owner}'s marker"
    );
}

/// Returns `true` when every non-empty `ReusedSpan` has a non-overflowing
/// `[new_start, new_start + len)` interval in monotone non-overlapping order.
/// Zero-length spans are skipped.
#[inline]
pub(super) fn reused_spans_ordered_disjoint(
    reused: &[crate::runtime::memo_reuse::ReusedSpan],
) -> bool {
    let mut prev_end = 0usize;
    for rs in reused {
        if rs.len == 0 {
            continue;
        }
        let Some(rs_end) = rs.new_start.checked_add(rs.len) else {
            return false;
        };
        if rs.new_start < prev_end {
            return false;
        }
        prev_end = rs_end;
    }
    true
}

/// Returns `true` when non-empty `[cs_start, cs_end)` is completely covered by a strictly
/// contiguous run of eligible in-place (`same_path`, `moved`, `new_start == old_start`)
/// `ReusedSpan`s starting at or after `*ri`, and the immediately following entry (when non-empty)
/// starts at or after the covered end without overflow. Here `moved` certifies that every slot
/// kept its original uncloned `Node` (no `Node::epoch` bump), including the exterior-only
/// `[0, start)` / `[end, total_len)` slice supplied by `finalize_apply` for in-place retained
/// splices; `note_same_id_topo` never inspects `old_nodes`.
///
/// Empty or inverted intervals (`cs_start >= cs_end`) return `false` without advancing `*ri`.
/// Callers scanning multiple intervals or needing rejection of non-adjacent unsorted, overlapping,
/// or overflowing spans (including behind intervening zero-length spans) should validate `reused`
/// once with `reused_spans_ordered_disjoint` before the loop so total work stays
/// `O(skip_spans.len() + reused.len())`. Advances `*ri` past spans ending at or before `cs_start`
/// and leaves `*ri` on the last span inspected so later intervals starting inside the same span or
/// after a rejected span continue in linear time. Zero-length spans are skipped; holes, overlaps,
/// `!same_path`, `!moved`, shifted spans (`new_start != old_start`), and overflowing endpoints
/// return `false`.
#[inline]
pub(super) fn covered_by_in_place_reused(
    reused: &[crate::runtime::memo_reuse::ReusedSpan],
    ri: &mut usize,
    cs_start: usize,
    cs_end: usize,
) -> bool {
    if cs_start >= cs_end {
        return false;
    }
    while *ri < reused.len()
        && reused[*ri]
            .new_start
            .checked_add(reused[*ri].len)
            .is_some_and(|end| end <= cs_start)
    {
        *ri += 1;
    }
    let mut covered = cs_start;
    while covered < cs_end {
        let Some(rs) = reused.get(*ri) else {
            return false;
        };
        if rs.len == 0 {
            *ri += 1;
            continue;
        }
        let Some(rs_end) = rs.new_start.checked_add(rs.len) else {
            return false;
        };
        if !rs.same_path
            || !rs.moved
            || rs.new_start != rs.old_start
            || rs.new_start > covered
            || (covered > cs_start && rs.new_start != covered)
        {
            return false;
        }
        covered = rs_end;
        if covered < cs_end {
            *ri += 1;
        }
    }
    reused.get(*ri + 1).is_none_or(|next| {
        next.len == 0
            || (next.new_start >= covered && next.new_start.checked_add(next.len).is_some())
    })
}

impl PaintKeep {
    /// Tests: returns the same-topology clean intervals accepted by `note_same_id_topo`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn same_topo_clean_spans(&self) -> &[(u32, u32)] {
        &self.same_topo.clean_spans
    }

    /// Tests: returns `true` when the last `keep_begin` observed the same global `EPOCH` that
    /// `note_same_id_topo` recorded after `apply` (no concurrent `next_epoch` between them).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn same_topo_epoch_matched_last_paint(&self) -> bool {
        self.prev_paint_epoch == Some(self.same_topo.epoch_after_apply)
    }

    #[inline]
    #[doc(hidden)] pub fn is_recording(&self) -> bool {
        self.recording
    }

    #[inline]
    #[doc(hidden)] pub fn recs_len(&self) -> usize {
        self.recs.len()
    }

    #[inline]
    #[doc(hidden)] pub fn recording_header(&self, i: usize) -> Option<(u32, u64)> {
        self.recording.then(|| self.recs.get(i).map(|r| (r.inst_start, r.inh))).flatten()
    }

    #[inline]
    #[doc(hidden)] pub fn leaf_splice_info(&self, i: usize) -> Option<(NodeId, u32, [u32; 2], u64, bool)> {
        let r = self.recs.get(i)?;
        Some((r.id, r.subtree_len, r.inst(&self.rec_extras), r.inh, r.keep()))
    }

    /// Maps an emitted `instance_index` back to the deepest recorded node whose subtree span
    /// contains it, or `None` when `PaintKeep` did not record this frame (for example when a node
    /// was lifted out of tree order) or the index is out of range.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn node_for_instance(&self, tree: &crate::runtime::types::TreeState, instance_index: usize) -> Option<usize> {
        if !self.recording || self.recs.len() != tree.slot_cap() {
            return None;
        }
        let target = u32::try_from(instance_index).ok()?;
        let mut best: Option<(usize, u32)> = None;
        for (i, node) in tree.walk_nodes() {
            let rec = &self.recs[i];
            if rec.id != node.id || rec.capture_slot() != 0 { continue; }
            let [start, end] = rec.inst(&self.rec_extras);
            if start <= target && target < end {
                let span = end - start;
                if best.is_none_or(|(best_i, best_span)| span < best_span || (span == best_span && i > best_i)) {
                    best = Some((i, span));
                }
            }
        }
        best.map(|(i, _)| i)
    }
}

impl PaintKeepScanRecordsCoreExt for RuntimeCore {
    /// Updates `PaintKeep` recorded instance ranges, leaf `own` key, and conservative `ShiftRec`
    /// bounds after splicing `new_insts` into leaf node `i` (with net length change `delta`).
    fn apply_keep_leaf_splice(
        &mut self,
        i: usize,
        delta: isize,
        new_insts: &[Instance],
        spliced_rev: u64,
        shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
    ) {
        let new_own = own_key_with(self, self.tree.has_dissolve, self.active_modal().is_some(), self.tree.has_versioned_shapes(), self.paint.passive_shape_mode, Some(spliced_rev), i);
        let k = self.paint.keep.or_insert();
        if delta != 0 {
            let mut deepest_relocated = None;
            let mut cur = Some(i);
            while let Some(idx) = cur {
                if let Some(rec) = k.recs.get_mut(idx) && rec.capture_slot() == 0 {
                    let new_end = (rec.inst_end(&k.rec_extras) as isize + delta) as u32;
                    if rec.set_inst_end(&mut k.rec_extras, new_end) {
                        rec.set_kept_copy(false);
                        deepest_relocated.get_or_insert(idx);
                    }
                }
                cur = self.tree.parent_of(idx);
            }
            let mut seen_i = false;
            for j in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
                if j == i { seen_i = true; continue; }
                if seen_i && let Some(rec) = k.recs.get_mut(j) && rec.capture_slot() == 0 {
                    rec.shift_inst(&mut k.rec_extras, delta);
                }
            }
            if let Some(deepest) = deepest_relocated {
                super::super::clear_kept_copy_chain(&self.tree, &mut k.recs, deepest);
            }
        }
        k.recs[i].own = new_own;
        if !new_insts.is_empty() {
            let mut extra = k.shift[i].bounds;
            for q in new_insts {
                extra = shift::union_bounds(extra, shift::reach(q));
            }
            if extra != k.shift[i].bounds {
                k.shift[i].bounds = extra;
                let mut cur = self.tree.node(i).parent();
                while let Some(p) = cur {
                    k.shift[p].bounds = shift::union_bounds(k.shift[p].bounds, extra);
                    cur = self.tree.node(p).parent();
                }
            }
        }
        if (shape_flags.unquantized_tri || shape_flags.clip_culled) && i < k.shift.len() {
            let clear = if shape_flags.clip_culled { shift::SHIFT_VIS | shift::SHIFT_OFF } else { shift::SHIFT_VIS };
            k.shift[i].flags &= !clear;
            k.recs[i].set_layout_vis(false);
            let mut cur = self.tree.node(i).parent();
            while let Some(p) = cur {
                k.shift[p].flags &= !clear;
                k.recs[p].set_layout_vis(false);
                cur = self.tree.node(p).parent();
            }
        }
        if shape_flags.unshiftable && i < k.shift.len() && (k.shift[i].flags & shift::HAS_UNBOXED_SHAPE) == 0 {
            k.shift[i].flags |= shift::HAS_UNBOXED_SHAPE;
            let mut cur = self.tree.node(i).parent();
            while let Some(p) = cur {
                k.shift[p].flags |= shift::HAS_UNBOXED_SHAPE;
                cur = self.tree.node(p).parent();
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepScanRecordsCoreExt {
    fn apply_keep_leaf_splice(&mut self, i: usize, delta: isize, new_insts: &[Instance], spliced_rev: u64, shape_flags: crate::runtime::paint::shape::ShapeEmitFlags);
}

impl PaintKeepScanRecords2CoreExt for RuntimeCore {
    /// Returns the decoded keyed element path (for example `"logout/head"`) responsible for a
    /// `CpuPainter` `NeedsGpu` refusal on the current painted frame, or `None` when the cause is
    /// scene-wide, the element and its ancestors have no key, or `PaintKeep` did not record spans.
    ///
    /// Called only on the cold `NeedsGpu` refusal path so normal frames allocate nothing.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> {
        let node_idx = if let Some(idx) = instance_index {
            self.paint.keep.or_init().node_for_instance(&self.tree, idx)?
        } else if why == crate::render::cpu_boot::NeedsGpu::NativeSurface && !self.surfaces.is_empty() {
            crate::runtime::paint::helpers::iter_all_slots(&self.tree).find(|&i| self.tree.node(i).vis.has_surface() && self.paint.seen.get(i).copied().unwrap_or(false))?
        } else { return None; };
        let label = crate::runtime::commit::path::keyed_scope(&self.tree.node(node_idx).path);
        (!label.is_empty()).then_some(label)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepScanRecords2CoreExt {
    fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String>;
}

#[cfg(debug_assertions)]
impl PaintKeepScanRecordsDebugCoreExt for RuntimeCore {
    /// Debug builds: subtree `r` painted what its copy from the last paint would have.
    fn keep_check(&mut self, r: usize) {
        if self.keep_atlas_stamp() != self.paint.keep.or_init().atlas_stamp { return; }
        let o = self.paint.keep.or_init().verify[r] as usize;
        if let Some(plan) = self.paint.keep.or_init().verify_shift[r] {
            shift::check_shifted(self, r, o, plan);
            return;
        }
        if let Some(plan) = self.paint.keep.or_init().verify_layout_shift.get(r).copied().flatten() {
            super::layout_shift::check_layout_shifted(self, r, o, plan);
            return;
        }
        let k = self.paint.keep.or_init();
        let (now, was) = (k.recs[r], k.prev[o]);
        let prev = prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let mut differ = Vec::new();
        let len = k.subtree_len[r] as usize;
        if !self.keep_check_instances_match(o, len, was.inst_start, &self.instances[range(now.inst(&k.rec_extras))], prev.instances) { differ.push("instances"); }
        self.check_kept_hits(now, was, &mut differ, |a, b| a == b);
        if self.paint.drawn[r..r + len] != k.drawn[o..o + len] || !self.paint.kept_drawn_scale_eq(r, o, len) || !self.paint.kept_seen_eq(r, o, len) { differ.push("drawn rects"); }
        if (0..len).any(|d| inh_key(&self.paint.inh_scratch[r + d], &self.paint.inh_mods, &self.paint.inh_clips, &self.paint.inh_cold) != inh_key(&k.inh[o + d], &k.inh_mods, &k.inh_clips, &k.inh_cold)) { differ.push("inherited state"); }
        if self.tree.has_sticky && (0..len).any(|d| self.scroll.sticky_frame[r + d] != k.sticky_frame[o + d]) { differ.push("sticky frames"); }
        if self.hit.overlay_hits[range(now.overlay(&k.rec_extras))] != *prev.overlay { differ.push("overlay hits"); }
        self.check_kept_common_tails(r, now, was, &mut differ, false, true);
    }

    /// Debug builds: compares rebased hit/wheel/help/drop slices in place (zero allocation).
    fn check_kept_hits(&self, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, rect_eq: impl Fn([f32; 4], [f32; 4]) -> bool) {
        let k = self.paint.keep.or_init();
        let prev = prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let (now_hits, was_hits) = (now.hits(&k.rec_extras), was.hits(&k.prev_rec_extras));
        let pair_diff = |a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]| a.len() != b.len() || a.iter().zip(b).any(|(&(i1, r1), &(i2, r2))| i1 != i2 || !rect_eq(r1, r2));
        if pair_diff(&self.hit.hits[range(now_hits)], prev.hits) { differ.push("hits"); }
        if pair_diff(&self.hit.wheel_hits[range(now.wheel(&k.rec_extras))], prev.wheel) { differ.push("wheel hits"); }
        let (ah, bh) = (&self.hit.help_hits[range(now.help(&k.rec_extras))], prev.help);
        if ah.len() != bh.len() || ah.iter().zip(bh).any(|(&(i1, r1, s1, l1), &(i2, r2, s2, l2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize || l1 != l2) { differ.push("help hits"); }
        let (ad, bd) = (&self.hit.drop_hits[range(now.drop_hits(&k.rec_extras))], prev.drop);
        if ad.len() != bd.len() || ad.iter().zip(bd).any(|(&(i1, r1, s1), &(i2, r2, s2))| i1 != i2 || !rect_eq(r1, r2) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize) { differ.push("drop hits"); }
    }

    /// Debug builds: compares marks, glyph count, atlas pages, and held images shared by
    /// `keep_check` and `shift::check_shifted`, then records any mismatch.
    fn check_kept_common_tails(&mut self, r: usize, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, shifted: bool, allow_image_race: bool) {
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let k = self.paint.keep.or_init();
        if self.track_marks && self.marks.get(range(now.inst(&k.rec_extras))) != prev_paint_slices(&self.paint, was).marks { differ.push("marks"); }
        if now.glyphs(&k.rec_extras) != was.glyphs(&k.prev_rec_extras) { differ.push("glyph count"); }
        if k.pages[range(now.pages(&k.rec_extras))] != k.prev_pages[range(was.pages(&k.prev_rec_extras))] { differ.push("atlas pages"); }
        let was_images = was.images(&k.prev_rec_extras);
        if k.images[range(now.images(&k.rec_extras))] != k.prev_images[range(was_images)] { differ.push("held images"); }
        if !differ.is_empty() && !(allow_image_race && self.held_images_raced(was_images, differ)) {
            let path = self.tree.node(r).path.as_str();
            self.paint.keep.or_insert().record_mismatch(shifted, path, differ);
        }
    }

    /// Debug builds: compares freshly painted instances byte-for-byte against a 2D
    /// layout-shifted subtree slice from `was`.
    fn instances_match_layout_shift(
        &self,
        o: usize,
        len: usize,
        now: PaintRec,
        was: PaintRec,
        sp: &shift::ShiftPlan,
        outline_x_rebase: Option<(f32, f32, f32)>,
    ) -> bool {
        let prev_inst = prev_paint_slices(&self.paint, was).instances;
        let resampled = self.resampled_was_instances_for_shift(o, len, was.inst_start, prev_inst);
        let kept = resampled.as_deref().unwrap_or(prev_inst);
        let now_inst = now.inst(&self.paint.keep.or_init().rec_extras);
        let painted = &self.instances[now_inst[0] as usize..now_inst[1] as usize];
        if painted.len() != kept.len() { return false; }
        let has_inner = (sp.flags & shift::INNER_CLIP) != 0;
        let bytes = bytemuck::cast_slice::<Instance, u8>;
        let mut depth = 0u32;
        let ok = painted.iter().zip(kept).all(|(p, q)| {
            let (mut exp, kind) = (*q, q.kind());
            if kind == Some(Kind::LayerEnd) {
                depth = depth.saturating_sub(1);
            } else {
                if sp.shift_x != 0.0 || sp.shift_y != 0.0 { exp.translate_geometry(sp.shift_x, sp.shift_y); }
                if let Some((prev_ox, cur_ox, d_int)) = outline_x_rebase {
                    super::layout_shift::rebase_outline_glyph_x(&mut exp, q, prev_ox, cur_ox, d_int);
                }
                if depth > 0 { shift::layers::shift_open_clip(&mut exp.clip, sp.shift_x, sp.shift_y); }
                else if sp.clip_changed { super::reclip::patch_instance_clip(&mut exp, sp.old_outer_paint_clip, sp.outer_paint_clip, has_inner, sp.shift_x, sp.shift_y); }
                else if has_inner { shift::layers::shift_clip_against_outer(&mut exp.clip, sp.outer_paint_clip, sp.shift_x, sp.shift_y); }
                if kind == Some(Kind::Layer) { depth += 1; }
            }
            bytes(std::slice::from_ref(p)) == bytes(std::slice::from_ref(&exp))
        });
        ok && depth == 0
    }

    /// Debug builds: strictly bit-exact (`to_bits()`) hit/wheel/overlay/help/drop rect verification
    /// for 2D layout-shifted reuse (no `near_rect` masking).
    #[allow(clippy::too_many_arguments)]
    fn check_layout_shifted_hits(
        &self,
        r: usize,
        now: PaintRec,
        was: PaintRec,
        [ddx, ddy]: [f32; 2],
        outer_clip: [f32; 4],
        s: f32,
        pow2: bool,
        differ: &mut Vec<&'static str>,
    ) {
        let k = self.paint.keep.or_init();
        let prev = prev_paint_slices(&self.paint, was);
        let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
        let eq_node = |id: NodeId, a: [f32; 4], b: [f32; 4], for_hit: bool| {
            let exp = if pow2 {
                [b[0] + ddx, b[1] + ddy, b[2] + ddx, b[3] + ddy]
            } else {
                match super::layout_shift::node_hit_xy_bounds(&self.tree, self.tree.geom(&self.commit.layout), &self.paint, &self.scene, id, r, outer_clip, s, for_hit) {
                    Some(bounds) => bounds,
                    None => return false,
                }
            };
            a.map(f32::to_bits) == exp.map(f32::to_bits)
        };
        let (now_hits, was_hits) = (now.hits(&k.rec_extras), was.hits(&k.prev_rec_extras));
        let (ah, bh) = (&self.hit.hits[range(now_hits)], prev.hits);
        if ah.len() != bh.len() || ah.iter().zip(bh).any(|(&(i1, r1), &(i2, r2))| i1 != i2 || !eq_node(i1, r1, r2, true)) { differ.push("hits"); }
        let (aw, bw) = (&self.hit.wheel_hits[range(now.wheel(&k.rec_extras))], prev.wheel);
        if aw.len() != bw.len() || aw.iter().zip(bw).any(|(&(i1, r1), &(i2, r2))| i1 != i2 || !eq_node(i1, r1, r2, false)) { differ.push("wheel hits"); }
        let (ao, bo) = (&self.hit.overlay_hits[range(now.overlay(&k.rec_extras))], prev.overlay);
        if ao.len() != bo.len() || ao.iter().zip(bo).any(|(&r1, &r2)| r1.map(f32::to_bits) != [r2[0] + ddx, r2[1] + ddy, r2[2] + ddx, r2[3] + ddy].map(f32::to_bits)) { differ.push("overlay hits"); }
        let (ahp, bhp) = (&self.hit.help_hits[range(now.help(&k.rec_extras))], prev.help);
        if ahp.len() != bhp.len() || ahp.iter().zip(bhp).any(|(&(i1, r1, s1, l1), &(i2, r2, s2, l2))| i1 != i2 || !eq_node(i1, r1, r2, false) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize || l1 != l2) { differ.push("help hits"); }
        let (ad, bd) = (&self.hit.drop_hits[range(now.drop_hits(&k.rec_extras))], prev.drop);
        if ad.len() != bd.len() || ad.iter().zip(bd).any(|(&(i1, r1, s1), &(i2, r2, s2))| i1 != i2 || !eq_node(i1, r1, r2, false) || s1 - now_hits[0] as usize != s2 - was_hits[0] as usize) { differ.push("drop hits"); }
    }

    /// Whether a debug check mismatch is explained by a held image changing after `keep_or_paint`'s `can_hold`.
    fn held_images_raced(&self, was_images: [u32; 2], differ: &[&str]) -> bool {
        let imgs = was_images[0] as usize..was_images[1] as usize;
        !imgs.is_empty() && differ.contains(&"held images")
            && differ.iter().all(|&d| matches!(d, "held images" | "instances" | "marks"))
            && !self.paint.keep.or_init().prev_images[imgs].iter().all(|h| self.images.can_hold(h))
    }
}

#[cfg(debug_assertions)]
#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepScanRecordsDebugCoreExt {
    fn keep_check(&mut self, r: usize);
    fn check_kept_hits(&self, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, rect_eq: impl Fn([f32; 4], [f32; 4]) -> bool);
    fn check_kept_common_tails(&mut self, r: usize, now: PaintRec, was: PaintRec, differ: &mut Vec<&'static str>, shifted: bool, allow_image_race: bool);
    fn instances_match_layout_shift(&self, o: usize, len: usize, now: PaintRec, was: PaintRec, sp: &shift::ShiftPlan, outline_x_rebase: Option<(f32, f32, f32)>) -> bool;
    fn check_layout_shifted_hits(&self, r: usize, now: PaintRec, was: PaintRec, arg0: [f32; 2], outer_clip: [f32; 4], s: f32, pow2: bool, differ: &mut Vec<&'static str>);
    fn held_images_raced(&self, was_images: [u32; 2], differ: &[&str]) -> bool;
}
