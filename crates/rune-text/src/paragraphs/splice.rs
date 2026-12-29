//! Incremental plain-block paragraph splicing, supporting both settled and partially-filled
//! (`Lazy`) documents as well as single-owner in-place `Vec<Paragraph>` transfer.

use super::*;

mod classify;
mod two;
pub(super) use two::{SpliceLazyOverride, verified_edit_bounds};
#[cfg(test)]
pub(super) use two::take_two_splice_hits;
#[cfg(test)]
pub(super) use classify::{CLASSIFIED_SPLICE_MAX_BYTES, CLASSIFIED_SPLICE_MAX_NEWLINES};
pub(super) use classify::eager_edit_newline_cap;
use classify::{
    SplicedLazyCtx, can_classify_eager_splice, can_splice_waiting_old_mid, finish_spliced_lazy,
    has_waiting_outside, mid_shaped_cost_delta, take_dirty_found, take_dirty_paragraphs,
};

#[cfg(test)]
thread_local! {
    static TAIL_RECORDS_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TAIL_LAYOUT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MID_SPLICE_FALLBACK_MASK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[inline]
fn note_tail_record_visited() {
    #[cfg(test)]
    TAIL_RECORDS_VISITED.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn note_tail_layout_read() {
    #[cfg(test)]
    TAIL_LAYOUT_READS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(super) fn take_tail_records_visited() -> usize {
    TAIL_RECORDS_VISITED.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn take_tail_layout_reads() -> usize {
    TAIL_LAYOUT_READS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn set_mid_splice_fallback_mask(mask: u32) { MID_SPLICE_FALLBACK_MASK.with(|c| c.set(mask)); }

/// Result of [`TextSystem::try_splice_paragraphs`]: either an incremental splice succeeded,
/// the edit fell outside the fast splice preconditions (`Fallback`, keeping `ReuseBounds`), or
/// `LazyContent::splice_checked` detected mismatched retained bytes (`RejectBounds`, requiring
/// `lay_out_paragraphs` to drop `ReuseBounds` and re-key from scratch).
#[allow(clippy::large_enum_variant)]
pub(super) enum SpliceOutcome {
    Spliced(ParagraphLayout),
    Fallback,
    RejectBounds,
}

impl TextSystem {
    /// Pooled or single-owner in-place splice path for plain-block incremental edits (including
    /// edits to already-shaped paragraphs while offscreen `Lazy` lines are still waiting): keys
    /// only the dirty `1..=K` paragraphs into a persistent thread-local scratch `Vec`, splices
    /// either in place on a uniquely owned `ParagraphLayout` or into a recycled `Vec<Paragraph>`
    /// from the 4-slot pool, retires/recycles superseded paragraph layouts, updates piece-backed
    /// `LazyContent` in O(1), and skips tail `y`/`line_offset` recomputation when the dirty
    /// region's height and visual line count are unchanged.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_splice_paragraphs(
        &mut self,
        spec: &TextInput<'_>,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        (whole, cache_key): (u64, u64),
        prev: &mut Option<Rc<ParagraphLayout>>,
        take_owned_key: Option<u64>,
        other: Option<&ParagraphLayout>,
        bounds: ReuseBounds,
        hint: Option<EditHint>,
        layout_spans: &[Span],
        layout_disjoint: bool,
        disjoint_spans: bool,
        span_proof: SpanProof,
        style_key: u64,
        forced: Option<Flow>,
        start_flow: Flow,
        can_defer: bool,
        lazy_override: SpliceLazyOverride,
    ) -> SpliceOutcome {
        let Some(prev_ref) = prev.as_deref() else {
            return SpliceOutcome::Fallback;
        };
        let (content, style) = (spec.content, spec.style);
        let doc_new_len = match &lazy_override { SpliceLazyOverride::Intermediate(n) => *n, _ => content.len() };
        let allow_converge = matches!(lazy_override, SpliceLazyOverride::Check);
        let (bytes, ps) = (content.as_bytes(), &prev_ref.paragraphs);
        let (head_len, mut tail_start, delta) = (bounds.head_len, bounds.tail_start, bounds.byte_delta);
        let entering = bounds.entering;
        let old_mid_all_shaped = ps[head_len..tail_start].iter().all(Paragraph::is_shaped);
        let allow_fw = lazy::FixedWrapCfg::input_eligible(input, spec, align, can_defer);
        if let Some(pl) = prev_ref.lazy.as_deref() {
            let can_fw_now = allow_fw && layout_spans.is_empty() && max_width.is_some_and(|w| w.is_finite() && w > 0.0) && scale.is_finite() && scale > 0.0;
            if !can_defer || !pl.has_config_parity(spec, scale, style_key, forced, start_flow) || (pl.has_fixed_wrap_runs && !can_fw_now) {
                return SpliceOutcome::Fallback;
            }
            if !old_mid_all_shaped && !can_splice_waiting_old_mid(spec, input, max_width, &ps[head_len..tail_start]) {
                if matches!(lazy_override, SpliceLazyOverride::Check)
                    && let Some((split_pl, sb)) = classify::try_split_for_single_splice(prev_ref, spec, input, max_width, layout_spans.is_empty(), bounds, start_flow, self.font_state.family_features_hash)
                {
                    let mut split_rc = Some(Rc::new(split_pl));
                    return self.try_splice_paragraphs(spec, input, scale, max_width, align, (whole, cache_key), &mut split_rc, Some(cache_key), other, sb, hint, layout_spans, layout_disjoint, disjoint_spans, span_proof, style_key, forced, start_flow, can_defer, lazy_override);
                }
                return SpliceOutcome::Fallback;
            }
        }
        let at = if head_len == 0 { 0 } else { next_line_start(bytes, prev_ref.paragraph(head_len - 1).expect("head").end_byte()) };
        let head_flow = if head_len == 0 { start_flow } else { ps[head_len - 1].flow() };
        let mut t_new = if tail_start < ps.len() {
            let Some(tn) = prev_ref.paragraph_start_byte(tail_start).expect("tail").checked_add_signed(delta) else {
                return SpliceOutcome::RejectBounds;
            };
            tn
        } else {
            doc_new_len
        };
        let dirty_end = if tail_start < ps.len() {
            let sep = if t_new >= 2 && bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
            let Some(de) = t_new.checked_sub(sep) else {
                return SpliceOutcome::RejectBounds;
            };
            de
        } else {
            doc_new_len
        };
        if dirty_end < at {
            return SpliceOutcome::Fallback;
        }
        let dirty_newlines = if can_defer && dirty_end - at >= LAZY_MIN {
            count_newlines(&bytes[at..dirty_end])
        } else {
            0
        };
        let newline_cap = eager_edit_newline_cap(
            spec,
            input,
            max_width,
            prev_ref.lazy.as_deref().map(|l| l.ascii.as_ref()),
        );
        let classify_defer = can_defer && dirty_newlines >= newline_cap;
        if classify_defer
            && !can_classify_eager_splice(spec, max_width, dirty_newlines, dirty_end - at)
        {
            return SpliceOutcome::Fallback;
        }
        let Some(prev_keyed_ref) = prev_ref.keyed.as_ref() else {
            return SpliceOutcome::Fallback;
        };
        let (old_len, prev_lazy_meta) = (prev_keyed_ref.doc_len, prev_keyed_ref.lazy_meta.clone());
        let mut t_old = if tail_start < ps.len() { prev_ref.paragraph_start_byte(tail_start).expect("tail") } else { old_len };
        let mut verified_lazy_content = match lazy_override {
            SpliceLazyOverride::Check => match prev_ref.lazy.as_deref() {
                Some(pl) => {
                    if at > t_old || at > t_new { return SpliceOutcome::RejectBounds; }
                    match pl.content.splice_checked(old_len, at, t_old, &content[at..t_new], content, bounds.certified) {
                        Some(c) => Some(c),
                        None => return SpliceOutcome::RejectBounds,
                    }
                }
                None => None,
            },
            SpliceLazyOverride::Intermediate(_) => prev_ref.lazy.as_deref().map(|pl| pl.content.clone()),
            SpliceLazyOverride::Preverified(c) => c,
        };
        let epoch_start = self.shaped_epoch;
        let probe_ascii = if classify_defer {
            prev_ref
                .lazy
                .as_deref()
                .map(|lz| lz.ascii.clone())
                .or_else(|| self.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features))
                .filter(|a| !spec.by_line || a.fixed_pitch)
        } else {
            None
        };
        if let Some(m) = probe_ascii.as_deref() {
            self.warm_ascii_span_cells(m, style, scale, spec.wrap_anywhere, spec.element_features, layout_spans, layout_disjoint);
        }
        let mut wrap_stage = lazy::WrapStage::for_existing(
            prev_ref.lazy.as_deref().filter(|_| prev_ref.shaped_epoch.get() == epoch_start).and_then(|lz| lz.wrap_cache.as_ref()),
            None,
        );
        let has_probe_runs = probe_ascii.is_some();
        let probe_runs = if let Some(m) = probe_ascii.as_deref() {
            let fixed_wrap = (allow_fw && layout_spans.is_empty()).then(|| lazy::FixedWrapCfg::from_ascii(m, style.family, scale, max_width, spec.mono_tab_columns, spec.wrap_anywhere).and_then(|c| c.with_hanging(spec.hanging_indent))).flatten();
            Some(Runs { ascii: m, max_width, edit: true, eager: (EAGER_START, EAGER_END), pairs: None, fixed_wrap, wrap_stage: fixed_wrap.is_some().then_some(&mut wrap_stage), wrap_lookup: None })
        } else { None };
        let mut dirty_found = take_dirty_found();
        dirty_found.clear();
        key_paragraphs(spec, layout_spans, style_key, layout_disjoint, at, dirty_end, head_flow, forced, probe_runs, &mut self.line_scan, &mut dirty_found);
        // For newly eligible `LAZY_MIN..=CLASSIFIED_SPLICE_MAX_NEWLINES` pastes, immediately fall
        // back on any tail direction flip so `lay_out_paragraphs` defers a neutral waiting tail
        // via `tail_runs`.
        if dirty_newlines >= LAZY_MIN
            && tail_start < ps.len()
            && dirty_found.last().map_or(head_flow, |f| f.2) != entering
        {
            return SpliceOutcome::Fallback;
        }
        // Bounded shaped-tail direction convergence: when a direction flip reaches `tail_start`,
        // advance across up to `LAZY_MIN` already-shaped tail paragraphs until a strong character
        // restores `entering` flow; if a waiting run or `LAZY_MIN` is reached, fall back so
        // `lay_out_paragraphs` can defer the remaining neutral tail via `tail_runs`.
        let mut converged_steps = 0usize;
        if tail_start < ps.len() && dirty_found.last().map_or(head_flow, |f| f.2) != entering {
            let mut st = TailConvergeState { tail_start, entering, t_old, t_new };
            let cfg = TailConverge { spec, layout_spans, layout_disjoint, style_key, head_flow, forced, allow_converge, certified: bounds.certified, at, old_len, doc_new_len, delta };
            match self.converge_tail_flow(prev_ref, &cfg, &mut st, &mut dirty_found) {
                ConvergeOutcome::Converged { steps, verified_lazy } => {
                    (tail_start, t_old, t_new, converged_steps) = (st.tail_start, st.t_old, st.t_new, steps);
                    if let Some(c) = verified_lazy { verified_lazy_content = Some(c); }
                }
                ConvergeOutcome::Fallback => return SpliceOutcome::Fallback,
                ConvergeOutcome::RejectBounds => return SpliceOutcome::RejectBounds,
            }
        }
        let old_mid = &ps[head_len..tail_start];
        let old_mid_waiting = if old_mid_all_shaped {
            0
        } else {
            old_mid.iter().filter(|p| !p.is_shaped()).count()
        };
        let new_mid_waiting = if has_probe_runs {
            dirty_found.iter().filter(|f| f.5.is_some()).count()
        } else {
            0
        };
        let (still_waiting, next_waiting) = match prev_ref.lazy.as_deref() {
            None => (new_mid_waiting > 0, Some(new_mid_waiting)),
            Some(pl) if pl.waiting_stats.0 == prev_ref.id => {
                let Some(outside) = pl.waiting_stats.1.checked_sub(old_mid_waiting) else {
                    return SpliceOutcome::Fallback;
                };
                let total = outside + new_mid_waiting;
                (total > 0, Some(total))
            }
            Some(_) if new_mid_waiting > 0 || old_mid_all_shaped => (true, None),
            Some(_) => match has_waiting_outside(ps, head_len, tail_start) {
                Some(rem) => (rem, (!rem).then_some(0)),
                None => return SpliceOutcome::Fallback,
            },
        };

        // All preconditions verified: this splice is committed to succeed. Capture read-only state
        // from `prev_ref` before optionally unwrapping it for in-place `Vec<Paragraph>` reuse.
        let dirty_len = dirty_found.len();
        let old_mid_len = old_mid.len();
        let before_mid = dirty_found
            .iter()
            .zip(old_mid)
            .take_while(|(f, o)| f.5.is_none() && o.is_shaped() && f.3 == o.key)
            .count();
        let after_mid = dirty_found[before_mid..]
            .iter()
            .rev()
            .zip(old_mid[before_mid..].iter().rev())
            .take_while(|(f, o)| f.5.is_none() && o.is_shaped() && f.3 == o.key)
            .count();

        let prev_id = prev_ref.id;
        let prev_para_len = ps.len();
        let prev_cost_units = prev_keyed_ref.cost_units.get();
        let prev_cost_shaped = prev_keyed_ref.cost_shaped.get();
        let prev_was_settled = prev_ref.lazy.is_none()
            && prev_ref.line_widgets.is_empty()
            && prev_ref.line_layouts.is_empty();
        let prev_has_shaped = ps.first().is_some_and(Paragraph::is_shaped);
        let prev_height = prev_ref.height;
        let prev_text_indent_px = prev_ref.text_indent_px;
        let prev_newline = prev_ref.newline;
        let prev_blank_box = prev_ref.blank_box;
        let prev_primary = prev_keyed_ref.primary_face;
        let prev_unclean = prev_keyed_ref.unclean_shaped;
        let can_mark_clean = self.font_state.script_fallbacks.is_empty() && !self.has_measurer();
        let waiting_line_h = prev_ref
            .lazy
            .as_deref()
            .map(|l| l.ascii.height)
            .or_else(|| probe_ascii.as_deref().map(|a| a.height));
        let prev_shifts = prev_keyed_ref.shifts.clone();
        let prev_exact_int_y = prev_keyed_ref.exact_int_y;
        let prev_total_lines = prev_ref.total_visual_lines_u64();
        let mut exact_int_y = prev_exact_int_y;
        let mut y = if head_len == 0 {
            0.0f64
        } else if exact_int_y {
            let head_y = match prev_ref.paragraph(head_len) {
                Some(next_p) => f64::from(next_p.y),
                None => {
                    let last = prev_ref.paragraph(head_len - 1).expect("head");
                    f64::from(last.y) + f64::from(last.height)
                }
            };
            #[cfg(debug_assertions)]
            if head_len <= 1024 {
                let sum = ps[..head_len].iter().fold(0.0f64, |acc, p| lazy::advance_paragraph_y(acc, p, waiting_line_h));
                debug_assert_eq!(head_y, sum);
            }
            head_y
        } else {
            let mut sum = 0.0f64;
            for p in &ps[..head_len] { sum = lazy::advance_paragraph_y(sum, p, waiting_line_h); }
            sum
        };
        let mut line_offset = if head_len == 0 {
            0u32
        } else {
            let last_head = prev_ref.paragraph(head_len - 1).expect("head");
            last_head.line_offset.saturating_add(flow::para_visual_lines(last_head.raw).min(u32::MAX as usize) as u32)
        };
        let (mut prev_tail_y, mut prev_tail_line_offset) = (y, line_offset);
        let (mut old_max_hits_w, mut old_touched_sec_w) = (0u32, false);
        let (mut old_max_hits_fw, mut old_touched_sec_fw) = (0u32, false);
        let (prev_w_top2, prev_fw_top2) = (prev_keyed_ref.width_top2, prev_keyed_ref.full_width_top2);
        let can_share_blank = !spec.is_byte_order() && spec.hanging_indent.is_none() && spec.text_indent == 0.0;
        let seed_blank = |p: &Paragraph, byte_at: usize| {
            (can_share_blank && p.is_shaped() && p.is_blank() && p.flow() == Flow::Ltr && p.y_frac == 0.0
                && (layout_spans.is_empty() || spans_in(layout_spans, byte_at, byte_at, &[], layout_disjoint).next().is_none()))
                .then(|| (p.layout.clone(), p.height, p.widths))
        };
        let mut shared_blank: Option<(Rc<BrokenParagraph>, f32, [f32; 2])> = head_len
            .checked_sub(1)
            .and_then(|i| prev_ref.paragraph(i).and_then(|rp| seed_blank(rp.raw, rp.start_byte())))
            .or_else(|| prev_ref.paragraph(tail_start).and_then(|rp| rp.start_byte().checked_add_signed(delta).and_then(|at| seed_blank(rp.raw, at))));
        let outside_blank_addr = shared_blank.as_ref().map(|(l, _, _)| Rc::as_ptr(l).addr());
        let mut old_mid_unclean = 0u32;
        for old_p in old_mid {
            prev_tail_y = lazy::advance_paragraph_y(prev_tail_y, old_p, waiting_line_h);
            if old_p.is_shaped() && !old_p.is_base_clean() {
                old_mid_unclean = old_mid_unclean.saturating_add(1);
            }
            prev_tail_line_offset = prev_tail_line_offset.saturating_add(flow::para_visual_lines(old_p).min(u32::MAX as usize) as u32);
            if old_p.widths[0] == prev_w_top2.max {
                old_max_hits_w = old_max_hits_w.saturating_add(1);
            } else if prev_w_top2.second > 0.0 && old_p.widths[0] == prev_w_top2.second {
                old_touched_sec_w = true;
            }
            if old_p.widths[1] == prev_fw_top2.max {
                old_max_hits_fw = old_max_hits_fw.saturating_add(1);
            } else if prev_fw_top2.second > 0.0 && old_p.widths[1] == prev_fw_top2.second {
                old_touched_sec_fw = true;
            }
        }

        // Build the dirty replacement paragraphs while `prev_ref` is still borrowed for `kept`.
        let line = style.line_px() * scale;
        let geom = (scale, max_width, align, line);
        let pretty = spec.by_line && spec.pretty && !input;
        let pretty_active = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let (mut new_w_top2, mut new_fw_top2) = (types::Top2Width::default(), types::Top2Width::default());
        let (mut new_mid_unclean, mut new_mid_has_fw) = (0u32, false);
        let (mut has_stale_unclean_mid, mut fresh_unclean_epoch) = (false, None);
        let mut new_mid = take_dirty_paragraphs(dirty_len);
        for (idx, &(a, b, flow, key, _, run)) in dirty_found.iter().enumerate() {
            if let Some(r) = run {
                let ascii = probe_ascii.as_deref().expect("waiting run requires probe_ascii");
                let line_h = ascii.height;
                new_mid_has_fw |= r.fixed_wrap;
                new_w_top2.push(r.widths[0]);
                new_fw_top2.push(r.widths[1]);
                exact_int_y &= line_h.fract() == 0.0 && r.height.fract() == 0.0;
                let para = Paragraph::waiting_record(a, b, y, r.height, r.widths[0], key, None, ascii.empty.clone(), r.lines, line_offset, flow, true).with_waiting_meta(r.widths[1], r.fixed_wrap);
                line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
                y = lazy::advance_paragraph_y(y, &para, Some(line_h));
                new_mid.push(para);
                continue;
            }
            let k = head_len + idx;
            let kept = if idx < before_mid {
                Some(&old_mid[idx])
            } else if idx >= dirty_len - after_mid {
                Some(&old_mid[old_mid_len - (dirty_len - idx)])
            } else {
                None
            };
            let twin = other.and_then(|o| o.paragraphs.get(k)).filter(|o| !pretty_active && o.key == key && o.is_shaped());
            let blank_eligible = can_share_blank && a == b && flow == Flow::Ltr
                && (layout_spans.is_empty() || spans_in(layout_spans, a, b, &[], layout_disjoint).next().is_none());
            let words = &content[a..b];
            let mut shaped_fresh = false;
            let (mut layout, mut height, mut widths) = match (kept, twin) {
                (Some(o), _) => {
                    if blank_eligible && shared_blank.is_none() && o.y_frac == 0.0 {
                        shared_blank = Some((o.layout.clone(), o.height, o.widths));
                    }
                    (o.layout.clone(), o.height, o.widths)
                }
                (None, Some(o)) => {
                    if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &shared_blank {
                        (blank_l.clone(), *blank_h, *blank_w)
                    } else {
                        let mut l = o.layout.clone();
                        if spec.redacted { l.redacted.set(true); }
                        let (h, w) = self.rebreak_plain_layout(spec, geom, &mut l, words, 0.0, (a == b, false));
                        if blank_eligible && l.len() <= 1 { shared_blank = Some((l.clone(), h, w)); }
                        (l, h, w)
                    }
                }
                (None, None) => {
                    if blank_eligible && let Some((blank_l, blank_h, blank_w)) = &shared_blank {
                        (blank_l.clone(), *blank_h, *blank_w)
                    } else {
                        let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                        let spans_vec: Vec<Span> = if layout_spans.is_empty() { Vec::new() } else { spans_in(layout_spans, a, b, &[], layout_disjoint).collect() };
                        let para_in = TextInput { shape_key: Some(key), hanging_indent: spec.hanging_indent, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, word_break: spec.word_break, word_spacing: spec.word_spacing, font_width: spec.font_width, font_synthesis: spec.font_synthesis, wrap_anywhere: spec.wrap_anywhere, wrap_trailing_spaces: spec.wrap_trailing_spaces, pretty, dir: para_dir, language: spec.language, redacted: spec.redacted, ..TextInput::plain(words, &spans_vec, style) };
                        let prev_hint = match old_mid { [only] if dirty_len == 1 && only.is_shaped() => Some(&*only.layout), _ => None };
                        #[cfg(test)]
                        if idx < 32 && MID_SPLICE_FALLBACK_MASK.with(|c| { let b = 1u32 << idx; let m = c.get(); c.set(m & !b); m & b != 0 }) { self.invalidate_for_system_fallback(); }
                        let l = self.layout_input_with_prev(&para_in, scale, max_width, align, Keep::Owned, prev_hint);
                        shaped_fresh = true;
                        let (h, w) = (if a == b { l.height().max(line) } else { l.height() }, [l.width(), l.full_width()]);
                        if blank_eligible && l.len() <= 1 { shared_blank = Some((l.clone(), h, w)); }
                        (l, h, w)
                    }
                }
            };
            let want_frac = if layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
            if (want_frac - kept.map_or(0.0, |o| o.y_frac)).abs() > 1e-5 {
                (height, widths) = self.rebreak_plain_layout(spec, geom, &mut layout, words, want_frac, (a == b, true));
            }
            let py = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
            new_w_top2.push(widths[0]);
            new_fw_top2.push(widths[1]);
            exact_int_y &= height.fract() == 0.0;
            let base_clean = if let Some(o) = kept {
                can_mark_clean && prev_primary.is_some() && o.is_base_clean()
            } else {
                let no_para_overrides = can_mark_clean
                    && (layout_spans.is_empty() || spans_in(layout_spans, a, b, &[], layout_disjoint).next().is_none());
                prev_primary.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&layout, words, pf, no_para_overrides))
            };
            if !base_clean {
                new_mid_unclean = new_mid_unclean.saturating_add(1);
                has_stale_unclean_mid |= !shaped_fresh
                    || self.shaped_epoch == epoch_start
                    || *fresh_unclean_epoch.get_or_insert(self.shaped_epoch) != self.shaped_epoch;
            }
            let para = Paragraph::shaped_record(a, b, py, want_frac, height, widths, key, None, layout, line_offset, flow, base_clean);
            line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
            y = lazy::advance_paragraph_y(y, &para, waiting_line_h);
            exact_int_y &= y.fract() == 0.0;
            new_mid.push(para);
        }
        drop(shared_blank);
        let (old_mid_shaped_bytes, old_mid_shaped_count, new_mid_shaped_bytes, new_mid_shaped_count, mid_has_blank) =
            mid_shaped_cost_delta(old_mid, &new_mid, outside_blank_addr);
        drop(dirty_found);

        // Attempt single-owner ownership transfer of `prev` so `paragraphs` splices in place.
        let owned_pl = if let (Some(prev_key), Some(p_rc)) = (take_owned_key, prev.as_ref()) {
            let in_cache = self.paragraphs.get(&prev_key).is_some_and(|e| Rc::ptr_eq(&e.value, p_rc));
            let in_last = self.last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, p_rc));
            let expected = 1 + usize::from(in_cache) + usize::from(in_last);
            if Rc::strong_count(p_rc) == expected {
                let p_rc = prev.take().expect("checked Some");
                if in_last {
                    self.last_paragraphs = None;
                }
                if in_cache {
                    drop(self.paragraphs.remove_for_inplace(&prev_key));
                }
                match Rc::try_unwrap(p_rc) {
                    Ok(pl) => Some(pl),
                    Err(rc) => {
                        *prev = Some(rc);
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let tail_new_start = head_len + dirty_len;
        let (mut paragraphs, tail_count, prev_lazy_rc) = if let Some(pl) = owned_pl {
            let mut vec = match Rc::try_unwrap(pl.paragraphs) {
                Ok(v) => v,
                Err(rc) => (*rc).clone(),
            };
            let tail_count = vec.len() - tail_start;
            let sup_end = old_mid_len.saturating_sub(after_mid);
            let defer_sup = sup_end.saturating_sub(before_mid) > crate::layout::cache::RETIRE_SYNC_SHAPED_CAP;
            let mut retired_mid = if defer_sup { Vec::with_capacity(sup_end.saturating_sub(before_mid)) } else { Vec::new() };
            let mut retire = |idx: usize, old_p: Paragraph| {
                if idx >= before_mid && idx < sup_end && old_p.is_shaped() {
                    if defer_sup { retired_mid.push(old_p); } else { self.layouts.recycle_owned_layout(old_p.layout); }
                }
            };
            if dirty_len == old_mid_len {
                for (idx, new_p) in new_mid.drain(..).enumerate() { retire(idx, std::mem::replace(&mut vec[head_len + idx], new_p)); }
            } else {
                types::reserve_paragraph_growth(&mut vec, dirty_len.saturating_sub(old_mid_len));
                for (idx, old_p) in vec.splice(head_len..tail_start, new_mid.drain(..)).enumerate() { retire(idx, old_p); }
            }
            if !retired_mid.is_empty() { self.layouts.enqueue_retired_vec(retired_mid, true); }
            (vec, tail_count, pl.lazy)
        } else {
            let prev_ref = prev.as_deref().expect("prev still present on borrowed path");
            let ps = &prev_ref.paragraphs;
            let tail_count = ps.len() - tail_start;
            let mut paragraphs = types::take_paragraph_vec(head_len + dirty_len + tail_count);
            paragraphs.extend_from_slice(&ps[..head_len]);
            paragraphs.append(&mut new_mid);
            paragraphs.extend_from_slice(&ps[tail_start..]);
            (paragraphs, tail_count, prev_ref.lazy.clone())
        };
        drop(new_mid);

        let mut any_tail_rebroken = false;
        let (next_shifts, total_height) = if tail_count == 0 {
            let next_shifts = if prev_shifts.is_empty() {
                types::ShiftTable::Empty
            } else if let Some(s) = prev_shifts.try_splice(prev_para_len, head_len, tail_start, dirty_len, types::ShiftDelta::ZERO) {
                s
            } else {
                types::materialize_prefix(&mut paragraphs[..head_len], &prev_shifts);
                types::ShiftTable::Empty
            };
            (next_shifts, y as f32)
        } else {
            let delta_i32 = (old_len <= i32::MAX as usize && doc_new_len <= i32::MAX as usize)
                .then(|| i32::try_from(delta).ok())
                .flatten();
            let lazy_shift: Option<(types::ShiftDelta, f32)> = delta_i32.and_then(|d_byte| {
                if y == prev_tail_y && line_offset == prev_tail_line_offset {
                    return Some((types::ShiftDelta { d_byte, d_y: 0, d_line: 0 }, prev_height));
                }
                let d_y_f64 = y - prev_tail_y;
                let new_total_y = f64::from(prev_height) + d_y_f64;
                if !(prev_exact_int_y
                    && exact_int_y
                    && prev_height < 16_777_216.0
                    && y >= 0.0
                    && y < 16_777_216.0
                    && d_y_f64.is_finite()
                    && d_y_f64.fract() == 0.0
                    && d_y_f64.abs() < 16_777_216.0
                    && new_total_y >= 0.0
                    && new_total_y < 16_777_216.0
                    && prev_tail_line_offset < u32::MAX
                    && line_offset < u32::MAX
                    && prev_total_lines < u64::from(u32::MAX))
                {
                    return None;
                }
                let d_line_i64 = i64::from(line_offset) - i64::from(prev_tail_line_offset);
                let new_total_lines = i64::try_from(prev_total_lines).ok()?.checked_add(d_line_i64)?;
                if !(0..i64::from(u32::MAX)).contains(&new_total_lines) {
                    return None;
                }
                Some((
                    types::ShiftDelta { d_byte, d_y: i32::try_from(d_y_f64 as i64).ok()?, d_line: i32::try_from(d_line_i64).ok()? },
                    new_total_y as f32,
                ))
            });
            if let Some((add, total_h)) = lazy_shift {
                if let Some(spliced) = prev_shifts.try_splice(prev_para_len, head_len, tail_start, dirty_len, add) {
                    (spliced, total_h)
                } else {
                    types::materialize_prefix(&mut paragraphs[..head_len], &prev_shifts);
                    let mut tail_cur = prev_shifts.cursor_at(tail_start);
                    for (i, p) in paragraphs[tail_new_start..].iter_mut().enumerate() {
                        note_tail_record_visited();
                        p.apply_shift_with_add(tail_cur.delta_at(tail_start + i), add);
                    }
                    (types::ShiftTable::Empty, total_h)
                }
            } else {
                let cfg = TailRelayoutCfg { spec, geom, prev_shifts: &prev_shifts, waiting_line_h, head_len, tail_start, tail_new_start, delta };
                let (end_y, rebroken) = self.relayout_tail_paragraphs(&cfg, &mut paragraphs, y, line_offset, &mut exact_int_y);
                any_tail_rebroken = rebroken;
                (types::ShiftTable::Empty, end_y)
            }
        };

        let (width_top2, full_width_top2) = if !any_tail_rebroken
            && let Some(wt) = prev_w_top2.try_update(old_max_hits_w, old_touched_sec_w, new_w_top2)
            && let Some(fwt) = prev_fw_top2.try_update(old_max_hits_fw, old_touched_sec_fw, new_fw_top2)
        {
            (wt, fwt)
        } else {
            types::Top2Width::scan_paragraphs(&paragraphs)
        };
        #[cfg(debug_assertions)]
        if paragraphs.len() <= 1024 {
            debug_assert_eq!((width_top2, full_width_top2), types::Top2Width::scan_paragraphs_uncounted(&paragraphs));
        }
        let (width, full_width) = (width_top2.max, full_width_top2.max);
        exact_int_y &= total_height < 16_777_216.0;
        let (stamped_epoch, final_primary) = if self.shaped_epoch == epoch_start {
            (self.shaped_epoch, prev_primary)
        } else {
            let clean_eligible = prev_lazy_rc.is_none() && !still_waiting && prev_unclean == old_mid_unclean
                && !has_stale_unclean_mid && fresh_unclean_epoch.is_none_or(|e| e == self.shaped_epoch);
            let res = self.advance_fallback_epoch(&FallbackEpochCtx { style, scale, epoch_start, prev_primary, prev_newline, prev_blank_box, clean_eligible });
            #[cfg(debug_assertions)]
            if res.0 != epoch_start && paragraphs.len() <= 1024 {
                debug_assert!(paragraphs[..head_len].iter().chain(&paragraphs[tail_new_start..]).all(|p| p.is_shaped() && p.is_base_clean()));
            }
            res
        };
        let unclean_shaped = prev_unclean.saturating_sub(old_mid_unclean).saturating_add(new_mid_unclean);
        #[cfg(debug_assertions)]
        if paragraphs.len() <= 1024 {
            let actual = paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count() as u32;
            debug_assert_eq!(unclean_shaped, actual);
        }
        let mut keyed = Keyed::new(self.last_paragraphs.as_deref(), content, hint, layout_spans, layout_disjoint, style_key, start_flow, forced, width_top2, full_width_top2, exact_int_y);
        keyed.doc_len = doc_new_len;
        if input && can_defer { keyed.set_evict_meta(prev_lazy_meta.as_ref(), cache_key, spec, forced, allow_fw); }
        keyed.set_shifts(next_shifts);
        keyed.set_fallback_summary(final_primary, unclean_shaped);
        #[cfg(debug_assertions)]
        if paragraphs.len() <= 1024 {
            let actual_waiting = paragraphs.iter().filter(|p| !p.is_shaped()).count();
            debug_assert_eq!(still_waiting, actual_waiting > 0);
            if let Some(nw) = next_waiting { debug_assert_eq!(nw, actual_waiting); }
        }
        let new_id = types::ParagraphLayoutId::next();
        let wrap_edit = classify::resolve_splice_wrap_edit(content, prev_lazy_rc.as_deref().map(|lz| &lz.content), old_len, input, old_mid_len, old_mid_waiting, layout_spans.is_empty(), converged_steps, wrap_stage.is_empty(), at, t_old, t_new, delta, bounds.edit_old);
        let next_lazy = finish_spliced_lazy(
            SplicedLazyCtx {
                spec, scale, max_width, whole, cache_key, style_key, forced, start_flow,
                layout_spans, layout_disjoint, last_paragraphs: self.last_paragraphs.as_deref(),
                prev_id, new_id, prev_para_len, new_para_len: paragraphs.len(), old_len, new_len: doc_new_len,
                prev_was_settled, prev_has_shaped, old_mid_all_shaped, prev_cost_units,
                prev_cost_shaped, old_mid_shaped_bytes, old_mid_shaped_count, new_mid_shaped_bytes,
                new_mid_shaped_count, mid_has_blank, any_tail_rebroken, still_waiting, next_waiting,
                new_mid_has_fw, allow_fw, wrap_edit, epoch_start, stamped_epoch,
                family_features_hash: self.font_state.family_features_hash,
            },
            &keyed, prev_lazy_rc, verified_lazy_content, probe_ascii, wrap_stage,
        );
        SpliceOutcome::Spliced(ParagraphLayout {
            id: new_id, paragraphs: Rc::new(paragraphs), line_widgets: Vec::new(), width, full_width,
            height: total_height, max_width, align, text_indent: spec.text_indent, text_indent_px: prev_text_indent_px,
            hanging_indent: spec.hanging_indent, line_layouts: Box::default(), scale, code_block: spec.code_block,
            whole, shaped_epoch: std::cell::Cell::new(stamped_epoch), newline: prev_newline, blank_box: prev_blank_box,
            disjoint_spans, span_proof, keyed: Some(keyed), lazy: next_lazy,
        })
    }

    #[cold]
    #[inline(never)]
    fn converge_tail_flow(&mut self, prev_ref: &ParagraphLayout, cfg: &TailConverge<'_, '_>, st: &mut TailConvergeState, dirty_found: &mut Vec<Found>) -> ConvergeOutcome {
        let (content, ps) = (cfg.spec.content, &prev_ref.paragraphs);
        let mut steps = 0usize;
        while st.tail_start < ps.len() && dirty_found.last().map_or(cfg.head_flow, |f| f.2) != st.entering {
            if !cfg.allow_converge || steps >= LAZY_MIN || !ps[st.tail_start].is_shaped() { return ConvergeOutcome::Fallback; }
            let tail_p = prev_ref.paragraph(st.tail_start).expect("tail");
            let (Some(p_start), Some(p_end)) = (tail_p.start_byte().checked_add_signed(cfg.delta), tail_p.end_byte().checked_add_signed(cfg.delta)) else {
                return ConvergeOutcome::RejectBounds;
            };
            if p_start > p_end || p_end > cfg.doc_new_len || !content.is_char_boundary(p_start) || !content.is_char_boundary(p_end) {
                return ConvergeOutcome::RejectBounds;
            }
            let cur_flow = dirty_found.last().map_or(cfg.head_flow, |f| f.2);
            key_paragraphs(cfg.spec, cfg.layout_spans, cfg.style_key, cfg.layout_disjoint, p_start, p_end, cur_flow, cfg.forced, None, &mut self.line_scan, dirty_found);
            st.entering = ps[st.tail_start].flow();
            st.tail_start += 1;
            steps += 1;
            st.t_old = if st.tail_start < ps.len() { prev_ref.paragraph_start_byte(st.tail_start).expect("tail") } else { cfg.old_len };
            st.t_new = if st.tail_start < ps.len() {
                let Some(tn) = prev_ref.paragraph_start_byte(st.tail_start).expect("tail").checked_add_signed(cfg.delta) else { return ConvergeOutcome::RejectBounds; };
                tn
            } else { cfg.doc_new_len };
        }
        let verified_lazy = if steps > 0 && let Some(pl) = prev_ref.lazy.as_deref() {
            if cfg.at > st.t_old || cfg.at > st.t_new { return ConvergeOutcome::RejectBounds; }
            match pl.content.splice_checked(cfg.old_len, cfg.at, st.t_old, &content[cfg.at..st.t_new], content, cfg.certified) {
                Some(c) => Some(c),
                None => return ConvergeOutcome::RejectBounds,
            }
        } else { None };
        ConvergeOutcome::Converged { steps, verified_lazy }
    }

    #[cold]
    #[inline(never)]
    fn rebreak_plain_layout(&mut self, spec: &TextInput<'_>, geom: (f32, Option<f32>, Alignment, f32), layout: &mut Rc<BrokenParagraph>, words: &str, want_frac: f32, flags: (bool, bool)) -> (f32, [f32; 2]) {
        let (scale, max_width, align, line) = geom;
        let (is_blank, rebind_id) = flags;
        let old_id = if rebind_id { crate::layout::id::of(layout) } else { None };
        let text = if spec.hanging_indent.reads_text() { words } else { "" };
        line_break::rebreak_rc_at_y_with_gaps(&mut self.engine_scratch, &mut self.layouts, layout, text, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], spec.style.size, scale, max_width, spec.wrap_anywhere, spec.wrap_trailing_spaces, align, f64::from(want_frac), &[]);
        let new_id = crate::layout::id::stamp(layout);
        if let Some(old_id) = old_id { self.rebind_incremental_layout_id(old_id, new_id); }
        (if is_blank { layout.height().max(line) } else { layout.height() }, [layout.width(), layout.full_width()])
    }

    #[cold]
    #[inline(never)]
    fn relayout_tail_paragraphs(&mut self, cfg: &TailRelayoutCfg<'_, '_>, paragraphs: &mut [Paragraph], mut y: f64, mut line_offset: u32, exact_int_y: &mut bool) -> (f32, bool) {
        types::materialize_prefix(&mut paragraphs[..cfg.head_len], cfg.prev_shifts);
        let content = cfg.spec.content;
        let mut tail_cur = cfg.prev_shifts.cursor_at(cfg.tail_start);
        let mut any_tail_rebroken = false;
        for (i, p) in paragraphs[cfg.tail_new_start..].iter_mut().enumerate() {
            note_tail_record_visited();
            let (old_s, old_e) = p.byte_range_shifted(tail_cur.delta_at(cfg.tail_start + i));
            let (new_s, new_e) = ((old_s as isize + cfg.delta) as usize, (old_e as isize + cfg.delta) as usize);
            p.set_bytes(new_s, new_e);
            let shaped = p.is_shaped();
            let multi = shaped && p.has_multiple_visual_lines();
            let want_frac = if multi { (y - y.floor()) as f32 } else { 0.0 };
            if multi && (want_frac - p.y_frac).abs() > 1e-5 {
                note_tail_layout_read();
                let words = if cfg.spec.hanging_indent.reads_text() { &content[new_s..new_e] } else { "" };
                let is_blank = p.is_blank();
                (p.height, p.widths) = self.rebreak_plain_layout(cfg.spec, cfg.geom, &mut p.layout, words, want_frac, (is_blank, true));
                p.refresh_visual_lines();
                *exact_int_y &= p.height.fract() == 0.0;
                any_tail_rebroken = true;
            }
            let (py, y_frac) = if !shaped { Paragraph::waiting_y_parts(y) } else { (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac) };
            p.set_placement(py, y_frac, line_offset);
            #[cfg(test)]
            if p.visual_lines_overflowed() { note_tail_layout_read(); }
            line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
            y = lazy::advance_paragraph_y(y, p, cfg.waiting_line_h);
            *exact_int_y &= y.fract() == 0.0;
        }
        (y as f32, any_tail_rebroken)
    }

    #[cold]
    #[inline(never)]
    fn advance_fallback_epoch(&mut self, cfg: &FallbackEpochCtx) -> (u64, Option<fallback_retain::PrimaryFace>) {
        let kept = self.is_system_fallback_epoch(cfg.epoch_start)
            .then(|| fallback_retain::resolve_stable_primary_face(self, cfg.style.family, cfg.style.weight, cfg.style.italic))
            .flatten()
            .filter(|&now| Some(now) == cfg.prev_primary);
        let advance = kept.is_some() && cfg.clean_eligible && !self.has_measurer() && self.font_state.script_fallbacks.is_empty() && {
            let (nl, bb) = fallback_retain::expected_blank_metrics(self, cfg.style, cfg.scale);
            nl.to_bits() == cfg.prev_newline.to_bits() && bb.map(f32::to_bits) == cfg.prev_blank_box.map(f32::to_bits)
        };
        (if advance { self.shaped_epoch } else { cfg.epoch_start }, kept)
    }
}

struct TailConverge<'a, 'b> {
    spec: &'a TextInput<'b>, layout_spans: &'a [Span], layout_disjoint: bool, style_key: u64,
    head_flow: Flow, forced: Option<Flow>, allow_converge: bool, certified: bool,
    at: usize, old_len: usize, doc_new_len: usize, delta: isize,
}

struct TailConvergeState { tail_start: usize, entering: Flow, t_old: usize, t_new: usize }

enum ConvergeOutcome { Converged { steps: usize, verified_lazy: Option<lazy::LazyContent> }, Fallback, RejectBounds }

struct TailRelayoutCfg<'a, 'b> {
    spec: &'a TextInput<'b>, geom: (f32, Option<f32>, Alignment, f32), prev_shifts: &'a types::ShiftTable,
    waiting_line_h: Option<f32>, head_len: usize, tail_start: usize, tail_new_start: usize, delta: isize,
}

struct FallbackEpochCtx {
    style: TextStyle, scale: f32, epoch_start: u64, prev_primary: Option<fallback_retain::PrimaryFace>,
    prev_newline: f32, prev_blank_box: [f32; 3], clean_eligible: bool,
}
