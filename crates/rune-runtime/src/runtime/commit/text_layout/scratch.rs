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
