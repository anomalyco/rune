//! Fail-closed post-hoc greedy break-width validity interval `[min_w, max_w]` cache for
//! multi-line [`BrokenParagraph`] layouts, stored lazily inside [`super::LayoutHints`].
//!
//! Keeps [`BrokenParagraph`] (`200 B` / `128 B`) and [`super::Entry`] (`32 B`) at zero inline
//! bloat while avoiding redundant Stage-2 line breaks (and preserving `Rc`, `LayoutId`, and lazy
//! `InlineGlyphStorage`) whenever a plain, start-aligned, LTR multi-line paragraph is resized
//! within the width interval where greedy breaking produces bit-identical geometry.

#![forbid(unsafe_code)]

use std::rc::Rc;

use super::{Cache, Entry, SINGLE_LINE_MARGIN};
use crate::engine::spans::{SPAN_FLAG_OVERFLOW_WRAP, SPAN_FLAG_TEXT_WRAP};
use crate::engine::{Alignment, BreakReason, BrokenParagraph, ShapedParagraph, Whitespace};

/// Set count for the 4-way set-associative break-width interval table (`512 × 4 = 2,048` slots,
/// `32 KiB` slot payload + `512 B` replacement cursors, matching `ALTERNATES = 2,048`).
pub(super) const INTERVAL_SETS: usize = 512;
pub(super) const INTERVAL_WAYS: usize = 4;
const INTERVALS: usize = INTERVAL_SETS * INTERVAL_WAYS;

/// Safety margin (device px) matching [`SINGLE_LINE_MARGIN`] so boundary widths within `1/64 px`
/// (or 1 ULP at very large widths) always run the exact Stage-2 line breaker.
pub(super) const BREAK_INTERVAL_MARGIN: f32 = SINGLE_LINE_MARGIN;

/// Margin matching runtime elision overflow checks (`visible_adv <= room + 0.5`).
const OVERFLOW_PARITY_MARGIN: f32 = 0.5;

#[derive(Clone, Copy, Default)]
struct IntervalSlot {
    key: u64,
    min_w: f32,
    max_w: f32,
}

const _: () = assert!(std::mem::size_of::<IntervalSlot>() == 16);
const _: () = assert!(INTERVAL_SETS.is_power_of_two() && INTERVAL_WAYS.is_power_of_two());

/// Bounded `4-way` set-associative table mapping cached layout keys (`key != 0`) to conservative
/// inclusive `[min_w, max_w]` width intervals (in device px).
pub(crate) struct IntervalTable {
    slots: Box<[IntervalSlot]>,
    cursor: [u8; INTERVAL_SETS],
}

impl IntervalTable {
    pub(super) fn new() -> Box<Self> {
        Box::new(Self {
            slots: vec![IntervalSlot::default(); INTERVALS].into_boxed_slice(),
            cursor: [0; INTERVAL_SETS],
        })
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.slots)
    }

    #[inline]
    pub(super) const fn set_index(key: u64) -> usize {
        ((key ^ (key >> 16)) as usize) & (INTERVAL_SETS - 1)
    }

    pub(super) fn insert(&mut self, key: u64, min_w: f32, max_w: f32) {
        if key == 0 || !min_w.is_finite() || !max_w.is_finite() || min_w > max_w {
            return;
        }
        let set = Self::set_index(key);
        let base = set * INTERVAL_WAYS;
        let ways = &mut self.slots[base..base + INTERVAL_WAYS];
        let mut empty = None;
        for (idx, slot) in ways.iter_mut().enumerate() {
            if slot.key == key {
                *slot = IntervalSlot { key, min_w, max_w };
                return;
            }
            if slot.key == 0 && empty.is_none() {
                empty = Some(idx);
            }
        }
        let way = match empty {
            Some(idx) => idx,
            None => {
                let cursor = &mut self.cursor[set];
                let idx = (*cursor as usize) & (INTERVAL_WAYS - 1);
                *cursor = cursor.wrapping_add(1) & ((INTERVAL_WAYS - 1) as u8);
                idx
            }
        };
        ways[way] = IntervalSlot { key, min_w, max_w };
    }

    #[inline]
    pub(crate) fn contains(&self, key: u64, width: f32) -> bool {
        if key == 0 || !width.is_finite() || width <= 0.0 {
            return false;
        }
        let base = Self::set_index(key) * INTERVAL_WAYS;
        self.slots.get(base..base + INTERVAL_WAYS).is_some_and(|ways| {
            ways.iter()
                .any(|s| s.key == key && width >= s.min_w && width <= s.max_w)
        })
    }

    #[cfg(test)]
    pub(super) fn get(&self, key: u64) -> Option<(f32, f32)> {
        if key == 0 {
            return None;
        }
        let base = Self::set_index(key) * INTERVAL_WAYS;
        self.slots
            .get(base..base + INTERVAL_WAYS)?
            .iter()
            .find(|s| s.key == key)
            .map(|s| (s.min_w, s.max_w))
    }
}

