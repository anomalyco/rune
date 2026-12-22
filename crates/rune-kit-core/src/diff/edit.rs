//! A file of a diff edited in place: its new side as lines, the line the caret is on with the
//! field that edits it, undo steps across lines, and the diff of the old side against the text as
//! it stands.

use std::collections::VecDeque;
use std::sync::Arc;

use rune::{Key, KeyEvent, TextEdit};

use super::{DiffBacking, DiffOptions, FileDiff, FileStatus, Side};

/// Undo steps kept per edit session.
const UNDO: usize = 200;

/// What a key did to the file being edited ([`Editing::key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keyed {
    /// Not one for the edit: the field handles it as any field does.
    Pass,
    /// Taken, and nothing changed.
    Kept,
    /// The caret went to another line; the text is as it was.
    Moved,
    /// The text changed.
    Changed,
    /// Escape.
    Done,
}

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    at: usize,
    removed: Box<[Arc<str>]>,
    inserted_len: usize,
    line: u32,
    caret: usize,
}

/// One file's new side being edited: the caret's line shows as a field, the others as the diff
/// draws them.
pub(crate) struct Editing {
    pub(crate) file: usize,
    old_path: Option<String>,
    new_path: Option<String>,
    similarity: Option<u8>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    old: String,
    /// The new-side text when editing started (or last carried across a reload), for cancel.
    initial_new: String,
    /// The new side, without line breaks.
    lines: Vec<Arc<str>>,
    /// The line break the new side uses, and whether its last line has one.
    eol: &'static str,
    final_eol: bool,
    /// The line the caret is on, 1-based, and the field holding its text.
    pub(crate) line: u32,
    pub(crate) field: TextEdit,
    /// The column, in characters, a run of Up and Down keeps to.
    goal: Option<usize>,
    /// The line typing last changed: typing on it again joins the same undo step.
    typing: Option<u32>,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    /// What Tab inserts: the file's own indentation step.
    indent: &'static str,
    /// Whether the diff view wraps long lines (keeps `field` multi-line when true).
    wrap: bool,
    pub(crate) options: DiffOptions,
}

impl Editing {
    /// File `file` of a diff, `f`, with the caret at the start of line `line` of its new side
    /// (clamped). `None` when the diff can't be edited: without its whole texts (a parsed
    /// patch), binary, or deleted.
    pub(crate) fn new(file: usize, f: &FileDiff, line: u32, options: DiffOptions, wrap: bool) -> Option<Editing> {
        if !Editing::can_edit(f) {
            return None;
        }
        let (old, new) = (f.text(Side::Old)?, f.text(Side::New)?);
        let (lines, eol, final_eol) = split(new);
        let indent = indent_unit(&lines);
        let mut e = Editing {
            file,
            old_path: f.old_path.clone(),
            new_path: f.new_path.clone(),
            similarity: f.similarity,
            old_mode: f.old_mode.clone(),
            new_mode: f.new_mode.clone(),
            old: old.to_owned(),
            initial_new: new.to_owned(),
            lines,
            eol,
            final_eol,
            line: 1,
            field: TextEdit::new(""),
            goal: None,
            typing: None,
            undo: VecDeque::new(),
            redo: Vec::new(),
            indent,
            wrap,
            options,
        };
        e.go(line, 0);
        Some(e)
    }

    /// Syncs soft-wrapping mode with the owning diff view.
    pub(crate) fn set_wrap(&mut self, wrap: bool) {
        self.wrap = wrap;
        self.field.set_single_line(!wrap);
    }

    /// Whether `f` can be edited: it has both its whole texts, isn't binary and wasn't deleted.
    pub(crate) fn can_edit(f: &FileDiff) -> bool {
        f.backing() == DiffBacking::SourceBacked
            && !f.binary
            && f.status != FileStatus::Deleted
            && f.new_path.is_some()
            && f.sole_side() != Some(Side::Old)
    }

    /// Number of editable new-side lines (at least 1).
    pub(crate) fn line_count(&self) -> u32 {
        self.lines.len().clamp(1, u32::MAX as usize) as u32
    }

