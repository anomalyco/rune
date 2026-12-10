//! Free paint helpers for rich-text block decorations, field carets, glyphs and rects.
use super::*;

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

/// Full-width line background fills and left bars ([`El::line_fills`]) under glyphs.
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

/// Horizontal centering shift (in device px or logical points matching `caret_w`'s units) for a
/// custom-width caret. Returns `0.0` at the default 1.5 pt width so existing carets stay exact.
#[inline]
pub(in crate::runtime) fn caret_center_offset_px(style: Option<crate::CaretStyle>, caret_w: f32) -> f32 {
    if style.is_some_and(|st| (st.width - crate::CaretStyle::DEFAULT_WIDTH).abs() > 1e-6) {
        caret_w * 0.5
    } else {
        0.0
    }
}

/// Applies the built-in 10% top/bottom line-box trim plus any extra [`crate::CaretStyle::inset`],
/// clamping so the caret stays vertically centered with height at least `min(base_h, 1.0)` px.
#[inline]
pub(in crate::runtime) fn caret_vertical_span(
    cy: f32,
    h: f32,
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> (f32, f32) {
    let base_inset = h * 0.1;
    let base_h = h * 0.8;
    let extra_pt = style.map_or(0.0, |st| st.inset);
    if extra_pt <= 0.0 {
        return (cy + base_inset, base_h);
    }
    let max_extra = (base_h - 1.0).max(0.0) * 0.5;
    let extra = (extra_pt * s * scale).clamp(0.0, max_extra);
    (cy + base_inset + extra, (base_h - 2.0 * extra).max(base_h.min(1.0)))
}

/// Computes the painted caret rectangle `[x, y, w, h]` in device pixels from layout origin
/// `(origin_x, origin_y)` (device px), unscaled layout-space caret top-left `(bb_x0, bb_y0)` and
/// `line_h`, element scale `scale`, display scale `s`, optional glide `glide_x`, and `style`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::runtime) fn caret_pixel_rect(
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
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = if (scale - 1.0).abs() <= 1e-5 {
        (width_pt * s).round().max(1.0)
    } else {
        (width_pt * s * scale).max(1.0)
    };
    let half = caret_center_offset_px(style, caret_w);
    let unshifted_x = bb_x0 * scale;
    let local_x = if half > 0.0 { (unshifted_x - half).max(0.0) } else { unshifted_x };
    let cx = origin_x + local_x;
    let caret_x = if (scale - 1.0).abs() <= 1e-5 {
        let gx = glide_x.unwrap_or(0.0);
        (cx - gx).round() + gx
    } else {
        cx
    };
    let cy = origin_y + bb_y0 * scale;
    let (caret_y, caret_h) = caret_vertical_span(cy, line_h * scale, scale, s, style);
    [caret_x, caret_y, caret_w, caret_h]
}

