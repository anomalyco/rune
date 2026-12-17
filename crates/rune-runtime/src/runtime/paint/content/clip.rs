//! Horizontal truncation, live-text clipping and soft-edge fade packing for text leaves.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Expands horizontal bounds `r_px` (`[x0, y0, x1, y1]`, device px) for a text leaf whose
/// per-line [`LineLayout`](crate::LineLayout) overflows horizontally (`nowrap: true`) or outdents
/// past its content origin (negative `first_line_x` / `wrap_x`). Returns `r_px` unchanged for all
/// other nodes.
#[inline]
#[doc(hidden)] pub fn expand_text_line_layout_x(n: &Node, inset: [f32; 4], r_px: [f32; 4], sc: f32, s: f32) -> [f32; 4] {
    let Some(spec) = n.text_spec() else { return r_px };
    if spec.cold.line_layouts.is_empty() {
        return r_px;
    }
    let has_nowrap = spec.cold.has_nowrap_line_layout();
    let has_neg = spec.cold.has_negative_line_layout();
    if !has_nowrap && !has_neg {
        return r_px;
    }
    let Some(laid) = n.text_layout() else { return r_px };
    let flow = laid.view();
    let ins_l = inset[0] * sc * s;
    let ins_r = inset[2] * sc * s;
    let x0_base = r_px[0] + ins_l;
    let mut out = r_px;
    if has_nowrap {
        let caret_pad = if n.input.is_some() { 2.0 * sc * s } else { 0.0 };
        out[2] = out[2].max(x0_base + flow.full_width() * sc + ins_r.max(caret_pad));
    }
    if let Some((lo, hi)) = flow.extent() {
        out[0] = out[0].min(x0_base + lo * sc);
        out[2] = out[2].max(x0_base + hi * sc);
    }
    out
}

/// Returns the device-pixel horizontal clip edges `(cx0, cx1)` when `layout` overflows `n`'s
/// content width, or `None` when it fits.
///
/// Layout width already includes display scale `s`; the drawn box also includes the
/// element/ancestor transform `sc`. A text overflows only when it runs past both its laid-out box
/// and the box drawn now: snapping each edge to a whole pixel can leave the drawn box a sliver
/// short, and a box springing to a new layout (`animate_layout`, a flight) is short until it lands.
/// When negative `text_indent` or negative `LineLayout` outdents past the start inset, the start
/// edge stays at the outer box edge (`r[0]` LTR / `r[2]` RTL) while the end edge remains inset.
#[allow(clippy::too_many_arguments)]
fn text_overflow_x(
    n: &Node,
    inset: [f32; 4],
    spec: &TextSpec,
    laid: &TextLayout,
    (r, r_exact): ([f32; 4], [f32; 4]),
    ins: [f32; 4],
    sc: f32,
    s: f32,
) -> Option<(f32, f32)> {
    let (x0, x1) = (r[0] + ins[0], r[2] - ins[2]);
    let exact = r_exact[2] - r_exact[0] - ins[0] - ins[2];
    let laid_out = (n.local.w - inset[0] - inset[2]).max(0.0) * s;
    let has_neg = spec.cold.text_indent < 0.0 || spec.cold.has_negative_line_layout();
    let (content_width, is_rtl) = match laid {
        TextLayout::Single(layout) => {
            let cw = if has_neg {
                layout
                    .lines()
                    .map(|l| l.metrics().inline_min_coord + l.metrics().indent + l.metrics().advance)
                    .fold(0.0f32, f32::max)
            } else {
                layout.full_width()
            };
            (cw, layout.is_rtl())
        }
        TextLayout::Custom(custom) => (custom.full_width, false),
        _ => return None,
    };
    let overflows = (laid_out <= 0.0 && content_width > 0.0)
        || (content_width > laid_out + 0.5 && content_width * sc > (x1 - x0).max(exact) + 0.5 * sc);
    overflows.then(|| {
        if has_neg {
            if is_rtl { (x0, r[2]) } else { (r[0], x1) }
        } else {
            (x0, x1)
        }
    })
}

