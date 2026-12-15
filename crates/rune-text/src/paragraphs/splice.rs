//! Incremental plain-block paragraph splicing, supporting both settled and partially-filled
//! (`Lazy`) documents as well as single-owner in-place `Vec<Paragraph>` transfer.

use super::*;

const MAX_DIRTY_SCRATCH_CAP: usize = 256;

thread_local! {
    static DIRTY_FOUND_SCRATCH: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
    static DIRTY_PARAGRAPHS_SCRATCH: std::cell::RefCell<Vec<Paragraph>> = const { std::cell::RefCell::new(Vec::new()) };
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

fn take_dirty_paragraphs(min_cap: usize) -> Vec<Paragraph> {
    let mut v = DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default())
        .unwrap_or_default();
    v.clear();
    if v.capacity() < min_cap {
        v.reserve(min_cap);
    }
    v
}

fn return_dirty_paragraphs(mut v: Vec<Paragraph>) {
    v.clear();
    if v.capacity() > MAX_DIRTY_SCRATCH_CAP {
        return;
    }
    DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = v;
            }
        })
        .ok();
}

pub(super) fn clear_dirty_scratch() {
    DIRTY_FOUND_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Vec::new();
            }
        })
        .ok();
    DIRTY_PARAGRAPHS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Vec::new();
            }
        })
        .ok();
}

const OUTSIDE_NEAR_PROBE: usize = 64;
const OUTSIDE_EXACT_SCAN_MAX: usize = 512;

