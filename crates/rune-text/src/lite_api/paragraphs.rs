//! By-paragraph layout storage (`ParagraphLayout`, `Paragraph`, `ResolvedParagraph`, `TextLayout`).

use std::num::NonZeroU64;
use std::ops::{Deref, Range};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::Affinity;

use super::dir::Flow;
use super::engine::{Alignment, BrokenParagraph};
use super::flow::{Piece, TextFlow};
use super::layout::ColumnLayout;
use super::measurer::{CustomTextLayout, MeasuredText};
use super::span::SpanProof;

static NEXT_PARA_LAYOUT_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct AsciiLine {
    pub advance: [f32; 95],
    pub height: f32,
    pub fixed_pitch: bool,
}

impl AsciiLine {
    pub fn exact_char_advance(&self, b: u8, _next: Option<u8>) -> f32 {
        if (32..=126).contains(&b) { self.advance[(b - 32) as usize] } else { 0.0 }
    }

    #[doc(hidden)]
    #[inline]
    pub fn box_bounds(&self) -> [f32; 2] { [0.0, self.height] }

    #[doc(hidden)]
    #[inline]
    pub fn waiting_ltr_advances(&self, _words: &str) -> Option<(Rc<[f32]>, f32)> { None }

    #[doc(hidden)]
    pub fn for_each_waiting_char_advance(
        &self,
        _words: &str,
        _after: Option<&str>,
        _f: impl FnMut(usize, usize, f32) -> bool,
    ) -> bool {
        false
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedLineWidget {
    pub child: u32,
    pub y: f32,
    pub height: f32,
}

#[doc(hidden)]
#[derive(Clone)]
pub struct Paragraph {
    pub layout: Rc<BrokenParagraph>,
    pub height: f32,
    pub lines: u32,
    pub(super) raw_start: u32,
    pub(super) raw_end: u32,
    pub(super) raw_y: f32,
    flow: Flow,
    shaped: bool,
    run: bool,
}

impl Paragraph {
    pub(super) fn from_broken(layout: Rc<BrokenParagraph>, start: usize, end: usize, y: f32) -> Self {
        let height = layout.height;
        let lines = layout.len().min(u32::MAX as usize) as u32;
        Self {
            layout,
            height,
            lines,
            raw_start: start.min(u32::MAX as usize) as u32,
            raw_end: end.min(u32::MAX as usize) as u32,
            raw_y: y,
            flow: Flow::Ltr,
            shaped: true,
            run: false,
        }
    }

    #[inline] pub const fn is_blank(&self) -> bool { self.raw_start == self.raw_end }
    #[inline] pub const fn byte_len(&self) -> usize { self.raw_end.saturating_sub(self.raw_start) as usize }
    #[doc(hidden)] #[inline] pub fn set_raw_y_for_test(&mut self, y: f32) { self.raw_y = y; }
    #[inline] pub const fn flow(&self) -> Flow { self.flow }
    #[inline] pub const fn is_shaped(&self) -> bool { self.shaped }
    #[doc(hidden)] #[inline] pub const fn is_run(&self) -> bool { self.run }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ResolvedParagraph<'a> {
    pub raw: &'a Paragraph,
    pub index: usize,
    pub start: u32,
    pub end: u32,
    pub y: f32,
    pub line_offset: u32,
}

impl ResolvedParagraph<'_> {
    #[inline] pub const fn start_byte(&self) -> usize { self.start as usize }
    #[inline] pub const fn end_byte(&self) -> usize { self.end as usize }
}

impl Deref for ResolvedParagraph<'_> {
    type Target = Paragraph;
    fn deref(&self) -> &Paragraph { self.raw }
}

#[doc(hidden)]
pub struct ResolvedParagraphs<'a> {
    layout: &'a ParagraphLayout,
    next: usize,
    end: usize,
    line_offset: u32,
}

impl<'a> Iterator for ResolvedParagraphs<'a> {
    type Item = ResolvedParagraph<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.end {
            return None;
        }
        let idx = self.next;
        self.next += 1;
        let raw = &self.layout.paragraphs[idx];
        let lo = self.line_offset;
        self.line_offset = self.line_offset.saturating_add(raw.lines);
        Some(ResolvedParagraph {
            raw,
            index: idx,
            start: raw.raw_start,
            end: raw.raw_end,
            y: raw.raw_y,
            line_offset: lo,
        })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.end.saturating_sub(self.next);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for ResolvedParagraphs<'_> {}

#[doc(hidden)]
pub struct ParagraphLayout {
    pub paragraphs: Rc<Vec<Paragraph>>,
    pub line_widgets: Vec<PlacedLineWidget>,
    id: NonZeroU64,
    max_width: Option<f32>,
    align: Alignment,
    span_proof: SpanProof,
}

impl Clone for ParagraphLayout {
    fn clone(&self) -> Self {
        let raw = NEXT_PARA_LAYOUT_ID.fetch_add(1, Ordering::Relaxed).max(1);
        let id = NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN);
        Self {
            paragraphs: Rc::clone(&self.paragraphs),
            line_widgets: self.line_widgets.clone(),
            id,
            max_width: self.max_width,
            align: self.align,
            span_proof: self.span_proof,
        }
    }
}

