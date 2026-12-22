//! Long-text range model for text fields past Rune's 64 KiB text-run limit.
//!
//! Stores 64 KiB byte/UTF-16/USV/newline checkpoints so queries on multi-megabyte documents run
//! in bounded time without allocating per-character `Role::TextRun` sub-trees.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use crate::model::NodeId;
use crate::roles::TextSelection;
use crate::tree::NodeRef;

mod drawn;

pub use drawn::{
    DrawnLine, DrawnState, bounding_boxes, byte_at_point, content_key, drawn_lines, drawn_state,
    is_visual_line_end, spelling_in_range, spelling_run_at, spelling_spans,
};
#[cfg_attr(not(any(windows, test)), allow(unused_imports))]
pub(crate) use drawn::{format_run_at, move_page_range, page_next_at, page_prev_at, page_start_at};
use drawn::{bands, line_is_hard_end, visual_lines};

pub(crate) const LINES_BOX_CLASS: &str = "\x1frune-lines";
pub(crate) const LINE_CLASS: &str = "\x1frune-line";
const CHECKPOINT_STRIDE: usize = 65_536;
const CHECKPOINT_SLOTS: usize = 4;

/// Granularity unit for long-text navigation and range queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Character,
    Word,
    Line,
    Paragraph,
    Document,
}

#[derive(Clone, Copy)]
struct Mark {
    byte: usize,
    utf16: usize,
    usv: usize,
    newlines: usize,
}

struct Checkpoints {
    content_key: u64,
    len: usize,
    edge: [u8; 32],
    total_usv: usize,
    marks: Vec<Mark>,
}

struct CheckpointRing {
    slots: [Option<Checkpoints>; CHECKPOINT_SLOTS],
    next: usize,
}

rune_core::tls::thread_local! {
    static CHECKPOINTS: RefCell<CheckpointRing> = const {
        RefCell::new(CheckpointRing {
            slots: [None, None, None, None],
            next: 0,
        })
    };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_checkpoints() {
    CHECKPOINTS
        .try_with(|cell| {
            let evicted = match cell.try_borrow_mut() {
                Ok(mut ring) => {
                    ring.next = 0;
                    std::mem::take(&mut ring.slots)
                }
                Err(_) => return,
            };
            drop(evicted);
        })
        .ok();
}

fn register_rest_hook_once() {
    let register = REST_REGISTERED.try_with(|f| !f.replace(true)).unwrap_or(false);
    if register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_checkpoints);
    }
}

fn edge_sample(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    let b = s.as_bytes();
    let head = b.len().min(16);
    out[..head].copy_from_slice(&b[..head]);
    let tail = b.len().min(16);
    out[16..16 + tail].copy_from_slice(&b[b.len() - tail..]);
    out
}

fn with_checkpoints_total<R>(
    s: &str,
    content_key: u64,
    f: impl FnOnce(&[Mark], Option<usize>) -> R,
) -> R {
    if content_key == 0 || s.len() <= CHECKPOINT_STRIDE {
        return f(&[Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 }], None);
    }
    let edge = edge_sample(s);
    let (inserted, out) = CHECKPOINTS.with(|cell| {
        let mut ring = cell.borrow_mut();
        if let Some(hit) = ring
            .slots
            .iter()
            .flatten()
            .find(|c| c.content_key == content_key && c.len == s.len() && c.edge == edge)
        {
            return (false, f(hit.marks.as_slice(), Some(hit.total_usv)));
        }
        let mut marks = Vec::with_capacity(s.len() / CHECKPOINT_STRIDE + 2);
        let mut usv = 0usize;
        let mut utf16 = 0usize;
        let mut newlines = 0usize;
        let mut pos = 0usize;
        while pos < s.len() {
            marks.push(Mark { byte: pos, utf16, usv, newlines });
            let target = pos.saturating_add(CHECKPOINT_STRIDE).min(s.len());
            let end = s.floor_char_boundary(target);
            let chunk = &s[pos..end];
            if chunk.is_ascii() {
                usv += chunk.len();
                utf16 += chunk.len();
                newlines += count_newlines_slice(chunk);
            } else {
                for ch in chunk.chars() {
                    usv += 1;
                    utf16 += ch.len_utf16();
                    if ch == '\n' {
                        newlines += 1;
                    }
                }
            }
            pos = end;
            if end < target
                && let Some(ch) = s[end..].chars().next()
            {
                // Straddling multi-byte char started before `target` and is never `'\n'`;
                // consume it so the next mark lands at the first boundary `>= target`.
                usv += 1;
                utf16 += ch.len_utf16();
                pos = end + ch.len_utf8();
            }
        }
        let idx = ring.next % CHECKPOINT_SLOTS;
        ring.next = ring.next.wrapping_add(1);
        ring.slots[idx] = Some(Checkpoints {
            content_key,
            len: s.len(),
            edge,
            total_usv: usv,
            marks,
        });
        let (marks, total) = ring.slots[idx]
            .as_ref()
            .map_or((&[][..], None), |c| (c.marks.as_slice(), Some(c.total_usv)));
        (true, f(marks, total))
    });
    if inserted {
        register_rest_hook_once();
    }
    out
}

