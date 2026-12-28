//! Plain and rich (HTML) paste on a [`TextEdit`].

use super::*;

impl TextEdit {
    pub fn paste(&mut self, s: &str) -> EditOutcome {
        self.normalize_hidden_selection();
        let s = self.sanitize(s);
        if !self.secondary.is_empty() && !self.secure {
            self.multi_paste(&s);
        } else {
            self.replace_with_origin(self.range(), &s, EditKind::Other, EditOrigin::User);
        }
        EditOutcome::default()
    }

    /// Paste rich HTML (`html`) with plain-text fallback (`plain`) into `self` at the current
    /// selection, recorded as a single undo step. Does not touch the OS clipboard. A plain field,
    /// or HTML with no marks or blocks this model keeps, pastes `plain` instead. Pills
    /// (`<span data-pill="id">`) paste as their plain labels: a field restores them only from
    /// its app's own copies, and an app's paste hook can with
    /// [`paste_html_with_pills`](Self::paste_html_with_pills).
    pub fn paste_html(&mut self, html_str: &str, plain: &str) -> EditOutcome {
        self.paste_rich(html_str, plain, false, None)
    }

    /// [`paste_html`](Self::paste_html), keeping the HTML's [`Mark::Pill`]s.
    pub fn paste_html_with_pills(&mut self, html_str: &str, plain: &str) -> EditOutcome {
        self.paste_rich(html_str, plain, true, None)
    }

    /// Like [`paste_html`](Self::paste_html), mapping each `<img src="..." alt="...">` element to
    /// a [`Mark::Pill`] via `import_image`. External `<span data-pill>` elements are still
    /// stripped; use [`paste_html_with`](Self::paste_html_with) with
    /// [`HtmlOptions::keep_pills(true)`](HtmlOptions::keep_pills) to keep both.
    #[inline]
    pub fn paste_html_with_images<F>(
        &mut self,
        html_str: &str,
        plain: &str,
        mut import_image: F,
    ) -> EditOutcome
    where
        F: FnMut(&str, Option<&str>) -> Option<HtmlPill>,
    {
        self.paste_rich(html_str, plain, false, Some(&mut import_image))
    }

    /// Like [`paste_html`](Self::paste_html), configured by [`HtmlOptions`] (`<span data-pill>`
    /// handling and `<img>` import).
    #[inline]
    pub fn paste_html_with<I, E>(
        &mut self,
        html_str: &str,
        plain: &str,
        mut options: HtmlOptions<I, E>,
    ) -> EditOutcome
    where
        I: FnMut(&str, Option<&str>) -> Option<HtmlPill>,
    {
        let keep_data_pills = options.keep_pills.unwrap_or(false);
        let import = options
            .import_image
            .as_mut()
            .map(|f| f as &mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>);
        self.paste_rich(html_str, plain, keep_data_pills, import)
    }

    fn paste_plain_fallback(&mut self, html_str: &str, plain: &str) -> EditOutcome {
        if !plain.is_empty() {
            return self.paste(plain);
        }
        let parsed = html::parse_html_with(html_str, false, None);
        self.paste(&parsed.text)
    }

