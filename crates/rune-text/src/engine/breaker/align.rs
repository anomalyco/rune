//! Horizontal line alignment (`Start`, `End`, `Left`, `Center`, `Right`, `Justify`),
//! line-local UAX #9 Rule L1, CSS Text 4 hanging trailing whitespace, and `rune-justify`
//! total-fit planning over [`ShapedParagraph`].

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::fx::FxHashMap;
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use super::super::shaped::{L1Class, LogicalItem, ShapedParagraph};
use super::super::unicode::Whitespace;
use super::super::{Alignment, AlignmentOptions, BidiLevel, BreakReason, InlineBoxKind};
use super::step::{KeepPrevCursor, has_zero_keep_next_in, is_horizontal_ws};
use super::{LineExtra, LineRecord, PendingItem};

const MAX_WORD_CAP: usize = 1024;
const TRIM_WORD_CAP: usize = 128;
const MAX_CELL_CAP: usize = 4096;
const TRIM_CELL_CAP: usize = 512;

struct TotalFitScratch {
    paragraph: rune_justify::Paragraph,
    solve: rune_justify::SolveScratch,
}

impl Default for TotalFitScratch {
    fn default() -> Self {
        Self { paragraph: rune_justify::Paragraph::new(1.0), solve: rune_justify::SolveScratch::default() }
    }
}

impl TotalFitScratch {
    fn clear_and_cap(&mut self, word_cap: usize, cell_cap: usize) {
        self.paragraph.clear(1.0);
        self.paragraph.shrink_to(word_cap);
        self.solve.clear();
        self.solve.shrink_to(cell_cap, word_cap);
    }
}

thread_local! {
    static TOTAL_FIT_SCRATCH: RefCell<Option<TotalFitScratch>> = const { RefCell::new(None) };
    static TOTAL_FIT_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static TOTAL_FIT_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_total_fit_scratch() -> Option<TotalFitScratch> {
    TOTAL_FIT_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

fn park_total_fit_scratch(scratch: TotalFitScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    let evicted = TOTAL_FIT_SCRATCH.try_with(|c| {
        let mut slot = c.try_borrow_mut().ok()?;
        if slot.is_some() || TOTAL_FIT_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != expected_epoch {
            return None;
        }
        slot.replace(incoming.take()?)
    }).ok().flatten();
    drop(evicted);
    drop(incoming);
}

fn trim_total_fit_scratch() {
    let epoch = TOTAL_FIT_REST_EPOCH.try_with(|e| { let n = e.get().wrapping_add(1); e.set(n); n }).ok();
    let taken = take_total_fit_scratch();
    if let (Some(mut scratch), Some(epoch)) = (taken, epoch) {
        scratch.clear_and_cap(TRIM_WORD_CAP, TRIM_CELL_CAP);
        park_total_fit_scratch(scratch, epoch);
    }
}

fn release_total_fit_scratch() {
    TOTAL_FIT_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_total_fit_scratch());
}

#[cold]
#[inline(never)]
fn register_total_fit_hooks() {
    register_thread_trim_hook(trim_total_fit_scratch);
    register_thread_rest_hook(release_total_fit_scratch);
}

struct TotalFitScratchGuard {
    scratch: Option<TotalFitScratch>,
    rest_epoch: u64,
}

impl TotalFitScratchGuard {
    fn checkout() -> Self {
        if !TOTAL_FIT_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
            register_total_fit_hooks();
        }
        let rest_epoch = TOTAL_FIT_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let mut scratch = take_total_fit_scratch().unwrap_or_default();
        scratch.paragraph.clear(1.0);
        scratch.solve.clear();
        Self { scratch: Some(scratch), rest_epoch }
    }
}

impl Drop for TotalFitScratchGuard {
    fn drop(&mut self) {
        let Some(mut scratch) = self.scratch.take() else { return; };
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if TOTAL_FIT_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        scratch.clear_and_cap(MAX_WORD_CAP, MAX_CELL_CAP);
        park_total_fit_scratch(scratch, self.rest_epoch);
    }
}

