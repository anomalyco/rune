//! First-party `#![forbid(unsafe_code)]` two-stage text shaping and line-breaking engine.
//!
//! - **Stage 1 (`Arc<ShapedParagraph>`):** text analysis (UAX #9 bidi, UAX #29 graphemes,
//!   UAX #14 + Chromium line breaks, OS dictionary word runs), sweep-line span flattening,
//!   itemization, grapheme font fallback over [`crate::fonts::collection::FontCollection`],
//!   and `rune-font` / verified-ASCII shaping into immutable, `Send + Sync` flat arrays.
//! - **Stage 2 (`Rc<BrokenParagraph>`):** width-dependent greedy or `rune-justify` total-fit
//!   line breaking with a 48-byte `Copy` stack cursor, UAX #9 L2 visual reordering, alignment,
//!   and fractional vertical line quantization — sharing `Arc<ShapedParagraph>` with zero
//!   copies across width changes.

#![forbid(unsafe_code)]

pub mod analyze;
pub mod ascii_table;
pub mod bidi;
pub mod break_table;
pub mod breaker;
pub(crate) mod incremental;
pub mod shaped;
pub mod shaper;
pub mod spans;
pub mod unicode;
pub mod views;

#[cfg(test)]
mod tests;

use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use crate::fonts::collection::{FamilyId, FontCollection};

pub use analyze::{Analysis, Analyzer, LineBreakConfig, LineBreakStrictness, WordBreakMode};
pub use breaker::{
    BreakParams, BrokenGlyph, BrokenParagraph, BrokenRunMeta, LineConstraint, MaskEpochStamp,
    PackedMask, TotalFitConfig,
};
pub use rune_core::Affinity;
pub use views::{
    ClusterView, GlyphRunView, InlineBoxView, LineMetrics, LineView, PositionedItem, RunView,
    VisualClusterItem,
};
pub use shaped::{
    Glyph, LogicalItem, ShapedCluster, ShapedFace, ShapedInlineBox, ShapedParagraph, ShapedRare,
    ShapedRun,
};
pub use shaper::Shaper;
pub use spans::{SpanInput, SpanStyleMetrics, StyleRun};
pub use unicode::Whitespace;

pub use rune_text_types::engine_types::*;

/// Counts adjacent `BidiLevel` transitions via borrow-free 8-byte SWAR (zero `unsafe`).
#[inline]
pub(super) fn count_level_transitions(levels: &[BidiLevel]) -> usize {
    if levels.len() <= 1 {
        return 0;
    }
    const LO7F: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    const HI: u64 = 0x8080_8080_8080_8080;
    let mut count = 0_usize;
    let mut prev = levels[0].to_u8();
    let mut chunks = levels[1..].chunks_exact(8);
    for c in &mut chunks {
        let cur = u64::from_le_bytes([
            c[0].to_u8(),
            c[1].to_u8(),
            c[2].to_u8(),
            c[3].to_u8(),
            c[4].to_u8(),
            c[5].to_u8(),
            c[6].to_u8(),
            c[7].to_u8(),
        ]);
        let diff = cur ^ ((cur << 8) | u64::from(prev));
        let nz = ((diff & LO7F) + LO7F) | diff;
        count += (nz & HI).count_ones() as usize;
        prev = c[7].to_u8();
    }
    for &lvl in chunks.remainder() {
        let b = lvl.to_u8();
        count += usize::from(b != prev);
        prev = b;
    }
    count
}

/// Counts distinct active `font_query` and `(font_query, font_size, variations)` entries (capped at 8).
#[inline]
fn estimate_face_and_metric_counts(flattened: &spans::FlattenedSpans<'_, '_>) -> (usize, usize) {
    let (mut faces, mut metrics, mut seen_len) = (0_usize, 0_usize, 0_usize);
    let mut seen = [0_usize; 8];
    for run in flattened.runs {
        if run.char_range.is_empty() {
            continue;
        }
        let si = run.style_index as usize;
        if seen[..seen_len].contains(&si) {
            continue;
        }
        let style = &flattened.styles[si];
        let (mut same_face, mut same_metrics) = (false, false);
        for &psi in &seen[..seen_len] {
            let ps = &flattened.styles[psi];
            if ps.same_font_query_as(style) {
                same_face = true;
                if ps.font_size.to_bits() == style.font_size.to_bits()
                    && ps.variations == style.variations
                {
                    same_metrics = true;
                    break;
                }
            }
        }
        if !same_face {
            faces += 1;
        }
        if !same_metrics {
            metrics += 1;
            if seen_len < seen.len() {
                seen[seen_len] = si;
                seen_len += 1;
            } else {
                break;
            }
        }
    }
    (faces.min(8), metrics.min(8))
}

