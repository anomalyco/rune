//! Stage-2 width-dependent line breaker producing [`Rc<BrokenParagraph>`] over an immutable
//! [`Arc<ShapedParagraph>`] with zero run/cluster/glyph copies, a `48 B` `Copy` stack cursor,
//! and zero-allocation [`BrokenParagraph::rebreak_into`] reuse.

#![forbid(unsafe_code)]

pub mod align;
pub mod glyph_masks;
pub(crate) mod glyph_pool;
pub(crate) mod splice;
mod overlay;
mod step;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use super::bidi::reorder_visual;
use super::shaped::{LogicalItem, ShapedParagraph};
use super::spans::{SPAN_FLAG_VA_BOTTOM, SPAN_FLAG_VA_TOP};
use super::{Alignment, AlignmentOptions, BidiLevel, BreakReason, InlineBoxKind};

pub use align::{FitLine, TotalFitConfig};
pub(crate) use glyph_masks::InlineGlyphStorage;
pub use glyph_masks::{
    BrokenGlyph, BrokenRunMeta, LARGE_BROKEN_GLYPH_ID, MASK_COLOR, MASK_EMPTY, MASK_PLACED,
    MASK_UNKNOWN, MAX_INLINE_GLYPHS, MaskEpochStamp, PackedMask,
};

/// Compact `32 B` hot per-line record in [`BrokenParagraph::lines`] (with merged byte range).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineRecord {
    pub item_start: u32,
    pub item_len: u16,
    pub flags: u16,
    pub top: f32,
    pub baseline: f32,
    pub bottom: f32,
    pub advance: f32,
    pub byte_start: u32,
    pub byte_end: u32,
}

const _: () = assert!(std::mem::size_of::<LineRecord>() == 32);

const LF_REASON_MASK: u16 = 0b11;
const LF_HAS_EXTRA: u16 = 1 << 2;
const LF_EXTRA_SHIFT: u32 = 3;
const LF_EXTRA_SENTINEL: u16 = 0x1FFF;

impl LineRecord {
    #[inline]
    pub const fn new(item_start: u32, item_len: u16, reason: BreakReason, top: f32, baseline: f32, bottom: f32, advance: f32) -> Self {
        Self { item_start, item_len, flags: (reason as u16) & LF_REASON_MASK, top, baseline, bottom, advance, byte_start: 0, byte_end: 0 }
    }
    #[inline] pub const fn with_byte_range(mut self, byte_start: u32, byte_end: u32) -> Self {
        self.byte_start = byte_start; self.byte_end = byte_end; self
    }
    #[inline] pub const fn break_reason(self) -> BreakReason { BreakReason::from_bits((self.flags & LF_REASON_MASK) as u8) }
    #[inline] pub const fn has_extra(self) -> bool { (self.flags & LF_HAS_EXTRA) != 0 }
    #[inline]
    pub fn set_extra_index(&mut self, idx: usize) {
        let hint = if idx < LF_EXTRA_SENTINEL as usize { idx as u16 } else { LF_EXTRA_SENTINEL };
        self.flags = (self.flags & LF_REASON_MASK) | LF_HAS_EXTRA | (hint << LF_EXTRA_SHIFT);
    }
    #[inline]
    pub fn extra_pos(self, line_index: u32, extras: &[LineExtra]) -> Option<usize> {
        if !self.has_extra() { return None; }
        let hint = self.flags >> LF_EXTRA_SHIFT;
        if hint < LF_EXTRA_SENTINEL { Some(hint as usize) } else { extras.binary_search_by_key(&line_index, |e| e.line_index).ok() }
    }
}

/// Sparse `48 B` cold per-line record allocated only when non-default fields exist.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineExtra {
    pub line_index: u32,
    pub offset: f32,
    pub indent: f32,
    pub hanging_advance: f32,
    pub inline_min_coord: f32,
    pub inline_max_coord: f32,
    pub content_top: f32,
    pub content_bottom: f32,
    pub line_height: f32,
    pub justify_per_gap: f32,
    pub justify_end_cluster: u32,
    pub num_justify_gaps: u32,
}

const _: () = assert!(std::mem::size_of::<LineExtra>() == 48);

/// Compact `16 B` positioned visual item (post-UAX #9 L2 reorder) on a broken line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VisualItem {
    pub x: f32,
    pub advance: f32,
    /// Full 32-bit index into `glyph_slices` (`TextRun`) or `shaped.inline_boxes` (`InlineBox`).
    pub index: u32,
    pub kind_and_meta: u32,
}