impl Cache<Rc<BrokenParagraph>> {
    /// Looks up `key` mutably while returning a shared borrow of the lazy [`IntervalTable`] so
    /// callers can test single-line reuse before touching the interval table without re-hashing.
    #[inline]
    pub(crate) fn get_mut_with_intervals(
        &mut self,
        key: &u64,
    ) -> Option<(&mut Entry<Rc<BrokenParagraph>>, Option<&IntervalTable>)> {
        let entry = self.map.get_mut(key)?;
        let intervals = self.hints.as_deref().and_then(|h| h.intervals.as_deref());
        Some((entry, intervals))
    }

    /// Computes and stores the conservative greedy break-width interval for a cached plain,
    /// start-aligned, LTR multi-line layout when `key != 0` and `layout.len() >= 2`.
    #[inline]
    pub(crate) fn record_break_interval(
        &mut self,
        key: u64,
        layout: &BrokenParagraph,
        text: &str,
        wrap_anywhere: bool,
    ) {
        if key != 0
            && layout.len() >= 2
            && let Some((min_w, max_w)) = compute_break_interval(layout, text, wrap_anywhere)
        {
            self.remember_interval(key, min_w, max_w);
        }
    }

    pub(crate) fn remember_interval(&mut self, key: u64, min_w: f32, max_w: f32) {
        if key == 0 || !min_w.is_finite() || !max_w.is_finite() || min_w > max_w {
            return;
        }
        let hints = self.hints.get_or_insert_with(Box::default);
        let mut grew = false;
        let table = hints.intervals.get_or_insert_with(|| {
            grew = true;
            IntervalTable::new()
        });
        table.insert(key, min_w, max_w);
        if grew {
            hints.sync();
        }
    }

    #[inline]
    pub(crate) fn interval_contains(&self, key: u64, width: f32) -> bool {
        self.hints
            .as_deref()
            .and_then(|h| h.intervals.as_deref())
            .is_some_and(|iv| iv.contains(key, width))
    }
}

impl crate::TextSystem {
    /// Returns `true` when `layout` is a cached, plain, start-aligned, LTR multi-line layout whose
    /// recorded greedy break-width validity interval contains `max_width` (in device px), so it can
    /// be reused without re-breaking or invalidating its `LayoutId` or `InlineGlyphStorage`.
    #[doc(hidden)]
    #[inline]
    pub fn fits_cached_width(&self, layout: &BrokenParagraph, max_width: f32) -> bool {
        let key = layout.cache_key.get();
        key != 0
            && max_width.is_finite()
            && max_width > 0.0
            && layout.alignment == Alignment::Start
            && !layout.is_rtl()
            && layout.len() >= 2
            && self.layouts.interval_contains(key, max_width)
    }
}

/// Matches the `hangs_full` predicate in `engine::breaker::step`.
#[inline]
const fn hangs_full(ws: Whitespace) -> bool {
    matches!(
        ws,
        Whitespace::Space
            | Whitespace::Tab
            | Whitespace::IdeographicSpace
            | Whitespace::OtherSpaceSeparator
    )
}

