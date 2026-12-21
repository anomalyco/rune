//! Stage-1 immutable, `Send + Sync` [`ShapedParagraph`] and compact flat arrays:
//! `ShapedRun` (`56 B`), `ShapedCluster` (`16 B`), `Glyph` (`16 B`), and exact [`ShapedParagraph::heap_bytes`].

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use rune_font::F2Dot14;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FamilyId;
use crate::fonts::locale::Synthesis;

use super::analyze::CharInfo;
use super::spans::{SPAN_FLAG_OVERFLOW_WRAP, SPAN_FLAG_PRESERVE_WS, SPAN_FLAG_TEXT_WRAP, SpanStyleMetrics};
use super::unicode::Whitespace;
use super::{AlignmentBaseline, BaselineShift, BidiLevel, FontMetrics, InlineBox};

/// Positioned glyph emitted by shaping (`16 B` on all targets).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

const _: () = assert!(std::mem::size_of::<Glyph>() == 16);

/// Compact `16 B` shaped cluster with UTF-8 byte offsets, inline single-glyph optimization,
/// 3-bit [`Whitespace`], and line/word/ligature flags.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedCluster {
    pub byte_start: u32,
    pub advance: f32,
    /// Inline glyph ID when `INLINE_GLYPH` is set; otherwise start index in `ShapedParagraph::glyphs`.
    pub glyph_data: u32,
    pub flags: u16,
    pub byte_len: u16,
}

const _: () = assert!(std::mem::size_of::<ShapedCluster>() == 16);

const CF_WS_MASK: u16 = 0b0000_0111;
const CF_INLINE_GLYPH: u16 = 1 << 3;
const CF_SOFT_WRAP_BEFORE: u16 = 1 << 4;
const CF_WORD_BOUNDARY: u16 = 1 << 5;
const CF_LIGATURE_CONT: u16 = 1 << 6;
const CF_GRAPHEME_START: u16 = 1 << 7;
const CF_GLYPH_LEN_SHIFT: u32 = 8;

impl ShapedCluster {
    pub const MAX_BYTE_LEN: usize = u16::MAX as usize;

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub const fn new(
        byte_start: u32,
        byte_len: u16,
        advance: f32,
        glyph_data: u32,
        glyph_len: u8,
        inline_glyph: bool,
        whitespace: Whitespace,
        soft_wrap_before: bool,
        word_boundary: bool,
        ligature_cont: bool,
        grapheme_start: bool,
    ) -> Self {
        let mut flags = whitespace.to_bits() as u16;
        if inline_glyph { flags |= CF_INLINE_GLYPH; }
        if soft_wrap_before { flags |= CF_SOFT_WRAP_BEFORE; }
        if word_boundary { flags |= CF_WORD_BOUNDARY; }
        if ligature_cont { flags |= CF_LIGATURE_CONT; }
        if grapheme_start { flags |= CF_GRAPHEME_START; }
        flags |= (glyph_len as u16) << CF_GLYPH_LEN_SHIFT;
        Self { byte_start, advance, glyph_data, flags, byte_len }
    }

    #[inline]
    pub const fn byte_range(self) -> Range<usize> {
        let s = self.byte_start as usize;
        s..(s + self.byte_len as usize)
    }

    #[inline]
    pub const fn whitespace(self) -> Whitespace {
        Whitespace::from_bits((self.flags & CF_WS_MASK) as u8)
    }

    #[inline]
    pub const fn is_inline_glyph(self) -> bool {
        (self.flags & CF_INLINE_GLYPH) != 0
    }

    #[inline]
    pub const fn is_soft_wrap_before(self) -> bool {
        (self.flags & CF_SOFT_WRAP_BEFORE) != 0
    }

    #[inline]
    pub const fn is_word_boundary(self) -> bool {
        (self.flags & CF_WORD_BOUNDARY) != 0
    }

    #[inline]
    pub const fn is_ligature_cont(self) -> bool {
        (self.flags & CF_LIGATURE_CONT) != 0
    }

    #[inline]
    pub const fn is_grapheme_start(self) -> bool {
        (self.flags & CF_GRAPHEME_START) != 0
    }

    #[inline]
    pub const fn glyph_len(self) -> usize {
        if self.is_inline_glyph() { 1 } else { (self.flags >> CF_GLYPH_LEN_SHIFT) as usize }
    }

    #[inline]
    pub const fn is_hard_line_break(self) -> bool {
        matches!(self.whitespace(), Whitespace::Newline)
    }

    #[inline]
    pub const fn is_space_or_nbsp(self) -> bool {
        self.whitespace().is_space_or_nbsp()
    }
}

/// Resolved face entry stored once per distinct font instance in [`ShapedParagraph::faces`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedFace {
    pub blob: FontBlob,
    pub index: u32,
    pub synthesis: Synthesis,
    pub family: Option<FamilyId>,
}

/// Bit 31 in `ShapedParagraph::l1_resettable_clusters` tags X9-transparent clusters
/// (`LRE`, `RLE`, `LRO`, `RLO`, `PDF`, `BN`); clear bit 31 tags directly L1-resettable
/// clusters (`WS`, `S`, `B`, `FSI`, `LRI`, `RLI`, `PDI`) outside the `Whitespace` fast path.
pub const L1_ENTRY_X9_BIT: u32 = 0x8000_0000;
/// Mask extracting the cluster index from an entry in `ShapedParagraph::l1_resettable_clusters`.
pub const L1_ENTRY_INDEX_MASK: u32 = 0x7FFF_FFFF;

/// UAX #9 Rule L1 classification of one shaped cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum L1Class {
    Other,
    Resettable,
    X9Transparent,
}

