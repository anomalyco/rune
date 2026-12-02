//! Non-editable [`Block::Rule`] horizontal rule insertion and caret stepping on [`TextEdit`].

use super::*;

impl TextEdit {
    /// Insert a horizontal rule ([`Block::Rule`]) at the caret or selection and place the caret
    /// on the editable paragraph after it, as one undo step.
    ///
    /// Does nothing on secure or single-line fields, or when [`Block::Rule`] is disallowed by
    /// [`allow_blocks`](Self::allow_blocks).
    pub fn insert_rule(&mut self) {
        if self.secure || self.is_single_line() || !self.allows_block(Block::Rule) {
            return;
        }
        self.sync_invariants();
        self.clear_extra_carets();
        self.break_history_group();
        let before = self.snapshot();
        let (a, b) = self.range();
        let mut shifts = Vec::with_capacity(2);
        if a < b {
            self.apply_text_and_attr_replace((a, b), "", &[], None, false);
            shifts.push(crate::display_map::TransformShift { at: a, del: b - a, ins: 0 });
        }
        let pos = a;
        let line_idx = self.line_of_byte(pos);
        let line_range = self.line_range(line_idx);
        let cur_blk = self.blocks.get(line_idx).copied().unwrap_or(Block::Paragraph);
        let is_last = line_idx + 1 >= self.blocks.len();

        self.typing = Typing::Inherited;
        if line_range.is_empty() && cur_blk != Block::Rule {
            if let Some(slot) = self.blocks.get_mut(line_idx) {
                *slot = Block::Rule;
            }
            if is_last {
                self.apply_text_and_attr_replace((pos, pos), "\n", &[], Some(Block::Paragraph), false);
                crate::display_map::push_transform_shift(
                    &mut shifts,
                    crate::display_map::TransformShift { at: pos, del: 0, ins: 1 },
                );
            } else {
                let next_pos = self.out_of_rule(pos, true);
                self.anchor = next_pos;
                self.focus = next_pos;
            }
        } else if line_range.is_empty() && cur_blk == Block::Rule {
            self.apply_text_and_attr_replace((pos, pos), "\n", &[], Some(Block::Paragraph), false);
            crate::display_map::push_transform_shift(
                &mut shifts,
                crate::display_map::TransformShift { at: pos, del: 0, ins: 1 },
            );
        } else if pos == line_range.start {
            self.apply_text_and_attr_replace((pos, pos), "\n", &[], Some(cur_blk), false);
            crate::display_map::push_transform_shift(
                &mut shifts,
                crate::display_map::TransformShift { at: pos, del: 0, ins: 1 },
            );
            if let Some(slot) = self.blocks.get_mut(line_idx) {
                *slot = Block::Rule;
            }
        } else {
            self.apply_text_and_attr_replace((pos, pos), "\n\n", &[], Some(Block::Paragraph), false);
            crate::display_map::push_transform_shift(
                &mut shifts,
                crate::display_map::TransformShift { at: pos, del: 0, ins: 2 },
            );
            if let Some(slot) = self.blocks.get_mut(line_idx + 1) {
                *slot = Block::Rule;
            }
        }
        self.sync_invariants();
        self.record_change_with_shifts(before, EditKind::Other, &shifts);
    }

    /// Whether byte `i` falls on a [`Block::Rule`] line.
    pub(crate) fn on_rule(&self, i: usize) -> bool {
        self.blocks.get(self.line_of_byte(i)) == Some(&Block::Rule)
    }

    /// Move `i` off any [`Block::Rule`] line in direction `forward`, falling back to the opposite
    /// side if no non-rule line exists ahead (or returning `i` if every line is a rule).
    pub(crate) fn out_of_rule(&self, i: usize, forward: bool) -> usize {
        if !self.blocks.contains(&Block::Rule) {
            return i;
        }
        let line = self.line_of_byte(i);
        if self.blocks.get(line) != Some(&Block::Rule) {
            return i;
        }
        let find_after = || {
            (line + 1..self.blocks.len())
                .find(|&l| self.blocks[l] != Block::Rule)
                .map(|l| self.line_range(l).start)
        };
        let find_before = || {
            (0..line)
                .rev()
                .find(|&l| self.blocks[l] != Block::Rule)
                .map(|l| self.line_range(l).end)
        };
        if forward {
            find_after().or_else(find_before).unwrap_or(i)
        } else {
            find_before().or_else(find_after).unwrap_or(i)
        }
    }

    /// Step an extending selection endpoint `i` over interior [`Block::Rule`] lines in direction
    /// `forward`, while still letting the selection reach leading or trailing rules.
    pub(crate) fn extend_out_of_rule(&self, i: usize, forward: bool) -> usize {
        if !self.blocks.contains(&Block::Rule) {
            return i;
        }
        let line = self.line_of_byte(i);
        if self.blocks.get(line) != Some(&Block::Rule) {
            return i;
        }
        if forward {
            (line + 1..self.blocks.len())
                .find(|&l| self.blocks[l] != Block::Rule)
                .map_or(self.text.len(), |l| self.line_range(l).start)
        } else {
            (0..line)
                .rev()
                .find(|&l| self.blocks[l] != Block::Rule)
                .map_or(0, |l| self.line_range(l).end)
        }
    }

    /// Snap a collapsed caret off any [`Block::Rule`] line (selections may span rules).
    pub(crate) fn snap_off_rules(&mut self, forward: bool) {
        if self.anchor == self.focus && self.on_rule(self.focus) {
            let to = self.out_of_rule(self.focus, forward);
            self.anchor = to;
            self.focus = to;
        }
    }
}
