//! Outlined per-paragraph placement and pass-scoped inline-attribute scratch for `layout.rs`.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::rc::Rc;

use crate::layout::{id, indent, line_break};
use crate::{
    Alignment, Block, BrokenParagraph, CodeBlockLayout, Flow, HangingIndent, Keep, LineLayout,
    LineWidgetRun, PillChip, PlacedLineWidget, Span, SpanBoxRun, SpanStyle, TextDir, TextInput,
    TextSystem,
};

use super::super::fallback_retain::{self, PrimaryFace};
use super::super::flow;
use super::super::keying::{CodeRunCursor, Found};
use super::super::lazy::{self, AsciiLine};
use super::super::types::{
    Paragraph, ParagraphLayout, Top2Width, no_wrap_ranges_in, pills_in, span_boxes_in,
    span_styles_in, spans_in, take_paragraph_vec,
};
use super::super::with_isolates;
use super::defer_rebreak;
use super::rebreak_reuse::{self, FreshRowReuse, RebreakReuseCache, RebreakSource};

/// Pass-scoped scratch buffers reused across paragraphs inside one `lay_out_paragraphs` call via
/// `clear()` (no `thread_local!`; `TextSystem` lives outside `paragraphs/`).
#[derive(Default)]
struct ParagraphPlaceScratch {
    spans: Vec<Span>, pills: Vec<PillChip>, span_boxes: Vec<SpanBoxRun>,
    no_wrap: Vec<(u32, u32)>, span_styles: Vec<SpanStyle>,
}

impl ParagraphPlaceScratch {
    fn clear_and_fill(&mut self, spec: &TextInput<'_>, layout_spans: &[Span], layout_disjoint: bool, (a, b): (usize, usize), isolates: &[(u32, u32)]) {
        self.spans.clear();
        if !layout_spans.is_empty() { self.spans.extend(spans_in(layout_spans, a, b, isolates, layout_disjoint)); }
        self.pills.clear();
        if !spec.pills.is_empty() { self.pills.extend(pills_in(spec.pills, a, b, isolates)); }
        self.span_boxes.clear();
        if !spec.span_boxes.is_empty() { self.span_boxes.extend(span_boxes_in(spec.span_boxes, a, b, isolates)); }
        self.no_wrap.clear();
        if !spec.no_wrap_ranges.is_empty() { self.no_wrap.extend(no_wrap_ranges_in(spec.no_wrap_ranges, a, b, isolates)); }
        self.span_styles.clear();
        if !spec.span_styles.is_empty() { self.span_styles.extend(span_styles_in(spec.span_styles, a, b, isolates)); }
    }
}

/// Immutable per-pass inputs read by [`ParagraphPlacer::place_one`].
pub(super) struct PlaceCtx<'a, 'b> {
    pub(super) spec: &'a TextInput<'b>, pub(super) layout_spans: &'a [Span], pub(super) trimmed_ll: &'a [LineLayout],
    pub(super) active_blocks: &'a [Block], pub(super) sorted_widgets: &'a [LineWidgetRun], pub(super) other: Option<&'a ParagraphLayout>,
    pub(super) primary_face: Option<PrimaryFace>, pub(super) scale: f32, pub(super) max_width: Option<f32>,
    pub(super) align: Alignment, pub(super) line: f32, pub(super) code_vgap: f64, pub(super) epoch_start: u64,
    pub(super) n: usize, pub(super) old_len: usize, pub(super) before: usize, pub(super) after: usize,
    pub(super) layout_disjoint: bool, pub(super) no_pills_or_blocks: bool, pub(super) can_defer: bool,
    pub(super) can_fw_now: bool, pub(super) rebreak: bool, pub(super) rebreak_first: bool,
    pub(super) pretty: bool, pub(super) pretty_active: bool, pub(super) can_share_blank: bool,
    pub(super) prev_primary_matches: bool,
}