/// Configuration for `rune-justify` total-fit paragraph justification.
#[derive(Clone, Copy, Debug)]
pub struct TotalFitConfig<'a> {
    pub base_narrowing: f32,
    pub no_wrap_ranges: &'a [(usize, usize)],
    pub options: rune_justify::Options,
}

impl<'a> TotalFitConfig<'a> {
    pub fn default_with(base_narrowing: f32, no_wrap_ranges: &'a [(usize, usize)]) -> Self {
        Self {
            base_narrowing,
            no_wrap_ranges,
            options: rune_justify::Options {
                stretch: 0.6, shrink: 0.25, mode: rune_justify::Mode::Balanced, tracking: 0.0,
                compression_penalty: 2.0, emergency_stretch: 0.15, hanging: 0.0, opening: 0.0,
                protrusion: 0.0, adjacent_penalty: 100.0, last_line: 0.33,
                ending: rune_justify::Ending::Soft, widow_penalty: 300.0, lines: None,
            },
        }
    }
}

/// Solved total-fit break cap and target width for one `(para_idx, line_in_para)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitLine {
    pub cap: f32,
    pub width: f32,
}

/// Solves total-fit line breaks directly over [`ShapedParagraph`] using `rune_justify::solve`,
/// returning entries in strictly ascending `(para_idx, line_in_para)` order with no duplicate keys.
pub(crate) fn plan_total_fit_vec(
    shaped: &ShapedParagraph,
    text: &str,
    cfg: &TotalFitConfig<'_>,
    room_for: impl Fn(usize, bool) -> Option<f32>,
) -> Vec<((usize, usize), FitLine)> {
    let mut out = Vec::new();
    if shaped.logical_item_count() == 0 { return out; }
    let mut guard = TotalFitScratchGuard::checkout();
    let Some(scratch) = guard.scratch.as_mut() else { return out; };
    let mut para = FitBuilder::new(cfg.base_narrowing, cfg.options, scratch);
    let mut para_idx = 0_usize;
    let mut glue_next = false;
    let mut keep_prev = KeepPrevCursor::new(shaped);
    let mut no_wrap = NoWrapCursor::new(cfg.no_wrap_ranges);
    let has_zero_keep_next = shaped.inline_boxes.iter().any(|b| {
        b.inline_box.is_transparent_overlay() && b.inline_box.keep_with_next
    });

    for item_pos in 0..shaped.logical_item_count() {
        let item = shaped.logical_item(item_pos);
        match item {
            LogicalItem::InlineBox(bi) => {
                let ib = shaped.inline_boxes[bi as usize].inline_box;
                if ib.kind == InlineBoxKind::OutOfFlow || ib.is_transparent_overlay() {
                    continue;
                }
                para.ink(ib.width);
                if ib.keep_with_next {
                    glue_next = true;
                } else if !ib.transparent_break {
                    glue_next = false;
                }
            }
            LogicalItem::TextRun(ri) => {
                let run = &shaped.runs[ri as usize];
                let (mut ci, end) = (run.cluster_start as usize, run.cluster_end as usize);
                while ci < end {
                    let mut atom_end = ci + 1;
                    while atom_end < end && shaped.clusters[atom_end].is_ligature_cont() { atom_end += 1; }
                    let c = shaped.clusters[ci];
                    let adv = shaped.atom_raw_advance(ci, atom_end);
                    if c.is_hard_line_break() {
                        para.finish(para_idx, &room_for, &mut out);
                        para_idx += 1;
                        glue_next = false;
                    } else if c.is_space_or_nbsp() {
                        let cr = shaped.cluster_byte_range(ci);
                        if has_zero_keep_next && has_zero_keep_next_in(shaped, cr.start, cr.end) {
                            glue_next = true;
                        }
                        let at = cr.start;
                        let breaks = !glue_next
                            && text.as_bytes().get(at) == Some(&b' ')
                            && !no_wrap.contains_space(at)
                            && !keep_prev.at(shaped, item_pos as u32, atom_end as u32);
                        para.space(adv, breaks);
                    } else if is_horizontal_ws(c.whitespace()) {
                        if has_zero_keep_next {
                            let cr = shaped.cluster_byte_range(ci);
                            if has_zero_keep_next_in(shaped, cr.start, cr.end) {
                                glue_next = true;
                            }
                        }
                        para.ink(adv);
                    } else {
                        para.ink(adv);
                        glue_next = false;
                    }
                    ci = atom_end;
                }
            }
        }
    }
    para.finish(para_idx, &room_for, &mut out);
    out
}

