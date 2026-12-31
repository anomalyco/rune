//! Rich text leaf painting: layout origin, glyph emission and translation-independent quad reuse.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
pub(crate) mod caret_shape;
#[doc(hidden)] pub mod deco;
#[doc(hidden)] pub mod effects;
#[doc(hidden)] pub mod field;
#[doc(hidden)] pub mod glyphs;
#[doc(hidden)] pub mod gradient;
#[doc(hidden)] pub mod opening;
#[doc(hidden)] pub mod path;

#[doc(hidden)] pub use gradient::GradientGlyphCache;
#[doc(hidden)] pub use super::super::state::TextLeaf;

use super::{icon::IconPaint, *};
use opening::Opening;


impl PaintContentTextCoreExt for RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    fn paint_leaf_text(
        &mut self,
        i: usize,
        b: &LeafBox,
        group: f32,
        text_color: Color,
        link_fx: links::LinkFx,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        glyph_count: &mut usize,
    ) -> Option<usize> {
        self.paint_leaf_text_inner(i, b, group, text_color, link_fx, super::SelRanges::Unsorted(sel_ranges), mark_ranges, glyph_count)
    }
}

#[inline]
pub(crate) fn paint_leaf_text_with(
    core: &mut RuntimeCore,
    i: usize,
    b: &LeafBox,
    group: f32,
    text_color: Color,
    link_fx: links::LinkFx,
    sel_ranges: super::SelRanges<'_>,
    mark_ranges: &[(usize, usize, usize)],
    glyph_count: &mut usize,
) -> Option<usize> {
    core.paint_leaf_text_inner(i, b, group, text_color, link_fx, sel_ranges, mark_ranges, glyph_count)
}

