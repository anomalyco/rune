//! `Tx`'s focus and text selection: dropping or moving keyboard focus, how focus arrived,
//! and the selection a handler reads or asks for.

#[cfg(doc)]
use crate::El;
use crate::Tx;

/// Which asked for focus: [`Tx::focus`], [`Tx::focus_when_shown`], [`Tx::focus_next_in`],
/// [`Tx::focus_previous_in`], or [`Tx::return_focus`] handing it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusAsk {
    Focus,
    FocusReveal,
    FocusPath,
    WhenShown,
    WhenShownReveal,
    Return,
    NextIn,
    PreviousIn,
}

/// Deferred operation on the runtime's saved pre-menubar focus target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MenuReturnFocusOp {
    Save,
    Restore,
    Clear,
}

/// A change to the text selection a handler asked for, carried out after its commit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SelectRequest {
    Range(String, std::ops::Range<usize>),
    Span {
        anchor_key: String,
        anchor_byte: usize,
        focus_key: String,
        focus_byte: usize,
    },
    All(String),
    Clear,
}

impl Tx {
    /// Drop keyboard focus, as a click on empty space does: after this handler, nothing is
    /// focused, the focused field's `TextEdit::focused` turns false (through its `on_edit`
    /// accessor) and keys go to the window's `on_key` again. A field focused only by setting
    /// `focused` in the model without `on_edit` takes focus back on the next frame unless the
    /// model clears it too. Does nothing when nothing has focus.
    pub fn blur(&mut self) {
        rune_core::render_used::mark_layer_isolation(); self.blur = true;
    }

    /// Focus the element keyed `key` once this handler's change is on screen, as a web page's
    /// `element.focus()`: a menu's trigger as the menu closes, say. The first shown, focusable
    /// element with that key takes it (or its first focusable child), drawing its focus ring when
    /// `ring` (`:focus-visible`). In handlers reachable from both pointer and keyboard, pass
    /// [`Self::by_keys`] (such as `tx.focus(key, tx.by_keys())` or
    /// `tx.return_focus(key, tx.by_keys())`) so pointer clicks do not show a focus ring. A text
    /// field focused through its model (`TextEdit::focused`) in the same change wins over it.
    /// Nothing happens when no such element shows.
    pub fn focus(&mut self, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((None, key.into(), ring, FocusAsk::Focus));
    }