/// Corner radius in device pixels for a painted caret rect, capped at half the shorter edge so
/// radii `>= width * 0.5` yield pill caps.
#[inline]
pub(in crate::runtime) fn caret_radius_px(
    rect: [f32; 4],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> f32 {
    let radius_pt = style.map_or(0.0, |st| st.radius);
    if radius_pt <= 0.0 {
        return 0.0;
    }
    (radius_pt * s * scale).clamp(0.0, rect[2].min(rect[3]).max(0.0) * 0.5)
}

/// Pixel caret and logical-point IME area use the same shaped cursor geometry.
pub(in crate::runtime) fn input_caret(n: &Node, inset: [f32; 4], r: [f32; 4], scale: f32, s: f32, gliding: bool, scrolls: &mut HashMap<String, f32>) -> Option<([f32; 4], [f32; 4])> {
    let (spec, laid, input) = (n.text()?, n.text_layout()?, n.input.as_ref()?);
    let layout = laid.view();
    let e = &input.edit;
    let content = spec.display_str(Some(input));
    let style = input.caret_style;
    if let Some(g) = input.geometry.as_deref() {
        return geometry_caret(g, content, e, r, scale, s, style);
    }
    let ins = inset.map(|v| v * scale * s);
    let (x0, x1) = (r[0] + ins[0], r[2] - ins[2]);
    let (y0, y1) = (r[1] + ins[1], r[3] - ins[3]);
    // The text scales with its box, so the caret does too.
    let mut x = text_x(spec, x0, x1, text_width(layout.full_width() * scale), layout.flow());
    let y = text_y(spec, y0, y1, text_height(spec, layout, s) * scale);
    if input.single_line && (laid.single().is_some() || laid.custom().is_some()) {
        x -= single_line_scroll(scrolls, &n.path, input, content, layout, s, (x1 - x0) / scale.max(1e-4)) * scale;
    }
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let bb = layout.caret(caret_index(e, content), e.affinity, width_pt * s);
    let (cx, cy) = (x + bb.x0 as f32 * scale, y + bb.y0 as f32 * scale);
    let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
    let h = line_h * scale;
    let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
    let caret_rect = caret_pixel_rect(x, y, bb.x0 as f32, bb.y0 as f32, line_h, scale, s, glide_x, style);
    // The candidate window opens under the clause being converted, its left edge at the
    // clause's start, as it does in a native field; else at the caret.
    let area = match (e.preedit_target(), e.range().0) {
        (Some((ta, tb)), at) => {
            let len = content.len();
            let (a, b) = (layout.caret((at + ta).min(len), e.affinity, 0.0), layout.caret((at + tb).min(len), e.affinity, 0.0));
            let (ax, ay) = (x + a.x0 as f32 * scale, y + a.y0 as f32 * scale);
            let w = if (b.y0 - a.y0).abs() < 0.5 && b.x0 > a.x0 { (b.x0 - a.x0) as f32 * scale } else { 2.0 * scale * s };
            [ax / s, ay / s, w / s, h / s]
        }
        (None, _) => [cx / s, cy / s, 2.0 * scale, h / s],
    };
    Some((caret_rect, area))
}

/// `input_caret` for a field the app lays out (`El::text_geometry`): the caret and the input
/// method's area from the app's lines, from the field's top-left `r` (device pixels).
fn geometry_caret(
    g: &[crate::el::TextGeometryLine],
    content: &str,
    e: &crate::edit::TextEdit,
    r: [f32; 4],
    scale: f32,
    s: f32,
    style: Option<crate::CaretStyle>,
) -> Option<([f32; 4], [f32; 4])> {
    let at = |b: usize| crate::el::TextGeometryLine::caret(g, content, b.min(content.len()));
    let px = |v: f32| v * scale * s;
    let [gx, gy, gh] = at(caret_index(e, content))?;
    let (cx, cy, h) = (r[0] + px(gx), r[1] + px(gy), px(gh));
    let point = |c: [f32; 3]| [(r[0] + px(c[0])) / s, (r[1] + px(c[1])) / s];
    // Under the clause being converted, its left edge at the clause's start, as in a native field.
    // The clause's end on the line it ends, even where that line breaks.
    let end = |b: usize| crate::el::TextGeometryLine::caret_end(g, content, b.min(content.len()));
    let area = match e.preedit_target().map(|(ta, tb)| (at(e.range().0 + ta), if tb > ta { end(e.range().0 + tb) } else { at(e.range().0 + tb) })) {
        Some((Some(a), Some(b))) if (a[1] - b[1]).abs() < 0.5 && b[0] > a[0] => { let p = point(a); [p[0], p[1], (b[0] - a[0]) * scale, a[2] * scale] }
        Some((Some(a), _)) => { let p = point(a); [p[0], p[1], 2.0 * scale, a[2] * scale] }
        _ => [cx / s, cy / s, 2.0 * scale, h / s],
    };
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = (width_pt * s * scale).max(1.0);
    let half = caret_center_offset_px(style, caret_w);
    let caret_x = if half > 0.0 { r[0] + (px(gx) - half).max(0.0) } else { cx };
    let (caret_y, caret_h) = caret_vertical_span(cy, h, scale, s, style);
    Some(([caret_x, caret_y, caret_w, caret_h], area))
}

/// Whether `looping`'s sampled value multiplies the element's opacity.
pub(in crate::runtime) fn fades(looping: Option<rune_motion::LoopSpec>) -> bool {
    matches!(looping.map(|l| l.kind), Some(rune_motion::LoopKind::Opacity { .. } | rune_motion::LoopKind::OpacityCycle(_) | rune_motion::LoopKind::Sequence(_)))
}

/// How a rotated leaf node rotates its own geometry directly about its pivot without allocating
/// an offscreen turned `Kind::Layer` pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum DirectTurn {
    /// Pure vector-shape leaf (`El::shape` / `El::shape_with`, no box fill or border).
    Shape,
    /// Plain box leaf (solid fill and/or uniform solid border, no shape or children).
    /// `overlap` is true when both fill and border may paint on this frame.
    Box { overlap: bool },
}