trait PaintLeafTextInner {
    fn paint_leaf_text_inner(&mut self, i: usize, b: &LeafBox, group: f32, text_color: Color, link_fx: links::LinkFx, sel_ranges: super::SelRanges<'_>, mark_ranges: &[(usize, usize, usize)], glyph_count: &mut usize) -> Option<usize>;
}

impl PaintLeafTextInner for RuntimeCore {
    fn paint_leaf_text_inner(
        &mut self,
        i: usize,
        b: &LeafBox,
        group: f32,
        text_color: Color,
        link_fx: links::LinkFx,
        sel_ranges: super::SelRanges<'_>,
        mark_ranges: &[(usize, usize, usize)],
        glyph_count: &mut usize,
    ) -> Option<usize> {
        let (s, srgb, now) = (self.env.scale, self.paint.srgb_blend, self.t);
        let LeafBox {
            r, r_exact, exact_off, snaps, sc, o, clip: outer_clip, fade, pressed, press_to,
            cover, scale_motion, rest, still_r, moving_to_one, gliding, rigid_gliding, pos_gliding, rotated, loop_vis, caret: input_caret, shown: outer_shown, shown_x: outer_shown_x, ..
        } = *b;
        let text_start = self.instances.len();
        let (nw, nh) = self.node_size(self.tree.node(i));
        let (node_id, color, tk, raster, zk, zr) = {
            let n = self.tree.node(i);
            let color = text_tint(n, text_color, group, press_to, pressed);
            let (zk, zr) = match cover {
                Some((k, c)) => (k, [r[0] + c[0] * s, r[1] + c[1] * s,
                    r[0] + (c[0] + nw * k) * s, r[1] + (c[1] + nh * k) * s]),
                None => (sc, r),
            };
            let tk = if cover.is_some() { 1.0 } else { sc };
            let ratio = self.paint.fast.get().and_then(|fast| fast.isolated_scale_ratio).unwrap_or(1.0).max(1e-4);
            let raster = if cover.is_some() {
                1.0
            } else {
                scale_motion.raster(sc / ratio, rest / ratio) * ratio
            };
            (n.id, color, tk, raster, zk, zr)
        };
        if cover.is_none() && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let has_grad = self.tree.node(i).text_spec().is_some_and(TextSpec::has_text_gradient);
        let has_path = self.tree.node(i).text_spec().is_some_and(TextSpec::has_text_path);
        let mut opening = None;
        let mut rtl_opening = false;
        self.ensure_text_layout(i);
        let (ins, x0, x1, y0, y1, mut origin, mut still_origin) = {
            let n = self.tree.node(i);
            let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            };
            let flow = laid.view();
            let raw_ins = self.node_inset(n);
            let ins = raw_ins.map(|v| v * zk * s);
            let zr = if cover.is_none() && n.input.is_none() && ((sc - 1.0).abs() <= 1e-5 || moving_to_one) {
                [zr[0] + exact_off[0], zr[1] + exact_off[1], zr[2] + exact_off[0], zr[3] + exact_off[1]]
            } else {
                zr
            };
            let (mut x0, x1) = (zr[0] + ins[0], zr[2] - ins[2]);
            let (y0, y1) = (zr[1] + ins[1], zr[3] - ins[3]);
            let height = text_height(spec, flow, s);
            let mut dx = 0.0;
            if spec.wrap && n.in_flow() && n.input.is_none() && raw_ins.map(f32::to_bits) == [0u32; 4] && cover.is_none()
                && b.raw_size != [nw, nh]
                && let Some(p) = n.parent()
                && self.tree.node(p).vis.clip.is_some()
                && (self.scene.store().is_reflowing(node_id, prop::FRAME)
                    || (n.in_row() == RowLayout::Horizontal
                        && n.animated_changes()
                        && self.scene.store().is_animating(node_id, prop::FRAME)))
                && !self.motion.reflow_widths.contains_key(&node_id)
            {
                // Parley aligned the lines at the target width. Translate
                // that origin to follow the moving edge, without rewrapping.
                use crate::el::Flow;
                let anchor = match (spec.align, flow.flow()) {
                    (Align::Center, _) => 0.5,
                    (Align::End, Flow::Ltr) | (Align::Start, Flow::Rtl) => 1.0,
                    _ => 0.0,
                };
                let [w, h] = b.raw_size;
                let dw = (nw - w) * s;
                dx = self.motion.wrap_glides.get(&node_id).and_then(|g| g.line_shift()).unwrap_or(-dw * anchor);
                if snaps && dw != 0.0 && tk == 1.0 && scale_motion == ScaleMotion::Still {
                    // Follow the same exact sample as the width. The snapped box
                    // eases between two rounding corrections during reflow.
                    x0 = r_exact[0] + (b.rigid_shift[0] - b.rigid[0]);
                }
                if dw != 0.0 || h < nh {
                    // Left, right and bottom clearance gained by landing,
                    // relative to the translated ink, in layout pixels.
                    // A rounded mask can carry the rectangular cut on a layer.
                    let clip = self.paint.inh_clip_of(&self.paint.inh_scratch[p]);
                    rtl_opening = flow.flow() == Flow::Rtl && dw + dx != 0.0;
                    opening = Some(Opening { gain: [-dx, dw + dx, (nh - h) * s], clip, words: Vec::new() });
                }
            }
            let line_x = |left: f32, right: f32, k: f32| {
                // Resolve the measured origin before translating it. Wrapped RTL
                // Start already follows the right edge in text_x_flow; passing
                // the moving edge here would apply the width change twice.
                let right = if opening.is_some() { left + nw * s * k } else { right };
                text_x_flow(spec, left, right, text_width(flow.full_width() * k), flow, k) + dx * k
            };
            let origin = [line_x(x0, x1, tk), text_y(spec, y0, y1, height * tk)];
            let still_origin = still_r.map(|sr| {
                let sins = raw_ins.map(|v| v * raster * s);
                let (sx0, sx1) = (sr[0] + sins[0], sr[2] - sins[2]);
                let (sy0, sy1) = (sr[1] + sins[1], sr[3] - sins[3]);
                [line_x(sx0, sx1, raster), text_y(spec, sy0, sy1, height * raster)]
            });
            (ins, x0, x1, y0, y1, origin, still_origin)
        };
        #[cfg(any(feature = "retained-paint", test, feature = "test-helpers"))]
        if opening.is_some()
            && !self.paint.is_masked_snapshot_pass()
            && let Some(k) = self.paint.keep.get_mut()
            && k.recording
            && !k.in_lifted
            && let Some(rec) = k.recs.get_mut(i)
        {
            rec.set_keep(false);
        }
        let any_rigid_gliding = rigid_gliding[0] || rigid_gliding[1];
        let aligning = opening.as_ref().is_some_and(|o| o.gain[0] != 0.0);
        // Honor `El::pixel_snap(false)` on this leaf or an ancestor so text an app moves frame by
        // frame at sub-pixel offsets glides through the sub-pixel text path instead of stepping
        // whole device pixels (#11913).
        let snap_off = !snaps && {
            let n = self.tree.node(i);
            n.vis_flags.no_pixel_snap()
                || n.parent().is_some_and(|p| self.paint.inh_scratch.get(p).is_some_and(|h| h.snap_off()))
        };
        let can_subpx_glide = cover.is_none() && scale_motion == ScaleMotion::Still && !rotated && (gliding || any_rigid_gliding || aligning || snap_off);
        let (glide, off) = if can_subpx_glide {
            // Resolve the moving alignment together with the box. Quantizing
            // its contribution into every resting pen would make the line wobble.
            // The fractional resting bearing belongs to the font, not the spring.
            let x = if opening.is_some() { origin[0] - exact_off[0] } else { r[0] };
            let ox = if gliding || rigid_gliding[0] || aligning || snap_off { x - x.round() } else { 0.0 };
            let oy = if gliding || rigid_gliding[1] || snap_off { r[1] - r[1].round() } else { 0.0 };
            let eps = if !has_grad && !has_path && self.text.draws_outline_glides() {
                1.0 / 256.0
            } else {
                1.0 / 64.0
            };
            ([if ox.abs() < eps { 0.0 } else { ox }, if oy.abs() < eps { 0.0 } else { oy }], [ox, oy])
        } else {
            ([0.0; 2], [0.0; 2])
        };
        let subpx_glide = glide[0] != 0.0 || glide[1] != 0.0;
        let spatial_outline = self.paint.spatial.cur_outline_glide();
        // Reserve per-pixel Bezier `Emit::Outline` for active scale/zoom motion, rotated/skewed
        // transforms, and subpixel glides when adapter `outline_gliding` is enabled.
        let moving_outline = cover.is_none()
            && (scale_motion != ScaleMotion::Still
                || rotated
                || (self.text.outline_gliding() && (subpx_glide || spatial_outline || rtl_opening || self.motion.wrap_glides.contains_key(&node_id))));
        // A settle can be the last frame the host paints. Resting glyphs
        // need their atlas masks now, without an outline landing frame.
        let place_masks = if has_grad || has_path || (self.settled && !moving_outline) {
            self.text.set_emit(crate::text::outline::Emit::Atlas);
            false
        } else {
            self.text.begin_text(node_id.0, moving_outline)
                .into_iter().any(|e| e == crate::text::outline::PathEffect::PlaceMasks)
        };
        if place_masks {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let direct = self.text.emit() == crate::text::outline::Emit::Outline;
        let (mut clip, mut shown, mut shown_x, mut text_fades) = (outer_clip, outer_shown, outer_shown_x, false);
        let single_scroll = {
            let keep_unfocused = self.tree.node(i)
                .input
                .as_ref()
                .is_some_and(|inp| inp.single_line && !inp.edit.focused)
                && self.input_shows_selection(i);
            let n = self.tree.node(i);
            if let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), n.input.as_ref().filter(|inp| inp.single_line))
                && (laid.single().is_some() || laid.custom().is_some())
            {
                let flow = laid.view();
                let redacted = spec.redacted || self.tree.node_is_secure(i);
                let raw_scroll = crate::runtime::hooks::single_line_scroll(&mut self.edit, &self.text, &n.path, inp, spec.display_str(Some(inp)), laid, redacted, keep_unfocused, s, (x1 - x0) / tk.max(1e-4));
                Some((raw_scroll, flow.full_width() * tk > x1 - x0 || raw_scroll.abs() > 0.0))
            } else {
                None
            }
        };
        if let Some((raw_scroll, overflows)) = single_scroll {
            origin[0] -= raw_scroll * tk;
            if let Some(so) = &mut still_origin {
                so[0] -= raw_scroll * raster;
            }
            if overflows {
                clip = [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]];
                if clip[2] <= clip[0] || clip[3] <= clip[1] {
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    return None;
                }
                shown_x = [shown_x[0].max(x0), shown_x[1].min(x1)];
            }
        } else if let Some((tc, _, overflows)) = self.text_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown = [shown[0].max(tc[1]), shown[1].min(tc[3])];
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
            text_fades = self.tree.node(i).text().is_some_and(|sp| sp.truncate_fade) && overflows;
        } else if let Some(tc) = self.truncate_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
        }
        let rest_origin = [origin[0] - off[0], origin[1] - off[1]];
        // Rigid translation preserves 1:1 scale; `inline_image_rect` snaps the unglided resting
        // origin and adds `glide` afterwards so stationary axes never resample while gliding axes
        // move smoothly sub-pixel alongside surrounding glyphs.
        let resting_image = snaps && cover.is_none() && ((scale_motion == ScaleMotion::Still && !gliding) || (moving_to_one && !pos_gliding)) && (tk - 1.0).abs() < 1e-5;
        let mut leaf = TextLeaf {
            i, text_start, s, srgb, now, r, o, color, tk, raster, scale_motion, gliding: gliding || any_rigid_gliding, resting_image, place_masks, direct,
            ins, x0, x1, y0, y1, origin, rest_origin, still_origin, glide, off, clip, fade, shown, shown_x, text_fades, loop_vis,
            input_caret, caret: None, selected_ink: None, rows: 0.0..0.0, inline_image_wake: None,
            ca_caret_eligible: b.ca_caret_eligible, caret_mark: b.caret_mark,
        };
        if has_path {
            self.paint_text_path_glyphs(&leaf, glyph_count);
        } else {
            self.paint_block_and_line_fills(&leaf);
            self.paint_text_field(&mut leaf);
            {
                let n = self.tree.node(i);
                let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else {
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    return None;
                };
                leaf.rows = crate::runtime::text_fill::visible_text_rows(spec, rest_origin[1], shown, tk, raster, s);
                if let crate::text::TextLayout::Paragraphs(p) = laid
                    && (p.waiting() || crate::runtime::text_fill::tracks_viewport_text_rows(n, (leaf.rows.start, leaf.rows.end)))
                {
                    self.paint.text_rows.insert(n.id, (leaf.rows.start, leaf.rows.end));
                }
            }
            let calibrate = {
                let n = self.tree.node(i);
                n.input.is_none() && n.calibrate_baseline()
            };
            if calibrate {
                self.text.set_calibrate_baseline(true);
            }
            let deco = self.prepare_text_decorations(&leaf, &link_fx, opening.is_some());
            if let Some(base) = deco && opening.is_none() {
                self.paint_text_decorations(&mut leaf, base, None);
            }
            let start = self.instances.len();
            match sel_ranges {
                super::SelRanges::Unsorted(r) => self.paint_selectable_text(&mut leaf, r, mark_ranges),
                super::SelRanges::Sorted(r) => self.paint_selectable_text_sorted(&mut leaf, r, mark_ranges),
            }
            caret_shape::paint_block_caret_underlay(self, &mut leaf);
            self.paint_text_glyphs(&leaf, &link_fx, opening.as_mut(), glyph_count);
            if let (Some(base), Some(open)) = (deco, &opening) {
                // Only the glyph pass knows each word's ink. Keep the foreground
                // in the unused quad-cache scratch while painting its underlay.
                self.paint.quad_inst_scratch.clear();
                self.paint.quad_inst_scratch.extend(self.instances.drain(start..));
                self.paint_text_decorations(&mut leaf, base, Some(open));
                self.paint.shift_selection_rect_indices_from(start, self.instances.len() - start);
                self.instances.append(&mut self.paint.quad_inst_scratch);
            }
            self.paint_text_carets(&leaf);
        }
        if let Some(at) = leaf.inline_image_wake {
            self.wake_clock(now).arm_image_wake(&mut self.paint, &mut self.motion, at);
        }
        self.text.set_calibrate_baseline(false);
        self.text.set_glyph_effect(None);
        self.text.set_emit(crate::text::outline::Emit::Atlas);
        Some(text_start)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentTextCoreExt {
    fn paint_leaf_text(&mut self, i: usize, b: &LeafBox, group: f32, text_color: Color, link_fx: links::LinkFx, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)], glyph_count: &mut usize) -> Option<usize>;
}

