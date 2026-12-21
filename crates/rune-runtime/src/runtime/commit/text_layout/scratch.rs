//! Reusable scratch buffers for Taffy leaf measurement in [`super::leaf_measure`].

use std::cell::RefCell;

use super::*;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_map, clear_shrink_set, rest_slot,
    take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

/// Reusable per-solve scratch maps and wrapped-width snapshot for `compute_layout_inner`.
///
/// Cleared on every solve entry so stale entries never leak across repeated layout passes, and
/// shrunk to bounded floors when [`super::super::live_size::LiveSizeScratch::rest`] runs.
#[derive(Default)]
#[doc(hidden)]
pub struct MeasureScratch {
    #[doc(hidden)]
    pub min_content: HashMap<(usize, bool), (u64, f32, f32, Option<(f32, f32)>)>,
    #[doc(hidden)]
    pub min_content_width: HashMap<usize, (u64, f32)>,
    #[doc(hidden)]
    pub wrapped_size: HashMap<usize, (u64, u32, f32, f32, Option<(f32, f32)>)>,
    #[doc(hidden)]
    pub prev_widths: Vec<(usize, f32)>,
    #[doc(hidden)]
    pub dropped_in_measure: HashSet<usize>,
}

impl MeasureScratch {
    /// Clears all per-solve entries while keeping allocated capacity warm.
    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.min_content.clear();
        self.min_content_width.clear();
        self.wrapped_size.clear();
        self.prev_widths.clear();
        self.dropped_in_measure.clear();
    }

    /// Snapshots previous content widths for wrapped `Single` / `Columns` text leaves inside
    /// `range`, iterating pre-indexed ascending `text_nodes` when available.
    #[inline]
    pub(super) fn fill_prev_widths(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &[Node],
        overrides: &HashMap<NodeId, MRect>,
        range: &std::ops::Range<usize>,
        text_nodes: Option<&[usize]>,
    ) {
        let start = range.start.min(nodes.len());
        let end = range.end.min(nodes.len());
        if start >= end {
            return;
        }
        let g = types::NodeGeom {
            layout: taffy,
            overrides: Some(overrides),
            exiting: None,
            hidden: &[],
            origins: &[],
            prev: taffy.boxes_clean_since_apply(),
        };
        let mut push_if_wrapped = |i: usize| {
            let n = &nodes[i];
            if n.text_spec().is_some_and(|s| s.wrap)
                && n.text_layout()
                    .is_some_and(|l| matches!(l, TextLayout::Single(_) | TextLayout::Columns(_)))
            {
                self.prev_widths.push((i, content_width(n, g)));
            }
        };
        if let Some(indices) = text_nodes {
            let lo = indices.partition_point(|&i| i < start);
            for &i in &indices[lo..] {
                if i >= end {
                    break;
                }
                push_if_wrapped(i);
            }
        } else {
            for i in start..end {
                push_if_wrapped(i);
            }
        }
    }

    /// Heap capacity (bytes) currently retained across leaf-measurement scratch buffers.
    #[inline]
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        self.min_content
            .capacity()
            .saturating_mul(
                size_of::<((usize, bool), (u64, f32, f32, Option<(f32, f32)>))>().saturating_add(1),
            )
            .saturating_add(
                self.min_content_width
                    .capacity()
                    .saturating_mul(size_of::<(usize, (u64, f32))>().saturating_add(1)),
            )
            .saturating_add(
                self.wrapped_size
                    .capacity()
                    .saturating_mul(
                        size_of::<(usize, (u64, u32, f32, f32, Option<(f32, f32)>))>()
                            .saturating_add(1),
                    ),
            )
            .saturating_add(self.prev_widths.capacity().saturating_mul(size_of::<(usize, f32)>()))
            .saturating_add(
                self.dropped_in_measure
                    .capacity()
                    .saturating_mul(size_of::<usize>().saturating_add(1)),
            )
    }

    /// Clears and shrinks scratch buffers to bounded floors during rest and periodic trim.
    #[doc(hidden)]
    pub fn rest(&mut self) {
        use crate::runtime::rest::{shrink_map, shrink_set};
        self.min_content.clear();
        shrink_map(&mut self.min_content, 16);
        self.min_content_width.clear();
        shrink_map(&mut self.min_content_width, 16);
        self.wrapped_size.clear();
        shrink_map(&mut self.wrapped_size, 16);
        shrink_clear(&mut self.prev_widths, 64);
        self.dropped_in_measure.clear();
        shrink_set(&mut self.dropped_in_measure, 16);
    }
}

impl ScratchBuf for MeasureScratch {
    #[inline]
    fn clear(&mut self) {
        MeasureScratch::clear(self);
    }
    fn cap(&mut self) {
        clear_shrink_map(&mut self.min_content, 256);
        clear_shrink_map(&mut self.min_content_width, 256);
        clear_shrink_map(&mut self.wrapped_size, 256);
        shrink_clear(&mut self.prev_widths, 512);
        clear_shrink_set(&mut self.dropped_in_measure, 256);
    }
    fn trim(&mut self) {
        MeasureScratch::rest(self);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        MeasureScratch::retained_bytes(self)
    }
}

