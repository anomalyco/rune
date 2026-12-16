//! `text-wrap-style: pretty` as Chromium wraps it (Blink's `ScoreLineBreaker`,
//! `third_party/blink/renderer/core/layout/inline/score_line_breaker.cc`): lines break greedily,
//! then a paragraph whose last line is one word shorter than a third of the line is broken again
//! over its last four lines (fewer when it has fewer), scoring each line by the square of the
//! room it leaves and penalising a break before the last word. The line count stays the greedy
//! one, so a text's height never moves. Pages that set it, as OpenCode's Desktop does on every
//! element, move a lone last word down with the one before it.

use std::ops::Range;
use std::sync::OnceLock;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};

use icu_segmenter::options::LineBreakOptions;
use icu_segmenter::{LineSegmenter, LineSegmenterBorrowed};
use rune_core::fx::FxHashMap;

use crate::engine::{BreakReason, BrokenParagraph, InlineBoxKind, LineView, PositionedItem};

static PRETTY: AtomicBool = AtomicBool::new(false);
static LINE_SEGMENTER: OnceLock<LineSegmenterBorrowed<'static>> = OnceLock::new();
#[cfg(test)]
static SEGMENTER_INITS: AtomicUsize = AtomicUsize::new(0);

/// Returns the process-wide cached `LineSegmenterBorrowed<'static>` used by pretty wrapping.
///
/// Mirrors `engine::analyze`'s line segmenter: uses ICU4X's compiled Thai/Lao/Khmer/Burmese
/// line dictionaries on every target where `rune-text` enables `segmenter-dictionaries` (Android,
/// non-browser wasm32, other non-delegated targets, or `feature = "segmenter-dictionaries"`), and
/// the rule-based non-complex segmenter on Windows, Apple (macOS/iOS), Linux, and browser wasm32
/// without `segmenter-dictionaries`.
fn line_segmenter() -> LineSegmenterBorrowed<'static> {
    *LINE_SEGMENTER.get_or_init(|| {
        #[cfg(test)]
        SEGMENTER_INITS.fetch_add(1, Ordering::Relaxed);
        build_line_segmenter()
    })
}

#[cfg(any(
    feature = "segmenter-dictionaries",
    not(any(
        all(target_arch = "wasm32", target_os = "unknown"),
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
    )),
))]
fn build_line_segmenter() -> LineSegmenterBorrowed<'static> {
    LineSegmenter::new_dictionary(LineBreakOptions::default())
}

#[cfg(all(
    any(
        all(target_arch = "wasm32", target_os = "unknown"),
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
    ),
    not(feature = "segmenter-dictionaries"),
))]
fn build_line_segmenter() -> LineSegmenterBorrowed<'static> {
    LineSegmenter::new_for_non_complex_scripts(LineBreakOptions::default())
}

/// Merges OS-delegated Southeast Asian (`th`, `lo`, `km`, `my`) dictionary break opportunities
/// into `breaks` on Windows (`icu.dll`), Apple (`libicucore.A.dylib`), and Linux (`libicuuc.so`)
/// without linking ICU4X's compiled line dictionaries. ASCII and non-SEA spans return immediately
/// with zero allocations.
#[cfg(all(
    any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
    not(feature = "segmenter-dictionaries"),
))]
fn merge_os_sea_line_breaks(
    slice: &str,
    span_start: usize,
    span_end: usize,
    no_wrap_ranges: &[(usize, usize)],
    breaks: &mut Vec<usize>,
) {
    if slice.is_ascii() {
        return;
    }
    let sea_runs: Vec<(usize, usize)> = crate::segmenter::complex_script_runs(slice)
        .into_iter()
        .filter_map(|(s, e, lang)| {
            (matches!(lang, "th" | "lo" | "km" | "my") && slice[s..e].chars().nth(1).is_some())
                .then_some((s, e))
        })
        .collect();
    if sea_runs.is_empty() {
        return;
    }
    let before = breaks.len();
    let mut analyzer = crate::engine::Analyzer::new();
    let mut analysis = crate::engine::Analysis::default();
    for (rs, re) in sea_runs {
        let run = &slice[rs..re];
        analyzer.analyze(
            run,
            crate::engine::BaseDirection::Auto,
            crate::engine::AnalysisMode::default(),
            crate::engine::LineBreakConfig::default(),
            &[],
            &mut analysis,
        );
        for ((rel, _), info) in run.char_indices().zip(analysis.char_info()) {
            if rel > 0 && info.is_soft_wrap_before() {
                let b = span_start + rs + rel;
                if b > span_start
                    && b < span_end
                    && !no_wrap_ranges.iter().any(|&(s, e)| s < b && b < e)
                {
                    breaks.push(b);
                }
            }
        }
    }
    if breaks.len() > before {
        breaks.sort_unstable();
        breaks.dedup();
    }
}

