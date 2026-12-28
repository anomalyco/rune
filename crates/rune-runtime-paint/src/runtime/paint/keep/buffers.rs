//! `PaintKeep` frame-buffer swapping, previous-frame read views, and viewport edge queries.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Per-node `Scene` rect & non-rect presentation stamp captured when growth-row virtual lists are
/// mounted, used to prove exact `(0.0, -delta_origin)` translation across `SCENE_ORIGIN_SPAN` steps.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SceneStamp {
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub state_hash: u64,
}

impl SceneStamp {
    #[doc(hidden)] pub const NONE: Self = Self {
        rect: [f32::NAN; 4],
        state_hash: 0,
    };

    #[inline]
    #[doc(hidden)] pub fn capture(ctx: scene_access::SceneReadCtx<'_>, n: &Node) -> Self {
        let scene = ctx.scene;
        let Some(p) = scene_access::presented(ctx, n.id) else {
            return Self::NONE;
        };
        if p.phase != rune_motion::Phase::Present || scene.store().is_node_animating(n.id) {
            return Self::NONE;
        }
        Self {
            rect: [p.rect.x, p.rect.y, p.rect.w, p.rect.h],
            state_hash: Self::hash_state(scene, n, &p),
        }
    }

    #[inline]
    fn hash_state(scene: &rune_motion::Scene, n: &Node, p: &rune_motion::Presented) -> u64 {
        use std::hash::Hasher;
        let mut h = rune_motion::Fx::default();
        bits(
            &mut h,
            &[
                p.opacity,
                p.blur,
                p.transform.translate.x,
                p.transform.translate.y,
                p.transform.scale.x,
                p.transform.scale.y,
                p.transform.rotate,
            ],
        );
        if n.cold.get().and_then(|c| c.rare.get()).is_some_and(scan::invalidation::has_size_frac) {
            let wf = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_W_FRAC).unwrap_or(1.0);
            let hf = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_H_FRAC).unwrap_or(1.0);
            bits(&mut h, &[wf, hf]);
        }
        if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
            let hv = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_HOVER).unwrap_or(0.0);
            h.write_u32(hv.to_bits());
        }
        if n.vis.tracks_press()
            || n.has_press_scale() || n.handlers.get().is_some_and(|hd| hd.press_offset.is_some())
        {
            let pr = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_PRESS).unwrap_or(0.0);
            let ox = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_PRESS_OX).unwrap_or(0.0);
            let oy = scene_access::get_custom(scene, n.id, crate::runtime::motion::props::P_PRESS_OY).unwrap_or(0.0);
            bits(&mut h, &[pr, ox, oy]);
        }
        h.finish()
    }
}

/// Previous paint frame's swapped hit and geometry slices kept by [`PaintKeep`].
#[doc(hidden)] pub struct PrevHitGeom<'a> {
    #[doc(hidden)] pub hits: &'a [(NodeId, [f32; 4])],
    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    #[doc(hidden)] pub drawn: &'a [[f32; 4]],
    #[doc(hidden)] pub drawn_scale: &'a [f32],
    #[doc(hidden)] pub inh: &'a [Inh],
    #[doc(hidden)] pub inh_clips: &'a [([f32; 4], [f32; 4])],
    #[doc(hidden)] pub inh_cold: &'a [InhCold],
    #[doc(hidden)] pub inh_mods: &'a [inh::InhMod],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    #[doc(hidden)] pub fn inh_turn_at(&self, i: usize) -> u32 {
        inh::resolve_inh_mod(&self.inh[i], self.inh_mods).turn
    }
    #[inline(always)]
    #[doc(hidden)] pub fn drawn_scale_at(&self, i: usize) -> f32 {
        self.drawn_scale.get(i).copied().unwrap_or(1.0)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inh_clip_at(&self, i: usize) -> [f32; 4] {
        inh::resolve_inh_clips(&self.inh[i], self.inh_clips, self.inh_cold).0
    }
}

