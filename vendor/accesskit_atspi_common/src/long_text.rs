// Rune (vendor/accesskit_atspi_common.patch): a text field too long for its toolkit to publish
// text runs (Rune stops at 64 KiB) keeps its AT-SPI Text / EditableText interfaces and selection.
// The toolkit marks such a field by putting its selection on the field itself, as UTF-8 byte
// offsets into its value, and publishes a single GenericContainer (`class_name = "\x1frune-lines"`)
// holding one GenericContainer child (`class_name = "\x1frune-line"`,
// `author_id = "<start>:<end>"`) per drawn visual line. Offsets are translated on demand between
// UTF-8 bytes and AT-SPI Unicode scalar value (USV) indices without materializing per-character
// glyph bounds for off-screen text, using 64 KiB checkpoints keyed by the field's content key.

use std::cell::RefCell;

use accesskit::{Point, Rect, Role, TextDirection, TextSelection};
use accesskit_consumer::NodeRef;
use atspi_common::Granularity;

use crate::Error;

const LINES_BOX_CLASS: &str = "\x1frune-lines";
const LINE_CLASS: &str = "\x1frune-line";
const CHECKPOINT_STRIDE: usize = 65_536;
const CHECKPOINT_SLOTS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    Character,
    Word,
    Line,
    Paragraph,
}

/// One visual line currently drawn on screen for a long field.
#[derive(Clone, Copy)]
pub(crate) struct DrawnLine<'a> {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) node: NodeRef<'a>,
}

/// All drawn-line metadata published on `node` for the current tree snapshot.
pub(crate) struct DrawnState<'a> {
    pub(crate) lines: Vec<DrawnLine<'a>>,
    pub(crate) upstream_caret: bool,
    pub(crate) caret_byte: usize,
}