/// Interior soft-break byte offsets in `text[span]`, excluding any inside `no_wrap_ranges`.
///
/// On Windows, Apple (macOS/iOS), and Linux without `segmenter-dictionaries`, merges OS-delegated
/// Southeast Asian (`th`, `lo`, `km`, `my`) dictionary break opportunities into the rule-based
/// break list so pretty wrapping retains full Thai/Lao/Khmer/Burmese parity with Parley without
/// linking ICU4X's compiled line dictionaries.
fn line_breaks(text: &str, span: Range<usize>, no_wrap_ranges: &[(usize, usize)]) -> Vec<usize> {
    let slice = &text[span.clone()];
    let breaks: Vec<usize> = line_segmenter()
        .segment_str(slice)
        .map(|b| span.start + b)
        .filter(|&b| b > span.start && b < span.end && !no_wrap_ranges.iter().any(|&(s, e)| s < b && b < e))
        .collect();
    #[cfg(all(
        any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
        not(feature = "segmenter-dictionaries"),
    ))]
    {
        let mut breaks = breaks;
        merge_os_sea_line_breaks(slice, span.start, span.end, no_wrap_ranges, &mut breaks);
        breaks
    }
    #[cfg(not(all(
        any(target_os = "windows", target_vendor = "apple", target_os = "linux"),
        not(feature = "segmenter-dictionaries"),
    )))]
    breaks
}

/// Wraps the app's text as `text-wrap-style: pretty` does in Chromium: a paragraph that would end
/// on a lone short word takes a word or more down with it, pills and inline boxes included. Text
/// in a monospace family, justified, in an editor, cut to a number of lines or opted out with
/// `El::wrap_greedy` keeps greedy lines, as does, as in Chromium, a
/// paragraph whose last line holds an isolated run (inline code), one with a word broken inside to
/// fit (`wrap_anywhere`), and one in an indented block (a list item, a quote). Call it before any text is laid
/// out: layouts are cached.
pub fn set_pretty_wrap(on: bool) {
    PRETTY.store(on, Ordering::Relaxed);
}

#[doc(hidden)]
pub fn pretty_wrap() -> bool {
    PRETTY.load(Ordering::Relaxed)
}

/// Blink's `kMaxLinesForOptimal`: only a paragraph's last lines are broken again.
const MAX_LINES: usize = 4;
/// `kOrphansPenalty`, on a break before the last word (CSS px squared, as the line scores).
const ORPHANS_PENALTY: f32 = 10_000.0;
/// `kScoreOverfull`.
const OVERFULL: f32 = 1e12;
/// `kLastLinePenaltyMultiplier`.
const LAST_LINE_PENALTY: f32 = 4.0;
/// `LayoutUnit::AddEpsilon`: a line fits up to 1/64 px past its width.
const EPSILON: f32 = 1.0 / 64.0;

/// A break opportunity: where the next line would start and where this one would end (before
/// the spaces it hangs), in CSS px from the start of the stretch, and the byte it breaks before.
#[derive(Clone, Copy)]
struct Candidate {
    at: usize,
    no_break: f32,
    if_break: f32,
    penalty: f32,
}

