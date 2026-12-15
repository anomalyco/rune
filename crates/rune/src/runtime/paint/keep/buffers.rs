//! `PaintKeep` frame-buffer swapping, previous-frame read views, and viewport edge queries.

use super::*;

/// Previous paint frame's swapped hit and geometry slices kept by [`PaintKeep`].
pub(in crate::runtime::paint) struct PrevHitGeom<'a> {
    pub(in crate::runtime::paint) hits: &'a [(NodeId, [f32; 4])],
    #[cfg(any(target_os = "windows", test))]
    pub(in crate::runtime::paint) help: &'a [(NodeId, [f32; 4], usize, Option<usize>)],
    pub(in crate::runtime::paint) drawn: &'a [[f32; 4]],
    pub(in crate::runtime::paint) drawn_scale: &'a [f32],
    pub(in crate::runtime::paint) inh: &'a [Inh],
    pub(in crate::runtime::paint) inh_clips: &'a [([f32; 4], [f32; 4])],
    pub(in crate::runtime::paint) inh_cold: &'a [InhCold],
    pub(in crate::runtime::paint) inh_mods: &'a [inh::InhMod],
}

impl PrevHitGeom<'_> {
    #[inline(always)]
    pub(in crate::runtime::paint) fn inh_turn_at(&self, i: usize) -> u32 {
        inh::resolve_inh_mod(&self.inh[i], self.inh_mods).turn
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn drawn_scale_at(&self, i: usize) -> f32 {
        self.drawn_scale.get(i).copied().unwrap_or(1.0)
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn inh_clip_at(&self, i: usize) -> [f32; 4] {
        inh::resolve_inh_clips(&self.inh[i], self.inh_clips, self.inh_cold).0
    }
}

impl PaintKeep {
    #[inline(always)]
    pub(in crate::runtime::paint) fn scan_flag(&self, i: usize, bit: u8) -> bool {
        self.scan_flags.get(i).is_some_and(|&f| f & bit != 0)
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn vp_changed(&self) -> bool {
        self.vp.map(f32::to_bits) != self.prev_vp.map(f32::to_bits)
    }

    /// Bitmask of viewport edges whose effective intersection with `(clip, paint_clip)` changed
    /// between `prev_vp` and `vp`. Edges where both clips already lie inside both viewports clear
    /// their bit so fixed-clip subtrees reuse across distant viewport resizes; fails closed when
    /// either viewport or clip is empty or non-finite.
    #[inline]
    pub(in crate::runtime::paint) fn effective_vp_changed_edges(&self, clip: [f32; 4], paint_clip: [f32; 4]) -> u8 {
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
    pub(in crate::runtime::paint) fn subtree_shift_vis_cleared(&self, node_idx: usize) -> bool {
        !self.recording
            || self.in_lifted
            || self.shift.get(node_idx).is_none_or(|sr| (sr.flags & shift::SHIFT_VIS) == 0 || sr.contain != 0)
    }

    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_inh_clips_of(&self, h: &Inh) -> ([f32; 4], [f32; 4]) {
        inh::resolve_inh_clips(h, &self.inh_clips, &self.inh_cold)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_inh_mod_of(&self, h: &Inh) -> &inh::InhMod {
        inh::resolve_inh_mod(h, &self.inh_mods)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.shift_origins, sr.origin_id)
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn prev_origin_of(&self, sr: shift::ShiftRec) -> [f32; 4] {
        shift::resolve_shift_origin(&self.prev_shift_origins, sr.origin_id)
    }

    /// Read-only view of the previous paint frame's swapped hit/help/drawn/inherited buffers.
    #[inline]
    pub(in crate::runtime::paint) fn prev_hit_geom(&self) -> PrevHitGeom<'_> {
        PrevHitGeom {
            hits: &self.hits,
            #[cfg(any(target_os = "windows", test))]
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

impl RuntimeCore {
    /// Before a paint clears them: last paint's output and side tables become the record copies
    /// come from.
    pub(in crate::runtime) fn keep_swap(&mut self) {
        let had_markers = self.paint.has_compositor_markers;
        let k = &mut self.paint.keep;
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
        reserve_twin_headroom(&mut self.instances, prev_inst.max(usize::from(!self.tree.nodes.is_empty())), 64);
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
        let mod_need = k.inh_mods.len().max(usize::from(!self.tree.nodes.is_empty()));
        reserve_twin_headroom(&mut self.paint.inh_mods, mod_need, 32);
        self.paint.inh_mods_anim_base = None;
        swap_twin(&mut k.shift_origins, &mut k.prev_shift_origins, true, 32);
        swap_twin(&mut k.pages, &mut k.prev_pages, true, 64);
        swap_twin(&mut k.images, &mut k.prev_images, true, 64);
        swap_twin(&mut k.dot_cycles, &mut k.prev_dot_cycles, true, 16);
        let n_nodes = self.tree.nodes.len();
        #[cfg(test)]
        let (kept_recs, kept_shift) = (k.recs.len().min(n_nodes), k.shift.len().min(n_nodes));
        resize_no_zerofill(&mut k.recs, n_nodes, PaintRec::default());
        resize_no_zerofill(&mut k.shift, n_nodes, shift::ShiftRec::default());
        #[cfg(test)]
        {
            let poison_rec = PaintRec { id: NodeId(u64::MAX - 1), ..PaintRec::default() };
            k.recs[..kept_recs].fill(poison_rec);
            k.shift[..kept_shift].fill(shift::ShiftRec {
                inh_base: u64::MAX,
                ..shift::ShiftRec::default()
            });
        }
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.swap();
        k.clip_remap.clear();
        k.clip_remap.resize(k.inh_clips.len(), 0);
        k.cold_remap.clear();
        k.cold_remap.resize(k.inh_cold.len(), 0);
        k.mod_remap.clear(); reserve_twin_headroom(&mut k.mod_remap, mod_need, 32);
        k.mod_remap.resize(k.inh_mods.len(), 0);
        k.origin_remap.clear();
        k.origin_remap.resize(k.prev_shift_origins.len(), 0);
        k.sticky_remap.clear();
        k.sticky_remap.resize(k.sticky_frame.frames_len(), 0);
        k.prev_vp = k.vp;
        k.prev_nodes_gen = k.cur_nodes_gen.take();
        k.prev_max_id = k.cur_max_id;
        k.cur_max_id = 0;
        k.hi = 0;
        k.kept = 0;
        k.unshifted_kept = 0;
        #[cfg(test)]
        { k.last_slack_text_hits = 0; }
        k.base_cache = None;
        k.in_retry = false;
    }
}

#[inline]
fn resize_no_zerofill<T: Clone>(v: &mut Vec<T>, n: usize, default: T) {
    reserve_twin_headroom(v, n, 64);
    if v.len() > n { v.truncate(n); } else if v.len() < n { v.resize(n, default); }
}
