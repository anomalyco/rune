//! Core text and attribute replacement engine, grapheme stepping, and input sanitization.

use super::*;

/// The previous grapheme boundary, so a caret or backspace takes a ZWJ emoji, flag or skin
/// tone whole.
#[doc(hidden)]
pub fn prev_char(s: &str, i: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    s[..i].grapheme_indices(true).next_back().map_or(0, |(j, _)| j)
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
    s.chunks(255).map(|c| c.iter().fold(0u8, |n, &b| n + (b == b'\n') as u8) as usize).sum()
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
impl TextEdit {
    /// Text typed, pasted or committed into this field. Single-line fields strip only line breaks
    /// (`\n`, `\r`, U+2028, U+2029 — matching HTML `<input type=text>` / `<input type=password>`
    /// value sanitization plus Parley's hard-break separators) so tabs and other characters in
    /// pasted values and passwords stay intact; multi-line fields normalize CRLF (and lone CR in
    /// secure fields) to LF. Sized up front so no partial copy of a secret is left behind by a
    /// reallocation.
    pub(crate) fn sanitize(&self, s: &str) -> Wiped {
        let mut out = Wiped(String::with_capacity(s.len()));
        if self.is_single_line() {
            if !s.contains(is_line_break) {
                out.push_str(s);
            } else {
                out.extend(s.chars().filter(|&c| !is_line_break(c)));
            }
        } else if self.secure {
            if !s.contains('\r') {
                out.push_str(s);
            } else {
                let mut chars = s.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\r' {
                        if chars.peek() != Some(&'\n') {
                            out.push('\n');
                        }
                    } else {
                        out.push(c);
                    }
                }
            }
        } else if !s.contains('\r') {
            // Most pastes: copied whole, not a character at a time.
            out.push_str(s);
        } else {
            let mut chars = s.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\r' && chars.peek() == Some(&'\n') { continue; }
                out.push(c);
            }
        }
        out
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
            self.text.replace_range(a..b, s);
            self.content_rev.bump();
            self.shift_display_transforms_for_replace(a, b, ins_len);
            self.record_group_shift(a, del_len, ins_len);
            self.anchor = a + ins_len;
            self.focus = self.anchor;
            self.cancel_composition();
            return;
        }
        let removed_lines = count_newlines(&self.text.as_bytes()[a..b]);
        let added_lines = count_newlines(s.as_bytes());
        if removed_lines > 0 || added_lines > 0 {
            let line_a = self.line_of_byte(a);
            let line_b = line_a + removed_lines;
            let takes_line_b = line_a < line_b && {
                let line_a_range = self.line_range(line_a);
                let line_b_range = self.line_range(line_b);
                line_a_range.is_empty() && a == line_a_range.start && b == line_b_range.start
            };
            // Determine the surviving block for `line_a` when `a..b` merges `line_a..=line_b`.
            let merged_block = if takes_line_b {
                self.blocks.get(line_b)
            } else {
                self.blocks.get(line_a)
            };
            let next_line_blk = new_line_block.unwrap_or(match merged_block {
                Block::Code => Block::Code,
                _ => Block::Paragraph,
            });
            self.blocks.splice_lines(line_a, line_b, merged_block, added_lines, next_line_blk);

            if !self.soft_breaks.is_empty() || (mark_new_lines_soft && added_lines > 0) {
                let merged_soft = if takes_line_b {
                    self.soft_breaks.binary_search(&(line_b as u32)).is_ok() && line_a > 0
                } else {
                    self.soft_breaks.binary_search(&(line_a as u32)).is_ok()
                };
                let mut next_soft = Vec::with_capacity(
                    self.soft_breaks.len() + if mark_new_lines_soft { added_lines } else { 0 },
                );
                for &sb in &self.soft_breaks {
                    let idx = sb as usize;
                    if idx < line_a {
                        next_soft.push(sb);
                    } else if idx > line_b {
                        let shifted = idx - removed_lines + added_lines;
                        if shifted > 0 {
                            next_soft.push(shifted as u32);
                        }
                    }
                }
                if merged_soft && line_a > 0 {
                    next_soft.push(line_a as u32);
                }
                if mark_new_lines_soft && added_lines > 0 {
                    for k in 1..=added_lines {
                        next_soft.push((line_a + k) as u32);
                    }
                }
                self.soft_breaks.replace_if_changed(next_soft);
            }
        }

        // Shift and split existing inline marks around `a..b`, preserving the shared slice when untouched.
        let has_inserted_marks = ins_len > 0 && inserted_marks.iter().any(|m| !m.is_pill());
        let marks_untouched = !has_inserted_marks
            && self
                .marks
                .iter()
                .all(|m| m.end <= a || (del_len == ins_len && m.start >= b));
        if !marks_untouched {
            let mut updated_marks = Vec::with_capacity(self.marks.len() + inserted_marks.len());
            for m in self.marks.iter() {
                if m.end <= a {
                    updated_marks.push(m.clone());
                } else if m.start >= b {
                    updated_marks.push(MarkRange {
                        start: m.start - del_len + ins_len,
                        end: m.end - del_len + ins_len,
                        mark: m.mark.clone(),
                    });
                } else if m.mark.is_pill() {
                    // An edit that cuts into a pill leaves its remains as plain text.
                } else {
                    // `m` overlaps `a..b` (or touches inside it).
                    if m.start < a {
                        updated_marks.push(MarkRange {
                            start: m.start,
                            end: a,
                            mark: m.mark.clone(),
                        });
                    }
                    if m.end > b {
                        updated_marks.push(MarkRange {
                            start: a + ins_len,
                            end: m.end - del_len + ins_len,
                            mark: m.mark.clone(),
                        });
                    }
                }
            }
            if has_inserted_marks {
                // Typed or replacing text never becomes a pill.
                for im in inserted_marks.iter().filter(|m| !m.is_pill()) {
                    // Avoid wrapping a pure newline at the trailing edge of a mark unless inside the mark.
                    if s == "\n" {
                        let was_inside =
                            updated_marks.iter().any(|m| m.mark == *im && m.start >= a + ins_len);
                        if !was_inside {
                            continue;
                        }
                    }
                    updated_marks.push(MarkRange {
                        start: a,
                        end: a + ins_len,
                        mark: im.clone(),
                    });
                }
            }
            self.marks.replace_if_changed(updated_marks);
        }
        self.text.replace_range(a..b, s);
        self.content_rev.bump();
        self.shift_display_transforms_for_replace(a, b, ins_len);
        self.record_group_shift(a, del_len, ins_len);
        self.anchor = a + ins_len;
        self.focus = self.anchor;
        self.cancel_composition();
        self.sync_invariants();
        self.mark_edited();
    }

    /// Marks inherited by non-empty text replacing byte range `a..b`.
    pub(crate) fn replacement_marks(&self, a: usize, b: usize) -> Vec<Mark> {
        if a < b {
            if self.marks.is_empty() {
                return Vec::new();
            }
            // Replacing a selection inherits marks that covered the first character of the selection.
            let line_idx = self.line_of_byte(a);
            if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule) {
                Vec::new()
            } else {
                self.marks
                    .iter()
                    .filter(|m| m.start <= a && a < m.end)
                    .map(|m| m.mark.clone())
                    .collect()
            }
        } else {
            self.inherited_marks_at(a)
        }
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
        let s = match budget {
            Some(bgt) => self.fit_with(bgt, a, b, s),
            None => s,
        };
        // Full: a key or paste cut to nothing changes nothing (a selection stays, no undo step),
        // and one that adds nothing over no selection is no edit.
        if s.is_empty() && (inserting || a == b) && budget.is_some() {
            return;
        }
        if self.secure {
            let mut next = String::with_capacity(self.text.len() - (b - a) + s.len());
            next.push_str(&self.text[..a]);
            next.push_str(s);
            next.push_str(&self.text[b..]);
            self.replace_text(next);
            self.anchor = a + s.len();
            self.focus = self.anchor;
            self.mark_edited();
            return;
        }
        self.sync_invariants();
        // Backspace or Delete next to a pill, or a selection into one, takes it whole.
        let (a, b) = self.cover_pills(a, b);
        if kind == EditKind::Other { self.break_history_group(); }
        if &self.text[a..b] == s
            && self.typing == Typing::Inherited
            && !self.marks.iter().any(|m| m.mark.is_pill() && m.start < b && a < m.end)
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
