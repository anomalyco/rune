//! Platform text-editing command dispatch (such as macOS `NSResponder::doCommandBySelector:`
//! resolved from `~/Library/KeyBindings/DefaultKeyBinding.dict` and `StandardKeyBinding.dict`).

use rune_text::TextFlow;

use super::*;

/// A standard text-editing command resolved by the host platform's keybinding system (such as
/// macOS AppKit `NSStandardKeyBindingResponding` selectors from `DefaultKeyBinding.dict`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditCmd {
    /// Logical forward by one grapheme (`moveForward:` / `moveForwardAndModifySelection:`).
    MoveForward { extend: bool },
    /// Logical backward by one grapheme (`moveBackward:` / `moveBackwardAndModifySelection:`).
    MoveBackward { extend: bool },
    /// Visual left by one grapheme (`moveLeft:` / `moveLeftAndModifySelection:`).
    MoveLeft { extend: bool },
    /// Visual right by one grapheme (`moveRight:` / `moveRightAndModifySelection:`).
    MoveRight { extend: bool },
    /// Move up one visual line (`moveUp:` / `moveUpAndModifySelection:`).
    MoveUp { extend: bool },
    /// Move down one visual line (`moveDown:` / `moveDownAndModifySelection:`).
    MoveDown { extend: bool },
    /// Logical forward by one word (`moveWordForward:` / `moveWordForwardAndModifySelection:`).
    MoveWordForward { extend: bool },
    /// Logical backward by one word (`moveWordBackward:` / `moveWordBackwardAndModifySelection:`).
    MoveWordBackward { extend: bool },
    /// Visual left by one word (`moveWordLeft:` / `moveWordLeftAndModifySelection:`).
    MoveWordLeft { extend: bool },
    /// Visual right by one word (`moveWordRight:` / `moveWordRightAndModifySelection:`).
    MoveWordRight { extend: bool },
    /// Move to start of visual line (`moveToBeginningOfLine:` / `*AndModifySelection:`).
    MoveToBeginningOfLine { extend: bool },
    /// Move to end of visual line (`moveToEndOfLine:` / `*AndModifySelection:`).
    MoveToEndOfLine { extend: bool },
    /// Move to visual left end of line (`moveToLeftEndOfLine:` / `*AndModifySelection:`).
    MoveToLeftEndOfLine { extend: bool },
    /// Move to visual right end of line (`moveToRightEndOfLine:` / `*AndModifySelection:`).
    MoveToRightEndOfLine { extend: bool },
    /// Move to start of hard paragraph (`moveToBeginningOfParagraph:` / `*AndModifySelection:`).
    MoveToBeginningOfParagraph { extend: bool },
    /// Move to end of hard paragraph (`moveToEndOfParagraph:` / `*AndModifySelection:`).
    MoveToEndOfParagraph { extend: bool },
    /// Move forward to end of current or next hard paragraph (`moveParagraphForwardAndModifySelection:`).
    MoveParagraphForward { extend: bool },
    /// Move backward to start of current or previous hard paragraph (`moveParagraphBackwardAndModifySelection:`).
    MoveParagraphBackward { extend: bool },
    /// Move to start of document (`moveToBeginningOfDocument:` / `*AndModifySelection:`).
    MoveToBeginningOfDocument { extend: bool },
    /// Move to end of document (`moveToEndOfDocument:` / `*AndModifySelection:`).
    MoveToEndOfDocument { extend: bool },
    /// Move caret up one page (`pageUp:` / `pageUpAndModifySelection:`).
    PageUp { extend: bool },
    /// Move caret down one page (`pageDown:` / `pageDownAndModifySelection:`).
    PageDown { extend: bool },
    /// Delete one grapheme/code point backward (`deleteBackward:`).
    DeleteBackward,
    /// Delete one grapheme forward (`deleteForward:`).
    DeleteForward,
    /// Delete one word backward and save to kill buffer (`deleteWordBackward:`).
    DeleteWordBackward,
    /// Delete one word forward and save to kill buffer (`deleteWordForward:`).
    DeleteWordForward,
    /// Delete to start of visual line and save to kill buffer (`deleteToBeginningOfLine:`).
    DeleteToBeginningOfLine,
    /// Delete to end of visual line and save to kill buffer (`deleteToEndOfLine:`).
    DeleteToEndOfLine,
    /// Delete to start of hard paragraph and save to kill buffer (`deleteToBeginningOfParagraph:`).
    DeleteToBeginningOfParagraph,
    /// Delete to end of hard paragraph (or trailing newline) and save to kill buffer (`deleteToEndOfParagraph:`).
    DeleteToEndOfParagraph,
    /// Transpose the two graphemes around (or before at line end) the caret (`transpose:`).
    Transpose,
    /// Insert the last killed text from the kill buffer (`yank:`). Yanking into a secure field
    /// inserts the existing kill buffer (sanitized and budget-checked, matching paste), while
    /// kill commands in a secure field never record deleted secrets into the kill buffer.
    Yank,
    /// Select all text (`selectAll:`).
    SelectAll,
    /// Select the current visual line (`selectLine:`).
    SelectLine,
    /// Select the current hard paragraph (`selectParagraph:`).
    SelectParagraph,
    /// Select the word at the caret (`selectWord:`).
    SelectWord,
    /// Insert a newline or submit a single-line field (`insertNewline:` / `insertParagraphSeparator:`).
    InsertNewline,
    /// Insert a literal newline without submitting (`insertNewlineIgnoringFieldEditor:`).
    InsertNewlineIgnoringFieldEditor,
    /// Insert a soft line break (`insertLineBreak:`).
    InsertLineBreak,
    /// Insert a tab / indent (`insertTab:` / `insertTabIgnoringFieldEditor:`).
    InsertTab,
    /// Outdent list (`insertBacktab:`).
    InsertBacktab,
}