/// Returns the device-pixel rectangle used to cull emitted glyphs without altering stamped
/// `Instance::clip`.
///
/// Inside an active spatial scope (`clip` is cleared to `NO_CLIP` so `PaintKeep` and `SpatialNode`
/// stay invariant to scroll offset), intersects `clip` with the leaf's sticky `node_vp`-derived
/// `shown` / `shown_x` band so offscreen glyphs on wide unwrapped lines are not emitted. Outside
/// spatial scopes, and while a slide-cycle window (`cycles.open`) is recording glyphs for
/// `counter_pose` / `marquee::pose` parity, returns `clip` unchanged.
#[inline]
fn glyph_cull_clip(
    clip: [f32; 4],
    shown: [f32; 2],
    shown_x: [f32; 2],
    spatial_open: bool,
    cycles_open: bool,
) -> [f32; 4] {
    if spatial_open && !cycles_open {
        [
            clip[0].max(shown_x[0]),
            clip[1].max(shown[0]),
            clip[2].min(shown_x[1]),
            clip[3].min(shown[1]),
        ]
    } else {
        clip
    }
}

/// Whether `uncopied` records any 3-byte UAX #9 isolate mark (`U+2066..=U+2069`) inserted into
/// `content` by [`TextSpec::apply_isolates`].
#[inline]
fn has_applied_isolate_marks(content: &str, uncopied: &[(u32, u32)]) -> bool {
    uncopied.iter().any(|&(a, b)| {
        b.saturating_sub(a) == 3
            && content
                .get(a as usize..b as usize)
                .is_some_and(|s| matches!(s, "\u{2066}" | "\u{2067}" | "\u{2068}" | "\u{2069}"))
    })
}