const _: () = assert!(std::mem::size_of::<VisualItem>() == 16);

const VI_INLINE_BOX_BIT: u32 = 1 << 31;
const VI_LEVEL_SHIFT: u32 = 24;
const VI_LEVEL_MASK: u32 = 0x7F;
const VI_META_MASK: u32 = 0x00FF_FFFF;

impl VisualItem {
    #[inline]
    pub const fn text_run(x: f32, advance: f32, slice_index: u32, style_index: u32, bidi_level: BidiLevel) -> Self {
        Self { x, advance, index: slice_index, kind_and_meta: ((bidi_level.to_u8() as u32 & VI_LEVEL_MASK) << VI_LEVEL_SHIFT) | (style_index & VI_META_MASK) }
    }
    #[inline]
    pub const fn inline_box(x: f32, advance: f32, box_index: u32, span_id: u32, bidi_level: BidiLevel) -> Self {
        Self { x, advance, index: box_index, kind_and_meta: VI_INLINE_BOX_BIT | ((bidi_level.to_u8() as u32 & VI_LEVEL_MASK) << VI_LEVEL_SHIFT) | (span_id & VI_META_MASK) }
    }
    #[inline] pub const fn is_inline_box(self) -> bool { (self.kind_and_meta & VI_INLINE_BOX_BIT) != 0 }
    #[inline] pub const fn bidi_level(self) -> BidiLevel { BidiLevel::new(((self.kind_and_meta >> VI_LEVEL_SHIFT) & VI_LEVEL_MASK) as u8) }
}

/// Compact `12 B` cluster range slice into a [`ShapedRun`](super::ShapedRun).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphSliceRecord {
    pub run_index: u32,
    pub cluster_start: u32,
    pub cluster_end: u32,
}

const _: () = assert!(std::mem::size_of::<GlyphSliceRecord>() == 12);

/// `48 B` `Copy` stack cursor saved at soft-wrap and emergency-wrap opportunities (zero heap allocs).
#[derive(Clone, Copy, Debug, Default)]
pub struct BreakerCursor {
    pub item_idx: u32,
    pub cluster_idx: u32,
    pub x: f32,
    pub max_over: f32,
    pub max_under: f32,
    pub content_over: f32,
    pub content_under: f32,
    pub top_height: f32,
    pub bottom_height: f32,
    pub num_word_separators: u32,
    pub last_style_idx: u32,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<BreakerCursor>() == 48);

const BC_HAS_CONTENT: u32 = 1 << 0;
const BC_TEXT_WRAP: u32 = 1 << 1;
const BC_NO_BREAK_AFTER: u32 = 1 << 2;
const BC_AFTER_SPACE: u32 = 1 << 3;

impl BreakerCursor {
    fn reset_for_line(&mut self, shaped: &ShapedParagraph) {
        let root = shaped.span_metrics.first().copied().unwrap_or_default();
        self.x = 0.0;
        self.max_over = root.over;
        self.max_under = root.under;
        self.content_over = root.ascent;
        self.content_under = root.descent;
        self.top_height = 0.0;
        self.bottom_height = 0.0;
        self.num_word_separators = 0;
        self.last_style_idx = u32::MAX;
        self.flags = if shaped.span_text_wrap(0) { BC_TEXT_WRAP } else { 0 };
    }

    #[inline]
    fn add_span_box(&mut self, shaped: &ShapedParagraph, style_idx: u32) {
        let Some(&m) = shaped.span_metrics.get(style_idx as usize) else { return };
        let sf = shaped.span_flags.get(style_idx as usize).copied().unwrap_or(0);
        if (sf & SPAN_FLAG_VA_TOP) != 0 { self.top_height = self.top_height.max(m.over + m.under); }
        else if (sf & SPAN_FLAG_VA_BOTTOM) != 0 { self.bottom_height = self.bottom_height.max(m.over + m.under); }
        else {
            self.max_over = self.max_over.max(m.over + m.baseline_offset);
            self.max_under = self.max_under.max(m.under - m.baseline_offset);
            self.content_over = self.content_over.max(m.ascent + m.baseline_offset);
            self.content_under = self.content_under.max(m.descent - m.baseline_offset);
        }
    }

