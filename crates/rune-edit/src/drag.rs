//! Text selection drag-and-drop editing operations on [`TextEdit`]: atomic in-field move/copy,
//! cross-field rich slice extraction and insertion, and external plain-text insertion at a byte
//! offset.

use super::*;
use crate::display_map::{TransformShift, push_transform_shift};

/// Snapshot of a selected range from a [`TextEdit`] (plain text plus optional inline marks,
/// pills, paragraph blocks, and soft breaks) carried across an in-app text selection drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedSlice {
    plain: String,
    marks: Vec<MarkRange>,
    blocks: Vec<Block>,
    soft_breaks: Vec<u32>,
    rich: bool,
}

impl DraggedSlice {
    /// The plain text carried by this dragged slice.
    #[inline]
    pub fn plain(&self) -> &str {
        &self.plain
    }

    /// Whether this slice carries no bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.plain.is_empty()
    }
}

impl TextEdit {
    /// Clamps `dst` to a UTF-8 character boundary of `self.text` and snaps outside any atomic
    /// [`Mark::Pill`] it lands strictly inside.
    fn snap_drop_offset(&self, dst: usize) -> usize {
        let at = Self::clamp_char_boundary(&self.text, dst);
        match self.pill_around(at) {
            Some((s, e)) => {
                if at - s < e - at {
                    s
                } else {
                    e
                }
            }
            None => at,
        }
    }

    /// Extracts a [`DraggedSlice`] for the current primary selection, or `None` when the field is
    /// secure or has no non-empty selection.
    pub fn extract_drag_slice(&self) -> Option<DraggedSlice> {
        if self.secure {
            return None;
        }
        let (raw_a, raw_b) = self.range();
        if raw_a >= raw_b {
            return None;
        }
        let (a, b) = self.cover_pills(raw_a, raw_b);
        self.extract_drag_slice_range(a, b)
    }

    fn extract_drag_slice_range(&self, a: usize, b: usize) -> Option<DraggedSlice> {
        if self.secure || a >= b || b > self.text.len() {
            return None;
        }
        let plain = self.text[a..b].to_owned();
        if !self.rich {
            return Some(DraggedSlice {
                plain,
                marks: Vec::new(),
                blocks: Vec::new(),
                soft_breaks: Vec::new(),
                rich: false,
            });
        }
        let marks: Vec<MarkRange> = self
            .marks
            .iter()
            .filter_map(|m| {
                if m.end <= a || m.start >= b {
                    return None;
                }
                if m.mark.is_pill() && (m.start < a || m.end > b) {
                    return None;
                }
                let start = m.start.max(a) - a;
                let end = m.end.min(b) - a;
                (start < end).then(|| MarkRange { start, end, mark: m.mark.clone() })
            })
            .collect();
        let line_a = self.line_of_byte(a);
        let line_count = 1 + count_newlines(plain.as_bytes());
        let blocks = (0..line_count)
            .map(|k| self.blocks.get(line_a + k))
            .collect();
        let line_end = line_a + line_count - 1;
        let soft_breaks = self
            .soft_breaks
            .iter()
            .filter_map(|&sb| {
                let idx = sb as usize;
                (idx > line_a && idx <= line_end).then(|| (idx - line_a) as u32)
            })
            .collect();
        Some(DraggedSlice { plain, marks, blocks, soft_breaks, rich: true })
    }

    /// Whether inserting `slice` at byte offset `dst` fits in full under this field's active
    /// user-input length budget without truncation. Returns `false` when `slice` sanitizes to
    /// empty or when the active [`InputBudget`] would drop any part of the payload.
    pub fn can_insert_full_drag_slice_at(&self, dst: usize, slice: &DraggedSlice) -> bool {
        self.can_insert_full_drag_slice_with(
            dst,
            slice,
            self.is_single_line(),
            self.secure,
            None,
            None,
        )
    }

