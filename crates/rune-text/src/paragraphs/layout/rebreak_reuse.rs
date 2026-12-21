//! Pass-local reuse of shared `Rc<BrokenParagraph>` paragraphs across width and alignment rebreaks,
//! plus plain-row eligibility and per-paragraph line-widget placement helpers for `layout.rs`.

use std::rc::Rc;

use crate::{Alignment, BrokenParagraph};

use super::super::keying::{Keyed, ReuseBounds};
use super::super::lazy;
use super::super::types::{
    Paragraph, ParagraphLayout, ParagraphLayoutId, ShiftDelta, ShiftTable, no_wrap_ranges_in,
    recycle_paragraph_vec, shaped, span_boxes_in, span_styles_in, spans_in,
};
use crate::layout::cache::Cache;
use crate::{Block, Family, Flow, LineLayout, LineWidgetRun, PlacedLineWidget, Span, TextInput};

struct RebreakReuseSlot {
    key: u64,
    flow: Flow,
    src: Rc<BrokenParagraph>,
    dst: Rc<BrokenParagraph>,
    height: f32,
    widths: [f32; 2],
    base_clean: bool,
}

/// Four-slot direct-mapped pass-local cache mapping a shared source `Rc<BrokenParagraph>` to its
/// newly re-broken `Rc<BrokenParagraph>` at the current pass's width and alignment.
///
/// Both `lookup` and `insert` require `Rc::strong_count(src) > 1` so unique rows never pay probe
/// work or evict shared templates.
#[derive(Default)]
pub(super) struct RebreakReuseCache([Option<RebreakReuseSlot>; 4]);

impl RebreakReuseCache {
    pub(super) fn lookup(
        &self,
        key: u64,
        flow: Flow,
        src: &Rc<BrokenParagraph>,
    ) -> Option<(Rc<BrokenParagraph>, f32, [f32; 2], bool)> {
        if Rc::strong_count(src) <= 1 {
            return None;
        }
        let slot = self.0[(key as usize) & 3].as_ref()?;
        (slot.key == key && slot.flow == flow && Rc::ptr_eq(&slot.src, src))
            .then(|| (Rc::clone(&slot.dst), slot.height, slot.widths, slot.base_clean))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        key: u64,
        flow: Flow,
        src: &Rc<BrokenParagraph>,
        dst: &Rc<BrokenParagraph>,
        height: f32,
        widths: [f32; 2],
        base_clean: bool,
    ) {
        if Rc::strong_count(src) <= 1 {
            return;
        }
        self.0[(key as usize) & 3] = Some(RebreakReuseSlot {
            key,
            flow,
            src: Rc::clone(src),
            dst: Rc::clone(dst),
            height,
            widths,
            base_clean,
        });
    }
}

#[derive(Clone, Copy, Debug)]
struct FreshRowSlot {
    idx: usize,
    start: usize,
    end: usize,
    key: u64,
    flow: Flow,
    epoch: u64,
}

#[cfg(test)]
std::thread_local! {
    static FRESH_ROW_REUSE_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with pass-level [`FreshRowReuse`] disabled so test oracles never share adjacent rows.
#[cfg(test)]
pub(in crate::paragraphs) fn without_fresh_row_reuse<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FRESH_ROW_REUSE_DISABLED.with(|c| c.set(self.0));
        }
    }
    let prev = FRESH_ROW_REUSE_DISABLED.with(|c| c.replace(true));
    let _guard = Reset(prev);
    f()
}

const FRESH_RECENT_SLOTS: usize = 7;
/// Minimum placed candidates on a fresh (`!has_prev`) pass before activating the 7-slot recent
/// table, keeping small cycling controls (`#9202`) on the single adjacent slot.
const FRESH_RECENT_MIN_PLACED: u32 = 28;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FreshReuseMode {
    Disabled,
    Adjacent,
    Fresh,
}

