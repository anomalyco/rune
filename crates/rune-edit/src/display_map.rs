//! Bidirectional byte-offset mapping between a [`TextEdit`] model string and its laid-out
//! display string, supporting concealed byte ranges (zero display width), IME preedits, and
//! arbitrary replacement spans.

use std::ops::Range;

use super::*;

/// One model byte range whose drawn text differs from the underlying model bytes.
///
/// For concealed text, `display` is an empty range (`display.start == display.end`) while
/// `model.start < model.end`. For an IME preedit insertion, `model` may be empty while
/// `display` spans the composed bytes. Future replacement text spans use the same
/// representation with both `model` and `display` non-empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySpan {
    /// Byte range in the model text (`start <= end`, on UTF-8 char boundaries).
    pub model: Range<usize>,
    /// Byte range in the display text (`start <= end`, empty when concealed).
    pub display: Range<usize>,
}

impl DisplaySpan {
    /// Whether this span hides model bytes with zero display width.
    pub const fn is_concealed(&self) -> bool {
        self.model.start < self.model.end && self.display.start == self.display.end
    }
}

/// Bidirectional UTF-8 byte-offset map between a field's model text ([`TextEdit::text`]) and
/// its laid-out display text ([`TextEdit::display`]).
///
/// When no concealed ranges or IME preedit are active, the map is an identity map with zero
/// heap allocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayMap {
    model_len: usize,
    display_len: usize,
    spans: Vec<DisplaySpan>,
}

impl DisplayMap {
    /// Zero-allocation identity map for text of length `len`.
    pub const fn identity(len: usize) -> Self {
        Self { model_len: len, display_len: len, spans: Vec::new() }
    }

    /// Build a map for `text` with `concealed` byte ranges hidden (zero display width).
    /// Ranges are clamped to UTF-8 char boundaries, sorted, and overlapping/touching ranges
    /// are merged.
    pub fn from_concealed(text: &str, concealed: &[Range<usize>]) -> Self {
        let canon = canonicalize_concealed(text, concealed.iter().cloned());
        if canon.is_empty() {
            return Self::identity(text.len());
        }
        let pairs: Vec<(Range<usize>, usize)> = canon.into_iter().map(|r| (r, 0)).collect();
        Self::from_replacements(text.len(), &pairs)
    }

    /// General constructor taking `(model_range, display_byte_len)` replacements.
    ///
    /// Expects non-overlapping ranges within `0..model_len`; sorts by `(start, end)` and
    /// merges adjacent zero-width (concealed) spans.
    pub fn from_replacements(model_len: usize, replacements: &[(Range<usize>, usize)]) -> Self {
        if replacements.is_empty() {
            return Self::identity(model_len);
        }
        let mut sorted: Vec<(Range<usize>, usize)> = replacements
            .iter()
            .filter_map(|(r, dlen)| {
                let s = r.start.min(model_len);
                let e = r.end.min(model_len);
                if s > e || (s == e && *dlen == 0) {
                    return None;
                }
                Some((s..e, *dlen))
            })
            .collect();
        if sorted.is_empty() {
            return Self::identity(model_len);
        }
        sorted.sort_unstable_by_key(|(r, dlen)| (r.start, r.end, *dlen > 0));
        let mut spans: Vec<DisplaySpan> = Vec::with_capacity(sorted.len());
        let mut model_pos = 0usize;
        let mut disp_pos = 0usize;
        for (r, dlen) in sorted {
            if dlen == 0
                && let Some(prev) = spans.last_mut()
                && prev.is_concealed()
                && r.start <= prev.model.end
            {
                if r.end > prev.model.end {
                    prev.model.end = r.end;
                    model_pos = prev.model.end;
                }
                continue;
            }
            if r.start < model_pos {
                if r.end <= model_pos && dlen == 0 {
                    continue;
                }
                let trimmed_start = model_pos;
                let trimmed_end = r.end.max(trimmed_start);
                if trimmed_start == trimmed_end && dlen == 0 {
                    continue;
                }
                let d_start = disp_pos;
                let d_end = d_start + dlen;
                spans.push(DisplaySpan { model: trimmed_start..trimmed_end, display: d_start..d_end });
                model_pos = trimmed_end;
                disp_pos = d_end;
                continue;
            }
            disp_pos += r.start - model_pos;
            let d_start = disp_pos;
            let d_end = d_start + dlen;
            spans.push(DisplaySpan { model: r.start..r.end, display: d_start..d_end });
            model_pos = r.end;
            disp_pos = d_end;
        }
        let display_len = disp_pos + (model_len - model_pos);
        Self { model_len, display_len, spans }
    }

    /// True when display offsets match model offsets 1-to-1.
    pub fn is_identity(&self) -> bool {
        self.spans.is_empty()
    }

