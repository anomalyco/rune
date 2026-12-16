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
