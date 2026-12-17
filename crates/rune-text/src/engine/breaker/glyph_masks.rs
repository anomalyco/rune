//! Inline glyph-emission geometry (`16 B` [`BrokenGlyph`]), packed atlas-mask slots
//! (`8 B` `Cell<PackedMask>`), and `104 B` `Cell<MaskEpochStamp>` embedded directly on
//! [`super::BrokenParagraph`], replacing the out-of-band `GlyphCache` (`SIMP-3`).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use std::ops::Range;
use super::{BrokenParagraph, GlyphSliceRecord, LineExtra, LineRecord, VisualItem};
use super::super::shaped::ShapedParagraph;
use super::super::Alignment;
use crate::atlas::{AtlasGlyph, ColorGlyph};

/// Pre-admission glyph cap matching `#7662`: paragraphs with more than `32,768` visible glyphs
/// leave inline glyph/mask buffers empty (`0 B`) and fall back directly to streaming emission.
pub const MAX_INLINE_GLYPHS: usize = 32_768;

/// Sentinel [`BrokenGlyph::id`] indicating the full `u32` glyph ID lives in
/// [`BrokenParagraph::large_broken_glyph_ids`].
pub const LARGE_BROKEN_GLYPH_ID: u16 = u16::MAX;

/// Mask slot states stored in bits `0..2` of [`PackedMask`].
pub const MASK_UNKNOWN: u8 = 0;
pub const MASK_PLACED: u8 = 1;
pub const MASK_EMPTY: u8 = 2;
pub const MASK_COLOR: u8 = 3;

const STATE_MASK: u64 = 0b11;
const LCD_BIT: u64 = 1 << 2;
const PAGE_SHIFT: u32 = 3;
const BUCKET_SHIFT: u32 = 6;
const SUBPX_SHIFT: u32 = 9;
const SUBPY_SHIFT: u32 = 15;
const X_SHIFT: u32 = 17;
const Y_SHIFT: u32 = 28;
const W_SHIFT: u32 = 39;
const H_SHIFT: u32 = 46;
const LEFT_SHIFT: u32 = 52;
const TOP_SHIFT: u32 = 58;

const BUCKET_SUB_MASK: u64 = 0x7FF; // 3 (bucket) + 6 (subpx) + 2 (subpy) = 11 bits at shift 6..17

const COLOR_IDX_SHIFT: u32 = 2;
const COLOR_W_SHIFT: u32 = 20;
const COLOR_H_SHIFT: u32 = 31;
const COLOR_LEFT_SHIFT: u32 = 42;
const COLOR_TOP_SHIFT: u32 = 53;

/// Compact `16 B` glyph emission record stored inline on [`BrokenParagraph::broken_glyphs`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BrokenGlyph {
    /// `glyph_run.offset() + (g.x + glyph_run.mono_shift_px())` in layout px.
    pub pen_x: f32,
    /// Stacked-mark-adjusted `gy` in layout px (`RunMarkY::next_y`).
    pub y: f32,
    /// Cluster UTF-8 start byte.
    pub byte: u32,
    /// Glyph ID (`0..65_535`), or `u16::MAX` -> [`BrokenParagraph::large_broken_glyph_ids`].
    pub id: u16,
    /// Index into [`BrokenParagraph::broken_runs`] (`0..65_535`).
    pub run_meta: u16,
}

const _: () = assert!(std::mem::size_of::<BrokenGlyph>() == 16);

/// Compact `16 B` per-run metadata referencing [`crate::engine::ShapedParagraph::runs`] directly
/// with zero duplicate `FontBlob` or variation-coord copies.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BrokenRunMeta {
    pub coords_key: u64,
    pub run_index: u32,
    pub baseline: f32,
}

const _: () = assert!(std::mem::size_of::<BrokenRunMeta>() == 16);

