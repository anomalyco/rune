//! Shared `O(1)` inline-rename editing state on [`TreeState`].

use rune::TextEdit;

use super::TreeState;

/// Single active inline-rename session owned by [`TreeState`].
pub(super) struct TreeEdit {
    pub(super) id: String,
    pub(super) editor: TextEdit,
    pub(super) needs_focus: bool,
}

impl TreeState {
    /// Verifies `id` exists and is not hidden by an active filter, reveals it if collapsed
    /// (without mutating underlying branch expansion while a filter is active), and confirms it
    /// appears in the visible row list.
    fn prepare_edit(&mut self, id: &str) -> bool {
        let Some(&idx) = self.index.get(id) else {
            return false;
        };
        if !self.shown(idx) {
            return false;
        }
        if self.visible_row(id).is_none() {
            if self.filter.is_some() {
                let mut p = self.nodes[idx].parent;
                while let Some(j) = p {
                    self.set_open(j, true);
                    p = self.nodes[j].parent;
                }
            } else {
                self.expand_to(id);
            }
        }
        self.visible_row(id).is_some()
    }

    /// Starts inline editing on node `id` with `initial` text fully selected, requesting initial
    /// editor focus on mount. Expands collapsed ancestors so the row is visible. Returns `false`
    /// (leaving any active edit untouched) if `id` is missing or hidden by an active filter.
    pub fn begin_edit(&mut self, id: &str, initial: impl Into<String>) -> bool {
        if !self.prepare_edit(id) {
            return false;
        }
        let text = initial.into();
        let len = text.len();
        let mut editor = TextEdit::new(text);
        editor.set_selection(0, len);
        self.edit = Some(TreeEdit {
            id: id.to_owned(),
            editor,
            needs_focus: true,
        });
        true
    }

    /// Like [`Self::begin_edit`], selecting only the filename stem (`0..stem_end`) for leaf nodes
    /// while selecting the full name for branches (folders) and dotfiles such as `".gitignore"`.
    /// Returns `false` if `id` is missing or hidden by an active filter.
    pub fn begin_edit_stem(&mut self, id: &str, initial: impl Into<String>) -> bool {
        if !self.prepare_edit(id) {
            return false;
        }
        let text = initial.into();
        let sel_end = if self.is_branch(id) {
            text.len()
        } else {
            text.rfind('.').filter(|&i| i > 0).unwrap_or(text.len())
        };
        let mut editor = TextEdit::new(text);
        editor.set_selection(0, sel_end);
        self.edit = Some(TreeEdit {
            id: id.to_owned(),
            editor,
            needs_focus: true,
        });
        true
    }

    /// The node ID currently being edited inline, if any.
    pub fn editing(&self) -> Option<&str> {
        self.edit.as_ref().map(|e| e.id.as_str())
    }

    /// Whether node `id` is the currently active inline-rename target (`O(1)`).
    pub fn is_editing(&self, id: &str) -> bool {
        self.edit.as_ref().is_some_and(|e| e.id == id)
    }

    /// Read-only access to the active inline [`TextEdit`] buffer, if any.
    pub fn editor(&self) -> Option<&TextEdit> {
        self.edit.as_ref().map(|e| &e.editor)
    }

    /// Mutable access to the active inline [`TextEdit`] buffer, if any.
    pub fn editor_mut(&mut self) -> Option<&mut TextEdit> {
        self.edit.as_mut().map(|e| &mut e.editor)
    }

    /// Cancels and clears the active inline edit, returning the cancelled node's ID if one was
    /// active.
    pub fn cancel_edit(&mut self) -> Option<String> {
        self.edit.take().map(|e| e.id)
    }

    /// Finishes and clears the active inline edit, returning `(id, draft_text)` if one was active.
    pub fn take_edit(&mut self) -> Option<(String, String)> {
        self.edit
            .take()
            .map(|mut e| (e.id, std::mem::take(&mut e.editor.text)))
    }

    /// Consumes the pending one-shot focus request for the active inline editor, returning `true`
    /// once per [`Self::begin_edit`] / [`Self::begin_edit_stem`] call.
    pub fn take_edit_focus_request(&mut self) -> bool {
        self.edit
            .as_mut()
            .is_some_and(|e| std::mem::replace(&mut e.needs_focus, false))
    }
}