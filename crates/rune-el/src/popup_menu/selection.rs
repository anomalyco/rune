use crate::{PointerPress, TextSelection};

/// Context handed to [`El::selection_menu`](crate::El::selection_menu) when Rune builds or
/// resolves a selectable-text, link, or image context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionMenuContext {
    point: PointerPress,
    text: String,
    selection: Option<TextSelection>,
    anchor_rect: [f32; 4],
    target_key: Option<String>,
    target_path: String,
    link_url: Option<String>,
}

impl SelectionMenuContext {
    #[doc(hidden)] pub fn new(
        point: PointerPress,
        text: String,
        selection: Option<TextSelection>,
        anchor_rect: [f32; 4],
        target_key: Option<String>,
        target_path: String,
        link_url: Option<String>,
    ) -> Self {
        Self {
            point,
            text,
            selection,
            anchor_rect,
            target_key,
            target_path,
            link_url,
        }
    }

    /// Where the menu was opened, in logical view points.
    pub fn point(&self) -> PointerPress {
        self.point
    }

    /// Selected copy text (honoring [`El::selection_copy`](crate::El::selection_copy) and
    /// [`El::virtual_document_copy`](crate::El::virtual_document_copy)), or `""` when nothing is
    /// selected.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Structured text selection when non-empty, or `None` when nothing is selected.
    pub fn selection(&self) -> Option<&TextSelection> {
        self.selection.as_ref()
    }

    /// Visible clipped selection bounding rectangle `[x, y, w, h]` in logical view points,
    /// falling back to `[point.x, point.y, 0.0, 0.0]` when no selection range is visible.
    pub fn anchor_rect(&self) -> [f32; 4] {
        self.anchor_rect
    }

    /// The target element's key (`El::key`), if one was set.
    pub fn target_key(&self) -> Option<&str> {
        self.target_key.as_deref()
    }

    /// The target element's full tree path.
    pub fn target_path(&self) -> &str {
        &self.target_path
    }

    /// Resolved URL of the link under the gesture when opening a link or linked-image menu.
    pub fn link_url(&self) -> Option<&str> {
        self.link_url.as_deref()
    }
}