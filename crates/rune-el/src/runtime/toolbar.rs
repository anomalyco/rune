//! What a toolbar floating over a text selection needs from the selection: which way it was
//! made ([`TextSelection::backward`](crate::TextSelection::backward)), and controls a press on
//! which leaves the selection and the keyboard focus as they are
//! ([`El::keeps_text_selection`]). Where its line boxes are is
//! [`Cx::selection_rects`](crate::Cx::selection_rects).
use crate::El;

/// What a press on an element and its descendants leaves as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct OnPress {
    /// The focused field ([`El::preserve_focus_on_press`]).
    #[doc(hidden)] pub focus: bool,
    /// The text selection and the focus ([`El::keeps_text_selection`]).
    #[doc(hidden)] pub selection: bool,
}

impl El {
    /// A press on this element or anything inside it leaves the
    /// [`El::selectable`] text selection and the keyboard focus as they are, as a web page's
    /// `preventDefault` on `mousedown` does: a Quote or Copy button floating over a selection
    /// can read it when pressed ([`Tx::text_selection`]), and a drag that starts on it doesn't
    /// start a new one. Focusable controls inside don't take focus either. The press still
    /// reaches `on_press` and the other handlers.
    pub fn keeps_text_selection(mut self) -> Self {
        crate::el::used::mark_selection();
        self.cold_mut().focus.preserve_on_press.selection = true;
        self
    }
}
