//! Vector shape and decoded image/pixel leaf emission inside [`RuntimeCore::paint_content`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintContentShapeCoreExt for RuntimeCore {

    /// Returns the last painted revision recorded for `(node_id, node_epoch)` in this window's
    /// O(1) `painted_revs` table, or `None` when absent or stale. Never falls back to the shared
    /// `ShapeBuilder` revision so two windows sharing an `Rc<ShapeBuilder>` remain isolated even
    /// when a window's splice slot is absent after a non-recording or hidden pass.
    #[inline]
    fn shape_painted_rev(
        &self,
        node_id: NodeId,
        node_epoch: u32,
    ) -> Option<u64> {
        self.paint.fast.get().and_then(|fast| fast.painted_rev(node_id, node_epoch))
    }

    /// Whether any mounted versioned shape (`El::shape_with_rev`, `El::shape_with_live`,
    /// `El::live_shape`) has a revision newer than this window's last painted pass. O(1) when absent.
    #[inline]
    fn has_dirty_versioned_shape(&self) -> bool {
        self.tree.versioned_shape_nodes.iter().any(|&i| {
            self.tree.get_node(i).is_some_and(|n| {
                n.vis
                    .cold
                    .get()
                    .and_then(|vc| vc.shape_builder.as_ref())
                    .is_some_and(|sb| {
                        sb.is_versioned() && self.shape_painted_rev(n.id, n.epoch) != Some(sb.current_rev())
                    })
            })
        })
    }

    /// Whether any mounted **active** live shape (`El::live_shape` / `El::shape_with_live`) has a
    /// revision newer than this window's last painted pass. Passive `El::shape_with_rev` nodes are
    /// excluded so quiet/speculative idle skips hold passive bumps unchanged.
    #[inline]
    fn has_dirty_active_shape(&self) -> bool {
        self.tree.versioned_shape_nodes.iter().any(|&i| {
            self.tree.get_node(i).is_some_and(|n| {
                n.vis
                    .cold
                    .get()
                    .and_then(|vc| vc.shape_builder.as_ref())
                    .is_some_and(|sb| {
                        sb.is_active() && self.shape_painted_rev(n.id, n.epoch) != Some(sb.current_rev())
                    })
            })
        })
    }

    /// Whether any mounted passive versioned shape (`El::shape_with_rev`) has a revision newer
    /// than this window's last painted pass. O(1) when absent.
    #[inline]
    fn has_dirty_passive_shape(&self) -> bool {
        self.tree.versioned_shape_nodes.iter().any(|&i| {
            self.tree.get_node(i).is_some_and(|n| {
                n.vis
                    .cold
                    .get()
                    .and_then(|vc| vc.shape_builder.as_ref())
                    .is_some_and(|sb| {
                        sb.is_versioned()
                            && !sb.is_active()
                            && self.shape_painted_rev(n.id, n.epoch) != Some(sb.current_rev())
                    })
            })
        })
    }

    /// Whether a `loop_step` fast path must yield for a dirty shape under the current
    /// [`crate::el::PassiveShapeMode`]: any versioned shape in `Live`, active shapes in `Hold`.
    #[inline]
    fn has_dirty_shape_for_mode(&self) -> bool {
        if self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Live {
            self.has_dirty_versioned_shape()
        } else {
            self.has_dirty_active_shape()
        }
    }

    /// Snapshots versioned shape revisions once before `prepare_cache_layers` and `keep_begin` so
    /// concurrent updates or mid-paint bumps cannot skew keys within a single `build()` pass.
    #[inline]
    fn begin_versioned_shape_frame(&self) {
        if !self.tree.has_versioned_shapes() {
            return;
        }
        self.begin_versioned_shape_frame_cold();
    }

    #[cold]
    #[inline(never)]
    fn begin_versioned_shape_frame_cold(&self) {
        let mode = self.paint.passive_shape_mode;
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(sb) = self.tree.get_node(i).and_then(|n| n.vis.cold.get()).and_then(|vc| vc.shape_builder.as_ref()) {
                sb.begin_paint_frame(mode);
            }
        }
    }

    /// Clears any snapshotted per-pass revision cells on mounted versioned shapes.
    #[inline]
    fn clear_versioned_shape_frame_revs(&self) {
        if !self.tree.has_versioned_shapes() {
            return;
        }
        self.clear_versioned_shape_frame_revs_cold();
    }

    #[cold]
    #[inline(never)]
    fn clear_versioned_shape_frame_revs_cold(&self) {
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(sb) = self.tree.get_node(i).and_then(|n| n.vis.cold.get()).and_then(|vc| vc.shape_builder.as_ref()) {
                sb.clear_frame_rev();
            }
        }
    }

    /// Advances per-window `painted_revs` and `ShapeBuilder::last_painted_rev` for versioned
    /// shapes observed during this paint pass (`Live` for passive shapes, `Live` or `Hold` for
    /// active `LiveShape` / `LiveRev`). Runs in two passes so cloned nodes sharing one
    /// `Rc<ShapeBuilder>` in one window all record their exact frame/resolved revision before any
    /// builder's per-frame snapshot is consumed, and leaves missing/stale passive entries
    /// unrecorded during `Hold` rather than reading shared `last_painted_rev`.
    #[inline]
    fn finish_versioned_shape_frame(&mut self) {
        if !self.tree.has_versioned_shapes() {
            return;
        }
        self.finish_versioned_shape_frame_cold();
    }

    #[cold]
    #[inline(never)]
    fn finish_versioned_shape_frame_cold(&mut self) {
        let mode = self.paint.passive_shape_mode;
        let record_window = !self.paint.is_snapshot();
        // Pass 1: record per-window `painted_revs` (or isolated `headless_shape_revs` during
        // `step_headless` / `frame_snapshot`) from non-consuming per-frame snapshots across every
        // mounted node before any shared `Rc<ShapeBuilder>` snapshot is cleared.
        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.get_node(i) else { continue };
            let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()) else { continue };
            if !sb.is_versioned() {
                continue;
            }
            let rev = if sb.is_active() {
                if matches!(mode, crate::el::PassiveShapeMode::Live | crate::el::PassiveShapeMode::Hold) {
                    sb.frame_rev().or_else(|| sb.resolved_rev())
                } else {
                    None
                }
            } else if mode == crate::el::PassiveShapeMode::Live {
                sb.resolved_rev().or_else(|| sb.frame_rev())
            } else {
                // Never populate a missing or stale local passive entry during `Hold`/`Peek`
                // from shared `ShapeBuilder::last_painted_rev`; keep any existing same-epoch
                // entry or leave absent so this window stays dirty until it paints in `Live`.
                None
            };
            if let Some(rev) = rev {
                if record_window {
                    self.paint.fast.or_insert().record_painted_rev(n.id, n.epoch, rev);
                } else {
                    self.paint.fast.or_insert().headless_shape_revs.push((n.id, n.epoch, rev));
                }
            }
        }
        // Pass 2: update shared `ShapeBuilder::last_painted_rev` and clear per-frame snapshots
        // only after every node in this window has recorded its painted revision.
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(sb) = self
                .tree
                .get_node(i)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
            {
                if record_window {
                    sb.mark_live_painted_in_frame(mode);
                } else {
                    sb.clear_frame_rev();
                }
            }
        }
    }

    /// Repaints in [`crate::el::PassiveShapeMode::Live`] when a quiet/speculative step decided it
    /// must draw while a passive shape revision was held back.
    ///
    /// Preserves single-frame `PaintKeep` hit/miss totals, replays active text flights at the same
    /// `self.t`, resizes `marks` when tracked, and re-arms paced animated SVG icon wakes cleared
    /// by `begin_paint_frame`.
    fn repaint_dirty_versioned_shapes(&mut self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            if let Some(fast) = self.paint.fast.get_mut() { fast.last_repaint_spliced = false; }
        }
        if !self.has_dirty_versioned_shape() {
            return false;
        }
        if self.try_splice_dirty_versioned_shapes() {
            self.paint.keep.or_insert().record_shape_splice();
            return true;
        }
        let was_idle = self.paint.fast.get_mut().is_some_and(|fast| {
            let was = fast.idle_stamp.is_some();
            fast.invalidate_idle();
            was
        });
        self.paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;
        self.paint.spatial.pure_scroll_stamp = None;
        // Preserve `PaintKeep` reuse across the Hold -> Live fallback `build()`. If the Hold pass
        // mutated interaction tracks or landed off-screen virtual entrances, present those scene
        // deltas and record them in `PaintKeep::moved` before advancing `keep.frame` so only
        // touched nodes repaint instead of disabling `PaintKeep` (`second == true`) window-wide.
        if self.paint.fast.get().is_some_and(|fast| !fast.can_reuse_keep_same_frame()) {
            let prev_changed = self.scene.paint_changed().len();
            self.scene.present();
            self.paint
                .record_moved(self.scene.paint_changed()[prev_changed..].iter().copied());
            crate::runtime::hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        }
        self.paint.advance_keep_frame();
        self.paint.keep.or_insert().frame_hits = 0;
        self.paint.keep.or_insert().frame_misses = 0;
        self.paint.keep.or_insert().frame_unshifted_hits = 0;
        self.paint.keep.or_insert().record_double_build_shape();
        let prev_build_gen = self.tree.build_gen;
        let build_anim = self.build();
        if !self.motion.flights().is_empty() {
            let _ = self.paint.draw_text_flights(
                self.motion.flights_mut(),
                &self.tree,
                self.tree.geom(&self.commit.layout),
                &self.scene,
                &mut self.text,
                &mut self.images,
                &mut self.instances,
                self.env.scale,
                self.t,
                self.reduced_motion,
                self.viewport,
            );
            if self.track_marks {
                self.marks.resize(self.instances.len(), 0);
            }
            if let Some(fast) = self.paint.fast.get_mut() { fast.invalidate_upload_prefix(); }
        }
        self.note_atlas_miss_recovery();
        if self.tree.build_gen != prev_build_gen {
            self.images.end_frame();
        } else {
            self.images.end_overlay_frame();
        }
        self.motion.or_non_text_fill_animating(build_anim);
        if was_idle && self.motion.flights().is_empty() {
            let sources = self.motion.anim_sources();
            let other_anim = self.animating
                && (sources == 0 || (sources & !(AnimSource::LOOP | AnimSource::ICON_ANIM)) != 0);
            self.record_idle_paint_stamp(other_anim, self.animating, build_anim);
        }
        if let Some(at) = self.paint.icon_anim_wake() {
            self.wake_for_icon_anim(at);
        }
        true
    }

    /// Fail-closed in-place splice for active-shape-only (`LiveShape` / `LiveRev`) repaints on a
    /// clean resting frame. Snapshots active revisions once per pass, restricts to fixed-length
    /// independent leaf slices outside captured/transformed/retained/cached layers, validates all
    /// dirty leaves before mutating any state, and triggers a race re-wake if a concurrent bump
    /// lands between snapshot, resolve, and publish.
    fn try_splice_active_shapes_impl(&mut self) -> bool {
        struct ActivePatch {
            node_idx: usize,
            node_id: NodeId,
            node_epoch: u32,
            rev: u64,
            painted: bool,
            new_overlaps: bool,
            shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
            abs_start: usize,
            abs_end: usize,
            scratch_start: usize,
            scratch_end: usize,
            mark: u32,
        }

        let mode = self.paint.passive_shape_mode;
        if !self.tree.has_versioned_shapes()
            || !matches!(mode, crate::el::PassiveShapeMode::Live | crate::el::PassiveShapeMode::Hold)
            || !self.splice_frame_preconditions()
            || !self.images.all_shown_current()
        {
            return false;
        }
        let (_paint_time, _blend) = (
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint),
            crate::theme::scope(self.paint.srgb_blend),
        );
        self.begin_versioned_shape_frame();
        let s = self.env.scale;
        let scale_bits = s.to_bits();
        let srgb = self.paint.srgb_blend;
        let inst_len = self.instances.len();
        let mut scratch = self.paint.fast.get_mut().map_or_else(Vec::new, |fast| std::mem::take(&mut fast.splice_scratch));
        scratch.clear();
        let mut patches: Vec<ActivePatch> = Vec::with_capacity(self.tree.versioned_shape_nodes.len());
        let mut ok = true;

        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.get_node(i) else { ok = false; break };
            let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()) else {
                ok = false; break;
            };
            if !sb.is_active() {
                if mode == crate::el::PassiveShapeMode::Live
                    && self.shape_painted_rev(n.id, n.epoch) != Some(sb.current_rev())
                {
                    ok = false; break;
                }
                continue;
            }
            let snapped_rev = sb.frame_rev().unwrap_or_else(|| sb.current_rev());
            if self.shape_painted_rev(n.id, n.epoch) == Some(snapped_rev) {
                continue;
            }
            let Some((rec_id, rec_len, rec_inst, rec_inh, rec_keep)) = self.paint.keep.or_init().leaf_splice_info(i) else {
                ok = false; break;
            };
            let Some(&slot) = self.paint.fast.get().and_then(|fast| fast.shape_slots.get(&n.id)) else { ok = false; break };
            let Some(inh) = self.paint.inh_scratch.get(i).copied() else { ok = false; break };
            let in_cached_subtree = self.tree.has_cache
                && self.paint.cache_inside_scratch.get(i).copied().unwrap_or(true);
            if rec_id != n.id
                || rec_len != 1
                || slot.epoch != n.epoch
                || slot.inh != rec_inh
                || slot.scale_bits != scale_bits
                || slot.srgb != srgb
                || slot.in_open_layer
                || slot.in_open_cycle
                || slot.in_retained_capture
                || slot.isolate_sensitive
                || slot.emit.direct_turn.is_some()
                || !slot.emit.cover_is_none
                || self.paint.inh_mod_of(&inh).turn != 0
                || inh.in_cache()
                || inh.skip_paint()
                || inh.anchor_hidden()
                || self.paint.inh_cold_of(&inh).blur != 0.0
                || in_cached_subtree
                || !self.scene_presented_at(i, n.id).is_some_and(|p| p.draw.to_bits() == slot.emit.draw.to_bits())
                || self.scene_get(n.id, P_TRIM) != slot.emit.trim
            {
                ok = false; break;
            }
            if !slot.painted {
                if rec_inst[0] != rec_inst[1] || self.paint.seen.get(i).copied() != Some(false) {
                    ok = false; break;
                }
                patches.push(ActivePatch {
                    node_idx: i,
                    node_id: n.id,
                    node_epoch: n.epoch,
                    rev: snapped_rev,
                    painted: false,
                    new_overlaps: false,
                    shape_flags: Default::default(),
                    abs_start: 0,
                    abs_end: 0,
                    scratch_start: 0,
                    scratch_end: 0,
                    mark: 0,
                });
                continue;
            }
            let (Some(abs_start), Some(abs_end)) = (
                rec_inst[0].checked_add(slot.rel_inst[0]).map(|v| v as usize),
                rec_inst[0].checked_add(slot.rel_inst[1]).map(|v| v as usize),
            ) else {
                ok = false; break;
            };
            // Freshly emitted scratch instances are untagged; fall back when inside a spatial scope.
            if !rec_keep
                || self.paint.spatial.cur_sid_of(i) != 0
                || abs_start > abs_end
                || abs_end > rec_inst[1] as usize
                || rec_inst[1] as usize > inst_len
            {
                ok = false; break;
            }
            let wrapped_in_layer = abs_start > 0
                && self.instances.get(abs_start - 1).is_some_and(|q| q.kind() == Some(crate::render::Kind::Layer))
                && self.instances.get(abs_end).is_some_and(|q| q.kind() == Some(crate::render::Kind::LayerEnd));
            if wrapped_in_layer {
                ok = false; break;
            }
            let new_shape = sb.resolve(slot.emit.shape_size, s, mode);
            if new_shape.as_deref().is_some_and(shape_patch::shape_uses_outlines) {
                ok = false; break;
            }
            let spliced_rev = sb.resolved_rev().unwrap_or(snapped_rev);
            let new_overlaps = new_shape.as_deref().is_some_and(crate::Shape::overlaps);
            let scratch_start = scratch.len();
            let shape_flags = new_shape
                .as_deref()
                .map_or_else(Default::default, |shape| shape_patch::emit_shape_instances(&mut scratch, shape, &slot.emit, s, srgb, None));
            let scratch_end = scratch.len();
            let has_outline_glyph = scratch[scratch_start..scratch_end]
                .iter()
                .any(|q| q.kind() == Some(crate::render::Kind::Glyph) && q.radii[3] > 0.0);
            if has_outline_glyph || scratch_end - scratch_start != abs_end - abs_start {
                ok = false; break;
            }
            shape_patch::apply_shape_post(&mut scratch[scratch_start..scratch_end], &slot.post, srgb);
            let host_dots = self.paint.host_dot_cycles();
            let host_carets = self.paint.host_carets();
            if shape_patch::slice_overlaps_host_dot_cycles(&self.instances[abs_start..abs_end], host_dots)
                || shape_patch::slice_overlaps_host_dot_cycles(&scratch[scratch_start..scratch_end], host_dots)
                || shape_patch::slice_overlaps_host_carets(&self.instances[abs_start..abs_end], host_carets)
                || shape_patch::slice_overlaps_host_carets(&scratch[scratch_start..scratch_end], host_carets)
            {
                ok = false; break;
            }
            patches.push(ActivePatch {
                node_idx: i,
                node_id: n.id,
                node_epoch: n.epoch,
                rev: spliced_rev,
                painted: true,
                new_overlaps,
                shape_flags,
                abs_start,
                abs_end,
                scratch_start,
                scratch_end,
                mark: slot.post.mark,
            });
        }

        if !ok || patches.is_empty() || !self.images.all_shown_current() {
            self.clear_versioned_shape_frame_revs();
            scratch.clear();
            if scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = scratch; }
            return false;
        }

        let (pre_paint, pre_len) = (self.paint_count(), self.instances.len());
        let (mut dirty_min, mut dirty_max_end) = (pre_len, 0usize);
        for p in &patches {
            if p.painted {
                if p.abs_start < p.abs_end {
                    dirty_min = dirty_min.min(p.abs_start);
                    dirty_max_end = dirty_max_end.max(p.abs_end);
                }
                let new_slice = &scratch[p.scratch_start..p.scratch_end];
                self.instances[p.abs_start..p.abs_end].copy_from_slice(new_slice);
                if self.track_marks {
                    self.marks[p.abs_start..p.abs_end].fill(p.mark);
                    if p.mark != 0 && !new_slice.is_empty() {
                        self.paint.has_compositor_markers = true;
                    }
                }
                if let Some(slot) = self.paint.fast.get_mut().and_then(|fast| fast.shape_slots.get_mut(&p.node_id)) {
                    slot.had_overlaps = p.new_overlaps;
                }
                self.paint.fast.or_insert().record_painted_rev(p.node_id, p.node_epoch, p.rev);
                self.apply_keep_leaf_splice(p.node_idx, 0, new_slice, p.rev, p.shape_flags);
            } else {
                self.paint.fast.or_insert().record_painted_rev(p.node_id, p.node_epoch, p.rev);
                self.apply_keep_leaf_splice(p.node_idx, 0, &[], p.rev, Default::default());
            }
            if let Some(sb) = self.tree.get_node(p.node_idx)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
            {
                sb.mark_live_painted_at(p.rev);
            }
        }
        self.clear_versioned_shape_frame_revs();
        self.paint.keep.or_insert().cycles.begin(self.commit.commits);
        self.finish_upload_prefix_splice((pre_paint, pre_len), (dirty_min, dirty_max_end), false, false, false);
        let total = self.tree.live_len();
        let misses = patches.len().min(total);
        self.paint.keep.or_insert().frame_hits = (total - misses).min(u32::MAX as usize) as u32;
        self.paint.keep.or_insert().frame_misses = misses.min(u32::MAX as usize) as u32;
        scratch.clear();
        if scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = scratch; }
        if self.has_dirty_active_shape() {
            self.frame.live.waker().notify();
            if !self.frame.live.visible() {
                self.frame.live.set();
            }
        }
        true
    }

    #[inline]
    fn paint_box_shape_and_pixels(&mut self, i: usize, b: &LeafBox) {
        if let Some(fast) = self.paint.fast.get_mut() {
            fast.node_unshiftable_shape = false;
            fast.node_clip_culled_shape = false;
        }
        let n = self.tree.node(i);
        if !n.vis.has_shape() && n.vis.pixels.is_none() {
            return;
        }
        self.paint_box_shape_and_pixels_cold(i, b);
    }

    #[inline(never)]
    fn paint_box_shape_and_pixels_cold(&mut self, i: usize, b: &LeafBox) {
        let s = self.env.scale;
        let srgb = self.paint.srgb_blend;
        let now = self.t;
        let LeafBox {
            r,
            r_exact,
            origin_pt,
            shape_size,
            direct_turn,
            rigid,
            rigid_shift,
            snaps,
            radii,
            sc,
            o,
            draw,
            clip,
            fade,
            cover,
            scale_motion,
            still_exact,
            moving_to_one,
            gliding,
            pos_gliding,
            ..
        } = *b;
        let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
        let k_px = sc * s;
        let n = self.tree.node(i);
        let node_id = n.id;
        let is_versioned = self.tree.has_versioned_shapes()
            && n.vis
                .cold
                .get()
                .and_then(|vc| vc.shape_builder.as_ref())
                .is_some_and(|sb| sb.is_versioned());
        let resolved = n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode);
        if resolved.is_some() || is_versioned {
            let cull_clip = if self.paint.keep.or_init().cycles.open.is_some()
                || (self.paint.spatial.cur_sid() != 0 && self.paint.spatial.active_cull_local_rect().is_none())
            { clip } else { [b.shown_x[0], b.shown[0], b.shown_x[1], b.shown[1]] };
            let emit = shape_patch::ShapeEmitArgs {
                r, r_exact, origin_pt, shape_size, direct_turn, rigid, rigid_shift, snaps, sc,
                stroke_sc: b.stroke_sc, o, draw, clip, cull_clip, fade,
                cover_is_none: cover.is_none(), scale_motion, still_exact, moving_to_one,
                gliding, pos_gliding, trim: self.scene_get(node_id, P_TRIM),
            };
            let shape_start = self.instances.len() as u32;
            let had_overlaps = resolved.as_deref().is_some_and(crate::Shape::overlaps);
            if let Some(shape) = resolved.as_deref() {
                let flags = crate::runtime::paint::hooks::emit_shape_instances(&mut self.instances, shape, &emit, s, srgb, Some(&mut self.text.atlas.outlines));
                if flags.unquantized_tri {
                    self.paint.keep.or_insert().node_unquantized_tri = true;
                }
                if flags.unshiftable {
                    self.paint.fast.or_insert().node_unshiftable_shape = true;
                }
                if flags.clip_culled { self.paint.fast.or_insert().node_clip_culled_shape = true; }
            }
            if is_versioned {
                self.paint.fast.or_insert().pending_shape_slot = Some(shape_patch::PendingShapeSlot {
                    node_idx: i,
                    node_id,
                    abs_inst: [shape_start, self.instances.len() as u32],
                    had_overlaps,
                    emit,
                });
            }
        }
        let n = self.tree.node(i);
        if w > 0.0 && h > 0.0 && let Some(pixels) = &n.vis.pixels {
            let pixels_fit = n.vis.pixels_fit;
            let surface_place = n.vis.surface_place;
            let image_filter = n.vis.image_filter;
            let snap_u = if snaps && cover.is_none() { (1.0 - (sc - 1.0).abs() * 32.0).clamp(0.0, 1.0) } else { 0.0 };
            let exact_size = [(r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0)];
            let fit_for = |px_size: (u32, u32)| {
                let (rect, crop) = crate::pixels::fit_in_exact(
                    pixels_fit,
                    surface_place,
                    [r[0], r[1], w, h],
                    exact_size,
                    px_size,
                    snap_u,
                );
                let span = [crop[2] - crop[0], crop[3] - crop[1]];
                // The mip covers the whole image's drawn size, not just its visible window.
                let mip = if span[0] > 0.0 && span[1] > 0.0 { [rect[2] / span[0], rect[3] / span[1]] } else { [0.0; 2] };
                (rect, crop, span, mip)
            };
            let is_wrap = n.vis.pixels_wrap.is_some();
            let (mut rect, mut crop, border, wrap_param, mip_size, fit_radii, size_before) =
                if let Some(([rx, ry, rw, rh], wrap)) = n.vis.pixels_wrap {
                    let (bx, by, bw, bh) = (r[0] + rx * k_px, r[1] + ry * k_px, rw * k_px, rh * k_px);
                    let ok = bw > 0.0 && bh > 0.0 && bx.is_finite() && by.is_finite() && bw.is_finite() && bh.is_finite();
                    let mode = match wrap {
                        crate::PixelsWrap::Extend => crate::render::shader_consts::IMAGE_WRAP_EXTEND as f32,
                        crate::PixelsWrap::Repeat => crate::render::shader_consts::IMAGE_WRAP_REPEAT as f32,
                        crate::PixelsWrap::Mirror => crate::render::shader_consts::IMAGE_WRAP_MIRROR as f32,
                    };
                    let span = if ok { [0.0, 0.0, 1.0, 1.0] } else { [0.0; 4] };
                    ([r[0], r[1], w, h], span, [bx, by, bw, bh], mode, [bw, bh], false, (0, 0))
                } else if pixels_fit.is_some() {
                    let sz = pixels.size();
                    let (rect, crop, _, mip) = fit_for(sz);
                    (rect, crop, [0.0; 4], 1.0, mip, true, sz)
                } else {
                    ([r[0], r[1], w, h], [0.0, 0.0, 1.0, 1.0], [0.0; 4], 1.0, [w, h], false, (0, 0))
                };
            let mut span = [crop[2] - crop[0], crop[3] - crop[1]];
            let mut placed = if rect[2] > 0.0 && rect[3] > 0.0 && span[0] > 0.0 && span[1] > 0.0 {
                self.images.place_at_filtered_held(pixels, mip_size, Some(now), image_filter)
            } else {
                None
            };
            // Reconcile `fit_in_exact` against the exact frame placed by `place_at_filtered_held`
            // without taking a second `Pixels` lock: block/standalone pages carry their exact
            // `base_size`, and regular shelf pages with `!image.premultiplied` are strictly
            // un-mipped `FrameData::Rgba` / `SharedRgba` whose `image.rect[2..4]` is exact.
            if !is_wrap
                && pixels_fit.is_some()
                && let Some((image, _, held)) = &mut placed
            {
                let page = self.images.pages.get(image.page);
                let placed_size = if let Some(meta) = page.and_then(|p| p.block_meta()) {
                    Some((meta.base_size[0], meta.base_size[1]))
                } else if let Some(meta) = page.and_then(|p| p.standalone_meta()) {
                    Some((meta.base_size[0], meta.base_size[1]))
                } else if !image.premultiplied && page.is_some_and(|p| p.tail_meta().is_none()) {
                    Some((image.rect[2], image.rect[3]))
                } else {
                    None
                };
                if let Some(exact) = placed_size {
                    if exact != size_before {
                        (rect, crop, span, _) = fit_for(exact);
                    }
                } else if size_before == (0, 0)
                    || held.as_ref().is_some_and(|h| !self.images.can_hold(h))
                {
                    *held = None;
                }
            }
            let non_empty_draw = rect[2] > 0.0 && rect[3] > 0.0 && span[0] > 0.0 && span[1] > 0.0;
            if non_empty_draw
                && let Some((image, next, held)) = placed
            {
                if self.paint.cache_pixels.active {
                    match (next, &held) {
                        (None, Some(h)) => {
                            let (pid, pgen) = h.signature();
                            self.paint.cache_pixels.record(pixels, pid, pgen);
                        }
                        _ => self.paint.cache_pixels.unready = true,
                    }
                }
                self.paint.node_image = held.map_or(paint_keep::NodeImage::Unkeepable, paint_keep::NodeImage::Held);
                let pixels_tint = n.vis.pixels_tint;
                let ignores_invert = n.ignores_invert_colors();
                if let Some(at) = next {
                    self.wake_clock(now).arm_image_wake(&mut self.paint, &mut self.motion, at);
                }
                let [x, y, iw, ih] = image.rect.map(|v| v as f32);
                // A letterboxed image rounds its own, smaller corners.
                let half = rect[2].min(rect[3]) * 0.5;
                let mut flags = placed_image_flags(&image);
                if image_filter == crate::ImageFilter::Nearest {
                    flags |= crate::render::shader_consts::IMAGE_FLAG_NEAREST;
                }
                let fill = match pixels_tint {
                    Some(tint) => {
                        flags |= crate::render::shader_consts::IMAGE_FLAG_TINT;
                        premul(tint, o, srgb)
                    }
                    None => {
                        if self.host.system_invert_colors && ignores_invert {
                            flags |= crate::render::shader_consts::IMAGE_FLAG_INVERT;
                        }
                        [0.0, 0.0, 0.0, o]
                    }
                };
                let cx = crop[0] * iw;
                let cy = crop[1] * ih;
                let (border, wrap_param, uv) =
                    if !is_wrap && ((cx - cx.round()).abs() > 1e-4 || (cy - cy.round()).abs() > 1e-4) {
                        // Both the GPU shader and CPU painter truncate `uv.xy` to a whole texel.
                        // Route sub-texel crops through `IMAGE_WRAP_EXTEND` with the full image's
                        // placed rect in `border` so sampling starts at the exact fractional crop
                        // origin while staying clamped to the image's own atlas slot.
                        let bw = rect[2] / span[0];
                        let bh = rect[3] / span[1];
                        let bx = rect[0] - crop[0] * bw;
                        let by = rect[1] - crop[1] * bh;
                        if bw > 0.0 && bh > 0.0 && [bx, by, bw, bh].iter().all(|v| v.is_finite()) {
                            (
                                [bx, by, bw, bh],
                                crate::render::shader_consts::IMAGE_WRAP_EXTEND as f32,
                                [x, y, iw, ih],
                            )
                        } else {
                            (border, wrap_param, [x + cx.round(), y + cy.round(), span[0] * iw, span[1] * ih])
                        }
                    } else {
                        // The shader samples from a whole-texel origin; the span may be fractional.
                        (border, wrap_param, [x + cx.round(), y + cy.round(), span[0] * iw, span[1] * ih])
                    };
                self.instances.push(Instance {
                    rect,
                    radii: if fit_radii { radii.map(|v| v.min(half)) } else { radii },
                    fill,
                    border,
                    params: [image.page as f32, KIND_IMAGE, flags as f32, wrap_param],
                    uv,
                    clip,
                    fade: crate::render::pack_fade(fade, clip, clip),
                });
            } else {
                if self.paint.cache_pixels.active {
                    if let Some((pid, pgen)) = pixels.cache_signature() {
                        if non_empty_draw && pgen != 0 && pixels.size() != (0, 0) {
                            self.paint.cache_pixels.unready = true;
                        } else if !is_wrap || non_empty_draw {
                            self.paint.cache_pixels.record(pixels, pid, pgen);
                        }
                    } else {
                        self.paint.cache_pixels.unready = true;
                    }
                }
                self.paint.node_image = paint_keep::NodeImage::Unkeepable;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentShapeCoreExt {
    fn shape_painted_rev(&self, node_id: NodeId, node_epoch: u32) -> Option<u64>;
    fn has_dirty_versioned_shape(&self) -> bool;
    fn has_dirty_active_shape(&self) -> bool;
    fn has_dirty_passive_shape(&self) -> bool;
    fn has_dirty_shape_for_mode(&self) -> bool;
    fn begin_versioned_shape_frame(&self);
    fn begin_versioned_shape_frame_cold(&self);
    fn clear_versioned_shape_frame_revs(&self);
    fn clear_versioned_shape_frame_revs_cold(&self);
    fn finish_versioned_shape_frame(&mut self);
    fn finish_versioned_shape_frame_cold(&mut self);
    fn repaint_dirty_versioned_shapes(&mut self) -> bool;
    fn try_splice_active_shapes_impl(&mut self) -> bool;
    fn paint_box_shape_and_pixels(&mut self, i: usize, b: &LeafBox);
    fn paint_box_shape_and_pixels_cold(&mut self, i: usize, b: &LeafBox);
}