fn with_checkpoints<R>(s: &str, content_key: u64, f: impl FnOnce(&[Mark]) -> R) -> R {
    with_checkpoints_total(s, content_key, |marks, _| f(marks))
}

/// Returns the text value and self-targeted selection when `node` uses Rune's long-text protocol.
pub fn long_text<'a>(node: &NodeRef<'a>) -> Option<(Text<'a>, &'a TextSelection)> {
    if !node.is_text_input() || node.is_password_input() || node.supports_text_ranges() {
        return None;
    }
    let data = node.data();
    let selection = data.text_selection()?;
    let (id, _) = node.locate();
    if selection.anchor.node != id || selection.focus.node != id {
        return None;
    }
    Some((Text(data.value().unwrap_or("")), selection))
}

#[inline]
fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().map(char::len_utf16).sum()
    }
}

#[inline]
fn usv_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

#[inline]
fn count_newlines_slice(s: &str) -> usize {
    s.as_bytes().iter().filter(|&&b| b == b'\n').count()
}

fn count_newlines_between(s: &str, a: usize, b: usize, marks: &[Mark]) -> usize {
    if a >= b || b > s.len() {
        return 0;
    }
    if b - a <= CHECKPOINT_STRIDE || marks.len() <= 1 {
        return s.get(a..b).map_or(0, count_newlines_slice);
    }
    let ma = marks.partition_point(|m| m.byte <= a).saturating_sub(1);
    let mb = marks.partition_point(|m| m.byte <= b).saturating_sub(1);
    if mb <= ma {
        return s.get(a..b).map_or(0, count_newlines_slice);
    }
    let head_sub = s.get(marks[ma].byte..a).map_or(0, count_newlines_slice);
    let tail_add = s.get(marks[mb].byte..b).map_or(0, count_newlines_slice);
    (marks[mb].newlines + tail_add).saturating_sub(marks[ma].newlines + head_sub)
}

fn count_gap_lines(s: &str, cursor: usize, band_start: usize, marks: &[Mark]) -> usize {
    if cursor >= band_start {
        return 0;
    }
    count_newlines_between(s, cursor, band_start, marks)
        + usize::from(s.as_bytes().get(band_start - 1) != Some(&b'\n'))
}

