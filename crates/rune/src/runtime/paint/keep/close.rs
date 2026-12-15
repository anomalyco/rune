//! Paint keep: closing a node's record once it and its subtree painted, and the end of a paint.
use super::*;

/// Computes `REC_FLAG_LAYOUT_VIS` in `keep_painted` (mirrors `shift::note_painted`'s `shift_vis`
/// without `!info.gliding`, plus `!no_pixel_snap`, `retired_size_frac == 0`, `!is_node_animating`).
fn compute_layout_vis(rt: &RuntimeCore, i: usize, info: shift::ShiftNode, unquantized_tri: bool, start: usize) -> bool {
    let (n, c) = (&rt.tree.nodes[i], rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]));
    if unquantized_tri || !info.can_snap || !info.unmasked || (info.isolate && !info.visible)
        || (info.hover_owner && info.effective_opacity <= 0.001) || n.vis_flags.no_pixel_snap()
        || n.collapsing() || !n.vis.cutouts.is_empty() || n.vis.clip.is_some_and(|f| f != [0.0; 4])
        || n.vis.grid.is_some() || n.growth.is_some()
        || n.vis.cold.get().is_some_and(|vc| vc.mask.is_some() || vc.motion_blur.is_some() || (rt.paint.native_dot_cycles && vc.dot_cycle.is_some()))
        || n.cold.get().is_some_and(|nc| nc.help_open || nc.rare.get().is_some_and(|r| r.retired_size_frac != 0))
        || (n.virtual_list() && (rt.paint.row_dy_at(i) != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        || matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting())
        || !c.scroll_dy_err.is_finite() || !c.scroll_rigid_err.is_finite() || !c.snap_phase_err.is_finite()
        || (c.growth_bottom.is_some() && n.vis.cold.get().is_some_and(|v| v.growth_card.is_some()))
        || (n.vis.tracks_press() && rt.scene.get(n.id, P_PRESS).unwrap_or(0.0) != 0.0)
        || rt.scene.store().is_node_animating(n.id)
    { return false; }
    if (n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some())
        && (!info.visible || (info.r[2] - info.r[0]).fract() != 0.0 || (info.r[3] - info.r[1]).fract() != 0.0
            || !info.r.iter().all(|&v| pixel_snap::quantize_px(v) == v))
    { return false; }
    rt.instances[start..].iter().all(|q| q.params[1] != crate::render::KIND_LAYER || (q.params[2] == 0.0 && q.params[3] == 0.0 && q.border[1] == 0.0 && q.radii == [0.0; 4]))
}