/// Whether `spec` has no pills, inline replacements, widgets, or synthetic display/bidi byte
/// mappings that could decouple a shaped paragraph's bytes from `spec.content_str()`.
#[inline]
fn has_plain_paragraph_bytes(spec: &TextSpec) -> bool {
    if spec.is_input_plain_content() || spec.case().is_some() {
        return false;
    }
    let Some(cold) = spec.cold.get() else {
        return true;
    };
    if !cold.isolates_slice().is_empty() {
        return false;
    }
    let Some(rare) = cold.rare.get() else {
        return true;
    };
    rare.source.is_none()
        && rare.positioned.is_none()
        && rare.live.is_none()
        && rare.advance_in.is_none()
        && !rare.text_columns.is_active()
        && rare.pills.is_empty()
        && rare.inline_boxes.is_empty()
        && rare.inline_anchors.is_empty()
        && rare.trailing_last_line.is_none()
        && rare.ellipsis_el.is_none()
        && rare.line_widgets.is_empty()
        && rare.case_ranges.is_empty()
        && rare.concealed.is_empty()
        && rare.replacements.is_empty()
        && rare.soft_breaks.is_empty()
        && !has_applied_isolate_marks(spec.content.as_str(), &rare.uncopied)
}

/// Whether `piece` is an independently shaped, non-empty identity-mapped paragraph whose source
/// bytes `[piece.start, piece.end)` lie strictly before `fade`'s first still-fading unit.
#[inline]
fn is_settled_reveal_piece(
    piece: &crate::text::Piece<'_>,
    content: &str,
    fade: crate::runtime::motion::reveal_phase::Fade<'_>,
) -> bool {
    piece.is_shaped_identity_paragraph()
        && piece.end <= content.len()
        && content.is_char_boundary(piece.start)
        && content.is_char_boundary(piece.end)
        && u32::try_from(piece.end)
            .ok()
            .is_some_and(|end| fade.first_fading_byte().is_some_and(|first| end <= first))
}