/// Flags carried on [`ShapedRun`].
pub const RUN_FLAG_HAS_MULTI_SPAN: u16 = 1 << 0;
pub const RUN_FLAG_IS_EMOJI: u16 = 1 << 1;

/// Compact `56 B` shaped text run carrying `span_id`, `mono_shift_px`, `synth_bold`, and `face_id`
/// directly on the run (no `Ink(u32)` smuggling).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedRun {
    pub byte_start: u32,
    pub byte_end: u32,
    pub cluster_start: u32,
    pub cluster_end: u32,
    pub glyph_start: u32,
    pub glyph_end: u32,
    pub face_id: u32,
    pub span_id: u32,
    pub font_size: f32,
    pub advance: f32,
    pub mono_shift_px: f32,
    pub metrics_index: u32,
    pub coords_start: u16,
    pub coords_len: u16,
    pub bidi_level: BidiLevel,
    pub synth_bold: bool,
    pub flags: u16,
}

const _: () = assert!(std::mem::size_of::<ShapedRun>() == 56);

impl ShapedRun {
    #[inline]
    pub const fn byte_range(&self) -> Range<usize> {
        self.byte_start as usize..self.byte_end as usize
    }

    #[inline]
    pub const fn cluster_range(&self) -> Range<usize> {
        self.cluster_start as usize..self.cluster_end as usize
    }

    #[inline]
    pub const fn is_rtl(&self) -> bool {
        self.bidi_level.is_rtl()
    }

    #[inline]
    pub const fn has_multi_span(&self) -> bool {
        (self.flags & RUN_FLAG_HAS_MULTI_SPAN) != 0
    }
}

/// Placed inline box metadata attached to [`ShapedParagraph`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedInlineBox {
    pub inline_box: InlineBox,
    pub bidi_level: BidiLevel,
    pub span_id: u32,
    pub ascent: f32,
    pub descent: f32,
    pub baseline_offset: f32,
}

/// Logical sequence entry consumed by Stage-2 line breaking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicalItem {
    TextRun(u32),
    InlineBox(u32),
}

#[inline]
fn vec_heap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}

/// Cold, rarely populated side tables for [`ShapedParagraph`] (multi-span clusters, multi-grapheme
/// ligature advances, `u16`/`u8` overflow tables, and explicit `logical_items` when inline boxes exist).
///
/// Allocated lazily behind `Option<Box<ShapedRare>>` only when at least one table is non-empty so
/// plain single-script ASCII labels pay a single nullable pointer (`8 B` on 64-bit) instead of
/// six inline `Vec` headers (`144 B`).
#[derive(Debug, Default)]
pub struct ShapedRare {
    /// Empty when every cluster in every run shares its run's `style_index`; otherwise dense `style_index` 1:1 with `clusters`.
    pub cluster_style_indices: Vec<u32>,
    /// Exact unsplit atom advance for cluster `0` of each multi-grapheme ligature.
    pub ligature_advances: Vec<(u32, f32)>,
    /// Lossless overflow table for clusters with `byte_len >= u16::MAX` (`(cluster_idx, byte_len)`).
    pub large_cluster_byte_lens: Vec<(u32, u32)>,
    /// Lossless overflow table for non-inline clusters with `glyph_len >= u8::MAX` (`(cluster_idx, glyph_len)`).
    pub large_cluster_glyph_lens: Vec<(u32, u32)>,
    /// Lossless overflow table for runs whose coords start/len exceed `u16::MAX` (`(run_idx, start, len)`).
    pub large_run_coords: Vec<(u32, u32, u32)>,
    /// Explicit logical item order interleaving runs and inline boxes (elided when `inline_boxes` is empty).
    pub logical_items: Vec<LogicalItem>,
}

impl ShapedRare {
    /// Returns `true` when all six side tables are empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cluster_style_indices.is_empty()
            && self.ligature_advances.is_empty()
            && self.large_cluster_byte_lens.is_empty()
            && self.large_cluster_glyph_lens.is_empty()
            && self.large_run_coords.is_empty()
            && self.logical_items.is_empty()
    }

    /// Clears all six side tables while preserving their backing `Vec` capacities.
    pub fn clear(&mut self) {
        self.cluster_style_indices.clear();
        self.ligature_advances.clear();
        self.large_cluster_byte_lens.clear();
        self.large_cluster_glyph_lens.clear();
        self.large_run_coords.clear();
        self.logical_items.clear();
    }

    /// Boxes `self` only when at least one side table is non-empty.
    #[inline]
    pub fn into_non_empty_box(self) -> Option<Box<Self>> {
        if self.is_empty() { None } else { Some(Box::new(self)) }
    }

    /// Exact Rust heap bytes owned by this boxed `ShapedRare` (struct plus all six `Vec` capacities).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + vec_heap_bytes(&self.cluster_style_indices)
            + vec_heap_bytes(&self.ligature_advances)
            + vec_heap_bytes(&self.large_cluster_byte_lens)
            + vec_heap_bytes(&self.large_cluster_glyph_lens)
            + vec_heap_bytes(&self.large_run_coords)
            + vec_heap_bytes(&self.logical_items)
    }
}

