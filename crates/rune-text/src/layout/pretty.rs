//! `text-wrap-style: pretty` as Chromium wraps it (Blink's `ScoreLineBreaker`,
//! `third_party/blink/renderer/core/layout/inline/score_line_breaker.cc`): lines break greedily,
//! then a paragraph whose last line is one word shorter than a third of the line is broken again
//! over its last four lines (fewer when it has fewer), scoring each line by the square of the
//! room it leaves and penalising a break before the last word. The line count stays the greedy
//! one, so a text's height never moves. Pages that set it, as OpenCode's Desktop does on every
//! element, move a lone last word down with the one before it.

use std::cell::{Cell, RefCell, RefMut};
use std::ops::Range;

use rune_core::fx::{FxBuildHasher, FxHashMap};
use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};
use rune_unicode::{LineBreakOptions, line_break_boundaries};

use crate::engine::{BreakReason, BrokenParagraph, InlineBoxKind, LineView, PositionedItem};

#[inline]
fn is_normalized_no_wrap(ranges: &[(usize, usize)]) -> bool {
    let mut prev_end = 0_usize;
    for &(s, e) in ranges {
        if s >= e || s < prev_end {
            return false;
        }
        prev_end = e;
    }
    true
}

fn normalize_no_wrap_into(ranges: &[(usize, usize)], out: &mut Vec<(usize, usize)>) {
    out.clear();
    out.extend(ranges.iter().copied().filter(|&(s, e)| s < e));
    if out.len() > 1 {
        rune_core::sort::small_sort_unstable_by(out, |a, b| a < b);
        // Merge only strictly overlapping ranges (`next.0 < prev.1`) so touching ranges
        // `(a, b)` and `(b, c)` preserve a break opportunity at byte `b`.
        out.dedup_by(|next, prev| {
            if next.0 < prev.1 {
                prev.1 = prev.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
}

/// Monotonic membership cursor over normalized `no_wrap_ranges` (`s < b && b < e`), rewinding via
/// binary search if queried out of order.
struct NoWrapCursor<'a> {
    ranges: &'a [(usize, usize)],
    idx: usize,
    last: usize,
}

impl<'a> NoWrapCursor<'a> {
    #[inline]
    fn new(ranges: &'a [(usize, usize)]) -> Self {
        Self { ranges, idx: 0, last: 0 }
    }

    #[inline]
    fn contains(&mut self, b: usize) -> bool {
        if self.ranges.is_empty() {
            return false;
        }
        if b < self.last {
            self.idx = self.ranges.partition_point(|&(_, e)| e <= b);
        }
        self.last = b;
        while self.idx < self.ranges.len() && self.ranges[self.idx].1 <= b {
            self.idx += 1;
        }
        self.ranges.get(self.idx).is_some_and(|&(s, _)| s < b)
    }
}

/// Merges OS-delegated Southeast Asian (`th`, `lo`, `km`, `my`) dictionary break opportunities
/// into `breaks` on Windows (`icu.dll`), Apple, Android (`libicu.so`), and Linux/BSD
/// (`libicuuc.so`). Expects normalized `no_wrap_ranges`. Mirrors `segmenter::complex_script_runs`
/// inline and reuses `sea` across runs and paragraphs; ASCII and non-SEA spans never allocate.
#[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
fn merge_os_sea_line_breaks(
    slice: &str,
    span_start: usize,
    span_end: usize,
    no_wrap_ranges: &[(usize, usize)],
    breaks: &mut Vec<usize>,
    sea: &mut Option<(crate::engine::Analyzer, crate::engine::Analysis)>,
) {
    use crate::engine::{AnalysisMode, BaseDirection, LineBreakConfig, analyze::dict_language};
    use rune_unicode::{Script, WordBreak};
    if slice.is_ascii() {
        return;
    }
    let before = breaks.len();
    let mut cursor = NoWrapCursor::new(no_wrap_ranges);
    let mut analyze_run = |rs: usize, re: usize| {
        let run = &slice[rs..re];
        if run.chars().nth(1).is_none() { return; }
        let (analyzer, analysis) = sea.get_or_insert_default();
        analyzer.analyze(run, BaseDirection::Auto, AnalysisMode::default(), LineBreakConfig::default(), &[], analysis);
        for ((rel, _), info) in run.char_indices().zip(analysis.char_info()) {
            if rel > 0 && info.is_soft_wrap_before() {
                let b = span_start + rs + rel;
                if b > span_start && b < span_end && !cursor.contains(b) { breaks.push(b); }
            }
        }
    };
    let mut open: Option<(usize, &'static str, bool)> = None;
    for (at, ch) in slice.char_indices() {
        let props = rune_unicode::lookup(ch);
        let (script, wb) = (props.script(), props.word_break());
        let starts = if matches!(wb, WordBreak::Numeric | WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ) { None } else { dict_language(script) };
        if let Some((start, lang, is_sa)) = open {
            let cont = script == Script::Inherited || props.general_category().is_mark() || matches!(ch, '\u{200C}' | '\u{200D}' | '\u{30FC}');
            if cont || starts.is_some_and(|(l, _)| l == lang) { continue; }
            if is_sa { analyze_run(start, at); }
        }
        open = starts.map(|(lang, is_sa)| (at, lang, is_sa));
    }
    if let Some((start, _, true)) = open { analyze_run(start, slice.len()); }
    if breaks.len() > before {
        rune_core::sort::sort_usize(breaks);
        breaks.dedup();
    }
}

/// Fills `breaks` with strictly ascending interior soft-break byte offsets in `text[span]`,
/// excluding any strictly inside normalized `no_wrap_ranges` (sorted, non-empty, non-overlapping;
/// touching ranges remain distinct).
///
/// On Windows, Apple (macOS/iOS), Android, and Linux/BSD, merges OS-delegated Southeast Asian
/// (`th`, `lo`, `km`, `my`) dictionary break opportunities into the rule-based break list.
fn line_breaks_into(
    text: &str,
    span: Range<usize>,
    no_wrap_ranges: &[(usize, usize)],
    breaks: &mut Vec<usize>,
    #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    sea: &mut Option<(crate::engine::Analyzer, crate::engine::Analysis)>,
) {
    breaks.clear();
    let slice = &text[span.clone()];
    let start_idx = no_wrap_ranges.partition_point(|&(_, e)| e <= span.start);
    let no_wrap = &no_wrap_ranges[start_idx..];
    let mut cursor = NoWrapCursor::new(no_wrap);
    breaks.extend(
        line_break_boundaries(slice, LineBreakOptions::default())
            .map(|b| span.start + b)
            .filter(|&b| b > span.start && b < span.end && !cursor.contains(b)),
    );
    #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    merge_os_sea_line_breaks(slice, span.start, span.end, no_wrap, breaks, sea);
}

#[cfg(test)]
fn line_breaks(text: &str, span: Range<usize>, no_wrap_ranges: &[(usize, usize)]) -> Vec<usize> {
    let mut breaks = Vec::new();
    let mut norm = Vec::new();
    let normalized = if is_normalized_no_wrap(no_wrap_ranges) {
        no_wrap_ranges
    } else {
        normalize_no_wrap_into(no_wrap_ranges, &mut norm);
        norm.as_slice()
    };
    line_breaks_into(
        text,
        span,
        normalized,
        &mut breaks,
        #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        &mut None,
    );
    breaks
}

pub use rune_text_types::spec::{pretty_wrap, set_pretty_wrap};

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
/// Maximum element capacity retained per buffer in [`PrettyScratch`] after each call.
const MAX_RETAINED_CAP: usize = 1_024;
/// Warm element capacity retained per buffer in [`PrettyScratch`] during active trim passes.
const ACTIVE_TRIM_CAP: usize = 256;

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

struct PrettyCtx<'a> {
    layout: &'a BrokenParagraph,
    text: &'a str,
    no_wrap_ranges: &'a [(usize, usize)],
    font_size: f32,
    scale: f32,
    max_width: f32,
}

struct BlockState {
    boxes_loaded: bool,
    box_forbid_built: bool,
    no_wrap_in_scratch: bool,
}

struct PrettyScratch {
    breaks: Vec<usize>,
    norm_no_wrap: Vec<(usize, usize)>,
    box_forbid: Vec<(usize, usize)>,
    clusters: Vec<(usize, f32, f32, bool)>,
    cands: Vec<Candidate>,
    scores: Vec<(f32, usize, usize)>,
    boxes: FxHashMap<u64, BoxInfo>,
    out: Vec<((usize, usize), f32)>,
    #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    sea: Option<(crate::engine::Analyzer, crate::engine::Analysis)>,
}

impl PrettyScratch {
    const fn new() -> Self {
        Self {
            breaks: Vec::new(),
            norm_no_wrap: Vec::new(),
            box_forbid: Vec::new(),
            clusters: Vec::new(),
            cands: Vec::new(),
            scores: Vec::new(),
            boxes: FxHashMap::with_hasher(FxBuildHasher),
            out: Vec::new(),
            #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
            sea: None,
        }
    }

    fn clear(&mut self) {
        self.breaks.clear();
        self.norm_no_wrap.clear();
        self.box_forbid.clear();
        self.clusters.clear();
        self.cands.clear();
        self.scores.clear();
        self.boxes.clear();
        self.out.clear();
        #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        if let Some((_, analysis)) = &mut self.sea { analysis.clear(); }
    }

    fn trim_to(&mut self, max_cap: usize) {
        trim_vec(&mut self.breaks, max_cap);
        trim_vec(&mut self.norm_no_wrap, max_cap);
        trim_vec(&mut self.box_forbid, max_cap);
        trim_vec(&mut self.clusters, max_cap);
        trim_vec(&mut self.cands, max_cap);
        trim_vec(&mut self.scores, max_cap);
        trim_map(&mut self.boxes, max_cap);
        trim_vec(&mut self.out, max_cap);
        #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        if self.sea.as_mut().is_some_and(|(_, a)| { a.clear(); a.info.capacity() > max_cap || a.levels.capacity() > max_cap }) {
            self.sea = None;
        }
    }

    fn clear_all(&mut self) {
        *self = Self::new();
    }
}

#[inline]
fn trim_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    vec.clear();
    if vec.capacity() > max_cap {
        *vec = Vec::new();
    }
}

#[inline]
fn trim_map<K, V>(map: &mut FxHashMap<K, V>, max_cap: usize) {
    map.clear();
    if map.capacity() > hash_usable_cap(max_cap) {
        *map = FxHashMap::with_hasher(FxBuildHasher);
    }
}

rune_core::tls::thread_local! {
    static PRETTY_SCRATCH: RefCell<PrettyScratch> = const { RefCell::new(PrettyScratch::new()) };
    static PRETTY_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_pretty_scratch() {
    PRETTY_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_all();
            }
        })
        .ok();
}

