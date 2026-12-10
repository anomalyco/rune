//! Caret stepping, snapping, rebasing and atomic deletes around a [`TextEdit`]'s concealed
//! and replacement ranges.

use super::*;
use crate::{next_char, prev_backspace, prev_char};

impl TextEdit {
    /// Non-empty replacement display byte ranges (used as atomic word units alongside pills).
    pub(crate) fn display_replacement_ranges(&self) -> Vec<(usize, usize)> {
        if !self.has_replacements() {
            return Vec::new();
        }
        self.display_map_plain()
            .spans()
            .iter()
            .filter(|sp| sp.is_replacement())
            .map(|sp| (sp.display.start, sp.display.end))
            .collect()
    }

    /// Transform range strictly containing `byte` (`start < byte < end`).
    pub(crate) fn transform_around(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_display_transforms() {
            return None;
        }
        if self.replacements.is_empty() {
            let idx = self.concealed.partition_point(|r| r.end <= byte);
            return self
                .concealed
                .get(idx)
                .filter(|r| r.start < byte && byte < r.end)
                .map(|r| (r.start, r.end));
        }
        let transforms = self.active_transforms();
        let idx = transforms.partition_point(|(r, _)| r.end <= byte);
        transforms
            .get(idx)
            .filter(|(r, _)| r.start < byte && byte < r.end)
            .map(|(r, _)| (r.start, r.end))
    }

    /// Transform range whose end equals `byte`.
    fn transform_ending_at(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_display_transforms() || byte == 0 {
            return None;
        }
        if self.replacements.is_empty() {
            let idx = self.concealed.partition_point(|r| r.end < byte);
            return self
                .concealed
                .get(idx)
                .filter(|r| r.end == byte)
                .map(|r| (r.start, r.end));
        }
        let transforms = self.active_transforms();
        let idx = transforms.partition_point(|(r, _)| r.end < byte);
        transforms
            .get(idx)
            .filter(|(r, _)| r.end == byte)
            .map(|(r, _)| (r.start, r.end))
    }

    /// Transform range whose start equals `byte`.
    fn transform_starting_at(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_display_transforms() {
            return None;
        }
        if self.replacements.is_empty() {
            let idx = self.concealed.partition_point(|r| r.start < byte);
            return self
                .concealed
                .get(idx)
                .filter(|r| r.start == byte)
                .map(|r| (r.start, r.end));
        }
        let transforms = self.active_transforms();
        let idx = transforms.partition_point(|(r, _)| r.start < byte);
        transforms
            .get(idx)
            .filter(|(r, _)| r.start == byte)
            .map(|(r, _)| (r.start, r.end))
    }

    /// Snap `byte` out of any concealed or replacement range that strictly contains it.
    pub(crate) fn out_of_display_transform(&self, byte: usize, forward: bool) -> usize {
        self.transform_around(byte).map_or(byte, |(s, e)| if forward { e } else { s })
    }

    /// Advance past any zero-width (concealed) transform starting at or containing `byte`.
    fn skip_zero_width_forward(&self, transforms: &[(Range<usize>, &str)], mut byte: usize) -> usize {
        loop {
            let idx = transforms.partition_point(|(r, _)| r.end <= byte);
            match transforms.get(idx) {
                Some((r, s)) if s.is_empty() && r.start <= byte && byte < r.end => byte = r.end,
                _ => return byte,
            }
        }
    }

    /// Retreat past any zero-width (concealed) transform ending at or containing `byte`.
    fn skip_zero_width_backward(&self, transforms: &[(Range<usize>, &str)], mut byte: usize) -> usize {
        while byte > 0 {
            let idx = transforms.partition_point(|(r, _)| r.end < byte);
            match transforms.get(idx) {
                Some((r, s)) if s.is_empty() && r.start < byte && byte <= r.end => byte = r.start,
                _ => return byte,
            }
        }
        0
    }

    /// Step one visible grapheme or atomic replacement forward from `pos`, skipping zero-width
    /// concealed ranges transparently.
    pub(crate) fn next_visible_char(&self, pos: usize) -> usize {
        if !self.has_display_transforms() {
            return next_char(&self.text, pos);
        }
        let transforms = self.active_transforms();
        let p = self.skip_zero_width_forward(&transforms, pos.min(self.text.len()));
        if p >= self.text.len() {
            return self.text.len();
        }
        let idx = transforms.partition_point(|(r, _)| r.end <= p);
        if let Some((r, s)) = transforms.get(idx)
            && !s.is_empty()
            && r.start <= p
            && p < r.end
        {
            return self.skip_zero_width_forward(&transforms, r.end);
        }
        let vis_end = transforms.get(idx).map_or(self.text.len(), |(r, _)| r.start);
        let step = p + next_char(&self.text[p..vis_end], 0);
        self.skip_zero_width_forward(&transforms, step)
    }