    /// The new side as it stands, with the line breaks it came with.
    pub(crate) fn text(&self) -> String {
        let eol_count = self.lines.len().saturating_sub(1) + usize::from(self.final_eol);
        let cap: usize = self.lines.iter().map(|l| l.len()).sum::<usize>() + eol_count * self.eol.len();
        let mut t = String::with_capacity(cap);
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                t.push_str(self.eol);
            }
            t.push_str(line);
        }
        if self.final_eol {
            t.push_str(self.eol);
        }
        t
    }

    fn eq_text(&self, s: &str) -> bool {
        let mut rest = s;
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                let Some(r) = rest.strip_prefix(self.eol) else { return false };
                rest = r;
            }
            let text: &str = line;
            let Some(r) = rest.strip_prefix(text) else { return false };
            rest = r;
        }
        if self.final_eol { rest == self.eol } else { rest.is_empty() }
    }

    /// The diff of the old side against the text as it stands.
    pub(crate) fn diff(&self) -> FileDiff {
        self.diff_with_new(&self.text())
    }

    /// The diff of the old side against the text when editing began (or last reloaded).
    pub(crate) fn initial_diff(&self) -> FileDiff {
        self.diff_with_new(&self.initial_new)
    }

    fn diff_with_new(&self, new: &str) -> FileDiff {
        let mut d = FileDiff::between_with(
            self.old_path.clone(),
            self.new_path.clone(),
            &self.old,
            new,
            self.options,
        );
        d.similarity = self.similarity;
        d.old_mode.clone_from(&self.old_mode);
        d.new_mode.clone_from(&self.new_mode);
        d
    }

    /// Whether `f` carries the same new-side path and text as this edit session.
    pub(crate) fn matches(&self, f: &FileDiff) -> bool {
        if f.binary || f.status == FileStatus::Deleted || f.new_path != self.new_path {
            return false;
        }
        let Some(new) = f.text(Side::New) else { return false };
        if f.text(Side::Old).is_none() {
            return false;
        }
        if self.eq_text(new) {
            return true;
        }
        if new.ends_with('\n') != self.final_eol {
            return false;
        }
        let body = new.strip_suffix('\n').unwrap_or(new);
        let mut iter = body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
        self.lines.iter().all(|l| {
            let text: &str = l;
            iter.next() == Some(text)
        }) && iter.next().is_none()
    }

    /// Keeps editing `f`, now file `file` of a new list of files, when its new side is still the
    /// text being edited: a diff read again after a save comes back with it. Its old side and
    /// cancel baseline update to `f`, which may have moved on.
    pub(crate) fn carry(mut self, file: usize, f: &FileDiff) -> Option<Editing> {
        if !self.matches(f) {
            return None;
        }
        let old = f.text(Side::Old)?;
        let initial_new = f.text(Side::New)?;
        self.file = file;
        self.old_path.clone_from(&f.old_path);
        self.similarity = f.similarity;
        self.old_mode.clone_from(&f.old_mode);
        self.new_mode.clone_from(&f.new_mode);
        self.old.clear();
        self.old.push_str(old);
        self.initial_new.clear();
        self.initial_new.push_str(initial_new);
        Some(self)
    }

    fn current(&self) -> &str {
        &self.lines[self.line as usize - 1]
    }

    /// Put the caret on line `line` (clamped), at byte `caret` of it (clamped to a char boundary).
    fn go(&mut self, line: u32, caret: usize) {
        self.line = line.clamp(1, self.line_count());
        let text = self.current().to_owned();
        let caret = floor_char(&text, caret);
        let mut field = TextEdit::new(text);
        field.set_single_line(!self.wrap);
        field.set_caret(caret);
        field.focused = true;
        self.field = field;
    }

    /// Put the caret at UTF-8 byte `byte` (clamped to a char boundary) of line `line` (clamped).
    pub(crate) fn place_byte(&mut self, line: u32, byte: usize) {
        let n = line.clamp(1, self.line_count());
        self.typing = None;
        self.goal = None;
        self.go(n, byte);
    }

    /// The caret at column `column` (in drawn columns, tabs stopping every four) of line `line`.
    #[cfg(test)]
    pub(crate) fn place(&mut self, line: u32, column: f32) {
        let n = line.clamp(1, self.line_count());
        let byte = byte_at_column(&self.lines[n as usize - 1], column);
        self.place_byte(n, byte);
    }

    /// The field's text changed: take it into the lines. A line break typed or pasted into it
    /// breaks the line there. True when the text changed.
    pub(crate) fn sync(&mut self) -> bool {
        self.goal = None;
        if self.field.text == self.current() {
            return false;
        }
        if !self.field.text.contains(['\n', '\r']) {
            let i = self.line as usize - 1;
            let next = Arc::from(self.field.text.as_str());
            self.record_splice(i, 1, 1, true);
            self.lines[i] = next;
            return true;
        }
        let text = self.field.text.clone();
        let caret = floor_char(&text, self.field.focus);
        self.replace_line(&text, caret);
        true
    }

    /// A paste over the field's selection of several lines, or of tabs (a one-line field drops
    /// both). False for any other text, which the field pastes itself.
    pub(crate) fn paste(&mut self, text: &str) -> bool {
        if !text.contains(['\n', '\r', '\t']) {
            return false;
        }
        let (raw_a, raw_b) = self.field.range();
        let cur = self.current();
        let (a, b) = (floor_char(cur, raw_a), floor_char(cur, raw_b));
        let mut joined = String::with_capacity(a + text.len() + (cur.len() - b));
        joined.push_str(&cur[..a]);
        joined.push_str(text);
        joined.push_str(&cur[b..]);
        self.replace_line(&joined, a + text.len());
        true
    }

    /// Line `self.line` becomes the lines of `text`, the caret at its byte `caret`.
    fn replace_line(&mut self, text: &str, caret: usize) {
        let (pieces, down, at) = split_edit_breaks(text, caret);
        let i = self.line as usize - 1;
        self.record_splice(i, 1, pieces.len(), false);
        self.lines.splice(i..=i, pieces);
        self.typing = None;
        self.go(self.line.saturating_add(down), at);
    }

    /// A key typed in the field, before the field sees it.
    pub(crate) fn key(&mut self, ev: &KeyEvent) -> Keyed {
        if self.field.is_composing() {
            return Keyed::Pass;
        }
        let m = ev.mods;
        if !matches!(ev.key, Key::Up | Key::Down) {
            self.goal = None;
        }
        let (a, b) = self.field.range();
        let at_start = a == b && a == 0;
        let at_end = a == b && b == self.current().len();
        let last = self.line_count();
        match &ev.key {
            Key::Escape => Keyed::Done,
            _ if ev.is_command('z') => {
                let done = if m.shift { self.redo() } else { self.undo() };
                if done { Keyed::Changed } else { Keyed::Kept }
            }
            Key::Up | Key::Down if m.shift || m.alt || m.ctrl => Keyed::Pass,
            Key::Up if m.cmd => self.vertical(1, true),
            Key::Down if m.cmd => self.vertical(last, false),
            Key::Home if m.ctrl && !m.shift && !m.alt && !m.cmd => self.vertical(1, true),
            Key::End if m.ctrl && !m.shift && !m.alt && !m.cmd => self.vertical(last, false),
            Key::Up if self.wrap => self.vertical_wrapped(true),
            Key::Down if self.wrap => self.vertical_wrapped(false),
            Key::Up => self.vertical(self.line.saturating_sub(1).max(1), true),
            Key::Down => self.vertical((self.line + 1).min(last), false),
            Key::Left if at_start && !m.shift && !m.cmd && !m.ctrl && !m.alt && self.line > 1 => {
                self.typing = None;
                let end = self.lines[self.line as usize - 2].len();
                self.go(self.line - 1, end);
                Keyed::Moved
            }
            Key::Right if at_end && !m.shift && !m.cmd && !m.ctrl && !m.alt && self.line < last => {
                self.typing = None;
                self.go(self.line + 1, 0);
                Keyed::Moved
            }
            Key::Enter if !m.cmd && !m.ctrl => self.break_line(),
            Key::Backspace if at_start && !m.cmd && !m.ctrl && !m.alt && self.line > 1 => {
                let i = self.line as usize - 1;
                self.record_splice(i - 1, 2, 1, false);
                let end = self.lines[i - 1].len();
                self.lines[i - 1] = concat_arc(&self.lines[i - 1], &self.lines[i]);
                self.lines.remove(i);
                self.go(self.line - 1, end);
                Keyed::Changed
            }
            Key::Delete if at_end && !m.cmd && !m.ctrl && !m.alt && self.line < last => {
                let i = self.line as usize - 1;
                self.record_splice(i, 2, 1, false);
                let end = self.lines[i].len();
                self.lines[i] = concat_arc(&self.lines[i], &self.lines[i + 1]);
                self.lines.remove(i + 1);
                self.go(self.line, end);
                Keyed::Changed
            }
            Key::Tab if !m.cmd && !m.ctrl && !m.alt => {
                if m.shift { self.outdent() } else { self.indent_at_caret() }
            }
            _ => Keyed::Pass,
        }
    }

    /// Up or Down to line `to`, keeping to the column the run of them started at. On the first
    /// or last line already, to its start or end.
    fn vertical(&mut self, to: u32, up: bool) -> Keyed {
        let col = match self.goal {
            Some(c) => c,
            None => {
                let prefix = &self.current()[..floor_char(self.current(), self.field.focus)];
                if prefix.is_ascii() { prefix.len() } else { prefix.chars().count() }
            }
        };
        if to == self.line {
            self.field.set_caret(if up { 0 } else { self.current().len() });
            return Keyed::Kept;
        }
        self.typing = None;
        let byte = byte_of_char(&self.lines[to as usize - 1], col);
        self.go(to, byte);
        self.goal = Some(col);
        Keyed::Moved
    }

    /// Up or Down across diff lines while wrapping is on: entering a preceding row from below
    /// lands at the end of its last visual line (so no wrapped visual lines are skipped), and
    /// entering a following row from above lands at the start of its first visual line.
    fn vertical_wrapped(&mut self, up: bool) -> Keyed {
        let last = self.line_count();
        let to = if up { self.line.saturating_sub(1).max(1) } else { (self.line + 1).min(last) };
        if to == self.line {
            self.field.set_caret(if up { 0 } else { self.current().len() });
            return Keyed::Kept;
        }
        self.typing = None;
        self.goal = None;
        let byte = if up { self.lines[to as usize - 1].len() } else { 0 };
        self.go(to, byte);
        Keyed::Moved
    }

    /// Return: the line breaks at the caret, the new line keeping the indentation of the one
    /// it breaks (unless the break is inside that indentation).
    fn break_line(&mut self) -> Keyed {
        let i = self.line as usize - 1;
        self.record_splice(i, 1, 2, false);
        let (raw_a, raw_b) = self.field.range();
        let cur = Arc::clone(&self.lines[i]);
        let (a, b) = (floor_char(&cur, raw_a), floor_char(&cur, raw_b));
        let lead = cur.len() - cur.trim_start_matches([' ', '\t']).len();
        let (head, tail) = (&cur[..a], &cur[b..]);
        let next: Arc<str> = if a > lead {
            concat_arc(&cur[..lead], tail.trim_start_matches([' ', '\t']))
        } else {
            Arc::from(tail)
        };
        let caret = if a > lead { lead } else { 0 };
        self.lines[i] = Arc::from(head);
        self.lines.insert(i + 1, next);
        self.go(self.line + 1, caret);
        Keyed::Changed
    }

    fn indent_at_caret(&mut self) -> Keyed {
        let i = self.line as usize - 1;
        self.record_splice(i, 1, 1, false);
        let (raw_a, raw_b) = self.field.range();
        let cur = self.current();
        let (a, b) = (floor_char(cur, raw_a), floor_char(cur, raw_b));
        let mut line = String::with_capacity(a + self.indent.len() + (cur.len() - b));
        line.push_str(&cur[..a]);
        line.push_str(self.indent);
        line.push_str(&cur[b..]);
        let caret = a + self.indent.len();
        self.lines[i] = Arc::from(line);
        self.go(self.line, caret);
        Keyed::Changed
    }

    /// Shift-Tab: one indentation step less at the start of the line.
    fn outdent(&mut self) -> Keyed {
        let cur = self.current();
        let cut = if cur.starts_with('\t') {
            1
        } else {
            let step = if self.indent == "\t" { 4 } else { self.indent.len().max(1) };
            (cur.len() - cur.trim_start_matches(' ').len()).min(step)
        };
        if cut == 0 {
            return Keyed::Kept;
        }
        let i = self.line as usize - 1;
        let next = Arc::from(&cur[cut..]);
        self.record_splice(i, 1, 1, false);
        let caret = self.field.focus.saturating_sub(cut);
        self.lines[i] = next;
        self.go(self.line, caret);
        Keyed::Changed
    }

    /// Before replacing `at..at + removed_len` with `inserted_len` lines: keep only the replaced
    /// `Arc<str>` handles, unless the change is more typing on the line typing last changed
    /// (whose already-recorded snapshot has `inserted_len == 1`).
    fn record_splice(&mut self, at: usize, removed_len: usize, inserted_len: usize, typing: bool) {
        if typing && self.typing == Some(self.line) {
            return;
        }
        self.undo.push_back(Snapshot {
            at,
            removed: self.lines[at..at + removed_len].to_vec().into_boxed_slice(),
            inserted_len,
            line: self.line,
            caret: floor_char(self.current(), self.field.focus),
        });
        if self.undo.len() > UNDO {
            self.undo.pop_front();
        }
        self.redo.clear();
        self.typing = typing.then_some(self.line);
    }

    fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop_back() else { return false };
        let inverse = self.apply_snapshot(s);
        self.redo.push(inverse);
        true
    }

    fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        let inverse = self.apply_snapshot(s);
        self.undo.push_back(inverse);
        true
    }

    fn apply_snapshot(&mut self, s: Snapshot) -> Snapshot {
        let line = self.line;
        let caret = floor_char(self.current(), self.field.focus);
        let inserted_len = s.removed.len();
        let removed: Box<[Arc<str>]> =
            self.lines.splice(s.at..s.at + s.inserted_len, s.removed.into_vec()).collect();
        self.typing = None;
        self.goal = None;
        self.go(s.line, s.caret);
        Snapshot { at: s.at, removed, inserted_len, line, caret }
    }
}