/// Logical `(run_index, cluster_index)` normalized so `ci < runs[ri].cluster_end` whenever
/// `ri < runs.len()`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AtomPos {
    ri: usize,
    ci: usize,
}

impl AtomPos {
    #[inline]
    fn normalize(shaped: &ShapedParagraph, mut ri: usize, mut ci: usize) -> Option<Self> {
        while let Some(run) = shaped.runs.get(ri) {
            let start = run.cluster_start as usize;
            let end = run.cluster_end as usize;
            if start > end || end > shaped.clusters.len() {
                return None;
            }
            if ci < start {
                ci = start;
            }
            if ci < end {
                return Some(Self { ri, ci });
            }
            ri += 1;
            ci = 0;
        }
        Some(Self { ri: shaped.runs.len(), ci: 0 })
    }

    #[inline]
    fn at_end(self, shaped: &ShapedParagraph) -> bool {
        self.ri >= shaped.runs.len()
    }
}

struct Atom {
    ri: usize,
    ci: usize,
    adv: f32,
    ws: Whitespace,
    soft_wrap_before: bool,
}

#[inline]
fn next_atom(shaped: &ShapedParagraph, pos: AtomPos) -> Option<(Atom, AtomPos)> {
    let run = shaped.runs.get(pos.ri)?;
    let run_end = run.cluster_end as usize;
    if pos.ci >= run_end || run_end > shaped.clusters.len() {
        return None;
    }
    let c = shaped.clusters[pos.ci];
    if c.is_ligature_cont() {
        return None;
    }
    let mut atom_end = pos.ci + 1;
    while atom_end < run_end && shaped.clusters[atom_end].is_ligature_cont() {
        atom_end += 1;
    }
    let adv = shaped.atom_raw_advance(pos.ci, atom_end);
    if !adv.is_finite() || adv < 0.0 {
        return None;
    }
    let ws = c.whitespace();
    if ws == Whitespace::Newline {
        return None;
    }
    let next = AtomPos::normalize(shaped, pos.ri, atom_end)?;
    Some((
        Atom {
            ri: pos.ri,
            ci: pos.ci,
            adv,
            ws,
            soft_wrap_before: c.is_soft_wrap_before(),
        },
        next,
    ))
}

/// Verifies `line_idx`'s visual items are contiguous, non-empty, level-0 text slices in exact
/// logical order and returns the line's normalized `[start, end)` atom bounds.
#[inline]
fn line_atom_bounds(bp: &BrokenParagraph, line_idx: usize) -> Option<(AtomPos, AtomPos)> {
    let shaped = &bp.shaped;
    let range = bp.line_item_range(line_idx);
    if range.is_empty() {
        return None;
    }
    let items = bp.items.get(range)?;
    let mut first_start = None;
    let mut prev_end: Option<AtomPos> = None;
    for &item in items {
        if item.is_inline_box() || item.bidi_level().is_rtl() {
            return None;
        }
        let sl = *bp.glyph_slices.get(item.index as usize)?;
        let run = shaped.runs.get(sl.run_index as usize)?;
        if sl.cluster_start >= sl.cluster_end
            || sl.cluster_start < run.cluster_start
            || sl.cluster_end > run.cluster_end
        {
            return None;
        }
        let s = AtomPos::normalize(shaped, sl.run_index as usize, sl.cluster_start as usize)?;
        let e = AtomPos::normalize(shaped, sl.run_index as usize, sl.cluster_end as usize)?;
        if let Some(pe) = prev_end && pe != s {
            return None;
        }
        if first_start.is_none() {
            first_start = Some(s);
        }
        prev_end = Some(e);
    }
    let (start, end) = (first_start?, prev_end?);
    if start == end || start.at_end(shaped) {
        return None;
    }
    Some((start, end))
}

