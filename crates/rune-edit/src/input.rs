//! Keys, IME and paste on a [`TextEdit`].

use parley::Layout;

use super::*;
use rune_text::{Flow, Ink, TextFlow};

impl TextEdit {
    /// Whether plain `Return` inserts a newline in a multi-line field and primary+`Return`
    /// (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere) submits. Off (`false`) by default.
    pub fn return_inserts_newline(&self) -> bool {
        self.return_inserts_newline
    }

    /// Opt into document-editor `Return` semantics on a multi-line field: plain `Return` inserts
    /// a newline and primary+`Return` (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere) submits.
    pub fn set_return_inserts_newline(&mut self, on: bool) {
        self.return_inserts_newline = on;
    }

    /// Builder form of [`Self::set_return_inserts_newline`].
    pub fn with_return_inserts_newline(mut self, on: bool) -> Self {
        self.return_inserts_newline = on;
        self
    }

    pub(super) fn insert_newline(&mut self, block_for_new_line: Block, soft: bool) {
        if self.secure || self.is_single_line() {
            return;
        }
        self.sync_invariants();
        let (a, b) = self.range();
        if let Some(budget) = self.active_budget(EditOrigin::User)
            && self.fit_with(budget, a, b, "\n").is_empty()
        {
            return;
        }
        let before = self.ranged(a, b, EditKind::LineBreak);
        let inserted_marks = self.typing.take_at((self.anchor, self.focus)).unwrap_or_else(|| self.inherited_marks_at(a));
        self.apply_text_and_attr_replace((a, b), "\n", &inserted_marks, Some(block_for_new_line), soft);
        self.record_ranged_with_shifts(
            before,
            "\n",
            EditKind::LineBreak,
            &[crate::display_map::TransformShift { at: a, del: b - a, ins: 1 }],
        );
    }

    pub(super) fn set(&mut self, i: usize, extend: bool) {
        // A caret moving into a pill or horizontal rule steps over it, the way it was going.
        let forward = i > self.focus;
        let i = self.out_of_pill(i, forward);
        let i = self.out_of_display_transform(i, forward);
        let i = if extend {
            self.extend_out_of_rule(i, forward)
        } else {
            self.out_of_rule(i, forward)
        };
        self.focus = i;
        if !extend {
            self.anchor = i;
        }
        self.snap_to_pills();
        self.snap_to_display_transforms();
        self.typing = Typing::Inherited;
        self.affinity = parley::Affinity::Downstream;
    }

    /// Moves the caret to `i` (on `side` of it, from a visual step), or collapses a selection to
    /// the end the arrow points at (`right`).
    pub(super) fn move_h(&mut self, (i, side): (usize, parley::Affinity), extend: bool, right: bool, layout: Option<TextFlow<'_>>) {
        let (a, b) = self.range();
        if !extend && a != b {
            let to = self.collapse_to(layout, right);
            self.anchor = to;
            self.focus = to;
            self.affinity = parley::Affinity::Downstream;
        } else {
            self.set(i, extend);
            if self.focus == i { self.affinity = side; }
        }
        self.typing = Typing::Inherited;
    }

    /// The end of the selection Left (`!right`) or Right collapses it to, as Notepad and Word do:
    /// the end drawn further that way when both sit on one line, so Left in an Arabic line goes
    /// to its logical end. Across lines, the end the arrow steps toward in the focus's paragraph.
    fn collapse_to(&self, layout: Option<TextFlow<'_>>, right: bool) -> usize {
        let (a, b) = self.range();
        if self.is_masked() {
            return if right { b } else { a };
        }
        let d = super::caret_motion::collapse_edge(layout, self.display_index(a), self.display_index(b), self.display_index(self.focus), right);
        self.model_index(d)
    }

    /// Applies one key. `layout` is the field's layout for the current text (device px).
    pub fn key(&mut self, ev: &KeyEvent, layout: Option<&Layout<Ink>>) -> EditOutcome {
        self.key_in(ev, layout.map(TextFlow::Single))
    }

    /// [`Self::key`] with the field's layout as it draws it, one paragraph's or a by-paragraph field's.
    #[doc(hidden)]
    pub fn key_in(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>) -> EditOutcome {
        self.key_inner(ev, layout, false)
    }