/// Solves total-fit line breaks directly over [`ShapedParagraph`] using `rune_justify::solve`.
pub fn plan_total_fit(
    shaped: &ShapedParagraph,
    text: &str,
    cfg: &TotalFitConfig<'_>,
    room_for: impl Fn(usize, bool) -> Option<f32>,
) -> FxHashMap<(usize, usize), FitLine> {
    plan_total_fit_vec(shaped, text, cfg, room_for).into_iter().collect()
}

enum NoWrapRanges<'a> {
    Borrowed(&'a [(usize, usize)]),
    Owned(Vec<(usize, usize)>),
}

impl<'a> NoWrapRanges<'a> {
    fn new(ranges: &'a [(usize, usize)]) -> Self {
        let sorted_disjoint = ranges.iter().all(|&(s, e)| s + 1 < e)
            && ranges.windows(2).all(|w| w[0].1 <= w[1].0);
        if sorted_disjoint {
            return Self::Borrowed(ranges);
        }
        let mut merged: Vec<(usize, usize)> =
            ranges.iter().copied().filter(|&(s, e)| s + 1 < e).collect();
        rune_core::sort::small_sort_unstable_by(&mut merged, |a, b| a < b);
        let mut write = 0_usize;
        for i in 0..merged.len() {
            let (s, e) = merged[i];
            if write > 0 && s < merged[write - 1].1 {
                merged[write - 1].1 = merged[write - 1].1.max(e);
            } else {
                merged[write] = (s, e);
                write += 1;
            }
        }
        merged.truncate(write);
        Self::Owned(merged)
    }

    #[inline]
    fn as_slice(&self) -> &[(usize, usize)] {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(v) => v,
        }
    }
}

/// Strictly `O(N)` monotonic membership cursor for `no_wrap_ranges` (`s <= at && at + 1 < e`).
struct NoWrapCursor<'a> {
    ranges: NoWrapRanges<'a>,
    idx: usize,
    last_at: usize,
}

impl<'a> NoWrapCursor<'a> {
    #[inline]
    fn new(ranges: &'a [(usize, usize)]) -> Self {
        Self { ranges: NoWrapRanges::new(ranges), idx: 0, last_at: 0 }
    }

    #[inline]
    fn contains_space(&mut self, at: usize) -> bool {
        let slice = self.ranges.as_slice();
        if slice.is_empty() {
            return false;
        }
        if at < self.last_at {
            self.idx = slice.partition_point(|&(_, e)| e <= at + 1);
        }
        self.last_at = at;
        while self.idx < slice.len() && slice[self.idx].1 <= at + 1 {
            self.idx += 1;
        }
        slice.get(self.idx).is_some_and(|&(s, e)| s <= at && at + 1 < e)
    }
}

struct FitBuilder<'a> {
    base: f32,
    options: rune_justify::Options,
    scratch: &'a mut TotalFitScratch,
    word: Option<(f64, f64, usize)>,
    gap: (f64, usize),
    space: Option<f64>,
}