/// Scaled metrics matching the synthetic `"Rune Platform"` face (`platform_face::font`) without
/// parsing SFNT tables via `rune_font` (Inter-derived metrics at 16,384 UPEM).
#[inline]
pub(crate) fn platform_font_metrics(font_size: f32) -> FontMetrics {
    let s = font_size * (1.0 / 16384.0);
    FontMetrics {
        ascent: 15872.0 * s,
        descent: 3968.0 * s,
        leading: 0.0,
        underline_offset: -1638.0 * s,
        underline_size: 819.0 * s,
        strikethrough_offset: 4096.0 * s,
        strikethrough_size: 819.0 * s,
        cap_height: Some(11469.0 * s),
        x_height: Some(8192.0 * s),
    }
}

/// Extracts scaled metrics from `rune_font::ScaledMetrics` matching HarfBuzz / Parley defaults.
pub(crate) fn font_metrics_from_scaled(metrics: &rune_font::ScaledMetrics, font_size: f32) -> FontMetrics {
    let fallback_size = font_size / 18.0;
    let (underline_offset, underline_size) = metrics
        .underline
        .map_or((-fallback_size, fallback_size), |u| (u.offset, u.thickness));
    let (strikethrough_offset, strikethrough_size) = metrics
        .strikeout
        .map_or((metrics.ascent / 2.0, fallback_size), |s| (s.offset, s.thickness));
    FontMetrics {
        ascent: metrics.ascent,
        descent: -metrics.descent,
        leading: metrics.leading,
        underline_offset,
        underline_size,
        strikethrough_offset,
        strikethrough_size,
        cap_height: metrics.cap_height,
        x_height: metrics.x_height,
    }
}

impl rune_text_types::EditParagraph for BrokenParagraph {
    #[inline]
    fn is_rtl(&self) -> bool {
        BrokenParagraph::is_rtl(self)
    }

    #[inline]
    fn has_rtl_runs(&self) -> bool {
        self.shaped().runs.iter().any(|r| r.bidi_level.is_rtl())
    }

    #[inline]
    fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        crate::layout::cursor::Cursor::from_byte_index(self, at, side).geometry(self, size)
    }

    #[inline]
    fn move_line(&self, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        crate::layout::cursor::move_line(self, byte, down, goal)
    }

    #[inline]
    fn line_edge_with_affinity(&self, byte: usize, side: Affinity, end: bool) -> (usize, Affinity) {
        crate::layout::cursor::line_edge_with_affinity(self, byte, side, end)
    }

    #[inline]
    fn visual_step(
        &self,
        at: usize,
        side: Affinity,
        right: bool,
        word: bool,
    ) -> Option<(usize, Affinity)> {
        crate::layout::cursor::visual_step(self, at, side, right, word)
    }

    #[inline]
    fn space_ahead(&self, at: usize, side: Affinity, right: bool) -> bool {
        crate::layout::cursor::space_ahead(self, at, side, right)
    }
}

impl crate::fonts::shaped_runs::ShapedLayoutRuns for BrokenParagraph {
    fn for_each_visible_run(
        &self,
        mut f: impl FnMut(std::ops::Range<usize>, f32, &crate::fonts::blob::FontBlob, u32) -> std::ops::ControlFlow<()>,
    ) {
        for line in self.lines() {
            for run in line.runs() {
                let font_size = run.font_size();
                if rune_text_types::is_hidden_size(font_size) {
                    continue;
                }
                let font = run.font();
                if f(run.text_range(), font_size, &font.blob, font.index).is_break() {
                    return;
                }
            }
        }
    }

