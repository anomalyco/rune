//! Coverage of glyph lines and paragraphs omitted from a retained scroll capture.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::ops::Range;

use crate::runtime::RuntimeCore;
use crate::runtime::paint::content::{TextLeaf, clip::band_line_range};
use crate::runtime::rect::intersect;

impl PaintRetainedCoverageTextCoreExt for RuntimeCore {
    /// Verifies exact glyph-line and paragraph emission coverage for text node `leaf.i` inside an
    /// active scrollable retained capture, shrinking `proven_interval` strictly away from any
    /// omitted line bands, skipped off-window paragraphs, or unshaped waiting `Lazy` paragraphs.
    #[cold]
    #[inline(never)]
    fn record_captured_text_coverage_impl(&mut self, leaf: &TextLeaf) {
        let (present, keep) = (&mut self.paint.present, self.paint.keep.or_insert());
        let Some(cap) = present.as_deref_mut().and_then(|p| p.open_capture.as_mut()) else {
            return;
        };
        if !cap.children_active || cap.spec.scroll.is_none() || cap.early_fallback.is_some() {
            return;
        }
        let clip = leaf.clip;
        if clip[2] <= clip[0] || clip[3] <= clip[1] {
            return;
        }
        let n = &self.tree.nodes[leaf.i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        let tk = leaf.tk;
        let s = leaf.s;
        let raster = leaf.raster;
        let flow = laid.view();
        let box_x0 = leaf.r[0].min(leaf.x0).min(leaf.rest_origin[0]);
        let box_x1 = leaf.r[2]
            .max(leaf.x1)
            .max(leaf.rest_origin[0] + flow.full_width().max(1.0) * tk);

        // Clipped lines/paragraphs outside `cull_rect_px` (`clear_keep == false`) are tracked in
        // `RetainedKeepState` so in-view sibling/parent nodes remain shift-reusable while the
        // straddling text leaf repaints whenever `cull_rect_px` or scroll pose moves. Non-clip
        // omissions (landing flights, unshaped waiting paragraphs) still clear `PaintRec::keep`.
        let mut note = |rect_px: [f32; 4], clear_keep: bool| {
            let c = intersect(rect_px, clip);
            if c[2] > c[0] && c[3] > c[1] {
                cap.note_unpainted_px(c);
                if clear_keep {
                    keep.retained.mark_node_unpainted();
                } else {
                    keep.retained.record_partial_text(leaf.i, c);
                }
            }
        };

        let lands = self
            .motion
            .flights()
            .iter()
            .any(|f| f.lands(&n.path, n.key.as_deref()));
        if lands && !spec.display_str(n.input.as_deref()).is_empty() {
            let y0 = leaf.r[1].min(leaf.y0);
            let y1 = leaf.r[3].max(leaf.y1).max(y0 + 1.0);
            note([box_x0, y0, box_x1, y1], true);
            return;
        }
        if (n.run_layout.is_some() && spec.cold.advance_in.is_some()) || spec.has_text_path() {
            return;
        }

        let fx_bleed_px = if spec.has_glyph_effects() {
            spec.effect_bleed_pt() * s
        } else {
            0.0
        };
        let em = spec
            .spans
            .iter()
            .filter_map(|sp| sp.size)
            .fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let band_pad = 2.0 * em * s + fx_bleed_px + 2.0 / raster.max(1e-4);
        let ink_pad_px = 2.0_f32.max(0.25 * em * s * tk) + fx_bleed_px;

        match laid {
            crate::text::TextLayout::Single(layout) => {
                note_omitted_layout_lines(
                    layout,
                    0..layout.len(),
                    leaf.rest_origin[1],
                    leaf.shown,
                    tk,
                    band_pad,
                    ink_pad_px,
                    [box_x0, box_x1],
                    &mut |r| note(r, false),
                );
            }
            crate::text::TextLayout::Columns(cl) => {
                for col in &cl.columns {
                    let cx0 = leaf.rest_origin[0] + col.x * tk - ink_pad_px;
                    let cx1 = leaf.rest_origin[0]
                        + (col.x + cl.col_width.max(col.col_width)) * tk
                        + ink_pad_px;
                    if col.height >= leaf.rows.start && 0.0 <= leaf.rows.end {
                        note_omitted_layout_lines(
                            &cl.layout,
                            col.lines.clone(),
                            leaf.rest_origin[1] + col.y_offset * tk,
                            leaf.shown,
                            tk,
                            band_pad,
                            ink_pad_px,
                            [cx0, cx1],
                            &mut |r| note(r, false),
                        );
                    } else if (col.lines.start..col.lines.end)
                        .any(|li| line_has_ink(&cl.layout, li))
                    {
                        let cy0 = leaf.rest_origin[1] - ink_pad_px;
                        let cy1 =
                            (leaf.rest_origin[1] + col.height * tk + ink_pad_px).max(cy0 + 1.0);
                        note([cx0, cy0, cx1, cy1], false);
                    }
                }
            }
            crate::text::TextLayout::Paragraphs(p) => {
                let from = p.partition_point_bottom_lt(leaf.rows.start);
                let to = p.partition_point_y_le(leaf.rows.end);
                if let Some(last_idx) = p.paragraphs[..from]
                    .iter()
                    .rposition(|q| !q.is_shaped() || !q.is_blank())
                {
                    let last_q = p.paragraph(last_idx).expect("last_idx < len");
                    let first_y = p.paragraph(0).map_or(last_q.y, |q| q.y);
                    let y0 = leaf.rest_origin[1] + first_y * tk - ink_pad_px;
                    let y1 = (leaf.rest_origin[1] + (last_q.y + last_q.height) * tk + ink_pad_px)
                        .max(y0 + 1.0);
                    note([box_x0, y0, box_x1, y1], !last_q.is_shaped());
                }
                if let Some(rel) = p.paragraphs[to..]
                    .iter()
                    .position(|q| !q.is_shaped() || !q.is_blank())
                {
                    let first_q = p.paragraph(to + rel).expect("to + rel < len");
                    let last_q = p
                        .paragraphs
                        .len()
                        .checked_sub(1)
                        .and_then(|i| p.paragraph(i))
                        .unwrap_or(first_q);
                    let y0 = leaf.rest_origin[1] + first_q.y * tk - ink_pad_px;
                    let y1 = (leaf.rest_origin[1] + (last_q.y + last_q.height) * tk + ink_pad_px)
                        .max(y0 + 1.0);
                    note([box_x0, y0, box_x1, y1], !first_q.is_shaped());
                }
                for q in p.resolved_paragraphs_range(from..to.max(from)) {
                    if !q.is_shaped() {
                        let y0 = leaf.rest_origin[1] + q.y * tk - ink_pad_px;
                        let y1 =
                            (leaf.rest_origin[1] + (q.y + q.height.max(1.0)) * tk + ink_pad_px)
                                .max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1], true);
                    } else {
                        note_omitted_layout_lines(
                            &q.layout,
                            0..q.layout.len(),
                            leaf.rest_origin[1] + q.y * tk,
                            leaf.shown,
                            tk,
                            band_pad,
                            ink_pad_px,
                            [box_x0, box_x1],
                            &mut |r| note(r, false),
                        );
                    }
                }
            }
            crate::text::TextLayout::Custom(c) => {
                if n.input.is_some() && !c.measured.is_empty() && tk > 1e-4 {
                    let top = (leaf.shown[0] - leaf.origin[1]) / tk;
                    let bottom = (leaf.shown[1] - leaf.origin[1]) / tk;
                    if top > 0.0 {
                        let y0 = leaf.origin[1] - ink_pad_px;
                        let y1 = (leaf.origin[1] + top * tk + ink_pad_px).max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1], false);
                    }
                    if bottom < c.height {
                        let y0 = leaf.origin[1] + bottom * tk - ink_pad_px;
                        let y1 = (leaf.origin[1] + c.height * tk + ink_pad_px).max(y0 + 1.0);
                        note([box_x0, y0, box_x1, y1], false);
                    }
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedCoverageTextCoreExt {
    fn record_captured_text_coverage_impl(&mut self, leaf: &TextLeaf);
}

#[inline]
fn line_has_ink(layout: &crate::text::BrokenParagraph, li: usize) -> bool {
    let Some(line) = layout.get(li) else {
        return false;
    };
    line.items().any(|item| match item {
        crate::text::PositionedItem::GlyphRun(gr) => {
            !crate::text::is_hidden_size(gr.run().font_size()) && gr.glyphs().next().is_some()
        }
        crate::text::PositionedItem::InlineBox(_) => true,
    })
}

#[allow(clippy::too_many_arguments)]
fn note_omitted_layout_lines(
    layout: &crate::text::BrokenParagraph,
    line_range: Range<usize>,
    piece_origin_y: f32,
    shown: [f32; 2],
    tk: f32,
    band_pad: f32,
    ink_pad_px: f32,
    [x0, x1]: [f32; 2],
    note: &mut impl FnMut([f32; 4]),
) {
    if line_range.is_empty() {
        return;
    }
    let band = if tk > 1e-4 {
        (shown[0] - piece_origin_y) / tk - band_pad..(shown[1] - piece_origin_y) / tk + band_pad
    } else {
        f32::NEG_INFINITY..f32::INFINITY
    };
    let (band_lo, band_hi) = band_line_range(layout, &band);
    let vis_lo = band_lo.max(line_range.start).min(line_range.end);
    let vis_hi = band_hi.min(line_range.end).max(vis_lo);

    if vis_lo > line_range.start
        && let Some(last_li) = (line_range.start..vis_lo)
            .rev()
            .find(|&li| line_has_ink(layout, li))
    {
        let first_li = (line_range.start..=last_li)
            .find(|&li| line_has_ink(layout, li))
            .unwrap_or(last_li);
        if let (Some(l0), Some(l1)) = (layout.get(first_li), layout.get(last_li)) {
            let (m0, m1) = (l0.metrics(), l1.metrics());
            let y0 = piece_origin_y + m0.block_min_coord.min(m0.content_block_min_coord) * tk
                - ink_pad_px;
            let y1 = (piece_origin_y
                + m1.block_max_coord.max(m1.content_block_max_coord) * tk
                + ink_pad_px)
                .max(y0 + 1.0);
            note([x0, y0, x1, y1]);
        }
    }

    if vis_hi < line_range.end
        && let Some(first_li) = (vis_hi..line_range.end).find(|&li| line_has_ink(layout, li))
    {
        let last_li = (first_li..line_range.end)
            .rev()
            .find(|&li| line_has_ink(layout, li))
            .unwrap_or(first_li);
        if let (Some(l0), Some(l1)) = (layout.get(first_li), layout.get(last_li)) {
            let (m0, m1) = (l0.metrics(), l1.metrics());
            let y0 = piece_origin_y + m0.block_min_coord.min(m0.content_block_min_coord) * tk
                - ink_pad_px;
            let y1 = (piece_origin_y
                + m1.block_max_coord.max(m1.content_block_max_coord) * tk
                + ink_pad_px)
                .max(y0 + 1.0);
            note([x0, y0, x1, y1]);
        }
    }
}
