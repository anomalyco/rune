//! Inline text appending, raw HTML line-break mapping, and inline-code break opportunities.

use super::super::*;
use super::builder::Builder;
use super::SpanMap;

#[cfg(test)]
thread_local! {
    static BACKWARD_SCAN_STEPS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_backward_scan_steps() {
    BACKWARD_SCAN_STEPS.with(|n| n.set(0));
}

#[cfg(test)]
pub(in crate::markdown) fn backward_scan_steps() -> usize {
    BACKWARD_SCAN_STEPS.with(Cell::get)
}

/// Inserts a zero-width break opportunity after a trailing inline code pad when `next_ch` allows
/// a line break that `U+202F` (`GL`) would otherwise suppress.
fn ensure_break_after_code(inl: &mut (super::builder::InlineKind, Inline, Vec<super::builder::Open>, SpanMap), next_ch: char) {
    let prev_len = inl.1.text.len();
    if let Some(pad) = trailing_code_pad(&mut inl.1.spans, prev_len)
        && inl.1.text.get(pad.0 as usize..pad.1 as usize) == Some(CLOSE)
        && should_break_after_code(&inl.1.text[..pad.0 as usize], next_ch)
        && let Ok(new_len_u32) = u32::try_from(prev_len + '\u{200b}'.len_utf8())
    {
        inl.1.text.push('\u{200b}');
        let new_len = inl.1.text.len();
        pad.1 = new_len_u32;
        // Any run (such as a link or emphasis) opened right after `CLOSE` starts
        // after the zero-width break mark so it does not absorb the code pad.
        for o in &mut inl.2 {
            if o.start == prev_len {
                o.start = new_len;
            }
        }
    }
}

/// Appends plain inline `Event::Text` verbatim without rewriting line endings.
pub(super) fn push_plain_inline_text(b: &mut Builder, raw: &str, t: &str, range: Range<usize>) {
    let inl = b.inline();
    if let Some(next_ch) = t.chars().next() {
        ensure_break_after_code(inl, next_ch);
    }
    let start = inl.1.text.len();
    inl.1.text.push_str(t);
    inl.3.push_checked(range, start..inl.1.text.len(), raw.as_bytes(), inl.1.text.as_bytes());
}

/// Returns `true` for an HTML line-break tag (`<br>`, `<br/>`, `<br />`) in any ASCII case.
#[inline]
pub(super) fn is_html_break(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' || bytes[bytes.len() - 1] != b'>' {
        return false;
    }
    let inner = &bytes[1..bytes.len() - 1];
    if inner.len() < 2 || !inner[..2].eq_ignore_ascii_case(b"br") {
        return false;
    }
    let rest = inner[2..].trim_ascii_start();
    rest.is_empty() || rest == b"/"
}

/// Appends `Event::InlineHtml` as inline text, turning internal line breaks into `' '` or `'\n'`
/// according to `hard_breaks` (matching `Event::SoftBreak`).
pub(super) fn push_inline_html(b: &mut Builder, raw: &str, t: &str, range: Range<usize>, hard_breaks: bool) {
    let inl = b.inline();
    let line_break = if hard_breaks { '\n' } else { ' ' };
    if let Some(first) = t.chars().next() {
        let next_ch = if matches!(first, '\r' | '\n') { line_break } else { first };
        ensure_break_after_code(inl, next_ch);
    }
    push_html_text(raw, &mut inl.1.text, &mut inl.3, t, range, line_break);
}

/// Appends raw HTML text `t` to `text` and maps it into `map`, replacing every `\r\n`, `\n` or
/// `\r` with `line_break`. Fast-paths when no line break in `t` needs rewriting.
pub(super) fn push_html_text(
    raw: &str,
    text: &mut String,
    map: &mut SpanMap,
    t: &str,
    range: Range<usize>,
    line_break: char,
) {
    let needs_rewrite = t.contains('\r') || (line_break != '\n' && t.contains('\n'));
    if !needs_rewrite {
        let start = text.len();
        text.push_str(t);
        map.push_checked(range, start..text.len(), raw.as_bytes(), text.as_bytes());
        return;
    }
    let linear = range.len() == t.len();
    let bytes = t.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'\r' || b == b'\n') else {
            let start = text.len();
            text.push_str(&t[pos..]);
            let src_r = if linear { range.start + pos..range.end } else { range.clone() };
            map.push_checked(src_r, start..text.len(), raw.as_bytes(), text.as_bytes());
            break;
        };
        let br = pos + rel;
        if br > pos {
            let start = text.len();
            text.push_str(&t[pos..br]);
            let src_r = if linear { range.start + pos..range.start + br } else { range.clone() };
            map.push_checked(src_r, start..text.len(), raw.as_bytes(), text.as_bytes());
        }
        let br_len = if bytes[br] == b'\r' && bytes.get(br + 1) == Some(&b'\n') { 2 } else { 1 };
        let start = text.len();
        text.push(line_break);
        let src_r = if linear { range.start + br..range.start + br + br_len } else { range.clone() };
        map.push_checked(src_r, start..text.len(), raw.as_bytes(), text.as_bytes());
        pos = br + br_len;
    }
}

