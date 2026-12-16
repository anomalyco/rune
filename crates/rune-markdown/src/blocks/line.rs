//! Line splitting, column-aware tab cursor, and CommonMark block-start matchers.

use core::iter::FusedIterator;

use crate::event::HeadingLevel;
use crate::util::{MAX_LABEL_CHARS, is_blank_slice, is_space_or_tab, tab_stop, trim_span};

use super::SpanLine;

/// Raw source line splitting offsets (`start..content_end` excludes the line ending;
/// `end` sits right after `\n`, `\r\n`, or `\r`, or equals `src.len()` at EOF).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawLine {
    pub(crate) start: usize,
    pub(crate) content_end: usize,
    pub(crate) end: usize,
}

/// Zero-allocation iterator splitting a source slice into CommonMark §2.1 [`RawLine`]s
/// terminated by `\n`, `\r\n`, or `\r`.
#[derive(Clone, Debug)]
pub(crate) struct SplitLines<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Iterator for SplitLines<'_> {
    type Item = RawLine;

    fn next(&mut self) -> Option<Self::Item> {
        let len = self.bytes.len();
        if self.pos >= len {
            return None;
        }
        let start = self.pos;
        let mut j = start;
        while j < len && self.bytes[j] != b'\n' && self.bytes[j] != b'\r' {
            j += 1;
        }
        let content_end = j;
        let end = if j < len {
            if self.bytes[j] == b'\r' && self.bytes.get(j + 1) == Some(&b'\n') {
                j + 2
            } else {
                j + 1
            }
        } else {
            j
        };
        self.pos = end;
        Some(RawLine {
            start,
            content_end,
            end,
        })
    }
}

impl FusedIterator for SplitLines<'_> {}

/// Splits `src` into CommonMark §2.1 lines terminated by `\n`, `\r\n`, or `\r`.
#[inline]
pub(crate) const fn split_lines(src: &str) -> SplitLines<'_> {
    SplitLines {
        bytes: src.as_bytes(),
        pos: 0,
    }
}

/// Column-aware position within a single [`RawLine`], tracking partial consumption of a
/// 4-column horizontal tab stop per CommonMark §2.2.
///
/// Invariant: `self.col + self.partial_tab` is the column of `bytes[self.pos]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor {
    pub(crate) pos: usize,
    pub(crate) content_end: usize,
    pub(crate) col: usize,
    pub(crate) partial_tab: usize,
}

impl Cursor {
    #[inline]
    pub(crate) const fn from_line(line: RawLine) -> Self {
        Self {
            pos: line.start,
            content_end: line.content_end,
            col: 0,
            partial_tab: 0,
        }
    }

    #[inline]
    pub(crate) fn is_blank(self, bytes: &[u8]) -> bool {
        is_blank_slice(&bytes[self.pos..self.content_end])
    }

    /// Counts leading whitespace columns starting at this cursor without mutating it.
    pub(crate) fn indent(self, bytes: &[u8]) -> usize {
        let mut cols = self.partial_tab;
        let mut i = self.pos;
        let mut c = self.col.saturating_add(self.partial_tab);
        while i < self.content_end {
            match bytes[i] {
                b' ' => {
                    cols = cols.saturating_add(1);
                    c = c.saturating_add(1);
                    i += 1;
                }
                b'\t' => {
                    let next = tab_stop(c);
                    cols = cols.saturating_add(next.saturating_sub(c));
                    c = next;
                    i += 1;
                }
                _ => break,
            }
        }
        cols
    }

    /// Consumes up to `max_cols` leading whitespace columns, splitting a tab stop if
    /// necessary, and returns the number of columns consumed.
    pub(crate) fn skip_spaces_up_to(&mut self, bytes: &[u8], max_cols: usize) -> usize {
        let mut skipped = 0usize;
        while skipped < max_cols {
            if self.partial_tab > 0 {
                let take = self.partial_tab.min(max_cols - skipped);
                self.partial_tab -= take;
                self.col = self.col.saturating_add(take);
                skipped += take;
                continue;
            }
            if self.pos >= self.content_end {
                break;
            }
            match bytes[self.pos] {
                b' ' => {
                    self.pos += 1;
                    self.col = self.col.saturating_add(1);
                    skipped += 1;
                }
                b'\t' => {
                    let next = tab_stop(self.col);
                    let width = next.saturating_sub(self.col);
                    self.pos += 1;
                    let want = max_cols - skipped;
                    if width <= want {
                        self.col = next;
                        skipped += width;
                    } else {
                        self.col = self.col.saturating_add(want);
                        self.partial_tab = width - want;
                        skipped += want;
                    }
                }
                _ => break,
            }
        }
        skipped
    }