impl EditCmd {
    /// Maps a macOS AppKit `NSStandardKeyBindingResponding` selector name (from
    /// `-[NSTextInputClient doCommandBySelector:]`) to an [`EditCmd`].
    ///
    /// Returns `None` for `noop:`, `cancelOperation:`, viewport-only scroll selectors
    /// (`scrollPageUp:`, `scrollPageDown:`, `scrollToBeginningOfDocument:`,
    /// `scrollToEndOfDocument:`), and unrecognized selectors.
    pub fn from_macos_selector(selector: &str) -> Option<Self> {
        match selector {
            "moveForward:" => Some(Self::MoveForward { extend: false }),
            "moveForwardAndModifySelection:" => Some(Self::MoveForward { extend: true }),
            "moveBackward:" => Some(Self::MoveBackward { extend: false }),
            "moveBackwardAndModifySelection:" => Some(Self::MoveBackward { extend: true }),
            "moveLeft:" => Some(Self::MoveLeft { extend: false }),
            "moveLeftAndModifySelection:" => Some(Self::MoveLeft { extend: true }),
            "moveRight:" => Some(Self::MoveRight { extend: false }),
            "moveRightAndModifySelection:" => Some(Self::MoveRight { extend: true }),
            "moveUp:" => Some(Self::MoveUp { extend: false }),
            "moveUpAndModifySelection:" => Some(Self::MoveUp { extend: true }),
            "moveDown:" => Some(Self::MoveDown { extend: false }),
            "moveDownAndModifySelection:" => Some(Self::MoveDown { extend: true }),
            "moveWordForward:" => Some(Self::MoveWordForward { extend: false }),
            "moveWordForwardAndModifySelection:" => Some(Self::MoveWordForward { extend: true }),
            "moveWordBackward:" => Some(Self::MoveWordBackward { extend: false }),
            "moveWordBackwardAndModifySelection:" => Some(Self::MoveWordBackward { extend: true }),
            "moveWordLeft:" => Some(Self::MoveWordLeft { extend: false }),
            "moveWordLeftAndModifySelection:" => Some(Self::MoveWordLeft { extend: true }),
            "moveWordRight:" => Some(Self::MoveWordRight { extend: false }),
            "moveWordRightAndModifySelection:" => Some(Self::MoveWordRight { extend: true }),
            "moveToBeginningOfLine:" => Some(Self::MoveToBeginningOfLine { extend: false }),
            "moveToBeginningOfLineAndModifySelection:" => Some(Self::MoveToBeginningOfLine { extend: true }),
            "moveToEndOfLine:" => Some(Self::MoveToEndOfLine { extend: false }),
            "moveToEndOfLineAndModifySelection:" => Some(Self::MoveToEndOfLine { extend: true }),
            "moveToLeftEndOfLine:" => Some(Self::MoveToLeftEndOfLine { extend: false }),
            "moveToLeftEndOfLineAndModifySelection:" => Some(Self::MoveToLeftEndOfLine { extend: true }),
            "moveToRightEndOfLine:" => Some(Self::MoveToRightEndOfLine { extend: false }),
            "moveToRightEndOfLineAndModifySelection:" => Some(Self::MoveToRightEndOfLine { extend: true }),
            "moveToBeginningOfParagraph:" => Some(Self::MoveToBeginningOfParagraph { extend: false }),
            "moveToBeginningOfParagraphAndModifySelection:" => Some(Self::MoveToBeginningOfParagraph { extend: true }),
            "moveToEndOfParagraph:" => Some(Self::MoveToEndOfParagraph { extend: false }),
            "moveToEndOfParagraphAndModifySelection:" => Some(Self::MoveToEndOfParagraph { extend: true }),
            "moveParagraphForwardAndModifySelection:" => Some(Self::MoveParagraphForward { extend: true }),
            "moveParagraphBackwardAndModifySelection:" => Some(Self::MoveParagraphBackward { extend: true }),
            "moveToBeginningOfDocument:" => Some(Self::MoveToBeginningOfDocument { extend: false }),
            "moveToBeginningOfDocumentAndModifySelection:" => Some(Self::MoveToBeginningOfDocument { extend: true }),
            "moveToEndOfDocument:" => Some(Self::MoveToEndOfDocument { extend: false }),
            "moveToEndOfDocumentAndModifySelection:" => Some(Self::MoveToEndOfDocument { extend: true }),
            "pageUp:" => Some(Self::PageUp { extend: false }),
            "pageUpAndModifySelection:" => Some(Self::PageUp { extend: true }),
            "pageDown:" => Some(Self::PageDown { extend: false }),
            "pageDownAndModifySelection:" => Some(Self::PageDown { extend: true }),
            "deleteBackward:" | "deleteBackwardByDecomposingPreviousCharacter:" => Some(Self::DeleteBackward),
            "deleteForward:" => Some(Self::DeleteForward),
            "deleteWordBackward:" => Some(Self::DeleteWordBackward),
            "deleteWordForward:" => Some(Self::DeleteWordForward),
            "deleteToBeginningOfLine:" => Some(Self::DeleteToBeginningOfLine),
            "deleteToEndOfLine:" => Some(Self::DeleteToEndOfLine),
            "deleteToBeginningOfParagraph:" => Some(Self::DeleteToBeginningOfParagraph),
            "deleteToEndOfParagraph:" => Some(Self::DeleteToEndOfParagraph),
            "transpose:" => Some(Self::Transpose),
            "yank:" => Some(Self::Yank),
            "selectAll:" => Some(Self::SelectAll),
            "selectLine:" => Some(Self::SelectLine),
            "selectParagraph:" => Some(Self::SelectParagraph),
            "selectWord:" => Some(Self::SelectWord),
            "insertNewline:" | "insertParagraphSeparator:" => Some(Self::InsertNewline),
            "insertNewlineIgnoringFieldEditor:" => Some(Self::InsertNewlineIgnoringFieldEditor),
            "insertLineBreak:" => Some(Self::InsertLineBreak),
            "insertTab:" | "insertTabIgnoringFieldEditor:" => Some(Self::InsertTab),
            "insertBacktab:" => Some(Self::InsertBacktab),
            _ => None,
        }
    }

