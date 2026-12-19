//! Paragraph boundary keying and prefix/suffix key reuse across edits and streaming appends.

#[cfg(test)]
use std::cell::Cell;
use std::hash::{Hash, Hasher};

use super::*;

#[cfg(test)]
mod group_first_tests;
#[cfg(test)]
mod overflow_rebreak_tests;
pub(crate) mod hints;
#[cfg(test)]
mod row_bound_tests;
#[cfg(test)]
mod same_rev_diff_tests;
mod settled;
pub(super) use hints::*;
use settled::settled_paragraph_bounds;

#[cfg(test)]
thread_local! {
    static GROUP_FIRST_HITS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_group_first_hits() -> usize {
    GROUP_FIRST_HITS.with(|c| c.replace(0))
}

#[inline]
fn record_group_first_hit() {
    #[cfg(test)]
    GROUP_FIRST_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn grouped_row_fits(
    ascii: &AsciiLine, words_len: usize, floor: f32, max_width: Option<f32>,
    vlines: u32, widths: [f32; 2], line_h: f32,
) -> (f32, [f32; 2], u32, bool) {
    let (row_w, wrapped) = if vlines == 1 {
        let bound = words_len as f32 * ascii.widest;
        if bound <= floor && AsciiLine::fits_one_line(bound, max_width) { ([floor, floor], false) }
        else if AsciiLine::fits_one_line(widths[1], max_width) { ([widths[1], widths[1]], false) }
        else { (widths, true) }
    } else { (widths, true) };
    (lazy::advance_waiting_y(0.0, vlines, line_h) as f32, row_w, vlines, wrapped)
}

/// Summary of a packed waiting run emitted by [`key_paragraphs`].
#[derive(Clone, Copy)]
pub(super) struct FoundRun {
    pub(super) height: f32,
    pub(super) widths: [f32; 2],
    pub(super) lines: u32,
    pub(super) fixed_wrap: bool,
}

/// A paragraph found in a text: its bytes, direction, key and isolated pills, and for a run of
/// waiting lines its summary.
pub(super) type Found = (usize, usize, Flow, u64, Box<[(u32, u32)]>, Option<FoundRun>);

/// What lets lines wait as runs while they're keyed: printable ASCII's measures at the field's
/// width, optional fixed-pitch wrapped/tab config, and eager edge counts.
pub(super) struct Runs<'a> {
    pub(super) ascii: &'a AsciiLine,
    pub(super) max_width: Option<f32>,
    pub(super) edit: bool,
    pub(super) eager: (usize, usize),
    pub(super) fixed_wrap: Option<lazy::FixedWrapCfg>,
    pub(super) pairs: Option<&'a lazy::AsciiPairCache>,
    pub(super) wrap_stage: Option<&'a mut lazy::WrapStage>,
    pub(super) wrap_lookup: Option<lazy::WrapCacheLookup<'a>>,
}

/// Hashes layout-affecting spans overlapping `a..b` onto `h`.
pub(super) fn hash_layout_spans(layout_spans: &[Span], a: usize, b: usize, isolates: &[(u32, u32)], disjoint: bool, h: &mut hash::KeyHasher) {
    for s in spans_in(layout_spans, a, b, isolates, disjoint) {
        if s.start < s.end && s.affects_layout() { s.hash_layout(h); }
    }
}

/// Like [`run_key_words`], also returning the intermediate [`hash::KeyHasher`] state right
/// before `(lines, "run")` when `layout_spans` is empty so a cached run whose visual line
/// count changes finishes its exact key in O(1) via [`finish_plain_run_key`].
#[allow(clippy::too_many_arguments)]
pub(super) fn run_key_with_digest(words: &str, a: usize, b: usize, style_key: u64, flow: Flow, lines: u32, layout_spans: &[Span], disjoint: bool) -> (u64, Option<u64>) {
    let mut h = hash::KeyHasher::default();
    (words, style_key, flow == Flow::Rtl).hash(&mut h);
    let pre = layout_spans.is_empty().then(|| h.finish());
    (lines, "run").hash(&mut h);
    hash_layout_spans(layout_spans, a, b, &[], disjoint, &mut h);
    (h.finish(), pre)
}

/// Finishes a span-free waiting-run key from a `pre_lines_hash` snapshot taken before
/// `(lines, "run")`, producing a 0-bit-identical key to [`run_key_words`].
#[inline]
pub(in crate::paragraphs) fn finish_plain_run_key(pre_lines_hash: u64, lines: u32) -> u64 {
    let mut h = hash::KeyHasher::from_state(pre_lines_hash);
    (lines, "run").hash(&mut h);
    h.finish()
}

/// Key of a waiting run whose text slice is `words` covering document bytes `a..b`.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_key_words(words: &str, a: usize, b: usize, style_key: u64, flow: Flow, lines: u32, layout_spans: &[Span], disjoint: bool) -> u64 {
    run_key_with_digest(words, a, b, style_key, flow, lines, layout_spans, disjoint).0
}

/// Key of a waiting run covering `a..b` of `content` with `lines` lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_key(content: &str, a: usize, b: usize, style_key: u64, flow: Flow, lines: u32, layout_spans: &[Span], disjoint: bool) -> u64 {
    run_key_words(&content[a..b], a, b, style_key, flow, lines, layout_spans, disjoint)
}