/// Whether rotated node `i` is a pure vector-shape leaf or a plain box leaf whose geometry can
/// rotate directly about its pivot without allocating an offscreen turned `Kind::Layer` pass.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn can_direct_rotate_leaf(
    nodes: &[Node],
    i: usize,
    next: Option<usize>,
    p: &rune_motion::Presented,
    rounded: Option<([f32; 4], [f32; 4])>,
    row_mask: f32,
    hairline_alpha: f32,
    scene: &Scene,
    node_index: &node_index::NodeIndex,
    has_focus_ring: bool,
) -> Option<DirectTurn> {
    let n = &nodes[i];
    if !p.mask.is_none() || p.blur > 0.0 || row_mask >= 0.0 || n.vis_flags.cache()
        || has_focus_ring || n.matched.is_some() || n.collapsing()
    {
        return None;
    }
    if next.is_some_and(|j| nodes[j].parent() == Some(i))
        || nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
        || scene.exiting().iter().any(|&eid| node_index.get(&eid).is_some_and(|&ci| nodes[ci].parent() == Some(i)))
    {
        return None;
    }
    let v = &n.vis;
    let common_ok = v.gradient.is_none() && v.radial.is_none() && v.outline.is_none()
        && v.shadows.is_empty() && v.icon.is_none() && v.pixels.is_none() && v.surface.is_none()
        && v.grid.is_none() && v.effect.is_none() && v.backdrop_blur == 0.0
        && v.clip.is_none() && v.clip_radius.is_none() && v.cutouts.is_empty()
        && v.cold.get().is_none_or(|c| {
            c.dot_cycle.is_none() && c.web_image.is_none() && c.shader.is_none() && c.mask.is_none() && c.motion_blur.is_none() && c.clip_corners.is_none() && c.growth_card.is_none()
        })
        && n.text().is_none() && n.input.is_none() && n.material.is_none() && n.native_view.is_none() && n.sticky.is_none()
        && n.focus.get().is_none_or(|f| {
            !f.enabled && f.fill.is_none() && f.highlight.is_none() && f.border.is_none()
                && f.ring.is_none() && f.ring_for.is_none() && !f.within
        });
    if !common_ok {
        return None;
    }
    let store = scene.store();
    if v.has_shape() {
        let pure_shape = rounded.is_none()
            && !store.is_animating(n.id, P_FILL) && !store.is_animating(n.id, P_BORDER)
            && !store.is_animating(n.id, P_HOVER_C) && !store.is_animating(n.id, P_PRESS_C)
            && v.fill.a == 0.0 && v.group_fill.is_none() && v.hover_fill.is_none()
            && v.press_fill.is_none() && v.hover().a == 0.0 && v.press().a == 0.0
            && v.border_width() == 0.0 && v.border_bottom.is_none() && v.group_border.is_none()
            && v.hover_border.is_none() && v.press_border.is_none();
        return pure_shape.then_some(DirectTurn::Shape);
    }
    let border_bottom_spring = store.has(n.id, P_BORDER_BOTTOM)
        && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
    if v.slant != 0.0
        || (n.vis_flags.continuous_corners() && (p.radius.0.iter().any(|&r| r > 0.0) || v.cold.get().is_some_and(|c| c.hover_radius.is_some_and(|r| r > 0.0) || c.group_radius.is_some_and(|r| r > 0.0))))
        || v.border_bottom.is_some() || border_bottom_spring
        || v.border_sides.is_some() || v.border_dash.is_some()
    {
        return None;
    }
    let may_fill = v.fill.a > 0.0 || v.hover().a > 0.0 || v.press().a > 0.0
        || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0)
        || v.press_fill.is_some_and(|c| c.a > 0.0)
        || store.is_animating(n.id, P_FILL) || store.is_animating(n.id, P_HOVER_C)
        || store.is_animating(n.id, P_PRESS_C);
    let may_border = v.border_width() > 0.0
        && (v.border().a > 0.0 || v.group_border.is_some_and(|c| c.a > 0.0)
            || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0)
            || store.is_animating(n.id, P_BORDER));
    let overlap = may_fill && may_border;
    if overlap && (v.paint_alpha < 0.999 || hairline_alpha < 0.999) {
        return None;
    }
    Some(DirectTurn::Box { overlap })
}

