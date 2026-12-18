//! Inline marks and paragraph blocks on a [`TextEdit`]: keeping them in step with the text,
//! toggling them, and list indentation.

use super::*;

mod block;
#[cfg(test)]
mod has_mark_tests;
mod normalize;

impl TextEdit {
    /// Synchronize `blocks`, `soft_breaks`, and `marks` with `self.text`.
    #[doc(hidden)]
    pub fn sync_invariants(&mut self) {
        self.anchor = Self::clamp_char_boundary(&self.text, self.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, self.focus);
        if self.secure {
            self.secondary.clear();
            self.marks.clear();
            self.blocks.clear();
            self.soft_breaks.clear();
            self.concealed.clear();
            self.replacements.clear();
            self.forget_display_maps();
            self.typing = Typing::Inherited;
            return;
        }
        self.canonicalize_display_transforms();
        if self.blocks.is_empty()
            && self.soft_breaks.is_empty()
            && self.marks.is_empty()
            && self.secondary.is_empty()
            && self.concealed.is_empty()
            && self.replacements.is_empty()
            && self.typing == Typing::Inherited
        {
            if self.blocks.has_cache() {
                let line_count = 1 + count_newlines(self.text.as_bytes());
                self.blocks.forget_cache_if_stale(line_count);
            }
            return;
        }
        let line_count = 1 + count_newlines(self.text.as_bytes());
        self.blocks.sync(line_count, self.allowed_blocks, &self.text);
        if !self.soft_breaks.is_empty() {
            let valid = |&idx: &u32| {
                let i = idx as usize;
                idx > 0
                    && i < line_count
                    && self.blocks.get(i) != Block::Rule
                    && self.blocks.get(i - 1) != Block::Rule
            };
            let canonical = self.soft_breaks.windows(2).all(|w| w[0] < w[1])
                && self.soft_breaks.iter().all(valid);
            if !canonical {
                let mut sb = self.soft_breaks.to_vec_cloned();
                rune_core::sort::sort_u32(&mut sb);
                sb.dedup();
                sb.retain(valid);
                self.soft_breaks.replace_if_changed(sb);
            }
        }
        self.normalize_marks();
        self.normalize_carets();
        let anchor_blk = if self.blocks.is_empty() {
            Block::Paragraph
        } else {
            self.blocks.get(self.line_of_byte(self.anchor))
        };
        if self.typing.at((self.anchor, self.focus)).is_none()
            || matches!(anchor_blk, Block::Code | Block::Rule)
        {
            self.typing = Typing::Inherited;
        } else if let Typing::Armed { marks, .. } = &mut self.typing {
            let bits = self.allowed_marks.unwrap_or(Self::DEFAULT_ALLOWED_MARKS);
            marks.retain(|m| bits & 1 << m.kind_order() != 0 && !(anchor_blk.is_heading() && *m == Mark::Bold));
        }
    }