/// Mutable placement accumulator driving all four `place_one` sites inside `lay_out_paragraphs`.
pub(super) struct ParagraphPlacer<'a, 'b> {
    ctx: PlaceCtx<'a, 'b>, code_runs: CodeRunCursor<'a>, scratch: ParagraphPlaceScratch,
    rebreak_reuse: RebreakReuseCache, fresh_reuse: FreshRowReuse,
    shared_blank: Option<(Rc<BrokenParagraph>, f32, [f32; 2])>, w_cursor: usize, line_offset: u32,
    pub(super) paragraphs: Vec<Paragraph>, pub(super) placed_widgets: Vec<PlacedLineWidget>,
    pub(super) width_top2: Top2Width, pub(super) full_width_top2: Top2Width,
    pub(super) waiting: usize, pub(super) has_fixed_wrap_runs: bool, pub(super) y: f64,
    pub(super) exact_int_y: bool, pub(super) unclean_shaped: u32, pub(super) shaped_bytes: usize,
    pub(super) shaped_count: usize, pub(super) has_shaped_blank: bool,
}

impl<'a, 'b> ParagraphPlacer<'a, 'b> {
    pub(super) fn new(ctx: PlaceCtx<'a, 'b>, init_cap: usize, fresh_reuse: FreshRowReuse) -> Self {
        let code_runs = CodeRunCursor::new(ctx.active_blocks);
        let placed_widgets = Vec::with_capacity(ctx.sorted_widgets.len());
        let exact_int_y = ctx.code_vgap == 0.0 && ctx.sorted_widgets.is_empty();
        Self {
            ctx, code_runs, scratch: ParagraphPlaceScratch::default(),
            rebreak_reuse: RebreakReuseCache::default(), fresh_reuse, shared_blank: None,
            w_cursor: 0, line_offset: 0, paragraphs: take_paragraph_vec(init_cap), placed_widgets,
            width_top2: Top2Width::default(), full_width_top2: Top2Width::default(),
            waiting: 0, has_fixed_wrap_runs: false, y: 0.0, exact_int_y,
            unclean_shaped: 0, shaped_bytes: 0, shaped_count: 0, has_shaped_blank: false,
        }
    }

