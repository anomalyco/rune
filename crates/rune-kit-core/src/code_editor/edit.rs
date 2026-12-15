//! Code-editing key operations on [`TextEdit`]: tab indent/outdent and auto-indent on Enter.

use std::borrow::Cow;

use rune::{Key, KeyEvent, TextEdit};

use super::brackets::{handle_auto_close_backspace, handle_auto_close_char};

/// Indentation inserted by `Tab` and auto-indent, and removed by `Shift+Tab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndentStyle {
    /// Insert up to `n` ASCII spaces (minimum 1; defaults to 4).
    Spaces(usize),
    /// Insert a literal tab character (`\t`), with `Shift+Tab` removing one tab or up to 4 spaces.
    Tabs,
}

impl Default for IndentStyle {
    fn default() -> Self {
        Self::Spaces(4)
    }
}

impl IndentStyle {
    /// Column width of one indentation stop (clamped to at least 1).
    pub const fn width(self) -> usize {
        match self {
            Self::Spaces(n) => if n == 0 { 1 } else { n },
            Self::Tabs => 4,
        }
    }

    /// One indentation unit as a string.
    pub fn unit(self) -> Cow<'static, str> {
        match self {
            Self::Tabs => Cow::Borrowed("\t"),
            Self::Spaces(2) => Cow::Borrowed("  "),
            Self::Spaces(4) => Cow::Borrowed("    "),
            Self::Spaces(8) => Cow::Borrowed("        "),
            Self::Spaces(n) => Cow::Owned(" ".repeat(n.max(1))),
        }
    }
}

/// Editing behaviour flags applied by [`CodeEditor`](super::CodeEditor)'s key handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EditOptions {
    pub(super) indent: IndentStyle,
    pub(super) indent_with_tab: bool,
    pub(super) handle_enter: bool,
    pub(super) auto_indent: bool,
    pub(super) auto_close_pairs: bool,
}

/// Handles code-editor keys (`Tab`, `Shift+Tab`, `Enter`, and opt-in auto-close pairs).
///
/// Returns `true` when the key was consumed. Never intercepts keys while an IME composition is
/// active or when command/control/alt modifiers are held.
pub(super) fn handle_code_key(edit: &mut TextEdit, ev: &KeyEvent, opts: EditOptions) -> bool {
    if edit.is_composing() || edit.is_secure() {
        return false;
    }
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo {
        return false;
    }
    match &ev.key {
        Key::Tab if opts.indent_with_tab => {
            if m.shift {
                outdent_selection(edit, opts.indent);
            } else {
                indent_selection(edit, opts.indent);
            }
            true
        }
        Key::Enter if opts.handle_enter && !m.shift => {
            if opts.auto_indent {
                auto_indent_enter(edit, opts.indent);
            } else {
                edit.insert("\n");
            }
            true
        }
        Key::Backspace if opts.auto_close_pairs && !m.shift => handle_auto_close_backspace(edit),
        Key::Text(s) if opts.auto_close_pairs => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => handle_auto_close_char(edit, ch),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Indents the caret to the next tab stop (when empty) or indents every line touched by the
/// current selection. Wrapped in one undo group.
pub fn indent_selection(edit: &mut TextEdit, style: IndentStyle) -> bool {
    edit.sync_invariants();
    let (a, b) = edit.range();
    if a == b {
        let insert = single_caret_indent(&edit.text, a, style);
        edit.undo_group(|e| {
            e.insert(&insert);
        });
        return true;
    }
    let forward = edit.focus >= edit.anchor;
    let first_line = edit.line_of_byte(a);
    let last_line = selection_last_line(&edit.text, a, b);
    let block_start = edit.line_range(first_line).start;
    let block_end = edit.line_range(last_line).end;
    let unit = style.unit();
    let ulen = unit.len();

    let mut out = String::with_capacity((block_end - block_start) + (last_line - first_line + 1) * ulen);
    let mut new_a = a;
    let mut new_b = b;
    let mut offset = block_start;
    for (idx, line) in edit.text[block_start..block_end].split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line_start = offset;
        out.push_str(&unit);
        out.push_str(line);
        // Preserve a whole-line selection starting at column 0; shift interior starts with their text.
        if a > line_start {
            new_a += ulen;
        }
        if b > line_start || (first_line == last_line && b == line_start) {
            new_b += ulen;
        }
        offset += line.len() + 1;
    }

    edit.undo_group(|e| {
        e.set_selection(block_start, block_end);
        e.insert(&out);
        if forward {
            e.set_selection(new_a, new_b);
        } else {
            e.set_selection(new_b, new_a);
        }
    });
    true
}

/// Outdents the active line (when selection is empty) or every line touched by the selection by
/// removing one leading tab or up to `style.width()` leading spaces. Returns `true` if any byte
/// was removed.
pub fn outdent_selection(edit: &mut TextEdit, style: IndentStyle) -> bool {
    edit.sync_invariants();
    let (a, b) = edit.range();
    let forward = edit.focus >= edit.anchor;
    let first_line = edit.line_of_byte(a);
    let last_line = selection_last_line(&edit.text, a, b);
    let block_start = edit.line_range(first_line).start;
    let block_end = edit.line_range(last_line).end;
    let max_spaces = style.width();

    let mut out = String::with_capacity(block_end - block_start);
    let mut new_a = a;
    let mut new_b = b;
    let mut total_removed = 0usize;
    let mut offset = block_start;
    for (idx, line) in edit.text[block_start..block_end].split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line_start = offset;
        let rm = leading_outdent_bytes(line, max_spaces);
        out.push_str(&line[rm..]);
        if rm > 0 {
            if a > line_start {
                new_a -= rm.min(a - line_start);
            }
            if b > line_start {
                new_b -= rm.min(b - line_start);
            }
            total_removed += rm;
        }
        offset += line.len() + 1;
    }

    if total_removed == 0 {
        return false;
    }
    edit.undo_group(|e| {
        e.set_selection(block_start, block_end);
        e.insert(&out);
        if forward {
            e.set_selection(new_a, new_b);
        } else {
            e.set_selection(new_b, new_a);
        }
    });
    true
}