#[derive(Clone, Copy)]
struct BoxInfo {
    index: usize,
    keep_with_prev: bool,
    keep_with_next: bool,
    transparent_zero: bool,
}

/// The room each line of a paragraph's last stretch gets to break as Chromium's pretty wrapping
/// does, for [`super::line_break::break_lines_capped`]: `((paragraph, line in it), room)` in
/// device px. Empty when every greedy line stands. `layout` is broken greedily at `max_width`
/// (device px) and unindented; `font_size` is its style's, in points.
pub(super) fn caps(layout: &BrokenParagraph, text: &str, no_wrap_ranges: &[(usize, usize)], font_size: f32, scale: f32, max_width: f32) -> Vec<((usize, usize), f32)> {
    let lines: Vec<LineView<'_>> = layout.lines().collect();
    // Inline boxes (a pill's chip, a link's icon) take room in a line: each one's metadata, by id.
    let boxes: FxHashMap<u64, BoxInfo> = if layout.inline_boxes().next().is_none() {
        FxHashMap::default()
    } else {
        let mut map = FxHashMap::default();
        for b in layout.inline_boxes() {
            if b.kind != InlineBoxKind::InFlow {
                continue;
            }
            map.entry(b.id).or_insert(BoxInfo {
                index: b.index,
                keep_with_prev: b.keep_with_prev,
                keep_with_next: b.keep_with_next,
                transparent_zero: b.transparent_break && b.width == 0.0,
            });
        }
        map
    };
    let mut out = Vec::new();
    let (mut start, mut para) = (0, 0);
    while start < lines.len() {
        let mut end = start;
        while end + 1 < lines.len() && lines[end].break_reason() != BreakReason::Explicit {
            end += 1;
        }
        if let Some(rooms) = paragraph(&lines[start..=end], &boxes, text, no_wrap_ranges, font_size, scale, max_width) {
            out.extend(rooms.into_iter().map(|(line, room)| ((para, line), room)));
        }
        para += 1;
        start = end + 1;
    }
    out
}

/// `range` of `text` without the spaces and line break that end it.
fn trimmed(text: &str, range: Range<usize>) -> Range<usize> {
    let s = &text[range.clone()];
    range.start..range.start + s.trim_end().len()
}

