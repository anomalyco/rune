//! Turning text selection off for a whole subtree or window
//! ([`El::selection_enabled`](crate::El::selection_enabled)), with a way back in for the values
//! under it that people should still be able to copy.

use super::*;

impl El {
    /// Whether the [`El::selectable`] texts in this element and everything under it select,
    /// as SwiftUI's `.textSelection(.disabled)` does for a view's subtree. `false` turns them
    /// off: no I-beam, drag, double- or triple-click, Cmd+A (Ctrl+A elsewhere),
    /// [`Tx::select_text`] or [`Tx::select_all_text`], and no copy. They leave any
    /// [`El::selection_group`] they sit in, and a selection holding one of them clears at the
    /// next commit. `true` under an ancestor's `false` turns them back on for this subtree. A
    /// subtree that sets neither follows its nearest ancestor that did, and selectable texts
    /// select when none did. Unbuilt `virtual_rows` follow it too.
    ///
    /// It doesn't make text selectable by itself: texts still ask with [`El::selectable`]. One
    /// app setting reaches every text by setting this on the view's root:
    ///
    /// ```
    /// use rune::{El, col, text};
    ///
    /// let enabled = false;
    /// let _view: El = col()
    ///     .selection_enabled(enabled)
    ///     .child(text("A message body").selectable(true))
    ///     // An id people copy stays selectable whatever the setting says.
    ///     .child(text("ID 4f2a").selectable(true).selection_enabled(true));
    /// ```
    ///
    /// A text it turns off drops the [`Cursor::Text`] that [`El::selectable`] gave it; a cursor
    /// set with [`El::cursor`] stays. An [`El::selection_group`] with [`El::caret_browsing`]
    /// inside a `false` subtree doesn't take focus, since nothing in it can be selected.
    pub fn selection_enabled(mut self, on: bool) -> Self {
        self.cold_mut().selection_enabled = Some(on);
        self
    }

    /// Whether double-clicking a word on Windows widens the selection over immediately following
    /// spaces and tabs (matching Chromium's `select_trailing_whitespace_enabled`, `true` by
    /// default when unset). Applies to this element (whether [`El::selectable`] text or a
    /// [`text_input`](crate::text_input) field) and everything under it until a descendant sets
    /// its own value.
    ///
    /// Pass `false` on code lines, code fields, or a view's root so double-clicking `config` in
    /// `var config = ParseConfig(path)` selects `"config"` alone instead of `"config "` on
    /// Windows, matching code editors. Pass `true` on a descendant under a `false` ancestor to
    /// restore the platform rule for prose inside it. On macOS, Linux, web, iOS, and Android,
    /// double-click already selects the word alone regardless of this setting.
    ///
    /// ```
    /// use rune::{El, col, text};
    ///
    /// let _view: El = col()
    ///     .trailing_space_on_double_click(false)
    ///     .child(text("var config = ParseConfig(path);").selectable(true))
    ///     // Prose inside opts back in to Windows' default trailing-space selection.
    ///     .child(text("Plain prose sentence.").selectable(true).trailing_space_on_double_click(true));
    /// ```
    pub fn trailing_space_on_double_click(mut self, on: bool) -> Self {
        self.cold_mut().trailing_space_on_double_click = Some(on);
        self
    }

    /// Keeps [`El::selectable`] read-only text in this element (or subtree) pinned to a snapshot
    /// of its displayed value while a selection gesture is armed, dragging, or holding a non-empty
    /// selection.
    ///
    /// Off by default (`false`). When enabled on a selectable read-only text element (or on an
    /// ancestor such as an [`El::selection_group`]), pressing down captures the displayed text
    /// before the first drag movement so updates arriving mid-press or before Copy—from rebuilt
    /// views, [`El::live_text`], or [`El::live_text_reflow`]—keep displayed characters, laid-out
    /// geometry, highlight, clipboard copy, and accessibility text pinned while unselected
    /// siblings redraw normally. Clearing the selection, cancelling the gesture, releasing a bare
    /// click without selecting, moving focus elsewhere, turning the flag off, or unmounting
    /// immediately releases the snapshot and reveals the latest committed value.
    ///
    /// A stable [`El::key`] is recommended when sibling order can change while selected. Ignored
    /// on [`El::secure`] elements and editable [`text_input`](crate::text_input) fields. Pass
    /// `false` on a descendant under a `true` ancestor to opt that descendant back out.
    ///
    /// ```
    /// use rune::{El, text};
    ///
    /// let count = 1234;
    /// let _counter: El = text(format!("{count}"))
    ///     .key("counter")
    ///     .selectable(true)
    ///     .freeze_while_selected(true);
    /// ```
    pub fn freeze_while_selected(mut self, on: bool) -> Self {
        self.cold_mut().freeze_while_selected = Some(on);
        self
    }
}

/// Whether an element with `own` ([`El::selection_enabled`]) under a parent with `parent_off`
/// sits in a subtree whose selection is off.
#[inline(always)]
#[doc(hidden)] pub fn selection_off(own: Option<bool>, parent_off: bool) -> bool {
    own.map_or(parent_off, |on| !on)
}

/// Whether an element with `own` ([`El::freeze_while_selected`]) under a parent with
/// `parent_on` freezes selectable read-only text while selected.
#[inline(always)]
#[doc(hidden)] pub fn freeze_selected(own: Option<bool>, parent_on: bool) -> bool {
    own.unwrap_or(parent_on)
}

/// Turns off `text`'s selection inside an off subtree, and the I-beam [`El::selectable`] gave
/// it. It writes the text only when it was selectable: an element built fresh each commit owns
/// its text, so only a memo's text flattened again copies it, as a redacted text does.
#[doc(hidden)] pub fn apply_selection_off(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    handlers: &mut crate::cold::Cold<Handlers>,
) {
    let Some(t) = text else { return };
    if !t.selectable { return; }
    let t: &mut TextSpec = t;
    t.selectable = false;
    if t.flags.has(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR) {
        t.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false);
        if handlers.cursor == Some(Cursor::Text) {
            handlers.cursor = None;
        }
    }
}