    /// Places one waiting, reused, re-broken, or freshly shaped paragraph record.
    #[inline(never)]
    pub(super) fn place_one(&mut self, ts: &mut TextSystem, ascii: &mut Option<Option<Rc<AsciiLine>>>, source: &mut RebreakSource<'_>, f: Found, kept_idx: Option<usize>) {
        let (a, b, flow, key, isolates, run) = f;
        let ctx = &self.ctx;
        let (spec, content, style) = (ctx.spec, ctx.spec.content, ctx.spec.style);
        let k = self.paragraphs.len();
        let block = ctx.active_blocks.get(k).copied().unwrap_or(Block::Paragraph);
        let is_code = block == Block::Code;
        let is_first_code = is_code && (k == 0 || ctx.active_blocks.get(k - 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
        let is_last_code = is_code && (k + 1 >= ctx.n || ctx.active_blocks.get(k + 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
        if is_first_code && ctx.code_vgap > 0.0 { self.y += ctx.code_vgap; }
        let code_digits = if is_code && spec.code_block.line_numbers { self.code_runs.digits_at(k) } else { 0 };
        let para_code = if is_code { spec.code_block.with_digits(code_digits) } else { CodeBlockLayout::DEFAULT };
        let pad = block.pad_px_with(style.size, ctx.scale, para_code, code_digits);
        let blocks: &[Block] = if block == Block::Paragraph { &[] } else { std::slice::from_ref(&block) };
        // A waiting record kept at the same width stays as it was; a run found here waits.
        let wait = match (kept_idx.map(|oi| &source.old_slice()[oi]), run) {
            (Some(o), _) if !o.is_shaped() && ctx.can_defer && (!o.is_fixed_wrap() || ctx.can_fw_now) => ascii
                .get_or_insert_with(|| ts.ascii_line_with(style, ctx.scale, spec.wrap_anywhere, spec.element_features).filter(|m| !spec.by_line || m.fixed_pitch))
                .as_deref()
                .map(|m| (m.height, o.height, o.widths, o.lines, o.layout.clone(), o.is_run(), o.is_fixed_wrap())),
            (None, Some(r)) => ascii
                .get_or_insert_with(|| ts.ascii_line_with(style, ctx.scale, spec.wrap_anywhere, spec.element_features).filter(|m| !spec.by_line || m.fixed_pitch))
                .as_deref()
                .map(|m| (m.height, r.height, r.widths, r.lines, m.empty.clone(), true, r.fixed_wrap)),
            _ => None,
        };
        if let Some((line_h, height, widths, lines, layout, is_run, fixed_wrap)) = wait {
            self.waiting += 1;
            self.has_fixed_wrap_runs |= fixed_wrap;
            self.exact_int_y &= line_h.fract() == 0.0 && height.fract() == 0.0;
            self.width_top2.push(widths[0]);
            self.full_width_top2.push(widths[1]);
            let para = Paragraph::waiting_record(a, b, self.y, height, widths[0], key, Paragraph::pack_extra(isolates, pad), layout, lines, self.line_offset, flow, is_run).with_waiting_meta(widths[1], fixed_wrap);
            self.line_offset = self.line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
            self.y = lazy::advance_paragraph_y(self.y, &para, Some(line_h));
            self.paragraphs.push(para);
            self.fresh_reuse.clear();
            return;
        }
        let para_indent = if k == 0 { spec.text_indent } else { 0.0 };
        let new_ll = indent::line_layout_at(ctx.trimmed_ll, k);
        let para_ll: &[LineLayout] = if new_ll.is_default() { &[] } else { std::slice::from_ref(&new_ll) };
        let ll_changed = source.prev().zip(kept_idx).is_some_and(|(p, oi)| indent::line_layout_at(&p.line_layouts, oi).hash_bits() != new_ll.hash_bits());
        let indent_changed = source.prev().zip(kept_idx).is_some_and(|(p, oi)| (if oi == 0 { p.text_indent } else { 0.0 }) != para_indent);
        let para_rebreak = ctx.rebreak || (k == 0 && ctx.rebreak_first) || indent_changed || ll_changed;
        // The same paragraph at the other width (the same text, so the same index).
        let twin = ctx.other.and_then(|o| o.paragraphs.get(k)).filter(|o| !ctx.pretty_active && o.key == key && o.is_shaped());
        let kept_idx = kept_idx.filter(|_| !(para_rebreak && ctx.pretty_active));
        let (kept_is_again, reused_exact) = (kept_idx.is_some() && para_rebreak, kept_idx.is_some() && !para_rebreak);
        let has_again = kept_is_again || (kept_idx.is_none() && twin.is_some());
        let kept_base_clean = kept_idx.map(|oi| source.old_slice()[oi].is_base_clean());
        let have_frac = if reused_exact { source.old_slice()[kept_idx.expect("checked Some")].y_frac } else { 0.0 };
        let para_widgets = defer_rebreak::slice_para_widgets(ctx.sorted_widgets, &mut self.w_cursor, content.as_bytes(), a, b);
        let check_plain_shareable = || {
            rebreak_reuse::is_plain_shareable_row(ctx.can_share_blank, spec, ctx.layout_spans, ctx.layout_disjoint, block, para_indent, para_ll, &isolates, para_widgets, a, b)
        };
        let blank_eligible = a == b && flow == Flow::Ltr && check_plain_shareable();
        let again_shared = if kept_is_again {
            Rc::strong_count(&source.old_slice()[kept_idx.expect("checked Some")].layout) > 1
        } else if kept_idx.is_none() {
            twin.is_some_and(|o| Rc::strong_count(&o.layout) > 1)
        } else { false };
        let rebreak_shareable = a < b && !ctx.pretty_active && again_shared && check_plain_shareable();
        let fresh_eligible = self.fresh_reuse.begin_row(a < b && ts.shaped_epoch == ctx.epoch_start && kept_idx.is_none() && !has_again && !para_rebreak, &check_plain_shareable);
        let words = &content[a..b];
        let para_text = |isolates: &[(u32, u32)]| -> Cow<'_, str> {
            if isolates.is_empty() { Cow::Borrowed(words) } else { Cow::Owned(with_isolates(words, isolates)) }
        };
        let mut cached_base_clean: Option<bool> = None;
        let (mut layout, mut height, mut widths) = if has_again {
            if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &self.shared_blank {
                (blank_l.clone(), *blank_h, *blank_w)
            } else if rebreak_shareable
                && let Some((cached_l, cached_h, cached_w, cached_clean)) = self.rebreak_reuse.lookup(
                    key, flow, if kept_is_again { &source.old_slice()[kept_idx.expect("checked Some")].layout } else { &twin.expect("checked Some").layout },
                )
            {
                cached_base_clean = Some(cached_clean);
                (cached_l, cached_h, cached_w)
            } else {
                let mut l = if kept_is_again && a < b && !rebreak_shareable {
                    let oi = kept_idx.expect("checked Some");
                    source.take_unique_layout(oi).unwrap_or_else(|| source.old_slice()[oi].layout.clone())
                } else if kept_is_again {
                    source.old_slice()[kept_idx.expect("checked Some")].layout.clone()
                } else { twin.expect("checked Some").layout.clone() };
                if spec.redacted { l.redacted.set(true); }
                let text = if spec.hanging_indent.reads_text() { para_text(&isolates) } else { Cow::Borrowed("") };
                defer_rebreak::note_shaped_rebreak();
                line_break::rebreak_rc_at_y_with_gaps(&mut ts.engine_scratch, &mut ts.layouts, &mut l, &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, ctx.scale, ctx.max_width, spec.wrap_anywhere, spec.wrap_trailing_spaces, ctx.align, 0.0, &[]);
                id::stamp(&l);
                let (h, w) = (if a == b { l.height().max(ctx.line) } else { l.height() }, [l.width(), l.full_width()]);
                if blank_eligible && l.len() <= 1 { self.shared_blank = Some((l.clone(), h, w)); }
                if rebreak_shareable && (l.len() <= 1 || ((self.y - self.y.floor()) as f32).abs() <= 1e-5) {
                    let src_l = if kept_is_again { &source.old_slice()[kept_idx.expect("checked Some")].layout } else { &twin.expect("checked Some").layout };
                    if Rc::strong_count(src_l) > 1 {
                        let bc = if let Some(kbc) = kept_base_clean && ctx.primary_face.is_some() && ctx.prev_primary_matches {
                            kbc
                        } else {
                            let no_para_overrides = ctx.no_pills_or_blocks && ts.font_state.script_fallbacks.is_empty();
                            ctx.primary_face.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&l, words, pf, no_para_overrides))
                        };
                        cached_base_clean = Some(bc);
                        self.rebreak_reuse.insert(key, flow, src_l, &l, h, w, bc);
                    }
                }
                (l, h, w)
            }
        } else if reused_exact {
            let o = &source.old_slice()[kept_idx.expect("checked Some")];
            if spec.redacted { o.layout.redacted.set(true); }
            if blank_eligible && self.shared_blank.is_none() && o.y_frac == 0.0 {
                self.shared_blank = Some((o.layout.clone(), o.height, o.widths));
            }
            (o.layout.clone(), o.height, o.widths)
        } else if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &self.shared_blank {
            (blank_l.clone(), *blank_h, *blank_w)
        } else if let Some(hit) = fresh_eligible.then(|| self.fresh_reuse.lookup(&self.paragraphs, content, words, key, flow, ctx.epoch_start, self.y)).flatten() {
            cached_base_clean = Some(hit.3);
            (hit.0, hit.1, hit.2)
        } else {
            let text = para_text(&isolates);
            self.scratch.clear_and_fill(spec, ctx.layout_spans, ctx.layout_disjoint, (a, b), &isolates);
            let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
            let para_in = TextInput { shape_key: Some(key), blocks, code_block: para_code, text_indent: para_indent, hanging_indent: spec.hanging_indent, line_layouts: para_ll, pills: &self.scratch.pills, span_boxes: &self.scratch.span_boxes, no_wrap_ranges: &self.scratch.no_wrap, span_styles: &self.scratch.span_styles, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, word_break: spec.word_break, word_spacing: spec.word_spacing, font_width: spec.font_width, font_synthesis: spec.font_synthesis, wrap_anywhere: spec.wrap_anywhere, wrap_trailing_spaces: spec.wrap_trailing_spaces, pretty: ctx.pretty, dir: para_dir, language: spec.language, redacted: spec.redacted, ..TextInput::plain(&text, &self.scratch.spans, style) };
            let prev_hint = if ctx.old_len == ctx.n && ctx.before + 1 + ctx.after == ctx.n && k == ctx.before { source.old_slice().get(k).filter(|p| p.is_shaped()).map(|p| &*p.layout) } else { None };
            let l = ts.layout_input_with_prev(&para_in, ctx.scale, ctx.max_width, ctx.align, Keep::Owned, prev_hint);
            let (h, w) = (if a == b { l.height().max(ctx.line) } else { l.height() }, [l.width(), l.full_width()]);
            if blank_eligible && l.len() <= 1 { self.shared_blank = Some((l.clone(), h, w)); }
            self.fresh_reuse.record(fresh_eligible, k, a, b, key, flow, ts.shaped_epoch, &l, self.y);
            (l, h, w)
        };
        let resolved_widgets = rebreak_reuse::resolve_para_widgets(&layout, para_widgets, &isolates, a, b, ctx.scale);
        let want_frac = if layout.len() > 1 { (self.y - self.y.floor()) as f32 } else { 0.0 };
        if (want_frac - have_frac).abs() > 1e-5 || (!reused_exact && !resolved_widgets.interior_gaps.is_empty()) {
            let old_id = id::of(&layout);
            let text = if spec.hanging_indent.reads_text() { para_text(&isolates) } else { Cow::Borrowed("") };
            line_break::rebreak_rc_at_y_with_gaps(&mut ts.engine_scratch, &mut ts.layouts, &mut layout, &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, ctx.scale, ctx.max_width, spec.wrap_anywhere, spec.wrap_trailing_spaces, ctx.align, f64::from(want_frac), &resolved_widgets.interior_gaps);
            let new_id = id::stamp(&layout);
            if resolved_widgets.interior_gaps.is_empty() && let Some(old_id) = old_id { ts.rebind_incremental_layout_id(old_id, new_id); }
            let base_h = if a == b { layout.height().max(ctx.line) } else { layout.height() };
            (height, widths) = (base_h + resolved_widgets.total_interior_gap as f32, [layout.width(), layout.full_width()]);
        }
        let py = if want_frac != 0.0 { self.y.floor() as f32 } else { self.y.round() as f32 };
        resolved_widgets.place_interior(&layout, py, ctx.scale, &mut self.placed_widgets);
        self.width_top2.push(widths[0]);
        self.full_width_top2.push(widths[1]);
        self.shaped_bytes += b - a;
        self.shaped_count += 1;
        self.has_shaped_blank |= a == b || Rc::strong_count(&layout) > 1;
        let base_clean = if let Some(bc) = cached_base_clean {
            bc
        } else if let Some(kbc) = kept_base_clean && ctx.primary_face.is_some() && ctx.prev_primary_matches {
            kbc
        } else {
            let no_para_overrides = ctx.no_pills_or_blocks && ts.font_state.script_fallbacks.is_empty() && isolates.is_empty()
                && (ctx.layout_spans.is_empty() || spans_in(ctx.layout_spans, a, b, &[], ctx.layout_disjoint).next().is_none());
            ctx.primary_face.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&layout, words, pf, no_para_overrides))
        };
        if !base_clean { self.unclean_shaped = self.unclean_shaped.saturating_add(1); }
        let para = Paragraph::shaped_record(a, b, py, want_frac, height, widths, key, Paragraph::pack_extra(isolates, pad), layout, self.line_offset, flow, base_clean);
        self.line_offset = self.line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
        self.y = lazy::advance_paragraph_y(self.y, &para, ascii.as_ref().and_then(|m| m.as_deref()).map(|m| m.height));
        self.exact_int_y &= height.fract() == 0.0 && self.y.fract() == 0.0;
        self.paragraphs.push(para);
        if is_last_code && ctx.code_vgap > 0.0 { self.y += ctx.code_vgap; }
        resolved_widgets.place_trailing(ctx.scale, &mut self.y, &mut self.placed_widgets);
    }
}
