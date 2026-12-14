//! Incremental per-paragraph layout and re-breaking on `TextSystem`.

use super::*;

const MAX_DIRTY_SCRATCH_CAP: usize = 256;

thread_local! {
    static DIRTY_FOUND_SCRATCH: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_dirty_found() -> Vec<Found> {
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default())
        .unwrap_or_default()
}

fn return_dirty_found(mut v: Vec<Found>) {
    v.clear();
    if v.capacity() > MAX_DIRTY_SCRATCH_CAP {
        return;
    }
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = v;
            }
        })
        .ok();
}

pub(crate) fn clear_paragraph_scratch() {
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Vec::new();
            }
        })
        .ok();
}

impl TextSystem {
    /// `spec`'s layout as a text node shows it: a by-paragraph field's paragraphs (`prev` its
    /// last layout, whose unchanged paragraphs it keeps), else one layout.
    #[doc(hidden)]
    pub fn layout_text(
        &mut self,
        spec: &TextInput<'_>,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: Option<&TextLayout>,
    ) -> TextLayout {
        self.layout_text_with_proof(spec, SpanProof::UNCERTIFIED, input, scale, max_width, align, prev)
    }

    /// Like [`Self::layout_text`], binding `spec.spans` directly to `spans` and honoring its
    /// internally-proven [`SpanProof`].
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_text_certified(
        &mut self,
        spec: &TextInput<'_>,
        spans: &CertifiedSpans,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: Option<&TextLayout>,
    ) -> TextLayout {
        let same_slice = std::ptr::eq(spec.spans, spans.as_slice());
        let bound = TextInput {
            spans: spans.as_slice(),
            shape_key: if same_slice { spec.shape_key } else { None },
            ..*spec
        };
        self.layout_text_with_proof(&bound, spans.proof(), input, scale, max_width, align, prev)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_text_with_proof(
        &mut self,
        spec: &TextInput<'_>,
        proof: SpanProof,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: Option<&TextLayout>,
    ) -> TextLayout {
        let effective_proof = if spec.spans.is_empty() { SpanProof::EMPTY } else { proof };
        if !spec.by_paragraph {
            if effective_proof.is_paint_only() {
                let paint_only = TextInput { spans: &[], ..*spec };
                return TextLayout::Single(self.layout_for_spec(&paint_only, scale, max_width, align));
            }
            return TextLayout::Single(self.layout_for_spec(spec, scale, max_width, align));
        }
        let forced = spec.paragraphs_flow();
        let trimmed_ll = crate::layout::indent::trim_line_layouts(spec.line_layouts);
        let has_custom_code = !spec.code_block.is_default() && spec.blocks.contains(&Block::Code);
        // One paragraph and no pills, as most drafts are: one layout in its own direction
        // (keep an empty field with a non-default LineLayout on ParagraphLayout for blank_start caret).
        if !spec.by_line && !has_custom_code && !(spec.content.is_empty() && !trimmed_ll.is_empty()) && spec.pills.is_empty() && spec.span_boxes.is_empty() && spec.inline_boxes.is_empty() && spec.line_widgets.is_empty() && !spec.content.contains('\n') {
            let flow = forced.or_else(|| flow_of(spec.content, &[])).unwrap_or(spec.plaintext_flow());
            let shape = spec.shape_key.map(|k| hash::directed(k, flow.base()));
            let single_spans = if effective_proof.is_paint_only() { &[][..] } else { spec.spans };
            let single = TextInput { spans: single_spans, shape_key: shape, pills: &[], span_boxes: &[], inline_boxes: &[], pretty: false, dir: TextDir::Fixed(flow), ..*spec };
            return TextLayout::Single(self.layout_input(&single, scale, max_width, align, Keep::Cached));
        }
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        let whole = spec.shape_key.unwrap_or_else(|| spec.fresh_shape_key_with_proof(effective_proof, scale));
        let whole = hash::mix_family_features_hash(whole, self.family_features_hash);
        // Lines with no strong character take the element's flow, so it keys the whole too.
        let whole = if forced.unwrap_or(spec.plaintext_flow()) == Flow::Rtl { whole ^ 0x3c6e_f372_fe94_f82b } else { whole };
        let blocks = spec.blocks;
        let indented = blocks.iter().any(|&b| b != Block::Paragraph).then_some(blocks);
        let pretty = spec.by_line && spec.pretty && !input && max_width.is_some() && !matches!(spec.style.family, Family::Mono | Family::SystemMono);
        let pretty_bit = if pretty { 0x7072_6574_7479_0001 } else { 0 };
        let key = hash::mix_line_layouts(hash::mix_code_block(hash::break_key(whole ^ PARAGRAPHS, max_width, align, indented, spec.text_indent, spec.hanging_indent), spec.code_block, indented), trimmed_ll) ^ pretty_bit;
        let g = self.generation;
        if let Some(e) = self.paragraphs.get_mut(&key) {
            e.touch(g);
            let cached = &e.value;
            let want_disjoint = if effective_proof.is_sorted_disjoint() {
                true
            } else if effective_proof != SpanProof::UNCERTIFIED {
                false
            } else {
                span::is_slice_sorted_disjoint(spec.spans)
            };
            let want_proof = SpanProof::from_resolved(cached.span_proof.is_paint_only(), want_disjoint);
            if cached.disjoint_spans == want_disjoint && cached.span_proof == want_proof {
                return TextLayout::Paragraphs(cached.clone());
            }
            let updated = Rc::new(cached.with_span_proof(want_disjoint, want_proof));
            self.paragraphs.replace_value(&key, updated.clone());
            return TextLayout::Paragraphs(updated);
        }
        let same_ll = |p: &ParagraphLayout| crate::layout::indent::same_line_layouts(&p.line_layouts, trimmed_ll);
        // Measuring asks at more than one width: the last text's layout at this one, when it
        // was laid out there too, keeps its paragraphs without breaking them again.
        let prev = match prev {
            Some(TextLayout::Paragraphs(p)) if p.shaped_epoch != self.shaped_epoch => None,
            Some(TextLayout::Paragraphs(p)) if p.max_width == max_width && p.align == align && p.text_indent == spec.text_indent && p.hanging_indent == spec.hanging_indent && p.code_block == spec.code_block && same_ll(p) => Some(p.clone()),
            Some(TextLayout::Paragraphs(p)) => {
                let there = hash::mix_line_layouts(hash::mix_code_block(hash::break_key(p.whole ^ PARAGRAPHS, max_width, align, indented, spec.text_indent, spec.hanging_indent), spec.code_block, indented), trimmed_ll) ^ pretty_bit;
                Some(self.paragraphs.get(&there).map_or_else(|| p.clone(), |e| e.value.clone()))
            }
            _ => None,
        };
        // This text laid out at another width measuring asked for this commit: a paragraph
        // neither keeps is broken again from it rather than shaped twice.
        let other = self.last_paragraphs.clone().filter(|o| o.whole == whole && o.code_block == spec.code_block && (o.max_width != max_width || o.align != align || o.text_indent != spec.text_indent || o.hanging_indent != spec.hanging_indent || !same_ll(o)));
        let built = Rc::new(self.lay_out_paragraphs(spec, effective_proof, input, scale, max_width, align, (whole, key), prev.as_deref(), other.as_deref()));
        if let Some(old_last) = self.last_paragraphs.replace(built.clone())
            && let Ok(old_pl) = Rc::try_unwrap(old_last)
        {
            types::recycle_paragraph_vec(old_pl.paragraphs);
        }
        let cost = built.cache_cost();
        self.paragraphs.insert(key, Entry::new(built.clone(), g, cost, whole));
        TextLayout::Paragraphs(built)
    }

    /// Lays out each of `spec`'s paragraphs, keeping `prev`'s layout of each it still has: those
    /// before an edit and after it. A paragraph is the same when its words, the spans and pills
    /// over them that shape them, its block and its direction are.
    #[allow(clippy::too_many_arguments)]
    fn lay_out_paragraphs(&mut self, spec: &TextInput<'_>, proof: SpanProof, input: bool, scale: f32, max_width: Option<f32>, align: Alignment, (whole, cache_key): (u64, u64), prev: Option<&ParagraphLayout>, other: Option<&ParagraphLayout>) -> ParagraphLayout {
        let (content, style) = (spec.content, spec.style);
        let style_key = {
            let mut h = hash::KeyHasher::default();
            (hash::text_hash("", &[], style, scale, None), spec.wrap_anywhere, spec.element_features, spec.mono_tab_columns, spec.line_height_mode, spec.is_byte_order()).hash(&mut h);
            h.finish()
        };
        // An edit without pills, boxes, indent or non-paragraph blocks keys only the paragraphs it
        // touched: those before it and after it keep their keys (`reuse_keys`), so a keystroke or
        // recolour costs no full scan and never re-defers already-shaped paragraphs.
        let (layout_spans, layout_disjoint, disjoint_spans) = span::resolve_layout_spans(spec.spans, proof);
        let span_proof = SpanProof::from_resolved(layout_spans.is_empty(), disjoint_spans);
        let trimmed_ll = crate::layout::indent::trim_line_layouts(spec.line_layouts);
        let no_pills_or_blocks = trimmed_ll.is_empty() && spec.pills.is_empty() && spec.span_boxes.is_empty() && spec.inline_boxes.is_empty() && spec.line_widgets.is_empty() && spec.no_wrap_ranges.is_empty() && spec.span_styles.is_empty() && spec.text_indent == 0.0 && spec.blocks.iter().all(|&b| b == Block::Paragraph);
        let forced = spec.paragraphs_flow();
        let start_flow = forced.unwrap_or(spec.plaintext_flow());
        let hint = no_pills_or_blocks.then(|| lookup_edit_hint(content)).flatten();
        let bounds = prev
            .filter(|_| no_pills_or_blocks)
            .and_then(|p| reuse_bounds(p, content, hint, &layout_spans, layout_disjoint, style_key, start_flow, &mut self.last_diff));
        let rebreak = prev.is_some_and(|p| p.max_width != max_width || p.align != align || p.hanging_indent != spec.hanging_indent);
        let rebreak_first = prev.is_some_and(|p| p.text_indent != spec.text_indent);
        let can_defer = no_pills_or_blocks && spec.line_height_mode == crate::LineHeightMode::Relative && (!spec.by_line || (matches!(style.family, Family::Mono | Family::SystemMono)
            && align == Alignment::Start && start_flow == Flow::Ltr && forced != Some(Flow::Rtl)));
        if let (Some(prev), Some(bounds)) = (prev.filter(|p| !p.waiting()), bounds)
            && !rebreak
            && !rebreak_first
            && let Some(spliced) = self.try_splice_paragraphs(spec, input, scale, max_width, align, whole, prev, other, bounds, hint, &layout_spans, layout_disjoint, disjoint_spans, span_proof, style_key, forced, start_flow, can_defer)
        {
            return spliced;
        }
        let bytes = content.as_bytes();
        let (mut found, tail_range, tail_delta, entering) = match (prev, bounds) {
            (Some(p), Some(b)) => {
                let ps = &p.paragraphs;
                let mut head = Vec::with_capacity(b.head_len + (ps.len() - b.tail_start) + 4);
                head.extend(ps[..b.head_len].iter().map(|q| {
                    (q.start_byte(), q.end_byte(), q.flow(), q.key, Box::default(), q.is_run().then_some((q.height, q.widths[0], q.lines)))
                }));
                (head, Some(b.tail_start..ps.len()), b.byte_delta, b.entering)
            }
            _ => (Vec::new(), None, 0isize, start_flow),
        };
        let at = found.last().map_or(0, |f| next_line_start(bytes, f.1));
        let tail_first_start = prev
            .zip(tail_range.as_ref())
            .and_then(|(p, r)| (r.start < r.end).then(|| (p.paragraphs[r.start].start_byte() as isize + tail_delta) as usize));
        // A long paste's plain ASCII lines that fit on one line, away from the edit's ends, wait
        // as runs: one record each, at their exact height, for `fill_paragraphs`.
        let edited = tail_first_start.unwrap_or(content.len()).saturating_sub(at);
        // A min-content measure of a text whose lines wait keys an edit's lines into runs too,
        // however few: none of them is shown, and its run held them as one record.
        let measuring = prev.is_some_and(|p| p.waiting()) && max_width == Some(0.0) && !spec.wrap_anywhere;
        let ascii = (can_defer && (measuring || edited > LAZY_MIN && count_newlines(&bytes[at..at + edited]) >= LAZY_MIN))
            .then(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)).flatten()
            .filter(|a| !spec.by_line || a.fixed_pitch);
        // Read-only `by_line` blocks keep only the final line eager (for streaming `stream_height_lag`),
        // deferring all earlier eligible ASCII lines until `fill_visible_by_line` shapes visible rows;
        // editable inputs keep `(EAGER_START, EAGER_END)` because `fill_visible_by_line` skips inputs.
        let (eager_s, eager_e) = if spec.by_line && !input { (0, 1) } else { (EAGER_START, EAGER_END) };
        let runs = ascii.as_deref().map(|m| Runs { ascii: m, max_width, edit: true, eager: (eager_s, eager_e) });
        match tail_first_start {
            Some(t) => {
                let sep = if t >= 2 && bytes.get(t - 2) == Some(&b'\r') { 2 } else { 1 };
                key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, at, t - sep, start_flow, forced, runs, &mut self.line_scan, &mut found);
                // The paragraphs after the edit keep their keys if they start from the direction
                // they were keyed in (a neutral one takes the one before it).
                if found.last().map(|f| f.2) == Some(entering)
                    && let (Some(p), Some(range)) = (prev, tail_range)
                {
                    found.extend(p.paragraphs[range].iter().map(|q| {
                        let s = (q.start_byte() as isize + tail_delta) as usize;
                        let e = (q.end_byte() as isize + tail_delta) as usize;
                        (s, e, q.flow(), q.key, Box::default(), q.is_run().then_some((q.height, q.widths[0], q.lines)))
                    }));
                } else {
                    key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, t, content.len(), start_flow, forced, None, &mut self.line_scan, &mut found);
                }
            }
            None => key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, at, content.len(), start_flow, forced, runs, &mut self.line_scan, &mut found),
        }
        // What the edit left alone: the paragraphs before it, and those after it.
        let old = prev.map_or(&[][..], |p| p.paragraphs.as_slice());
        let n = found.len();
        let before = found.iter().zip(old).take_while(|(f, o)| f.3 == o.key).count();
        let after = found[before..].iter().rev().zip(old[before..].iter().rev()).take_while(|(f, o)| f.3 == o.key).count();
        for superseded in &old[before..old.len().saturating_sub(after)] {
            self.glyph_cache.retire_superseded(&superseded.layout);
        }
        let line = style.line_px() * scale;
        // Each record found with the one the last layout had for it. A waiting one broken at
        // another width is keyed again there: its lines may not all fit any more.
        let mut items: Vec<(Found, Option<(usize, &Paragraph)>)> = Vec::with_capacity(n);
        for (k, f) in found.into_iter().enumerate() {
            let kept = if k < before { Some((k, &old[k])) } else if k >= n - after { let oi = old.len() - (n - k); Some((oi, &old[oi])) } else { None };
            match kept {
                Some((_, o)) if !o.is_shaped() && rebreak => {
                    let m = can_defer.then(|| ascii.clone().or_else(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch))).flatten();
                    let mut again = Vec::new();
                    let from = items.last().map_or(start_flow, |(f, _)| f.2);
                    key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, f.0, f.1, from, forced, m.as_deref().map(|m| Runs { ascii: m, max_width, edit: false, eager: (eager_s, eager_e) }), &mut self.line_scan, &mut again);
                    items.extend(again.into_iter().map(|f| (f, None)));
                }
                _ => items.push((f, kept)),
            }
        }
        let pretty = spec.by_line && spec.pretty && !input;
        let pretty_active = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let mut waiting = 0;
        let item_count = items.len();
        let active_blocks = &spec.blocks[..item_count.min(spec.blocks.len())];
        let code_vgap = f64::from(spec.code_block.margin_y_px(scale) + spec.code_block.layout_pad_y_px(scale));
        // Widgets sharing a line keep their declared order (stable sort); already-sorted input
        // (the common case) borrows `spec.line_widgets` with no copy and no merge scratch.
        let sorted_widgets: Cow<'_, [LineWidgetRun]> = if spec.line_widgets.is_sorted_by_key(|w| w.at) {
            Cow::Borrowed(spec.line_widgets)
        } else {
            let mut v = spec.line_widgets.to_vec();
            v.sort_by_key(|w| w.at);
            Cow::Owned(v)
        };
        let mut placed_widgets: Vec<PlacedLineWidget> = Vec::with_capacity(sorted_widgets.len());
        let mut w_cursor = 0usize;
        let next_starts: Vec<usize> = if sorted_widgets.is_empty() {
            Vec::new()
        } else {
            items.iter().map(|(f, _)| f.0).collect()
        };
        let (mut paragraphs, mut y, mut line_offset) = (types::take_paragraph_vec(item_count), 0.0f64, 0u32);
        let (mut width, mut full_width) = (0.0f32, 0.0f32);
        for (k, ((a, b, flow, key, isolates, run), kept_pair)) in items.into_iter().enumerate() {
            let (kept_idx, kept) = match kept_pair { Some((oi, o)) => (Some(oi), Some(o)), None => (None, None) };
            let block = active_blocks.get(k).copied().unwrap_or(Block::Paragraph);
            let is_code = block == Block::Code;
            let is_first_code = is_code && (k == 0 || active_blocks.get(k - 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
            let is_last_code = is_code && (k + 1 >= item_count || active_blocks.get(k + 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
            if is_first_code && code_vgap > 0.0 {
                y += code_vgap;
            }
            let code_digits = if is_code && spec.code_block.line_numbers { crate::code_run_digits(active_blocks, k) } else { 0 };
            let para_code = if is_code { spec.code_block.with_digits(code_digits) } else { crate::CodeBlockLayout::DEFAULT };
            let pad = block.pad_px_with(style.size, scale, para_code, code_digits);
            let blocks: &[Block] = if block == Block::Paragraph { &[] } else { std::slice::from_ref(&block) };
            // A waiting record kept at the same width stays as it was; a run found here waits.
            let wait = match (kept, run) {
                (Some(o), _) if !o.is_shaped() && can_defer => ascii.clone().or_else(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch))
                    .map(|m| (m.height, o.height, o.widths[0], o.lines, o.layout.clone(), o.is_run())),
                (None, Some((height, w, lines))) => ascii.clone().or_else(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch))
                    .map(|m| (m.height, height, w, lines, m.empty.clone(), true)),
                _ => None,
            };
            if let Some((line_h, height, w, lines, layout, run)) = wait {
                waiting += 1;
                (width, full_width) = (width.max(w), full_width.max(w));
                let para = Paragraph { start: Paragraph::sat_u32(a), end: Paragraph::sat_u32(b), y: y.round() as f32, y_frac: 0.0, height, widths: [w, w], key, extra: Paragraph::pack_extra(isolates, pad), layout, lines, line_offset, flags: Paragraph::pack_flags(flow, false, run) };
                line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
                paragraphs.push(para);
                for _ in 0..lines { y += f64::from(line_h); }
                continue;
            }
            let para_indent = if k == 0 { spec.text_indent } else { 0.0 };
            let new_ll = crate::layout::indent::line_layout_at(trimmed_ll, k);
            let para_ll: &[LineLayout] = if new_ll.is_default() { &[] } else { std::slice::from_ref(&new_ll) };
            let ll_changed = prev.zip(kept_idx).is_some_and(|(p, oi)| {
                crate::layout::indent::line_layout_at(&p.line_layouts, oi).hash_bits() != new_ll.hash_bits()
            });
            let para_rebreak = rebreak || (k == 0 && rebreak_first) || ll_changed;
            // The same paragraph at the other width (the same text, so the same index).
            let twin = other.and_then(|o| o.paragraphs.get(k)).filter(|o| !pretty_active && o.key == key && o.is_shaped());
            let kept = kept.filter(|_| !(para_rebreak && pretty_active));
            // A kept paragraph broken at another width, or this text's own paragraph at the
            // other width measuring asks for, breaks again here rather than shaping anew.
            let again = match kept { Some(o) if para_rebreak => Some(o), Some(_) => None, None => twin };
            let words = &content[a..b];
            let para_text = |isolates: &[(u32, u32)]| -> Cow<'_, str> {
                if isolates.is_empty() { Cow::Borrowed(words) } else { Cow::Owned(with_isolates(words, isolates)) }
            };
            let mut layout = match (kept, again) {
                (_, Some(o)) => {
                    let mut l = o.layout.clone();
                    let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { para_text(&isolates) } else { Cow::Borrowed("") };
                    line_break::rebreak(Rc::make_mut(&mut l), &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, scale, max_width, spec.wrap_anywhere, align);
                    // Re-broken, in place or as a copy: the lines it draws now are new.
                    self.layout_ids.build(&l);
                    l
                }
                (Some(o), None) => o.layout.clone(),
                (None, None) => {
                    let text = para_text(&isolates);
                    let spans: Vec<Span> = spans_in(&layout_spans, a, b, &isolates, layout_disjoint).collect();
                    let pills: Vec<PillChip> = pills_in(spec.pills, a, b, &isolates).collect();
                    let span_boxes: Vec<SpanBoxRun> = span_boxes_in(spec.span_boxes, a, b, &isolates).collect();
                    let no_wrap_ranges: Vec<(u32, u32)> = no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &isolates).collect();
                    let span_styles: Vec<SpanStyle> = span_styles_in(spec.span_styles, a, b, &isolates).collect();
                    let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                    let para_in = TextInput { shape_key: Some(key), blocks, code_block: para_code, text_indent: para_indent, hanging_indent: spec.hanging_indent, line_layouts: para_ll, pills: &pills, span_boxes: &span_boxes, no_wrap_ranges: &no_wrap_ranges, span_styles: &span_styles, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, wrap_anywhere: spec.wrap_anywhere, pretty, dir: para_dir, ..TextInput::plain(&text, &spans, style) };
                    self.layout_input(&para_in, scale, max_width, align, Keep::Owned)
                }
            };
            let para_w_start = w_cursor;
            if !sorted_widgets.is_empty() {
                while w_cursor < sorted_widgets.len() && (sorted_widgets[w_cursor].at as usize) < a {
                    w_cursor += 1;
                }
                let next_a = next_starts.get(k + 1).copied();
                while w_cursor < sorted_widgets.len() {
                    let at = sorted_widgets[w_cursor].at as usize;
                    if next_a.map_or(at <= b, |na| at < na) {
                        w_cursor += 1;
                    } else {
                        break;
                    }
                }
            }
            let para_widgets = &sorted_widgets[para_w_start..w_cursor];
            let reused_exact = matches!((kept, again), (Some(_), None));
            let last_li = layout.len().saturating_sub(1);
            let mut widget_lines: Vec<(usize, LineWidgetRun)> = Vec::new();
            let mut interior_gaps: Vec<(usize, f64)> = Vec::new();
            let mut total_interior_gap = 0.0f64;
            if !para_widgets.is_empty() {
                widget_lines.reserve(para_widgets.len());
                for &w in para_widgets {
                    let li = if a == b || layout.len() <= 1 {
                        last_li
                    } else {
                        let local_shaped = types::shaped(&isolates, (w.at as usize).clamp(a, b) - a);
                        let mut found_li = last_li;
                        for (idx, l) in layout.lines().enumerate() {
                            let r = l.text_range();
                            if r.start <= r.end && local_shaped < r.end {
                                found_li = idx;
                                break;
                            }
                        }
                        found_li
                    };
                    let wh = if w.height.is_finite() && w.height > 0.0 { w.height } else { 0.0 };
                    widget_lines.push((li, LineWidgetRun { height: wh, ..w }));
                    if li < last_li && wh > 0.0 {
                        let gap_px = f64::from(wh) * f64::from(scale);
                        total_interior_gap += gap_px;
                        if let Some(last) = interior_gaps.last_mut().filter(|(prev_li, _)| *prev_li == li) {
                            last.1 += gap_px;
                        } else {
                            interior_gaps.push((li, gap_px));
                        }
                    }
                }
            }
            // A paragraph kept as it was keeps its measures too: touching 2,000 layouts to read
            // them again costs more than the edit.
            let (mut height, mut widths) = match (kept, again) {
                (Some(o), None) => (o.height, o.widths),
                _ => (if a == b { layout.height().max(line) } else { layout.height() }, [layout.width(), layout.full_width()]),
            };
            let want_frac = if layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
            let have_frac = match (kept, again) { (Some(o), None) => o.y_frac, _ => 0.0 };
            if (want_frac - have_frac).abs() > 1e-5 || (!reused_exact && !interior_gaps.is_empty()) {
                let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { para_text(&isolates) } else { Cow::Borrowed("") };
                line_break::rebreak_at_y_with_gaps(Rc::make_mut(&mut layout), &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac), &interior_gaps);
                self.layout_ids.build(&layout);
                let base_h = if a == b { layout.height().max(line) } else { layout.height() };
                (height, widths) = (base_h + total_interior_gap as f32, [layout.width(), layout.full_width()]);
            }
            let py = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
            if !widget_lines.is_empty() {
                let mut prev_li = usize::MAX;
                let mut wy = 0.0f32;
                for &(li, w) in &widget_lines {
                    if li < last_li {
                        if li != prev_li {
                            prev_li = li;
                            wy = py + layout.get(li).map_or(0.0, |l| l.metrics().block_max_coord);
                        }
                        let gh = w.height * scale;
                        placed_widgets.push(PlacedLineWidget { child: w.child, y: wy, height: gh });
                        wy += gh;
                    }
                }
            }
            (width, full_width) = (width.max(widths[0]), full_width.max(widths[1]));
            let para = Paragraph { start: Paragraph::sat_u32(a), end: Paragraph::sat_u32(b), y: py, y_frac: want_frac, height, widths, key, extra: Paragraph::pack_extra(isolates, pad), layout, lines: 1, line_offset, flags: Paragraph::pack_flags(flow, true, false) };
            line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
            paragraphs.push(para);
            y += f64::from(height);
            if is_last_code && code_vgap > 0.0 {
                y += code_vgap;
            }
            if !widget_lines.is_empty() {
                for &(li, w) in &widget_lines {
                    if li == last_li {
                        let gh = w.height * scale;
                        placed_widgets.push(PlacedLineWidget { child: w.child, y: y.round() as f32, height: gh });
                        y += f64::from(gh);
                    }
                }
            }
        }
        let (asc, desc) = self.primary_extents(style.family, style.weight, style.italic).unwrap_or((0.8, 0.2));
        let (asc_px, desc_px) = (asc * style.size * scale, desc.abs() * style.size * scale);
        let newline = 0.25 * (asc_px + desc_px);
        let (qa, qd) = (asc_px.round(), desc_px.round());
        let blank_box = [qa + ((line - (qa + qd)) * 0.5).floor(), asc_px, desc_px];
        // Share layout spans across widths; omit full-doc `Rc<str>` copy when `TextEdit` rev hint is present.
        let keyed = no_pills_or_blocks.then(|| Keyed::new(self.last_paragraphs.as_deref(), content, hint, &layout_spans, layout_disjoint, style_key, start_flow));
        let lazy = (waiting > 0).then(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)).flatten().map(|ascii| Rc::new(Lazy {
            content: keyed.as_ref().and_then(|k| k.content.clone()).unwrap_or_else(|| Rc::from(content)),
            spans: keyed.as_ref().and_then(|k| k.spans.clone()).unwrap_or_else(|| if layout_spans.is_empty() { Rc::from(&[][..]) } else { Rc::from(layout_spans.as_slice()) }),
            disjoint_spans: layout_disjoint,
            style, scale, wrap_anywhere: spec.wrap_anywhere, cache_key, style_key, forced, start_flow, element_features: Box::from(spec.element_features), mono_tab_columns: spec.mono_tab_columns, byte_order: spec.is_byte_order(), ascii,
        }));
        let text_indent_px = line_break::indent_px(spec.text_indent, scale);
        let stored_ll: Box<[LineLayout]> = if trimmed_ll.is_empty() { Box::default() } else { trimmed_ll.iter().map(|ll| ll.normalized()).collect() };
        ParagraphLayout { id: types::ParagraphLayoutId::next(), paragraphs, line_widgets: placed_widgets, width, full_width, height: y as f32, max_width, align, text_indent: spec.text_indent, text_indent_px, hanging_indent: spec.hanging_indent, line_layouts: stored_ll, scale, code_block: spec.code_block, whole, shaped_epoch: self.shaped_epoch, newline, blank_box, disjoint_spans, span_proof, keyed, lazy }
    }

    /// Pooled zero-allocation-per-paragraph splice path for plain-block incremental edits: keys
    /// only the dirty `1..=K` paragraphs into a persistent thread-local scratch `Vec`, splices into
    /// a recycled `Vec<Paragraph>` from the 4-slot pool, retires superseded paragraph layouts into
    /// `GlyphCache`'s 4-slot spare ring, and skips tail `y`/`line_offset` recomputation when the
    /// dirty region's height and visual line count are unchanged.
    #[allow(clippy::too_many_arguments)]
    fn try_splice_paragraphs(
        &mut self, spec: &TextInput<'_>, input: bool, scale: f32, max_width: Option<f32>, align: Alignment, whole: u64,
        prev: &ParagraphLayout, other: Option<&ParagraphLayout>, bounds: ReuseBounds, hint: Option<EditHint>,
        layout_spans: &[Span], layout_disjoint: bool, disjoint_spans: bool, span_proof: SpanProof,
        style_key: u64, forced: Option<Flow>, start_flow: Flow, can_defer: bool,
    ) -> Option<ParagraphLayout> {
        let (content, style) = (spec.content, spec.style);
        let (bytes, ps) = (content.as_bytes(), &prev.paragraphs);
        let (head_len, tail_start, delta) = (bounds.head_len, bounds.tail_start, bounds.byte_delta);
        let at = if head_len == 0 { 0 } else { next_line_start(bytes, ps[head_len - 1].end_byte()) };
        let head_flow = if head_len == 0 { start_flow } else { ps[head_len - 1].flow() };
        let dirty_end = if tail_start < ps.len() {
            let t_new = (ps[tail_start].start_byte() as isize + delta) as usize;
            let sep = if t_new >= 2 && bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
            t_new.checked_sub(sep)?
        } else {
            content.len()
        };
        if dirty_end < at || (can_defer && dirty_end - at > LAZY_MIN && count_newlines(&bytes[at..dirty_end]) >= LAZY_MIN) {
            return None;
        }
        let mut dirty_found = take_dirty_found();
        dirty_found.clear();
        key_paragraphs(spec, layout_spans, style_key, layout_disjoint, at, dirty_end, head_flow, forced, None, &mut self.line_scan, &mut dirty_found);
        if tail_start < ps.len() && dirty_found.last().map_or(head_flow, |f| f.2) != bounds.entering {
            return_dirty_found(dirty_found);
            return None;
        }
        let old_mid = &ps[head_len..tail_start];
        let dirty_len = dirty_found.len();
        let before_mid = dirty_found.iter().zip(old_mid).take_while(|(f, o)| f.3 == o.key).count();
        let after_mid = dirty_found[before_mid..].iter().rev().zip(old_mid[before_mid..].iter().rev()).take_while(|(f, o)| f.3 == o.key).count();
        for superseded in &old_mid[before_mid..old_mid.len().saturating_sub(after_mid)] {
            self.glyph_cache.retire_superseded(&superseded.layout);
        }
        let tail_count = ps.len() - tail_start;
        let mut paragraphs = types::take_paragraph_vec(head_len + dirty_len + tail_count);
        paragraphs.extend_from_slice(&ps[..head_len]);

        let mut y = 0.0f64;
        for p in &ps[..head_len] { y += f64::from(p.height); }
        let mut line_offset = if head_len == 0 { 0u32 } else {
            let last_head = &ps[head_len - 1];
            last_head.line_offset.saturating_add(flow::para_visual_lines(last_head).min(u32::MAX as usize) as u32)
        };
        let (mut prev_tail_y, mut prev_tail_line_offset) = (y, line_offset);
        let (mut old_dirty_w, mut old_dirty_fw) = (0.0f32, 0.0f32);
        for old_p in old_mid {
            prev_tail_y += f64::from(old_p.height);
            prev_tail_line_offset = prev_tail_line_offset.saturating_add(flow::para_visual_lines(old_p).min(u32::MAX as usize) as u32);
            (old_dirty_w, old_dirty_fw) = (old_dirty_w.max(old_p.widths[0]), old_dirty_fw.max(old_p.widths[1]));
        }

        let line = style.line_px() * scale;
        let pretty = spec.by_line && spec.pretty && !input;
        let pretty_active = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let (mut new_dirty_w, mut new_dirty_fw) = (0.0f32, 0.0f32);
        for (idx, &(a, b, flow, key, _, _)) in dirty_found.iter().enumerate() {
            let k = head_len + idx;
            let kept = if idx < before_mid { Some(&old_mid[idx]) } else if idx >= dirty_len - after_mid { Some(&old_mid[old_mid.len() - (dirty_len - idx)]) } else { None };
            let twin = other.and_then(|o| o.paragraphs.get(k)).filter(|o| !pretty_active && o.key == key && o.is_shaped());
            let words = &content[a..b];
            let mut layout = match (kept, twin) {
                (Some(o), _) => o.layout.clone(),
                (None, Some(o)) => {
                    let mut l = o.layout.clone();
                    let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { words } else { "" };
                    line_break::rebreak(Rc::make_mut(&mut l), text, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align);
                    self.layout_ids.build(&l);
                    l
                }
                (None, None) => {
                    let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                    let spans_vec: Vec<Span> = if layout_spans.is_empty() { Vec::new() } else { spans_in(layout_spans, a, b, &[], layout_disjoint).collect() };
                    let para_in = TextInput { shape_key: Some(key), hanging_indent: spec.hanging_indent, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, wrap_anywhere: spec.wrap_anywhere, pretty, dir: para_dir, ..TextInput::plain(words, &spans_vec, style) };
                    self.layout_input(&para_in, scale, max_width, align, Keep::Owned)
                }
            };
            let (mut height, mut widths) = match kept {
                Some(o) => (o.height, o.widths),
                None => (if a == b { layout.height().max(line) } else { layout.height() }, [layout.width(), layout.full_width()]),
            };
            let want_frac = if layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
            if (want_frac - kept.map_or(0.0, |o| o.y_frac)).abs() > 1e-5 {
                let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { words } else { "" };
                line_break::rebreak_at_y(Rc::make_mut(&mut layout), text, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac));
                self.layout_ids.build(&layout);
                (height, widths) = (if a == b { layout.height().max(line) } else { layout.height() }, [layout.width(), layout.full_width()]);
            }
            let py = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
            (new_dirty_w, new_dirty_fw) = (new_dirty_w.max(widths[0]), new_dirty_fw.max(widths[1]));
            let para = Paragraph { start: Paragraph::sat_u32(a), end: Paragraph::sat_u32(b), y: py, y_frac: want_frac, height, widths, key, extra: None, layout, lines: 1, line_offset, flags: Paragraph::pack_flags(flow, true, false) };
            line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
            paragraphs.push(para);
            y += f64::from(height);
        }
        return_dirty_found(dirty_found);

        let tail_new_start = paragraphs.len();
        paragraphs.extend_from_slice(&ps[tail_start..]);
        let mut any_tail_rebroken = false;
        let total_height = if y == prev_tail_y && line_offset == prev_tail_line_offset {
            if delta != 0 {
                for p in &mut paragraphs[tail_new_start..] {
                    p.start = Paragraph::sat_u32((p.start_byte() as isize + delta) as usize);
                    p.end = Paragraph::sat_u32((p.end_byte() as isize + delta) as usize);
                }
            }
            if tail_count > 0 { prev.height } else { y as f32 }
        } else {
            for p in &mut paragraphs[tail_new_start..] {
                if delta != 0 {
                    p.start = Paragraph::sat_u32((p.start_byte() as isize + delta) as usize);
                    p.end = Paragraph::sat_u32((p.end_byte() as isize + delta) as usize);
                }
                let want_frac = if p.layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
                if (want_frac - p.y_frac).abs() > 1e-5 {
                    let words = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { &content[p.start_byte()..p.end_byte()] } else { "" };
                    line_break::rebreak_at_y(Rc::make_mut(&mut p.layout), words, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac));
                    self.layout_ids.build(&p.layout);
                    (p.height, p.widths) = (if p.start == p.end { p.layout.height().max(line) } else { p.layout.height() }, [p.layout.width(), p.layout.full_width()]);
                    any_tail_rebroken = true;
                }
                (p.y, p.y_frac, p.line_offset) = (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac, line_offset);
                line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
                y += f64::from(p.height);
            }
            y as f32
        };

        let (width, full_width) = if (old_dirty_w < prev.width || new_dirty_w >= prev.width)
            && (old_dirty_fw < prev.full_width || new_dirty_fw >= prev.full_width)
            && !any_tail_rebroken
        {
            (prev.width.max(new_dirty_w), prev.full_width.max(new_dirty_fw))
        } else {
            paragraphs.iter().fold((0.0f32, 0.0f32), |(w, fw), p| (w.max(p.widths[0]), fw.max(p.widths[1])))
        };
        let keyed = Some(Keyed::new(self.last_paragraphs.as_deref(), content, hint, layout_spans, layout_disjoint, style_key, start_flow));
        Some(ParagraphLayout { id: types::ParagraphLayoutId::next(), paragraphs, line_widgets: Vec::new(), width, full_width, height: total_height, max_width, align, text_indent: spec.text_indent, text_indent_px: prev.text_indent_px, hanging_indent: spec.hanging_indent, line_layouts: Box::default(), scale, code_block: spec.code_block, whole, shaped_epoch: self.shaped_epoch, newline: prev.newline, blank_box: prev.blank_box, disjoint_spans, span_proof, keyed, lazy: None })
    }
}
#[cfg(test)]
mod splice_tests {
    use super::*;