#[derive(Clone, Copy)]
struct Mark {
    byte: usize,
    usv: usize,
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

thread_local! {
    static CHECKPOINTS: RefCell<CheckpointRing> = const {
        RefCell::new(CheckpointRing {
            slots: [None, None, None, None],
            next: 0,
        })
    };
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

fn usv_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

fn with_checkpoints<R>(
    s: &str,
    content_key: u64,
    f: impl FnOnce(&[Mark], Option<usize>) -> R,
) -> R {
    if content_key == 0 || s.len() <= CHECKPOINT_STRIDE {
        return f(&[Mark { byte: 0, usv: 0 }], None);
    }
    let edge = edge_sample(s);
    CHECKPOINTS.with(|cell| {
        let mut ring = cell.borrow_mut();
        if let Some(hit) = ring.slots.iter().flatten().find(|c| {
            c.content_key == content_key && c.len == s.len() && c.edge == edge
        }) {
            return f(hit.marks.as_slice(), Some(hit.total_usv));
        }
        let mut marks = Vec::with_capacity(s.len() / CHECKPOINT_STRIDE + 2);
        marks.push(Mark { byte: 0, usv: 0 });
        let mut usv = 0usize;
        let mut next_at = CHECKPOINT_STRIDE;
        for (k, _) in s.char_indices() {
            if k >= next_at {
                marks.push(Mark { byte: k, usv });
                next_at = k + CHECKPOINT_STRIDE;
            }
            usv += 1;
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
        f(marks, total)
    })
}

pub(crate) fn to_atspi_offset(index: usize) -> Result<i32, Error> {
    index.try_into().map_err(|_| Error::TooManyCharacters)
}

/// The value and selection a long field's text ranges are answered from.
pub(crate) fn long_text<'a>(node: &NodeRef<'a>) -> Option<(Text<'a>, &'a TextSelection)> {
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

/// Content fingerprint from Rune's `\x1frune-lines` child container, or `0` when absent.
pub(crate) fn content_key(node: &NodeRef) -> u64 {
    let Some(box_node) = node.children().find(|c| {
        c.role() == Role::GenericContainer && c.data().class_name() == Some(LINES_BOX_CLASS)
    }) else {
        return 0;
    };
    box_node
        .author_id()
        .and_then(|s| s.split_once(':'))
        .and_then(|(k, _)| u64::from_str_radix(k, 16).ok())
        .unwrap_or(0)
}

/// Drawn visual lines Rune attached to `node` inside its `\x1frune-lines` container, sorted and
/// strictly non-overlapping.
pub(crate) fn drawn_state<'a>(node: &NodeRef<'a>, text: Text<'a>) -> DrawnState<'a> {
    let caret_byte = node
        .data()
        .text_selection()
        .map_or(0, |s| text.clamp(s.focus.character_index));
    let Some(box_node) = node.children().find(|c| {
        c.role() == Role::GenericContainer && c.data().class_name() == Some(LINES_BOX_CLASS)
    }) else {
        return DrawnState {
            lines: Vec::new(),
            upstream_caret: false,
            caret_byte,
        };
    };
    let upstream_caret = box_node
        .author_id()
        .and_then(|s| s.split_once(':'))
        .is_some_and(|(_, u)| u == "1");

    let mut raw = Vec::new();
    for child in box_node.children() {
        if child.role() != Role::GenericContainer || child.data().class_name() != Some(LINE_CLASS) {
            continue;
        }
        let Some((a, b)) = child.author_id().and_then(|id| id.split_once(':')) else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) else {
            continue;
        };
        let start = text.clamp(a);
        let end = text.clamp(b).max(start);
        raw.push(DrawnLine {
            start,
            end,
            node: child,
        });
    }
    raw.sort_by_key(|d| (d.start, d.end));
    let mut lines: Vec<DrawnLine<'a>> = Vec::new();
    for d in raw {
        if let Some(prev) = lines.last()
            && (d.start < prev.end || (d.start == prev.start && d.end == prev.end))
        {
            continue;
        }
        lines.push(d);
    }
    DrawnState {
        lines,
        upstream_caret,
        caret_byte,
    }
}

fn continues_prev(drawn: &[DrawnLine], k: usize) -> bool {
    k > 0
        && drawn[k].node.data().previous_on_line().is_some()
        && drawn[k - 1].end == drawn[k].start
}

fn continues_next(drawn: &[DrawnLine], k: usize) -> bool {
    k + 1 < drawn.len()
        && drawn[k].node.data().next_on_line().is_some()
        && drawn[k + 1].start == drawn[k].end
}

/// Visual-line byte spans `(start, end)` formed by merging adjacent `DrawnLine` segments linked
/// by `previous_on_line`/`next_on_line` (e.g. a visual line split at spelling boundaries).
fn visual_lines(drawn: &[DrawnLine]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(drawn.len());
    for (k, d) in drawn.iter().enumerate() {
        if continues_prev(drawn, k)
            && let Some(last) = out.last_mut()
        {
            last.1 = d.end;
        } else {
            out.push((d.start, d.end));
        }
    }
    out
}

/// Merged contiguous UTF-8 byte spans of drawn segments marked `is_spelling_error()`.
fn spelling_spans(drawn: &[DrawnLine]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for d in drawn {
        if d.start < d.end && d.node.data().is_spelling_error() {
            if let Some(last) = out.last_mut()
                && last.1 == d.start
            {
                last.1 = d.end;
            } else {
                out.push((d.start, d.end));
            }
        }
    }
    out
}

/// Contiguous `(start, end, is_spelling_error)` UTF-8 byte span containing byte offset `at`.
pub(crate) fn spelling_run_at(
    drawn: &[DrawnLine],
    text_len: usize,
    at: usize,
) -> (usize, usize, bool) {
    let at = at.min(text_len);
    let spans = spelling_spans(drawn);
    if spans.is_empty() {
        return (0, text_len, false);
    }
    if at == text_len {
        if let Some(&(ea, eb)) = spans.last() {
            if eb == text_len {
                return (ea, eb, true);
            }
            return (eb, text_len, false);
        }
        return (0, text_len, false);
    }
    let idx = spans.partition_point(|&(_, eb)| eb <= at);
    if let Some(&(ea, eb)) = spans.get(idx)
        && ea <= at
    {
        return (ea, eb, true);
    }
    let start = if idx > 0 { spans[idx - 1].1 } else { 0 };
    let end = spans.get(idx).map_or(text_len, |&(ea, _)| ea);
    (start, end, false)
}

fn line_is_rtl(line: &NodeRef) -> bool {
    line.data().text_direction() == Some(TextDirection::RightToLeft)
}

fn line_is_hard_end(text: Text, end: usize) -> bool {
    end > 0 && text.0.as_bytes().get(end - 1) == Some(&b'\n')
}

fn caret_x_in_line(line: &NodeRef, rel_byte: usize, trailing_edge: bool) -> f64 {
    let data = line.data();
    let rtl = line_is_rtl(line);
    let w = data.bounds().map_or(0.0, |r| r.width());
    if trailing_edge {
        return if rtl { 0.0 } else { w };
    }
    let lengths = data.character_lengths();
    let positions = data.character_positions().unwrap_or(&[]);
    let widths = data.character_widths().unwrap_or(&[]);
    if lengths.is_empty() || positions.len() < lengths.len() || widths.len() < lengths.len() {
        return if (rel_byte == 0) != rtl { 0.0 } else { w };
    }
    let mut seen = 0usize;
    for (k, &len) in lengths.iter().enumerate() {
        let next = seen + usize::from(len);
        if rel_byte < next || (rel_byte == seen && len == 0) {
            let x0 = f64::from(positions[k]);
            let x1 = x0 + f64::from(widths[k]);
            let cluster_rtl = if k + 1 < lengths.len() && widths[k] > 0.0 && widths[k + 1] > 0.0 {
                positions[k + 1] < positions[k]
            } else if k > 0 && widths[k] > 0.0 && widths[k - 1] > 0.0 {
                positions[k] < positions[k - 1]
            } else {
                rtl
            };
            return if cluster_rtl { x1 } else { x0 };
        }
        seen = next;
    }
    if rtl { 0.0 } else { w }
}

fn span_x_in_line(line: &NodeRef, rel_start: usize, rel_end: usize) -> (f64, f64) {
    let data = line.data();
    let w = data.bounds().map_or(0.0, |r| r.width());
    let lengths = data.character_lengths();
    let positions = data.character_positions().unwrap_or(&[]);
    let widths = data.character_widths().unwrap_or(&[]);
    if lengths.is_empty() || positions.len() < lengths.len() || widths.len() < lengths.len() {
        return (0.0, w);
    }
    let mut seen = 0usize;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    for (k, &len) in lengths.iter().enumerate() {
        let next = seen + usize::from(len);
        if next > rel_start && seen < rel_end {
            let x0 = f64::from(positions[k]);
            let x1 = x0 + f64::from(widths[k]).max(0.0);
            min_x = min_x.min(x0);
            max_x = max_x.max(x1);
        }
        seen = next;
    }
    if min_x.is_finite() && max_x.is_finite() {
        (min_x, max_x.max(min_x))
    } else {
        let x = caret_x_in_line(line, rel_start, false);
        (x, x)
    }
}

/// Transformed bounding boxes (in root/window coordinates, matching AccessKit's
/// `Range::bounding_boxes`) for the drawn portion of `a..b`. Off-screen bytes have no box.
pub(crate) fn bounding_boxes(node: &NodeRef, text: Text, a: usize, b: usize) -> Vec<Rect> {
    let (a, b) = (text.clamp(a.min(b)), text.clamp(a.max(b)));
    let state = drawn_state(node, text);
    let drawn = &state.lines;
    if drawn.is_empty() {
        return Vec::new();
    }
    if a == b {
        if state.upstream_caret
            && a == state.caret_byte
            && let Some((_, d)) = drawn
                .iter()
                .enumerate()
                .find(|&(k, d)| {
                    a == d.end
                        && d.start < d.end
                        && !continues_next(drawn, k)
                        && !line_is_hard_end(text, d.end)
                })
            && let Some(mut rect) = d.node.data().bounds()
        {
            let x = caret_x_in_line(&d.node, a - d.start, true);
            let left = rect.x0 + x;
            rect.x0 = left;
            rect.x1 = left;
            return vec![d.node.transform().transform_rect_bbox(rect)];
        }
        let hit = drawn.iter().enumerate().find(|&(k, d)| {
            (d.start <= a && a < d.end)
                || (d.start == a && d.end == a)
                || (a == d.end
                    && !line_is_hard_end(text, d.end)
                    && drawn.get(k + 1).is_none_or(|nx| nx.start != a))
        });
        let Some((_, d)) = hit else {
            return Vec::new();
        };
        let Some(mut rect) = d.node.data().bounds() else {
            return Vec::new();
        };
        let x = caret_x_in_line(&d.node, a.saturating_sub(d.start), false);
        let left = rect.x0 + x;
        rect.x0 = left;
        rect.x1 = left;
        return vec![d.node.transform().transform_rect_bbox(rect)];
    }
    let mut out = Vec::new();
    for d in drawn {
        let ov_start = a.max(d.start);
        let ov_end = b.min(d.end);
        if ov_start >= ov_end {
            continue;
        }
        let Some(mut rect) = d.node.data().bounds() else {
            continue;
        };
        if ov_start > d.start || ov_end < d.end {
            let orig_left = rect.x0;
            let (x0, x1) = span_x_in_line(&d.node, ov_start - d.start, ov_end - d.start);
            rect.x0 = orig_left + x0;
            rect.x1 = orig_left + x1;
        }
        out.push(d.node.transform().transform_rect_bbox(rect));
    }
    out
}

/// Byte offset in `text` at `point` (in `node`'s local coordinate space), using containment inside
/// the nearest drawn visual line.
pub(crate) fn byte_at_point(node: &NodeRef, text: Text, point: Point) -> Option<usize> {
    let drawn = drawn_state(node, text).lines;
    let d = drawn.iter().min_by(|a, b| {
        let dist = |ln: &DrawnLine| match ln.node.data().bounds() {
            Some(r) => {
                let dy = if point.y < r.y0 {
                    r.y0 - point.y
                } else if point.y > r.y1 {
                    point.y - r.y1
                } else {
                    0.0
                };
                let dx = if point.x < r.x0 {
                    r.x0 - point.x
                } else if point.x > r.x1 {
                    point.x - r.x1
                } else {
                    0.0
                };
                (dy, dx)
            }
            None => (f64::INFINITY, f64::INFINITY),
        };
        let (ya, xa) = dist(a);
        let (yb, xb) = dist(b);
        ya.total_cmp(&yb).then_with(|| xa.total_cmp(&xb))
    })?;
    let bounds = d.node.data().bounds()?;
    let rel_x = (point.x - bounds.x0) as f32;
    let data = d.node.data();
    let rtl = line_is_rtl(&d.node);
    let lengths = data.character_lengths();
    let positions = data.character_positions().unwrap_or(&[]);
    let widths = data.character_widths().unwrap_or(&[]);
    if lengths.is_empty() || positions.len() < lengths.len() || widths.len() < lengths.len() {
        return Some(d.start);
    }
    let mut byte_off = 0usize;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for k in 0..lengths.len() {
        let w = widths[k];
        let x0 = positions[k];
        let x1 = x0 + w;
        if w > 0.0 {
            min_x = min_x.min(x0);
            max_x = max_x.max(x1);
            if rel_x >= x0 && rel_x < x1 {
                return Some(text.clamp(d.start + byte_off));
            }
        }
        byte_off += usize::from(lengths[k]);
    }
    let trim = if d.end >= d.start + 2 && text.0.as_bytes().get(d.end - 2..d.end) == Some(b"\r\n") {
        2
    } else if d.end > d.start && text.0.as_bytes().get(d.end - 1) == Some(&b'\n') {
        1
    } else {
        0
    };
    let line_end = text.clamp(d.end.saturating_sub(trim)).max(d.start);
    let leading = if rtl {
        rel_x >= max_x
    } else {
        rel_x <= min_x
    };
    if leading {
        Some(d.start)
    } else {
        Some(line_end)
    }
}

/// Byte range `(start, end)` for an AT-SPI `GetStringAtOffset` / `GetCharacterExtents` request.
pub(crate) fn range_at_offset(
    node: &NodeRef,
    text: Text,
    offset: i32,
    granularity: Granularity,
    key: u64,
) -> Result<(usize, usize), Error> {
    let at = text
        .byte_at_offset(offset, key)
        .ok_or(Error::IndexOutOfRange)?;
    match granularity {
        Granularity::Char => {
            let end = if at == text.len() {
                at
            } else {
                text.next(at, Unit::Character)
            };
            Ok((at, end))
        }
        Granularity::Word => {
            let start = text.start_of(at, Unit::Word);
            Ok((start, text.next(start, Unit::Word)))
        }
        Granularity::Line => {
            let state = drawn_state(node, text);
            let start = text.start_of_in(at, Unit::Line, &state);
            Ok((start, text.next_in(start, Unit::Line, &state.lines)))
        }
        Granularity::Paragraph => {
            let start = text.start_of(at, Unit::Paragraph);
            Ok((start, text.next(start, Unit::Paragraph)))
        }
        Granularity::Sentence => Err(Error::UnsupportedTextGranularity),
    }
}

/// UTF-8 byte view of a long field's value with USV-offset conversions for AT-SPI.
#[derive(Clone, Copy)]
pub(crate) struct Text<'a>(pub(crate) &'a str);

impl<'a> Text<'a> {
    pub(crate) fn len(self) -> usize {
        self.0.len()
    }

