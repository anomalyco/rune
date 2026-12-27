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
    pub(super) dirty_words: Vec<u64>,
    pub(super) dirty_touched: Vec<u32>,
}

/// Whether bit `i` is set in a packed `u64` bitset slice.
#[inline(always)]
pub(super) fn is_dirty_slot(words: &[u64], i: usize) -> bool {
    words.get(i >> 6).is_some_and(|&w| (w >> (i & 63)) & 1 != 0)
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
        for w in self.dirty_touched.drain(..) {
            if let Some(word) = self.dirty_words.get_mut(w as usize) {
                *word = 0;
            }
        }
    }

    /// Marks every slot in `delta.inserted ∪ delta.updated ∪ delta.unparked` (`< slot_cap`) so
    /// `compute_layout_with_trailing_for_solve` treats a slot as reused iff its bit is clear.
    /// Touches `O(|dirty|)` words; [`Self::clear`] zeroes only the modified words.
    #[inline]
    pub(super) fn fill_dirty_slots(&mut self, delta: &types::CommitDelta, slot_cap: usize) {
        if slot_cap == 0
            || (delta.inserted.is_empty() && delta.updated.is_empty() && delta.unparked.is_empty())
        {
            return;
        }
        for &s in delta.inserted.iter().chain(&delta.updated).chain(&delta.unparked) {
            if s >= slot_cap {
                continue;
            }
            let w = s >> 6;
            if w >= self.dirty_words.len() {
                self.dirty_words.resize(w + 1, 0);
            }
            if self.dirty_words[w] == 0 {
                self.dirty_touched.push(w as u32);
            }
            self.dirty_words[w] |= 1u64 << (s & 63);
        }
    }

    /// Snapshots previous content widths for wrapped `Single` / `Columns` text leaves, sorted
    /// ascending by slot index for binary search in [`super::leaf_measure`].
    ///
    /// - When `text_nodes` is `Some`, iterates those pre-indexed present slots.
    /// - Else when `root_slot` is `Some(r)`, walks `topo`'s subtree rooted at `r` (stackless DFS
    ///   via `first_child`/`next_sibling`/`parent`), skipping exiting nodes. Because `SlotTopo` only
    ///   links live slots, callers walking from a live `root_slot` may pass `alive = &[]`; when
    ///   `alive` is non-empty, `r` is also checked against it.
    /// - Else when `!alive.is_empty()`, CTZ-scans `alive` for live present slots.
    /// - Else scans `0..nodes.len()` skipping tombstones (`NodeId(0)`) and exiting slots; callers
    ///   should prefer passing `root_slot` or a non-empty `alive` slice.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn fill_prev_widths(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &[Node],
        topo: &[types::SlotTopo],
        alive: &[u64],
        root_slot: Option<usize>,
        overrides: &HashMap<NodeId, MRect>,
        text_nodes: Option<&[usize]>,
    ) {
        if nodes.is_empty() {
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
            for &i in indices {
                if i < nodes.len()
                    && (alive.is_empty() || is_dirty_slot(alive, i))
                    && !nodes[i].geom_flags.is_exiting()
                {
                    push_if_wrapped(i);
                }
            }
        } else if let Some(r) = root_slot {
            if r < nodes.len()
                && r < topo.len()
                && (alive.is_empty() || is_dirty_slot(alive, r))
                && !nodes[r].geom_flags.is_exiting()
            {
                let mut cur = Some(r);
                while let Some(i) = cur {
                    push_if_wrapped(i);
                    cur = inline::next_present_in_subtree(nodes, topo, r, i, true);
                }
            }
        } else if !alive.is_empty() {
            let len = nodes.len();
            for (wi, &word) in alive.iter().enumerate() {
                let base = wi << 6;
                if base >= len {
                    break;
                }
                let mut w = word;
                while w != 0 {
                    let i = base | (w.trailing_zeros() as usize);
                    w &= w - 1;
                    if i >= len {
                        break;
                    }
                    if !nodes[i].geom_flags.is_exiting() {
                        push_if_wrapped(i);
                    }
                }
            }
        } else {
            for (i, n) in nodes.iter().enumerate() {
                if n.id != NodeId(0) && !n.geom_flags.is_exiting() {
                    push_if_wrapped(i);
                }
            }
        }
        if self.prev_widths.len() > 1
            && !self.prev_widths.windows(2).all(|w| w[0].0 < w[1].0)
        {
            rune_core::sort::small_sort_unstable_by(&mut self.prev_widths, |a, b| a.0 < b.0);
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
            .saturating_add(vec_cap_bytes(&self.dirty_words))
            .saturating_add(vec_cap_bytes(&self.dirty_touched))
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
        shrink_clear(&mut self.dirty_words, 8);
        shrink_clear(&mut self.dirty_touched, 8);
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
        shrink_clear(&mut self.dirty_words, 64);
        shrink_clear(&mut self.dirty_touched, 32);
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

/// Reusable per-call scratch sets for [`super::release_kept_layouts`].
#[derive(Default)]
pub(super) struct ReleaseScratch {
    pub(super) touched: HashSet<usize>,
    pub(super) inserted: HashSet<usize>,
    pub(super) seen: HashSet<usize>,
}

impl ScratchBuf for ReleaseScratch {
    #[inline]
    fn clear(&mut self) {
        self.touched.clear();
        self.inserted.clear();
        self.seen.clear();
    }
    fn cap(&mut self) {
        clear_shrink_set(&mut self.touched, 256);
        clear_shrink_set(&mut self.inserted, 256);
        clear_shrink_set(&mut self.seen, 256);
    }
    fn trim(&mut self) {
        clear_shrink_set(&mut self.touched, 16);
        clear_shrink_set(&mut self.inserted, 16);
        clear_shrink_set(&mut self.seen, 16);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        self.touched
            .capacity()
            .saturating_add(self.inserted.capacity())
            .saturating_add(self.seen.capacity())
            .saturating_mul(size_of::<usize>().saturating_add(1))
    }
}

rune_core::tls::thread_local! {
    static RELEASE_SCRATCH: RefCell<ScratchSlot<ReleaseScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_release_scratch() {
    rest_slot(&RELEASE_SCRATCH);
}

fn trim_release_scratch() {
    trim_slot(&RELEASE_SCRATCH);
}

/// Checks out a cleared [`ReleaseScratch`] from TLS for [`super::release_kept_layouts`].
#[inline]
pub(super) fn take_release_scratch() -> ScratchGuard<ReleaseScratch> {
    take_slot(&RELEASE_SCRATCH, rest_release_scratch, trim_release_scratch)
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

/// Like [`has_non_plain_text_extra`], but permits `LiveText` so unchanged single-line
/// `LiveText` layouts carried across a rebuild are retained (wrapped `LiveText` remains
/// excluded by [`wrapped_plain_eligible`]).
#[inline]
fn has_uncarryable_text_extra(spec: &TextSpec) -> bool {
    spec.cold
        .get()
        .and_then(|c| c.rare.get())
        .and_then(|r| r.extra.get())
        .is_some_and(|e| {
            e.positioned.is_some() || e.text_path.is_some() || e.advance_in.is_some()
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
                    && e.ellipsis_el.is_none()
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
        || has_uncarryable_text_extra(spec)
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
