//! Standard `Edit > Undo` and `Edit > Redo` menu-item validation state and
//! [`Tx::set_standard_undo_state`].

#![forbid(unsafe_code)]

use crate::Tx;

/// Availability and optional contextual title for a single standard `Edit > Undo` or
/// `Edit > Redo` menu item (for example `"Undo Move \"notes.md\""`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StandardUndoItem {
    enabled: bool,
    title: Option<String>,
}

impl StandardUndoItem {
    /// A disabled item using the default localized label (`Undo` / `Redo`).
    #[inline]
    pub const fn disabled() -> Self {
        Self { enabled: false, title: None }
    }

    /// An enabled item using the default localized label (`Undo` / `Redo`).
    #[inline]
    pub const fn enabled() -> Self {
        Self { enabled: true, title: None }
    }

    /// An enabled item with a contextual `title` (for example `"Undo Rename"`).
    #[inline]
    pub fn enabled_with_title(title: impl Into<String>) -> Self {
        Self::enabled().with_title(title)
    }

    /// Sets a contextual `title` for this item. An empty string clears back to the default
    /// localized label.
    #[inline]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.set_title_inner(title.into());
        self
    }

    fn set_title_inner(&mut self, title: String) {
        self.title = (!title.is_empty()).then_some(title);
    }

    /// Whether the menu item is enabled.
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Contextual title override, or `None` to use the default localized label.
    #[inline]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }
}

/// Availability and optional contextual titles for the standard macOS `Edit > Undo` and
/// `Edit > Redo` menu items when no editable text field holds keyboard focus.
///
/// Set per window with [`Tx::set_standard_undo_state`] or as an app-wide fallback with
/// `AppHandle::set_standard_undo_state`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StandardUndoState {
    undo: StandardUndoItem,
    redo: StandardUndoItem,
}

impl StandardUndoState {
    /// Creates a state from explicit `undo` and `redo` items.
    #[inline]
    pub const fn new(undo: StandardUndoItem, redo: StandardUndoItem) -> Self {
        Self { undo, redo }
    }

    /// Both `Undo` and `Redo` disabled with their default localized labels.
    #[inline]
    pub const fn disabled() -> Self {
        Self {
            undo: StandardUndoItem::disabled(),
            redo: StandardUndoItem::disabled(),
        }
    }

    /// Replaces the `Undo` item.
    #[inline]
    pub fn with_undo(mut self, undo: StandardUndoItem) -> Self {
        self.undo = undo;
        self
    }

    /// Replaces the `Redo` item.
    #[inline]
    pub fn with_redo(mut self, redo: StandardUndoItem) -> Self {
        self.redo = redo;
        self
    }

    /// The `Undo` item state.
    #[inline]
    pub const fn undo(&self) -> &StandardUndoItem {
        &self.undo
    }

    /// The `Redo` item state.
    #[inline]
    pub const fn redo(&self) -> &StandardUndoItem {
        &self.redo
    }
}

impl Tx {
    /// Sets (or clears when `None`) this window's override for the standard macOS `Edit > Undo`
    /// and `Edit > Redo` menu items when no editable text field is focused.
    ///
    /// Precedence during AppKit `validateMenuItem:` is:
    /// 1. Focused editable text field (its own undo/redo history and default localized labels;
    ///    editable secure fields disable both items, while read-only and disabled fields fall
    ///    through to match `⌘Z` bubbling).
    /// 2. This window's `Tx::set_standard_undo_state` override (retained across native window
    ///    recreation).
    /// 3. The app-wide `AppHandle::set_standard_undo_state` fallback.
    /// 4. Default: always enabled with the default localized labels.
    ///
    /// Passing `None` clears the per-window override back to the app-wide fallback. No-op off
    /// macOS and in headless runs.
    pub fn set_standard_undo_state(&mut self, state: Option<StandardUndoState>) {
        self.cold_mut().standard_undo_state = Some(state);
    }
}