/// Compact `8 B` packed atlas/color mask slot stored in `Vec<Cell<PackedMask>>` 1:1 with
/// [`BrokenParagraph::broken_glyphs`].
///
/// Bit layouts (`64` bits):
/// - `UNKNOWN (0)`: all zeros.
/// - `PLACED (1)`: `state:2 | lcd:1 | page:3 (0..8) | bucket:3 (0..=7) | subpx:6 (0..60) |
///   subpy:2 (0..4) | x:11 (0..2048) | y:11 (0..2048) | (w-1):7 (1..=128) | (h-1):6 (1..=64) |
///   (left+32):6 (-32..=31) | (top+16):6 (-16..=47)`.
/// - `EMPTY (2)`: `state:2 | bucket:3 (bits 6..9) | subpx:6 (bits 9..15) | subpy:2 (bits 15..17)`.
/// - `COLOR (3)`: `state:2 | index:18 | w:11 | h:11 | (left+1024):11 | (top+1024):11`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PackedMask(pub u64);

const _: () = assert!(std::mem::size_of::<Cell<PackedMask>>() == 8);

impl PackedMask {
    pub const UNKNOWN: Self = Self(0);

    #[inline]
    pub const fn state(self) -> u8 {
        (self.0 & STATE_MASK) as u8
    }

    #[inline]
    pub const fn page(self) -> u8 {
        ((self.0 >> PAGE_SHIFT) & 0x7) as u8
    }

    /// Packs `(bucket, [subpx, subpy])` into the 11-bit key stored at bits `6..17` for both
    /// `PLACED` and `EMPTY` states, returning `None` if any component exceeds its bit budget.
    #[inline]
    pub const fn bucket_sub_key(bucket: u8, sub: [u8; 2]) -> Option<u64> {
        if bucket > 7 || sub[0] > 63 || sub[1] > 3 {
            return None;
        }
        Some((bucket as u64) | ((sub[0] as u64) << 3) | ((sub[1] as u64) << 9))
    }

    #[inline]
    pub const fn matches_bucket_sub(self, key: u64) -> bool {
        ((self.0 >> BUCKET_SHIFT) & BUCKET_SUB_MASK) == key
    }

    /// Packs a placed monochrome/LCD atlas mask into 64 bits; returns `None` for oversized
    /// display glyphs (`w > 128`, `h > 64`, etc.) which remain `UNKNOWN` and resolve in O(1)
    /// from `Atlas::map`.
    #[inline]
    pub(crate) const fn pack_atlas(m: AtlasGlyph, sub: [u8; 2], bucket: u8) -> Option<Self> {
        if bucket > 7
            || sub[0] > 63
            || sub[1] > 3
            || m.page >= 8
            || m.x >= 2048
            || m.y >= 2048
            || m.w == 0
            || m.w > 128
            || m.h == 0
            || m.h > 64
            || m.left < -32
            || m.left > 31
            || m.top < -16
            || m.top > 47
        {
            return None;
        }
        let bits = (MASK_PLACED as u64)
            | (if m.lcd { LCD_BIT } else { 0 })
            | ((m.page as u64) << PAGE_SHIFT)
            | ((bucket as u64) << BUCKET_SHIFT)
            | ((sub[0] as u64) << SUBPX_SHIFT)
            | ((sub[1] as u64) << SUBPY_SHIFT)
            | ((m.x as u64) << X_SHIFT)
            | ((m.y as u64) << Y_SHIFT)
            | (((m.w - 1) as u64) << W_SHIFT)
            | (((m.h - 1) as u64) << H_SHIFT)
            | (((m.left + 32) as u64) << LEFT_SHIFT)
            | (((m.top + 16) as u64) << TOP_SHIFT);
        Some(Self(bits))
    }

    #[inline]
    pub(crate) const fn unpack_atlas(self) -> AtlasGlyph {
        AtlasGlyph {
            x: ((self.0 >> X_SHIFT) & 0x7FF) as u16,
            y: ((self.0 >> Y_SHIFT) & 0x7FF) as u16,
            w: (((self.0 >> W_SHIFT) & 0x7F) as u16) + 1,
            h: (((self.0 >> H_SHIFT) & 0x3F) as u16) + 1,
            left: (((self.0 >> LEFT_SHIFT) & 0x3F) as i16) - 32,
            top: (((self.0 >> TOP_SHIFT) & 0x3F) as i16) - 16,
            page: self.page(),
            lcd: (self.0 & LCD_BIT) != 0,
        }
    }