    /// Total UTF-8 byte length of the model string.
    pub const fn model_len(&self) -> usize {
        self.model_len
    }

    /// Total UTF-8 byte length of the display string.
    pub const fn display_len(&self) -> usize {
        self.display_len
    }

    /// Ordered, disjoint transformed spans.
    pub fn spans(&self) -> &[DisplaySpan] {
        &self.spans
    }

    /// Map a model byte offset to its display byte offset.
    ///
    /// Bytes inside a concealed span map to its collapsed display position. At a zero-width
    /// insertion (such as an IME preedit), returns the offset before the inserted bytes.
    pub fn model_to_display(&self, model_byte: usize) -> usize {
        self.model_to_display_inner(model_byte, false)
    }

    /// Map a model byte offset to its display byte offset, biasing past any zero-width model
    /// insertion (or to the end of a non-empty replacement span).
    pub fn model_to_display_end(&self, model_byte: usize) -> usize {
        self.model_to_display_inner(model_byte, true)
    }

    fn model_to_display_inner(&self, model_byte: usize, end: bool) -> usize {
        let m = model_byte.min(self.model_len);
        if self.spans.is_empty() {
            return m;
        }
        let idx = if end {
            self.spans.partition_point(|s| s.model.end <= m)
        } else {
            self.spans.partition_point(|s| s.model.end < m || (s.model.end == m && s.model.start < m))
        };
        if let Some(span) = self.spans.get(idx) {
            if m > span.model.start && m < span.model.end {
                return if end { span.display.end } else { span.display.start };
            }
            if m == span.model.start && span.model.start == span.model.end {
                return if end { span.display.end } else { span.display.start };
            }
        }
        match idx.checked_sub(1).map(|k| &self.spans[k]) {
            Some(prev) => prev.display.end + (m - prev.model.end),
            None => m,
        }
    }

    /// Map a display byte offset to its canonical outer-trailing model byte offset.
    ///
    /// At a collapsed concealed boundary, this lands on the trailing outer edge (after the
    /// hidden bytes), so clicking at the end of `"**bold**"` lands after the closing `**`,
    /// clicking at the start of `"### Heading"` lands before `'H'`, and clicking at the start
    /// of a line following folded lines lands on the visible line rather than inside the fold.
    pub fn display_to_model(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, false)
    }

    /// Map a display byte offset to its outer-leading model byte offset (before any zero-width
    /// concealed span at `display_byte`).
    pub fn display_to_model_start(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, true)
    }

    fn display_to_model_inner(&self, display_byte: usize, start: bool) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = if start {
            self.spans.partition_point(|s| s.display.end < d || (s.display.end == d && s.display.start < d))
        } else {
            self.spans.partition_point(|s| s.display.end <= d)
        };
        if let Some(span) = self.spans.get(idx) {
            if d > span.display.start && d < span.display.end {
                return if start { span.model.start } else { span.model.end };
            }
            if d == span.display.start && span.display.start == span.display.end {
                return if start { span.model.start } else { span.model.end };
            }
        }
        match idx.checked_sub(1).map(|k| &self.spans[k]) {
            Some(prev) => prev.model.end + (d - prev.display.end),
            None => d,
        }
    }

    /// Map a model byte range `start..end` onto visible display byte ranges, excluding
    /// concealed and preedit-replaced bytes and merging contiguous display segments.
    pub fn map_range(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        let s = start.min(self.model_len);
        let e = end.min(self.model_len);
        if s >= e {
            return Vec::new();
        }
        if self.spans.is_empty() {
            return vec![(s as u32, e as u32)];
        }
        let mut out: Vec<(u32, u32)> = Vec::new();
        let mut cur = s;
        let first = self.spans.partition_point(|sp| sp.model.end <= s && !(sp.model.start == sp.model.end && sp.model.start == s));
        for sp in &self.spans[first..] {
            if sp.model.start >= e {
                break;
            }
            if sp.model.start > cur {
                let seg_end = sp.model.start.min(e);
                let ds = self.model_to_display_end(cur) as u32;
                let de = ds + (seg_end - cur) as u32;
                push_merged(&mut out, ds, de);
            }
            if sp.model.end > cur {
                cur = sp.model.end.min(e);
            }
            if cur >= e {
                break;
            }
        }
        if cur < e {
            let ds = self.model_to_display_end(cur) as u32;
            let de = ds + (e - cur) as u32;
            push_merged(&mut out, ds, de);
        }
        out
    }
}