/// Immutable, `Send + Sync` Stage-1 shaped paragraph shared across width re-breaks via `Arc`.
/// Backed by `Vec`s so uniquely-owned evicted allocations retain capacity in the recycle pool.
///
/// Boxing the six always-empty-for-plain-ASCII tables into [`ShapedRare`] shrinks the inline
/// struct from `488 B` to `352 B` on 64-bit (`-136 B`, `-27.9%`) and from `248 B` to `180 B` on
/// 32-bit / `wasm32`. `normalized_coords` stays inline so variable-font labels do not allocate a
/// `ShapedRare` box.
#[derive(Debug)]
pub struct ShapedParagraph {
    pub text_len: u32,
    pub base_level: BidiLevel,
    pub quantize: bool,
    /// Conservative flag: `true` if shaping may have emitted a `.notdef` (glyph ID `0`).
    pub has_notdef: bool,
    pub runs: Vec<ShapedRun>,
    pub clusters: Vec<ShapedCluster>,
    pub glyphs: Vec<Glyph>,
    pub faces: Vec<ShapedFace>,
    pub font_metrics: Vec<FontMetrics>,
    pub normalized_coords: Vec<i16>,
    pub span_metrics: Vec<SpanStyleMetrics>,
    pub span_flags: Vec<u8>,
    /// Maps dense `style_index` -> caller-supplied `SpanInput::span_id`.
    pub style_span_ids: Vec<u32>,
    /// Dense primary `style_index` per run (parallel to `runs`).
    pub run_style_indices: Vec<u32>,
    /// Per-paragraph `(byte_start, base_level)` when paragraphs differ in base direction.
    pub para_base_levels: Vec<(u32, BidiLevel)>,
    /// Sorted `(cluster_idx, delta)` isolate depth events (`+1` for LRI/RLI/FSI, `-1` for PDI).
    pub isolate_events: Vec<(u32, i8)>,
    pub inline_boxes: Vec<ShapedInlineBox>,
    /// Sorted UAX #9 L1/X9 cluster entries (low 31 bits = index; bit 31 = `X9Transparent`).
    pub l1_resettable_clusters: Vec<u32>,
    /// Lazily boxed overflow, multi-span, ligature, and explicit `logical_items` tables (`None` when empty).
    pub rare: Option<Box<ShapedRare>>,
}

// Inline size guard: 488 B -> 352 B on 64-bit (-136 B); 248 B -> 180 B on 32-bit/wasm32 (-68 B).
const _: () = assert!(std::mem::size_of::<ShapedParagraph>() <= 352);

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ShapedParagraph>();
};