    /// Variant of [`Self::can_insert_full_drag_slice_at`] that evaluates view-level overrides
    /// (`single_line`, `secure`, `revealed_override`, `budget_override`) without mutating `self`.
    #[doc(hidden)]
    pub fn can_insert_full_drag_slice_with(
        &self,
        dst: usize,
        slice: &DraggedSlice,
        single_line: bool,
        secure: bool,
        revealed_override: Option<bool>,
        budget_override: Option<InputBudget>,
    ) -> bool {
        if slice.plain.is_empty() {
            return false;
        }
        let clean = Self::sanitize_with(single_line, secure, &slice.plain);
        if clean.is_empty() {
            return false;
        }
        let Some(budget) = budget_override
            .or(self.input_budget)
            .filter(|b| b.applies_to(EditOrigin::User))
        else {
            return true;
        };
        let revealed = revealed_override.unwrap_or(self.revealed);
        let hidden_multiline = secure && !revealed && !single_line;
        let (a, b) = if hidden_multiline && self.is_pristine() {
            (0, self.text.len())
        } else {
            let at = self.snap_drop_offset(dst);
            (at, at)
        };
        self.fit_with(budget, a, b, &clean).len() == clean.len()
    }

    /// Inserts `slice` at byte offset `dst` as a single undo step (or inside an open
    /// [`Self::undo_group`]) and selects the newly inserted range, returning `Some((start, end))`
    /// when non-empty bytes were inserted.
    pub fn insert_drag_slice_at(&mut self, dst: usize, slice: &DraggedSlice) -> Option<(usize, usize)> {
        if slice.plain.is_empty() {
            return None;
        }
        self.sync_invariants();
        self.clear_extra_carets();
        let at = self.snap_drop_offset(dst);
        let in_code_block = !self.is_single_line()
            && !self.blocks.is_empty()
            && self.blocks.get(self.line_of_byte(at)) == Block::Code;
        let use_rich = self.rich
            && slice.rich
            && !self.secure
            && !in_code_block
            && self.active_budget(EditOrigin::User).is_none();

        if !use_rich {
            return self.insert_plain_slice_at(at, &slice.plain);
        }

        self.break_history_group();
        let before = self.snapshot();

        if self.is_single_line() {
            let mut clean = String::with_capacity(slice.plain.len());
            let mut runs = 0;
            flatten_line(&slice.plain, Some(&mut clean), |_, _| runs += 1);
            if clean.is_empty() {
                return None;
            }
            let runs = if runs == 0 || slice.marks.is_empty() {
                Vec::new()
            } else {
                flat_runs(&slice.plain, runs)
            };
            self.apply_text_and_attr_replace((at, at), &clean, &[], None, false);
            let allowed_marks = self.effective_allowed_marks();
            self.marks.extend_from_iter(slice.marks.iter().filter_map(|m| {
                if allowed_marks & (1 << m.mark.kind_order()) == 0 {
                    return None;
                }
                let s_idx = at + flat_offset(&slice.plain, &runs, m.start);
                let e_idx = at + flat_offset(&slice.plain, &runs, m.end);
                (s_idx < e_idx).then(|| MarkRange { start: s_idx, end: e_idx, mark: m.mark.clone() })
            }));
            self.typing = Typing::Inherited;
            self.normalize_marks();
            let end = at + clean.len();
            self.anchor = at;
            self.focus = end;
            self.record_change_with_shifts(
                before,
                EditKind::Other,
                &[TransformShift { at, del: 0, ins: clean.len() }],
            );
            return Some((at, end));
        }

        let mut shifts = Vec::with_capacity(2);
        let line_idx = self.line_of_byte(at);
        let line_range = self.line_range(line_idx);
        let line_was_empty = line_range.is_empty();
        let orig_block = self.blocks.get(line_idx);

        self.apply_text_and_attr_replace((at, at), &slice.plain, &[], None, false);
        push_transform_shift(&mut shifts, TransformShift { at, del: 0, ins: slice.plain.len() });

        let frag_lines = 1 + count_newlines(slice.plain.as_bytes());
        let first_blk = slice
            .blocks
            .first()
            .copied()
            .filter(|&b| self.allows_block(b))
            .unwrap_or(Block::Paragraph);
        if frag_lines == 1 {
            if line_was_empty && orig_block == Block::Paragraph && first_blk != Block::Paragraph {
                self.blocks.set(line_idx, first_blk);
            }
        } else {
            if (line_was_empty || at == line_range.start)
                && orig_block == Block::Paragraph
                && first_blk != Block::Paragraph
            {
                self.blocks.set(line_idx, first_blk);
            }
            for (k, &blk) in slice.blocks.iter().enumerate().skip(1) {
                let target_blk = if self.allows_block(blk) { blk } else { Block::Paragraph };
                self.blocks.set(line_idx + k, target_blk);
            }
            if !slice.soft_breaks.is_empty() {
                self.soft_breaks.extend_from_iter(slice.soft_breaks.iter().filter_map(|&sb| {
                    let target = line_idx + sb as usize;
                    (target > 0).then_some(target as u32)
                }));
            }
        }

        let allowed_marks = self.effective_allowed_marks();
        self.marks.extend_from_iter(
            slice
                .marks
                .iter()
                .filter(|m| allowed_marks & (1 << m.mark.kind_order()) != 0)
                .map(|m| MarkRange {
                    start: at + m.start,
                    end: at + m.end,
                    mark: m.mark.clone(),
                }),
        );
        self.typing = Typing::Inherited;
        self.sync_invariants();
        let end = at + slice.plain.len();
        self.anchor = at;
        self.focus = end;
        self.record_change_with_shifts(before, EditKind::Other, &shifts);
        Some((at, end))
    }

