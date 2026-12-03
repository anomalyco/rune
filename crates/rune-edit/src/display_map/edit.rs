//! [`TextEdit`] integration for concealed byte ranges, replacement text ranges, and
//! byte-order (forced LTR) visual mode.

use std::ops::Range;

use super::{
    DisplayMap, canonicalize_concealed, canonicalize_replacements, is_canonical_concealed,
    is_canonical_replacements,
};
use crate::{TextEdit, next_char, prev_backspace, prev_char};

/// One raw model byte-range replacement `at..at + del -> ins` bytes, recorded in forward order
/// when an undo step's edits differ from its single whole-text diff span (e.g. multi-caret edits,
/// undo groups, or a prefix-drifted diff) so undo/redo rebases `concealed` and `replacements`
/// without shifting into untouched spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TransformShift {
    pub(crate) at: usize,
    pub(crate) del: usize,
    pub(crate) ins: usize,
}

pub(crate) fn push_transform_shift(ops: &mut Vec<TransformShift>, op: TransformShift) {
    if op.del == 0 && op.ins == 0 {
        return;
    }
    if let Some(last) = ops.last_mut()
        && op.del == 0
        && op.at == last.at + last.ins
    {
        last.ins += op.ins;
        return;
    }
    ops.push(op);
}

pub(crate) fn normalize_transform_shifts(
    raw: &[TransformShift],
    at: usize,
    del: usize,
    ins: usize,
) -> Vec<TransformShift> {
    match raw {
        _ if del == 0 && ins == 0 => Vec::new(),
        [] => Vec::new(),
        [op] if op.at == at && op.del == del && op.ins == ins => Vec::new(),
        ops => ops.to_vec(),
    }
}

pub(crate) fn join_transform_shifts(
    dst: &mut Vec<TransformShift>,
    first: TransformShift,
    next: &[TransformShift],
    second: TransformShift,
) {
    if dst.is_empty() && next.is_empty() {
        return;
    }
    if dst.is_empty() {
        push_transform_shift(dst, first);
    }
    if next.is_empty() {
        push_transform_shift(dst, second);
    } else {
        for &op in next {
            push_transform_shift(dst, op);
        }
    }
}

fn shift_raw_transforms(
    concealed: &mut Vec<Range<usize>>,
    replacements: &mut Vec<(Range<usize>, String)>,
    a: usize,
    b: usize,
    ins_len: usize,
) {
    let del_len = b - a;
    if !concealed.is_empty() {
        let mut next: Vec<Range<usize>> = Vec::with_capacity(concealed.len());
        for r in concealed.drain(..) {
            if r.end <= a {
                next.push(r);
            } else if r.start >= b {
                next.push((r.start - del_len + ins_len)..(r.end - del_len + ins_len));
            } else {
                if r.start < a {
                    next.push(r.start..a);
                }
                if r.end > b {
                    next.push((a + ins_len)..(r.end - del_len + ins_len));
                }
            }
        }
        *concealed = next;
    }
    if !replacements.is_empty() {
        let mut next: Vec<(Range<usize>, String)> = Vec::with_capacity(replacements.len());
        for (r, rep) in replacements.drain(..) {
            if r.end <= a {
                next.push((r, rep));
            } else if r.start >= b {
                next.push(((r.start - del_len + ins_len)..(r.end - del_len + ins_len), rep));
            }
            // Replacements overlapped by an edit drop because their underlying model bytes
            // changed.
        }
        *replacements = next;
    }
}

impl TextEdit {
    /// Canonical sorted, disjoint byte ranges of `self.text` currently concealed from visual
    /// layout, caret stops, and accessibility. Empty by default.
    pub fn concealed(&self) -> &[Range<usize>] {
        if self.secure { &[] } else { &self.concealed }
    }

    /// Whether any non-empty concealed ranges are active on this non-secure field.
    #[inline]
    pub fn has_concealed(&self) -> bool {
        !self.secure && !self.concealed.is_empty()
    }

