//! Stage-2 width-dependent line breaker producing [`Rc<BrokenParagraph>`] over an immutable
//! [`Arc<ShapedParagraph>`] with zero run/cluster/glyph copies, a `48 B` `Copy` stack cursor,
//! and zero-allocation [`BrokenParagraph::rebreak_into`] reuse.

#![forbid(unsafe_code)]

pub mod align;
pub mod glyph_masks;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use super::bidi::reorder_visual;
use super::shaped::{LogicalItem, ShapedParagraph};
use super::spans::{SPAN_FLAG_VA_BOTTOM, SPAN_FLAG_VA_TOP};
use super::unicode::Whitespace;
use super::{Alignment, AlignmentOptions, BidiLevel, BreakReason, InlineBoxKind};

pub use align::{FitLine, TotalFitConfig};
pub use glyph_masks::{
    BrokenGlyph, BrokenRunMeta, LARGE_BROKEN_GLYPH_ID, MASK_COLOR, MASK_EMPTY, MASK_PLACED,
    MASK_UNKNOWN, MAX_INLINE_GLYPHS, MaskEpochStamp, PackedMask,
};

/// Compact `24 B` hot per-line record in [`BrokenParagraph::lines`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineRecord {
    pub item_start: u32,
    pub item_len: u16,
    pub flags: u16,
    pub top: f32,
    pub baseline: f32,
    pub bottom: f32,
    pub advance: f32,
}

const _: () = assert!(std::mem::size_of::<LineRecord>() == 24);

const LF_REASON_MASK: u16 = 0b11;
const LF_HAS_EXTRA: u16 = 1 << 2;
const LF_EXTRA_SHIFT: u32 = 3;
const LF_EXTRA_SENTINEL: u16 = 0x1FFF;

