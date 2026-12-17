//! Block backgrounds, line fills, span/link decorations, highlights, and inline pill icons/images
//! for [`Runtime::frame_snapshot`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::{RunDeco, emit_layout_runs};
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

#[allow(clippy::too_many_arguments)]
fn emit_snapshot_inline_icon(
    rec: &mut SnapshotRecorder,
    element_index: Option<usize>,
    icon: &'static crate::text::Icon,
    kind: crate::text::IconKind,
    rect_px: [f32; 4],
    fg: Color,
    icon_o: f32,
    inv_s: f32,
) {
    let tint = (kind != crate::text::IconKind::Color).then(|| scale_color_alpha(fg, icon_o));
    let wrap_a = tint.is_none() && icon_o < 0.9999;
    if wrap_a {
        rec.push(PaintCommand::PushOpacityGroup(icon_o.clamp(0.0, 1.0)));
    }
    rec.push(PaintCommand::icon(rune_runtime::runtime::paint::build::snapshot::types::PaintIconFields {
        element_index,
        rect: xywh_pt(rect_px, inv_s),
        name: std::borrow::Cow::Borrowed(icon.name),
        svg: std::borrow::Cow::Borrowed(icon.body),
        view_box: icon_view_box(icon),
        tint,
        rotation: 0.0,
    }));
    if wrap_a {
        rec.push(PaintCommand::Pop);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_snapshot_inline_image(
    rec: &mut SnapshotRecorder,
    element_index: Option<usize>,
    pixels: &crate::pixels::Pixels,
    at: [f32; 2],
    drawn: [f32; 2],
    o: f32,
    inv_s: f32,
    shown: [f32; 2],
    shown_x: [f32; 2],
) {
    let (w, h) = pixels.size();
    let rect = inline_fit_rect(at, drawn, [w as f32, h as f32]);
    let vis = shown_x[1] > shown_x[0] && shown[1] > shown[0]
        && rect[2] > 0.0 && rect[3] > 0.0
        && rect[0] + rect[2] > shown_x[0] && rect[0] < shown_x[1]
        && rect[1] + rect[3] > shown[0] && rect[1] < shown[1];
    if o <= 0.0005 {
        return;
    }
    if vis && let Some((size_px, rgba8)) = pixels_to_rgba_arc(pixels) {
        let wrap_a = o < 0.9999;
        if wrap_a { rec.push(PaintCommand::PushOpacityGroup(o.clamp(0.0, 1.0))); }
        rec.push(PaintCommand::image(rune_runtime::runtime::paint::build::snapshot::types::PaintImageFields {
            element_index,
            rect: xywh_pt(rect, inv_s),
            size_px,
            rgba8,
            crop: [0.0, 0.0, 1.0, 1.0],
            tint: None,
        }));
        if wrap_a { rec.push(PaintCommand::Pop); }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_marker_run(
    text: &mut crate::text::TextSystem,
    rec: &mut SnapshotRecorder,
    label: &str,
    style: crate::TextStyle,
    fallback_family: &Arc<str>,
    color: Color,
    o: f32,
    s: f32,
    inv_s: f32,
    tk: f32,
    glide: [f32; 2],
    clip: [f32; 4],
    element_index: Option<usize>,
    key: &Option<Arc<str>>,
    line_index: usize,
    origin_x_for_width: impl FnOnce(f32) -> f32,
    baseline_y: f32,
) {
    if scale_color_alpha(color, o).a <= 0.0005 {
        return;
    }
    let layout = text.layout_rich(label, &[], style, s, None);
    let w = layout.full_width();
    let base = layout
        .lines()
        .next()
        .map_or(style.size * 0.8 * s, |l| l.metrics().baseline);
    let mx = origin_x_for_width(w);
    let my = baseline_y - base * tk;
    let m_origin = if tk == 1.0 { [mx.round(), my.round()] } else { [mx, my] };
    let run_origin = [m_origin[0] + glide[0], m_origin[1] + glide[1]];
    let display: Arc<str> = Arc::from(label);
    let family = crate::text::resolved_family_of(&TextLayout::Single(layout.clone()))
        .map(Arc::<str>::from)
        .unwrap_or_else(|| fallback_family.clone());
    let identity = |_: usize, c: Option<Color>| c;
    let no_deco = |_: usize, _: bool| RunDeco::default();
    let no_link = |_: usize| None;
    emit_layout_runs(
        rec,
        &layout,
        0..layout.len(),
        line_index,
        run_origin,
        tk,
        inv_s,
        clip,
        element_index,
        key,
        &display,
        None,
        style,
        &family,
        &family,
        &[],
        color,
        o,
        false,
        false,
        true,
        &identity,
        &no_deco,
        &no_link,
    );
}

impl PaintBuildSnapshotTextDecoCoreExt for RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    fn snapshot_block_and_line_fills(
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
        text_color: Color,
        clip: [f32; 4],
    ) {
        let (has_blocks, has_line_fills, spec_style, rich_style, code_style) = {
            let Some(spec) = self.tree.nodes[i].text() else { return };
            if self.tree.nodes[i].text_layout().is_none() {
                return;
            }
            let has_blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph);
            let has_line_fills = !spec.cold.line_fills.is_empty();
            if !has_blocks && !has_line_fills {
                return;
            }
            (has_blocks, has_line_fills, spec.style, spec.rich_style(), spec.cold.code_block_style)
        };
        if !self.paint.is_snapshot() {
            return;
        }
        if has_blocks {
            use crate::edit::{Block, MAX_LIST_LEVEL};
            type CodeGutterRun = (f32, f32, usize, Vec<(f32, usize, u32)>);
            let mut code_gutter_runs: Vec<CodeGutterRun> = Vec::new();
            let mut markers: Vec<(f32, f32, usize, Block, u32)> = Vec::new();
            {
                let (Some(spec), Some(laid)) =
                    (&self.tree.nodes[i].text(), &self.tree.nodes[i].text_layout())
                else {
                    return;
                };
                let flow = laid.view();
                let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
                let line_h_default = spec_style.line_px() * s * tk;
                let box_w = (x1 - x0).max(flow.full_width() * tk).max(40.0 * s * tk);
                let mut para_idx = 0usize;
                let mut first_line_of_para = true;
                let mut list_counts = [0u32; (MAX_LIST_LEVEL as usize) + 1];
                let mut code_run: Option<CodeGutterRun> = None;
                let mut quote_run: Option<(f32, f32)> = None;
                let mut flush_code = |rec: &mut SnapshotRecorder, run: &mut Option<CodeGutterRun>| {
                    if let Some((top, bot, para_count, nums)) = run.take() {
                        let pad_y = code_style.layout().paint_pad_y_px(s, tk);
                        let bg_top = top - pad_y;
                        let bg_h = (bot - top) + 2.0 * pad_y;
                        let r_px = [x0 + glide[0], bg_top + glide[1], box_w, bg_h];
                        let c = scale_color_alpha(rich_style.code_block_bg, o);
                        if c.a > 0.0005 && r_px[2] > 0.0 && r_px[3] > 0.0 {
                            rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                                element_index: Some(i),
                                key: key.clone(),
                                role: "block_background",
                                shape: rounded_box_pt(r_px, [6.0 * s * tk; 4], inv_s),
                                color: c,
                                text_line_index: None,
                                text_bytes: None, decoration_style: None, composition_target: false,
                            }));
                        }
                        if code_style.has_line_numbers() {
                            code_gutter_runs.push((bg_top, bg_h, para_count, nums));
                        }
                    }
                };
                let flush_quote = |rec: &mut SnapshotRecorder, run: &mut Option<(f32, f32)>| {
                    if let Some((top, bot)) = run.take() {
                        let bar_w = if tk == 1.0 { (3.0 * s).round().max(2.0) } else { (3.0 * s * tk).max(2.0 * tk) };
                        let bar_x = if tk == 1.0 { (origin[0] + 2.0 * s).round() } else { origin[0] + 2.0 * s * tk } + glide[0];
                        let inset_y = if tk == 1.0 { (2.0 * s).round() } else { 2.0 * s * tk };
                        let r_px = [bar_x, top + inset_y + glide[1], bar_w, (bot - top - 2.0 * inset_y).max(4.0 * s * tk)];
                        let c = scale_color_alpha(rich_style.quote_bar, o);
                        if c.a > 0.0005 && r_px[2] > 0.0 && r_px[3] > 0.0 {
                            rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                                element_index: Some(i),
                                key: key.clone(),
                                role: "block_background",
                                shape: rounded_box_pt(r_px, [bar_w * 0.5; 4], inv_s),
                                color: c,
                                text_line_index: None,
                                text_bytes: None, decoration_style: None, composition_target: false,
                            }));
                        }
                    }
                };
                let emit_rule = |rec: &mut SnapshotRecorder, top: f32, bot: f32| {
                    let rule_h = if tk == 1.0 { (1.0 * s).round().max(1.0) } else { (1.0 * s * tk).max(1.0 * tk) };
                    let mid_y = (top + bot) * 0.5 - rule_h * 0.5;
                    let ry = if tk == 1.0 { mid_y.round() } else { mid_y };
                    let r_px = [x0 + glide[0], ry + glide[1], box_w, rule_h];
                    let c = scale_color_alpha(rich_style.quote_bar, o);
                    if c.a > 0.0005 && r_px[2] > 0.0 && r_px[3] > 0.0 {
                        rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                            element_index: Some(i),
                            key: key.clone(),
                            role: "block_background",
                            shape: rounded_box_pt(r_px, [rule_h * 0.5; 4], inv_s),
                            color: c,
                            text_line_index: None,
                            text_bytes: None, decoration_style: None, composition_target: false,
                        }));
                    }
                };
                let mut had_lines = false;
                for (line_idx, line) in flow.block_lines(spec_style.line_px() * s).into_iter().enumerate() {
                    had_lines = true;
                    let blk = spec.cold.blocks.get(para_idx).copied().unwrap_or(Block::Paragraph);
                    let is_soft = spec.cold.soft_breaks.binary_search(&(para_idx as u32)).is_ok();
                    let top = origin[1] + line.top * tk;
                    let bot = origin[1] + line.bottom * tk;
                    let baseline = origin[1] + line.baseline * tk;
                    if blk == Block::Code {
                        flush_quote(rec, &mut quote_run);
                        match &mut code_run {
                            Some((_, b, count, nums)) => {
                                *b = bot;
                                if first_line_of_para {
                                    *count += 1;
                                    if code_style.has_line_numbers() {
                                        nums.push((baseline, line_idx, *count as u32));
                                    }
                                }
                            }
                            None => {
                                let mut nums = Vec::new();
                                if first_line_of_para && code_style.has_line_numbers() {
                                    nums.push((baseline, line_idx, 1));
                                }
                                code_run = Some((top, bot, 1, nums));
                            }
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
                        if blk == Block::Rule {
                            emit_rule(rec, top, bot);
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
                                    let indent = (blk.indent_pt(spec_style.size) * s).round();
                                    markers.push((indent, baseline, line_idx, blk, 0));
                                }
                            }
                            Block::Numbered(lvl) => {
                                let l = (lvl.min(MAX_LIST_LEVEL)) as usize;
                                for c in &mut list_counts[l + 1..] {
                                    *c = 0;
                                }
                                if !is_soft {
                                    list_counts[l] += 1;
                                    let indent = (blk.indent_pt(spec_style.size) * s).round();
                                    markers.push((indent, baseline, line_idx, blk, list_counts[l]));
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
                if !had_lines && let Some(&blk) = spec.cold.blocks.first() {
                    let top = origin[1];
                    let bot = top + line_h_default;
                    let baseline = top + spec_style.size * 0.8 * s * tk;
                    match blk {
                        Block::Code => {
                            let nums = if code_style.has_line_numbers() { vec![(baseline, 0, 1)] } else { Vec::new() };
                            code_run = Some((top, bot, 1, nums));
                        }
                        Block::Quote => quote_run = Some((top, bot)),
                        Block::Bullet(_) => {
                            let indent = (blk.indent_pt(spec_style.size) * s).round();
                            markers.push((indent, baseline, 0, blk, 0));
                        }
                        Block::Numbered(_) => {
                            let indent = (blk.indent_pt(spec_style.size) * s).round();
                            markers.push((indent, baseline, 0, blk, 1));
                        }
                        Block::Rule => emit_rule(rec, top, bot),
                        Block::Paragraph | Block::Heading(_) => {}
                    }
                }
                flush_code(rec, &mut code_run);
                flush_quote(rec, &mut quote_run);
            }

            if !code_gutter_runs.is_empty() {
                let mono_family: Arc<str> = Arc::from(
                    self.text
                        .resolved_family(crate::tok::Family::Mono)
                        .as_deref()
                        .unwrap_or(self.text.families().1),
                );
                let num_color = code_style.line_number_color_value().unwrap_or_else(|| {
                    rich_style.marker.unwrap_or_else(|| text_color.alpha(0.5))
                });
                let div_color = code_style.gutter_divider_value().unwrap_or_else(|| {
                    let qb = rich_style.quote_bar;
                    qb.alpha(qb.a * 0.45)
                });
                let dc = scale_color_alpha(div_color, o);
                let num_style = crate::tok::TextStyle { family: crate::tok::Family::Mono, ..spec_style };
                let div_w = if tk == 1.0 { (1.0 * s).round().max(1.0) } else { (1.0 * s * tk).max(1.0 * tk) };
                let cull_pad = spec_style.line_px() * 2.0 * s * tk;
                if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    for (bg_top, bg_h, para_count, nums) in code_gutter_runs {
                        let digits = crate::text::code_digits_for_count(para_count);
                        let geom = code_style.layout().line_geometry(spec_style.size, s, digits);
                        if let Some(div_x_px) = geom.divider_x && dc.a > 0.0005 && bg_h > 0.0 {
                            let dx = origin[0] + div_x_px * tk;
                            let dx = if tk == 1.0 { dx.round() } else { dx };
                            rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                                element_index: Some(i),
                                key: key.clone(),
                                role: "block_background",
                                shape: rounded_box_pt([dx + glide[0], bg_top + glide[1], div_w, bg_h], [0.0; 4], inv_s),
                                color: dc,
                                text_line_index: None,
                                text_bytes: None, decoration_style: None, composition_target: false,
                            }));
                        }
                        for (baseline_y, line_idx, num) in nums {
                            if baseline_y + glide[1] + cull_pad < clip[1] || baseline_y + glide[1] - cull_pad > clip[3] {
                                continue;
                            }
                            let mut label_buf = [0u8; 12];
                            let label = helpers::fmt_u32_label(&mut label_buf, num, false);
                            emit_marker_run(
                                &mut self.text,
                                rec,
                                label,
                                num_style,
                                &mono_family,
                                num_color,
                                o,
                                s,
                                inv_s,
                                tk,
                                glide,
                                clip,
                                Some(i),
                                key,
                                line_idx,
                                |nw| origin[0] + (geom.number_right_x - nw) * tk,
                                baseline_y,
                            );
                        }
                    }
                }
            }

            if !markers.is_empty() {
                let base_family: Arc<str> = Arc::from(
                    self.text
                        .resolved_family(spec_style.family)
                        .as_deref()
                        .unwrap_or(self.text.families().0),
                );
                let marker_color = rich_style.marker.unwrap_or_else(|| text_color.alpha(0.68));
                if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    for (indent_px, baseline_y, line_idx, blk, num) in markers {
                        match blk {
                            Block::Bullet(lvl) => {
                                let label = match lvl {
                                    0 => "•",
                                    1 => "◦",
                                    _ => "▪",
                                };
                                let c = if lvl == 1 {
                                    marker_color.alpha(marker_color.a * 0.65)
                                } else {
                                    marker_color
                                };
                                emit_marker_run(
                                    &mut self.text,
                                    rec,
                                    label,
                                    spec_style,
                                    &base_family,
                                    c,
                                    o,
                                    s,
                                    inv_s,
                                    tk,
                                    glide,
                                    clip,
                                    Some(i),
                                    key,
                                    line_idx,
                                    |bw| origin[0] + (indent_px - (7.0 * s).round() - bw) * tk,
                                    baseline_y,
                                );
                            }
                            Block::Numbered(_) => {
                                let mut label_buf = [0u8; 12];
                                let label = helpers::fmt_u32_label(&mut label_buf, num, true);
                                emit_marker_run(
                                    &mut self.text,
                                    rec,
                                    label,
                                    spec_style,
                                    &base_family,
                                    marker_color,
                                    o,
                                    s,
                                    inv_s,
                                    tk,
                                    glide,
                                    clip,
                                    Some(i),
                                    key,
                                    line_idx,
                                    |mw| origin[0] + (indent_px - (5.0 * s).round() - mw) * tk,
                                    baseline_y,
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if has_line_fills {
            let (Some(spec), Some(laid)) =
                (&self.tree.nodes[i].text(), &self.tree.nodes[i].text_layout())
            else {
                return;
            };
            let flow = laid.view();
            let elided = self.tree.nodes[i].elided;
            let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
            let drawn = elided.map(|e| e.line_fills(&spec.cold.line_fills));
            let fills = drawn.as_deref().unwrap_or(&spec.cold.line_fills);
            let box_w = (x1 - x0).max(flow.full_width() * tk);
            let line_px = spec_style.line_px() * s;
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
                        rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                            element_index: Some(i),
                            key: key.clone(),
                            role: "line_fill",
                            shape: rounded_box_pt(r_px, [fill.radius * s * tk; 4], inv_s),
                            color: c,
                            text_line_index: None,
                            text_bytes: None, decoration_style: None, composition_target: false,
                        }));
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_text_decorations(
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
        let base_d_origin = if tk == 1.0 { base_rest } else { [0.0, 0.0] };
        let mut meta: Vec<(&'static str, Option<crate::DecorationStyle>)> = Vec::new();
        if !self.collect_text_decorations(i, s, color, base_d_origin, rows, link_fx, Some(&mut meta)) {
            return;
        }
        let n = &self.tree.nodes[i];
        let Some(spec) = n.text() else { return };
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        let node_time = if reveal.is_some() { self.scene.store().node_time(n.id) } else { 0.0 };
        let mut order: Vec<usize> = (0..self.paint.deco_scratch.len()).collect();
        if Self::deco_needs_sort(spec) {
            let decos = &self.paint.deco_scratch;
            rune_core::sort::sort_by_u64_key_stable(&mut order, |&idx| {
                u64::from(Self::deco_sort_key(&decos[idx]))
            });
        }
        let pill_fg_default = spec.cold.pill_colors.and_then(|(_, fg)| fg).unwrap_or(color);
        let unelided_display = n.elided.is_none().then(|| spec.display_str(n.input.as_deref()));

        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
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
                let (role, decoration_style) = meta
                    .get(idx)
                    .copied()
                    .unwrap_or(("span_background", None));
                if fc.a > 0.0005 {
                    let (raw_s, raw_e) = (d.start_byte as usize, (d.end_byte as usize).max(d.start_byte as usize));
                    let text_bytes = unelided_display.map_or(raw_s..raw_e, |s| super::clamp_utf8_range(s, raw_s, raw_e));
                    rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                        element_index: Some(i),
                        key: key.clone(),
                        role,
                        shape,
                        color: fc,
                        text_line_index: Some(d.line_index as usize),
                        text_bytes: Some(text_bytes),
                        decoration_style,
                        composition_target: false,
                    }));
                }
                if let Some((rc, rw)) = d.ring {
                    let bc = scale_color_alpha(rc, o * alpha);
                    if rw > 0.0 && bc.a > 0.0005 {
                        let widths = d
                            .ring_sides
                            .map_or([rw * tk * inv_s; 4], |sides| sides.map(|w| w * tk * inv_s));
                        rec.push(PaintCommand::border(rune_runtime::runtime::paint::build::snapshot::types::PaintBorderFields {
                            element_index: Some(i),
                            shape,
                            widths,
                            color: bc,
                            dash: None,
                        }));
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
            let kind = crate::runtime::hooks::icon_kind(&mut self.text, pi.icon);
            let icon_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(pi.start, node_time));
            if icon_o > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                emit_snapshot_inline_icon(rec, Some(i), pi.icon, kind, [at[0], at[1], drawn, drawn], fg, icon_o, inv_s);
            }
        }
        self.paint.pill_icons_scratch.clear();

        // Inline pill images.
        let mut pill_images = std::mem::take(&mut self.paint.pill_images_scratch);
        for (pixels, px, at, img_byte) in pill_images.drain(..) {
            let at = [
                base_rest[0] + (at[0] - base_d_origin[0]) * tk + glide[0],
                base_rest[1] + (at[1] - base_d_origin[1]) * tk + glide[1],
            ];
            let drawn = px * tk;
            let img_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(img_byte, node_time));
            if img_o > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                emit_snapshot_inline_image(rec, Some(i), &pixels, at, [drawn, drawn], img_o, inv_s, shown, shown_x);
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
            if let Some(pixels) = &b.image {
                let bare_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(pill.start, node_time));
                if bare_o > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    emit_snapshot_inline_image(rec, Some(i), pixels, at, drawn, bare_o, inv_s, shown, shown_x);
                }
                continue;
            }
            let Some(icon) = pill.icon else { continue };
            let fg = pill.fg.unwrap_or(color);
            if drawn[0] <= 1e-4 { continue; }
            let kind = crate::runtime::hooks::icon_kind(&mut self.text, icon);
            let icon_o = o * reveal.map_or(1.0, |fade_rev| fade_rev.alpha(pill.start, node_time));
            if icon_o > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                emit_snapshot_inline_icon(rec, Some(i), icon, kind, [at[0], at[1], drawn[0], drawn[0]], fg, icon_o, inv_s);
            }
        }
        self.paint.bare_all_scratch.clear();
    }

    /// Emits shaped text runs, keycap fills, keycap text runs, and keycap icons for a tooltip's
    /// laid-out rows in [`Runtime::frame_snapshot`] without rasterizing into any atlas.
    #[allow(clippy::too_many_arguments)]
    fn snapshot_tooltip_rows(
        &mut self,
        rows: &[crate::runtime::input::help::draw::TipRow],
        full: [f32; 4],
        pivot: [f32; 2],
        wrap: f32,
        k: f32,
        alpha: f32,
        s: f32,
        look: &crate::HelpLook,
    ) {
        use crate::runtime::input::help::draw::TipCap;
        if self.paint.fast.get().is_none_or(|fast| fast.snapshot.is_none()) || alpha <= 0.0005 { return; }
        let (inv_s, [pad_x, pad_y], key) = (inv_scale(s), look.padding, look.key);
        let at_k = |p: [f32; 2]| [pivot[0] + (p[0] - pivot[0]) * k, pivot[1] + (p[1] - pivot[1]) * k];
        let rect_k = |r: [f32; 4]| { let [x, y] = at_k([r[0], r[1]]); [x, y, r[2] * k, r[3] * k] };
        let words_fb: Arc<str> = Arc::from(self.text.resolved_family(look.font.family).as_deref().unwrap_or(self.text.families().0));
        let key_fb: Arc<str> = Arc::from(self.text.resolved_family(key.font.family).as_deref().unwrap_or(self.text.families().0));
        let emit_text = |rec: &mut SnapshotRecorder, layout: &std::rc::Rc<crate::text::BrokenParagraph>, text: &Arc<str>, line_base: usize, origin: [f32; 2], style: crate::TextStyle, fb: &Arc<str>, ink: Color| {
            let fam = crate::text::resolved_family_of(&TextLayout::Single(layout.clone())).map(Arc::<str>::from).unwrap_or_else(|| fb.clone());
            let start = rec.commands.len();
            emit_layout_runs(
                rec, layout, 0..layout.len(), line_base, origin, k, inv_s, NO_CLIP,
                None, &None, text, None, style, &fam, &fam, &[], ink, alpha,
                false, false, false, &|_: usize, c: Option<Color>| c, &|_: usize, _: bool| RunDeco::default(), &|_: usize| None,
            );
            if (k - 1.0).abs() > 1e-4 {
                for cmd in &mut rec.commands[start..] {
                    if let PaintCommand::Text(run) = cmd { run.style.size *= k; }
                }
            }
        };
        let (mut top, rtl, mut row_line) = (full[1] + pad_y * s, crate::labels::rtl(), 0usize);
        for row in rows {
            let mut at = full[0] + pad_x * s;
            let words_at = if rtl { full[0] + full[2] - pad_x * s - row.tw * s } else { at };
            if !row.words_text.is_empty() {
                if scale_color_alpha(look.ink, alpha).a > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    let shift = if row.layout.is_rtl() { (wrap - row.keys_w).max(1.0) * s - row.layout.full_width() } else { 0.0 };
                    let origin = at_k([words_at - shift, top + ((row.ch - row.th) * 0.5 * s).round()]);
                    emit_text(rec, &row.layout, &row.words_text, row_line, origin, look.font, &words_fb, look.ink);
                }
                row_line += row.layout.len().max(1);
                if !rtl { at += (row.tw + key.lead) * s; }
            }
            if rtl { at = words_at - row.keys_w * s; }
            for cap_item in &row.caps {
                let cw = cap_item.width();
                let cap = [at, top + ((row.ch - key.height) * 0.5 * s).round(), cw * s, key.height * s].map(|v| v.round());
                let (cap_r, cap_fill) = (rect_k(cap), scale_color_alpha(key.fill, alpha));
                if cap_r[2] > 0.0 && cap_r[3] > 0.0 && cap_fill.a > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                        element_index: None, key: None, role: "tooltip_keycap",
                        shape: rounded_box_pt(cap_r, [key.radius * s * k; 4], inv_s),
                        color: cap_fill, text_line_index: None, text_bytes: None, decoration_style: None, composition_target: false,
                    }));
                }
                match cap_item {
                    TipCap::Text(label, layout, _) => {
                        if !label.is_empty() && scale_color_alpha(key.ink, alpha).a > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                            let origin = [cap[0] + ((cap[2] - layout.full_width()) * 0.5).round(), cap[1] + ((cap[3] - layout.height()) * 0.5).round()];
                            emit_text(rec, layout, label, 0, at_k(origin), key.font, &key_fb, key.ink);
                        }
                    }
                    TipCap::Icon { icon, size, .. } => {
                        let (exact, drawn, icon_o) = (*size * s, *size * s * k, (key.ink.a * alpha).clamp(0.0, 1.0));
                        if exact > 1e-4 && drawn > 1e-4 && icon_o > 0.0005 {
                            let pos = at_k([cap[0] + ((cap[2] - exact) * 0.5).round(), cap[1] + ((cap[3] - exact) * 0.5).round()]);
                            let kind = crate::runtime::hooks::icon_kind(&mut self.text, icon);
                            if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                                emit_snapshot_inline_icon(rec, None, icon, kind, [pos[0], pos[1], drawn, drawn], Color { a: 1.0, ..key.ink }, icon_o, inv_s);
                            }
                        }
                    }
                }
                at += (cw + key.gap) * s;
            }
            top += (row.ch + look.row_gap) * s;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotTextDecoCoreExt {
    fn snapshot_block_and_line_fills(&mut self, i: usize, key: &Option<Arc<str>>, x0: f32, x1: f32, origin: [f32; 2], glide: [f32; 2], s: f32, inv_s: f32, tk: f32, o: f32, text_color: Color, clip: [f32; 4]);
    fn snapshot_text_decorations(&mut self, i: usize, key: &Option<Arc<str>>, s: f32, inv_s: f32, o: f32, color: Color, tk: f32, base_rest: [f32; 2], glide: [f32; 2], clip: [f32; 4], shown: [f32; 2], shown_x: [f32; 2], rows: &std::ops::Range<f32>, link_fx: &selection::links::LinkFx);
    fn snapshot_tooltip_rows(&mut self, rows: &[crate::runtime::input::help::draw::TipRow], full: [f32; 4], pivot: [f32; 2], wrap: f32, k: f32, alpha: f32, s: f32, look: &crate::HelpLook);
}