    /// `i`, clamped within the text and snapped back to a UTF-8 character boundary.
    pub(crate) fn clamp(self, i: usize) -> usize {
        self.0.floor_char_boundary(i.min(self.0.len()))
    }

    pub(crate) fn slice(self, a: usize, b: usize) -> &'a str {
        let (a, b) = (self.clamp(a.min(b)), self.clamp(a.max(b)));
        self.0.get(a..b).unwrap_or("")
    }

    pub(crate) fn usv_count(self, key: u64) -> usize {
        with_checkpoints(self.0, key, |_, total| {
            total.unwrap_or_else(|| usv_len(self.0))
        })
    }

    pub(crate) fn usv_at_byte(self, byte: usize, key: u64) -> usize {
        let byte = self.clamp(byte);
        if byte == 0 {
            return 0;
        }
        with_checkpoints(self.0, key, |marks, total| {
            if byte == self.0.len()
                && let Some(total) = total
            {
                return total;
            }
            let idx = marks.partition_point(|m| m.byte <= byte).saturating_sub(1);
            let m = marks
                .get(idx)
                .copied()
                .unwrap_or(Mark { byte: 0, usv: 0 });
            m.usv + self.0.get(m.byte..byte).map_or(0, usv_len)
        })
    }

    /// Ordered USV offsets `(start, end)` for byte endpoints `a` and `b`.
    pub(crate) fn usv_span(self, a: usize, b: usize, key: u64) -> (usize, usize) {
        let (a, b) = (self.clamp(a.min(b)), self.clamp(a.max(b)));
        let start = self.usv_at_byte(a, key);
        let end = if b - a <= CHECKPOINT_STRIDE {
            start + self.0.get(a..b).map_or(0, usv_len)
        } else {
            self.usv_at_byte(b, key)
        };
        (start, end)
    }