    fn paste_rich(
        &mut self,
        html_str: &str,
        plain: &str,
        keep_data_pills: bool,
        import_image: Option<&mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>>,
    ) -> EditOutcome {
        // A field with a limit takes the plain text, cut to fit (`replace`).
        if self.secure || html_str.trim().is_empty() || self.active_budget(EditOrigin::User).is_some() {
            return self.paste(plain);
        }
        // Reject plain fields and code-block targets BEFORE calling `parse_html_with` so stateful
        // `import_image` callbacks only run when pills will actually be spliced into `self`.
        if !self.rich {
            return self.paste_plain_fallback(html_str, plain);
        }
        self.sync_invariants();
        // A code block takes the plain text, whose whitespace HTML would have collapsed.
        if !self.is_single_line() {
            let (a, _) = self.range();
            if !self.blocks.is_empty() && self.blocks.get(self.line_of_byte(a)) == Block::Code {
                return self.paste_plain_fallback(html_str, plain);
            }
        }
        let frag = html::parse_html_with(html_str, keep_data_pills, import_image).rich();
        // HTML with no formatting this field keeps (such as layout-only markup, or a code
        // editor's copy on a field that has not opted into colour) would collapse plain
        // whitespace for nothing.
        let mut frag = self.keep_allowed(frag);
        let has_rule = frag.blocks.contains(Block::Rule);
        let unformatted = frag.marks.is_empty() && frag.blocks.is_empty();
        if !plain.is_empty() && ((frag.text.is_empty() && !has_rule) || unformatted) {
            return self.paste(plain);
        }
        // Sources that omit `white-space: pre*` in `text/html` still carry exact spaces and tabs
        // in the paired `text/plain` payload; restore them when lines align token-for-token.
        restore_plain_hws(&mut frag, plain);
        // The paste replaces one range at the primary caret: extra carets would be left
        // pointing at text it never went into.
        self.clear_extra_carets();
        self.break_history_group();
        let (a, b) = self.range();
        let before = self.ranged(a, b, EditKind::Other);

        if self.is_single_line() {
            // Single-line field: strip line breaks from `frag.text` while keeping inline marks.
            // Offsets move only past dropped runs, so a paste with no marks or nothing dropped
            // maps them without a table.
            let mut clean = String::with_capacity(frag.text.len());
            let mut runs = 0;
            flatten_line(&frag.text, Some(&mut clean), |_, _| runs += 1);
            let runs = if runs == 0 || frag.marks.is_empty() {
                Vec::new()
            } else {
                flat_runs(&frag.text, runs)
            };
            self.apply_text_and_attr_replace((a, b), &clean, &[], None, false);
            self.marks.extend_from_iter(frag.marks.iter().filter_map(|m| {
                let s_idx = a + flat_offset(&frag.text, &runs, m.start);
                let e_idx = a + flat_offset(&frag.text, &runs, m.end);
                (s_idx < e_idx).then(|| MarkRange { start: s_idx, end: e_idx, mark: m.mark.clone() })
            }));
            self.typing = Typing::Inherited;
            self.normalize_marks();
            self.record_ranged_with_shifts(before, &clean, EditKind::Other, &[TransformShift { at: a, del: b - a, ins: clean.len() }]);
            return EditOutcome::default();
        }

        let mut shifts = Vec::with_capacity(3);
        if a < b {
            self.apply_text_and_attr_replace((a, b), "", &[], None, false);
            shifts.push(TransformShift { at: a, del: b - a, ins: 0 });
        }
        let ins_at = a;
        let line_idx = self.line_of_byte(ins_at);
        let line_range = self.line_range(line_idx);
        let line_was_empty = line_range.is_empty();
        let orig_block = self.blocks.get(line_idx);

        self.apply_text_and_attr_replace((ins_at, ins_at), &frag.text, &[], None, false);
        push_transform_shift(&mut shifts, TransformShift { at: ins_at, del: 0, ins: frag.text.len() });

        // Apply `frag.blocks` and `frag.soft_breaks`.
        let mut inserted = std::borrow::Cow::Borrowed(frag.text.as_str());
        let frag_lines = 1 + count_newlines(frag.text.as_bytes());
        let first_frag_blk = frag.blocks.get(0);
        if frag_lines == 1 {
            if first_frag_blk == Block::Rule && !line_was_empty {
                let (nl, rule_line, next_blk) = if ins_at == line_range.start {
                    ("\n", line_idx, orig_block)
                } else {
                    ("\n\n", line_idx + 1, Block::Paragraph)
                };
                self.apply_text_and_attr_replace((ins_at, ins_at), nl, &[], Some(next_blk), false);
                push_transform_shift(&mut shifts, TransformShift { at: ins_at, del: 0, ins: nl.len() });
                self.blocks.set(rule_line, Block::Rule);
                inserted = if frag.text.is_empty() {
                    std::borrow::Cow::Borrowed(nl)
                } else {
                    let mut combined = String::with_capacity(nl.len() + frag.text.len());
                    combined.push_str(nl);
                    combined.push_str(&frag.text);
                    std::borrow::Cow::Owned(combined)
                };
            } else if line_was_empty && orig_block == Block::Paragraph && first_frag_blk != Block::Paragraph {
                self.blocks.set(line_idx, first_frag_blk);
            }
        } else if frag_lines > 1 {
            if (line_was_empty || ins_at == line_range.start) && orig_block == Block::Paragraph {
                self.blocks.set(line_idx, first_frag_blk);
            }
            self.blocks.overlay_from(line_idx + 1, &frag.blocks, 1, frag_lines);
            self.soft_breaks.extend_from_iter(frag.soft_breaks.iter().filter_map(|&sb| {
                let target = line_idx + sb as usize;
                (target > 0).then_some(target as u32)
            }));
        }

        // Add `frag.marks` shifted by `ins_at`.
        self.marks.extend_from_iter(frag.marks.iter().map(|m| MarkRange {
            start: ins_at + m.start,
            end: ins_at + m.end,
            mark: m.mark.clone(),
        }));
        self.typing = Typing::Inherited;
        self.sync_invariants();
        self.record_ranged_with_shifts(before, &inserted, EditKind::Other, &shifts);
        EditOutcome::default()
    }
}

