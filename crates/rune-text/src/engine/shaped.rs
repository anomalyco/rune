//! Stage-1 immutable, `Send + Sync` [`ShapedParagraph`] and compact flat arrays:
//! `ShapedRun` (`56 B`), `ShapedCluster` (`16 B`), `Glyph` (`16 B`), and exact [`ShapedParagraph::heap_bytes`].

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FamilyId;
use crate::fonts::locale::Synthesis;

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

/// Immutable, `Send + Sync` Stage-1 shaped paragraph shared across width re-breaks via `Arc`.
#[derive(Debug)]
pub struct ShapedParagraph {
    pub text_len: u32,
    pub base_level: BidiLevel,
    pub quantize: bool,
    pub runs: Box<[ShapedRun]>,
    pub clusters: Box<[ShapedCluster]>,
    pub glyphs: Box<[Glyph]>,
    pub faces: Box<[ShapedFace]>,
    pub font_metrics: Box<[FontMetrics]>,
    pub normalized_coords: Box<[i16]>,
    pub span_metrics: Box<[SpanStyleMetrics]>,
    pub span_flags: Box<[u8]>,
    /// Empty when every cluster in every run shares its run's `span_id`; otherwise 1:1 with `clusters`.
    pub cluster_span_ids: Box<[u32]>,
    /// Non-empty when a multi-grapheme ligature cluster spans >1 grapheme; stores exact unsplit
    /// atom advance for cluster `0` of each ligature so line totals have 0-ULP drift.
    pub ligature_advances: Box<[(u32, f32)]>,
    pub inline_boxes: Box<[ShapedInlineBox]>,
    pub logical_items: Box<[LogicalItem]>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ShapedParagraph>();
};

impl ShapedParagraph {
    /// Returns the `span_id` (style index) of cluster `cluster_idx` in `run`.
    #[inline]
    pub fn cluster_span_id(&self, run: &ShapedRun, cluster_idx: usize) -> u32 {
        if self.cluster_span_ids.is_empty() {
            run.span_id
        } else {
            self.cluster_span_ids[cluster_idx]
        }
    }

    /// Returns the exact atom advance for an atom starting at `start` (ending at `end`, where
    /// `start + 1..end` are `LIGATURE_CONT` clusters) with 0-ULP fidelity to `harfrust`.
    #[inline]
    pub fn atom_raw_advance(&self, start: usize, end: usize) -> f32 {
        if end - start == 1 {
            return self.clusters[start].advance;
        }
        if let Ok(pos) = self.ligature_advances.binary_search_by_key(&(start as u32), |&(c, _)| c) {
            return self.ligature_advances[pos].1;
        }
        let c = self.clusters[start];
        if c.is_inline_glyph() {
            c.advance
        } else {
            let gs = c.glyph_data as usize;
            let gl = c.glyph_len();
            self.glyphs[gs..gs + gl].iter().map(|g| g.advance).sum()
        }
    }

    #[inline]
    pub fn span_text_wrap(&self, span_idx: u32) -> bool {
        self.span_flags.get(span_idx as usize).copied().unwrap_or(SPAN_FLAG_TEXT_WRAP) & SPAN_FLAG_TEXT_WRAP != 0
    }

    #[inline]
    pub fn span_overflow_wrap(&self, span_idx: u32) -> bool {
        self.span_flags.get(span_idx as usize).copied().unwrap_or(0) & SPAN_FLAG_OVERFLOW_WRAP != 0
    }

    #[inline]
    pub fn span_preserve_ws(&self, span_idx: u32) -> bool {
        self.span_flags.get(span_idx as usize).copied().unwrap_or(SPAN_FLAG_PRESERVE_WS) & SPAN_FLAG_PRESERVE_WS != 0
    }

    /// Exact Rust heap bytes owned by this [`ShapedParagraph`] (excluding shared `FontBlob` bytes).
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.runs)
            + std::mem::size_of_val(&*self.clusters)
            + std::mem::size_of_val(&*self.glyphs)
            + std::mem::size_of_val(&*self.faces)
            + std::mem::size_of_val(&*self.font_metrics)
            + std::mem::size_of_val(&*self.normalized_coords)
            + std::mem::size_of_val(&*self.span_metrics)
            + std::mem::size_of_val(&*self.span_flags)
            + std::mem::size_of_val(&*self.cluster_span_ids)
            + std::mem::size_of_val(&*self.ligature_advances)
            + std::mem::size_of_val(&*self.inline_boxes)
            + std::mem::size_of_val(&*self.logical_items)
    }
}

