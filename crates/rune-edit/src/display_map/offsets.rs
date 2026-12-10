use std::num::NonZeroUsize;
use std::ops::Range;

use super::DisplayMap;

impl DisplayMap {
    /// Map a model byte offset to its display byte offset.
    ///
    /// Bytes inside a concealed or replacement span map to its leading display edge. At a
    /// zero-width insertion (such as an IME preedit), returns the offset before the inserted
    /// bytes.
    pub fn model_to_display(&self, model_byte: usize) -> usize {
        self.model_to_display_inner(model_byte, false)
    }

    /// Map a model byte offset to its display byte offset, biasing past any zero-width model
    /// insertion (or to the end of a non-empty replacement span when strictly inside it).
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
    /// hidden bytes). Inside a non-empty replacement span, lands on `span.model.end`.
    pub fn display_to_model(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, false)
    }

    /// Map a display byte offset to its outer-leading model byte offset (before any zero-width
    /// concealed span at `display_byte`, or `span.model.start` inside a replacement span).
    pub fn display_to_model_start(&self, display_byte: usize) -> usize {
        self.display_to_model_inner(display_byte, true)
    }

    /// Map a display byte offset to the nearer model edge when strictly inside a non-empty
    /// replacement span, and to [`display_to_model`](Self::display_to_model) otherwise.
    pub fn display_to_model_nearest(&self, display_byte: usize) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= d);
        if let Some(span) = self.spans.get(idx)
            && d > span.display.start
            && d < span.display.end
        {
            return if d - span.display.start < span.display.end - d {
                span.model.start
            } else {
                span.model.end
            };
        }
        self.display_to_model_inner(d, false)
    }

    /// Map a display byte offset while stepping `forward` (true) or backward (false): when
    /// strictly inside a non-empty replacement span, snaps to `model.end` when stepping forward
    /// and `model.start` when stepping backward so caret stepping crosses replacements
    /// atomically without getting stuck.
    pub(crate) fn display_to_model_stepping(&self, display_byte: usize, forward: bool) -> usize {
        let d = display_byte.min(self.display_len);
        if self.spans.is_empty() {
            return d;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= d);
        if let Some(span) = self.spans.get(idx)
            && d > span.display.start
            && d < span.display.end
        {
            return if forward { span.model.end } else { span.model.start };
        }
        self.display_to_model_inner(d, false)
    }

    /// Model byte range of the non-empty replacement span whose display bytes contain
    /// `display_byte` (`display.start <= d < display.end`), excluding any active IME preedit.
    pub fn replacement_at_display(&self, display_byte: usize) -> Option<Range<usize>> {
        if self.spans.is_empty() || display_byte >= self.display_len {
            return None;
        }
        let idx = self.spans.partition_point(|s| s.display.end <= display_byte);
        let span = self.spans.get(idx)?;
        if self.preedit_span != NonZeroUsize::new(idx + 1)
            && span.is_replacement()
            && span.display.start <= display_byte
            && display_byte < span.display.end
        {
            Some(span.model.clone())
        } else {
            None
        }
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

    /// Map a model byte range `start..end` onto visible display byte ranges, including any
    /// overlapped replacement span's display bytes, excluding concealed and preedit-replaced
    /// bytes, and merging contiguous display segments.
    pub fn map_range(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        self.for_each_mapped_range(start, end, |ds, de| out.push((ds, de)));
        out
    }

    /// Like [`map_range`](Self::map_range), emitting each merged `(display_start, display_end)`
    /// segment to `emit` without allocating a temporary `Vec`.
    pub(crate) fn for_each_mapped_range(
        &self,
        start: usize,
        end: usize,
        mut emit: impl FnMut(u32, u32),
    ) {
        let s = start.min(self.model_len);
        let e = end.min(self.model_len);
        if s >= e {
            return;
        }
        if self.spans.is_empty() {
            emit(s as u32, e as u32);
            return;
        }
        let mut pending: Option<(u32, u32)> = None;
        let mut cur = s;
        let first = self.spans.partition_point(|sp| {
            sp.model.end <= s && !(sp.model.start == sp.model.end && sp.model.start == s)
        });
        for (offset, sp) in self.spans[first..].iter().enumerate() {
            let idx = first + offset;
            if sp.model.start >= e {
                break;
            }
            if sp.model.start > cur {
                let seg_end = sp.model.start.min(e);
                let ds = self.model_to_display_end(cur) as u32;
                let de = ds + (seg_end - cur) as u32;
                push_segment(&mut pending, ds, de, &mut emit);
            }
            if sp.is_replacement()
                && self.preedit_span != NonZeroUsize::new(idx + 1)
                && sp.model.start < e
                && sp.model.end > s
            {
                push_segment(
                    &mut pending,
                    sp.display.start as u32,
                    sp.display.end as u32,
                    &mut emit,
                );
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
            push_segment(&mut pending, ds, de, &mut emit);
        }
        if let Some((ps, pe)) = pending {
            emit(ps, pe);
        }
    }
}

fn push_segment(
    pending: &mut Option<(u32, u32)>,
    ds: u32,
    de: u32,
    emit: &mut impl FnMut(u32, u32),
) {
    if ds >= de {
        return;
    }
    match *pending {
        Some((ps, pe)) if pe == ds => *pending = Some((ps, de)),
        Some((ps, pe)) => {
            emit(ps, pe);
            *pending = Some((ds, de));
        }
        None => *pending = Some((ds, de)),
    }
}