    /// [`Self::key_in`] for a read-only field: keeps caret navigation, `Shift` selection,
    /// `Cmd/Ctrl+A`, `Cmd/Ctrl+C`, and `Escape` blur while refusing every mutating key.
    #[doc(hidden)]
    pub fn key_in_read_only(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>) -> EditOutcome {
        self.key_inner(ev, layout, true)
    }

    pub(super) fn key_inner(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>, read_only: bool) -> EditOutcome {
        let mut out = EditOutcome::default();
        if matches!(ev.key, Key::Modifier { .. } | Key::Media(_)) { return out; }
        // Any key but Up and Down lets the column go.
        let column = std::mem::take(&mut self.column);
        self.sync_invariants();
        let m = ev.mods;
        self.normalize_hidden_selection();
        if self.is_hidden_multiline() && matches!(ev.key, Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End) {
            self.focus = self.text.len();
            self.anchor = if m.shift { 0 } else { self.focus };
            return out;
        }
        if let Some(c) = ev.control_binding() {
            let (key, line) = match c {
                'a' => (Key::Left, true), 'e' => (Key::Right, true), 'b' => (Key::Left, false),
                'f' => (Key::Right, false), 'p' => (Key::Up, false), 'n' => (Key::Down, false),
                'd' if !read_only => (Key::Delete, false),
                'h' if !read_only => (Key::Backspace, false),
                'd' | 'h' => return out,
                _ if read_only => return out,
                _ => {
                    // Ctrl-K deletes to the end of the line, or the line break at its end.
                    self.break_history_group();
                    if self.is_hidden_multiline() && self.is_pristine() {
                        self.insert("");
                        return out;
                    }
                    let (a, b) = self.range();
                    let end = if a == b { self.line_edge(layout, true) } else { b };
                    let to = if end > a { end } else if a < self.text.len() { next_char(&self.text, a) } else { a };
                    if to > a { self.replace((a, to), "", EditKind::DeleteRun); }
                    return out;
                }
            };
            self.column = column;
            return self.key_inner(&KeyEvent { key, mods: Mods { shift: m.shift, cmd: line, ..Mods::default() } }, layout, read_only);
        }
        if ev.is_command_chord() || ev.is_window_menu_chord() { return out; }
        // Typing, deleting and line breaks join the open undo step (`history::step`); any other key closes it.
        if !matches!(&ev.key, Key::Text(_) | Key::Backspace | Key::Delete | Key::Enter) { self.break_history_group(); }
        // ⌘ moves to a line's edge on macOS. Elsewhere Ctrl, which also sets `cmd`, moves by
        // word as Option does on macOS; `cmd` with no Ctrl (a script) keeps the line edge.
        let word = m.alt || (m.ctrl && !cfg!(any(target_os = "macos", target_os = "ios")));
        let line = m.cmd && (cfg!(any(target_os = "macos", target_os = "ios")) || !m.ctrl);
        match &ev.key {
            Key::Text(_) if read_only => {}
            Key::Text(s) => {
                if s.chars().any(|c| !c.is_control() || c == '\t' || (!self.is_single_line() && matches!(c, '\n' | '\r'))) {
                    let s = self.sanitize(s);
                    if !s.is_empty() {
                        let kind = if s.contains(['\r', '\n']) { EditKind::LineBreak } else { EditKind::Text };
                        if !self.secondary.is_empty() && !self.secure {
                            self.multi_insert(&s, kind, EditOrigin::User);
                        } else {
                            self.replace(self.range(), &s, kind);
                        }
                    }
                }
            }
            // A composition's Return and Escape are the input method's.
            Key::Enter | Key::Escape if self.preedit().is_some() => {}
            Key::Enter if read_only => {}
            Key::Enter => {
                if self.is_single_line() {
                    out.submit = true;
                } else if self.secure {
                    if m.cmd || m.ctrl {
                        out.submit = true;
                    } else {
                        self.replace(self.range(), "\n", EditKind::LineBreak);
                    }
                } else if self.return_inserts_newline {
                    match classify_return_newline_on(m, KeyPlatform::current()) {
                        ReturnNewlineAction::Submit => out.submit = true,
                        ReturnNewlineAction::InsertNewline => {
                            if !self.secondary.is_empty() {
                                self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                            } else {
                                self.enter_single_caret(m, true);
                            }
                        }
                        ReturnNewlineAction::Ignore => {}
                    }
                } else if !self.secondary.is_empty() {
                    if m.shift || m.alt {
                        self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                    } else {
                        out.submit = true;
                    }
                } else if self.enter_single_caret(m, false) {
                    out.submit = true;
                }
            }
            Key::Tab if read_only => {}
            Key::Tab => {
                if !m.cmd && !m.alt && !m.ctrl && !self.secure && !self.is_single_line() {
                    if self.active_block() == Block::Code && !m.shift {
                        self.replace(self.range(), "\t", EditKind::Text);
                    } else if m.shift {
                        self.outdent_list();
                    } else {
                        self.indent_list();
                    }
                }
            }
            Key::PageUp | Key::PageDown => {}
            Key::Escape => {
                if !self.clear_extra_carets() {
                    out.blur = true;
                }
            }
            Key::Backspace if read_only => {}
            Key::Backspace if !self.secondary.is_empty() => {
                self.multi_backspace(word, line);
            }
            Key::Backspace => {
                let (a, b) = self.range();
                if a != b || (self.is_hidden_multiline() && self.is_pristine()) {
                    self.replace(self.range(), "", EditKind::Delete);
                } else {
                    let line_idx = if self.blocks.is_empty() && self.soft_breaks.is_empty() {
                        0
                    } else {
                        self.line_of_byte(a)
                    };
                    let blk = self.blocks.get(line_idx);
                    let line_range = if blk != Block::Paragraph {
                        self.line_range(line_idx)
                    } else {
                        0..0
                    };
                    let is_soft = self.soft_breaks.binary_search(&(line_idx as u32)).is_ok();
                    if !line && !word && a == line_range.start && !is_soft && blk != Block::Paragraph {
                        match blk {
                            Block::Bullet(lvl) | Block::Numbered(lvl) => {
                                if lvl > 0 {
                                    self.set_block(blk.with_level(lvl - 1));
                                } else {
                                    self.set_block(Block::Paragraph);
                                }
                            }
                            Block::Quote | Block::Code => {
                                if a == 0 || line_range.is_empty() {
                                    self.set_block(Block::Paragraph);
                                } else {
                                    let from = prev_backspace(&self.text, a);
                                    self.replace((from, a), "", EditKind::Delete);
                                }
                            }
                            Block::Heading(_) => {
                                self.set_block(Block::Paragraph);
                            }
                            Block::Rule => {
                                if !self.text.contains('\n') {
                                    self.set_block(Block::Paragraph);
                                } else if a > 0 {
                                    self.replace((a - 1, a), "", EditKind::Delete);
                                } else if a < self.text.len() {
                                    self.replace((0, 1), "", EditKind::Delete);
                                }
                            }
                            Block::Paragraph => unreachable!(),
                        }
                    } else if a > 0 {
                        let from = if line {
                            if self.is_masked() { 0 } else { self.text[..a].rfind('\n').map_or(0, |i| i + 1) }
                        } else if word {
                            self.prev_word(a)
                        } else if self.has_display_transforms() {
                            self.display_backspace_from(a)
                        } else {
                            prev_backspace(&self.text, a)
                        };
                        self.replace((from, a), "", if line || word { EditKind::DeleteRun } else { EditKind::Delete });
                    }
                }
            }
            Key::Delete if read_only => {}
            Key::Delete if !self.secondary.is_empty() => {
                self.multi_delete(word);
            }
            Key::Delete => {
                let (a, b) = self.range();
                if a != b || (self.is_hidden_multiline() && self.is_pristine()) {
                    self.replace(self.range(), "", EditKind::Delete);
                } else if a < self.text.len() {
                    let to = if word {
                        self.next_word(a)
                    } else if self.has_display_transforms() {
                        self.display_delete_to(a)
                    } else {
                        next_char(&self.text, a)
                    };
                    self.replace((a, to), "", if word { EditKind::DeleteRun } else { EditKind::Delete });
                }
            }
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End if !self.secondary.is_empty() => {
                self.multi_navigate(ev, layout, column);
            }
            Key::Left if !line && let Some(to) = self.visual_step(layout, false, word) => self.move_h(to, m.shift, false, layout),
            Key::Left => {
                let i = if line { self.line_edge(layout, false) } else if word { self.prev_word(self.focus) } else { self.prev_visible_char(self.focus) };
                self.move_h((i, parley::Affinity::Downstream), m.shift, false, layout);
            }
            Key::Right if !read_only && !m.shift && !m.cmd && !m.alt && !m.ctrl && self.at_end_of_trailing_block() => self.leave_trailing_block(),
            Key::Down if !read_only && !m.shift && !m.cmd && !m.alt && !m.ctrl && self.at_end_of_trailing_block() => self.leave_trailing_block(),
            Key::Right if !line && let Some(to) = self.visual_step(layout, true, word) => self.move_h(to, m.shift, true, layout),
            Key::Right => {
                let i = if line { self.line_edge(layout, true) } else if word { self.next_word(self.focus) } else { self.next_visible_char(self.focus) };
                self.move_h((i, parley::Affinity::Downstream), m.shift, true, layout);
            }
            // Home and End go to the text's ends on macOS unless `line_home_end` opts into
            // visual line edges (keeping Cmd+Home/End and Ctrl+Home/End on the text's ends).
            // Elsewhere they go to the line's edge, and with Ctrl to the text's ends.
            Key::Home | Key::End => {
                let i = self.home_end_target(layout, ev.key == Key::End, m, cfg!(any(target_os = "macos", target_os = "ios")));
                self.set(i, m.shift)
            }
            Key::Up | Key::Down => {
                let down = ev.key == Key::Down;
                let n = self.text.len();
                // A run of Up and Down keeps the column it started in, as a browser's caret does
                // through shorter lines (and lines of the other direction).
                let mut kept = None;
                let i = if line || self.is_masked() {
                    if down { n } else { 0 }
                } else if let Some(l) = layout {
                    match l.move_line(self.display_index(self.focus), down, column.goal()) {
                        Some((j, x)) => {
                            kept = Some(x);
                            let j = self.model_index_nearest(j);
                            if j == self.focus { if down { n } else { 0 } } else { j }
                        }
                        None => n,
                    }
                } else if down {
                    n
                } else {
                    0
                }
                .min(n);
                if m.shift {
                    self.focus = self.extend_out_of_rule(i, down);
                    self.snap_to_pills();
                    self.snap_to_display_transforms();
                    self.typing = Typing::Inherited;
                } else {
                    let target = self.out_of_rule(i, down);
                    self.set_caret(target);
                }
                self.column = kept.map_or(Column::Free, Column::Kept);
            }
            // Only the plain chord: with another modifier it's the app's (Ctrl+Alt+Z).
            Key::Command(_) => match ev.edit_command() {
                Some('z') if !read_only && m.shift => self.redo(),
                Some('z') if !read_only => self.undo(),
                Some('y') if !read_only && !cfg!(any(target_os = "macos", target_os = "ios")) => self.redo(),
                Some('a') => {
                    self.anchor = 0;
                    self.focus = self.text.len();
                    self.secondary.clear();
                    self.typing = Typing::Inherited;
                }
                Some('b' | 'i' | 'u') if !read_only => {
                    if let Some(mark) = self.format_chord(ev) {
                        self.toggle_mark(mark);
                    }
                }
                Some('c') if !self.secure => out.copy = Some(self.selected_all()),
                Some('x') if !read_only && !self.secure => {
                    out.copy = Some(self.selected_all());
                    self.insert("");
                }
                _ => {}
            },
            Key::Function(_) | Key::ContextMenu | Key::Insert | Key::PrintScreen | Key::CapsLock | Key::NumLock | Key::ScrollLock | Key::ModeChange | Key::GroupNext | Key::Pause | Key::Media(_) | Key::BrowserBack | Key::BrowserForward | Key::Modifier { .. } => {}
        }
        out
    }

