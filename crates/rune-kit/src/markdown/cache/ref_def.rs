//! Lightweight CommonMark §4.7 link reference definition candidate scanner.
//!
//! Used by [`super::find_extend_cut`] and [`super::super::transform::parse_slice`] to avoid
//! disabling incremental streaming on `]:` inside fenced code blocks, indented code blocks, inline
//! code spans, or mid-line prose, while staying conservative enough never to miss a genuine link
//! reference definition (including multi-line labels, escaped `\]`, and definitions inside
//! blockquotes or lists).

#[derive(Clone, Copy)]
enum OpenContainer {
    Quote,
    /// Required leading column width (relative to the enclosing container) to remain inside this
    /// list item.
    List(usize),
}

#[derive(Clone, Copy)]
struct OpenFence {
    ch: u8,
    len: usize,
    /// `containers.len()` at which the fence opened; dropping below closes the fence.
    depth: usize,
}

#[derive(Clone, Copy)]
struct LineCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    col: usize,
    /// Virtual spaces remaining from a partially consumed tab stop (CommonMark §2.2).
    pad: usize,
}

impl<'a> LineCursor<'a> {
    #[inline]
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0, col: 0, pad: 0 }
    }

    #[inline]
    fn peek_spaces(&self) -> usize {
        let mut spaces = self.pad;
        let mut col = self.col + self.pad;
        let mut p = self.pos;
        while p < self.bytes.len() {
            match self.bytes[p] {
                b' ' => {
                    spaces += 1;
                    col += 1;
                    p += 1;
                }
                b'\t' => {
                    let step = 4 - (col % 4);
                    spaces += step;
                    col += step;
                    p += 1;
                }
                _ => break,
            }
        }
        spaces
    }

    #[inline]
    fn peek_is_blank(&self) -> bool {
        self.bytes[self.pos..].iter().all(|&b| matches!(b, b' ' | b'\t'))
    }

    #[inline]
    fn advance_spaces(&mut self, mut n: usize) {
        let from_pad = n.min(self.pad);
        self.pad -= from_pad;
        self.col += from_pad;
        n -= from_pad;
        while n > 0 && self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' => {
                    self.pos += 1;
                    self.col += 1;
                    n -= 1;
                }
                b'\t' => {
                    let step = 4 - (self.col % 4);
                    self.pos += 1;
                    if n >= step {
                        self.col += step;
                        n -= step;
                    } else {
                        self.col += n;
                        self.pad = step - n;
                        n = 0;
                    }
                }
                _ => break,
            }
        }
    }

    #[inline]
    fn rest(&self) -> &'a [u8] {
        debug_assert_eq!(self.pad, 0);
        &self.bytes[self.pos..]
    }
}

fn try_quote_marker(cur: &mut LineCursor<'_>) -> bool {
    let leading = cur.peek_spaces();
    if leading > 3 {
        return false;
    }
    let saved = *cur;
    cur.advance_spaces(leading);
    if cur.rest().first() != Some(&b'>') {
        *cur = saved;
        return false;
    }
    cur.pos += 1;
    cur.col += 1;
    // Optional single space after `>` (may consume one virtual column of a tab stop).
    if cur.peek_spaces() > 0 {
        cur.advance_spaces(1);
    }
    true
}

