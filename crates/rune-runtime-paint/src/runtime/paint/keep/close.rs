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
                    needs_images: false,
                    deferred_mask: false,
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
        let keep_ok = k.recs[i].keep() && ok;
        k.recs[i].set_keep(keep_ok);
        k.recs[i].set_layout_vis(noted.layout_vis);
        if self.tree.node(i).elided.is_some() {
            k.recs[i].set_text_elided(true);
        }
        if !k.cur_virtual_origins.is_empty() && i < k.cur_scene_stamps.len() {
            k.cur_scene_stamps[i] = buffers::SceneStamp::capture(scene_access::SceneReadCtx::new(&self.tree, &self.commit.layout, &self.scene), self.tree.node(i));
        }
    }

    /// Closes the records of the open subtrees node `next`'s parent isn't inside (all of them
    /// for None), with the layers they opened.
    fn keep_close(&mut self, parent: Option<Option<usize>>, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>, glyph_count: &mut usize) {
        let k = self.paint.keep.or_init();
        if !k.recording || k.in_lifted { return; }
        let mut next_r = k.open.last().copied();
        while let Some(r) = next_r {
            if let Some(Some(p)) = parent && (r == p || self.tree.contains_descendant(r, p)) { break; }
            while let Some(&(owner, start, surface_start)) = layers.last() {
                if owner != r && !self.tree.contains_descendant(r, owner) { break; }
                layers.pop();
                let before = self.instances.len();
                let layer_opacity = self.instances[start].fill[3];
                let folded = if active_cache.is_some_and(|ac| ac.instance_start == start) {
                    let ac = active_cache.take().unwrap();
                    self.paint.close_cached_layer(&self.tree, &mut self.instances, &mut self.surfaces, &mut self.marks, self.track_marks, &mut self.text, &mut self.images, self.commit.commit_gen(), ac, start, surface_start, glyph_count);
                    self.instances.len() < before
                } else {
                    self.paint.end_paint_layer(&self.tree, &mut self.instances, &mut self.surfaces, &mut self.marks, start, surface_start)
                };
                // A scope folded into its one primitive took its marker out: what its subtree
                // recorded after the marker moved down one.
                if folded {
                    let state::PaintState { keep, layer_paint_order, lifted_anchors, fast, .. } = &mut self.paint;
                    let k = keep.or_insert();
                    let owner_slot = k.recs[owner].capture_slot();
                    let lifted = if layer_paint_order.is_empty() { &[][..] } else { lifted_anchors.as_slice() };
                    k.invalidate_clean_inst_spans_from(start);
                    scan::unmark_after(&self.tree, k, owner, start, owner_slot, layer_opacity, lifted);
                    if self.tree.has_versioned_shapes()
                        && let Some(fast) = fast.get_mut()
                        && !fast.shape_slots.is_empty()
                    {
                        for (&id, slot) in &mut fast.shape_slots {
                            if slot.turned_splice_ok
                                && let Some(j) = self.tree.slot_of_id(id)
                                && (j == owner || self.tree.contains_descendant(owner, j))
                            {
                                slot.turned_splice_ok = false;
                            }
                        }
                    }
                } else {
                    if self.instances.len() != before + 1 {
                        // A cached scope elided or replaced what it drew.
                        let k = self.paint.keep.or_insert();
                        k.invalidate_clean_inst_spans_from(start);
                        k.recs[owner].set_keep(false);
                    }
                    if self.paint.spatial.has_open() {
                        #[cfg(debug_assertions)]
                        {
                            let n = self.tree.node(owner);
                            let (id, reason) = (n.id, crate::runtime::paint::spatial::spill_warn::describe_layer_spill(n));
                            self.paint.spatial.mark_active_spilled_for(id, reason);
                        }
                        self.spill_active_spatial();
                        if self.paint.spatial.needs_retry { return; }
                    }
                }
            }
            let k = self.paint.keep.or_insert();
            k.open.pop();
            let open_start = k.open_starts.pop().expect("open_starts matches open");
            let (pages_end, images_end) = (k.pages.len() as u32, k.images.len() as u32);
            let rec = &mut k.recs[r];
            let inst_end = self.instances.len() as u32;
            let glyphs = (*glyph_count as u32) - open_start.glyphs;
            if k.on && !k.has_lifted && !k.swapped_from_bank && k.last_same_topo && r < k.subtree_len.len() {
                rec.subtree_len = k.subtree_len[r];
            }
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
                shift::fold_into_parent_in(&self.tree, &mut k.shift, closed, r, p);
            }
            next_r = k.open.last().copied();
            #[cfg(debug_assertions)]
            let should_verify = k.verify.get(r).is_some_and(|&o| o != NONE);
            #[cfg(debug_assertions)]
            if should_verify { self.keep_check(r); }
        }
    }

    /// The end of a paint: what was moved is painted, and what wasn't kept is said.
    fn keep_end(&mut self) {
        self.paint.close_slide(self.instances.len(), self.env.scale);
        rune_runtime::runtime::anchor::layout::incremental::validate_place_clean_gens(
            &self.tree,
            self.commit.eager_scroll_cull.release_gen,
            self.frame.live_layout_gen,
        );
        let (n, cap) = (self.tree.live_len(), self.tree.slot_cap());
        let k = self.paint.keep.or_insert();
        for sl in &mut k.cycles.slides {
            if let Some((_, nid, _)) = sl.spatial_scroll()
                && let Some(st) = self.scroll.scrolls.get(&nid)
                && st.offset.is_finite()
            {
                sl.set_spatial_raw_y((st.offset + 0.0).to_bits());
            }
        }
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
            k.cur_topo.clear();
            k.cur_topo_gen = None;
            k.pending_topo.clear();
            k.cur_dense_preorder = false;
            k.cur_dense_sub.clear();
            k.cur_root_slot = None;
            return;
        }
        let nodes_gen = self.tree.nodes_gen();
        k.cur_nodes_gen = Some(nodes_gen);
        k.cur_root_slot = self.tree.root_slot().map(|r| r as u32);
        topo::sync_cur_topo(k, &self.tree, nodes_gen);
        // Match `keep_begin`'s `frame_enabled`/`prev_had_spatial` gate so we skip capturing unread
        // stamps; if `keep_begin` later unlocks non-spatial frames, drop both clauses together.
        if super::bank::ENABLED
            && n >= super::bank::MIN_BANK_NODES
            && !k.has_lifted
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
            if k.cur_bank_stamps.len() == cap
                && (!k.swapped_from_bank || k.bank_text_release_gen == self.tree.text_release_gen)
            {
                super::bank::mask_snap_off(&mut k.cur_bank_stamps, &self.tree, inh);
                k.bank.finish_capture(next_guard, 0, n);
                #[cfg(debug_assertions)]
                {
                    // Reuse the now-dead `prev_bank_stamps` twin buffer so debug verification stays zero-alloc.
                    super::bank::capture_all(&mut k.prev_bank_stamps, &mut k.bank, &self.scene, &self.tree, geom, &self.text, inh);
                    debug_assert!(k.cur_bank_stamps == k.prev_bank_stamps, "pre-captured BankStamp diverged from capture_all");
                    k.prev_bank_stamps.clear();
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
                    &self.tree,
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
                            &self.tree,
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
                    // Reuse the now-dead `prev_bank_stamps` twin buffer so debug verification stays zero-alloc.
                    super::bank::capture_all(&mut k.prev_bank_stamps, &mut k.bank, &self.scene, &self.tree, geom, &self.text, inh);
                    debug_assert!(k.cur_bank_stamps == k.prev_bank_stamps, "incremental BankStamp diverged from capture_all");
                    k.prev_bank_stamps.clear();
                }
            } else {
                super::bank::capture_all(
                    &mut k.cur_bank_stamps,
                    &mut k.bank,
                    &self.scene,
                    &self.tree,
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
        // Subtree lengths: reuse `k.subtree_len` from `keep_begin` when `k.on`, else derive once.
        let present_count = self.tree.present_count();
        let recomputed = !k.on || k.subtree_len.len() != cap || k.end_present_count != present_count;
        if recomputed {
            k.cur_dense_preorder = topo::compute_subtree_lens(&self.tree, &mut k.subtree_len, &mut k.cur_dense_sub);
            k.end_present_count = present_count;
            k.end_nodes_gen = Some(nodes_gen);
        }
        // Under identical topology to the prior completed recorded paint (`prev_topo_gen` only
        // advances in `keep_begin` under `same_topo_known`), copied records preserve `subtree_len`
        // from `k.prev` and freshly painted records populated it in `keep_close`.
        let skip_subtree_fill = !recomputed
            && k.last_same_topo
            && !k.has_lifted
            && !k.swapped_from_bank
            && !k.in_retry
            && k.deferred_recs_stamp.is_none()
            && k.prev.len() == cap
            && k.prev_topo_gen == Some(nodes_gen);
        if !skip_subtree_fill {
            for i in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
                k.recs[i].subtree_len = k.subtree_len[i];
            }
        } else {
            #[cfg(debug_assertions)]
            for i in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
                debug_assert_eq!(k.recs[i].subtree_len, k.subtree_len[i], "paint keep: skipped subtree_len fill diverged at slot {i}");
            }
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
