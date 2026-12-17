//! Caller-positioned selectable text and accessibility line iteration stubs.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_POS_ID: AtomicU64 = AtomicU64::new(1);

struct PositionedInner {
    id: u64,
    text: String,
    rects: Vec<[f32; 4]>,
}

#[derive(Clone)]
pub struct PositionedText {
    inner: Arc<PositionedInner>,
    view_box: Option<[f32; 2]>,
}

impl fmt::Debug for PositionedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PositionedText")
            .field("id", &self.inner.id)
            .field("len", &self.inner.text.len())
            .finish()
    }
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct PositionedA11yChunk {
    pub line_idx: usize,
    pub range: Range<usize>,
    pub rect: [f32; 4],
    pub lengths: Vec<u8>,
    pub positions: Vec<f32>,
    pub widths: Vec<f32>,
    pub rtl: bool,
    pub continues_line: bool,
}

#[doc(hidden)]
pub struct PositionedA11yLines<'a>(PhantomData<&'a PositionedText>);

impl Iterator for PositionedA11yLines<'_> {
    type Item = PositionedA11yChunk;
    fn next(&mut self) -> Option<Self::Item> { None }
}

impl PositionedText {
    pub fn new(text: impl Into<String>, rects: impl Into<Vec<[f32; 4]>>) -> Self {
        Self {
            inner: Arc::new(PositionedInner {
                id: NEXT_POS_ID.fetch_add(1, Ordering::Relaxed),
                text: text.into(),
                rects: rects.into(),
            }),
            view_box: None,
        }
    }
    pub fn view_box(mut self, width: f32, height: f32) -> Self {
        self.view_box = Some([width, height]);
        self
    }
    pub fn text(&self) -> &str { &self.inner.text }
    pub fn len(&self) -> usize { self.inner.text.len() }
    pub fn is_empty(&self) -> bool { self.inner.text.is_empty() }
    pub fn char_count(&self) -> usize { self.inner.text.chars().count() }
    pub fn bounds(&self) -> [f32; 4] {
        let Some(&first) = self.inner.rects.first() else { return [0.0; 4] };
        let (mut x0, mut y0, mut x1, mut y1) = (first[0], first[1], first[0] + first[2], first[1] + first[3]);
        for r in &self.inner.rects[1..] {
            x0 = x0.min(r[0]);
            y0 = y0.min(r[1]);
            x1 = x1.max(r[0] + r[2]);
            y1 = y1.max(r[1] + r[3]);
        }
        [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
    }
    pub fn byte_size(&self) -> usize {
        self.inner.text.len() + self.inner.rects.len() * std::mem::size_of::<[f32; 4]>()
    }
    pub fn scale_for(&self, content_w: f32, content_h: f32) -> [f32; 2] {
        match self.view_box {
            Some([vw, vh]) if vw > 0.0 && vh > 0.0 => [content_w / vw, content_h / vh],
            _ => [1.0, 1.0],
        }
    }
    pub fn a11y_lines(&self) -> PositionedA11yLines<'_> { PositionedA11yLines(PhantomData) }
    #[doc(hidden)] pub fn id(&self) -> u64 { self.inner.id }
    #[doc(hidden)] pub fn view_box_size(&self) -> Option<[f32; 2]> { self.view_box }
    #[doc(hidden)] pub fn line_count(&self) -> usize { 0 }
    pub fn hit(&self, _x: f32, _y: f32) -> (usize, Option<usize>) { (0, None) }
    pub fn range_boxes(&self, _a: usize, _b: usize) -> Vec<[f32; 4]> { Vec::new() }
    pub fn for_each_range_box(&self, _a: usize, _b: usize, _f: impl FnMut([f32; 4])) {}
    pub fn caret(&self, _byte: usize) -> Option<[f32; 4]> { None }
    pub fn line_edge(&self, byte: usize, _end: bool) -> usize { byte.min(self.inner.text.len()) }
    pub fn move_line_strict(&self, _byte: usize, _down: bool, _goal_x: Option<f32>) -> Option<(usize, f32)> { None }
    pub fn edge_line_hit(&self, _x: f32, _first: bool) -> usize { 0 }
}