impl<'a> FitBuilder<'a> {
    fn new(base: f32, options: rune_justify::Options, scratch: &'a mut TotalFitScratch) -> Self {
        scratch.paragraph.clear(1.0);
        Self { base, options, scratch, word: None, gap: (0.0, 0), space: None }
    }
    fn reset(&mut self) {
        self.scratch.paragraph.clear(1.0);
        self.word = None;
        self.gap = (0.0, 0);
        self.space = None;
    }
    fn ink(&mut self, advance: f32) {
        self.flush_gap();
        let w = self.word.get_or_insert((0.0, 0.0, 0));
        w.0 += f64::from(advance);
        w.1 += 1.0;
    }
    fn space(&mut self, advance: f32, breaks: bool) {
        let natural = f64::from(advance - self.base);
        if breaks && self.word.is_some() {
            self.flush_word();
            self.space.get_or_insert(natural);
            self.gap.0 += natural;
            self.gap.1 += 1;
        } else if !breaks || self.gap.1 == 0 {
            self.flush_gap();
            let w = self.word.get_or_insert((0.0, 0.0, 0));
            w.0 += natural;
            w.1 += 1.0;
            w.2 += 1;
        } else {
            self.gap.0 += natural;
            self.gap.1 += 1;
        }
    }
    fn flush_word(&mut self) {
        if let Some((w, chars, inner)) = self.word.take() { self.scratch.paragraph.push_word(w, chars, inner); }
    }
    fn flush_gap(&mut self) {
        if self.gap.1 > 0 { self.scratch.paragraph.push_gap(self.gap.0, self.gap.1); self.gap = (0.0, 0); }
    }
    fn finish(&mut self, para_idx: usize, room_for: &impl Fn(usize, bool) -> Option<f32>, out: &mut Vec<((usize, usize), FitLine)>) {
        // Only attach trailing spaces to a word if no words were pushed yet (all-space paragraph);
        // after a real word ("word " / "hello   "), trailing spaces hang and must NOT emit an
        // ungapped trailing word without a preceding `push_gap`.
        if self.gap.1 > 0 {
            if self.word.is_some() || self.scratch.paragraph.is_empty() {
                let (w, count) = std::mem::take(&mut self.gap);
                let word = self.word.get_or_insert((0.0, 0.0, 0));
                word.0 += w;
                word.2 += count;
            } else {
                self.gap = (0.0, 0);
            }
        }
        self.flush_word();
        if self.scratch.paragraph.is_empty() { self.reset(); return; }
        self.scratch.paragraph.set_space(self.space.take().unwrap_or(1.0).max(0.01));
        let base = f64::from(self.base);
        let paragraph = &self.scratch.paragraph;
        let solve = &mut self.scratch.solve;
        let mut push = |k: usize, start: usize, end: usize, spacing: f64| {
            let (nat, sp) = (paragraph.natural(start, end), paragraph.opportunities(start, end));
            out.push(((para_idx, k), FitLine { cap: (nat + sp * base) as f32 + 0.5, width: (nat + sp * spacing) as f32 }));
        };
        let (Some(first), Some(rest)) = (room_for(para_idx, true), room_for(para_idx, false)) else {
            push(0, 0, paragraph.len(), 0.0);
            self.reset();
            return;
        };
        match rune_justify::solve_with_scratch(paragraph, &[f64::from(first.max(1.0)), f64::from(rest.max(1.0))], &self.options, solve) {
            Ok(sol) => for (k, l) in sol.lines.iter().enumerate() { push(k, l.start, l.end, l.word_spacing); },
            Err(_) => push(0, 0, paragraph.len(), 0.0),
        }
        self.reset();
    }
}

/// Monotonic forward cursor over [`ShapedParagraph::isolate_events`] scoped to one Stage-2
/// line-breaking pass, avoiding repeated prefix rescans on wrapped lines.
#[derive(Default)]
pub(super) struct IsolateCursor {
    next_event: usize,
    depth: usize,
    #[cfg(test)]
    pub(super) visits: usize,
}