impl ShapedParagraph {
    /// Returns a shared empty [`Arc<ShapedParagraph>`] (zero allocation after first call).
    pub fn empty() -> Arc<Self> {
        static EMPTY: std::sync::OnceLock<Arc<ShapedParagraph>> = std::sync::OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| {
            Arc::new(Self {
                text_len: 0,
                base_level: BidiLevel::new(0),
                quantize: true,
                has_notdef: false,
                runs: Vec::new(),
                clusters: Vec::new(),
                glyphs: Vec::new(),
                faces: Vec::new(),
                font_metrics: Vec::new(),
                normalized_coords: Vec::new(),
                span_metrics: Vec::new(),
                span_flags: Vec::new(),
                style_span_ids: Vec::new(),
                run_style_indices: Vec::new(),
                para_base_levels: Vec::new(),
                isolate_events: Vec::new(),
                inline_boxes: Vec::new(),
                l1_resettable_clusters: Vec::new(),
                rare: None,
            })
        }))
    }

    /// Clears all backing arrays (releasing retained `FontBlob` handles) while preserving `Vec` capacities.
    pub fn clear(&mut self) {
        self.text_len = 0;
        self.base_level = BidiLevel::new(0);
        self.quantize = true;
        self.has_notdef = false;
        self.runs.clear();
        self.clusters.clear();
        self.glyphs.clear();
        self.faces.clear();
        self.font_metrics.clear();
        self.normalized_coords.clear();
        self.span_metrics.clear();
        self.span_flags.clear();
        self.style_span_ids.clear();
        self.run_style_indices.clear();
        self.para_base_levels.clear();
        self.isolate_events.clear();
        self.inline_boxes.clear();
        self.l1_resettable_clusters.clear();
        if let Some(rare) = self.rare.as_deref_mut() {
            rare.clear();
        }
    }

    #[inline] pub fn cluster_style_indices(&self) -> &[u32] { self.rare.as_deref().map_or(&[], |r| r.cluster_style_indices.as_slice()) }
    #[inline] pub fn ligature_advances(&self) -> &[(u32, f32)] { self.rare.as_deref().map_or(&[], |r| r.ligature_advances.as_slice()) }
    #[inline] pub fn large_cluster_byte_lens(&self) -> &[(u32, u32)] { self.rare.as_deref().map_or(&[], |r| r.large_cluster_byte_lens.as_slice()) }
    #[inline] pub fn large_cluster_glyph_lens(&self) -> &[(u32, u32)] { self.rare.as_deref().map_or(&[], |r| r.large_cluster_glyph_lens.as_slice()) }
    #[inline] pub fn large_run_coords(&self) -> &[(u32, u32, u32)] { self.rare.as_deref().map_or(&[], |r| r.large_run_coords.as_slice()) }
    #[inline] pub fn l1_resettable_clusters(&self) -> &[u32] { self.l1_resettable_clusters.as_slice() }
    #[inline] pub fn logical_items(&self) -> &[LogicalItem] { self.rare.as_deref().map_or(&[], |r| r.logical_items.as_slice()) }

    /// Logical item count (`runs.len()` when `inline_boxes` is empty and `logical_items` is elided).
    #[inline]
    pub fn logical_item_count(&self) -> usize {
        let explicit = self.logical_items();
        if explicit.is_empty() && self.inline_boxes.is_empty() { self.runs.len() } else { explicit.len() }
    }

    /// Logical item at `idx`, synthesizing `LogicalItem::TextRun(idx as u32)` when elided.
    #[inline]
    pub fn logical_item(&self, idx: usize) -> LogicalItem {
        let explicit = self.logical_items();
        if explicit.is_empty() && self.inline_boxes.is_empty() {
            debug_assert!(idx < self.runs.len());
            LogicalItem::TextRun(idx as u32)
        } else {
            explicit[idx]
        }
    }

    /// Returns the dense `style_index` of cluster `cluster_idx` in run `run_idx`.
    #[inline]
    pub fn cluster_style_index(&self, run_idx: usize, cluster_idx: usize) -> u32 {
        let csi = self.cluster_style_indices();
        if csi.is_empty() {
            self.run_style_indices.get(run_idx).copied().unwrap_or(0)
        } else {
            csi[cluster_idx]
        }
    }

    /// Returns the caller-supplied `span_id` for dense `style_index`.
    #[inline]
    pub fn caller_span_id(&self, style_index: u32) -> u32 {
        self.style_span_ids.get(style_index as usize).copied().unwrap_or(style_index)
    }

    /// Lossless UTF-8 byte length of cluster `cluster_idx`.
    #[inline]
    pub fn cluster_byte_len(&self, cluster_idx: usize) -> usize {
        let raw = self.clusters[cluster_idx].byte_len;
        if raw < u16::MAX {
            usize::from(raw)
        } else {
            let large = self.large_cluster_byte_lens();
            large
                .binary_search_by_key(&(cluster_idx as u32), |&(c, _)| c)
                .map_or(usize::from(raw), |p| large[p].1 as usize)
        }
    }

    /// Lossless UTF-8 byte range of cluster `cluster_idx`.
    #[inline]
    pub fn cluster_byte_range(&self, cluster_idx: usize) -> Range<usize> {
        let s = self.clusters[cluster_idx].byte_start as usize;
        s..(s + self.cluster_byte_len(cluster_idx))
    }

    /// Lossless glyph count of cluster `cluster_idx`.
    #[inline]
    pub fn cluster_glyph_len(&self, cluster_idx: usize) -> usize {
        let c = self.clusters[cluster_idx];
        if c.is_inline_glyph() {
            return 1;
        }
        let raw = c.glyph_len();
        if raw < u8::MAX as usize {
            raw
        } else {
            let large = self.large_cluster_glyph_lens();
            large
                .binary_search_by_key(&(cluster_idx as u32), |&(ci, _)| ci)
                .map_or(raw, |p| large[p].1 as usize)
        }
    }

    /// Lossless normalized variation coordinates slice for run `run_idx`.
    #[inline]
    pub fn run_coords(&self, run_idx: usize) -> &[i16] {
        let r = &self.runs[run_idx];
        if r.coords_start < u16::MAX {
            let s = usize::from(r.coords_start);
            &self.normalized_coords[s..s + usize::from(r.coords_len)]
        } else {
            let large = self.large_run_coords();
            if let Ok(p) = large.binary_search_by_key(&(run_idx as u32), |&(ri, _, _)| ri) {
                let (_, s, l) = large[p];
                &self.normalized_coords[s as usize..(s + l) as usize]
            } else {
                &[]
            }
        }
    }

    /// Returns the UAX #9 base embedding level of the paragraph containing `byte_offset`.
    #[inline]
    pub fn paragraph_level_at_byte(&self, byte_offset: u32) -> BidiLevel {
        if self.para_base_levels.is_empty() {
            return self.base_level;
        }
        let idx = self.para_base_levels.partition_point(|&(b, _)| b <= byte_offset);
        self.para_base_levels[idx.saturating_sub(1)].1
    }

    /// Returns the UAX #9 Rule L1 classification of `cluster_idx`.
    #[inline]
    pub fn l1_class(&self, cluster_idx: usize) -> L1Class {
        match self.clusters[cluster_idx].whitespace() {
            Whitespace::Space
            | Whitespace::IdeographicSpace
            | Whitespace::Tab
            | Whitespace::Newline
            | Whitespace::ControlWhitespace => L1Class::Resettable,
            Whitespace::NoBreakSpace => L1Class::Other,
            Whitespace::OtherSpaceSeparator | Whitespace::None => {
                let l1 = self.l1_resettable_clusters();
                if l1.is_empty() {
                    return L1Class::Other;
                }
                let target = (cluster_idx as u32) & L1_ENTRY_INDEX_MASK;
                match l1.binary_search_by_key(&target, |&entry| entry & L1_ENTRY_INDEX_MASK) {
                    Ok(pos) => {
                        if (l1[pos] & L1_ENTRY_X9_BIT) != 0 {
                            L1Class::X9Transparent
                        } else {
                            L1Class::Resettable
                        }
                    }
                    Err(_) => L1Class::Other,
                }
            }
        }
    }

    /// Whether cluster `cluster_idx` resets to the paragraph level under UAX #9 Rule L1.
    #[inline]
    pub fn is_l1_resettable(&self, cluster_idx: usize) -> bool {
        self.l1_class(cluster_idx) == L1Class::Resettable
    }

    /// Returns the exact atom advance for an atom starting at `start` (ending at `end`) with 0-ULP fidelity.
    #[inline]
    pub fn atom_raw_advance(&self, start: usize, end: usize) -> f32 {
        if end - start == 1 {
            return self.clusters[start].advance;
        }
        let ligs = self.ligature_advances();
        if let Ok(pos) = ligs.binary_search_by_key(&(start as u32), |&(c, _)| c) {
            return ligs[pos].1;
        }
        let c = self.clusters[start];
        if c.is_inline_glyph() {
            c.advance
        } else {
            let gs = c.glyph_data as usize;
            let gl = self.cluster_glyph_len(start);
            self.glyphs[gs..gs + gl].iter().map(|g| g.advance).sum()
        }
    }

    #[inline]
    pub fn span_text_wrap(&self, style_idx: u32) -> bool {
        self.span_flags.get(style_idx as usize).copied().unwrap_or(SPAN_FLAG_TEXT_WRAP) & SPAN_FLAG_TEXT_WRAP != 0
    }

    #[inline]
    pub fn span_overflow_wrap(&self, style_idx: u32) -> bool {
        self.span_flags.get(style_idx as usize).copied().unwrap_or(0) & SPAN_FLAG_OVERFLOW_WRAP != 0
    }

    #[inline]
    pub fn span_preserve_ws(&self, style_idx: u32) -> bool {
        self.span_flags.get(style_idx as usize).copied().unwrap_or(SPAN_FLAG_PRESERVE_WS) & SPAN_FLAG_PRESERVE_WS != 0
    }

    /// Exact Rust heap bytes owned by this [`ShapedParagraph`] (excluding shared `FontBlob` bytes).
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + vec_heap_bytes(&self.runs)
            + vec_heap_bytes(&self.clusters)
            + vec_heap_bytes(&self.glyphs)
            + vec_heap_bytes(&self.faces)
            + vec_heap_bytes(&self.font_metrics)
            + vec_heap_bytes(&self.normalized_coords)
            + vec_heap_bytes(&self.span_metrics)
            + vec_heap_bytes(&self.span_flags)
            + vec_heap_bytes(&self.style_span_ids)
            + vec_heap_bytes(&self.run_style_indices)
            + vec_heap_bytes(&self.para_base_levels)
            + vec_heap_bytes(&self.isolate_events)
            + vec_heap_bytes(&self.inline_boxes)
            + vec_heap_bytes(&self.l1_resettable_clusters)
            + self.rare.as_deref().map_or(0, ShapedRare::heap_bytes)
    }
}

