//! Text selection drag-and-drop editing operations on [`TextEdit`]: atomic in-field move/copy,
//! cross-field rich slice extraction and insertion, and external plain-text insertion at a byte
//! offset.

use super::*;
use crate::display_map::{TransformShift, push_transform_shift};
use crate::replace::Sanitized;

enum DragPayload<'a> {
    Borrowed(&'a str),
    Flat(String),
    Sanitized(Sanitized<'a>),
}

impl DragPayload<'_> {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Flat(s) => s.as_str(),
            Self::Sanitized(s) => s.as_str(),
        }
    }
}

fn flatten_rich_line(plain: &str) -> (String, usize) {
    let mut clean = String::with_capacity(plain.len());
    let mut runs = 0;
    flatten_line(plain, Some(&mut clean), |_, _| runs += 1);
    (clean, runs)
}

fn drag_payload(
    slice: &DraggedSlice,
    use_rich: bool,
    single_line: bool,
    secure: bool,
) -> DragPayload<'_> {
    if !use_rich {
        DragPayload::Sanitized(TextEdit::sanitize_with(single_line, secure, &slice.plain))
    } else if single_line {
        DragPayload::Flat(flatten_rich_line(&slice.plain).0)
    } else {
        DragPayload::Borrowed(&slice.plain)
    }
}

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
    /// Expands `start` to the maximal union of overlapping [`Mark::Pill`]s, display transforms,
    /// and CRLF pairs strictly containing either endpoint.
    fn protected_drop_span(&self, start: usize) -> (usize, usize) {
        let bytes = self.text.as_bytes();
        let (mut lo, mut hi) = (start, start);
        let expand = |probe: usize, lo: &mut usize, hi: &mut usize| {
            let mut absorb = |s: usize, e: usize| {
                let s = Self::clamp_char_boundary(&self.text, s);
                let e = Self::clamp_char_boundary(&self.text, e);
                if s < probe && probe < e {
                    *lo = (*lo).min(s);
                    *hi = (*hi).max(e);
                }
            };
            if let Some((s, e)) = self.pill_around(probe) {
                absorb(s, e);
            }
            if let Some((s, e)) = self.transform_around(probe) {
                absorb(s, e);
            }
            if input::snap_mid_crlf(bytes, probe) < probe {
                absorb(probe - 1, probe + 1);
            }
        };
        let (mut check_lo, mut check_hi) = (true, false);
        for _ in 0..bytes.len() {
            let (prev_lo, prev_hi) = (lo, hi);
            if check_lo {
                expand(prev_lo, &mut lo, &mut hi);
            }
            if check_hi && hi == prev_hi {
                expand(prev_hi, &mut lo, &mut hi);
            }
            check_lo = lo < prev_lo;
            check_hi = hi > prev_hi;
            if !check_lo && !check_hi {
                break;
            }
        }
        (lo, hi)
    }

    /// Clamps `dst` to a UTF-8 character boundary of `self.text` and snaps off mid-CRLF pairs,
    /// overlapping atomic [`Mark::Pill`]s and display transforms, and non-editable [`Block::Rule`]
    /// lines. Returns `None` when no editable offset exists (for example, every line is a
    /// [`Block::Rule`]).
    fn snap_drop_offset(&self, dst: usize) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let mut at = input::snap_mid_crlf(bytes, Self::clamp_char_boundary(&self.text, dst));
        let (lo, hi) = self.protected_drop_span(at);
        if lo < hi {
            at = if at - lo <= hi - at { lo } else { hi };
        }
        if self.on_rule(at) {
            let escape = |forward: bool| {
                let mut pos = at;
                for _ in 0..=bytes.len() {
                    let next = self.out_of_rule(pos, forward);
                    let advanced = if forward { next > pos } else { next < pos };
                    if !advanced {
                        return None;
                    }
                    let (span_lo, span_hi) = self.protected_drop_span(next);
                    pos = if forward { span_hi } else { span_lo };
                    if !self.on_rule(pos) {
                        return Some(pos);
                    }
                }
                None
            };
            at = escape(true).or_else(|| escape(false))?;
        }
        at = input::snap_mid_crlf(bytes, at);
        (!self.on_rule(at)).then_some(at)
    }

    fn is_rich_drag_candidate(
        &self,
        at: usize,
        slice: &DraggedSlice,
        single_line: bool,
        secure: bool,
    ) -> bool {
        if !self.rich || !slice.rich || secure {
            return false;
        }
        let in_code_block = !single_line
            && !self.blocks.is_empty()
            && self.blocks.get(self.line_of_byte(at)) == Block::Code;
        !in_code_block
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
        if self.secure
            || a >= b
            || b > self.text.len()
            || !self.text.is_char_boundary(a)
            || !self.text.is_char_boundary(b)
        {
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
                let ms = Self::clamp_char_boundary(&self.text, m.start);
                let me = Self::clamp_char_boundary(&self.text, m.end);
                if ms >= me || me <= a || ms >= b {
                    return None;
                }
                if m.mark.is_pill()
                    && (ms != m.start
                        || me != m.end
                        || ms < a
                        || me > b
                        || self.text.as_bytes()[ms..me].contains(&b'\n'))
                {
                    return None;
                }
                let start = ms.max(a) - a;
                let end = me.min(b) - a;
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
        let revealed = revealed_override.unwrap_or(self.revealed);
        let hidden_multiline = secure && !revealed && !single_line;
        let (at, a, b) = if hidden_multiline && self.is_pristine() {
            (0, 0, self.text.len())
        } else {
            let Some(at) = self.snap_drop_offset(dst) else {
                return false;
            };
            (at, at, at)
        };
        let use_rich_candidate = self.is_rich_drag_candidate(at, slice, single_line, secure);
        let payload = drag_payload(slice, use_rich_candidate, single_line, secure);
        if payload.as_str().is_empty() {
            return false;
        }
        let Some(budget) = budget_override
            .or(self.input_budget)
            .filter(|bgt| bgt.applies_to(EditOrigin::User))
        else {
            return true;
        };
        self.fits_all(budget, a, b, payload.as_str())
    }

    /// Inserts `slice` at byte offset `dst` as a single undo step (or inside an open
    /// [`Self::undo_group`]) and selects the newly inserted range, returning `Some((start, end))`
    /// when non-empty bytes were inserted.
    pub fn insert_drag_slice_at(&mut self, dst: usize, slice: &DraggedSlice) -> Option<(usize, usize)> {
        if slice.plain.is_empty() {
            return None;
        }
        self.sync_invariants();
        let at = self.snap_drop_offset(dst)?;
        self.clear_extra_carets();
        let single_line = self.is_single_line();
        let use_rich_candidate = self.is_rich_drag_candidate(at, slice, single_line, self.secure);
        let flat = (use_rich_candidate && single_line).then(|| flatten_rich_line(&slice.plain));
        if flat.as_ref().is_some_and(|(clean, _)| clean.is_empty()) {
            return None;
        }
        let use_rich = use_rich_candidate
            && self.active_budget(EditOrigin::User).is_none_or(|budget| {
                let payload =
                    flat.as_ref().map_or(slice.plain.as_str(), |(clean, _)| clean.as_str());
                self.fits_all(budget, at, at, payload)
            });

        if !use_rich {
            return self.insert_plain_slice_at(at, &slice.plain);
        }

        self.break_history_group();
        let before = self.ranged(at, at, EditKind::Other);

        if let Some((clean, runs)) = flat {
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
            self.record_ranged_with_shifts(
                before,
                &clean,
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
            if let Some(tail_blocks) = slice.blocks.get(1..) {
                let tail = SparseBlocks::from_dense(tail_blocks);
                self.blocks.overlay_from(line_idx + 1, &tail, 0, frag_lines - 1);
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
        self.record_ranged_with_shifts(before, &slice.plain, EditKind::Other, &shifts);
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
        let Some(dst) = self.snap_drop_offset(dst) else {
            return false;
        };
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
            let single_line = self.is_single_line();
            let use_rich_candidate =
                self.is_rich_drag_candidate(dst, &slice, single_line, self.secure);
            let payload = drag_payload(&slice, use_rich_candidate, single_line, self.secure);
            if payload.as_str().is_empty() || !self.fits_all(budget, src_a, src_b, payload.as_str())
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
        let Some(at) = self.snap_drop_offset(dst) else {
            return false;
        };
        self.clear_extra_carets();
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