    #[inline] fn has_content(self) -> bool { (self.flags & BC_HAS_CONTENT) != 0 }
    #[inline] fn text_wrap(self) -> bool { (self.flags & BC_TEXT_WRAP) != 0 }
    #[inline] fn set_text_wrap(&mut self, v: bool) { if v { self.flags |= BC_TEXT_WRAP; } else { self.flags &= !BC_TEXT_WRAP; } }
    #[inline] fn no_break_after(self) -> bool { (self.flags & BC_NO_BREAK_AFTER) != 0 }
    #[inline] fn set_no_break_after(&mut self, v: bool) { if v { self.flags |= BC_NO_BREAK_AFTER; } else { self.flags &= !BC_NO_BREAK_AFTER; } }
    #[inline] fn after_space(self) -> bool { (self.flags & BC_AFTER_SPACE) != 0 }
    #[inline] fn set_after_space(&mut self, v: bool) { if v { self.flags |= BC_AFTER_SPACE; } else { self.flags &= !BC_AFTER_SPACE; } }
}

/// Parameters controlling Stage-2 line breaking and alignment.
#[derive(Clone, Copy, Debug)]
pub struct BreakParams<'a> {
    pub max_width: Option<f32>,
    pub alignment: Alignment,
    pub alignment_options: AlignmentOptions,
    pub y_frac: f64,
    pub line_gaps: &'a [(usize, f64)],
    pub line_boxes: &'a [(usize, usize, f32, f32)],
    pub first_indent: f32,
    pub hanging_indent: f32,
    pub wrap_anywhere: bool,
    pub wrap_trailing_spaces: bool,
    pub total_fit: Option<(&'a str, TotalFitConfig<'a>)>,
}

impl Default for BreakParams<'_> {
    fn default() -> Self {
        Self {
            max_width: None, alignment: Alignment::Start, alignment_options: AlignmentOptions::default(),
            y_frac: 0.0, line_gaps: &[], line_boxes: &[], first_indent: 0.0, hanging_indent: 0.0,
            wrap_anywhere: false, wrap_trailing_spaces: false, total_fit: None,
        }
    }
}

/// Per-line constraint returned by a caller-supplied callback during [`BrokenParagraph::rebreak_into_with`].
#[derive(Clone, Copy, Debug)]
pub struct LineConstraint {
    pub line_x: f32,
    pub break_max: f32,
    pub align_width: Option<f32>,
    pub indent: f32,
    pub char_cap: Option<u32>,
}

impl Default for LineConstraint {
    fn default() -> Self {
        Self {
            line_x: 0.0,
            break_max: f32::MAX,
            align_width: None,
            indent: 0.0,
            char_cap: None,
        }
    }
}

/// Reusable scratch buffer for Stage-2 breaking.
#[derive(Default)]
pub struct BreakerScratch {
    raw_items: Vec<PendingItem>,
    sub_slices: Vec<(u32, u32, u32)>,
    inline_bytes: Vec<u32>,
}

impl BreakerScratch {
    pub(super) fn clear_and_shrink(&mut self) {
        self.raw_items.clear();
        self.raw_items.shrink_to(0);
        self.sub_slices.clear();
        self.sub_slices.shrink_to(0);
        self.inline_bytes.clear();
        self.inline_bytes.shrink_to(0);
    }
}

#[derive(Clone, Copy)]
pub(super) enum PendingItem {
    Text { run_idx: u32, cluster_start: u32, cluster_end: u32, bidi_level: BidiLevel },
    Box { box_idx: u32, span_id: u32, bidi_level: BidiLevel, width: f32 },
}