impl IsolateCursor {
    /// Returns whether any bidi isolate (`LRI`, `RLI`, `FSI`) opened before the end of
    /// `logical_items` remains unclosed. Consumes each isolate event at most once during a
    /// monotonic line-breaking pass and rewinds safely on non-monotonic queries.
    pub(super) fn has_unclosed(&mut self, events: &[(u32, i8)], logical_items: &[PendingItem]) -> bool {
        if events.is_empty() {
            return false;
        }
        let Some(last_c) = logical_items
            .iter()
            .filter_map(|&it| match it {
                PendingItem::Text { cluster_end, .. } => Some(cluster_end),
                PendingItem::Box { .. } => None,
            })
            .max()
        else {
            return false;
        };
        if self.next_event > 0 && events[self.next_event - 1].0 >= last_c {
            self.next_event = 0;
            self.depth = 0;
        }
        while let Some(&(ci, delta)) = events.get(self.next_event) {
            if ci >= last_c {
                break;
            }
            #[cfg(test)]
            {
                self.visits += 1;
            }
            if delta > 0 {
                self.depth += 1;
            } else {
                self.depth = self.depth.saturating_sub(1);
            }
            self.next_event += 1;
        }
        self.depth > 0
    }
}

/// Applies line-local UAX #9 Rule L1 on `logical_items` BEFORE L2 visual reordering: resets
/// trailing whitespace, isolate initiators, and PDIs at the end of a wrapped line to `para_level`.
/// Returns `true` if any item's bidi level changed or is non-zero.
pub(super) fn apply_line_l1(
    shaped: &ShapedParagraph,
    logical_items: &mut Vec<PendingItem>,
    para_level: BidiLevel,
    is_wrapped: bool,
    isolate_cursor: &mut IsolateCursor,
) -> bool {
    let has_nonzero = |items: &[PendingItem]| {
        items.iter().any(|it| match *it {
            PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => {
                bidi_level.to_u8() != 0
            }
        })
    };
    if is_wrapped && isolate_cursor.has_unclosed(&shaped.isolate_events, logical_items) {
        return has_nonzero(logical_items);
    }
    if para_level.to_u8() == 0 && !has_nonzero(logical_items) {
        return false;
    }
    let mut committed: Option<(usize, u32)> = None;
    'scan: for i in (0..logical_items.len()).rev() {
        match logical_items[i] {
            PendingItem::Box { box_idx, .. } => {
                let ib = shaped.inline_boxes[box_idx as usize].inline_box;
                if ib.transparent_break && ib.width == 0.0 {
                    continue;
                }
                break 'scan;
            }
            PendingItem::Text { cluster_start, cluster_end, .. } => {
                let mut cur = cluster_end;
                while cur > cluster_start {
                    let prev = cur - 1;
                    match shaped.l1_class(prev as usize) {
                        L1Class::Resettable => {
                            committed = Some((i, prev));
                            cur = prev;
                        }
                        L1Class::X9Transparent => {
                            cur = prev;
                        }
                        L1Class::Other => break 'scan,
                    }
                }
            }
        }
    }
    if let Some((commit_idx, split_cluster)) = committed {
        for item in &mut logical_items[(commit_idx + 1)..] {
            match item {
                PendingItem::Text { bidi_level, .. } => *bidi_level = para_level,
                PendingItem::Box { box_idx, bidi_level, .. } => {
                    let ib = shaped.inline_boxes[*box_idx as usize].inline_box;
                    if ib.transparent_break && ib.width == 0.0 {
                        *bidi_level = para_level;
                    }
                }
            }
        }
        if let PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } = logical_items[commit_idx]
            && bidi_level != para_level
        {
            if split_cluster == cluster_start {
                logical_items[commit_idx] = PendingItem::Text {
                    run_idx,
                    cluster_start,
                    cluster_end,
                    bidi_level: para_level,
                };
            } else {
                logical_items[commit_idx] = PendingItem::Text {
                    run_idx,
                    cluster_start,
                    cluster_end: split_cluster,
                    bidi_level,
                };
                logical_items.insert(
                    commit_idx + 1,
                    PendingItem::Text {
                        run_idx,
                        cluster_start: split_cluster,
                        cluster_end,
                        bidi_level: para_level,
                    },
                );
            }
        }
    }
    has_nonzero(logical_items)
}