/// Mutable Stage-1 builder finalized into an immutable [`Arc<ShapedParagraph>`].
pub struct ShapedParagraphBuilder {
    pub text_len: u32,
    pub base_level: BidiLevel,
    pub quantize: bool,
    pub has_notdef: bool,
    pub runs: Vec<ShapedRun>,
    pub run_style_indices: Vec<u32>,
    pub clusters: Vec<ShapedCluster>,
    pub glyphs: Vec<Glyph>,
    pub faces: Vec<ShapedFace>,
    pub font_metrics: Vec<FontMetrics>,
    pub normalized_coords: Vec<i16>,
    pub span_metrics: Vec<SpanStyleMetrics>,
    pub span_flags: Vec<u8>,
    pub style_span_ids: Vec<u32>,
    pub cluster_style_indices: Vec<u32>,
    pub has_multi_span_cluster: bool,
    pub(super) expected_clusters: u32,
    pub ligature_advances: Vec<(u32, f32)>,
    pub large_cluster_byte_lens: Vec<(u32, u32)>,
    pub large_cluster_glyph_lens: Vec<(u32, u32)>,
    pub large_run_coords: Vec<(u32, u32, u32)>,
    pub para_base_levels: Vec<(u32, BidiLevel)>,
    pub l1_resettable_clusters: Vec<u32>,
    pub isolate_events: Vec<(u32, i8)>,
}

impl ShapedParagraphBuilder {
    pub fn new(text_len: u32, base_level: BidiLevel, quantize: bool) -> Self {
        Self {
            text_len,
            base_level,
            quantize,
            has_notdef: false,
            runs: Vec::new(),
            run_style_indices: Vec::new(),
            clusters: Vec::new(),
            glyphs: Vec::new(),
            faces: Vec::new(),
            font_metrics: Vec::new(),
            normalized_coords: Vec::new(),
            span_metrics: Vec::new(),
            span_flags: Vec::new(),
            style_span_ids: Vec::new(),
            cluster_style_indices: Vec::new(),
            has_multi_span_cluster: false,
            expected_clusters: 0,
            ligature_advances: Vec::new(),
            large_cluster_byte_lens: Vec::new(),
            large_cluster_glyph_lens: Vec::new(),
            large_run_coords: Vec::new(),
            para_base_levels: Vec::new(),
            l1_resettable_clusters: Vec::new(),
            isolate_events: Vec::new(),
        }
    }