/// Stage-2 broken paragraph sharing an immutable [`Arc<ShapedParagraph>`] with zero copies.
#[derive(Debug)]
pub struct BrokenParagraph {
    pub shaped: Arc<ShapedParagraph>,
    pub lines: Vec<LineRecord>,
    pub items: Vec<VisualItem>,
    pub glyph_slices: Vec<GlyphSliceRecord>,
    pub line_extras: Vec<LineExtra>,
    /// Lossless overflow table for lines with `>= u16::MAX` visual items `(line_idx, item_len)`.
    pub large_line_item_lens: Vec<(u32, u32)>,
    /// Lazily boxed inline glyph geometry, `Cell<PackedMask>` slots, and `Cell<MaskEpochStamp>` (`<= 32,768` glyphs).
    pub(crate) inline_glyphs: RefCell<Option<Box<InlineGlyphStorage>>>,
    /// Inline monotonic `LayoutId` (`0` when unstamped), replacing `LayoutIds` address hashing.
    pub(crate) layout_id: Cell<u64>,
    /// Stamped `shape_key` from `TextSystem::layouts` (`0` when unstamped or uncached).
    pub(crate) cache_shape_key: Cell<u64>,
    /// Stamped lookup key in `TextSystem::layouts` (`0` when unstamped or uncached).
    pub(crate) cache_key: Cell<u64>,
    pub width: f32,
    pub full_width: f32,
    pub height: f32,
    pub(crate) height_f64: f64,
    pub alignment: Alignment,
    /// `true` when built for `Keep::Secret` or `TextInput::redacted`; never pooled or parked.
    pub(crate) redacted: Cell<bool>,
    /// `true` when admission rejected inline glyph storage (`> MAX_INLINE_GLYPHS` or `> u16::MAX` runs).
    pub(crate) inline_glyphs_oversized: Cell<bool>,
    /// `true` when `text-box-trim` trimmed this paragraph's first/last line edges, so height
    /// queries skip the `style.line_px()` minimum floor.
    pub(crate) text_box_trimmed: bool,
    pub max_width: Option<f32>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<BrokenParagraph>() <= 200);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<BrokenParagraph>() <= 128);

impl Clone for BrokenParagraph {
    fn clone(&self) -> Self {
        Self {
            shaped: Arc::clone(&self.shaped),
            lines: self.lines.clone(),
            items: self.items.clone(),
            glyph_slices: self.glyph_slices.clone(),
            line_extras: self.line_extras.clone(),
            large_line_item_lens: self.large_line_item_lens.clone(),
            inline_glyphs: RefCell::new(self.inline_glyphs.borrow().clone()),
            // A cloned paragraph is a distinct instance; never inherit the source's LayoutId.
            layout_id: Cell::new(0),
            cache_shape_key: Cell::new(0),
            cache_key: Cell::new(0),
            width: self.width,
            full_width: self.full_width,
            height: self.height,
            height_f64: self.height_f64,
            alignment: self.alignment,
            redacted: Cell::new(self.redacted.get()),
            inline_glyphs_oversized: Cell::new(self.inline_glyphs_oversized.get()),
            text_box_trimmed: self.text_box_trimmed,
            max_width: self.max_width,
        }
    }
}

impl Default for BrokenParagraph {
    fn default() -> Self {
        Self::empty()
    }
}

impl Drop for BrokenParagraph {
    fn drop(&mut self) {
        glyph_pool::park_opt(self.inline_glyphs.get_mut().take(), self.redacted.get());
    }
}

impl BrokenParagraph {
    /// Re-breaks `shaped` directly into `self`, reusing all `Vec` capacities with zero heap
    /// allocations once warm.
    pub fn rebreak_into(
        &mut self,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
        scratch: &mut BreakerScratch,
    ) {
        self.rebreak_inner(shaped, params, scratch, None::<fn(usize, usize) -> LineConstraint>);
    }

    /// Re-breaks `shaped` directly into `self` with per-line constraints (for indented blocks,
    /// `LineLayout`, pretty wrapping, and multi-pass pill/span-box fixup).
    pub fn rebreak_into_with(
        &mut self,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
        scratch: &mut BreakerScratch,
        constraint_for: impl FnMut(usize, usize) -> LineConstraint,
    ) {
        self.rebreak_inner(shaped, params, scratch, Some(constraint_for));
    }