/// Pass-local reuse of identical plain nonempty paragraphs during a fresh layout pass or an
/// eligible multi-row incremental `input` pass.
///
/// Checks the immediately preceding candidate (`slot`) first. On fresh (`!has_prev`) passes, once
/// `FRESH_RECENT_MIN_PLACED` candidates have been placed, evicted candidates spill into a 7-slot
/// `recent` array (8 candidates total) so interleaved repeated rows still share one layout.
///
/// Stores output indices in `paragraphs` plus metadata rather than `Rc` clones so unique rows keep
/// `Rc::strong_count == 1` (preserving in-place rebreak and avoiding `has_shaped_blank` when no
/// duplicate occurs).
pub(in crate::paragraphs) struct FreshRowReuse {
    mode: FreshReuseMode,
    epoch: u64,
    placed: u32,
    slot: Option<FreshRowSlot>,
    recent: [Option<FreshRowSlot>; FRESH_RECENT_SLOTS],
}

impl FreshRowReuse {
    #[inline]
    pub(in crate::paragraphs) const fn new(enabled: bool, epoch: u64) -> Self {
        let mode = if enabled {
            FreshReuseMode::Fresh
        } else {
            FreshReuseMode::Disabled
        };
        Self {
            mode,
            epoch,
            placed: 0,
            slot: None,
            recent: [None; FRESH_RECENT_SLOTS],
        }
    }

    /// Creates a [`FreshRowReuse`] for a `lay_out_paragraphs` pass. Enables reuse on fresh passes
    /// (`!has_prev`) and on eligible incremental passes (`incremental_ok`) replacing at least two
    /// contiguous rows (`replaced_len >= 2`), while honoring [`without_fresh_row_reuse`] in tests.
    #[inline]
    pub(in crate::paragraphs) fn for_pass(
        can_enable: bool,
        has_prev: bool,
        incremental_ok: bool,
        replaced_len: usize,
        epoch: u64,
    ) -> Self {
        let enabled = can_enable && (!has_prev || (incremental_ok && replaced_len >= 2));
        #[cfg(test)]
        let enabled = enabled && !FRESH_ROW_REUSE_DISABLED.with(std::cell::Cell::get);
        let mut reuse = Self::new(enabled, epoch);
        if enabled && has_prev {
            reuse.mode = FreshReuseMode::Adjacent;
        }
        reuse
    }

    #[inline]
    const fn recent_active(&self) -> bool {
        matches!(self.mode, FreshReuseMode::Fresh) && self.placed >= FRESH_RECENT_MIN_PLACED
    }

    #[inline]
    pub(in crate::paragraphs) fn clear(&mut self) {
        self.slot = None;
        if self.recent_active() {
            self.recent = [None; FRESH_RECENT_SLOTS];
        }
    }

    /// Evaluates whether the current row is eligible for fresh reuse, clearing any armed
    /// candidates whenever the row breaks eligibility (non-plain, blank, non-fresh row, or epoch
    /// change).
    #[inline]
    pub(in crate::paragraphs) fn begin_row(
        &mut self,
        eligible_fast: bool,
        check_plain: impl FnOnce() -> bool,
    ) -> bool {
        if self.mode != FreshReuseMode::Disabled && eligible_fast && check_plain() {
            true
        } else {
            self.clear();
            false
        }
    }

