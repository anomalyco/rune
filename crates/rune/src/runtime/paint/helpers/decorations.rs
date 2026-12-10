//! Rich-text block decorations, list markers, and line backgrounds.

use super::{
    Color, Instance, ScaleMotion, TextFlow, TextSpec, TextSystem, glyph_or_image, premul, rect_inst,
    zoom_glyph,
};

/// How a text's decorations and line fills draw: its spec and laid-out flow, its rest origin and
/// box edges `x` (device px), its scale `tk` about that origin rasterized at `raster`, the
/// glide it moves by, and its colour, opacity and clip.
pub(in crate::runtime) struct TextPaint<'a> {
    pub(in crate::runtime) spec: &'a TextSpec,
    pub(in crate::runtime) layout: TextFlow<'a>,
    pub(in crate::runtime) origin: [f32; 2],
    pub(in crate::runtime) still_origin: Option<[f32; 2]>,
    pub(in crate::runtime) x: (f32, f32),
    pub(in crate::runtime) s: f32,
    pub(in crate::runtime) tk: f32,
    pub(in crate::runtime) raster: f32,
    pub(in crate::runtime) scale_motion: ScaleMotion,
    pub(in crate::runtime) glide: [f32; 2],
    pub(in crate::runtime) color: Color,
    pub(in crate::runtime) o: f32,
    pub(in crate::runtime) srgb: bool,
    pub(in crate::runtime) clip: [f32; 4],
    pub(in crate::runtime) fade: [f32; 4],
}

/// Formats a `u32` (with optional trailing `'.'`) into a stack buffer with zero heap allocation.
pub(in crate::runtime::paint) fn fmt_u32_label(buf: &mut [u8; 12], mut n: u32, dot: bool) -> &str {
    let mut i = buf.len();
    if dot { i -= 1; buf[i] = b'.'; }
    loop { i -= 1; buf[i] = b'0' + (n % 10) as u8; n /= 10; if n == 0 { break; } }
    core::str::from_utf8(&buf[i..]).unwrap_or("0")
}

