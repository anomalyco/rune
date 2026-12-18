//! Mapping source byte ranges onto rendered text ([`SpanMap::map_ranges`]) and the
//! [`HighlightItem`] forms [`Markdown::highlights`](crate::markdown::Markdown::highlights) accepts.

use std::ops::Range;

use crate::markdown::{Highlight, HighlightItem, PAD, SpanMap};

fn normalize_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    if ranges.len() <= 1 || ranges.windows(2).all(|w| w[0].end < w[1].start) {
        return ranges;
    }
    rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| (a.start, a.end) < (b.start, b.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(prev) = merged.last_mut()
            && prev.end >= r.start
        {
            prev.end = prev.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

impl SpanMap {
    pub(in crate::markdown) fn map_ranges(&self, queries: &[Range<usize>], out_text: &str) -> Vec<Range<usize>> {
        if queries.is_empty() || self.0.is_empty() || out_text.is_empty() {
            return Vec::new();
        }
        let owned;
        let qs: &[Range<usize>] = if queries.iter().all(|r| r.start < r.end)
            && queries.windows(2).all(|w| w[0].end < w[1].start)
        {
            queries
        } else {
            owned = normalize_ranges(queries.to_vec());
            if owned.is_empty() {
                return Vec::new();
            }
            &owned
        };
        if qs[qs.len() - 1].end <= self.0[0].src_start as usize
            || (self.0[self.0.len() - 1].src_end as usize) <= qs[0].start
        {
            return Vec::new();
        }
        let mut mapped: Vec<Range<usize>> = Vec::new();
        let mut idx = self.0.partition_point(|e| (e.src_end as usize) <= qs[0].start);
        for q in qs {
            while idx < self.0.len() && (self.0[idx].src_end as usize) <= q.start {
                idx += 1;
            }
            if idx >= self.0.len() {
                break;
            }
            let mut j = idx;
            while j < self.0.len() && (self.0[j].src_start as usize) < q.end {
                let (src, out) = (self.0[j].src(), self.0[j].out());
                if let Some(r) = map_segment(q, &src, &out, out_text) {
                    if let Some(prev) = mapped.last_mut()
                        && (prev.end >= r.start || is_pad_only(out_text.get(prev.end..r.start)))
                    {
                        prev.start = prev.start.min(r.start);
                        prev.end = prev.end.max(r.end);
                    } else {
                        mapped.push(r);
                    }
                }
                if src.end <= q.end {
                    idx = j + 1;
                } else {
                    idx = j;
                }
                j += 1;
            }
        }
        mapped
    }
}

fn map_segment(
    query: &Range<usize>,
    src: &Range<usize>,
    out: &Range<usize>,
    out_text: &str,
) -> Option<Range<usize>> {
    let s0 = query.start.max(src.start);
    let s1 = query.end.min(src.end);
    if s0 >= s1 {
        return None;
    }
    let (mut o0, mut o1) = if src.len() == out.len() {
        (out.start + (s0 - src.start), out.start + (s1 - src.start))
    } else {
        let a = if s0 <= src.start {
            out.start
        } else {
            out.start + (((s0 - src.start) as u64 * out.len() as u64) / src.len() as u64) as usize
        };
        let b = if s1 >= src.end {
            out.end
        } else {
            (out.start + (((s1 - src.start) as u64 * out.len() as u64).div_ceil(src.len() as u64)) as usize).max(a + 1)
        };
        (a, b)
    };
    o0 = out_text.floor_char_boundary(o0.clamp(out.start, out.end).min(out_text.len()));
    o1 = out_text.ceil_char_boundary(o1.clamp(out.start, out.end).min(out_text.len()));
    (o0 < o1).then_some(o0..o1)
}

fn is_pad_only(s: Option<&str>) -> bool {
    s.is_some_and(|s| s == PAD || (!s.is_empty() && s.trim_matches(['\u{200b}', '\u{202f}', '\u{2066}', '\u{2069}']).is_empty()))
}

fn span_bounds(ranges: &[Range<usize>]) -> Range<usize> {
    let mut iter = ranges.iter().filter(|r| r.start < r.end);
    let Some(first) = iter.next() else { return 0..0 };
    iter.fold(first.clone(), |acc, r| acc.start.min(r.start)..acc.end.max(r.end))
}

impl HighlightItem for (Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { self }
}
impl HighlightItem for &(Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { self.clone() }
}
impl HighlightItem for (&Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self.0.clone(), self.1) }
}
impl HighlightItem for Range<usize> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self, Highlight::new()) }
}
impl HighlightItem for &Range<usize> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self.clone(), Highlight::new()) }
}
impl HighlightItem for Vec<Range<usize>> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self), Highlight::new()) }
}
impl HighlightItem for &Vec<Range<usize>> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.clone()), Highlight::new()) }
}
impl HighlightItem for &[Range<usize>] {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.to_vec()), Highlight::new()) }
}
impl HighlightItem for (Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0), self.1) }
}
impl HighlightItem for &(Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self.0), self.1.clone()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.clone()), self.1.clone()) }
}
impl HighlightItem for (&Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.clone()), self.1) }
}
impl HighlightItem for (&[Range<usize>], Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.to_vec()), self.1) }
}