impl PaintContentClipCoreExt for RuntimeCore {
    /// The horizontal clip for a truncated or line-clamped text whose laid-out content still runs
    /// past its content box (for instance when the box is narrower than the ellipsis or first
    /// grapheme). `None` when the cut fits. Leaves vertical bounds on the inherited `clip`.
    fn truncate_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<[f32; 4]> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text(), n.text_layout()) else { return None };
        if !matches!(laid, TextLayout::Single(_) | TextLayout::Custom(_)) { return None; }
        if !(spec.truncate || n.elided.is_some()) { return None; }
        let raw_ins = self.tree.tables.node_inset(n);
        let ins = raw_ins.map(|v| v * sc * s);
        text_overflow_x(n, raw_ins, spec, laid, (r, r_exact), ins, sc, s)
            .map(|(cx0, cx1)| [clip[0].max(cx0), clip[1], clip[2].min(cx1), clip[3]])
    }

    /// The rectangle an overflowing live or fade-truncated text clips its glyphs to (edges, device
    /// pixels), its fade-origin box, and whether it overflows horizontally; `None` when the text
    /// fits on every axis it is responsible for clipping (or for editable fields, which clip via
    /// `single_line_scroll` / placeholder clipping).
    ///
    /// `truncate_fade` is strictly horizontal truncation (matching `truncate_clip`,
    /// `single_line_scroll`, and CSS `overflow-x: clip; overflow-y: visible`) and always leaves
    /// vertical bounds on the inherited `clip`. `live_text` likewise leaves single-line and
    /// vertically fitting text unclipped vertically, clipping `y` only when a multi-line update
    /// overflows its fixed box height or the box height itself is zero. This prevents shaving
    /// ascenders, descenders, or AA skirts whose rounded baseline sits past a tight or
    /// pixel-snapped line box at fractional DPI scales.
    fn text_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<([f32; 4], [f32; 4], bool)> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        if n.input.is_some() { return None; }
        let (Some(spec), Some(laid)) = (&n.text(), n.text_layout()) else { return None };
        if !matches!(laid, TextLayout::Single(_) | TextLayout::Custom(_)) { return None; }
        let is_live = spec.cold.live.is_some();
        if !(spec.truncate_fade || is_live) { return None; }
        let raw_ins = self.tree.tables.node_inset(n);
        let ins = raw_ins.map(|v| v * sc * s);
        let x_cut = text_overflow_x(n, raw_ins, spec, laid, (r, r_exact), ins, sc, s);
        let (y0, y1) = (r[1] + ins[1], r[3] - ins[3]);
        let laid_out_h = (n.local.h - raw_ins[1] - raw_ins[3]).max(0.0) * s;
        let line_count = match laid {
            TextLayout::Single(l) => l.len(),
            TextLayout::Custom(c) => c.measured.lines.len(),
            _ => 0,
        };
        let overflows_y = if laid_out_h <= 0.0 {
            text_height(spec, laid.view(), s) > 0.0
        } else if is_live && line_count > 1 {
            let content_h = text_height(spec, laid.view(), s);
            let exact_h = r_exact[3] - r_exact[1] - ins[1] - ins[3];
            content_h > laid_out_h + 0.5 && content_h * sc > (y1 - y0).max(exact_h) + 0.5 * sc
        } else {
            false
        };
        if x_cut.is_none() && !overflows_y {
            return None;
        }
        let (bx0, bx1) = x_cut.unwrap_or((clip[0], clip[2]));
        let (by0, by1) = if overflows_y { (y0, y1) } else { (clip[1], clip[3]) };
        let bounds = [bx0, by0, bx1, by1];
        Some((intersect(clip, bounds), bounds, x_cut.is_some()))
    }

    /// Conservative device-pixel bounds covering all ink a text leaf clipped to `tc` can paint.
    /// Used by rounded-clip isolation to test whether a text leaf whose `text_clip` inherits
    /// outer bounds on an unclipped axis still sits clear of an ancestor rounded clip's corners.
    fn text_ink_bounds(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, tc: [f32; 4]) -> [f32; 4] {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(layout)) = (&n.text(), n.text_layout().and_then(TextLayout::single)) else {
            return tc;
        };
        let ins = self.tree.tables.node_inset(n).map(|v| v * sc * s);
        let fx_bleed = spec.paint_bleed_pt() * s * sc;
        // Covers ±0.5 px baseline pixel-snapping, AA skirts, ClearType aprons, and stacked diacritics/emoji.
        let font_size_px = spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size, f32::max) * s * sc;
        let pad = 2.0_f32.max(0.25 * font_size_px) + fx_bleed;
        let flow = TextFlow::Single(layout);
        let w = text_width(layout.full_width() * sc);
        let h = text_height(spec, flow, s) * sc;
        let ox_a = text_x_flow(spec, r[0] + ins[0], r[2] - ins[2], w, flow, sc);
        let ox_b = text_x_flow(spec, r_exact[0] + ins[0], r_exact[2] - ins[2], w, flow, sc);
        let (ox_lo, ox_hi) = (ox_a.min(ox_b), ox_a.max(ox_b));
        let oy_a = text_y(spec, r[1] + ins[1], r[3] - ins[3], h);
        let oy_b = text_y(spec, r_exact[1] + ins[1], r_exact[3] - ins[3], h);
        let (oy_lo, oy_hi) = (oy_a.min(oy_b), oy_a.max(oy_b));
        let mut min_x = (r[0].min(r_exact[0]) + ins[0]).min(ox_lo);
        let mut max_x = (r[2].max(r_exact[2]) - ins[2]).max(ox_hi + w);
        let mut min_y = r[1].min(r_exact[1]) + ins[1];
        let mut max_y = r[3].max(r_exact[3]) - ins[3];
        for line in layout.lines() {
            let m = line.metrics();
            min_x = min_x.min(ox_lo + m.inline_min_coord.min(m.indent) * sc);
            max_x = max_x.max(ox_hi + m.inline_max_coord.max(m.inline_min_coord + m.indent + m.advance) * sc);
            min_y = min_y.min(oy_lo + m.block_min_coord.min(m.content_block_min_coord) * sc);
            max_y = max_y.max(oy_hi + m.block_max_coord.max(m.content_block_max_coord) * sc);
        }
        [
            (min_x - pad).max(tc[0]),
            (min_y - pad).max(tc[1]),
            (max_x + pad).min(tc[2]),
            (max_y + pad).min(tc[3]),
        ]
    }

    /// Whether a `single_line` text input's horizontal clip (`[x0, x1]`) either leaves `clip`
    /// unchanged or keeps all conservative text and placeholder ink strictly clear of the
    /// ancestor rounded `mask`'s corners.
    fn single_line_clear_of_rounded(
        &self,
        i: usize,
        (r, r_exact): ([f32; 4], [f32; 4]),
        sc: f32,
        clip: [f32; 4],
        (mask, radii): ([f32; 4], [f32; 4]),
    ) -> bool {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(inp)) = (&n.text(), &n.input) else {
            return true;
        };
        if n.text_layout().is_none() {
            return true;
        }
        if inp.geometry.is_some() {
            return false;
        }
        let ins = self.tree.tables.node_inset(n).map(|v| v * sc * s);
        let (rx0, rx1) = (r[0] + ins[0], r[2] - ins[2]);
        if rx0 <= clip[0] && rx1 >= clip[2] {
            return true;
        }
        let x0 = rx0.min(r_exact[0] + ins[0]);
        let x1 = rx1.max(r_exact[2] - ins[2]);
        let tc = [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]];
        if tc[2] <= tc[0] || tc[3] <= tc[1] {
            return true;
        }
        let mut ink = self.text_ink_bounds(i, (r, r_exact), sc, tc);
        if inp.edit.text.is_empty() && inp.edit.preedit().is_none() && !inp.placeholder.is_empty() {
            let pl_style = inp.placeholder_style.unwrap_or(spec.style);
            let pl_vgap = crate::runtime::commit::text_layout::placeholder_vgap(spec, s) * sc;
            let pl_h = pl_style.line_px().max(pl_style.size * 1.5) * s * sc;
            let pl_pad = 2.0_f32.max(0.25 * pl_style.size * s * sc) + spec.paint_bleed_pt() * s * sc;
            let y0 = r[1].min(r_exact[1]) + ins[1];
            let y1 = r[3].max(r_exact[3]) - ins[3];
            let oy_a = text_y(spec, r[1] + ins[1], r[3] - ins[3], pl_h) + pl_vgap;
            let oy_b = text_y(spec, r_exact[1] + ins[1], r_exact[3] - ins[3], pl_h) + pl_vgap;
            ink[1] = ink[1].min(y0.min(oy_a.min(oy_b)) - pl_pad).max(tc[1]);
            ink[3] = ink[3].max(y1.max(oy_a.max(oy_b) + pl_h) + pl_pad).min(tc[3]);
        }
        inside_rounded(ink, mask, radii)
    }

    /// Whether text leaf `i`'s horizontal `truncate_fade` smoothstep ramp overlaps an active
    /// ancestor soft fade with a different curve tag (linear or explicit stops).
    fn text_truncate_fade_mixed(
        &self,
        i: usize,
        (r, r_exact): ([f32; 4], [f32; 4]),
        sc: f32,
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
    ) -> bool {
        let Some(spec) = &self.tree.nodes[i].text() else { return false };
        if !spec.truncate_fade { return false; }
        let Some((text_clip, bounds, true)) = self.text_clip(i, (r, r_exact), sc, clip) else { return false };
        let width = (spec.style.size * spec.cold.fade_em * sc * self.env.scale)
            .min((bounds[2] - bounds[0]).max(0.0))
            .clamp(0.0, 65504.0);
        if width <= 0.0 { return false; }
        let line = self.tree.nodes[i].text_layout().and_then(TextLayout::single).map_or(crate::el::Flow::Ltr, |l| crate::el::Flow::of_layout(l));
        let own = if (spec.align == Align::End) != (line == crate::el::Flow::Rtl) {
            [width, 0.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, width, 0.0]
        };
        crate::runtime::paint::soft_edges::mixed_fade_overlap(fade, fade_origin, text_clip, bounds, own)
    }

    /// Text-only clipping leaves the box's fill/border and descendants untouched, while clipping
    /// and fading every primitive emitted by the text leaf itself (glyphs, selection highlights,
    /// marks, decorations, inline images/icons, and carets).
    #[allow(clippy::too_many_arguments)]
    fn clip_text_instances(
        &mut self,
        i: usize,
        text_start: Option<usize>,
        (r, r_exact): ([f32; 4], [f32; 4]),
        sc: f32,
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
    ) {
        let Some(text_start) = text_start else { return };
        let s = self.env.scale;
        if let Some((text_clip, bounds, overflows)) = self.text_clip(i, (r, r_exact), sc, clip)
            && let Some(spec) = &self.tree.nodes[i].text()
        {
            let mut widths = fade;
            let mut origins = fade_origin;
            if spec.truncate_fade && overflows {
                let width = (spec.style.size * spec.cold.fade_em * sc * s).min((bounds[2] - bounds[0]).max(0.0)).clamp(0.0, 65504.0);
                // The fade is where the text is cut: the end of its own paragraph, which runs out
                // past the box on that side. An Arabic title in a left-to-right row fades on the
                // left and keeps its first words whole; a Latin one in a right-to-left row on the
                // right.
                let line = self.tree.nodes[i].text_layout().and_then(TextLayout::single).map_or(crate::el::Flow::Ltr, |l| crate::el::Flow::of_layout(l));
                let own = if (spec.align == Align::End) != (line == crate::el::Flow::Rtl) { [width, 0.0, 0.0, 0.0] }
                    else { [0.0, 0.0, width, 0.0] };
                inherit_fade(&mut widths, &mut origins, text_clip, bounds, own);
            }
            let packed = crate::render::pack_fade(widths, origins, text_clip);
            for instance in &mut self.instances[text_start..] {
                instance.clip = text_clip;
                instance.fade = packed;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait PaintContentClipCoreExt {
    fn truncate_clip(&self, i: usize, arg0: ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<[f32; 4]>;
    fn text_clip(&self, i: usize, arg0: ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<([f32; 4], [f32; 4], bool)>;
    fn text_ink_bounds(&self, i: usize, arg0: ([f32; 4], [f32; 4]), sc: f32, tc: [f32; 4]) -> [f32; 4];
    fn single_line_clear_of_rounded(&self, i: usize, arg0: ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4], arg1: ([f32; 4], [f32; 4])) -> bool;
    fn text_truncate_fade_mixed(&self, i: usize, arg0: ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4]) -> bool;
    fn clip_text_instances(&mut self, i: usize, text_start: Option<usize>, arg0: ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4]);
}

/// Line index range `lo..hi` in `layout` visited by `glyphs_in_band_cached` for `band`.
#[doc(hidden)] pub fn band_line_range(layout: &crate::text::BrokenParagraph, band: &std::ops::Range<f32>) -> (usize, usize) {
    let len = layout.len();
    if len == 0 {
        return (0, 0);
    }
    let lo = if band.start > 0.0 {
        let (mut a, mut b) = (0, len);
        while a < b {
            let mid = (a + b) / 2;
            if layout.get(mid).is_some_and(|l| l.metrics().block_max_coord < band.start) { a = mid + 1 } else { b = mid }
        }
        a
    } else {
        0
    };
    let hi = if layout.get(len - 1).is_some_and(|l| l.metrics().block_min_coord <= band.end) {
        len
    } else {
        let (mut a, mut b) = (lo, len);
        while a < b {
            let mid = (a + b) / 2;
            if layout.get(mid).is_some_and(|l| l.metrics().block_min_coord <= band.end) { a = mid + 1 } else { b = mid }
        }
        a
    };
    (lo, hi)
}

#[inline(always)]
fn corner_deltas(rect: [f32; 4], mask: [f32; 4], k: usize) -> (f32, f32) {
    match k {
        0 => (rect[0] - mask[0], rect[1] - mask[1]),
        1 => (mask[2] - rect[2], rect[1] - mask[1]),
        2 => (mask[2] - rect[2], mask[3] - rect[3]),
        _ => (rect[0] - mask[0], mask[3] - rect[3]),
    }
}

/// True when a sharp rectangular clip corner inset `(dx, dy)` inside a rounded mask corner with
/// signed `radius` misses that corner's curve, including a `0.5` px AA band on both masks. For
/// continuous corners (`radius < 0`), `sd_continuous`'s polynomial factor `g(u)` stays strictly
/// above `1.0` across `[-1, 1]`, so `sd_continuous(p, -radius) < sd_circular(p, e)`.
#[inline(always)]
fn corner_point_clear(dx: f32, dy: f32, radius: f32) -> bool {
    if !dx.is_finite() || !dy.is_finite() || dx < 0.0 || dy < 0.0 {
        return false;
    }
    let e = crate::render::corner_extent(radius);
    if e <= 0.0 || dx >= e || dy >= e {
        return true;
    }
    let qx = (e - dx + 0.5).max(0.0);
    let qy = (e - dy + 0.5).max(0.0);
    qx.hypot(qy) <= e - 0.5
}

/// True when an inner rounded corner (`r_in`) inset `(dx, dy)` inside an outer rounded corner
/// (`r_out`) stays clear of the outer corner's curve, including the `0.5` px AA band on both.
#[inline(always)]
fn corner_arc_clear(dx: f32, dy: f32, r_out: f32, r_in: f32) -> bool {
    if corner_point_clear(dx, dy, r_out) {
        return true;
    }
    if r_in <= 0.0 || dx < 1.0 || dy < 1.0 {
        return false;
    }
    let e_out = crate::render::corner_extent(r_out);
    if e_out < 1.0 {
        return false;
    }
    // `sd_rounded` is monotonically non-decreasing in radius, so clamping `r_in` to `e_out - 1.0`
    // covers pills (`r_in >= e_out`) strictly nested inside a smaller outer radius.
    let r_eff = r_in.min(e_out - 1.0);
    let cx = (e_out - dx - r_eff).max(0.0);
    let cy = (e_out - dy - r_eff).max(0.0);
    cx.hypot(cy) + r_eff + 0.5 <= e_out - 0.5
}

#[inline(always)]
fn corner_fits_cut(cut: [f32; 4], src: [f32; 4], radius: f32) -> bool {
    let half_w = (cut[2] - cut[0]) * 0.5;
    let half_h = (cut[3] - cut[1]) * 0.5;
    let abs_r = radius.abs();
    if abs_r > half_w || abs_r > half_h {
        return false;
    }
    let e = crate::render::corner_extent(radius);
    (e <= half_w || (cut[0] == src[0] && cut[2] == src[2]))
        && (e <= half_h || (cut[1] == src[1] && cut[3] == src[3]))
}

#[inline(always)]
fn radii_pack_exact(rect: [f32; 4], radii: [f32; 4]) -> bool {
    let has_pos = radii.iter().any(|&r| r > 0.0);
    let has_neg = radii.iter().any(|&r| r < 0.0);
    !(has_pos && has_neg)
        && crate::render::unpack_clip_radii(crate::render::pack_clip_radii(rect, radii)) == radii
}

/// Simplifies `*round` against the rectangular `*clip`. Returns `true` when `*round` collapses to
/// a plain rectangle (`*round = None`, `*clip = cut`). When only a subset of corners are cleared
/// on integer-aligned trimmed edges, drops those corners to `0.0` in place; `narrow_on_trim` also
/// tightens `*clip` to `cut`.
#[inline(always)]
#[doc(hidden)] pub fn trim_round_mask(
    clip: &mut [f32; 4],
    round: &mut Option<([f32; 4], [f32; 4])>,
    narrow_on_trim: bool,
) -> bool {
    let Some((mask, radii)) = *round else { return false };
    let cut = intersect(*clip, mask);
    if cut[2] <= cut[0] || cut[3] <= cut[1] || radii == [0.0; 4] {
        *clip = cut;
        *round = None;
        return true;
    }
    if cut == mask {
        return false;
    }
    let q = crate::render::unpack_clip_radii(crate::render::pack_clip_radii(mask, radii));
    if q == [0.0; 4] {
        *clip = cut;
        *round = None;
        return true;
    }
    let mut next = [0.0f32; 4];
    for (k, slot) in next.iter_mut().enumerate() {
        let (dx, dy) = corner_deltas(cut, mask, k);
        if corner_point_clear(dx, dy, q[k]) {
            *slot = 0.0;
        } else if dx == 0.0 && dy == 0.0 && corner_fits_cut(cut, mask, q[k]) {
            *slot = q[k];
        } else {
            return false;
        }
    }
    if next == [0.0; 4] {
        *clip = cut;
        *round = None;
        return true;
    }
    // Keep newly trimmed straight edges integer-aligned so `sd_rounded` never squares fractional AA.
    if (0..4).any(|e| cut[e] != mask[e] && cut[e].fract() != 0.0) || !radii_pack_exact(cut, next) {
        return false;
    }
    *round = Some((cut, next));
    if narrow_on_trim {
        *clip = cut;
    }
    false
}