    /// Returns `(layout, height, widths, base_clean)` from the adjacent candidate (or, once the
    /// fresh-pass window is active, the 7-slot `recent` table) when its key, flow, epoch, exact
    /// UTF-8 bytes, and integral-`y` phase match.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn lookup(
        &self,
        paragraphs: &[Paragraph],
        content: &str,
        words: &str,
        key: u64,
        flow: Flow,
        epoch: u64,
        y: f64,
    ) -> Option<(Rc<BrokenParagraph>, f32, [f32; 2], bool)> {
        let slot = self.slot?;
        if self.mode == FreshReuseMode::Disabled || epoch != self.epoch {
            return None;
        }
        let matches = |s: &FreshRowSlot| {
            if s.key != key
                || s.flow != flow
                || s.epoch != epoch
                || s.end.saturating_sub(s.start) != words.len()
                || content.get(s.start..s.end) != Some(words)
            {
                return None;
            }
            let p = paragraphs.get(s.idx)?;
            if !p.is_shaped()
                || p.key != key
                || p.flow() != flow
                || p.y_frac != 0.0
                || (p.layout.len() > 1 && y.fract() != 0.0)
            {
                return None;
            }
            Some((Rc::clone(&p.layout), p.height, p.widths, p.is_base_clean()))
        };
        matches(&slot).or_else(|| {
            self.recent_active()
                .then(|| self.recent.iter().flatten().find_map(matches))
                .flatten()
        })
    }

    /// Records the newly shaped row as the adjacent candidate when the pass is enabled, the row is
    /// eligible, `epoch` matches pass start, and any wrapped layout sits on an integral `y`
    /// (`want_frac == 0.0`); otherwise clears the candidate window.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn record(
        &mut self,
        eligible: bool,
        idx: usize,
        start: usize,
        end: usize,
        key: u64,
        flow: Flow,
        epoch: u64,
        layout: &BrokenParagraph,
        y: f64,
    ) {
        if self.mode != FreshReuseMode::Disabled
            && eligible
            && start < end
            && epoch == self.epoch
            && (layout.len() <= 1 || y.fract() == 0.0)
        {
            let next = FreshRowSlot {
                idx,
                start,
                end,
                key,
                flow,
                epoch,
            };
            if let Some(old) = self.slot.replace(next)
                && self.recent_active()
            {
                // Mix the outgoing row index so a 9-label cycle does not defeat FIFO on every row
                // and stale pre-cycle rows cannot stay pinned in an untouched key bucket.
                let target = self
                    .recent
                    .iter()
                    .position(|e| e.is_none_or(|s| s.key == old.key && s.flow == old.flow))
                    .unwrap_or_else(|| {
                        ((old.idx as u32).wrapping_mul(0x9e37_79b1) >> 16) as usize
                            % FRESH_RECENT_SLOTS
                    });
                self.recent[target] = Some(old);
            }
            self.placed = self.placed.saturating_add(1);
        } else {
            self.clear();
        }
    }
}

/// Whether paragraph byte range `a..b` has no per-row block, indent, `LineLayout`, pill/isolate,
/// line-widget, span, box, or no-wrap overrides and may share a pass-local `Rc<BrokenParagraph>`.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_plain_shareable_row(
    can_share_blank: bool,
    spec: &TextInput<'_>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    block: Block,
    para_indent: f32,
    para_ll: &[LineLayout],
    isolates: &[(u32, u32)],
    para_widgets: &[LineWidgetRun],
    a: usize,
    b: usize,
) -> bool {
    can_share_blank
        && block == Block::Paragraph
        && para_indent == 0.0
        && para_ll.is_empty()
        && isolates.is_empty()
        && para_widgets.is_empty()
        && (layout_spans.is_empty() || spans_in(layout_spans, a, b, &[], layout_disjoint).next().is_none())
        && (spec.span_boxes.is_empty() || span_boxes_in(spec.span_boxes, a, b, &[]).next().is_none())
        && (spec.no_wrap_ranges.is_empty() || no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &[]).next().is_none())
        && (spec.span_styles.is_empty() || span_styles_in(spec.span_styles, a, b, &[]).next().is_none())
}

pub(super) struct ResolvedParaWidgets {
    last_li: usize,
    widget_lines: Vec<(usize, LineWidgetRun)>,
    pub(super) interior_gaps: Vec<(usize, f64)>,
    pub(super) total_interior_gap: f64,
}