    /// The caret is at the end of the text, in a code block, quote, or trailing horizontal rule
    /// that it can't move past by itself.
    fn at_end_of_trailing_block(&self) -> bool {
        if self.secure || self.is_single_line() || self.preedit().is_some() || self.anchor != self.focus {
            return false;
        }
        if self.blocks.is_empty() {
            return false;
        }
        let n = self.text.len();
        let line_count = 1 + count_newlines(self.text.as_bytes());
        match self.blocks.get(line_count - 1) {
            Block::Code | Block::Quote => self.focus == n,
            Block::Rule => {
                let last_editable = self.blocks.find_prev_not(line_count, Block::Rule);
                let stop = last_editable.map_or(n, |l| self.line_range(l).end);
                self.focus == stop || self.focus == n
            }
            _ => false,
        }
    }

    /// Adds an empty paragraph after a trailing code block or quote and puts the caret in it:
    /// one undo step.
    fn leave_trailing_block(&mut self) {
        self.sync_invariants();
        let n = self.text.len();
        if let Some(budget) = self.active_budget(EditOrigin::User)
            && self.fit_with(budget, n, n, "\n").is_empty()
        {
            return;
        }
        self.break_history_group();
        let before = self.snapshot();
        self.typing = Typing::Inherited;
        self.apply_text_and_attr_replace((n, n), "\n", &[], Some(Block::Paragraph), false);
        self.record_change_with_shifts(
            before,
            EditKind::Other,
            &[crate::display_map::TransformShift { at: n, del: 0, ins: 1 }],
        );
    }