/// True when `inner` lies completely inside `outer` and every corner of `outer` is either cleared
/// (including `0.5` px AA bands) or identically matched by `inner`, so `outer` can be dropped.
#[doc(hidden)] pub fn rounded_contains(
    (o_rect, o_r): ([f32; 4], [f32; 4]),
    (i_rect, i_r): ([f32; 4], [f32; 4]),
) -> bool {
    if o_rect == i_rect && o_r == i_r {
        return true;
    }
    if i_rect[2] <= i_rect[0]
        || i_rect[3] <= i_rect[1]
        || i_rect[0] < o_rect[0]
        || i_rect[1] < o_rect[1]
        || i_rect[2] > o_rect[2]
        || i_rect[3] > o_rect[3]
        || !o_rect.iter().all(|v| v.is_finite())
        || !i_rect.iter().all(|v| v.is_finite())
    {
        return false;
    }
    if (0..4).any(|e| (i_rect[e] - o_rect[e]).abs() < 1.0 && o_rect[e].fract() != 0.0) {
        return false;
    }
    let oq = crate::render::unpack_clip_radii(crate::render::pack_clip_radii(o_rect, o_r));
    if oq == [0.0; 4] {
        return true;
    }
    let iq = crate::render::unpack_clip_radii(crate::render::pack_clip_radii(i_rect, i_r));
    (0..4).all(|k| {
        let (dx, dy) = corner_deltas(i_rect, o_rect, k);
        corner_arc_clear(dx, dy, oq[k], iq[k])
            || (dx == 0.0 && dy == 0.0 && oq[k] == iq[k] && corner_fits_cut(i_rect, o_rect, oq[k]))
    })
}