/// Mutable Stage-1 builder finalized into an immutable [`Arc<ShapedParagraph>`].
pub struct ShapedParagraphBuilder {
    pub text_len: u32,
    pub base_level: BidiLevel,
    pub quantize: bool,
    pub runs: Vec<ShapedRun>,
    pub clusters: Vec<ShapedCluster>,
    pub glyphs: Vec<Glyph>,
    pub faces: Vec<ShapedFace>,
    pub font_metrics: Vec<FontMetrics>,
    pub normalized_coords: Vec<i16>,
    pub span_metrics: Vec<SpanStyleMetrics>,
    pub span_flags: Vec<u8>,
    pub cluster_span_ids: Vec<u32>,
    pub has_multi_span_cluster: bool,
    pub ligature_advances: Vec<(u32, f32)>,
}

impl ShapedParagraphBuilder {
    pub fn new(text_len: u32, base_level: BidiLevel, quantize: bool) -> Self {
        Self {
            text_len,
            base_level,
            quantize,
            runs: Vec::new(),
            clusters: Vec::new(),
            glyphs: Vec::new(),
            faces: Vec::new(),
            font_metrics: Vec::new(),
            normalized_coords: Vec::new(),
            span_metrics: Vec::new(),
            span_flags: Vec::new(),
            cluster_span_ids: Vec::new(),
            has_multi_span_cluster: false,
            ligature_advances: Vec::new(),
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

    pub fn push_coords(&mut self, coords: &[harfrust::NormalizedCoord]) -> (u16, u16) {
        let start = self.normalized_coords.len() as u16;
        self.normalized_coords.extend(coords.iter().map(|c| c.to_bits()));
        (start, coords.len() as u16)
    }

    /// Finalizes the builder, interleaving `inline_boxes` into `logical_items` in byte order.
    pub fn finish(self, inline_boxes: &[InlineBox]) -> Arc<ShapedParagraph> {
        let mut shaped_boxes = Vec::with_capacity(inline_boxes.len());
        let mut logical_items = Vec::with_capacity(self.runs.len() + inline_boxes.len());

        let mut box_iter = inline_boxes.iter().enumerate().peekable();
        for (run_idx, run) in self.runs.iter().enumerate() {
            let prev_lvl = if run_idx > 0 { self.runs[run_idx - 1].bidi_level } else { BidiLevel::new(0) };
            while let Some(&(bi, ib)) = box_iter.peek() {
                if ib.index <= run.byte_start as usize {
                    shaped_boxes.push(place_inline_box(*ib, prev_lvl, 0, &self.span_metrics, self.quantize));
                    logical_items.push(LogicalItem::InlineBox(bi as u32));
                    box_iter.next();
                } else {
                    break;
                }
            }
            logical_items.push(LogicalItem::TextRun(run_idx as u32));
        }
        let last_lvl = self.runs.last().map_or(BidiLevel::new(0), |r| r.bidi_level);
        for (bi, ib) in box_iter {
            shaped_boxes.push(place_inline_box(*ib, last_lvl, 0, &self.span_metrics, self.quantize));
            logical_items.push(LogicalItem::InlineBox(bi as u32));
        }

        let cluster_span_ids = if self.has_multi_span_cluster {
            self.cluster_span_ids.into_boxed_slice()
        } else {
            Box::new([])
        };

        Arc::new(ShapedParagraph {
            text_len: self.text_len,
            base_level: self.base_level,
            quantize: self.quantize,
            runs: self.runs.into_boxed_slice(),
            clusters: self.clusters.into_boxed_slice(),
            glyphs: self.glyphs.into_boxed_slice(),
            faces: self.faces.into_boxed_slice(),
            font_metrics: self.font_metrics.into_boxed_slice(),
            normalized_coords: self.normalized_coords.into_boxed_slice(),
            span_metrics: self.span_metrics.into_boxed_slice(),
            span_flags: self.span_flags.into_boxed_slice(),
            cluster_span_ids,
            ligature_advances: self.ligature_advances.into_boxed_slice(),
            inline_boxes: shaped_boxes.into_boxed_slice(),
            logical_items: logical_items.into_boxed_slice(),
        })
    }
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