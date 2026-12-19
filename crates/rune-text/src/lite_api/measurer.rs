//! Pluggable host `TextMeasurer` trait and `CustomTextLayout` types.

use std::num::NonZeroU8;
use std::ops::Range;

use rune_core::Affinity;
use rune_core::tok::TextStyle;

use super::engine::BoundingBox;
use super::paragraphs::{BlockLine, Hit};
use super::styles::LineHeightMode;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextWidth {
    MinContent,
    MaxContent,
    AtMost(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainWrap {
    NoWrap,
    Word,
    Anywhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainAlign {
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaretSide {
    Upstream,
    Downstream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnd {
    SoftWrap,
    HardBreak,
    EndOfText,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct TextMeasureRequest<'a> {
    pub display: &'a str,
    pub style: TextStyle,
    pub width: TextWidth,
    pub wrap: PlainWrap,
    pub align: PlainAlign,
    pub line_height_mode: LineHeightMode,
    pub exact_lines: bool,
    pub tab_columns: NonZeroU8,
    pub scale: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualCluster {
    pub bytes: Range<usize>,
    pub x: Range<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaretStop {
    pub byte: usize,
    pub side: CaretSide,
    pub x: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredLine {
    pub bytes: Range<usize>,
    pub end: LineEnd,
    pub top: f32,
    pub height: f32,
    pub baseline: f32,
    pub advance: f32,
    pub full_advance: f32,
    pub clusters: Vec<VisualCluster>,
    pub carets: Vec<CaretStop>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MeasuredText {
    pub lines: Vec<MeasuredLine>,
}

impl MeasuredText {
    pub fn is_empty(&self) -> bool { self.lines.is_empty() }
    pub fn width(&self) -> f32 { self.lines.iter().map(|l| l.advance).fold(0.0, f32::max) }
    pub fn full_width(&self) -> f32 { self.lines.iter().map(|l| l.full_advance).fold(0.0, f32::max) }
    pub fn height(&self) -> f32 { self.lines.last().map_or(0.0, |l| l.top + l.height) }
}

pub trait TextMeasurer: 'static {
    fn layout(&self, request: &TextMeasureRequest<'_>) -> Option<MeasuredText>;
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct CustomTextLayout {
    pub measured: MeasuredText,
    pub scale: f32,
    pub width: f32,
    pub full_width: f32,
    pub height: f32,
}

impl CustomTextLayout {
    pub fn new(measured: MeasuredText, scale: f32) -> Self {
        let width = measured.width() * scale;
        let full_width = measured.full_width() * scale;
        let height = measured.height() * scale;
        Self { measured, scale, width, full_width, height }
    }
    pub fn heap_bytes(&self) -> usize {
        self.measured.lines.capacity() * std::mem::size_of::<MeasuredLine>()
    }
    pub fn spec_height_with_mode(&self, style: TextStyle, scale: f32, exact: bool, _mode: LineHeightMode) -> f32 {
        let h = if self.height > 0.0 { self.height } else { style.line_px() * scale };
        if exact { h } else { h.ceil() }
    }
    pub fn clamped_height(
        &self,
        max_lines: usize,
        style: TextStyle,
        scale: f32,
        exact: bool,
        mode: LineHeightMode,
    ) -> f32 {
        let Some(last) = self.measured.lines.iter().take(max_lines).last() else {
            return self.spec_height_with_mode(style, scale, exact, mode);
        };
        let h = (last.top + last.height) * self.scale;
        if exact { h } else { h.ceil() }
    }
    pub fn first_baseline(&self) -> Option<f32> { self.measured.lines.first().map(|l| l.baseline * self.scale) }
    pub fn caret(&self, _at: usize, _side: Affinity, size: f32) -> BoundingBox {
        BoundingBox::new(0.0, 0.0, size, self.height)
    }
    pub fn line_bounds(&self, _at: usize, _side: Affinity) -> (f32, f32) { (0.0, self.height) }
    pub fn line_x_bounds(&self, _at: usize, _side: Affinity) -> Option<(f32, f32)> { Some((0.0, self.width)) }
    pub fn hit(&self, _x: f32, _y: f32) -> Hit { Hit { index: 0, side: Affinity::Downstream, before: None } }
    pub fn line_edge(&self, at: usize, _end: bool) -> usize { at }
    pub fn line_edge_with_affinity(&self, at: usize, side: Affinity, _end: bool) -> (usize, Affinity) { (at, side) }
    pub fn visual_line(&self, at: usize, _side: Affinity) -> (usize, usize) { (at, at) }
    pub fn at_visual_edge(&self, _at: usize, _side: Affinity, _top: bool) -> bool { true }
    pub fn move_line_strict(&self, _at: usize, _side: Affinity, _down: bool, _goal: Option<f32>) -> Option<(usize, Affinity, f32)> { None }
    pub fn move_line(&self, _at: usize, _down: bool, _goal: Option<f32>) -> Option<(usize, f32)> { None }
    pub fn edge_line_hit(&self, _x: f32, _first: bool) -> (usize, Affinity) { (0, Affinity::Downstream) }
    pub fn range_boxes(&self, _a: usize, _b: usize) -> Vec<(BoundingBox, f32)> { Vec::new() }
    pub fn range_boxes_with_lines(&self, _a: usize, _b: usize) -> Vec<(BoundingBox, f32, usize)> { Vec::new() }
    pub fn inline_range_boxes(&self, _a: usize, _b: usize) -> Vec<BoundingBox> { Vec::new() }
    /// Horizontal span `(min_x, max_x)` in device px across all lines, or `None` when empty.
    pub fn extent(&self) -> Option<(f32, f32)> {
        let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
        let (lo, hi) = self.measured.lines.iter().fold((f32::MAX, f32::NEG_INFINITY), |(lo, hi), l| {
            let (x0, x1) = if !l.clusters.is_empty() {
                l.clusters.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    let (cs, ce) = (finite(c.x.start), finite(c.x.end));
                    (a.min(cs.min(ce)), b.max(cs.max(ce)))
                })
            } else if !l.carets.is_empty() {
                let (a, b) = l.carets.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| {
                    let x = finite(c.x);
                    (a.min(x), b.max(x))
                });
                (a, b.max(a + finite(l.advance).max(0.0)))
            } else {
                (0.0, finite(l.advance).max(0.0))
            };
            (lo.min(x0), hi.max(x1))
        });
        (lo <= hi).then_some((lo * self.scale, hi * self.scale))
    }
    pub fn line_span(&self, _start: usize, _end: usize, _line_px: f32) -> Option<(f32, f32)> { Some((0.0, self.height)) }
    pub fn block_lines(&self, _line_px: f32) -> Vec<BlockLine> { Vec::new() }
    pub fn visible_byte_range(&self, _top: f32, _bottom: f32) -> Option<(usize, usize)> { None }
    pub fn end_byte(&self, content: &str) -> Option<usize> { Some(content.len()) }
}
