//! Pass-local reuse of shared `Rc<BrokenParagraph>` paragraphs across width and alignment rebreaks,
//! plus plain-row eligibility and per-paragraph line-widget placement helpers for `layout.rs`.

use std::rc::Rc;

use crate::{Alignment, BrokenParagraph};

use super::super::types::{
    Paragraph, ParagraphLayout, ShiftDelta, ShiftTable, no_wrap_ranges_in, recycle_paragraph_vec,
    shaped, span_boxes_in, span_styles_in, spans_in,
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
        empty: Option<Rc<BrokenParagraph>>,
    },
}

impl<'a> RebreakSource<'a> {
    #[inline]
    pub(super) fn borrowed(prev: Option<&'a ParagraphLayout>) -> Self {
        Self::Borrowed { prev }
    }

    #[inline]
    pub(super) fn owned(header: Box<ParagraphLayout>, old_vec: Vec<Paragraph>) -> Self {
        Self::Owned { header, old_vec, empty: None }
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

    /// Retires and recycles any unconsumed single-owner shaped rows from an owned source, drops
    /// `header`, and returns `old_vec` to the paragraph-vec pool.
    pub(super) fn finish(
        self,
        layouts: &mut Cache<Rc<BrokenParagraph>>,
    ) {
        if let Self::Owned { header, mut old_vec, empty } = self {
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
                let old_paragraphs = std::mem::replace(&mut pl.paragraphs, Rc::new(Vec::new()));
                match Rc::try_unwrap(old_paragraphs) {
                    Ok(old_vec) => return (RebreakSource::owned(Box::new(pl), old_vec), was_promoted),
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