    /// Whether this command only moves the caret or updates selection and is safe on a read-only
    /// text field.
    pub const fn is_read_only_safe(self) -> bool {
        matches!(
            self,
            Self::MoveForward { .. }
                | Self::MoveBackward { .. }
                | Self::MoveLeft { .. }
                | Self::MoveRight { .. }
                | Self::MoveUp { .. }
                | Self::MoveDown { .. }
                | Self::MoveWordForward { .. }
                | Self::MoveWordBackward { .. }
                | Self::MoveWordLeft { .. }
                | Self::MoveWordRight { .. }
                | Self::MoveToBeginningOfLine { .. }
                | Self::MoveToEndOfLine { .. }
                | Self::MoveToLeftEndOfLine { .. }
                | Self::MoveToRightEndOfLine { .. }
                | Self::MoveToBeginningOfParagraph { .. }
                | Self::MoveToEndOfParagraph { .. }
                | Self::MoveParagraphForward { .. }
                | Self::MoveParagraphBackward { .. }
                | Self::MoveToBeginningOfDocument { .. }
                | Self::MoveToEndOfDocument { .. }
                | Self::PageUp { .. }
                | Self::PageDown { .. }
                | Self::SelectAll
                | Self::SelectLine
                | Self::SelectParagraph
                | Self::SelectWord
        )
    }

    const fn preserves_column(self) -> bool {
        matches!(
            self,
            Self::MoveUp { .. } | Self::MoveDown { .. } | Self::PageUp { .. } | Self::PageDown { .. }
        )
    }

