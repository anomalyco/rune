//! Core text and attribute replacement engine, grapheme stepping, and input sanitization.

use super::*;

/// The previous grapheme boundary, so a caret or backspace takes a ZWJ emoji, flag or skin
/// tone whole.
#[doc(hidden)]
pub fn prev_char(s: &str, i: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    let prev = s[..i].grapheme_indices(true).next_back();
    prev.map_or(0, |(j, _)| j)
}

/// Where Backspace deletes back to from `i`, as Chromium's `BackspaceStateMachine` and native
/// fields do: one code point (a combining accent, a Thai or Indic vowel sign, the last jamo of
/// a decomposed syllable), so a typist fixes the last thing they typed without retyping the
/// cluster; but a CR LF and an emoji sequence (a variation selector, a skin tone, a keycap, a
/// flag's pair, a tag sequence, a ZWJ sequence of emoji) go whole.
pub fn prev_backspace(s: &str, i: usize) -> usize {
    let start = prev_char(s, i);
    let cluster = &s[start..i];
    let emoji = cluster.chars().any(|c| matches!(c as u32, 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F))
        || (cluster.contains('\u{200D}') && cluster.chars().any(rune_text::is_pictographic));
    if cluster == "\r\n" || emoji {
        return start;
    }
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

#[doc(hidden)]
pub fn next_char(s: &str, i: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    s[i..].graphemes(true).next().map_or(i, |g| i + g.len())
}

/// `\n` bytes in `s`. Counts into `u8` lanes so it vectorizes: `filter().count()` widens every
/// byte to `usize` and runs several times slower on a long field.
pub(crate) fn count_newlines(s: &[u8]) -> usize {
    let lane = |c: &[u8]| c.iter().fold(0u8, |n, &b| n + (b == b'\n') as u8) as usize;
    s.chunks(255).map(lane).sum()
}

/// Line breaks that Parley treats as hard breaks (`Whitespace::Newline`): HTML `<input>`'s LF
/// and CR plus Unicode LS (U+2028) and PS (U+2029).
pub(crate) fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Flattens a single-line field's rich paste: CR, U+2028 and U+2029 are dropped, and LF becomes
/// one ASCII space unless the output is empty or already ends in one (tabs and NBSP are not).
/// Pushes the output to `out` when given, calls `dropped(start, end)` once per maximal run of
/// dropped source bytes, and returns the output's byte length. A kept LF -> space is one byte for
/// one, so only dropped bytes move later offsets.
pub(crate) fn flatten_line(
    text: &str,
    mut out: Option<&mut String>,
    mut dropped: impl FnMut(usize, usize),
) -> usize {
    let (mut len, mut ends_space, mut run) = (0, false, None);
    for (i, ch) in text.char_indices() {
        let kept = if !is_line_break(ch) {
            ch
        } else if ch == '\n' && len != 0 && !ends_space {
            ' '
        } else {
            if run.is_none() {
                run = Some(i);
            }
            continue;
        };
        if let Some(start) = run.take() {
            dropped(start, i);
        }
        if let Some(out) = &mut out {
            out.push(kept);
        }
        len += kept.len_utf8();
        ends_space = kept == ' ';
    }
    if let Some(start) = run {
        dropped(start, text.len());
    }
    len
}

/// The `runs` dropped runs [`flatten_line`] reports for `text`, as `(end, bytes dropped up to
/// end)` for [`flat_offset`]. Runs are split by kept bytes, so there are at most
/// `(text.len() + 1) / 2` of 16 bytes each: never more than a dense per-byte `usize` table, and
/// one run for an all-CR paste.
pub(crate) fn flat_runs(text: &str, runs: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(runs);
    let mut total = 0;
    flatten_line(text, None, |start, end| {
        total += end - start;
        out.push((end, total));
    });
    out
}

/// Where source offset `at` of `text` lands in its [`flatten_line`] output, given its
/// [`flat_runs`] (empty when nothing was dropped). Past the end clamps to the end first; then an
/// offset inside a scalar maps to 0, a boundary inside or at the start of a dropped run maps to
/// the run's start, and any other boundary moves back by the bytes of every scalar dropped before
/// it.
pub(crate) fn flat_offset(text: &str, runs: &[(usize, usize)], at: usize) -> usize {
    let at = at.min(text.len());
    if !text.is_char_boundary(at) {
        return 0;
    }
    let k = runs.partition_point(|&(end, _)| end <= at);
    let before = if k == 0 { 0 } else { runs[k - 1].1 };
    let at = runs
        .get(k)
        .map_or(at, |&(end, total)| at.min(end - (total - before)));
    at - before
}
/// Sanitized input slice: borrows the caller's `&str` with zero allocation when no line-break
/// normalization is needed, or owns a volatile-wiped [`Wiped`] buffer otherwise.
pub(crate) enum Sanitized<'a> {
    Borrowed(&'a str),
    Owned(Wiped),
}

impl Sanitized<'_> {
    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(w) => w.as_str(),
        }
    }
}

