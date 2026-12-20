//! Reusable scratch buffers for Taffy leaf measurement in [`super::leaf_measure`].

use super::*;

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
        use crate::runtime::rest::{shrink_clear, shrink_map, shrink_set};
        self.min_content.clear();
        shrink_map(&mut self.min_content, 16);
        self.min_content_width.clear();
        shrink_map(&mut self.min_content_width, 16);
        shrink_clear(&mut self.prev_widths, 64);
        self.dropped_in_measure.clear();
        shrink_set(&mut self.dropped_in_measure, 16);
    }
}