    const fn is_multi_caret_move(self) -> bool {
        matches!(
            self,
            Self::MoveForward { .. }
                | Self::MoveBackward { .. }
                | Self::MoveLeft { .. }
                | Self::MoveRight { .. }
                | Self::MoveUp { .. }
                | Self::MoveDown { .. }
                | Self::MoveWordForward { .. }
                | Self::MoveWordBackward { .. }
                | Self::MoveWordLeft { .. }
                | Self::MoveWordRight { .. }
                | Self::MoveToBeginningOfLine { .. }
                | Self::MoveToEndOfLine { .. }
                | Self::MoveToLeftEndOfLine { .. }
                | Self::MoveToRightEndOfLine { .. }
                | Self::MoveToBeginningOfParagraph { .. }
                | Self::MoveToEndOfParagraph { .. }
                | Self::MoveParagraphForward { .. }
                | Self::MoveParagraphBackward { .. }
                | Self::PageUp { .. }
                | Self::PageDown { .. }
        )
    }
}

/// Platform text-editing commands resolved for one key press (such as macOS AppKit
/// `doCommandBySelector:` selectors from `DefaultKeyBinding.dict`).
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyCommands {
    /// Recognized [`EditCmd`]s in invocation order.
    pub cmds: Vec<EditCmd>,
    /// True whenever the platform dispatched at least one non-`noop:` selector via
    /// `doCommandBySelector:`, even if no selector mapped to an [`EditCmd`], so bogus Option
    /// character text is never inserted into a focused text field.
    pub from_selector: bool,
}

impl KeyCommands {
    /// Translates macOS `doCommandBySelector:` selector names (in invocation order) into a
    /// [`KeyCommands`] bundle, ignoring empty strings and `"noop:"`.
    pub fn from_macos_selectors<S: AsRef<str>>(selectors: &[S]) -> Self {
        let mut cmds = Vec::new();
        let mut from_selector = false;
        for selector in selectors {
            let s = selector.as_ref();
            if s.is_empty() || s == "noop:" {
                continue;
            }
            from_selector = true;
            if let Some(cmd) = EditCmd::from_macos_selector(s) {
                cmds.push(cmd);
            }
        }
        Self { cmds, from_selector }
    }

    /// True when no selector and no commands are present.
    pub fn is_empty(&self) -> bool {
        !self.from_selector && self.cmds.is_empty()
    }
}

/// Stores killed text in `kill_buffer` for a subsequent `EditCmd::Yank`. Skips secure
/// fields so passwords never enter the kill buffer (while `Yank` still inserts an existing
/// non-secret kill buffer into a secure field, matching standard paste).
fn record_kill(kill_buffer: &mut Option<&mut String>, secure: bool, killed: &str) {
    if !secure && !killed.is_empty() && let Some(buf) = kill_buffer.as_deref_mut() {
        buf.clear();
        buf.push_str(killed);
    }
}

impl TextEdit {
    /// Executes a sequence of platform [`EditCmd`]s in order (such as a multi-selector array in
    /// macOS `DefaultKeyBinding.dict`). Drops the cached `layout` for subsequent commands in the
    /// same batch if an earlier command mutates the text buffer.
    #[doc(hidden)]
    pub fn apply_commands(
        &mut self,
        cmds: &[EditCmd],
        mut layout: Option<TextFlow<'_>>,
        read_only: bool,
        mut kill_buffer: Option<&mut String>,
        page_lines: usize,
    ) -> EditOutcome {
        let mut combined = EditOutcome::default();
        for &cmd in cmds {
            let rev_before = self.content_rev;
            let out = self.apply_command(
                cmd,
                layout,
                read_only,
                kill_buffer.as_deref_mut(),
                page_lines,
            );
            combined.submit |= out.submit;
            combined.blur |= out.blur;
            if out.copy.is_some() {
                combined.copy = out.copy;
            }
            if self.content_rev != rev_before {
                layout = None;
            }
        }
        combined
    }

    /// Executes one platform [`EditCmd`] on this text field.
    #[doc(hidden)]
    pub fn apply_command(
        &mut self,
        cmd: EditCmd,
        layout: Option<TextFlow<'_>>,
        read_only: bool,
        mut kill_buffer: Option<&mut String>,
        page_lines: usize,
    ) -> EditOutcome {
        if read_only && !cmd.is_read_only_safe() {
            return EditOutcome::default();
        }
        self.sync_invariants();
        self.normalize_hidden_selection();
        let column = std::mem::take(&mut self.column);
        if !self.secondary.is_empty() && cmd.is_multi_caret_move() {
            self.multi_apply_move(cmd, layout, column, page_lines);
            return EditOutcome::default();
        }
        self.apply_command_single(cmd, layout, read_only, column, &mut kill_buffer, page_lines)
    }

