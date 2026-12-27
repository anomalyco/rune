//! Painting a terminal's cell grid (`El::grid`): each row as the elements it replaces drew it.
//!
//! A row was a box of the grid's width and one cell tall holding its background boxes, a
//! one-line `rich` text with a zero-width truncate fade, a `text` per pinned cell, and a
//! `canvas` over them, all at the row's top-left. Each part here is placed where layout and the
//! pixel snap put that element (edges rounded to the device grid from their 1/64 px exact
//! positions), and draws through the same calls: the fill's rect instance, the text's
//! decorations and glyph quads from the shared atlas, the shape's instances. So the pixels are
//! the same, from one node instead of a few per row.
//!
//! A row draws only when it changed: its instances are kept with a key of all they depend on
//! (where it sits, the clip, opacity, how glyphs rasterize and the atlas's clock), and a frame
//! where the key holds copies them, keeping the atlas pages they sample resident. A row with a
//! colour glyph or an outline glyph (another atlas, or a record drawn per frame) always draws.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::rc::Rc;

use super::*;
use crate::el::grid::{DrawnRow, ErasedLaidRow, Grid, GridCell, GridCellExtra, GridRow};

impl PaintStateGridExt for state::PaintState {
    /// Paints node `node`'s grid inside its snapped box `r` (exact `r_exact`, device px edges).
    #[allow(clippy::too_many_arguments)]
    fn paint_grid(
        &mut self,
        node: NodeId,
        flow: crate::el::Flow,
        s: f32,
        g: &Grid,
        default_color: Color,
        caret_color: Option<Color>,
        r: [f32; 4],
        r_exact: [f32; 4],
        clip: [f32; 4],
        fade: [f32; 4],
        o: f32,
        glyph_count: &mut usize,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
    ) {
        if g.cols == 0 {
            return;
        }
        let srgb = self.srgb_blend;
        // The device grid an element's edges land on, and how far the box's own snap moved it
        // past plain rounding (a translation that snaps as a whole).
        let round = |v: f32| (v + 0.5).floor();
        let shift = [r[0] - round(r_exact[0]), r[1] - round(r_exact[1])];
        let origin_pt = [r_exact[0] / s, r_exact[1] / s];
        let px = |pt: f32| rune_motion::snap::grid(pt, s) * s;
        let [cw, ch] = g.cell;
        let _ = text.begin_text(node.0, false);
        text.set_glide([0.0; 2]);
        let cols = f32::from(g.cols);
        let x0 = px(origin_pt[0]);
        let x1 = px(origin_pt[0] + cols * cw);
        let exact_w = x1 - x0;
        let rx0 = round(x0) + shift[0];
        let rx1 = round(x1).max(round(x0) + 1.0) + shift[0];
        for (k, row) in g.rows.iter().enumerate() {
            let y0 = px(origin_pt[1] + k as f32 * ch);
            let y1 = px(origin_pt[1] + (k + 1) as f32 * ch);
            let ry0 = round(y0) + shift[1];
            let ry1 = round(y1).max(round(y0) + 1.0) + shift[1];
            // Rows wholly outside the clip draw nothing.
            if ry0 > clip[3] || round(y1) + shift[1] < clip[1] {
                continue;
            }
            let row_r = [rx0, ry0, rx1, ry1];
            let row_h = ry1 - ry0;
            let y_has_span = y1 > y0;
            let row_color = if row.line.inked() { row.line.color } else { default_color };
            let key = |emit: u64, outlines_gen: u64| {
                use std::hash::{Hash, Hasher};
                let mut h = rune_motion::Fx::default();
                (
                    rx0.to_bits(),
                    rx1.to_bits(),
                    row_h.to_bits(),
                    y_has_span,
                    exact_w.to_bits(),
                    origin_pt[0].to_bits(),
                    shift[0].to_bits(),
                    cw.to_bits(),
                    g.cols,
                )
                    .hash(&mut h);
                (
                    clip[0].to_bits(),
                    clip[2].to_bits(),
                    fade.map(f32::to_bits),
                    o.to_bits(),
                    s.to_bits(),
                    srgb,
                    flow,
                    [row_color.r, row_color.g, row_color.b, row_color.a].map(f32::to_bits),
                    emit,
                    outlines_gen,
                )
                    .hash(&mut h);
                h.finish()
            };
            let emit_before = text.emit_key();
            let outlines_before = text.atlas.outlines.generation();
            let missed_before = text.atlas.missed();
            if let Some(d) = row.drawn.borrow().as_ref()
                && d.key == key(emit_before, outlines_before)
                && let Some(dy) = drawn_dy(d, ry0)
            {
                replay_drawn_row(d, dy, clip, glyph_count, text, instances);
                continue;
            }
            let (prev_instances, prev_pages) = row
                .drawn
                .borrow_mut()
                .take()
                .map_or_else(|| (Vec::new(), Vec::new()), DrawnRow::into_buffers);
            let (start, glyphs) = (instances.len(), *glyph_count);
            let mut pages = Some(prev_pages);
            let laid = laid_row(text, s, row, cols * cw, flow);
            let laid_epoch = text.text_epoch();
            if !laid.cached {
                pages = None;
            }
            let edge = |e: [f32; 4]| [round(e[0]) + shift[0], round(e[1]) + shift[1], round(e[2]).max(round(e[0]) + 1.0) + shift[0], round(e[3]).max(round(e[1]) + 1.0) + shift[1]];

            // Background and selection runs: a filled box each, under the text.
            for f in &row.fills {
                let f_start = f.start.min(g.cols);
                let f_end = f.end.min(g.cols);
                if f_end <= f_start {
                    continue;
                }
                let fx0 = px(origin_pt[0] + f32::from(f_start) * cw);
                let fx1 = px(origin_pt[0] + f32::from(f_end) * cw);
                if !(fx1 > fx0 && y_has_span) {
                    continue;
                }
                let b = edge([fx0, y0, fx1, y1]);
                let (bw, bh) = (b[2] - b[0], b[3] - b[1]);
                let fill = premul(f.color, o, srgb);
                if bw > 0.0 && bh > 0.0 && fill[3] > 0.0005 {
                    instances.push(Instance {
                        rect: [b[0], b[1], bw, bh],
                        radii: [0.0; 4],
                        fill,
                        border: [0.0; 4],
                        params: [0.0, KIND_RECT, 0.0, 1.0],
                        uv: [0.0; 4],
                        clip,
                        fade: crate::render::pack_fade(fade, clip, clip),
                    });
                }
            }

            let mut bounds = RowYBounds::empty();

            // The line: a `rich` text clipped horizontally when it overflows its row, matching
            // `truncate_fade_width(0.0)` and leaving vertical bounds to the outer clip so tight
            // cell heights at fractional DPI never shave ascenders or descenders.
            let line = &laid.line;
            let line_flow = crate::el::Flow::of_layout(line);
            let origin = [text_x(&row.line, row_r[0], row_r[2], text_width(line.full_width()), line_flow), row_r[1]];
            let overflows = line.full_width() > cols * cw * s + 0.5 && line.full_width() > (row_r[2] - row_r[0]).max(exact_w) + 0.5;
            let text_clip = overflows.then(|| [clip[0].max(row_r[0]), clip[1], clip[2].min(row_r[2]), clip[3]]);
            self.paint_grid_text(s, text, images, instances, &row.line, row_color, line, origin, clip, text_clip, fade, o, glyph_count, &mut pages, &mut bounds);

            // Pinned cells: a `text` each, at its column's left edge and the row's top.
            let span_radius = row.line.cold.span_radius;
            for (cell_idx, (cell, layout)) in row.cells.iter().zip(laid.cells.iter()).enumerate() {
                if cell.col >= g.cols {
                    continue;
                }
                let cx = round(px(origin_pt[0] + f32::from(cell.col) * cw)) + shift[0];
                let cell_flow = crate::el::Flow::of_layout(layout);
                let w = layout.full_width().ceil();
                let x = if cell_flow == crate::el::Flow::Rtl { (cx + w) - w } else { cx };
                let cell_overflows = usize::from(cell.col).saturating_add(usize::from(cell.width.max(1))) > usize::from(g.cols)
                    || x + w > row_r[2] + 0.5;
                let cell_clip = if cell_overflows {
                    let c = [clip[0].max(row_r[0]), clip[1], clip[2].min(row_r[2]), clip[3]];
                    if c[2] <= c[0] {
                        continue;
                    }
                    c
                } else {
                    clip
                };
                self.paint_grid_cell(s, text, images, instances, cell, row.cell_extra(cell_idx), span_radius, layout, [x, row_r[1]], cell_clip, fade, o, glyph_count, &mut pages, &mut bounds);
            }

            // The vector layer over the text, from its box's origin rounded to the device grid.
            let shape_start = instances.len();
            let mut has_unquantized = false;
            if let Some(shape) = &row.over {
                let at = [rx0, ry0];
                let rect_snap = paint::shape::RectSnap::Window { origin_pt: None, s, rigid: [0.0; 2], shift: [0.0; 2] };
                has_unquantized = crate::runtime::paint::hooks::push_shape(instances, shape, at, [s, s], s, s, rect_snap, None, o, srgb, clip, fade, None).unquantized_tri;
                for op in &shape.ops {
                    let rect = match op {
                        Op::Rect { rect, .. } | Op::RectGradient { rect, .. } => Some(*rect),
                        Op::RectCorners(rc) => Some(rc.rect),
                        _ => None,
                    };
                    if let Some([_, ry, _, rh]) = rect {
                        bounds.include_rel(ry * s);
                        bounds.include_rel((ry + rh) * s);
                    }
                }
            }
            let has_over = instances.len() > shape_start;
            let has_radial = has_over && (has_unquantized || instances[shape_start..].iter().any(|i| i.kind() == Some(crate::render::Kind::Radial)));
            // Windfoil outline glyphs store a screen-space origin in `radii.xy` (`radii[3] > 0.0`),
            // so route them through `Instance::translate_geometry` on vertical replay.
            let has_outline = instances[start..shape_start]
                .iter()
                .any(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.radii[3] > 0.0);
            let has_shape = has_over || has_outline;
            if text.text_epoch() != laid_epoch
                || text.emit_key() != emit_before
                || text.atlas.outlines.generation() != outlines_before
                || text.atlas.missed() != missed_before
                || text.atlas.page_count() >= 8
            {
                pages = None;
            }
            if let Some(pages) = pages {
                let (cached_instances, cached_pages) =
                    refill_drawn_buffers(prev_instances, &instances[start..], pages);
                *row.drawn.borrow_mut() = Some(DrawnRow::new(
                    key(text.emit_key(), text.atlas.outlines.generation()),
                    ry0,
                    [clip[1], clip[3]],
                    bounds.min_glyph_y1,
                    bounds.max_glyph_y0,
                    bounds.min_rel_y,
                    bounds.max_rel_y,
                    has_shape,
                    has_radial,
                    cached_instances,
                    cached_pages,
                    *glyph_count - glyphs,
                ));
            }
        }
        if let (Some((col, row)), Some(caret_color)) = (g.caret, caret_color)
            && col < g.cols
            && usize::from(row) < g.rows.len()
        {
            let cx0 = px(origin_pt[0] + f32::from(col) * cw);
            let cx1 = px(origin_pt[0] + f32::from(col.saturating_add(1)) * cw);
            let cy0 = px(origin_pt[1] + f32::from(row) * ch);
            let cy1 = px(origin_pt[1] + f32::from(row.saturating_add(1)) * ch);
            if cx1 > cx0 && cy1 > cy0 {
                let bx0 = round(cx0) + shift[0];
                let by0 = round(cy0) + shift[1];
                let bx1 = round(cx1).max(round(cx0) + 1.0) + shift[0];
                let by1 = round(cy1).max(round(cy0) + 1.0) + shift[1];
                if !(bx0 > clip[2] || bx1 < clip[0] || by0 > clip[3] || by1 < clip[1]) {
                    let fill = premul(caret_color, o, srgb);
                    if fill[3] > 0.0005 {
                        instances.push(rect_inst([bx0, by0, bx1 - bx0, by1 - by0], fill, 0.0, clip, fade));
                    }
                }
            }
        }
        text.set_emit(crate::text::outline::Emit::Atlas);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateGridExt {
    fn paint_grid(&mut self, node: NodeId, flow: crate::el::Flow, s: f32, g: &Grid, default_color: Color, caret_color: Option<Color>, r: [f32; 4], r_exact: [f32; 4], clip: [f32; 4], fade: [f32; 4], o: f32, glyph_count: &mut usize, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>);
}

/// Row `row`'s shaped line and cells at this scale, width, flow, and text epoch, shaped on
/// its first paint or after [`TextSystem::text_epoch`] advances.
pub(crate) fn laid_row(text: &mut TextSystem, s: f32, row: &GridRow, width_pt: f32, flow: crate::el::Flow) -> LaidRowRef {
        let epoch = text.text_epoch();
        let fits = |l: &LaidRow| l.scale == s.to_bits() && l.width == width_pt.to_bits() && l.epoch == epoch && l.flow == flow;
        if let Some(l) = row
            .laid
            .borrow()
            .as_deref()
            .and_then(|l| l.as_any().downcast_ref::<LaidRow>())
            .filter(|l| fits(l))
        {
            return LaidRowRef { line: l.line.clone(), cells: Rc::clone(&l.cells), cached: true };
        }
        *row.laid.borrow_mut() = None;
        // As commit lays a text node out: its direction from the element's flow (unless
        // byte-order), and its layout at its box's width when it wraps. Kept owned on `LaidRow`
        // so ephemeral terminal rows never churn `TextSystem`'s shared layout caches.
        let dir = crate::el::step_text_dir(row.line.dir(), crate::el::TextDirEvent::Flatten(Some(flow)));
        let mut line_in = row.line.as_text_input(s, false);
        line_in.dir = dir;
        let line = text.layout_grid_spec(&line_in, s, row.line.wrap.then_some(width_pt * s), line_alignment(&row.line));
        let line_epoch = text.text_epoch();
        let cells: Rc<[Rc<crate::text::BrokenParagraph>]> = if row.cells.is_empty() {
            empty_laid_cells()
        } else {
            let cell_dir = if row.byte_order { crate::el::TextDir::ByteOrder } else { crate::el::TextDir::Fixed(flow) };
            let pretty = crate::text::pretty_wrap();
            row.cells
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let spans = row.cell_extra(idx).map_or(&[][..], |ex| ex.spans.as_slice());
                    let mut input = crate::text::TextInput::plain(c.content.as_str(), spans, c.style());
                    input.dir = cell_dir;
                    input.pretty = pretty;
                    text.layout_grid_spec(&input, s, None, crate::text::Alignment::Start)
                })
                .collect()
        };
        let cached = text.text_epoch() == line_epoch;
        if cached {
            *row.laid.borrow_mut() = Some(Box::new(LaidRow {
                scale: s.to_bits(),
                width: width_pt.to_bits(),
                epoch: line_epoch,
                flow,
                line: line.clone(),
                cells: Rc::clone(&cells),
            }));
        }
        LaidRowRef { line, cells, cached }
}