impl PaintKeep {
    #[inline(always)]
    #[doc(hidden)] pub fn scan_flag(&self, i: usize, bit: u8) -> bool {
        self.scan_flags.get(i).is_some_and(|&f| f & bit != 0)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn vp_changed(&self) -> bool {
        self.vp.map(f32::to_bits) != self.prev_vp.map(f32::to_bits)
    }

    /// Bitmask of viewport edges whose effective intersection with `(clip, paint_clip)` changed
    /// between `prev_vp` and `vp`. Edges where both clips already lie inside both viewports clear
    /// their bit so fixed-clip subtrees reuse across distant viewport resizes; fails closed when
    /// either viewport or clip is empty or non-finite.
    #[inline]
    #[doc(hidden)] pub fn effective_vp_changed_edges(&self, clip: [f32; 4], paint_clip: [f32; 4]) -> u8 {
        let (prev_vp, cur_vp) = (self.prev_vp, self.vp);
        let raw = reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp);
        if raw == 0
            || !prev_vp
                .iter()
                .chain(&cur_vp)
                .chain(&clip)
                .chain(&paint_clip)
                .all(|v| v.is_finite())
            || !(prev_vp[2] > prev_vp[0]
                && prev_vp[3] > prev_vp[1]
                && cur_vp[2] > cur_vp[0]
                && cur_vp[3] > cur_vp[1]
                && clip[2] > clip[0]
                && clip[3] > clip[1]
                && paint_clip[2] > paint_clip[0]
                && paint_clip[3] > paint_clip[1])
        {
            return raw;
        }
        let mut eff = 0u8;
        if (raw & (1 << 0)) != 0
            && !(clip[0] >= prev_vp[0]
                && clip[0] >= cur_vp[0]
                && paint_clip[0] >= prev_vp[0]
                && paint_clip[0] >= cur_vp[0])
        {
            eff |= 1 << 0;
        }
        if (raw & (1 << 1)) != 0
            && !(clip[1] >= prev_vp[1]
                && clip[1] >= cur_vp[1]
                && paint_clip[1] >= prev_vp[1]
                && paint_clip[1] >= cur_vp[1])
        {
            eff |= 1 << 1;
        }
        if (raw & (1 << 2)) != 0
            && !(clip[2] <= prev_vp[2]
                && clip[2] <= cur_vp[2]
                && paint_clip[2] <= prev_vp[2]
                && paint_clip[2] <= cur_vp[2])
        {
            eff |= 1 << 2;
        }
        if (raw & (1 << 3)) != 0
            && !(clip[3] <= prev_vp[3]
                && clip[3] <= cur_vp[3]
                && paint_clip[3] <= prev_vp[3]
                && paint_clip[3] <= cur_vp[3])
        {
            eff |= 1 << 3;
        }
        eff
    }

    /// Returns `true` when `node_idx`'s subtree is not recorded as shift-safe (`SHIFT_VIS` cleared
    /// or `PaintKeep` recording inactive), so retained fallback must fail closed instead of
    /// translating previously emitted instances.
    #[inline]
    #[doc(hidden)] pub fn subtree_shift_vis_cleared(&self, node_idx: usize) -> bool {
        !self.recording
            || self.in_lifted
            || self.shift.get(node_idx).is_none_or(|sr| (sr.flags & shift::SHIFT_VIS) == 0 || sr.contain != 0)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn prev_inh_clips_of(&self, h: &Inh) -> ([f32; 4], [f32; 4]) {
        inh::resolve_inh_clips(h, &self.inh_clips, &self.inh_cold)
    }
    #[inline(always)]
    #[doc(hidden)] pub fn prev_inh_mod_of(&self, h: &Inh) -> &inh::InhMod {
        inh::resolve_inh_mod(h, &self.inh_mods)
    }
    #[inline(always)]
    #[doc(hidden)] pub fn origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.shift_origins, sr.origin_id)
    }
    #[inline(always)]
    #[doc(hidden)] pub fn prev_origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.prev_shift_origins, sr.origin_id)
    }

    #[inline]
    #[doc(hidden)] pub fn copy_scene_stamps(&mut self, i: usize, o: usize, len: usize) {
        if !self.cur_scene_stamps.is_empty() && i + len <= self.cur_scene_stamps.len() {
            if o + len <= self.prev_scene_stamps.len() {
                self.cur_scene_stamps[i..i + len].copy_from_slice(&self.prev_scene_stamps[o..o + len]);
            } else {
                self.cur_scene_stamps[i..i + len].fill(SceneStamp::NONE);
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn copy_scene_stamp_one(&mut self, i: usize, o: usize) {
        if i < self.cur_scene_stamps.len() {
            self.cur_scene_stamps[i] = self.prev_scene_stamps.get(o).copied().unwrap_or(SceneStamp::NONE);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_scene_stamps(&mut self, i: usize, len: usize) {
        if !self.cur_scene_stamps.is_empty() && i + len <= self.cur_scene_stamps.len() {
            self.cur_scene_stamps[i..i + len].fill(SceneStamp::NONE);
        }
    }

    /// Returns `Some(delta_origin)` when node `i` lies strictly inside a single stepped virtual
    /// list, `Some(f64::NAN)` on nested ambiguity (fail closed), or `None` when unstepped.
    #[inline]
    #[doc(hidden)] pub fn stepped_origin_for(&self, tree: &crate::runtime::types::TreeState, i: usize) -> Option<f64> {
        if self.stepped_virtual_origins.is_empty() {
            return None;
        }
        let mut found: Option<f64> = None;
        for &(start, delta) in &self.stepped_virtual_origins {
            let root = start as usize;
            if i != root && tree.is_present(root) == tree.is_present(i) && tree.contains_descendant(root, i) {
                if found.is_some() {
                    return Some(f64::NAN);
                }
                found = Some(delta);
            }
        }
        found
    }

    /// Records a verbatim-copied byte-identical instance span `(dst, src, len)` from `self.instances`,
    /// coalescing contiguous runs and staying `0 B` when the prior frame has no matching spatial chunks.
    #[inline]
    #[doc(hidden)] pub fn record_clean_inst_span(&mut self, dst: usize, src: usize, len: usize) {
        if len == 0 || self.prev_instances_stamp == (0, 0, 0, 0) {
            return;
        }
        let (Ok(d), Ok(s), Ok(l)) = (u32::try_from(dst), u32::try_from(src), u32::try_from(len)) else {
            return;
        };
        if d.checked_add(l).is_none() || s.checked_add(l).is_none() {
            return;
        }
        if let Some(last) = self.clean_inst_spans.last_mut() {
            if last.0 + last.2 == d && last.1 + last.2 == s {
                last.2 += l;
                return;
            }
            if d < last.0 + last.2 {
                self.invalidate_clean_inst_spans_from(dst);
            }
        }
        self.clean_inst_spans.push((d, s, l));
    }

    /// Truncates or drops any recorded verbatim-copy instance span overlapping `from..`.
    #[inline]
    #[doc(hidden)] pub fn invalidate_clean_inst_spans_from(&mut self, from: usize) {
        if self.clean_inst_spans.is_empty() {
            return;
        }
        let from_u = u32::try_from(from).unwrap_or(u32::MAX);
        while let Some(last) = self.clean_inst_spans.last_mut() {
            if last.0 + last.2 <= from_u {
                break;
            }
            if last.0 < from_u {
                last.2 = from_u - last.0;
                break;
            }
            self.clean_inst_spans.pop();
        }
    }

    /// Clears recorded verbatim-copy instance spans and disables skipping for the current frame.
    #[inline(always)]
    #[doc(hidden)] pub fn clear_clean_inst_spans(&mut self) {
        self.clean_inst_spans.clear();
        self.prev_instances_stamp = (0, 0, 0, 0);
    }

    /// Read-only view of the previous paint frame's swapped hit/help/drawn/inherited buffers.
    #[inline]
    #[doc(hidden)] pub fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
        PrevHitGeom {
            hits: &self.hits,
            #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
            help: &self.help,
            drawn: &self.drawn,
            drawn_scale: &self.drawn_scale,
            inh: &self.inh,
            inh_clips: &self.inh_clips,
            inh_cold: &self.inh_cold,
            inh_mods: &self.inh_mods,
        }
    }
}

