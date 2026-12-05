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

impl RuntimeCore {
    /// The horizontal clip for a truncated or line-clamped text whose laid-out content still runs
    /// past its content box (for instance when the box is narrower than the ellipsis or first
    /// grapheme). `None` when the cut fits.
    pub(in crate::runtime) fn truncate_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<[f32; 4]> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(layout)) = (&n.text, n.text_layout.as_ref().and_then(TextLayout::single)) else { return None };
        if !(spec.truncate || n.elided.is_some()) { return None; }
        let ins = n.inset.map(|v| v * sc * s);
        let (x0, x1) = (r[0] + ins[0], r[2] - ins[2]);
        let exact = r_exact[2] - r_exact[0] - ins[0] - ins[2];
        let laid_out = (n.local.w - n.inset[0] - n.inset[2]).max(0.0) * s;
        let has_neg = spec.cold.text_indent < 0.0 || spec.cold.has_negative_line_layout();
        let content_width = if has_neg {
            layout.lines().map(|l| l.metrics().inline_min_coord + l.metrics().indent + l.metrics().advance).fold(0.0f32, f32::max)
        } else {
            layout.full_width()
        };
        let overflows = (laid_out <= 0.0 && content_width > 0.0)
            || (content_width > laid_out + 0.5 && content_width * sc > (x1 - x0).max(exact) + 0.5 * sc);
        overflows.then(|| {
            let (cx0, cx1) = if has_neg {
                if layout.is_rtl() { (x0, r[2]) } else { (r[0], x1) }
            } else {
                (x0, x1)
            };
            [clip[0].max(cx0), clip[1], clip[2].min(cx1), clip[3]]
        })
    }

    /// The rectangle a live or truncated text clips its glyphs to (edges, device pixels), its
    /// box, and whether it runs past that box; `None` for other text.
    pub(in crate::runtime) fn text_clip(&self, i: usize, (r, r_exact): ([f32; 4], [f32; 4]), sc: f32, clip: [f32; 4]) -> Option<([f32; 4], [f32; 4], bool)> {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(layout)) = (&n.text, n.text_layout.as_ref().and_then(TextLayout::single)) else { return None };
        if !(spec.truncate_fade || spec.cold.live.is_some()) { return None; }
        let ins = n.inset.map(|v| v * sc * s);
        let mut bounds = [r[0] + ins[0], r[1] + ins[1], r[2] - ins[2], r[3] - ins[3]];
        // Layout width already includes display scale `s`; bounds also include the
        // element/ancestor transform `sc`. Compare both after that transform. A text fades
        // only when it runs past its laid-out box and the box drawn now: snapping each edge
        // to a whole pixel can leave the drawn box a sliver short, and a box springing to a
        // new layout (`animate_layout`, a flight) is short until it lands. A text that fits
        // isn't clipped by either.
        let exact = r_exact[2] - r_exact[0] - ins[0] - ins[2];
        let laid_out = (n.local.w - n.inset[0] - n.inset[2]).max(0.0) * s;
        let overflows = (laid_out <= 0.0 && layout.full_width() > 0.0)
            || (layout.full_width() > laid_out + 0.5
                && layout.full_width() * sc > (bounds[2] - bounds[0]).max(exact) + 0.5 * sc);
        // A right-to-left paragraph runs out past its left edge.
        match (overflows, crate::el::Flow::of_layout(layout)) {
            (true, _) => {}
            (false, crate::el::Flow::Ltr) => bounds[2] = bounds[2].max(bounds[0] + exact.max(layout.full_width() * sc)),
            (false, crate::el::Flow::Rtl) => bounds[0] = bounds[0].min(bounds[2] - exact.max(layout.full_width() * sc)),
        }
        Some((intersect(clip, bounds), bounds, overflows))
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
