//! Block and underline caret geometry and underlay painting for [`crate::CaretShape`].

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

/// Returns the UTF-8 byte range of the grapheme cluster immediately after `byte`, or `None` at
/// end-of-text or on a hard line break (`\n` / `\r`).
#[inline]
pub(crate) fn covered_cluster(content: &str, byte: usize) -> Option<(usize, usize)> {
    if byte >= content.len() {
        return None;
    }
    let start = content.floor_char_boundary(byte);
    if start >= content.len() || content[start..].starts_with(['\n', '\r']) {
        return None;
    }
    let end = crate::text::segmenter::next_grapheme_boundary(content, start);
    (end > start).then_some((start, end))
}

/// Computes the painted caret rectangle `[x, y, w, h]` in device pixels, handling
/// [`crate::CaretShape::Bar`], [`crate::CaretShape::Block`], and [`crate::CaretShape::Underline`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn shaped_caret_rect(
    flow: crate::text::TextFlow<'_>,
    content: &str,
    byte: usize,
    font_size: f32,
    origin_x: f32,
    origin_y: f32,
    bb_x0: f32,
    bb_y0: f32,
    line_h: f32,
    scale: f32,
    s: f32,
    glide_x: Option<f32>,
    style: Option<crate::CaretStyle>,
) -> [f32; 4] {
    let shape = style.map_or(crate::CaretShape::Bar, |st| st.shape);
    if shape == crate::CaretShape::Bar {
        return helpers::caret_pixel_rect(
            origin_x, origin_y, bb_x0, bb_y0, line_h, scale, s, glide_x, style,
        );
    }

    let cluster_box = covered_cluster(content, byte).and_then(|(a, b)| {
        flow.range_boxes(a, b, false)
            .into_iter()
            .map(|(bb, _)| bb)
            .find(|bb| bb.x1 > bb.x0 && bb.x0.is_finite() && bb.x1.is_finite())
    });
    let (cell_x0, cell_w) = match cluster_box {
        Some(bb) => (bb.x0, bb.x1 - bb.x0),
        None => {
            let fallback_w = (font_size * 0.5 * s).max(1.0);
            let x0 = if flow.flow() == crate::el::Flow::Rtl {
                bb_x0 - fallback_w
            } else {
                bb_x0
            };
            (x0, fallback_w)
        }
    };

    let raw_x = origin_x + cell_x0 * scale;
    let raw_w = (cell_w * scale).max(1.0);
    let (caret_x, caret_w) = if (scale - 1.0).abs() <= 1e-5 {
        let gx = glide_x.unwrap_or(0.0);
        ((raw_x - gx).round() + gx, raw_w.round().max(1.0))
    } else {
        (raw_x, raw_w)
    };
    let (caret_y, caret_h) =
        helpers::caret_vertical_span(origin_y + bb_y0 * scale, line_h * scale, scale, s, style);
    match shape {
        crate::CaretShape::Bar | crate::CaretShape::Block => [caret_x, caret_y, caret_w, caret_h],
        crate::CaretShape::Underline => {
            let thick = helpers::caret_width_px(style, scale, s).min(caret_h).max(1.0);
            [caret_x, caret_y + caret_h - thick, caret_w, thick]
        }
    }
}

/// Like `RuntimeCore::caret_rect_for_flow`, taking the explicit display text slice so plain
/// `text_input` fields (`INPUT_PLAIN_CONTENT`) resolve the covered grapheme cluster.
#[allow(clippy::too_many_arguments)]
pub(crate) fn caret_rect_for_content(
    flow: crate::text::TextFlow<'_>,
    spec: &crate::el::TextSpec,
    content: &str,
    byte: usize,
    affinity: crate::text::Affinity,
    style: Option<crate::CaretStyle>,
    origin: [f32; 2],
    r0: f32,
    tk: f32,
    s: f32,
    gliding: bool,
) -> [f32; 4] {
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let bb = flow.caret(byte, affinity, width_pt * s);
    let line_h = if bb.y1 > bb.y0 {
        bb.y1 - bb.y0
    } else {
        spec.style.line_px() * s
    };
    let glide_x = gliding.then(|| pixel_snap::text_glide(r0));
    shaped_caret_rect(
        flow,
        content,
        byte,
        spec.style.size,
        origin[0],
        origin[1],
        bb.x0,
        bb.y0,
        line_h,
        tk,
        s,
        glide_x,
        style,
    )
}

/// Paints [`crate::CaretShape::Block`] carets behind the text leaf's glyphs and applies
/// contrasting ink to the covered primary grapheme cluster while visible.
///
/// Consumes `leaf.caret` and `extra_carets_scratch` so the post-glyph `paint_text_carets` pass
/// does not draw over the glyphs or emit a macOS `CaCaretCandidate` overlay, and skips the
/// in-place caret-pulse slot so blinking off repaints the covered glyph back to its normal ink.
pub(crate) fn paint_block_caret_underlay(core: &mut RuntimeCore, leaf: &mut TextLeaf) {
    if leaf.caret.is_none() && core.paint.extra_carets_scratch.is_empty() {
        return;
    }
    let is_block = {
        let n = core.tree.node(leaf.i);
        let style = match &n.input {
            Some(inp) => inp.caret_style,
            None => n.text().and_then(|t| t.cold.caret_style),
        };
        style.is_some_and(|st| st.shape == crate::CaretShape::Block)
    };
    if !is_block {
        return;
    }

    let primary = leaf.caret.take();
    let Some((c, blink_alpha, style)) =
        core.resolve_caret_paint(leaf.i, leaf.color, leaf.clip, primary)
    else {
        core.paint.extra_carets_scratch.clear();
        return;
    };

    let emitted_start = core.instances.len();
    if blink_alpha > 0.0 {
        let cc = premul(c, leaf.o * blink_alpha, leaf.srgb);
        let push = |instances: &mut Vec<Instance>, rect: [f32; 4]| {
            if RuntimeCore::caret_rect_in_clip(rect, leaf.clip) {
                let radius = helpers::caret_radius_px(rect, leaf.tk, leaf.s, style);
                instances.push(rect_inst(rect, cc, radius, leaf.clip, leaf.fade));
            }
        };
        if let Some(rect) = primary {
            push(&mut core.instances, rect);
        }
        for idx in 0..core.paint.extra_carets_scratch.len() {
            let rect = core.paint.extra_carets_scratch[idx];
            push(&mut core.instances, rect);
        }
        if leaf.selected_ink.is_none()
            && primary.is_some()
            && blink_alpha >= 0.5
            && !core.tree.node_is_secure(leaf.i)
        {
            let range = {
                let n = core.tree.node(leaf.i);
                n.text().filter(|spec| !spec.redacted).and_then(|spec| {
                    match &n.input {
                        Some(inp) => {
                            let content = spec.display_str(Some(inp));
                            covered_cluster(content, caret_index(&inp.edit, content))
                        }
                        None => {
                            let (byte, _) = core.caret_browse_collapsed_on(leaf.i)?;
                            covered_cluster(spec.content_str(), byte)
                        }
                    }
                })
            };
            if let Some((a, b)) = range {
                let ink = style.unwrap_or(crate::CaretStyle::DEFAULT).block_ink(c);
                leaf.selected_ink = Some((a, b, premul(ink, leaf.o, leaf.srgb)));
            }
        }
    }
    core.paint.extra_carets_scratch.clear();
    if core.instances.len() > emitted_start
        && (core.edit.caret_blink.hard_state().is_some() || core.edit.caret_blink.is_pulsing())
    {
        core.paint.gpu_caret_blink = true;
    }
}