#[inline]
fn color_span_window(
    spans: &[crate::text::ColorSpan],
    a: usize,
    b: usize,
    disjoint: bool,
) -> &[crate::text::ColorSpan] {
    if !disjoint {
        return spans;
    }
    let first = spans.partition_point(|s| (s.end as usize) <= a);
    let rest = &spans[first..];
    let count = rest.partition_point(|s| (s.start as usize) < b);
    &rest[..count]
}

fn hash_piece_color_spans<H: std::hash::Hasher, C: std::hash::Hash>(
    piece: &crate::text::Piece<'_>,
    spans: &[crate::text::ColorSpan],
    disjoint: bool,
    h: &mut H,
    mut map_range: impl FnMut(u32, u32) -> (u32, u32),
    mut map_color: impl FnMut(Color) -> C,
) {
    use std::hash::Hash;
    if piece.is_whole() || spans.is_empty() {
        spans.len().hash(h);
        for sp in spans {
            let (start, end) = map_range(sp.start, sp.end);
            (start, end, Some(map_color(sp.color))).hash(h);
        }
        return;
    }
    let (a, b) = (piece.start, piece.end);
    let window = color_span_window(spans, a, b, disjoint);
    let count = window.iter().filter(|s| (s.start as usize) < b && a < s.end as usize).count();
    count.hash(h);
    if count == 0 {
        return;
    }
    for s in window {
        if (s.start as usize) < b && a < s.end as usize {
            let start = piece.shaped((s.start as usize).max(a)) as u32;
            let end = piece.shaped((s.end as usize).min(b)) as u32;
            let (start, end) = map_range(start, end);
            (start, end, Some(map_color(s.color))).hash(h);
        }
    }
}

