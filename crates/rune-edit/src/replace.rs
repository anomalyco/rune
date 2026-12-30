//! Core text and attribute replacement engine, grapheme stepping, and input sanitization.

use super::*;

/// The previous grapheme boundary, so a caret or backspace takes a ZWJ emoji, flag or skin
/// tone whole.
#[doc(hidden)]
pub fn prev_char(s: &str, i: usize) -> usize {
    rune_text_types::segmenter::prev_grapheme_boundary(s, i)
}

/// Where Backspace deletes back to from `i`, as Chromium's `BackspaceStateMachine` and native
/// fields do: one code point (a combining accent, a Thai or Indic vowel sign, the last jamo of
/// a decomposed syllable), so a typist fixes the last thing they typed without retyping the
/// cluster; but a CR LF and an emoji sequence (a variation selector, a skin tone, a keycap, a
/// flag's pair, a tag sequence, a ZWJ sequence of emoji) go whole.
pub fn prev_backspace(s: &str, i: usize) -> usize {
    let i = s.floor_char_boundary(i.min(s.len()));
    let b = s.as_bytes();
    if i == 0 {
        return 0;
    }
    // O(1) ASCII fast path: no extended grapheme cluster that deletes as a unit (CRLF or emoji
    // sequence) ends on an ASCII byte other than `\r\n`, and `Prepend` + ASCII clusters still
    // delete only the final scalar (`i - 1`).
    if b[i - 1] < 0x80 && !(b[i - 1] == b'\n' && i >= 2 && b[i - 2] == b'\r') {
        return i - 1;
    }
    let start = prev_char(s, i);
    let cluster = &s[start..i];
    let emoji = cluster.chars().any(|c| matches!(c as u32, 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F))
        || (cluster.contains('\u{200D}') && cluster.chars().any(rune_text_types::is_pictographic));
    if cluster == "\r\n" || emoji {
        return start;
    }
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

#[doc(hidden)]
pub fn next_char(s: &str, i: usize) -> usize {
    rune_text_types::segmenter::next_grapheme_boundary(s, i)
}

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const UTF8_LINE_SEP_LEAD: u8 = 0xE2;

/// Sets bit 7 of each lane iff it equals `needle` (carry-free for all `needle: u8`, incl. `0xE2`).
#[inline]
const fn eq_byte_mask(w: u64, needle: u8) -> u64 {
    let x = w ^ ((needle as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn swar_find(bytes: &[u8], word_mask: impl Fn(u64) -> u64, byte_pred: impl Fn(u8) -> bool) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 { return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize); }
    }
    tail.iter().position(|&b| byte_pred(b)).map(|lane| chunks.len() * 8 + lane)
}

#[inline]
fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    swar_find(bytes, |w| eq_byte_mask(w, needle), |b| b == needle)
}

#[inline]
fn find_line_break_candidate(bytes: &[u8]) -> Option<usize> {
    swar_find(
        bytes,
        |w| eq_byte_mask(w, b'\n') | eq_byte_mask(w, b'\r') | eq_byte_mask(w, UTF8_LINE_SEP_LEAD),
        |b| b == b'\n' || b == b'\r' || b == UTF8_LINE_SEP_LEAD,
    )
}

/// Returns `(offset, byte_len)` of the first `\n`, `\r`, U+2028, or U+2029 in valid UTF-8 `bytes`.
#[inline]
fn find_line_break(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while let Some(rel) = find_line_break_candidate(&bytes[i..]) {
        let hit = i + rel;
        if bytes[hit] != UTF8_LINE_SEP_LEAD { return Some((hit, 1)); }
        if matches!(bytes.get(hit + 1..hit + 3), Some([0x80, 0xA8 | 0xA9])) { return Some((hit, 3)); }
        // `0xE2` starts a 3-byte UTF-8 scalar whose two `0x80..=0xBF` continuations cannot break.
        i = (hit + 3).min(bytes.len());
    }
    None
}

/// `\n` bytes in `s`, counted via carry-free SWAR and flushed every 255 words (`2,040` bytes)
/// through `u16` lanes so the 8-lane sum (up to `2,040`) cannot overflow a single byte lane.
#[inline]
pub(crate) fn count_newlines(s: &[u8]) -> usize {
    let (chunks, tail) = s.as_chunks::<8>();
    let mut total = 0usize;
    for block in chunks.chunks(255) {
        let mut acc = 0u64;
        for &chunk in block {
            acc += eq_byte_mask(u64::from_le_bytes(chunk), b'\n') >> 7;
        }
        let wide = (acc & 0x00ff_00ff_00ff_00ff) + ((acc >> 8) & 0x00ff_00ff_00ff_00ff);
        total += (wide.wrapping_mul(0x0001_0001_0001_0001) >> 48) as usize;
    }
    total + tail.iter().filter(|&&b| b == b'\n').count()
}