    /// Constructs a builder reusing a uniquely-owned `Arc<ShapedParagraph>` allocation and its
    /// backing `Vec` capacities, falling back to an empty builder when absent or shared.
    pub(super) fn from_recycled(
        text_len: u32,
        base_level: BidiLevel,
        quantize: bool,
        recycled: Option<Arc<ShapedParagraph>>,
    ) -> (Self, Option<Arc<ShapedParagraph>>, Vec<ShapedInlineBox>, Vec<LogicalItem>) {
        let Some(mut arc) = recycled else {
            return (Self::new(text_len, base_level, quantize), None, Vec::new(), Vec::new());
        };
        let Some(inner) = Arc::get_mut(&mut arc) else {
            return (Self::new(text_len, base_level, quantize), None, Vec::new(), Vec::new());
        };
        inner.clear();
        // Leave any empty `Box<ShapedRare>` shell on `inner.rare` so `finish_ordered_into` can
        // reuse the box allocation when the next paragraph is also rare, or drop it when plain.
        let (
            cluster_style_indices,
            ligature_advances,
            large_cluster_byte_lens,
            large_cluster_glyph_lens,
            large_run_coords,
            logical_items,
        ) = match inner.rare.as_deref_mut() {
            Some(rare) => (
                std::mem::take(&mut rare.cluster_style_indices),
                std::mem::take(&mut rare.ligature_advances),
                std::mem::take(&mut rare.large_cluster_byte_lens),
                std::mem::take(&mut rare.large_cluster_glyph_lens),
                std::mem::take(&mut rare.large_run_coords),
                std::mem::take(&mut rare.logical_items),
            ),
            None => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };
        let builder = Self {
            text_len,
            base_level,
            quantize,
            has_notdef: false,
            runs: std::mem::take(&mut inner.runs),
            run_style_indices: std::mem::take(&mut inner.run_style_indices),
            clusters: std::mem::take(&mut inner.clusters),
            glyphs: std::mem::take(&mut inner.glyphs),
            faces: std::mem::take(&mut inner.faces),
            font_metrics: std::mem::take(&mut inner.font_metrics),
            normalized_coords: std::mem::take(&mut inner.normalized_coords),
            span_metrics: std::mem::take(&mut inner.span_metrics),
            span_flags: std::mem::take(&mut inner.span_flags),
            style_span_ids: std::mem::take(&mut inner.style_span_ids),
            cluster_style_indices,
            has_multi_span_cluster: false,
            expected_clusters: 0,
            ligature_advances,
            large_cluster_byte_lens,
            large_cluster_glyph_lens,
            large_run_coords,
            para_base_levels: std::mem::take(&mut inner.para_base_levels),
            l1_resettable_clusters: std::mem::take(&mut inner.l1_resettable_clusters),
            isolate_events: std::mem::take(&mut inner.isolate_events),
        };
        let inline_boxes = std::mem::take(&mut inner.inline_boxes);
        (builder, Some(arc), inline_boxes, logical_items)
    }

    /// Materializes `cluster_style_indices` on the first per-cluster style mismatch, backfilling
    /// completed runs from `run_style_indices` and the active run's `0..cur_clusters` prefix with
    /// `cur_run_style`. Preserves existing capacity on recycled builders and sizes fresh builders
    /// exactly to `expected_clusters`.
    #[cold]
    #[inline(never)]
    pub(super) fn enable_cluster_styles(&mut self, cur_clusters: usize, cur_run_style: u32) {
        debug_assert!(!self.has_multi_span_cluster);
        debug_assert!(self.cluster_style_indices.is_empty());
        debug_assert_eq!(self.runs.len(), self.run_style_indices.len());
        debug_assert!(self.runs.last().map_or(0, |r| r.cluster_end as usize) <= cur_clusters);
        let expected = self.expected_clusters as usize;
        if expected > 0 {
            let target = expected.max(cur_clusters);
            if self.cluster_style_indices.capacity() < target {
                self.cluster_style_indices
                    .reserve_exact(target - self.cluster_style_indices.len());
            }
        } else if self.cluster_style_indices.capacity() < cur_clusters {
            self.cluster_style_indices
                .reserve(cur_clusters - self.cluster_style_indices.len());
        }
        for (run, &style_idx) in self.runs.iter().zip(&self.run_style_indices) {
            self.cluster_style_indices.resize(run.cluster_end as usize, style_idx);
        }
        self.cluster_style_indices.resize(cur_clusters, cur_run_style);
        self.has_multi_span_cluster = true;
    }

    /// Records `c_style` for the cluster appended at `cluster_idx`, lazily backfilling prior
    /// clusters on the first mismatch against `run_style_idx` when `track_styles` is enabled.
    #[inline]
    pub(super) fn push_cluster_style(
        &mut self,
        track_styles: bool,
        cluster_idx: usize,
        run_style_idx: u32,
        c_style: u32,
        run_multi_span: &mut bool,
    ) {
        if c_style != run_style_idx {
            *run_multi_span = true;
            if !self.has_multi_span_cluster {
                if track_styles {
                    self.enable_cluster_styles(cluster_idx, run_style_idx);
                } else {
                    self.has_multi_span_cluster = true;
                }
            }
        }
        if track_styles && self.has_multi_span_cluster {
            self.cluster_style_indices.push(c_style);
        }
    }

    pub fn intern_face(&mut self, face: ShapedFace) -> u32 {
        if let Some(pos) = self.faces.iter().position(|f| {
            f.blob.id() == face.blob.id() && f.index == face.index && f.synthesis == face.synthesis
        }) {
            return pos as u32;
        }
        let id = self.faces.len() as u32;
        self.faces.push(face);
        id
    }

    pub fn intern_metrics(&mut self, metrics: FontMetrics) -> u32 {
        if let Some(pos) = self.font_metrics.iter().position(|m| m == &metrics) {
            return pos as u32;
        }
        let id = self.font_metrics.len() as u32;
        self.font_metrics.push(metrics);
        id
    }

    pub fn push_coords(&mut self, run_idx: u32, coords: &[F2Dot14]) -> (u16, u16) {
        let start = self.normalized_coords.len();
        let len = coords.len();
        self.normalized_coords.extend(coords.iter().map(|c| c.to_raw()));
        if start < u16::MAX as usize && len <= u16::MAX as usize {
            (start as u16, len as u16)
        } else {
            self.large_run_coords.push((run_idx, start as u32, len as u32));
            (u16::MAX, 0)
        }
    }

