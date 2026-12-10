//! Vector shape and decoded image/pixel leaf emission inside [`RuntimeCore::paint_content`].

use super::*;

impl RuntimeCore {
    /// Runs `f` on `host` with its runtime's [`crate::el::PassiveShapeMode`] set to `mode`,
    /// restoring the previous mode even if `f` unwinds.
    #[inline]
    pub(crate) fn with_passive_shape_mode_in<H: ?Sized, R>(
        host: &mut H,
        rt_mut: fn(&mut H) -> &mut Self,
        mode: crate::el::PassiveShapeMode,
        f: impl FnOnce(&mut H) -> R,
    ) -> R {
        struct Guard<'a, H: ?Sized> {
            host: &'a mut H,
            rt_mut: fn(&mut H) -> &mut RuntimeCore,
            prev: crate::el::PassiveShapeMode,
        }
        impl<H: ?Sized> Drop for Guard<'_, H> {
            fn drop(&mut self) {
                (self.rt_mut)(self.host).paint.passive_shape_mode = self.prev;
            }
        }
        let prev = std::mem::replace(&mut rt_mut(host).paint.passive_shape_mode, mode);
        let guard = Guard { host, rt_mut, prev };
        f(guard.host)
    }

    /// Whether any mounted versioned shape (`El::shape_with_rev`, `El::shape_with_live`,
    /// `El::live_shape`) has a revision newer than its last painted pass. O(1) when absent.
    #[inline]
    pub(crate) fn has_dirty_versioned_shape(&self) -> bool {
        self.tree.versioned_shape_nodes.iter().any(|&i| {
            self.tree
                .nodes
                .get(i)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
                .is_some_and(|sb| sb.is_dirty())
        })
    }

    /// Whether any mounted **active** live shape (`El::live_shape` / `El::shape_with_live`) has a
    /// revision newer than its last painted pass. Passive `El::shape_with_rev` nodes are excluded
    /// so quiet/speculative idle skips hold passive bumps unchanged.
    #[inline]
    pub(crate) fn has_dirty_active_shape(&self) -> bool {
        self.tree.versioned_shape_nodes.iter().any(|&i| {
            self.tree
                .nodes
                .get(i)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
                .is_some_and(|sb| sb.is_dirty_active())
        })
    }

    /// Whether a `loop_step` fast path must yield for a dirty shape under the current
    /// [`crate::el::PassiveShapeMode`]: any versioned shape in `Live`, active shapes in `Hold`.
    #[inline]
    pub(in crate::runtime) fn has_dirty_shape_for_mode(&self) -> bool {
        if self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Live {
            self.has_dirty_versioned_shape()
        } else {
            self.has_dirty_active_shape()
        }
    }

    /// Snapshots active shape revisions once before `prepare_cache_layers` and `keep_begin` so a
    /// concurrent background-thread update cannot skew keys within a single `build()` pass.
    #[inline]
    pub(in crate::runtime::paint) fn begin_versioned_shape_frame(&self) {
        if !self.tree.has_versioned_shapes() {
            return;
        }
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(sb) = self.tree.nodes.get(i).and_then(|n| n.vis.cold.get()).and_then(|vc| vc.shape_builder.as_ref()) {
                sb.begin_paint_frame();
            }
        }
    }

    /// Advances `last_painted_rev` for versioned shapes observed during this paint pass (`Live`
    /// for passive shapes, `Live` or `Hold` for active `LiveShape` / `LiveRev`).
    #[inline]
    pub(in crate::runtime::paint) fn finish_versioned_shape_frame(&self) {
        if !self.tree.has_versioned_shapes() {
            return;
        }
        let mode = self.paint.passive_shape_mode;
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(sb) = self.tree.nodes.get(i).and_then(|n| n.vis.cold.get()).and_then(|vc| vc.shape_builder.as_ref()) {
                sb.mark_live_painted_in_frame(mode);
            }
        }
    }

    /// Repaints in [`crate::el::PassiveShapeMode::Live`] when a quiet/speculative step decided it
    /// must draw while a passive shape revision was held back.
    ///
    /// Preserves single-frame `PaintKeep` hit/miss totals, replays active text flights at the same
    /// `self.t`, resizes `marks` when tracked, and re-arms paced animated SVG icon wakes cleared
    /// by `begin_paint_frame`.
    pub(crate) fn repaint_dirty_versioned_shapes(&mut self) -> bool {
        #[cfg(test)]
        {
            self.paint.fast.last_repaint_spliced = false;
        }
        if !self.has_dirty_versioned_shape() {
            return false;
        }
        if self.try_splice_dirty_versioned_shapes() {
            return true;
        }
        let was_idle = self.paint.fast.idle_stamp.is_some();
        self.paint.fast.invalidate_idle();
        self.paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;
        // Preserve `PaintKeep` reuse across the Hold -> Live promotion whenever the Hold pass did
        // not mutate interaction tracks or land unseen virtual entrances. Without advancing
        // `keep.frame`, `keep_begin` sees `second == true` and repaints the entire window from
        // scratch.
        if self.paint.fast.can_reuse_keep_same_frame() {
            self.paint.advance_keep_frame();
        }
        self.paint.keep.frame_hits = 0;
        self.paint.keep.frame_misses = 0;
        let build_anim = self.build();
        if !self.motion.flights().is_empty() {
            let _ = self.paint.draw_text_flights(
                self.motion.flights_mut(),
                &self.tree.nodes,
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
        }
        self.images.end_frame();
        if was_idle && self.motion.flights().is_empty() {
            self.record_idle_paint_stamp(self.animating, build_anim);
        }
        if let Some(at) = self.paint.icon_anim_wake() {
            self.wake_for_icon_anim(at);
        }
        true
    }

    pub(super) fn paint_box_shape_and_pixels(&mut self, i: usize, b: &LeafBox) {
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
        let n = &self.tree.nodes[i];
        let node_id = n.id;
        let is_versioned = self.tree.has_versioned_shapes()
            && n.vis
                .cold
                .get()
                .and_then(|vc| vc.shape_builder.as_ref())
                .is_some_and(|sb| sb.is_versioned());
        let resolved = n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode);
        if resolved.is_some() || is_versioned {
            let emit = shape_patch::ShapeEmitArgs {
                r,
                r_exact,
                origin_pt,
                shape_size,
                direct_turn,
                rigid,
                snaps,
                sc,
                non_scaling_strokes: b.non_scaling_strokes,
                o,
                draw,
                clip,
                fade,
                cover_is_none: cover.is_none(),
                scale_motion,
                still_exact,
                moving_to_one,
                gliding,
                pos_gliding,
                trim: self.scene.get(node_id, P_TRIM),
            };
            let shape_start = self.instances.len() as u32;
            let had_overlaps = resolved.as_deref().is_some_and(crate::Shape::overlaps);
            if let Some(shape) = resolved.as_deref() {
                shape_patch::emit_shape_instances(&mut self.instances, shape, &emit, s, srgb, Some(&mut self.text.atlas.outlines));
            }
            if is_versioned {
                self.paint.fast.pending_shape_slot = Some(shape_patch::PendingShapeSlot {
                    node_idx: i,
                    node_id,
                    abs_inst: [shape_start, self.instances.len() as u32],
                    had_overlaps,
                    emit,
                });
            }
        }
        let n = &self.tree.nodes[i];
        if w > 0.0 && h > 0.0 && let Some(pixels) = &n.vis.pixels {
            let (rect, crop, border, wrap_param, mip_size, fit_radii) = if let Some(([rx, ry, rw, rh], wrap)) = n.vis.pixels_wrap {
                let (bx, by, bw, bh) = (r[0] + rx * k_px, r[1] + ry * k_px, rw * k_px, rh * k_px);
                let ok = bw > 0.0 && bh > 0.0 && bx.is_finite() && by.is_finite() && bw.is_finite() && bh.is_finite();
                let mode = match wrap {
                    crate::PixelsWrap::Extend => crate::render::shader_consts::IMAGE_WRAP_EXTEND as f32,
                    crate::PixelsWrap::Repeat => crate::render::shader_consts::IMAGE_WRAP_REPEAT as f32,
                    crate::PixelsWrap::Mirror => crate::render::shader_consts::IMAGE_WRAP_MIRROR as f32,
                };
                let span = if ok { [0.0, 0.0, 1.0, 1.0] } else { [0.0; 4] };
                ([r[0], r[1], w, h], span, [bx, by, bw, bh], mode, [bw, bh], false)
            } else {
                let snap_u = if snaps && cover.is_none() { (1.0 - (sc - 1.0).abs() * 32.0).clamp(0.0, 1.0) } else { 0.0 };
                let exact_size = [(r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0)];
                let (rect, crop) = crate::pixels::fit_in_exact(
                    n.vis.pixels_fit,
                    n.vis.surface_place,
                    [r[0], r[1], w, h],
                    exact_size,
                    pixels.size(),
                    snap_u,
                );
                let span = [crop[2] - crop[0], crop[3] - crop[1]];
                // The mip covers the whole image's drawn size, not just its visible window.
                let mip = if span[0] > 0.0 && span[1] > 0.0 { [rect[2] / span[0], rect[3] / span[1]] } else { [0.0; 2] };
                (rect, crop, [0.0; 4], 1.0, mip, n.vis.pixels_fit.is_some())
            };
            let span = [crop[2] - crop[0], crop[3] - crop[1]];
            if rect[2] > 0.0 && rect[3] > 0.0 && span[0] > 0.0 && span[1] > 0.0
                && let Some((image, next, held)) = self.images.place_at_filtered_held(
                    pixels,
                    mip_size,
                    Some(now),
                    n.vis.image_filter,
                )
            {
                self.paint.node_image = held.map_or(paint_keep::NodeImage::Unkeepable, paint_keep::NodeImage::Held);
                let image_filter = n.vis.image_filter;
                let pixels_tint = n.vis.pixels_tint;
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
                    None => [0.0, 0.0, 0.0, o],
                };
                self.instances.push(Instance {
                    rect,
                    radii: if fit_radii { radii.map(|v| v.min(half)) } else { radii },
                    fill,
                    border,
                    params: [image.page as f32, KIND_IMAGE, flags as f32, wrap_param],
                    // The shader samples from a whole-texel origin; the span may be fractional.
                    uv: [x + (crop[0] * iw).round(), y + (crop[1] * ih).round(), span[0] * iw, span[1] * ih],
                    clip,
                    fade: crate::render::pack_fade(fade, clip, clip),
                });
            } else {
                self.paint.node_image = paint_keep::NodeImage::Unkeepable;
                if self.paint.is_capturing_retained() && rect[2] > 0.0 && rect[3] > 0.0 {
                    self.paint.note_unpainted_retained_capture_px(
                        [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]],
                        clip,
                    );
                }
            }
        }
    }
}