/// Line breaks that Parley treats as hard breaks (`Whitespace::Newline`): HTML `<input>`'s LF
/// and CR plus Unicode LS (U+2028) and PS (U+2029).
#[cfg(test)] pub(crate) fn is_line_break(c: char) -> bool { matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') }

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
    let bytes = text.as_bytes();
    let (mut i, mut len, mut ends_space, mut run) = (0, 0, false, None);
    while i < bytes.len() {
        let (run_end, next_break) = find_line_break(&bytes[i..])
            .map_or((bytes.len(), None), |(rel, step)| (i + rel, Some(step)));
        if run_end > i {
            if let Some(start) = run.take() { dropped(start, i); }
            if let Some(out) = &mut out { out.push_str(&text[i..run_end]); }
            len += run_end - i;
            // UTF-8 continuations are `>= 0x80`, so `0x20` terminates a slice iff the last char is `' '`.
            ends_space = bytes[run_end - 1] == b' ';
            i = run_end;
        }
        let Some(step) = next_break else { break; };
        if bytes[i] == b'\n' && len != 0 && !ends_space {
            if let Some(start) = run.take() { dropped(start, i); }
            if let Some(out) = &mut out { out.push(' '); }
            len += 1;
            ends_space = true;
        } else if run.is_none() {
            run = Some(i);
        }
        i += step;
    }
    if let Some(start) = run { dropped(start, text.len()); }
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
    /// Text typed, pasted or committed into this field. Single-line non-secure fields drop leading
    /// and trailing line breaks (`\n`, `\r`, U+2028, U+2029) and collapse each interior run of
    /// line breaks into one ASCII space unless either side is already `' '`, keeping tabs and
    /// other characters intact; single-line secure fields strip line breaks without inserting
    /// spaces so pasted passwords stay exact. Multi-line fields normalize CRLF (and lone CR in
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
        let bytes = s.as_bytes();
        if single_line {
            let Some((mut hit, mut step)) = find_line_break(bytes) else {
                return Sanitized::Borrowed(s);
            };
            let mut out = Wiped(String::with_capacity(s.len()));
            let mut seg_start = 0;
            let mut pending_space = false;
            let push_seg = |out: &mut String, seg: &str, pending_space: &mut bool| {
                if seg.is_empty() {
                    return;
                }
                // UTF-8 continuations are `>= 0x80`, so `b' '` matches iff the scalar is `' '`.
                if *pending_space
                    && out.as_bytes().last() != Some(&b' ')
                    && seg.as_bytes()[0] != b' '
                {
                    out.push(' ');
                }
                *pending_space = false;
                out.push_str(seg);
            };
            loop {
                push_seg(&mut out.0, &s[seg_start..hit], &mut pending_space);
                if !secure && !out.0.is_empty() {
                    pending_space = true;
                }
                seg_start = hit + step;
                let Some((rel, next_step)) = find_line_break(&bytes[seg_start..]) else { break; };
                (hit, step) = (seg_start + rel, next_step);
            }
            push_seg(&mut out.0, &s[seg_start..], &mut pending_space);
            return Sanitized::Owned(out);
        }
        let Some(mut cr) = find_byte(bytes, b'\r') else {
            return Sanitized::Borrowed(s);
        };
        let mut out = Wiped(String::with_capacity(s.len()));
        let mut seg_start = 0;
        loop {
            let is_crlf = matches!(bytes.get(cr + 1), Some(b'\n'));
            if is_crlf || secure {
                out.0.push_str(&s[seg_start..cr]);
                if !is_crlf { out.0.push('\n'); }
                seg_start = cr + 1;
            }
            let Some(rel) = find_byte(&bytes[cr + 1..], b'\r') else { break; };
            cr += 1 + rel;
        }
        out.0.push_str(&s[seg_start..]);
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
        self.affinity = Affinity::Downstream;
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
            self.mark_edited();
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
        if &self.text[a..b] != s && !self.try_splice_in_burst(a, b, s) {
            let (prev_hash, new_hash) =
                fx_hash_splice_pair(self.text.as_bytes(), a, b, s.as_bytes());
            secure::note_splice_fingerprint_pair();
            if let Some(new_len) = (self.text.len() - (b - a)).checked_add(s.len()) {
                self.reserve_for_text_len(new_len);
            }
            self.text.replace_range(a..b, s);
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

/// Computes `(hash(bytes), hash(bytes[..a] ++ s ++ bytes[b..]))` in one shared-prefix pass by
/// cloning the streaming 4-lane `XXH64` state at `a`, while still hashing live bytes (detecting
/// out-of-band writes to `pub TextEdit.text`). Bit-for-bit identical to independent
/// [`secure::fx_hash_bytes`] calls.
#[inline]
pub(crate) fn fx_hash_splice_pair(bytes: &[u8], a: usize, b: usize, s: &[u8]) -> (u64, u64) {
    let mut h_old = secure::TextHasher::new();
    h_old.update(&bytes[..a]);
    let mut h_new = h_old;
    h_old.update(&bytes[a..]);
    h_new.update(s);
    h_new.update(&bytes[b..]);
    (h_old.finish(), h_new.finish())
}

#[cfg(test)]
mod fast_path_tests {
    use super::*;

    fn slow_prev_backspace(s: &str, i: usize) -> usize {
        let start = prev_char(s, i);
        let cluster = &s[start..i];
        let emoji = cluster.chars().any(|c| matches!(c as u32, 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F))
            || (cluster.contains('\u{200D}') && cluster.chars().any(rune_text_types::is_pictographic));
        if cluster == "\r\n" || emoji {
            return start;
        }
        s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
    }

    #[test]
    fn ascii_prev_backspace_fast_path_matches_icu_grapheme_reference() {
        // Exhaustively test every ASCII byte (0x00..=0x7F) after plain, CR, LF, Prepend (U+0600),
        // combining mark, ZWJ, and emoji prefixes.
        let prefixes = [
            "",
            "x",
            "\r",
            "\n",
            "\r\n",
            "\u{0600}",
            "\u{0600}\u{0601}",
            "e\u{0301}",
            "\u{200D}",
            "👍",
            "👍🏽",
            "🇺🇸",
            "1\u{FE0F}\u{20E3}",
            "👨‍👩‍👧‍👦",
            "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
            "\u{1100}\u{1161}\u{11A8}",
            "क्ष",
        ];
        for pre in prefixes {
            for b in 0u8..=0x7F {
                let mut s = String::from(pre);
                s.push(b as char);
                let end = s.len();
                assert_eq!(
                    prev_backspace(&s, end),
                    slow_prev_backspace(&s, end),
                    "mismatch for prefix={pre:?} ascii=0x{b:02X}"
                );
            }
        }
        // Also verify every char boundary of rich multi-script / emoji / CRLF strings.
        let samples = [
            "",
            "\r\n",
            "a\r\nb\nc\r",
            "hello\u{0600}world",
            "e\u{0301} 👍🏽 🇺🇸 1\u{FE0F}\u{20E3} 👨‍👩‍👧‍👦 🏴\u{E0067}\u{E0062}\u{E007F} \u{1100}\u{1161}\u{11A8} क्ष",
        ];
        for s in samples {
            for (i, _) in s.char_indices().chain(std::iter::once((s.len(), '\0'))) {
                assert_eq!(
                    prev_backspace(s, i),
                    slow_prev_backspace(s, i),
                    "boundary mismatch at {i} in {s:?}"
                );
            }
        }
    }

    #[test]
    fn fx_hash_splice_pair_matches_independent_full_hashes_across_all_alignments() {
        let base: Vec<u8> = (0u8..128)
            .map(|i| i.wrapping_mul(37).wrapping_add(11))
            .collect();
        let rep: Vec<u8> = (0u8..33)
            .map(|i| i.wrapping_mul(53).wrapping_add(7))
            .collect();
        for &len in &[
            0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 96, 128,
        ] {
            let src = &base[..len];
            let expected_old = secure::fx_hash_bytes(src);
            for a in (0..=len).step_by(if len > 40 { 7 } else { 1 }) {
                for b in [
                    a,
                    (a + 1).min(len),
                    (a + 7).min(len),
                    (a + 8).min(len),
                    (a + 31).min(len),
                    (a + 32).min(len),
                    len,
                ] {
                    for &rlen in &[0usize, 1, 3, 7, 8, 9, 16, 25, 31, 32, 33] {
                        let s = &rep[..rlen];
                        let mut spliced = Vec::with_capacity(len - (b - a) + rlen);
                        spliced.extend_from_slice(&src[..a]);
                        spliced.extend_from_slice(s);
                        spliced.extend_from_slice(&src[b..]);
                        let expected_new = secure::fx_hash_bytes(&spliced);
                        let (got_old, got_new) = fx_hash_splice_pair(src, a, b, s);
                        assert_eq!(
                            (got_old, got_new),
                            (expected_old, expected_new),
                            "mismatch len={len} a={a} b={b} rlen={rlen}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn splice_text_hashes_live_bytes_after_certified_same_length_direct_overwrite() {
        let mut edit = TextEdit::new("abc");
        let certified = edit.certify_text_hash();
        assert_eq!(certified, TextEdit::hash_bytes(b"abc"));
        assert_eq!(edit.certified_text_hash(), Some(certified));

        // Out-of-band same-length overwrite to `pub TextEdit.text` must not reuse `certified`.
        edit.text = String::from("xyz");
        edit.set_caret(3);
        edit.insert("!");
        let le = edit.last_edit().expect("last_edit after insert");
        assert_eq!(le.prev_hash, TextEdit::hash_bytes(b"xyz"));
        assert_eq!(le.new_hash, TextEdit::hash_bytes(b"xyz!"));
    }
}
#[cfg(test)] #[path = "replace_fast_tests.rs"] mod replace_fast_tests;