    /// Consumes all contiguous spaces and tabs from the current cursor position.
    pub(crate) fn skip_all_spaces(&mut self, bytes: &[u8]) {
        if self.partial_tab > 0 {
            self.col = self.col.saturating_add(self.partial_tab);
            self.partial_tab = 0;
        }
        while self.pos < self.content_end {
            match bytes[self.pos] {
                b' ' => {
                    self.pos += 1;
                    self.col = self.col.saturating_add(1);
                }
                b'\t' => {
                    self.col = tab_stop(self.col);
                    self.pos += 1;
                }
                _ => break,
            }
        }
    }

    /// Advances by `count` ASCII bytes (caller guarantees `partial_tab == 0` and ASCII).
    #[inline]
    pub(crate) fn advance_ascii(&mut self, count: usize) {
        self.pos += count;
        self.col = self.col.saturating_add(count);
    }

    #[inline]
    pub(crate) fn virtual_spaces(self) -> u8 {
        u8::try_from(self.partial_tab).unwrap_or(u8::MAX)
    }
}

/// Parsed opening code fence metadata (CommonMark §4.5).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FenceOpen<'a> {
    pub(crate) ch: u8,
    pub(crate) len: usize,
    pub(crate) indent: usize,
    pub(crate) info: &'a str,
}

/// Parsed list marker metadata (CommonMark §5.2).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListMarker {
    pub(crate) ordered: bool,
    pub(crate) start: u64,
    pub(crate) delimiter: u8,
    pub(crate) marker_start: usize,
    pub(crate) padding: usize,
    pub(crate) rest_blank: bool,
    pub(crate) next: Cursor,
}

/// Matches a blockquote marker (`0..=3` spaces, `>`, optional single space/tab column).
pub(crate) fn match_blockquote(bytes: &[u8], cursor: Cursor) -> Option<Cursor> {
    if cursor.indent(bytes) > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    if c.pos >= c.content_end || bytes[c.pos] != b'>' {
        return None;
    }
    c.advance_ascii(1);
    c.skip_spaces_up_to(bytes, 1);
    Some(c)
}