    /// Where Left (Right when `right`) moves the caret, by a character or a `word`, when the
    /// text moves visually (`CaretMotion`): across the line as it's drawn, and at the line's
    /// edge on the way its paragraph runs, so Left leaves a right-to-left line forward. `None`
    /// when it moves by the logical order.
    fn visual_step(&self, layout: Option<TextFlow<'_>>, right: bool, word: bool) -> Option<(usize, parley::Affinity)> {
        use super::caret_motion::{Arrow, Landing, visual_in};
        let arrow = match (right, word) {
            (false, false) => Arrow::Left,
            (true, false) => Arrow::Right,
            (false, true) => Arrow::WordLeft,
            (true, true) => Arrow::WordRight,
        };
        let l = layout?;
        let hidden = self.is_masked();
        let cur_disp = self.display_index(self.focus);
        let (landing, flow) = visual_in(l, cur_disp, self.affinity, arrow, hidden)?;
        Some(match landing {
            // Off macOS a word forward goes on past the spaces after it, as Chromium's lands at the
            // next word's start: to the right where the text runs left to right (Ctrl+Right), to
            // the left where it runs right to left (Ctrl+Left).
            Landing::At(mut j, mut side) if word && !cfg!(any(target_os = "macos", target_os = "ios")) => {
                let step = if right { Arrow::Right } else { Arrow::Left };
                while super::caret_motion::space_ahead(l, j, side, right)
                    && let Some((Landing::At(k, s), _)) = visual_in(l, j, side, step, hidden)
                {
                    (j, side) = (k, s);
                }
                (self.model_index_stepping(j, j >= cur_disp), side)
            }
            Landing::At(j, side) => (self.model_index_stepping(j, j >= cur_disp), side),
            Landing::Edge => {
                let forward = right == (flow == Flow::Ltr);
                let i = match (forward, word) {
                    (true, false) => self.next_visible_char(self.focus),
                    (true, true) => self.next_word(self.focus),
                    (false, false) => self.prev_visible_char(self.focus),
                    (false, true) => self.prev_word(self.focus),
                };
                (i, parley::Affinity::Downstream)
            }
        })
    }