fn slice_piece_color_spans<'a>(
    piece: &crate::text::Piece<'_>,
    spans: &'a [crate::text::ColorSpan],
    disjoint: bool,
    is_elided: bool,
    mut map_range: impl FnMut(u32, u32) -> (u32, u32),
    scratch: &'a mut Vec<crate::text::ColorSpan>,
) -> &'a [crate::text::ColorSpan] {
    if spans.is_empty() {
        scratch.clear();
        return &[];
    }
    if piece.is_whole() && !is_elided {
        return spans;
    }
    scratch.clear();
    if piece.is_whole() {
        scratch.extend(spans.iter().map(|sp| {
            let (start, end) = map_range(sp.start, sp.end);
            crate::text::ColorSpan::new(start, end, sp.color)
        }));
        return scratch.as_slice();
    }
    let (a, b) = (piece.start, piece.end);
    let window = color_span_window(spans, a, b, disjoint);
    for &s in window {
        if (s.start as usize) < b && a < s.end as usize {
            let start = piece.shaped((s.start as usize).max(a)) as u32;
            let end = piece.shaped((s.end as usize).min(b)) as u32;
            let (start, end) = map_range(start, end);
            scratch.push(crate::text::ColorSpan::new(start, end, s.color));
        }
    }
    scratch.as_slice()
}

#[cfg(test)]
mod tests {
    use super::glyph_cull_clip;
    use crate::render::{Instance, KIND_GLYPH, NO_CLIP};
    use crate::runtime::paint::keep::cycle::CyclePaint;
    use crate::runtime::paint::quads::{
        CachedQuads,
        packed::{StyleMap, fill_bufs},
    };