/// How many separate things node `n` paints itself (fill, border, gradient, shape, image,
/// shadows, words), which can lie one over another.
pub(in crate::runtime) fn own_paints(n: &Node) -> usize {
    let v = &n.vis;
    [
        v.fill.a > 0.0 || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0) || v.press_fill.is_some_and(|c| c.a > 0.0),
        v.border_width() > 0.0 && (v.border().a > 0.0 || v.border_bottom.is_some() || v.group_border.is_some_and(|c| c.a > 0.0) || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0)),
        v.gradient.is_some() || v.radial.is_some() || v.surface.is_some(),
        v.has_shape(),
        v.grid.is_some() || v.cold.get().is_some_and(|c| c.dot_cycle.is_some()),
        v.pixels.is_some(),
        !v.shadows.is_empty(),
        n.text().is_some(),
        n.text_spec().is_some_and(TextSpec::has_glyph_effects),
    ].into_iter().filter(|&b| b).count()
}

/// Whether `rect` (edges) lies a pixel or more inside the rounded rectangle `mask` (edges) with
/// corner `radii` `[tl, tr, br, bl]`, so that rounding the mask's corners can't touch it. The
/// inscribed radius-`e = corner_extent(radius)` circular corner lies inside both circular corners
/// (exact) and continuous corners (since `sd_continuous`'s polynomial factor `g(u) > 1.0`).
pub(in crate::runtime) fn inside_rounded(rect: [f32; 4], mask: [f32; 4], radii: [f32; 4]) -> bool {
    const AA: f32 = 1.0;
    if rect[2] <= rect[0] || rect[3] <= rect[1] { return true; }
    if rect[0] < mask[0] || rect[1] < mask[1] || rect[2] > mask[2] || rect[3] > mask[3] { return false; }
    let corners = [(mask[0], mask[1], 1.0, 1.0), (mask[2], mask[1], -1.0, 1.0), (mask[2], mask[3], -1.0, -1.0), (mask[0], mask[3], 1.0, -1.0)];
    corners.iter().zip(radii).all(|(&(cx, cy, sx, sy), radius)| {
        let e = crate::render::corner_extent(radius);
        [(rect[0], rect[1]), (rect[2], rect[1]), (rect[2], rect[3]), (rect[0], rect[3])].iter().all(|&(x, y)| {
            let (dx, dy) = ((x - cx) * sx, (y - cy) * sy);
            if dx >= e || dy >= e { return true; }
            (e - dx).hypot(e - dy) <= e - AA
        })
    })
}

/// `rect` (x, y, w, h) magnified `k` times from `r_origin` to `origin`.
pub(in crate::runtime) fn scale_about(rect: [f32; 4], origin: [f32; 2], r_origin: [f32; 2], k: f32) -> [f32; 4] {
    [origin[0] + (rect[0] - r_origin[0]) * k, origin[1] + (rect[1] - r_origin[1]) * k, rect[2] * k, rect[3] * k]
}

/// A glyph instance drawn `k` times its rasterized size about `origin`. An alpha glyph keeps
/// its atlas footprint in `uv.zw`, so the shader samples it filtered.
pub(in crate::runtime) fn zoom_glyph(mut g: Instance, origin: [f32; 2], r_origin: [f32; 2], k: f32) -> Instance {
    if k == 1.0 && origin == r_origin { return g; }
    if g.params[1] == KIND_GLYPH && g.radii[3] > 0.0 {
        // An outline glyph (`text::Outline`) magnifies its pen and pixel instead of its mask.
        g.radii = [origin[0] + (g.radii[0] - r_origin[0]) * k, origin[1] + (g.radii[1] - r_origin[1]) * k, g.radii[2], g.radii[3] * k];
    } else if g.params[1] == KIND_GLYPH && g.uv[2] == 0.0 {
        // A subpixel mask's footprint is three texels a pixel wide.
        (g.uv[2], g.uv[3]) = (g.rect[2] * if g.radii[0] > 0.5 { 3.0 } else { 1.0 }, g.rect[3]);
    }
    g.rect = [
        origin[0] + (g.rect[0] - r_origin[0]) * k,
        origin[1] + (g.rect[1] - r_origin[1]) * k,
        g.rect[2] * k,
        g.rect[3] * k,
    ];
    g
}

/// Base `KIND_IMAGE` flags for a placed atlas image (`IMAGE_FLAG_PREMULTIPLIED` and
/// `IMAGE_FLAG_DISPLAY_P3`).
#[inline]
pub(in crate::runtime) fn placed_image_flags(image: &crate::pixels::Placed) -> u32 {
    let mut flags = if image.premultiplied { crate::render::shader_consts::IMAGE_FLAG_PREMULTIPLIED } else { 0 };
    if image.gamut == crate::ColorGamut::DisplayP3 {
        flags |= crate::render::shader_consts::IMAGE_FLAG_DISPLAY_P3;
    }
    flags
}

