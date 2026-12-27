/// One visual line of a `text_input`, as [`Runtime::text_line`] and
/// [`Tx::text_line`](crate::Tx::text_line) read it from the last layout. Bytes index the
/// field's [`TextEdit`](crate::TextEdit) text.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct TextLine {
    /// The line's box `[x, y, w, h]` in window points at its laid-out place, after scrolling:
    /// `y` and `h` are the line's, `x` and `w` span the field's laid-out text.
    pub rect: [f32; 4],
    /// The line's first byte.
    pub start: usize,
    /// The previous visual line's first byte; `None` on the first line.
    pub prev: Option<usize>,
    /// The next visual line's first byte; `None` on the last line.
    pub next: Option<usize>,
}

impl TextLine {
    #[doc(hidden)]
    pub const fn from_parts(rect: [f32; 4], start: usize, prev: Option<usize>, next: Option<usize>) -> Self {
        Self { rect, start, prev, next }
    }
}
/// Wrap-aware caret box and visual-row byte bounds for a model byte offset in a `text_input`,
/// as `Runtime::text_caret_geometry` and
/// [`Tx::text_caret_geometry`](crate::Tx::text_caret_geometry) read it from the last layout.
/// Bytes index the field's [`TextEdit`](crate::TextEdit) text.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct TextCaretGeometry {
    /// The caret line `[x, y, w, h]` in window points after scrolling (unclipped).
    pub rect: [f32; 4],
    /// First model byte of the visual row holding the caret.
    pub row_start: usize,
    /// Trailing model byte of the visual row holding the caret (before a hard line break, or
    /// the next row's start at a soft wrap).
    pub row_end: usize,
}

impl TextCaretGeometry {
    #[doc(hidden)]
    pub const fn from_parts(rect: [f32; 4], row_start: usize, row_end: usize) -> Self {
        Self { rect, row_start, row_end }
    }
}
