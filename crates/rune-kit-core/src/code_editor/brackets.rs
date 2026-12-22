//! Matching-bracket lookup and opt-in bracket/quote auto-closing for [`CodeEditor`](super::CodeEditor).

use rune::TextEdit;

use crate::search::{eq_byte, read_u64_le};
use super::edit::{
    CaretEdit, apply_caret_edits, replacements_fit_budget, set_snapped_carets, snap_mid_crlf, snap_range_mid_crlf,
    sorted_snapped_carets_checked,
};

/// Maximum bytes scanned in one direction when searching for a matching bracket.
const MAX_SCAN: usize = 64 * 1024;

/// Finds the matching `()`, `[]`, or `{}` bracket pair at or immediately before `caret`.
///
/// Returns `Some((open_byte, close_byte))` with `open_byte < close_byte` as UTF-8 byte offsets of
/// the two single-byte ASCII delimiters, or `None` if the caret is not adjacent to a matched pair.
pub fn find_matching_bracket(text: &str, caret: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let caret = snap_mid_crlf(bytes, caret.min(bytes.len()));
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

#[inline]
const fn quote_mask(w: u64, quote: u8) -> u64 {
    eq_byte(w, quote) | eq_byte(w, b'\\')
}

#[inline]
const fn code_mask(w: u64, open: u8, close: u8) -> u64 {
    eq_byte(w, open) | eq_byte(w, close) | eq_byte(w, b'"') | eq_byte(w, b'\'') | eq_byte(w, b'`')
}

/// Advances `i` toward `limit` in 8-byte steps until a lane holds `quote` or `\\`.
#[inline]
fn skip_quote_forward(bytes: &[u8], mut i: usize, limit: usize, quote: u8) -> usize {
    let (chunks, _) = bytes[i..limit].as_chunks::<8>();
    for chunk in chunks {
        let mask = quote_mask(u64::from_le_bytes(*chunk), quote);
        if mask != 0 {
            return i + (mask.trailing_zeros() >> 3) as usize;
        }
        i += 8;
    }
    i
}

/// Advances `i` toward `limit` in 8-byte steps until a lane holds a bracket or quote byte.
#[inline]
fn skip_code_forward(bytes: &[u8], mut i: usize, limit: usize, open: u8, close: u8) -> usize {
    let (chunks, _) = bytes[i..limit].as_chunks::<8>();
    for chunk in chunks {
        let mask = code_mask(u64::from_le_bytes(*chunk), open, close);
        if mask != 0 {
            return i + (mask.trailing_zeros() >> 3) as usize;
        }
        i += 8;
    }
    i
}

/// Retreats `i` toward `floor` in 8-byte steps until `bytes[i - 1]` is `quote` or `\\`.
#[inline]
fn skip_quote_backward(bytes: &[u8], floor: usize, mut i: usize, quote: u8) -> usize {
    while i - floor >= 8 {
        let mask = quote_mask(read_u64_le(&bytes[i - 8..i]), quote);
        if mask != 0 {
            return i - (mask.leading_zeros() >> 3) as usize;
        }
        i -= 8;
    }
    i
}

/// Retreats `i` toward `floor` in 8-byte steps until `bytes[i - 1]` is a bracket or quote byte.
#[inline]
fn skip_code_backward(bytes: &[u8], floor: usize, mut i: usize, open: u8, close: u8) -> usize {
    while i - floor >= 8 {
        let mask = code_mask(read_u64_le(&bytes[i - 8..i]), open, close);
        if mask != 0 {
            return i - (mask.leading_zeros() >> 3) as usize;
        }
        i -= 8;
    }
    i
}

fn scan_forward(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let limit = (start + MAX_SCAN).min(bytes.len());
    let mut depth = 1usize;
    let mut i = start + 1;
    let mut in_quote: Option<u8> = None;
    while i < limit {
        if let Some(q) = in_quote {
            i = skip_quote_forward(bytes, i, limit, q);
            if i >= limit {
                return None;
            }
            let b = bytes[i];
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
        i = skip_code_forward(bytes, i, limit, open, close);
        if i >= limit {
            return None;
        }
        let b = bytes[i];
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
        if let Some(q) = in_quote {
            i = skip_quote_backward(bytes, floor, i, q);
            if i <= floor {
                return None;
            }
            i -= 1;
            if bytes[i] == q && !is_escaped(bytes, i) {
                in_quote = None;
            }
            continue;
        }
        i = skip_code_backward(bytes, floor, i, open, close);
        if i <= floor {
            return None;
        }
        i -= 1;
        let b = bytes[i];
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

fn should_auto_close_collapsed(ch: char, prev_ch: Option<char>, next_ch: Option<char>) -> bool {
    // Avoid auto-closing quotes when typing apostrophes/lifetimes or directly before an identifier.
    if is_quote(ch) {
        if prev_ch.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ch) {
            return false;
        }
        !next_ch.is_some_and(|c| c.is_alphanumeric() || c == '_')
    } else {
        !next_ch.is_some_and(|c| !c.is_whitespace() && !matches!(c, ')' | ']' | '}' | ',' | ';' | ':'))
    }
}

fn wrap_selection_text(open: char, inner: &str, close: char) -> String {
    let mut wrapped = String::with_capacity(open.len_utf8() + inner.len() + close.len_utf8());
    wrapped.push(open);
    wrapped.push_str(inner);
    wrapped.push(close);
    wrapped
}

/// Handles opt-in bracket and quote auto-closing, selection wrapping, and closer overtype.
/// Returns `true` if the keystroke was handled.
pub(super) fn handle_auto_close_char(edit: &mut TextEdit, ch: char) -> bool {
    if pair_closer(ch).is_none() && !is_closing_bracket(ch) {
        return false;
    }
    edit.sync_invariants();
    if edit.has_extra_carets() {
        return handle_auto_close_char_multi(edit, ch);
    }

    let (orig_a, orig_b) = edit.range();
    let forward = edit.focus >= edit.anchor;
    let (a, b) = snap_range_mid_crlf(edit.text.as_bytes(), orig_a, orig_b);
    let open_len = ch.len_utf8();

    let commit_snap = |e: &mut TextEdit| {
        if (a, b) != (orig_a, orig_b) {
            if forward { e.set_selection(a, b) } else { e.set_selection(b, a) };
        }
    };

    // Non-empty selection: wrap with opening + closing pair and keep selection inside.
    if a < b {
        let Some(close) = pair_closer(ch) else {
            commit_snap(edit);
            return false;
        };
        let wrapped = wrap_selection_text(ch, &edit.text[a..b], close);
        if !replacements_fit_budget(edit, [(a, b, wrapped.as_str())]) {
            // Consume the keystroke without mutating text or selection so default input cannot
            // replace the user's selected text with a bare opening delimiter.
            return true;
        }
        let inner_len = b - a;
        edit.undo_group(|e| {
            if (a, b) != (orig_a, orig_b) {
                e.set_selection(a, b);
            }
            let before_len = e.text.len();
            let (sel_a, sel_b) = e.range();
            e.insert(&wrapped);
            let inserted = e.text.len().saturating_add(sel_b - sel_a).saturating_sub(before_len);
            let start = sel_a + open_len.min(inserted);
            let end = sel_a + (open_len + inner_len).min(inserted);
            if forward { e.set_selection(start, end) } else { e.set_selection(end, start) };
        });
        return true;
    }

    let next_ch = edit.text[a..].chars().next();
    let prev_ch = edit.text[..a].chars().next_back();

    // Overtype an existing closing bracket or matching quote directly ahead of the caret.
    if (is_closing_bracket(ch) || is_quote(ch)) && next_ch == Some(ch) {
        edit.set_caret(a + open_len);
        return true;
    }

    let Some(pair) = pair_str(ch) else {
        commit_snap(edit);
        return false;
    };
    if !should_auto_close_collapsed(ch, prev_ch, next_ch) || !replacements_fit_budget(edit, [(a, a, pair)]) {
        commit_snap(edit);
        return false;
    }

    edit.undo_group(|e| {
        if a != orig_a {
            e.set_caret(a);
        }
        let before_len = e.text.len();
        e.insert(pair);
        let inserted = e.text.len().saturating_sub(before_len);
        e.set_caret(a + open_len.min(inserted));
    });
    true
}

fn handle_auto_close_char_multi(edit: &mut TextEdit, ch: char) -> bool {
    let (entries, snapped) = sorted_snapped_carets_checked(edit);
    let text = &edit.text;
    let open_len = ch.len_utf8();
    let mut plan = Vec::with_capacity(entries.len());
    let mut any_special = false;
    let mut any_wrap = false;
    let mut any_text_change = false;

    for &entry in &entries {
        if entry.start < entry.end {
            any_text_change = true;
            if let Some(close) = pair_closer(ch) {
                any_special = true;
                any_wrap = true;
                let inner_len = entry.end - entry.start;
                let (ra, rf) = if entry.forward {
                    (open_len, open_len + inner_len)
                } else {
                    (open_len + inner_len, open_len)
                };
                plan.push(CaretEdit {
                    primary: entry.primary,
                    start: entry.start,
                    end: entry.end,
                    replacement: wrap_selection_text(ch, &text[entry.start..entry.end], close),
                    new_anchor_rel: ra,
                    new_focus_rel: rf,
                });
            } else {
                plan.push(CaretEdit {
                    primary: entry.primary,
                    start: entry.start,
                    end: entry.end,
                    replacement: ch.to_string(),
                    new_anchor_rel: open_len,
                    new_focus_rel: open_len,
                });
            }
            continue;
        }

        let a = entry.start;
        let next_ch = text[a..].chars().next();
        let prev_ch = text[..a].chars().next_back();
        if (is_closing_bracket(ch) || is_quote(ch)) && next_ch == Some(ch) {
            any_special = true;
            plan.push(CaretEdit {
                primary: entry.primary,
                start: a,
                end: a,
                replacement: String::new(),
                new_anchor_rel: open_len,
                new_focus_rel: open_len,
            });
        } else if let Some(pair) = pair_str(ch)
            && should_auto_close_collapsed(ch, prev_ch, next_ch)
        {
            any_special = true;
            any_text_change = true;
            plan.push(CaretEdit {
                primary: entry.primary,
                start: a,
                end: a,
                replacement: pair.to_owned(),
                new_anchor_rel: open_len,
                new_focus_rel: open_len,
            });
        } else {
            any_text_change = true;
            plan.push(CaretEdit {
                primary: entry.primary,
                start: a,
                end: a,
                replacement: ch.to_string(),
                new_anchor_rel: open_len,
                new_focus_rel: open_len,
            });
        }
    }

    if !any_special {
        if snapped {
            set_snapped_carets(edit, &entries);
        }
        return false;
    }
    if apply_caret_edits(edit, &plan, any_text_change) || any_wrap {
        return true;
    }
    if snapped {
        set_snapped_carets(edit, &entries);
    }
    false
}

/// Deletes both halves of an empty matching pair (`()`, `[]`, `{}`, `""`, `''`, `\`\``) on
/// Backspace when opt-in auto-close is active.
pub(super) fn handle_auto_close_backspace(edit: &mut TextEdit) -> bool {
    edit.sync_invariants();
    if edit.has_extra_carets() {
        return handle_auto_close_backspace_multi(edit);
    }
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

fn handle_auto_close_backspace_multi(edit: &mut TextEdit) -> bool {
    let (entries, snapped) = sorted_snapped_carets_checked(edit);
    let text = &edit.text;
    let mut deletions: Vec<(bool, usize, usize)> = Vec::with_capacity(entries.len());
    let mut any_pair = false;

    for &entry in &entries {
        if entry.start < entry.end {
            deletions.push((entry.primary, entry.start, entry.end));
        } else if entry.start == 0 {
            deletions.push((entry.primary, 0, 0));
        } else {
            let a = entry.start;
            let prev = text[..a].chars().next_back();
            let next = text[a..].chars().next();
            if let (Some(p), Some(n)) = (prev, next)
                && pair_closer(p) == Some(n)
            {
                any_pair = true;
                deletions.push((entry.primary, a - p.len_utf8(), a + n.len_utf8()));
            } else {
                deletions.push((entry.primary, rune::edit::prev_backspace(text, a), a));
            }
        }
    }

    if !any_pair {
        if snapped {
            set_snapped_carets(edit, &entries);
        }
        return false;
    }
    rune_core::sort::small_sort_unstable_by(&mut deletions, |a, b| (a.1, a.2) < (b.1, b.2));
    let mut plan: Vec<CaretEdit> = Vec::with_capacity(deletions.len());
    for (primary, start, end) in deletions {
        if let Some(prev) = plan.last_mut()
            && start <= prev.end
        {
            prev.end = prev.end.max(end);
            prev.primary |= primary;
        } else {
            plan.push(CaretEdit {
                primary,
                start,
                end,
                replacement: String::new(),
                new_anchor_rel: 0,
                new_focus_rel: 0,
            });
        }
    }
    apply_caret_edits(edit, &plan, true)
}