    /// Target byte offset for `Key::Home` (`!end`) or `Key::End` (`end`) with modifiers `m` on
    /// `macos`: document start/end by default on macOS, or visual line start/end when
    /// `line_home_end` is enabled and neither Cmd nor Ctrl is held.
    pub(crate) fn home_end_target(&self, layout: Option<TextFlow<'_>>, end: bool, m: Mods, macos: bool) -> usize {
        if super::caret_motion::home_end_is_doc(m, macos, self.line_home_end) {
            if end { self.text.len() } else { 0 }
        } else {
            self.line_edge(layout, end)
        }
    }

    pub(super) fn line_edge(&self, layout: Option<TextFlow<'_>>, end: bool) -> usize {
        if self.is_masked() {
            return if end { self.text.len() } else { 0 };
        }
        if let Some(l) = layout {
            return self.model_index(l.line_edge(self.display_index(self.focus), end));
        }
        if self.has_display_transforms() {
            let disp = self.display_plain();
            let d = self.transform_model_to_display(self.focus);
            let edge = if end {
                disp[d..].find('\n').map_or(disp.len(), |i| d + i)
            } else {
                disp[..d].rfind('\n').map_or(0, |i| i + 1)
            };
            return self.transform_display_to_model(edge);
        }
        if end {
            self.text[self.focus..].find('\n').map_or(self.text.len(), |i| self.focus + i)
        } else {
            self.text[..self.focus].rfind('\n').map_or(0, |i| i + 1)
        }
    }

