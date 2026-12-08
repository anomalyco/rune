//! Inline marks and paragraph blocks on a [`TextEdit`]: keeping them in step with the text,
//! toggling them, and list indentation.

use super::*;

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
            self.plain_map.forget();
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
                sb.sort_unstable();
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

    fn marks_are_canonical(&self, bits: u16, has_strip: bool) -> bool {
        let (marks, bytes, len) = (self.marks.as_slice(), self.text.as_bytes(), self.text.len());
        let (mut last_kind, mut prev_key) = ([None::<usize>; 8], None);
        for (i, m) in marks.iter().enumerate() {
            let k = m.mark.kind_order();
            if bits & (1 << k) == 0 || m.start >= m.end || m.end > len
                || !self.text.is_char_boundary(m.start) || !self.text.is_char_boundary(m.end)
            {
                return false;
            }
            if let Mark::Color(h) = &m.mark
                && (h.len() != 7 || !h.starts_with('#') || !h.as_bytes()[1..].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            {
                return false;
            }
            if matches!(m.mark, Mark::Pill(_)) && bytes[m.start..m.end].contains(&b'\n') {
                return false;
            }
            let key = (m.start, m.end, k);
            if prev_key.is_some_and(|pk| pk > key) { return false; }
            prev_key = Some(key);
            if let Some(prev) = last_kind[k as usize].map(|pi| &marks[pi]) {
                let ok = match k {
                    6 => prev.end <= m.start,
                    5 | 7 => prev.end < m.start || (prev.end == m.start && prev.mark != m.mark),
                    _ => prev.end < m.start,
                };
                if !ok { return false; }
            }
            last_kind[k as usize] = Some(i);
        }
        if has_strip && !marks.is_empty() {
            let runs = self.blocks.runs();
            let stop_line = runs.last().map_or(0, |r| r.end as usize);
            let (mut mi, mut max_any, mut max_bold, mut ri) = (0usize, 0usize, 0usize, 0usize);
            let mut line_bad = |idx: usize, ls: usize, le: usize| -> bool {
                while mi < marks.len() && marks[mi].start < le {
                    let m = &marks[mi];
                    max_any = max_any.max(m.end);
                    if m.mark == Mark::Bold { max_bold = max_bold.max(m.end); }
                    mi += 1;
                }
                while ri < runs.len() && (runs[ri].end as usize) <= idx { ri += 1; }
                let blk = runs.get(ri).filter(|r| (r.start as usize) <= idx).map_or(Block::Paragraph, |r| r.block);
                (matches!(blk, Block::Code | Block::Rule) && max_any > ls)
                    || (blk.is_heading() && max_bold > ls)
            };
            let (mut ls, mut idx) = (0, 0);
            for (i, &b) in bytes.iter().enumerate() {
                if b == b'\n' {
                    if line_bad(idx, ls, i + 1) { return false; }
                    (ls, idx) = (i + 1, idx + 1);
                    if idx >= stop_line { return true; }
                }
            }
            if idx < stop_line && line_bad(idx, ls, len) { return false; }
        }
        true
    }

    pub(super) fn normalize_marks(&mut self) {
        if self.marks.is_empty() {
            return;
        }
        let bits = self.effective_allowed_marks();
        let has_strip = self.blocks.any(|b| matches!(b, Block::Code | Block::Rule | Block::Heading(_)));
        if self.marks_are_canonical(bits, has_strip) {
            return;
        }
        let len = self.text.len();
        let mut work: Vec<MarkRange> = self
            .marks
            .iter()
            .filter(|m| bits & 1 << m.mark.kind_order() != 0)
            .filter_map(|m| {
                let start = Self::clamp_char_boundary(&self.text, m.start);
                let end = Self::clamp_char_boundary(&self.text, m.end);
                (start < end && end <= len).then(|| MarkRange { start, end, mark: m.mark.clone() })
            })
            .collect();
        if work.is_empty() {
            self.marks.clear();
            return;
        }

        // Strip all inline marks from `Block::Code` and `Block::Rule` lines, and strip redundant
        // `Mark::Bold` from `Block::Heading` lines (headings are inherently bold).
        if has_strip {
            let mut line_start = 0;
            let mut idx = 0;
            let mut strip_all: Vec<Range<usize>> = Vec::new();
            let mut strip_bold: Vec<Range<usize>> = Vec::new();
            let push_line = |blk: Block, range: Range<usize>, all: &mut Vec<Range<usize>>, bold: &mut Vec<Range<usize>>| {
                if matches!(blk, Block::Code | Block::Rule) {
                    all.push(range.clone());
                    bold.push(range);
                } else if blk.is_heading() {
                    bold.push(range);
                }
            };
            for (i, b) in self.text.bytes().enumerate() {
                if b == b'\n' {
                    push_line(self.blocks.get(idx), line_start..i + 1, &mut strip_all, &mut strip_bold);
                    line_start = i + 1;
                    idx += 1;
                }
            }
            push_line(self.blocks.get(idx), line_start..len, &mut strip_all, &mut strip_bold);
            let mut out = Vec::with_capacity(work.len());
            for m in work.drain(..) {
                let excluded = if m.mark == Mark::Bold { &strip_bold } else { &strip_all };
                let mut start = m.start;
                let first = excluded.partition_point(|cr| cr.end <= start);
                for cr in &excluded[first..] {
                    if cr.start >= m.end {
                        break;
                    }
                    if start < cr.start {
                        out.push(MarkRange { start, end: cr.start, mark: m.mark.clone() });
                    }
                    start = start.max(cr.end);
                }
                if start < m.end {
                    out.push(MarkRange { start, end: m.end, mark: m.mark });
                }
            }
            work = out;
        }

        // Merge overlapping or adjacent ranges of the same mark kind.
        // For `Mark::Link` and `Mark::Color`, later entries win over earlier overlapping ones.
        let mut by_kind: [Vec<MarkRange>; 8] = Default::default();
        for mut m in work.drain(..) {
            if m.start < m.end {
                if let Mark::Color(ref mut raw) = m.mark {
                    let Some(norm) = html::normalize_hex(raw) else { continue };
                    *raw = norm;
                }
                by_kind[m.mark.kind_order() as usize].push(m);
            }
        }

        let mut merged = Vec::new();
        for (kind_idx, mut list) in by_kind.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            if kind_idx == 6 {
                // `Mark::Pill`: whole objects on one line that never merge; the first of two
                // overlapping pills wins.
                list.sort_by_key(|m| (m.start, m.end));
                let mut end = 0;
                for m in list {
                    if m.start >= end && !self.text.as_bytes()[m.start..m.end].contains(&b'\n') {
                        end = m.end;
                        merged.push(m);
                    }
                }
            } else if kind_idx == 5 || kind_idx == 7 {
                // `Mark::Link` / `Mark::Color`: resolve overlaps so later entries overwrite earlier
                // ones, then merge adjacent equal values.
                let mut bounds: Vec<(usize, usize)> = list.iter().map(|m| (m.start, m.end)).collect();
                bounds.sort_unstable();
                let overlapping = bounds.windows(2).any(|w| w[1].0 < w[0].1);
                let mut resolved: Vec<MarkRange> = Vec::new();
                if !overlapping {
                    resolved = std::mem::take(&mut list);
                }
                let mut scratch: Vec<MarkRange> = Vec::new();
                for entry in list {
                    scratch.clear();
                    scratch.reserve(resolved.len() + 1);
                    for old in resolved.drain(..) {
                        if old.end <= entry.start || old.start >= entry.end {
                            scratch.push(old);
                        } else {
                            if old.start < entry.start {
                                scratch.push(MarkRange {
                                    start: old.start,
                                    end: entry.start,
                                    mark: old.mark.clone(),
                                });
                            }
                            if old.end > entry.end {
                                scratch.push(MarkRange {
                                    start: entry.end,
                                    end: old.end,
                                    mark: old.mark,
                                });
                            }
                        }
                    }
                    scratch.push(entry);
                    std::mem::swap(&mut resolved, &mut scratch);
                }
                resolved.sort_by_key(|m| (m.start, m.end));
                let mut iter = resolved.into_iter();
                if let Some(mut cur) = iter.next() {
                    for m in iter {
                        if m.mark == cur.mark && m.start <= cur.end {
                            cur.end = cur.end.max(m.end);
                        } else {
                            merged.push(cur);
                            cur = m;
                        }
                    }
                    merged.push(cur);
                }
            } else {
                list.sort_by_key(|m| (m.start, m.end));
                let mut iter = list.into_iter();
                if let Some(mut cur) = iter.next() {
                    for m in iter {
                        if m.start <= cur.end {
                            cur.end = cur.end.max(m.end);
                        } else {
                            merged.push(cur);
                            cur = m;
                        }
                    }
                    merged.push(cur);
                }
            }
        }

        merged.sort_by_key(|m| (m.start, m.end, m.mark.kind_order()));
        self.marks.replace_if_changed(merged);
    }

    /// Marks inherited from the character before `pos` according to AppKit rules:
    /// typing inside (`m.start < pos < m.end`) or at the trailing edge (`m.start < pos == m.end`)
    /// of a mark inherits it; typing at the start of a mark (`pos == m.start`) does not extend it.
    pub(super) fn inherited_marks_at(&self, pos: usize) -> Vec<Mark> {
        if self.marks.is_empty() {
            return Vec::new();
        }
        let line_idx = self.line_of_byte(pos);
        if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule) {
            return Vec::new();
        }
        let line_start = self.line_range(line_idx).start;
        if pos <= line_start {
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
            (Mark::Color(a), Mark::Color(b)) => {
                a == b || html::normalize_hex(b).as_deref() == Some(a.as_str())
            }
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

    /// Whether `mark` covers the entire byte range `start..end` (`start < end`).
    fn range_has_mark(&self, start: usize, end: usize, mark: &Mark) -> bool {
        if start >= end {
            return false;
        }
        if *mark == Mark::Bold && self.blocks.any(Block::is_heading) {
            // Headings are inherently bold, so `start..end` counts as bold when every non-heading
            // line slice within it is covered by `Mark::Bold`.
            let first = self.line_of_byte(start);
            let last = self.line_of_byte(end.saturating_sub(1));
            for idx in first..=last {
                if self.blocks.get(idx).is_heading() {
                    continue;
                }
                let lr = self.line_range(idx);
                let sub_s = lr.start.max(start);
                let sub_e = lr.end.min(end);
                if sub_s < sub_e
                    && !self.marks.iter().any(|m| m.mark == Mark::Bold && m.start <= sub_s && sub_e <= m.end)
                {
                    return false;
                }
            }
            return self.allows_mark(&Mark::Bold);
        }
        // Because `normalize_marks` merges contiguous ranges of the same mark, a mark covers
        // the entire `start..end` iff a single `MarkRange` with `m.start <= start && end <= m.end` exists
        // (for `Link("")` or `Color("")`, a single range of that kind covering `start..end`).
        self.marks.iter().any(|m| Self::mark_matches(&m.mark, mark) && m.start <= start && end <= m.end)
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
            let mut out = if let Some(p) = self.typing.at((self.anchor, self.focus)) {
                p.to_vec()
            } else {
                self.inherited_marks_at(a)
            };
            if blk.is_heading() && self.allows_mark(&Mark::Bold) && !out.contains(&Mark::Bold) {
                out.insert(0, Mark::Bold);
            }
            return out;
        }
        let mut out = Vec::new();
        for m in &self.marks {
            if m.start <= a && b <= m.end && !out.iter().any(|existing: &Mark| existing == &m.mark) {
                out.push(m.mark.clone());
            }
        }
        if self.allows_mark(&Mark::Bold)
            && !out.contains(&Mark::Bold)
            && self.blocks.any(Block::is_heading)
            && self.range_has_mark(a, b, &Mark::Bold)
        {
            out.insert(0, Mark::Bold);
        }
        out
    }

    /// Whether `mark` is active at the caret or covers the whole selection.
    /// Passing `Mark::Link(String::new())` checks whether *any* link is active, and passing
    /// `Mark::Color(String::new())` checks whether *any* colour is active.
    pub fn has_mark(&self, mark: &Mark) -> bool {
        self.active_marks().iter().any(|m| Self::mark_matches(m, mark))
    }

    /// The URL of the active [`Mark::Link`] at the caret or covering the selection, if any.
    pub fn active_link(&self) -> Option<&str> {
        let (a, b) = self.range();
        if a == b {
            if let Some(p) = self.typing.at((self.anchor, self.focus)) {
                return p.iter().find_map(Mark::link_url);
            }
            let line_idx = self.line_of_byte(a);
            if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule)
                || a <= self.line_range(line_idx).start
            {
                return None;
            }
            return self
                .marks
                .iter()
                .find_map(|m| (m.start < a && a <= m.end).then(|| m.mark.link_url()).flatten());
        }
        self.marks
            .iter()
            .find_map(|m| (m.start <= a && b <= m.end).then(|| m.mark.link_url()).flatten())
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
        let (a, b) = self.range();
        if a == b {
            let line_idx = self.line_of_byte(a);
            if matches!(self.blocks.get(line_idx), Block::Code | Block::Rule) {
                return None;
            }
            if let Some(p) = self.typing.at((self.anchor, self.focus)) {
                return p.iter().find_map(Mark::color_hex);
            }
            if a <= self.line_range(line_idx).start {
                return None;
            }
            return self
                .marks
                .iter()
                .find_map(|m| (m.start < a && a <= m.end).then(|| m.mark.color_hex()).flatten());
        }
        self.marks
            .iter()
            .find_map(|m| (m.start <= a && b <= m.end).then(|| m.mark.color_hex()).flatten())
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

    /// Toggle `mark` on the selection, or in the pending typing style when the selection is empty.
    /// Inside a [`Block::Code`] paragraph, inline marks do not apply, nor does a mark the field
    /// doesn't [allow](Self::allow_marks).
    pub fn toggle_mark(&mut self, mark: Mark) {
        if self.secure || !self.allows_mark(&mark) {
            return;
        }
        let mark = match mark {
            Mark::Color(ref raw) if raw.is_empty() => mark,
            Mark::Color(raw) => match html::normalize_hex(&raw) {
                Some(norm) => Mark::Color(norm),
                None => return,
            },
            other => other,
        };
        let empty_color = matches!(mark, Mark::Color(ref c) if c.is_empty());
        self.sync_invariants();
        if mark == Mark::Bold && self.selection_all_headings() {
            return;
        }
        let (a, b) = self.range();
        if a == b {
            if !mark.is_pill() {
                self.edit_typing_style(a, |active| {
                    if let Some(pos) = active.iter().position(|m| m.same_kind(&mark)) {
                        if active[pos] == mark
                            || matches!(mark, Mark::Link(ref u) if u.is_empty())
                            || empty_color
                        {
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
        if self.secure || !self.allows_mark(&mark) {
            return;
        }
        let mark = match mark {
            Mark::Color(raw) => match html::normalize_hex(&raw) {
                Some(norm) => Mark::Color(norm),
                None => return,
            },
            other => other,
        };
        self.sync_invariants();
        if mark == Mark::Bold && self.selection_all_headings() {
            return;
        }
        let (a, b) = self.range();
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
        self.break_history_group();
        let before = self.snapshot();
        if mark.is_pill() {
            self.marks.retain(|m| !m.mark.is_pill() || m.end <= a || m.start >= b);
        }
        self.marks.push(MarkRange { start: a, end: b, mark });
        self.typing = Typing::Inherited;
        self.normalize_marks();
        self.record_change(before, EditKind::Other);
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
        self.break_history_group();
        let before = self.snapshot();
        let mut out = Vec::with_capacity(self.marks.len());
        for m in self.marks.iter() {
            if !m.mark.same_kind(mark) || m.end <= a || m.start >= b {
                out.push(m.clone());
            } else if m.mark.is_pill() {
                // A pill goes whole: its label stays as plain text.
            } else {
                if m.start < a {
                    out.push(MarkRange { start: m.start, end: a, mark: m.mark.clone() });
                }
                if m.end > b {
                    out.push(MarkRange { start: b, end: m.end, mark: m.mark.clone() });
                }
            }
        }
        self.marks.replace_if_changed(out);
        self.typing = Typing::Inherited;
        self.normalize_marks();
        self.record_change(before, EditKind::Other);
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

    /// Line index range `first_line..=last_line` covered by the current selection.
    fn selected_line_range(&self) -> (usize, usize) {
        let (a, b) = self.range();
        let first = self.line_of_byte(a);
        let last = if b > a && self.text.as_bytes().get(b - 1) == Some(&b'\n') {
            self.line_of_byte(b - 1)
        } else {
            self.line_of_byte(b)
        };
        (first, last.max(first))
    }

    /// The [`Block`] attribute of the paragraph at the caret or selection.
    pub fn active_block(&self) -> Block {
        if self.blocks.is_empty() {
            return Block::Paragraph;
        }
        let (first, _) = self.selected_line_range();
        self.blocks.get(first)
    }

    /// Alias for [`TextEdit::active_block`]: the [`Block`] attribute of the paragraph at the caret.
    pub fn current_block(&self) -> Block {
        self.active_block()
    }

    /// Whether any paragraph in the current selection is a bullet or numbered list item.
    pub fn selection_in_list(&self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let (first, last) = self.selected_line_range();
        (first..=last).any(|i| self.blocks.get(i).is_list())
    }

    /// Set the [`Block`] attribute for all paragraphs in the current selection, unless the field
    /// doesn't [allow](Self::allow_blocks) it.
    pub fn set_block(&mut self, block: Block) {
        if self.secure || self.is_single_line() || !self.allows_block(block) {
            return;
        }
        let block = block.normalize();
        self.sync_invariants();
        if block == Block::Rule {
            let (first, last) = self.selected_line_range();
            if first == last && self.line_range(first).is_empty() {
                self.break_history_group();
                let before = self.snapshot();
                self.blocks.set(first, Block::Rule);
                self.typing = Typing::Inherited;
                self.sync_invariants();
                self.snap_off_rules(true);
                self.record_change(before, EditKind::Other);
            } else {
                self.insert_rule();
            }
            return;
        }
        self.break_history_group();
        let before = self.snapshot();
        let (first, last) = self.selected_line_range();
        self.blocks.update_range(first, last, |_| block);
        if block == Block::Code {
            self.typing = Typing::Inherited;
        }
        self.sync_invariants();
        self.record_change(before, EditKind::Other);
    }

    /// Toggle `block` on all paragraphs in the selection: if every selected paragraph already has
    /// the same block kind as `block`, resets them to [`Block::Paragraph`]; otherwise sets `block`
    /// (preserving list nesting level when switching between bullet and numbered lists, switching
    /// heading levels when toggling a different level, or inserting a horizontal rule for
    /// [`Block::Rule`]).
    pub fn toggle_block(&mut self, block: Block) {
        if self.secure || self.is_single_line() || !self.allows_block(block) {
            return;
        }
        let block = block.normalize();
        self.sync_invariants();
        let (first, last) = self.selected_line_range();
        let all_match = (first..=last).all(|i| self.blocks.get(i).same_kind(block));
        if all_match {
            self.set_block(Block::Paragraph);
        } else if block == Block::Rule {
            self.insert_rule();
        } else {
            self.break_history_group();
            let before = self.snapshot();
            self.blocks.update_range(first, last, |cur| match (cur.list_level(), block) {
                (Some(lvl), Block::Bullet(0)) => Block::Bullet(lvl),
                (Some(lvl), Block::Numbered(0)) => Block::Numbered(lvl),
                _ => block,
            });
            if block == Block::Code {
                self.typing = Typing::Inherited;
            }
            self.sync_invariants();
            self.record_change(before, EditKind::Other);
        }
    }

    /// Increase list nesting level (`Tab`) for list items in the selection, up to [`MAX_LIST_LEVEL`].
    /// Returns `true` if the selection was inside a list item.
    pub fn indent_list(&mut self) -> bool {
        if self.secure || self.is_single_line() {
            return false;
        }
        self.sync_invariants();
        if !self.selection_in_list() {
            return false;
        }
        self.break_history_group();
        let before = self.snapshot();
        let (first, last) = self.selected_line_range();
        self.blocks.update_range(first, last, |cur| match cur.list_level() {
            Some(lvl) => cur.with_level((lvl + 1).min(MAX_LIST_LEVEL)),
            None => cur,
        });
        self.record_change(before, EditKind::Other);
        true
    }

    /// Decrease list nesting level (`Shift+Tab`) for list items in the selection.
    /// Returns `true` if the selection was inside a list item.
    pub fn outdent_list(&mut self) -> bool {
        if self.secure || self.is_single_line() {
            return false;
        }
        self.sync_invariants();
        if !self.selection_in_list() {
            return false;
        }
        self.break_history_group();
        let before = self.snapshot();
        let (first, last) = self.selected_line_range();
        self.blocks.update_range(first, last, |cur| match cur.list_level() {
            Some(lvl) => cur.with_level(lvl.saturating_sub(1)),
            None => cur,
        });
        self.record_change(before, EditKind::Other);
        true
    }
}