/// A text glyph's instance: alpha-atlas coverage tinted by `fill`, or a colour glyph's image
/// at `fill`'s alpha. None when the image atlas can't place it.
pub(in crate::runtime) fn glyph_or_image(q: &GlyphQuad, text: &TextSystem, images: &mut crate::pixels::ImageAtlas, fill: [f32; 4], clip: [f32; 4], fade: [f32; 4]) -> Option<Instance> {
    if q.color == 0 {
        let mut g = glyph(q, fill, clip, fade);
        g.params[3] = text.coverage_exponent(fill);
        return Some(g);
    }
    let image = images.place(text.color_glyph_opt(q.color)?, [q.rect[2], q.rect[3]])?;
    Some(Instance {
        rect: q.rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, fill[3]],
        border: [0.0; 4],
        params: [image.page as f32, KIND_IMAGE, placed_image_flags(&image) as f32, 1.0],
        uv: image.rect.map(|v| v as f32),
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    })
}

pub(in crate::runtime) fn rect_inst(rect: [f32; 4], fill: [f32; 4], radius: f32, clip: [f32; 4], fade: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [radius; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

/// Whether the box `r` (`[x0, y0, x1, y1]` in physical pixels) has positive area and strictly
/// overlaps the intersection of `clip` and `vp`.
#[inline]
pub(in crate::runtime) fn box_reaches_clip(r: [f32; 4], clip: [f32; 4], vp: [f32; 4]) -> bool {
    let x0 = clip[0].max(vp[0]);
    let y0 = clip[1].max(vp[1]);
    let x1 = clip[2].min(vp[2]);
    let y1 = clip[3].min(vp[3]);
    r[2] > r[0] && r[3] > r[1] && x1 > x0 && y1 > y0 && r[2] > x0 && r[0] < x1 && r[3] > y0 && r[1] < y1
}

/// A misspelled word's marker: Chromium's red, on macOS a row of dots and elsewhere a wavy line.
/// (Linear light: #FF3B30 on macOS, #FF0000 elsewhere.)
pub(in crate::runtime) const SPELLING: Color = if cfg!(target_os = "macos") { Color { r: 1.0, g: 0.0437, b: 0.0296, a: 1.0 } } else { Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 } };

/// One analytic 1-quad styled text-decoration line (`KIND_DASHED`, `uv.w > 0.5`).
pub(in crate::runtime) fn deco_line_inst(
    rect: [f32; 4],
    fill: [f32; 4],
    pat: crate::text::DecoPattern,
    clip: [f32; 4],
    fade: [f32; 4],
) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [pat.thickness, KIND_DASHED, 0.0, 1.0],
        uv: [pat.period, pat.aux, pat.phase, pat.mode],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

/// The spelling marker from device x `x0` to `x1`, its top at `y`, `k` device px a point: on
/// macOS 3 pt dots every 4 pt, elsewhere Chromium's 1 pt line waving 2 pt down and back every 6 pt.
/// Emits a single analytic SDF `KIND_DASHED` quad per word segment.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_spelling_marker(out: &mut Vec<Instance>, x0: f32, x1: f32, y: f32, k: f32, color: [f32; 4], clip: [f32; 4], fade: [f32; 4]) {
    if x1 <= x0 || k <= 0.0 {
        return;
    }
    if cfg!(target_os = "macos") {
        let (d, step) = (3.0 * k, 4.0 * k);
        let count = ((x1 - x0 - d) / step).floor().max(0.0) as usize + 1;
        let span = (count - 1) as f32 * step + d;
        let x = x0 + ((x1 - x0) - span) * 0.5;
        let pat = crate::text::DecoPattern { mode: crate::text::DecoPattern::DOTTED, thickness: d, period: step, aux: 0.0, phase: (step - d) * 0.5 };
        out.push(deco_line_inst([x, y, span, d], color, pat, clip, fade));
        return;
    }
    let t = k.max(1.0).round();
    let start = x0.round();
    let w = (x1.round() - start).max(0.0);
    if w <= 0.0 {
        return;
    }
    let pat = crate::text::DecoPattern { mode: crate::text::DecoPattern::WAVY, thickness: t, period: (6.0 * k).max(1.0), aux: k, phase: 0.0 };
    out.push(deco_line_inst([start, y.round(), w, 2.0 * k + t], color, pat, clip, fade));
}