    fn multi_apply_move(
        &mut self,
        cmd: EditCmd,
        layout: Option<TextFlow<'_>>,
        primary_col: Column,
        page_lines: usize,
    ) {
        let mut secondary = std::mem::take(&mut self.secondary);
        let mut no_kill = None;
        let _outcome = self.apply_command_single(cmd, layout, true, primary_col, &mut no_kill, page_lines);
        let p_anchor = self.anchor;
        let p_focus = self.focus;
        let p_col = self.column;
        let p_aff = self.affinity;

        for c in &mut secondary {
            self.anchor = c.anchor;
            self.focus = c.focus;
            self.column = c.column;
            self.affinity = c.affinity;
            let _outcome = self.apply_command_single(cmd, layout, true, c.column, &mut no_kill, page_lines);
            c.anchor = self.anchor;
            c.focus = self.focus;
            c.column = self.column;
            c.affinity = self.affinity;
        }

        self.anchor = p_anchor;
        self.focus = p_focus;
        self.column = p_col;
        self.affinity = p_aff;
        self.secondary = secondary;
        self.normalize_carets();
    }

    fn apply_command_single(
        &mut self,
        cmd: EditCmd,
        layout: Option<TextFlow<'_>>,
        read_only: bool,
        column: Column,
        kill_buffer: &mut Option<&mut String>,
        page_lines: usize,
    ) -> EditOutcome {
        let out = EditOutcome::default();
        if self.is_hidden_multiline() && cmd.is_read_only_safe() && !matches!(cmd, EditCmd::SelectAll) {
            let extend = matches!(
                cmd,
                EditCmd::MoveForward { extend: true }
                    | EditCmd::MoveBackward { extend: true }
                    | EditCmd::MoveLeft { extend: true }
                    | EditCmd::MoveRight { extend: true }
                    | EditCmd::MoveUp { extend: true }
                    | EditCmd::MoveDown { extend: true }
                    | EditCmd::MoveWordForward { extend: true }
                    | EditCmd::MoveWordBackward { extend: true }
                    | EditCmd::MoveWordLeft { extend: true }
                    | EditCmd::MoveWordRight { extend: true }
                    | EditCmd::MoveToBeginningOfLine { extend: true }
                    | EditCmd::MoveToEndOfLine { extend: true }
                    | EditCmd::MoveToLeftEndOfLine { extend: true }
                    | EditCmd::MoveToRightEndOfLine { extend: true }
                    | EditCmd::MoveToBeginningOfParagraph { extend: true }
                    | EditCmd::MoveToEndOfParagraph { extend: true }
                    | EditCmd::MoveParagraphForward { extend: true }
                    | EditCmd::MoveParagraphBackward { extend: true }
                    | EditCmd::MoveToBeginningOfDocument { extend: true }
                    | EditCmd::MoveToEndOfDocument { extend: true }
                    | EditCmd::PageUp { extend: true }
                    | EditCmd::PageDown { extend: true }
                    | EditCmd::SelectLine
                    | EditCmd::SelectParagraph
                    | EditCmd::SelectWord
            );
            self.focus = self.text.len();
            self.anchor = if extend { 0 } else { self.focus };
            return out;
        }

        if cmd.preserves_column() {
            self.column = column;
        }
        if cmd.is_read_only_safe() {
            self.break_history_group();
        }

        match cmd {
            EditCmd::MoveLeft { extend } => {
                let ev = KeyEvent { key: Key::Left, mods: Mods { shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveRight { extend } => {
                let ev = KeyEvent { key: Key::Right, mods: Mods { shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveUp { extend } => {
                let ev = KeyEvent { key: Key::Up, mods: Mods { shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveDown { extend } => {
                let ev = KeyEvent { key: Key::Down, mods: Mods { shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveWordLeft { extend } => {
                let ev = KeyEvent { key: Key::Left, mods: Mods { alt: true, shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveWordRight { extend } => {
                let ev = KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: extend, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::MoveForward { extend } => {
                let i = self.next_visible_char(self.focus);
                self.move_h((i, parley::Affinity::Downstream), extend, true, layout);
            }
            EditCmd::MoveBackward { extend } => {
                let i = self.prev_visible_char(self.focus);
                self.move_h((i, parley::Affinity::Downstream), extend, false, layout);
            }
            EditCmd::MoveWordForward { extend } => {
                let i = self.next_word(self.focus);
                self.move_h((i, parley::Affinity::Downstream), extend, true, layout);
            }
            EditCmd::MoveWordBackward { extend } => {
                let i = self.prev_word(self.focus);
                self.move_h((i, parley::Affinity::Downstream), extend, false, layout);
            }
            EditCmd::MoveToBeginningOfLine { extend } | EditCmd::MoveToLeftEndOfLine { extend } => {
                let to = self.line_edge(layout, false);
                self.set(to, extend);
            }
            EditCmd::MoveToEndOfLine { extend } | EditCmd::MoveToRightEndOfLine { extend } => {
                let to = self.line_edge(layout, true);
                self.set(to, extend);
            }
            EditCmd::MoveToBeginningOfParagraph { extend } => {
                let to = self.paragraph_start(self.focus);
                self.set(to, extend);
            }
            EditCmd::MoveToEndOfParagraph { extend } => {
                let to = self.paragraph_end(self.focus);
                self.set(to, extend);
            }
            EditCmd::MoveParagraphBackward { extend } => {
                let start = self.paragraph_start(self.focus);
                let to = if start == self.focus && start > 0 {
                    self.paragraph_start(start - 1)
                } else {
                    start
                };
                self.set(to, extend);
            }
            EditCmd::MoveParagraphForward { extend } => {
                let end = self.paragraph_end(self.focus);
                let to = if end == self.focus && end < self.text.len() {
                    self.paragraph_end((end + 1).min(self.text.len()))
                } else {
                    end
                };
                self.set(to, extend);
            }
            EditCmd::MoveToBeginningOfDocument { extend } => {
                self.clear_extra_carets();
                self.set(0, extend);
            }
            EditCmd::MoveToEndOfDocument { extend } => {
                self.clear_extra_carets();
                self.set(self.text.len(), extend);
            }
            EditCmd::PageUp { extend } => {
                self.page_move(layout, false, extend, column, page_lines);
            }
            EditCmd::PageDown { extend } => {
                self.page_move(layout, true, extend, column, page_lines);
            }
            EditCmd::DeleteBackward => {
                let ev = KeyEvent { key: Key::Backspace, mods: Mods::default() };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::DeleteForward => {
                let ev = KeyEvent { key: Key::Delete, mods: Mods::default() };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::DeleteWordBackward => {
                if !self.secondary.is_empty() {
                    self.multi_backspace(true, false);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let (from, to, kind) = if a != b {
                        (a, b, EditKind::Delete)
                    } else if a > 0 {
                        (self.prev_word(a), a, EditKind::DeleteRun)
                    } else {
                        (a, a, EditKind::DeleteRun)
                    };
                    if from < to {
                        record_kill(kill_buffer, self.secure, &self.text[from..to]);
                        self.replace((from, to), "", kind);
                    }
                }
            }
            EditCmd::DeleteWordForward => {
                if !self.secondary.is_empty() {
                    self.multi_delete(true);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let (from, to, kind) = if a != b {
                        (a, b, EditKind::Delete)
                    } else if a < self.text.len() {
                        (a, self.next_word(a), EditKind::DeleteRun)
                    } else {
                        (a, a, EditKind::DeleteRun)
                    };
                    if from < to {
                        record_kill(kill_buffer, self.secure, &self.text[from..to]);
                        self.replace((from, to), "", kind);
                    }
                }
            }
            EditCmd::DeleteToBeginningOfLine => {
                self.break_history_group();
                if !self.secondary.is_empty() {
                    self.multi_backspace(false, true);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let (from, to) = if a != b {
                        (a, b)
                    } else {
                        (self.line_edge(layout, false), a)
                    };
                    if from < to {
                        record_kill(kill_buffer, self.secure, &self.text[from..to]);
                        self.replace((from, to), "", EditKind::DeleteRun);
                    }
                }
            }
            EditCmd::DeleteToBeginningOfParagraph => {
                self.break_history_group();
                if !self.secondary.is_empty() {
                    self.multi_backspace(false, true);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let (from, to) = if a != b {
                        (a, b)
                    } else {
                        (self.paragraph_start(a), a)
                    };
                    if from < to {
                        record_kill(kill_buffer, self.secure, &self.text[from..to]);
                        self.replace((from, to), "", EditKind::DeleteRun);
                    }
                }
            }
            EditCmd::DeleteToEndOfLine => {
                self.break_history_group();
                if !self.secondary.is_empty() {
                    self.multi_delete_to_end(layout, false);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let to = if a != b {
                        b
                    } else {
                        let end = self.line_edge(layout, true);
                        if end > a {
                            end
                        } else if a < self.text.len() && self.text.as_bytes()[a] == b'\n' {
                            next_char(&self.text, a)
                        } else {
                            a
                        }
                    };
                    if to > a {
                        record_kill(kill_buffer, self.secure, &self.text[a..to]);
                        self.replace((a, to), "", EditKind::DeleteRun);
                    }
                }
            }
            EditCmd::DeleteToEndOfParagraph => {
                self.break_history_group();
                if !self.secondary.is_empty() {
                    self.multi_delete_to_end(layout, true);
                } else if self.is_hidden_multiline() && self.is_pristine() {
                    self.insert("");
                } else {
                    let (a, b) = self.range();
                    let to = if a != b {
                        b
                    } else {
                        let end = self.paragraph_end(a);
                        if end > a {
                            end
                        } else if a < self.text.len() {
                            next_char(&self.text, a)
                        } else {
                            a
                        }
                    };
                    if to > a {
                        record_kill(kill_buffer, self.secure, &self.text[a..to]);
                        self.replace((a, to), "", EditKind::DeleteRun);
                    }
                }
            }
            EditCmd::Transpose => {
                self.transpose_at_caret();
            }
            EditCmd::Yank => {
                if let Some(killed) = kill_buffer.as_deref() && !killed.is_empty() {
                    let clean = self.sanitize(killed);
                    if !clean.is_empty() {
                        self.break_history_group();
                        if !self.secondary.is_empty() && !self.secure {
                            self.multi_insert(&clean, EditKind::Other, EditOrigin::User);
                        } else {
                            self.replace_with_origin(self.range(), &clean, EditKind::Other, EditOrigin::User);
                        }
                    }
                }
            }
            EditCmd::SelectAll => {
                self.anchor = 0;
                self.focus = self.text.len();
                self.secondary.clear();
                self.typing = Typing::Inherited;
            }
            EditCmd::SelectLine => {
                self.clear_extra_carets();
                let start = self.line_edge(layout, false);
                let end = self.line_edge(layout, true);
                self.set_selection(start, end);
            }
            EditCmd::SelectParagraph => {
                self.clear_extra_carets();
                let start = self.paragraph_start(self.focus);
                let end = self.paragraph_end(self.focus);
                self.set_selection(start, end);
            }
            EditCmd::SelectWord => {
                self.clear_extra_carets();
                let range = self.word_at(self.focus);
                self.set_selection(range.start, range.end);
            }
            EditCmd::InsertNewline => {
                if self.preedit().is_none() {
                    let ev = KeyEvent { key: Key::Enter, mods: Mods::default() };
                    return self.key_inner(&ev, layout, read_only);
                }
            }
            EditCmd::InsertNewlineIgnoringFieldEditor => {
                if self.preedit().is_none() && !self.is_single_line() {
                    if !self.secondary.is_empty() && !self.secure {
                        self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                    } else {
                        self.insert_newline(Block::Paragraph, false);
                    }
                }
            }
            EditCmd::InsertLineBreak => {
                if self.preedit().is_none() && !self.is_single_line() {
                    if !self.secondary.is_empty() && !self.secure {
                        self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                    } else {
                        let block = self.active_block();
                        self.insert_newline(block, true);
                    }
                }
            }
            EditCmd::InsertTab => {
                let ev = KeyEvent { key: Key::Tab, mods: Mods::default() };
                return self.key_inner(&ev, layout, read_only);
            }
            EditCmd::InsertBacktab => {
                let ev = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };
                return self.key_inner(&ev, layout, read_only);
            }
        }
        out
    }

    fn paragraph_start(&self, at: usize) -> usize {
        if self.is_masked() {
            return 0;
        }
        let at = at.min(self.text.len());
        self.text[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    pub(super) fn paragraph_end(&self, at: usize) -> usize {
        if self.is_masked() {
            return self.text.len();
        }
        let at = at.min(self.text.len());
        self.text[at..].find('\n').map_or(self.text.len(), |i| at + i)
    }

    /// The UAX #29 word range around byte `at` of `self.text` (for `selectWord:`):
    /// returns `0..self.text.len()` on masked fields so passwords never leak word boundaries,
    /// the full pill range when `at` falls inside or at a pill, and otherwise the enclosing
    /// word range clipped to avoid splitting adjacent pills.
    pub(super) fn word_at(&self, at: usize) -> Range<usize> {
        if self.is_masked() {
            return 0..self.text.len();
        }
        if self.text.is_empty() {
            return 0..0;
        }
        let at = Self::clamp_char_boundary(&self.text, at);
        if let Some(pill) = self
            .marks
            .iter()
            .find(|m| m.mark.is_pill() && m.start <= at && at < m.end)
            .or_else(|| {
                (at == self.text.len())
                    .then(|| self.marks.iter().find(|m| m.mark.is_pill() && m.start < at && at <= m.end))
                    .flatten()
            })
        {
            return pill.start..pill.end;
        }
        use unicode_segmentation::UnicodeSegmentation;
        let mut prev: Option<Range<usize>> = None;
        for (i, w) in self.text.split_word_bound_indices() {
            let r = i..i + w.len();
            if r.start <= at && at < r.end {
                if w.trim().is_empty()
                    && r.start == at
                    && let Some(p) = prev.as_ref()
                    && !self.text[p.clone()].trim().is_empty()
                {
                    return self.clip_word_to_pills(p.clone(), at);
                }
                return self.clip_word_to_pills(r, at);
            }
            prev = Some(r);
        }
        if let Some(p) = prev {
            return self.clip_word_to_pills(p, at);
        }
        at..at
    }

    fn clip_word_to_pills(&self, mut range: Range<usize>, at: usize) -> Range<usize> {
        for m in self.marks.iter().filter(|m| m.mark.is_pill()) {
            if m.end <= range.start || m.start >= range.end {
                continue;
            }
            if m.end <= at {
                range.start = range.start.max(m.end);
            } else if m.start >= at {
                range.end = range.end.min(m.start);
            } else {
                return m.start..m.end;
            }
        }
        range
    }

    fn page_move(
        &mut self,
        layout: Option<TextFlow<'_>>,
        down: bool,
        extend: bool,
        column: Column,
        page_lines: usize,
    ) {
        let steps = page_lines.max(1);
        let n = self.text.len();
        let mut kept = column.goal();
        let mut cur = self.focus;
        if self.is_masked() {
            cur = if down { n } else { 0 };
        } else if let Some(l) = layout {
            for _ in 0..steps {
                match l.move_line(self.display_index(cur), down, kept) {
                    Some((j, x)) => {
                        kept = Some(x);
                        let next = self.model_index_nearest(j).min(n);
                        if next == cur {
                            cur = if down { n } else { 0 };
                            break;
                        }
                        cur = next;
                    }
                    None => {
                        cur = if down { n } else { 0 };
                        break;
                    }
                }
            }
        } else {
            let line_start = self.paragraph_start(cur);
            let col_chars = self.text[line_start..cur].chars().count();
            if down {
                let mut at = cur;
                for _ in 0..steps {
                    match self.text[at..].find('\n') {
                        Some(rel) => at += rel + 1,
                        None => {
                            at = n;
                            break;
                        }
                    }
                }
                if at < n {
                    let line_end = self.paragraph_end(at);
                    cur = self.text[at..line_end]
                        .char_indices()
                        .nth(col_chars)
                        .map_or(line_end, |(off, _)| at + off);
                } else {
                    cur = n;
                }
            } else {
                let mut start = line_start;
                let mut hit_top = false;
                for _ in 0..steps {
                    if start == 0 {
                        hit_top = true;
                        break;
                    }
                    start = self.paragraph_start(start - 1);
                }
                if hit_top {
                    cur = 0;
                } else {
                    let line_end = self.paragraph_end(start);
                    cur = self.text[start..line_end]
                        .char_indices()
                        .nth(col_chars)
                        .map_or(line_end, |(off, _)| start + off);
                }
            }
        }
        if extend {
            self.focus = self.extend_out_of_rule(cur, down);
            self.snap_to_pills();
            self.snap_to_display_transforms();
            self.typing = Typing::Inherited;
        } else {
            let target = self.out_of_rule(cur, down);
            self.set_caret(target);
        }
        self.column = kept.map_or(Column::Free, Column::Kept);
    }

    /// Swaps the two extended UAX #29 grapheme clusters around the caret (or before the caret
    /// at line/text end). `prev_char` and `next_char` step by extended grapheme clusters so
    /// combining marks and emoji ZWJ sequences stay intact.
    fn transpose_at_caret(&mut self) {
        if self.is_masked()
            || self.has_display_transforms()
            || !self.secondary.is_empty()
            || self.anchor != self.focus
        {
            return;
        }
        let pos = self.focus;
        let len = self.text.len();
        if pos == 0 {
            return;
        }
        let (a, b, c) = if pos < len && !self.text[pos..].starts_with('\n') {
            let prev = prev_char(&self.text, pos);
            let next = next_char(&self.text, pos);
            if self.text[prev..pos].contains('\n') || self.text[pos..next].contains('\n') {
                return;
            }
            (prev, pos, next)
        } else {
            let p2 = prev_char(&self.text, pos);
            if p2 == 0 || self.text[p2..pos].contains('\n') {
                return;
            }
            let p1 = prev_char(&self.text, p2);
            if self.text[p1..p2].contains('\n') {
                return;
            }
            (p1, p2, pos)
        };
        if self.marks.iter().any(|m| m.mark.is_pill() && m.start < c && a < m.end) {
            return;
        }
        let mut swapped = String::with_capacity(c - a);
        swapped.push_str(&self.text[b..c]);
        swapped.push_str(&self.text[a..b]);
        self.break_history_group();
        self.replace((a, c), &swapped, EditKind::Other);
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;