    fn rebreak_inner<F: FnMut(usize, usize) -> LineConstraint>(
        &mut self,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
        scratch: &mut BreakerScratch,
        constraint_for: Option<F>,
    ) {
        self.layout_id.set(0);
        self.cache_shape_key.set(0);
        self.cache_key.set(0);
        self.text_box_trimmed = false;
        self.shaped = shaped;
        self.lines.clear();
        self.items.clear();
        self.glyph_slices.clear();
        self.line_extras.clear();
        self.large_line_item_lens.clear();
        if self.lines.capacity() == 0 {
            let est_lines = params.max_width.filter(|&w| w > 1.0).map_or(1, |w| {
                let run_adv: f32 = self.shaped.runs.iter().map(|r| r.advance).sum();
                let box_adv: f32 = self.shaped.inline_boxes.iter()
                    .filter(|b| b.inline_box.kind != InlineBoxKind::OutOfFlow)
                    .map(|b| b.inline_box.width).sum();
                (((run_adv + box_adv) / w).ceil() as usize).clamp(1, self.shaped.clusters.len().max(1))
            });
            let extra = est_lines.saturating_sub(1)
                + self.shaped.runs.iter().filter(|r| r.has_multi_span()).count() * 2;
            self.lines.reserve_exact(est_lines);
            if self.items.capacity() == 0 { self.items.reserve_exact(self.shaped.logical_item_count() + extra); }
            if self.glyph_slices.capacity() == 0 { self.glyph_slices.reserve_exact(self.shaped.runs.len() + extra); }
        }
        step::break_into_vecs(
            &self.shaped, params, scratch, &mut self.lines,
            &mut self.items, &mut self.glyph_slices, &mut self.line_extras,
            &mut self.large_line_item_lens, &mut self.width, &mut self.full_width,
            &mut self.height_f64, constraint_for,
        );
        self.height = self.height_f64 as f32;
        self.alignment = params.alignment;
        self.max_width = params.max_width;
        self.invalidate_inline_glyphs();
    }
}

/// Breaks `shaped` into a fresh [`Rc<BrokenParagraph>`] without cloning Stage-1 arrays.
pub fn break_paragraph(
    shaped: Arc<ShapedParagraph>,
    params: &BreakParams<'_>,
    scratch: &mut BreakerScratch,
) -> Rc<BrokenParagraph> {
    let mut bp = BrokenParagraph::empty();
    bp.rebreak_into(shaped, params, scratch);
    Rc::new(bp)
}

#[inline]
fn intact_atom_boundaries(shaped: &ShapedParagraph, start: u32, end: u32) -> bool {
    !shaped.clusters[start as usize].is_ligature_cont()
        && shaped.clusters.get(end as usize).is_none_or(|c| !c.is_ligature_cont())
}

struct LineSink<'a> {
    shaped: &'a ShapedParagraph,
    lines: &'a mut Vec<LineRecord>,
    items: &'a mut Vec<VisualItem>,
    glyph_slices: &'a mut Vec<GlyphSliceRecord>,
    line_extras: &'a mut Vec<LineExtra>,
    large_line_item_lens: &'a mut Vec<(u32, u32)>,
    line_y: f64,
    height_f64: f64,
    gap_cursor: usize,
    line_gaps: &'a [(usize, f64)],
    isolate_cursor: align::IsolateCursor,
    overlay_cursor: usize,
    wrap_trailing_spaces: bool,
}