    /// Finalizes the builder, interleaving `inline_boxes` into `logical_items` in byte order.
    pub fn finish(self, inline_boxes: &[InlineBox]) -> Arc<ShapedParagraph> {
        let text_len = self.text_len as usize;
        let clusters = &self.clusters;
        let large_lens = &self.large_cluster_byte_lens;
        let snap_box_index = |raw: usize| -> usize {
            let clamped = raw.min(text_len);
            if clamped == 0 || clamped == text_len || clusters.is_empty() {
                return clamped;
            }
            let pos = clusters.partition_point(|c| (c.byte_start as usize) <= clamped);
            if pos == 0 {
                return 0;
            }
            let mut idx = pos - 1;
            let c = clusters[idx];
            let c_start = c.byte_start as usize;
            let c_len = if c.byte_len < u16::MAX {
                usize::from(c.byte_len)
            } else {
                large_lens
                    .binary_search_by_key(&(idx as u32), |&(ci, _)| ci)
                    .map_or(usize::from(c.byte_len), |p| large_lens[p].1 as usize)
            };
            let c_end = c_start.saturating_add(c_len);
            if clamped >= c_end {
                return c_end;
            }
            while idx > 0 && !clusters[idx].is_grapheme_start() {
                idx -= 1;
            }
            clusters[idx].byte_start as usize
        };
        if inline_boxes.is_empty()
            || (inline_boxes.iter().all(|b| snap_box_index(b.index) == b.index)
                && inline_boxes.windows(2).all(|w| w[0].index <= w[1].index))
        {
            self.finish_ordered_into(inline_boxes, None, Vec::new(), Vec::new())
        } else {
            let mut v: Vec<InlineBox> = inline_boxes
                .iter()
                .copied()
                .map(|mut b| {
                    b.index = snap_box_index(b.index);
                    b
                })
                .collect();
            rune_core::sort::sort_by_u64_key_stable(&mut v, |b| b.index as u64);
            self.finish_ordered_into(&v, None, Vec::new(), Vec::new())
        }
    }

    /// Finalizes the builder, snapping `inline_boxes` to UAX #29 grapheme starts in `text`
    /// (matching `shaper::window::itemize_segments_into`) before stable-sorting and interleaving,
    /// writing back into `recycled_arc` / `shaped_boxes` / `logical_items` when provided.
    pub(super) fn finish_with_graphemes_into(
        self,
        text: &str,
        infos: &[CharInfo],
        inline_boxes: &[InlineBox],
        recycled_arc: Option<Arc<ShapedParagraph>>,
        shaped_boxes: Vec<ShapedInlineBox>,
        logical_items: Vec<LogicalItem>,
    ) -> Arc<ShapedParagraph> {
        debug_assert_eq!(self.text_len as usize, text.len());
        if inline_boxes.is_empty() {
            return self.finish_ordered_into(
                inline_boxes, recycled_arc, shaped_boxes, logical_items,
            );
        }
        let sorted = inline_boxes.windows(2).all(|w| w[0].index <= w[1].index);
        if sorted
            && snap_sorted_offsets(
                text, 0, infos, inline_boxes, |b| b.index, |b, snapped| b.index == snapped,
            )
        {
            return self.finish_ordered_into(
                inline_boxes, recycled_arc, shaped_boxes, logical_items,
            );
        }
        assert!(u32::try_from(inline_boxes.len()).is_ok(), "inline_boxes length exceeds u32::MAX");
        let mut order: Vec<(u64, u32)> =
            inline_boxes.iter().enumerate().map(|(i, b)| (b.index as u64, i as u32)).collect();
        if !sorted {
            rune_core::sort::sort_u64_u32_pairs(&mut order);
        }
        snap_sorted_offsets(text, 0, infos, order.iter_mut(), |p| p.0 as usize, |p, snapped| {
            p.0 = snapped as u64;
            true
        });
        // Re-sort by `(snapped, orig_index)` so inverted raw offsets collapsing into one grapheme
        // cluster keep caller order (matching `finish`).
        if !sorted {
            rune_core::sort::sort_u64_u32_pairs(&mut order);
        }
        let boxes: Vec<InlineBox> = order
            .into_iter()
            .map(|(snapped, i)| {
                let mut b = inline_boxes[i as usize];
                b.index = snapped as usize;
                b
            })
            .collect();
        self.finish_ordered_into(&boxes, recycled_arc, shaped_boxes, logical_items)
    }