    fn insert_plain_slice_at(&mut self, at: usize, text: &str) -> Option<(usize, usize)> {
        let clean = self.sanitize(text);
        if clean.is_empty() {
            return None;
        }
        let start = if self.is_hidden_multiline() && self.is_pristine() { 0 } else { at };
        self.anchor = at;
        self.focus = at;
        self.replace_with_origin((at, at), &clean, EditKind::Other, EditOrigin::User);
        let end = self.focus;
        if end <= start {
            return None;
        }
        self.anchor = start;
        self.focus = end;
        Some((start, end))
    }

    /// Moves (when `copy` is `false`) or copies (when `copy` is `true`) the current primary
    /// selection to byte offset `dst` as a single atomic undo step, updating the selection to the
    /// dropped range. Dropping back inside the original selection (`src_a <= dst <= src_b`), on
    /// an empty selection, or on a secure field is a clean no-op returning `false`.
    pub fn drag_selection_to(&mut self, dst: usize, copy: bool) -> bool {
        if self.secure {
            return false;
        }
        self.sync_invariants();
        let (raw_a, raw_b) = self.range();
        if raw_a >= raw_b {
            return false;
        }
        let (src_a, src_b) = self.cover_pills(raw_a, raw_b);
        let dst = self.snap_drop_offset(dst);
        if dst >= src_a && dst <= src_b {
            return false;
        }
        let Some(slice) = self.extract_drag_slice_range(src_a, src_b) else {
            return false;
        };
        if copy {
            let mut inserted = false;
            self.undo_group(|e| {
                inserted = e.insert_drag_slice_at(dst, &slice).is_some();
            });
            return inserted;
        }
        if let Some(budget) = self.active_budget(EditOrigin::User) {
            let clean = self.sanitize(&slice.plain);
            if clean.is_empty()
                || budget
                    .measure(&self.text[..src_a])
                    .saturating_add(budget.measure(&self.text[src_b..]))
                    .saturating_add(budget.measure(&clean))
                    > budget.max()
            {
                return false;
            }
        }
        let src_len = src_b - src_a;
        let adj_dst = if dst < src_a { dst } else { dst - src_len };
        let mut moved = false;
        self.undo_group(|e| {
            e.clear_extra_carets();
            e.apply_text_and_attr_replace((src_a, src_b), "", &[], None, false);
            moved = e.insert_drag_slice_at(adj_dst, &slice).is_some();
        });
        moved
    }

    /// Deletes the source selection `expected` after a cross-field or OS move completed, recorded
    /// as a single undo step. Returns `false` if the field is secure or its current selection no
    /// longer matches `expected`.
    pub fn delete_drag_source(&mut self, expected: (usize, usize)) -> bool {
        if self.secure {
            return false;
        }
        self.sync_invariants();
        let (a, b) = self.range();
        if a >= b || (a, b) != expected {
            return false;
        }
        self.clear_extra_carets();
        self.replace_with_origin((a, b), "", EditKind::Other, EditOrigin::User);
        true
    }

    /// Inserts external plain `text` at byte offset `dst` as a single undo step and selects the
    /// newly inserted range. Returns `true` when non-empty bytes were inserted.
    pub fn insert_text_at(&mut self, dst: usize, text: &str) -> bool {
        self.sync_invariants();
        self.clear_extra_carets();
        let at = self.snap_drop_offset(dst);
        let mut inserted = false;
        self.undo_group(|e| {
            inserted = e.insert_plain_slice_at(at, text).is_some();
        });
        inserted
    }
}

#[cfg(test)]
#[path = "drag_tests.rs"]
mod tests;