fn trim_pretty_scratch_active() {
    PRETTY_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_CAP);
            }
        })
        .ok();
}

fn with_pretty_scratch<R>(f: impl FnOnce(&mut PrettyScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, PrettyScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_to(MAX_RETAINED_CAP);
        }
    }
    if !PRETTY_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_pretty_scratch);
        register_thread_trim_hook(trim_pretty_scratch_active);
    }
    let mut f = Some(f);
    if let Ok(res) = PRETTY_SCRATCH.try_with(|cell| {
        let run = f.take().expect("pretty scratch closure consumed once");
        match cell.try_borrow_mut() {
            Ok(guard) => {
                let mut scoped = ScratchGuard(guard);
                scoped.0.clear();
                run(&mut scoped.0)
            }
            Err(_) => run(&mut PrettyScratch::new()),
        }
    }) {
        return res;
    }
    f.expect("pretty scratch closure consumed once")(&mut PrettyScratch::new())
}

/// Passes the room each line of a paragraph's last stretch gets to break as Chromium's pretty
/// wrapping does to `f`: `((paragraph, line in it), room)` in device px, backed by thread-local
/// scratch storage. Empty when every greedy line stands. `layout` is broken greedily at
/// `max_width` (device px) and unindented; `font_size` is its style's, in points.
pub(super) fn with_caps<R>(
    layout: &BrokenParagraph,
    text: &str,
    no_wrap_ranges: &[(usize, usize)],
    font_size: f32,
    scale: f32,
    max_width: f32,
    f: impl FnOnce(&[((usize, usize), f32)]) -> R,
) -> R {
    let line_count = layout.len();
    if line_count < 2 {
        return f(&[]);
    }
    let ctx = PrettyCtx { layout, text, no_wrap_ranges, font_size, scale, max_width };
    let (mut start, mut para) = (0, 0);
    let first_hit = loop {
        if start >= line_count {
            return f(&[]);
        }
        let end = paragraph_end(layout, start, line_count);
        if let Some(cont_px) = eligible_cont_px(&ctx, start, end) {
            break (start, end, para, cont_px);
        }
        para += 1;
        start = end + 1;
    };
    with_pretty_scratch(|scratch| {
        let no_wrap_in_scratch = !is_normalized_no_wrap(ctx.no_wrap_ranges);
        if no_wrap_in_scratch {
            normalize_no_wrap_into(ctx.no_wrap_ranges, &mut scratch.norm_no_wrap);
        }
        let mut state = BlockState { boxes_loaded: false, box_forbid_built: false, no_wrap_in_scratch };
        let (first_start, first_end, mut para, first_cont_px) = first_hit;
        if let Some((rooms, len)) = paragraph(&ctx, first_start, first_end, first_cont_px, &mut state, scratch) {
            scratch.out.extend(rooms[..len].iter().map(|&(line, room)| ((para, line), room)));
        }
        para += 1;
        let mut start = first_end + 1;
        while start < line_count {
            let end = paragraph_end(layout, start, line_count);
            if let Some(cont_px) = eligible_cont_px(&ctx, start, end) {
                if let Some((rooms, len)) = paragraph(&ctx, start, end, cont_px, &mut state, scratch) {
                    scratch.out.extend(rooms[..len].iter().map(|&(line, room)| ((para, line), room)));
                }
            }
            para += 1;
            start = end + 1;
        }
        f(&scratch.out)
    })
}

