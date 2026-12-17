//! Cursor, caret, and selection geometry helpers over [`BrokenParagraph`].

use rune_core::Affinity;

use super::engine::{BoundingBox, BrokenParagraph};

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    index: usize,
    affinity: Affinity,
}

impl Cursor {
    pub fn from_byte_index(layout: &BrokenParagraph, index: usize, affinity: Affinity) -> Self {
        Self { index: index.min(layout.text_len()), affinity }
    }
    pub fn from_point(_layout: &BrokenParagraph, _x: f32, _y: f32) -> Self {
        Self::default()
    }
    pub fn geometry(&self, layout: &BrokenParagraph, size: f32) -> BoundingBox {
        let h = layout.lines.first().map_or(layout.height, |l| l.bottom - l.top);
        BoundingBox::new(0.0, 0.0, size, h)
    }
    #[inline] pub const fn index(&self) -> usize { self.index }
    #[inline] pub const fn affinity(&self) -> Affinity { self.affinity }
}

#[doc(hidden)]
pub fn cursor_geometry(cursor: &Cursor, layout: &BrokenParagraph, size: f32) -> BoundingBox {
    cursor.geometry(layout, size)
}

#[doc(hidden)]
pub fn cursor_from_point(layout: &BrokenParagraph, x: f32, y: f32) -> Cursor {
    Cursor::from_point(layout, x, y)
}

#[doc(hidden)]
pub fn line_edge(layout: &BrokenParagraph, _byte: usize, end: bool) -> usize {
    if end { layout.text_len() } else { 0 }
}

pub(super) fn line_edge_with_affinity(
    layout: &BrokenParagraph,
    byte: usize,
    _side: Affinity,
    end: bool,
) -> (usize, Affinity) {
    (line_edge(layout, byte, end), if end { Affinity::Upstream } else { Affinity::Downstream })
}

#[doc(hidden)]
pub fn move_line(_layout: &BrokenParagraph, _byte: usize, _down: bool, _goal: Option<f32>) -> Option<(usize, f32)> {
    None
}

#[doc(hidden)]
pub fn range_boxes(_layout: &BrokenParagraph, _a: usize, _b: usize, _pill_boxes: bool) -> Vec<(BoundingBox, usize)> {
    Vec::new()
}

#[doc(hidden)]
pub fn visual_step(
    _layout: &BrokenParagraph,
    _at: usize,
    _side: Affinity,
    _right: bool,
    _word: bool,
) -> Option<(usize, Affinity)> {
    None
}

#[doc(hidden)]
pub fn space_ahead(_layout: &BrokenParagraph, _at: usize, _side: Affinity, _right: bool) -> bool {
    false
}