/// The line breaks one paragraph's lines take instead, as (line in the paragraph, room).
fn paragraph(lines: &[LineView<'_>], boxes: &FxHashMap<u64, BoxInfo>, text: &str, no_wrap_ranges: &[(usize, usize)], font_size: f32, scale: f32, max_width: f32) -> Option<Vec<(usize, f32)>> {
    let n = lines.len();
    // A line that holds no text (only an inline box) reports an empty range at `usize::MAX`:
    // nothing here can slice such a line, so keep the greedy breaks.
    let sliceable = |l: &LineView<'_>| {
        let r = l.text_range();
        r.start <= r.end && r.end <= text.len()
    };
    if n < 2 || !lines.iter().all(sliceable) || lines.iter().any(|l| l.runs().any(|r| r.is_rtl())) {
        return None;
    }
    // A word broken inside to fit (`wrap_anywhere`'s overflow-wrap) keeps the greedy lines: Blink
    // turns the score breaker off once a line overflows and breaks again (`RetryAfterOverflow`).
    if lines.iter().any(|l| l.break_reason() == BreakReason::Emergency) {
        return None;
    }
    let cont_px = lines[1].metrics().indent + (lines[1].metrics().inline_min_coord - lines[0].metrics().inline_min_coord).max(0.0);
    // `ShouldOptimize`: a last line shorter than a third of its available line width, with no break inside it.
    let last = &lines[n - 1];
    let m = last.metrics();
    let last_room = (max_width - cont_px).max(0.0);
    if last_room <= 0.0 || m.advance - m.hanging_advance >= last_room / 3.0 {
        return None;
    }
    // Nor when the last line holds an isolate (`unicode-bidi: isolate`, as Desktop sets on inline
    // code): Chromium then keeps the greedy lines. Measured in official Desktop on Windows, 1x: a
    // paragraph whose last word is inline code keeps `… for` / `session.renamed.`; the same words
    // as plain text, or in a plain `<span>`, move `for` down; an isolate on an earlier line doesn't
    // stop it.
    if text[last.text_range()].chars().any(|c| ('\u{2066}'..='\u{2069}').contains(&c)) {
        return None;
    }
    let first = n.saturating_sub(MAX_LINES);
    let window = &lines[first..];
    let span = window[0].text_range().start..trimmed(text, last.text_range()).end;
    let last_words = trimmed(text, last.text_range());
    let mut breaks = line_breaks(text, span.clone(), no_wrap_ranges);
    if !boxes.is_empty() && !breaks.is_empty() {
        let is_hws = |ch: char| {
            matches!(
                ch,
                ' ' | '\t' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
                    | '\u{202F}' | '\u{205F}' | '\u{3000}'
            )
        };
        breaks.retain(|&b| {
            !boxes.values().any(|info| {
                let idx = info.index;
                let forbid_prev = info.keep_with_prev && b <= idx && {
                    let mut prev_ws = idx;
                    if prev_ws <= text.len() && text.is_char_boundary(prev_ws) {
                        for ch in text[..prev_ws].chars().rev() {
                            if is_hws(ch) {
                                prev_ws -= ch.len_utf8();
                            } else {
                                break;
                            }
                        }
                    }
                    b >= prev_ws
                };
                let forbid_next = info.keep_with_next && b > idx && {
                    let mut after_ws = idx;
                    if after_ws <= text.len() && text.is_char_boundary(after_ws) {
                        for ch in text[after_ws..].chars() {
                            if is_hws(ch) {
                                after_ws += ch.len_utf8();
                            } else {
                                break;
                            }
                        }
                    }
                    b <= after_ws
                };
                forbid_prev || forbid_next
            })
        });
    }
    if breaks.iter().any(|&b| b > last_words.start && b < last_words.end) {
        return None;
    }
    // Each cluster's byte, x from the stretch's start and advance, and whether it's a space. An
    // inline box is a cluster at its byte, before the text that follows it there.
    let mut clusters: Vec<(usize, f32, f32, bool)> = Vec::new();
    let mut x = 0.0;
    for line in window {
        for item in line.items() {
            match item {
                PositionedItem::GlyphRun(g) => {
                    for c in g.clusters() {
                        let advance = c.advance();
                        clusters.push((c.text_range().start, x, advance, c.is_space_or_nbsp() || c.is_hard_line_break()));
                        x += advance;
                    }
                }
                PositionedItem::InlineBox(b) => {
                    let info = boxes.get(&b.id).copied();
                    if info.is_some_and(|i| i.transparent_zero && !i.keep_with_prev && !i.keep_with_next) {
                        continue;
                    }
                    let at = info.map_or(0, |i| i.index);
                    clusters.push((at, x, b.width, false));
                    x += b.width;
                }
            }
        }
    }
    // Where a line ending before cluster `i` ends: after the last cluster that isn't a space.
    let end_before = |i: usize| clusters[..i].iter().rfind(|c| !c.3).map_or(0.0, |c| c.1 + c.2);
    let css = |px: f32| px / scale;
    let mut cands = vec![Candidate { at: span.start, no_break: 0.0, if_break: 0.0, penalty: 0.0 }];
    for b in breaks {
        // The first cluster at the break's byte: a box there starts the next line.
        let i = clusters.partition_point(|c| c.0 < b);
        if clusters.get(i).is_none_or(|c| c.0 != b) {
            continue;
        }
        cands.push(Candidate { at: b, no_break: css(clusters[i].1), if_break: css(end_before(i)), penalty: 0.0 });
    }
    let end = css(end_before(clusters.len()));
    cands.push(Candidate { at: span.end, no_break: end, if_break: end, penalty: 0.0 });
    // `Optimize`: at least three opportunities, and a penalty on the one before the last word.
    if cands.len() < 5 {
        return None;
    }
    let orphan = cands.len() - 2;
    cands[orphan].penalty += ORPHANS_PENALTY;
    let width = css(max_width);
    let cont_indent = css(cont_px);
    let first_indent = if first == 0 { css(lines[0].metrics().indent) } else { cont_indent };
    if first_indent >= width || cont_indent >= width {
        return None;
    }
    let fit = width + EPSILON;
    // `SetupParameters` for unjustified text: twice the width times the font size per hyphen, and
    // twice that per line.
    let line_penalty = width * font_size * 4.0;
    let breaks = optimal(&cands, fit, first_indent, cont_indent, line_penalty);
    if breaks.len() != window.len() {
        return None;
    }
    let greedy = window[1..].iter().map(|l| l.text_range().start);
    if breaks[..breaks.len() - 1].iter().map(|&i| cands[i].at).eq(greedy) {
        return None;
    }
    // Each line but the last gets the room its words take, and a little more, so the greedy
    // breaker ends it where the scores did.
    let mut rooms = Vec::with_capacity(breaks.len() - 1);
    let mut from = 0;
    for (k, &b) in breaks[..breaks.len() - 1].iter().enumerate() {
        rooms.push((first + k, (cands[b].if_break - cands[from].no_break) * scale + 0.5));
        from = b;
    }
    Some(rooms)
}