struct HwsEdit {
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

#[inline]
fn hws_char_len(bytes: &[u8]) -> usize {
    match bytes {
        [b' ' | b'\t', ..] => 1,
        // UTF-8 encoding of U+00A0 (NBSP).
        [0xc2, 0xa0, ..] => 2,
        _ => 0,
    }
}

fn scan_hws(s: &str, mut pos: usize) -> usize {
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        let n = hws_char_len(&bytes[pos..]);
        if n == 0 {
            break;
        }
        pos += n;
    }
    pos
}

fn scan_non_hws(s: &str, mut pos: usize) -> usize {
    let bytes = s.as_bytes();
    // `0x20`, `0x09`, and `0xc2` never occur as UTF-8 continuation bytes, so `pos` stays on a
    // scalar boundary.
    while pos < bytes.len() && hws_char_len(&bytes[pos..]) == 0 {
        pos += 1;
    }
    pos
}

fn should_restore_hws(frag_ws: &str, plain_ws: &str) -> bool {
    if frag_ws == plain_ws || plain_ws.is_empty() {
        return false;
    }
    if frag_ws.is_empty() || frag_ws == " " || frag_ws.contains('\u{00a0}') {
        return true;
    }
    // Keep tabs (such as HTML table cell separators) and longer `white-space: pre*` runs if
    // `plain` collapsed them.
    !(frag_ws.contains('\t') && !plain_ws.contains('\t'))
        && plain_ws.chars().count() >= frag_ws.chars().count()
}

fn next_plain_line(s: &str, pos: usize) -> (&str, Option<usize>) {
    let bytes = s.as_bytes();
    let mut i = pos;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return (&s[pos..i], Some(i + 1)),
            b'\r' => {
                let next = if bytes.get(i + 1) == Some(&b'\n') { i + 2 } else { i + 1 };
                return (&s[pos..i], Some(next));
            }
            _ => i += 1,
        }
    }
    (&s[pos..], None)
}

fn lines_align_hws(frag_line: &str, plain_line: &str) -> bool {
    let (mut fi, mut pi) = (0usize, 0usize);
    loop {
        fi = scan_hws(frag_line, fi);
        pi = scan_hws(plain_line, pi);
        let fe = scan_non_hws(frag_line, fi);
        let pe = scan_non_hws(plain_line, pi);
        if frag_line[fi..fe] != plain_line[pi..pe] {
            return false;
        }
        if fe == frag_line.len() && pe == plain_line.len() {
            return true;
        }
        if fe == fi {
            return false;
        }
        fi = fe;
        pi = pe;
    }
}