#[inline(always)]
fn clamp_signed_radii(edges: [f32; 4], radii: [f32; 4]) -> [f32; 4] {
    let half = ((edges[2] - edges[0]) * 0.5).min((edges[3] - edges[1]) * 0.5).max(0.0);
    radii.map(|r| {
        if !r.is_finite() || r == 0.0 {
            0.0
        } else {
            r.abs().min(half).copysign(r)
        }
    })
}

/// Returns `(edges, radii)` when `inst` already anti-aliases its own outer boundary via
/// `clamp(0.5 - sd_rounded(p - center, half, inst.radii), 0, 1)`.
#[inline(always)]
fn rounded_box_shape(inst: &Instance) -> Option<([f32; 4], [f32; 4])> {
    let [x, y, w, h] = inst.rect;
    if !(w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    let ok = match inst.kind()? {
        crate::render::Kind::Rect => !(inst.uv[2] == 0.0 && inst.uv[3] < 0.0) && inst.params[2] <= 0.5,
        crate::render::Kind::Gradient => inst.params[2] <= 0.5,
        crate::render::Kind::Radial => !(inst.uv[2] == 0.0 && inst.uv[3] != 0.0) && inst.params[2] <= 0.5,
        crate::render::Kind::Dashed => inst.uv[3] <= 0.5 && inst.params[2] <= 0.5,
        crate::render::Kind::Inset | crate::render::Kind::Image | crate::render::Kind::BackdropBlur => true,
        _ => false,
    };
    ok.then_some(([x, y, x + w, y + h], inst.radii))
}

/// Returns the subset of `clip_radii` that `clip_edges` still needs to mask when the primitive
/// itself already clips its outer boundary to rounded rectangle `(shape_edges, shape_radii)`.
///
/// Any corner where the primitive sits flush on the clip corner (`dx == 0 && dy == 0`, or a
/// sub-pixel concentric inset `0 < dx < 1 && 0 < dy < 1` such as `border_paint::fill_under` under
/// a 1 px border) with the same curve style (circular vs. continuous) and an equal or tighter
/// clamped radius is already anti-aliased by the primitive's own `sd_rounded` and drops to `0.0`,
/// preventing the clip mask from squaring edge alpha.
#[doc(hidden)] pub fn residual_clip_radii(
    shape_edges: [f32; 4],
    shape_radii: [f32; 4],
    clip_edges: [f32; 4],
    clip_radii: [f32; 4],
) -> Option<[f32; 4]> {
    if !(shape_edges[2] > shape_edges[0]
        && shape_edges[3] > shape_edges[1]
        && clip_edges[2] > clip_edges[0]
        && clip_edges[3] > clip_edges[1]
        && shape_edges.iter().all(|v| v.is_finite())
        && clip_edges.iter().all(|v| v.is_finite()))
    {
        return Some(clip_radii);
    }
    let cr = clamp_signed_radii(clip_edges, clip_radii);
    if cr == [0.0; 4] {
        return None;
    }
    let sr = clamp_signed_radii(shape_edges, shape_radii);
    let cut = intersect(shape_edges, clip_edges);
    if !(cut[2] > cut[0] && cut[3] > cut[1]) {
        return Some(clip_radii);
    }
    let mut next = cr;
    let mut changed = false;
    for (k, slot) in next.iter_mut().enumerate() {
        let rk = cr[k];
        if rk == 0.0 {
            continue;
        }
        let sk = sr[k];
        if sk == 0.0 || (sk < 0.0) != (rk < 0.0) {
            continue;
        }
        let (dx, dy) = corner_deltas(shape_edges, clip_edges, k);
        if dx < -1e-4 || dy < -1e-4 {
            continue;
        }
        let (dx, dy) = (dx.max(0.0), dy.max(0.0));
        let covered = if dx <= 1e-4 && dy <= 1e-4 {
            sk.abs() + 1e-4 >= rk.abs() && corner_fits_cut(cut, clip_edges, rk)
        } else if dx < 1.0 && dy < 1.0 && corner_fits_cut(cut, clip_edges, rk) {
            if rk > 0.0 {
                let r_eff = sk.min(rk);
                let cx = (rk - dx - r_eff).max(0.0);
                let cy = (rk - dy - r_eff).max(0.0);
                cx.hypot(cy) + r_eff <= rk + 1e-4
            } else {
                (-sk) + dx.min(dy) + 1e-4 >= -rk
            }
        } else {
            false
        };
        if covered {
            *slot = 0.0;
            changed = true;
        }
    }
    if !changed {
        return Some(clip_radii);
    }
    if next == [0.0; 4] {
        return None;
    }
    let orig_q = crate::render::unpack_clip_radii(crate::render::pack_clip_radii(clip_edges, clip_radii));
    let next_q = crate::render::unpack_clip_radii(crate::render::pack_clip_radii(clip_edges, next));
    if (0..4).all(|k| next[k] == 0.0 || next_q[k] == orig_q[k]) {
        Some(next)
    } else {
        Some(clip_radii)
    }
}