    #[inline(never)]
    fn finish_ordered_into(
        mut self,
        ordered_boxes: &[InlineBox],
        mut recycled_arc: Option<Arc<ShapedParagraph>>,
        mut shaped_boxes: Vec<ShapedInlineBox>,
        mut logical_items: Vec<LogicalItem>,
    ) -> Arc<ShapedParagraph> {
        let box_len = ordered_boxes.len();
        let is_fresh = recycled_arc.is_none();
        shaped_boxes.clear();
        logical_items.clear();
        if box_len > 0 {
            let item_len = self.runs.len() + box_len;
            if is_fresh {
                shaped_boxes.reserve_exact(box_len);
                logical_items.reserve_exact(item_len);
            } else {
                shaped_boxes.reserve(box_len);
                logical_items.reserve(item_len);
            }
            let has_runs = !self.runs.is_empty();
            let mut box_iter = ordered_boxes.iter().copied().enumerate().peekable();
            for (run_idx, run) in self.runs.iter().enumerate() {
                let prev_lvl = if run_idx > 0 { self.runs[run_idx - 1].bidi_level } else { self.base_level };
                while let Some(&(bi, ib)) = box_iter.peek() {
                    if ib.index <= run.byte_start as usize {
                        shaped_boxes.push(place_inline_box(ib, prev_lvl, 0, &self.span_metrics, self.quantize));
                        if !has_runs || !ib.is_transparent_overlay() {
                            logical_items.push(LogicalItem::InlineBox(bi as u32));
                        }
                        box_iter.next();
                    } else {
                        break;
                    }
                }
                logical_items.push(LogicalItem::TextRun(run_idx as u32));
            }
            let last_lvl = self.runs.last().map_or(self.base_level, |r| r.bidi_level);
            for (bi, ib) in box_iter {
                shaped_boxes.push(place_inline_box(ib, last_lvl, 0, &self.span_metrics, self.quantize));
                if !has_runs || !ib.is_transparent_overlay() {
                    logical_items.push(LogicalItem::InlineBox(bi as u32));
                }
            }
        }

        if !self.has_multi_span_cluster {
            self.cluster_style_indices.clear();
            if self.cluster_style_indices.capacity() > 0 {
                self.cluster_style_indices.shrink_to(0);
            }
        }
        if is_fresh {
            if self.runs.capacity() > self.runs.len() {
                self.runs.shrink_to_fit();
            }
            if self.run_style_indices.capacity() > self.run_style_indices.len() {
                self.run_style_indices.shrink_to_fit();
            }
        }

        let rare_data = ShapedRare {
            cluster_style_indices: self.cluster_style_indices,
            ligature_advances: self.ligature_advances,
            large_cluster_byte_lens: self.large_cluster_byte_lens,
            large_cluster_glyph_lens: self.large_cluster_glyph_lens,
            large_run_coords: self.large_run_coords,
            logical_items,
        };
        let rare = if rare_data.is_empty() {
            None
        } else if let Some(mut recycled_box) =
            recycled_arc.as_mut().and_then(Arc::get_mut).and_then(|slot| slot.rare.take())
        {
            *recycled_box = rare_data;
            Some(recycled_box)
        } else {
            Some(Box::new(rare_data))
        };

        let shaped = ShapedParagraph {
            text_len: self.text_len,
            base_level: self.base_level,
            quantize: self.quantize,
            has_notdef: self.has_notdef,
            runs: self.runs,
            clusters: self.clusters,
            glyphs: self.glyphs,
            faces: self.faces,
            font_metrics: self.font_metrics,
            normalized_coords: self.normalized_coords,
            span_metrics: self.span_metrics,
            span_flags: self.span_flags,
            style_span_ids: self.style_span_ids,
            run_style_indices: self.run_style_indices,
            para_base_levels: self.para_base_levels,
            isolate_events: self.isolate_events,
            inline_boxes: shaped_boxes,
            l1_resettable_clusters: self.l1_resettable_clusters,
            rare,
        };
        if let Some(mut arc) = recycled_arc
            && let Some(slot) = Arc::get_mut(&mut arc)
        {
            *slot = shaped;
            return arc;
        }
        Arc::new(shaped)
    }
}

/// Snaps ascending byte offsets in `sorted` to the byte start of their owning UAX #29 grapheme
/// cluster within `slice` (starting at `base_byte`, paired with one [`CharInfo`] per scalar).
///
/// Offsets `<= base_byte` clamp to `base_byte`; offsets `>= base_byte + slice.len()` clamp to
/// `base_byte + slice.len()`. Stops early and returns `false` if `visit` returns `false`.
pub(super) fn snap_sorted_offsets<T>(
    slice: &str,
    base_byte: usize,
    infos: &[CharInfo],
    sorted: impl IntoIterator<Item = T>,
    mut offset_of: impl FnMut(&T) -> usize,
    mut visit: impl FnMut(T, usize) -> bool,
) -> bool {
    let end_byte = base_byte + slice.len();
    let mut iter = sorted.into_iter().peekable();
    let mut cur_g_byte = base_byte;
    for (ci, (rel_bi, _)) in slice.char_indices().enumerate() {
        if iter.peek().is_none() {
            return true;
        }
        let bi = base_byte + rel_bi;
        while let Some(item) = iter.next_if(|item| offset_of(item) < bi) {
            if !visit(item, cur_g_byte) {
                return false;
            }
        }
        if ci == 0 || infos[ci].is_grapheme_start() {
            cur_g_byte = bi;
        }
        while let Some(item) = iter.next_if(|item| offset_of(item) == bi) {
            if !visit(item, cur_g_byte) {
                return false;
            }
        }
    }
    for item in iter {
        let snapped = if offset_of(&item) >= end_byte { end_byte } else { cur_g_byte };
        if !visit(item, snapped) {
            return false;
        }
    }
    true
}

fn place_inline_box(
    ib: InlineBox,
    bidi_level: BidiLevel,
    span_id: u32,
    span_metrics: &[SpanStyleMetrics],
    quantize: bool,
) -> ShapedInlineBox {
    let ascent = ib.baseline.unwrap_or(ib.height);
    let descent = ib.height - ascent;
    let parent = span_metrics.get(span_id as usize).copied().unwrap_or_default();
    let align_shift = match ib.vertical_align.alignment {
        AlignmentBaseline::Baseline => 0.0,
        AlignmentBaseline::TextTop => parent.ascent - ascent,
        AlignmentBaseline::TextBottom => descent - parent.descent,
        AlignmentBaseline::Middle => (parent.ascent * 0.56) / 2.0 - (ascent - descent) / 2.0,
    };
    let base_shift = match ib.vertical_align.shift {
        BaselineShift::Zero | BaselineShift::Top | BaselineShift::Bottom => 0.0,
        BaselineShift::Length(len) => len,
        BaselineShift::Sub => -(parent.ascent / 4.0),
        BaselineShift::Super => parent.ascent / 2.5,
    };
    let raw = parent.baseline_offset + align_shift + base_shift;
    let baseline_offset = if quantize { raw.round() } else { raw };
    ShapedInlineBox { inline_box: ib, bidi_level, span_id, ascent, descent, baseline_offset }
}

#[cfg(test)]
#[path = "shaped_tests.rs"]
mod tests;