fn concat_arc(a: &str, b: &str) -> Arc<str> {
    let mut joined = String::with_capacity(a.len() + b.len());
    joined.push_str(a);
    joined.push_str(b);
    Arc::from(joined)
}

/// Splits `text` on `\r\n` (2-byte break), `\n`, and bare `\r` (1-byte breaks), returning the
/// resulting lines plus `(down, at)`: the 0-based line offset and UTF-8 byte column for `caret`.
/// A `caret` landing between `\r` and `\n` advances to column `0` of the following line.
fn split_edit_breaks(text: &str, caret: usize) -> (Vec<Arc<str>>, u32, usize) {
    let caret = floor_char(text, caret);
    let bytes = text.as_bytes();
    let mut pieces = Vec::new();
    let mut line_start = 0usize;
    let mut down = 0u32;
    let mut at = caret;
    let mut i = 0usize;
    while i < bytes.len() {
        let brk_len = match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => 2,
            b'\r' | b'\n' => 1,
            _ => {
                i += 1;
                continue;
            }
        };
        pieces.push(Arc::from(&text[line_start..i]));
        let next_start = i + brk_len;
        if i < caret {
            down = down.saturating_add(1);
            at = caret.saturating_sub(next_start);
        }
        line_start = next_start;
        i = next_start;
    }
    pieces.push(Arc::from(&text[line_start..]));
    let at = pieces.get(down as usize).map_or(0, |line| floor_char(line, at));
    (pieces, down, at)
}

