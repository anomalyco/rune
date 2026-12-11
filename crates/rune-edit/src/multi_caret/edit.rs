//! Atomic multi-caret replacement, insertion, deletion, and navigation as single undo steps.

use super::*;

impl TextEdit {
    /// All carets in ascending document order as `(is_primary, range)`, clamped to the text's
    /// character boundaries first: `text` is public, so an app may have replaced it under them.
    fn sorted_caret_ranges(&mut self) -> Vec<(bool, (usize, usize))> {
        for c in &mut self.secondary {
            c.anchor = Self::clamp_char_boundary(&self.text, c.anchor);
            c.focus = Self::clamp_char_boundary(&self.text, c.focus);
        }
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        out.push((true, self.range()));
        for c in &self.secondary {
            out.push((false, c.range()));
        }
        out.sort_unstable_by_key(|&(_, (a, b))| (a, b));
        out
    }

    /// Applies one replacement per active caret as a single atomic undo step.
    /// `edits` must be sorted by ascending range start; overlapping deletion ranges are merged.
    pub(crate) fn apply_multi_replace(
        &mut self,
        mut edits: Vec<(usize, bool, (usize, usize), String)>,
        kind: EditKind,
        new_line_block: Option<Block>,
        soft: bool,
        origin: EditOrigin,
    ) {
        self.sync_invariants();
        // Cover pills and merge any ranges that now overlap (e.g., adjacent carets deleting).
        // The carets these ranges came from may predate the app replacing `text`, so clamp them
        // to its boundaries again after syncing.
        for (_, _, r, _) in &mut edits {
            let (a, b) = *r;
            *r = (
                Self::clamp_char_boundary(&self.text, a.min(b)),
                Self::clamp_char_boundary(&self.text, b.max(a)),
            );
            *r = self.cover_pills(r.0, r.1);
        }
        edits.sort_unstable_by_key(|&(i, p, (a, b), _)| (a, b, !p, i));
        let mut merged: Vec<(bool, (usize, usize), String)> = Vec::with_capacity(edits.len());
        for (_, p, (a, b), s) in edits {
            if let Some(prev) = merged.last_mut() {
                let (pa, pb) = prev.1;
                if ranges_overlap((pa, pb), (a, b)) {
                    prev.0 |= p;
                    prev.1 = (pa.min(a), pb.max(b));
                    if prev.2.is_empty() && !s.is_empty() {
                        prev.2 = s;
                    }
                    continue;
                }
            }
            merged.push((p, (a, b), s));
        }

        let apply_flags = match self.active_budget(origin) {
            Some(budget) => match self.fit_multi(budget, &mut merged) {
                Some(flags) => Some(flags),
                None => return,
            },
            None => None,
        };

        if kind == EditKind::Other {
            self.break_history_group();
        }
        let before = self.snapshot();
        self.typing = Typing::Inherited;

        // Precompute new caret positions/selections from ascending order.
        let mut new_positions: Vec<(bool, usize, usize)> = Vec::with_capacity(merged.len());
        let mut delta: isize = 0;
        for (i, &(is_primary, (a, b), ref s)) in merged.iter().enumerate() {
            if apply_flags.as_ref().is_none_or(|f| f[i]) {
                let pos = (a as isize + delta + s.len() as isize).max(0) as usize;
                new_positions.push((is_primary, pos, pos));
                delta += s.len() as isize - (b - a) as isize;
            } else {
                let na = (a as isize + delta).max(0) as usize;
                let nb = (b as isize + delta).max(0) as usize;
                new_positions.push((is_primary, na, nb));
            }
        }

        // Apply replacements in descending order so earlier byte offsets remain valid.
        let mut shifts = Vec::with_capacity(merged.len());
        for (i, &(_, (a, b), ref s)) in merged.iter().enumerate().rev() {
            if apply_flags.as_ref().is_some_and(|f| !f[i]) {
                continue;
            }
            let inserted_marks = if s.is_empty() { Vec::new() } else { self.replacement_marks(a, b) };
            self.apply_text_and_attr_replace((a, b), s, &inserted_marks, new_line_block, soft);
            shifts.push(crate::display_map::TransformShift { at: a, del: b - a, ins: s.len() });
        }

        self.secondary.clear();
        let mut primary_set = false;
        for (is_primary, anchor, focus) in new_positions {
            if is_primary && !primary_set {
                self.anchor = anchor;
                self.focus = focus;
                primary_set = true;
            } else {
                self.secondary.push(SecondaryCaret::new(anchor, focus));
            }
        }
        self.column = Column::Free;
        self.affinity = parley::Affinity::Downstream;
        self.sync_invariants();
        self.mark_edited();
        self.record_change_with_shifts(before, kind, &shifts);
    }

