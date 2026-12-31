//! Shared coordinate transform and zero-glyph painting for [`rune_text::PositionedText`].
//!
//! Every consumer (hit-testing, highlight painting, caret painting, `Cx::selection_rects`,
//! `links`, `caret_browse`, `text_offset_at`, and accessibility) maps through
//! [`PositionedTransform`] so layout-size zoom (`.size(w * z, h * z)`) and live-transform zoom
//! (`.live_scale(&z)`) align to the sub-pixel with zero view rebuilds.

use super::*;
use crate::runtime::paint::state::LeafBox;
use crate::text::PositionedText;

/// Affine scale + translation mapping [`PositionedText`] source coordinates onto a target
/// coordinate space (window points or device pixels).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PositionedTransform {
    #[doc(hidden)] pub ox: f32,
    #[doc(hidden)] pub oy: f32,
    #[doc(hidden)] pub sx: f32,
    #[doc(hidden)] pub sy: f32,
}

impl PositionedTransform {
    /// Transform from `pt` source coordinates to window points for border box `rect`
    /// (`[x0, y0, x1, y1]`) drawn at scale `z` (pass `1.0` for layout-space queries).
    #[doc(hidden)] pub fn from_window_box(inset: [f32; 4], pt: &PositionedText, rect: [f32; 4], z: f32) -> Self {
        let ox = rect[0] + inset[0] * z;
        let oy = rect[1] + inset[1] * z;
        let cw = (rect[2] - rect[0] - (inset[0] + inset[2]) * z).max(0.0);
        let ch = (rect[3] - rect[1] - (inset[1] + inset[3]) * z).max(0.0);
        let [sx, sy] = match pt.view_box_size() {
            Some(_) => pt.scale_for(cw, ch),
            None => [z, z],
        };
        Self { ox, oy, sx, sy }
    }

    /// Transform from `pt` source coordinates to device pixels for device-pixel border box `zr`
    /// (`[x0, y0, x1, y1]`) at box scale `zk` and display scale `s`.
    #[doc(hidden)] pub fn from_device_box(inset: [f32; 4], pt: &PositionedText, zr: [f32; 4], zk: f32, s: f32) -> Self {
        let ox = zr[0] + inset[0] * zk * s;
        let oy = zr[1] + inset[1] * zk * s;
        let cw = (zr[2] - zr[0] - (inset[0] + inset[2]) * zk * s).max(0.0);
        let ch = (zr[3] - zr[1] - (inset[1] + inset[3]) * zk * s).max(0.0);
        let [sx, sy] = match pt.view_box_size() {
            Some(_) => pt.scale_for(cw, ch),
            None => [zk * s, zk * s],
        };
        Self { ox, oy, sx, sy }
    }

    /// Maps a point in target space back into `PositionedText` source coordinates.
    #[inline]
    #[doc(hidden)] pub fn to_source(self, x: f32, y: f32) -> Option<[f32; 2]> {
        (self.sx > 1e-6 && self.sy > 1e-6 && x.is_finite() && y.is_finite())
            .then(|| [(x - self.ox) / self.sx, (y - self.oy) / self.sy])
    }

    /// Maps a source `[x, y, w, h]` rect into target `[x, y, w, h]`.
    #[inline]
    #[doc(hidden)] pub fn rect_xywh(self, r: [f32; 4]) -> [f32; 4] {
        [self.ox + r[0] * self.sx, self.oy + r[1] * self.sy, r[2] * self.sx, r[3] * self.sy]
    }

    /// Maps a source `[x, y, w, h]` rect into target `[x0, y0, x1, y1]`.
    #[inline]
    #[doc(hidden)] pub fn rect_x0y0x1y1(self, r: [f32; 4]) -> [f32; 4] {
        [
            self.ox + r[0] * self.sx,
            self.oy + r[1] * self.sy,
            self.ox + (r[0] + r[2]) * self.sx,
            self.oy + (r[1] + r[3]) * self.sy,
        ]
    }

    /// Maps a source `[x, y, w, h]` rect into a pixel-grid-snapped device-px `[x, y, w, h]`.
    #[inline]
    #[doc(hidden)] pub fn pixel_rect(self, r: [f32; 4]) -> [f32; 4] {
        let [x0, y0, x1, y1] = self.rect_x0y0x1y1(r).map(f32::round);
        [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
    }
}