    pub fn ime(&mut self, ev: &Ime) -> EditOutcome {
        if self.secure { self.cancel_composition(); return EditOutcome::default(); }
        self.sync_invariants();
        for effect in ime::step(&mut self.composition, ime::Event::Ime(ev)) {
            match effect {
                ime::Effect::Commit(mut s) => {
                    self.commit_composed(&s);
                    s.zeroize();
                }
                // Reconversion: the composition that follows replaces the selection.
                ime::Effect::Select(range) => {
                    let (a, b) = (Self::clamp_char_boundary(&self.text, range.start), Self::clamp_char_boundary(&self.text, range.end));
                    self.break_history_group();
                    self.set_selection(a, b);
                }
            }
        }
        EditOutcome::default()
    }

    /// Writes a composition's text over the selection as typing: it joins the open undo step,
    /// as each Hangul syllable or kana phrase a person commits is part of what they type, the
    /// way a browser's field groups them.
    pub(super) fn commit_composed(&mut self, s: &str) {
        let clean = self.sanitize(s);
        if clean.is_empty() { return; }
        let kind = if clean.contains(['\r', '\n']) { EditKind::LineBreak } else { EditKind::Text };
        if !self.secondary.is_empty() && !self.secure {
            self.multi_insert(&clean, kind, EditOrigin::User);
        } else {
            self.replace(self.range(), &clean, kind);
        }
    }

    /// Inserts `s` as user-originated input (subject to [`BudgetScope::UserInputOnly`]), used
    /// by host bridges such as browser DOM input mirrors.
    #[doc(hidden)]
    pub fn insert_user(&mut self, s: &str) {
        if !self.secondary.is_empty() && !self.secure {
            self.multi_insert(s, EditKind::Other, EditOrigin::User);
            return;
        }
        self.replace_with_origin(self.range(), s, EditKind::Other, EditOrigin::User);
    }

    pub fn paste(&mut self, s: &str) -> EditOutcome {
        self.normalize_hidden_selection();
        let s = self.sanitize(s);
        if !self.secondary.is_empty() && !self.secure {
            self.multi_paste(&s);
        } else {
            self.replace_with_origin(self.range(), &s, EditKind::Other, EditOrigin::User);
        }
        EditOutcome::default()
    }

    /// Paste rich HTML (`html`) with plain-text fallback (`plain`) into `self` at the current
    /// selection, recorded as a single undo step. Does not touch the OS clipboard. A plain field,
    /// or HTML with no marks or blocks this model keeps, pastes `plain` instead. Pills
    /// (`<span data-pill="id">`) paste as their plain labels: a field restores them only from
    /// its app's own copies, and an app's paste hook can with
    /// [`paste_html_with_pills`](Self::paste_html_with_pills).
    pub fn paste_html(&mut self, html_str: &str, plain: &str) -> EditOutcome {
        self.paste_rich(html_str, plain, false)
    }

    /// [`paste_html`](Self::paste_html), keeping the HTML's [`Mark::Pill`]s.
    pub fn paste_html_with_pills(&mut self, html_str: &str, plain: &str) -> EditOutcome {
        self.paste_rich(html_str, plain, true)
    }