fn nth_newline_after(s: &str, from: usize, limit: usize, nth: usize, marks: &[Mark]) -> Option<usize> {
    let sub = s.get(from..limit)?;
    if limit - from <= CHECKPOINT_STRIDE || marks.len() <= 1 {
        return sub.match_indices('\n').nth(nth).map(|(p, _)| from + p);
    }
    let m_from = marks.partition_point(|m| m.byte <= from).saturating_sub(1);
    let base_nl =
        marks[m_from].newlines + s.get(marks[m_from].byte..from).map_or(0, count_newlines_slice);
    let target_nl = base_nl.checked_add(nth)?.checked_add(1)?;
    let m_hit = marks.partition_point(|m| m.newlines < target_nl).saturating_sub(1);
    let scan_start = marks[m_hit].byte.max(from);
    if scan_start >= limit {
        return None;
    }
    let already = if scan_start == from {
        0
    } else {
        marks[m_hit].newlines.saturating_sub(base_nl)
    };
    let rem = nth.checked_sub(already)?;
    s.get(scan_start..limit)?
        .match_indices('\n')
        .nth(rem)
        .map(|(p, _)| scan_start + p)
}

/// Byte-indexed view of a long text field's value.
#[derive(Clone, Copy, Debug)]
pub struct Text<'a>(pub &'a str);

impl<'a> Text<'a> {
    #[inline]
    pub fn len(self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    /// Clamps `i` to the text length and rounds down to a valid UTF-8 character boundary.
    #[inline]
    pub fn clamp(self, i: usize) -> usize {
        self.0.floor_char_boundary(i.min(self.0.len()))
    }

    #[inline]
    pub fn slice(self, a: usize, b: usize) -> &'a str {
        let (a, b) = (self.clamp(a.min(b)), self.clamp(a.max(b)));
        self.0.get(a..b).unwrap_or("")
    }

    fn line_start(self, i: usize) -> usize {
        let i = self.clamp(i);
        self.0.get(..i).and_then(|s| s.rfind('\n')).map_or(0, |p| p + 1)
    }

    pub fn is_start(self, i: usize, unit: Unit) -> bool {
        let i = self.clamp(i);
        let s = self.0;
        match unit {
            Unit::Character => true,
            Unit::Word => {
                i == 0
                    || (s
                        .get(i..)
                        .and_then(|r| r.chars().next())
                        .is_some_and(|c| !c.is_whitespace())
                        && s.get(..i)
                            .and_then(|l| l.chars().next_back())
                            .is_some_and(char::is_whitespace))
            }
            Unit::Line | Unit::Paragraph => i == 0 || s.as_bytes().get(i - 1) == Some(&b'\n'),
            Unit::Document => i == 0,
        }
    }

    pub fn is_start_in(self, i: usize, unit: Unit, state: &DrawnState<'_>) -> bool {
        let i = self.clamp(i);
        if unit == Unit::Line && !state.lines.is_empty() {
            let vlines = visual_lines(&state.lines);
            if state.upstream_caret
                && i == state.caret_byte
                && vlines
                    .iter()
                    .any(|&(s, e)| i == e && s < e && !line_is_hard_end(self, e))
            {
                return false;
            }
            if let Some(&(s, _)) = vlines
                .iter()
                .find(|&&(s, e)| (s <= i && i < e) || (s == i && e == i))
            {
                return i == s;
            }
        }
        self.is_start(i, unit)
    }

    pub fn start_of(self, i: usize, unit: Unit) -> usize {
        let i = self.clamp(i);
        if self.is_start(i, unit) { i } else { self.prev(i, unit) }
    }

    pub fn start_of_in(self, i: usize, unit: Unit, state: &DrawnState<'_>) -> usize {
        let i = self.clamp(i);
        if self.is_start_in(i, unit, state) {
            i
        } else {
            self.prev_in(i, unit, &state.lines)
        }
    }

    pub fn next(self, i: usize, unit: Unit) -> usize {
        let i = self.clamp(i);
        let s = self.0;
        let tail = s.get(i..).unwrap_or("");
        match unit {
            Unit::Character => tail.chars().next().map_or(i, |c| i + c.len_utf8()),
            Unit::Word => {
                let mut space = false;
                for (k, c) in tail.char_indices() {
                    if c.is_whitespace() {
                        space = true;
                    } else if space {
                        return i + k;
                    }
                }
                s.len()
            }
            Unit::Line | Unit::Paragraph => tail.find('\n').map_or(s.len(), |p| i + p + 1),
            Unit::Document => s.len(),
        }
    }