    pub(crate) fn byte_at_usv(self, target: usize, key: u64) -> Option<usize> {
        if target == 0 {
            return Some(0);
        }
        with_checkpoints(self.0, key, |marks, total| {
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
                .unwrap_or(Mark { byte: 0, usv: 0 });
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

    pub(crate) fn byte_at_offset(self, offset: i32, key: u64) -> Option<usize> {
        let index: usize = offset.try_into().ok()?;
        self.byte_at_usv(index, key)
    }

    /// Matches `util::text_range_from_offsets`: `-1` end means document end, and `start >= end`
    /// collapses to the degenerate range `(end, end)`.
    pub(crate) fn byte_range_from_offsets(
        self,
        start_offset: i32,
        end_offset: i32,
        key: u64,
    ) -> Option<(usize, usize)> {
        let start = self.byte_at_offset(start_offset, key)?;
        let end = if end_offset == -1 {
            self.len()
        } else {
            self.byte_at_offset(end_offset, key)?
        };
        let start = if start >= end { end } else { start };
        Some((start, end))
    }

    fn line_start(self, i: usize) -> usize {
        let i = self.clamp(i);
        self.0
            .get(..i)
            .and_then(|s| s.rfind('\n'))
            .map_or(0, |p| p + 1)
    }

    fn is_start(self, i: usize, unit: Unit) -> bool {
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
        }
    }

    fn is_start_in(self, i: usize, unit: Unit, state: &DrawnState) -> bool {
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

    fn start_of(self, i: usize, unit: Unit) -> usize {
        let i = self.clamp(i);
        if self.is_start(i, unit) {
            i
        } else {
            self.prev(i, unit)
        }
    }

    fn start_of_in(self, i: usize, unit: Unit, state: &DrawnState) -> usize {
        let i = self.clamp(i);
        if self.is_start_in(i, unit, state) {
            i
        } else {
            self.prev_in(i, unit, &state.lines)
        }
    }

    fn next(self, i: usize, unit: Unit) -> usize {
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
        }
    }

    fn next_in(self, i: usize, unit: Unit, drawn: &[DrawnLine]) -> usize {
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

    fn prev(self, i: usize, unit: Unit) -> usize {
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
        }
    }

    fn prev_in(self, i: usize, unit: Unit, drawn: &[DrawnLine]) -> usize {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Adapter, AdapterCallback, AppContext, CoordType, Event, InterfaceSet, ObjectEvent,
        PlatformNode, Rect as AtspiRect, WindowBounds,
    };
    use accesskit::{
        Action, ActionData, ActionHandler, ActionRequest, Node, NodeId, TextPosition, TreeId,
        TreeInfo, TreeUpdate,
    };
    use accesskit_consumer::FullNodeId;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, PartialEq, Eq)]
    enum TextEv {
        SelectionChanged,
        CaretMoved(i32),
        Inserted(i32, i32, String),
        Removed(i32, i32, String),
    }