impl<'a> LineSink<'a> {
    #[allow(clippy::too_many_arguments)]
    fn commit(
        &mut self,
        cur: &mut BreakerCursor,
        start_item: &mut u32,
        start_cluster: &mut u32,
        reason: BreakReason,
        line_x: f32,
        line_max: f32,
        line_indent: f32,
        align_override: Option<f32>,
        scratch: &mut BreakerScratch,
    ) {
        scratch.raw_items.clear();
        let item_count = self.shaped.logical_item_count();
        let end_item = cur.item_idx.min(item_count as u32);
        let (mut lo_byte, mut hi_byte) = (u32::MAX, 0_u32);
        let mut ii = *start_item;
        while ii <= end_item && (ii as usize) < item_count {
            let item = self.shaped.logical_item(ii as usize);
            if ii == end_item && matches!(item, LogicalItem::InlineBox(_)) { break; }
            match item {
                LogicalItem::InlineBox(bi) => {
                    let sb = self.shaped.inline_boxes[bi as usize];
                    if sb.inline_box.kind != InlineBoxKind::OutOfFlow {
                        scratch.raw_items.push(PendingItem::Box { box_idx: bi, span_id: sb.span_id, bidi_level: sb.bidi_level, width: sb.inline_box.width });
                    }
                }
                LogicalItem::TextRun(ri) => {
                    let run = &self.shaped.runs[ri as usize];
                    let cs = if ii == *start_item { (*start_cluster).max(run.cluster_start) } else { run.cluster_start };
                    let ce = if ii == end_item { cur.cluster_idx.min(run.cluster_end) } else { run.cluster_end };
                    if cs < ce {
                        let first_b = self.shaped.clusters[cs as usize].byte_start;
                        let last_r = self.shaped.cluster_byte_range(ce as usize - 1);
                        lo_byte = lo_byte.min(first_b);
                        hi_byte = hi_byte.max(last_r.end as u32);
                        scratch.raw_items.push(PendingItem::Text { run_idx: ri, cluster_start: cs, cluster_end: ce, bidi_level: run.bidi_level });
                    }
                }
            }
            if ii == end_item { break; }
            ii += 1;
        }
        let has_text = lo_byte != u32::MAX;
        let is_last_commit = matches!(reason, BreakReason::None);
        let line_range = if !has_text {
            let anchor = self.lines.last().map_or(0, |l| l.byte_end);
            (anchor, anchor)
        } else {
            (lo_byte, hi_byte)
        };
        let para_level = self.shaped.paragraph_level_at_byte(line_range.0);

        // Apply line-local UAX #9 Rule L1 BEFORE hanging whitespace & L2 visual reorder.
        let needs_reorder = align::apply_line_l1(self.shaped, &mut scratch.raw_items, para_level, matches!(reason, BreakReason::Regular | BreakReason::Emergency), &mut self.isolate_cursor);

        let overflow = match reason {
            BreakReason::Regular | BreakReason::Emergency => f32::INFINITY,
            BreakReason::Explicit | BreakReason::None => cur.x - (line_max - line_indent),
        };
        let (mut hanging_adv, justify_end, hanging_gaps) =
            align::compute_hanging_whitespace(self.shaped, &scratch.raw_items, para_level, overflow);
        if self.wrap_trailing_spaces { hanging_adv = 0.0; }
        let num_justify_gaps = cur.num_word_separators.saturating_sub(hanging_gaps);

        if needs_reorder && scratch.raw_items.len() > 1 {
            reorder_visual(&mut scratch.raw_items, |it| match *it {
                PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => bidi_level,
            });
        }

        let vis_start = self.items.len() as u32;
        let shaped = self.shaped;
        let line_x_adv = cur.x;
        let can_reuse_line_x = match scratch.raw_items.as_slice() {
            [PendingItem::Text { cluster_start, cluster_end, .. }]
                if intact_atom_boundaries(shaped, *cluster_start, *cluster_end) =>
            {
                !matches!(reason, BreakReason::Explicit)
                    || ((line_x_adv != 0.0 || !line_x_adv.is_sign_negative()) && {
                        let last = shaped.clusters[*cluster_end as usize - 1];
                        !last.is_ligature_cont() && last.advance.to_bits() == 0
                    })
            }
            _ => false,
        };
        let text_adv = |reuse_x: bool, run_cs: u32, run_ce: u32, run_adv: f32, cs: u32, ce: u32| {
            let adv = if reuse_x {
                line_x_adv
            } else if cs == run_cs && ce == run_ce && intact_atom_boundaries(shaped, cs, ce) {
                run_adv
            } else {
                return align::slice_advance(shaped, cs as usize, ce as usize);
            };
            debug_assert_eq!(
                adv.to_bits(),
                align::slice_advance(shaped, cs as usize, ce as usize).to_bits()
            );
            adv
        };
        let mut vis_x = 0.0_f32;
        for &it in &scratch.raw_items {
            match it {
                PendingItem::Box { box_idx, span_id, bidi_level, width } => {
                    self.items.push(VisualItem::inline_box(vis_x, width, box_idx, span_id, bidi_level));
                    vis_x += width;
                }
                PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } => {
                    let run = &shaped.runs[run_idx as usize];
                    if !run.has_multi_span() || shaped.cluster_style_indices().is_empty() {
                        let adv = text_adv(
                            can_reuse_line_x, run.cluster_start, run.cluster_end, run.advance,
                            cluster_start, cluster_end,
                        );
                        let slice_idx = self.glyph_slices.len() as u32;
                        let style_idx = shaped.cluster_style_index(run_idx as usize, cluster_start as usize);
                        self.glyph_slices.push(GlyphSliceRecord { run_index: run_idx, cluster_start, cluster_end });
                        self.items.push(VisualItem::text_run(vis_x, adv, slice_idx, style_idx, bidi_level));
                        vis_x += adv;
                    } else {
                        // Split multi-style shaped run into one GlyphSliceRecord per contiguous style_index.
                        scratch.sub_slices.clear();
                        let mut s = cluster_start;
                        let mut cur_si = shaped.cluster_style_index(run_idx as usize, s as usize);
                        for c in (cluster_start + 1)..cluster_end {
                            let si = shaped.cluster_style_index(run_idx as usize, c as usize);
                            if si != cur_si {
                                scratch.sub_slices.push((s, c, cur_si));
                                s = c;
                                cur_si = si;
                            }
                        }
                        scratch.sub_slices.push((s, cluster_end, cur_si));
                        if bidi_level.is_rtl() {
                            scratch.sub_slices.reverse();
                        }
                        let reuse_sub_slice = can_reuse_line_x && scratch.sub_slices.len() == 1;
                        for &(ss, se, si) in &scratch.sub_slices {
                            let adv = text_adv(
                                reuse_sub_slice, run.cluster_start, run.cluster_end, run.advance,
                                ss, se,
                            );
                            let slice_idx = self.glyph_slices.len() as u32;
                            self.glyph_slices.push(GlyphSliceRecord { run_index: run_idx, cluster_start: ss, cluster_end: se });
                            self.items.push(VisualItem::text_run(vis_x, adv, slice_idx, si, bidi_level));
                            vis_x += adv;
                        }
                    }
                }
            }
        }
        if !self.shaped.runs.is_empty() && self.overlay_cursor < self.shaped.inline_boxes.len() {
            self.commit_overlays(cur, vis_start, vis_x, para_level, has_text, hi_byte, is_last_commit);
        }
        let line_idx = self.lines.len();
        let full_vis_len = self.items.len() as u32 - vis_start;
        let vis_len = if full_vis_len < u32::from(u16::MAX) {
            full_vis_len as u16
        } else {
            self.large_line_item_lens.push((line_idx as u32, full_vis_len));
            u16::MAX
        };