#[inline]
fn paragraph_end(layout: &BrokenParagraph, start: usize, line_count: usize) -> usize {
    let mut end = start;
    while end + 1 < line_count && layout.get(end).is_some_and(|l| l.break_reason() != BreakReason::Explicit) {
        end += 1;
    }
    end
}

#[inline]
fn is_sliceable(line: LineView<'_>, text_len: usize) -> bool {
    let r = line.text_range();
    r.start <= r.end && r.end <= text_len
}

/// Inline boxes (a pill's chip, a link's icon) take room in a line: records each in-flow box's
/// metadata by id into `boxes`. Leaves `boxes` unallocated when `layout` has no in-flow boxes.
fn load_boxes(layout: &BrokenParagraph, boxes: &mut FxHashMap<u64, BoxInfo>) {
    for b in layout.inline_boxes() {
        if b.kind != InlineBoxKind::InFlow {
            continue;
        }
        boxes.entry(b.id).or_insert(BoxInfo {
            index: b.index,
            keep_with_prev: b.keep_with_prev,
            keep_with_next: b.keep_with_next,
            transparent_zero: b.transparent_break && b.width == 0.0,
        });
    }
}

/// `range` of `text` without the spaces and line break that end it.
fn trimmed(text: &str, range: Range<usize>) -> Range<usize> {
    let s = &text[range.clone()];
    range.start..range.start + s.trim_end().len()
}

