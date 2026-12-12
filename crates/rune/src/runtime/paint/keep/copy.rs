//! Paint keep: copying a subtree from the last paint, as it was or shifted, and the records
//! the next paint copies it from.
use super::*;

impl RuntimeCore {
    /// Node `i` inherits `pinh`: copies its subtree from the last paint when that's what it would
    /// paint, and returns how many nodes it holds.
    pub(in crate::runtime) fn keep_or_paint(&mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, glyph_count: &mut usize) -> Option<usize> {
        // Only a node that can be copied needs what it inherits.
        if !self.paint.keep.recording || self.paint.keep.in_lifted || !self.paint.keep.recs[i].keep { return None; }
        let (inh, inh_base) = scan::cached_inh_keys(&mut self.paint.keep.base_cache, &self.paint.inh_cold, &self.paint.pixel_snap, &self.tree.nodes, self.tree.has_sticky, &self.scroll.sticky_frame, i, pinh, pinh_clips, pcold_buf);
        self.paint.keep.recs[i].inh = inh;
        let sr = &mut self.paint.keep.shift[i];
        sr.inh_base = inh_base;
        sr.origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        let atlas_stamp = self.keep_atlas_stamp();
        if self.paint.keep.on && self.paint.keep.atlas_stamp != atlas_stamp { self.paint.keep.on = false; }
        let k = &self.paint.keep;
        if !k.on || !k.scan_flag(i, SCAN_CLEAN) { return None; }
        let o = k.old[i] as usize;
        let r = k.prev[o];
        let end = k.end[i] as usize;
        if !r.keep || r.end as usize - o != end - i || !self.retained_keep_slot_matches(r.capture_slot) { return None; }
        #[cfg(debug_assertions)]
        let force_copy = k.force_copy;
        // Inside a scaled layer: in-place copy requires a settled, steady, still layer; shifted
        // horizontal integer-pixel reuse is validated strictly inside `shift::plan`.
        let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let layer = pcold.snap_layer;
        let plan = if r.inh == inh {
            if layer != 0
                && (pinh.scale_motion != ScaleMotion::Still
                    || !self.paint.pixel_snap.layer_steady(layer))
            {
                return None;
            }
            if (k.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0 {
                let s = self.env.scale;
                let subpx_x = pcold.rigid_gliding[0] && {
                    let rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
                    (rx - rx.round()).abs() >= 1.0 / 256.0
                };
                let subpx_y = pcold.rigid_gliding[1] && {
                    let ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
                    (ry - ry.round()).abs() >= 1.0 / 256.0
                };
                if !self.text.draws_outline_glides() || !(subpx_x || subpx_y) || pcold.rigid_corr != [0.0; 2] {
                    return None;
                }
            }
            None
        } else {
            Some(shift::plan(self, i, o, pinh, pinh_clips, pcold, inh, inh_base)?)
        };
        if r.capture_slot != 0 {
            let sr = self.paint.keep.prev_shift[o];
            let shift_px = plan.map_or([0.0; 2], |p| [p.ddx_px, p.ddy_px]);
            if !self.retained_keep_can_copy(r, (i, o, end), ((sr.flags & shift::ANY_SEEN) != 0, sr.bounds, sr.cull, shift_px)) { return None; }
        }
        let r_imgs = r.images(&self.paint.keep.prev_rec_extras);
        let needs_images = r_imgs[1] > r_imgs[0] && plan.is_none_or(|p| p.mode == shift::ShiftMode::Visible);
        let imgs = r_imgs[0] as usize..r_imgs[1] as usize;
        #[cfg(debug_assertions)]
        if !force_copy {
            if needs_images && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h)) {
                return None;
            }
            // Checked as one: what it holds paints as it does, inside it.
            let (a, b) = self.paint.keep.verify_span;
            if !(a..b).contains(&i) {
                self.paint.keep.verify[i] = o as u32;
                self.paint.keep.verify_shift[i] = plan;
                self.paint.keep.verify_span = (i, end);
                self.paint.keep.kept += end - i;
                if plan.is_none() {
                    self.paint.keep.unshifted_kept += end - i;
                }
            }
            return None;
        }
        if needs_images && !self.images.hold_all(&self.paint.keep.prev_images[imgs]) {
            return None;
        }
        if (self.paint.keep.prev_shift[o].flags & shift::HAS_UNBOXED_SHAPE) != 0
            && self.paint.has_open_retained_capture()
        {
            self.paint.fast.retained_unshiftable_shape = true;
        }
        match plan {
            None => self.keep_copy(i, o, end, glyph_count),
            Some(plan) => shift::copy_shifted(self, i, o, end, plan, glyph_count),
        }
        self.paint.keep.hi = self.paint.keep.hi.max(end);
        Some(end - i)
    }

    pub(in crate::runtime::paint) fn begin_kept_copy(&mut self, o: usize) -> (PaintRec, KeepBases) {
        let k = &mut self.paint.keep;
        k.open.pop();
        k.open_starts.pop();
        (k.prev[o], [self.instances.len(), self.hit.hits.len(), self.hit.wheel_hits.len(), self.hit.overlay_hits.len(), self.hit.help_hits.len(), self.hit.drop_hits.len(), k.pages.len(), k.images.len()])
    }

    pub(in crate::runtime::paint) fn finish_kept_copy(&mut self, i: usize, o: usize, len: usize, r_inst0: u32, inst_at: usize, dot_shift: Option<[f32; 2]>) {
        // Copying popped `i` from `k.open` and skipped `keep_close`, so fold its shift
        // metadata (INNER_CLIP, bounds, cull, hits, visibility) into its freshly painted parent.
        let k = &mut self.paint.keep;
        if let Some(p) = self.tree.nodes[i].parent() {
            let closed = k.recs[i];
            k.recs[p].keep &= closed.keep;
            shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, i, p);
        }
        k.kept += len;
        if let Some(delta) = dot_shift { self.keep_copy_dot_cycles(i, o, len, r_inst0, inst_at, delta); }
    }

    fn keep_copy(&mut self, i: usize, o: usize, end: usize, glyph_count: &mut usize) {
        let len = end - i;
        let (r, bases) = self.begin_kept_copy(o);
        shift::copy_kept_visible(self, r, bases, glyph_count, None);
        if (self.paint.keep.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0 {
            for j in i..end {
                if self.tree.nodes[j].text().is_some() {
                    self.text.keep_outline_moving(self.tree.nodes[j].id.0);
                }
            }
            self.paint.keep.has_outlines = true;
        }
        let paint = &mut self.paint;
        paint.drawn[i..end].copy_from_slice(&paint.keep.drawn[o..o + len]);
        paint.copy_kept_drawn_scale(i, o, len);
        paint.copy_kept_seen(i, o, len);
        paint.inh_scratch[i..end].copy_from_slice(&paint.keep.inh[o..o + len]);
        let has_cold = !paint.keep.inh_cold.is_empty();
        let has_clips = !paint.keep.inh_clips.is_empty();
        if has_cold || has_clips {
            let mut last_cold = (0u32, 0u32);
            let mut last_clip = (0u16, 0u16);
            for d in 0..len {
                let idx = i + d;
                if has_cold {
                    let old = paint.inh_scratch[idx].cold;
                    if old != 0 {
                        let mapped = if old == last_cold.0 {
                            last_cold.1
                        } else if let Some(&cached) = paint.keep.cold_remap.get(old as usize - 1) && cached != 0 {
                            let m = cached - 1;
                            last_cold = (old, m);
                            m
                        } else {
                            let m = shift::remap_kept_inh_cold_one(&self.tree.nodes, &paint.inh_scratch, &mut paint.inh_cold, &paint.keep, (i, o, idx), old, &mut last_cold);
                            if let Some(enc) = m.checked_add(1)
                                && let Some(slot) = paint.keep.cold_remap.get_mut(old as usize - 1)
                            {
                                *slot = enc;
                            }
                            m
                        };
                        paint.inh_scratch[idx].cold = mapped;
                    }
                }
                if has_clips {
                    let old_cid = paint.inh_scratch[idx].clip_id;
                    if old_cid != inh::CLIP_DEFAULT && old_cid != inh::CLIP_OVERFLOW {
                        if old_cid == last_clip.0 {
                            paint.inh_scratch[idx].clip_id = last_clip.1;
                        } else if let Some(&cached) = paint.keep.clip_remap.get((old_cid - 1) as usize) && cached != 0 {
                            paint.inh_scratch[idx].clip_id = cached;
                            last_clip = (old_cid, cached);
                        } else {
                            let (c, pc) = paint.keep.inh_clips[(old_cid - 1) as usize];
                            let parent_cid = self.tree.nodes[idx].parent().map_or(inh::CLIP_DEFAULT, |pr| paint.inh_scratch[pr].clip_id);
                            if let Some(new_cid) = inh::store_inh_clips_inline(&mut paint.inh_clips, parent_cid, c, pc) {
                                paint.inh_scratch[idx].clip_id = new_cid;
                                if let Some(slot) = paint.keep.clip_remap.get_mut((old_cid - 1) as usize) {
                                    *slot = new_cid;
                                }
                                last_clip = (old_cid, new_cid);
                            } else {
                                let mut cur_cold = *paint.inh_cold_of(&paint.inh_scratch[idx]);
                                let new_cid = inh::store_inh_clips_into(&mut paint.inh_clips, parent_cid, c, pc, &mut cur_cold);
                                paint.inh_scratch[idx].clip_id = new_cid;
                                let cur_c = paint.inh_scratch[idx].cold;
                                let new_cold = paint.store_inh_cold(cur_c, cur_cold);
                                paint.inh_scratch[idx].cold = new_cold;
                            }
                        }
                    }
                }
            }
        }
        if self.tree.has_sticky {
            self.scroll.sticky_frame.copy_range_from_cached(i, o, len, &paint.keep.sticky_frame, &mut paint.keep.sticky_remap);
        }
        // Records for the next paint, as if it had painted them here.
        let k = &mut paint.keep;
        k.shift[i..end].copy_from_slice(&k.prev_shift[o..o + len]);
        let root_up = self.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32);
        let root_starts = r.extra_starts(&k.prev_rec_extras);
        let deltas = reclip::RebaseDeltas::new(r.inst[0], root_starts, bases, o, i);
        let prev_recs = &k.prev[o..o + len];
        let dst_recs = &mut k.recs[i..end];
        let prev_extras = &k.prev_rec_extras;
        let cur_extras = &mut k.rec_extras;
        for (d, (dst, &p)) in dst_recs.iter_mut().zip(prev_recs).enumerate() {
            *dst = p.rebase_with_deltas(
                &deltas,
                prev_extras,
                cur_extras,
                if d == 0 { root_up } else { p.up },
                p.inh,
                true,
            );
        }
        k.unshifted_kept += len;
        self.finish_kept_copy(i, o, len, r.inst[0], bases[0], Some([0.0, 0.0]));
    }
}
