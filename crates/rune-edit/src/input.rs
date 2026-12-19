//! Keys, IME and paste on a [`TextEdit`].

use rune_text_types::{EditFlowRef, EditParagraph, Flow};

use super::*;
use crate::caret_motion::SingleFlow;
use crate::display_map::{TransformShift, push_transform_shift};

mod motion;
mod paste;

/// Steps `at` back by one byte when it lands strictly between `\r` and `\n`.
#[inline]
pub(super) fn snap_mid_crlf(bytes: &[u8], at: usize) -> usize {
    if at > 0 && bytes.get(at - 1) == Some(&b'\r') && bytes.get(at) == Some(&b'\n') {
        at - 1
    } else {
        at
    }
}

pub(super) fn str_line_edge(s: &str, at: usize, end: bool) -> usize {
    let bytes = s.as_bytes();
    let at = snap_mid_crlf(bytes, s.floor_char_boundary(at.min(s.len())));
    if end {
        s[at..].find('\n').map_or(s.len(), |i| {
            let nl = at + i;
            if nl > 0 && bytes[nl - 1] == b'\r' { nl - 1 } else { nl }
        })
    } else {
        s[..at].rfind('\n').map_or(0, |i| i + 1)
    }
}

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

    fn fits_user_newline(&self, a: usize, b: usize) -> bool {
        !matches!(self.active_budget(EditOrigin::User), Some(budget) if self.fit_with(budget, a, b, "\n").is_empty())
    }

    pub(super) fn insert_with(&mut self, s: &str, kind: EditKind, origin: EditOrigin) {
        if !self.secondary.is_empty() && !self.secure {
            self.multi_insert(s, kind, origin);
        } else {
            self.replace_with_origin(self.range(), s, kind, origin);
        }
    }

    pub(super) fn select_all_inner(&mut self) {
        self.anchor = 0;
        self.focus = self.text.len();
        self.secondary.clear();
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
        self.typing = Typing::Inherited;
    }

    pub(super) fn finish_vertical_move(&mut self, target: usize, down: bool, extend: bool, kept: Option<f32>) {
        let target = Self::clamp_char_boundary(&self.text, target);
        if extend {
            self.focus = self.extend_out_of_rule(target, down);
            self.snap_to_pills();
            self.snap_to_display_transforms();
            self.typing = Typing::Inherited;
        } else {
            let landed = self.out_of_rule(target, down);
            self.set_caret(landed);
        }
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
        self.column = kept.map_or(Column::Free, Column::Kept);
    }

    pub(super) fn insert_newline(&mut self, block_for_new_line: Block, soft: bool) {
        if self.secure || self.is_single_line() {
            return;
        }
        self.sync_invariants();
        let (a, b) = self.range();
        if !self.fits_user_newline(a, b) {
            return;
        }
        let prev_rev = self.content_rev.get();
        let before = self.ranged(a, b, EditKind::LineBreak);
        let inserted_marks = self.typing.take_at((self.anchor, self.focus)).unwrap_or_else(|| self.inherited_marks_at(a));
        self.apply_text_and_attr_replace((a, b), "\n", &inserted_marks, Some(block_for_new_line), soft);
        self.record_ranged_with_shifts(before, "\n", EditKind::LineBreak, &[TransformShift { at: a, del: b - a, ins: 1 }]);
        if self.content_rev.get() != prev_rev
            && self.secondary.is_empty()
            && !self.secure
            && self.substitutions.text_replacement
            && let Some(insert_start) = self.focus.checked_sub(1)
            && self.anchor == self.focus
            && self.text.as_bytes().get(insert_start) == Some(&b'\n')
        {
            self.try_substitute_after_typed('\n', insert_start, self.focus);
        }
    }

    pub(super) fn set(&mut self, i: usize, extend: bool) {
        // A caret moving into a pill or horizontal rule steps over it, the way it was going.
        let i = Self::clamp_char_boundary(&self.text, i);
        let forward = i > self.focus;
        let i = self.out_of_pill(i, forward);
        let i = self.out_of_display_transform(i, forward);
        let i = if extend { self.extend_out_of_rule(i, forward) } else { self.out_of_rule(i, forward) };
        self.focus = i;
        if !extend {
            self.anchor = i;
        }
        self.snap_to_pills();
        self.snap_to_display_transforms();
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
        self.typing = Typing::Inherited;
        self.affinity = Affinity::Downstream;
    }

    pub(super) fn set_with_affinity(&mut self, (i, side): (usize, Affinity), extend: bool) {
        self.set(i, extend);
        if self.focus == i {
            self.affinity = side;
        }
    }

    /// Moves the caret to `i` (on `side` of it, from a visual step), or collapses a selection to
    /// the end the arrow points at (`right`).
    pub(super) fn move_h(&mut self, (i, side): (usize, Affinity), extend: bool, right: bool, layout: Option<EditFlowRef<'_>>) {
        let (a, b) = self.range();
        if !extend && a != b {
            let to = self.collapse_to(layout, right);
            self.anchor = to;
            self.focus = to;
            self.affinity = Affinity::Downstream;
        } else {
            self.set_with_affinity((i, side), extend);
        }
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
        self.typing = Typing::Inherited;
    }

    /// The end of the selection Left (`!right`) or Right collapses it to, as Notepad and Word do:
    /// the end drawn further that way when both sit on one line, so Left in an Arabic line goes
    /// to its logical end. Across lines, the end the arrow steps toward in the focus's paragraph.
    fn collapse_to(&self, layout: Option<EditFlowRef<'_>>, right: bool) -> usize {
        let (a, b) = self.range();
        if self.is_masked() {
            return if right { b } else { a };
        }
        let d = super::caret_motion::collapse_edge(layout, self.display_index(a), self.display_index(b), self.display_index(self.focus), right);
        self.model_index(d)
    }

    /// Whether at least one list item in the current selection sits above nesting level `0`.
    #[doc(hidden)]
    pub fn can_outdent_list(&self) -> bool {
        if self.secure || self.is_single_line() || self.blocks.is_empty() {
            return false;
        }
        let (a, b) = self.range();
        let first = self.line_of_byte(a);
        let last = if b > a && self.text.as_bytes().get(b - 1) == Some(&b'\n') {
            self.line_of_byte(b - 1)
        } else {
            self.line_of_byte(b)
        };
        (first..=last.max(first)).any(|i| self.blocks.get(i).list_level().is_some_and(|l| l > 0))
    }

    /// Applies one key. `layout` is the field's layout for the current text (device px).
    pub fn key(&mut self, ev: &KeyEvent, layout: Option<&dyn EditParagraph>) -> EditOutcome {
        let single = layout.map(SingleFlow);
        self.key_in(ev, single.as_ref().map(|f| EditFlowRef(f)))
    }

    /// [`Self::key`] with the field's layout as it draws it, one paragraph's or a by-paragraph field's.
    #[doc(hidden)]
    pub fn key_in(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>) -> EditOutcome {
        self.key_in_on(ev, layout, KeyPlatform::current())
    }

    /// [`Self::key_in`] evaluated under `platform`'s keyboard conventions.
    #[doc(hidden)]
    pub fn key_in_on(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>, platform: KeyPlatform) -> EditOutcome {
        self.key_inner_on(ev, layout, false, platform)
    }

    /// [`Self::key_in`] for a read-only field: keeps caret navigation, `Shift` selection,
    /// `Cmd/Ctrl+A`, `Cmd/Ctrl+C`, and `Escape` blur while refusing every mutating key.
    #[doc(hidden)]
    pub fn key_in_read_only(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>) -> EditOutcome {
        self.key_in_read_only_on(ev, layout, KeyPlatform::current())
    }

    /// [`Self::key_in_read_only`] evaluated under `platform`'s keyboard conventions.
    #[doc(hidden)]
    pub fn key_in_read_only_on(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>, platform: KeyPlatform) -> EditOutcome {
        self.key_inner_on(ev, layout, true, platform)
    }

    pub(super) fn key_inner(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>, read_only: bool) -> EditOutcome {
        self.key_inner_on(ev, layout, read_only, KeyPlatform::current())
    }

    pub(super) fn key_inner_on(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>, read_only: bool, platform: KeyPlatform) -> EditOutcome {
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
        if let Some(c) = ev.control_binding_on(platform) {
            let (key, line) = match c {
                'a' => (Key::Left, true), 'e' => (Key::Right, true), 'b' => (Key::Left, false),
                'f' => (Key::Right, false), 'p' => (Key::Up, false), 'n' => (Key::Down, false),
                'd' if !read_only => (Key::Delete, false),
                'h' if !read_only => (Key::Backspace, false),
                _ if read_only => return out,
                _ => {
                    // Ctrl-K deletes to the end of the line, or the line break at its end.
                    self.break_history_group();
                    if self.is_hidden_multiline() && self.is_pristine() {
                        self.insert("");
                        return out;
                    }
                    if !self.secondary.is_empty() {
                        self.multi_delete_to_end(layout, false);
                        return out;
                    }
                    let (a, b) = self.range();
                    let (from, to) = if a == b {
                        let end = self.line_edge(layout, true);
                        self.kill_to_end_range(a, end, true)
                    } else {
                        (a, b)
                    };
                    if to > from { self.replace((from, to), "", EditKind::DeleteRun); }
                    return out;
                }
            };
            self.column = column;
            return self.key_inner_on(&KeyEvent { key, mods: Mods { shift: m.shift, cmd: line, ..Mods::default() } }, layout, read_only, platform);
        }
        let macos = platform.mac();
        // Only the plain edit chord: with another modifier it's the app's (Ctrl+Alt+Z).
        if let Some(cmd) = ev.edit_command_on(platform) {
            if matches!(ev.key, Key::Command(_)) || matches!(cmd, 'z' | 'y' | 'a' | 'b' | 'i' | 'u' | 'c' | 'x') {
                self.break_history_group();
            }
            match cmd {
                'z' if !read_only && m.shift => self.redo(),
                'z' if !read_only => self.undo(),
                'y' if !read_only && !macos => self.redo(),
                'a' => self.select_all_inner(),
                'b' | 'i' | 'u' if !read_only => {
                    if let Some(mark) = self.format_chord_on(ev, platform) {
                        self.toggle_mark(mark);
                    }
                }
                'c' if !self.secure => out.copy = Some(self.selected_all()),
                'x' if !read_only && !self.secure => {
                    out.copy = Some(self.selected_all());
                    self.insert("");
                }
                _ => {}
            }
            return out;
        }
        if ev.is_command_chord_on(platform) || ev.is_window_menu_chord_on(platform) { return out; }
        // Typing, deleting and line breaks join the open undo step (`history::step`); any other key closes it.
        if !matches!(&ev.key, Key::Text(_) | Key::Backspace | Key::Delete | Key::Enter) { self.break_history_group(); }
        // ⌘ moves to a line's edge on macOS. Elsewhere Ctrl, which also sets `cmd`, moves by
        // word as Option does on macOS; `cmd` with no Ctrl (a script) keeps the line edge.
        let word = m.alt || (m.ctrl && !macos);
        let line = if macos {
            keys::held(m, platform) & keys::PRIMARY != 0
        } else {
            m.cmd && !m.ctrl && !m.logo
        };
        let paragraph = if macos {
            m.alt && !m.ctrl && !m.cmd && !m.logo
        } else {
            m.ctrl && !m.alt && !m.logo
        };
        match &ev.key {
            Key::Text(_) | Key::Enter | Key::Tab | Key::Backspace | Key::Delete if read_only => {}
            // A composition's Return and Escape are the input method's.
            Key::Enter | Key::Escape if self.preedit().is_some() => {}
            Key::Text(s) => {
                if s.chars().any(|c| !c.is_control() || c == '\t' || (!self.is_single_line() && matches!(c, '\n' | '\r'))) {
                    self.commit_composed(s);
                }
            }
            Key::Enter => {
                if self.is_single_line() {
                    out.submit = true;
                } else if self.secure {
                    if keys::held(m, platform) & (keys::PRIMARY | keys::CTRL) != 0 {
                        out.submit = true;
                    } else {
                        self.replace(self.range(), "\n", EditKind::LineBreak);
                    }
                } else if self.return_inserts_newline {
                    match classify_return_newline_on(m, platform) {
                        ReturnNewlineAction::Submit => out.submit = true,
                        ReturnNewlineAction::InsertNewline if !self.secondary.is_empty() => {
                            self.multi_insert("\n", EditKind::LineBreak, EditOrigin::User);
                        }
                        ReturnNewlineAction::InsertNewline => { self.enter_single_caret(m, true); }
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
            Key::Tab => {
                if !m.cmd && !m.alt && !m.ctrl && !self.secure && !self.is_single_line() && !self.is_plain() {
                    if self.active_block() == Block::Code && !m.shift {
                        self.insert_with("\t", EditKind::Text, EditOrigin::User);
                    } else if m.shift {
                        if self.can_outdent_list() {
                            self.outdent_list();
                        }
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
            Key::Backspace if !self.secondary.is_empty() => self.multi_backspace(word, line),
            Key::Backspace => {
                let (a, b) = self.range();
                if a != b || (self.is_hidden_multiline() && self.is_pristine()) {
                    self.replace(self.range(), "", EditKind::Delete);
                } else {
                    let line_idx = if self.blocks.is_empty() && self.soft_breaks.is_empty() { 0 } else { self.line_of_byte(a) };
                    let blk = self.blocks.get(line_idx);
                    let line_range = if blk != Block::Paragraph { self.line_range(line_idx) } else { 0..0 };
                    let is_soft = self.soft_breaks.binary_search(&(line_idx as u32)).is_ok();
                    if !line && !word && a == line_range.start && !is_soft && blk != Block::Paragraph {
                        match blk {
                            Block::Bullet(lvl) | Block::Numbered(lvl) => {
                                self.set_block(if lvl > 0 { blk.with_level(lvl - 1) } else { Block::Paragraph });
                            }
                            Block::Quote | Block::Code if a == 0 || line_range.is_empty() => self.set_block(Block::Paragraph),
                            Block::Quote | Block::Code => {
                                let from = prev_backspace(&self.text, a);
                                self.replace((from, a), "", EditKind::Delete);
                            }
                            Block::Heading(_) => self.set_block(Block::Paragraph),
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
                            if self.is_masked() { 0 } else { str_line_edge(&self.text, a, false) }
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
            Key::Delete if !self.secondary.is_empty() => self.multi_delete_on(word, platform),
            Key::Delete => {
                let (a, b) = self.range();
                if a != b || (self.is_hidden_multiline() && self.is_pristine()) {
                    self.replace(self.range(), "", EditKind::Delete);
                } else if a < self.text.len() {
                    let to = if word {
                        self.next_word_on(a, platform)
                    } else if self.has_display_transforms() {
                        self.display_delete_to(a)
                    } else {
                        next_char(&self.text, a)
                    };
                    self.replace((a, to), "", if word { EditKind::DeleteRun } else { EditKind::Delete });
                }
            }
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End if !self.secondary.is_empty() => {
                self.multi_navigate_on(ev, layout, column, platform);
            }
            Key::Right | Key::Down if !read_only && !m.shift && !m.cmd && !m.alt && !m.ctrl && self.at_end_of_trailing_block() => {
                self.leave_trailing_block();
            }
            Key::Left | Key::Right => {
                let right = ev.key == Key::Right;
                if line {
                    let to = self.line_edge_with_affinity(layout, right);
                    self.move_h(to, m.shift, right, layout);
                } else if let Some(to) = self.visual_step_on(layout, right, word, platform) {
                    self.move_h(to, m.shift, right, layout);
                } else {
                    let i = if word {
                        if right { self.next_word_on(self.focus, platform) } else { self.prev_word(self.focus) }
                    } else if right {
                        self.next_visible_char(self.focus)
                    } else {
                        self.prev_visible_char(self.focus)
                    };
                    self.move_h((i, Affinity::Downstream), m.shift, right, layout);
                }
            }
            // Home and End go to the text's ends on macOS unless `line_home_end` opts into
            // visual line edges (keeping Cmd+Home/End and Ctrl+Home/End on the text's ends).
            // Elsewhere they go to the line's edge, and with Ctrl to the text's ends.
            Key::Home | Key::End => {
                let to = self.home_end_target_with_affinity(layout, ev.key == Key::End, m, macos);
                self.set_with_affinity(to, m.shift);
            }
            Key::Up | Key::Down => {
                let down = ev.key == Key::Down;
                let n = self.text.len();
                // A run of Up and Down keeps the column it started in, as a browser's caret does
                // through shorter lines (and lines of the other direction).
                let mut kept = None;
                let i = if line || self.is_masked() {
                    if down { n } else { 0 }
                } else if paragraph {
                    let j = self.paragraph_jump(self.focus, down, macos);
                    self.out_of_display_transform(self.out_of_pill(j, down), down)
                } else if let Some(l) = layout {
                    match l.move_line(self.display_index(self.focus), down, column.goal()) {
                        Some((j, x)) => {
                            kept = Some(x);
                            let j = self.model_index_nearest(j);
                            if j == self.focus { if down { n } else { 0 } } else { j }
                        }
                        None => n,
                    }
                } else if down { n } else { 0 }
                .min(n);
                self.finish_vertical_move(i, down, m.shift, kept);
            }
            Key::Command(_) | Key::Function(_) | Key::ContextMenu | Key::Insert | Key::PrintScreen | Key::CapsLock | Key::NumLock | Key::ScrollLock | Key::ModeChange | Key::GroupNext | Key::Pause | Key::Media(_) | Key::BrowserBack | Key::BrowserForward | Key::Modifier { .. } => {}
            _ => {}
        }
        out
    }

    /// The caret is at the end of the text, in a code block, quote, or trailing horizontal rule
    /// that it can't move past by itself.
    fn at_end_of_trailing_block(&self) -> bool {
        if self.secure || self.is_single_line() || self.preedit().is_some() || self.anchor != self.focus || self.blocks.is_empty() {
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
        if !self.fits_user_newline(n, n) {
            return;
        }
        self.break_history_group();
        let before = self.snapshot();
        self.typing = Typing::Inherited;
        self.apply_text_and_attr_replace((n, n), "\n", &[], Some(Block::Paragraph), false);
        self.record_change_with_shifts(before, EditKind::Other, &[TransformShift { at: n, del: 0, ins: 1 }]);
    }

    pub fn ime(&mut self, ev: &Ime) -> EditOutcome {
        if self.secure { self.cancel_composition(); return EditOutcome::default(); }
        self.sync_invariants();
        for effect in ime::step(&mut self.composition, ime::Event::Ime(ev)) {
            match effect {
                ime::Effect::Commit(s) => {
                    self.commit_composed(&s);
                    if let std::borrow::Cow::Owned(mut owned) = s {
                        wipe(&mut owned);
                    }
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
        let clean = self.sanitize_borrowed(s);
        if clean.is_empty() { return; }
        let prev_rev = self.content_rev.get();
        let kind = if clean.contains(['\r', '\n']) { EditKind::LineBreak } else { EditKind::Text };
        self.insert_with(&clean, kind, EditOrigin::User);
        if self.content_rev.get() != prev_rev && self.secondary.is_empty() && !self.secure && self.substitutions.any() {
            let mut chars = clean.chars();
            if let (Some(typed), None) = (chars.next(), chars.next()) {
                let after_pos = self.focus;
                if self.anchor == after_pos
                    && let Some(insert_start) = after_pos.checked_sub(typed.len_utf8())
                    && self.text.get(insert_start..after_pos) == Some(clean.as_str())
                {
                    self.try_substitute_after_typed(typed, insert_start, after_pos);
                }
            }
        }
    }

    /// Inserts `s` as user-originated input (subject to [`BudgetScope::UserInputOnly`]), used
    /// by host bridges such as browser DOM input mirrors.
    #[doc(hidden)]
    pub fn insert_user(&mut self, s: &str) {
        self.insert_with(s, EditKind::Other, EditOrigin::User);
    }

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