/// Returns the continuation-line indent (device px) when `layout[start..=end]` satisfies all
/// `ShouldOptimize` and eligibility preconditions, testing the cheap last-line width and isolate
/// gates before scanning earlier lines' runs.
fn eligible_cont_px(ctx: &PrettyCtx<'_>, start: usize, end: usize) -> Option<f32> {
    if end <= start {
        return None;
    }
    let first = ctx.layout.get(start)?;
    let second = ctx.layout.get(start + 1)?;
    let last = ctx.layout.get(end)?;
    let m0 = first.metrics();
    let m1 = second.metrics();
    let m = last.metrics();
    let cont_px = m1.indent + (m1.inline_min_coord - m0.inline_min_coord).max(0.0);
    // `ShouldOptimize`: a last line shorter than a third of its available line width, with no
    // break inside it. Keep `<=` / `>=` verbatim so `NaN` behavior stays identical.
    let last_room = (ctx.max_width - cont_px).max(0.0);
    if last_room <= 0.0 || m.advance - m.hanging_advance >= last_room / 3.0 {
        return None;
    }
    if last.break_reason() == BreakReason::Emergency {
        return None;
    }
    let text_len = ctx.text.len();
    let last_range = last.text_range();
    if last_range.start > last_range.end || last_range.end > text_len {
        return None;
    }
    // Nor when the last line holds an isolate (`unicode-bidi: isolate`, as Desktop sets on inline
    // code): Chromium then keeps the greedy lines. Measured in official Desktop on Windows, 1x: a
    // paragraph whose last word is inline code keeps `… for` / `session.renamed.`; the same words
    // as plain text, or in a plain `<span>`, move `for` down; an isolate on an earlier line doesn't
    // stop it.
    if ctx.text[last_range].chars().any(|c| ('\u{2066}'..='\u{2069}').contains(&c)) {
        return None;
    }
    // A line that holds no text (only an inline box) reports an empty range at `usize::MAX`:
    // nothing here can slice such a line, so keep the greedy breaks. A word broken inside to fit
    // (`wrap_anywhere`'s overflow-wrap) also keeps the greedy lines: Blink turns the score breaker
    // off once a line overflows and breaks again (`RetryAfterOverflow`).
    for idx in start..end {
        let line = ctx.layout.get(idx)?;
        if !is_sliceable(line, text_len) || line.break_reason() == BreakReason::Emergency {
            return None;
        }
    }
    for idx in start..=end {
        let line = ctx.layout.get(idx)?;
        if line.runs().any(|r| r.is_rtl()) {
            return None;
        }
    }
    Some(cont_px)
}