/// `text`'s lines without their breaks, the break it uses, and whether its last line has one.
fn split(text: &str) -> (Vec<Arc<str>>, &'static str, bool) {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let body = text.strip_suffix('\n').unwrap_or(text);
    let lines = body.split('\n').map(|l| Arc::from(l.strip_suffix('\r').unwrap_or(l))).collect();
    (lines, eol, text.ends_with('\n'))
}

/// One step of indentation as the file writes it: a tab when most indented lines start with
/// one, else the smallest run of leading spaces (two to eight), else four spaces.
fn indent_unit(lines: &[Arc<str>]) -> &'static str {
    const SPACES: &str = "        ";
    let (mut tabs, mut spaced, mut step) = (0, 0, usize::MAX);
    for l in lines {
        if l.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let n = l.len() - l.trim_start_matches(' ').len();
        if n > 0 && n < l.len() {
            spaced += 1;
            step = step.min(n);
        }
    }
    if tabs > spaced {
        "\t"
    } else if step == usize::MAX {
        "    "
    } else {
        &SPACES[..step.clamp(2, 8)]
    }
}

/// The byte where `column` falls in `line` as drawn, tabs stopping every four columns: the
/// boundary nearest to it.
#[cfg(test)]
fn byte_at_column(line: &str, column: f32) -> usize {
    if !column.is_finite() || column <= 0.0 {
        return 0;
    }
    let mut col = 0usize;
    for (i, ch) in line.char_indices() {
        let w = if ch == '\t' { 4 - col % 4 } else { 1 };
        if column < col as f32 + w as f32 / 2.0 {
            return i;
        }
        col += w;
    }
    line.len()
}

/// The byte of character `n` of `line`, or its end.
fn byte_of_char(line: &str, n: usize) -> usize {
    if line.is_ascii() {
        return n.min(line.len());
    }
    line.char_indices().nth(n).map_or(line.len(), |(i, _)| i)
}

/// `b` moved down to a character boundary of `s`, and no further than its end.
fn floor_char(s: &str, b: usize) -> usize {
    let mut b = b.min(s.len());
    while !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
