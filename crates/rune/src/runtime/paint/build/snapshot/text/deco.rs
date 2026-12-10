//! Block backgrounds, line fills, span/link decorations, highlights, and inline pill icons/images
//! for [`Runtime::frame_snapshot`].

use super::super::*;
use super::super::super::*;

fn inline_fit_rect(at: [f32; 2], drawn: [f32; 2], size: [f32; 2]) -> [f32; 4] {
    let [w, h] = size;
    if w <= 0.0 || h <= 0.0 {
        return [at[0], at[1], 0.0, 0.0];
    }
    let k = (drawn[0] / w).min(drawn[1] / h);
    let (dw, dh) = (w * k, h * k);
    [at[0] + (drawn[0] - dw) * 0.5, at[1] + (drawn[1] - dh) * 0.5, dw, dh]
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_block_and_line_fills(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        x0: f32,
        x1: f32,
        origin: [f32; 2],
        glide: [f32; 2],
        s: f32,
        inv_s: f32,
        tk: f32,
        o: f32,
        clip: [f32; 4],
    ) {
        let (Some(spec), Some(laid)) = (&self.tree.nodes[i].text(), &self.tree.nodes[i].text_layout()) else {
            return;
        };
        let flow = laid.view();
        let has_blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph);
        let has_line_fills = !spec.cold.line_fills.is_empty();
        if !has_blocks && !has_line_fills {
            return;
        }
        let elided = self.tree.nodes[i].elided;
        let Some(rec) = self.paint.fast.snapshot.as_deref_mut() else { return };
        if has_blocks {
            use crate::edit::Block;
            let box_w = (x1 - x0).max(flow.full_width() * tk).max(40.0 * s * tk);
            let code_style = spec.cold.code_block_style;
            let mut para_idx = 0usize;
            let mut code_run: Option<(f32, f32)> = None;
            let mut quote_run: Option<(f32, f32)> = None;
            let mut had_markers = false;
            let flush_code = |rec: &mut SnapshotRecorder, run: &mut Option<(f32, f32)>| {
                if let Some((top, bot)) = run.take() {
                    let pad_y = code_style.layout().paint_pad_y_px(s, tk);
                    let r_px = [x0 + glide[0], top - pad_y + glide[1], box_w, (bot - top) + 2.0 * pad_y];
                    let c = scale_color_alpha(spec.rich_style().code_block_bg, o);
                    if c.a > 0.0005 && r_px[2] > 0.0 && r_px[3] > 0.0 {
                        rec.push(PaintCommand::Fill {
                            key: key.clone(),
                            role: "block_background",
                            shape: rounded_box_pt(r_px, [6.0 * s * tk; 4], inv_s),
                            color: c,
                        });
                    }

                }
            };
            let flush_quote = |rec: &mut SnapshotRecorder, run: &mut Option<(f32, f32)>| {
                if let Some((top, bot)) = run.take() {
                    let bar_w = if tk == 1.0 { (3.0 * s).round().max(2.0) } else { (3.0 * s * tk).max(2.0 * tk) };
                    let bar_x = if tk == 1.0 { (origin[0] + 2.0 * s).round() } else { origin[0] + 2.0 * s * tk } + glide[0];
                    let inset_y = if tk == 1.0 { (2.0 * s).round() } else { 2.0 * s * tk };
                    let r_px = [bar_x, top + inset_y + glide[1], bar_w, (bot - top - 2.0 * inset_y).max(4.0 * s * tk)];
                    let c = scale_color_alpha(spec.rich_style().quote_bar, o);
                    if c.a > 0.0005 && r_px[2] > 0.0 && r_px[3] > 0.0 {
                        rec.push(PaintCommand::Fill {
                            key: key.clone(),
                            role: "block_background",
                            shape: rounded_box_pt(r_px, [bar_w * 0.5; 4], inv_s),
                            color: c,
                        });
                    }
                }
            };
            for line in flow.block_lines(spec.style.line_px() * s) {
                let blk = spec.cold.blocks.get(para_idx).copied().unwrap_or(Block::Paragraph);
                let top = origin[1] + line.top * tk;
                let bot = origin[1] + line.bottom * tk;
                if blk == Block::Code {
                    if code_style.has_line_numbers() { had_markers = true; }
                    flush_quote(rec, &mut quote_run);
                    match &mut code_run {
                        Some((_, b)) => *b = bot,
                        None => code_run = Some((top, bot)),
                    }
                } else if blk == Block::Quote {
                    flush_code(rec, &mut code_run);
                    match &mut quote_run {
                        Some((_, b)) => *b = bot,
                        None => quote_run = Some((top, bot)),
                    }
                } else {
                    flush_code(rec, &mut code_run);
                    flush_quote(rec, &mut quote_run);
                    if matches!(blk, Block::Bullet(_) | Block::Numbered(_)) {
                        had_markers = true;
                    }
                }
                if line.last {
                    para_idx += 1;
                }
            }
            flush_code(rec, &mut code_run);
            flush_quote(rec, &mut quote_run);
            if had_markers {
                rec.warn("block_marker", key.as_deref());
            }
        }
        if has_line_fills {
            let drawn = elided.map(|e| e.line_fills(&spec.cold.line_fills));
            let fills = drawn.as_deref().unwrap_or(&spec.cold.line_fills);
            let box_w = (x1 - x0).max(flow.full_width() * tk);
            let line_px = spec.style.line_px() * s;
            for &fill in fills {
                if !fill.is_visible() || box_w <= 0.0 {
                    continue;
                }
                let Some((t0, b0)) = flow.line_span(fill.start as usize, fill.end as usize, line_px) else {
                    continue;
                };
                let (ox, oy) = (fill.outset_x * s * tk, fill.outset_y * s * tk);
                let top = origin[1] + t0 * tk - oy;
                let bot = origin[1] + b0 * tk + oy;
                let height = bot - top;
                if height <= 0.0 || top + glide[1] >= clip[3] || bot + glide[1] <= clip[1] {
                    continue;
                }
                if let Some(bg) = fill.bg {
                    let c = scale_color_alpha(bg, o);
                    if c.a > 0.0005 {
                        let r_px = [x0 - ox + glide[0], top + glide[1], box_w + 2.0 * ox, height];
                        rec.push(PaintCommand::Fill {
                            key: key.clone(),
                            role: "line_fill",
                            shape: rounded_box_pt(r_px, [fill.radius * s * tk; 4], inv_s),
                            color: c,
                        });
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_text_decorations(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        s: f32,
        inv_s: f32,
        o: f32,
        color: Color,
        tk: f32,
        base_rest: [f32; 2],
        glide: [f32; 2],
        clip: [f32; 4],
        shown: [f32; 2],
        shown_x: [f32; 2],
        rows: &std::ops::Range<f32>,
        link_fx: &selection::links::LinkFx,
    ) {
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
        let flow = laid.view();
        let base_d_origin = if tk == 1.0 { base_rest } else { [0.0, 0.0] };
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        let node_time = if reveal.is_some() { self.scene.store().node_time(n.id) } else { 0.0 };
        let clen = spec.display_str(n.input.as_deref()).len();
        let drawn_len = n.elided.map_or(clen, |e| e.drawn_len(clen));
        self.paint.deco_scratch.clear();
        self.paint.pill_icons_scratch.clear();
        self.paint.pill_images_scratch.clear();
        self.paint.bare_all_scratch.clear();
        let mut roles: Vec<&'static str> = Vec::new();
        let pill_bg = spec.cold.pill_colors.map_or(spec.rich_style().link.alpha(0.2), |(bg, _)| bg);

        for piece in flow.pieces_in(rows.start, rows.end) {
            let layout = piece.layout;
            let lines = piece.line_range();
            let d_origin = [base_d_origin[0] + piece.x, base_d_origin[1] + piece.y];
            let (spans_here, pills_here, span_boxes_here) = (
                piece.spans(&spec.spans),
                piece.pills(&spec.cold.pills),
                piece.span_boxes(&spec.cold.span_boxes),
            );
            let drawn_pills = n.elided.map(|e| e.pills(&pills_here));
            let pills = drawn_pills.as_deref().unwrap_or(&pills_here);
            let from = self.paint.deco_scratch.len();
            let icons_from = self.paint.pill_icons_scratch.len();
            crate::text::pill_chips_with_images_in_lines(
                layout, lines.clone(), pills, spec.style.size, s, d_origin, pill_bg,
                &mut self.paint.deco_scratch, &mut self.paint.pill_icons_scratch, &mut self.paint.pill_images_scratch,
            );
            roles.resize(self.paint.deco_scratch.len(), "span_background");
            let drawn_boxes = n.elided.map(|e| e.span_boxes(&span_boxes_here));
            crate::text::span_box_decorations_in_lines(
                layout, lines.clone(), drawn_boxes.as_deref().unwrap_or(&span_boxes_here),
                spec.style.size, s, d_origin, &mut self.paint.deco_scratch,
            );
            roles.resize(self.paint.deco_scratch.len(), "span_background");
            let before_spans = self.paint.deco_scratch.len();
            let drawn_spans = n.elided.map(|e| e.spans(&spans_here));
            let spans = drawn_spans.as_deref().unwrap_or(&spans_here);
            let drawn_rings = n.elided.map(|e| e.rings(&spec.cold.rings));
            self.text.decorations_with_rings_in_lines(
                layout, lines.clone(), spans, drawn_rings.as_deref().unwrap_or(&spec.cold.rings),
                spec.cold.span_radius, s, d_origin, &mut self.paint.deco_scratch,
            );
            for d in &self.paint.deco_scratch[before_spans..] {
                let is_line = d.radius == 0.0 && d.corners.is_none() && d.ring.is_none();
                roles.push(if is_line { "underline" } else { "span_background" });
            }
            if !piece.is_whole() {
                for d in &mut self.paint.deco_scratch[from..] {
                    d.byte = piece.content(d.byte as usize) as u32;
                }
                for pi in &mut self.paint.pill_icons_scratch[icons_from..] {
                    pi.start = piece.content(pi.start as usize) as u32;
                }
            }
            if !pills.is_empty() {
                if let Some(e) = n.elided {
                    self.paint.bare_scratch.clear();
                    crate::text::bare_icons_in_lines(layout, lines.clone(), pills, s, d_origin, &mut self.paint.bare_scratch);
                    for &(k, at, px) in &self.paint.bare_scratch {
                        if let Some((orig_idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                            .nth(k)
                        {
                            self.paint.bare_all_scratch.push((orig_idx, at, px));
                        }
                    }
                } else if piece.is_whole() {
                    crate::text::bare_icons_in_lines(layout, lines.clone(), pills, s, d_origin, &mut self.paint.bare_all_scratch);
                } else {
                    self.paint.bare_scratch.clear();
                    crate::text::bare_icons_in_lines(layout, lines.clone(), pills, s, d_origin, &mut self.paint.bare_scratch);
                    for &(k, at, px) in &self.paint.bare_scratch {
                        if let Some((orig_idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| piece.start <= p.start as usize && p.end as usize <= piece.end && p.start < p.end)
                            .nth(k)
                        {
                            self.paint.bare_all_scratch.push((orig_idx, at, px));
                        }
                    }
                }
            }
        }
        if !spec.cold.highlights.is_empty() {
            let drawn = n.elided.map(|e| e.highlights(&spec.cold.highlights));
            self.text.highlight_decorations_flow(
                flow, drawn.as_deref().unwrap_or(&spec.cold.highlights), drawn_len, s,
                base_d_origin, rows.clone(), &mut self.paint.deco_scratch,
            );
            roles.resize(self.paint.deco_scratch.len(), "highlight");
        }
        for piece in flow.pieces_in(rows.start, rows.end) {
            let lines = piece.line_range();
            let d_origin = [base_d_origin[0] + piece.x, base_d_origin[1] + piece.y];
            let from = self.paint.deco_scratch.len();
            link_fx.decos_piece(&piece, drawn_len, s, d_origin, &mut self.paint.deco_scratch);
            roles.resize(self.paint.deco_scratch.len(), "underline");
            let strikes = piece.strikes(&spec.cold.strikes);
            let double_strikes = piece.double_strikes(&spec.cold.double_strikes);
            let double_underlines = piece.double_underlines(&spec.cold.double_underlines);
            let overlines = piece.overlines(&spec.cold.overlines);
            let styled_decos = piece.text_decorations(&spec.cold.text_decorations);
            if !strikes.is_empty() || !double_strikes.is_empty() || !double_underlines.is_empty() || !overlines.is_empty() || !styled_decos.is_empty() {
                let spans_here = piece.spans(&spec.spans);
                let drawn_spans = n.elided.map(|e| e.spans(&spans_here));
                let spans = drawn_spans.as_deref().unwrap_or(&spans_here);
                if !double_underlines.is_empty() {
                    let drawn = n.elided.map(|e| e.double_underlines(&double_underlines));
                    self.text.double_underline_decorations_in_lines(piece.layout, lines.clone(), spans, drawn.as_deref().unwrap_or(&double_underlines), color, s, d_origin, &mut self.paint.deco_scratch);
                    roles.resize(self.paint.deco_scratch.len(), "underline");
                }
                if !strikes.is_empty() {
                    let drawn = n.elided.map(|e| e.strikes(&strikes));
                    self.text.strike_decorations_in_lines(piece.layout, lines.clone(), spans, drawn.as_deref().unwrap_or(&strikes), color, s, d_origin, &mut self.paint.deco_scratch);
                    roles.resize(self.paint.deco_scratch.len(), "strikethrough");
                }
                if !double_strikes.is_empty() {
                    let drawn = n.elided.map(|e| e.double_strikes(&double_strikes));
                    self.text.double_strike_decorations_in_lines(piece.layout, lines.clone(), spans, drawn.as_deref().unwrap_or(&double_strikes), color, s, d_origin, &mut self.paint.deco_scratch);
                    roles.resize(self.paint.deco_scratch.len(), "strikethrough");
                }
                if !overlines.is_empty() {
                    let drawn = n.elided.map(|e| e.overlines(&overlines));
                    self.text.overline_decorations_in_lines(piece.layout, lines.clone(), spans, drawn.as_deref().unwrap_or(&overlines), color, s, d_origin, &mut self.paint.deco_scratch);
                    roles.resize(self.paint.deco_scratch.len(), "overline");
                }
                if !styled_decos.is_empty() {
                    let drawn = n.elided.map(|e| e.text_decorations(&styled_decos));
                    for d in drawn.as_deref().unwrap_or(&styled_decos) {
                        self.text.styled_decorations_in_lines(piece.layout, lines.clone(), spans, std::slice::from_ref(d), color, s, d_origin, &mut self.paint.deco_scratch);
                        let role = match d.decoration_line() {
                            crate::text::DecorationLine::Underline => "underline",
                            crate::text::DecorationLine::Strikethrough => "strikethrough",
                            crate::text::DecorationLine::Overline => "overline",
                        };
                        roles.resize(self.paint.deco_scratch.len(), role);
                    }
                }
            }
            if !piece.is_whole() {
                for d in &mut self.paint.deco_scratch[from..] {
                    d.byte = piece.content(d.byte as usize) as u32;
                }
            }
        }

        let needs_sort = !spec.cold.rings.is_empty()
            || spec.cold.highlights.iter().any(|h| h.ring.is_some())
            || spec.cold.pills.iter().any(|p| p.ring.is_some())
            || spec.cold.span_boxes.iter().any(|b| b.style.border_ring().is_some());
        let mut order: Vec<usize> = (0..self.paint.deco_scratch.len()).collect();
        if needs_sort {
            let decos = &self.paint.deco_scratch;
            order.sort_by_key(|&idx| {
                let d = &decos[idx];
                if d.radius == 0.0 && d.corners.is_none() && d.ring.is_none() { 2 } else { u8::from(d.ring.is_some()) }
            });
        }
        let pill_fg_default = spec.cold.pill_colors.and_then(|(_, fg)| fg).unwrap_or(color);

        if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            for idx in order {
                let d = &self.paint.deco_scratch[idx];
                let mut rect = if base_d_origin != base_rest || tk != 1.0 {
                    scale_about(d.rect, base_rest, base_d_origin, tk)
                } else {
                    d.rect
                };
                rect[0] += glide[0];
                rect[1] += glide[1];
                if rect[2] <= 0.0 || rect[3] <= 0.0 || !selection::visibility::rect_in_clip(rect, clip) {
                    continue;
                }
                let radii_px = d.corners.map(|cs| cs.map(|v| v * tk)).unwrap_or([d.radius * tk; 4]);
                let shape = rounded_box_pt(rect, radii_px, inv_s);
                let alpha = reveal.map_or(1.0, |fade_rev| fade_rev.alpha(d.byte, node_time));
                let fc = scale_color_alpha(d.color, o * alpha);
                if fc.a > 0.0005 {
                    rec.push(PaintCommand::Fill {
                        key: key.clone(),
                        role: roles.get(idx).copied().unwrap_or("span_background"),
                        shape,
                        color: fc,
                    });
                }
                if let Some((rc, rw)) = d.ring {
                    let bc = scale_color_alpha(rc, o * alpha);
                    if rw > 0.0 && bc.a > 0.0005 {
                        rec.push(PaintCommand::Border {
                            shape,
                            widths: [rw * tk * inv_s; 4],
                            color: bc,
                            dash: None,
                        });
                    }
                }
            }
        }

        // Inline pill icons.
        for idx in 0..self.paint.pill_icons_scratch.len() {
            let pi = self.paint.pill_icons_scratch[idx];
            let at = [
                base_rest[0] + (pi.at[0] - base_d_origin[0]) * tk + glide[0],
                base_rest[1] + (pi.at[1] - base_d_origin[1]) * tk + glide[1],
            ];
            let drawn = pi.px as f32 * tk;
            if drawn <= 1e-4 { continue; }
            let fg = pi.fg.unwrap_or(pill_fg_default);
            let kind = self.text.icon_kind(pi.icon);
            let icon_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(pi.start, node_time));
            if icon_o <= 0.0005 { continue; }
            let tint = (kind != crate::text::IconKind::Color).then(|| scale_color_alpha(fg, icon_o));
            let wrap_a = tint.is_none() && icon_o < 0.9999;
            if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                if wrap_a {
                    rec.push(PaintCommand::PushOpacityGroup(icon_o.clamp(0.0, 1.0)));
                }
                rec.push(PaintCommand::Icon {
                    rect: xywh_pt([at[0], at[1], drawn, drawn], inv_s),
                    name: std::borrow::Cow::Borrowed(pi.icon.name),
                    svg: std::borrow::Cow::Borrowed(pi.icon.body),
                    view_box: icon_view_box(pi.icon),
                    tint,
                    rotation: 0.0,
                });
                if wrap_a {
                    rec.push(PaintCommand::Pop);
                }
            }
        }
        self.paint.pill_icons_scratch.clear();

        // Inline pill images.
        let mut pill_images = std::mem::take(&mut self.paint.pill_images_scratch);
        for (pixels, px, at) in pill_images.drain(..) {
            let at = [
                base_rest[0] + (at[0] - base_d_origin[0]) * tk + glide[0],
                base_rest[1] + (at[1] - base_d_origin[1]) * tk + glide[1],
            ];
            let drawn = px * tk;
            let (w, h) = pixels.size();
            let rect = inline_fit_rect(at, [drawn, drawn], [w as f32, h as f32]);
            let vis = shown_x[1] > shown_x[0] && shown[1] > shown[0]
                && rect[2] > 0.0 && rect[3] > 0.0
                && rect[0] + rect[2] > shown_x[0] && rect[0] < shown_x[1]
                && rect[1] + rect[3] > shown[0] && rect[1] < shown[1];
            if vis && let Some((size_px, rgba8)) = pixels_to_rgba_arc(&pixels)
                && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
            {
                let wrap_a = o < 0.9999;
                if wrap_a { rec.push(PaintCommand::PushOpacityGroup(o)); }
                rec.push(PaintCommand::Image { rect: xywh_pt(rect, inv_s), size_px, rgba8, tint: None });
                if wrap_a { rec.push(PaintCommand::Pop); }
            }
        }
        self.paint.pill_images_scratch = pill_images;

        // Bare inline icons & replacing inline images.
        for idx in 0..self.paint.bare_all_scratch.len() {
            let (pill_idx, at, px) = self.paint.bare_all_scratch[idx];
            let Some(pill) = self.tree.nodes[i].text().and_then(|sp| sp.cold.pills.get(pill_idx)) else { continue };
            let Some(b) = pill.bare.as_deref() else { continue };
            let mut at = [
                base_rest[0] + (at[0] - base_d_origin[0]) * tk + glide[0],
                base_rest[1] + (at[1] - base_d_origin[1]) * tk + glide[1],
            ];
            let mut drawn = [px[0] * tk, px[1] * tk];
            if let Some(bleed) = b.replace.map(|rp| rp.bleed * s * tk).filter(|&v| v > 0.0) {
                at = [at[0] - bleed, at[1] - bleed];
                drawn = [drawn[0] + 2.0 * bleed, drawn[1] + 2.0 * bleed];
            }
            if let Some(pixels) = b.image.clone() {
                let (w, h) = pixels.size();
                let rect = inline_fit_rect(at, drawn, [w as f32, h as f32]);
                let vis = shown_x[1] > shown_x[0] && shown[1] > shown[0]
                    && rect[2] > 0.0 && rect[3] > 0.0
                    && rect[0] + rect[2] > shown_x[0] && rect[0] < shown_x[1]
                    && rect[1] + rect[3] > shown[0] && rect[1] < shown[1];
                if vis && let Some((size_px, rgba8)) = pixels_to_rgba_arc(&pixels)
                    && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
                {
                    let wrap_a = o < 0.9999;
                    if wrap_a { rec.push(PaintCommand::PushOpacityGroup(o)); }
                    rec.push(PaintCommand::Image { rect: xywh_pt(rect, inv_s), size_px, rgba8, tint: None });
                    if wrap_a { rec.push(PaintCommand::Pop); }
                }
                continue;
            }
            let Some(icon) = pill.icon else { continue };
            let fg = pill.fg.unwrap_or(color);
            if drawn[0] <= 1e-4 { continue; }
            let kind = self.text.icon_kind(icon);
            let icon_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(pill.start, node_time));
            if icon_o <= 0.0005 { continue; }
            let tint = (kind != crate::text::IconKind::Color).then(|| scale_color_alpha(fg, icon_o));
            let wrap_a = tint.is_none() && icon_o < 0.9999;
            if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                if wrap_a {
                    rec.push(PaintCommand::PushOpacityGroup(icon_o.clamp(0.0, 1.0)));
                }
                rec.push(PaintCommand::Icon {
                    rect: xywh_pt([at[0], at[1], drawn[0], drawn[0]], inv_s),
                    name: std::borrow::Cow::Borrowed(icon.name),
                    svg: std::borrow::Cow::Borrowed(icon.body),
                    view_box: icon_view_box(icon),
                    tint,
                    rotation: 0.0,
                });
                if wrap_a {
                    rec.push(PaintCommand::Pop);
                }
            }
        }
        self.paint.bare_all_scratch.clear();
    }

}