    fn paste_rich(&mut self, html_str: &str, plain: &str, pills: bool) -> EditOutcome {
        // A field with a limit takes the plain text, cut to fit (`replace`).
        if self.secure || html_str.trim().is_empty() || self.active_budget(EditOrigin::User).is_some() {
            return self.paste(plain);
        }
        let mut frag = html::parse_html(html_str).rich();
        if !pills {
            frag.marks.retain(|m| !m.mark.is_pill());
        }
        // HTML with no formatting this field keeps (such as layout-only markup, or a code
        // editor's copy on a field that has not opted into colour) would collapse plain
        // whitespace for nothing.
        let frag = self.keep_allowed(frag);
        let has_rule = frag.blocks.contains(Block::Rule);
        let unformatted = frag.marks.is_empty() && frag.blocks.is_empty();
        if !plain.is_empty() && ((frag.text.is_empty() && !has_rule) || unformatted) {
            return self.paste(plain);
        }
        if !self.rich {
            return self.paste(if plain.is_empty() { frag.text.as_str() } else { plain });
        }
        self.sync_invariants();
        // A code block takes the plain text, whose whitespace HTML would have collapsed.
        if !self.is_single_line() {
            let (a, _) = self.range();
            if !self.blocks.is_empty() && self.blocks.get(self.line_of_byte(a)) == Block::Code {
                return self.paste(if plain.is_empty() { frag.text.as_str() } else { plain });
            }
        }
        // The paste replaces one range at the primary caret: extra carets would be left
        // pointing at text it never went into.
        self.clear_extra_carets();
        self.break_history_group();
        let before = self.snapshot();
        let (a, b) = self.range();

        if self.is_single_line() {
            // Single-line field: strip line breaks from `frag.text` while keeping inline marks.
            let mut clean = String::with_capacity(frag.text.len());
            let mut byte_map = vec![0usize; frag.text.len() + 1];
            for (i, ch) in frag.text.char_indices() {
                byte_map[i] = clean.len();
                if !is_line_break(ch) {
                    clean.push(ch);
                } else if ch == '\n' && !clean.ends_with(' ') && !clean.is_empty() {
                    clean.push(' ');
                }
            }
            byte_map[frag.text.len()] = clean.len();
            self.apply_text_and_attr_replace((a, b), &clean, &[], None, false);
            self.marks.extend_from_iter(frag.marks.iter().filter_map(|m| {
                let s_idx = a + byte_map[m.start.min(frag.text.len())];
                let e_idx = a + byte_map[m.end.min(frag.text.len())];
                (s_idx < e_idx).then(|| MarkRange { start: s_idx, end: e_idx, mark: m.mark.clone() })
            }));
            self.typing = Typing::Inherited;
            self.normalize_marks();
            self.record_change_with_shifts(
                before,
                EditKind::Other,
                &[crate::display_map::TransformShift { at: a, del: b - a, ins: clean.len() }],
            );
            return EditOutcome::default();
        }

        let mut shifts = Vec::with_capacity(3);
        // First delete `a..b` if non-empty.
        if a < b {
            self.apply_text_and_attr_replace((a, b), "", &[], None, false);
            shifts.push(crate::display_map::TransformShift { at: a, del: b - a, ins: 0 });
        }
        let ins_at = a;
        let line_idx = self.line_of_byte(ins_at);
        let line_range = self.line_range(line_idx);
        let line_was_empty = line_range.is_empty();
        let orig_block = self.blocks.get(line_idx);

        self.apply_text_and_attr_replace((ins_at, ins_at), &frag.text, &[], None, false);
        crate::display_map::push_transform_shift(
            &mut shifts,
            crate::display_map::TransformShift { at: ins_at, del: 0, ins: frag.text.len() },
        );

        // Apply `frag.blocks` and `frag.soft_breaks`.
        let frag_lines = 1 + count_newlines(frag.text.as_bytes());
        let first_frag_blk = frag.blocks.get(0);
        if frag_lines == 1 {
            if first_frag_blk == Block::Rule && !line_was_empty {
                if ins_at == line_range.start {
                    self.apply_text_and_attr_replace((ins_at, ins_at), "\n", &[], Some(orig_block), false);
                    crate::display_map::push_transform_shift(
                        &mut shifts,
                        crate::display_map::TransformShift { at: ins_at, del: 0, ins: 1 },
                    );
                    self.blocks.set(line_idx, Block::Rule);
                } else {
                    self.apply_text_and_attr_replace((ins_at, ins_at), "\n\n", &[], Some(Block::Paragraph), false);
                    crate::display_map::push_transform_shift(
                        &mut shifts,
                        crate::display_map::TransformShift { at: ins_at, del: 0, ins: 2 },
                    );
                    self.blocks.set(line_idx + 1, Block::Rule);
                }
            } else if line_was_empty
                && orig_block == Block::Paragraph
                && first_frag_blk != Block::Paragraph
            {
                self.blocks.set(line_idx, first_frag_blk);
            }
        } else if frag_lines > 1 {
            if (line_was_empty || ins_at == line_range.start) && orig_block == Block::Paragraph {
                self.blocks.set(line_idx, first_frag_blk);
            }
            self.blocks.overlay_from(line_idx + 1, &frag.blocks, 1, frag_lines);
            self.soft_breaks.extend_from_iter(frag.soft_breaks.iter().filter_map(|&sb| {
                let target = line_idx + sb as usize;
                (target > 0).then_some(target as u32)
            }));
        }

        // Add `frag.marks` shifted by `ins_at`.
        self.marks.extend_from_iter(frag.marks.iter().map(|m| MarkRange {
            start: ins_at + m.start,
            end: ins_at + m.end,
            mark: m.mark.clone(),
        }));
        self.typing = Typing::Inherited;
        self.sync_invariants();
        self.record_change_with_shifts(before, EditKind::Other, &shifts);
        EditOutcome::default()
    }
}