/// Paragraph block backgrounds, quote bars and list markers under a rich text's glyphs.
pub(in crate::runtime) fn emit_block_decorations(
    instances: &mut Vec<Instance>,
    text_sys: &mut TextSystem,
    images: &mut crate::pixels::ImageAtlas,
    glyph_scratch: &mut Vec<crate::text::GlyphQuad>,
    paint: &TextPaint<'_>,
) {
    let &TextPaint {
        spec, layout, origin, still_origin, x: (x0, x1), s, tk, raster, scale_motion, glide, color: text_color, o, srgb, clip, fade,
    } = paint;
    use crate::edit::{Block, MAX_LIST_LEVEL};
    let line_h_default = spec.style.line_px() * s * tk;
    let box_w = (x1 - x0).max(layout.full_width() * tk).max(40.0 * s * tk);
    let mut para_idx = 0usize;
    let mut first_line_of_para = true;
    let mut list_counts = [0u32; (MAX_LIST_LEVEL as usize) + 1];
    let code_style = spec.cold.code_block_style;
    type CodeGutterRun = (f32, f32, usize, Vec<(f32, u32)>);
    let mut code_run: Option<CodeGutterRun> = None;
    let mut quote_run: Option<(f32, f32)> = None;
    let mut markers: Vec<(f32, f32, Block, u32)> = Vec::new();
    let mut code_gutter_runs: Vec<CodeGutterRun> = Vec::new();

    let mut flush_code = |instances: &mut Vec<Instance>, run: &mut Option<CodeGutterRun>| {
        if let Some((top, bot, para_count, nums)) = run.take() {
            let pad_y = code_style.layout().paint_pad_y_px(s, tk);
            let bg_top = top - pad_y;
            let bg_h = (bot - top) + 2.0 * pad_y;
            instances.push(rect_inst(
                [x0 + glide[0], bg_top + glide[1], box_w, bg_h],
                premul(spec.rich_style().code_block_bg, o, srgb),
                6.0 * s * tk,
                clip,
                fade,
            ));
            if code_style.has_line_numbers() {
                code_gutter_runs.push((bg_top, bg_h, para_count, nums));
            }
        }
    };
    let flush_quote = |instances: &mut Vec<Instance>, run: &mut Option<(f32, f32)>| {
        if let Some((top, bot)) = run.take() {
            let bar_w = if tk == 1.0 { (3.0 * s).round().max(2.0) } else { (3.0 * s * tk).max(2.0 * tk) };
            let bar_x = if tk == 1.0 { (origin[0] + 2.0 * s).round() } else { origin[0] + 2.0 * s * tk } + glide[0];
            let inset_y = if tk == 1.0 { (2.0 * s).round() } else { 2.0 * s * tk };
            instances.push(rect_inst(
                [bar_x, top + inset_y + glide[1], bar_w, (bot - top - 2.0 * inset_y).max(4.0 * s * tk)],
                premul(spec.rich_style().quote_bar, o, srgb),
                bar_w * 0.5,
                clip,
                fade,
            ));
        }
    };

    let mut had_lines = false;
    for line in layout.block_lines(spec.style.line_px() * s) {
        had_lines = true;
        let blk = spec.cold.blocks.get(para_idx).copied().unwrap_or(Block::Paragraph);
        let is_soft = spec.cold.soft_breaks.binary_search(&(para_idx as u32)).is_ok();
        let top = origin[1] + line.top * tk;
        let bot = origin[1] + line.bottom * tk;
        let baseline = origin[1] + line.baseline * tk;

        if blk == Block::Code {
            flush_quote(instances, &mut quote_run);
            match &mut code_run {
                Some((_, b, count, nums)) => {
                    *b = bot;
                    if first_line_of_para {
                        *count += 1;
                        if code_style.has_line_numbers() {
                            nums.push((baseline, *count as u32));
                        }
                    }
                }
                None => {
                    let mut nums = Vec::new();
                    if first_line_of_para && code_style.has_line_numbers() {
                        nums.push((baseline, 1));
                    }
                    code_run = Some((top, bot, 1, nums));
                }
            }
        } else if blk == Block::Quote {
            flush_code(instances, &mut code_run);
            match &mut quote_run {
                Some((_, b)) => *b = bot,
                None => quote_run = Some((top, bot)),
            }
        } else {
            flush_code(instances, &mut code_run);
            flush_quote(instances, &mut quote_run);
            if blk == Block::Rule {
                let rule_h = if tk == 1.0 { (1.0 * s).round().max(1.0) } else { (1.0 * s * tk).max(1.0 * tk) };
                let mid_y = (top + bot) * 0.5 - rule_h * 0.5;
                let ry = if tk == 1.0 { mid_y.round() } else { mid_y };
                instances.push(rect_inst(
                    [x0 + glide[0], ry + glide[1], box_w, rule_h],
                    premul(spec.rich_style().quote_bar, o, srgb),
                    rule_h * 0.5,
                    clip,
                    fade,
                ));
            }
        }

        if first_line_of_para {
            match blk {
                Block::Bullet(lvl) => {
                    let l = (lvl.min(MAX_LIST_LEVEL)) as usize;
                    for c in &mut list_counts[l + 1..] {
                        *c = 0;
                    }
                    list_counts[l] = 0;
                    if !is_soft {
                        let indent = (blk.indent_pt(spec.style.size) * s).round();
                        markers.push((indent, baseline, blk, 0));
                    }
                }
                Block::Numbered(lvl) => {
                    let l = (lvl.min(MAX_LIST_LEVEL)) as usize;
                    for c in &mut list_counts[l + 1..] {
                        *c = 0;
                    }
                    if !is_soft {
                        list_counts[l] += 1;
                        let indent = (blk.indent_pt(spec.style.size) * s).round();
                        markers.push((indent, baseline, blk, list_counts[l]));
                    }
                }
                Block::Paragraph | Block::Quote | Block::Code | Block::Heading(_) | Block::Rule => {
                    if !is_soft {
                        list_counts = [0; (MAX_LIST_LEVEL as usize) + 1];
                    }
                }
            }
        }

        if line.last {
            para_idx += 1;
            first_line_of_para = true;
        } else {
            first_line_of_para = false;
        }
    }

    if !had_lines
        && let Some(&blk) = spec.cold.blocks.first()
    {
        let top = origin[1];
        let bot = top + line_h_default;
        let baseline = top + spec.style.size * 0.8 * s * tk;
        match blk {
            Block::Code => {
                let nums = if code_style.has_line_numbers() { vec![(baseline, 1)] } else { Vec::new() };
                code_run = Some((top, bot, 1, nums));
            }
            Block::Quote => quote_run = Some((top, bot)),
            Block::Bullet(_) => {
                let indent = (blk.indent_pt(spec.style.size) * s).round();
                markers.push((indent, baseline, blk, 0));
            }
            Block::Numbered(_) => {
                let indent = (blk.indent_pt(spec.style.size) * s).round();
                markers.push((indent, baseline, blk, 1));
            }
            Block::Rule => {
                let rule_h = if tk == 1.0 { (1.0 * s).round().max(1.0) } else { (1.0 * s * tk).max(1.0 * tk) };
                let mid_y = (top + bot) * 0.5 - rule_h * 0.5;
                let ry = if tk == 1.0 { mid_y.round() } else { mid_y };
                instances.push(rect_inst(
                    [x0 + glide[0], ry + glide[1], box_w, rule_h],
                    premul(spec.rich_style().quote_bar, o, srgb),
                    rule_h * 0.5,
                    clip,
                    fade,
                ));
            }
            Block::Paragraph | Block::Heading(_) => {}
        }
    }

    flush_code(instances, &mut code_run);
    flush_quote(instances, &mut quote_run);

    if !code_gutter_runs.is_empty() {
        let num_color = code_style.line_number_color_value().unwrap_or_else(|| {
            spec.rich_style().marker.unwrap_or_else(|| text_color.alpha(0.5))
        });
        let nc = premul(num_color, o, srgb);
        let div_color = code_style.gutter_divider_value().unwrap_or_else(|| {
            let qb = spec.rich_style().quote_bar;
            qb.alpha(qb.a * 0.45)
        });
        let dc = premul(div_color, o, srgb);
        let num_style = crate::tok::TextStyle { family: crate::tok::Family::Mono, ..spec.style };
        let div_w = if tk == 1.0 { (1.0 * s).round().max(1.0) } else { (1.0 * s * tk).max(1.0 * tk) };
        let cull_pad = spec.style.line_px() * 2.0 * s * tk;
        for (bg_top, bg_h, para_count, nums) in code_gutter_runs {
            let digits = crate::text::code_digits_for_count(para_count);
            let geom = code_style.layout().line_geometry(spec.style.size, s, digits);
            if let Some(div_x_px) = geom.divider_x && div_color.a > 0.0 {
                let dx = origin[0] + div_x_px * tk;
                let dx = if tk == 1.0 { dx.round() } else { dx };
                instances.push(rect_inst([dx + glide[0], bg_top + glide[1], div_w, bg_h], dc, 0.0, clip, fade));
            }
            for (baseline_y, num) in nums {
                if baseline_y + glide[1] + cull_pad < clip[1] || baseline_y + glide[1] - cull_pad > clip[3] {
                    continue;
                }
                let mut label_buf = [0u8; 12];
                let label = fmt_u32_label(&mut label_buf, num, false);
                let nl = text_sys.layout_rich(label, &[], num_style, s, None);
                let nw = nl.full_width();
                let n_base = nl.lines().next().map_or(spec.style.size * 0.8 * s, |l| l.metrics().baseline);
                let nx = origin[0] + (geom.number_right_x - nw) * tk;
                let ny = baseline_y - n_base * tk;
                let n_origin = if tk == 1.0 { [nx.round(), ny.round()] } else { [nx, ny] };
                let n_r_origin = match (scale_motion, still_origin) {
                    (ScaleMotion::Still, _) => n_origin,
                    (ScaleMotion::Moving, Some(so)) if tk > 1e-4 => {
                        let sx = so[0] + (geom.number_right_x - nw) * raster;
                        let sy = so[1] + (baseline_y - origin[1]) * (raster / tk) - n_base * raster;
                        if (raster - 1.0).abs() <= 1e-5 { [sx.round(), sy.round()] } else { [sx, sy] }
                    }
                    _ => [0.0, 0.0],
                };
                glyph_scratch.clear();
                text_sys.set_glyph_inks(num_color, &[]);
                text_sys.set_glide(glide);
                text_sys.glyphs_for_layout_scaled(&nl, n_r_origin, raster, false, glyph_scratch);
                text_sys.set_glide([0.0; 2]);
                for q in &*glyph_scratch {
                    instances.extend(
                        glyph_or_image(q, text_sys, images, nc, clip, fade)
                            .map(|g| zoom_glyph(g, n_origin, n_r_origin, tk / raster)),
                    );
                }
            }
        }
    }

    if !markers.is_empty() {
        let marker_color = spec.rich_style().marker.unwrap_or_else(|| text_color.alpha(0.68));
        let mc = premul(marker_color, o, srgb);
        for (indent_px, baseline_y, blk, num) in markers {
            match blk {
                Block::Bullet(lvl) => {
                    let d = if tk == 1.0 { (4.5 * s).round().max(3.0) } else { (4.5 * s * tk).max(3.0 * tk) };
                    let cx = origin[0] + (indent_px - (7.0 * s).round()) * tk - d;
                    let cy = baseline_y - 0.34 * spec.style.size * s * tk - d * 0.5;
                    let (cx, cy) = if tk == 1.0 { (cx.round(), cy.round()) } else { (cx, cy) };
                    let radius = if lvl >= 2 { 1.0 * s * tk } else { d * 0.5 };
                    let c = if lvl == 1 { premul(marker_color.alpha(marker_color.a * 0.65), o, srgb) } else { mc };
                    instances.push(rect_inst([cx + glide[0], cy + glide[1], d, d], c, radius, clip, fade));
                }
                Block::Numbered(_) => {
                    let mut label_buf = [0u8; 12];
                    let label = fmt_u32_label(&mut label_buf, num, true);
                    let ml = text_sys.layout_rich(label, &[], spec.style, s, None);
                    let mw = ml.full_width();
                    let m_base = ml.lines().next().map_or(spec.style.size * 0.8 * s, |l| l.metrics().baseline);
                    let mx = origin[0] + (indent_px - (5.0 * s).round() - mw) * tk;
                    let my = baseline_y - m_base * tk;
                    let m_origin = if tk == 1.0 { [mx.round(), my.round()] } else { [mx, my] };
                    let m_r_origin = match (scale_motion, still_origin) {
                        (ScaleMotion::Still, _) => m_origin,
                        (ScaleMotion::Moving, Some(so)) if tk > 1e-4 => {
                            let sx = so[0] + (indent_px - (5.0 * s).round() - mw) * raster;
                            let sy = so[1] + (baseline_y - origin[1]) * (raster / tk) - m_base * raster;
                            if (raster - 1.0).abs() <= 1e-5 { [sx.round(), sy.round()] } else { [sx, sy] }
                        }
                        _ => [0.0, 0.0],
                    };
                    glyph_scratch.clear();
                    text_sys.set_glyph_inks(marker_color, &[]);
                    text_sys.set_glide(glide);
                    text_sys.glyphs_for_layout_scaled(&ml, m_r_origin, raster, false, glyph_scratch);
                    text_sys.set_glide([0.0; 2]);
                    for q in &*glyph_scratch {
                        instances.extend(
                            glyph_or_image(q, text_sys, images, mc, clip, fade)
                                .map(|g| zoom_glyph(g, m_origin, m_r_origin, tk / raster)),
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// Full-width line background fills and left bars ([`crate::El::line_fills`]) under glyphs.
pub(in crate::runtime) fn emit_line_fills(instances: &mut Vec<Instance>, fills: &[crate::el::LineFill], paint: &TextPaint<'_>) {
    let &TextPaint { spec, layout, origin, x: (x0, x1), s, tk, glide, o, srgb, clip, fade, .. } = paint;
    let box_w = (x1 - x0).max(layout.full_width() * tk);
    if box_w <= 0.0 || fills.is_empty() {
        return;
    }
    let line_px = spec.style.line_px() * s;
    for &fill in fills {
        if !fill.is_visible() {
            continue;
        }
        let Some((t0, b0)) = layout.line_span(fill.start as usize, fill.end as usize, line_px) else {
            continue;
        };
        let ox = fill.outset_x * s * tk;
        let oy = fill.outset_y * s * tk;
        let top = origin[1] + t0 * tk - oy;
        let bot = origin[1] + b0 * tk + oy;
        let height = bot - top;
        if height <= 0.0 || top + glide[1] >= clip[3] || bot + glide[1] <= clip[1] {
            continue;
        }
        let fill_x = x0 - ox;
        let fill_w = box_w + 2.0 * ox;
        if let Some(bg) = fill.bg {
            let radius = (fill.radius * s * tk).min(fill_w.min(height) * 0.5);
            instances.push(rect_inst(
                [fill_x + glide[0], top + glide[1], fill_w, height],
                premul(bg, o, srgb),
                radius,
                clip,
                fade,
            ));
        }
        if let Some((width, color)) = fill.left_bar {
            let bar_w = if tk == 1.0 { (width * s).round().max(1.0) } else { (width * s * tk).max(1.0 * tk) };
            let inset_y = (if tk == 1.0 { (2.0 * s).round() } else { 2.0 * s * tk }).min(height * 0.25);
            let bar_h = (height - 2.0 * inset_y).max(1.0).min(height);
            instances.push(rect_inst(
                [fill_x + glide[0], top + inset_y + glide[1], bar_w, bar_h],
                premul(color, o, srgb),
                bar_w * 0.5,
                clip,
                fade,
            ));
        }
    }
}
