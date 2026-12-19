//! Incremental per-paragraph layout and re-breaking on `TextSystem`.

use super::*;

mod defer_rebreak;
pub(super) mod rebreak_reuse;
#[cfg(test)]
pub(super) use defer_rebreak::{
    DEFER_SHAPED_REBREAK_MIN, MAX_CACHED_OTHER_SCAN, take_match_key_cmps, take_rebreak_run_rescans,
    take_shaped_rebreaks, take_staged_found_stats,
};
use defer_rebreak::{note_match_key_cmp, note_staged_found};

/// Minimum paragraph-record count at which a settled (`!waiting()`) single-owner interactive edit
/// evicts the prior `ParagraphLayout` from `self.paragraphs` to splice its `Vec<Paragraph>` in
/// place. Smaller settled documents stay warm in `self.paragraphs` so Backspace / Undo / Redo
/// return edits (`D0 -> D1 -> D0`) hit the cache with zero re-shapes while still sharing unchanged
/// paragraphs via the pooled `Vec<Paragraph>` copy-on-write splice path.
pub(super) const INPLACE_SPLICE_MIN_PARAS: usize = 256;

pub(super) enum PrevLayout<'a> {
    None,
    Borrowed(&'a TextLayout),
    Owned(TextLayout),
}

enum TakePrev {
    None,
    EditSplice(u64),
    Rebreak(u64),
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

    /// Like [`Self::layout_text`], taking ownership of the caller's previous [`TextLayout`] so a
    /// single-owner interactive editor can splice its `Vec<Paragraph>` in place without cloning
    /// every unchanged paragraph record.
    #[doc(hidden)]
    pub fn layout_text_owned(
        &mut self,
        spec: &TextInput<'_>,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: Option<TextLayout>,
    ) -> TextLayout {
        let prev = match prev {
            Some(l) => PrevLayout::Owned(l),
            None => PrevLayout::None,
        };
        self.layout_text_impl(spec, SpanProof::UNCERTIFIED, input, scale, max_width, align, prev)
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
        let same_slice = std::ptr::eq(spec.spans, spans.as_slice())
            || (spec.spans.is_empty() && spans.proof().is_paint_only());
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
        let prev = match prev {
            Some(l) => PrevLayout::Borrowed(l),
            None => PrevLayout::None,
        };
        self.layout_text_impl(spec, proof, input, scale, max_width, align, prev)
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_text_impl(
        &mut self,
        spec: &TextInput<'_>,
        proof: SpanProof,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: PrevLayout<'_>,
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
            match prev {
                PrevLayout::Owned(TextLayout::Single(rc)) if !spec.redacted && rc.has_styles_or_lines() => self.layouts.recycle_owned_layout(rc),
                PrevLayout::Owned(TextLayout::Paragraphs(pl)) => self.retire_paragraph_layout(pl),
                _ => {}
            }
            return TextLayout::Single(self.layout_input(&single, scale, max_width, align, Keep::Cached));
        }
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        let whole = spec.shape_key.unwrap_or_else(|| spec.fresh_shape_key_with_proof(effective_proof, scale));
        let whole = hash::mix_family_features_hash(whole, self.font_state.family_features_hash);
        // Lines with no strong character take the element's flow; plaintext resolves each line separately.
        let whole = if forced.unwrap_or(spec.plaintext_flow()) == Flow::Rtl { whole ^ 0x3c6e_f372_fe94_f82b } else { whole };
        let whole = if forced.is_none() { whole ^ 0xa54f_f53a_5f1d_36f1 } else { whole };
        let blocks = spec.blocks;
        let indented = blocks.iter().any(|&b| b != Block::Paragraph).then_some(blocks);
        let pretty = spec.by_line && spec.pretty && !input && max_width.is_some() && !matches!(spec.style.family, Family::Mono | Family::SystemMono);
        let pretty_bit = if pretty { 0x7072_6574_7479_0001 } else { 0 };
        let key = hash::mix_line_layouts(hash::mix_code_block(hash::break_key(whole ^ PARAGRAPHS, max_width, align, indented, spec.text_indent, spec.hanging_indent), spec.code_block, indented), trimmed_ll) ^ pretty_bit;
        let g = self.generation;
        let mut prev = prev;
        if let Some(e) = self.paragraphs.get_mut_touch(&key, g) {
            if e.value.shaped_epoch.get() == self.shaped_epoch
                && (!spec.redacted
                    || (e.value.lazy.as_deref().is_none_or(|l| l.redacted)
                        && e.value.keyed.as_ref().and_then(|k| k.lazy_meta.as_deref()).is_none_or(|m| m.redacted)))
            {
                let cached = &e.value;
                if spec.redacted {
                    for p in cached.paragraphs.iter() {
                        if p.is_shaped() {
                            p.layout.redacted.set(true);
                        }
                    }
                }
                if let Some(k) = cached.keyed.as_ref()
                    && k.model_id.is_some()
                    && let Some(h) = lookup_edit_hint(spec.content)
                {
                    k.refresh_hint_rev(spec.content, spec.shape_key, h);
                }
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
                self.paragraphs.replace_value_shared_paragraphs(&key, updated.clone());
                return TextLayout::Paragraphs(updated);
            }
            if let Some(refreshed) = self.try_refresh_cached_hit_across_fallback(key, &mut prev, spec, effective_proof, input, scale, max_width, align, trimmed_ll, whole, g) {
                return TextLayout::Paragraphs(refreshed);
            }
            if let Some(old) = self.paragraphs.remove(&key) {
                if spec.redacted {
                    for p in old.value.paragraphs.iter() {
                        if p.is_shaped() {
                            p.layout.redacted.set(true);
                        }
                    }
                }
                self.retire_paragraph_layout(old.value);
            }
        }
        let same_ll = |p: &ParagraphLayout| crate::layout::indent::same_line_layouts(&p.line_layouts, trimmed_ll);
        let same_params = |p: &ParagraphLayout| {
            p.max_width == max_width
                && p.align == align
                && p.text_indent == spec.text_indent
                && p.hanging_indent == spec.hanging_indent
                && p.code_block == spec.code_block
                && same_ll(p)
        };
        let key_for_whole = |w: u64| {
            hash::mix_line_layouts(hash::mix_code_block(hash::break_key(w ^ PARAGRAPHS, max_width, align, indented, spec.text_indent, spec.hanging_indent), spec.code_block, indented), trimmed_ll) ^ pretty_bit
        };
        if matches!(&prev, PrevLayout::Owned(TextLayout::Paragraphs(p)) | PrevLayout::Borrowed(TextLayout::Paragraphs(p)) if self.is_system_fallback_epoch(p.shaped_epoch.get()) && p.whole == whole && same_params(p))
            && let Some(refreshed) = self.try_refresh_same_key_across_fallback(key, None, &mut prev, spec, effective_proof, input, scale, max_width, align, trimmed_ll, whole, g)
        {
            return TextLayout::Paragraphs(refreshed);
        }
        // Measuring asks at more than one width: the last text's layout at this one, when it
        // was laid out there too, keeps its paragraphs without breaking them again.
        let (prev, take_prev, prev_poisoned) = match prev {
            PrevLayout::Owned(TextLayout::Paragraphs(p)) if p.shaped_epoch.get() != self.shaped_epoch => {
                let (prev, edit_key, poisoned) = self.prepare_prev_across_fallback(p, true, &same_params, &key_for_whole, whole, input, spec, scale);
                (prev, edit_key.map_or(TakePrev::None, TakePrev::EditSplice), poisoned)
            }
            PrevLayout::Owned(TextLayout::Paragraphs(p)) if same_params(&p) => {
                let take = if input && p.whole != whole && (p.waiting() || p.paragraphs.len() >= INPLACE_SPLICE_MIN_PARAS) {
                    TakePrev::EditSplice(key_for_whole(p.whole))
                } else {
                    TakePrev::None
                };
                (Some(p), take, false)
            }
            PrevLayout::Owned(TextLayout::Paragraphs(p)) => {
                let there = key_for_whole(p.whole);
                if let Some(e) = self.paragraphs.get(&there).filter(|e| e.value.shaped_epoch.get() == self.shaped_epoch) {
                    (Some(e.value.clone()), TakePrev::None, false)
                } else if p.whole == whole && p.scale.to_bits() == scale.to_bits() && p.code_block == spec.code_block && p.keyed.is_some() {
                    let prev_key = rebreak_reuse::prev_rebreak_key(&p, spec, input, indented);
                    (Some(p), TakePrev::Rebreak(prev_key), false)
                } else {
                    (Some(p), TakePrev::None, false)
                }
            }
            PrevLayout::Borrowed(TextLayout::Paragraphs(p)) if p.shaped_epoch.get() != self.shaped_epoch => {
                let (prev, edit_key, poisoned) = self.prepare_prev_across_fallback(p.clone(), false, &same_params, &key_for_whole, whole, input, spec, scale);
                (prev, edit_key.map_or(TakePrev::None, TakePrev::EditSplice), poisoned)
            }
            PrevLayout::Borrowed(TextLayout::Paragraphs(p)) if same_params(p) => (Some(p.clone()), TakePrev::None, false),
            PrevLayout::Borrowed(TextLayout::Paragraphs(p)) => {
                let there = key_for_whole(p.whole);
                (Some(self.paragraphs.get(&there).filter(|e| e.value.shaped_epoch.get() == self.shaped_epoch).map_or_else(|| p.clone(), |e| e.value.clone())), TakePrev::None, false)
            }
            _ => (None, TakePrev::None, false),
        };
        // Reuse this text's last layout at another width (e.g. a second measure this commit).
        let other = self.last_paragraphs.as_ref().filter(|o| {
            o.shaped_epoch.get() == self.shaped_epoch && o.whole == whole && o.code_block == spec.code_block && !same_params(o)
                && !(matches!(take_prev, TakePrev::Rebreak(_)) && indented.is_none() && prev.as_ref().is_some_and(|p| Rc::ptr_eq(p, o)))
        }).cloned();
        let (mut raw_built, was_promoted) = self.lay_out_paragraphs(spec, effective_proof, input, scale, max_width, align, (whole, key), prev, take_prev, prev_poisoned, other.as_deref());
        let cost = raw_built.resolve_and_seed_cache_cost();
        let built = Rc::new(raw_built);
        if let Some(old_last) = self.last_paragraphs.replace(built.clone()) {
            if Rc::strong_count(&old_last) == 1
                && Rc::strong_count(&old_last.paragraphs) == 1
                && old_last.shaped_record_hint() > crate::layout::cache::RETIRE_SYNC_SHAPED_CAP
            {
                self.retire_paragraph_layout(old_last);
            } else if let Ok(old_pl) = Rc::try_unwrap(old_last)
                && let Ok(v) = Rc::try_unwrap(old_pl.paragraphs)
            {
                types::recycle_paragraph_vec(v);
            }
        }
        if let Some(k) = built.keyed.as_ref() {
            k.cost_units.set(cost.min(u32::MAX as usize) as u32);
        }
        self.paragraphs.insert(key, Entry::new(built.clone(), g, cost, whole).with_promoted(was_promoted));
        TextLayout::Paragraphs(built)
    }

