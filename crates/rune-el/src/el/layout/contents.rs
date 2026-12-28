//! Boxless wrapper builder (`El::contents`, CSS `display: contents`).

use super::*;

impl El {
    /// Drops this element's own layout box so its children participate directly in the parent's
    /// flex (including [`El::flex_wrap`]), grid, or block layout, like CSS `display: contents`.
    ///
    /// - **Tree and accessibility:** keeps this element's key, role, label, focus-group/focus-within
    ///   hierarchy, and children intact. For example, a `role("list").contents()` holding chip
    ///   `listitem`s can sit beside a growing text field inside one `row().flex_wrap()`, so the
    ///   field flows onto the last chip's line while remaining a sibling of the `list` in the
    ///   accessibility tree.
    /// - **Bounds:** reported layout and accessibility bounds are the union of its visible
    ///   children, or `0×0` at the parent's origin when empty.
    /// - **Box properties and hit-testing:** its own size, margin, padding, border, background,
    ///   shadows, and clip are ignored, and it does not register its own pointer hit box so it
    ///   never blocks gaps or overlapping siblings. Its children still paint, hit-test, and take
    ///   focus normally.
    /// - **Root and hidden elements:** on the root element (no parent) this is a no-op and the
    ///   element keeps its box. While [`El::hidden(true)`](Self::hidden), the entire subtree stays
    ///   hidden without promoting children.
    ///
    /// Intended for container/grouping elements rather than leaf text or text-input elements.
    #[inline]
    pub fn contents(mut self) -> Self {
        self.set_contents(true);
        self
    }

    /// Sets or clears [`El::contents`] in place without allocating cold storage when clearing an
    /// already-normal element.
    #[inline]
    pub fn set_contents(&mut self, contents: bool) -> &mut Self {
        if contents || self.cold.contents {
            self.cold_mut().contents = contents;
        }
        self
    }
}
