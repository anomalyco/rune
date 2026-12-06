//! Horizontal truncation, live-text clipping and soft-edge fade packing for text leaves.

use super::*;

/// Expands horizontal bounds `r_px` (`[x0, y0, x1, y1]`, device px) for a text leaf whose
/// per-line [`LineLayout`](crate::LineLayout) overflows horizontally (`nowrap: true`) or outdents
/// past its content origin (negative `first_line_x` / `wrap_x`). Returns `r_px` unchanged for all
/// other nodes.
#[inline]
pub(in crate::runtime) fn expand_text_line_layout_x(n: &Node, r_px: [f32; 4], sc: f32, s: f32) -> [f32; 4] {
    let Some(spec) = n.text.as_deref() else { return r_px };
    if spec.cold.line_layouts.is_empty() {
        return r_px;
    }
    let has_nowrap = spec.cold.has_nowrap_line_layout();
    let has_neg = spec.cold.has_negative_line_layout();
    if !has_nowrap && !has_neg {
        return r_px;
    }
    let Some(laid) = n.text_layout.as_ref() else { return r_px };
    let flow = laid.view();
    let ins_l = n.inset[0] * sc * s;
    let ins_r = n.inset[2] * sc * s;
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
fn text_overflow_x(
    n: &Node,
    spec: &TextSpec,
    layout: &parley::Layout<crate::text::Ink>,
    (r, r_exact): ([f32; 4], [f32; 4]),
    ins: [f32; 4],
    sc: f32,
    s: f32,
) -> Option<(f32, f32)> {
    let (x0, x1) = (r[0] + ins[0], r[2] - ins[2]);
    let exact = r_exact[2] - r_exact[0] - ins[0] - ins[2];
    let laid_out = (n.local.w - n.inset[0] - n.inset[2]).max(0.0) * s;
    let has_neg = spec.cold.text_indent < 0.0 || spec.cold.has_negative_line_layout();
    let content_width = if has_neg {
        layout
            .lines()
            .map(|l| l.metrics().inline_min_coord + l.metrics().indent + l.metrics().advance)
            .fold(0.0f32, f32::max)
    } else {
        layout.full_width()
    };
    let overflows = (laid_out <= 0.0 && content_width > 0.0)
        || (content_width > laid_out + 0.5 && content_width * sc > (x1 - x0).max(exact) + 0.5 * sc);
    overflows.then(|| {
        if has_neg {
            if layout.is_rtl() { (x0, r[2]) } else { (r[0], x1) }
        } else {
            (x0, x1)
        }
    })
}

impl RuntimeCore {
    /// The horizontal clip for a truncated or line-clamped text whose laid-out content still runs
    /// past its content box (for instance when the box is narrower than the ellipsis or first
    /// grapheme). `None` when the cut fits. Leaves vertical bounds on the inherited `clip`.
    pub(in crate::runtime) fn truncate_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<[f32; 4]> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(layout)) = (&n.text, n.text_layout.as_ref().and_then(TextLayout::single)) else { return None };
        if !(spec.truncate || n.elided.is_some()) { return None; }
        let ins = n.inset.map(|v| v * sc * s);
        text_overflow_x(n, spec, layout, (r, r_exact), ins, sc, s)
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
    pub(in crate::runtime) fn text_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<([f32; 4], [f32; 4], bool)> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        if n.input.is_some() { return None; }
        let (Some(spec), Some(layout)) = (&n.text, n.text_layout.as_ref().and_then(TextLayout::single)) else { return None };
        let is_live = spec.cold.live.is_some();
        if !(spec.truncate_fade || is_live) { return None; }
        let ins = n.inset.map(|v| v * sc * s);
        let x_cut = text_overflow_x(n, spec, layout, (r, r_exact), ins, sc, s);
        let (y0, y1) = (r[1] + ins[1], r[3] - ins[3]);
        let laid_out_h = (n.local.h - n.inset[1] - n.inset[3]).max(0.0) * s;
        let overflows_y = if laid_out_h <= 0.0 {
            text_height(spec, TextFlow::Single(layout), s) > 0.0
        } else if is_live && layout.len() > 1 {
            let content_h = text_height(spec, TextFlow::Single(layout), s);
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
    pub(in crate::runtime) fn text_ink_bounds(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, tc: [f32; 4]) -> [f32; 4] {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(layout)) = (&n.text, n.text_layout.as_ref().and_then(TextLayout::single)) else {
            return tc;
        };
        let ins = n.inset.map(|v| v * sc * s);
        let fx_bleed = if spec.has_glyph_effects() { spec.effect_bleed_pt() * s * sc } else { 0.0 };
        // Covers ±0.5 px baseline pixel-snapping, AA skirts, ClearType aprons, and stacked diacritics/emoji.
        let font_size_px = spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size, f32::max) * s * sc;
        let pad = 2.0_f32.max(0.25 * font_size_px) + fx_bleed;
        let flow = TextFlow::Single(layout);
        let w = text_width(layout.full_width() * sc);
        let h = text_height(spec, flow, s) * sc;
        let ox_a = text_x(spec, r[0] + ins[0], r[2] - ins[2], w, flow.flow());
        let ox_b = text_x(spec, r_exact[0] + ins[0], r_exact[2] - ins[2], w, flow.flow());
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

    /// Text-only clipping leaves the box's fill/border and descendants untouched, while clipping
    /// and fading every primitive emitted by the text leaf itself (glyphs, selection highlights,
    /// marks, decorations, inline images/icons, and carets).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn clip_text_instances(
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
            && let Some(spec) = &self.tree.nodes[i].text
        {
            let mut widths = fade;
            let mut origins = fade_origin;
            if spec.truncate_fade && overflows {
                let width = (spec.style.size * spec.cold.fade_em * sc * s).min((bounds[2] - bounds[0]).max(0.0)).clamp(0.0, 65504.0);
                // The fade is where the text is cut: the end of its own paragraph, which runs out
                // past the box on that side. An Arabic title in a left-to-right row fades on the
                // left and keeps its first words whole; a Latin one in a right-to-left row on the
                // right.
                let line = self.tree.nodes[i].text_layout.as_ref().and_then(TextLayout::single).map_or(crate::el::Flow::Ltr, |l| crate::el::Flow::of_layout(l));
                let own = if (spec.align == Align::End) != (line == crate::el::Flow::Rtl) { [width, 0.0, 0.0, 0.0] }
                    else { [0.0, 0.0, width, 0.0] };
                inherit_fade(&mut widths, &mut origins, bounds, own);
            }
            let packed = crate::render::pack_fade(widths, origins, text_clip);
            for instance in &mut self.instances[text_start..] {
                instance.clip = text_clip;
                instance.fade = packed;
            }
        }
    }
}

/// Line index range `lo..hi` in `layout` visited by `glyphs_in_band_cached` for `band`.
pub(super) fn band_line_range(layout: &parley::Layout<crate::text::Ink>, band: &std::ops::Range<f32>) -> (usize, usize) {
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