    fn plain_para_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
        TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            ..TextInput::plain(content, &[], style)
        }
    }

    fn assert_layouts_identical(inc: &ParagraphLayout, cold: &ParagraphLayout) {
        assert_eq!(inc.paragraphs.len(), cold.paragraphs.len());
        assert_eq!(inc.height.to_bits(), cold.height.to_bits());
        assert_eq!(inc.width.to_bits(), cold.width.to_bits());
        assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits());
        for (i, (a, b)) in inc.paragraphs.iter().zip(&cold.paragraphs).enumerate() {
            assert_eq!((a.start, a.end), (b.start, b.end), "para {i} byte range");
            assert_eq!(a.y.to_bits(), b.y.to_bits(), "para {i} y");
            assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "para {i} y_frac");
            assert_eq!(a.height.to_bits(), b.height.to_bits(), "para {i} height");
            assert_eq!(a.line_offset, b.line_offset, "para {i} line_offset");
            assert_eq!(a.flow(), b.flow(), "para {i} flow");
        }
    }

    #[test]
    fn splice_single_char_edit_matches_cold_build_and_skips_tail_shift() {
        let style = TextStyle::new(14.0, 400.0);
        let scale = 2.0;
        let max_w = Some(600.0);

        let mut ts = TextSystem::default();
        let model = 42u64;
        let doc0 = String::from("para zero\npara one\npara two\npara three\npara four\npara five");
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let tl0 = ts.layout_text(&plain_para_input(&doc0, style), true, scale, max_w, Alignment::Start, None);
        let TextLayout::Paragraphs(pl0) = tl0 else { panic!("expected ParagraphLayout") };
        assert!(pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev == Some(1) && k.model_id == Some(model)));

        // Single-char edit inside paragraph 2 (`"para two"` -> `"para tXwo"`): height and lines unchanged.
        let mut doc1 = doc0.clone();
        let edit_at = doc0.find("two").unwrap() + 1;
        doc1.insert(edit_at, 'X');
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        ParagraphLayout::note_edit_hint(
            doc1.as_ptr().addr(),
            doc1.len(),
            model,
            2,
            h1,
            Some((1, 2, h0, h1, edit_at as u32, 0, 1)),
        );
        let shaped_before = ts.shaped;
        let tl1 = ts.layout_text(
            &plain_para_input(&doc1, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(pl0.clone())),
        );
        let TextLayout::Paragraphs(pl1) = tl1 else { panic!("expected ParagraphLayout") };
        assert_eq!(ts.shaped - shaped_before, 1, "only the edited paragraph should be reshaped");
        assert!(pl1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev == Some(2)));
        for i in [0usize, 1, 3, 4, 5] {
            assert!(Rc::ptr_eq(&pl0.paragraphs[i].layout, &pl1.paragraphs[i].layout), "para {i} layout reused");
            assert_eq!(pl0.paragraphs[i].y.to_bits(), pl1.paragraphs[i].y.to_bits(), "para {i} y unchanged");
            assert_eq!(pl0.paragraphs[i].line_offset, pl1.paragraphs[i].line_offset, "para {i} line_offset unchanged");
        }

        let mut cold_ts = TextSystem::default();
        let TextLayout::Paragraphs(cold1) =
            cold_ts.layout_text(&plain_para_input(&doc1, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert_layouts_identical(&pl1, &cold1);

        // Insert a newline inside paragraph 2: height and visual lines grow, tail y & line_offset shift cleanly.
        let mut doc2 = doc1.clone();
        doc2.insert(edit_at + 1, '\n');
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        ParagraphLayout::note_edit_hint(
            doc2.as_ptr().addr(),
            doc2.len(),
            model,
            3,
            h2,
            Some((2, 3, h1, h2, (edit_at + 1) as u32, 0, 1)),
        );
        let tl2 = ts.layout_text(
            &plain_para_input(&doc2, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(pl1.clone())),
        );
        let TextLayout::Paragraphs(pl2) = tl2 else { panic!("expected ParagraphLayout") };
        let mut cold_ts2 = TextSystem::default();
        let TextLayout::Paragraphs(cold2) =
            cold_ts2.layout_text(&plain_para_input(&doc2, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert_layouts_identical(&pl2, &cold2);

        // Delete the newline back: height shrinks and matches cold build bit-for-bit.
        let mut doc3 = doc2.clone();
        doc3.remove(edit_at + 1);
        let h3 = keying::fx_hash_bytes(doc3.as_bytes());
        ParagraphLayout::note_edit_hint(
            doc3.as_ptr().addr(),
            doc3.len(),
            model,
            4,
            h3,
            Some((3, 4, h2, h3, (edit_at + 1) as u32, 1, 0)),
        );
        let tl3 = ts.layout_text(
            &plain_para_input(&doc3, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(pl2.clone())),
        );
        let TextLayout::Paragraphs(pl3) = tl3 else { panic!("expected ParagraphLayout") };
        assert_layouts_identical(&pl3, &cold1);
    }

    /// Regression test: direct mutation of `pub TextEdit.text` from `"a\nb\nc"` (5 B) to
    /// `"a\n€"` (5 B, multi-byte UTF-8) followed by appending `"!"` must never panic on invalid
    /// UTF-8 slice boundaries and must match a cold build identically.
    #[test]
    fn splice_rejects_stale_hint_after_direct_multibyte_text_mutation() {
        let style = TextStyle::new(14.0, 400.0);
        let scale = 2.0;
        let max_w = Some(400.0);
        let model = 99u64;

        let mut ts = TextSystem::default();
        let doc0 = String::from("a\nb\nc");
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 0, h0, None);
        let TextLayout::Paragraphs(pl0) =
            ts.layout_text(&plain_para_input(&doc0, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };

        // Simulate direct external assignment `edit.text = "a\n€".into()` (same 5-byte length,
        // rev unchanged at 0) followed by `edit.insert("!")` at byte 5.
        let direct = String::from("a\n€");
        let h_direct = keying::fx_hash_bytes(direct.as_bytes());
        let doc1 = String::from("a\n€!");
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        ParagraphLayout::note_edit_hint(
            doc1.as_ptr().addr(),
            doc1.len(),
            model,
            1,
            h1,
            Some((0, 1, h_direct, h1, 5, 0, 1)),
        );
        let TextLayout::Paragraphs(pl1) = ts.layout_text(
            &plain_para_input(&doc1, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(pl0)),
        ) else {
            panic!("expected ParagraphLayout");
        };

        let mut cold_ts = TextSystem::default();
        let TextLayout::Paragraphs(cold1) =
            cold_ts.layout_text(&plain_para_input(&doc1, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert_layouts_identical(&pl1, &cold1);
    }
}