/// Computes trailing hanging whitespace advance, justification end cluster, and hanging separator count.
pub(super) fn compute_hanging_whitespace(
    shaped: &ShapedParagraph,
    logical_items: &[PendingItem],
    para_level: BidiLevel,
    overflow: f32,
) -> (f32, u32, u32) {
    let (mut hanging, mut justify_end, mut hanging_gaps) = (0.0_f32, u32::MAX, 0_u32);
    let (mut in_cond_suffix, mut cond_adv) = (true, None::<f32>);

    'outer: for &item in logical_items.iter().rev() {
        match item {
            PendingItem::Box { box_idx, .. } => {
                let ib = shaped.inline_boxes[box_idx as usize].inline_box;
                if ib.transparent_break && ib.width == 0.0 {
                    continue;
                }
                break;
            }
            PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } => {
                if bidi_level != para_level { break; }
                let mut ci = cluster_end as usize;
                while ci > cluster_start as usize {
                    let atom_end = ci;
                    ci -= 1;
                    while ci > cluster_start as usize && shaped.clusters[ci].is_ligature_cont() { ci -= 1; }
                    let ws = shaped.clusters[ci].whitespace();
                    let hangs = matches!(
                        ws,
                        Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace
                            | Whitespace::OtherSpaceSeparator | Whitespace::Newline
                    );
                    if !hangs { break 'outer; }
                    let adv = shaped.atom_raw_advance(ci, atom_end);
                    if in_cond_suffix && ws != Whitespace::Newline {
                        let style_idx = shaped.cluster_style_index(run_idx as usize, ci);
                        if shaped.span_preserve_ws(style_idx) {
                            *cond_adv.get_or_insert(0.0) += adv;
                        } else {
                            in_cond_suffix = false;
                            if cond_adv.is_some_and(|a| a <= 0.0 || a > overflow) { break 'outer; }
                        }
                    }
                    hanging += adv;
                    justify_end = ci as u32;
                    if ws.is_space_or_nbsp() { hanging_gaps += 1; }
                }
            }
        }
    }
    if let Some(ca) = cond_adv {
        hanging -= ca - ca.min(overflow).max(0.0);
    }
    (hanging, justify_end, hanging_gaps)
}

/// Sums exact unsplit atom advances over `start..end`, falling back to per-cluster shares
/// for ligatures split across style slices so adjacent slices never double-count or drop width.
pub(super) fn slice_advance(shaped: &ShapedParagraph, start: usize, end: usize) -> f32 {
    if shaped.ligature_advances().is_empty() {
        return shaped.clusters[start..end].iter().fold(0.0_f32, |s, c| {
            debug_assert!(!c.is_ligature_cont());
            s + c.advance
        });
    }
    let (mut sum, mut ci) = (0.0_f32, start);
    let total_clusters = shaped.clusters.len();
    while ci < end {
        if shaped.clusters[ci].is_ligature_cont() {
            sum += shaped.clusters[ci].advance;
            ci += 1;
            continue;
        }
        let mut atom_end = ci + 1;
        while atom_end < total_clusters && shaped.clusters[atom_end].is_ligature_cont() {
            atom_end += 1;
        }
        if atom_end <= end {
            sum += shaped.atom_raw_advance(ci, atom_end);
            ci = atom_end;
        } else {
            for c in &shaped.clusters[ci..end] {
                sum += c.advance;
            }
            ci = end;
        }
    }
    sum
}