impl ResolvedParaWidgets {
    pub(super) fn place_interior(
        &self,
        layout: &BrokenParagraph,
        py: f32,
        scale: f32,
        placed_widgets: &mut Vec<PlacedLineWidget>,
    ) {
        if self.widget_lines.is_empty() {
            return;
        }
        let mut prev_li = usize::MAX;
        let mut wy = 0.0f32;
        for &(li, w) in &self.widget_lines {
            if li < self.last_li {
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

    pub(super) fn place_trailing(
        &self,
        scale: f32,
        y: &mut f64,
        placed_widgets: &mut Vec<PlacedLineWidget>,
    ) {
        if self.widget_lines.is_empty() {
            return;
        }
        for &(li, w) in &self.widget_lines {
            if li == self.last_li {
                let gh = w.height * scale;
                placed_widgets.push(PlacedLineWidget { child: w.child, y: y.round() as f32, height: gh });
                *y += f64::from(gh);
            }
        }
    }
}

/// Maps a paragraph's [`LineWidgetRun`]s onto visual line indices and aggregates interior line
/// gaps so wrapped paragraphs can reserve widget height before final placement.
pub(super) fn resolve_para_widgets(
    layout: &BrokenParagraph,
    para_widgets: &[LineWidgetRun],
    isolates: &[(u32, u32)],
    a: usize,
    b: usize,
    scale: f32,
) -> ResolvedParaWidgets {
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
                let local_shaped = shaped(isolates, (w.at as usize).clamp(a, b) - a);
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
    ResolvedParaWidgets { last_li, widget_lines, interior_gaps, total_interior_gap }
}

/// Source of prior paragraphs for a `lay_out_paragraphs` pass: either a borrowed reference or a
/// uniquely owned `ParagraphLayout` whose unshared row `Rc<BrokenParagraph>` buffers can be transferred
/// and re-broken in place across width or alignment changes.
pub(super) enum RebreakSource<'a> {
    Borrowed {
        prev: Option<&'a ParagraphLayout>,
    },
    Owned {
        header: Box<ParagraphLayout>,
        old_vec: Vec<Paragraph>,
        shaped_hint: usize,
        empty: Option<Rc<BrokenParagraph>>,
    },
}

impl<'a> RebreakSource<'a> {
    #[inline]
    pub(super) fn borrowed(prev: Option<&'a ParagraphLayout>) -> Self {
        Self::Borrowed { prev }
    }

    #[inline]
    pub(super) fn owned(
        header: Box<ParagraphLayout>,
        old_vec: Vec<Paragraph>,
        shaped_hint: usize,
    ) -> Self {
        Self::Owned { header, old_vec, shaped_hint, empty: None }
    }

    #[inline]
    pub(super) fn prev(&self) -> Option<&ParagraphLayout> {
        match self {
            Self::Borrowed { prev } => *prev,
            Self::Owned { header, .. } => Some(header),
        }
    }

    #[inline]
    pub(super) fn old_slice(&self) -> &[Paragraph] {
        match self {
            Self::Borrowed { prev } => prev.map_or(&[][..], |p| p.paragraphs.as_slice()),
            Self::Owned { old_vec, .. } => old_vec.as_slice(),
        }
    }

    /// Pre-transfer O(1) estimate of shaped records in the prior layout.
    ///
    /// [`Self::Owned`] replaces `header.paragraphs` with an empty `Vec`, so callers must read the
    /// hint here rather than calling [`ParagraphLayout::shaped_record_hint`] on [`Self::prev`].
    #[inline]
    pub(super) fn shaped_record_hint(&self) -> usize {
        match self {
            Self::Borrowed { prev } => prev.map_or(0, ParagraphLayout::shaped_record_hint),
            Self::Owned { shaped_hint, .. } => *shaped_hint,
        }
    }

    #[inline]
    pub(super) fn shifts_cloned(&self) -> ShiftTable {
        self.prev()
            .and_then(|p| p.keyed.as_ref())
            .map_or(ShiftTable::Empty, |k| k.shifts.clone())
    }

    #[inline]
    pub(super) fn start_byte(&self, idx: usize) -> usize {
        let sh = self.prev().map_or(ShiftDelta::ZERO, |p| p.shift_at(idx));
        self.old_slice()[idx].start_shifted(sh)
    }

    #[inline]
    pub(super) fn end_byte(&self, idx: usize) -> usize {
        let sh = self.prev().map_or(ShiftDelta::ZERO, |p| p.shift_at(idx));
        self.old_slice()[idx].end_shifted(sh)
    }

    /// Takes a uniquely owned shaped row `Rc<BrokenParagraph>` out of `old_vec[oi]` for in-place
    /// re-breaking, swapping in a lazily allocated empty sentinel and dropping stale
    /// handles so `Rc::make_mut` mutates in place without stale-glyph replay.
    ///
    /// Returns `None` when borrowed or when `Rc::strong_count > 1`, leaving shared templates and
    /// externally held snapshots untouched.
    #[inline]
    pub(super) fn take_unique_layout(
        &mut self,
        oi: usize,
    ) -> Option<Rc<BrokenParagraph>> {
        let Self::Owned { old_vec, empty, .. } = self else {
            return None;
        };
        let p = old_vec.get_mut(oi)?;
        if !p.is_shaped() || Rc::strong_count(&p.layout) != 1 {
            return None;
        }
        let sentinel = Rc::clone(empty.get_or_insert_with(|| Rc::new(BrokenParagraph::default())));
        let taken = std::mem::replace(&mut p.layout, sentinel);
        p.set_shaped(false);
        Some(taken)
    }

    /// Takes the prior [`lazy::FixedWrapCache`] without bumping its `Rc` strong count when this
    /// source exclusively owns its header and `Lazy` payload.
    #[inline]
    pub(super) fn take_wrap_cache(&mut self) -> Option<Rc<std::cell::RefCell<lazy::FixedWrapCache>>> {
        match self {
            Self::Owned { header, .. } => {
                let lz = header.lazy.as_mut()?;
                if let Some(m) = Rc::get_mut(lz) { m.wrap_cache.take() } else { lz.wrap_cache.clone() }
            }
            Self::Borrowed { prev } => (*prev)?.lazy.as_deref()?.wrap_cache.clone(),
        }
    }

    /// Retires and recycles any unconsumed single-owner shaped rows from an owned source, drops
    /// `header`, and returns `old_vec` to the paragraph-vec pool.
    pub(super) fn finish(
        self,
        layouts: &mut Cache<Rc<BrokenParagraph>>,
    ) {
        if let Self::Owned { header, mut old_vec, empty, .. } = self {
            drop(empty);
            drop(header);
            if old_vec.len() > crate::layout::cache::RETIRE_SYNC_SHAPED_CAP {
                layouts.enqueue_retired_vec(old_vec, true);
                return;
            }
            for p in old_vec.drain(..) {
                if p.is_shaped() && Rc::strong_count(&p.layout) == 1 {
                    layouts.recycle_owned_layout(p.layout);
                }
            }
            recycle_paragraph_vec(old_vec);
        }
    }
}

/// Computes the `paragraphs` cache key under which `p` was stored at its own width, alignment,
/// indents, `code_block`, `line_layouts`, and `pretty` bit.
#[inline]
pub(super) fn prev_rebreak_key(
    p: &ParagraphLayout,
    spec: &TextInput<'_>,
    input: bool,
    indented: Option<&[Block]>,
) -> u64 {
    let prev_pretty = spec.by_line
        && spec.pretty
        && !input
        && p.max_width.is_some()
        && !matches!(spec.style.family, Family::Mono | Family::SystemMono);
    let prev_pretty_bit = if prev_pretty { 0x7072_6574_7479_0001 } else { 0 };
    crate::layout::hash::mix_line_layouts(
        crate::layout::hash::mix_code_block(
            crate::layout::hash::break_key(
                p.whole ^ super::super::PARAGRAPHS,
                p.max_width,
                p.align,
                indented,
                p.text_indent,
                p.hanging_indent,
            ),
            p.code_block,
            indented,
        ),
        &p.line_layouts,
    ) ^ prev_pretty_bit
}

/// Attempts to take exclusive ownership of `prev_rc` (removing it from `paragraphs` and
/// `last_paragraphs`) for an in-place cross-width or alignment rebreak.
///
/// Returns `(source, was_promoted)`: when cache eligibility and exact sole ownership are proven,
/// `prev_rc` is consumed into `RebreakSource::Owned`; otherwise `RebreakSource::Borrowed` borrows
/// from `prev_rc` untouched.
#[allow(clippy::too_many_arguments)]
pub(super) fn take_rebreak_source<'a>(
    prev_rc: &'a mut Option<Rc<ParagraphLayout>>,
    rebreak_key: Option<u64>,
    prev_poisoned: bool,
    no_pills_or_blocks: bool,
    max_width: Option<f32>,
    align: Alignment,
    g: u32,
    paragraphs: &mut Cache<Rc<ParagraphLayout>>,
    last_paragraphs: &mut Option<Rc<ParagraphLayout>>,
) -> (RebreakSource<'a>, bool) {
    let mut was_promoted = false;
    let decision = rebreak_key
        .filter(|_| !prev_poisoned && no_pills_or_blocks)
        .and_then(|prev_key| {
            let p_rc = prev_rc.as_ref()?;
            let cache_entry = paragraphs.get(&prev_key).filter(|e| Rc::ptr_eq(&e.value, p_rc));
            let in_cache = cache_entry.is_some();
            let cache_ok = match cache_entry {
                None => true,
                Some(entry) => {
                    !entry.is_tracked_whole()
                        && (p_rc.waiting()
                            || paragraphs.exceeds_rebreak_cache_budget(entry)
                            || (entry.used == g
                                && p_rc.max_width == max_width
                                && p_rc.align == Alignment::Start
                                && align != Alignment::Start))
                }
            };
            let in_last = last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, p_rc));
            let expected = 1 + usize::from(in_cache) + usize::from(in_last);
            let sole_owner = cache_ok
                && Rc::strong_count(p_rc) == expected
                && Rc::weak_count(p_rc) == 0
                && Rc::strong_count(&p_rc.paragraphs) == 1
                && Rc::weak_count(&p_rc.paragraphs) == 0;
            sole_owner.then_some((prev_key, in_cache, in_last))
        });
    if let Some((prev_key, in_cache, in_last)) = decision {
        let p_rc = prev_rc.take().expect("checked Some");
        if in_last {
            *last_paragraphs = None;
        }
        if in_cache && let Some(removed) = paragraphs.remove_for_inplace(&prev_key) {
            was_promoted = removed.is_promoted() || removed.used != g;
        }
        match Rc::try_unwrap(p_rc) {
            Ok(mut pl) => {
                let shaped_hint = pl.shaped_record_hint();
                let old_paragraphs = std::mem::replace(&mut pl.paragraphs, Rc::new(Vec::new()));
                match Rc::try_unwrap(old_paragraphs) {
                    Ok(old_vec) => return (RebreakSource::owned(Box::new(pl), old_vec, shaped_hint), was_promoted),
                    Err(rc) => {
                        pl.paragraphs = rc;
                        *prev_rc = Some(Rc::new(pl));
                    }
                }
            }
            Err(rc) => {
                *prev_rc = Some(rc);
            }
        }
    }
    (RebreakSource::borrowed(prev_rc.as_deref()), was_promoted)
}