fn is_thematic_break(rest: &[u8]) -> bool {
    let Some(&ch @ (b'-' | b'*' | b'_')) = rest.first() else { return false };
    let mut count = 0usize;
    for &b in rest {
        if b == ch {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(rest: &[u8]) -> bool {
    let Some(&ch @ (b'=' | b'-')) = rest.first() else { return false };
    let len = rest.iter().take_while(|&&b| b == ch).count();
    rest[len..].iter().all(|&b| matches!(b, b' ' | b'\t'))
}

fn is_atx_heading(rest: &[u8]) -> bool {
    let hashes = rest.iter().take_while(|&&b| b == b'#').count();
    (1..=6).contains(&hashes) && matches!(rest.get(hashes), None | Some(b' ' | b'\t'))
}

fn try_opening_fence(rest: &[u8]) -> Option<(u8, usize)> {
    let &ch @ (b'`' | b'~') = rest.first()? else { return None };
    let len = rest.iter().take_while(|&&b| b == ch).count();
    if len < 3 {
        return None;
    }
    // CommonMark §4.5: the info string of a backtick code fence cannot contain backticks.
    if ch == b'`' && rest[len..].contains(&b'`') {
        return None;
    }
    Some((ch, len))
}

fn is_closing_fence(rest: &[u8], ch: u8, open_len: usize) -> bool {
    let len = rest.iter().take_while(|&&b| b == ch).count();
    len >= open_len && rest[len..].iter().all(|&b| matches!(b, b' ' | b'\t'))
}

fn try_list_marker(cur: &mut LineCursor<'_>, interrupting_para: bool) -> Option<usize> {
    let leading = cur.peek_spaces();
    if leading > 3 {
        return None;
    }
    let saved = *cur;
    cur.advance_spaces(leading);
    let rest = cur.rest();
    if is_thematic_break(rest) {
        *cur = saved;
        return None;
    }
    let Some(first) = rest.first().copied() else {
        *cur = saved;
        return None;
    };
    let marker_len = match first {
        b'-' | b'*' | b'+' => 1,
        b'0'..=b'9' => {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 9 || !matches!(rest.get(digits), Some(b'.' | b')')) {
                *cur = saved;
                return None;
            }
            // CommonMark §5.2: only an ordered list starting at 1 can interrupt a paragraph.
            let is_one = rest[digits - 1] == b'1' && rest[..digits - 1].iter().all(|&b| b == b'0');
            if interrupting_para && !is_one {
                *cur = saved;
                return None;
            }
            digits + 1
        }
        _ => {
            *cur = saved;
            return None;
        }
    };
    if !matches!(rest.get(marker_len), None | Some(b' ' | b'\t')) {
        *cur = saved;
        return None;
    }
    // CommonMark §5.2: an empty list item cannot interrupt a paragraph.
    let is_empty_item = rest[marker_len..].iter().all(|&b| matches!(b, b' ' | b'\t'));
    if interrupting_para && is_empty_item {
        *cur = saved;
        return None;
    }
    cur.pos += marker_len;
    cur.col += marker_len;
    let spaces_after = cur.peek_spaces();
    let consumed_after = if is_empty_item || spaces_after >= 5 {
        let c = spaces_after.min(1);
        cur.advance_spaces(c);
        1
    } else {
        cur.advance_spaces(spaces_after);
        spaces_after
    };
    Some(leading + marker_len + consumed_after)
}

#[derive(Clone, Copy)]
enum LabelStep {
    Matched,
    Open,
    Invalid,
}

fn scan_label_line(bytes: &[u8], has_content: &mut bool) -> LabelStep {
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                *has_content = true;
                // Only ASCII punctuation can be backslash-escaped (CommonMark §2.4).
                if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'[' => return LabelStep::Invalid,
            b']' => {
                return if *has_content && bytes.get(i + 1) == Some(&b':') {
                    LabelStep::Matched
                } else {
                    LabelStep::Invalid
                };
            }
            b => {
                if !matches!(b, b' ' | b'\t') {
                    *has_content = true;
                }
                i += 1;
            }
        }
    }
    LabelStep::Open
}

/// Conservative cap on open quote/list containers so adversarial lines like `1. 1. 1. ...` cannot
/// trigger quadratic indentation re-scans on subsequent lines; deeper input falls back to a full
/// parse.
const MAX_CONTAINER_DEPTH: usize = 64;

/// Returns `true` when `bytes` (starting at a top-level Markdown block line boundary) contains a
/// candidate CommonMark §4.7 link reference definition (`^[ ]{0,3}[...]:`, tracking blockquotes,
/// list-item indents, fenced and indented code blocks, multi-line labels, and backslash escapes).
pub(in crate::markdown) fn contains_ref_def(bytes: &[u8]) -> bool {
    if !bytes.windows(2).any(|w| w == b"]:") {
        return false;
    }

    let mut containers: Vec<OpenContainer> = Vec::new();
    let mut fence: Option<OpenFence> = None;
    // `Some(has_content)` while inside a candidate multi-line `[label` across lines.
    let mut open_label: Option<bool> = None;

    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let mut cur = LineCursor::new(line);

        let prev_len = containers.len();
        let mut matched = 0usize;
        while matched < prev_len {
            match containers[matched] {
                OpenContainer::Quote => {
                    if try_quote_marker(&mut cur) {
                        matched += 1;
                    } else {
                        break;
                    }
                }
                OpenContainer::List(req) => {
                    if cur.peek_is_blank() {
                        matched += 1;
                    } else if cur.peek_spaces() >= req {
                        cur.advance_spaces(req);
                        matched += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        if cur.peek_is_blank() {
            containers.truncate(matched);
            if fence.is_some_and(|f| f.depth > containers.len()) {
                fence = None;
            }
            open_label = None;
            continue;
        }

        if let Some(f) = fence {
            if matched >= f.depth {
                let leading = cur.peek_spaces();
                if leading <= 3 {
                    cur.advance_spaces(leading);
                    if is_closing_fence(cur.rest(), f.ch, f.len) {
                        fence = None;
                    }
                }
                continue;
            }
            fence = None;
        }

        containers.truncate(matched);
        let mut opened_container = false;
        loop {
            let next = if try_quote_marker(&mut cur) {
                OpenContainer::Quote
            } else if let Some(req) = try_list_marker(&mut cur, open_label.is_some() && !opened_container) {
                OpenContainer::List(req)
            } else {
                break;
            };
            if containers.len() >= MAX_CONTAINER_DEPTH {
                return true;
            }
            containers.push(next);
            opened_container = true;
        }
        if opened_container {
            open_label = None;
        }

        if cur.peek_is_blank() {
            open_label = None;
            continue;
        }

        let leading = cur.peek_spaces();
        if leading <= 3 {
            cur.advance_spaces(leading);
            let rest = cur.rest();
            if let Some((ch, len)) = try_opening_fence(rest) {
                fence = Some(OpenFence { ch, len, depth: containers.len() });
                open_label = None;
                continue;
            }
            if is_thematic_break(rest)
                || is_atx_heading(rest)
                || (open_label.is_some() && matched == prev_len && is_setext_underline(rest))
            {
                open_label = None;
                continue;
            }
            if let Some(mut has_content) = open_label.take() {
                match scan_label_line(rest, &mut has_content) {
                    LabelStep::Matched => return true,
                    LabelStep::Open => {
                        open_label = Some(has_content);
                        continue;
                    }
                    LabelStep::Invalid => {}
                }
            }
            if let Some(after_bracket) = rest.strip_prefix(b"[") {
                let mut has_content = false;
                match scan_label_line(after_bracket, &mut has_content) {
                    LabelStep::Matched => return true,
                    LabelStep::Open => open_label = Some(has_content),
                    LabelStep::Invalid => {}
                }
            }
        } else if let Some(mut has_content) = open_label.take() {
            // Indented code blocks cannot interrupt a paragraph (CommonMark §4.4), so 4+ leading
            // spaces continue an open multi-line link label.
            cur.advance_spaces(leading);
            match scan_label_line(cur.rest(), &mut has_content) {
                LabelStep::Matched => return true,
                LabelStep::Open => open_label = Some(has_content),
                LabelStep::Invalid => {}
            }
        }
    }

    false
}

#[cfg(test)]
#[path = "ref_def_tests.rs"]
mod tests;