    fn make_glyph(x: f32, y: f32) -> Instance {
        Instance {
            rect: [x, y, 8.0, 14.0],
            radii: [0.0; 4],
            fill: [1.0, 1.0, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_GLYPH, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    #[test]
    fn glyph_cull_clip_respects_spatial_and_cycle_flags() {
        let shown = [-804.0, 2404.0];
        let shown_x = [-2.0, 1522.0];
        assert_eq!(
            glyph_cull_clip(NO_CLIP, shown, shown_x, false, false).map(f32::to_bits),
            NO_CLIP.map(f32::to_bits),
        );
        assert_eq!(
            glyph_cull_clip(NO_CLIP, shown, shown_x, true, true).map(f32::to_bits),
            NO_CLIP.map(f32::to_bits),
        );
        assert_eq!(
            glyph_cull_clip(NO_CLIP, shown, shown_x, true, false).map(f32::to_bits),
            [-2.0, -804.0, 1522.0, 2404.0].map(f32::to_bits),
        );
        let narrow = [40.0, -100.0, 300.0, 200.0];
        assert_eq!(
            glyph_cull_clip(narrow, shown, shown_x, true, false).map(f32::to_bits),
            narrow.map(f32::to_bits),
        );
    }

    #[test]
    fn emit_into_culled_culls_against_cull_clip_and_stamps_clip() {
        let src = [make_glyph(10.0, 20.0), make_glyph(100.0, 20.0), make_glyph(2000.0, 20.0)];
        let (mut insts, mut pages, mut styles, mut uvs, mut map) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), StyleMap::default());
        let base_style =
            fill_bufs(&mut insts, &mut pages, &mut styles, &mut uvs, &mut map, &src, &[(0, 100)])
                .unwrap();
        let cached = CachedQuads {
            instances: &insts,
            base_style,
            extra_styles: &styles,
            extra_uvs: &uvs,
            pages: &pages,
            delta: [5.0, -2.0],
            cull: [18.0, 34.0, 2000.0, 20.0],
        };
        let mut out = Vec::new();
        let mut cycles = CyclePaint::default();
        let cull = [0.0, 0.0, 1520.0, 1600.0];
        let tagged = rune_paint::pack_kind_spatial(rune_paint::Kind::Glyph, 3);
        assert_eq!(cached.emit_into_culled(&mut out, &mut cycles, NO_CLIP, cull, [0; 4], tagged), 2);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].rect[0].to_bits(), 15.0_f32.to_bits());
        assert_eq!(out[1].rect[0].to_bits(), 105.0_f32.to_bits());
        assert!(out.iter().all(|g| g.clip.map(f32::to_bits) == NO_CLIP.map(f32::to_bits) && g.params[1].to_bits() == tagged.to_bits()));

        // Packing pre-tagged glyphs preserves untagged `KIND_GLYPH` replay via `emit_into`.
        let (mut pi, mut pp, mut ps, mut pu, mut pm) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), StyleMap::default());
        assert!(fill_bufs(&mut pi, &mut pp, &mut ps, &mut pu, &mut pm, &out, &[(0, 100)]).is_some());

        // Inverted cull window emits nothing (even if a glyph spans the reversed interval).
        assert_eq!(
            cached.emit_into_culled(&mut out, &mut cycles, NO_CLIP, [500.0, 0.0, 400.0, 100.0], [0; 4], KIND_GLYPH),
            0,
        );
        assert_eq!(out.len(), 2);

        // Full cull window takes the `all_within` fast path and still stamps `NO_CLIP`.
        out.clear();
        assert_eq!(cached.emit_into(&mut out, &mut cycles, NO_CLIP, [0; 4]), 3);
        assert!(out.iter().all(|g| g.clip.map(f32::to_bits) == NO_CLIP.map(f32::to_bits) && g.params[1].to_bits() == KIND_GLYPH.to_bits()));
    }
}