/// `ComputeScores` and `ComputeBreakPoints`: the candidates the lines end at, in order.
fn optimal(cands: &[Candidate], fit: f32, first_indent: f32, cont_indent: f32, line_penalty: f32) -> Vec<usize> {
    // (score, the candidate the line starts at, lines so far)
    let mut scores: Vec<(f32, usize, usize)> = vec![(0.0, 0, 0)];
    let mut active = 1;
    let cont_fit = fit - cont_indent;
    for end in 1..cands.len() {
        let last = end == cands.len() - 1;
        let (mut best, mut best_prev, mut best_hope) = (f32::MAX, 0, 0.0f32);
        // Line 0 may have a different available width (`fit - first_indent`) than continuation
        // lines (`fit - cont_indent`), so score start 0 directly without letting it advance `active`/`best_hope`.
        {
            let delta = (fit - first_indent) - cands[end].if_break;
            let (width_score, extra) = if delta < 0.0 {
                (OVERFULL, 0.0)
            } else if last {
                (0.0, LAST_LINE_PENALTY * cands[0].penalty)
            } else {
                (delta * delta, 0.0)
            };
            let score = scores[0].0 + width_score + extra;
            if score <= best {
                best = score;
                best_prev = 0;
            }
        }
        let start_edge = cands[end].if_break - cont_fit;
        let mut start = active;
        while start < end {
            let cur = start;
            start += 1;
            let start_score = scores[cur].0;
            if start_score + best_hope >= best {
                continue;
            }
            let delta = cands[cur].no_break - start_edge;
            let (mut width_score, mut extra) = (0.0, 0.0);
            if delta < 0.0 {
                width_score = OVERFULL;
                active = cur + 1;
            } else {
                if last {
                    extra = LAST_LINE_PENALTY * cands[cur].penalty;
                } else {
                    width_score = delta * delta;
                }
                best_hope = width_score;
            }
            let score = start_score + width_score + extra;
            if score <= best {
                best = score;
                best_prev = cur;
            }
        }
        scores.push((best + cands[end].penalty + line_penalty, best_prev, scores[best_prev].2 + 1));
    }
    // `scores[i].2` counts the lines on the path back to candidate 0: exactly the pushes below.
    let mut out = Vec::with_capacity(scores[cands.len() - 1].2);
    let mut i = cands.len() - 1;
    while i > 0 {
        out.push(i);
        i = scores[i].1;
    }
    out.reverse();
    out
}

#[cfg(test)]
#[path = "pretty_tests.rs"]
mod tests;