    /// Marks inherited from the character before `pos` according to AppKit rules:
    /// typing inside (`m.start < pos < m.end`) or at the trailing edge (`m.start < pos == m.end`)
    /// of a mark inherits it; typing at the start of a mark (`pos == m.start`) does not extend it.
    pub(super) fn inherited_marks_at(&self, pos: usize) -> Vec<Mark> {
        if self.marks.is_empty() {
            return Vec::new();
        }
        let line_idx = self.line_of_byte(pos);
        if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule) || pos <= self.line_range(line_idx).start {
            return Vec::new();
        }
        let mut out = Vec::new();
        for m in &self.marks {
            if m.start < pos && pos <= m.end && !m.mark.is_pill() && !out.iter().any(|existing: &Mark| existing.same_kind(&m.mark)) {
                out.push(m.mark.clone());
            }
        }
        out
    }

    fn mark_matches(present: &Mark, query: &Mark) -> bool {
        match (present, query) {
            (Mark::Link(_), Mark::Link(u)) if u.is_empty() => true,
            (Mark::Color(_), Mark::Color(c)) if c.is_empty() => true,
            (Mark::Color(a), Mark::Color(b)) => a == b || html::normalize_hex(b).as_deref() == Some(a.as_str()),
            _ => present == query,
        }
    }

    fn selection_all_headings(&self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let (first, last) = self.selected_line_range();
        (first..=last).all(|i| self.blocks.get(i).is_heading())
    }

    /// Whether `start..end` (`start < end`) is covered by bold when the document contains at least
    /// one heading (headings are inherently bold, so every non-empty slice of a non-heading line
    /// within `start..end` must be covered by a normalized `Mark::Bold` range).
    ///
    /// Walks LF-delimited slices within `start..end` once while advancing monotonically across the
    /// sorted `SparseBlocks` runs and `self.marks` (sorted by `start`), avoiding `line_range`'s
    /// byte-zero rescan per line and returning early once any `Mark::Bold` reaches `end`.
    fn range_is_bold_with_headings(&self, start: usize, end: usize) -> bool {
        if !self.allows_mark(&Mark::Bold) {
            return false;
        }
        let bytes = self.text.as_bytes();
        let end = end.min(bytes.len());
        if start >= end {
            return false;
        }
        let marks = self.marks.as_slice();
        let mut mi = 0usize;
        let mut bold_end = 0usize;
        while mi < marks.len() && marks[mi].start <= start {
            let m = &marks[mi];
            if m.mark == Mark::Bold && m.end > bold_end {
                bold_end = m.end;
            }
            mi += 1;
        }
        if bold_end >= end {
            return true;
        }
        let runs = self.blocks.runs();
        let mut line_idx = self.line_of_byte(start);
        let mut ri = runs.partition_point(|r| (r.end as usize) <= line_idx);
        let mut cursor = start;
        while cursor < end {
            while ri < runs.len() && (runs[ri].end as usize) <= line_idx {
                ri += 1;
            }
            let is_heading = runs
                .get(ri)
                .is_some_and(|r| (r.start as usize) <= line_idx && r.block.is_heading());
            if !is_heading {
                while mi < marks.len() && marks[mi].start <= cursor {
                    let m = &marks[mi];
                    if m.mark == Mark::Bold && m.end > bold_end {
                        bold_end = m.end;
                    }
                    mi += 1;
                }
                if bold_end >= end {
                    return true;
                }
            }
            let nl = bytes[cursor..end]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(end, |rel| cursor + rel);
            if !is_heading && cursor < nl && bold_end < nl {
                return false;
            }
            cursor = nl.saturating_add(1);
            line_idx += 1;
        }
        true
    }

    /// Whether `mark` covers the entire byte range `start..end` (`start < end`).
    fn range_has_mark(&self, start: usize, end: usize, mark: &Mark) -> bool {
        if start >= end {
            return false;
        }
        if *mark == Mark::Bold && self.blocks.any(Block::is_heading) {
            return self.range_is_bold_with_headings(start, end);
        }
        // Because `normalize_marks` merges contiguous ranges of the same mark and sorts by `start`,
        // a mark covers the entire `start..end` iff a single `MarkRange` with
        // `m.start <= start && end <= m.end` exists (for `Link("")` or `Color("")`, a single range
        // of that kind covering `start..end`).
        self.marks
            .iter()
            .take_while(|m| m.start <= start)
            .any(|m| Self::mark_matches(&m.mark, mark) && end <= m.end)
    }

    /// Active inline marks at the caret (including pending typing style) or covering the whole
    /// selection, for driving a formatting bar's pressed state.
    ///
    /// [`Block::Heading`] lines report [`Mark::Bold`] as active (when the field allows bold) and
    /// toggling bold there is a no-op.
    pub fn active_marks(&self) -> Vec<Mark> {
        let (a, b) = self.range();
        if a == b {
            let line_idx = self.line_of_byte(a);
            let blk = self.blocks.get(line_idx);
            if matches!(blk, Block::Code | Block::Rule) {
                return Vec::new();
            }
            let heading_bold = blk.is_heading() && self.allows_mark(&Mark::Bold);
            if let Some(p) = self.typing.at((self.anchor, self.focus)) {
                if heading_bold && !p.contains(&Mark::Bold) {
                    let mut out = Vec::with_capacity(p.len() + 1);
                    out.push(Mark::Bold);
                    out.extend_from_slice(p);
                    return out;
                }
                return p.to_vec();
            }
            let mut out = self.inherited_marks_at(a);
            if heading_bold && !out.contains(&Mark::Bold) {
                out.push(Mark::Bold);
                out.rotate_right(1);
            }
            return out;
        }
        let has_heading_bold = self.allows_mark(&Mark::Bold)
            && self.blocks.any(Block::is_heading)
            && self.range_has_mark(a, b, &Mark::Bold);
        if self.marks.is_empty() && !has_heading_bold {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(4);
        if has_heading_bold {
            out.push(Mark::Bold);
        }
        for m in &self.marks {
            if m.start <= a && b <= m.end && !out.iter().any(|existing: &Mark| existing == &m.mark) {
                out.push(m.mark.clone());
            }
        }
        out
    }

    /// Whether `mark` is active at the caret or covers the whole selection.
    /// Passing `Mark::Link(String::new())` checks whether *any* link is active, and passing
    /// `Mark::Color(String::new())` checks whether *any* colour is active.
    pub fn has_mark(&self, mark: &Mark) -> bool {
        let (a, b) = self.range();
        if a == b {
            return self
                .active_marks()
                .iter()
                .any(|m| Self::mark_matches(m, mark));
        }
        self.range_has_mark(a, b, mark)
    }

    fn active_mark_str(&self, extract: fn(&Mark) -> Option<&str>) -> Option<&str> {
        let (a, b) = self.range();
        if a == b {
            let line_idx = self.line_of_byte(a);
            if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule) {
                return None;
            }
            if let Some(p) = self.typing.at((self.anchor, self.focus)) {
                return p.iter().find_map(extract);
            }
            if a <= self.line_range(line_idx).start {
                return None;
            }
            return self.marks.iter().find_map(|m| if m.start < a && a <= m.end { extract(&m.mark) } else { None });
        }
        self.marks.iter().find_map(|m| if m.start <= a && b <= m.end { extract(&m.mark) } else { None })
    }

    /// The URL of the active [`Mark::Link`] at the caret or covering the selection, if any.
    pub fn active_link(&self) -> Option<&str> {
        self.active_mark_str(Mark::link_url)
    }

    /// The normalized lowercase `#rrggbb` hex colour of the active [`Mark::Color`] at the caret
    /// (including pending typing style) or covering the whole selection, if any.
    ///
    /// ```
    /// use rune_edit::TextEdit;
    /// let mut e = TextEdit::new("hello").rich().allow_color(true);
    /// e.set_selection(0, 5);
    /// e.set_color(Some("#D93025"));
    /// assert_eq!(e.active_color(), Some("#d93025"));
    /// ```
    pub fn active_color(&self) -> Option<&str> {
        self.active_mark_str(Mark::color_hex)
    }

    fn edit_typing_style(&mut self, pos: usize, f: impl FnOnce(&mut Vec<Mark>)) {
        let blk = self.blocks.get(self.line_of_byte(pos));
        if matches!(blk, Block::Code | Block::Rule) {
            return;
        }
        let mut active = self.active_marks();
        f(&mut active);
        if blk.is_heading() {
            active.retain(|m| *m != Mark::Bold);
        }
        self.typing = Typing::Armed { at: (self.anchor, self.focus), marks: active };
    }

    fn prepare_mark(&mut self, mark: Mark, allow_empty_color: bool) -> Option<(Mark, usize, usize)> {
        if self.secure || !self.allows_mark(&mark) {
            return None;
        }
        let mark = match mark {
            Mark::Color(ref raw) if allow_empty_color && raw.is_empty() => mark,
            Mark::Color(raw) => Mark::Color(html::normalize_hex(&raw)?),
            other => other,
        };
        self.sync_invariants();
        if mark == Mark::Bold && self.selection_all_headings() {
            return None;
        }
        let (a, b) = self.range();
        Some((mark, a, b))
    }

    fn commit_mark_change(&mut self, mutate: impl FnOnce(&mut Self)) {
        self.break_history_group();
        let before = self.snapshot();
        mutate(self);
        self.typing = Typing::Inherited;
        self.normalize_marks();
        self.record_change(before, EditKind::Other);
    }

    /// Toggle `mark` on the selection, or in the pending typing style when the selection is empty.
    /// Inside a [`Block::Code`] paragraph, inline marks do not apply, nor does a mark the field
    /// doesn't [allow](Self::allow_marks).
    pub fn toggle_mark(&mut self, mark: Mark) {
        let Some((mark, a, b)) = self.prepare_mark(mark, true) else { return };
        let empty_color = matches!(mark, Mark::Color(ref c) if c.is_empty());
        if a == b {
            if !mark.is_pill() {
                self.edit_typing_style(a, |active| {
                    if let Some(pos) = active.iter().position(|m| m.same_kind(&mark)) {
                        if active[pos] == mark || matches!(mark, Mark::Link(ref u) if u.is_empty()) || empty_color {
                            active.remove(pos);
                        } else {
                            active[pos] = mark;
                        }
                    } else if !empty_color {
                        active.push(mark);
                    }
                });
            }
            return;
        }
        if self.range_has_mark(a, b, &mark) {
            self.remove_mark(&mark);
        } else if !empty_color {
            self.set_mark(mark);
        }
    }

    /// Apply `mark` to the current selection (or add it to pending typing style when empty).
    pub fn set_mark(&mut self, mark: Mark) {
        let Some((mark, a, b)) = self.prepare_mark(mark, false) else { return };
        if a == b {
            if !mark.is_pill() {
                self.edit_typing_style(a, |active| {
                    if let Some(pos) = active.iter().position(|m| m.same_kind(&mark)) {
                        active[pos] = mark;
                    } else {
                        active.push(mark);
                    }
                });
            }
            return;
        }
        self.commit_mark_change(|this| {
            if mark.is_pill() {
                this.marks.retain(|m| !m.mark.is_pill() || m.end <= a || m.start >= b);
            }
            this.marks.push(MarkRange { start: a, end: b, mark });
        });
    }

    /// Remove `mark` (matching by [`Mark::same_kind`]) from the current selection, or from pending
    /// typing style when the selection is empty.
    pub fn remove_mark(&mut self, mark: &Mark) {
        if self.secure {
            return;
        }
        self.sync_invariants();
        if *mark == Mark::Bold && self.selection_all_headings() {
            return;
        }
        let (a, b) = self.range();
        if a == b {
            self.edit_typing_style(a, |active| active.retain(|m| !m.same_kind(mark)));
            return;
        }
        self.commit_mark_change(|this| {
            let mut out = Vec::with_capacity(this.marks.len());
            for m in this.marks.iter() {
                if !m.mark.same_kind(mark) || m.end <= a || m.start >= b {
                    out.push(m.clone());
                } else if !m.mark.is_pill() {
                    // A pill goes whole: its label stays as plain text.
                    if m.start < a {
                        out.push(MarkRange { start: m.start, end: a, mark: m.mark.clone() });
                    }
                    if m.end > b {
                        out.push(MarkRange { start: b, end: m.end, mark: m.mark.clone() });
                    }
                }
            }
            this.marks.replace_if_changed(out);
        });
    }

    /// Apply or remove a [`Mark::Link`] on the selection (or pending style when empty).
    /// Passing `None` or `Some("")` removes any link on the selection.
    pub fn set_link(&mut self, url: Option<&str>) {
        match url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => self.set_mark(Mark::Link(u.to_owned())),
            None => self.remove_mark(&Mark::Link(String::new())),
        }
    }

    /// Apply or remove a [`Mark::Color`] on the selection (or pending typing style when empty).
    ///
    /// Accepts `#rgb` or `#rrggbb` in either case and stores lowercase `#rrggbb`. Passing `None`
    /// or an empty string removes any colour on the selection; any other invalid string is ignored.
    /// Does nothing unless the field allows [`Mark::Color`] (see [`allow_color`](Self::allow_color)
    /// and [`allow_marks`](Self::allow_marks)).
    ///
    /// ```
    /// use rune_edit::TextEdit;
    /// let mut e = TextEdit::new("hello").rich().allow_color(true);
    /// e.set_selection(0, 5);
    /// e.set_color(Some("#f00"));
    /// assert_eq!(e.active_color(), Some("#ff0000"));
    /// e.set_color(None);
    /// assert_eq!(e.active_color(), None);
    /// ```
    pub fn set_color(&mut self, color: Option<&str>) {
        match color.map(str::trim) {
            None | Some("") => self.remove_mark(&Mark::Color(String::new())),
            Some(raw) => {
                if let Some(hex) = html::normalize_hex(raw) {
                    self.set_mark(Mark::Color(hex));
                }
            }
        }
    }
}