    #[inline]
    pub const fn pack_empty(sub: [u8; 2], bucket: u8) -> Option<Self> {
        let Some(key) = Self::bucket_sub_key(bucket, sub) else {
            return None;
        };
        Some(Self((MASK_EMPTY as u64) | (key << BUCKET_SHIFT)))
    }

    #[inline]
    pub(crate) const fn pack_color(c: ColorGlyph) -> Option<Self> {
        if c.index >= (1 << 18)
            || c.w >= 2048
            || c.h >= 2048
            || c.left < -1024
            || c.left > 1023
            || c.top < -1024
            || c.top > 1023
        {
            return None;
        }
        let bits = (MASK_COLOR as u64)
            | ((c.index as u64) << COLOR_IDX_SHIFT)
            | ((c.w as u64) << COLOR_W_SHIFT)
            | ((c.h as u64) << COLOR_H_SHIFT)
            | (((c.left + 1024) as u64) << COLOR_LEFT_SHIFT)
            | (((c.top + 1024) as u64) << COLOR_TOP_SHIFT);
        Some(Self(bits))
    }

    #[inline]
    pub(crate) const fn unpack_color(self) -> ColorGlyph {
        ColorGlyph {
            index: ((self.0 >> COLOR_IDX_SHIFT) & 0x3_FFFF) as u32,
            used: true,
            w: ((self.0 >> COLOR_W_SHIFT) & 0x7FF) as u32,
            h: ((self.0 >> COLOR_H_SHIFT) & 0x7FF) as u32,
            left: (((self.0 >> COLOR_LEFT_SHIFT) & 0x7FF) as i32) - 1024,
            top: (((self.0 >> COLOR_TOP_SHIFT) & 0x7FF) as i32) - 1024,
        }
    }
}

/// `104 B` epoch/owner/scale/smoothing stamp stored in `Cell<MaskEpochStamp>` on
/// [`BrokenParagraph`] validating [`BrokenParagraph::glyph_masks`] across distinct [`Atlas`]
/// instances, atlas page evictions, color compactions, font-smoothing switches, and animated zoom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct MaskEpochStamp {
    pub page_gens: [u64; 8],
    /// Owning `Atlas::owner_id` (`0` when uninitialized).
    pub owner_id: u64,
    pub atlas_clock: u64,
    pub global_clock: u64,
    pub color_epoch: u64,
    pub k_bits: u32,
    pub last_k_frame: u16,
    pub apple: u8,
    pub page_mask: u8,
}

const _: () = assert!(std::mem::size_of::<Cell<MaskEpochStamp>>() == 104);

impl BrokenParagraph {
    /// Creates an empty [`BrokenParagraph`] backed by the shared empty [`ShapedParagraph`].
    pub fn empty() -> Self {
        Self {
            shaped: ShapedParagraph::empty(),
            lines: Vec::new(),
            line_byte_ranges: Vec::new(),
            items: Vec::new(),
            glyph_slices: Vec::new(),
            line_extras: Vec::new(),
            large_line_item_lens: Vec::new(),
            line_glyph_ranges: Vec::new(),
            broken_runs: Vec::new(),
            broken_glyphs: Vec::new(),
            glyph_masks: Vec::new(),
            large_broken_glyph_ids: Vec::new(),
            mask_stamp: Cell::new(MaskEpochStamp::default()),
            layout_id: Cell::new(0),
            cache_shape_key: Cell::new(0),
            width: 0.0,
            full_width: 0.0,
            height: 0.0,
            height_f64: 0.0,
            alignment: Alignment::Start,
            max_width: None,
        }
    }