/// Start byte of the line after one ending at `end` (`\r\n` or `\n`).
pub(super) fn next_line_start(b: &[u8], end: usize) -> usize {
    if b.get(end) == Some(&b'\r') { end + 2 } else { end + 1 }
}

/// `\n` bytes in `s`, counted eight at a time via carry-free MSB-masked SWAR.
pub(super) fn count_newlines(s: &[u8]) -> usize {
    let (chunks, rem) = s.as_chunks::<8>();
    let mut n = 0usize;
    for &c in chunks {
        let xor = u64::from_le_bytes(c) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let eq_lo = (xor & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
        let eq = !(eq_lo | xor | 0x7f7f_7f7f_7f7f_7f7f);
        n += eq.count_ones() as usize;
    }
    n + rem.iter().filter(|&&b| b == b'\n').count()
}

/// Keys the paragraphs of `spec`'s content bytes `a..z` (a paragraph's start to a paragraph's
/// end) onto `found`. A paragraph with no strong character reads the way the one before it
/// does, the first `start_flow`; with `forced`, every paragraph reads that way. With `runs`, more
/// than [`LAZY_MIN`] lines of an edit (or any number of a run keyed again) put the plain ASCII
/// lines that fit on one line, away from the edit's ends, in runs: one record per run, keyed by
/// its bytes, its height the sum of its lines'.
#[allow(clippy::too_many_arguments)]
pub(super) fn key_paragraphs(spec: &TextInput<'_>, layout_spans: &[Span], style_key: u64, disjoint_spans: bool, a: usize, z: usize, start_flow: Flow, forced: Option<Flow>, runs: Option<Runs<'_>>, scan: &mut Option<LineScan>, found: &mut Vec<Found>) {
    let allow_bounded = runs.as_ref().is_some_and(|r| r.edit);
    key_paragraphs_with_bounded(spec, layout_spans, style_key, disjoint_spans, a, z, start_flow, forced, runs, allow_bounded, !allow_bounded, scan, found);
}

/// Like [`key_paragraphs`], setting `allow_bounded` and `require_exact_width` independently of
/// `Runs::edit` (true for already-shaped re-deferral, false for waiting-run rebreaks matching cold
/// layout).
#[allow(clippy::too_many_arguments)]
pub(super) fn key_paragraphs_with_bounded(spec: &TextInput<'_>, layout_spans: &[Span], style_key: u64, disjoint_spans: bool, a: usize, z: usize, start_flow: Flow, forced: Option<Flow>, runs: Option<Runs<'_>>, allow_bounded: bool, require_exact_width: bool, scan: &mut Option<LineScan>, found: &mut Vec<Found>) {
    // The other width's keying of these bytes, this layout pass, read them already.
    let key = [spec.content.as_ptr().addr(), spec.content.len(), a, z];
    let cache = scan.take_if(|s| runs.is_some() && s.key == key);
    let lines = match (&cache, &runs) {
        (Some(c), _) => c.ends.len(),
        (None, Some(r)) if r.edit => count_newlines(&spec.content.as_bytes()[a..z]) + 1,
        _ => 0,
    };
    let mut runs = runs.filter(|r| !r.edit || lines > LAZY_MIN || (!spec.wrap_anywhere && r.ascii.narrow(r.max_width)));
    let mut record = (runs.as_ref().is_some_and(|r| r.edit) && cache.is_none()).then(|| LineScan { key, ends: Vec::with_capacity(lines), flags: Vec::with_capacity(lines) });
    let mut split = spec.content[a..z].split('\n');
    let is_narrow = !spec.wrap_anywhere && runs.as_ref().is_some_and(|r| r.ascii.narrow(r.max_width));
    let allow_pairs = !is_narrow && runs.as_ref().is_some_and(|r| r.max_width.is_none_or(|w| w > 0.0));
    if allow_pairs && let Some(pairs) = runs.as_ref().and_then(|r| r.pairs) {
        pairs.add_scan_bytes(z.saturating_sub(a));
    }
    let line_h = runs.as_ref().map_or(0.0, |r| r.ascii.height);
    // The run being gathered: (a, b, narrow_h, widths, vis_lines, src_lines, flow, fixed_wrap).
    let mut run: Option<(usize, usize, f32, [f32; 2], u32, u32, Flow, bool)> = None;
    let mut wrap_stage = runs.as_mut().and_then(|r| r.wrap_stage.take());
    let mut wrap_lookup = runs.as_mut().and_then(|r| r.wrap_lookup.take());
    let group_plan = runs.as_ref().and_then(|r| r.fixed_wrap.and_then(|fw| lazy::BreakGroupPlan::from_ascii_cfg(r.ascii, fw)));
    let group_first_ok = !is_narrow
        && matches!(group_plan, Some(lazy::BreakGroupPlan::Proportional { .. }))
        && runs.as_ref().is_some_and(|r| {
            r.ascii.all_positive
                && r.ascii.shape_plan.as_ref().is_some_and(|sp| sp.has_kern && sp.letter_spacing == 0.0 && sp.word_spacing == 0.0)
                && r.fixed_wrap.is_some_and(|fw| fw.proportional && !fw.wrap_anywhere && r.max_width.is_some_and(|w| w.to_bits() == fw.max_width.to_bits()))
        });
    let overflow_first_ok = !is_narrow && group_plan.is_none()
        && runs.as_ref().is_some_and(|r| lazy::WrapCacheLookup::can_overflow_first(r.edit, r.ascii, r.fixed_wrap, r.max_width));
    let mut row_bound = (z.saturating_sub(a) >= lazy::ROW_BOUND_MIN_SCAN_BYTES
        && allow_bounded && !require_exact_width && !is_narrow && wrap_lookup.is_none()
        && !spec.redacted && !spec.by_line && layout_spans.is_empty() && spec.spans.is_empty() && spec.span_styles.is_empty())
        .then(|| runs.as_ref().filter(|r| r.edit).and_then(|r| lazy::AsciiRowBound::from_ascii(r.ascii, r.max_width)))
        .flatten();
    let (mut group_buf, mut mono_sums) = (Vec::new(), lazy::MonoCellSums::default());
    let mut run_all_cached = false;
    let close = |run: &mut Option<(usize, usize, f32, [f32; 2], u32, u32, Flow, bool)>, all_cached: bool, found: &mut Vec<Found>, wrap_stage: &mut Option<&mut lazy::WrapStage>| {
        if let Some((a, b, nh, widths, n, src_lines, flow, fixed_wrap)) = run.take() {
            let (key, pre) = if !is_narrow && (fixed_wrap || all_cached) && flow != Flow::Rtl && src_lines >= 2 && wrap_stage.is_some() && layout_spans.is_empty() {
                run_key_with_digest(&spec.content[a..b], a, b, style_key, flow, n, layout_spans, disjoint_spans)
            } else {
                (run_key(spec.content, a, b, style_key, flow, n, layout_spans, disjoint_spans), None)
            };
            if let (Some(ws), Some(pre)) = (wrap_stage.as_deref_mut(), pre) {
                ws.push_run(a, b, pre);
            }
            let height = if is_narrow { nh } else { lazy::advance_waiting_y(0.0, n, line_h) as f32 };
            found.push((a, b, flow, key, Box::default(), Some(FoundRun { height, widths, lines: n, fixed_wrap })));
        }
    };
    let mut span_cursor = if disjoint_spans && !layout_spans.is_empty() {
        layout_spans.partition_point(|s| (s.end as usize) <= a)
    } else {
        0
    };
    let mut start = a;
    for j in 0.. {
        let (raw, known) = match &cache {
            Some(c) if j < c.ends.len() => (&spec.content[start..a + c.ends[j] as usize], Some(c.flags[j])),
            Some(_) => break,
            None => match split.next() {
                Some(words) => (words, None),
                None => break,
            },
        };
        let raw_len = raw.len();
        let words = if start + raw_len < z { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (a, b, k) = (start, start + words.len(), found.len());
        start += raw_len + 1;
        let last_flow = run.map(|r| r.6).or_else(|| found.last().map(|f| f.2)).unwrap_or(start_flow);
        if let Some(r) = runs.as_ref() {
            // A measure of the narrowest width is never shown: none of its lines needs shaping.
            let near = r.edit && !(!spec.wrap_anywhere && r.ascii.narrow(r.max_width)) && (j < r.eager.0 || j + r.eager.1 >= lines);
            let has_span = if layout_spans.is_empty() {
                false
            } else if disjoint_spans {
                while span_cursor < layout_spans.len() && (layout_spans[span_cursor].end as usize) <= a {
                    span_cursor += 1;
                }
                layout_spans.get(span_cursor).is_some_and(|s| (s.start as usize) < b && a < s.end as usize)
            } else {
                layout_spans.iter().any(|s| (s.start as usize) < b && a < s.end as usize)
            };
            let floor = run.filter(|g| !g.7).map_or(0.0, |g| g.3[0]);
            let printable = known.map(|f| f & PRINTABLE != 0);
            let tab_ok = known.map(|f| f & (PRINTABLE | TAB_ASCII) != 0);
            let cached_row = if !near && !has_span && !is_narrow && words.len() >= lazy::GROUP_MIN_BYTES
                && forced.unwrap_or(last_flow) == Flow::Ltr
                && let Some(fw) = r.fixed_wrap
                && let Some(wl) = wrap_lookup.as_mut()
            {
                wl.lookup_row(a, words.len(), fw.max_width, line_h, group_plan, &mut mono_sums, wrap_stage.as_deref_mut())
            } else {
                None
            };
            let mut has_letter: Option<bool> = cached_row.map(|(_, _, hl)| hl);
            let mut letter = || *has_letter.get_or_insert_with(|| known.map_or_else(|| words.bytes().any(|b| b.is_ascii_alphabetic()), |f| f & LETTER != 0));
            let mut flow = forced.or_else(|| letter().then_some(Flow::Ltr)).unwrap_or(last_flow);
            let (mut has_tab, mut used_latin1) = (false, false);
            let mut row_cached = cached_row.is_some();
            let mut groups_failed = false;
            let active_pairs = if allow_pairs { r.pairs } else { None };
            let fits = if near || has_span || words.is_empty() || (spec.by_line && flow == Flow::Rtl) {
                None
            } else if let Some((vlines, widths, _)) = cached_row {
                Some(grouped_row_fits(r.ascii, words.len(), floor, r.max_width, vlines, widths, line_h))
            } else if is_narrow {
                (printable != Some(false) && spec.hanging_indent.is_none()).then(|| r.ascii.narrowest(words, floor)).flatten().map(|(h, w)| (h, [w, w], 1u32, false))
            } else if group_first_ok && printable != Some(false) && flow == Flow::Ltr && words.len() >= lazy::GROUP_MIN_BYTES
                && let Some(fw) = r.fixed_wrap
                && let Some(plan) = group_plan
                && wrap_stage.as_deref().is_some_and(lazy::WrapStage::can_stage_groups)
                && let Some(m) = {
                    let measured = if lazy::encode_break_groups(plan, fw, r.ascii, words.as_bytes(), flow, false, false, active_pairs, &mut group_buf) {
                        lazy::measure_break_groups(plan, &group_buf, fw.max_width, line_h, &mut mono_sums)
                    } else {
                        None
                    };
                    if measured.is_none() {
                        group_buf.clear();
                        groups_failed = true;
                    }
                    measured
                }
            {
                if let Some(ws) = wrap_stage.as_deref_mut() {
                    ws.push_row_with_groups(a, words.len(), m, letter(), words.len() < raw_len, &group_buf);
                }
                row_cached = true;
                record_group_first_hit();
                let bound = words.len() as f32 * r.ascii.widest;
                Some(if bound <= floor && AsciiLine::fits_one_line(bound, r.max_width) {
                    (r.ascii.height, [floor, floor], 1u32, false)
                } else {
                    grouped_row_fits(r.ascii, words.len(), floor, r.max_width, m.lines, m.widths, line_h)
                })
            } else if row_bound.is_some()
                && printable != Some(false)
                && let Some(g) = run.filter(|g| !g.7 && g.6 == Flow::Ltr && flow == Flow::Ltr)
                && !(words.len() >= lazy::GROUP_MIN_BYTES && r.fixed_wrap.is_some_and(|fw| !fw.wrap_anywhere) && group_plan.is_some() && wrap_stage.as_deref().is_some_and(lazy::WrapStage::can_stage_groups))
                && lazy::AsciiRowBound::try_skip_slot(&mut row_bound, words.as_bytes(), g.3, r.max_width)
            {
                Some((r.ascii.height, [g.3[0], g.3[0]], 1u32, false))
            } else if overflow_first_ok && printable != Some(false) && flow == Flow::Ltr
                && let Some(fw) = r.fixed_wrap
                && let Some((res, staged)) = lazy::WrapCacheLookup::measure_overflow_for_keying(fw, r.ascii, words.as_bytes(), floor, active_pairs)
            {
                if let (Some(m), Some(ws)) = (staged, wrap_stage.as_deref_mut()) { ws.push_row(a, words.len(), m, letter(), words.len() < raw_len); }
                Some(res)
            } else if printable != Some(false) && let Some((h, w)) = if require_exact_width { r.ascii.one_line_with_pairs_exact(words, r.max_width, floor, printable == Some(true), active_pairs) } else { r.ascii.one_line_with_pairs(words, r.max_width, floor, printable == Some(true), active_pairs) } {
                if !groups_failed && flow == Flow::Ltr && words.len() >= lazy::GROUP_MIN_BYTES
                    && let Some(fw) = r.fixed_wrap
                    && !fw.wrap_anywhere
                    && let Some(plan) = group_plan
                    && let Some(ws) = wrap_stage.as_deref_mut().filter(|ws| ws.can_stage_groups())
                    && lazy::encode_break_groups(plan, fw, r.ascii, words.as_bytes(), flow, false, !fw.proportional, active_pairs, &mut group_buf)
                    && let Some(m) = lazy::measure_break_groups(plan, &group_buf, fw.max_width, line_h, &mut mono_sums)
                {
                    ws.push_row_with_groups(a, words.len(), m, letter(), words.len() < raw_len, &group_buf);
                    row_cached = true;
                }
                Some((h, [w, w], 1u32, false))
            } else if flow == Flow::Ltr && tab_ok != Some(false) && let Some(fw) = r.fixed_wrap && (!fw.proportional || printable != Some(false))
                && let Some((m, has_g, exact)) = fw.measure_for_keying(r.ascii, words, tab_ok == Some(true), allow_bounded, require_exact_width, active_pairs, group_plan.filter(|_| !groups_failed && wrap_stage.as_deref().is_some_and(lazy::WrapStage::can_stage_groups)), &mut group_buf, &mut mono_sums)
            {
                has_tab = m.has_tab;
                if exact && let Some(ws) = wrap_stage.as_deref_mut() {
                    if has_g { ws.push_row_with_groups(a, words.len(), m, letter(), words.len() < raw_len, &group_buf); }
                    else { ws.push_row(a, words.len(), m, letter(), words.len() < raw_len); }
                }
                Some((m.height, m.widths, m.lines, true))
            } else if forced != Some(Flow::Rtl) && !words.is_ascii()
                && let Some(m) = lazy::measure_latin1_row(r.ascii, words, r.max_width, r.fixed_wrap)
            {
                flow = Flow::Ltr;
                used_latin1 = true;
                Some(m)
            } else {
                None
            };
            if let Some(rec) = &mut record {
                let plain = (!used_latin1 && fits.is_some_and(|f| !f.3 || !has_tab)) || (!words.is_empty() && !has_tab && lazy::printable(words.as_bytes()));
                let tab = !plain && (has_tab || (!words.is_empty() && lazy::printable_or_tab(words.as_bytes())));
                rec.ends.push((start - 1 - key[2]) as u32);
                rec.flags.push((if plain { PRINTABLE } else if tab { TAB_ASCII } else { 0 }) | if (plain || tab || used_latin1) && (used_latin1 || letter()) { LETTER } else { 0 });
            }
            if let Some((height, w, vlines, wrapped)) = fits {
                if run.is_some_and(|g| g.7 != wrapped || g.6 != flow) { close(&mut run, run_all_cached, found, &mut wrap_stage); }
                match &mut run {
                    Some(g) => { g.1 = b; g.2 += height; g.3 = [g.3[0].max(w[0]), g.3[1].max(w[1])]; g.4 = g.4.saturating_add(vlines); g.5 += 1; g.6 = flow; g.7 |= wrapped; run_all_cached &= row_cached || wrapped; }
                    None => { run = Some((a, b, height, w, vlines, 1, flow, wrapped)); run_all_cached = row_cached || wrapped; }
                }
                if run.is_some_and(|g| g.5 as usize >= RUN_LINES) { close(&mut run, run_all_cached, found, &mut wrap_stage); }
                continue;
            }
            close(&mut run, run_all_cached, found, &mut wrap_stage);
        }
        let isolates: Box<[(u32, u32)]> = spec.pills.iter().filter(|p| inside(p, a, b)).map(|p| (p.start - a as u32, p.end - a as u32)).collect();
        let flow = forced.or_else(|| flow_of(words, &isolates)).unwrap_or(last_flow);
        let blk = spec.blocks.get(k).copied().unwrap_or(Block::Paragraph);
        let mut h = hash::KeyHasher::default();
        (words, style_key, flow == Flow::Rtl, blk).hash(&mut h);
        if blk == Block::Code && !spec.code_block.is_default() {
            let digits = if spec.code_block.line_numbers { crate::code_run_digits(spec.blocks, k) } else { 0 };
            (spec.code_block.pad_x_bits(), spec.code_block.line_numbers, digits).hash(&mut h);
        }
        hash_layout_spans(layout_spans, a, b, &isolates, disjoint_spans, &mut h);
        for p in pills_in(spec.pills, a, b, &isolates) {
            hash::hash_pill_layout(&p, &mut h);
        }
        for sb in span_boxes_in(spec.span_boxes, a, b, &isolates) {
            if sb.style.has_padding() {
                (sb.start, sb.end, sb.style.pad_left().to_bits(), sb.style.pad_right().to_bits()).hash(&mut h);
            }
        }
        for r in no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &isolates) {
            (0x6e6f_7772_6170_0001u64, r.0, r.1).hash(&mut h);
        }
        for ss in span_styles_in(spec.span_styles, a, b, &isolates) {
            (0x7370_616e_7374_7901u64, ss).hash(&mut h);
        }
        if !spec.line_widgets.is_empty() {
            let next_a = if start <= z { Some(start) } else { None };
            for w in spec.line_widgets {
                let at = w.at as usize;
                let in_para = at >= a && next_a.map_or(at <= b, |na| at < na);
                if in_para {
                    (0x6c69_6e65_7769_6467u64, at.min(b) - a, w.height.to_bits()).hash(&mut h);
                }
            }
        }
        found.push((a, b, flow, h.finish(), isolates, None));
    }
    close(&mut run, run_all_cached, found, &mut wrap_stage);
    *scan = record.or(cache);
}

/// A line of a [`LineScan`] is printable ASCII (not empty), and holds a letter.
const PRINTABLE: u8 = 1;
const LETTER: u8 = 2;
const TAB_ASCII: u8 = 4;

/// A text's lines between two of its bytes as one width's keying read them (`key_paragraphs`):
/// where each ends and what it holds, so the other width's keying of a long paste, in the same
/// layout pass, reads these instead of the bytes. `key` is the text's address and length and the
/// two bytes; `TextSystem::forget_diff` drops it when a pass begins.
pub(crate) struct LineScan {
    key: [usize; 4],
    ends: Vec<u32>,
    flags: Vec<u8>,
}


/// Stack-inline splice bounds of `prev.paragraphs` kept whole before (`..head_len`) and after
/// (`tail_start..`, shifted by `byte_delta`) an edit, with the flow entering the tail.
#[derive(Clone, Copy)]
pub(super) struct ReuseBounds {
    pub(super) head_len: usize,
    pub(super) tail_start: usize,
    pub(super) byte_delta: isize,
    pub(super) entering: Flow,
    /// True when the retained prefix and suffix bytes were already proven equal to `prev`'s
    /// content, either via a same-commit `certified_shape_key == incoming_shape_key` match or via
    /// direct byte comparison against `LazyContent` (`common_prefix_suffix` / `eq_str`).
    pub(super) certified: bool,
    /// Verified byte-level diff span `prefix..old_len - suffix` in `prev`'s coordinates.
    pub(super) edit_old: (usize, usize),
}

fn diff_cached(old: &[u8], new: &[u8], last: &mut Option<([usize; 4], usize, usize)>) -> (usize, usize) {
    let same_len = old.len() == new.len();
    if same_len && std::ptr::eq(old.as_ptr(), new.as_ptr()) { return (old.len(), old.len()); }
    let texts = [old.as_ptr().addr(), old.len(), new.as_ptr().addr(), new.len()];
    let min_len = old.len().min(new.len());
    if let Some((t, p, s)) = *last && t == texts && p <= min_len && s <= min_len
        && old[..p] == new[..p] && ((same_len && p == min_len) || old[old.len() - s..] == new[new.len() - s..])
    {
        return (p, s);
    }
    let prefix = common_start(old, new);
    let suffix = if same_len && prefix == min_len { prefix } else { common_end(old, new) };
    *last = Some((texts, prefix, suffix));
    (prefix, suffix)
}

#[inline]
pub(super) fn plain_paragraph_key(
    words: &str,
    a: usize,
    b: usize,
    style_key: u64,
    flow: Flow,
    layout_spans: &[Span],
    disjoint_spans: bool,
) -> u64 {
    let mut h = hash::KeyHasher::default();
    (words, style_key, flow == Flow::Rtl, Block::Paragraph).hash(&mut h);
    hash_layout_spans(layout_spans, a, b, &[], disjoint_spans, &mut h);
    h.finish()
}


/// Computes [`ReuseBounds`] for `prev`'s paragraphs that `content` keeps byte for byte (newline
/// and layout spans included), requiring verified `(model_id, prev_rev, prev_hash, new_hash)` and
/// UTF-8 char-boundary checks before trusting `LastEdit` or IME preedit splice bounds, and
/// falling back to direct `LazyContent` byte comparison, `common_start`/`common_end` against
/// `keyed.content`, settled per-paragraph key matching (`settled_paragraph_bounds`), or full
/// re-key on any mismatch.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(super) fn reuse_bounds(
    prev: &ParagraphLayout,
    content: &str,
    hint: Option<EditHint>,
    lazy_content: Option<&lazy::LazyContent>,
    rebreak_any: bool,
    incoming_shape_key: Option<u64>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    style_key: u64,
    forced: Option<Flow>,
    start_flow: Flow,
    last: &mut Option<([usize; 4], usize, usize)>,
) -> Option<ReuseBounds> {
    let valid_hint = validate_hint(hint, content, incoming_shape_key);
    reuse_bounds_validated(
        prev,
        content,
        hint.is_some(),
        valid_hint,
        lazy_content,
        rebreak_any,
        layout_spans,
        layout_disjoint,
        style_key,
        forced,
        start_flow,
        last,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reuse_bounds_validated(
    prev: &ParagraphLayout,
    content: &str,
    hint_present: bool,
    valid_hint: Option<(EditHint, bool)>,
    lazy_content: Option<&lazy::LazyContent>,
    rebreak_any: bool,
    layout_spans: &[Span],
    layout_disjoint: bool,
    style_key: u64,
    forced: Option<Flow>,
    start_flow: Flow,
    last: &mut Option<([usize; 4], usize, usize)>,
) -> Option<ReuseBounds> {
    let keyed = prev.keyed.as_ref().filter(|k| k.style_key == style_key && k.start_flow == start_flow && k.forced == forced)?;
    let old_len = keyed.doc_len;
    let new_bytes = content.as_bytes();
    let new_len = new_bytes.len();
    let old_spans = keyed.spans.as_deref().unwrap_or(&[]);

    let verified_hint = valid_hint.and_then(|(h, certified)| {
        let (prev_model, prev_rev) = (keyed.model_id?, keyed.rev.get()?);
        (prev_model == h.model_id).then_some((prev_rev, h, certified))
    });

    let hint_diff = verified_hint.and_then(|(prev_rev, h, certified)| -> Option<(usize, usize, bool)> {
        if h.rev == prev_rev
            && keyed.text_hash == h.text_hash
            && keyed.preedit == h.preedit
            && old_len == new_len
        {
            return Some((old_len, old_len, certified));
        }
        let (prev_base_len, pre_p1, suf_p1) = match keyed.preedit {
            None => (old_len, old_len, old_len),
            Some(p1) => {
                let (at, removed, inserted) = (p1.at as usize, p1.removed as usize, p1.inserted as usize);
                let after_inserted = at.checked_add(inserted)?;
                if after_inserted > old_len {
                    return None;
                }
                let base_len = old_len.checked_sub(inserted)?.checked_add(removed)?;
                if at.checked_add(removed)? > base_len {
                    return None;
                }
                (base_len, at, old_len - after_inserted)
            }
        };
        let (curr_base_len, pre_p2, suf_p2) = match h.preedit {
            None => (new_len, new_len, new_len),
            Some(p2) => {
                let (at, removed, inserted) = (p2.at as usize, p2.removed as usize, p2.inserted as usize);
                let after_inserted = at.checked_add(inserted)?;
                if after_inserted > new_len {
                    return None;
                }
                let base_len = new_len.checked_sub(inserted)?.checked_add(removed)?;
                if at.checked_add(removed)? > base_len {
                    return None;
                }
                (base_len, at, new_len - after_inserted)
            }
        };
        let (pre_ed, suf_ed) = if h.rev == prev_rev
            && keyed.text_hash == h.text_hash
            && prev_base_len == curr_base_len
        {
            (prev_base_len, prev_base_len)
        } else {
            super::splice::verified_edit_bounds(prev_rev, keyed.text_hash, prev_base_len, h, curr_base_len, content)?
        };
        let pre = pre_p1.min(pre_ed).min(pre_p2);
        let suf = suf_p1.min(suf_ed).min(suf_p2);
        if pre > old_len
            || pre > new_len
            || suf > old_len
            || suf > new_len
            || !content.is_char_boundary(pre)
            || !content.is_char_boundary(new_len - suf)
        {
            return None;
        }
        Some((pre, suf, certified))
    });

    let can_diff_lazy = !hint_present
        || verified_hint.is_some_and(|(prev_rev, h, certified)| {
            h.rev != prev_rev
                || (certified && h.text_hash != keyed.text_hash && keyed.preedit.is_none() && h.preedit.is_none())
        })
        || (keyed.model_id.is_none() && valid_hint.is_some());

    let (raw_prefix, raw_suffix, certified) = if let Some((p, s, c)) = hint_diff {
        (p, s, c)
    } else if can_diff_lazy
        && let Some(lazy_old) = lazy_content
        && lazy_old.len() == old_len
    {
        let (p, s) = lazy_old.common_prefix_suffix(new_bytes);
        (p, s, true)
    } else if let Some(old) = keyed.content.as_deref() {
        let (p, s) = diff_cached(old.as_bytes(), new_bytes, last);
        (p, s, false)
    } else if can_diff_lazy
        && prev.lazy.is_none()
        && let Some((p, s)) = settled_paragraph_bounds(
            prev,
            old_len,
            content,
            layout_spans,
            layout_disjoint,
            style_key,
            forced,
            start_flow,
        )
    {
        (p, s, false)
    } else if rebreak_any
        && let Some(lazy_old) = lazy_content
        && lazy_old.len() == old_len
        && old_len == new_len
        && (!hint_present || valid_hint.is_some_and(|(h, _)| h.text_hash == keyed.text_hash && h.preedit == keyed.preedit))
        && lazy_old.eq_str(content)
    {
        (old_len, old_len, true)
    } else {
        return None;
    };

    let (mut prefix, suffix, spans_eq) = bound_by_spans(
        old_spans,
        keyed.disjoint_spans,
        old_len,
        layout_spans,
        layout_disjoint,
        new_len,
        raw_prefix,
        raw_suffix,
    );
    let ps = &prev.paragraphs;
    let verify_lazy = |pre: usize, suf_start: usize| {
        lazy_content.or_else(|| prev.lazy.as_deref().map(|l| &l.content)).is_none_or(|lo| {
            if certified {
                lo.boundary_windows_match(old_len, pre, suf_start, new_bytes)
            } else {
                lo.len() == old_len
                    && lo.bytes_eq(0..pre, &new_bytes[..pre])
                    && lo.bytes_eq(suf_start..old_len, &new_bytes[new_len - (old_len - suf_start)..])
            }
        })
    };
    if spans_eq && old_len == new_len && prefix == old_len
        && (ps.is_empty() || prev.paragraph(ps.len() - 1)?.end_byte() == new_len)
    {
        return verify_lazy(old_len, old_len).then(|| ReuseBounds {
            head_len: ps.len(),
            tail_start: ps.len(),
            byte_delta: 0,
            entering: ps.last().map_or(start_flow, Paragraph::flow),
            certified,
            edit_old: (old_len, old_len),
        });
    }
    let mut suffix = suffix.min(old_len.min(new_len) - prefix);
    while prefix > 0 && !content.is_char_boundary(prefix) {
        prefix -= 1;
    }
    while suffix > 0 && !content.is_char_boundary(new_len - suffix) {
        suffix -= 1;
    }
    // Before the edit: paragraph `i` ends before `prefix` iff its following line starts at `<= prefix`.
    let h = prev.partition_point_start_byte_le(prefix).saturating_sub(1);
    let t = prev.partition_point_start_byte_le(old_len - suffix);
    let byte_delta = isize::try_from(new_len).ok()?.checked_sub(isize::try_from(old_len).ok()?)?;
    let at = if h > 0 {
        let prev_end = prev.paragraph(h - 1)?.end_byte();
        let next_start = prev.paragraph_start_byte(h).unwrap_or(old_len + 1);
        if prev_end >= new_len
            || next_start > new_len
            || !content.is_char_boundary(prev_end)
            || !content.is_char_boundary(next_start)
            || next_line_start(new_bytes, prev_end) != next_start
        {
            return None;
        }
        next_start
    } else {
        0
    };
    let dirty_end = if t < ps.len() {
        let tp = prev.paragraph(t)?;
        let t_new = usize::try_from(isize::try_from(tp.start_byte()).ok()?.checked_add(byte_delta)?).ok()?;
        let t_end_new = usize::try_from(isize::try_from(tp.end_byte()).ok()?.checked_add(byte_delta)?).ok()?;
        if t_new < 1
            || t_new > new_len
            || t_end_new > new_len
            || new_bytes[t_new - 1] != b'\n'
            || !content.is_char_boundary(t_new)
            || !content.is_char_boundary(t_end_new)
        {
            return None;
        }
        let sep = if t_new >= 2 && new_bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
        t_new.checked_sub(sep)?
    } else {
        new_len
    };
    if dirty_end < at || !content.is_char_boundary(at) || !content.is_char_boundary(dirty_end) {
        return None;
    }
    if !verify_lazy(prefix, old_len - suffix) {
        return None;
    }
    Some(ReuseBounds {
        head_len: h,
        tail_start: t,
        byte_delta,
        entering: t.checked_sub(1).map_or(start_flow, |i| ps[i].flow()),
        certified,
        edit_old: (prefix, old_len - suffix),
    })
}

/// Narrows `prefix` and `suffix` so every paragraph strictly inside `..prefix` or
/// `len - suffix..` sees the exact same sequence of layout spans in `old_spans` and `new_spans`.
#[allow(clippy::too_many_arguments)]
fn bound_by_spans(
    old_spans: &[Span],
    old_disjoint: bool,
    old_len: usize,
    new_spans: &[Span],
    new_disjoint: bool,
    new_len: usize,
    mut prefix: usize,
    mut suffix: usize,
) -> (usize, usize, bool) {
    if old_spans.is_empty() && new_spans.is_empty() {
        return (prefix, suffix, true);
    }
    let lo = old_spans.iter().zip(new_spans).take_while(|(a, b)| {
        a.start == b.start && a.end == b.end && a.layout_attr_key() == b.layout_attr_key()
    }).count();
    let hi = old_spans[lo..].iter().rev().zip(new_spans[lo..].iter().rev()).take_while(|(a, b)| {
        old_len.checked_sub(a.start as usize).zip(new_len.checked_sub(b.start as usize)).is_some_and(|(os, ns)| os == ns)
            && old_len.checked_sub(a.end as usize).zip(new_len.checked_sub(b.end as usize)).is_some_and(|(oe, ne)| oe == ne)
            && a.layout_attr_key() == b.layout_attr_key()
    }).count();
    let old_rem = old_spans.len() - hi;
    let new_rem = new_spans.len() - hi;
    let shifted = old_len != new_len;
    let min_start = |spans: &[Span], disjoint: bool| -> Option<usize> {
        if disjoint {
            spans.first().map(|s| s.start as usize)
        } else {
            spans.iter().map(|s| s.start as usize).min()
        }
    };
    let max_end = |spans: &[Span], disjoint: bool| -> Option<usize> {
        if disjoint {
            spans.last().map(|s| s.end as usize)
        } else {
            spans.iter().map(|s| s.end as usize).max()
        }
    };
    // When the length changed, suffix-aligned spans shifted relative to the start (invalidating
    // prefix reuse where they reach) and prefix-aligned spans did not shift (invalidating suffix
    // reuse where they reach); when the length is unchanged, only the unmatched middle differs.
    let (old_pref, new_pref) = if shifted {
        (&old_spans[lo..], &new_spans[lo..])
    } else {
        (&old_spans[lo..old_rem], &new_spans[lo..new_rem])
    };
    if let Some(s) = min_start(old_pref, old_disjoint) {
        prefix = prefix.min(s);
    }
    if let Some(s) = min_start(new_pref, new_disjoint) {
        prefix = prefix.min(s);
    }
    let (old_suf, new_suf) = if shifted {
        (&old_spans[..old_rem], &new_spans[..new_rem])
    } else {
        (&old_spans[lo..old_rem], &new_spans[lo..new_rem])
    };
    if let Some(e) = max_end(old_suf, old_disjoint) {
        suffix = suffix.min(old_len.saturating_sub(e));
    }
    if let Some(e) = max_end(new_suf, new_disjoint) {
        suffix = suffix.min(new_len.saturating_sub(e));
    }
    (prefix, suffix, !shifted && lo == old_spans.len() && lo == new_spans.len())
}

pub use rune_text_types::edit::hints::{common_end, common_start};

/// A paragraph's direction: its first strong character's outside its pills, or None with none.
pub(super) fn flow_of(words: &str, isolates: &[(u32, u32)]) -> Option<Flow> {
    let mut at = 0;
    for &(a, b) in isolates.iter().chain([&(words.len() as u32, words.len() as u32)]) {
        if let Some(d) = words.get(at..a as usize).and_then(Direction::of) {
            return Some(if d == Direction::Rtl { Flow::Rtl } else { Flow::Ltr });
        }
        at = at.max(b as usize);
    }
    None
}

/// `words` with each isolated pill's label between FSI and PDI.
pub(super) fn with_isolates(words: &str, isolates: &[(u32, u32)]) -> String {
    let mut out = String::with_capacity(words.len() + 2 * ISOLATE * isolates.len());
    let mut at = 0;
    for &(a, b) in isolates {
        out.push_str(&words[at..a as usize]);
        out.push('\u{2068}');
        out.push_str(&words[a as usize..b as usize]);
        out.push('\u{2069}');
        at = b as usize;
    }
    out.push_str(&words[at..]);
    out
}