rune_core::tls::thread_local! {
    static MEASURE_SCRATCH: RefCell<ScratchSlot<MeasureScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_measure_scratch() {
    rest_slot(&MEASURE_SCRATCH);
}

fn trim_measure_scratch() {
    trim_slot(&MEASURE_SCRATCH);
}

/// Checks out a cleared [`MeasureScratch`] from TLS for a single Taffy layout call.
#[inline]
pub(super) fn take_measure_scratch() -> ScratchGuard<MeasureScratch> {
    take_slot(&MEASURE_SCRATCH, rest_measure_scratch, trim_measure_scratch)
}

impl ScratchBuf for ChangedParagraphs {
    #[inline]
    fn clear(&mut self) {
        Vec::clear(self);
    }
    fn cap(&mut self) {
        shrink_clear(self, 256);
    }
    fn trim(&mut self) {
        shrink_clear(self, 32);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(self)
    }
}

rune_core::tls::thread_local! {
    static CHANGED_PARAGRAPHS: RefCell<ScratchSlot<ChangedParagraphs>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_changed_paragraphs() {
    rest_slot(&CHANGED_PARAGRAPHS);
}

fn trim_changed_paragraphs() {
    trim_slot(&CHANGED_PARAGRAPHS);
}

/// Checks out a cleared [`ChangedParagraphs`] buffer from TLS for `solve_inner`.
#[inline]
pub(crate) fn take_changed_paragraphs() -> ScratchGuard<ChangedParagraphs> {
    take_slot(&CHANGED_PARAGRAPHS, rest_changed_paragraphs, trim_changed_paragraphs)
}

impl ScratchBuf for Vec<(usize, usize, bool)> {
    #[inline]
    fn clear(&mut self) {
        Vec::clear(self);
    }
    fn cap(&mut self) {
        shrink_clear(self, 256);
    }
    fn trim(&mut self) {
        shrink_clear(self, 32);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(self)
    }
}

rune_core::tls::thread_local! {
    static SORTED_SPANS: RefCell<ScratchSlot<Vec<(usize, usize, bool)>>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_sorted_spans() {
    rest_slot(&SORTED_SPANS);
}

fn trim_sorted_spans() {
    trim_slot(&SORTED_SPANS);
}

/// Checks out a cleared `Vec<(usize, usize, bool)>` scratch buffer for sorted/clean text spans.
#[inline]
pub(crate) fn take_sorted_spans() -> ScratchGuard<Vec<(usize, usize, bool)>> {
    take_slot(&SORTED_SPANS, rest_sorted_spans, trim_sorted_spans)
}

/// Whether `spec` carries a non-plain `TextExtra` mode (`live`, `positioned`, `text_path`, or
/// `advance_in`) via a single cold-tier chain.
#[inline]
pub(super) fn has_non_plain_text_extra(spec: &TextSpec) -> bool {
    spec.cold
        .get()
        .and_then(|c| c.rare.get())
        .and_then(|r| r.extra.get())
        .is_some_and(|e| {
            e.live.is_some()
                || e.positioned.is_some()
                || e.text_path.is_some()
                || e.advance_in.is_some()
        })
}

/// Whether a wrapped `TextSpec` uses plain paragraph breaking (no `truncate`, `max_lines`,
/// `by_line`, `live`, `text_columns`, `trailing_last_line`, or `line_widgets`).
#[inline]
pub(super) fn wrapped_plain_eligible(spec: &TextSpec) -> bool {
    spec.wrap
        && !spec.redacted
        && !spec.truncate
        && !spec.truncate_fade
        && spec.max_lines == 0
        && !spec.by_line
        && spec
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.extra.get())
            .is_none_or(|e| {
                e.live.is_none()
                    && !e.text_columns.is_active()
                    && e.trailing_last_line.is_none()
                    && e.line_widgets.is_empty()
            })
}

/// Whether a wrapped `PerformLayout` `Single` layout may be stored directly onto `node`.
#[inline]
pub(super) fn can_store_wrapped_layout(
    can_store: bool,
    want_baseline: bool,
    can_memo_wrapped: bool,
    w: Option<f32>,
    node: &Node,
    spec: &TextSpec,
    scale_bits: u32,
) -> bool {
    can_store
        && want_baseline
        && can_memo_wrapped
        && spec.align == Align::Start
        && !spec.justify
        && w.is_some_and(|w| w.is_finite() && w > 0.0)
        && node.text_layout().is_none()
        && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
}

/// Whether a freshly laid out wrapped `TextLayout` is a `Start`-aligned `Single` layout matching
/// `wrap_px` bit-for-bit.
#[inline]
pub(super) fn is_matching_wrapped_single(laid: &TextLayout, wrap_px: Option<f32>) -> bool {
    matches!(
        laid,
        TextLayout::Single(l)
            if l.alignment == crate::text::Alignment::Start
                && l.max_width.map(f32::to_bits) == wrap_px.map(f32::to_bits)
    )
}

/// Safety margin (device px) matching `rune_text`'s `SINGLE_LINE_MARGIN` (`1/64 px`) so single-line
/// boundary widths within `1/64 px` always take the full `TextSystem` breaker path.
const SINGLE_LINE_MARGIN: f32 = 1.0 / 64.0;

/// Whether a preserved wrapped `TextLayout::Single` (`bp`) for a plain, non-input, non-secure,
/// un-elided `spec` remains bit-identical at device-pixel wrap width `wrap_px` without dropping,
/// re-hashing, or re-entering `TextSystem` — either as a single unwrapped start-aligned LTR line
/// with no hanging whitespace, or as a cached greedy multi-line layout whose `LayoutHints`
/// break-width validity interval contains `wrap_px`.
#[inline]
pub(super) fn can_keep_wrapped_single_for_width(
    bp: &crate::text::BrokenParagraph,
    spec: &TextSpec,
    wrap_px: f32,
    text: &TextSystem,
) -> bool {
    if !wrap_px.is_finite()
        || wrap_px <= 0.0
        || text.has_measurer()
        || spec.align != Align::Start
        || spec.justify
        || spec.is_input_plain_content()
        || bp.alignment != crate::text::Alignment::Start
        || bp.is_rtl()
        || !wrapped_plain_eligible(spec)
    {
        return false;
    }
    if let Some(cold) = spec.cold.get() {
        if cold.text_indent != 0.0 {
            return false;
        }
        if let Some(rare) = cold.rare.get() {
            if !rare.no_wrap_ranges.is_empty() {
                return false;
            }
            if let Some(extra) = rare.extra.get()
                && (extra.positioned.is_some()
                    || extra.text_path.is_some()
                    || extra.advance_in.is_some()
                    || !extra.pills.is_empty()
                    || !extra.span_boxes.is_empty()
                    || !extra.inline_boxes.is_empty()
                    || !extra.line_layouts.is_empty()
                    || !extra.blocks.is_empty()
                    || extra.hanging_indent != crate::text::HangingIndent::None
                    || extra.code_block_style.layout() != crate::text::CodeBlockLayout::DEFAULT)
            {
                return false;
            }
        }
    }
    let len = bp.len();
    if len == 1 {
        let bytes = spec.content.as_bytes();
        if bytes.iter().any(|&b| b == b'\n' || b == b'\r') {
            return false;
        }
        let Some(line) = bp.get(0) else {
            return false;
        };
        let m = line.metrics();
        if line.text_range() != (0..bytes.len())
            || m.offset != 0.0
            || m.indent != 0.0
            || m.hanging_advance != 0.0
            || m.inline_min_coord != 0.0
        {
            return false;
        }
        let adv = bp.full_width().max(bp.width()).max(m.advance);
        return adv.is_finite() && adv >= 0.0 && wrap_px >= adv + SINGLE_LINE_MARGIN;
    }
    len >= 2 && !spec.pretty() && !spec.total_fit() && text.fits_cached_width(bp, wrap_px)
}

/// Checks [`can_keep_wrapped_single_for_width`] for a borrowed [`TextLayout`] at logical content
/// width `w` and display `scale`.
#[inline]
pub(super) fn can_keep_wrapped_single(
    layout: &TextLayout,
    spec: &TextSpec,
    w: f32,
    scale: f32,
    text: &TextSystem,
) -> bool {
    scale.is_finite()
        && scale > 0.0
        && w.is_finite()
        && w > 0.0
        && matches!(
            layout,
            TextLayout::Single(bp)
                if can_keep_wrapped_single_for_width(bp, spec, w * scale + FIT_SLACK, text)
        )
}

/// Shared implementation of [`super::can_keep_carried_single_line_layout`], admitting both
/// un-elided `!spec.wrap` layouts and wrapped `PerformLayout` `Single` layouts whose `max_width`
/// matches `(w * scale + FIT_SLACK)` bit-for-bit.
#[inline]
pub(super) fn can_keep_carried_layout(
    node: &Node,
    spec: &TextSpec,
    w: f32,
    scale: f32,
    epoch_stale: bool,
) -> bool {
    let Some(layout) = node.text_layout() else { return false };
    if epoch_stale
        || node.elided.is_some()
        || node.input.is_some()
        || spec.redacted
        || node.is_secure()
        || node.in_secure()
        || has_non_plain_text_extra(spec)
        || !spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
    {
        return false;
    }
    if spec.wrap {
        return !spec.justify
            && spec.align == Align::Start
            && w.is_finite()
            && w > 0.0
            && wrapped_plain_eligible(spec)
            && is_matching_wrapped_single(layout, Some(w * scale + FIT_SLACK));
    }
    matches!(layout, TextLayout::Single(_) | TextLayout::Custom(_))
        && (!text_width_sensitive(spec) || single_line_fits_without_elision(layout, spec, w, scale))
}