    /// Inserts `s` at every active caret as one undo step.
    pub(crate) fn multi_insert(&mut self, s: &str, kind: EditKind, origin: EditOrigin) {
        let carets = self.sorted_caret_ranges();
        let edits = carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect();
        self.apply_multi_replace(edits, kind, None, false, origin);
    }

    /// Pastes `s` across active carets: when `s` has the exact same number of `\n`-delimited
    /// lines as active carets, each caret receives its matching line; otherwise every caret
    /// receives the full `s`.
    pub(crate) fn multi_paste(&mut self, s: &str) {
        let carets = self.sorted_caret_ranges();
        let lines: Vec<&str> = s.split('\n').collect();
        let edits = if lines.len() == carets.len() {
            carets
                .into_iter()
                .zip(lines)
                .enumerate()
                .map(|(i, ((p, r), line))| (i, p, r, line.to_owned()))
                .collect()
        } else {
            carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect()
        };
        self.apply_multi_replace(edits, EditKind::Other, None, false, EditOrigin::User);
    }

    /// Multi-caret backspace (char, word, or line-start) as one undo step.
    pub(crate) fn multi_backspace(&mut self, word: bool, line: bool) {
        let kind = if line || word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a == 0 {
                return (0, 0);
            }
            let from = if line {
                this.text[..a].rfind('\n').map_or(0, |i| i + 1)
            } else if word {
                this.prev_word(a)
            } else if this.has_display_transforms() {
                this.display_backspace_from(a)
            } else {
                prev_backspace(&this.text, a)
            };
            (from, a)
        });
    }

    /// Multi-caret forward delete (char or word) as one undo step.
    pub(crate) fn multi_delete(&mut self, word: bool) {
        self.multi_delete_on(word, KeyPlatform::current());
    }

    pub(crate) fn multi_delete_on(&mut self, word: bool, platform: KeyPlatform) {
        let kind = if word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let to = if word { this.next_word_on(a, platform) } else if this.has_display_transforms() { this.display_delete_to(a) } else { next_char(&this.text, a) };
            (a, to)
        });
    }

    /// Multi-caret kill to end of visual line (`!paragraph`) or hard paragraph (`paragraph`)
    /// as one atomic undo step.
    pub(crate) fn multi_delete_to_end(&mut self, layout: Option<TextFlow<'_>>, paragraph: bool) {
        self.multi_erase(EditKind::DeleteRun, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let end = if paragraph {
                this.paragraph_end(a)
            } else if let Some(l) = layout {
                this.model_index(l.line_edge(this.display_index(a), true))
            } else {
                this.paragraph_end(a)
            };
            let to = if end > a {
                end
            } else if paragraph || this.text.as_bytes()[a] == b'\n' {
                next_char(&this.text, a)
            } else {
                a
            };
            (a, to)
        });
    }

    /// Deletes each active caret's selection (or the range returned by `collapsed` for a
    /// collapsed caret) as one atomic undo step.
    fn multi_erase(&mut self, kind: EditKind, collapsed: impl Fn(&Self, usize) -> (usize, usize)) {
        self.sync_invariants();
        let carets = self.sorted_caret_ranges();
        let mut edits = Vec::with_capacity(carets.len());
        let mut any_delete = false;
        for (i, (p, (a, b))) in carets.into_iter().enumerate() {
            let range = if a != b { (a, b) } else { collapsed(self, a) };
            if range.0 < range.1 {
                any_delete = true;
            }
            edits.push((i, p, range, String::new()));
        }
        if !any_delete {
            return;
        }
        self.apply_multi_replace(edits, kind, None, false, EditOrigin::User);
    }

    /// Runs a navigation key (`Left`, `Right`, `Up`, `Down`, `Home`, `End`) independently on
    /// primary and every secondary caret, preserving each caret's vertical `column` goal, then
    /// merges any colliding carets.
    pub(crate) fn multi_navigate_on(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>, primary_col: Column, platform: KeyPlatform) {
        let mut secondary = std::mem::take(&mut self.secondary);
        // Move primary using the single-caret read-only navigation path (never mutates text).
        self.column = primary_col;
        let _ = self.key_inner_on(ev, layout, true, platform);
        let p_anchor = self.anchor;
        let p_focus = self.focus;
        let p_col = self.column;
        let p_aff = self.affinity;

        for c in &mut secondary {
            self.anchor = c.anchor;
            self.focus = c.focus;
            self.column = c.column;
            self.affinity = c.affinity;
            let _ = self.key_inner_on(ev, layout, true, platform);
            c.anchor = self.anchor;
            c.focus = self.focus;
            c.column = self.column;
            c.affinity = self.affinity;
        }

        self.anchor = p_anchor;
        self.focus = p_focus;
        self.column = p_col;
        self.affinity = p_aff;
        self.secondary = secondary;
        self.normalize_carets();
    }
}
