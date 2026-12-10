//! Platform text-editing command dispatch (such as macOS `NSResponder::doCommandBySelector:`
//! resolved from `~/Library/KeyBindings/DefaultKeyBinding.dict` and `StandardKeyBinding.dict`).

use rune_text::TextFlow;

use super::*;

macro_rules! define_edit_cmds {
    (
        paired_moves { $( $(#[$p_doc:meta])* $p_var:ident => $p_stem:literal, )* }
        extend_only_moves { $( $(#[$e_doc:meta])* $e_var:ident => $e_stem:literal, )* }
        units { $( $(#[$u_doc:meta])* $u_var:ident => [$($u_stem:literal),+], )* }
    ) => {
        /// A standard text-editing command resolved by the host platform's keybinding system (such as
        /// macOS AppKit `NSStandardKeyBindingResponding` selectors from `DefaultKeyBinding.dict`).
        #[doc(hidden)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum EditCmd {
            $( $(#[$p_doc])* $p_var { extend: bool }, )*
            $( $(#[$e_doc])* $e_var { extend: bool }, )*
            $( $(#[$u_doc])* $u_var, )*
        }

        impl EditCmd {
            /// Maps a macOS AppKit `NSStandardKeyBindingResponding` selector name (from
            /// `-[NSTextInputClient doCommandBySelector:]`) to an [`EditCmd`].
            ///
            /// Returns `None` for `noop:`, `cancelOperation:`, viewport-only scroll selectors
            /// (`scrollPageUp:`, `scrollPageDown:`, `scrollToBeginningOfDocument:`,
            /// `scrollToEndOfDocument:`), and unrecognized selectors.
            pub fn from_macos_selector(selector: &str) -> Option<Self> {
                let stem = selector.strip_suffix(':')?;
                let (stem, extend) = match stem.strip_suffix("AndModifySelection") {
                    Some(base) => (base, true),
                    None => (stem, false),
                };
                match stem {
                    $( $p_stem => Some(Self::$p_var { extend }), )*
                    $( $e_stem if extend => Some(Self::$e_var { extend: true }), )*
                    $( $($u_stem)|+ if !extend => Some(Self::$u_var), )*
                    _ => None,
                }
            }

            const fn move_extend(self) -> Option<bool> {
                match self {
                    $( Self::$p_var { extend } )|* | $( Self::$e_var { extend } )|* => Some(extend),
                    _ => None,
                }
            }

            /// Whether this command only moves the caret or updates selection and is safe on a read-only
            /// text field.
            pub const fn is_read_only_safe(self) -> bool {
                self.move_extend().is_some()
                    || matches!(self, Self::SelectAll | Self::SelectLine | Self::SelectParagraph | Self::SelectWord)
            }

            const fn preserves_column(self) -> bool {
                matches!(self, Self::MoveUp { .. } | Self::MoveDown { .. } | Self::PageUp { .. } | Self::PageDown { .. })
            }

            const fn is_multi_caret_move(self) -> bool {
                self.move_extend().is_some()
                    && !matches!(self, Self::MoveToBeginningOfDocument { .. } | Self::MoveToEndOfDocument { .. })
            }

            const fn hidden_multiline_extend(self) -> bool {
                matches!(self.move_extend(), Some(true))
                    || matches!(self, Self::SelectLine | Self::SelectParagraph | Self::SelectWord)
            }
        }
    };
}

define_edit_cmds! {
    paired_moves {
        /// Logical forward by one grapheme (`moveForward:` / `moveForwardAndModifySelection:`).
        MoveForward => "moveForward",
        /// Logical backward by one grapheme (`moveBackward:` / `moveBackwardAndModifySelection:`).
        MoveBackward => "moveBackward",
        /// Visual left by one grapheme (`moveLeft:` / `moveLeftAndModifySelection:`).
        MoveLeft => "moveLeft",
        /// Visual right by one grapheme (`moveRight:` / `moveRightAndModifySelection:`).
        MoveRight => "moveRight",
        /// Move up one visual line (`moveUp:` / `moveUpAndModifySelection:`).
        MoveUp => "moveUp",
        /// Move down one visual line (`moveDown:` / `moveDownAndModifySelection:`).
        MoveDown => "moveDown",
        /// Logical forward by one word (`moveWordForward:` / `moveWordForwardAndModifySelection:`).
        MoveWordForward => "moveWordForward",
        /// Logical backward by one word (`moveWordBackward:` / `moveWordBackwardAndModifySelection:`).
        MoveWordBackward => "moveWordBackward",
        /// Visual left by one word (`moveWordLeft:` / `moveWordLeftAndModifySelection:`).
        MoveWordLeft => "moveWordLeft",
        /// Visual right by one word (`moveWordRight:` / `moveWordRightAndModifySelection:`).
        MoveWordRight => "moveWordRight",
        /// Move to start of visual line (`moveToBeginningOfLine:` / `*AndModifySelection:`).
        MoveToBeginningOfLine => "moveToBeginningOfLine",
        /// Move to end of visual line (`moveToEndOfLine:` / `*AndModifySelection:`).
        MoveToEndOfLine => "moveToEndOfLine",
        /// Move to visual left end of line (`moveToLeftEndOfLine:` / `*AndModifySelection:`).
        MoveToLeftEndOfLine => "moveToLeftEndOfLine",
        /// Move to visual right end of line (`moveToRightEndOfLine:` / `*AndModifySelection:`).
        MoveToRightEndOfLine => "moveToRightEndOfLine",
        /// Move to start of hard paragraph (`moveToBeginningOfParagraph:` / `*AndModifySelection:`).
        MoveToBeginningOfParagraph => "moveToBeginningOfParagraph",
        /// Move to end of hard paragraph (`moveToEndOfParagraph:` / `*AndModifySelection:`).
        MoveToEndOfParagraph => "moveToEndOfParagraph",
        /// Move to start of document (`moveToBeginningOfDocument:` / `*AndModifySelection:`).
        MoveToBeginningOfDocument => "moveToBeginningOfDocument",
        /// Move to end of document (`moveToEndOfDocument:` / `*AndModifySelection:`).
        MoveToEndOfDocument => "moveToEndOfDocument",
        /// Move caret up one page (`pageUp:` / `pageUpAndModifySelection:`).
        PageUp => "pageUp",
        /// Move caret down one page (`pageDown:` / `pageDownAndModifySelection:`).
        PageDown => "pageDown",
    }
    extend_only_moves {
        /// Move forward to end of current or next hard paragraph (`moveParagraphForwardAndModifySelection:`).
        MoveParagraphForward => "moveParagraphForward",
        /// Move backward to start of current or previous hard paragraph (`moveParagraphBackwardAndModifySelection:`).
        MoveParagraphBackward => "moveParagraphBackward",
    }
    units {
        /// Delete one grapheme/code point backward (`deleteBackward:`).
        DeleteBackward => ["deleteBackward", "deleteBackwardByDecomposingPreviousCharacter"],
        /// Delete one grapheme forward (`deleteForward:`).
        DeleteForward => ["deleteForward"],
        /// Delete one word backward and save to kill buffer (`deleteWordBackward:`).
        DeleteWordBackward => ["deleteWordBackward"],
        /// Delete one word forward and save to kill buffer (`deleteWordForward:`).
        DeleteWordForward => ["deleteWordForward"],
        /// Delete to start of visual line and save to kill buffer (`deleteToBeginningOfLine:`).
        DeleteToBeginningOfLine => ["deleteToBeginningOfLine"],
        /// Delete to end of visual line and save to kill buffer (`deleteToEndOfLine:`).
        DeleteToEndOfLine => ["deleteToEndOfLine"],
        /// Delete to start of hard paragraph and save to kill buffer (`deleteToBeginningOfParagraph:`).
        DeleteToBeginningOfParagraph => ["deleteToBeginningOfParagraph"],
        /// Delete to end of hard paragraph (or trailing newline) and save to kill buffer (`deleteToEndOfParagraph:`).
        DeleteToEndOfParagraph => ["deleteToEndOfParagraph"],
        /// Transpose the two graphemes around (or before at line end) the caret (`transpose:`).
        Transpose => ["transpose"],
        /// Insert the last killed text from the kill buffer (`yank:`). Yanking into a secure field
        /// inserts the existing kill buffer (sanitized and budget-checked, matching paste), while
        /// kill commands in a secure field never record deleted secrets into the kill buffer.
        Yank => ["yank"],
        /// Select all text (`selectAll:`).
        SelectAll => ["selectAll"],
        /// Select the current visual line (`selectLine:`).
        SelectLine => ["selectLine"],
        /// Select the current hard paragraph (`selectParagraph:`).
        SelectParagraph => ["selectParagraph"],
        /// Select the word at the caret (`selectWord:`).
        SelectWord => ["selectWord"],
        /// Insert a newline or submit a single-line field (`insertNewline:` / `insertParagraphSeparator:`).
        InsertNewline => ["insertNewline", "insertParagraphSeparator"],
        /// Insert a literal newline without submitting (`insertNewlineIgnoringFieldEditor:`).
        InsertNewlineIgnoringFieldEditor => ["insertNewlineIgnoringFieldEditor"],
        /// Insert a soft line break (`insertLineBreak:`).
        InsertLineBreak => ["insertLineBreak"],
        /// Insert a tab / indent (`insertTab:` / `insertTabIgnoringFieldEditor:`).
        InsertTab => ["insertTab", "insertTabIgnoringFieldEditor"],
        /// Outdent list (`insertBacktab:`).
        InsertBacktab => ["insertBacktab"],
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
        let mut cmds = Vec::with_capacity(selectors.len());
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
            let out = self.apply_command(cmd, layout, read_only, kill_buffer.as_deref_mut(), page_lines);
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

    fn multi_apply_move(&mut self, cmd: EditCmd, layout: Option<TextFlow<'_>>, primary_col: Column, page_lines: usize) {
        let mut secondary = std::mem::take(&mut self.secondary);
        let mut no_kill = None;
        let _outcome = self.apply_command_single(cmd, layout, true, primary_col, &mut no_kill, page_lines);
        let primary = (self.anchor, self.focus, self.column, self.affinity);
        for c in &mut secondary {
            (self.anchor, self.focus, self.column, self.affinity) = (c.anchor, c.focus, c.column, c.affinity);
            let _outcome = self.apply_command_single(cmd, layout, true, c.column, &mut no_kill, page_lines);
            (c.anchor, c.focus, c.column, c.affinity) = (self.anchor, self.focus, self.column, self.affinity);
        }
        (self.anchor, self.focus, self.column, self.affinity) = primary;
        self.secondary = secondary;
        self.normalize_carets();
    }

    fn cmd_key(&mut self, key: Key, mods: Mods, layout: Option<TextFlow<'_>>, read_only: bool) -> EditOutcome {
        self.key_inner(&KeyEvent { key, mods }, layout, read_only)
    }

    fn delete_kill_range(
        &mut self,
        break_group: bool,
        sel_kind: EditKind,
        kill_buffer: &mut Option<&mut String>,
        multi: impl FnOnce(&mut Self),
        collapsed: impl FnOnce(&Self, usize) -> (usize, usize),
    ) {
        if break_group {
            self.break_history_group();
        }
        if !self.secondary.is_empty() {
            multi(self);
        } else if self.is_hidden_multiline() && self.is_pristine() {
            self.insert("");
        } else {
            let (a, b) = self.range();
            let (from, to, kind) = if a != b {
                (a, b, sel_kind)
            } else {
                let (from, to) = collapsed(self, a);
                (from, to, EditKind::DeleteRun)
            };
            if from < to {
                record_kill(kill_buffer, self.secure, &self.text[from..to]);
                self.replace((from, to), "", kind);
            }
        }
    }

    fn kill_to_end(&self, a: usize, end: usize, only_newline: bool) -> usize {
        if end > a {
            end
        } else if a < self.text.len() && (!only_newline || self.text.as_bytes()[a] == b'\n') {
            next_char(&self.text, a)
        } else {
            a
        }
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
            self.focus = self.text.len();
            self.anchor = if cmd.hidden_multiline_extend() { 0 } else { self.focus };
            return out;
        }
        if cmd.preserves_column() {
            self.column = column;
        }
        if cmd.is_read_only_safe() {
            self.break_history_group();
        }

        let shift = |s| Mods { shift: s, ..Mods::default() };
        let alt_shift = |s| Mods { alt: true, shift: s, ..Mods::default() };
        match cmd {
            EditCmd::MoveLeft { extend } => return self.cmd_key(Key::Left, shift(extend), layout, read_only),
            EditCmd::MoveRight { extend } => return self.cmd_key(Key::Right, shift(extend), layout, read_only),
            EditCmd::MoveUp { extend } => return self.cmd_key(Key::Up, shift(extend), layout, read_only),
            EditCmd::MoveDown { extend } => return self.cmd_key(Key::Down, shift(extend), layout, read_only),
            EditCmd::MoveWordLeft { extend } => return self.cmd_key(Key::Left, alt_shift(extend), layout, read_only),
            EditCmd::MoveWordRight { extend } => return self.cmd_key(Key::Right, alt_shift(extend), layout, read_only),
            EditCmd::MoveForward { extend } => self.move_h((self.next_visible_char(self.focus), parley::Affinity::Downstream), extend, true, layout),
            EditCmd::MoveBackward { extend } => self.move_h((self.prev_visible_char(self.focus), parley::Affinity::Downstream), extend, false, layout),
            EditCmd::MoveWordForward { extend } => self.move_h((self.next_word(self.focus), parley::Affinity::Downstream), extend, true, layout),
            EditCmd::MoveWordBackward { extend } => self.move_h((self.prev_word(self.focus), parley::Affinity::Downstream), extend, false, layout),
            EditCmd::MoveToBeginningOfLine { extend } | EditCmd::MoveToLeftEndOfLine { extend } => self.set(self.line_edge(layout, false), extend),
            EditCmd::MoveToEndOfLine { extend } | EditCmd::MoveToRightEndOfLine { extend } => self.set(self.line_edge(layout, true), extend),
            EditCmd::MoveToBeginningOfParagraph { extend } => self.set(self.paragraph_start(self.focus), extend),
            EditCmd::MoveToEndOfParagraph { extend } => self.set(self.paragraph_end(self.focus), extend),
            EditCmd::MoveParagraphBackward { extend } => {
                let start = self.paragraph_start(self.focus);
                let to = if start == self.focus && start > 0 { self.paragraph_start(start - 1) } else { start };
                self.set(to, extend);
            }
            EditCmd::MoveParagraphForward { extend } => {
                let end = self.paragraph_end(self.focus);
                let to = if end == self.focus && end < self.text.len() { self.paragraph_end((end + 1).min(self.text.len())) } else { end };
                self.set(to, extend);
            }
            EditCmd::MoveToBeginningOfDocument { extend } | EditCmd::MoveToEndOfDocument { extend } => {
                let to = if matches!(cmd, EditCmd::MoveToEndOfDocument { .. }) { self.text.len() } else { 0 };
                self.clear_extra_carets();
                self.set(to, extend);
            }
            EditCmd::PageUp { extend } => self.page_move(layout, false, extend, column, page_lines),
            EditCmd::PageDown { extend } => self.page_move(layout, true, extend, column, page_lines),
            EditCmd::DeleteBackward => return self.cmd_key(Key::Backspace, Mods::default(), layout, read_only),
            EditCmd::DeleteForward => return self.cmd_key(Key::Delete, Mods::default(), layout, read_only),
            EditCmd::DeleteWordBackward => self.delete_kill_range(
                false, EditKind::Delete, kill_buffer,
                |s| s.multi_backspace(true, false),
                |s, a| (if a > 0 { s.prev_word(a) } else { a }, a),
            ),
            EditCmd::DeleteWordForward => self.delete_kill_range(
                false, EditKind::Delete, kill_buffer,
                |s| s.multi_delete(true),
                |s, a| (a, if a < s.text.len() { s.next_word(a) } else { a }),
            ),
            EditCmd::DeleteToBeginningOfLine => self.delete_kill_range(
                true, EditKind::DeleteRun, kill_buffer,
                |s| s.multi_backspace(false, true),
                |s, a| (s.line_edge(layout, false), a),
            ),
            EditCmd::DeleteToBeginningOfParagraph => self.delete_kill_range(
                true, EditKind::DeleteRun, kill_buffer,
                |s| s.multi_backspace(false, true),
                |s, a| (s.paragraph_start(a), a),
            ),
            EditCmd::DeleteToEndOfLine => self.delete_kill_range(
                true, EditKind::DeleteRun, kill_buffer,
                |s| s.multi_delete_to_end(layout, false),
                |s, a| (a, s.kill_to_end(a, s.line_edge(layout, true), true)),
            ),
            EditCmd::DeleteToEndOfParagraph => self.delete_kill_range(
                true, EditKind::DeleteRun, kill_buffer,
                |s| s.multi_delete_to_end(layout, true),
                |s, a| (a, s.kill_to_end(a, s.paragraph_end(a), false)),
            ),
            EditCmd::Transpose => self.transpose_at_caret(),
            EditCmd::Yank => {
                if let Some(killed) = kill_buffer.as_deref() && !killed.is_empty() {
                    let clean = self.sanitize(killed);
                    if !clean.is_empty() {
                        self.break_history_group();
                        self.insert_with(&clean, EditKind::Other, EditOrigin::User);
                    }
                }
            }
            EditCmd::SelectAll => self.select_all_inner(),
            EditCmd::SelectLine | EditCmd::SelectParagraph | EditCmd::SelectWord => {
                self.clear_extra_carets();
                let (start, end) = match cmd {
                    EditCmd::SelectLine => (self.line_edge(layout, false), self.line_edge(layout, true)),
                    EditCmd::SelectParagraph => (self.paragraph_start(self.focus), self.paragraph_end(self.focus)),
                    EditCmd::SelectWord => {
                        let r = self.word_at(self.focus);
                        (r.start, r.end)
                    }
                    _ => unreachable!(),
                };
                self.set_selection(start, end);
            }
            EditCmd::InsertNewline => {
                if self.preedit().is_none() {
                    return self.cmd_key(Key::Enter, Mods::default(), layout, read_only);
                }
            }
            EditCmd::InsertNewlineIgnoringFieldEditor | EditCmd::InsertLineBreak => {
                if self.preedit().is_none() && !self.is_single_line() {
                    if !self.secondary.is_empty() && !self.secure {
                        self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                    } else if matches!(cmd, EditCmd::InsertLineBreak) {
                        let block = self.active_block();
                        self.insert_newline(block, true);
                    } else {
                        self.insert_newline(Block::Paragraph, false);
                    }
                }
            }
            EditCmd::InsertTab => return self.cmd_key(Key::Tab, Mods::default(), layout, read_only),
            EditCmd::InsertBacktab => return self.cmd_key(Key::Tab, shift(true), layout, read_only),
        }
        out
    }

    fn paragraph_start(&self, at: usize) -> usize {
        if self.is_masked() { 0 } else { input::str_line_edge(&self.text, at.min(self.text.len()), false) }
    }

    pub(super) fn paragraph_end(&self, at: usize) -> usize {
        if self.is_masked() { self.text.len() } else { input::str_line_edge(&self.text, at.min(self.text.len()), true) }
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

    fn page_move(&mut self, layout: Option<TextFlow<'_>>, down: bool, extend: bool, column: Column, page_lines: usize) {
        let steps = page_lines.max(1);
        let n = self.text.len();
        let mut kept = column.goal();
        let mut cur = self.focus;
        let end_stop = if down { n } else { 0 };
        if self.is_masked() {
            cur = end_stop;
        } else if let Some(l) = layout {
            for _ in 0..steps {
                match l.move_line(self.display_index(cur), down, kept) {
                    Some((j, x)) => {
                        kept = Some(x);
                        let next = self.model_index_nearest(j).min(n);
                        if next == cur {
                            cur = end_stop;
                            break;
                        }
                        cur = next;
                    }
                    None => {
                        cur = end_stop;
                        break;
                    }
                }
            }
        } else {
            let line_start = self.paragraph_start(cur);
            let col_chars = self.text[line_start..cur].chars().count();
            let target_line = if down {
                let mut at = cur;
                for _ in 0..steps {
                    match self.text[at..].find('\n') {
                        Some(rel) => at += rel + 1,
                        None => { at = n; break; }
                    }
                }
                (at < n).then_some(at)
            } else {
                let mut start = line_start;
                let mut hit_top = false;
                for _ in 0..steps {
                    if start == 0 { hit_top = true; break; }
                    start = self.paragraph_start(start - 1);
                }
                (!hit_top).then_some(start)
            };
            cur = match target_line {
                Some(start) => {
                    let line_end = self.paragraph_end(start);
                    self.text[start..line_end].char_indices().nth(col_chars).map_or(line_end, |(off, _)| start + off)
                }
                None => end_stop,
            };
        }
        self.finish_vertical_move(cur, down, extend, kept);
    }

    /// Swaps the two extended UAX #29 grapheme clusters around the caret (or before the caret
    /// at line/text end). `prev_char` and `next_char` step by extended grapheme clusters so
    /// combining marks and emoji ZWJ sequences stay intact.
    fn transpose_at_caret(&mut self) {
        if self.is_masked() || self.has_display_transforms() || !self.secondary.is_empty() || self.anchor != self.focus {
            return;
        }
        let pos = self.focus;
        if pos == 0 {
            return;
        }
        let (a, b, c) = if pos < self.text.len() && !self.text[pos..].starts_with('\n') {
            (prev_char(&self.text, pos), pos, next_char(&self.text, pos))
        } else {
            let p2 = prev_char(&self.text, pos);
            if p2 == 0 {
                return;
            }
            (prev_char(&self.text, p2), p2, pos)
        };
        if self.text[a..c].contains('\n') || self.marks.iter().any(|m| m.mark.is_pill() && m.start < c && a < m.end) {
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