/// Applies horizontal alignment matching `parley::layout::alignment::align` bit-for-bit,
/// using per-paragraph RTL direction and keeping `line_extras` strictly sorted by `line_index`.
pub fn align_lines(
    shaped: &ShapedParagraph,
    lines: &mut [LineRecord],
    line_extras: &mut Vec<LineExtra>,
    default_line_width: f32,
    alignment: Alignment,
    options: AlignmentOptions,
) {
    let len = lines.len();
    align_line_range(
        shaped,
        lines,
        line_extras,
        0..len,
        0,
        default_line_width,
        alignment,
        options,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn align_line_range(
    shaped: &ShapedParagraph,
    lines: &mut [LineRecord],
    line_extras: &mut Vec<LineExtra>,
    range: std::ops::Range<usize>,
    extra_sort_start: usize,
    default_line_width: f32,
    alignment: Alignment,
    options: AlignmentOptions,
) {
    if matches!(alignment, Alignment::Start | Alignment::Left)
        && options.last_line_alignment.is_none()
        && !shaped.base_level.is_rtl()
        && shaped.para_base_levels.is_empty()
        && line_extras.is_empty()
    {
        return;
    }
    let mut appended_unsorted = false;
    for line_idx in range {
        let line = &mut lines[line_idx];
        let line_byte_start = line.byte_start;
        let is_rtl = shaped.paragraph_level_at_byte(line_byte_start).is_rtl();
        let extra_pos = line.extra_pos(line_idx as u32, line_extras);
        let (indent, hanging, line_width, num_gaps) = if let Some(ep) = extra_pos {
            let ex = &line_extras[ep];
            (ex.indent, ex.hanging_advance, ex.inline_max_coord - ex.inline_min_coord, ex.num_justify_gaps)
        } else {
            (0.0, 0.0, default_line_width, 0)
        };
        let mut offset = if is_rtl { -hanging } else { indent };
        let mut justify_per_gap = 0.0_f32;
        let free_space = line_width - indent - line.advance + hanging;

        if !options.align_when_overflowing && free_space <= 0.0 {
            if is_rtl { offset += free_space; }
        } else {
            let is_last = matches!(line.break_reason(), BreakReason::None | BreakReason::Explicit);
            let line_align = if !is_last {
                alignment
            } else if let Some(last) = options.last_line_alignment {
                last
            } else if alignment == Alignment::Justify {
                Alignment::Start
            } else {
                alignment
            };
            match (line_align, is_rtl) {
                (Alignment::Left, _) | (Alignment::Start, false) | (Alignment::End, true) => {}
                (Alignment::Right, _) | (Alignment::Start, true) | (Alignment::End, false) => offset += free_space,
                (Alignment::Center, _) => offset += free_space * 0.5,
                (Alignment::Justify, _) if free_space > 0.0 => {
                    if num_gaps == 0 {
                        if is_rtl { offset += free_space; }
                    } else {
                        justify_per_gap = free_space / (num_gaps as f32);
                    }
                }
                (Alignment::Justify, _) => {}
            }
        }

        if let Some(ep) = extra_pos {
            line_extras[ep].offset = offset;
            line_extras[ep].justify_per_gap = justify_per_gap;
        } else if offset != 0.0 || justify_per_gap != 0.0 {
            let prev_last = line_extras.last().map(|e| e.line_index);
            let idx = line_extras.len();
            line_extras.push(LineExtra {
                line_index: line_idx as u32, offset, indent: 0.0, hanging_advance: 0.0,
                inline_min_coord: 0.0, inline_max_coord: default_line_width,
                content_top: line.top, content_bottom: line.bottom, line_height: line.bottom - line.top,
                justify_per_gap, justify_end_cluster: u32::MAX, num_justify_gaps: 0,
            });
            line.set_extra_index(idx);
            if prev_last.is_some_and(|p| p > line_idx as u32) {
                appended_unsorted = true;
            }
        }
    }
    if appended_unsorted {
        rune_core::sort::small_sort_unstable_by(&mut line_extras[extra_sort_start..], |a, b| a.line_index < b.line_index);
        for (pos, ex) in line_extras[extra_sort_start..].iter().enumerate() {
            lines[ex.line_index as usize].set_extra_index(extra_sort_start + pos);
        }
    }
}

#[cfg(test)]
thread_local! {
    static LAST_ISOLATE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn record_last_isolate_visits(visits: usize) {
    LAST_ISOLATE_VISITS.with(|c| c.set(visits));
}

#[cfg(test)]
pub(super) fn last_isolate_visits() -> usize {
    LAST_ISOLATE_VISITS.with(std::cell::Cell::get)
}

#[cfg(test)]
#[path = "align_fast_tests.rs"]
mod align_fast_tests;

#[cfg(test)]
#[path = "isolate_tests.rs"]
mod isolate_tests;