    struct CaptureEvents {
        events: Arc<Mutex<Vec<TextEv>>>,
    }

    impl AdapterCallback for CaptureEvents {
        fn register_interfaces(&self, _: &Adapter, _: FullNodeId, _: InterfaceSet) {}
        fn unregister_interfaces(&self, _: &Adapter, _: FullNodeId, _: InterfaceSet) {}
        fn emit_event(&self, _: &Adapter, event: Event) {
            let Event::Object { event, .. } = event else {
                return;
            };
            let mut log = self.events.lock().unwrap();
            match event {
                ObjectEvent::TextSelectionChanged => log.push(TextEv::SelectionChanged),
                ObjectEvent::CaretMoved(offset) => log.push(TextEv::CaretMoved(offset)),
                ObjectEvent::TextInserted {
                    start_index,
                    length,
                    content,
                } => log.push(TextEv::Inserted(start_index, length, content)),
                ObjectEvent::TextRemoved {
                    start_index,
                    length,
                    content,
                } => log.push(TextEv::Removed(start_index, length, content)),
                _ => {}
            }
        }
    }

    struct CaptureActions {
        actions: Arc<Mutex<Vec<ActionRequest>>>,
    }

    impl ActionHandler for CaptureActions {
        fn do_action(&mut self, request: ActionRequest) {
            self.actions.lock().unwrap().push(request);
        }
    }