/// Inserts a newline preserving the current line's leading whitespace, adding one indent level
/// after an opening delimiter (`{`, `(`, `[`, `:`), and splitting an adjacent bracket pair
/// (`{|}`, `[|]`, `(|)`) onto its own indented line.
pub fn auto_indent_enter(edit: &mut TextEdit, style: IndentStyle) {
    edit.sync_invariants();
    let (a, b) = edit.range();
    let line_start = edit.line_range(edit.line_of_byte(a)).start;
    let prefix = &edit.text[line_start..a];
    let indent_len = prefix.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    let indent = &prefix[..indent_len];
    let before_last = prefix.trim_end_matches([' ', '\t']).chars().next_back();
    let after_line_end = edit.line_range(edit.line_of_byte(b)).end;
    let after_first = edit.text[b..after_line_end].trim_start_matches([' ', '\t']).chars().next();

    let unit = style.unit();
    let splits_pair = matches!(
        (before_last, after_first),
        (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
    );
    let opens_block = matches!(before_last, Some('{' | '(' | '[' | ':'));

    if splits_pair {
        let mut insert = String::with_capacity(2 + indent.len() * 2 + unit.len());
        insert.push('\n');
        insert.push_str(indent);
        insert.push_str(&unit);
        insert.push('\n');
        insert.push_str(indent);
        let caret = a + 1 + indent_len + unit.len();
        edit.undo_group(|e| {
            e.insert(&insert);
            e.set_caret(caret);
        });
    } else if opens_block {
        let mut insert = String::with_capacity(1 + indent.len() + unit.len());
        insert.push('\n');
        insert.push_str(indent);
        insert.push_str(&unit);
        edit.undo_group(|e| {
            e.insert(&insert);
        });
    } else if indent.is_empty() {
        edit.undo_group(|e| {
            e.insert("\n");
        });
    } else {
        let mut insert = String::with_capacity(1 + indent.len());
        insert.push('\n');
        insert.push_str(indent);
        edit.undo_group(|e| {
            e.insert(&insert);
        });
    }
}

fn single_caret_indent(text: &str, caret: usize, style: IndentStyle) -> Cow<'static, str> {
    match style {
        IndentStyle::Tabs => Cow::Borrowed("\t"),
        IndentStyle::Spaces(raw) => {
            let tab_w = raw.max(1);
            let line_start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
            let mut col = 0usize;
            for c in text[line_start..caret].chars() {
                if c == '\t' {
                    col += tab_w - (col % tab_w);
                } else {
                    col += 1;
                }
            }
            let spaces = tab_w - (col % tab_w);
            IndentStyle::Spaces(spaces).unit()
        }
    }
}

fn selection_last_line(text: &str, a: usize, b: usize) -> usize {
    let end = if b > a && text.as_bytes().get(b - 1) == Some(&b'\n') { b - 1 } else { b };
    text[..end].bytes().filter(|&ch| ch == b'\n').count()
}

fn leading_outdent_bytes(line: &str, max_spaces: usize) -> usize {
    let bytes = line.as_bytes();
    if bytes.first() == Some(&b'\t') {
        return 1;
    }
    bytes.iter().take(max_spaces).take_while(|&&b| b == b' ').count()
}