        let invisible = !cur.has_content() && full_vis_len > 0;
        let (mut over, mut under) = if invisible { (0.0, 0.0) } else { (cur.max_over, cur.max_under) };
        if cur.top_height > over + under { under += cur.top_height - (over + under); }
        if cur.bottom_height > over + under { over += cur.bottom_height - (over + under); }
        let line_height = if invisible { 0.0 } else { over + under };

        let top = if self.shaped.quantize { self.line_y.round() as f32 } else { self.line_y as f32 };
        let baseline = top + over;
        let bottom = if self.shaped.quantize { (baseline + under).round() } else { baseline + under };
        let content_top = baseline - if invisible { 0.0 } else { cur.content_over };
        let content_bottom = baseline + if invisible { 0.0 } else { cur.content_under };
        self.line_y += f64::from(line_height);
        self.height_f64 += f64::from(line_height);

        let mut rec = LineRecord::new(vis_start, vis_len, reason, top, baseline, bottom, cur.x)
            .with_byte_range(line_range.0, line_range.1);
        let inline_max = line_x + align_override.unwrap_or(line_max);
        let need_extra = line_x != 0.0 || line_indent != 0.0 || hanging_adv != 0.0 || num_justify_gaps != 0
            || align_override.is_some() || (content_top - top).abs() > 0.0
            || (content_bottom - bottom).abs() > 0.0 || (line_height - (bottom - top)).abs() > 0.0;
        if need_extra {
            if self.line_extras.capacity() == 0 {
                let rem = self.lines.capacity().saturating_sub(self.lines.len()).max(1);
                self.line_extras.reserve_exact(rem);
            }
            let extra_idx = self.line_extras.len();
            self.line_extras.push(LineExtra {
                line_index: line_idx as u32, offset: 0.0, indent: line_indent, hanging_advance: hanging_adv,
                inline_min_coord: line_x, inline_max_coord: inline_max, content_top, content_bottom,
                line_height, justify_per_gap: 0.0, justify_end_cluster: justify_end, num_justify_gaps,
            });
            rec.set_extra_index(extra_idx);
        }
        self.lines.push(rec);

        while self.gap_cursor < self.line_gaps.len() && self.line_gaps[self.gap_cursor].0 < line_idx {
            self.gap_cursor += 1;
        }
        if let Some(&(_, gap)) = self.line_gaps.get(self.gap_cursor).filter(|&&(li, _)| li == line_idx) {
            self.line_y += gap;
            self.height_f64 += gap;
        }
        *start_cluster = cur.cluster_idx;
        *start_item = cur.item_idx;
        cur.reset_for_line(self.shaped);
    }
}