#[inline]
fn is_hws(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
            | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Precomputes sorted, non-overlapping closed byte intervals `[lo, hi]` where inline boxes with
/// `keep_with_prev` / `keep_with_next` forbid line breaks.
fn build_box_forbid(text: &str, boxes: &FxHashMap<u64, BoxInfo>, out: &mut Vec<(usize, usize)>) {
    out.clear();
    for info in boxes.values() {
        if !info.keep_with_prev && !info.keep_with_next {
            continue;
        }
        let idx = info.index;
        let on_boundary = idx <= text.len() && text.is_char_boundary(idx);
        let prev_ws = if info.keep_with_prev && on_boundary {
            text[..idx].trim_end_matches(is_hws).len()
        } else {
            idx
        };
        let after_ws = if info.keep_with_next && on_boundary {
            text.len() - text[idx..].trim_start_matches(is_hws).len()
        } else {
            idx
        };
        if info.keep_with_prev {
            out.push((prev_ws, after_ws));
        } else if after_ws > idx {
            out.push((idx + 1, after_ws));
        }
    }
    if out.len() > 1 {
        rune_core::sort::small_sort_unstable_by(out, |a, b| a < b);
        // Merge overlapping or touching closed intervals `[lo, hi]` (`next.0 <= prev.1`).
        out.dedup_by(|next, prev| {
            if next.0 <= prev.1 {
                prev.1 = prev.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
}

/// Drops any break offset inside a sorted, non-overlapping closed interval of `forbid`.
fn filter_breaks_by_forbid(forbid: &[(usize, usize)], breaks: &mut Vec<usize>) {
    let Some(&first) = breaks.first() else {
        return;
    };
    if forbid.is_empty() {
        return;
    }
    let mut fi = forbid.partition_point(|&(_, hi)| hi < first);
    let mut last_b = 0_usize;
    breaks.retain(|&b| {
        if b < last_b {
            fi = forbid.partition_point(|&(_, hi)| hi < b);
        }
        last_b = b;
        while fi < forbid.len() && forbid[fi].1 < b {
            fi += 1;
        }
        forbid.get(fi).is_none_or(|&(lo, _)| b < lo)
    });
}

/// The line breaks one paragraph's lines take instead, as `(line in the paragraph, room)`.
fn paragraph(
    ctx: &PrettyCtx<'_>,
    start: usize,
    end: usize,
    cont_px: f32,
    state: &mut BlockState,
    scratch: &mut PrettyScratch,
) -> Option<([(usize, f32); MAX_LINES - 1], usize)> {
    let n = end - start + 1;
    let first = n.saturating_sub(MAX_LINES);
    let window_start = start + first;
    let window_len = n - first;
    let first_line = ctx.layout.get(window_start)?;
    let last = ctx.layout.get(end)?;
    let last_words = trimmed(ctx.text, last.text_range());
    let span = first_line.text_range().start..last_words.end;
    let no_wrap = if state.no_wrap_in_scratch {
        scratch.norm_no_wrap.as_slice()
    } else {
        ctx.no_wrap_ranges
    };
    line_breaks_into(
        ctx.text, span.clone(), no_wrap, &mut scratch.breaks,
        #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        &mut scratch.sea,
    );
    if !state.boxes_loaded {
        load_boxes(ctx.layout, &mut scratch.boxes);
        state.boxes_loaded = true;
    }
    if !scratch.breaks.is_empty() && !scratch.boxes.is_empty() {
        if !state.box_forbid_built {
            build_box_forbid(ctx.text, &scratch.boxes, &mut scratch.box_forbid);
            state.box_forbid_built = true;
        }
        filter_breaks_by_forbid(&scratch.box_forbid, &mut scratch.breaks);
    }
    if scratch.breaks.iter().any(|&b| b > last_words.start && b < last_words.end) {
        return None;
    }
    // Each cluster's byte, x from the stretch's start and advance, and whether it's a space. An
    // inline box is a cluster at its byte, before the text that follows it there.
    scratch.clusters.clear();
    let mut x = 0.0;
    for line_idx in window_start..=end {
        let line = ctx.layout.get(line_idx)?;
        for item in line.items() {
            match item {
                PositionedItem::GlyphRun(g) => {
                    for c in g.clusters() {
                        let advance = c.advance();
                        scratch.clusters.push((
                            c.text_range().start,
                            x,
                            advance,
                            c.is_space_or_nbsp() || c.is_hard_line_break(),
                        ));
                        x += advance;
                    }
                }
                PositionedItem::InlineBox(b) => {
                    let info = scratch.boxes.get(&b.id).copied();
                    if info.is_some_and(|i| i.transparent_zero && !i.keep_with_prev && !i.keep_with_next) {
                        continue;
                    }
                    let at = info.map_or(0, |i| i.index);
                    scratch.clusters.push((at, x, b.width, false));
                    x += b.width;
                }
            }
        }
    }
    // Where a line ending before cluster `i` ends: after the last cluster that isn't a space.
    let clusters = &scratch.clusters;
    let end_before = |i: usize| clusters[..i].iter().rfind(|c| !c.3).map_or(0.0, |c| c.1 + c.2);
    let css = |px: f32| px / ctx.scale;
    scratch.cands.clear();
    scratch.cands.push(Candidate { at: span.start, no_break: 0.0, if_break: 0.0, penalty: 0.0 });
    for &b in &scratch.breaks {
        // The first cluster at the break's byte: a box there starts the next line.
        let i = clusters.partition_point(|c| c.0 < b);
        if clusters.get(i).is_none_or(|c| c.0 != b) {
            continue;
        }
        scratch.cands.push(Candidate {
            at: b,
            no_break: css(clusters[i].1),
            if_break: css(end_before(i)),
            penalty: 0.0,
        });
    }
    let end_x = css(end_before(clusters.len()));
    scratch.cands.push(Candidate { at: span.end, no_break: end_x, if_break: end_x, penalty: 0.0 });
    // `Optimize`: at least three opportunities, and a penalty on the one before the last word.
    if scratch.cands.len() < 5 {
        return None;
    }
    let orphan = scratch.cands.len() - 2;
    scratch.cands[orphan].penalty += ORPHANS_PENALTY;
    let width = css(ctx.max_width);
    let cont_indent = css(cont_px);
    let first_indent = if first == 0 { css(first_line.metrics().indent) } else { cont_indent };
    if first_indent >= width || cont_indent >= width {
        return None;
    }
    let fit = width + EPSILON;
    // `SetupParameters` for unjustified text: twice the width times the font size per hyphen, and
    // twice that per line.
    let line_penalty = width * ctx.font_size * 4.0;
    let chosen = optimal(
        &scratch.cands,
        fit,
        first_indent,
        cont_indent,
        line_penalty,
        window_len,
        &mut scratch.scores,
    )?;
    let greedy = (window_start + 1..=end).filter_map(|idx| ctx.layout.get(idx).map(|l| l.text_range().start));
    if chosen[..window_len - 1].iter().map(|&i| scratch.cands[i].at).eq(greedy) {
        return None;
    }
    // Each line but the last gets the room its words take, and a little more, so the greedy
    // breaker ends it where the scores did.
    let mut rooms = [(0, 0.0); MAX_LINES - 1];
    let mut from = 0;
    for (k, &b) in chosen[..window_len - 1].iter().enumerate() {
        rooms[k] = (first + k, (scratch.cands[b].if_break - scratch.cands[from].no_break) * ctx.scale + 0.5);
        from = b;
    }
    Some((rooms, window_len - 1))
}

/// `ComputeScores` and `ComputeBreakPoints`: the candidates the lines end at, in order,
/// returning `None` when the optimal path length differs from `expected_lines` (`<= MAX_LINES`).
fn optimal(
    cands: &[Candidate],
    fit: f32,
    first_indent: f32,
    cont_indent: f32,
    line_penalty: f32,
    expected_lines: usize,
    scores: &mut Vec<(f32, usize, usize)>,
) -> Option<[usize; MAX_LINES]> {
    // (score, the candidate the line starts at, lines so far)
    scores.clear();
    scores.push((0.0, 0, 0));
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
    // `scores[i].2` counts the lines on the path back to candidate 0: skip backtracking whenever
    // the line count differs from `expected_lines` (always `<= MAX_LINES`).
    let count = scores[cands.len() - 1].2;
    if count != expected_lines || count > MAX_LINES {
        return None;
    }
    let mut out = [0; MAX_LINES];
    let mut k = count;
    let mut i = cands.len() - 1;
    while i > 0 {
        k -= 1;
        out[k] = i;
        i = scores[i].1;
    }
    Some(out)
}

#[cfg(test)]
#[path = "pretty_tests.rs"]
mod tests;

#[cfg(test)]
mod scratch_tests {
    use rune_core::fx::FxHashMap;
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    use super::{
        ACTIVE_TRIM_CAP, BoxInfo, Candidate, MAX_RETAINED_CAP, NoWrapCursor, PRETTY_SCRATCH,
        build_box_forbid, filter_breaks_by_forbid, is_hws, is_normalized_no_wrap, line_breaks,
        normalize_no_wrap_into, optimal, with_pretty_scratch,
    };

    #[test]
    fn pretty_scratch_reuses_trims_and_clears_on_hooks_and_reentry() {
        run_thread_rest_hooks();
        with_pretty_scratch(|s| {
            s.breaks.reserve(64);
            s.breaks.push(7);
            s.norm_no_wrap.reserve(64);
            s.norm_no_wrap.push((1, 4));
            s.box_forbid.reserve(64);
            s.box_forbid.push((2, 3));
            s.clusters.reserve(64);
            s.cands.reserve(64);
            s.scores.reserve(64);
            s.out.reserve(8);
            s.boxes.insert(
                1,
                BoxInfo { index: 0, keep_with_prev: false, keep_with_next: false, transparent_zero: false },
            );
            with_pretty_scratch(|nested| {
                assert!(nested.breaks.is_empty());
                assert!(nested.norm_no_wrap.is_empty());
                assert!(nested.box_forbid.is_empty());
                nested.breaks.push(99);
            });
            assert_eq!(s.breaks, [7]);
        });
        with_pretty_scratch(|s| {
            assert!(s.breaks.is_empty());
            assert!(s.norm_no_wrap.is_empty());
            assert!(s.box_forbid.is_empty());
            assert!(s.boxes.is_empty());
            assert!(s.breaks.capacity() >= 64);
            assert!(s.norm_no_wrap.capacity() >= 64);
            assert!(s.box_forbid.capacity() >= 64);
            s.breaks.reserve(ACTIVE_TRIM_CAP + 128);
            s.norm_no_wrap.reserve(ACTIVE_TRIM_CAP + 128);
            s.box_forbid.reserve(MAX_RETAINED_CAP + 256);
            s.clusters.reserve(MAX_RETAINED_CAP + 256);
            s.boxes.reserve(MAX_RETAINED_CAP * 4);
        });
        PRETTY_SCRATCH.with(|cell| {
            let s = cell.borrow();
            assert!(s.breaks.capacity() > ACTIVE_TRIM_CAP);
            assert!(s.norm_no_wrap.capacity() > ACTIVE_TRIM_CAP);
            assert_eq!(s.box_forbid.capacity(), 0);
            assert_eq!(s.clusters.capacity(), 0);
            assert_eq!(s.boxes.capacity(), 0);
        });
        run_thread_trim_hooks();
        PRETTY_SCRATCH.with(|cell| {
            let s = cell.borrow();
            assert_eq!(s.breaks.capacity(), 0);
            assert_eq!(s.norm_no_wrap.capacity(), 0);
            assert!(s.cands.capacity() >= 64);
        });
        run_thread_rest_hooks();
        PRETTY_SCRATCH.with(|cell| {
            let s = cell.borrow();
            assert_eq!(s.breaks.capacity(), 0);
            assert_eq!(s.norm_no_wrap.capacity(), 0);
            assert_eq!(s.box_forbid.capacity(), 0);
            assert_eq!(s.clusters.capacity(), 0);
            assert_eq!(s.cands.capacity(), 0);
            assert_eq!(s.scores.capacity(), 0);
            assert_eq!(s.boxes.capacity(), 0);
            assert_eq!(s.out.capacity(), 0);
        });
    }

    #[test]
    fn no_wrap_cursor_preserves_touching_boundaries_and_normalizes_ranges() {
        let touching = [(2, 5), (5, 8)];
        assert!(is_normalized_no_wrap(&[]));
        assert!(is_normalized_no_wrap(&touching));
        assert!(!is_normalized_no_wrap(&[(2, 5), (4, 8)]));
        assert!(!is_normalized_no_wrap(&[(5, 8), (2, 5)]));
        assert!(!is_normalized_no_wrap(&[(5, 5)]));
        assert!(!is_normalized_no_wrap(&[(8, 5)]));
        // Touching ranges keep the break at their shared byte (6), while suppressing 3 and 9.
        assert_eq!(line_breaks("aa bb cc dd", 0..11, &[(0, 6), (6, 11)]), [6]);

        let mut norm = Vec::new();
        normalize_no_wrap_into(&[(5, 8), (5, 5), (9, 2), (2, 5), (2, 5), (5, 6)], &mut norm);
        assert_eq!(norm, [(2, 5), (5, 8)]);

        let dirty = [(5, 8), (4, 6), (12, 10), (1, 1), (0, 2), (8, 11), (usize::MAX - 1, usize::MAX), (usize::MAX - 2, usize::MAX)];
        normalize_no_wrap_into(&dirty, &mut norm);
        let probes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, usize::MAX - 2, usize::MAX - 1, usize::MAX];
        let mut cursor = NoWrapCursor::new(&norm);
        for &b in probes.iter().chain(probes.iter().rev()) {
            let expected = dirty.iter().any(|&(s, e)| s < b && b < e);
            assert_eq!(cursor.contains(b), expected, "mismatch at byte {b}");
        }
    }

    #[test]
    fn box_forbid_matches_keep_with_prev_and_next_edges() {
        let text = "a  \u{00A0}b\n\t\u{3000}c";
        let mut boxes = FxHashMap::default();
        let specs = [
            (0, true, false),
            (3, true, true),
            (4, false, true),
            (6, false, true),
            (8, true, false),
            (text.len(), true, true),
            (text.len() + 3, true, true),
            (usize::MAX, true, true),
            (5, false, false),
        ];
        for (id, (index, keep_with_prev, keep_with_next)) in specs.into_iter().enumerate() {
            boxes.insert(id as u64, BoxInfo { index, keep_with_prev, keep_with_next, transparent_zero: false });
        }
        let mut forbid = Vec::new();
        build_box_forbid(text, &boxes, &mut forbid);
        let all: Vec<usize> = (0..=text.len() + 4).chain([usize::MAX]).collect();
        let naive = |b: usize| {
            boxes.values().any(|info| {
                let idx = info.index;
                let ok = idx <= text.len() && text.is_char_boundary(idx);
                let prev = info.keep_with_prev && b <= idx && {
                    let mut p = idx;
                    if ok {
                        for ch in text[..p].chars().rev() {
                            if is_hws(ch) { p -= ch.len_utf8(); } else { break; }
                        }
                    }
                    b >= p
                };
                let next = info.keep_with_next && b > idx && {
                    let mut a = idx;
                    if ok {
                        for ch in text[a..].chars() {
                            if is_hws(ch) { a += ch.len_utf8(); } else { break; }
                        }
                    }
                    b <= a
                };
                prev || next
            })
        };
        let mut got = all.clone();
        filter_breaks_by_forbid(&forbid, &mut got);
        let expected: Vec<usize> = all.iter().copied().filter(|&b| !naive(b)).collect();
        assert_eq!(got, expected);
        // Rewind path on unsorted input also matches the naive predicate.
        let mut rev: Vec<usize> = all.into_iter().rev().collect();
        filter_breaks_by_forbid(&forbid, &mut rev);
        rev.reverse();
        assert_eq!(rev, expected);

        // `keep_with_next` alone allows breaking right at `idx` and forbids only `(idx, after_ws]`.
        let mut single = FxHashMap::default();
        single.insert(1, BoxInfo { index: 1, keep_with_prev: false, keep_with_next: true, transparent_zero: false });
        build_box_forbid("x \u{00A0}y", &single, &mut forbid);
        assert_eq!(forbid, [(2, 4)]);
        build_box_forbid("xy", &single, &mut forbid);
        assert!(forbid.is_empty());
    }

    #[test]
    fn optimal_filters_mismatched_line_count_and_preserves_tie_order() {
        let cands = [
            Candidate { at: 0, no_break: 0.0, if_break: 0.0, penalty: 0.0 },
            Candidate { at: 4, no_break: 40.0, if_break: 30.0, penalty: 0.0 },
            Candidate { at: 8, no_break: 80.0, if_break: 70.0, penalty: 0.0 },
            Candidate { at: 12, no_break: 120.0, if_break: 110.0, penalty: 0.0 },
            Candidate { at: 16, no_break: 150.0, if_break: 150.0, penalty: 0.0 },
        ];
        let mut scores = Vec::new();
        assert!(optimal(&cands, 100.0, 0.0, 0.0, 0.0, 3, &mut scores).is_none());
        let chosen = optimal(&cands, 100.0, 0.0, 0.0, 0.0, 2, &mut scores).expect("2-line path");
        assert_eq!(&chosen[..2], &[2, 4]);
        assert_eq!((scores[3].1, scores[3].2), (2, 2));
    }

    #[cfg(any(target_os = "windows", target_vendor = "apple", target_os = "linux", target_os = "android", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    #[test]
    fn sea_scratch_skips_non_sea_reuses_and_releases_on_trim_and_rest() {
        use super::merge_os_sea_line_breaks;
        let (mut breaks, mut sea) = (Vec::new(), None);
        for skip in ["plain ascii", "café 😀", "日本語と中文テスト", "ก ๑๒๓"] {
            merge_os_sea_line_breaks(skip, 0, skip.len(), &[], &mut breaks, &mut sea);
            assert!(sea.is_none(), "non-SEA or single-scalar {skip:?} must not init sea scratch");
        }
        let thai = "ภาษาไทยเป็นภาษาประจำชาติ";
        let short = "สวัสดี";
        let mixed = "日本語ภาษาไทยสวัสดี";
        let mut fresh = Vec::new();
        merge_os_sea_line_breaks(thai, 0, thai.len(), &[], &mut breaks, &mut sea);
        merge_os_sea_line_breaks(thai, 0, thai.len(), &[], &mut fresh, &mut None);
        assert_eq!(breaks, fresh);
        let (calls_1, cap_1) = {
            let (az, an) = sea.as_ref().expect("sea initialized");
            (az.analyze_calls(), an.info.capacity())
        };
        assert_eq!(calls_1, 1);
        assert!(cap_1 >= thai.chars().count() && cap_1 <= ACTIVE_TRIM_CAP);
        for sample in [short, mixed] {
            breaks.clear();
            fresh.clear();
            merge_os_sea_line_breaks(sample, 0, sample.len(), &[], &mut breaks, &mut sea);
            merge_os_sea_line_breaks(sample, 0, sample.len(), &[], &mut fresh, &mut None);
            assert_eq!(breaks, fresh);
        }
        let (calls_3, cap_3, len_3) = {
            let (az, an) = sea.as_ref().expect("sea reused");
            (az.analyze_calls(), an.info.capacity(), an.char_info().len())
        };
        assert_eq!(calls_3, 3);
        assert_eq!(cap_3, cap_1);
        assert_eq!(len_3, "ภาษาไทยสวัสดี".chars().count());

        run_thread_rest_hooks();
        with_pretty_scratch(|s| {
            assert!(s.sea.is_none());
            merge_os_sea_line_breaks(thai, 0, thai.len(), &[], &mut s.breaks, &mut s.sea);
            with_pretty_scratch(|nested| assert!(nested.sea.is_none()));
        });
        PRETTY_SCRATCH.with(|cell| {
            let s = cell.borrow();
            let (_, an) = s.sea.as_ref().expect("retained below MAX_RETAINED_CAP");
            assert!(an.char_info().is_empty());
        });
        run_thread_trim_hooks();
        PRETTY_SCRATCH.with(|cell| assert!(cell.borrow().sea.is_some()));
        with_pretty_scratch(|s| {
            let (_, an) = s.sea.as_mut().expect("still warm");
            an.info.reserve(ACTIVE_TRIM_CAP + 64);
        });
        PRETTY_SCRATCH.with(|cell| assert!(cell.borrow().sea.is_some()));
        run_thread_trim_hooks();
        PRETTY_SCRATCH.with(|cell| assert!(cell.borrow().sea.is_none()));
        with_pretty_scratch(|s| {
            let (_, an) = s.sea.get_or_insert_default();
            an.levels.reserve(MAX_RETAINED_CAP + 64);
        });
        PRETTY_SCRATCH.with(|cell| assert!(cell.borrow().sea.is_none()));
        with_pretty_scratch(|s| {
            merge_os_sea_line_breaks(short, 0, short.len(), &[], &mut s.breaks, &mut s.sea);
        });
        run_thread_rest_hooks();
        PRETTY_SCRATCH.with(|cell| assert!(cell.borrow().sea.is_none()));
    }
}