    fn for_each_nonempty_run(
        &self,
        mut f: impl FnMut(std::ops::Range<usize>, &crate::fonts::blob::FontBlob, u32) -> std::ops::ControlFlow<()>,
    ) {
        for line in self.lines() {
            for run in line.runs() {
                let range = run.text_range();
                if range.is_empty() {
                    continue;
                }
                let font = run.font();
                if f(range, &font.blob, font.index).is_break() {
                    return;
                }
            }
        }
    }

    fn for_each_uncovered_range(
        &self,
        is_platform_blob: fn(u64) -> bool,
        mut f: impl FnMut(std::ops::Range<usize>) -> std::ops::ControlFlow<()>,
    ) {
        for line in self.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else {
                    continue;
                };
                let run = gr.run();
                if rune_text_types::is_hidden_size(run.font_size()) {
                    continue;
                }
                if is_platform_blob(run.font().blob.id()) {
                    if f(run.text_range()).is_break() {
                        return;
                    }
                } else if gr.glyphs().any(|g| g.id == 0) {
                    for cluster in run.visual_clusters() {
                        if !cluster.glyphs().any(|g| g.id == 0) {
                            continue;
                        }
                        if f(cluster.text_range()).is_break() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// Stack-inline resolved family stack (up to 8 [`FamilyId`]s inline with zero heap allocation).
#[derive(Clone, Debug)]
pub enum FamilyStack {
    Inline { items: [FamilyId; 8], len: u8, explicit_len: u8 },
    Heap { items: Vec<FamilyId>, explicit_len: u32 },
    Shared { items: Arc<[FamilyId]>, explicit_len: u32 },
}

const _: () = assert!(std::mem::size_of::<FamilyStack>() <= 40);

impl PartialEq for FamilyStack {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if self.explicit_len() != other.explicit_len() {
            return false;
        }
        let (a, b) = (self.as_slice(), other.as_slice());
        a.len() == b.len() && (std::ptr::eq(a.as_ptr(), b.as_ptr()) || a == b)
    }
}

impl Eq for FamilyStack {}

impl Hash for FamilyStack {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
        self.explicit_len().hash(state);
    }
}

impl Default for FamilyStack {
    fn default() -> Self {
        Self::Inline { items: [FamilyId::new(0); 8], len: 0, explicit_len: 0 }
    }
}

impl FamilyStack {
    #[inline]
    pub const fn new() -> Self {
        Self::Inline { items: [FamilyId::new(0); 8], len: 0, explicit_len: 0 }
    }

    pub fn from_slice(ids: &[FamilyId]) -> Self {
        if ids.len() <= 8 {
            let mut items = [FamilyId::new(0); 8];
            items[..ids.len()].copy_from_slice(ids);
            Self::Inline { items, len: ids.len() as u8, explicit_len: ids.len() as u8 }
        } else {
            let explicit_len = u32::try_from(ids.len()).unwrap_or(u32::MAX);
            Self::Heap { items: ids.to_vec(), explicit_len }
        }
    }

    pub fn push(&mut self, id: FamilyId) {
        match self {
            Self::Inline { items, len, explicit_len } if (*len as usize) < 8 => {
                let all_explicit = *explicit_len == *len;
                items[*len as usize] = id;
                *len += 1;
                if all_explicit {
                    *explicit_len = *len;
                }
            }
            Self::Inline { items, len, explicit_len } => {
                let all_explicit = *explicit_len == *len;
                let mut vec = Vec::with_capacity(16);
                vec.extend_from_slice(&items[..*len as usize]);
                vec.push(id);
                let next = if all_explicit { vec.len() } else { usize::from(*explicit_len) };
                *self = Self::Heap { items: vec, explicit_len: u32::try_from(next).unwrap_or(u32::MAX) };
            }
            Self::Heap { items, explicit_len } => {
                let all_explicit = (*explicit_len as usize) == items.len();
                items.push(id);
                if all_explicit {
                    *explicit_len = u32::try_from(items.len()).unwrap_or(u32::MAX);
                }
            }
            Self::Shared { items, explicit_len } => {
                let all_explicit = (*explicit_len as usize) == items.len();
                let mut vec = Vec::with_capacity(items.len() + 1);
                vec.extend_from_slice(items);
                vec.push(id);
                let next = if all_explicit { vec.len() } else { *explicit_len as usize };
                *self = Self::Heap { items: vec, explicit_len: u32::try_from(next).unwrap_or(u32::MAX) };
            }
        }
    }

    /// Converts an owned spilled `Heap` stack into a cheaply-cloneable `Shared` `Arc<[FamilyId]>`.
    #[inline]
    pub(crate) fn into_shared(self) -> Self {
        match self {
            Self::Heap { items, explicit_len } => Self::Shared { items: Arc::from(items), explicit_len },
            other => other,
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[FamilyId] {
        match self {
            Self::Inline { items, len, .. } => &items[..*len as usize],
            Self::Heap { items, .. } => items.as_slice(),
            Self::Shared { items, .. } => items.as_ref(),
        }
    }

    /// Number of leading resolved family IDs explicitly requested (ahead of appended symbol, math,
    /// on-demand, and platform fallback tails).
    #[inline]
    pub fn explicit_len(&self) -> usize {
        match self {
            Self::Inline { explicit_len, .. } => usize::from(*explicit_len),
            Self::Heap { items, explicit_len } => (*explicit_len as usize).min(items.len()),
            Self::Shared { items, explicit_len } => (*explicit_len as usize).min(items.len()),
        }
    }

    /// Marks the first `explicit` resolved family IDs (clamped to `self.len()`) as explicit.
    #[inline]
    pub fn set_explicit_len(&mut self, explicit: usize) {
        match self {
            Self::Inline { len, explicit_len, .. } => {
                *explicit_len = explicit.min(usize::from(*len)) as u8;
            }
            Self::Heap { items, explicit_len } => {
                *explicit_len = u32::try_from(explicit.min(items.len())).unwrap_or(u32::MAX);
            }
            Self::Shared { items, explicit_len } => {
                *explicit_len = u32::try_from(explicit.min(items.len())).unwrap_or(u32::MAX);
            }
        }
    }
}

impl Deref for FamilyStack {
    type Target = [FamilyId];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl FromIterator<FamilyId> for FamilyStack {
    fn from_iter<T: IntoIterator<Item = FamilyId>>(iter: T) -> Self {
        let mut stack = Self::new();
        for id in iter {
            stack.push(id);
        }
        stack
    }
}

/// Explicit analysis mode flags (no thread-local state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnalysisMode {
    /// Bypass UAX #9 bidi reordering and keep every character at level 0 (strict byte-order LTR).
    pub byte_order_ltr: bool,
    /// Skip word/line/dictionary segmentation for non-wrapping single-line displays while
    /// preserving grapheme boundaries and bidi levels.
    pub no_wrap: bool,
}

/// Reusable scratch buffers for Stage-1 shaping and Stage-2 line breaking.
#[derive(Default)]
pub struct EngineScratch {
    pub analyzer: Analyzer,
    pub analysis: Analysis,
    pub shaper: Shaper,
    pub span_scratch: spans::SpanScratch,
    pub breaker_scratch: breaker::BreakerScratch,
    shape_passes: usize,
}

impl EngineScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of Stage-1 shaping passes executed on this scratch instance.
    #[doc(hidden)]
    #[inline]
    pub const fn shape_passes(&self) -> usize {
        self.shape_passes
    }

    /// Runs Stage-1 text analysis into [`Self::analysis`] so repeated shaping passes over the same
    /// `text` can reuse bidi, grapheme, word, and line-break boundaries without re-analyzing.
    pub fn analyze_paragraph(
        &mut self,
        text: &str,
        no_wrap_ranges: &[(usize, usize)],
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
    ) {
        self.analyzer.analyze(
            text,
            base_direction,
            mode,
            line_break,
            no_wrap_ranges,
            &mut self.analysis,
        );
    }

    /// Shapes `text` into an immutable [`Arc<ShapedParagraph>`] reusing [`Self::analysis`] from a
    /// prior [`Self::analyze_paragraph`] call for the same `text`.
    #[allow(clippy::too_many_arguments)]
    pub fn shape_analyzed_paragraph(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        quantize: bool,
        collection: &FontCollection,
    ) -> Arc<ShapedParagraph> {
        self.shape_analyzed_paragraph_with_recycled(
            text,
            default_span,
            override_spans,
            inline_boxes,
            quantize,
            collection,
            None,
        )
    }

    /// Like [`Self::shape_analyzed_paragraph`], reusing a uniquely-owned pooled
    /// [`Arc<ShapedParagraph>`] and its backing `Vec` capacities when provided.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shape_analyzed_paragraph_with_recycled(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        quantize: bool,
        collection: &FontCollection,
        recycled: Option<Arc<ShapedParagraph>>,
    ) -> Arc<ShapedParagraph> {
        self.shape_passes = self.shape_passes.saturating_add(1);
        debug_assert_eq!(
            self.analysis.analyzed_text_len(),
            Some(text.len()),
            "shape_analyzed_paragraph requires analyze_paragraph for the same text",
        );
        let char_count = self.analysis.char_len();
        let (mut flattened, lazy_styles) = spans::flatten_spans_analyzed_lazy(
            text,
            char_count,
            default_span,
            override_spans,
            &mut self.span_scratch,
        );
        debug_assert!(
            flattened.char_style_indices.is_empty()
                || char_count == flattened.char_style_indices.len(),
            "analysis char count must match flattened text char count",
        );
        let (mut builder, recycled_arc, recycled_boxes, recycled_items) =
            shaped::ShapedParagraphBuilder::from_recycled(
                text.len() as u32,
                self.analysis.paragraph_level(),
                quantize,
                recycled,
            );
        if !self.analysis.para_byte_levels.is_empty() {
            builder.para_base_levels.clone_from(&self.analysis.para_byte_levels);
        }
        if !text.is_empty() {
            if recycled_arc.is_none() {
                builder.clusters.reserve_exact(char_count);
                if !flattened.char_style_indices.is_empty() || lazy_styles.is_some() {
                    builder.expected_clusters = char_count as u32;
                }
                let levels = self.analysis.bidi_levels();
                let est_runs = if !flattened.has_multiple_styles
                    && levels.is_empty()
                    && inline_boxes.is_empty()
                {
                    usize::from(flattened.runs.first().is_some_and(|r| !r.char_range.is_empty()))
                } else {
                    let mut n = 0_usize;
                    let mut prev: Option<(u32, &SpanInput<'_>, BidiLevel)> = None;
                    for run in flattened.runs {
                        if run.char_range.is_empty() {
                            continue;
                        }
                        let style = &flattened.styles[run.style_index as usize];
                        let (first_lvl, last_lvl) = if levels.len() >= run.char_range.end {
                            let run_levels = &levels[run.char_range.clone()];
                            n += count_level_transitions(run_levels);
                            (run_levels[0], run_levels[run_levels.len() - 1])
                        } else {
                            let lvl = self.analysis.paragraph_level();
                            (lvl, lvl)
                        };
                        if prev.is_none_or(|(psi, ps, pl)| {
                            pl != first_lvl
                                || (psi != run.style_index
                                    && (!ps.same_shaping_as(style) || !ps.same_font_query_as(style)))
                        }) {
                            n += 1;
                        }
                        prev = Some((run.style_index, style, last_lvl));
                    }
                    n + inline_boxes
                        .iter()
                        .filter(|b| !b.is_transparent_overlay() && b.index > 0 && b.index < text.len())
                        .count()
                };
                builder.runs.reserve_exact(est_runs);
                builder.run_style_indices.reserve_exact(est_runs);
                if self.analysis.l1_count > 0 {
                    builder.l1_resettable_clusters.reserve_exact(self.analysis.l1_count as usize);
                }
                if self.analysis.isolate_count > 0 {
                    builder.isolate_events.reserve_exact(self.analysis.isolate_count as usize);
                }
                if !flattened.has_multiple_styles {
                    builder.faces.reserve_exact(1);
                    builder.font_metrics.reserve_exact(1);
                } else {
                    let (est_faces, est_metrics) = estimate_face_and_metric_counts(&flattened);
                    if est_faces > 0 {
                        builder.faces.reserve_exact(est_faces);
                    }
                    if est_metrics > 0 {
                        builder.font_metrics.reserve_exact(est_metrics);
                    }
                }
            }
            self.shaper.shape_into_mut(
                text,
                &mut self.analysis,
                &mut flattened,
                lazy_styles,
                inline_boxes,
                collection,
                &mut builder,
            );
        }
        spans::finalize_span_metrics_cached(
            &flattened,
            collection,
            &mut builder,
            quantize,
            Some(self.shaper.first_face_cache_mut()),
        );
        builder.finish_with_graphemes_into(
            text,
            self.analysis.char_info(),
            inline_boxes,
            recycled_arc,
            recycled_boxes,
            recycled_items,
        )
    }

    /// Runs Stage 1: analyze + flatten spans + shape into an immutable [`Arc<ShapedParagraph>`].
    #[allow(clippy::too_many_arguments)]
    pub fn shape_paragraph(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        no_wrap_ranges: &[(usize, usize)],
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
        quantize: bool,
        collection: &FontCollection,
    ) -> Arc<ShapedParagraph> {
        self.shape_paragraph_with_recycled(
            text,
            default_span,
            override_spans,
            inline_boxes,
            no_wrap_ranges,
            base_direction,
            mode,
            line_break,
            quantize,
            collection,
            None,
        )
    }

    /// Like [`Self::shape_paragraph`], reusing a uniquely-owned pooled
    /// [`Arc<ShapedParagraph>`] and its backing `Vec` capacities when provided.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shape_paragraph_with_recycled(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        no_wrap_ranges: &[(usize, usize)],
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
        quantize: bool,
        collection: &FontCollection,
        recycled: Option<Arc<ShapedParagraph>>,
    ) -> Arc<ShapedParagraph> {
        self.analyze_paragraph(text, no_wrap_ranges, base_direction, mode, line_break);
        self.shape_analyzed_paragraph_with_recycled(
            text,
            default_span,
            override_spans,
            inline_boxes,
            quantize,
            collection,
            recycled,
        )
    }

    /// Runs Stage-1 incremental windowed analysis, shaping, guard-collar verification, and
    /// lossless 21-field `ShapedParagraph` splice. Returns `None` on any fail-closed fallback.
    pub(crate) fn try_shape_incremental(
        &mut self,
        collection: &FontCollection,
        params: &incremental::IncrementalShapeParams<'_>,
    ) -> Option<incremental::IncrementalShapeOutcome> {
        let out = incremental::try_shape_incremental(
            &mut self.analyzer,
            &mut self.analysis,
            &mut self.shaper,
            collection,
            params,
        )?;
        self.shape_passes = self.shape_passes.saturating_add(1);
        Some(out)
    }

    /// Runs Stage 2: break `shaped` into lines without cloning run/cluster/glyph arrays.
    pub fn break_paragraph(
        &mut self,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
    ) -> Rc<BrokenParagraph> {
        breaker::break_paragraph(shaped, params, &mut self.breaker_scratch)
    }

    /// Re-breaks `shaped` directly into an existing `BrokenParagraph`, reusing all `Vec`
    /// capacities with zero heap allocations once warm.
    pub fn rebreak_into(
        &mut self,
        target: &mut BrokenParagraph,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
    ) {
        target.rebreak_into(shaped, params, &mut self.breaker_scratch);
    }

    /// Re-breaks `shaped` into `target` with a caller-supplied per-line constraint callback
    /// (for indented blocks, `LineLayout`, pretty caps, and multi-pass pill fixup).
    pub fn rebreak_into_with(
        &mut self,
        target: &mut BrokenParagraph,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
        constraint_for: impl FnMut(usize, usize) -> LineConstraint,
    ) {
        target.rebreak_into_with(shaped, params, &mut self.breaker_scratch, constraint_for);
    }

    /// Enables or disables reusable ASCII edit headroom and segmented dirty-span retention
    /// (disabled for throwaway `Keep::Secret` scratch so secret paragraphs retain `0 B` extra).
    #[inline]
    pub(crate) fn set_ascii_edit_reuse_enabled(&mut self, enabled: bool) {
        self.analyzer.set_edit_headroom_enabled(enabled);
        self.shaper.set_ascii_segment_reuse_enabled(enabled);
    }

    /// Releases cached shaper plans/tables and trims scratch buffers during idle rest.
    pub fn clear_caches(&mut self) {
        self.shaper.clear_caches();
        self.analysis.clear();
        self.analysis.info.shrink_to(0);
        self.analysis.fast_flags.shrink_to(0);
        self.analysis.levels.shrink_to(0);
        self.analysis.para_levels.shrink_to(0);
        self.analysis.para_byte_levels.shrink_to(0);
        self.span_scratch.clear_and_shrink();
        self.breaker_scratch.clear_and_shrink();
    }
}