    /// Replace the concealed byte ranges on `self.text` (clamped to char boundaries, sorted,
    /// and merged). Ignored on [`secure`](Self::secure) fields. Does not mutate `self.text`
    /// or record an undo step.
    pub fn set_concealed(&mut self, ranges: impl IntoIterator<Item = Range<usize>>) {
        if self.secure {
            self.concealed.clear();
            return;
        }
        self.concealed = canonicalize_concealed(&self.text, ranges);
    }

    /// Builder form of [`set_concealed`](Self::set_concealed).
    pub fn with_concealed(mut self, ranges: impl IntoIterator<Item = Range<usize>>) -> Self {
        self.set_concealed(ranges);
        self
    }

    /// Remove all concealed ranges.
    pub fn clear_concealed(&mut self) {
        self.concealed.clear();
    }

    /// Canonical sorted, disjoint `(model_range, replacement_text)` entries drawn in place of
    /// `self.text` ranges without mutating `self.text`. Empty by default.
    pub fn replacements(&self) -> &[(Range<usize>, String)] {
        if self.secure { &[] } else { &self.replacements }
    }

    /// Whether any range replacements are active on this non-secure field.
    #[inline]
    pub fn has_replacements(&self) -> bool {
        !self.secure && !self.replacements.is_empty()
    }

    /// Whether any concealed or replacement display transforms are active on this non-secure
    /// field.
    #[inline]
    pub fn has_display_transforms(&self) -> bool {
        !self.secure && (!self.concealed.is_empty() || !self.replacements.is_empty())
    }

    /// Replace the drawn replacement text ranges on `self.text` (clamped to char boundaries,
    /// sorted, overlapping later entries skipped, touching entries kept distinct). Ignored on
    /// [`secure`](Self::secure) fields. Does not mutate `self.text` or record an undo step.
    pub fn set_replacements<S: Into<String>>(
        &mut self,
        replacements: impl IntoIterator<Item = (Range<usize>, S)>,
    ) {
        if self.secure {
            self.replacements.clear();
            return;
        }
        self.replacements = canonicalize_replacements(&self.text, replacements);
    }

    /// Builder form of [`set_replacements`](Self::set_replacements).
    pub fn with_replacements<S: Into<String>>(
        mut self,
        replacements: impl IntoIterator<Item = (Range<usize>, S)>,
    ) -> Self {
        self.set_replacements(replacements);
        self
    }

    /// Remove all replacement text ranges.
    pub fn clear_replacements(&mut self) {
        self.replacements.clear();
    }

    /// Whether this field draws strictly left-to-right in logical byte order (bypassing UAX #9
    /// bidi reordering). Off by default.
    #[inline]
    pub fn is_byte_order(&self) -> bool {
        self.byte_order
    }

    /// Enable or disable strict left-to-right byte-order drawing (ignoring RTL script
    /// reordering and explicit bidi controls such as U+202E).
    pub fn set_byte_order(&mut self, byte_order: bool) {
        self.byte_order = byte_order;
    }

    /// Builder form of [`set_byte_order`](Self::set_byte_order).
    pub fn byte_order(mut self, byte_order: bool) -> Self {
        self.byte_order = byte_order;
        self
    }