/// Inputs for constructing the [`super::super::Lazy`] payload at the end of `lay_out_paragraphs`.
pub(super) struct LayoutLazyCtx<'a, 'b> {
    pub(super) spec: &'a TextInput<'b>,
    pub(super) scale: f32,
    pub(super) max_width: Option<f32>,
    pub(super) whole: u64,
    pub(super) cache_key: u64,
    pub(super) style_key: u64,
    pub(super) forced: Option<Flow>,
    pub(super) start_flow: Flow,
    pub(super) layout_spans: &'a [Span],
    pub(super) layout_disjoint: bool,
    pub(super) can_fw_now: bool,
    pub(super) inherit_wrap: bool,
    pub(super) epoch_start: u64,
    pub(super) stamped_epoch: u64,
    pub(super) family_features_hash: u64,
    pub(super) id: ParagraphLayoutId,
    pub(super) has_shaped_blank: bool,
    pub(super) shaped_bytes: usize,
    pub(super) shaped_count: usize,
    pub(super) waiting: usize,
    pub(super) has_fixed_wrap_runs: bool,
    pub(super) bounds: Option<ReuseBounds>,
    pub(super) at: usize,
    pub(super) tail_first_start: Option<usize>,
    pub(super) tail_len: usize,
    pub(super) old_tail_start: usize,
    pub(super) tail_delta: isize,
}