    /// [`Tx::focus`] scoped to elements inside an ancestor keyed `scope` (matching
    /// [`Tx::scroll_into_view_in`]), so repeated controls sharing a local key (such as a drag
    /// handle keyed `"grip"` inside each row of a list) never collide across rows.
    pub fn focus_in(&mut self, scope: impl Into<String>, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), key.into(), ring, FocusAsk::Focus));
    }

    /// [`Tx::focus`], and scrolls the element into view in every enclosing scroll viewport on both
    /// axes on the frame that focuses it, leaving room for its active focus ring as Tab does.
    ///
    /// Scrolls nothing when the element already has focus or is already in view (ring included),
    /// yields per viewport and axis to a scroll requested by the same handler or an `on_focus_change` callback, stops at
    /// out-of-flow anchored overlays (such as popovers), and lets a text field with
    /// [`El::reveal_caret_on_focus`] reveal its caret instead.
    pub fn focus_and_reveal(&mut self, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((None, key.into(), ring, FocusAsk::FocusReveal));
    }

    /// [`Tx::focus_in`], with the same reveal as [`Tx::focus_and_reveal`].
    pub fn focus_in_and_reveal(&mut self, scope: impl Into<String>, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), key.into(), ring, FocusAsk::FocusReveal));
    }

    /// [`Tx::focus_in`] scoped strictly to elements inside an ancestor whose canonical element
    /// path equals or starts with `scope_path` (never falling back to literal ancestor keys).
    #[doc(hidden)]
    pub fn focus_in_path(
        &mut self,
        scope_path: impl Into<String>,
        key: impl Into<String>,
        ring: bool,
    ) {
        rune_core::render_used::mark_layer_isolation();
        self.cold_mut().focus_to = Some((
            Some(scope_path.into()),
            key.into(),
            ring,
            FocusAsk::FocusPath,
        ));
    }

    /// [`Tx::focus`] for an element that may not be shown yet: content still loading, a card that
    /// comes in with the next build, a window that isn't drawing. The request waits, through any
    /// number of commits, until an element with the key shows, and focuses it then, however long
    /// its loading or motion takes, whatever focus did meanwhile (a closing palette leaving it on
    /// the prompt). It's dropped when the user presses a key or a pointer button, or when another
    /// focus is asked for.
    pub fn focus_when_shown(&mut self, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((None, key.into(), ring, FocusAsk::WhenShown));
    }

    /// [`Tx::focus_when_shown`] scoped to elements inside an ancestor keyed `scope` (matching
    /// [`Tx::focus_in`] and [`Tx::scroll_into_view_in`]).
    pub fn focus_when_shown_in(&mut self, scope: impl Into<String>, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), key.into(), ring, FocusAsk::WhenShown));
    }

    /// [`Tx::focus_when_shown`], with the same reveal as [`Tx::focus_and_reveal`] on the frame that
    /// focuses it.
    pub fn focus_when_shown_and_reveal(&mut self, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((None, key.into(), ring, FocusAsk::WhenShownReveal));
    }

    /// [`Tx::focus_when_shown_in`], with the same reveal as [`Tx::focus_and_reveal`] on the frame
    /// that focuses it.
    pub fn focus_when_shown_in_and_reveal(&mut self, scope: impl Into<String>, key: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), key.into(), ring, FocusAsk::WhenShownReveal));
    }

    /// Move keyboard focus to the next Tab stop strictly inside the element keyed `scope` once
    /// this handler's change is on screen, drawing its focus ring when `ring` (`:focus-visible`)
    /// and scrolling it into view like Tab.
    ///
    /// Respects `tab_index`, roving `El::focus_group`s, `El::disabled`, `El::inert`, active
    /// modals, key layers, inline `Link`s, `caret_row_stops`, and `Cx::tab_into_view`. When
    /// focus is outside `scope` (or nowhere), lands on the first stop inside `scope`. Clamps at
    /// the last stop without wrapping or exiting the host page, and does nothing when `scope` is
    /// missing or has no reachable stops.
    pub fn focus_next_in(&mut self, scope: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), String::new(), ring, FocusAsk::NextIn));
    }

    /// Move keyboard focus to the previous Tab stop strictly inside the element keyed `scope`
    /// once this handler's change is on screen, drawing its focus ring when `ring`
    /// (`:focus-visible`) and scrolling it into view like Shift+Tab.
    ///
    /// Mirror of [`Tx::focus_next_in`]: lands on the last stop inside `scope` when focus is
    /// outside `scope` (or nowhere), and clamps at the first stop without wrapping or exiting
    /// the host page.
    pub fn focus_previous_in(&mut self, scope: impl Into<String>, ring: bool) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((Some(scope.into()), String::new(), ring, FocusAsk::PreviousIn));
    }

    /// [`Tx::focus`] for focus a closing menu or popover hands back to its trigger, as a web
    /// menu's `onCloseAutoFocus` does after the change that closed it. A modal that opens in the
    /// same change (a dialog a menu's pick opens) keeps focus, and as it closes hands it back to
    /// where focus was before that change, as a web dialog that opened from a menu item records
    /// that item: when it's gone, nothing has focus. Focus this change already asked for (a
    /// pick that focused something with [`Tx::focus`]) or an explicit [`Tx::blur`] stays asked, as
    /// a web menu's restore finds focus moved or cleared outside the menu and leaves it. A
    /// non-ring hand-back (`ring == false`) under pointer modality drops focus instead of focusing
    /// a non-textbox target suppressed by [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only)
    /// or [`El::keyboard_focus_only`](crate::El::keyboard_focus_only) (unless marked
    /// [`El::focus_on_press`](crate::El::focus_on_press)).
    pub fn return_focus(&mut self, key: impl Into<String>, ring: bool) {
        if !self.blur
            && self.cold().and_then(|cold| cold.focus_to.as_ref()).is_none_or(|(.., ask)| *ask == FocusAsk::Return)
        {
            rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus_to = Some((None, key.into(), ring, FocusAsk::Return));
        }
    }

    /// Whether this window enables [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only),
    /// keeping pointer presses off non-textbox controls unless marked
    /// [`El::focus_on_press`](crate::El::focus_on_press).
    pub fn keyboard_focus_only(&self) -> bool {
        self.keyboard_focus_only
    }

    /// Whether keyboard focus was showing its ring (`:focus-visible`) as this event arrived
    /// (or after the transition inside [`El::on_focus_change`] and [`El::on_focus_within_change`]):
    /// the keyboard, not the pointer, has been driving. A menu that opens with it returns focus
    /// to its trigger with the ring.
    pub fn focus_visible(&self) -> bool {
        self.focus_visible
    }

    /// Latches or clears menu access-key underline cues for this window (read during view build
    /// via `rune::runtime::keyboard_cues_visible`). Does not override Windows'
    /// `SPI_GETKEYBOARDCUES` setting when always-on.
    pub fn set_keyboard_cues(&mut self, visible: bool) {
        self.cold_mut().keyboard_cues = Some(visible);
    }

    /// Whether menu access-key underline cues were latched via [`Self::set_keyboard_cues`] when
    /// this event arrived (independent of Windows' `SPI_GETKEYBOARDCUES` always-on preference).
    pub fn keyboard_cues_latched(&self) -> bool {
        self.keyboard_cues_latched
    }

    /// Saves the currently focused element key so a later [`Self::restore_menu_return_focus`] can
    /// hand focus back when dismissing an Alt/F10-activated menu bar.
    pub fn save_menu_return_focus(&mut self) {
        self.cold_mut().menu_return_focus = Some(MenuReturnFocusOp::Save);
    }

    /// Returns focus to the element saved by [`Self::save_menu_return_focus`] (with a keyboard
    /// focus ring), or blurs if nothing was focused before or the saved element is gone. Ignored
    /// when this transaction already issued an explicit [`Self::focus`] or [`Self::blur`].
    pub fn restore_menu_return_focus(&mut self) {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().menu_return_focus = Some(MenuReturnFocusOp::Restore);
    }

    /// Discards any saved pre-menubar focus target without moving focus.
    pub fn clear_menu_return_focus(&mut self) {
        self.cold_mut().menu_return_focus = Some(MenuReturnFocusOp::Clear);
    }

    /// Whether a key brought this change: a key handler, or a control that Return or Space
    /// pressed. A menu that opens from it is a keyboard open (Kobalte's `keyboard` gesture),
    /// which lights its first row and hands focus back to its trigger with the ring, whatever
    /// put focus on the trigger before.
    pub fn by_keys(&self) -> bool {
        self.by_keys
    }

    /// The [`El::selectable`] text selection as this event arrived: the texts it covers with
    /// their selected ranges, the text as copying takes it, and whether collection across unbuilt
    /// virtual rows hit its cap ([`TextSelection::truncated`](crate::TextSelection::truncated)).
    /// `None` when nothing is selected (a single click leaves only a caret-sized selection, which
    /// reads as `None`). What this handler asks with [`Tx::select_text`] and kin shows from the
    /// next event on.
    pub fn text_selection(&self) -> Option<&crate::TextSelection> {
        self.selection.as_deref().or_else(|| {
            self.cold()
                .and_then(|c| c.virtual_selection.as_ref())
                .and_then(|v| v.text_selection())
        })
    }

    /// Logical endpoints of the active [`El::selectable`] text selection when both ends lie
    /// inside the same virtualized list ([`El::virtual_rows`] or [`El::virtualize`]), without
    /// building intermediate offscreen rows or materializing the selected string.
    ///
    /// `None` when nothing is selected, when the selection is collapsed, or when either endpoint
    /// lies outside the virtual list. When an enclosing [`El::virtual_document_copy`] provider
    /// covers the selection, [`VirtualDocumentCopyRange::revision`](crate::VirtualDocumentCopyRange::revision)
    /// carries its revision and [`VirtualDocumentCopyRange::list_path`](crate::VirtualDocumentCopyRange::list_path)
    /// is relative to that provider; otherwise `revision` is `0` and `list_path` is the virtual
    /// list's full tree path.
    pub fn virtual_document_selection(&self) -> Option<&crate::VirtualDocumentCopyRange> {
        self.cold()
            .and_then(|c| c.virtual_selection.as_ref())
            .map(|v| &v.range)
    }

    /// Select bytes `range` of the [`El::selectable`] text named `key` (a key, path or key
    /// path, as [`Cx::layout`](crate::Cx::layout) takes), as if dragged across, after this
    /// handler's commit: an element the same change builds can be selected, and an unbuilt
    /// [`El::virtual_rows`] or [`El::virtualize`] row is built and pinned without scrolling.
    /// The range is clamped to the text and its character boundaries; Cmd+C then copies it and Cmd+A selects all of its text or group.
    /// Nothing happens when `key` (the element's final key; a [`memo`](crate::memo())'s id replaces one set inside) names no selectable text.
    pub fn select_text(&mut self, key: impl Into<String>, range: std::ops::Range<usize>) {
        crate::el::used::mark_selection();
        let cold = self.cold_mut();
        cold.select = Some(SelectRequest::Range(key.into(), range));
        cold.select_from_change = false;
    }

    /// Select from byte `anchor_byte` of the [`El::selectable`] text named `anchor_key` to byte
    /// `focus_byte` of the selectable text named `focus_key`, preserving forward or backward
    /// direction, after this handler's commit.
    ///
    /// Both endpoints may name the same selectable text (including with `focus_byte < anchor_byte`
    /// for a backward selection) or two selectable texts in the same [`El::selection_group`],
    /// whether mounted or in unbuilt [`El::virtual_rows`] or [`El::virtualize`] rows (which are
    /// built and pinned without scrolling). Offsets are clamped to each text and its UTF-8
    /// character boundaries. Nothing happens when either endpoint names no selectable text or when
    /// two distinct endpoints do not share an [`El::selection_group`].
    pub fn select_text_span(
        &mut self,
        anchor_key: impl Into<String>,
        anchor_byte: usize,
        focus_key: impl Into<String>,
        focus_byte: usize,
    ) {
        self.select_text_span_inner(anchor_key.into(), anchor_byte, focus_key.into(), focus_byte);
    }

    fn select_text_span_inner(
        &mut self,
        anchor_key: String,
        anchor_byte: usize,
        focus_key: String,
        focus_byte: usize,
    ) {
        crate::el::used::mark_selection();
        let cold = self.cold_mut();
        cold.select = Some(SelectRequest::Span {
            anchor_key,
            anchor_byte,
            focus_key,
            focus_byte,
        });
        cold.select_from_change = false;
    }

    /// Select all of the [`El::selectable`] text named `key`, or, for any other element, every
    /// selectable text inside it that shares the first one's [`El::selection_group`], as Cmd+A
    /// does (including from the first to the last row of a virtual list): `select_all_text("note")`
    /// on a selectable `Markdown` keyed `note` selects the whole document. After this handler's commit, as [`Tx::select_text`], with its `key` rules.
    pub fn select_all_text(&mut self, key: impl Into<String>) {
        crate::el::used::mark_selection();
        let cold = self.cold_mut();
        cold.select = Some(SelectRequest::All(key.into()));
        cold.select_from_change = false;
    }

    /// Clear the [`El::selectable`] text selection, as a click elsewhere does.
    pub fn clear_text_selection(&mut self) {
        crate::el::used::mark_selection();
        let cold = self.cold_mut();
        cold.select = Some(SelectRequest::Clear);
        cold.select_from_change = false;
    }

    /// Override the active [`El::ime_cursor`] candidate-window rect in view points
    /// (`[x, y, width, height]`), or pass `None` to return to the element's drawn bounds.
    ///
    /// Useful for off-screen-rendered hosts (such as an embedded browser or canvas editor) whose
    /// real text caret lives inside a surface marked with [`El::ime_cursor`]. The override applies
    /// only while an [`El::ime_cursor`] element is active and no built-in `text_input` has focus,
    /// is always suppressed on [`El::secure`] focus, and clears automatically when keyboard focus
    /// moves to another element. Non-finite rectangles clear the override, and negative widths or
    /// heights clamp to `0.0`. When called multiple times in one turn, the last call wins.
    pub fn set_ime_area_override(&mut self, area: Option<[f32; 4]>) {
        if area.is_some() {
            crate::el::used::mark_edit();
        }
        self.cold_mut().ime_area_override = Some(area);
    }
}