    /// Sorted, disjoint `(model_range, display_str)` entries merging `self.concealed` and
    /// `self.replacements`. Concealed ranges take precedence over overlapping replacements (so
    /// folding a block hides any replacements inside it), adjacent zero-width entries merge,
    /// and touching non-empty replacements remain distinct atomic units.
    pub(crate) fn active_transforms(&self) -> Vec<(Range<usize>, &str)> {
        if self.secure || (self.concealed.is_empty() && self.replacements.is_empty()) {
            return Vec::new();
        }
        fn push_merged<'a>(out: &mut Vec<(Range<usize>, &'a str)>, r: Range<usize>, s: &'a str) {
            if s.is_empty()
                && let Some((prev, prev_s)) = out.last_mut()
                && prev_s.is_empty()
                && r.start <= prev.end
            {
                prev.end = prev.end.max(r.end);
            } else {
                out.push((r, s));
            }
        }
        let mut merged: Vec<(Range<usize>, &str)> =
            Vec::with_capacity(self.concealed.len() + self.replacements.len());
        let mut ci = 0usize;
        let mut ri = 0usize;
        while ci < self.concealed.len() && ri < self.replacements.len() {
            let c = &self.concealed[ci];
            let (r, rep) = &self.replacements[ri];
            if c.end <= r.start {
                push_merged(&mut merged, c.clone(), "");
                ci += 1;
            } else if r.end <= c.start {
                push_merged(&mut merged, r.clone(), rep.as_str());
                ri += 1;
            } else {
                // `r` overlaps `c`; concealed takes precedence.
                ri += 1;
            }
        }
        for c in &self.concealed[ci..] {
            push_merged(&mut merged, c.clone(), "");
        }
        for (r, rep) in &self.replacements[ri..] {
            push_merged(&mut merged, r.clone(), rep.as_str());
        }
        merged
    }

    /// Bidirectional model <-> display byte-offset map for the field's current text, concealed
    /// ranges, replacement ranges, and any active IME preedit.
    ///
    /// Returns an identity map with zero allocation when no display transforms or preedit are
    /// active (and for masked secure fields returns the identity map over `self.text`, since
    /// secure masking uses [`display_index`](Self::display_index) / [`model_index`](Self::model_index)).
    pub fn display_map(&self) -> DisplayMap {
        if self.secure {
            return DisplayMap::identity(self.text.len());
        }
        let pre = self.preedit().map(|(p, _)| (self.range(), p.len()));
        if !self.has_display_transforms() && pre.is_none() {
            return DisplayMap::identity(self.text.len());
        }
        let transforms = self.active_transforms();
        let Some(((sel_a, sel_b), pre_len)) = pre else {
            let pairs: Vec<(Range<usize>, usize)> =
                transforms.into_iter().map(|(r, s)| (r, s.len())).collect();
            return DisplayMap::from_replacements(self.text.len(), &pairs);
        };
        let mut pairs: Vec<(Range<usize>, usize)> = Vec::with_capacity(transforms.len() + 1);
        for (r, s) in transforms {
            if r.end <= sel_a || r.start >= sel_b {
                pairs.push((r, s.len()));
            } else if s.is_empty() {
                if r.start < sel_a {
                    pairs.push((r.start..sel_a, 0));
                }
                if r.end > sel_b {
                    pairs.push((sel_b..r.end, 0));
                }
            }
        }
        DisplayMap::from_replacements_with_preedit(
            self.text.len(),
            &pairs,
            Some((sel_a..sel_b, pre_len)),
        )
    }

    /// Plain (no IME preedit) display map used by offset/hit-test helpers when replacements are
    /// active.
    pub(crate) fn display_map_plain(&self) -> DisplayMap {
        if !self.has_display_transforms() {
            return DisplayMap::identity(self.text.len());
        }
        let pairs: Vec<(Range<usize>, usize)> =
            self.active_transforms().into_iter().map(|(r, s)| (r, s.len())).collect();
        DisplayMap::from_replacements(self.text.len(), &pairs)
    }

    /// Zero-allocation model -> display mapping over `self.concealed` alone (no replacements,
    /// no preedit).
    pub(crate) fn concealed_model_to_display(&self, byte: usize) -> usize {
        let m = byte.min(self.text.len());
        let mut hidden = 0usize;
        for r in &self.concealed {
            if r.end <= m {
                hidden += r.end - r.start;
            } else if r.start < m {
                hidden += m - r.start;
                break;
            } else {
                break;
            }
        }
        m - hidden
    }

    /// Zero-allocation display -> model mapping over `self.concealed` alone (trailing edge).
    pub(crate) fn concealed_display_to_model(&self, byte: usize) -> usize {
        let mut m = byte;
        for r in &self.concealed {
            if r.start <= m {
                m += r.end - r.start;
            } else {
                break;
            }
        }
        m.min(self.text.len())
    }

    /// Model -> display mapping for the trailing end of a range (expands past any replacement
    /// span that strictly contains `byte`).
    pub(crate) fn transform_model_to_display(&self, byte: usize) -> usize {
        if !self.has_display_transforms() {
            return byte.min(self.text.len());
        }
        if self.replacements.is_empty() {
            return self.concealed_model_to_display(byte);
        }
        self.display_map_plain().model_to_display(byte)
    }

    pub(crate) fn transform_model_to_display_end(&self, byte: usize) -> usize {
        if !self.has_display_transforms() {
            return byte.min(self.text.len());
        }
        if self.replacements.is_empty() {
            return self.concealed_model_to_display(byte);
        }
        self.display_map_plain().model_to_display_end(byte)
    }

    pub(crate) fn transform_display_to_model(&self, byte: usize) -> usize {
        if !self.has_display_transforms() {
            return byte.min(self.text.len());
        }
        if self.replacements.is_empty() {
            return self.concealed_display_to_model(byte);
        }
        self.display_map_plain().display_to_model(byte)
    }

    /// Display -> model mapping biased to the leading edge (before any zero-width concealed
    /// span at `byte`, or `span.model.start` when strictly inside a replacement span).
    #[doc(hidden)]
    pub fn model_index_start(&self, byte: usize) -> usize {
        if !self.has_display_transforms() {
            return self.model_index(byte);
        }
        if self.replacements.is_empty() {
            let mut m = byte;
            for r in &self.concealed {
                if r.start < m {
                    m += r.end - r.start;
                } else {
                    break;
                }
            }
            return m.min(self.text.len());
        }
        self.display_map_plain().display_to_model_start(byte)
    }

    /// Display -> model mapping snapping strictly inside a replacement span to its nearer model
    /// edge (used by pointer hit-testing and Up/Down line moves).
    #[doc(hidden)]
    pub fn model_index_nearest(&self, byte: usize) -> usize {
        if !self.has_replacements() {
            return self.model_index(byte);
        }
        self.display_map_plain().display_to_model_nearest(byte)
    }

    /// Display -> model mapping while stepping `forward` or backward across visual clusters so
    /// stepping into a replacement span crosses it atomically.
    pub(crate) fn model_index_stepping(&self, byte: usize, forward: bool) -> usize {
        if !self.has_replacements() {
            return self.model_index(byte);
        }
        self.display_map_plain().display_to_model_stepping(byte, forward)
    }

    /// Model byte range of the non-empty replacement span containing display byte `byte`, if
    /// any (used by double-click word selection to select a replacement atomically).
    #[doc(hidden)]
    pub fn replacement_at_display(&self, byte: usize) -> Option<Range<usize>> {
        if !self.has_replacements() {
            return None;
        }
        self.display_map_plain().replacement_at_display(byte)
    }

    /// Display byte offset where an active IME preedit begins (accounting for display
    /// transforms before `self.range().0`).
    #[doc(hidden)]
    pub fn display_preedit_start(&self) -> usize {
        let a = self.range().0;
        if self.has_display_transforms() {
            let mut disp = 0usize;
            let mut cur = 0usize;
            for (r, s) in self.active_transforms() {
                if r.end <= a {
                    disp += (r.start - cur) + s.len();
                    cur = r.end;
                } else if r.start < a {
                    disp += r.start - cur;
                    cur = a;
                    break;
                } else {
                    break;
                }
            }
            disp + (a - cur)
        } else {
            a
        }
    }

    /// Display text with concealed ranges omitted and replacement ranges substituted, without
    /// any IME preedit spliced in.
    #[doc(hidden)]
    pub fn display_plain(&self) -> String {
        if self.secure {
            return self.masked_display();
        }
        if !self.has_display_transforms() {
            return self.text.clone();
        }
        let mut out = String::with_capacity(self.text.len());
        let mut cur = 0usize;
        for (r, s) in self.active_transforms() {
            if r.start > cur {
                out.push_str(&self.text[cur..r.start]);
            }
            out.push_str(s);
            cur = r.end;
        }
        if cur < self.text.len() {
            out.push_str(&self.text[cur..]);
        }
        out
    }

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

    pub(crate) fn canonicalize_display_transforms(&mut self) {
        if !self.concealed.is_empty() && !is_canonical_concealed(&self.text, &self.concealed) {
            self.concealed = canonicalize_concealed(&self.text, std::mem::take(&mut self.concealed));
        }
        if !self.replacements.is_empty()
            && !is_canonical_replacements(&self.text, &self.replacements)
        {
            self.replacements =
                canonicalize_replacements(&self.text, std::mem::take(&mut self.replacements));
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
