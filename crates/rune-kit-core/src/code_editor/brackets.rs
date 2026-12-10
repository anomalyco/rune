//! Matching-bracket lookup and opt-in bracket/quote auto-closing for [`CodeEditor`](super::CodeEditor).

use rune::TextEdit;

/// Maximum bytes scanned in one direction when searching for a matching bracket.
const MAX_SCAN: usize = 64 * 1024;

/// Finds the matching `()`, `[]`, or `{}` bracket pair at or immediately before `caret`.
///
/// Returns `Some((open_byte, close_byte))` with `open_byte < close_byte` as UTF-8 byte offsets of
/// the two single-byte ASCII delimiters, or `None` if the caret is not adjacent to a matched pair.
pub fn find_matching_bracket(text: &str, caret: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let caret = caret.min(bytes.len());
    // Prefer the delimiter directly under/after the caret; fall back to the one just before it.
    for pos in [Some(caret), caret.checked_sub(1)].into_iter().flatten() {
        let Some(&b) = bytes.get(pos) else { continue };
        if let Some(close) = opener_to_closer(b) {
            if let Some(other) = scan_forward(bytes, pos, b, close) {
                return Some((pos, other));
            }
        } else if let Some(open) = closer_to_opener(b)
            && let Some(other) = scan_backward(bytes, pos, open, b)
        {
            return Some((other, pos));
        }
    }
    None
}

fn opener_to_closer(b: u8) -> Option<u8> {
    match b {
        b'(' => Some(b')'),
        b'[' => Some(b']'),
        b'{' => Some(b'}'),
        _ => None,
    }
}

fn closer_to_opener(b: u8) -> Option<u8> {
    match b {
        b')' => Some(b'('),
        b']' => Some(b'['),
        b'}' => Some(b'{'),
        _ => None,
    }
}

fn scan_forward(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let limit = (start + MAX_SCAN).min(bytes.len());
    let mut depth = 1usize;
    let mut i = start + 1;
    let mut in_quote: Option<u8> = None;
    while i < limit {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'`' => {
                in_quote = Some(b);
            }
            b'\'' => {
                // Skip short char literals ('x', '\n') without tripping on Rust lifetimes ('a).
                if let Some(end) = short_char_literal_end(bytes, i) {
                    i = end;
                    continue;
                }
            }
            x if x == open => depth += 1,
            x if x == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn scan_backward(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let floor = start.saturating_sub(MAX_SCAN);
    let mut depth = 1usize;
    let mut i = start;
    let mut in_quote: Option<u8> = None;
    while i > floor {
        i -= 1;
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q && !is_escaped(bytes, i) {
                in_quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'`' if !is_escaped(bytes, i) => {
                in_quote = Some(b);
            }
            b'\'' if !is_escaped(bytes, i) => {
                if let Some(lit_start) = short_char_literal_start(bytes, i) {
                    i = lit_start;
                }
            }
            x if x == close => depth += 1,
            x if x == open => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_escaped(bytes: &[u8], pos: usize) -> bool {
    let mut backslashes = 0usize;
    let mut i = pos;
    while i > 0 && bytes[i - 1] == b'\\' {
        backslashes += 1;
        i -= 1;
    }
    backslashes % 2 == 1
}

/// If `bytes[pos]` opens a 1-char or escaped char literal like `'a'` or `'\n'`, returns the byte
/// index right after the closing `'`.
fn short_char_literal_end(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos + 1) == Some(&b'\\') {
        if bytes.get(pos + 3) == Some(&b'\'') {
            return Some(pos + 4);
        }
    } else if bytes.get(pos + 1).is_some_and(|&b| b != b'\'' && b != b'\n')
        && bytes.get(pos + 2) == Some(&b'\'')
    {
        return Some(pos + 3);
    }
    None
}

/// If `bytes[pos]` closes a 1-char or escaped char literal, returns the index of the opening `'`.
fn short_char_literal_start(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos >= 3 && bytes[pos - 2] == b'\\' && bytes[pos - 3] == b'\'' && !is_escaped(bytes, pos - 3) {
        return Some(pos - 3);
    }
    if pos >= 2 && bytes[pos - 1] != b'\'' && bytes[pos - 1] != b'\n' && bytes[pos - 2] == b'\'' {
        return Some(pos - 2);
    }
    None
}

fn pair_closer(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

fn pair_str(open: char) -> Option<&'static str> {
    match open {
        '(' => Some("()"),
        '[' => Some("[]"),
        '{' => Some("{}"),
        '"' => Some("\"\""),
        '\'' => Some("''"),
        '`' => Some("``"),
        _ => None,
    }
}

fn is_closing_bracket(ch: char) -> bool {
    matches!(ch, ')' | ']' | '}')
}

fn is_quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`')
}

/// Handles opt-in bracket and quote auto-closing, selection wrapping, and closer overtype.
/// Returns `true` if the keystroke was handled.
pub(super) fn handle_auto_close_char(edit: &mut TextEdit, ch: char) -> bool {
    edit.sync_invariants();
    let (a, b) = edit.range();

    // Non-empty selection: wrap with opening + closing pair and keep selection inside.
    if a < b {
        let Some(close) = pair_closer(ch) else { return false };
        let open_len = ch.len_utf8();
        let mut wrapped = String::with_capacity(open_len + (b - a) + close.len_utf8());
        wrapped.push(ch);
        wrapped.push_str(&edit.text[a..b]);
        wrapped.push(close);
        edit.undo_group(|e| {
            e.insert(&wrapped);
            e.set_selection(a + open_len, b + open_len);
        });
        return true;
    }

    let next_ch = edit.text[a..].chars().next();
    let prev_ch = edit.text[..a].chars().next_back();

    // Overtype an existing closing bracket or matching quote directly ahead of the caret.
    if (is_closing_bracket(ch) || is_quote(ch)) && next_ch == Some(ch) {
        edit.set_caret(a + ch.len_utf8());
        return true;
    }

    let Some(pair) = pair_str(ch) else { return false };

    // Avoid auto-closing quotes when typing apostrophes/lifetimes or directly before an identifier.
    if is_quote(ch) {
        if prev_ch.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ch) {
            return false;
        }
        if next_ch.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            return false;
        }
    } else if next_ch.is_some_and(|c| !c.is_whitespace() && !matches!(c, ')' | ']' | '}' | ',' | ';' | ':')) {
        return false;
    }

    let caret = a + ch.len_utf8();
    edit.undo_group(|e| {
        e.insert(pair);
        e.set_caret(caret);
    });
    true
}

/// Deletes both halves of an empty matching pair (`()`, `[]`, `{}`, `""`, `''`, `\`\``) on
/// Backspace when opt-in auto-close is active.
pub(super) fn handle_auto_close_backspace(edit: &mut TextEdit) -> bool {
    edit.sync_invariants();
    let (a, b) = edit.range();
    if a != b || a == 0 {
        return false;
    }
    let Some(prev) = edit.text[..a].chars().next_back() else { return false };
    let Some(next) = edit.text[a..].chars().next() else { return false };
    if pair_closer(prev) != Some(next) {
        return false;
    }
    let start = a - prev.len_utf8();
    let end = a + next.len_utf8();
    edit.undo_group(|e| {
        e.set_selection(start, end);
        e.insert("");
    });
    true
}