impl RuntimeCore {
    /// Node `i` painted itself (not yet its children): what it emitted, and what painting it
    /// found, say whether it can be copied.
    pub(in crate::runtime) fn keep_painted(&mut self, i: usize, painted_ok: bool, shift_node: Option<shift::ShiftNode>) {
        let node_image = std::mem::take(&mut self.paint.node_image);
        let node_unquantized_tri = std::mem::take(&mut self.paint.keep.node_unquantized_tri);
        let node_unshiftable_shape = std::mem::take(&mut self.paint.fast.node_unshiftable_shape);
        if !self.paint.keep.recording || self.paint.keep.in_lifted { return; }
        if let Some(info) = shift_node {
            shift::note_painted(
                self,
                i,
                info,
                crate::runtime::paint::shape::ShapeEmitFlags {
                    unquantized_tri: node_unquantized_tri,
                    unshiftable: node_unshiftable_shape,
                },
            );
        }
        let start = self.paint.keep.recs[i].inst_start as usize;
        let layout_vis = shift_node.is_some_and(|info| compute_layout_vis(self, i, info, node_unquantized_tri, start));
        let missed = self.text.atlas.missed();
        let k = &mut self.paint.keep;
        debug_assert_eq!(k.open.last().copied(), Some(i));
        let Some(&open_start) = k.open_starts.last() else { return; };
        if self.hit.hits.len() as u32 > open_start.hits
            || self.hit.wheel_hits.len() as u32 > open_start.wheel
            || self.hit.overlay_hits.len() as u32 > open_start.overlay
            || self.hit.help_hits.len() as u32 > open_start.help
            || self.hit.drop_hits.len() as u32 > open_start.drop
        {
            k.recs[i].set_own_hit(true);
        }
        let from = open_start.pages as usize;
        let (mut ok, mut img_insts) = (painted_ok && missed == k.node_missed, 0usize);
        for q in &self.instances[start..] {
            let kind = q.params[1];
            if kind == KIND_IMAGE {
                img_insts += 1;
            } else if kind == KIND_EFFECT || kind == crate::render::KIND_BACKDROP_BLUR || (kind == KIND_GLYPH && q.radii[3] > 0.0 && q.radii[3] != 1.0) {
                ok = false;
            } else if kind == KIND_GLYPH && q.radii[3] == 1.0 {
                k.has_outlines = true;
            } else if kind == KIND_GLYPH {
                let (page, texels) = (q.params[2] as u16, (q.rect[2] * if q.radii[0] == 1.0 { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                match k.pages[from..].iter_mut().find(|p| p.0 == page) {
                    Some(p) => p.1 += texels,
                    None => k.pages.push((page, texels)),
                }
            }
        }
        match node_image {
            NodeImage::Held(held) if img_insts == 1 => k.images.push(held),
            NodeImage::None if img_insts == 0 => {}
            _ => ok = false,
        }
        // Only non-clip unpainted omissions (waiting lazy paragraphs, landing text flights, omitted
        // inline images) clear `keep`; clipped text lines outside `cull_rect_px` are tracked in
        // `RetainedKeepState` without poisoning ancestor row/stack chains.
        if k.retained.take_node_unpainted() { ok = false; }
        let keep_ok = k.recs[i].keep() && ok;
        k.recs[i].set_keep(keep_ok);
        k.recs[i].set_layout_vis(layout_vis);
        if self.tree.nodes[i].elided.is_some() {
            k.recs[i].set_text_elided(true);
        }
    }

    /// Closes the records of the open subtrees node `next`'s parent isn't inside (all of them
    /// for None), with the layers they opened.
    pub(in crate::runtime) fn keep_close(&mut self, parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) {
        if !self.paint.keep.recording || self.paint.keep.in_lifted { return; }
        while let Some(&r) = self.paint.keep.open.last() {
            if let Some(Some(p)) = parent && r <= p { break; }
            while let Some(&(owner, start, surface_start)) = layers.last() {
                if owner < r { break; }
                layers.pop();
                let before = self.instances.len();
                let layer_opacity = self.instances[start].fill[3];
                let folded = if active_cache.is_some_and(|ac| ac.instance_start == start) {
                    let ac = active_cache.take().unwrap();
                    self.paint.close_cached_layer(&self.tree.nodes, &mut self.instances, &mut self.surfaces, &mut self.marks, self.track_marks, &mut self.text, self.commit.commit_gen(), ac, start, surface_start, glyph_count);
                    self.instances.len() < before
                } else {
                    !self.close_retained_ancestor_layer(start) && self.paint.end_paint_layer(&self.tree.nodes, &mut self.instances, &mut self.surfaces, &mut self.marks, start, surface_start)
                };
                // A scope folded into its one primitive took its marker out: what its subtree
                // recorded after the marker moved down one.
                if folded {
                    let owner_slot = self.retained_unmark_owner_slot(owner);
                    scan::unmark_after(&mut self.paint.keep, owner, start, owner_slot, layer_opacity);
                } else if self.instances.len() != before + 1 {
                    // A cached scope elided or replaced what it drew.
                    self.paint.keep.recs[owner].set_keep(false);
                }
            }
            self.paint.keep.open.pop();
            let open_start = self.paint.keep.open_starts.pop().expect("open_starts matches open");
            let k = &mut self.paint.keep;
            let (pages_end, images_end) = (k.pages.len() as u32, k.images.len() as u32);
            let rec = &mut k.recs[r];
            let inst_end = self.instances.len() as u32;
            let glyphs = (*glyph_count as u32) - open_start.glyphs;
            rec.store_ranges(&mut k.rec_extras, [
                [open_start.hits, self.hit.hits.len() as u32],
                [open_start.wheel, self.hit.wheel_hits.len() as u32],
                [open_start.overlay, self.hit.overlay_hits.len() as u32],
                [open_start.help, self.hit.help_hits.len() as u32],
                [open_start.drop, self.hit.drop_hits.len() as u32],
                [open_start.pages, pages_end],
                [open_start.images, images_end],
            ], glyphs, inst_end);
            let closed = *rec;
            if let Some(p) = self.tree.nodes[r].parent() {
                if !closed.keep() { k.recs[p].set_keep(false); }
                if !closed.layout_vis() { k.recs[p].set_layout_vis(false); }
                shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, r, p);
            }
            if self.retained_capture_is_node(r) { self.close_open_retained_capture(); }
            #[cfg(debug_assertions)]
            if self.paint.keep.verify.get(r).is_some_and(|&o| o != NONE) { self.keep_check(r); }
        }
    }

    /// The end of a paint: what was moved is painted, and what wasn't kept is said.
    pub(in crate::runtime) fn keep_end(&mut self) {
        self.paint.close_slide(self.instances.len(), self.env.scale);
        let n = self.tree.nodes.len();
        let k = &mut self.paint.keep;
        k.moved.clear();
        #[cfg(debug_assertions)]
        { k.verify_layout_shift = Vec::new(); }
        if !k.recording {
            k.frame_misses = k.frame_misses.saturating_add(n.min(u32::MAX as usize) as u32);
            k.commit_pass_telemetry();
            k.recs.clear();
            k.rec_extras.clear();
            k.shift_origins.clear();
            k.cur_max_id = 0;
            k.cur_nodes_gen = None;
            return;
        }
        k.cur_nodes_gen = Some(self.tree.nodes_gen());
        debug_assert!(k.open.is_empty() && k.open_starts.is_empty(), "paint closed every subtree");
        // Subtree ends: reuse `k.end` computed in `keep_begin` when `k.on`, else derive once.
        if k.on {
            for (rec, &end) in k.recs.iter_mut().zip(&k.end) { rec.end = end; }
        } else {
            let open = &mut k.open;
            for i in 0..n {
                let parent = self.tree.nodes[i].parent();
                while let Some(&r) = open.last() && parent.is_none_or(|p| r > p) {
                    k.recs[r].end = i as u32;
                    open.pop();
                }
                open.push(i);
            }
            for r in open.drain(..) { k.recs[r].end = n as u32; }
        }
        k.frame_hits = k.frame_hits.saturating_add(k.kept.min(u32::MAX as usize) as u32);
        k.frame_misses = k.frame_misses.saturating_add(n.saturating_sub(k.kept).min(u32::MAX as usize) as u32);
        k.commit_pass_telemetry();
        #[cfg(test)]
        {
            k.last_kept = k.kept;
        }
        if logging() {
            eprintln!("rune: paint keep: {} of {} nodes copied (on: {}; unfit {}, new {}, moved {}, rebuilt {}, rows {}, as they were {})", k.kept, n, k.on, k.why[0], k.why[1], k.why[2], k.why[3], k.why[4], k.why[5]);
            k.why = [0; 6];
        }
    }
}