    pub fn next_in(self, i: usize, unit: Unit, drawn: &[DrawnLine<'_>]) -> usize {
        let i = self.clamp(i);
        if unit != Unit::Line || drawn.is_empty() {
            return self.next(i, unit);
        }
        let vlines = visual_lines(drawn);
        if let Some(&(_, e)) = vlines.iter().find(|&&(s, e)| s <= i && i < e) {
            return e;
        }
        let nl = self.next(i, Unit::Line);
        vlines
            .iter()
            .find(|&&(s, _)| s > i && s < nl)
            .map_or(nl, |&(s, _)| s)
    }

    pub fn prev(self, i: usize, unit: Unit) -> usize {
        let i = self.clamp(i);
        let s = self.0;
        let head = s.get(..i).unwrap_or("");
        match unit {
            Unit::Character => head.chars().next_back().map_or(0, |c| i - c.len_utf8()),
            Unit::Word => {
                let mut word = None;
                for (k, c) in head.char_indices().rev() {
                    if !c.is_whitespace() {
                        word = Some(k);
                    } else if let Some(k) = word {
                        return k;
                    }
                }
                0
            }
            Unit::Line | Unit::Paragraph => {
                if i == 0 {
                    return 0;
                }
                let at = self.line_start(i);
                if at < i {
                    at
                } else {
                    self.line_start(self.clamp(i - 1))
                }
            }
            Unit::Document => 0,
        }
    }

    pub fn prev_in(self, i: usize, unit: Unit, drawn: &[DrawnLine<'_>]) -> usize {
        let i = self.clamp(i);
        if unit != Unit::Line || drawn.is_empty() || i == 0 {
            return self.prev(i, unit);
        }
        let vlines = visual_lines(drawn);
        if let Some(&(s, _)) = vlines.iter().rfind(|&&(s, e)| s < i && i <= e) {
            return s;
        }
        if vlines.iter().any(|&(s, _)| s == i) {
            if let Some(&(ps, _)) = vlines.iter().rfind(|&&(s, e)| e == i && s < i) {
                return ps;
            }
            return self.prev(i, Unit::Line);
        }
        let p = self.prev(i, Unit::Line);
        vlines
            .iter()
            .rfind(|&&(s, _)| s >= p && s < i)
            .map_or(p, |&(s, _)| s)
    }

    pub fn step_in(self, i: usize, unit: Unit, count: i32, drawn: &[DrawnLine<'_>]) -> (usize, i32) {
        let mut i = self.clamp(i);
        if count == 0 {
            return (i, 0);
        }
        let mut moved = 0i32;
        let steps = count.unsigned_abs();
        for _ in 0..steps {
            if (count > 0 && i == self.len()) || (count < 0 && i == 0) {
                break;
            }
            let next_i = if count > 0 {
                self.next_in(i, unit, drawn)
            } else {
                self.prev_in(i, unit, drawn)
            };
            if next_i == i {
                break;
            }
            i = next_i;
            moved = moved.saturating_add(1);
        }
        (i, if count < 0 { -moved } else { moved })
    }

    /// Byte range `(start, end)` of the `unit` containing byte offset `at`.
    pub fn range_at_offset(self, at: usize, unit: Unit, state: &DrawnState<'_>) -> (usize, usize) {
        let at = self.clamp(at);
        let start = self.start_of_in(at, unit, state);
        let end = self.next_in(start, unit, &state.lines);
        (start, end)
    }

    /// Zero-based line holding byte `i`, counting drawn wrapped lines visually.
    pub fn line_of_in(self, i: usize, state: &DrawnState<'_>) -> usize {
        let i = self.clamp(i);
        let s = self.0;
        let vlines = visual_lines(&state.lines);
        let bs = bands(&vlines);
        with_checkpoints(s, state.content_key, |marks| {
            if bs.is_empty() {
                return count_newlines_between(s, 0, i, marks);
            }
            let mut lines = 0usize;
            let mut cursor = 0usize;
            for b in &bs {
                if i < b.start {
                    return lines + count_newlines_between(s, cursor, i, marks);
                }
                lines += count_gap_lines(s, cursor, b.start, marks);
                let band_slice = &vlines[b.first..b.first + b.count];
                let has_trailing_empty =
                    band_slice.last().is_some_and(|&(vs, ve)| vs == b.end && ve == b.end);
                let in_band_at_end = i == b.end
                    && b.end == s.len()
                    && (has_trailing_empty || !line_is_hard_end(self, b.end));
                if i < b.end
                    || in_band_at_end
                    || (state.upstream_caret
                        && i == state.caret_byte
                        && i == b.end
                        && b.start < b.end
                        && !line_is_hard_end(self, b.end))
                {
                    if state.upstream_caret
                        && i == state.caret_byte
                        && let Some(sub) = band_slice
                            .iter()
                            .position(|&(vs, ve)| i == ve && vs < ve && !line_is_hard_end(self, ve))
                    {
                        return lines + sub;
                    }
                    let sub = band_slice.iter().rposition(|&(vs, _)| vs <= i).unwrap_or(0);
                    return lines + sub;
                }
                lines += b.count;
                cursor = b.end;
            }
            lines + count_newlines_between(s, cursor, i, marks)
        })
    }

    /// Byte span `(start, end)` of visual line `n`.
    pub fn line_in(self, n: usize, state: &DrawnState<'_>) -> Option<(usize, usize)> {
        let s = self.0;
        let vlines = visual_lines(&state.lines);
        let bs = bands(&vlines);
        with_checkpoints(s, state.content_key, |marks| {
            if bs.is_empty() {
                let start = if n == 0 {
                    0
                } else {
                    nth_newline_after(s, 0, s.len(), n - 1, marks)? + 1
                };
                return Some((start, self.next(start, Unit::Line)));
            }
            let mut rem = n;
            let mut cursor = 0usize;
            for b in &bs {
                let gap_lines = count_gap_lines(s, cursor, b.start, marks);
                if rem < gap_lines {
                    let start = if rem == 0 {
                        cursor
                    } else {
                        nth_newline_after(s, cursor, b.start, rem - 1, marks)? + 1
                    };
                    return Some((start, self.next(start, Unit::Line).min(b.start)));
                }
                rem -= gap_lines;
                if rem < b.count {
                    return Some(vlines[b.first + rem]);
                }
                rem -= b.count;
                cursor = b.end;
            }
            let drawn_has_end_empty =
                vlines.last().is_some_and(|&(vs, ve)| vs == s.len() && ve == s.len());
            if cursor >= s.len() {
                if !drawn_has_end_empty && line_is_hard_end(self, s.len()) && rem == 0 {
                    return Some((s.len(), s.len()));
                }
                return None;
            }
            let start = if rem == 0 {
                cursor
            } else {
                nth_newline_after(s, cursor, s.len(), rem - 1, marks)? + 1
            };
            Some((start, self.next(start, Unit::Line)))
        })
    }

    pub fn utf16_with(self, i: usize, key: u64) -> usize {
        let i = self.clamp(i);
        with_checkpoints(self.0, key, |marks| {
            let idx = marks.partition_point(|m| m.byte <= i).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 });
            m.utf16 + self.0.get(m.byte..i).map_or(0, utf16_len)
        })
    }

    #[inline]
    pub fn utf16(self, i: usize) -> usize {
        self.utf16_with(i, 0)
    }

    pub fn utf16_span_with(self, a: usize, b: usize, key: u64) -> (usize, usize) {
        let (a, b) = (self.clamp(a.min(b)), self.clamp(a.max(b)));
        let start = self.utf16_with(a, key);
        let len = if b - a <= CHECKPOINT_STRIDE {
            self.0.get(a..b).map_or(0, utf16_len)
        } else {
            self.utf16_with(b, key).saturating_sub(start)
        };
        (start, len)
    }

    #[inline]
    pub fn utf16_span(self, a: usize, b: usize) -> (usize, usize) {
        self.utf16_span_with(a, b, 0)
    }

    pub fn from_utf16_with(self, units: usize, key: u64) -> usize {
        with_checkpoints(self.0, key, |marks| {
            let idx = marks.partition_point(|m| m.utf16 <= units).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 });
            let mut seen = m.utf16;
            let tail = self.0.get(m.byte..).unwrap_or("");
            for (k, c) in tail.char_indices() {
                if seen >= units {
                    return m.byte + k;
                }
                seen += c.len_utf16();
            }
            self.0.len()
        })
    }

    #[inline]
    pub fn from_utf16(self, units: usize) -> usize {
        self.from_utf16_with(units, 0)
    }

    pub fn usv_count_with(self, key: u64) -> usize {
        with_checkpoints_total(self.0, key, |_, total| total.unwrap_or_else(|| usv_len(self.0)))
    }

    pub fn usv_with(self, i: usize, key: u64) -> usize {
        let i = self.clamp(i);
        if i == 0 {
            return 0;
        }
        with_checkpoints_total(self.0, key, |marks, total| {
            if i == self.0.len()
                && let Some(total) = total
            {
                return total;
            }
            let idx = marks.partition_point(|m| m.byte <= i).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 });
            m.usv + self.0.get(m.byte..i).map_or(0, usv_len)
        })
    }

    #[inline]
    pub fn usv(self, i: usize) -> usize {
        self.usv_with(i, 0)
    }

    pub fn usv_span_with(self, a: usize, b: usize, key: u64) -> (usize, usize) {
        let (a, b) = (self.clamp(a.min(b)), self.clamp(a.max(b)));
        let start = self.usv_with(a, key);
        let len = if b - a <= CHECKPOINT_STRIDE {
            self.0.get(a..b).map_or(0, usv_len)
        } else {
            self.usv_with(b, key).saturating_sub(start)
        };
        (start, len)
    }

    #[inline]
    pub fn usv_span(self, a: usize, b: usize) -> (usize, usize) {
        self.usv_span_with(a, b, 0)
    }

    pub fn from_usv_with(self, count: usize, key: u64) -> usize {
        with_checkpoints(self.0, key, |marks| {
            let idx = marks.partition_point(|m| m.usv <= count).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 });
            let tail = self.0.get(m.byte..).unwrap_or("");
            for (seen, (k, _)) in (m.usv..).zip(tail.char_indices()) {
                if seen >= count {
                    return m.byte + k;
                }
            }
            self.0.len()
        })
    }

    #[inline]
    pub fn from_usv(self, count: usize) -> usize {
        self.from_usv_with(count, 0)
    }

    /// Converts Unicode scalar value index `target` to a UTF-8 byte offset, returning `None`
    /// when `target` exceeds the text's USV count.
    pub fn checked_from_usv_with(self, target: usize, key: u64) -> Option<usize> {
        if target == 0 {
            return Some(0);
        }
        with_checkpoints_total(self.0, key, |marks, total| {
            if let Some(total) = total {
                if target > total {
                    return None;
                }
                if target == total {
                    return Some(self.0.len());
                }
            }
            let idx = marks.partition_point(|m| m.usv <= target).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, utf16: 0, usv: 0, newlines: 0 });
            let mut seen = m.usv;
            let tail = self.0.get(m.byte..).unwrap_or("");
            for (k, _) in tail.char_indices() {
                if seen == target {
                    return Some(m.byte + k);
                }
                seen += 1;
            }
            (seen == target).then_some(self.0.len())
        })
    }
}

/// Helper for callers constructing self-targeted long-text selections.
#[inline]
pub fn long_text_selection(node: NodeId, anchor: usize, focus: usize) -> TextSelection {
    TextSelection {
        anchor: crate::roles::TextPosition { node, character_index: anchor },
        focus: crate::roles::TextPosition { node, character_index: focus },
    }
}

#[cfg(test)]
#[path = "long_text_tests.rs"]
mod tests;