/// Computes a conservative inclusive `(lo, hi)` width interval (in device px) around
/// `bp.max_width` within which greedy Stage-2 breaking of `bp.shaped` produces identical line
/// breaks, advances, and hanging whitespace.
///
/// Strictly fail-closed: returns `None` for single-line layouts, non-`Start` alignment, RTL or
/// embedded-bidi runs, isolate events, inline boxes, explicit `logical_items`, hard line breaks,
/// `nowrap` spans, non-default `LineExtra` offsets/indents/justification, negative or non-finite
/// advances, overflowing hanging whitespace on the last line, or intervals narrower than the
/// `2 × BREAK_INTERVAL_MARGIN` safety band. Runs in `O(clusters)` time with zero allocations.
pub(crate) fn compute_break_interval(
    bp: &BrokenParagraph,
    text: &str,
    wrap_anywhere: bool,
) -> Option<(f32, f32)> {
    let avail = bp.max_width?;
    let shaped = &bp.shaped;
    let line_count = bp.lines.len();
    if line_count < 2
        || !avail.is_finite()
        || avail <= 0.0
        || bp.alignment != Alignment::Start
        || shaped.base_level.to_u8() != 0
        || !shaped.para_base_levels.is_empty()
        // `isolate_events` (e.g. Markdown inline-code U+2066/U+2069 isolates) is a no-op in
        // `breaker/align.rs:334-338` once `base_level == 0`, `inline_boxes` is empty, and every
        // run below is LTR (`!bidi_level.is_rtl()`).
        || !shaped.inline_boxes.is_empty()
        || !shaped.logical_items().is_empty()
        || !bp.large_line_item_lens.is_empty()
        || shaped.runs.is_empty()
        || text.as_bytes().iter().any(|&b| b == b'\n' || b == b'\r')
    {
        return None;
    }
    if shaped.span_flags.iter().any(|&f| (f & SPAN_FLAG_TEXT_WRAP) == 0) {
        return None;
    }
    // Even embedding levels (e.g. level 2 from Markdown inline-code U+2066/U+2069 LRI/PDI
    // isolates) are strictly LTR and never reversed by UAX #9 L2.
    if shaped.runs.iter().any(|r| r.bidi_level.is_rtl()) {
        return None;
    }
    for ex in &bp.line_extras {
        if ex.offset != 0.0
            || ex.indent != 0.0
            || ex.inline_min_coord != 0.0
            || ex.justify_per_gap != 0.0
            || ex.inline_max_coord != avail
            || !ex.hanging_advance.is_finite()
            || ex.hanging_advance < 0.0
        {
            return None;
        }
    }

    let any_span_overflow_wrap = shaped
        .span_flags
        .iter()
        .any(|&f| (f & SPAN_FLAG_OVERFLOW_WRAP) != 0);
    let has_overflow_wrap = wrap_anywhere || any_span_overflow_wrap;
    let atom_overflow_wrap = |ri: usize, ci: usize| -> bool {
        if wrap_anywhere {
            true
        } else if !any_span_overflow_wrap {
            false
        } else {
            shaped.span_overflow_wrap(shaped.cluster_style_index(ri, ci))
        }
    };

    let mut min_w = 0.0_f32;
    let mut max_w = f32::INFINITY;
    let mut cursor = AtomPos::normalize(shaped, 0, 0)?;

    for line_idx in 0..line_count {
        let line = bp.lines[line_idx];
        let is_last = line_idx + 1 == line_count;
        let reason = line.break_reason();
        if is_last {
            if reason != BreakReason::None {
                return None;
            }
        } else if !matches!(reason, BreakReason::Regular | BreakReason::Emergency) {
            return None;
        }

        let (start, end) = line_atom_bounds(bp, line_idx)?;
        if start != cursor {
            return None;
        }

        let mut x = 0.0_f32;
        let mut has_soft = false;
        let mut has_break = false;
        let mut last_ws = Whitespace::None;

        while (cursor.ri, cursor.ci) < (end.ri, end.ci) {
            let (atom, next) = next_atom(shaped, cursor)?;
            if x != 0.0 {
                if atom.soft_wrap_before {
                    has_soft = true;
                    has_break = true;
                } else if has_overflow_wrap && atom_overflow_wrap(atom.ri, atom.ci) {
                    has_break = true;
                }
            }
            x += atom.adv;
            if !x.is_finite() {
                return None;
            }
            if has_break && !hangs_full(atom.ws) {
                if x > avail {
                    return None;
                }
                min_w = min_w.max(x);
            }
            last_ws = atom.ws;
            cursor = next;
        }
        if cursor != end || x.to_bits() != line.advance.to_bits() {
            return None;
        }

        let hanging_adv = line
            .extra_pos(line_idx as u32, &bp.line_extras)
            .and_then(|p| bp.line_extras.get(p))
            .map_or(0.0, |e| e.hanging_advance);
        let visible_adv = line.advance - hanging_adv;
        if !visible_adv.is_finite() || visible_adv < 0.0 {
            return None;
        }
        // Keep the fitting vs overflowing state invariant for callers comparing `inline_max_coord`
        // (such as runtime elision `<= room + 0.5` and opening-slide overflow shifts).
        if visible_adv <= avail {
            min_w = min_w.max(visible_adv);
        } else {
            max_w = max_w.min(visible_adv - OVERFLOW_PARITY_MARGIN);
        }

        if is_last {
            // The last line passes `overflow = cur.x - avail` to `compute_hanging_whitespace`.
            // Keep `overflow <= 0.0` whenever the last line ends with hanging whitespace so
            // `hanging_advance` remains invariant under `SPAN_FLAG_PRESERVE_WS`.
            if hangs_full(last_ws) {
                if line.advance > avail {
                    return None;
                }
                min_w = min_w.max(line.advance);
            }
        } else {
            if cursor.at_end(shaped) || x == 0.0 {
                return None;
            }
            let (first, mut probe) = next_atom(shaped, cursor)?;
            let mut px = x;
            let req_w = match reason {
                BreakReason::Emergency => {
                    if has_soft
                        || first.soft_wrap_before
                        || hangs_full(first.ws)
                        || !(has_overflow_wrap && atom_overflow_wrap(first.ri, first.ci))
                    {
                        return None;
                    }
                    px += first.adv;
                    if !px.is_finite() {
                        return None;
                    }
                    px
                }
                BreakReason::Regular => {
                    if !first.soft_wrap_before {
                        return None;
                    }
                    // Scan through the entire next unbreakable segment up to the next
                    // `soft_wrap_before` opportunity (or paragraph end). Because `step.rs` checks
                    // `soft_break` before `emerg_break` and skips overflow checks on `hangs_full`
                    // atoms (including U+202F narrow no-break spaces), the exact break-preserving
                    // upper bound is the peak `px` over non-`hangs_full` atoms in this segment.
                    px += first.adv;
                    if !px.is_finite() {
                        return None;
                    }
                    let mut req = if hangs_full(first.ws) { 0.0_f32 } else { px };
                    while !probe.at_end(shaped) {
                        let (atom, next) = next_atom(shaped, probe)?;
                        if atom.soft_wrap_before {
                            break;
                        }
                        px += atom.adv;
                        if !px.is_finite() {
                            return None;
                        }
                        if !hangs_full(atom.ws) {
                            req = req.max(px);
                        }
                        probe = next;
                    }
                    req
                }
                BreakReason::Explicit | BreakReason::None => return None,
            };
            if req_w <= avail {
                return None;
            }
            max_w = max_w.min(req_w);
        }
    }

    if !cursor.at_end(shaped) {
        return None;
    }

    let lo = (min_w + BREAK_INTERVAL_MARGIN).max(min_w.next_up());
    let hi = (max_w - BREAK_INTERVAL_MARGIN).min(max_w.next_down());
    if lo.is_finite() && hi.is_finite() && lo <= avail && avail <= hi {
        Some((lo, hi))
    } else {
        None
    }
}

#[cfg(test)]
#[path = "width_interval_tests.rs"]
mod tests;