impl ParagraphLayout {
    pub(super) fn new(paragraphs: Vec<Paragraph>, max_width: Option<f32>, align: Alignment, span_proof: SpanProof) -> Self {
        let raw = NEXT_PARA_LAYOUT_ID.fetch_add(1, Ordering::Relaxed).max(1);
        let id = NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN);
        Self { paragraphs: Rc::new(paragraphs), line_widgets: Vec::new(), id, max_width, align, span_proof }
    }

    pub fn note_edit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        text_hash: u64,
        last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        rune_text_types::edit::hints::note_edit_hint(ptr, len, model_id, rev, text_hash, last_edit);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn note_preedit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        text_hash: u64,
        preedit: (u64, u32, u32, u32),
        last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        rune_text_types::edit::hints::note_preedit_hint(
            ptr, len, model_id, rev, text_hash, preedit, last_edit,
        );
    }

    pub fn note_prev_edit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        prev_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        rune_text_types::edit::hints::note_prev_edit_hint(ptr, len, model_id, rev, prev_edit);
    }

    pub fn certify_edit_hint_shape(ptr: usize, len: usize, content_hash: u64, shape_key: u64) {
        rune_text_types::edit::hints::certify_edit_hint_shape(ptr, len, content_hash, shape_key);
    }
    pub fn hint_content_hash(content: &str) -> Option<u64> {
        rune_text_types::edit::hints::hint_content_hash(content)
    }
    pub fn evict_model_edit_hints(model_id: u64) {
        rune_text_types::edit::hints::evict_model_edit_hints(model_id);
    }
    #[inline] pub const fn id(&self) -> NonZeroU64 { self.id }
    #[inline] #[doc(hidden)] pub fn unredacted_geometry_stamp(&self) -> Option<(NonZeroU64, u64, u64, u32, u32, (u64, u64))> { None }
    #[inline] pub fn waiting(&self) -> bool { false }
    #[inline] pub const fn span_proof(&self) -> SpanProof { self.span_proof }
    #[inline] pub fn waiting_ascii(&self) -> Option<&AsciiLine> { None }
    #[inline] pub fn idle_trim_target(&self) -> Option<usize> { None }
    #[inline] #[doc(hidden)] pub const fn max_width(&self) -> Option<f32> { self.max_width }
    #[inline] #[doc(hidden)] pub const fn align(&self) -> Alignment { self.align }

    pub fn paragraph(&self, index: usize) -> Option<ResolvedParagraph<'_>> {
        let raw = self.paragraphs.get(index)?;
        let line_offset = self.paragraph_line_offset(index).min(u32::MAX as usize) as u32;
        Some(ResolvedParagraph {
            raw,
            index,
            start: raw.raw_start,
            end: raw.raw_end,
            y: raw.raw_y,
            line_offset,
        })
    }

    pub fn paragraph_start_byte(&self, index: usize) -> Option<usize> {
        self.paragraphs.get(index).map(|p| p.raw_start as usize)
    }

    pub fn piece_of(&self, index: usize) -> Piece<'_> {
        match self.paragraphs.get(index) {
            Some(p) => Piece::from_paragraph(p, index),
            None => Piece::empty(),
        }
    }

    pub fn resolved_paragraphs(&self) -> ResolvedParagraphs<'_> {
        self.resolved_paragraphs_range(0..self.paragraphs.len())
    }

    pub fn resolved_paragraphs_range(&self, range: Range<usize>) -> ResolvedParagraphs<'_> {
        let start = range.start.min(self.paragraphs.len());
        let end = range.end.min(self.paragraphs.len()).max(start);
        let line_offset = self.paragraph_line_offset(start).min(u32::MAX as usize) as u32;
        ResolvedParagraphs { layout: self, next: start, end, line_offset }
    }

    pub fn paragraph_line_offset(&self, index: usize) -> usize {
        self.paragraphs.iter().take(index).map(|p| p.lines as usize).sum()
    }

    pub fn has_waiting_in_rows(&self, _top: f32, _bottom: f32) -> bool { false }

    pub fn has_evictable_offscreen(
        _laid: &Rc<Self>,
        _keep_rows: (f32, f32),
        _pinned_bytes: &[(usize, usize)],
    ) -> bool {
        false
    }

    #[doc(hidden)]
    pub fn partition_point_bottom_lt(&self, y: f32) -> usize {
        self.paragraphs.partition_point(|p| p.raw_y + p.height < y)
    }

    #[doc(hidden)]
    pub fn partition_point_y_le(&self, y: f32) -> usize {
        self.paragraphs.partition_point(|p| p.raw_y <= y)
    }

    #[doc(hidden)]
    pub fn partition_point_line_offset_le(&self, line_idx: usize) -> usize {
        let mut acc = 0usize;
        let mut count = 0usize;
        for p in self.paragraphs.iter() {
            if acc <= line_idx {
                count += 1;
            } else {
                break;
            }
            acc += p.lines as usize;
        }
        count
    }

    pub fn for_each_waiting_a11y_line(
        &self,
        _p: &Piece<'_>,
        _f: impl FnMut(usize, usize, [f32; 2], bool, u32, u8, bool, f32) -> bool,
    ) -> bool {
        false
    }

    #[doc(hidden)]
    pub fn for_each_waiting_a11y_line_with_advances(
        &self,
        _p: &Piece<'_>,
        _f: impl FnMut(usize, usize, [f32; 2], bool, u32, u8, bool, f32, Option<&[f32]>) -> bool,
    ) -> bool {
        false
    }

    #[doc(hidden)]
    #[inline]
    pub fn is_piece_fixed_wrap(&self, _index: usize) -> bool { false }

    #[doc(hidden)]
    pub fn has_at_least_visual_lines(&self, min: usize) -> bool {
        let mut total = 0usize;
        for para in self.paragraphs.iter() {
            total = total.saturating_add(if para.shaped { para.layout.len().max(1) } else { (para.lines as usize).max(1) });
            if total >= min { return true; }
        }
        total >= min
    }

    #[doc(hidden)]
    #[inline]
    pub fn waiting_piece_base_y(&self, p: &Piece<'_>) -> f64 { f64::from(p.y) }

    pub fn waiting_line_x_offset(&self, _p: &Piece<'_>, _words: &str) -> f32 { 0.0 }

    #[doc(hidden)]
    #[inline]
    pub fn waiting_line_x_offset_with(&self, _p: &Piece<'_>, _words: &str, _shaped_line_adv: Option<f32>) -> f32 { 0.0 }
}

#[doc(hidden)]
#[derive(Clone)]
pub enum TextLayout {
    Single(Rc<BrokenParagraph>),
    Columns(Rc<ColumnLayout>),
    Paragraphs(Rc<ParagraphLayout>),
    Custom(Rc<CustomTextLayout>),
}

impl TextLayout {
    pub fn single(&self) -> Option<&Rc<BrokenParagraph>> {
        match self { Self::Single(bp) => Some(bp), _ => None }
    }
    pub fn columns(&self) -> Option<&Rc<ColumnLayout>> {
        match self { Self::Columns(cols) => Some(cols), _ => None }
    }
    pub fn custom(&self) -> Option<&MeasuredText> {
        match self { Self::Custom(c) => Some(&c.measured), _ => None }
    }
    pub fn view(&self) -> TextFlow<'_> {
        match self {
            Self::Single(bp) => TextFlow::Single(bp),
            Self::Columns(cols) => TextFlow::Columns(cols),
            Self::Paragraphs(pl) => TextFlow::Paragraphs(pl),
            Self::Custom(c) => TextFlow::Custom(c),
        }
    }
    pub fn address(&self) -> usize {
        match self {
            Self::Single(bp) => Rc::as_ptr(bp).addr(),
            Self::Columns(cols) => Rc::as_ptr(cols).addr(),
            Self::Paragraphs(pl) => Rc::as_ptr(pl).addr(),
            Self::Custom(c) => Rc::as_ptr(c).addr(),
        }
    }
    pub fn content_key(&self) -> Option<u64> { None }
    pub fn span_proof(&self) -> Option<SpanProof> {
        match self { Self::Paragraphs(pl) => Some(pl.span_proof), _ => None }
    }
}

#[doc(hidden)]
pub struct Hit {
    pub index: usize,
    pub side: Affinity,
    pub before: Option<usize>,
}

#[doc(hidden)]
pub struct BlockLine {
    pub top: f32,
    pub bottom: f32,
    pub baseline: f32,
    pub last: bool,
}

pub use rune_text_types::edit::hints::{common_end, common_start};

impl rune_text_types::VisualLineLayout for TextLayout {
    #[inline]
    fn visual_line(&self, caret: usize, affinity: Affinity) -> (usize, usize) {
        self.view().visual_line(caret, affinity)
    }

    #[inline]
    fn at_visual_edge(&self, caret: usize, affinity: Affinity, top: bool) -> bool {
        self.view().at_visual_edge(caret, affinity, top)
    }
}
