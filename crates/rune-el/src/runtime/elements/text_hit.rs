//! Subtree text hit-testing (`Runtime::text_at_in`, `Tx::text_at_in`) and edge-line column
//! hit-testing (`Runtime::text_offset_on_edge_line`, `Tx::text_offset_on_edge_line`).

/// A text element or text field matched by [`Runtime::text_at_in`] or
/// [`Tx::text_at_in`](crate::Tx::text_at_in), with its presented geometry and resolved UTF-8
/// byte offset.
#[derive(Clone, Debug, PartialEq)]
pub struct TextHit {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub key: Option<String>,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub local: [f32; 2],
    #[doc(hidden)] pub offset: usize,
}

impl TextHit {
    /// Its path in the element tree (as [`ElementInfo::path`]).
    pub fn path(&self) -> &str { &self.path }

    /// Its key ([`El::key`]), if it has one.
    pub fn key(&self) -> Option<&str> { self.key.as_deref() }

    /// Its drawn rect `[x, y, w, h]` in window points as of the last frame.
    pub fn rect(&self) -> [f32; 4] { self.rect }

    /// The queried point in this element's own layout points (from its top-left as drawn,
    /// divided by its drawn scale, following scrolling, [`El::scale`], and [`El::rotate`]).
    pub fn local(&self) -> [f32; 2] { self.local }

    /// The resolved UTF-8 byte offset inside the element's text (`TextEdit::text` for inputs,
    /// content string for read-only text).
    pub fn offset(&self) -> usize { self.offset }
}
