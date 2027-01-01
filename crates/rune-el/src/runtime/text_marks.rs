//! Text a view keeps painted as selected after the selection has gone ([`Cx::mark_texts`]), as a
//! web page paints a CSS custom highlight styled like its `::selection`: a quote's source in a
//! transcript while its comment is written, say. Each mark names a text by path and a range of
//! its bytes, with the bytes it held then; it paints only while the text still holds them there,
//! so a text that changed under it never lights up something else.
use super::{Cx, cx};
use std::ops::Range;

/// A range of an [`El::selectable`](crate::El::selectable) text to paint as selected
/// ([`Cx::mark_texts`]): the text's path ([`ElementInfo::path`](crate::ElementInfo)), the
/// bytes of its content, and what they held when marked. Take one from a selection with
/// [`SelectedText::mark`](crate::SelectedText::mark).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextMark {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub range: Range<usize>,
    #[doc(hidden)] pub text: String,
}

impl TextMark {
    /// Bytes `range` of the text at `path`, which hold `text`.
    pub fn new(path: impl Into<String>, range: Range<usize>, text: impl Into<String>) -> TextMark {
        TextMark { path: path.into(), range, text: text.into() }
    }
    /// The text's path.
    pub fn path(&self) -> &str { &self.path }
    /// The marked bytes of the text's content.
    pub fn range(&self) -> Range<usize> { self.range.clone() }
    /// What the marked bytes held.
    pub fn text(&self) -> &str { &self.text }
}

rune_core::tls::thread_local! {
    static EMPTY_MARKS: std::rc::Rc<[TextMark]> = std::rc::Rc::from([]);
}

/// Shared empty `Rc<[TextMark]>` so `ViewDefaults::default()` avoids allocating a 16-byte `Rc`
/// header on every view rebuild.
#[inline]
fn empty_marks() -> std::rc::Rc<[TextMark]> {
    EMPTY_MARKS.try_with(std::rc::Rc::clone).unwrap_or_else(|_| std::rc::Rc::from([]))
}

impl Default for cx::ViewDefaults {
    #[inline]
    fn default() -> Self {
        Self {
            foreground: None,
            focus_ring: None,
            help: None,
            press_cursor: None,
            disabled_cursor: None,
            web_focus: false,
            press_on_return: false,
            press_on_space_release: false,
            tab_into_view: false,
            focus_into_popovers: false,
            option_tab: false,
            no_focus_rescue: false,
            keyboard_focus_only: false,
            controls_preserve_focus_on_press: false,
            labelled_buttons_keep_text: false,
            keyboard_shift: Default::default(),
            force_focus_rings: false,
            marks: empty_marks(),
            default_transition: None,
        }
    }
}

impl cx::CxCore {
    #[doc(hidden)] pub fn mark_texts(&mut self, marks: impl IntoIterator<Item = TextMark>) {
        let mut all = self.defaults.marks.to_vec();
        all.extend(marks);
        if !all.is_empty() {
            self.defaults.marks = all.into();
        }
    }
}

impl<S> Cx<S> {
    /// Paints `marks` as the selection paints, in each text's own selection colour
    /// ([`El::selection_color`](crate::El::selection_color)), while the view keeps declaring
    /// them: one square box per line of each mark, a line tall and as wide as its glyphs, with
    /// no newline's width at a line's end, as a CSS custom highlight's background is drawn over
    /// a text's line boxes. A mark whose text has gone, isn't mounted, or no longer holds the
    /// marked bytes there paints nothing. Set them on every run of the view; a later call adds
    /// to the earlier ones.
    #[inline(always)]
    pub fn mark_texts(&mut self, marks: impl IntoIterator<Item = TextMark>) {
        self.core.mark_texts(marks);
    }

    /// Sets the default enter/exit transition for elements in this view that do not call
    /// [`El::transition`](crate::El::transition).
    ///
    /// Defaults to `Transition::opacity()` when unset. Set it on every run of the view (like
    /// [`Cx::foreground`] and [`Cx::press_cursor`]). Elements that set
    /// [`El::transition_motion`](crate::El::transition_motion) or
    /// [`El::transition_opacity_motion`](crate::El::transition_opacity_motion) without an
    /// explicit [`El::transition`](crate::El::transition) keep falling back to
    /// `Transition::opacity()` so a `Transition::none()` default does not silently disable them.
    #[inline(always)]
    pub fn default_transition(&mut self, transition: rune_motion::Transition) {
        crate::el::used::mark_transition(&transition);
        self.core.defaults.default_transition = Some(transition);
    }

    /// Keep the current focus when a pointer press lands on a control in this window (an element
    /// with `on_press` whose role is `button`, `checkbox`, `combobox`, `gridcell`, `link`,
    /// `radio`, `switch`, `tab`, or `treeitem`). Useful for composer-centred windows where
    /// clicking a toolbar button, tab, or checkbox should leave the caret in the focused text
    /// field.
    ///
    /// Unlike [`Self::keyboard_focus_only`], pressing a matching control does not blur a focused
    /// field; pressing plain content still blurs, and pressing a text field still focuses it. A
    /// control with [`El::focus_on_press`](crate::El::focus_on_press), its own `on_key`, or
    /// `on_physical_input` still takes focus on press, and pressing a control inside a focusable
    /// `on_key` ancestor focuses that ancestor (unlike
    /// [`El::preserve_focus_on_press`](crate::El::preserve_focus_on_press)). Tab,
    /// [`Tx::focus`](crate::Tx::focus), and modal/menu focus restoration are unchanged. Off by
    /// default; set it on every run of the view.
    #[inline(always)]
    pub fn controls_preserve_focus_on_press(&mut self) {
        self.core.defaults.controls_preserve_focus_on_press = true;
    }

    /// A labelled button in this window keeps, as children, the texts its label does not already
    /// say.
    ///
    /// By default, a `button` (or default button) with an explicit [`El::label`](crate::El::label)
    /// or [`El::labelled_by`](crate::El::labelled_by) drops plain text descendants from the
    /// accessibility tree so the author's label stands alone. With this opt-in, the button's name
    /// stays its label, text already contained in that label is still omitted, and remaining
    /// visible, non-hidden text (such as a row's relative timestamp) stays exposed: as text
    /// children under the button in the native accessibility tree, and appended to the button's
    /// `aria-description` in the web DOM mirror (where HTML `<button>` children are
    /// presentational). Off by default; set it on every run of the view.
    #[inline(always)]
    pub fn labelled_buttons_keep_text(&mut self) {
        self.core.defaults.labelled_buttons_keep_text = true;
    }
}