impl PaintKeepBuffersCoreExt for RuntimeCore {
    /// Before a paint clears them: last paint's output and side tables become the record copies
    /// come from.
    fn keep_swap(&mut self) {
        let prev_inst_stamp = self.instances_digest_key();
        let sp_stamp = if self.paint.spatial.is_active() && !self.paint.spatial.has_layer_effects_in_chunks {
            self.paint.spatial.draw_chunks_stamp
        } else {
            (0, 0, 0, 0)
        };
        let had_markers = self.paint.has_compositor_markers;
        let k = self.paint.keep.or_insert();
        k.prev_instances_stamp = if prev_inst_stamp != (0, 0, 0, 0) && prev_inst_stamp == sp_stamp {
            prev_inst_stamp
        } else {
            (0, 0, 0, 0)
        };
        k.clean_inst_spans.clear();
        k.page_track.swap(&self.text.atlas);
        k.has_marks = had_markers;
        k.prev_has_outlines = k.has_outlines;
        k.has_outlines = false;
        k.cycles.begin(self.commit.commits);
        std::mem::swap(&mut self.instances, &mut k.instances);
        // Reserve twin headroom (`1.125×` below 128 KiB, coarse power-of-two buckets at >= 128 KiB)
        // so small views avoid `RawVec` 2× doubling, large scenes avoid `Malloc Large` VM-region
        // churn, and swaps never copy stale peak capacity.
        self.instances.clear();
        let prev_inst = k.instances.len();
        reserve_twin_headroom(&mut self.instances, prev_inst.max(usize::from(!self.tree.is_empty())), 64);
        reserve_twin_headroom(&mut k.instances, prev_inst, 64);
        use std::mem::swap;
        if self.track_marks {
            swap(&mut self.marks, &mut k.marks);
            self.marks.clear();
            reserve_twin_headroom(&mut self.marks, k.marks.len(), 64);
        } else {
            if self.marks.capacity() > 0 { self.marks = Vec::new(); }
            if k.marks.capacity() > 0 { k.marks = Vec::new(); }
        }
        swap(&mut self.paint.drawn, &mut k.drawn);
        swap(&mut self.paint.drawn_scale, &mut k.drawn_scale);
        swap(&mut self.paint.seen, &mut k.seen);
        swap(&mut self.paint.inh_scratch, &mut k.inh);
        swap(&mut self.scroll.sticky_frame, &mut k.sticky_frame);
        swap(&mut k.recs, &mut k.prev);
        swap(&mut k.shift, &mut k.prev_shift);
        swap(&mut k.cur_topo, &mut k.prev_topo);
        swap(&mut k.cur_topo_gen, &mut k.prev_topo_gen);
        swap(&mut k.cur_topo_parked_gen, &mut k.prev_topo_parked_gen);
        swap(&mut k.cur_dense_sub, &mut k.prev_dense_sub);
        k.cur_dense_sub.clear();
        k.prev_dense_preorder = k.cur_dense_preorder;
        k.cur_dense_preorder = false;
        // Reserve twin headroom across swap buffers (never copying stale peak capacity).
        swap_twin(&mut k.rec_extras, &mut k.prev_rec_extras, true, 64);
        swap_twin(&mut self.hit.hits, &mut k.hits, false, 64);
        swap_twin(&mut self.hit.wheel_hits, &mut k.wheel, false, 32);
        swap_twin(&mut self.hit.overlay_hits, &mut k.overlay, false, 32);
        swap_twin(&mut self.hit.help_hits, &mut k.help, false, 32);
        swap_twin(&mut self.hit.drop_hits, &mut k.drop, false, 32);
        swap_twin(&mut self.paint.inh_clips, &mut k.inh_clips, true, 32);
        swap_twin(&mut self.paint.inh_cold, &mut k.inh_cold, true, 32);
        swap(&mut self.paint.inh_mods, &mut k.inh_mods); self.paint.inh_mods.clear();
        let mod_need = k.inh_mods.len().max(usize::from(!self.tree.is_empty()));
        reserve_twin_headroom(&mut self.paint.inh_mods, mod_need, 32);
        k.prev_inh_mods_mutated = self.paint.inh_mods_anim_base.is_some();
        self.paint.inh_mods_anim_base = None;
        swap_twin(&mut k.shift_origins, &mut k.prev_shift_origins, true, 32);
        swap_twin(&mut k.pages, &mut k.prev_pages, true, 64);
        swap_twin(&mut k.images, &mut k.prev_images, true, 64);
        swap_twin(&mut k.dot_cycles, &mut k.prev_dot_cycles, true, 16);
        swap(&mut k.cur_virtual_origins, &mut k.prev_virtual_origins);
        k.cur_virtual_origins.clear();
        k.stepped_virtual_origins.clear();
        swap(&mut k.cur_scene_stamps, &mut k.prev_scene_stamps);
        swap(&mut k.cur_bank_stamps, &mut k.prev_bank_stamps);
        k.cur_bank_stamps.clear();
        k.swapped_from_bank = false;
        k.bank.on_swap();
        let n_nodes = self.tree.slot_cap();
        let (kept_recs, kept_shift) = (k.recs.len().min(n_nodes), k.shift.len().min(n_nodes));
        resize_no_zerofill(&mut k.recs, n_nodes, PaintRec::default());
        resize_no_zerofill(&mut k.shift, n_nodes, shift::ShiftRec::default());
        clear_dead_keep_slots(
            self.tree.alive_bits(),
            self.tree.live_len(),
            n_nodes,
            kept_recs,
            kept_shift,
            &mut k.recs,
            &mut k.shift,
        );
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let poison_rec = PaintRec { id: NodeId(u64::MAX - 1), ..PaintRec::default() };
            let poison_shift = shift::ShiftRec {
                inh_base: u64::MAX,
                ..shift::ShiftRec::default()
            };
            for s in 0..kept_recs {
                if self.tree.is_alive(s) {
                    k.recs[s] = poison_rec;
                }
            }
            for s in 0..kept_shift {
                if self.tree.is_alive(s) {
                    k.shift[s] = poison_shift;
                }
            }
        }
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.clip_remap.clear();
        k.clip_remap.resize(k.inh_clips.len(), 0);
        k.cold_remap.clear();
        k.cold_remap.resize(k.inh_cold.len(), 0);
        k.shifted_cold_remap.clear();
        k.shifted_cold_remap.resize(k.inh_cold.len(), shift::ShiftedColdEntry::default());
        k.mod_remap.clear(); reserve_twin_headroom(&mut k.mod_remap, mod_need, 32);
        k.mod_remap.resize(k.inh_mods.len(), 0);
        k.origin_remap.clear();
        k.origin_remap.resize(k.prev_shift_origins.len(), 0);
        k.sticky_remap.clear();
        k.sticky_remap.resize(k.sticky_frame.frames_len(), 0);
        k.prev_vp = k.vp;
        k.prev_nodes_gen = k.cur_nodes_gen.take();
        k.prev_root_slot = k.cur_root_slot.take();
        k.prev_max_id = k.cur_max_id;
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.unshifted_kept = 0;
        #[cfg(any(test, feature = "test-helpers"))]
        { k.last_slack_text_hits = 0; }
        k.base_cache = None;
        k.in_retry = false;
    }

    /// Records every mounted growth-row virtual list's current `scene_origin()` and sizes
    /// `cur_scene_stamps` lazily (staying 0-cap when no growth-row virtual list is mounted),
    /// clearing active slots to `SceneStamp::NONE` so stale stamps never leak across swaps.
    fn prepare_virtual_origins(&mut self, n: usize) {
        let k = self.paint.keep.or_insert();
        k.cur_virtual_origins.clear();
        k.stepped_virtual_origins.clear();
        if !self.commit.virtuals.is_empty() {
            for (path, v) in &self.commit.virtuals {
                if !v.uses_growth_rows() { continue; }
                let Some(&cid) = self.tree.path_ids.get(path.as_str()) else { continue };
                let Some(ci) = self.tree.slot_of_id(cid) else { continue };
                if ci >= n { continue; }
                let cn = self.tree.node(ci);
                if cn.virtual_list()
                    && cn.path == path.as_str()
                    && (cn.growth.is_none() || self.motion.stacks.contains_key(&cid))
                {
                    k.cur_virtual_origins.push((cid, v.scene_origin()));
                }
            }
        }
        k.cur_scene_stamps.clear();
        if !k.cur_virtual_origins.is_empty() {
            if k.cur_virtual_origins.len() > 1 {
                // `self.motion.stacks` is a `HashMap` (unique `NodeId` keys); sort ascending so
                // `reconcile_virtual_origin_steps` can merge against `prev_virtual_origins` in
                // `O(V_cur + V_prev)` with zero heap allocation.
                rune_core::sort::small_sort_unstable_by(&mut k.cur_virtual_origins, |a, b| {
                    a.0.0 < b.0.0
                });
            }
            reserve_twin_headroom(&mut k.cur_scene_stamps, n, 64);
            k.cur_scene_stamps.resize(n, SceneStamp::NONE);
        }
    }

    /// Detects exact nonzero multiple-of-`SCENE_ORIGIN_SPAN` steps between `prev_virtual_origins`
    /// and `cur_virtual_origins`, clearing `SCAN_MOVED` on non-animating descendants whose
    /// `Scene` presented rect shifted strictly by `(0.0, -delta_origin)` with unchanged epoch
    /// and non-rect presentation state.
    fn reconcile_virtual_origin_steps(&mut self, n: usize, same_topo: bool) {
        if self.paint.spatial.frame_enabled && !self.paint.spatial.rigid.prev_scopes.is_empty() {
            crate::runtime::paint::build::spatial_scope::reconcile_rigid_scopes(self, n, same_topo);
        }
        let span = crate::el::virtual_list::SCENE_ORIGIN_SPAN;
        let k = self.paint.keep.or_insert();
        if k.cur_virtual_origins.is_empty() || k.prev_virtual_origins.is_empty() || k.prev_scene_stamps.is_empty() {
            return;
        }
        debug_assert!(k.cur_virtual_origins.is_sorted_by_key(|entry| entry.0.0));
        debug_assert!(k.prev_virtual_origins.is_sorted_by_key(|entry| entry.0.0));
        let mut prev_i = 0usize;
        for &(cid, cur_origin) in &k.cur_virtual_origins {
            while prev_i < k.prev_virtual_origins.len()
                && k.prev_virtual_origins[prev_i].0.0 < cid.0
            {
                prev_i += 1;
            }
            let Some(prev) = k.prev_virtual_origins.get(prev_i) else {
                break;
            };
            if prev.0 != cid {
                continue;
            }
            // Keep `prev_i` pinned on the first matching `cid` so duplicate keys in stably sorted
            // inputs preserve `Iterator::find`'s first-wins semantics.
            let delta_origin = cur_origin - prev.1;
            if delta_origin == 0.0
                || !delta_origin.is_finite()
                || (delta_origin % span) != 0.0
                || delta_origin.abs() >= 65_536.0
                || f64::from(delta_origin as f32) != delta_origin
            {
                continue;
            }
            let Some(list_idx) = self.tree.slot_of_id(cid) else { continue };
            if list_idx >= n { continue; }
            k.stepped_virtual_origins.push((list_idx as u32, delta_origin));
        }
        if k.stepped_virtual_origins.is_empty() {
            return;
        }
        if k.stepped_virtual_origins.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut k.stepped_virtual_origins, |a, b| {
                a.0 < b.0
            });
        }
        let overlap = compute_stepped_overlaps(&self.tree, &k.stepped_virtual_origins);
        let store = self.scene.store();
        for (s_idx, entry) in k.stepped_virtual_origins.iter().enumerate() {
            if overlap.get(s_idx) {
                continue;
            }
            let list_idx = entry.0 as usize;
            let delta_origin = entry.1;
            let mut sub = crate::runtime::paint::helpers::SameBandSubtree::descendants(&self.tree, list_idx);
            while let Some(j) = sub.next(&self.tree) {
                if (k.scan_flags[j] & SCAN_MOVED) == 0 {
                    continue;
                }
                let o = if same_topo { j as u32 } else { k.old[j] };
                if o == NONE {
                    continue;
                }
                let ou = o as usize;
                if ou >= k.prev.len() || ou >= k.prev_scene_stamps.len() || ou >= k.inh.len() {
                    continue;
                }
                let node = self.tree.node(j);
                if node.virtual_list()
                    || node.vis_flags.no_pixel_snap()
                    || k.inh[ou].snap_off()
                    || k.prev[ou].epoch != node.epoch
                    || store.is_node_animating(node.id)
                {
                    continue;
                }
                let prev_s = k.prev_scene_stamps[ou];
                if !prev_s.rect[0].is_finite() {
                    continue;
                }
                let cur_s = SceneStamp::capture(scene_access::SceneReadCtx::new(&self.tree, &self.commit.layout, &self.scene), node);
                if !cur_s.rect[0].is_finite() || cur_s.state_hash != prev_s.state_hash {
                    continue;
                }
                if cur_s.rect[0].to_bits() == prev_s.rect[0].to_bits()
                    && cur_s.rect[2].to_bits() == prev_s.rect[2].to_bits()
                    && cur_s.rect[3].to_bits() == prev_s.rect[3].to_bits()
                    && ((f64::from(cur_s.rect[1]) + delta_origin) - f64::from(prev_s.rect[1])) == 0.0
                {
                    k.scan_flags[j] &= !SCAN_MOVED;
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepBuffersCoreExt {
    fn keep_swap(&mut self);
    fn prepare_virtual_origins(&mut self, n: usize);
    fn reconcile_virtual_origin_steps(&mut self, n: usize, same_topo: bool);
}

const INLINE_STEP_WORDS: usize = 4;

/// Stack-first bitset marking overlapping entries in `PaintKeep::stepped_virtual_origins`
/// (`<= 256` stepped lists in `32 B` on the stack, `0 B` heap; cold `Vec<u64>` above `256`).
struct StepOverlap {
    inline: [u64; INLINE_STEP_WORDS],
    heap: Vec<u64>,
}

impl StepOverlap {
    #[inline]
    fn new(len: usize) -> Self {
        let heap = if len > INLINE_STEP_WORDS * 64 {
            Self::alloc_heap(len)
        } else {
            Vec::new()
        };
        Self { inline: [0; INLINE_STEP_WORDS], heap }
    }

    #[cold]
    #[inline(never)]
    fn alloc_heap(len: usize) -> Vec<u64> {
        vec![0u64; len.div_ceil(64)]
    }

    #[inline(always)]
    fn set(&mut self, idx: usize) {
        let words: &mut [u64] = if self.heap.is_empty() { &mut self.inline } else { &mut self.heap };
        words[idx / 64] |= 1u64 << (idx % 64);
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> bool {
        let words: &[u64] = if self.heap.is_empty() { &self.inline } else { &self.heap };
        (words[idx / 64] >> (idx % 64)) & 1 != 0
    }
}

/// Marks every index in sorted `stepped` that shares a `list_idx` with a sibling entry or belongs
/// to a live ancestor/descendant pair in `stepped` (handling recycled `parent > child` slots).
///
/// Bounds each parent walk by `tree.slot_cap()` to match `is_ancestor_or_eq`'s cycle guard.
fn compute_stepped_overlaps(
    tree: &crate::runtime::types::TreeState,
    stepped: &[(u32, f64)],
) -> StepOverlap {
    let mut overlap = StepOverlap::new(stepped.len());
    if stepped.len() <= 1 {
        return overlap;
    }
    let slot_cap = tree.slot_cap();
    for (s_idx, entry) in stepped.iter().enumerate() {
        let start_u = entry.0;
        if s_idx > 0 && stepped[s_idx - 1].0 == start_u {
            overlap.set(s_idx - 1);
            overlap.set(s_idx);
            continue;
        }
        let list_idx = start_u as usize;
        if !tree.is_alive(list_idx) {
            continue;
        }
        let mut cur = list_idx;
        for _ in 1..slot_cap {
            let Some(parent) = tree.parent_of(cur) else {
                break;
            };
            if parent >= slot_cap || parent == cur {
                break;
            }
            cur = parent;
            if cur == list_idx {
                break;
            }
            if let Ok(anc_u) = u32::try_from(cur)
                && tree.is_alive(cur)
                && let Ok(anc_idx) = stepped.binary_search_by_key(&anc_u, |item| item.0)
            {
                overlap.set(s_idx);
                overlap.set(anc_idx);
                if anc_idx < s_idx {
                    break;
                }
            }
        }
    }
    overlap
}

#[inline]
pub(super) fn resize_no_zerofill<T: Clone>(v: &mut Vec<T>, n: usize, default: T) {
    reserve_twin_headroom(v, n, 64);
    if v.len() > n { v.truncate(n); } else if v.len() < n { v.resize(n, default); }
}

/// Resets dead and parked slots inside the retained `0..kept_recs` / `0..kept_shift` prefixes of
/// `recs` and `shift` after `resize_no_zerofill` so stale records from two frames ago cannot
/// survive in `PaintKeep::prev` once a parked slot returns.
///
/// Newly grown slots beyond `kept_*` are already initialized to `default` by `resize_no_zerofill`.
/// Returns in `O(1)` when the slot table is dense (`live_len >= slot_cap`).
#[inline]
pub(super) fn clear_dead_keep_slots(
    alive_bits: &[u64],
    live_len: usize,
    slot_cap: usize,
    kept_recs: usize,
    kept_shift: usize,
    recs: &mut [PaintRec],
    shift: &mut [shift::ShiftRec],
) {
    if live_len >= slot_cap {
        return;
    }
    let rec_end = kept_recs.min(recs.len()).min(slot_cap);
    let shift_end = kept_shift.min(shift.len()).min(slot_cap);
    let end = rec_end.max(shift_end);
    if end == 0 {
        return;
    }
    let words = end.div_ceil(64);
    for wi in 0..words {
        let base = wi << 6;
        let rem = end - base;
        let valid_mask = if rem >= 64 { u64::MAX } else { (1u64 << rem) - 1 };
        let mut dead = !alive_bits.get(wi).copied().unwrap_or(0) & valid_mask;
        while dead != 0 {
            let s = base + dead.trailing_zeros() as usize;
            dead &= dead - 1;
            if s < rec_end {
                recs[s] = PaintRec::default();
            }
            if s < shift_end {
                shift[s] = shift::ShiftRec::default();
            }
        }
    }
}
