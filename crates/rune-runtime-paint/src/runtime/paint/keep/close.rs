//! Paint keep: closing a node's record once it and its subtree painted, and the end of a paint.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintKeepCloseCoreExt for RuntimeCore {
    /// Node `i` painted itself (not yet its children): what it emitted, and what painting it
    /// found, say whether it can be copied.
    fn keep_painted(&mut self, i: usize, painted_ok: bool, shift_node: Option<shift::ShiftNode>) {
        let node_image = std::mem::take(&mut self.paint.node_image);
        let (node_unshiftable_shape, node_clip_culled_shape) = self.paint.fast.get_mut().map_or((false, false), |fast| {
            (std::mem::take(&mut fast.node_unshiftable_shape), std::mem::take(&mut fast.node_clip_culled_shape))
        });
        let (node_unquantized_tri, open_start, inst_start, capture_slot) = {
            let k = self.paint.keep.or_insert();
            let node_unquantized_tri = std::mem::take(&mut k.node_unquantized_tri);
            if !k.recording || k.in_lifted { return; }
            debug_assert_eq!(k.open.last().copied(), Some(i));
            let Some(&open_start) = k.open_starts.last() else { return; };
            let rec = k.recs[i];
            (node_unquantized_tri, open_start, rec.inst_start as usize, rec.capture_slot())
        };
        let noted = match shift_node {
            Some(info) => shift::note_painted(
                self,
                i,
                info,
                crate::runtime::paint::shape::ShapeEmitFlags {
                    unquantized_tri: node_unquantized_tri,
                    unshiftable: node_unshiftable_shape,
                    clip_culled: node_clip_culled_shape,
                },
                open_start.pages as usize,
                inst_start,
                capture_slot,
            ),
            None => shift::NotePainted::EMPTY,
        };
        let missed = self.text.atlas.missed();
        let k = self.paint.keep.or_insert();
        if self.hit.hits.len() as u32 > open_start.hits
            || self.hit.wheel_hits.len() as u32 > open_start.wheel
            || self.hit.overlay_hits.len() as u32 > open_start.overlay
            || self.hit.help_hits.len() as u32 > open_start.help
            || self.hit.drop_hits.len() as u32 > open_start.drop
        {
            k.recs[i].set_own_hit(true);
        }
        if noted.has_outlines {
            k.has_outlines = true;
        }
        if noted.has_marker {
            k.recs[i].set_has_marker(true);
        }
        let mut ok = painted_ok
            && missed == k.node_missed
            && noted.inst_keep_ok
            && !(noted.has_outlines && self.text.is_landing_text(self.tree.node(i).id.0));
        match node_image {
            NodeImage::Held(held) if noted.img_insts == 1 => k.images.push(held),
            NodeImage::None if noted.img_insts == 0 => {}
            _ => ok = false,
        }
        // Only non-clip unpainted omissions (waiting lazy paragraphs, landing text flights, omitted
        // inline images) clear `keep`; clipped text lines outside `cull_rect_px` are tracked in
        // `RetainedKeepState` without poisoning ancestor row/stack chains.
        if k.retained.take_node_unpainted() { ok = false; }
        let keep_ok = k.recs[i].keep() && ok;
        k.recs[i].set_keep(keep_ok);
        k.recs[i].set_layout_vis(noted.layout_vis);
        if self.tree.node(i).elided.is_some() {
            k.recs[i].set_text_elided(true);
        }
        if !k.cur_virtual_origins.is_empty() && i < k.cur_scene_stamps.len() {
            k.cur_scene_stamps[i] = buffers::SceneStamp::capture(&self.scene, self.tree.node(i));
        }
    }

    /// Closes the records of the open subtrees node `next`'s parent isn't inside (all of them
    /// for None), with the layers they opened.
    fn keep_close(&mut self, parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) {
        let k = self.paint.keep.or_init();
        if !k.recording || k.in_lifted { return; }
        let mut next_r = k.open.last().copied();
        while let Some(r) = next_r {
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
                    self.paint.invalidate_retained_stationary_after(start);
                    let owner_slot = self.retained_unmark_owner_slot(owner);
                    let k = self.paint.keep.or_insert();
                    k.invalidate_clean_inst_spans_from(start);
                    scan::unmark_after(k, owner, start, owner_slot, layer_opacity);
                } else if self.instances.len() != before + 1 {
                    // A cached scope elided or replaced what it drew.
                    self.paint.invalidate_retained_stationary_after(start);
                    let k = self.paint.keep.or_insert();
                    k.invalidate_clean_inst_spans_from(start);
                    k.recs[owner].set_keep(false);
                }
            }
            let k = self.paint.keep.or_insert();
            k.open.pop();
            let open_start = k.open_starts.pop().expect("open_starts matches open");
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
            debug_assert!(
                !k.subtree_unfit.get(r).copied().unwrap_or(false) || !closed.keep(),
                "paint keep: subtree_unfit node {r} stayed keepable",
            );
            if let Some(p) = self.tree.node(r).parent() {
                if !closed.keep() { k.recs[p].set_keep(false); }
                if !closed.layout_vis() { k.recs[p].set_layout_vis(false); }
                if closed.has_marker() { k.recs[p].set_has_marker(true); }
                shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, r, p);
            }
            next_r = k.open.last().copied();
            #[cfg(debug_assertions)]
            let should_verify = k.verify.get(r).is_some_and(|&o| o != NONE);
            if self.retained_stationary_span_active() { self.close_retained_stationary_span_if_node(r); }
            if self.retained_capture_is_node(r) { self.close_open_retained_capture(); }
            #[cfg(debug_assertions)]
            if should_verify { self.keep_check(r); }
        }
    }

    /// The end of a paint: what was moved is painted, and what wasn't kept is said.
    fn keep_end(&mut self) {
        self.paint.close_slide(self.instances.len(), self.env.scale);
        let n = self.tree.nodes.len();
        let k = self.paint.keep.or_insert();
        k.moved.clear();
        #[cfg(debug_assertions)]
        { k.verify_layout_shift = Vec::new(); }
        if !k.recording {
            k.frame_misses = k.frame_misses.saturating_add(n.min(u32::MAX as usize) as u32);
            k.commit_pass_telemetry();
            k.recs.clear();
            k.rec_extras.clear();
            k.shift_origins.clear();
            k.cur_virtual_origins.clear();
            k.stepped_virtual_origins.clear();
            k.cur_scene_stamps.clear();
            k.cur_bank_stamps.clear();
            k.bank.finish_capture(None, 0, 0);
            k.cur_max_id = 0;
            k.cur_nodes_gen = None;
            return;
        }
        k.cur_nodes_gen = Some(self.tree.nodes_gen());
        // Match `keep_begin`'s `frame_enabled`/`prev_had_spatial` gate so we skip capturing unread
        // stamps; if `keep_begin` later unlocks non-spatial frames, drop both clauses together.
        if super::bank::ENABLED
            && n >= super::bank::MIN_BANK_NODES
            && !k.has_lifted
            && !k.retained.has_cur()
            && !self.paint.spatial.is_active_entries()
            && !self.paint.spatial.frame_enabled
            && !self.paint.spatial.prev_had_spatial
        {
            let geom = self.tree.geom(&self.commit.layout);
            let scene_pending = self.scene.has_pending_present();
            let defer_pending = self.commit.memo_reuse.has_pending_defer_patches();
            let (keep_slot, inh) = (&mut self.paint.keep, &self.paint.inh_scratch);
            let k = keep_slot.or_insert();
            let guard = super::bank::StampGuard {
                text_fill_gen: self.tree.text_fill_gen,
                text_release_gen: self.tree.text_release_gen,
                eager_cull_release_gen: self.commit.eager_scroll_cull.release_gen,
                defer_patch_gen: self.commit.memo_reuse.defer_patch_gen,
                defer_flag_gen: self.commit.memo_reuse.defer_flag_gen,
                store_mut_gen: self.scene.store_mut_gen(),
                track_remove_gen: self.scene.store().track_remove_gen(),
                live_track_count: self.scene.store().track_len(),
                text_epoch: self.text.text_epoch(),
                key: k.key,
                has_sticky: self.tree.has_sticky,
            };
            let next_guard = (!scene_pending && !defer_pending && guard.key.is_some()).then_some(guard);
            if k.cur_bank_stamps.len() == n
                && (!k.swapped_from_bank || k.bank_text_release_gen == self.tree.text_release_gen)
            {
                super::bank::mask_snap_off(&mut k.cur_bank_stamps, &self.tree.nodes, inh);
                k.bank.finish_capture(next_guard, 0, n);
                #[cfg(debug_assertions)]
                {
                    let mut expected = Vec::new();
                    super::bank::capture_all(&mut expected, &mut k.bank, &self.scene, &self.tree.nodes, geom, &self.text, inh);
                    debug_assert!(k.cur_bank_stamps == expected, "pre-captured BankStamp diverged from capture_all");
                }
            } else if !k.swapped_from_bank
                && k.on
                && next_guard.is_some()
                && k.stepped_virtual_origins.is_empty()
                && k.prev_bank_stamps.len() == k.prev.len()
                && k.bank.can_capture_incremental(guard)
            {
                let incremental = super::bank::capture_incremental(
                    &mut k.cur_bank_stamps,
                    &k.prev_bank_stamps,
                    &k.prev,
                    &k.old,
                    &k.scan_flags,
                    &mut k.bank,
                    &self.scene,
                    &self.tree.nodes,
                    geom,
                    &self.text,
                    inh,
                );
                let (copied, recomputed) = match incremental {
                    Some(counts) => counts,
                    None => {
                        super::bank::capture_all(
                            &mut k.cur_bank_stamps,
                            &mut k.bank,
                            &self.scene,
                            &self.tree.nodes,
                            geom,
                            &self.text,
                            inh,
                        );
                        (0, n)
                    }
                };
                k.bank.finish_capture(next_guard, copied, recomputed);
                #[cfg(debug_assertions)]
                if incremental.is_some() {
                    let mut expected = Vec::new();
                    super::bank::capture_all(&mut expected, &mut k.bank, &self.scene, &self.tree.nodes, geom, &self.text, inh);
                    debug_assert!(k.cur_bank_stamps == expected, "incremental BankStamp diverged from capture_all");
                }
            } else {
                super::bank::capture_all(
                    &mut k.cur_bank_stamps,
                    &mut k.bank,
                    &self.scene,
                    &self.tree.nodes,
                    geom,
                    &self.text,
                    inh,
                );
                k.bank.finish_capture(next_guard, 0, n);
            }
        } else {
            k.cur_bank_stamps.clear();
            k.bank.finish_capture(None, 0, 0);
        }
        let k = self.paint.keep.or_insert();
        debug_assert!(k.open.is_empty() && k.open_starts.is_empty(), "paint closed every subtree");
        // Subtree ends: reuse `k.end` computed in `keep_begin` when `k.on`, else derive once.
        if k.on {
            for (rec, &end) in k.recs.iter_mut().zip(&k.end) { rec.end = end; }
        } else {
            let open = &mut k.open;
            for i in 0..n {
                let parent = self.tree.node(i).parent();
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
        #[cfg(any(test, feature = "test-helpers"))]
        {
            k.last_kept = k.kept;
        }
        if logging() {
            eprintln!("rune: paint keep: {} of {} nodes copied (on: {}; unfit {}, new {}, moved {}, rebuilt {}, rows {}, as they were {})", k.kept, n, k.on, k.why[0], k.why[1], k.why[2], k.why[3], k.why[4], k.why[5]);
            k.why = [0; 6];
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepCloseCoreExt {
    fn keep_painted(&mut self, i: usize, painted_ok: bool, shift_node: Option<shift::ShiftNode>);
    fn keep_close(&mut self, parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize);
    fn keep_end(&mut self);
}