impl TextEdit {
    fn enter_single_caret(&mut self, m: Mods, newline_in_paragraph: bool) -> bool {
        let (a, b) = self.range();
        let (line_idx, blk, line_range) = if self.blocks.is_empty() {
            (0, Block::Paragraph, 0..0)
        } else {
            let idx = self.line_of_byte(a);
            (idx, self.blocks.get(idx), self.line_range(idx))
        };
        if m.shift && self.rich {
            // Shift+Return: soft line break keeping the current paragraph's block
            // (rules are standalone dividers and always break into a paragraph).
            if blk == Block::Rule { self.insert_newline(Block::Paragraph, false); }
            else { self.insert_newline(blk, true); }
            return false;
        }
        if m.shift || m.alt {
            let next_blk = if blk == Block::Rule { Block::Paragraph } else { blk };
            self.insert_newline(next_blk, false);
            return false;
        }
        let empty = a == b && line_range.is_empty();
        match blk {
            Block::Code | Block::Bullet(_) | Block::Numbered(_) | Block::Quote => {
                let next_is_code = self.blocks.get(line_idx + 1) == Block::Code;
                if empty && !continues_on_empty_line(blk, next_is_code) {
                    self.set_block(Block::Paragraph);
                } else {
                    self.insert_newline(blk, false);
                }
            }
            // A heading's Return starts a paragraph whether or not it is empty; empty leaves it.
            Block::Heading(_) if empty => self.set_block(Block::Paragraph),
            Block::Heading(_) | Block::Rule => self.insert_newline(Block::Paragraph, false),
            Block::Paragraph if newline_in_paragraph => self.insert_newline(Block::Paragraph, false),
            Block::Paragraph => return true,
        }
        false
    }
}

/// Action for `Key::Enter` on a non-secure, multi-line field when `return_inserts_newline` is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReturnNewlineAction {
    Submit,
    InsertNewline,
    Ignore,
}

/// Classifies `Key::Enter` modifiers under `platform` conventions for `return_inserts_newline`.
pub(crate) fn classify_return_newline_on(m: Mods, platform: KeyPlatform) -> ReturnNewlineAction {
    let bits = held(m, platform);
    if bits == PRIMARY { ReturnNewlineAction::Submit }
    else if bits & !(SHIFT | ALT) == 0 { ReturnNewlineAction::InsertNewline }
    else { ReturnNewlineAction::Ignore }
}

/// Whether Return on a block's empty line continues the block rather than ending it.
///
/// A list item, quote and code line all end their block there (the empty line becomes a
/// paragraph, so Return twice ends a list). A code run alone keeps going, and only while its next
/// line is code too, so the blank line that ends a code block leaves it.
fn continues_on_empty_line(block: Block, next_is_code: bool) -> bool {
    matches!(block, Block::Code) && next_is_code
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
