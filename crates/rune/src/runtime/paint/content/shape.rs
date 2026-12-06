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

    /// Whether any mounted `El::shape_with_rev` node has a passive revision newer than its last
    /// `Live` paint pass. O(1) when the tree has no versioned shapes.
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

    /// Repaints in [`crate::el::PassiveShapeMode::Live`] when a quiet/speculative step decided it
    /// must draw while a passive shape revision was held back.
    ///
    /// Preserves single-frame `PaintKeep` hit/miss totals, replays active text flights at the same
    /// `self.t`, resizes `marks` when tracked, and re-arms paced animated SVG icon wakes cleared
    /// by `begin_paint_frame`.
    pub(crate) fn repaint_dirty_versioned_shapes(&mut self) -> bool {
        if !self.has_dirty_versioned_shape() {
            return false;
        }
        self.paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;
        self.paint.keep.frame_hits = 0;
        self.paint.keep.frame_misses = 0;
        self.build();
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
        let (w_exact, h_exact) = ((r_exact[2] - r_exact[0]).max(0.0), (r_exact[3] - r_exact[1]).max(0.0));
        let k_px = sc * s;
        let n = &self.tree.nodes[i];
        let node_id = n.id;
        if let Some(shape) = n.vis.resolve_shape(shape_size, s, self.paint.passive_shape_mode) {
            // At rest a shape draws from its exact box's origin rounded to the device grid against
            // its rigid translation (paint containment and scroll), at its exact scale, as Chromium
            // draws a canvas or an inline SVG: what it holds keeps its geometry against the grid,
            // so a sheet's 1 px header line covers the same device rows (one whole and half the
            // next at 1.5x) wherever the sheet sits, and scrolled shapes move with their box's
            // rounded scroll shift. Moving or scaled, it stays centred in its snapped box, sharing
            // the centre fills, borders and icons use, so a glide or a swap to an icon doesn't
            // wobble. A view-boxed shape stretches to the box. `Shape::rect` / `rounded_rect` ops
            // snap all four edges independently in window space like box fills when at rest and
            // unscaled with pixel snapping enabled.
            let still = cover.is_none() && scale_motion == ScaleMotion::Still && !gliding && (sc - 1.0).abs() < 1e-5;
            let settled_snap = still || (cover.is_none() && moving_to_one && !pos_gliding && (sc - 1.0).abs() <= 1e-5);
            let at = if snaps && still {
                [on_grid(r_exact[0], rigid[0]), on_grid(r_exact[1], rigid[1])]
            } else if snaps && cover.is_none() && moving_to_one && !pos_gliding && let Some(se) = still_exact {
                let dx = on_grid(se[0], rigid[0]) - se[0];
                let dy = on_grid(se[1], rigid[1]) - se[1];
                [r_exact[0] + dx * sc, r_exact[1] + dy * sc]
            } else {
                [r[0] + (w - w_exact) * 0.5, r[1] + (h - h_exact) * 0.5]
            };
            let (origin, k) = match shape.view_box {
                Some([vw, vh]) => ([r[0], r[1]], [w / vw, h / vh]),
                None => (at, [k_px, k_px]),
            };
            let rect_snap = if snaps && settled_snap {
                paint::shape::RectSnap::Window {
                    origin_pt: shape.view_box.is_none().then_some(origin_pt),
                    s,
                    // A view-boxed shape places its ops from its already-snapped box `r`, whose
                    // edges already carry `round(rigid)` rather than raw `rigid`.
                    rigid: if shape.view_box.is_some() { [0.0; 2] } else { rigid },
                }
            } else {
                let exact_origin = match shape.view_box {
                    Some(_) => [r[0], r[1]],
                    None if still => [r_exact[0], r_exact[1]],
                    None => at,
                };
                paint::shape::RectSnap::Exact { origin: exact_origin }
            };
            if let Some(t) = self.scene.get(node_id, P_TRIM) {
                // A presence draw traces the trimmed span on from its start.
                let end = t.x + (t.y - t.x) * draw;
                push_shape(&mut self.instances, &shape.trimmed(t.x, end), origin, k, k_px, rect_snap, direct_turn, o, srgb, clip, fade);
            } else if draw < 1.0 {
                push_shape(&mut self.instances, &shape.drawn(draw), origin, k, k_px, rect_snap, direct_turn, o, srgb, clip, fade);
            } else {
                push_shape(&mut self.instances, &shape, origin, k, k_px, rect_snap, direct_turn, o, srgb, clip, fade);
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
                let (rect, crop) = crate::pixels::fit_in(n.vis.pixels_fit, n.vis.surface_place, [r[0], r[1], w, h], pixels.size(), snap_u);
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
            }
        }
    }
}