fn map_hws_offset(pos: usize, is_start: bool, edits: &[HwsEdit], new_text: &str) -> usize {
    let idx = edits.partition_point(|e| e.old_end < pos);
    if let Some(e) = edits.get(idx)
        && pos >= e.old_start
    {
        if e.old_start == e.old_end {
            // Pure insertion at line start or line end: keep marks and pills outside it.
            return if is_start { e.new_end } else { e.new_start };
        }
        if pos == e.old_start {
            return e.new_start;
        }
        if pos == e.old_end {
            return e.new_end;
        }
        let rel = (pos - e.old_start).min(e.new_end - e.new_start);
        return new_text.floor_char_boundary(e.new_start + rel);
    }
    if idx == 0 {
        pos
    } else {
        let prev = &edits[idx - 1];
        prev.new_end + (pos - prev.old_end)
    }
}

/// Restores horizontal whitespace (spaces and tabs) collapsed during HTML parsing from `plain`
/// on each non-code, non-rule line whose non-whitespace tokens match identically, remapping
/// `frag.marks` without altering line breaks, blocks, or soft breaks.
fn restore_plain_hws(frag: &mut TextEdit, plain: &str) {
    if plain.is_empty() || frag.text.is_empty() || frag.text == plain {
        return;
    }
    let frag_lines = 1 + count_newlines(frag.text.as_bytes());
    let mut plain_lines = 0usize;
    let mut last_plain_empty = false;
    let mut cursor = Some(0usize);
    while let Some(pos) = cursor {
        let (line, next) = next_plain_line(plain, pos);
        plain_lines += 1;
        last_plain_empty = line.is_empty();
        cursor = next;
        if plain_lines > frag_lines + 1 {
            return;
        }
    }
    let trailing_nl_ok = plain_lines == frag_lines + 1 && last_plain_empty && !frag.text.ends_with('\n');
    if plain_lines != frag_lines && !trailing_nl_ok {
        return;
    }

    let mut out = String::new();
    let mut edits: Vec<HwsEdit> = Vec::new();
    let mut copied_up_to = 0usize;
    let mut f_base = 0usize;
    let mut p_pos = 0usize;
    for (line_idx, frag_line) in frag.text.split('\n').enumerate() {
        let (plain_line, next_p) = next_plain_line(plain, p_pos);
        let blk = frag.blocks.get(line_idx);
        if blk != Block::Code
            && blk != Block::Rule
            && frag_line != plain_line
            && lines_align_hws(frag_line, plain_line)
        {
            let (mut fi, mut pi) = (0usize, 0usize);
            loop {
                let f_ws_end = scan_hws(frag_line, fi);
                let p_ws_end = scan_hws(plain_line, pi);
                let f_ws = &frag_line[fi..f_ws_end];
                let p_ws = &plain_line[pi..p_ws_end];
                if should_restore_hws(f_ws, p_ws) {
                    let old_start = f_base + fi;
                    let old_end = f_base + f_ws_end;
                    if edits.is_empty() {
                        out.reserve(frag.text.len().max(plain.len()));
                    }
                    out.push_str(&frag.text[copied_up_to..old_start]);
                    let new_start = out.len();
                    out.push_str(p_ws);
                    let new_end = out.len();
                    edits.push(HwsEdit { old_start, old_end, new_start, new_end });
                    copied_up_to = old_end;
                }
                let fe = scan_non_hws(frag_line, f_ws_end);
                let pe = scan_non_hws(plain_line, p_ws_end);
                if fe == frag_line.len() && pe == plain_line.len() {
                    break;
                }
                fi = fe;
                pi = pe;
            }
        }
        f_base += frag_line.len() + 1;
        let Some(np) = next_p else { break };
        p_pos = np;
    }

    if edits.is_empty() {
        return;
    }
    out.push_str(&frag.text[copied_up_to..]);
    if !frag.marks.is_empty() {
        let remapped: Vec<MarkRange> = frag
            .marks
            .iter()
            .filter_map(|m| {
                let start = map_hws_offset(m.start, true, &edits, &out);
                let end = map_hws_offset(m.end, false, &edits, &out);
                (start < end).then(|| MarkRange { start, end, mark: m.mark.clone() })
            })
            .collect();
        frag.marks = crate::SharedSlice::from_vec(remapped);
    }
    frag.text = out;
}