impl LineRecord {
    #[inline]
    pub const fn new(item_start: u32, item_len: u16, reason: BreakReason, top: f32, baseline: f32, bottom: f32, advance: f32) -> Self {
        Self { item_start, item_len, flags: (reason as u16) & LF_REASON_MASK, top, baseline, bottom, advance }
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
    pub total_fit: Option<(&'a str, TotalFitConfig<'a>)>,
}

impl Default for BreakParams<'_> {
    fn default() -> Self {
        Self {
            max_width: None, alignment: Alignment::Start, alignment_options: AlignmentOptions::default(),
            y_frac: 0.0, line_gaps: &[], line_boxes: &[], first_indent: 0.0, hanging_indent: 0.0,
            wrap_anywhere: false, total_fit: None,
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
    /// Per-line `(byte_start, byte_end)` parallel to `lines` for `O(1)` range & `O(log L)` `line_at_byte`.
    pub line_byte_ranges: Vec<(u32, u32)>,
    pub items: Vec<VisualItem>,
    pub glyph_slices: Vec<GlyphSliceRecord>,
    pub line_extras: Vec<LineExtra>,
    /// Lossless overflow table for lines with `>= u16::MAX` visual items `(line_idx, item_len)`.
    pub large_line_item_lens: Vec<(u32, u32)>,
    /// Per-line `(glyph_start, glyph_end)` ranges into `broken_glyphs` / `glyph_masks`.
    pub line_glyph_ranges: Vec<(u32, u32)>,
    /// Per-run emission metadata (`16 B` each, referencing `shaped.runs` directly).
    pub broken_runs: Vec<BrokenRunMeta>,
    /// Inline `16 B` glyph pen records populated during `rebreak_inner` (`<= 32,768` glyphs).
    pub broken_glyphs: Vec<BrokenGlyph>,
    /// Inline `8 B` `Cell<PackedMask>` atlas-mask slots 1:1 with `broken_glyphs`.
    pub glyph_masks: Vec<Cell<PackedMask>>,
    /// Sparse `(glyph_idx, full_id)` overflow table for glyph IDs `>= u16::MAX`.
    pub large_broken_glyph_ids: Vec<(u32, u32)>,
    /// `104 B` `Cell<MaskEpochStamp>` validating `glyph_masks` across owner/atlas/color/scale changes.
    pub mask_stamp: Cell<MaskEpochStamp>,
    /// Inline monotonic `LayoutId` (`0` when unstamped), replacing `LayoutIds` address hashing.
    pub(crate) layout_id: Cell<u64>,
    pub width: f32,
    pub full_width: f32,
    pub height: f32,
    pub alignment: Alignment,
    pub max_width: Option<f32>,
}

impl Clone for BrokenParagraph {
    fn clone(&self) -> Self {
        Self {
            shaped: Arc::clone(&self.shaped),
            lines: self.lines.clone(),
            line_byte_ranges: self.line_byte_ranges.clone(),
            items: self.items.clone(),
            glyph_slices: self.glyph_slices.clone(),
            line_extras: self.line_extras.clone(),
            large_line_item_lens: self.large_line_item_lens.clone(),
            line_glyph_ranges: self.line_glyph_ranges.clone(),
            broken_runs: self.broken_runs.clone(),
            broken_glyphs: self.broken_glyphs.clone(),
            glyph_masks: self.glyph_masks.clone(),
            large_broken_glyph_ids: self.large_broken_glyph_ids.clone(),
            mask_stamp: Cell::new(self.mask_stamp.get()),
            // A cloned paragraph is a distinct instance; never inherit the source's LayoutId.
            layout_id: Cell::new(0),
            width: self.width,
            full_width: self.full_width,
            height: self.height,
            alignment: self.alignment,
            max_width: self.max_width,
        }
    }
}

impl Default for BrokenParagraph {
    fn default() -> Self {
        Self::empty()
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
        self.shaped = shaped;
        self.lines.clear();
        self.line_byte_ranges.clear();
        self.items.clear();
        self.glyph_slices.clear();
        self.line_extras.clear();
        self.large_line_item_lens.clear();
        break_into_vecs(
            &self.shaped, params, scratch, &mut self.lines, &mut self.line_byte_ranges,
            &mut self.items, &mut self.glyph_slices, &mut self.line_extras,
            &mut self.large_line_item_lens, &mut self.width, &mut self.full_width,
            &mut self.height, constraint_for,
        );
        self.alignment = params.alignment;
        self.max_width = params.max_width;
        self.populate_inline_glyphs(&mut scratch.inline_bytes);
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
    line_byte_ranges: &'a mut Vec<(u32, u32)>,
    items: &'a mut Vec<VisualItem>,
    glyph_slices: &'a mut Vec<GlyphSliceRecord>,
    line_extras: &'a mut Vec<LineExtra>,
    large_line_item_lens: &'a mut Vec<(u32, u32)>,
    line_y: f64,
    gap_cursor: usize,
    line_gaps: &'a [(usize, f64)],
    isolate_cursor: align::IsolateCursor,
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
        let end_item = cur.item_idx.min(self.shaped.logical_items.len() as u32);
        let (mut lo_byte, mut hi_byte) = (u32::MAX, 0_u32);
        let mut ii = *start_item;
        while ii <= end_item && (ii as usize) < self.shaped.logical_items.len() {
            if ii == end_item && matches!(self.shaped.logical_items[ii as usize], LogicalItem::InlineBox(_)) { break; }
            match self.shaped.logical_items[ii as usize] {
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
        let line_range = if lo_byte == u32::MAX { (self.shaped.text_len, self.shaped.text_len) } else { (lo_byte, hi_byte) };
        let para_level = self.shaped.paragraph_level_at_byte(line_range.0);

        // Apply line-local UAX #9 Rule L1 BEFORE hanging whitespace & L2 visual reorder.
        let needs_reorder = align::apply_line_l1(self.shaped, &mut scratch.raw_items, para_level, matches!(reason, BreakReason::Regular | BreakReason::Emergency), &mut self.isolate_cursor);

        let overflow = match reason {
            BreakReason::Regular | BreakReason::Emergency => f32::INFINITY,
            BreakReason::Explicit | BreakReason::None => cur.x - (line_max - line_indent),
        };
        let (hanging_adv, justify_end, hanging_gaps) =
            align::compute_hanging_whitespace(self.shaped, &scratch.raw_items, para_level, overflow);
        let num_justify_gaps = cur.num_word_separators.saturating_sub(hanging_gaps);

        if needs_reorder && scratch.raw_items.len() > 1 {
            reorder_visual(&mut scratch.raw_items, |it| match *it {
                PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => bidi_level,
            });
        }

        let vis_start = self.items.len() as u32;
        let can_reuse_line_x =
            !matches!(reason, BreakReason::Explicit) && scratch.raw_items.len() == 1;
        let mut vis_x = 0.0_f32;
        for &it in &scratch.raw_items {
            match it {
                PendingItem::Box { box_idx, span_id, bidi_level, width } => {
                    self.items.push(VisualItem::inline_box(vis_x, width, box_idx, span_id, bidi_level));
                    vis_x += width;
                }
                PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } => {
                    let run = &self.shaped.runs[run_idx as usize];
                    if !run.has_multi_span() || self.shaped.cluster_style_indices.is_empty() {
                        let adv = if can_reuse_line_x
                            && intact_atom_boundaries(self.shaped, cluster_start, cluster_end)
                        {
                            let adv = cur.x;
                            debug_assert_eq!(
                                adv.to_bits(),
                                align::slice_advance(
                                    self.shaped,
                                    cluster_start as usize,
                                    cluster_end as usize,
                                )
                                .to_bits()
                            );
                            adv
                        } else {
                            align::slice_advance(
                                self.shaped,
                                cluster_start as usize,
                                cluster_end as usize,
                            )
                        };
                        let slice_idx = self.glyph_slices.len() as u32;
                        let style_idx = self.shaped.cluster_style_index(run_idx as usize, cluster_start as usize);
                        self.glyph_slices.push(GlyphSliceRecord { run_index: run_idx, cluster_start, cluster_end });
                        self.items.push(VisualItem::text_run(vis_x, adv, slice_idx, style_idx, bidi_level));
                        vis_x += adv;
                    } else {
                        // Split multi-style shaped run into one GlyphSliceRecord per contiguous style_index.
                        scratch.sub_slices.clear();
                        let mut s = cluster_start;
                        let mut cur_si = self.shaped.cluster_style_index(run_idx as usize, s as usize);
                        for c in (cluster_start + 1)..cluster_end {
                            let si = self.shaped.cluster_style_index(run_idx as usize, c as usize);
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
                            let adv = if reuse_sub_slice
                                && intact_atom_boundaries(self.shaped, ss, se)
                            {
                                let adv = cur.x;
                                debug_assert_eq!(
                                    adv.to_bits(),
                                    align::slice_advance(self.shaped, ss as usize, se as usize)
                                        .to_bits()
                                );
                                adv
                            } else {
                                align::slice_advance(self.shaped, ss as usize, se as usize)
                            };
                            let slice_idx = self.glyph_slices.len() as u32;
                            self.glyph_slices.push(GlyphSliceRecord { run_index: run_idx, cluster_start: ss, cluster_end: se });
                            self.items.push(VisualItem::text_run(vis_x, adv, slice_idx, si, bidi_level));
                            vis_x += adv;
                        }
                    }
                }
            }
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

        let mut rec = LineRecord::new(vis_start, vis_len, reason, top, baseline, bottom, cur.x);
        let inline_max = line_x + align_override.unwrap_or(line_max);
        let need_extra = line_x != 0.0 || line_indent != 0.0 || hanging_adv != 0.0 || num_justify_gaps != 0
            || align_override.is_some() || (content_top - top).abs() > 0.0
            || (content_bottom - bottom).abs() > 0.0 || (line_height - (bottom - top)).abs() > 0.0;
        if need_extra {
            let extra_idx = self.line_extras.len();
            self.line_extras.push(LineExtra {
                line_index: line_idx as u32, offset: 0.0, indent: line_indent, hanging_advance: hanging_adv,
                inline_min_coord: line_x, inline_max_coord: inline_max, content_top, content_bottom,
                line_height, justify_per_gap: 0.0, justify_end_cluster: justify_end, num_justify_gaps,
            });
            rec.set_extra_index(extra_idx);
        }
        self.lines.push(rec);
        self.line_byte_ranges.push(line_range);

        while self.gap_cursor < self.line_gaps.len() && self.line_gaps[self.gap_cursor].0 < line_idx {
            self.gap_cursor += 1;
        }
        if let Some(&(_, gap)) = self.line_gaps.get(self.gap_cursor).filter(|&&(li, _)| li == line_idx) {
            self.line_y += gap;
        }
        *start_cluster = cur.cluster_idx;
        *start_item = cur.item_idx;
        cur.reset_for_line(self.shaped);
    }
}

#[allow(clippy::too_many_arguments)]
fn break_into_vecs<F: FnMut(usize, usize) -> LineConstraint>(
    shaped: &ShapedParagraph,
    params: &BreakParams<'_>,
    scratch: &mut BreakerScratch,
    lines: &mut Vec<LineRecord>,
    line_byte_ranges: &mut Vec<(u32, u32)>,
    items: &mut Vec<VisualItem>,
    glyph_slices: &mut Vec<GlyphSliceRecord>,
    line_extras: &mut Vec<LineExtra>,
    large_line_item_lens: &mut Vec<(u32, u32)>,
    out_width: &mut f32,
    out_full_width: &mut f32,
    out_height: &mut f32,
    mut constraint_for: Option<F>,
) {
    let fit_plan = params.total_fit.as_ref().map(|(text, cfg)| {
        align::plan_total_fit(shaped, text, cfg, |para_idx, is_first| {
            let w = params.max_width?;
            let indent = if para_idx == 0 && is_first { params.first_indent } else if !is_first { params.hanging_indent } else { 0.0 };
            Some((w - indent).max(1.0))
        })
    });

    let mut sink = LineSink {
        shaped, lines, line_byte_ranges, items, glyph_slices, line_extras, large_line_item_lens,
        line_y: params.y_frac, gap_cursor: 0, line_gaps: params.line_gaps,
        isolate_cursor: align::IsolateCursor::default(),
    };
    let mut cur = BreakerCursor::default();
    cur.reset_for_line(shaped);
    let (mut start_item, mut start_cluster) = (0_u32, 0_u32);
    let (mut para_idx, mut line_in_para) = (0_usize, 0_usize);
    let item_count = shaped.logical_items.len() as u32;
    let is_empty_layout = shaped.text_len == 0 && shaped.inline_boxes.is_empty();
    let (mut soft_break, mut emerg_break) = (None::<BreakerCursor>, None::<BreakerCursor>);

    let mut constraints = |p_idx: usize, l_in_p: usize| -> LineConstraint {
        if let Some(cb) = constraint_for.as_mut() {
            return cb(p_idx, l_in_p);
        }
        let indent = if p_idx == 0 && l_in_p == 0 { params.first_indent } else if l_in_p > 0 { params.hanging_indent } else { 0.0 };
        let (lx, mut lm) = params.line_boxes.iter().find(|&&(p, l, _, _)| p == p_idx && l == l_in_p)
            .map_or((0.0, params.max_width.unwrap_or(f32::MAX)), |&(_, _, x, w)| (x, w));
        let mut ao = None;
        if let Some(fit) = fit_plan.as_ref().and_then(|m| m.get(&(p_idx, l_in_p))) {
            lm = fit.cap + indent;
            ao = Some(fit.width + indent);
        }
        LineConstraint { line_x: lx, break_max: lm, align_width: ao, indent, char_cap: None }
    };
    let mut lc = constraints(0, 0);
    let mut avail = if is_empty_layout { f32::MAX } else { lc.break_max - lc.indent };
    let mut line_chars = 0_u32;

    while cur.item_idx < item_count {
        match shaped.logical_items[cur.item_idx as usize] {
            LogicalItem::InlineBox(bi) => {
                let sb = shaped.inline_boxes[bi as usize];
                if sb.inline_box.kind == InlineBoxKind::OutOfFlow { cur.item_idx += 1; continue; }
                let next_x = cur.x + sb.inline_box.width;
                let char_ok = lc.char_cap.is_none_or(|cap| line_chars < cap);
                if (lc.char_cap.is_some() && char_ok) || (lc.char_cap.is_none() && (next_x <= avail || !cur.text_wrap())) {
                    cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                    cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
                    cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
                    cur.content_over = cur.content_over.max(sb.ascent + sb.baseline_offset);
                    cur.content_under = cur.content_under.max(sb.descent - sb.baseline_offset);
                    cur.item_idx += 1;
                    line_chars += 1;
                    if lc.char_cap.is_some_and(|cap| line_chars >= cap) {
                        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                        soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                    } else if cur.text_wrap() {
                        soft_break = Some(cur);
                    }
                } else {
                    let reason = if cur.x == 0.0 {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                        cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
                        cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
                        cur.item_idx += 1;
                        BreakReason::Emergency
                    } else { BreakReason::Regular };
                    sink.commit(&mut cur, &mut start_item, &mut start_cluster, reason, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                    soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                    lc = constraints(para_idx, line_in_para);
                    avail = lc.break_max - lc.indent;
                }
            }
            LogicalItem::TextRun(ri) => {
                let run = &shaped.runs[ri as usize];
                if cur.cluster_idx < run.cluster_start { cur.cluster_idx = run.cluster_start; }
                let mut broke = false;
                while cur.cluster_idx < run.cluster_end {
                    let ci = cur.cluster_idx as usize;
                    let mut atom_end = ci + 1;
                    while atom_end < run.cluster_end as usize && shaped.clusters[atom_end].is_ligature_cont() { atom_end += 1; }
                    let atom_clusters = (atom_end - ci) as u32;
                    let c = shaped.clusters[ci];
                    let ws = c.whitespace();
                    let style_idx = shaped.cluster_style_index(ri as usize, ci);
                    let prev_wrap = cur.text_wrap();
                    cur.set_text_wrap(shaped.span_text_wrap(style_idx));
                    let overflow_wrap = params.wrap_anywhere || shaped.span_overflow_wrap(style_idx);

                    if ws == Whitespace::Newline {
                        cur.add_span_box(shaped, style_idx);
                        cur.flags |= BC_HAS_CONTENT;
                        cur.cluster_idx = atom_end as u32;
                        if cur.cluster_idx >= run.cluster_end { cur.item_idx += 1; }
                        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Explicit, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                        soft_break = None; emerg_break = None; para_idx += 1; line_in_para = 0; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    }
                    if let Some(cap) = lc.char_cap {
                        cur.x += shaped.atom_raw_advance(ci, atom_end);
                        cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        cur.cluster_idx = atom_end as u32;
                        line_chars += atom_clusters;
                        if line_chars >= cap {
                            if cur.cluster_idx >= run.cluster_end { cur.item_idx += 1; }
                            sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                            soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                            lc = constraints(para_idx, line_in_para);
                            avail = lc.break_max - lc.indent;
                            broke = true; break;
                        }
                        continue;
                    }
                    if c.is_soft_wrap_before() && prev_wrap && cur.x != 0.0 { soft_break = Some(cur); }
                    else if overflow_wrap && prev_wrap && cur.x != 0.0 { emerg_break = Some(cur); }

                    let next_x = cur.x + shaped.atom_raw_advance(ci, atom_end);
                    let hangs_full = matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace | Whitespace::OtherSpaceSeparator);
                    if next_x <= avail || hangs_full {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        cur.cluster_idx = atom_end as u32;
                    } else if let Some(prev) = soft_break.take() {
                        cur = prev; emerg_break = None;
                        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Regular, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                        line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    } else if let Some(prev) = emerg_break.take() {
                        cur = prev;
                        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                        line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    } else {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        cur.cluster_idx = atom_end as u32;
                    }
                }
                if !broke { cur.item_idx += 1; }
            }
        }
    }

    let trailing_after_nl = sink.lines.last().is_some_and(|l| l.break_reason() == BreakReason::Explicit);
    if cur.has_content() || sink.lines.is_empty() || trailing_after_nl {
        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::None, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
    }
    #[cfg(test)]
    align::record_last_isolate_visits(sink.isolate_cursor.visits);

    let (mut width, mut full_width) = (0.0_f32, 0.0_f32);
    for (idx, line) in sink.lines.iter().enumerate() {
        let extra = line.extra_pos(idx as u32, sink.line_extras).map(|p| sink.line_extras[p]);
        let (x0, ind, hang) = extra.map_or((0.0, 0.0, 0.0), |e| (e.inline_min_coord, e.indent, e.hanging_advance));
        width = width.max(x0 + ind + line.advance - hang);
        full_width = full_width.max(x0 + ind + line.advance);
    }
    if params.max_width.is_none() {
        for ex in sink.line_extras.iter_mut() {
            if ex.inline_max_coord >= f32::MAX * 0.5 {
                ex.inline_max_coord = ex.inline_min_coord + width;
            }
        }
    }
    let mut align_opts = params.alignment_options;
    if fit_plan.is_some() { align_opts.last_line_alignment = Some(Alignment::Justify); }
    align::align_lines(
        shaped, sink.lines, sink.line_byte_ranges, sink.line_extras,
        params.max_width.unwrap_or(width), params.alignment, align_opts,
    );
    *out_width = width;
    *out_full_width = full_width;
    *out_height = if sink.lines.is_empty() { 0.0 } else { (sink.line_y - params.y_frac) as f32 };
}