/// Snaps a verified byte-level edit `raw_lo..raw_hi` (inside `at..old_t`) outward to enclosing line
/// boundaries so `FixedWrapCache` preserves unaffected cached rows when a whole packed run rekeys.
pub(in crate::paragraphs) fn snap_wrap_edit(content: &str, at: usize, old_t: usize, new_t: usize, delta: isize, (raw_lo, raw_hi): (usize, usize)) -> (usize, usize, usize) {
    const MAX_SCAN: usize = 16 * 1024;
    let Some(raw_new_hi) = raw_hi.checked_add_signed(delta) else { return (at, old_t, new_t); };
    if raw_lo < at || raw_hi > old_t || raw_lo > raw_hi || raw_new_hi > new_t || (raw_lo == raw_hi && delta == 0) {
        return (at, old_t, new_t);
    }
    let bytes = content.as_bytes();
    let mut lo = raw_lo;
    if lo > at && bytes[lo - 1] != b'\n' {
        let stop = at.max(lo.saturating_sub(MAX_SCAN));
        while lo > stop && bytes[lo - 1] != b'\n' { lo -= 1; }
        if lo > at && bytes[lo - 1] != b'\n' { lo = at; }
    }
    let mut hi_new = raw_new_hi;
    if hi_new < new_t {
        let stop = new_t.min(hi_new.saturating_add(MAX_SCAN));
        while hi_new < stop && bytes[hi_new] != b'\n' { hi_new += 1; }
        if hi_new < new_t && bytes[hi_new] == b'\n' { hi_new += 1; } else if hi_new < new_t { hi_new = new_t; }
    }
    let Some(hi_old) = old_t.checked_sub(new_t - hi_new) else { return (at, old_t, new_t); };
    if lo <= hi_old && lo <= hi_new { (lo, hi_old, hi_new) } else { (at, old_t, new_t) }
}

