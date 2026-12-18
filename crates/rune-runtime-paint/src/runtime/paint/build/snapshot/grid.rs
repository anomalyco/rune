//! Pre-rasterization semantic command emission for [`crate::el::grid()`] in
//! [`Runtime::frame_snapshot`].
//!
//! Mirrors the geometry, colour resolution, decorations, pinned cells, and opt-in caret of
//! `runtime/paint/grid.rs` without touching `GridRow::drawn` or rasterizing into the glyph atlas.

#![forbid(unsafe_code)]

use crate::runtime::commit::text_layout::text_x;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use rune_runtime::runtime::paint::build::snapshot::types::{PaintCaretFields, PaintFillFields};

use super::super::*;
use super::text::atoms::RunDeco;
use super::text::{clamp_utf8_range, emit_layout_runs};
use super::*;

fn resolve_family(
    text: &TextSystem,
    layout: &std::rc::Rc<crate::text::BrokenParagraph>,
    family: crate::tok::Family,
) -> Arc<str> {
    let fam = crate::text::resolved_family_of(&TextLayout::Single(layout.clone()))
        .or_else(|| text.resolved_family(family));
    Arc::from(fam.as_deref().unwrap_or(text.families().0))
}

fn resolve_grid_byte_deco(
    decorations: &[crate::text::TextDecoration],
    cbyte: usize,
    span_underline: bool,
) -> RunDeco {
    let mut out = RunDeco::default();
    if span_underline {
        out.underline = Some(crate::DecorationStyle::Solid);
    }
    for td in decorations {
        if td.decoration_color().is_none_or(|c| c.a > 0.0)
            && (td.start as usize..td.end as usize).contains(&cbyte)
        {
            match td.decoration_line() {
                crate::text::DecorationLine::Underline => {
                    out.underline = Some(td.decoration_style())
                }
                crate::text::DecorationLine::Strikethrough => {
                    out.strikethrough = Some(td.decoration_style())
                }
                crate::text::DecorationLine::Overline => out.overline = Some(td.decoration_style()),
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_grid_decorations(
    text: &TextSystem,
    layout: &crate::text::BrokenParagraph,
    spans: &[crate::text::Span],
    rings: &[(u32, u32, Color, f32)],
    decorations: &[crate::text::TextDecoration],
    span_radius: f32,
    default_color: Color,
    s: f32,
    origin: [f32; 2],
    decos: &mut Vec<crate::text::PaintedDeco>,
    meta: &mut Vec<(&'static str, Option<crate::DecorationStyle>)>,
) {
    decos.clear();
    meta.clear();
    if !spans.is_empty() || !rings.is_empty() {
        text.decorations_with_rings(layout, spans, rings, span_radius, s, origin, decos);
        for d in decos.iter() {
            meta.push(if d.is_line() {
                ("underline", Some(crate::DecorationStyle::Solid))
            } else {
                ("span_background", None)
            });
        }
    }
    for d in decorations {
        text.styled_decorations(
            layout,
            spans,
            std::slice::from_ref(d),
            default_color,
            s,
            origin,
            decos,
        );
        let role = match d.decoration_line() {
            crate::text::DecorationLine::Underline => "underline",
            crate::text::DecorationLine::Strikethrough => "strikethrough",
            crate::text::DecorationLine::Overline => "overline",
        };
        meta.resize(decos.len(), (role, Some(d.decoration_style())));
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_snapshot_grid_decorations(
    rec: &mut SnapshotRecorder,
    i: usize,
    key: &Option<Arc<str>>,
    row_index: usize,
    content: &str,
    decos: &[crate::text::PaintedDeco],
    meta: &[(&'static str, Option<crate::DecorationStyle>)],
    clip: [f32; 4],
    inv_s: f32,
    o: f32,
) {
    for (idx, d) in decos.iter().enumerate() {
        if d.rect[2] <= 0.0
            || d.rect[3] <= 0.0
            || !selection::visibility::rect_in_clip(d.rect, clip)
        {
            continue;
        }
        let fc = scale_color_alpha(d.color, o);
        if fc.a <= 0.0005 {
            continue;
        }
        let radii_px = d.corners.unwrap_or([d.radius; 4]);
        let shape = rounded_box_pt(d.rect, radii_px, inv_s);
        let (role, decoration_style) = meta.get(idx).copied().unwrap_or(("span_background", None));
        let raw_s = d.start_byte as usize;
        let raw_e = (d.end_byte as usize).max(raw_s);
        rec.push(PaintCommand::fill(PaintFillFields {
            element_index: Some(i),
            key: key.clone(),
            role,
            shape,
            color: fc,
            text_line_index: Some(row_index),
            text_bytes: Some(clamp_utf8_range(content, raw_s, raw_e)),
            decoration_style,
            composition_target: false,
        }));
    }
}

impl PaintBuildSnapshotGridCoreExt for RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    fn snapshot_grid(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        s: f32,
        inv_s: f32,
        r: [f32; 4],
        r_exact: [f32; 4],
        clip: [f32; 4],
        o: f32,
    ) {
        if !(s.is_finite() && s > 0.0) || !self.paint.is_snapshot() {
            return;
        }
        let Some(g) = self.tree.nodes[i].vis.grid.clone() else {
            return;
        };
        if g.cols == 0 {
            return;
        }
        let flow = self.tree.nodes[i].flow();
        let default_color = self.tree.nodes[i]
            .vis
            .grid_color
            .or(self.commit.defaults.foreground)
            .unwrap_or(Color::WHITE);
        let caret_color = self.tree.nodes[i].vis.grid_caret_color;
        let element_href: Option<Arc<str>> =
            std::iter::successors(Some(i), |&idx| self.tree.nodes[idx].parent())
                .find_map(|idx| {
                    self.tree.nodes[idx]
                        .a11y
                        .more
                        .as_deref()
                        .and_then(|m| m.href.as_deref())
                        .and_then(|u| crate::open_url::check_href(u).ok())
                })
                .map(Arc::<str>::from);
        let mono_family: Arc<str> = Arc::from(
            self.text
                .resolved_family(crate::tok::Family::Mono)
                .as_deref()
                .unwrap_or(self.text.families().1),
        );

        let round = |v: f32| (v + 0.5).floor();
        let shift = [r[0] - round(r_exact[0]), r[1] - round(r_exact[1])];
        let origin_pt = [r_exact[0] / s, r_exact[1] / s];
        let px = |pt: f32| rune_motion::snap::grid(pt, s) * s;
        let [cw, ch] = g.cell;
        let cols = f32::from(g.cols);
        let x0 = px(origin_pt[0]);
        let x1 = px(origin_pt[0] + cols * cw);
        let exact_w = x1 - x0;
        let rx0 = round(x0) + shift[0];
        let rx1 = round(x1).max(round(x0) + 1.0) + shift[0];

        let mut decos: Vec<crate::text::PaintedDeco> = Vec::new();
        let mut deco_meta: Vec<(&'static str, Option<crate::DecorationStyle>)> = Vec::new();
        let identity = |_: usize, c: Option<Color>| c;

        for (k, row) in g.rows.iter().enumerate() {
            let y0 = px(origin_pt[1] + k as f32 * ch);
            let y1 = px(origin_pt[1] + (k + 1) as f32 * ch);
            let ry0 = round(y0) + shift[1];
            let ry1 = round(y1).max(round(y0) + 1.0) + shift[1];
            if ry0 > clip[3] || round(y1) + shift[1] < clip[1] {
                continue;
            }
            let row_r = [rx0, ry0, rx1, ry1];
            let y_has_span = y1 > y0;
            let row_color = if row.line.inked() {
                row.line.color
            } else {
                default_color
            };
            let laid =
                crate::runtime::paint::grid::laid_row(&mut self.text, s, row, cols * cw, flow);
            let line = &laid.line;
            let line_flow = crate::el::Flow::of_layout(line);
            let origin = [
                text_x(
                    &row.line,
                    row_r[0],
                    row_r[2],
                    crate::text::text_width(line.full_width()),
                    line_flow,
                ),
                row_r[1],
            ];
            let overflows = line.full_width() > cols * cw * s + 0.5
                && line.full_width() > (row_r[2] - row_r[0]).max(exact_w) + 0.5;
            let line_family = resolve_family(&self.text, line, row.line.style.family);
            collect_grid_decorations(
                &self.text,
                line,
                row.line.spans.as_slice(),
                &row.line.cold.rings,
                &row.line.cold.text_decorations,
                row.line.cold.span_radius,
                row_color,
                s,
                origin,
                &mut decos,
                &mut deco_meta,
            );
            let inline_links: Vec<(usize, usize, Arc<str>)> = if row.line.cold.links.is_empty() {
                Vec::new()
            } else {
                row.line
                    .cold
                    .links
                    .iter()
                    .filter_map(|l| {
                        let url = selection::link_menu::link_url(&row.line, l)?;
                        let (a, b) = (l.start as usize, l.end as usize);
                        (a < b).then(|| (a, b, Arc::<str>::from(url)))
                    })
                    .collect()
            };
            let link_at = |cbyte: usize| -> Option<Arc<str>> {
                inline_links
                    .iter()
                    .find_map(|(a, b, url)| (*a..*b).contains(&cbyte).then(|| url.clone()))
                    .or_else(|| element_href.clone())
            };
            let deco_at = |cbyte: usize, span_underline: bool| {
                resolve_grid_byte_deco(&row.line.cold.text_decorations, cbyte, span_underline)
            };

            if let Some(rec) = self
                .paint
                .fast
                .get_mut()
                .and_then(|fast| fast.snapshot.as_deref_mut())
            {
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
                    let bx0 = round(fx0) + shift[0];
                    let bx1 = round(fx1).max(round(fx0) + 1.0) + shift[0];
                    let rect_px = [bx0, ry0, bx1 - bx0, ry1 - ry0];
                    let fc = scale_color_alpha(f.color, o);
                    if rect_px[2] > 0.0
                        && rect_px[3] > 0.0
                        && fc.a > 0.0005
                        && selection::visibility::rect_in_clip(rect_px, clip)
                    {
                        rec.push(PaintCommand::fill(PaintFillFields {
                            element_index: Some(i),
                            key: key.clone(),
                            role: "grid_fill",
                            shape: rounded_box_pt(rect_px, [0.0; 4], inv_s),
                            color: fc,
                            text_line_index: Some(k),
                            text_bytes: None,
                            decoration_style: None,
                            composition_target: false,
                        }));
                    }
                }
                emit_snapshot_grid_decorations(
                    rec,
                    i,
                    key,
                    k,
                    row.line.content_str(),
                    &decos,
                    &deco_meta,
                    clip,
                    inv_s,
                    o,
                );
                let run_clip = if overflows {
                    [
                        clip[0].max(row_r[0]),
                        clip[1],
                        clip[2].min(row_r[2]),
                        clip[3],
                    ]
                } else {
                    clip
                };
                if run_clip[2] > run_clip[0] && run_clip[3] > run_clip[1] {
                    let pushed_clip = run_clip != clip && is_finite_clip(run_clip);
                    if pushed_clip {
                        rec.push(PaintCommand::PushClip(RoundedBox {
                            rect: clip_edges_to_xywh_pt(run_clip, rec.node_open_bounds_px, inv_s),
                            radii: [0.0; 4],
                        }));
                    }
                    let display: Arc<str> = Arc::from(row.line.content_str());
                    emit_layout_runs(
                        rec,
                        line,
                        0..line.len(),
                        k,
                        origin,
                        1.0,
                        inv_s,
                        run_clip,
                        Some(i),
                        key,
                        &display,
                        None,
                        row.line.style,
                        &line_family,
                        &mono_family,
                        row.line.spans.as_slice(),
                        row_color,
                        o,
                        false,
                        false,
                        false,
                        &identity,
                        &deco_at,
                        &link_at,
                    );
                    if pushed_clip {
                        rec.pop_one();
                    }
                }
            }

            let span_radius = row.line.cold.span_radius;
            for (cell_idx, (cell, cell_layout)) in
                row.cells.iter().zip(laid.cells.iter()).enumerate()
            {
                if cell.col >= g.cols {
                    continue;
                }
                let cx = round(px(origin_pt[0] + f32::from(cell.col) * cw)) + shift[0];
                let cell_w = cell_layout.full_width().ceil();
                let cell_overflows = usize::from(cell.col)
                    .saturating_add(usize::from(cell.width.max(1)))
                    > usize::from(g.cols)
                    || cx + cell_w > row_r[2] + 0.5;
                let cell_clip = if cell_overflows {
                    let c = [
                        clip[0].max(row_r[0]),
                        clip[1],
                        clip[2].min(row_r[2]),
                        clip[3],
                    ];
                    if c[2] <= c[0] || c[3] <= c[1] {
                        continue;
                    }
                    c
                } else {
                    clip
                };
                let cell_origin = [cx, row_r[1]];
                let cell_style = cell.style();
                let cell_family = resolve_family(&self.text, cell_layout, cell_style.family);
                let extra = row.cell_extra(cell_idx);
                let extra_spans = extra.map_or(&[][..], |ex| ex.spans.as_slice());
                let extra_decos = extra.map_or(&[][..], |ex| ex.decorations.as_slice());
                if !extra_spans.is_empty() || !extra_decos.is_empty() {
                    collect_grid_decorations(
                        &self.text,
                        cell_layout,
                        extra_spans,
                        &[],
                        extra_decos,
                        span_radius,
                        cell.color,
                        s,
                        cell_origin,
                        &mut decos,
                        &mut deco_meta,
                    );
                } else {
                    decos.clear();
                    deco_meta.clear();
                }
                let cell_deco_at = |cbyte: usize, span_underline: bool| {
                    resolve_grid_byte_deco(extra_decos, cbyte, span_underline)
                };
                let cell_link_at = |_: usize| element_href.clone();
                if let Some(rec) = self
                    .paint
                    .fast
                    .get_mut()
                    .and_then(|fast| fast.snapshot.as_deref_mut())
                {
                    let pushed_cell_clip = cell_clip != clip && is_finite_clip(cell_clip);
                    if pushed_cell_clip {
                        rec.push(PaintCommand::PushClip(RoundedBox {
                            rect: clip_edges_to_xywh_pt(cell_clip, rec.node_open_bounds_px, inv_s),
                            radii: [0.0; 4],
                        }));
                    }
                    if !decos.is_empty() {
                        emit_snapshot_grid_decorations(
                            rec,
                            i,
                            key,
                            k,
                            cell.content.as_str(),
                            &decos,
                            &deco_meta,
                            cell_clip,
                            inv_s,
                            o,
                        );
                    }
                    let display: Arc<str> = Arc::from(cell.content.as_str());
                    emit_layout_runs(
                        rec,
                        cell_layout,
                        0..cell_layout.len(),
                        k,
                        cell_origin,
                        1.0,
                        inv_s,
                        cell_clip,
                        Some(i),
                        key,
                        &display,
                        None,
                        cell_style,
                        &cell_family,
                        &mono_family,
                        extra_spans,
                        cell.color,
                        o,
                        false,
                        false,
                        false,
                        &identity,
                        &cell_deco_at,
                        &cell_link_at,
                    );
                    if pushed_cell_clip {
                        rec.pop_one();
                    }
                }
            }

            if row.over.is_some()
                && let Some(rec) = self
                    .paint
                    .fast
                    .get_mut()
                    .and_then(|fast| fast.snapshot.as_deref_mut())
            {
                rec.warn("shape", key.as_deref());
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
                let rect_px = [bx0, by0, bx1 - bx0, by1 - by0];
                let cc = scale_color_alpha(caret_color, o);
                if cc.a > 0.0005
                    && selection::visibility::rect_in_clip(rect_px, clip)
                    && let Some(rec) = self
                        .paint
                        .fast
                        .get_mut()
                        .and_then(|fast| fast.snapshot.as_deref_mut())
                {
                    rec.push(PaintCommand::caret(PaintCaretFields {
                        element_index: Some(i),
                        rect: xywh_pt(rect_px, inv_s),
                        color: cc,
                        style: crate::CaretStyle::default(),
                        kind: CaretKind::Primary,
                        line_index: Some(usize::from(row)),
                        byte_offset: None,
                        anchor_x: Some(bx0 * inv_s),
                    }));
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
#[doc(hidden)]
pub trait PaintBuildSnapshotGridCoreExt {
    fn snapshot_grid(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        s: f32,
        inv_s: f32,
        r: [f32; 4],
        r_exact: [f32; 4],
        clip: [f32; 4],
        o: f32,
    );
}