/// Applies `clip_radii` to `inst.fade[3]`, omitting corners that `inst`'s own rounded-rect SDF
/// already enforces identically or more tightly so edge coverage is anti-aliased once.
#[inline]
#[doc(hidden)] pub fn apply_rounded_clip_to_instance(inst: &mut Instance, clip_radii: [f32; 4]) {
    if let Some((shape_edges, shape_radii)) = rounded_box_shape(inst) {
        if let Some(radii) = residual_clip_radii(shape_edges, shape_radii, inst.clip, clip_radii) {
            inst.round_clip_corners(radii);
        }
    } else {
        inst.round_clip_corners(clip_radii);
    }
}

/// Strips matching corner radii from fill-only instances whose box equals `layer_clip` when an
/// enclosing non-blur, non-shader layer composite already applies `layer_radii` (unpacked from
/// that layer's `fade[3]`) once on composite.
#[doc(hidden)] pub fn strip_layer_round_radii(
    instances: &mut [Instance],
    surfaces: &mut [crate::render::PaintSurfaceDraw],
    (layer_clip, layer_radii): ([f32; 4], [f32; 4]),
) {
    if !(layer_clip[2] > layer_clip[0]
        && layer_clip[3] > layer_clip[1]
        && layer_clip.iter().all(|v| v.is_finite()))
    {
        return;
    }
    let strip = |rect: [f32; 4], radii: &mut [f32; 4]| {
        let edges = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
        if !(0..4).all(|e| (edges[e] - layer_clip[e]).abs() <= 1e-4) {
            return;
        }
        let sr = clamp_signed_radii(edges, *radii);
        for (slot, (&lr, &sk)) in radii.iter_mut().zip(layer_radii.iter().zip(&sr)) {
            if lr != 0.0 && sk != 0.0 && (sk < 0.0) == (lr < 0.0) && sk.abs() <= lr.abs() + 1e-4 {
                *slot = 0.0;
            }
        }
    };
    for inst in instances {
        let fill_only = match inst.kind() {
            Some(crate::render::Kind::Rect) => {
                inst.params[0] == 0.0
                    && inst.params[2] <= 0.5
                    && !(inst.uv[2] == 0.0 && inst.uv[3] < 0.0)
            }
            Some(crate::render::Kind::Gradient) => inst.params[0] == 0.0 && inst.params[2] <= 0.5,
            Some(crate::render::Kind::Radial) => {
                inst.params[2] <= 0.5 && !(inst.uv[2] == 0.0 && inst.uv[3] != 0.0)
            }
            Some(crate::render::Kind::Image) => true,
            _ => false,
        };
        if fill_only {
            strip(inst.rect, &mut inst.radii);
        }
    }
    #[cfg(feature = "media")]
    for surface in surfaces {
        strip(surface.rect, &mut surface.radii);
    }
    #[cfg(not(feature = "media"))]
    let _ = surfaces;
}

