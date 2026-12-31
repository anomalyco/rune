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
use super::{BidiLevel, FontMetrics, InlineBox};

mod cold;

pub(super) use cold::snap_sorted_offsets;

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
pub const RUN_FLAG_IS_CJK: u16 = 1 << 2;
/// Set when shaping already positioned combining marks (active `GPOS` `mark` + `mkmk`, or
/// Thai/Lao script shaping), so the post-shaping bbox mark-stacking guard leaves `y` untouched.
pub const RUN_FLAG_HAS_MARK_POS: u16 = 1 << 3;
/// Bit shift and mask for the 4-bit baseline-calibration script bucket (`0` = Latin/Common).
pub(crate) const RUN_FLAG_SCRIPT_SHIFT: u16 = 4;
pub(crate) const RUN_FLAG_SCRIPT_MASK: u16 = 0x0f << RUN_FLAG_SCRIPT_SHIFT;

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

    #[inline]
    pub const fn has_mark_pos(&self) -> bool {
        (self.flags & RUN_FLAG_HAS_MARK_POS) != 0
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
        cold::clear_rare(self);
    }

    /// Boxes `self` only when at least one side table is non-empty.
    #[inline]
    pub fn into_non_empty_box(self) -> Option<Box<Self>> {
        if self.is_empty() { None } else { Some(Box::new(self)) }
    }

    /// Exact Rust heap bytes owned by this boxed `ShapedRare` (struct plus all six `Vec` capacities).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        cold::rare_heap_bytes(self)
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
        Arc::clone(EMPTY.get_or_init(cold::init_empty))
    }

    /// Clears all backing arrays (releasing retained `FontBlob` handles) while preserving `Vec` capacities.
    pub fn clear(&mut self) {
        cold::clear_paragraph(self);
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
            cold::lookup_large_len(self.large_cluster_byte_lens(), cluster_idx, usize::from(raw))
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
            cold::lookup_large_len(self.large_cluster_glyph_lens(), cluster_idx, raw)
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
            cold::lookup_large_run_coords(self, run_idx)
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
                cold::lookup_l1_class(l1, cluster_idx)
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
        cold::multi_cluster_atom_advance(self, start)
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
        cold::paragraph_heap_bytes(self)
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
        match recycled {
            Some(arc) => cold::from_recycled_arc(text_len, base_level, quantize, arc),
            None => (Self::new(text_len, base_level, quantize), None, Vec::new(), Vec::new()),
        }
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
        if inline_boxes.is_empty() {
            return self.finish_ordered_into(inline_boxes, None, Vec::new(), Vec::new());
        }
        cold::finish_with_inline_boxes(self, inline_boxes)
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
        if !inline_boxes.is_empty()
            && let Some(boxes) = cold::prepare_grapheme_inline_boxes(text, infos, inline_boxes)
        {
            return self.finish_ordered_into(&boxes, recycled_arc, shaped_boxes, logical_items);
        }
        self.finish_ordered_into(inline_boxes, recycled_arc, shaped_boxes, logical_items)
    }

    #[inline(never)]
    fn finish_ordered_into(
        mut self,
        ordered_boxes: &[InlineBox],
        mut recycled_arc: Option<Arc<ShapedParagraph>>,
        mut shaped_boxes: Vec<ShapedInlineBox>,
        mut logical_items: Vec<LogicalItem>,
    ) -> Arc<ShapedParagraph> {
        let is_fresh = recycled_arc.is_none();
        shaped_boxes.clear();
        logical_items.clear();
        if !ordered_boxes.is_empty() {
            cold::interleave_inline_boxes(
                &self, ordered_boxes, is_fresh, &mut shaped_boxes, &mut logical_items,
            );
        }

        if (!self.has_multi_span_cluster && self.cluster_style_indices.capacity() > 0)
            || (is_fresh
                && (self.runs.capacity() > self.runs.len()
                    || self.run_style_indices.capacity() > self.run_style_indices.len()))
        {
            cold::trim_before_finish(&mut self, is_fresh);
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
        } else {
            Some(cold::box_rare(rare_data, &mut recycled_arc))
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

#[cfg(test)]
#[path = "shaped_tests.rs"]
mod tests;
