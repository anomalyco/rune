//! Keeping inline marks canonical: a cheap check for already-normalized marks, then clamping,
//! stripping marks from code, rule and heading lines, and merging same-kind ranges.

use std::collections::BinaryHeap;

use super::*;

impl TextEdit {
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

    pub(crate) fn normalize_marks(&mut self) {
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
            let runs = self.blocks.runs();
            // Lines at or past the final stripping run never strip marks, so stop scanning there.
            let stop_line = runs
                .iter()
                .rfind(|r| matches!(r.block, Block::Code | Block::Rule | Block::Heading(_)))
                .map_or(0, |r| r.end as usize);
            let mut line_start = 0;
            let mut idx = 0;
            let mut ri = 0;
            let mut strip_all: Vec<Range<usize>> = Vec::new();
            let mut strip_bold: Vec<Range<usize>> = Vec::new();
            while idx < stop_line {
                while ri < runs.len() && (runs[ri].end as usize) <= idx {
                    ri += 1;
                }
                let blk = runs
                    .get(ri)
                    .filter(|r| (r.start as usize) <= idx)
                    .map_or(Block::Paragraph, |r| r.block);
                let nl = self.text[line_start..].find('\n');
                let line_end = nl.map_or(len, |rel| line_start + rel + 1);
                if matches!(blk, Block::Code | Block::Rule) {
                    strip_all.push(line_start..line_end);
                    strip_bold.push(line_start..line_end);
                } else if blk.is_heading() {
                    strip_bold.push(line_start..line_end);
                }
                let Some(rel) = nl else {
                    break;
                };
                line_start += rel + 1;
                idx += 1;
            }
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

        let mut merged = Vec::with_capacity(self.marks.len());
        for (kind_idx, mut list) in by_kind.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            if kind_idx == 6 {
                // `Mark::Pill`: whole objects on one line that never merge; the first of two
                // overlapping pills wins. Pair with original index so `(start, end)` stays stable
                // on 64-bit offsets without pulling in `driftsort`.
                let mut end = 0;
                let bytes = self.text.as_bytes();
                if list.len() > 1 && !list.is_sorted_by_key(|m| (m.start, m.end)) {
                    let mut keyed: Vec<(usize, MarkRange)> = list.into_iter().enumerate().collect();
                    rune_core::sort::small_sort_unstable_by(&mut keyed, |a, b| {
                        (a.1.start, a.1.end, a.0) < (b.1.start, b.1.end, b.0)
                    });
                    for (_, m) in keyed {
                        if m.start >= end && !bytes[m.start..m.end].contains(&b'\n') {
                            end = m.end;
                            merged.push(m);
                        }
                    }
                } else {
                    for m in list {
                        if m.start >= end && !bytes[m.start..m.end].contains(&b'\n') {
                            end = m.end;
                            merged.push(m);
                        }
                    }
                }
                continue;
            }
            if kind_idx == 5 || kind_idx == 7 {
                // `Mark::Link` / `Mark::Color`: resolve overlaps so later entries overwrite earlier
                // ones, then merge adjacent equal values. Fast-path already-sorted disjoint lists
                // with zero allocation, and check unsorted lists before setting up the sweep-line.
                if list.len() > 1 && !list.windows(2).all(|w| w[0].end <= w[1].start) {
                    let mut bounds: Vec<(usize, usize)> = list.iter().map(|m| (m.start, m.end)).collect();
                    rune_core::sort::small_sort_unstable_by(&mut bounds, |a, b| a < b);
                    let has_overlap = bounds.windows(2).any(|w| w[1].0 < w[0].1);
                    drop(bounds);
                    if has_overlap {
                        resolve_overlapping_marks(&list, &mut merged);
                        continue;
                    }
                }
            }
            // Post-overlap Link/Color ranges are disjoint and boolean marks carry identical values,
            // so `(start, end)` is a deterministic total order.
            rune_core::sort::small_sort_unstable_by(&mut list, |a, b| {
                (a.start, a.end) < (b.start, b.end)
            });
            let mut iter = list.into_iter();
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
        }

        rune_core::sort::small_sort_unstable_by(&mut merged, |a, b| {
            (a.start, a.end, a.mark.kind_order()) < (b.start, b.end, b.mark.kind_order())
        });
        self.marks.replace_if_changed(merged);
    }
}

/// Resolves overlapping `Mark::Link` / `Mark::Color` entries in `O(M log M)` time with later
/// entries in `list` winning, appending sorted, disjoint, equal-value-coalesced ranges to
/// `merged` and cloning each winning mark only when emitting a final interval.
fn resolve_overlapping_marks(list: &[MarkRange], merged: &mut Vec<MarkRange>) {
    let mut events: Vec<(usize, bool, usize)> = Vec::with_capacity(list.len() * 2);
    for (order_idx, m) in list.iter().enumerate() {
        if m.start < m.end {
            events.push((m.start, true, order_idx));
            events.push((m.end, false, order_idx));
        }
    }
    if events.is_empty() {
        return;
    }
    rune_core::sort::small_sort_unstable_by(&mut events, |a, b| a.0 < b.0);

    let mut active = vec![false; list.len()];
    let mut heap: BinaryHeap<usize> = BinaryHeap::with_capacity(list.len());
    let mut last_top: Option<usize> = None;
    let mut prev_pos = events[0].0;
    let mut ei = 0;

    while ei < events.len() {
        let pos = events[ei].0;
        if pos > prev_pos {
            if let Some(&top) = heap.peek() {
                let extends = last_top
                    .is_some_and(|prev| prev == top || list[prev].mark == list[top].mark);
                if extends {
                    if let Some(last) = merged.last_mut() {
                        last.end = pos;
                    }
                } else {
                    merged.push(MarkRange {
                        start: prev_pos,
                        end: pos,
                        mark: list[top].mark.clone(),
                    });
                }
                last_top = Some(top);
            } else {
                last_top = None;
            }
        }
        // Apply every start/end event at `pos` together; since `m.start < m.end`, all `order_idx`
        // values at `pos` are distinct, so tie order among same-position events is immaterial.
        while ei < events.len() && events[ei].0 == pos {
            let (_, is_start, order_idx) = events[ei];
            active[order_idx] = is_start;
            if is_start {
                heap.push(order_idx);
            }
            ei += 1;
        }
        while heap.peek().is_some_and(|&top| !active[top]) {
            heap.pop();
        }
        prev_pos = pos;
    }
}