impl RuntimeCore {
    /// Paints a glyph-less [`PositionedText`] leaf: zero glyph quads, only `El::text_highlight` /
    /// `El::highlight_texts`, active link paints (`LinkPaint`), `Cx::mark_texts`, active selection
    /// highlights (merged per line without `extend_run` column bridging), and collapsed
    /// `caret_browsing` carets.
    #[inline]
    #[doc(hidden)] pub fn paint_positioned_text(
        &mut self,
        i: usize,
        b: &LeafBox,
        text_color: Option<Color>,
        link_fx: Option<&links::LinkFx>,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
    ) {
        self.paint_positioned_text_with(i, b, text_color, link_fx, sel_ranges, mark_ranges, selectable::range_in);
    }

    /// Like [`Self::paint_positioned_text`], using `O(log S)` lookup on a type-checked sorted slice.
    #[inline]
    #[doc(hidden)] pub fn paint_positioned_text_sorted(
        &mut self,
        i: usize,
        b: &LeafBox,
        text_color: Option<Color>,
        link_fx: Option<&links::LinkFx>,
        sel_ranges: selectable::SortedSelectionRanges<'_>,
        mark_ranges: &[(usize, usize, usize)],
    ) {
        self.paint_positioned_text_with(i, b, text_color, link_fx, sel_ranges.as_slice(), mark_ranges, selectable::range_in_sorted);
    }

    fn paint_positioned_text_with(
        &mut self,
        i: usize,
        b: &LeafBox,
        text_color: Option<Color>,
        link_fx: Option<&links::LinkFx>,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        range_in: fn(&[(usize, usize, usize)], usize) -> Option<(usize, usize)>,
    ) {
        let collapsed = sel_ranges.is_empty().then(|| self.caret_browse_collapsed_on(i)).flatten();
        let focused = self.caret_window_focused();
        let s = self.env.scale;
        let srgb = self.paint.srgb_blend();
        let n = self.tree.node(i);
        let Some(spec) = n.text_spec() else { return };
        let Some(pt) = spec.positioned() else { return };
        let (zk, zr) = match b.cover {
            Some((k, c)) => (
                k,
                [
                    b.r[0] + c[0] * s,
                    b.r[1] + c[1] * s,
                    b.r[0] + (c[0] + self.node_w(n) * k) * s,
                    b.r[1] + (c[1] + self.node_h(n) * k) * s,
                ],
            ),
            None => (b.sc, b.r),
        };
        let tk = if b.cover.is_some() { 1.0 } else { b.sc };
        let tf = PositionedTransform::from_device_box(self.node_inset(n), pt, zr, zk, s);
        if tf.sx <= 1e-6 || tf.sy <= 1e-6 {
            return;
        }

        for h in &spec.cold.highlights {
            if h.bg.a <= 0.0 { continue; }
            let fill = premul(h.bg, b.o, srgb);
            if h.is_caret() {
                if let Some([cx_s, cy_s, _, ch_s]) = pt.caret(h.start as usize) {
                    let style = crate::runtime::paint::state::highlight_caret_style(h);
                    let caret_w = crate::runtime::paint::state::caret_width_px(Some(style), tk, s);
                    let half = crate::runtime::paint::state::caret_center_offset_px(Some(style), caret_w);
                    let local_x = if half > 0.0 { (cx_s * tf.sx - half).max(0.0) } else { cx_s * tf.sx };
                    let cx = tf.ox + local_x;
                    let caret_x = if (tk - 1.0).abs() <= 1e-5 {
                        let gx = if b.gliding { crate::runtime::paint::state::pixel_snap::text_glide(b.r[0]) } else { 0.0 };
                        (cx - gx).round() + gx
                    } else {
                        cx
                    };
                    let cy = tf.oy + cy_s * tf.sy;
                    let ch = (ch_s * tf.sy).max(1.0);
                    let (caret_y, caret_h) = crate::runtime::paint::state::caret_vertical_span(cy, ch, tk, s, Some(style));
                    let caret_rect = [caret_x, caret_y, caret_w, caret_h];
                    if super::visibility::rect_in_clip(caret_rect, b.clip) && fill[3] > 0.0 {
                        let radius = crate::runtime::paint::state::caret_radius_px(caret_rect, tk, s, Some(style));
                        self.instances.push(rect_inst(caret_rect, fill, radius, b.clip, b.fade));
                    }
                }
                continue;
            }
            let radius = h.radius * s * tk;
            let pad = h.pad * s * tk;
            pt.for_each_range_box(h.start as usize, h.end as usize, |r| {
                let mut pr = tf.pixel_rect(r);
                if pad > 0.0 { pr = [pr[0] - pad, pr[1] - pad, pr[2] + 2.0 * pad, pr[3] + 2.0 * pad]; }
                if !super::visibility::rect_in_clip(pr, b.clip) { return; }
                self.instances.push(rect_inst(pr, fill, radius, b.clip, b.fade));
            });
        }

        if let Some(lfx) = link_fx && !lfx.is_empty() && b.o > 0.0 {
            let base_ul_h = (s * tk).max(1.0);
            let radius = 4.0 * s * tk;
            for &(a, end, p, bg_pad, _) in &lfx.0 {
                let has_bg = p.bg.is_some_and(|c| c.a > 0.0) || p.ring.is_some_and(|(c, w)| c.a > 0.0 && w > 0.0);
                let ul = p.underline.filter(|c| c.a > 0.0);
                let rep = p.replacement_decoration().map(|d| (d, d.decoration_color().or(p.color).or(text_color).unwrap_or(spec.color))).filter(|&(_, c)| c.a > 0.0);
                if !has_bg && ul.is_none() && rep.is_none() { continue; }
                let pad = bg_pad.max(0.0) * s * tk;
                let bg_fill = has_bg.then(|| premul(p.bg.unwrap_or(Color::TRANSPARENT), b.o, srgb));
                let ring = p.ring.filter(|&(c, w)| c.a > 0.0 && w > 0.0).map(|(c, w)| (premul(c, b.o, srgb), w * s * tk));
                let ul_fill = ul.map(|c| premul(c, b.o, srgb));
                pt.for_each_range_box(a as usize, end as usize, |r| {
                    let pr = tf.pixel_rect(r);
                    if pr[2] <= 0.0 || pr[3] <= 0.0 { return; }
                    if let Some(fill) = bg_fill {
                        let bg_rect = if pad > 0.0 {
                            [pr[0] - pad, pr[1], pr[2] + 2.0 * pad, pr[3]]
                        } else {
                            pr
                        };
                        if super::visibility::rect_in_clip(bg_rect, b.clip) {
                            let mut inst = rect_inst(bg_rect, fill, radius, b.clip, b.fade);
                            if let Some((rc, rw)) = ring {
                                inst.border = rc;
                                inst.params[0] = rw;
                                inst.params[3] = b.o;
                            }
                            self.instances.push(inst);
                        }
                    }
                    if let Some(fill) = ul_fill {
                        let ul_h = p.underline_thickness.map_or(base_ul_h, |t| (t * s * tk).max(1.0)).min(pr[3]);
                        let ul_off = p.underline_offset.unwrap_or(0.0) * s * tk;
                        let ul_rect = [pr[0], pr[1] + pr[3] - ul_h + ul_off, pr[2], ul_h];
                        if super::visibility::rect_in_clip(ul_rect, b.clip) {
                            self.instances.push(rect_inst(ul_rect, fill, 0.0, b.clip, b.fade));
                        }
                    }
                    if let Some((d, c)) = rep {
                        let h = d.decoration_thickness().map_or(base_ul_h, |t| (t * s * tk).max(1.0)).min(pr[3]);
                        let off = d.decoration_offset().unwrap_or(0.0) * s * tk;
                        let y = match d.decoration_line() {
                            crate::text::DecorationLine::Underline => pr[1] + pr[3] - h + off,
                            crate::text::DecorationLine::Strikethrough => pr[1] + (pr[3] - h) * 0.5 + off,
                            crate::text::DecorationLine::Overline => pr[1] + off,
                        };
                        let r = [pr[0], y, pr[2], h];
                        if super::visibility::rect_in_clip(r, b.clip) {
                            self.instances.push(rect_inst(r, premul(c, b.o, srgb), 0.0, b.clip, b.fade));
                        }
                    }
                });
            }
        }

        if !spec.selectable || n.input.is_some() {
            return;
        }

        if !mark_ranges.is_empty() {
            let highlight = spec.cold.selection_style.map_or(spec.cold.selection, |st| st.pick(true).0);
            let fill = premul(highlight, b.o, srgb);
            let (instances, sel_rects) = (&mut self.instances, &mut self.paint.selection_rect_indices);
            for &(_, a, end) in mark_ranges.iter().filter(|m| m.0 == i) {
                pt.for_each_range_box(a, end, |r| {
                    let mut pr = tf.pixel_rect(r);
                    if !super::visibility::rect_in_clip(pr, b.clip) { return; }
                    selectable::clamp_vertical_overlap(instances, sel_rects, &mut pr, fill, b.clip);
                    if pr[3] <= 0.0 { return; }
                    let idx = instances.len();
                    instances.push(rect_inst(pr, fill, 0.0, b.clip, b.fade));
                    sel_rects.push(idx);
                });
            }
        }

        if let Some((a, end)) = range_in(sel_ranges, i) {
            let (highlight, _) = spec.cold.selection_style.map_or((spec.cold.selection, None), |st| st.pick(focused));
            let fill = premul(highlight, b.o, srgb);
            let radius = crate::SelectionStyle::radius_of(spec.cold.selection_style) * s * tk;
            let (instances, sel_rects) = (&mut self.instances, &mut self.paint.selection_rect_indices);
            pt.for_each_range_box(a, end, |r| {
                let mut pr = tf.pixel_rect(r);
                if !super::visibility::rect_in_clip(pr, b.clip) { return; }
                selectable::clamp_vertical_overlap(instances, sel_rects, &mut pr, fill, b.clip);
                if pr[3] <= 0.0 { return; }
                let idx = instances.len();
                instances.push(rect_inst(pr, fill, radius, b.clip, b.fade));
                sel_rects.push(idx);
            });
        } else if let Some((byte, aff)) = collapsed
            && let Some([cx_s, cy_s, _, ch_s]) = pt.caret(byte)
        {
            let style = spec.cold.caret_style;
            let caret_w = crate::runtime::paint::state::caret_width_px(style, tk, s);
            let half = crate::runtime::paint::state::caret_center_offset_px(style, caret_w);
            let local_x = if half > 0.0 { (cx_s * tf.sx - half).max(0.0) } else { cx_s * tf.sx };
            let cx = tf.ox + local_x;
            let caret_x = if (tk - 1.0).abs() <= 1e-5 {
                let gx = if b.gliding { crate::runtime::paint::state::pixel_snap::text_glide(b.r[0]) } else { 0.0 };
                (cx - gx).round() + gx
            } else {
                cx
            };
            let cy = tf.oy + cy_s * tf.sy;
            let ch = (ch_s * tf.sy).max(1.0);
            let (caret_y, caret_h) = crate::runtime::paint::state::caret_vertical_span(cy, ch, tk, s, style);
            let caret_rect = [caret_x, caret_y, caret_w, caret_h];
            if super::visibility::rect_in_clip(caret_rect, b.clip) {
                let caret_color = spec.cold.caret.unwrap_or_else(|| text_color.unwrap_or(spec.color));
                let target = super::blink::CaretFingerprint::for_browse(n.id, byte, aff);
                let allow_blink = !spec.flags.has(crate::el::TextFlags::NO_CARET_BLINK);
                let blink_alpha = self.caret_blink_alpha(target, allow_blink, style.and_then(|st| st.pulse));
                if blink_alpha > 0.0 {
                    let radius = crate::runtime::paint::state::caret_radius_px(caret_rect, tk, s, style);
                    self.instances.push(rect_inst(
                        caret_rect,
                        premul(caret_color, b.o * blink_alpha, srgb),
                        radius,
                        b.clip,
                        b.fade,
                    ));
                }
            }
        }
    }
}