/// Bounded O(1) check for whether any waiting (`!is_shaped()`) paragraph remains outside
/// `head_len..tail_start`. Returns `Some(true)` immediately when a near or dyadic probe hits a
/// waiting record, `Some(false)` when the outside slice fits within `OUTSIDE_EXACT_SCAN_MAX`
/// with none waiting, or `None` when proving all-shaped would require a linear scan.
fn has_waiting_outside(ps: &[Paragraph], head_len: usize, tail_start: usize) -> Option<bool> {
    let head_lo = head_len.saturating_sub(OUTSIDE_NEAR_PROBE);
    if ps[head_lo..head_len].iter().rev().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_hi = (tail_start + OUTSIDE_NEAR_PROBE).min(ps.len());
    if ps[tail_start..tail_hi].iter().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_len = ps.len().saturating_sub(tail_start);
    if head_len + tail_len <= OUTSIDE_EXACT_SCAN_MAX {
        return Some(
            ps[..head_lo].iter().any(|p| !p.is_shaped())
                || ps[tail_hi..].iter().any(|p| !p.is_shaped()),
        );
    }
    if head_lo > 0 {
        let hi = head_lo - 1;
        for idx in [0, hi / 4, hi / 2, hi - hi / 4] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    let rem_tail = ps.len().saturating_sub(tail_hi);
    if rem_tail > 0 {
        let span = rem_tail - 1;
        for idx in [tail_hi + span / 4, tail_hi + span / 2, tail_hi + span - span / 4, ps.len() - 1] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    None
}

/// Maximum number of dirty-region newlines that [`TextSystem::try_splice_paragraphs`] may shape
/// eagerly before falling back to `lay_out_paragraphs` for deferred run construction.
///
/// For editable, non-`by_line` fields at a definite positive width (`max_width > 0.0`) outside
/// narrow min-content mode, `key_paragraphs` shapes up to `EAGER_START + EAGER_END` (28) lines
/// (`0..=27` newlines) eagerly with zero deferred runs, so falling back at `LAZY_MIN` (8) only
/// rebuilds the paragraph list without deferring any lines.
pub(super) fn eager_edit_newline_cap(
    spec: &TextInput<'_>,
    input: bool,
    max_width: Option<f32>,
    ascii: Option<&AsciiLine>,
) -> usize {
    if input
        && !spec.by_line
        && max_width.is_some_and(|w| w > 0.0)
        && (spec.wrap_anywhere || ascii.is_none_or(|a| !a.narrow(max_width)))
    {
        EAGER_START + EAGER_END
    } else {
        LAZY_MIN
    }
}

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
    ) -> SpliceOutcome {
        let Some(prev_ref) = prev.as_deref() else {
            return SpliceOutcome::Fallback;
        };
        let (content, style) = (spec.content, spec.style);
        let (bytes, ps) = (content.as_bytes(), &prev_ref.paragraphs);
        let (head_len, mut tail_start, delta) = (bounds.head_len, bounds.tail_start, bounds.byte_delta);
        let mut entering = bounds.entering;
        let old_mid_all_shaped = ps[head_len..tail_start].iter().all(Paragraph::is_shaped);
        if let Some(pl) = prev_ref.lazy.as_deref() {
            if !can_defer || !pl.has_config_parity(spec, scale, style_key, forced, start_flow) {
                return SpliceOutcome::Fallback;
            }
            if !old_mid_all_shaped
                && (!input
                    || !max_width.is_none_or(|w| w > 0.0)
                    || !ps[head_len..tail_start].iter().all(|p| p.is_shaped() || p.lines == 1))
            {
                return SpliceOutcome::Fallback;
            }
        }
        let at = if head_len == 0 { 0 } else { next_line_start(bytes, ps[head_len - 1].end_byte()) };
        let head_flow = if head_len == 0 { start_flow } else { ps[head_len - 1].flow() };
        let mut t_new = if tail_start < ps.len() {
            let Some(tn) = ps[tail_start].start_byte().checked_add_signed(delta) else {
                return SpliceOutcome::RejectBounds;
            };
            tn
        } else {
            content.len()
        };
        let dirty_end = if tail_start < ps.len() {
            let sep = if t_new >= 2 && bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
            let Some(de) = t_new.checked_sub(sep) else {
                return SpliceOutcome::RejectBounds;
            };
            de
        } else {
            content.len()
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
        if can_defer && dirty_newlines >= newline_cap {
            return SpliceOutcome::Fallback;
        }
        let Some(prev_keyed_ref) = prev_ref.keyed.as_ref() else {
            return SpliceOutcome::Fallback;
        };
        let old_len = prev_keyed_ref.doc_len;
        let mut t_old = if tail_start < ps.len() { ps[tail_start].start_byte() } else { old_len };
        let mut verified_lazy_content = match prev_ref.lazy.as_deref() {
            Some(pl) => {
                if at > t_old || at > t_new {
                    return SpliceOutcome::RejectBounds;
                }
                match pl.content.splice_checked(old_len, at, t_old, &content[at..t_new], content, bounds.certified) {
                    Some(c) => Some(c),
                    None => return SpliceOutcome::RejectBounds,
                }
            }
            None => None,
        };
        let mut dirty_found = take_dirty_found();
        dirty_found.clear();
        key_paragraphs(spec, layout_spans, style_key, layout_disjoint, at, dirty_end, head_flow, forced, None, &mut self.line_scan, &mut dirty_found);
        // For newly eligible `LAZY_MIN..newline_cap` pastes, immediately fall back on any tail
        // direction flip so `lay_out_paragraphs` defers a neutral waiting tail via `tail_runs`.
        if dirty_newlines >= LAZY_MIN
            && tail_start < ps.len()
            && dirty_found.last().map_or(head_flow, |f| f.2) != entering
        {
            return_dirty_found(dirty_found);
            return SpliceOutcome::Fallback;
        }
        // Bounded shaped-tail direction convergence: when a direction flip reaches `tail_start`,
        // advance across up to `LAZY_MIN` already-shaped tail paragraphs until a strong character
        // restores `entering` flow; if a waiting run or `LAZY_MIN` is reached, fall back so
        // `lay_out_paragraphs` can defer the remaining neutral tail via `tail_runs`.
        let mut converged_steps = 0usize;
        while tail_start < ps.len() && dirty_found.last().map_or(head_flow, |f| f.2) != entering {
            if converged_steps >= LAZY_MIN || !ps[tail_start].is_shaped() {
                return_dirty_found(dirty_found);
                return SpliceOutcome::Fallback;
            }
            let (Some(p_start), Some(p_end)) = (
                ps[tail_start].start_byte().checked_add_signed(delta),
                ps[tail_start].end_byte().checked_add_signed(delta),
            ) else {
                return_dirty_found(dirty_found);
                return SpliceOutcome::RejectBounds;
            };
            if p_start > p_end || p_end > content.len() || !content.is_char_boundary(p_start) || !content.is_char_boundary(p_end) {
                return_dirty_found(dirty_found);
                return SpliceOutcome::RejectBounds;
            }
            let cur_flow = dirty_found.last().map_or(head_flow, |f| f.2);
            key_paragraphs(spec, layout_spans, style_key, layout_disjoint, p_start, p_end, cur_flow, forced, None, &mut self.line_scan, &mut dirty_found);
            entering = ps[tail_start].flow();
            tail_start += 1;
            converged_steps += 1;
            t_old = if tail_start < ps.len() { ps[tail_start].start_byte() } else { old_len };
            t_new = if tail_start < ps.len() {
                let Some(tn) = ps[tail_start].start_byte().checked_add_signed(delta) else {
                    return_dirty_found(dirty_found);
                    return SpliceOutcome::RejectBounds;
                };
                tn
            } else {
                content.len()
            };
        }
        if converged_steps > 0
            && let Some(pl) = prev_ref.lazy.as_deref()
        {
            if at > t_old || at > t_new {
                return_dirty_found(dirty_found);
                return SpliceOutcome::RejectBounds;
            }
            match pl.content.splice_checked(old_len, at, t_old, &content[at..t_new], content, bounds.certified) {
                Some(c) => verified_lazy_content = Some(c),
                None => {
                    return_dirty_found(dirty_found);
                    return SpliceOutcome::RejectBounds;
                }
            }
        }
        let still_waiting = if prev_ref.lazy.is_none() {
            false
        } else if old_mid_all_shaped {
            true
        } else if let Some(rem) = has_waiting_outside(ps, head_len, tail_start) {
            rem
        } else {
            return_dirty_found(dirty_found);
            return SpliceOutcome::Fallback;
        };
        let old_mid = &ps[head_len..tail_start];

        // All preconditions verified: this splice is committed to succeed. Capture read-only state
        // from `prev_ref` before optionally unwrapping it for in-place `Vec<Paragraph>` reuse.
        let dirty_len = dirty_found.len();
        let old_mid_len = old_mid.len();
        let before_mid = dirty_found
            .iter()
            .zip(old_mid)
            .take_while(|(f, o)| o.is_shaped() && f.3 == o.key)
            .count();
        let after_mid = dirty_found[before_mid..]
            .iter()
            .rev()
            .zip(old_mid[before_mid..].iter().rev())
            .take_while(|(f, o)| o.is_shaped() && f.3 == o.key)
            .count();

        let epoch_start = self.shaped_epoch;
        let prev_id = prev_ref.id;
        let prev_para_len = ps.len();
        let prev_cost_units = prev_keyed_ref.cost_units.get();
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
        let can_mark_clean = self.script_fallbacks.is_empty() && !self.has_measurer();
        let waiting_line_h = prev_ref.lazy.as_deref().map(|l| l.ascii.height);
        let mut exact_int_y = prev_keyed_ref.exact_int_y;
        let mut y = if head_len == 0 {
            0.0f64
        } else if exact_int_y {
            let head_y = match ps.get(head_len) {
                Some(next_p) => f64::from(next_p.y),
                None => f64::from(ps[head_len - 1].y) + f64::from(ps[head_len - 1].height),
            };
            #[cfg(debug_assertions)]
            if head_len <= 1024 {
                let sum = ps[..head_len].iter().fold(0.0f64, |acc, p| {
                    if p.is_shaped() {
                        acc + f64::from(p.height)
                    } else if let Some(lh) = waiting_line_h {
                        lazy::advance_waiting_y(acc, p.lines, lh)
                    } else {
                        acc + f64::from(p.height)
                    }
                });
                debug_assert_eq!(head_y, sum);
            }
            head_y
        } else {
            let mut sum = 0.0f64;
            for p in &ps[..head_len] {
                if p.is_shaped() {
                    sum += f64::from(p.height);
                } else if let Some(lh) = waiting_line_h {
                    sum = lazy::advance_waiting_y(sum, p.lines, lh);
                } else {
                    sum += f64::from(p.height);
                }
            }
            sum
        };
        let mut line_offset = if head_len == 0 {
            0u32
        } else {
            let last_head = &ps[head_len - 1];
            last_head.line_offset.saturating_add(flow::para_visual_lines(last_head).min(u32::MAX as usize) as u32)
        };
        let (mut prev_tail_y, mut prev_tail_line_offset) = (y, line_offset);
        let (mut old_max_hits_w, mut old_touched_sec_w) = (0u32, false);
        let (mut old_max_hits_fw, mut old_touched_sec_fw) = (0u32, false);
        let (prev_w_top2, prev_fw_top2) = (prev_keyed_ref.width_top2, prev_keyed_ref.full_width_top2);
        let (mut old_mid_shaped_bytes, mut old_mid_shaped_count, mut mid_has_blank) = (0usize, 0usize, false);
        let mut old_mid_unclean = 0u32;
        for old_p in old_mid {
            if old_p.is_shaped() {
                prev_tail_y += f64::from(old_p.height);
                old_mid_shaped_bytes += old_p.end_byte() - old_p.start_byte();
                old_mid_shaped_count += 1;
                mid_has_blank |= old_p.start == old_p.end || Rc::strong_count(&old_p.layout) > 1 || old_p.extra.is_some();
                if !old_p.is_base_clean() {
                    old_mid_unclean = old_mid_unclean.saturating_add(1);
                }
            } else {
                prev_tail_y = waiting_line_h.map_or(prev_tail_y + f64::from(old_p.height), |lh| {
                    lazy::advance_waiting_y(prev_tail_y, old_p.lines, lh)
                });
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
        let pretty = spec.by_line && spec.pretty && !input;
        let pretty_active = pretty && max_width.is_some() && !matches!(style.family, Family::Mono | Family::SystemMono);
        let can_share_blank = !spec.is_byte_order() && spec.hanging_indent.is_none() && spec.text_indent == 0.0;
        let seed_blank = |p: &Paragraph, byte_at: usize| {
            (can_share_blank && p.is_shaped() && p.start == p.end && p.flow() == Flow::Ltr && p.y_frac == 0.0
                && (layout_spans.is_empty() || spans_in(layout_spans, byte_at, byte_at, &[], layout_disjoint).next().is_none()))
                .then(|| (p.layout.clone(), p.height, p.widths))
        };
        let mut shared_blank: Option<(Rc<Layout<Ink>>, f32, [f32; 2])> = head_len
            .checked_sub(1)
            .and_then(|i| seed_blank(&ps[i], ps[i].start_byte()))
            .or_else(|| ps.get(tail_start).and_then(|p| p.start_byte().checked_add_signed(delta).and_then(|at| seed_blank(p, at))));
        let (mut new_w_top2, mut new_fw_top2) = (types::Top2Width::default(), types::Top2Width::default());
        let (mut new_mid_shaped_bytes, mut new_mid_shaped_count) = (0usize, 0usize);
        let mut new_mid_unclean = 0u32;
        let mut new_mid = take_dirty_paragraphs(dirty_len);
        for (idx, &(a, b, flow, key, _, _)) in dirty_found.iter().enumerate() {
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
                        let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { words } else { "" };
                        line_break::rebreak(Rc::make_mut(&mut l), text, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align);
                        self.layout_ids.build(&l);
                        let (h, w) = (if a == b { l.height().max(line) } else { l.height() }, [l.width(), l.full_width()]);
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
                        let para_in = TextInput { shape_key: Some(key), hanging_indent: spec.hanging_indent, element_features: spec.element_features, mono_tab_columns: spec.mono_tab_columns, line_height_mode: spec.line_height_mode, wrap_anywhere: spec.wrap_anywhere, pretty, dir: para_dir, ..TextInput::plain(words, &spans_vec, style) };
                        let l = self.layout_input(&para_in, scale, max_width, align, Keep::Owned);
                        let (h, w) = (if a == b { l.height().max(line) } else { l.height() }, [l.width(), l.full_width()]);
                        if blank_eligible && l.len() <= 1 { shared_blank = Some((l.clone(), h, w)); }
                        (l, h, w)
                    }
                }
            };
            let want_frac = if layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
            if (want_frac - kept.map_or(0.0, |o| o.y_frac)).abs() > 1e-5 {
                let text = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { words } else { "" };
                line_break::rebreak_at_y(Rc::make_mut(&mut layout), text, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac));
                self.layout_ids.build(&layout);
                (height, widths) = (if a == b { layout.height().max(line) } else { layout.height() }, [layout.width(), layout.full_width()]);
            }
            let py = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
            new_w_top2.push(widths[0]);
            new_fw_top2.push(widths[1]);
            exact_int_y &= height.fract() == 0.0;
            new_mid_shaped_bytes += b - a;
            new_mid_shaped_count += 1;
            mid_has_blank |= a == b;
            let base_clean = if let Some(o) = kept {
                can_mark_clean && prev_primary.is_some() && o.is_base_clean()
            } else {
                let no_para_overrides = can_mark_clean
                    && (layout_spans.is_empty() || spans_in(layout_spans, a, b, &[], layout_disjoint).next().is_none());
                prev_primary.is_some_and(|pf| fallback_retain::is_paragraph_base_clean(&layout, words, pf, no_para_overrides))
            };
            if !base_clean {
                new_mid_unclean = new_mid_unclean.saturating_add(1);
            }
            let para = Paragraph { start: Paragraph::sat_u32(a), end: Paragraph::sat_u32(b), y: py, y_frac: want_frac, height, widths, key, extra: None, layout, lines: 1, line_offset, flags: Paragraph::pack_flags_clean(flow, true, false, base_clean) };
            line_offset = line_offset.saturating_add(flow::para_visual_lines(&para).min(u32::MAX as usize) as u32);
            new_mid.push(para);
            y += f64::from(height);
        }
        return_dirty_found(dirty_found);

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
                    let _ = self.paragraphs.remove_for_inplace(&prev_key);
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
        let (mut paragraphs, tail_count, mut prev_lazy_rc) = if let Some(pl) = owned_pl {
            let mut vec = match Rc::try_unwrap(pl.paragraphs) {
                Ok(v) => v,
                Err(rc) => (*rc).clone(),
            };
            let tail_count = vec.len() - tail_start;
            let sup_end = old_mid_len.saturating_sub(after_mid);
            if dirty_len == old_mid_len {
                for (idx, new_p) in new_mid.drain(..).enumerate() {
                    let old_p = std::mem::replace(&mut vec[head_len + idx], new_p);
                    if idx >= before_mid && idx < sup_end && old_p.is_shaped() {
                        if old_p.start < old_p.end && Rc::strong_count(&old_p.layout) == 1 {
                            self.glyph_cache.retire_superseded(&old_p.layout);
                        }
                        self.layouts.recycle_owned_layout(old_p.layout, &mut self.layout_ids);
                    }
                }
            } else {
                types::reserve_paragraph_growth(&mut vec, dirty_len.saturating_sub(old_mid_len));
                for (idx, old_p) in vec.splice(head_len..tail_start, new_mid.drain(..)).enumerate() {
                    if idx >= before_mid && idx < sup_end && old_p.is_shaped() {
                        if old_p.start < old_p.end && Rc::strong_count(&old_p.layout) == 1 {
                            self.glyph_cache.retire_superseded(&old_p.layout);
                        }
                        self.layouts.recycle_owned_layout(old_p.layout, &mut self.layout_ids);
                    }
                }
            }
            (vec, tail_count, pl.lazy)
        } else {
            let prev_ref = prev.as_deref().expect("prev still present on borrowed path");
            let ps = &prev_ref.paragraphs;
            let old_mid = &ps[head_len..tail_start];
            for superseded in &old_mid[before_mid..old_mid_len.saturating_sub(after_mid)] {
                if superseded.is_shaped() && superseded.start < superseded.end && Rc::strong_count(&superseded.layout) == 1 {
                    self.glyph_cache.retire_superseded(&superseded.layout);
                }
            }
            let tail_count = ps.len() - tail_start;
            let mut paragraphs = types::take_paragraph_vec(head_len + dirty_len + tail_count);
            paragraphs.extend_from_slice(&ps[..head_len]);
            paragraphs.append(&mut new_mid);
            paragraphs.extend_from_slice(&ps[tail_start..]);
            (paragraphs, tail_count, prev_ref.lazy.clone())
        };
        return_dirty_paragraphs(new_mid);

        let mut any_tail_rebroken = false;
        let total_height = if y == prev_tail_y && line_offset == prev_tail_line_offset {
            if delta != 0 {
                for p in &mut paragraphs[tail_new_start..] {
                    p.start = Paragraph::sat_u32((p.start_byte() as isize + delta) as usize);
                    p.end = Paragraph::sat_u32((p.end_byte() as isize + delta) as usize);
                }
            }
            if tail_count > 0 { prev_height } else { y as f32 }
        } else {
            for p in &mut paragraphs[tail_new_start..] {
                if delta != 0 {
                    p.start = Paragraph::sat_u32((p.start_byte() as isize + delta) as usize);
                    p.end = Paragraph::sat_u32((p.end_byte() as isize + delta) as usize);
                }
                let shaped = p.is_shaped();
                let want_frac = if shaped && p.layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
                if shaped && (want_frac - p.y_frac).abs() > 1e-5 {
                    let words = if matches!(spec.hanging_indent, HangingIndent::Chars(_)) { &content[p.start_byte()..p.end_byte()] } else { "" };
                    line_break::rebreak_at_y(Rc::make_mut(&mut p.layout), words, &[], crate::CodeBlockLayout::DEFAULT, 0.0, spec.hanging_indent, &[], style.size, scale, max_width, spec.wrap_anywhere, align, f64::from(want_frac));
                    self.layout_ids.build(&p.layout);
                    (p.height, p.widths) = (if p.start == p.end { p.layout.height().max(line) } else { p.layout.height() }, [p.layout.width(), p.layout.full_width()]);
                    exact_int_y &= p.height.fract() == 0.0;
                    any_tail_rebroken = true;
                }
                (p.y, p.y_frac, p.line_offset) = (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac, line_offset);
                line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
                if shaped {
                    y += f64::from(p.height);
                } else if let Some(lh) = waiting_line_h {
                    y = lazy::advance_waiting_y(y, p.lines, lh);
                } else {
                    y += f64::from(p.height);
                }
            }
            y as f32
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
            let kept = self
                .is_system_fallback_epoch(epoch_start)
                .then(|| fallback_retain::resolve_stable_primary_face(self, style.family, style.weight, style.italic))
                .flatten()
                .filter(|&now| Some(now) == prev_primary);
            (epoch_start, kept)
        };
        let unclean_shaped = prev_unclean.saturating_sub(old_mid_unclean).saturating_add(new_mid_unclean);
        #[cfg(debug_assertions)]
        if paragraphs.len() <= 1024 {
            let actual = paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count() as u32;
            debug_assert_eq!(unclean_shaped, actual);
        }
        let mut keyed = Keyed::new(self.last_paragraphs.as_deref(), content, hint, layout_spans, layout_disjoint, style_key, start_flow, width_top2, full_width_top2, exact_int_y);
        keyed.set_fallback_summary(final_primary, unclean_shaped);
        let new_id = types::ParagraphLayoutId::next();
        let next_lazy = if still_waiting {
            prev_lazy_rc.take().map(|mut lz| {
                let next_content = verified_lazy_content
                    .take()
                    .unwrap_or_else(|| lazy::LazyContent::whole(keyed.content.clone().unwrap_or_else(|| Rc::from(content))));
                let next_spans = keyed.spans.clone().unwrap_or_else(|| {
                    if lz.spans.is_empty() { lz.spans.clone() } else { Rc::from(&[][..]) }
                });
                let next_cost_stats = if !mid_has_blank && lz.cost_stats.0 == prev_id {
                    keyed.cost_units.set(1);
                    (
                        new_id,
                        lz.cost_stats.1.saturating_sub(old_mid_shaped_bytes) + new_mid_shaped_bytes,
                        lz.cost_stats.2.saturating_sub(old_mid_shaped_count) + new_mid_shaped_count,
                    )
                } else {
                    (types::ParagraphLayoutId::next(), 0, 0)
                };
                let lz_mut = Rc::make_mut(&mut lz);
                lz_mut.content = next_content;
                lz_mut.spans = next_spans;
                lz_mut.disjoint_spans = layout_disjoint;
                lz_mut.cache_key = cache_key;
                lz_mut.cost_stats = next_cost_stats;
                lz
            })
        } else {
            if prev_was_settled
                && old_mid_all_shaped
                && !mid_has_blank
                && !any_tail_rebroken
                && (old_mid_shaped_count > 0 || prev_has_shaped)
                && old_len <= u32::MAX as usize
                && content.len() <= u32::MAX as usize
                && let Some(cost) = ParagraphLayout::try_settled_splice_cache_cost(
                    prev_cost_units,
                    prev_para_len,
                    paragraphs.len(),
                    old_mid_shaped_bytes,
                    old_mid_shaped_count,
                    new_mid_shaped_bytes,
                    new_mid_shaped_count,
                )
            {
                keyed.cost_units.set(cost as u32);
            } else if let Some(lz) = prev_lazy_rc.as_deref()
                && lz.cost_stats.0 == prev_id
                && !mid_has_blank
                && !any_tail_rebroken
                && content.len() <= u32::MAX as usize
                && let Some(sb) = lz
                    .cost_stats
                    .1
                    .checked_sub(old_mid_shaped_bytes)
                    .and_then(|v| v.checked_add(new_mid_shaped_bytes))
                && let Some(sc) = lz
                    .cost_stats
                    .2
                    .checked_sub(old_mid_shaped_count)
                    .and_then(|v| v.checked_add(new_mid_shaped_count))
            {
                let meta = (paragraphs.len() as u64 * size_of::<Paragraph>() as u64).div_ceil(64);
                if let Some(cost_u64) = (sb as u64)
                    .checked_add((sc.saturating_sub(1) as u64).saturating_mul(32))
                    .and_then(|v| v.checked_add(meta))
                    && cost_u64 > 0
                    && cost_u64 < u64::from(u32::MAX)
                {
                    let cost = ParagraphLayout::cache_cost_from_stats(paragraphs.len(), sb, sc);
                    keyed.cost_units.set(cost as u32);
                }
            }
            None
        };
        SpliceOutcome::Spliced(ParagraphLayout {
            id: new_id,
            paragraphs: Rc::new(paragraphs),
            line_widgets: Vec::new(),
            width,
            full_width,
            height: total_height,
            max_width,
            align,
            text_indent: spec.text_indent,
            text_indent_px: prev_text_indent_px,
            hanging_indent: spec.hanging_indent,
            line_layouts: Box::default(),
            scale,
            code_block: spec.code_block,
            whole,
            shaped_epoch: std::cell::Cell::new(stamped_epoch),
            newline: prev_newline,
            blank_box: prev_blank_box,
            disjoint_spans,
            span_proof,
            keyed: Some(keyed),
            lazy: next_lazy,
        })
    }
}