/// Finds a `Style::CodePad` ending at `prev_len`, if one exists.
///
/// Invariant: during the event walk, `Inline.spans[i].1` (rendered end byte) is monotonically
/// non-decreasing in push order (`Event::Code` pushes `a < start < end < text.len()`, `end_run`
/// and inline math push at the current `text.len()`, and `text` only grows inside an open inline;
/// a `\u{200b}` break extension is immediately followed by non-empty text so every later event's
/// `prev_len` strictly exceeds it). Therefore all spans ending at `>= prev_len` form a contiguous
/// suffix: `.take_while(|s| s.1 >= prev_len)` stops in `O(1)` amortized steps while still walking
/// past outer runs (such as `[``a``](url)` or `**``a``**`) that closed at the same `prev_len`
/// after the `CodePad`.
#[inline]
fn trailing_code_pad(
    spans: &mut [(u32, u32, Style)],
    prev_len: usize,
) -> Option<&mut (u32, u32, Style)> {
    let prev_u32 = u32::try_from(prev_len).ok()?;
    spans
        .iter_mut()
        .rev()
        .inspect(|_| {
            #[cfg(test)]
            BACKWARD_SCAN_STEPS.with(|n| n.set(n.get() + 1));
        })
        .take_while(|s| s.1 >= prev_u32)
        .find(|s| s.2 == Style::CodePad && s.1 == prev_u32)
}

/// Whether `c` is a CJK ideograph, Kana, Hangul, or Bopomofo character where UAX #14 allows a
/// line break beside Latin/code runs (`ID` / `H2` / `H3` / `JL` / `JV` / `JT`).
fn is_cjk_letter(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF
        | 0x3005..=0x3007
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0x3100..=0x312F
        | 0x3130..=0x318F
        | 0x31A0..=0x31BF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFF66..=0xFF9F
        | 0x20000..=0x323AF
    )
}

/// Whether `c` is a Hangul syllable or Jamo character.
fn is_hangul(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
    )
}

/// Japanese/CJK non-starter kana and marks (UAX #14 `CJ` / `NS`) that must not start a new line.
fn is_cjk_non_starter(c: char) -> bool {
    matches!(
        c,
        '々' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ' | 'ー' | '・' | '･'
        | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ' | 'ゕ' | 'ゖ'
        | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ' | 'ュ' | 'ョ' | 'ヮ' | 'ヵ' | 'ヶ'
        | 'ｧ' | 'ｨ' | 'ｩ' | 'ｪ' | 'ｫ' | 'ｯ' | 'ｬ' | 'ｭ' | 'ｮ' | 'ｰ'
    )
}

/// CJK/fullwidth closing or separating punctuation (plus em-dash and ellipsis) that stays attached
/// to what precedes it and allows a break after it before an inline code span.
fn is_break_after_punct(c: char) -> bool {
    matches!(
        c,
        '、' | '。' | '，' | '．' | '：' | '；' | '！' | '？'
        | '）' | '］' | '｝'
        | '」' | '』' | '】' | '》' | '〉' | '〕' | '〗' | '〙' | '〛' | '〞' | '〟'
        | '・' | '･' | '｡' | '｣' | '､'
        | '〜' | '～' | '／' | '｜'
        | '—' | '…'
    )
}

/// CJK/fullwidth opening punctuation that stays attached to what follows it and allows a break
/// before it after an inline code span.
fn is_cjk_open_punct(c: char) -> bool {
    matches!(
        c,
        '（' | '［' | '｛'
        | '「' | '『' | '【' | '《' | '〈' | '〔' | '〖' | '〘' | '〚' | '〝' | '｢'
    )
}

fn is_open_or_prefix(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '<' | '"' | '\'' | '“' | '‘' | '¡' | '¿') || is_cjk_open_punct(c)
}

/// Whether a zero-width break opportunity belongs before `OPEN` so `U+202F` (`GL`) does not glue
/// a padded inline code span to `prev` where CSS `<code>` would allow a break.
pub(super) fn should_break_before_code(prev: char, code: &str) -> bool {
    if prev.is_whitespace() || matches!(prev, '-' | '\u{2013}') {
        return false;
    }
    if is_cjk_letter(prev) || is_break_after_punct(prev) {
        return true;
    }
    !is_open_or_prefix(prev)
        && code
            .chars()
            .next()
            .is_some_and(|c| (is_cjk_letter(c) && !is_cjk_non_starter(c)) || is_cjk_open_punct(c))
}

/// Whether a zero-width break opportunity belongs after `CLOSE` so `U+202F` (`GL`) does not glue
/// a padded inline code span to `next` where CSS `<code>` would allow a break.
///
/// Hangul immediately following inline code without a space stays attached (no `U+200B`) so
/// Korean particles and suffixes such as `` `file.rs`는 `` are not orphaned onto the next line;
/// an explicit `U+200B` in the Markdown source still allows a break.
fn should_break_after_code(before_close: &str, next: char) -> bool {
    if next.is_whitespace() {
        return false;
    }
    if (is_cjk_letter(next) && !is_cjk_non_starter(next) && !is_hangul(next))
        || is_cjk_open_punct(next)
        || next == '—'
    {
        return true;
    }
    next.is_ascii_alphanumeric()
        && before_close
            .chars()
            .next_back()
            .is_some_and(|c| is_cjk_letter(c) || is_break_after_punct(c))
}