/// Builds the [`super::super::Lazy`] payload for a completed `lay_out_paragraphs` pass, sharing
/// or splicing `LazyContent` and updating or transferring the per-row `FixedWrapCache`.
pub(super) fn finish_layout_lazy(
    ctx: LayoutLazyCtx<'_, '_>,
    keyed: Option<&Keyed>,
    last_paragraphs: Option<&ParagraphLayout>,
    source: &mut RebreakSource<'_>,
    ascii: Rc<lazy::AsciiLine>,
    wrap_stage: lazy::WrapStage,
) -> Rc<super::super::Lazy> {
    let content = ctx.spec.content;
    let prev = source.prev();
    let lazy_content = if let Some(rc) = Keyed::reuse_whole_rc(keyed, last_paragraphs, prev, ctx.whole, content) {
        lazy::LazyContent::whole(rc.clone())
    } else if let (Some(p), Some(b)) = (prev, ctx.bounds)
        && let (Some(pl), Some(pk)) = (p.lazy.as_deref(), p.keyed.as_ref())
    {
        let old_ps = source.old_slice();
        let t_new = ctx.tail_first_start.unwrap_or(content.len());
        let t_old = if b.tail_start < old_ps.len() { source.start_byte(b.tail_start) } else { pk.doc_len };
        if b.byte_delta == 0 && b.head_len > 0 && b.head_len == old_ps.len() {
            pl.content.clone()
        } else if ctx.at <= t_old && ctx.at <= t_new && t_new - ctx.at <= lazy::MAX_SPLICE_INSERT {
            pl.content
                .splice_checked(pk.doc_len, ctx.at, t_old, &content[ctx.at..t_new], content, b.certified)
                .unwrap_or_else(|| lazy::LazyContent::whole(Rc::from(content)))
        } else {
            lazy::LazyContent::whole(Rc::from(content))
        }
    } else {
        lazy::LazyContent::whole(Rc::from(content))
    };
    let prev_info = if ctx.inherit_wrap
        && ctx.bounds.is_some()
        && let Some(p) = prev
        && p.shaped_epoch.get() == ctx.epoch_start
        && p.text_indent == 0.0
        && p.hanging_indent == ctx.spec.hanging_indent
        && p.line_layouts.is_empty()
        && p.line_widgets.is_empty()
        && p.lazy.as_deref().is_some_and(|l| l.has_config_parity(ctx.spec, ctx.scale, ctx.style_key, ctx.forced, ctx.start_flow))
        && let Some(pk) = p.keyed.as_ref()
    {
        let old_t = if ctx.tail_len > 0 { source.start_byte(ctx.old_tail_start) } else { pk.doc_len };
        let new_t = if ctx.tail_len > 0 { (old_t as isize + ctx.tail_delta) as usize } else { content.len() };
        let b = ctx.bounds.expect("checked is_some");
        let ed = if (ctx.tail_len > 0 || b.tail_start == source.old_slice().len())
            && old_t.checked_add_signed(b.byte_delta) == Some(new_t)
        {
            snap_wrap_edit(content, ctx.at, old_t, new_t, b.byte_delta, b.edit_old)
        } else {
            (ctx.at, old_t, new_t)
        };
        Some((pk.doc_len, ed))
    } else {
        None
    };
    let prev_wc = if prev_info.is_some() { source.take_wrap_cache() } else { None };
    let fw = (ctx.can_fw_now && ctx.stamped_epoch == ctx.epoch_start)
        .then(|| lazy::FixedWrapCfg::from_ascii(&ascii, ctx.spec.style.family, ctx.scale, ctx.max_width, ctx.spec.mono_tab_columns, ctx.spec.wrap_anywhere).filter(|_| ctx.spec.hanging_indent.is_none()))
        .flatten();
    let (stamps, edit) = match fw {
        Some(fw) => {
            let new_s = lazy::WrapCacheStamp::from_ascii_cfg(content.len(), ctx.style_key, ctx.stamped_epoch, ctx.family_features_hash, &ascii, fw);
            match prev_info {
                Some((old_doc_len, ed)) => (
                    Some((lazy::WrapCacheStamp::from_ascii_cfg(old_doc_len, ctx.style_key, ctx.epoch_start, ctx.family_features_hash, &ascii, fw), new_s)),
                    Some(ed),
                ),
                None => (Some((new_s, new_s)), None),
            }
        }
        None => (None, None),
    };
    let wrap_cache = lazy::finish_layout_wrap_cache(prev_wc, stamps, edit, wrap_stage);
    Rc::new(super::super::Lazy {
        content: lazy_content,
        spans: keyed.and_then(|k| k.spans.clone()).unwrap_or_else(|| if ctx.layout_spans.is_empty() { Rc::from(&[][..]) } else { Rc::from(ctx.layout_spans) }),
        disjoint_spans: ctx.layout_disjoint,
        style: ctx.spec.style, scale: ctx.scale, wrap_anywhere: ctx.spec.wrap_anywhere, cache_key: ctx.cache_key, style_key: ctx.style_key,
        forced: ctx.forced, start_flow: ctx.start_flow, element_features: Box::from(ctx.spec.element_features),
        mono_tab_columns: ctx.spec.mono_tab_columns, byte_order: ctx.spec.is_byte_order(), redacted: ctx.spec.redacted, has_fixed_wrap_runs: ctx.has_fixed_wrap_runs, ascii,
        cost_stats: if ctx.has_shaped_blank { (ParagraphLayoutId::next(), 0, 0) } else { (ctx.id, ctx.shaped_bytes, ctx.shaped_count) },
        waiting_stats: (ctx.id, ctx.waiting),
        wrap_cache,
    })
}

#[cfg(test)]
#[path = "rebreak_reuse_tests.rs"]
mod tests;