fn push_merged(out: &mut Vec<(u32, u32)>, ds: u32, de: u32) {
    if ds >= de {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.1 == ds
    {
        last.1 = de;
    } else {
        out.push((ds, de));
    }
}

/// Clamp `ranges` to UTF-8 char boundaries of `text`, drop empty/inverted ranges, sort, and
/// merge overlapping or touching ranges so no adjacent invisible gaps remain.
pub(crate) fn canonicalize_concealed(
    text: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = ranges
        .into_iter()
        .filter_map(|r| {
            let s = text.floor_char_boundary(r.start.min(text.len()));
            let e = text.floor_char_boundary(r.end.min(text.len()));
            (s < e).then_some(s..e)
        })
        .collect();
    if out.len() <= 1 {
        return out;
    }
    out.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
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

    /// Bidirectional model <-> display byte-offset map for the field's current text, concealed
    /// ranges, and any active IME preedit.
    ///
    /// Returns an identity map with zero allocation when no concealed ranges or preedit are
    /// active (and for masked secure fields returns the identity map over `self.text`, since
    /// secure masking uses [`display_index`](Self::display_index) / [`model_index`](Self::model_index)).
    pub fn display_map(&self) -> DisplayMap {
        if self.secure {
            return DisplayMap::identity(self.text.len());
        }
        let pre = self.preedit().map(|(p, _)| (self.range(), p.len()));
        if self.concealed.is_empty() && pre.is_none() {
            return DisplayMap::identity(self.text.len());
        }
        let Some(((sel_a, sel_b), pre_len)) = pre else {
            let pairs: Vec<(Range<usize>, usize)> = self.concealed.iter().cloned().map(|r| (r, 0)).collect();
            return DisplayMap::from_replacements(self.text.len(), &pairs);
        };
        let mut pairs: Vec<(Range<usize>, usize)> = Vec::with_capacity(self.concealed.len() + 1);
        for r in &self.concealed {
            if r.end <= sel_a || r.start >= sel_b {
                pairs.push((r.clone(), 0));
            } else {
                if r.start < sel_a {
                    pairs.push((r.start..sel_a, 0));
                }
                if r.end > sel_b {
                    pairs.push((sel_b..r.end, 0));
                }
            }
        }
        pairs.push((sel_a..sel_b, pre_len));
        DisplayMap::from_replacements(self.text.len(), &pairs)
    }

    /// Zero-allocation model -> display mapping over `self.concealed` alone (no preedit).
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

    /// Zero-allocation display -> model mapping over `self.concealed` alone (leading edge).
    #[doc(hidden)]
    pub fn model_index_start(&self, byte: usize) -> usize {
        if !self.has_concealed() {
            return self.model_index(byte);
        }
        let mut m = byte;
        for r in &self.concealed {
            if r.start < m {
                m += r.end - r.start;
            } else {
                break;
            }
        }
        m.min(self.text.len())
    }

    /// Display byte offset where an active IME preedit begins (accounting for concealed bytes
    /// before `self.range().0`).
    #[doc(hidden)]
    pub fn display_preedit_start(&self) -> usize {
        let a = self.range().0;
        if self.has_concealed() {
            self.concealed_model_to_display(a)
        } else {
            a
        }
    }

    /// Display text with concealed ranges omitted and without any IME preedit spliced in.
    #[doc(hidden)]
    pub fn display_plain(&self) -> String {
        if self.secure {
            return self.masked_display();
        }
        if !self.has_concealed() {
            return self.text.clone();
        }
        let mut out = String::with_capacity(self.text.len());
        let mut cur = 0usize;
        for r in &self.concealed {
            if r.start > cur {
                out.push_str(&self.text[cur..r.start]);
            }
            cur = r.end;
        }
        if cur < self.text.len() {
            out.push_str(&self.text[cur..]);
        }
        out
    }

    /// Concealed range strictly containing `byte` (`start < byte < end`).
    pub(crate) fn concealed_around(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_concealed() {
            return None;
        }
        let idx = self.concealed.partition_point(|r| r.end <= byte);
        self.concealed
            .get(idx)
            .filter(|r| r.start < byte && byte < r.end)
            .map(|r| (r.start, r.end))
    }

    /// Concealed range whose end equals `byte`.
    pub(crate) fn concealed_ending_at(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_concealed() || byte == 0 {
            return None;
        }
        let idx = self.concealed.partition_point(|r| r.end < byte);
        self.concealed
            .get(idx)
            .filter(|r| r.end == byte)
            .map(|r| (r.start, r.end))
    }

    /// Concealed range whose start equals `byte`.
    pub(crate) fn concealed_starting_at(&self, byte: usize) -> Option<(usize, usize)> {
        if !self.has_concealed() {
            return None;
        }
        let idx = self.concealed.partition_point(|r| r.start < byte);
        self.concealed
            .get(idx)
            .filter(|r| r.start == byte)
            .map(|r| (r.start, r.end))
    }

    /// Snap `byte` out of any concealed range that strictly contains it.
    pub(crate) fn out_of_concealed(&self, byte: usize, forward: bool) -> usize {
        self.concealed_around(byte).map_or(byte, |(s, e)| if forward { e } else { s })
    }

    /// If `byte` lies in `r.start..r.end` of a concealed range, advance to `r.end`.
    pub(crate) fn skip_concealed_forward(&self, byte: usize) -> usize {
        if !self.has_concealed() {
            return byte;
        }
        let idx = self.concealed.partition_point(|r| r.end <= byte);
        match self.concealed.get(idx) {
            Some(r) if r.start <= byte && byte < r.end => r.end,
            _ => byte,
        }
    }

    /// If `byte` lies in `(r.start..=r.end)` of a concealed range, retreat to `r.start`.
    pub(crate) fn skip_concealed_backward(&self, byte: usize) -> usize {
        if !self.has_concealed() || byte == 0 {
            return byte;
        }
        let idx = self.concealed.partition_point(|r| r.end < byte);
        match self.concealed.get(idx) {
            Some(r) if r.start < byte && byte <= r.end => r.start,
            _ => byte,
        }
    }

    /// Step one visible grapheme forward from `pos`, skipping concealed ranges in one step.
    pub(crate) fn next_visible_char(&self, pos: usize) -> usize {
        if !self.has_concealed() {
            return next_char(&self.text, pos);
        }
        let p = self.skip_concealed_forward(pos.min(self.text.len()));
        if p >= self.text.len() {
            return self.text.len();
        }
        let idx = self.concealed.partition_point(|r| r.end <= p);
        let vis_end = self.concealed.get(idx).map_or(self.text.len(), |r| r.start);
        let step = p + next_char(&self.text[p..vis_end], 0);
        self.skip_concealed_forward(step)
    }

    /// Step one visible grapheme backward from `pos`, skipping concealed ranges in one step.
    pub(crate) fn prev_visible_char(&self, pos: usize) -> usize {
        if !self.has_concealed() {
            return prev_char(&self.text, pos);
        }
        let pos = pos.min(self.text.len());
        let p = self.skip_concealed_backward(pos);
        if p == 0 {
            return pos;
        }
        let idx = self.concealed.partition_point(|r| r.end <= p);
        let vis_start = idx.checked_sub(1).map_or(0, |k| self.concealed[k].end);
        vis_start + prev_char(&self.text[vis_start..p], p - vis_start)
    }

    /// Snap primary caret/selection endpoints out of any concealed range interior.
    pub(crate) fn snap_to_concealed(&mut self) {
        if !self.has_concealed() {
            return;
        }
        let (a, f) = self.snap_pair_to_concealed(self.anchor, self.focus);
        self.anchor = a;
        self.focus = f;
    }

    pub(crate) fn snap_pair_to_concealed(&self, mut anchor: usize, mut focus: usize) -> (usize, usize) {
        if !self.has_concealed() {
            return (anchor, focus);
        }
        if anchor == focus {
            if let Some((s, e)) = self.concealed_around(focus) {
                let to = if focus - s < e - focus { s } else { e };
                (anchor, focus) = (to, to);
            }
        } else {
            let forward = focus > anchor;
            anchor = self.out_of_concealed(anchor, !forward);
            focus = self.out_of_concealed(focus, forward);
        }
        (anchor, focus)
    }

    /// Shift or clip `self.concealed` after replacing model bytes `a..b` with `ins_len` bytes.
    pub(crate) fn shift_concealed_for_replace(&mut self, a: usize, b: usize, ins_len: usize) {
        if self.concealed.is_empty() {
            return;
        }
        let del_len = b - a;
        let mut next: Vec<Range<usize>> = Vec::with_capacity(self.concealed.len());
        for r in self.concealed.drain(..) {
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
        self.concealed = canonicalize_concealed(&self.text, next);
    }

    /// Backspace start offset for a collapsed caret at `a`, deleting an immediately preceding
    /// concealed range as one atomic unit (mirroring `Mark::Pill`).
    pub(crate) fn concealed_backspace_from(&self, a: usize) -> usize {
        if let Some((rs, _)) = self.concealed_ending_at(a) {
            return rs;
        }
        let from = prev_backspace(&self.text, a);
        self.out_of_concealed(from, false)
    }

    /// Forward-delete end offset for a collapsed caret at `a`, deleting an immediately
    /// following concealed range as one atomic unit (mirroring `Mark::Pill`).
    pub(crate) fn concealed_delete_to(&self, a: usize) -> usize {
        if let Some((_, re)) = self.concealed_starting_at(a) {
            return re;
        }
        let to = next_char(&self.text, a);
        self.out_of_concealed(to, true)
    }
}

#[cfg(test)]
#[path = "display_map_tests.rs"]
mod tests;