/// Applies direct rounded-clip corners (skipping corners already enforced by each primitive's own
/// rounded-rect SDF) or strips redundant fill-only radii already enforced by an enclosing layer's
/// rounded clip composite.
#[inline]
#[doc(hidden)] pub fn apply_node_rounded_clip(
    instances: &mut [Instance],
    surfaces: &mut [crate::render::PaintSurfaceDraw],
    clip: [f32; 4],
    rounded: Option<([f32; 4], [f32; 4])>,
    layer_round: Option<([f32; 4], [f32; 4])>,
    glyphs_clear: bool,
    rel_text_start: Option<usize>,
) {
    if let Some((_, radii)) = rounded {
        for (idx, instance) in instances.iter_mut().enumerate() {
            if glyphs_clear && rel_text_start.is_some_and(|ts| idx >= ts) && instance.clip != clip {
                continue;
            }
            apply_rounded_clip_to_instance(instance, radii);
        }
        #[cfg(feature = "media")]
        for surface in surfaces {
            let [x, y, w, h] = surface.rect;
            let residual = if w > 0.0 && h > 0.0 {
                residual_clip_radii([x, y, x + w, y + h], surface.radii, clip, radii)
            } else {
                Some(radii)
            };
            if let Some(r) = residual {
                surface.fade[3] = crate::render::pack_clip_radii(clip, r);
            }
        }
        #[cfg(not(feature = "media"))]
        let _ = surfaces;
    } else if let Some(lr) = layer_round {
        strip_layer_round_radii(instances, surfaces, lr);
    }
}
