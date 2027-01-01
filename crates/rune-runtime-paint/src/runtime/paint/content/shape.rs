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
        let mode = self.paint.passive_shape_mode;
        if !self.tree.has_versioned_shapes()
            || !matches!(mode, crate::el::PassiveShapeMode::Live | crate::el::PassiveShapeMode::Hold)
            || !self.splice_frame_preconditions()
            || !self.images.all_shown_current()
        {
            return false;
        }
        self.begin_versioned_shape_frame();
        let ok = self.splice_versioned_leaves(shape_patch::splice::SplicePass::ActiveFrame);
        self.clear_versioned_shape_frame_revs();
        if ok && self.has_dirty_active_shape() {
            self.frame.live.waker().notify();
            if !self.frame.live.visible() {
                self.frame.live.set();
            }
        }
        ok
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
                gliding, pos_gliding, trim: self.scene_get(node_id, P_TRIM), node_id: node_id.0,
            };
            let shape_start = self.instances.len() as u32;
            let had_overlaps = resolved.as_deref().is_some_and(crate::Shape::overlaps);
            if let Some(shape) = resolved.as_deref() {
                let flags = crate::runtime::paint::hooks::emit_shape_instances(
                    &mut self.instances, shape, &emit, s, srgb,
                    Some(&mut self.text.atlas.outlines), Some(&mut self.images),
                );
                if self.instances[shape_start as usize..].iter().any(|q| q.kind() == Some(crate::render::Kind::Image)) {
                    self.paint.node_image = paint_keep::NodeImage::Unkeepable;
                    if self.paint.cache_pixels.active {
                        self.paint.cache_pixels.unready = true;
                    }
                } else if flags.deferred_mask {
                    self.paint.node_image = paint_keep::NodeImage::Unkeepable;
                }
                if self.paint.spatial.has_open()
                    && self.instances[shape_start as usize..].iter().any(|q| q.kind() == Some(crate::render::Kind::Layer))
                {
                    #[cfg(debug_assertions)]
                    self.paint.spatial.mark_active_spilled_for(node_id, "shape opacity group");
                    #[cfg(not(debug_assertions))]
                    self.paint.spatial.mark_active_spilled();
                    #[cfg(any(feature = "retained-paint", test, feature = "test-helpers"))]
                    if self.paint.spatial.needs_retry { self.paint.keep.or_insert().recording = false; }
                }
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
                let eps_x = (iw * f32::EPSILON).max(1e-4);
                let eps_y = (ih * f32::EPSILON).max(1e-4);
                let (border, wrap_param, uv) =
                    if !is_wrap && ((cx - cx.round()).abs() > eps_x || (cy - cy.round()).abs() > eps_y) {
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