    /// Lays out each of `spec`'s paragraphs, keeping `prev`'s layout of each it still has: those
    /// before an edit and after it. A paragraph is the same when its words, the spans and pills
    /// over them that shape them, its block and its direction are.
    #[allow(clippy::too_many_arguments)]
    fn lay_out_paragraphs(&mut self, spec: &TextInput<'_>, proof: SpanProof, input: bool, scale: f32, max_width: Option<f32>, align: Alignment, (whole, cache_key): (u64, u64), mut prev_rc: Option<Rc<ParagraphLayout>>, take_prev: TakePrev, prev_poisoned: bool, other: Option<&ParagraphLayout>) -> (ParagraphLayout, bool) {
        let (content, style) = (spec.content, spec.style);
        let forced = spec.paragraphs_flow();
        let style_key = {
            let mut h = hash::KeyHasher::default();
            (hash::text_hash("", &[], style, scale, None), spec.wrap_anywhere, spec.element_features, spec.mono_tab_columns, spec.line_height_mode, spec.is_byte_order(), forced).hash(&mut h);
            hash::mix_language(h.finish(), spec.language)
        };
        // An edit without pills, boxes, indent or non-paragraph blocks keys only the paragraphs it
        // touched: those before it and after it keep their keys (`reuse_keys`), so a keystroke or
        // recolour costs no full scan and never re-defers already-shaped paragraphs.
        let (layout_spans, layout_disjoint, disjoint_spans) = span::resolve_layout_spans(spec.spans, proof);
        let span_proof = SpanProof::from_resolved(layout_spans.is_empty(), disjoint_spans);
        let trimmed_ll = crate::layout::indent::trim_line_layouts(spec.line_layouts);
        let no_pills_or_blocks = trimmed_ll.is_empty() && spec.pills.is_empty() && spec.span_boxes.is_empty() && spec.inline_boxes.is_empty() && spec.line_widgets.is_empty() && spec.no_wrap_ranges.is_empty() && spec.span_styles.is_empty() && spec.text_indent == 0.0 && spec.blocks.iter().all(|&b| b == Block::Paragraph);
        let start_flow = forced.unwrap_or(spec.plaintext_flow());
        let raw_hint = no_pills_or_blocks.then(|| lookup_edit_hint(content)).flatten();
        let valid_hint = keying::validate_hint(raw_hint, content, spec.shape_key);
        let keyed_hint = valid_hint.map(|(h, _)| h);
        let rebreak = prev_rc.as_deref().is_some_and(|p| p.max_width != max_width || p.align != align || p.hanging_indent != spec.hanging_indent);
        let rebreak_first = prev_rc.as_deref().is_some_and(|p| p.text_indent != spec.text_indent);
        let can_defer = no_pills_or_blocks && spec.language.is_none() && spec.line_height_mode == crate::LineHeightMode::Relative && (!spec.by_line || (matches!(style.family, Family::Mono | Family::SystemMono)
            && align == Alignment::Start && start_flow == Flow::Ltr && forced != Some(Flow::Rtl)));
        let take_owned_key = match take_prev { TakePrev::EditSplice(k) => Some(k), _ => None };
        let mut reject_two = false;
        if no_pills_or_blocks && !rebreak && !rebreak_first && layout_spans.is_empty() && prev_rc.is_some()
            && valid_hint.is_some_and(|(h, _)| h.prev_edit.is_some() && h.last_edit.is_some())
        {
            match self.try_splice_two_paragraphs(spec, input, scale, max_width, align, (whole, cache_key), &mut prev_rc, take_owned_key, valid_hint, disjoint_spans, span_proof, style_key, forced, start_flow, can_defer) {
                splice::SpliceOutcome::Spliced(spliced) => return (spliced, false),
                splice::SpliceOutcome::RejectBounds => reject_two = true,
                splice::SpliceOutcome::Fallback => {}
            }
        }
        let cached_other = other.is_none().then(|| defer_rebreak::find_cached_other(defer_rebreak::CachedOtherQuery { paragraphs: &self.paragraphs, generation: self.generation, shaped_epoch: self.shaped_epoch, whole, style_key, start_flow, forced, scale, max_width, align, input, no_pills_or_blocks, take_rebreak: matches!(take_prev, TakePrev::Rebreak(_)), prev: prev_rc.as_deref(), spec, layout_spans: &layout_spans, trimmed_ll, keyed_hint })).flatten();
        let other = other.or(cached_other.as_deref());
        let mut bounds = if reject_two { None } else {
            let prev = prev_rc.as_deref();
            let lazy_source = prev
                .filter(|_| input && can_defer)
                .and_then(|p| p.lazy.as_deref())
                .filter(|l| l.has_config_parity(spec, scale, style_key, forced, start_flow))
                .map(|l| &l.content);
            prev
                .filter(|_| no_pills_or_blocks)
                .and_then(|p| keying::reuse_bounds_validated(p, content, raw_hint.is_some(), valid_hint, lazy_source, rebreak || rebreak_first, &layout_spans, layout_disjoint, style_key, forced, start_flow, &mut self.last_diff))
        };
        if let Some(b) = bounds
            && prev_rc.is_some()
            && !rebreak
            && !rebreak_first
            && (b.byte_delta != 0 || b.head_len < prev_rc.as_deref().map_or(0, |p| p.paragraphs.len()))
        {
            match self.try_splice_paragraphs(spec, input, scale, max_width, align, (whole, cache_key), &mut prev_rc, take_owned_key, other, b, keyed_hint, &layout_spans, layout_disjoint, disjoint_spans, span_proof, style_key, forced, start_flow, can_defer, splice::SpliceLazyOverride::Check) {
                splice::SpliceOutcome::Spliced(spliced) => return (spliced, false),
                splice::SpliceOutcome::RejectBounds => bounds = None,
                splice::SpliceOutcome::Fallback => {}
            }
        }
        let rebreak_key = match take_prev { TakePrev::Rebreak(k) => Some(k), _ => None };
        let (mut source, was_promoted) = rebreak_reuse::take_rebreak_source(
            &mut prev_rc, rebreak_key, prev_poisoned, no_pills_or_blocks, max_width, align, self.generation, &mut self.paragraphs, &mut self.last_paragraphs,
        );
        let bytes = content.as_bytes();
        let (head_len, cand_tail_start, tail_delta, entering, head_flow, at, tail_first_start) = {
            let old = source.old_slice();
            let (hl, ts, delta, ent) = match (source.prev(), bounds) {
                (Some(_), Some(b)) => (b.head_len, b.tail_start, b.byte_delta, b.entering),
                _ => (0, old.len(), 0isize, start_flow),
            };
            let head_flow = if hl > 0 { old[hl - 1].flow() } else { start_flow };
            let at = if hl == 0 { 0 } else if hl >= old.len() { content.len() } else { next_line_start(bytes, source.end_byte(hl - 1)) };
            let tail_first = (ts < old.len()).then(|| (source.start_byte(ts) as isize + delta) as usize);
            (hl, ts, delta, ent, head_flow, at, tail_first)
        };
        // A long paste's plain ASCII lines that fit on one line, away from the edit's ends, wait
        // as runs: one record each, at their exact height, for `fill_paragraphs`.
        let edited = tail_first_start.unwrap_or(content.len()).saturating_sub(at);
        // A min-content measure of a text whose lines wait keys an edit's lines into runs too,
        // however few: none of them is shown, and its run held them as one record.
        let measuring = source.prev().is_some_and(|p| p.waiting()) && max_width == Some(0.0) && !spec.wrap_anywhere;
        let mut ascii: Option<Option<Rc<AsciiLine>>> = None;
        if can_defer && (measuring || edited > LAZY_MIN && count_newlines(&bytes[at..at + edited]) >= LAZY_MIN) {
            ascii = Some(
                self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)
                    .filter(|a| !spec.by_line || a.fixed_pitch),
            );
        }
        // Read-only `by_line` blocks keep only the final line eager (for streaming `stream_height_lag`),
        // deferring all earlier eligible ASCII lines until `fill_visible_by_line` shapes visible rows;
        // editable inputs keep `(EAGER_START, EAGER_END)` because `fill_visible_by_line` skips inputs.
        let (eager_s, eager_e) = if spec.by_line && !input { (0, 1) } else { (EAGER_START, EAGER_END) };
        let allow_fw = lazy::FixedWrapCfg::input_eligible(input, spec, align, can_defer);
        let can_fw_now = allow_fw && layout_spans.is_empty() && max_width.is_some_and(|w| w.is_finite() && w > 0.0) && scale.is_finite() && scale > 0.0;
        let fw_cfg = |m: &AsciiLine| can_fw_now.then(|| lazy::FixedWrapCfg::from_ascii(m, style.family, scale, max_width, spec.mono_tab_columns, spec.wrap_anywhere).filter(|c| input || !c.proportional)).flatten();
        let pair_cache = lazy::AsciiPairCache::default();
        let mut wrap_stage = lazy::WrapStage::for_existing(
            source.prev()
                .filter(|p| !rebreak_first && can_fw_now && !spec.by_line && bounds.is_some() && p.shaped_epoch.get() == self.shaped_epoch)
                .and_then(|p| p.lazy.as_deref().filter(|l| l.has_config_parity(spec, scale, style_key, forced, start_flow)))
                .and_then(|l| l.wrap_cache.as_ref()),
            None,
        );
        let runs = if let Some(m) = ascii.as_ref().and_then(|a| a.as_deref()) {
            let fw = fw_cfg(m);
            Some(Runs { ascii: m, max_width, edit: true, eager: (eager_s, eager_e), fixed_wrap: fw, pairs: Some(&pair_cache), wrap_stage: (fw.is_some() && (input || !spec.by_line)).then_some(&mut wrap_stage), wrap_lookup: None })
        } else { None };
        let mut mid: Vec<Found> = Vec::new();
        let tail_len: usize = match tail_first_start {
            Some(t) => {
                let sep = if t >= 2 && bytes.get(t - 2) == Some(&b'\r') { 2 } else { 1 };
                key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, at, t - sep, head_flow, forced, runs, &mut self.line_scan, &mut mid);
                let mid_flow = mid.last().map_or(head_flow, |f| f.2);
                // The paragraphs after the edit keep their keys if they start from the direction
                // they were keyed in (a neutral one takes the one before it).
                if mid_flow == entering {
                    source.old_slice().len() - cand_tail_start
                } else {
                    let tail_ascii = if can_defer && (measuring || content.len().saturating_sub(t) > LAZY_MIN && count_newlines(&bytes[t..]) >= LAZY_MIN) {
                        ascii.get_or_insert_with(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch)).as_deref()
                    } else { None };
                    let tail_runs = if let Some(m) = tail_ascii {
                        let fw = fw_cfg(m);
                        Some(Runs { ascii: m, max_width, edit: true, eager: (eager_s.saturating_sub(head_len + mid.len()), eager_e), fixed_wrap: fw, pairs: Some(&pair_cache), wrap_stage: (fw.is_some() && (input || !spec.by_line)).then_some(&mut wrap_stage), wrap_lookup: None })
                    } else { None };
                    key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, t, content.len(), mid_flow, forced, tail_runs, &mut self.line_scan, &mut mid);
                    0
                }
            }
            None => {
                if head_len == 0 || head_len < source.old_slice().len() {
                    key_paragraphs(spec, &layout_spans, style_key, layout_disjoint, at, content.len(), head_flow, forced, runs, &mut self.line_scan, &mut mid);
                }
                0
            }
        };
        note_staged_found(mid.len(), mid.capacity());
        // What the edit left alone: `head` and `tail` are retained directly from `old`, so only
        // `mid` is matched against the replaced `old_mid` slice in O(min(|mid|, |old_mid|)).
        let n = head_len + mid.len() + tail_len;
        let old_len = source.old_slice().len();
        let old_tail_start = old_len - tail_len;
        let (before, after, old_mid_end) = {
            let old = source.old_slice();
            let old_mid = &old[head_len..old_tail_start];
            let mid_before = mid.iter().zip(old_mid).take_while(|(f, o)| { note_match_key_cmp(); f.3 == o.key }).count();
            let mid_after = mid[mid_before..].iter().rev().zip(old_mid[mid_before..].iter().rev()).take_while(|(f, o)| { note_match_key_cmp(); f.3 == o.key }).count();
            let (before, after) = (head_len + mid_before, tail_len + mid_after);
            (before, after, old_len.saturating_sub(after))
        };
        let mid_kept = if prev_poisoned && before < n.saturating_sub(after) && before < old_mid_end {
            self.match_poisoned_mid_and_retire(&mid, source.old_slice(), before, after)
        } else {
            Vec::new()
        };
        let line = style.line_px() * scale;
        let can_rebreak_waiting = rebreak && !rebreak_first && can_defer && !spec.by_line && layout_spans.is_empty()
            && source.prev().is_some_and(|p| {
                p.shaped_epoch.get() == self.shaped_epoch && p.text_indent == 0.0 && p.hanging_indent == spec.hanging_indent && p.line_layouts.is_empty() && p.line_widgets.is_empty()
                    && p.lazy.as_deref().is_some_and(|l| l.has_config_parity(spec, scale, style_key, forced, start_flow) && !l.ascii.narrow(p.max_width) && !l.ascii.narrow(max_width))
            });
        let can_rebreak_fw_cached = can_rebreak_waiting && can_fw_now
            && source.prev().and_then(|p| p.lazy.as_deref()).is_some_and(|l| l.wrap_cache.is_some());

        let pretty = spec.by_line && spec.pretty && !input;
        let pretty_active = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let can_defer_shaped_rebreak = defer_rebreak::should_defer_shaped_rebreak(input, rebreak, rebreak_first, prev_poisoned, can_defer, spec, &layout_spans, no_pills_or_blocks, pretty_active, max_width, scale, style_key, forced, start_flow, self.shaped_epoch, bounds, old_len, source.shaped_record_hint(), source.prev()) && defer_rebreak::resolve_defer_ascii(self, &mut ascii, source.prev(), spec, scale, style_key, forced, start_flow);
        let (mut waiting, mut has_fixed_wrap_runs) = (0usize, false);
        let active_blocks = &spec.blocks[..n.min(spec.blocks.len())];
        let code_vgap = f64::from(spec.code_block.margin_y_px(scale) + spec.code_block.layout_pad_y_px(scale));
        let sorted_widgets = defer_rebreak::sort_line_widgets(spec.line_widgets);
        let mut placed_widgets: Vec<PlacedLineWidget> = Vec::with_capacity(sorted_widgets.len());
        let init_cap = if can_defer_shaped_rebreak { eager_s + eager_e + n.div_ceil(RUN_LINES) + 64 } else { n };
        let (mut paragraphs, mut y) = (types::take_paragraph_vec(init_cap), 0.0f64);
        let (mut width_top2, mut full_width_top2) = (types::Top2Width::default(), types::Top2Width::default());
        let mut exact_int_y = code_vgap == 0.0 && sorted_widgets.is_empty();
        let can_share_blank = !spec.is_byte_order() && spec.hanging_indent.is_none() && spec.pills.is_empty() && spec.inline_boxes.is_empty();
        let primary_face = fallback_retain::resolve_layout_primary_face(self, no_pills_or_blocks, style);
        let (epoch_start, family_features_hash) = (self.shaped_epoch, self.font_state.family_features_hash);
        let prev_primary_matches = prev_poisoned || source.prev().and_then(|p| p.keyed.as_ref()).and_then(|k| k.primary_face) == primary_face;
        let mut unclean_shaped = 0u32;
        let (mut shaped_bytes, mut shaped_count, mut has_shaped_blank) = (0usize, 0usize, false);
        {
            let mut w_cursor = 0usize;
            let mut line_offset = 0u32;
            let mut shared_blank: Option<(Rc<BrokenParagraph>, f32, [f32; 2])> = None;
            let (mut rebreak_reuse, mut fresh_reuse) = (rebreak_reuse::RebreakReuseCache::default(), rebreak_reuse::FreshRowReuse::for_pass(other.is_none() && !pretty_active && can_share_blank, source.prev().is_some(), input && !rebreak && !rebreak_first && !prev_poisoned, n.saturating_sub(before.saturating_add(after)), epoch_start));
            let mut again: Vec<Found> = Vec::new();
            let mut last_placed_flow = start_flow;
            let prev_wrap_cache = can_rebreak_fw_cached.then(|| source.prev().and_then(|p| p.lazy.as_deref()).and_then(|l| l.wrap_cache.clone())).flatten();
            let prev_doc_len = source.prev().and_then(|p| p.keyed.as_ref()).map_or(0, |k| k.doc_len);
            let mut wrap_cursor = lazy::WrapCacheCursor::default();
            let prev_shifts = source.shifts_cloned();
            let mut spans_scratch: Vec<Span> = Vec::new();
            let mut pills_scratch: Vec<PillChip> = Vec::new();
            let mut span_boxes_scratch: Vec<SpanBoxRun> = Vec::new();
            let mut no_wrap_scratch: Vec<(u32, u32)> = Vec::new();
            let mut span_styles_scratch: Vec<SpanStyle> = Vec::new();
            let mut place_one = |ts: &mut TextSystem, ascii: &mut Option<Option<Rc<AsciiLine>>>, source: &mut rebreak_reuse::RebreakSource<'_>, f: Found, kept_idx: Option<usize>| {
                let (a, b, flow, key, isolates, run) = f;
                let k = paragraphs.len();
                let block = active_blocks.get(k).copied().unwrap_or(Block::Paragraph);
                let is_code = block == Block::Code;
                let is_first_code = is_code && (k == 0 || active_blocks.get(k - 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
                let is_last_code = is_code && (k + 1 >= n || active_blocks.get(k + 1).copied().unwrap_or(Block::Paragraph) != Block::Code);
                if is_first_code && code_vgap > 0.0 { y += code_vgap; }
                let code_digits = if is_code && spec.code_block.line_numbers { crate::code_run_digits(active_blocks, k) } else { 0 };
                let para_code = if is_code { spec.code_block.with_digits(code_digits) } else { crate::CodeBlockLayout::DEFAULT };
                let pad = block.pad_px_with(style.size, scale, para_code, code_digits);
                let blocks: &[Block] = if block == Block::Paragraph { &[] } else { std::slice::from_ref(&block) };
                // A waiting record kept at the same width stays as it was; a run found here waits.
                let wait = match (kept_idx.map(|oi| &source.old_slice()[oi]), run) {
                    (Some(o), _) if !o.is_shaped() && can_defer && (!o.is_fixed_wrap() || can_fw_now) => ascii
                        .get_or_insert_with(|| ts.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch))
                        .as_deref()
                        .map(|m| (m.height, o.height, o.widths, o.lines, o.layout.clone(), o.is_run(), o.is_fixed_wrap())),
                    (None, Some(r)) => ascii
                        .get_or_insert_with(|| ts.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features).filter(|a| !spec.by_line || a.fixed_pitch))
                        .as_deref()
                        .map(|m| (m.height, r.height, r.widths, r.lines, m.empty.clone(), true, r.fixed_wrap)),
                    _ => None,
                };
                if let Some((line_h, height, widths, lines, layout, run, fixed_wrap)) = wait {
                    waiting += 1;
                    has_fixed_wrap_runs |= fixed_wrap;
                    exact_int_y &= line_h.fract() == 0.0 && height.fract() == 0.0;
                    width_top2.push(widths[0]);
                    full_width_top2.push(widths[1]);
                    let para = Paragraph::waiting_record(a, b, y, height, widths[0], key, Paragraph::pack_extra(isolates, pad), layout, lines, line_offset, flow, run).with_waiting_meta(widths[1], fixed_wrap);
                    line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
                    y = lazy::advance_paragraph_y(y, &para, Some(line_h));
                    paragraphs.push(para);
                    fresh_reuse.clear(); return;
                }
                let para_indent = if k == 0 { spec.text_indent } else { 0.0 };
                let new_ll = crate::layout::indent::line_layout_at(trimmed_ll, k);
                let para_ll: &[LineLayout] = if new_ll.is_default() { &[] } else { std::slice::from_ref(&new_ll) };
                let ll_changed = source.prev().zip(kept_idx).is_some_and(|(p, oi)| crate::layout::indent::line_layout_at(&p.line_layouts, oi).hash_bits() != new_ll.hash_bits());
                let indent_changed = source.prev().zip(kept_idx).is_some_and(|(p, oi)| (if oi == 0 { p.text_indent } else { 0.0 }) != para_indent);
                let para_rebreak = rebreak || (k == 0 && rebreak_first) || indent_changed || ll_changed;
                // The same paragraph at the other width (the same text, so the same index).
                let twin = other.and_then(|o| o.paragraphs.get(k)).filter(|o| !pretty_active && o.key == key && o.is_shaped());
                let kept_idx = kept_idx.filter(|_| !(para_rebreak && pretty_active));
                let (kept_is_again, reused_exact) = (kept_idx.is_some() && para_rebreak, kept_idx.is_some() && !para_rebreak);
                let has_again = kept_is_again || (kept_idx.is_none() && twin.is_some());
                let kept_base_clean = kept_idx.map(|oi| source.old_slice()[oi].is_base_clean());
                let have_frac = if reused_exact { source.old_slice()[kept_idx.expect("checked Some")].y_frac } else { 0.0 };
                let para_widgets = defer_rebreak::slice_para_widgets(&sorted_widgets, &mut w_cursor, bytes, a, b);
                let check_plain_shareable = || {
                    rebreak_reuse::is_plain_shareable_row(can_share_blank, spec, &layout_spans, layout_disjoint, block, para_indent, para_ll, &isolates, para_widgets, a, b)
                };
                let blank_eligible = a == b && flow == Flow::Ltr && check_plain_shareable();
                let again_shared = if kept_is_again {
                    Rc::strong_count(&source.old_slice()[kept_idx.expect("checked Some")].layout) > 1
                } else if kept_idx.is_none() {
                    twin.is_some_and(|o| Rc::strong_count(&o.layout) > 1)
                } else {
                    false
                };
                let rebreak_shareable = a < b && !pretty_active && again_shared && check_plain_shareable();
                let fresh_eligible = fresh_reuse.begin_row(a < b && ts.shaped_epoch == epoch_start && kept_idx.is_none() && !has_again && !para_rebreak, &check_plain_shareable);
                let words = &content[a..b];
                let para_text = |isolates: &[(u32, u32)]| -> Cow<'_, str> {
                    if isolates.is_empty() { Cow::Borrowed(words) } else { Cow::Owned(with_isolates(words, isolates)) }
                };
                let mut cached_base_clean: Option<bool> = None;
                // A paragraph kept as it was keeps its measures too: touching 2,000 layouts to read
                // them again costs more than the edit. Identical plain LTR blanks and shared repeated
                // rows reuse one Rc per pass.
                let (mut layout, mut height, mut widths) = if has_again {
                    if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &shared_blank {
                        (blank_l.clone(), *blank_h, *blank_w)
                    } else if rebreak_shareable
                        && let Some((cached_l, cached_h, cached_w, cached_clean)) = rebreak_reuse.lookup(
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
                        } else {
                            twin.expect("checked Some").layout.clone()
                        };
                        if spec.redacted { l.redacted.set(true); }
                        let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { para_text(&isolates) } else { Cow::Borrowed("") };
                        defer_rebreak::note_shaped_rebreak();
                        line_break::rebreak_rc_at_y_with_gaps(&mut ts.engine_scratch, &mut ts.layouts, &mut l, &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, scale, max_width, spec.wrap_anywhere, align, 0.0, &[]);
                        // Re-broken, in place or as a copy: the lines it draws now are new.
                        crate::layout::id::stamp(&l);
                        let (h, w) = (if a == b { l.height().max(line) } else { l.height() }, [l.width(), l.full_width()]);
                        if blank_eligible && l.len() <= 1 { shared_blank = Some((l.clone(), h, w)); }
                        if rebreak_shareable && (l.len() <= 1 || ((y - y.floor()) as f32).abs() <= 1e-5) {
                            let src_l = if kept_is_again { &source.old_slice()[kept_idx.expect("checked Some")].layout } else { &twin.expect("checked Some").layout };
                            if Rc::strong_count(src_l) > 1 {
                                let bc = if let Some(kbc) = kept_base_clean && primary_face.is_some() && prev_primary_matches {
                                    kbc
                                } else {
                                    let no_para_overrides = no_pills_or_blocks && ts.font_state.script_fallbacks.is_empty();
                                    primary_face.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&l, words, pf, no_para_overrides))
                                };
                                cached_base_clean = Some(bc);
                                rebreak_reuse.insert(key, flow, src_l, &l, h, w, bc);
                            }
                        }
                        (l, h, w)
                    }
                } else if reused_exact {
                    let o = &source.old_slice()[kept_idx.expect("checked Some")];
                    if spec.redacted { o.layout.redacted.set(true); }
                    if blank_eligible && shared_blank.is_none() && o.y_frac == 0.0 {
                        shared_blank = Some((o.layout.clone(), o.height, o.widths));
                    }
                    (o.layout.clone(), o.height, o.widths)
                } else if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &shared_blank {
                    (blank_l.clone(), *blank_h, *blank_w)
                } else if let Some(hit) = fresh_eligible.then(|| fresh_reuse.lookup(&paragraphs, content, words, key, flow, epoch_start, y)).flatten() {
                    cached_base_clean = Some(hit.3); (hit.0, hit.1, hit.2)
                } else {
                    let text = para_text(&isolates);
                    spans_scratch.clear();
                    if !layout_spans.is_empty() { spans_scratch.extend(spans_in(&layout_spans, a, b, &isolates, layout_disjoint)); }
                    pills_scratch.clear();
                    if !spec.pills.is_empty() { pills_scratch.extend(pills_in(spec.pills, a, b, &isolates)); }
                    span_boxes_scratch.clear();
                    if !spec.span_boxes.is_empty() { span_boxes_scratch.extend(span_boxes_in(spec.span_boxes, a, b, &isolates)); }
                    no_wrap_scratch.clear();
                    if !spec.no_wrap_ranges.is_empty() { no_wrap_scratch.extend(no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &isolates)); }
                    span_styles_scratch.clear();
                    if !spec.span_styles.is_empty() { span_styles_scratch.extend(span_styles_in(spec.span_styles, a, b, &isolates)); }
                    let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                    let para_in = TextInput { shape_key: Some(key), blocks, code_block: para_code, text_indent: para_indent, hanging_indent: spec.hanging_indent, line_layouts: para_ll, pills: &pills_scratch, span_boxes: &span_boxes_scratch, no_wrap_ranges: &no_wrap_scratch, span_styles: &span_styles_scratch, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, wrap_anywhere: spec.wrap_anywhere, pretty, dir: para_dir, language: spec.language, redacted: spec.redacted, ..TextInput::plain(&text, &spans_scratch, style) };
                    let prev_hint = if old_len == n && before + 1 + after == n && k == before { source.old_slice().get(k).filter(|p| p.is_shaped()).map(|p| &*p.layout) } else { None };
                    let l = ts.layout_input_with_prev(&para_in, scale, max_width, align, Keep::Owned, prev_hint);
                    let (h, w) = (if a == b { l.height().max(line) } else { l.height() }, [l.width(), l.full_width()]);
                    if blank_eligible && l.len() <= 1 { shared_blank = Some((l.clone(), h, w)); }
                    fresh_reuse.record(fresh_eligible, k, a, b, key, flow, ts.shaped_epoch, &l, y);
                    (l, h, w)
                };
                let resolved_widgets = rebreak_reuse::resolve_para_widgets(&layout, para_widgets, &isolates, a, b, scale);
                let want_frac = if layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
                if (want_frac - have_frac).abs() > 1e-5 || (!reused_exact && !resolved_widgets.interior_gaps.is_empty()) {
                    let old_id = crate::layout::id::of(&layout);
                    let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { para_text(&isolates) } else { Cow::Borrowed("") };
                    line_break::rebreak_rc_at_y_with_gaps(&mut ts.engine_scratch, &mut ts.layouts, &mut layout, &text, blocks, para_code, para_indent, spec.hanging_indent, para_ll, style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac), &resolved_widgets.interior_gaps);
                    let new_id = crate::layout::id::stamp(&layout);
                    if resolved_widgets.interior_gaps.is_empty() && let Some(old_id) = old_id { ts.rebind_incremental_layout_id(old_id, new_id); }
                    let base_h = if a == b { layout.height().max(line) } else { layout.height() };
                    (height, widths) = (base_h + resolved_widgets.total_interior_gap as f32, [layout.width(), layout.full_width()]);
                }
                let py = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
                resolved_widgets.place_interior(&layout, py, scale, &mut placed_widgets);
                width_top2.push(widths[0]);
                full_width_top2.push(widths[1]);
                shaped_bytes += b - a;
                shaped_count += 1;
                has_shaped_blank |= a == b || Rc::strong_count(&layout) > 1;
                let base_clean = if let Some(bc) = cached_base_clean {
                    bc
                } else if let Some(kbc) = kept_base_clean && primary_face.is_some() && prev_primary_matches {
                    kbc
                } else {
                    let no_para_overrides = no_pills_or_blocks && ts.font_state.script_fallbacks.is_empty() && isolates.is_empty()
                        && (layout_spans.is_empty() || spans_in(&layout_spans, a, b, &[], layout_disjoint).next().is_none());
                    primary_face.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&layout, words, pf, no_para_overrides))
                };
                if !base_clean { unclean_shaped = unclean_shaped.saturating_add(1); }
                let para = Paragraph::shaped_record(a, b, py, want_frac, height, widths, key, Paragraph::pack_extra(isolates, pad), layout, line_offset, flow, base_clean);
                line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
                y = lazy::advance_paragraph_y(y, &para, ascii.as_ref().and_then(|a| a.as_deref()).map(|m| m.height));
                exact_int_y &= height.fract() == 0.0 && y.fract() == 0.0;
                paragraphs.push(para);
                if is_last_code && code_vgap > 0.0 { y += code_vgap; }
                resolved_widgets.place_trailing(scale, &mut y, &mut placed_widgets);
            };
            // Stream each retained or newly keyed record directly into placement. A waiting run
            // whose widest line still fits at `max_width` stays as-is; large shaped-paragraph
            // width changes re-defer eligible interior rows in `<= RUN_LINES` batches.
            let mut process_record = |ts: &mut TextSystem, ascii: &mut Option<Option<Rc<AsciiLine>>>, source: &mut rebreak_reuse::RebreakSource<'_>, op: defer_rebreak::RecordOp| {
                let (idx, f, old_span) = match op {
                    defer_rebreak::RecordOp::DeferShaped(batch) => {
                        again.clear();
                        let m = ascii.as_ref().and_then(|a| a.as_deref()).expect("checked ascii present");
                        defer_rebreak::key_deferred_shaped_batch(spec, &layout_spans, layout_disjoint, style_key, forced, max_width, scale, can_fw_now, m, &pair_cache, prev_wrap_cache.as_deref(), prev_doc_len, epoch_start, family_features_hash, &mut wrap_cursor, &mut wrap_stage, batch, last_placed_flow, &mut again);
                        let (mut orig_i, mut orig_cur) = (batch.start_idx, prev_shifts.cursor_at(batch.start_idx));
                        for rf in again.drain(..) {
                            let flow = rf.2;
                            let kept = rf.5.is_none().then(|| defer_rebreak::match_deferred_kept(source.old_slice(), &mut orig_cur, &mut orig_i, batch.end_idx, &rf)).flatten();
                            place_one(ts, ascii, source, rf, kept);
                            last_placed_flow = flow;
                        }
                        return;
                    }
                    defer_rebreak::RecordOp::Single(idx, f, old_span) => (idx, f, old_span),
                };
                let kept_idx = if idx < before { Some(idx) } else if idx >= n - after { Some(old_len - (n - idx)) } else if !mid_kept.is_empty() { mid_kept[idx - before] } else { None };
                let waiting_rebreak = kept_idx.and_then(|oi| {
                    let old = source.old_slice();
                    let o = &old[oi];
                    (!o.is_shaped() && (rebreak || (o.is_fixed_wrap() && !can_fw_now))).then(|| defer_rebreak::WaitingMeta { is_run: o.is_run(), is_fixed_wrap: o.is_fixed_wrap(), width: o.widths[0], lines: o.lines, key: o.key, prev_from: oi.checked_sub(1).map_or(start_flow, |i| old[i].flow()) })
                });
                if let Some(meta) = waiting_rebreak {
                    let from = last_placed_flow;
                    if !meta.is_fixed_wrap && can_rebreak_waiting && old_span.is_some() && meta.is_run && from == meta.prev_from && lazy::AsciiLine::fits_one_line(meta.width, max_width) {
                        #[cfg(debug_assertions)]
                        if let (Some(oi), Some(pl)) = (kept_idx, source.prev().and_then(|p| p.lazy.as_deref())) { debug_assert_eq!(source.old_slice()[oi].height.to_bits(), (lazy::advance_waiting_y(0.0, meta.lines, pl.ascii.height) as f32).to_bits()); }
                        let flow = f.2;
                        place_one(ts, ascii, source, f, kept_idx);
                        last_placed_flow = flow;
                        return;
                    }
                    defer_rebreak::rebreak_waiting_run(ts, ascii, spec, &layout_spans, layout_disjoint, input, scale, max_width, style_key, forced, can_defer, can_fw_now, can_rebreak_fw_cached, (eager_s, eager_e), &pair_cache, prev_wrap_cache.as_deref(), prev_doc_len, epoch_start, family_features_hash, &mut wrap_cursor, &mut wrap_stage, f.0, f.1, old_span, meta, from, &mut again);
                    for rf in again.drain(..) {
                        let flow = rf.2;
                        place_one(ts, ascii, source, rf, None);
                        last_placed_flow = flow;
                    }
                } else {
                    let flow = f.2;
                    place_one(ts, ascii, source, f, kept_idx);
                    last_placed_flow = flow;
                }
            };
            let (mut head_cur, mut shaped_batch) = (prev_shifts.cursor_at(0), None::<defer_rebreak::ShapedBatch>);
            for idx in 0..head_len {
                let (qs, qe, flow, key, run, defer_ok) = {
                    let q = &source.old_slice()[idx];
                    let (qs, qe) = q.byte_range_shifted(head_cur.delta_at(idx));
                    let ok = can_defer_shaped_rebreak && idx >= eager_s && idx.saturating_add(eager_e) < n && q.is_shaped() && !q.is_run() && qs < qe && qe <= content.len() && content.is_char_boundary(qs) && content.is_char_boundary(qe) && q.extra.is_none();
                    (qs, qe, q.flow(), q.key, q.is_run().then_some(keying::FoundRun { height: q.height, widths: q.widths, lines: q.lines, fixed_wrap: q.is_fixed_wrap() }), ok)
                };
                if defer_ok {
                    if let Some(b) = shaped_batch.as_mut() && b.flow == flow && b.end_idx - b.start_idx < RUN_LINES && b.b < content.len() && next_line_start(bytes, b.b) == qs {
                        (b.end_idx, b.b) = (idx + 1, qe);
                        continue;
                    }
                    if let Some(b) = shaped_batch.take() { process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::DeferShaped(b)); }
                    shaped_batch = Some(defer_rebreak::ShapedBatch { start_idx: idx, end_idx: idx + 1, a: qs, b: qe, flow });
                    continue;
                }
                if let Some(b) = shaped_batch.take() { process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::DeferShaped(b)); }
                process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::Single(idx, (qs, qe, flow, key, Box::default(), run), Some((qs, qe, 0isize))));
            }
            if let Some(b) = shaped_batch.take() { process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::DeferShaped(b)); }
            let mid_len = mid.len();
            for (j, f) in mid.into_iter().enumerate() {
                process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::Single(head_len + j, f, None));
            }
            let mut tail_cur = prev_shifts.cursor_at(old_tail_start);
            for m in 0..tail_len {
                let oi = old_tail_start + m;
                let (f, os) = {
                    let q = &source.old_slice()[oi];
                    let (qs, qe) = q.byte_range_shifted(tail_cur.delta_at(oi));
                    (((qs as isize + tail_delta) as usize, (qe as isize + tail_delta) as usize, q.flow(), q.key, Box::default(), q.is_run().then_some(keying::FoundRun { height: q.height, widths: q.widths, lines: q.lines, fixed_wrap: q.is_fixed_wrap() })), (qs, qe, tail_delta))
                };
                process_record(self, &mut ascii, &mut source, defer_rebreak::RecordOp::Single(head_len + mid_len + m, f, Some(os)));
            }
        }
        drop(pair_cache);
        debug_assert!(!active_blocks.contains(&Block::Code) || paragraphs.len() == n);
        let (newline, blank_box) = fallback_retain::expected_blank_metrics(self, style, scale);
        let (stamped_epoch, final_primary_face) = fallback_retain::finish_build_epoch(self, epoch_start, primary_face, style);
        let (width, full_width) = (width_top2.max, full_width_top2.max);
        exact_int_y &= y < 16_777_216.0;
        let prev = source.prev();
        // Share unchanged content/spans across widths and commits; omit full-doc `Rc<str>` copy when `TextEdit` rev hint is present.
        let mut keyed = no_pills_or_blocks.then(|| Keyed::new(Keyed::snapshot_source(self.last_paragraphs.as_deref(), prev, whole), content, keyed_hint, &layout_spans, layout_disjoint, style_key, start_flow, forced, width_top2, full_width_top2, exact_int_y));
        if let Some(k) = keyed.as_mut() {
            if input && can_defer { k.set_evict_meta(prev.and_then(|p| p.keyed.as_ref()).and_then(|pk| pk.lazy_meta.as_ref()), cache_key, spec, forced, allow_fw); }
            if let (Some(p), Some(b)) = (prev, bounds) { k.inherit_narrow_width(p, b, old_len, whole, self.shaped_epoch, rebreak, rebreak_first, max_width, align, spec.hanging_indent); }
            k.set_fallback_summary(final_primary_face, unclean_shaped);
            if !has_shaped_blank { k.cost_shaped.set(Some((shaped_bytes, shaped_count))); }
            #[cfg(debug_assertions)]
            if paragraphs.len() <= 1024 {
                let actual = paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count() as u32;
                debug_assert_eq!(unclean_shaped, actual);
            }
        }
        let id = types::ParagraphLayoutId::next();
        let lazy_ascii = (waiting > 0)
            .then(|| ascii.take().flatten().or_else(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)))
            .flatten();
        let lazy = lazy_ascii.map(|ascii| {
            rebreak_reuse::finish_layout_lazy(
                rebreak_reuse::LayoutLazyCtx {
                    spec, scale, max_width, whole, cache_key, style_key, forced, start_flow,
                    layout_spans: &layout_spans, layout_disjoint, can_fw_now,
                    inherit_wrap: !rebreak_first && can_defer && !spec.by_line && layout_spans.is_empty(),
                    epoch_start, stamped_epoch, family_features_hash, id, has_shaped_blank,
                    shaped_bytes, shaped_count, waiting, has_fixed_wrap_runs, bounds, at,
                    tail_first_start, tail_len, old_tail_start, tail_delta,
                },
                keyed.as_ref(), self.last_paragraphs.as_deref(), &mut source, ascii, wrap_stage,
            )
        });
        source.finish(&mut self.layouts);
        let text_indent_px = line_break::indent_px(spec.text_indent, scale);
        let stored_ll: Box<[LineLayout]> = if trimmed_ll.is_empty() { Box::default() } else { trimmed_ll.iter().map(|ll| ll.normalized()).collect() };
        (ParagraphLayout { id, paragraphs: Rc::new(paragraphs), line_widgets: placed_widgets, width, full_width, height: y as f32, max_width, align, text_indent: spec.text_indent, text_indent_px, hanging_indent: spec.hanging_indent, line_layouts: stored_ll, scale, code_block: spec.code_block, whole, shaped_epoch: std::cell::Cell::new(stamped_epoch), newline, blank_box, disjoint_spans, span_proof, keyed, lazy }, was_promoted)
    }

}