#[allow(clippy::too_many_arguments)]
fn emit_grid_decorations(
    decos: &[crate::text::PaintedDeco],
    origin: [f32; 2],
    clip: [f32; 4],
    fade: [f32; 4],
    o: f32,
    srgb: bool,
    instances: &mut Vec<Instance>,
    bounds: &mut RowYBounds,
) {
    for d in decos {
        bounds.include_rel(d.rect[1] - origin[1] - 1.0);
        bounds.include_rel(d.rect[1] + d.rect[3] - origin[1] + 1.0);
        let c = premul(d.color, o, srgb);
        if let Some(pat) = d.pattern {
            instances.push(deco_line_inst(d.rect, c, pat, clip, fade));
            continue;
        }
        let mut inst = rect_inst(d.rect, c, d.radius, clip, fade);
        if let Some(corners) = d.corners {
            let half = d.rect[2].min(d.rect[3]) * 0.5;
            inst.radii = corners.map(|r| r.min(half));
        }
        if let Some((rc, rw)) = d.ring {
            inst.border = premul(rc, o, srgb);
            inst.params[0] = rw;
            inst.params[3] = o;
            if let Some(sides) = d.ring_sides {
                inst.uv = sides;
            }
        }
        instances.push(inst);
    }
}

impl PaintStateGridPrivExt for state::PaintState {
    /// One text's decorations and glyphs from `origin`, as a still, unscaled text node paints
    /// them; `text_clip` is the clip its glyphs take when it has one of its own. Adds the atlas
    /// pages its glyphs sample to `pages`, or empties it for a glyph a copy can't draw again.
    #[allow(clippy::too_many_arguments)]
    fn paint_grid_text(
        &mut self,
        s: f32,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        spec: &crate::el::TextSpec,
        default_color: Color,
        layout: &Rc<crate::text::BrokenParagraph>,
        origin: [f32; 2],
        clip: [f32; 4],
        text_clip: Option<[f32; 4]>,
        fade: [f32; 4],
        o: f32,
        glyph_count: &mut usize,
        pages: &mut Option<Vec<(u16, u32)>>,
        bounds: &mut RowYBounds,
    ) {
        let srgb = self.srgb_blend;
        self.deco_scratch.clear();
        text.decorations_with_rings(layout, &spec.spans, &spec.cold.rings, spec.cold.span_radius, s, origin, &mut self.deco_scratch);
        if !spec.cold.text_decorations.is_empty() {
            text.styled_decorations(layout, &spec.spans, &spec.cold.text_decorations, default_color, s, origin, &mut self.deco_scratch);
        }
        emit_grid_decorations(&self.deco_scratch, origin, clip, fade, o, srgb, instances, bounds);
        self.glyph_scratch.clear();
        let color_spans = spec.spans.as_color_spans();
        if let Some(cspans) = color_spans {
            text.set_glyph_color_inks(default_color, cspans);
        } else {
            text.set_glyph_inks(default_color, &spec.spans);
        }
        text.set_glide([0.0; 2]);
        let em = if spec.spans.proof().is_paint_only() {
            spec.style.size.max(spec.style.line_px())
        } else {
            spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size.max(spec.style.line_px()), f32::max)
        };
        let pad = 2.0 * em * s + 2.0;
        let band = (clip[1] - origin[1]) - pad..(clip[3] - origin[1]) + pad;
        text.glyphs_in_band_cached(layout, origin, 1.0, false, band, &mut self.glyph_scratch);
        let base = premul(default_color, o, srgb);
        let glyph_clip = text_clip.unwrap_or(clip);
        self.emit_grid_glyphs(text, images, instances, layout, origin, clip, glyph_clip, fade, glyph_count, pages, bounds, |q| {
            let span_color = (q.ink as usize).checked_sub(1).and_then(|idx| {
                if let Some(cspans) = color_spans {
                    cspans.get(idx).map(|sp| sp.color)
                } else {
                    spec.spans.get(idx).and_then(|sp| sp.color)
                }
            });
            span_color.map_or(base, |c| premul(c, o, srgb))
        });
    }

    /// One pinned cell's decorations and glyphs from `origin`, keeping plain cells span-free and
    /// applying optional out-of-line [`GridCellExtra`] spans and styled decorations when present.
    #[allow(clippy::too_many_arguments)]
    fn paint_grid_cell(
        &mut self,
        s: f32,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        cell: &GridCell,
        extra: Option<&GridCellExtra>,
        span_radius: f32,
        layout: &Rc<crate::text::BrokenParagraph>,
        origin: [f32; 2],
        clip: [f32; 4],
        fade: [f32; 4],
        o: f32,
        glyph_count: &mut usize,
        pages: &mut Option<Vec<(u16, u32)>>,
        bounds: &mut RowYBounds,
    ) {
        let srgb = self.srgb_blend;
        let spans = extra.map_or(&[][..], |ex| ex.spans.as_slice());
        if let Some(ex) = extra
            && (!ex.spans.is_empty() || !ex.decorations.is_empty())
        {
            self.deco_scratch.clear();
            if !ex.spans.is_empty() {
                text.decorations_with_rings(layout, &ex.spans, &[], span_radius, s, origin, &mut self.deco_scratch);
            }
            if !ex.decorations.is_empty() {
                text.styled_decorations(layout, &ex.spans, &ex.decorations, cell.color, s, origin, &mut self.deco_scratch);
            }
            emit_grid_decorations(&self.deco_scratch, origin, clip, fade, o, srgb, instances, bounds);
        }
        self.glyph_scratch.clear();
        text.set_glyph_inks(cell.color, spans);
        text.set_glide([0.0; 2]);
        let style = cell.style();
        let em = style.size.max(style.line_px());
        let pad = 2.0 * em * s + 2.0;
        let band = (clip[1] - origin[1]) - pad..(clip[3] - origin[1]) + pad;
        text.glyphs_in_band_cached(layout, origin, 1.0, false, band, &mut self.glyph_scratch);
        let base = premul(cell.color, o, srgb);
        self.emit_grid_glyphs(text, images, instances, layout, origin, clip, clip, fade, glyph_count, pages, bounds, |q| {
            if spans.is_empty() {
                base
            } else {
                (q.ink as usize)
                    .checked_sub(1)
                    .and_then(|idx| spans.get(idx).and_then(|sp| sp.color))
                    .map_or(base, |c| premul(c, o, srgb))
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_grid_glyphs(
        &self,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        layout: &crate::text::BrokenParagraph,
        origin: [f32; 2],
        clip: [f32; 4],
        glyph_clip: [f32; 4],
        fade: [f32; 4],
        glyph_count: &mut usize,
        pages: &mut Option<Vec<(u16, u32)>>,
        bounds: &mut RowYBounds,
        mut fill_for: impl FnMut(&crate::text::GlyphQuad) -> [f32; 4],
    ) {
        if !self.glyph_scratch.is_empty() {
            for l in layout.lines() {
                let base = l.metrics().baseline;
                bounds.include_rel(base - 1.0);
                bounds.include_rel(base + 1.0);
            }
        }
        for q in &self.glyph_scratch {
            let [x0, y0] = [q.rect[0], q.rect[1]];
            let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
            if x0 > clip[2] || x1 < clip[0] {
                continue;
            }
            if y0 > clip[3] || y1 < clip[1] {
                // Skip caching a vertically truncated row so scrolling it fully into view emits
                // every glyph.
                *pages = None;
                continue;
            }
            bounds.include_glyph_y(y0, y1, origin[1]);
            let f = fill_for(q);
            instances.extend(glyph_or_image(q, text, images, f, glyph_clip, fade));
            *glyph_count += 1;
            if q.color != 0 {
                *pages = None;
            } else if q.outline.is_none()
                && let Some(pages) = pages.as_mut()
            {
                let (page, texels) = (q.atlas_page() as u16, (q.rect[2] * if q.lcd { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                match pages.iter_mut().find(|p| p.0 == page) {
                    Some(p) => p.1 += texels,
                    None => pages.push((page, texels)),
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait PaintStateGridPrivExt {
    fn paint_grid_text(&mut self, s: f32, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, spec: &crate::el::TextSpec, default_color: Color, layout: &Rc<crate::text::BrokenParagraph>, origin: [f32; 2], clip: [f32; 4], text_clip: Option<[f32; 4]>, fade: [f32; 4], o: f32, glyph_count: &mut usize, pages: &mut Option<Vec<(u16, u32)>>, bounds: &mut RowYBounds);
    fn paint_grid_cell(&mut self, s: f32, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, cell: &GridCell, extra: Option<&GridCellExtra>, span_radius: f32, layout: &Rc<crate::text::BrokenParagraph>, origin: [f32; 2], clip: [f32; 4], fade: [f32; 4], o: f32, glyph_count: &mut usize, pages: &mut Option<Vec<(u16, u32)>>, bounds: &mut RowYBounds);
    fn emit_grid_glyphs(&self, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, layout: &crate::text::BrokenParagraph, origin: [f32; 2], clip: [f32; 4], glyph_clip: [f32; 4], fade: [f32; 4], glyph_count: &mut usize, pages: &mut Option<Vec<(u16, u32)>>, bounds: &mut RowYBounds, fill_for: impl FnMut(&crate::text::GlyphQuad) -> [f32; 4]);
}

/// Vertical glyph clip and rounded-pen extents collected while painting a cached `DrawnRow`.
struct RowYBounds {
    min_glyph_y1: f32,
    max_glyph_y0: f32,
    min_rel_y: f32,
    max_rel_y: f32,
}

impl RowYBounds {
    fn empty() -> Self {
        Self { min_glyph_y1: f32::INFINITY, max_glyph_y0: f32::NEG_INFINITY, min_rel_y: f32::INFINITY, max_rel_y: f32::NEG_INFINITY }
    }

    #[inline]
    fn include_rel(&mut self, rel: f32) {
        self.min_rel_y = self.min_rel_y.min(rel);
        self.max_rel_y = self.max_rel_y.max(rel);
    }

    #[inline]
    fn include_glyph_y(&mut self, y0: f32, y1: f32, origin_y: f32) {
        self.min_glyph_y1 = self.min_glyph_y1.min(y1);
        self.max_glyph_y0 = self.max_glyph_y0.max(y0);
        if y1 < origin_y {
            self.include_rel(y0 - origin_y - 1.0);
        }
    }
}

/// Returns the vertical translation `dy = new_y - d.y` when replaying `d` at `new_y` produces
/// bit-exact geometry (matching subpixel phase, exact integer `dy`, bounded magnitude, and no
/// zero-crossing for `f32::round()`).
#[inline]
fn drawn_dy(d: &DrawnRow, new_y: f32) -> Option<f32> {
    if new_y.to_bits() == d.y.to_bits() {
        return Some(0.0);
    }
    if d.has_radial {
        return None;
    }
    const MAX_COORD: f32 = 16_384.0;
    let dy = new_y - d.y;
    if !dy.is_finite()
        || dy == 0.0
        || dy != dy.trunc()
        || d.y + dy != new_y
        || (d.y * 256.0).fract() != 0.0
        || (new_y * 256.0).fract() != 0.0
        || d.y.abs() >= MAX_COORD
        || new_y.abs() >= MAX_COORD
    {
        return None;
    }
    if d.min_rel_y <= d.max_rel_y {
        let (old_lo, new_lo) = (d.y + d.min_rel_y, new_y + d.min_rel_y);
        let (old_hi, new_hi) = (d.y + d.max_rel_y, new_y + d.max_rel_y);
        if !((old_lo >= 0.0 && new_lo >= 0.0) || (old_hi < 0.0 && new_hi < 0.0)) {
            return None;
        }
    }
    Some(dy)
}

/// Appends `d`'s cached instances shifted by `dy` under vertical clip `clip[1]..clip[3]`,
/// preserving horizontal clip (including overflowing-line `text_clip`) and culling vertically
/// clipped glyph quads to match fresh `paint_grid`.
fn replay_drawn_row(
    d: &DrawnRow,
    dy: f32,
    clip: [f32; 4],
    glyph_count: &mut usize,
    text: &mut TextSystem,
    instances: &mut Vec<Instance>,
) {
    #[cfg(any(test, feature = "test-helpers"))]
    d.hits.set(d.hits.get().saturating_add(1));
    for &(page, texels) in &d.pages {
        text.touch_quad(page, texels);
    }
    let same_clip_y = d.clip_y[0].to_bits() == clip[1].to_bits() && d.clip_y[1].to_bits() == clip[3].to_bits();
    let all_in_y = d.glyphs == 0 || (d.min_glyph_y1 + dy >= clip[1] && d.max_glyph_y0 + dy <= clip[3]);
    if all_in_y {
        let at = instances.len();
        instances.extend_from_slice(&d.instances);
        if dy != 0.0 || !same_clip_y {
            if d.has_shape {
                for inst in &mut instances[at..] {
                    if dy != 0.0 {
                        inst.translate_geometry(0.0, dy);
                    }
                    if !same_clip_y {
                        inst.clip[1] = clip[1];
                        inst.clip[3] = clip[3];
                    }
                }
            } else {
                for inst in &mut instances[at..] {
                    if dy != 0.0 {
                        inst.rect[1] += dy;
                    }
                    if !same_clip_y {
                        inst.clip[1] = clip[1];
                        inst.clip[3] = clip[3];
                    }
                }
            }
        }
        *glyph_count += d.glyphs;
        return;
    }
    for &(mut inst) in &d.instances {
        if dy != 0.0 {
            if d.has_shape {
                inst.translate_geometry(0.0, dy);
            } else {
                inst.rect[1] += dy;
            }
        }
        if inst.kind() == Some(crate::render::Kind::Glyph) {
            let y0 = inst.rect[1];
            if y0 > clip[3] || y0 + inst.rect[3] < clip[1] {
                continue;
            }
            *glyph_count += 1;
        }
        if !same_clip_y {
            inst.clip[1] = clip[1];
            inst.clip[3] = clip[3];
        }
        instances.push(inst);
    }
}

/// Minimum retained non-empty capacity for reused `DrawnRow` buffers (matching `Vec`'s
/// `MIN_NON_ZERO_CAP` for 8 B `(u16, u32)` and 128 B `Instance` so steady 1–4 item rows avoid
/// `shrink_to` / grow churn).
const DRAWN_MIN_RETAINED_CAP: usize = 4;

#[inline]
fn trim_drawn_vec<T>(v: &mut Vec<T>, len: usize) {
    debug_assert!(v.len() <= len);
    if len == 0 {
        if v.capacity() > 0 {
            *v = Vec::new();
        }
    } else if v.capacity() > len.saturating_mul(2).max(DRAWN_MIN_RETAINED_CAP) {
        v.shrink_to(len.max(DRAWN_MIN_RETAINED_CAP));
    }
}

#[inline]
fn refill_drawn_buffers(
    mut instances: Vec<Instance>,
    src: &[Instance],
    mut pages: Vec<(u16, u32)>,
) -> (Vec<Instance>, Vec<(u16, u32)>) {
    instances.clear();
    trim_drawn_vec(&mut instances, src.len());
    instances.extend_from_slice(src);
    let pages_len = pages.len();
    trim_drawn_vec(&mut pages, pages_len);
    (instances, pages)
}

#[inline]
fn empty_laid_cells() -> Rc<[Rc<crate::text::BrokenParagraph>]> {
    rune_core::tls::thread_local! {
        static EMPTY: Rc<[Rc<crate::text::BrokenParagraph>]> = Rc::from([]);
    }
    EMPTY.try_with(Rc::clone).unwrap_or_else(|_| Rc::from([]))
}

/// Cached shaped line and cells stored type-erased inside [`GridRow::laid`].
#[doc(hidden)] pub struct LaidRow {
    #[doc(hidden)] pub scale: u32,
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub epoch: u64,
    #[doc(hidden)] pub flow: crate::el::Flow,
    #[doc(hidden)] pub line: Rc<crate::text::BrokenParagraph>,
    #[doc(hidden)] pub cells: Rc<[Rc<crate::text::BrokenParagraph>]>,
}

impl ErasedLaidRow for LaidRow {
    fn retained_vec_bytes(&self) -> usize {
        // Empty rows share one thread-local `Rc<[_]>`, so only non-empty slices charge storage.
        let cells_bytes = if self.cells.is_empty() {
            0
        } else {
            self.cells
                .len()
                .saturating_mul(std::mem::size_of::<Rc<crate::text::BrokenParagraph>>())
        };
        std::mem::size_of::<Self>().saturating_add(cells_bytes)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A row's laid-out line and cells, for one paint.
pub(crate) struct LaidRowRef {
    pub(crate) line: Rc<crate::text::BrokenParagraph>,
    pub(crate) cells: Rc<[Rc<crate::text::BrokenParagraph>]>,
    pub(crate) cached: bool,
}

#[cfg(test)]
#[path = "grid_tests.rs"]
mod tests;