    fn make_long_field(
        value: &str,
        anchor: usize,
        focus: usize,
        key: u64,
        drawn: &[(usize, usize, Rect)],
    ) -> Vec<(NodeId, Node)> {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value(value);
        field.set_text_selection(TextSelection {
            anchor: TextPosition {
                node: NodeId(1),
                character_index: anchor,
            },
            focus: TextPosition {
                node: NodeId(1),
                character_index: focus,
            },
        });
        field.set_children(vec![NodeId(2)]);

        let mut lbox = Node::new(Role::GenericContainer);
        lbox.set_class_name(LINES_BOX_CLASS);
        lbox.set_author_id(format!("{key:x}:0"));
        let mut child_ids = Vec::with_capacity(drawn.len());
        let mut nodes = vec![(NodeId(0), root), (NodeId(1), field)];
        let mut line_nodes = Vec::with_capacity(drawn.len());
        for (idx, &(start, end, bounds)) in drawn.iter().enumerate() {
            let lid = NodeId(100 + idx as u64);
            child_ids.push(lid);
            let mut ln = Node::new(Role::GenericContainer);
            ln.set_class_name(LINE_CLASS);
            ln.set_author_id(format!("{start}:{end}"));
            ln.set_bounds(bounds);
            let slice = &value[start..end];
            let lengths: Vec<u8> = slice.chars().map(|c| c.len_utf8() as u8).collect();
            let count = lengths.len().max(1) as f32;
            let cw = bounds.width() as f32 / count;
            let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * cw).collect();
            let widths: Vec<f32> = vec![cw; lengths.len()];
            ln.set_character_lengths(lengths);
            ln.set_character_positions(positions);
            ln.set_character_widths(widths);
            line_nodes.push((lid, ln));
        }
        lbox.set_children(child_ids);
        nodes.push((NodeId(2), lbox));
        nodes.extend(line_nodes);
        nodes
    }

    fn make_short_field(value: &str, anchor_char: usize, focus_char: usize) -> Vec<(NodeId, Node)> {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value(value);
        field.set_children(vec![NodeId(10)]);
        field.set_text_selection(TextSelection {
            anchor: TextPosition {
                node: NodeId(10),
                character_index: anchor_char,
            },
            focus: TextPosition {
                node: NodeId(10),
                character_index: focus_char,
            },
        });

        let mut run = Node::new(Role::TextRun);
        run.set_value(value);
        let lengths: Vec<u8> = value.chars().map(|c| c.len_utf8() as u8).collect();
        let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * 8.0).collect();
        let widths: Vec<f32> = vec![8.0; lengths.len()];
        run.set_bounds(Rect::new(0.0, 0.0, lengths.len() as f64 * 8.0, 16.0));
        run.set_character_lengths(lengths);
        run.set_character_positions(positions);
        run.set_character_widths(widths);
        run.set_word_starts(vec![0]);

        vec![(NodeId(0), root), (NodeId(1), field), (NodeId(10), run)]
    }

    fn build(
        nodes: Vec<(NodeId, Node)>,
        focus: NodeId,
    ) -> (
        Adapter,
        PlatformNode,
        Arc<Mutex<Vec<TextEv>>>,
        Arc<Mutex<Vec<ActionRequest>>>,
    ) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let actions = Arc::new(Mutex::new(Vec::new()));
        let app_context = AppContext::new(None);
        let adapter = Adapter::new(
            &app_context,
            CaptureEvents {
                events: events.clone(),
            },
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus,
            },
            true,
            WindowBounds::default(),
            CaptureActions {
                actions: actions.clone(),
            },
        );
        let field_id = adapter
            .platform_node(adapter.root_id())
            .child_at_index(0)
            .unwrap()
            .unwrap();
        let field = adapter.platform_node(field_id);
        (adapter, field, events, actions)
    }

    #[test]
    fn long_field_selection_direction_and_non_ascii_usv_offsets() {
        // Multi-byte text past CHECKPOINT_STRIDE (65,536 bytes): 2-byte é, 3-byte 中, 4-byte 🦀.
        let unit = "héllo 🦀 中文\n";
        let prefix = unit.repeat(4_500);
        assert!(prefix.len() > CHECKPOINT_STRIDE);
        let target = "café 🦀 world";
        let full = format!("{prefix}{target}");
        let prefix_usv = prefix.chars().count() as i32;

        // Forward selection over "é 🦀" inside `target`: bytes 3..10 relative to `prefix.len()`.
        let sel_a = prefix.len() + "caf".len();
        let sel_b = sel_a + "é 🦀".len();
        let drawn_rect = Rect::new(10.0, 20.0, 130.0, 40.0);
        let (mut adapter, field, events, actions) = build(
            make_long_field(&full, sel_a, sel_b, 0x1234, &[(prefix.len(), full.len(), drawn_rect)]),
            NodeId(1),
        );

        assert!(field.supports_text().unwrap());
        assert!(field.supports_editable_text().unwrap());
        assert_eq!(field.character_count().unwrap(), full.chars().count() as i32);
        assert_eq!(field.n_selections().unwrap(), 1);
        assert_eq!(field.selection(0).unwrap(), (prefix_usv + 3, prefix_usv + 6));
        assert_eq!(field.caret_offset().unwrap(), prefix_usv + 6);
        assert_eq!(field.text(prefix_usv + 3, prefix_usv + 6).unwrap(), "é 🦀");
        assert_eq!(field.text(prefix_usv + 6, -1).unwrap(), " world");
        assert!(matches!(field.text(-1, 2), Err(Error::IndexOutOfRange)));
        assert!(matches!(
            field.string_at_offset(0, Granularity::Sentence),
            Err(Error::UnsupportedTextGranularity)
        ));

        // Drawn line extents work; off-screen bytes return INVALID without glyph arrays.
        let ext = field
            .character_extents(prefix_usv + 3, CoordType::Window)
            .unwrap();
        assert_ne!(ext, AtspiRect::INVALID);
        assert_eq!(
            field.character_extents(0, CoordType::Window).unwrap(),
            AtspiRect::INVALID
        );

        // Flip direction to backward selection (anchor > focus): ordered span stays identical,
        // caret_offset moves to start (how Orca determines backward direction).
        events.lock().unwrap().clear();
        adapter.update(TreeUpdate {
            nodes: make_long_field(
                &full,
                sel_b,
                sel_a,
                0x1234,
                &[(prefix.len(), full.len(), drawn_rect)],
            ),
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });
        assert_eq!(field.n_selections().unwrap(), 1);
        assert_eq!(field.selection(0).unwrap(), (prefix_usv + 3, prefix_usv + 6));
        assert_eq!(field.caret_offset().unwrap(), prefix_usv + 3);
        assert_eq!(
            *events.lock().unwrap(),
            vec![TextEv::SelectionChanged, TextEv::CaretMoved(prefix_usv + 3)]
        );

        // SetSelection / SetCaretOffset / RemoveSelection translate USV offsets back to UTF-8 bytes.
        assert!(field.set_selection(0, prefix_usv + 3, prefix_usv + 6).unwrap());
        assert!(field.set_caret_offset(prefix_usv + 5).unwrap());
        assert!(field.remove_selection(0).unwrap());
        let recorded = actions.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].action, Action::SetTextSelection);
        assert_eq!(
            recorded[0].data,
            Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition {
                    node: NodeId(1),
                    character_index: sel_a,
                },
                focus: TextPosition {
                    node: NodeId(1),
                    character_index: sel_b,
                },
            }))
        );
        assert_eq!(
            recorded[1].data,
            Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition {
                    node: NodeId(1),
                    character_index: sel_a + "é ".len(),
                },
                focus: TextPosition {
                    node: NodeId(1),
                    character_index: sel_a + "é ".len(),
                },
            }))
        );
        assert_eq!(
            recorded[2].data,
            Some(ActionData::SetTextSelection(TextSelection {
                anchor: TextPosition {
                    node: NodeId(1),
                    character_index: sel_a,
                },
                focus: TextPosition {
                    node: NodeId(1),
                    character_index: sel_a,
                },
            }))
        );
    }

    #[test]
    fn short_to_long_and_long_to_short_transitions_never_panic() {
        let short = "héllo 🦀";
        let (mut adapter, field, events, _) = build(make_short_field(short, 7, 1), NodeId(1));
        assert_eq!(field.selection(0).unwrap(), (1, 7));
        assert_eq!(field.caret_offset().unwrap(), 1);

        // Transition short (TextRun) -> long (field-level bytes), keeping identical backward selection.
        events.lock().unwrap().clear();
        let long = format!("{short}!");
        adapter.update(TreeUpdate {
            nodes: make_long_field(&long, short.len(), 1, 0x5678, &[]),
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });
        assert_eq!(field.selection(0).unwrap(), (1, 7));
        assert_eq!(field.caret_offset().unwrap(), 1);
        assert_eq!(
            *events.lock().unwrap(),
            vec![TextEv::Inserted(7, 1, "!".to_string())]
        );

        // Transition long (field-level bytes) -> short (TextRun) collapsing selection to caret 2.
        events.lock().unwrap().clear();
        adapter.update(TreeUpdate {
            nodes: make_short_field(short, 2, 2),
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });
        assert_eq!(field.n_selections().unwrap(), 0);
        assert_eq!(field.selection(0).unwrap(), (-1, -1));
        assert_eq!(field.caret_offset().unwrap(), 2);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                TextEv::Removed(7, 1, "!".to_string()),
                TextEv::SelectionChanged,
                TextEv::CaretMoved(2),
            ]
        );
    }

    #[test]
    fn password_input_is_never_exposed_as_long_text() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut pw = Node::new(Role::PasswordInput);
        pw.set_text_selection(TextSelection {
            anchor: TextPosition {
                node: NodeId(1),
                character_index: 0,
            },
            focus: TextPosition {
                node: NodeId(1),
                character_index: 4,
            },
        });
        let (_adapter, field, _, _) = build(vec![(NodeId(0), root), (NodeId(1), pw)], NodeId(1));
        assert!(!field.supports_text().unwrap());
        assert!(!field.supports_editable_text().unwrap());
        assert!(matches!(field.selection(0), Err(Error::UnsupportedInterface)));
    }

    #[test]
    fn long_and_elided_fields_report_spelling_attribute_runs_and_visual_lines() {
        let make_field_with_segs = |value: &str,
                                    key: u64,
                                    segs: &[(usize, usize, Rect, bool, bool, bool)]| {
            let mut root = Node::new(Role::Window);
            root.set_children(vec![NodeId(1)]);

            let mut field = Node::new(Role::MultilineTextInput);
            field.set_value(value);
            field.set_text_selection(TextSelection {
                anchor: TextPosition {
                    node: NodeId(1),
                    character_index: 0,
                },
                focus: TextPosition {
                    node: NodeId(1),
                    character_index: 0,
                },
            });
            field.set_children(vec![NodeId(2)]);

            let mut lbox = Node::new(Role::GenericContainer);
            lbox.set_class_name(LINES_BOX_CLASS);
            lbox.set_author_id(format!("{key:x}:0"));
            let mut child_ids = Vec::with_capacity(segs.len());
            let mut nodes = vec![(NodeId(0), root), (NodeId(1), field)];
            let mut line_nodes = Vec::with_capacity(segs.len());
            for (idx, &(start, end, bounds, is_err, has_prev, has_next)) in segs.iter().enumerate() {
                let lid = NodeId(100 + idx as u64);
                child_ids.push(lid);
                let mut ln = Node::new(Role::GenericContainer);
                ln.set_class_name(LINE_CLASS);
                ln.set_author_id(format!("{start}:{end}"));
                ln.set_bounds(bounds);
                if is_err {
                    ln.set_is_spelling_error();
                }
                if has_prev {
                    ln.set_previous_on_line(NodeId(100 + idx as u64 - 1));
                }
                if has_next {
                    ln.set_next_on_line(NodeId(100 + idx as u64 + 1));
                }
                let slice = &value[start..end];
                let lengths: Vec<u8> = slice.chars().map(|c| c.len_utf8() as u8).collect();
                let count = lengths.len().max(1) as f32;
                let cw = bounds.width() as f32 / count;
                let positions: Vec<f32> = (0..lengths.len()).map(|k| k as f32 * cw).collect();
                let widths: Vec<f32> = vec![cw; lengths.len()];
                ln.set_character_lengths(lengths);
                ln.set_character_positions(positions);
                ln.set_character_widths(widths);
                line_nodes.push((lid, ln));
            }
            lbox.set_children(child_ids);
            nodes.push((NodeId(2), lbox));
            nodes.extend(line_nodes);
            nodes
        };

        // 1. Long multi-byte field > 64 KiB with a visual line split around misspelled "wrnog".
        let prefix = "héllo 🦀\n".repeat(5_500);
        assert!(prefix.len() > CHECKPOINT_STRIDE);
        let prefix_usv = prefix.chars().count() as i32;
        let line0 = "Hello wrnog world\n";
        let line1 = "next line";
        let full = format!("{prefix}{line0}{line1}");
        let total_usv = full.chars().count() as i32;
        let b0 = prefix.len();
        let b1 = b0 + "Hello ".len();
        let b2 = b1 + "wrnog".len();
        let b3 = b0 + line0.len();
        let b4 = full.len();

        let (_adapter, field, _, _) = build(
            make_field_with_segs(
                &full,
                0x2468,
                &[
                    (b0, b1, Rect::new(0.0, 0.0, 48.0, 20.0), false, false, true),
                    (b1, b2, Rect::new(48.0, 0.0, 88.0, 20.0), true, true, true),
                    (b2, b3, Rect::new(88.0, 0.0, 140.0, 20.0), false, true, false),
                    (b3, b4, Rect::new(0.0, 20.0, 72.0, 40.0), false, false, false),
                ],
            ),
            NodeId(1),
        );

        let (attrs0, s0, e0) = field.text_attribute_run(prefix_usv, false).unwrap();
        assert!(!attrs0.contains_key("invalid"));
        assert_eq!((s0, e0), (0, prefix_usv + 6));

        let (attrs1, s1, e1) = field.text_attribute_run(prefix_usv + 6, false).unwrap();
        assert_eq!(attrs1.get("invalid").map(String::as_str), Some("spelling"));
        assert_eq!((s1, e1), (prefix_usv + 6, prefix_usv + 11));

        let (attrs1_def, s1d, e1d) = field.text_attribute_run(prefix_usv + 10, true).unwrap();
        assert_eq!(attrs1_def.get("invalid").map(String::as_str), Some("spelling"));
        assert_eq!((s1d, e1d), (prefix_usv + 6, prefix_usv + 11));

        let (attrs2, s2, e2) = field.text_attribute_run(prefix_usv + 11, false).unwrap();
        assert!(!attrs2.contains_key("invalid"));
        assert_eq!((s2, e2), (prefix_usv + 11, total_usv));

        assert_eq!(field.text_attribute_value(prefix_usv, "invalid").unwrap(), "");
        assert_eq!(field.text_attribute_value(prefix_usv + 6, "invalid").unwrap(), "spelling");
        assert_eq!(field.text_attribute_value(prefix_usv + 10, "invalid").unwrap(), "spelling");
        assert_eq!(field.text_attribute_value(prefix_usv + 11, "invalid").unwrap(), "");

        // Visual-line granularity stays unified across spelling-split segments.
        assert_eq!(
            field.string_at_offset(prefix_usv, Granularity::Line).unwrap(),
            (line0.to_string(), prefix_usv, prefix_usv + line0.len() as i32)
        );
        assert_eq!(
            field.string_at_offset(prefix_usv + 7, Granularity::Line).unwrap(),
            (line0.to_string(), prefix_usv, prefix_usv + line0.len() as i32)
        );

        // 2. Elided field: visible "wrnog" is marked; hidden "anotherr" past ellipsis stays clean.
        let elided_val = "wrnog visible extra filler before anotherr hidden";
        let (_eadapter, efield, _, _) = build(
            make_field_with_segs(
                elided_val,
                0x9abc,
                &[
                    (0, 5, Rect::new(0.0, 0.0, 40.0, 20.0), true, false, true),
                    (5, elided_val.len(), Rect::new(40.0, 0.0, 140.0, 20.0), false, true, false),
                ],
            ),
            NodeId(1),
        );
        let (ea0, es0, ee0) = efield.text_attribute_run(0, false).unwrap();
        assert_eq!(ea0.get("invalid").map(String::as_str), Some("spelling"));
        assert_eq!((es0, ee0), (0, 5));

        let (ea1, es1, ee1) = efield.text_attribute_run(34, false).unwrap();
        assert!(!ea1.contains_key("invalid"));
        assert_eq!((es1, ee1), (5, elided_val.len() as i32));

        // 3. Misspelled word at document end reports invalid:spelling at end offset.
        let tail_val = "ok wrnog";
        let (_tadapter, tfield, _, _) = build(
            make_field_with_segs(
                tail_val,
                0xdef0,
                &[
                    (0, 3, Rect::new(0.0, 0.0, 24.0, 20.0), false, false, true),
                    (3, 8, Rect::new(24.0, 0.0, 64.0, 20.0), true, true, false),
                ],
            ),
            NodeId(1),
        );
        let (ta, ts, te) = tfield.text_attribute_run(8, false).unwrap();
        assert_eq!(ta.get("invalid").map(String::as_str), Some("spelling"));
        assert_eq!((ts, te), (3, 8));
        assert_eq!(tfield.text_attribute_value(8, "invalid").unwrap(), "spelling");
        assert_eq!(tfield.text_attribute_value(0, "invalid").unwrap(), "");
    }
}