    /// Step one visible grapheme or atomic replacement backward from `pos`, skipping zero-width
    /// concealed ranges transparently.
    pub(crate) fn prev_visible_char(&self, pos: usize) -> usize {
        if !self.has_display_transforms() {
            return prev_char(&self.text, pos);
        }
        let transforms = self.active_transforms();
        let pos = pos.min(self.text.len());
        let p = self.skip_zero_width_backward(&transforms, pos);
        if p == 0 {
            return pos;
        }
        let idx = transforms.partition_point(|(r, _)| r.end < p);
        if let Some((r, s)) = transforms.get(idx)
            && !s.is_empty()
            && r.start < p
            && p <= r.end
        {
            return r.start;
        }
        let prev_idx = transforms.partition_point(|(r, _)| r.end <= p);
        let vis_start = prev_idx.checked_sub(1).map_or(0, |k| transforms[k].0.end);
        vis_start + prev_char(&self.text[vis_start..p], p - vis_start)
    }

    /// Snap primary caret/selection endpoints out of any concealed or replacement range interior.
    pub(crate) fn snap_to_display_transforms(&mut self) {
        if !self.has_display_transforms() {
            return;
        }
        let (a, f) = self.snap_pair_to_display_transforms(self.anchor, self.focus);
        self.anchor = a;
        self.focus = f;
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
    }

    pub(crate) fn snap_pair_to_display_transforms(
        &self,
        mut anchor: usize,
        mut focus: usize,
    ) -> (usize, usize) {
        if !self.has_display_transforms() {
            return (anchor, focus);
        }
        if anchor == focus {
            if let Some((s, e)) = self.transform_around(focus) {
                let to = if focus - s < e - focus { s } else { e };
                (anchor, focus) = (to, to);
            }
        } else {
            let forward = focus > anchor;
            anchor = self.out_of_display_transform(anchor, !forward);
            focus = self.out_of_display_transform(focus, forward);
        }
        (anchor, focus)
    }

    /// Shift or clip `self.concealed` and `self.replacements` after replacing model bytes `a..b`
    /// with `ins_len` bytes.
    pub(crate) fn shift_display_transforms_for_replace(
        &mut self,
        a: usize,
        b: usize,
        ins_len: usize,
    ) {
        self.forget_display_maps();
        if self.concealed.is_empty() && self.replacements.is_empty() {
            return;
        }
        shift_raw_transforms(&mut self.concealed, &mut self.replacements, a, b, ins_len);
        self.canonicalize_display_transforms();
    }

    /// Rebase `self.concealed` and `self.replacements` on history undo (`reverse`) or redo,
    /// using `ops` when present or the single replaced span `(at..at + del) -> ins` otherwise.
    pub(crate) fn shift_display_transforms_for_restore(
        &mut self,
        (at, del, ins): (usize, usize, usize),
        ops: &[TransformShift],
        reverse: bool,
    ) {
        self.forget_display_maps();
        if self.concealed.is_empty() && self.replacements.is_empty() {
            return;
        }
        if ops.is_empty() {
            if del > 0 || ins > 0 {
                shift_raw_transforms(&mut self.concealed, &mut self.replacements, at, at + del, ins);
                self.canonicalize_display_transforms();
            }
            return;
        }
        if reverse {
            for op in ops.iter().rev() {
                shift_raw_transforms(&mut self.concealed, &mut self.replacements, op.at, op.at + op.ins, op.del);
            }
        } else {
            for op in ops {
                shift_raw_transforms(&mut self.concealed, &mut self.replacements, op.at, op.at + op.del, op.ins);
            }
        }
        self.canonicalize_display_transforms();
    }

    /// Sorts, clamps and merges the display transforms to whatever `self.text` now holds,
    /// dropping the cached map when it describes a different text length or when one of them
    /// actually moved (a text change already dropped it in the shift that wrote the text, so a
    /// sync that finds them canonical keeps the frame's map warm).
    pub(crate) fn canonicalize_display_transforms(&mut self) {
        // An app that assigned `text` directly can leave transforms that are still canonical
        // while the cached map describes the old length; drop it either way.
        self.plain_map.forget_if_stale(self.text.len());
        self.composition.forget_display_map_if_stale(self.text.len(), self.range());
        if !self.concealed.is_empty() && !is_canonical_concealed(&self.text, &self.concealed) {
            self.concealed = canonicalize_concealed(&self.text, std::mem::take(&mut self.concealed));
            self.forget_display_maps();
        }
        if !self.replacements.is_empty()
            && !is_canonical_replacements(&self.text, &self.replacements)
        {
            self.replacements =
                canonicalize_replacements(&self.text, std::mem::take(&mut self.replacements));
            self.forget_display_maps();
        }
    }

    /// Backspace start offset for a collapsed caret at `a`, deleting an immediately preceding
    /// concealed or replacement range as one atomic unit (mirroring `Mark::Pill`).
    pub(crate) fn display_backspace_from(&self, a: usize) -> usize {
        if let Some((rs, _)) = self.transform_ending_at(a) {
            return rs;
        }
        let from = prev_backspace(&self.text, a);
        self.out_of_display_transform(from, false)
    }

    /// Forward-delete end offset for a collapsed caret at `a`, deleting an immediately
    /// following concealed or replacement range as one atomic unit (mirroring `Mark::Pill`).
    pub(crate) fn display_delete_to(&self, a: usize) -> usize {
        if let Some((_, re)) = self.transform_starting_at(a) {
            return re;
        }
        let to = next_char(&self.text, a);
        self.out_of_display_transform(to, true)
    }
}