/// Matches a thematic break (`0..=3` spaces, 3+ identical `*`/`-`/`_` with optional spaces).
pub(crate) fn match_thematic_break(bytes: &[u8], cursor: Cursor) -> bool {
    if cursor.indent(bytes) > 3 {
        return false;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    if c.pos >= c.content_end {
        return false;
    }
    let ch = bytes[c.pos];
    if !matches!(ch, b'*' | b'-' | b'_') {
        return false;
    }
    let mut count = 0usize;
    for &b in &bytes[c.pos..c.content_end] {
        if b == ch {
            count += 1;
        } else if !is_space_or_tab(b) {
            return false;
        }
    }
    count >= 3
}

/// Matches an ATX heading (`0..=3` spaces, `1..=6` `#`, whitespace or EOL).
pub(crate) fn match_atx_heading(
    bytes: &[u8],
    cursor: Cursor,
    nl_end: usize,
) -> Option<(HeadingLevel, SpanLine, usize)> {
    if cursor.indent(bytes) > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    let hash_start = c.pos;
    let mut count = 0usize;
    while c.pos + count < c.content_end && bytes[c.pos + count] == b'#' {
        count += 1;
    }
    let level = HeadingLevel::from_count(count)?;
    c.advance_ascii(count);
    if c.pos < c.content_end && !is_space_or_tab(bytes[c.pos]) {
        return None;
    }
    let (start, mut end) = trim_span(bytes, c.pos, c.content_end);
    let mut tail = end;
    while tail > start && bytes[tail - 1] == b'#' {
        tail -= 1;
    }
    if tail < end && (tail == start || is_space_or_tab(bytes[tail - 1])) {
        end = tail;
        while end > start && is_space_or_tab(bytes[end - 1]) {
            end -= 1;
        }
    }
    Some((level, SpanLine { start, end, nl_end }, hash_start))
}

/// Matches a Setext heading underline (`0..=3` spaces, 1+ `=` or `-`, trailing whitespace).
pub(crate) fn match_setext_underline(bytes: &[u8], cursor: Cursor) -> Option<HeadingLevel> {
    if cursor.indent(bytes) > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    if c.pos >= c.content_end {
        return None;
    }
    let ch = bytes[c.pos];
    let level = match ch {
        b'=' => HeadingLevel::H1,
        b'-' => HeadingLevel::H2,
        _ => return None,
    };
    let mut i = c.pos;
    while i < c.content_end && bytes[i] == ch {
        i += 1;
    }
    if is_blank_slice(&bytes[i..c.content_end]) {
        Some(level)
    } else {
        None
    }
}

/// Matches an opening backtick or tilde code fence (CommonMark §4.5).
pub(crate) fn match_code_fence_open(src: &str, cursor: Cursor) -> Option<(FenceOpen<'_>, usize)> {
    let bytes = src.as_bytes();
    let indent = cursor.indent(bytes);
    if indent > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    let fence_start = c.pos;
    if c.pos >= c.content_end {
        return None;
    }
    let ch = bytes[c.pos];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let mut len = 0usize;
    while c.pos + len < c.content_end && bytes[c.pos + len] == ch {
        len += 1;
    }
    if len < 3 {
        return None;
    }
    let (info_s, info_e) = trim_span(bytes, c.pos + len, c.content_end);
    if ch == b'`' && bytes[info_s..info_e].contains(&b'`') {
        return None;
    }
    Some((
        FenceOpen {
            ch,
            len,
            indent,
            info: &src[info_s..info_e],
        },
        fence_start,
    ))
}

/// Matches a closing code fence matching `fence_char` and at least `fence_len` bytes.
pub(crate) fn match_code_fence_close(
    bytes: &[u8],
    cursor: Cursor,
    fence_char: u8,
    fence_len: usize,
) -> bool {
    if cursor.indent(bytes) > 3 {
        return false;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    let mut count = 0usize;
    while c.pos + count < c.content_end && bytes[c.pos + count] == fence_char {
        count += 1;
    }
    count >= fence_len && is_blank_slice(&bytes[c.pos + count..c.content_end])
}

/// Matches an unordered or ordered list marker (CommonMark §5.2).
///
/// Callers enforce paragraph-interruption rules using [`ListMarker::rest_blank`],
/// [`ListMarker::ordered`], and [`ListMarker::start`].
pub(crate) fn match_list_marker(bytes: &[u8], cursor: Cursor) -> Option<ListMarker> {
    let base_indent = cursor.indent(bytes);
    if base_indent > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    let marker_start = c.pos;
    if c.pos >= c.content_end {
        return None;
    }
    let (ordered, start, delimiter, marker_width) = match bytes[c.pos] {
        b @ (b'-' | b'+' | b'*') => {
            c.advance_ascii(1);
            (false, 0, b, 1)
        }
        b'0'..=b'9' => {
            let mut digits = 0usize;
            let mut value = 0u64;
            while c.pos + digits < c.content_end
                && digits < 9
                && bytes[c.pos + digits].is_ascii_digit()
            {
                value = value * 10 + u64::from(bytes[c.pos + digits] - b'0');
                digits += 1;
            }
            if digits == 0 || c.pos + digits >= c.content_end {
                return None;
            }
            let delim = bytes[c.pos + digits];
            if delim != b'.' && delim != b')' {
                return None;
            }
            c.advance_ascii(digits + 1);
            (true, value, delim, digits + 1)
        }
        _ => return None,
    };
    let rest_blank = c.is_blank(bytes);
    if !rest_blank && !is_space_or_tab(bytes[c.pos]) {
        return None;
    }
    let spaces = c.indent(bytes);
    let (padding, consume) = if rest_blank || spaces >= 5 {
        (base_indent + marker_width + 1, 1)
    } else {
        (base_indent + marker_width + spaces, spaces)
    };
    if !rest_blank {
        c.skip_spaces_up_to(bytes, consume);
    }
    Some(ListMarker {
        ordered,
        start,
        delimiter,
        marker_start,
        padding,
        rest_blank,
        next: c,
    })
}

/// Matches a footnote definition opener (`0..=3` spaces, `[^label]:`).
pub(crate) fn match_footnote_def(src: &str, cursor: Cursor) -> Option<(&str, usize, Cursor)> {
    let bytes = src.as_bytes();
    if cursor.indent(bytes) > 3 {
        return None;
    }
    let mut c = cursor;
    c.skip_all_spaces(bytes);
    let def_start = c.pos;
    if c.pos + 4 > c.content_end || bytes[c.pos] != b'[' || bytes[c.pos + 1] != b'^' {
        return None;
    }
    let label_start = c.pos + 2;
    let mut i = label_start;
    let mut chars = 0usize;
    while i < c.content_end {
        let b = bytes[i];
        if b == b']' {
            break;
        }
        if is_space_or_tab(b) || b == b'[' || b == b'^' {
            return None;
        }
        let ch = src[i..c.content_end].chars().next()?;
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return None;
        }
        i += ch.len_utf8();
    }
    if i == label_start || i + 1 >= c.content_end || bytes[i] != b']' || bytes[i + 1] != b':' {
        return None;
    }
    let label = &src[label_start..i];
    let after_colon = i + 2;
    // Advance by Unicode scalar count (`[`, `^`, label, `]`, `:`) rather than UTF-8 byte
    // length so a following tab snaps to the right 4-column stop (CommonMark §2.2).
    c.col = c.col.saturating_add(chars + 4);
    c.pos = after_colon;
    c.skip_spaces_up_to(bytes, 1);
    Some((label, def_start, c))
}