    /// Clears all Stage-2 arrays while preserving `Vec` capacities and releasing the Stage-1 `Arc`.
    pub fn clear(&mut self) {
        self.shaped = ShapedParagraph::empty();
        self.lines.clear();
        self.line_byte_ranges.clear();
        self.items.clear();
        self.glyph_slices.clear();
        self.line_extras.clear();
        self.large_line_item_lens.clear();
        self.line_glyph_ranges.clear();
        self.broken_runs.clear();
        self.broken_glyphs.clear();
        self.glyph_masks.clear();
        self.large_broken_glyph_ids.clear();
        self.mask_stamp.set(MaskEpochStamp::default());
        self.layout_id.set(0);
        self.cache_shape_key.set(0);
        self.width = 0.0;
        self.full_width = 0.0;
        self.height = 0.0;
        self.height_f64 = 0.0;
        self.alignment = Alignment::Start;
        self.max_width = None;
    }

    #[inline] pub fn is_rtl(&self) -> bool { self.shaped.base_level.is_rtl() }
    #[inline] pub fn line_count(&self) -> usize { self.lines.len() }
    #[inline] pub fn len(&self) -> usize { self.lines.len() }
    #[inline] pub fn is_empty(&self) -> bool { self.lines.is_empty() }
    #[inline] pub fn width(&self) -> f32 { self.width }
    #[inline] pub fn full_width(&self) -> f32 { self.full_width }
    #[inline] pub fn height(&self) -> f32 { self.height }
    #[inline] pub(crate) fn exact_height(&self) -> f64 { self.height_f64 }
    #[inline] pub fn text_len(&self) -> usize { self.shaped.text_len as usize }
    #[inline] pub fn layout_max_advance(&self) -> f32 { self.max_width.unwrap_or(f32::MAX) }
    #[inline] pub fn alignment(&self) -> Alignment { self.alignment }
    #[inline] pub fn shaped(&self) -> &Arc<ShapedParagraph> { &self.shaped }
    #[inline] pub fn has_styles_or_lines(&self) -> bool {
        !self.lines.is_empty() || !self.shaped.span_metrics.is_empty() || self.shaped.text_len > 0
    }
    #[inline]
    pub fn inline_boxes(&self) -> impl ExactSizeIterator<Item = &super::super::InlineBox> + '_ {
        self.shaped.inline_boxes.iter().map(|b| &b.inline_box)
    }

    /// Lossless item range in `self.items` for line `line_idx`.
    #[inline]
    pub fn line_item_range(&self, line_idx: usize) -> Range<usize> {
        let rec = self.lines[line_idx];
        let start = rec.item_start as usize;
        let len = if rec.item_len < u16::MAX {
            usize::from(rec.item_len)
        } else {
            self.large_line_item_lens
                .binary_search_by_key(&(line_idx as u32), |&(li, _)| li)
                .map_or(usize::from(rec.item_len), |p| self.large_line_item_lens[p].1 as usize)
        };
        start..(start + len)
    }

    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.lines.capacity() * std::mem::size_of::<LineRecord>()
            + self.line_byte_ranges.capacity() * std::mem::size_of::<(u32, u32)>()
            + self.items.capacity() * std::mem::size_of::<VisualItem>()
            + self.glyph_slices.capacity() * std::mem::size_of::<GlyphSliceRecord>()
            + self.line_extras.capacity() * std::mem::size_of::<LineExtra>()
            + self.large_line_item_lens.capacity() * std::mem::size_of::<(u32, u32)>()
            + self.line_glyph_ranges.capacity() * std::mem::size_of::<(u32, u32)>()
            + self.broken_runs.capacity() * std::mem::size_of::<BrokenRunMeta>()
            + self.broken_glyphs.capacity() * std::mem::size_of::<BrokenGlyph>()
            + self.glyph_masks.capacity() * std::mem::size_of::<Cell<PackedMask>>()
            + self.large_broken_glyph_ids.capacity() * std::mem::size_of::<(u32, u32)>()
    }

    /// Whether this paragraph holds inline glyph-emission geometry (`<= MAX_INLINE_GLYPHS` glyphs
    /// and `<= u16::MAX` runs). Oversized paragraphs return `false` and stream with `0 B` overhead.
    #[inline]
    pub fn has_inline_glyphs(&self) -> bool {
        !self.lines.is_empty() && self.line_glyph_ranges.len() == self.lines.len()
    }

    /// Resolves the full `u32` glyph ID for inline glyph `glyph_idx`.
    #[inline]
    pub fn inline_glyph_id(&self, glyph_idx: usize) -> u32 {
        let id = self.broken_glyphs[glyph_idx].id;
        if id != LARGE_BROKEN_GLYPH_ID {
            u32::from(id)
        } else {
            self.large_broken_glyph_id(glyph_idx as u32)
        }
    }

    #[cold]
    #[inline(never)]
    fn large_broken_glyph_id(&self, glyph_idx: u32) -> u32 {
        self.large_broken_glyph_ids
            .binary_search_by_key(&glyph_idx, |&(idx, _)| idx)
            .map_or(u32::from(LARGE_BROKEN_GLYPH_ID), |pos| self.large_broken_glyph_ids[pos].1)
    }

    /// Resets all inline `PackedMask` slots and `mask_stamp` back to `UNKNOWN` in place.
    pub fn clear_inline_masks(&self) {
        self.mask_stamp.set(MaskEpochStamp::default());
        for slot in &self.glyph_masks {
            slot.set(PackedMask::UNKNOWN);
        }
    }

    /// Whether this paragraph's inline mask cache has been stamped by at least one cached paint.
    #[inline]
    pub fn has_inline_mask_stamp(&self) -> bool {
        self.mask_stamp.get().k_bits != 0
    }

    /// Count of `PLACED` inline atlas masks currently cached on this paragraph.
    pub fn placed_inline_mask_count(&self) -> usize {
        self.glyph_masks
            .iter()
            .filter(|m| m.get().state() == MASK_PLACED)
            .count()
    }

    /// Populates inline `line_glyph_ranges`, `broken_runs`, `broken_glyphs`, `glyph_masks`, and
    /// `large_broken_glyph_ids` directly from the newly broken lines, reusing existing `Vec`
    /// capacities when total visible glyphs `<= MAX_INLINE_GLYPHS` (and shrinking to `0 B` above).
    pub(super) fn populate_inline_glyphs(&mut self, byte_table: &mut Vec<u32>) {
        self.mask_stamp.set(MaskEpochStamp::default());
        let line_count = self.lines.len();
        if line_count == 0 {
            self.line_glyph_ranges.clear();
            self.broken_runs.clear();
            self.broken_glyphs.clear();
            self.glyph_masks.clear();
            self.large_broken_glyph_ids.clear();
            return;
        }
        // Fast O(slices) admission pass honoring `#7662`'s 32,768-glyph cap.
        let mut total_glyphs = 0usize;
        let mut total_runs = 0usize;
        let mut exceeds = false;
        'count: for li in 0..line_count {
            let item_range = self.line_item_range(li);
            for &it in &self.items[item_range] {
                if it.is_inline_box() {
                    continue;
                }
                let sl = self.glyph_slices[it.index as usize];
                let run = &self.shaped.runs[sl.run_index as usize];
                if crate::is_hidden_size(run.font_size) {
                    continue;
                }
                total_runs += 1;
                if total_runs > usize::from(u16::MAX) {
                    exceeds = true;
                    break 'count;
                }
                for ci in sl.cluster_start as usize..sl.cluster_end as usize {
                    let c = self.shaped.clusters[ci];
                    if c.is_ligature_cont() {
                        continue;
                    }
                    total_glyphs += self.shaped.cluster_glyph_len(ci);
                    if total_glyphs > MAX_INLINE_GLYPHS {
                        exceeds = true;
                        break 'count;
                    }
                }
            }
        }
        if exceeds {
            self.line_glyph_ranges.clear();
            self.line_glyph_ranges.shrink_to(0);
            self.broken_runs.clear();
            self.broken_runs.shrink_to(0);
            self.broken_glyphs.clear();
            self.broken_glyphs.shrink_to(0);
            self.glyph_masks.clear();
            self.glyph_masks.shrink_to(0);
            self.large_broken_glyph_ids.clear();
            self.large_broken_glyph_ids.shrink_to(0);
            return;
        }

        // Move existing capacity out temporarily so `self.get(li)` can borrow `&self` immutably.
        let mut line_glyph_ranges = std::mem::take(&mut self.line_glyph_ranges);
        let mut broken_runs = std::mem::take(&mut self.broken_runs);
        let mut broken_glyphs = std::mem::take(&mut self.broken_glyphs);
        let mut glyph_masks = std::mem::take(&mut self.glyph_masks);
        let mut large_ids = std::mem::take(&mut self.large_broken_glyph_ids);

        line_glyph_ranges.clear();
        broken_runs.clear();
        broken_glyphs.clear();
        glyph_masks.clear();
        large_ids.clear();

        line_glyph_ranges.reserve(line_count);
        broken_runs.reserve(total_runs);
        broken_glyphs.reserve(total_glyphs);

        for li in 0..line_count {
            let start = broken_glyphs.len() as u32;
            self.emit_line_inline_glyphs(li, byte_table, &mut broken_runs, &mut broken_glyphs, &mut large_ids);
            line_glyph_ranges.push((start, broken_glyphs.len() as u32));
        }
        glyph_masks.resize(broken_glyphs.len(), Cell::new(PackedMask::UNKNOWN));

        self.line_glyph_ranges = line_glyph_ranges;
        self.broken_runs = broken_runs;
        self.broken_glyphs = broken_glyphs;
        self.glyph_masks = glyph_masks;
        self.large_broken_glyph_ids = large_ids;
    }

    fn emit_line_inline_glyphs(
        &self,
        li: usize,
        byte_table: &mut Vec<u32>,
        broken_runs: &mut Vec<BrokenRunMeta>,
        broken_glyphs: &mut Vec<BrokenGlyph>,
        large_ids: &mut Vec<(u32, u32)>,
    ) {
        let Some(line) = self.get(li) else { return };
        byte_table.clear();
        for run in line.runs() {
            for cl in run.visual_clusters() {
                let n = cl.glyphs().count();
                if n > 0 {
                    byte_table.resize(byte_table.len() + n, cl.text_range().start as u32);
                }
            }
        }
        let mut gi = 0usize;
        for item in line.items() {
            let crate::engine::PositionedItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            if crate::is_hidden_size(glyph_run.font_size()) {
                gi += glyph_run.glyphs().count();
                continue;
            }
            let run_meta_idx = broken_runs.len() as u16;
            let coords_key = glyph_run
                .normalized_coords()
                .iter()
                .fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(c as u16 as u64));
            broken_runs.push(BrokenRunMeta {
                coords_key,
                run_index: glyph_run.raw_run_index(),
                baseline: glyph_run.baseline(),
            });
            let shift_x = glyph_run.mono_shift_px();
            let mut mark_y = crate::layout::symbol_spacing::RunMarkY::new(&glyph_run);
            let mut glyphs = glyph_run.positioned_glyphs();
            while let Some((rel, g)) = glyphs.next_with_pen() {
                let byte = byte_table.get(gi).copied().unwrap_or(0);
                gi += 1;
                let gy = mark_y.next_y(&glyph_run, g);
                let small_id = match u16::try_from(g.id) {
                    Ok(v) if v != LARGE_BROKEN_GLYPH_ID => v,
                    _ => {
                        large_ids.push((broken_glyphs.len() as u32, g.id));
                        LARGE_BROKEN_GLYPH_ID
                    }
                };
                broken_glyphs.push(BrokenGlyph {
                    pen_x: rel + (g.x + shift_x),
                    y: gy,
                    byte,
                    id: small_id,
                    run_meta: run_meta_idx,
                });
            }
        }
    }

    fn clear_and_shrink_inline_glyphs(&mut self) {
        self.mask_stamp.set(MaskEpochStamp::default());
        self.line_glyph_ranges.clear();
        self.line_glyph_ranges.shrink_to(0);
        self.broken_runs.clear();
        self.broken_runs.shrink_to(0);
        self.broken_glyphs.clear();
        self.broken_glyphs.shrink_to(0);
        self.glyph_masks.clear();
        self.glyph_masks.shrink_to(0);
        self.large_broken_glyph_ids.clear();
        self.large_broken_glyph_ids.shrink_to(0);
    }

    /// Incrementally splices inline glyph geometry and warm prefix/suffix `Cell<PackedMask>` +
    /// `mask_stamp` from `old`, re-emitting only changed middle lines `keep_prefix..mid_end_line`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn splice_inline_glyphs(
        &mut self,
        old: &BrokenParagraph,
        keep_prefix: usize,
        mid_end_line: usize,
        old_tail_line: usize,
        byte_delta: isize,
        run_delta: isize,
        d_y_zero: bool,
        byte_table: &mut Vec<u32>,
    ) {
        if !old.has_inline_glyphs() || old.broken_runs.len() != old.items.len() {
            self.populate_inline_glyphs(byte_table);
            return;
        }
        let line_count = self.lines.len();
        if line_count == 0 {
            self.clear_and_shrink_inline_glyphs();
            return;
        }

        let prefix_runs = if keep_prefix == 0 { 0 } else { old.line_item_range(keep_prefix - 1).end };
        let prefix_glyphs = if keep_prefix == 0 { 0 } else { old.line_glyph_ranges[keep_prefix - 1].1 as usize };
        let old_tail_runs = if old_tail_line < old.lines.len() {
            old.line_item_range(old_tail_line).start
        } else {
            old.broken_runs.len()
        };
        let old_tail_glyphs = if old_tail_line < old.lines.len() {
            old.line_glyph_ranges[old_tail_line].0 as usize
        } else {
            old.broken_glyphs.len()
        };
        let suffix_runs = old.broken_runs.len() - old_tail_runs;
        let suffix_glyphs = old.broken_glyphs.len() - old_tail_glyphs;

        // Admission check on changed middle lines only (O(changed lines)).
        let mut mid_runs = 0usize;
        let mut mid_glyphs = 0usize;
        for li in keep_prefix..mid_end_line {
            let item_range = self.line_item_range(li);
            for &it in &self.items[item_range] {
                if it.is_inline_box() {
                    continue;
                }
                let sl = self.glyph_slices[it.index as usize];
                let run = &self.shaped.runs[sl.run_index as usize];
                if crate::is_hidden_size(run.font_size) {
                    continue;
                }
                mid_runs += 1;
                if prefix_runs + mid_runs + suffix_runs > usize::from(u16::MAX) {
                    self.clear_and_shrink_inline_glyphs();
                    return;
                }
                for ci in sl.cluster_start as usize..sl.cluster_end as usize {
                    let c = self.shaped.clusters[ci];
                    if c.is_ligature_cont() {
                        continue;
                    }
                    mid_glyphs += self.shaped.cluster_glyph_len(ci);
                    if prefix_glyphs + mid_glyphs + suffix_glyphs > MAX_INLINE_GLYPHS {
                        self.clear_and_shrink_inline_glyphs();
                        return;
                    }
                }
            }
        }

        let total_runs = prefix_runs + mid_runs + suffix_runs;
        let total_glyphs = prefix_glyphs + mid_glyphs + suffix_glyphs;

        let mut line_glyph_ranges = std::mem::take(&mut self.line_glyph_ranges);
        let mut broken_runs = std::mem::take(&mut self.broken_runs);
        let mut broken_glyphs = std::mem::take(&mut self.broken_glyphs);
        let mut glyph_masks = std::mem::take(&mut self.glyph_masks);
        let mut large_ids = std::mem::take(&mut self.large_broken_glyph_ids);

        line_glyph_ranges.clear();
        broken_runs.clear();
        broken_glyphs.clear();
        glyph_masks.clear();
        large_ids.clear();

        line_glyph_ranges.reserve(line_count);
        broken_runs.reserve(total_runs);
        broken_glyphs.reserve(total_glyphs);
        glyph_masks.reserve(total_glyphs);

        // 1. Copy untouched prefix verbatim, preserving warm PackedMask slots.
        line_glyph_ranges.extend_from_slice(&old.line_glyph_ranges[..keep_prefix]);
        broken_runs.extend_from_slice(&old.broken_runs[..prefix_runs]);
        broken_glyphs.extend_from_slice(&old.broken_glyphs[..prefix_glyphs]);
        glyph_masks.extend(old.glyph_masks[..prefix_glyphs].iter().map(|c| Cell::new(c.get())));
        let pre_large = old
            .large_broken_glyph_ids
            .partition_point(|&(idx, _)| (idx as usize) < prefix_glyphs);
        large_ids.extend_from_slice(&old.large_broken_glyph_ids[..pre_large]);

        // 2. Emit changed middle lines with fresh MASK_UNKNOWN slots.
        for li in keep_prefix..mid_end_line {
            let start = broken_glyphs.len() as u32;
            self.emit_line_inline_glyphs(li, byte_table, &mut broken_runs, &mut broken_glyphs, &mut large_ids);
            line_glyph_ranges.push((start, broken_glyphs.len() as u32));
        }
        glyph_masks.resize(broken_glyphs.len(), Cell::new(PackedMask::UNKNOWN));

        // 3. Copy & shift untouched suffix, preserving warm PackedMask slots.
        if old_tail_line < old.lines.len() {
            let d_glyph = broken_glyphs.len() as isize - old_tail_glyphs as isize;
            let d_run_meta = broken_runs.len() as isize - old_tail_runs as isize;
            let d_lines = mid_end_line as isize - old_tail_line as isize;
            for &(gs, ge) in &old.line_glyph_ranges[old_tail_line..] {
                line_glyph_ranges.push((
                    (gs as isize + d_glyph) as u32,
                    (ge as isize + d_glyph) as u32,
                ));
            }
            if d_y_zero {
                for &m in &old.broken_runs[old_tail_runs..] {
                    broken_runs.push(BrokenRunMeta {
                        coords_key: m.coords_key,
                        run_index: (m.run_index as isize + run_delta) as u32,
                        baseline: m.baseline,
                    });
                }
            } else {
                for old_li in old_tail_line..old.lines.len() {
                    let new_li = (old_li as isize + d_lines) as usize;
                    let old_base = old.lines[old_li].baseline;
                    let new_base = self.lines[new_li].baseline;
                    for &m in &old.broken_runs[old.line_item_range(old_li)] {
                        broken_runs.push(BrokenRunMeta {
                            coords_key: m.coords_key,
                            run_index: (m.run_index as isize + run_delta) as u32,
                            baseline: (m.baseline - old_base) + new_base,
                        });
                    }
                }
            }
            for &g in &old.broken_glyphs[old_tail_glyphs..] {
                broken_glyphs.push(BrokenGlyph {
                    pen_x: g.pen_x,
                    y: g.y,
                    byte: (g.byte as isize + byte_delta) as u32,
                    id: g.id,
                    run_meta: (g.run_meta as isize + d_run_meta) as u16,
                });
            }
            glyph_masks.extend(old.glyph_masks[old_tail_glyphs..].iter().map(|c| Cell::new(c.get())));
            let suf_large = old
                .large_broken_glyph_ids
                .partition_point(|&(idx, _)| (idx as usize) < old_tail_glyphs);
            for &(idx, full_id) in &old.large_broken_glyph_ids[suf_large..] {
                large_ids.push(((idx as isize + d_glyph) as u32, full_id));
            }
        }

        self.line_glyph_ranges = line_glyph_ranges;
        self.broken_runs = broken_runs;
        self.broken_glyphs = broken_glyphs;
        self.glyph_masks = glyph_masks;
        self.large_broken_glyph_ids = large_ids;
        self.mask_stamp.set(old.mask_stamp.get());
    }
}

#[cfg(test)]
#[path = "glyph_masks_tests.rs"]
mod tests;