impl std::ops::Deref for Sanitized<'_> {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl TextEdit {
    /// Text typed, pasted or committed into this field. Single-line fields strip only line breaks
    /// (`\n`, `\r`, U+2028, U+2029 — matching HTML `<input type=text>` / `<input type=password>`
    /// value sanitization plus Parley's hard-break separators) so tabs and other characters in
    /// pasted values and passwords stay intact; multi-line fields normalize CRLF (and lone CR in
    /// secure fields) to LF. Sized up front so no partial copy of a secret is left behind by a
    /// reallocation.
    pub(crate) fn sanitize(&self, s: &str) -> Wiped {
        match Self::sanitize_with(self.is_single_line(), self.secure, s) {
            Sanitized::Borrowed(b) => Wiped(b.to_owned()),
            Sanitized::Owned(w) => w,
        }
    }

    #[inline]
    pub(crate) fn sanitize_borrowed<'a>(&self, s: &'a str) -> Sanitized<'a> {
        Self::sanitize_with(self.is_single_line(), self.secure, s)
    }

    pub(crate) fn sanitize_with(single_line: bool, secure: bool, s: &str) -> Sanitized<'_> {
        if single_line {
            if !s.contains(is_line_break) {
                return Sanitized::Borrowed(s);
            }
            let mut out = Wiped(String::with_capacity(s.len()));
            out.extend(s.chars().filter(|&c| !is_line_break(c)));
            return Sanitized::Owned(out);
        }
        if !s.contains('\r') {
            return Sanitized::Borrowed(s);
        }
        let mut out = Wiped(String::with_capacity(s.len()));
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, chars.peek()) {
                ('\r', Some('\n')) => {}
                ('\r', _) if secure => out.push('\n'),
                _ => out.push(c),
            }
        }
        Sanitized::Owned(out)
    }

    /// Core replacement engine updating `text`, `marks`, `blocks`, and `soft_breaks` together.
    pub(crate) fn apply_text_and_attr_replace(
        &mut self,
        (a, b): (usize, usize),
        s: &str,
        inserted_marks: &[Mark],
        new_line_block: Option<Block>,
        mark_new_lines_soft: bool,
    ) {
        // Callers sync first; a second whole-text pass here would show on every keystroke.
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
        let del_len = b - a;
        let ins_len = s.len();
        if self.marks.is_empty()
            && inserted_marks.is_empty()
            && self.soft_breaks.is_empty()
            && !mark_new_lines_soft
            && new_line_block.is_none_or(|b| b == Block::Paragraph)
            && self.blocks.is_empty()
        {
            // Plain text: no per-line passes or block allocations on keystrokes.
            if self.blocks.has_cache()
                && (self.text.as_bytes()[a..b].contains(&b'\n') || s.as_bytes().contains(&b'\n'))
            {
                self.blocks.invalidate_cache();
            }
            self.splice_text((a, b), s);
            return;
        }
        let removed_lines = count_newlines(&self.text.as_bytes()[a..b]);
        let added_lines = count_newlines(s.as_bytes());
        if removed_lines > 0 || added_lines > 0 {
            let line_a = self.line_of_byte(a);
            let line_b = line_a + removed_lines;
            let takes_line_b = line_a < line_b && {
                let (range_a, range_b) = (self.line_range(line_a), self.line_range(line_b));
                range_a.is_empty() && a == range_a.start && b == range_b.start
            };
            // Determine the surviving line for `line_a` when `a..b` merges `line_a..=line_b`.
            let merged_line = if takes_line_b { line_b } else { line_a };
            let merged_block = self.blocks.get(merged_line);
            let next_line_blk = new_line_block.unwrap_or(match merged_block {
                Block::Code => Block::Code,
                _ => Block::Paragraph,
            });
            let blocks = &mut self.blocks;
            blocks.splice_lines(line_a, line_b, merged_block, added_lines, next_line_blk);

            if !self.soft_breaks.is_empty() || (mark_new_lines_soft && added_lines > 0) {
                let mut next_soft = Vec::with_capacity(
                    self.soft_breaks.len() + if mark_new_lines_soft { added_lines } else { 0 },
                );
                let soft = &self.soft_breaks;
                for &sb in soft {
                    let idx = sb as usize;
                    if idx < line_a {
                        next_soft.push(sb);
                    } else if idx > line_b {
                        // `idx > line_a + removed_lines`, so the shifted line stays above 0.
                        next_soft.push((idx - removed_lines + added_lines) as u32);
                    }
                }
                if line_a > 0 && soft.binary_search(&(merged_line as u32)).is_ok() {
                    next_soft.push(line_a as u32);
                }
                if mark_new_lines_soft {
                    next_soft.extend((1..=added_lines).map(|k| (line_a + k) as u32));
                }
                self.soft_breaks.replace_if_changed(next_soft);
            }
        }

        // Shift and split existing inline marks around `a..b`, preserving the shared slice when untouched.
        let has_inserted_marks = ins_len > 0 && inserted_marks.iter().any(|m| !m.is_pill());
        let untouched = |m: &MarkRange| m.end <= a || (del_len == ins_len && m.start >= b);
        let marks_untouched = !has_inserted_marks && self.marks.iter().all(untouched);
        if !marks_untouched {
            let mut updated_marks = Vec::with_capacity(self.marks.len() + inserted_marks.len());
            let shift = |x: usize| x - del_len + ins_len;
            for m in self.marks.iter() {
                let mark = || m.mark.clone();
                if m.end <= a {
                    updated_marks.push(m.clone());
                } else if m.start >= b {
                    updated_marks.push(MarkRange::new(shift(m.start)..shift(m.end), mark()));
                } else if m.mark.is_pill() {
                    // An edit that cuts into a pill leaves its remains as plain text.
                } else {
                    // `m` overlaps `a..b` (or touches inside it).
                    if m.start < a {
                        updated_marks.push(MarkRange::new(m.start..a, mark()));
                    }
                    if m.end > b {
                        updated_marks.push(MarkRange::new(a + ins_len..shift(m.end), mark()));
                    }
                }
            }
            if has_inserted_marks {
                // Typed or replacing text never becomes a pill.
                for im in inserted_marks.iter().filter(|m| !m.is_pill()) {
                    // Avoid wrapping a pure newline at the trailing edge of a mark unless inside the mark.
                    let inside = |m: &MarkRange| m.mark == *im && m.start >= a + ins_len;
                    if s == "\n" && !updated_marks.iter().any(inside) {
                        continue;
                    }
                    updated_marks.push(MarkRange::new(a..a + ins_len, im.clone()));
                }
            }
            self.marks.replace_if_changed(updated_marks);
        }
        self.splice_text((a, b), s);
        self.sync_invariants();
        self.mark_edited();
    }

    /// Replaces `a..b` with `s`, shifting display transforms and the history group, and puts the
    /// caret after the inserted text.
    fn splice_text(&mut self, (a, b): (usize, usize), s: &str) {
        if &self.text[a..b] != s {
            let prefix_aligned = a & !7;
            let h_prefix = secure::fx_hash_aligned_prefix(&self.text.as_bytes()[..prefix_aligned]);
            let prev_hash = secure::fx_hash_from_prefix(
                h_prefix,
                &self.text.as_bytes()[prefix_aligned..],
                self.text.len(),
            );
            self.text.replace_range(a..b, s);
            let new_hash = secure::fx_hash_from_prefix(
                h_prefix,
                &self.text.as_bytes()[prefix_aligned..],
                self.text.len(),
            );
            self.content_rev.bump_splice(prev_hash, new_hash, a, b - a, s.len(), self.text.len());
        }
        self.shift_display_transforms_for_replace(a, b, s.len());
        self.record_group_shift(a, b - a, s.len());
        self.anchor = a + s.len();
        self.focus = self.anchor;
        self.cancel_composition();
    }

    /// Marks inherited by non-empty text replacing byte range `a..b`.
    pub(crate) fn replacement_marks(&self, a: usize, b: usize) -> Vec<Mark> {
        if a >= b {
            return self.inherited_marks_at(a);
        }
        // Replacing a selection inherits marks that covered the first character of the selection.
        let code_or_rule = |line| matches!(self.blocks.get(line), Block::Code | Block::Rule);
        if self.marks.is_empty() || code_or_rule(self.line_of_byte(a)) {
            return Vec::new();
        }
        let covering = self.marks.iter().filter(|m| m.start <= a && a < m.end);
        covering.map(|m| m.mark.clone()).collect()
    }

    pub(crate) fn replace(&mut self, range: (usize, usize), s: &str, kind: EditKind) {
        self.replace_with_origin(range, s, kind, EditOrigin::User);
    }

    pub(crate) fn replace_with_origin(
        &mut self,
        (mut a, mut b): (usize, usize),
        s: &str,
        kind: EditKind,
        origin: EditOrigin,
    ) {
        if self.is_hidden_multiline() && self.is_pristine() {
            (a, b) = (0, self.text.len());
        }
        let inserting = !s.is_empty();
        let budget = self.active_budget(origin);
        let s = budget.map_or(s, |bgt| self.fit_with(bgt, a, b, s));
        // Full: a key or paste cut to nothing changes nothing (a selection stays, no undo step),
        // and one that adds nothing over no selection is no edit.
        if s.is_empty() && (inserting || a == b) && budget.is_some() {
            return;
        }
        if self.secure {
            // `concat` sizes the buffer up front, so no partial copy of a secret is reallocated.
            self.replace_text([&self.text[..a], s, &self.text[b..]].concat());
            self.anchor = a + s.len();
            self.focus = self.anchor;
            self.mark_edited();
            return;
        }
        self.sync_invariants();
        // Backspace or Delete next to a pill, or a selection into one, takes it whole.
        let (a, b) = self.cover_pills(a, b);
        if kind == EditKind::Other {
            self.break_history_group();
        }
        let cuts_pill = |m: &MarkRange| m.mark.is_pill() && m.start < b && a < m.end;
        if &self.text[a..b] == s
            && self.typing == Typing::Inherited
            && !self.marks.iter().any(cuts_pill)
        {
            self.anchor = a + s.len();
            self.focus = self.anchor;
            self.cancel_composition();
            self.mark_edited();
            return;
        }
        // Only the bytes this replaces: a keystroke in a long draft copies none of the rest.
        let before = self.ranged(a, b, kind);
        let inserted_marks: Vec<Mark> = if s.is_empty() {
            self.typing = Typing::Inherited;
            Vec::new()
        } else if let Some(p) = self.typing.take_at((self.anchor, self.focus)) {
            p
        } else {
            self.replacement_marks(a, b)
        };

        self.apply_text_and_attr_replace((a, b), s, &inserted_marks, None, false);
        self.record_ranged(before, s, kind);
    }
}
