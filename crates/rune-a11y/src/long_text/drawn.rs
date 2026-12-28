//! Drawn visual-line band extraction, spelling-span resolution, geometry, and hit testing for
//! long text fields.

#![forbid(unsafe_code)]

use crate::geometry::{Point, Rect};
use crate::roles::{Role, TextDirection};
use crate::tree::NodeRef;

use super::{LINE_CLASS, LINES_BOX_CLASS, Text, Unit};

/// One visual line (or spelling segment) currently drawn on screen for a long text field.
#[derive(Clone, Copy)]
pub struct DrawnLine<'a> {
    pub start: usize,
    pub end: usize,
    pub node: NodeRef<'a>,
}

/// Drawn-line metadata published on a long text field for the current tree snapshot.
pub struct DrawnState<'a> {
    pub lines: Vec<DrawnLine<'a>>,
    pub content_key: u64,
    pub upstream_caret: bool,
    pub caret_byte: usize,
}

pub(super) struct Band {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) first: usize,
    pub(super) count: usize,
}

/// Content fingerprint from Rune's `\x1frune-lines` child container, or `0` when absent.
pub fn content_key(node: &NodeRef<'_>) -> u64 {
    let Some(box_node) = node
        .children()
        .find(|c| c.role() == Role::GenericContainer && c.data().class_name() == Some(LINES_BOX_CLASS))
    else {
        return 0;
    };
    box_node
        .author_id()
        .and_then(|s| s.split_once(':'))
        .and_then(|(k, _)| u64::from_str_radix(k, 16).ok())
        .unwrap_or(0)
}

/// Extracts sorted, non-overlapping drawn visual lines attached under `\x1frune-lines`.
pub fn drawn_state<'a>(node: &NodeRef<'a>, text: Text<'a>) -> DrawnState<'a> {
    let caret_byte = node
        .data()
        .text_selection()
        .map_or(0, |s| text.clamp(s.focus.character_index));
    let Some(box_node) = node
        .children()
        .find(|c| c.role() == Role::GenericContainer && c.data().class_name() == Some(LINES_BOX_CLASS))
    else {
        return DrawnState {
            lines: Vec::new(),
            content_key: 0,
            upstream_caret: false,
            caret_byte,
        };
    };
    let (content_key, upstream_caret) = box_node
        .author_id()
        .and_then(|s| s.split_once(':'))
        .map_or((0, false), |(k, u)| (u64::from_str_radix(k, 16).unwrap_or(0), u == "1"));

    let mut raw: Vec<DrawnLine<'a>> = Vec::new();
    let mut sorted = true;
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
        if sorted
            && let Some(prev) = raw.last()
            && (start, end) < (prev.start, prev.end)
        {
            sorted = false;
        }
        raw.push(DrawnLine { start, end, node: child });
    }
    if !sorted {
        // Stable two-pass LSD sort keeps exact `(start, end)` tie order without truncating `usize`.
        rune_core::sort::sort_by_u64_key_stable(&mut raw, |d| d.end as u64);
        rune_core::sort::sort_by_u64_key_stable(&mut raw, |d| d.start as u64);
    }
    let mut prev: Option<(usize, usize)> = None;
    raw.retain(|d| {
        if let Some((ps, pe)) = prev
            && (d.start < pe || (d.start == ps && d.end == pe))
        {
            return false;
        }
        prev = Some((d.start, d.end));
        true
    });
    DrawnState {
        lines: raw,
        content_key,
        upstream_caret,
        caret_byte,
    }
}

pub fn drawn_lines<'a>(node: &NodeRef<'a>, text: Text<'a>) -> Vec<DrawnLine<'a>> {
    drawn_state(node, text).lines
}

fn continues_prev(drawn: &[DrawnLine<'_>], k: usize) -> bool {
    k > 0
        && drawn[k].node.data().previous_on_line().is_some()
        && drawn[k - 1].end == drawn[k].start
}

fn continues_next(drawn: &[DrawnLine<'_>], k: usize) -> bool {
    k + 1 < drawn.len()
        && drawn[k].node.data().next_on_line().is_some()
        && drawn[k + 1].start == drawn[k].end
}

pub(super) fn visual_lines(drawn: &[DrawnLine<'_>]) -> Vec<(usize, usize)> {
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
pub fn spelling_spans(drawn: &[DrawnLine<'_>]) -> Vec<(usize, usize)> {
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

/// Leftmost byte of the contiguous marked run anchored at `drawn[hit]` (sorted, non-overlapping,
/// non-empty).
fn marked_run_start<'a>(
    drawn: &[DrawnLine<'a>],
    hit: usize,
    matches_hit: &impl Fn(&DrawnLine<'a>, &DrawnLine<'a>) -> bool,
) -> usize {
    let anchor = &drawn[hit];
    let mut start = anchor.start;
    for prev in drawn[..hit].iter().rev() {
        if prev.start >= prev.end {
            continue;
        }
        if prev.end != start || !matches_hit(anchor, prev) {
            break;
        }
        start = prev.start;
    }
    start
}

/// Zero-allocation lookup of the contiguous `(start, end, is_marked)` UTF-8 byte span containing
/// `at` over sorted, non-overlapping `drawn` lines (`drawn[k].end <= drawn[k + 1].start`).
/// Empty (`start >= end`) lines are skipped; unmarked lines and gaps merge into default runs.
fn marked_run_at<'a>(
    drawn: &[DrawnLine<'a>],
    text_len: usize,
    at: usize,
    is_marked: impl Fn(&DrawnLine<'a>) -> bool,
    matches_hit: impl Fn(&DrawnLine<'a>, &DrawnLine<'a>) -> bool,
) -> (usize, usize, bool) {
    let at = at.min(text_len);
    if at == text_len {
        for (i, d) in drawn.iter().enumerate().rev() {
            if d.start >= d.end || !is_marked(d) {
                continue;
            }
            if d.end == text_len {
                return (marked_run_start(drawn, i, &matches_hit), text_len, true);
            }
            return (d.end, text_len, false);
        }
        return (0, text_len, false);
    }
    let idx = drawn.partition_point(|d| d.end <= at);
    let mut right_start = idx;
    if let Some(anchor) = drawn.get(idx)
        && anchor.start <= at
    {
        if is_marked(anchor) {
            let start = marked_run_start(drawn, idx, &matches_hit);
            let mut end = anchor.end;
            for next in &drawn[idx + 1..] {
                if next.start >= next.end {
                    continue;
                }
                if next.start != end || !matches_hit(anchor, next) {
                    break;
                }
                end = next.end;
            }
            return (start, end, true);
        }
        right_start = idx + 1;
    }
    let start = drawn[..idx]
        .iter()
        .rfind(|d| d.start < d.end && is_marked(d))
        .map_or(0, |d| d.end);
    let end = drawn[right_start..]
        .iter()
        .find(|d| d.start < d.end && is_marked(d))
        .map_or(text_len, |d| d.start);
    (start, end, false)
}

/// Contiguous `(start, end, is_spelling_error)` UTF-8 byte span containing byte offset `at` over
/// sorted, non-overlapping `drawn` lines (as returned by [`drawn_state`]).
pub fn spelling_run_at(drawn: &[DrawnLine<'_>], text_len: usize, at: usize) -> (usize, usize, bool) {
    marked_run_at(
        drawn,
        text_len,
        at,
        |d| d.node.data().is_spelling_error(),
        |_, d| d.node.data().is_spelling_error(),
    )
}

/// Contiguous `(start, end, is_highlighted)` UTF-8 byte span containing byte offset `at` over
/// sorted, non-overlapping `drawn` lines (as returned by [`drawn_state`]).
pub fn highlight_run_at(drawn: &[DrawnLine<'_>], text_len: usize, at: usize) -> (usize, usize, bool) {
    marked_run_at(
        drawn,
        text_len,
        at,
        |d| d.node.data().is_highlighted(),
        |_, d| d.node.data().is_highlighted(),
    )
}

/// Contiguous `(start, end)` UTF-8 byte span containing `at` with uniform formatting attributes
/// per [`NodeRef::text_attributes_differ`] over sorted, non-overlapping `drawn` lines; bytes
/// outside `drawn` inherit `default_node`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn format_run_at(
    drawn: &[DrawnLine<'_>],
    text_len: usize,
    at: usize,
    default_node: &NodeRef<'_>,
) -> (usize, usize) {
    let (start, end, _) = marked_run_at(
        drawn,
        text_len,
        at,
        |d| d.node.text_attributes_differ(default_node),
        // `text_attributes_differ` compares a total `Eq` key, so matching a non-default anchor
        // also implies differing from `default_node`.
        |anchor, other| !anchor.node.text_attributes_differ(&other.node),
    );
    (start, end)
}

/// Start byte of the `page`-line page containing `at` using `line_of_in` / `line_in`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn page_start_at(text: Text<'_>, state: &DrawnState<'_>, at: usize, page: usize) -> usize {
    let page = page.max(1);
    let idx = text.line_of_in(text.clamp(at), state);
    text.line_in(idx - (idx % page), state).map_or(0, |(s, _)| s)
}

/// Start byte of the next `page`-line page strictly after `at` (or `text.len()` at EOF), crossing
/// any undrawn gaps consistently via `line_of_in` / `line_in`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn page_next_at(text: Text<'_>, state: &DrawnState<'_>, at: usize, page: usize) -> usize {
    let at = text.clamp(at);
    if at >= text.len() {
        return text.len();
    }
    let page = page.max(1);
    let idx = text.line_of_in(at, state);
    let next_idx = idx.saturating_sub(idx % page).saturating_add(page);
    let target = text.line_in(next_idx, state).map_or(text.len(), |(s, _)| s);
    if target > at {
        return target.min(text.len());
    }
    // Upstream caret pinned to a soft-wrapped line end can map `at` to the previous page's last
    // line while `next_idx` starts at `at`; advance one full page before falling back to one char.
    let after = text.line_in(next_idx.saturating_add(page), state).map_or(text.len(), |(s, _)| s);
    if after > at { after.min(text.len()) } else { text.next(at, Unit::Character) }
}

/// Start byte of the previous `page`-line page strictly before `at` (or `0` at BOF).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn page_prev_at(text: Text<'_>, state: &DrawnState<'_>, at: usize, page: usize) -> usize {
    let at = text.clamp(at);
    if at == 0 {
        return 0;
    }
    let page = page.max(1);
    let idx = text.line_of_in(at, state);
    let ls = text.line_in(idx, state).map_or(0, |(s, _)| s);
    let rem = idx % page;
    let target_idx = if at == ls && rem == 0 { idx.saturating_sub(page) } else { idx - rem };
    let target = text.line_in(target_idx, state).map_or(0, |(s, _)| s);
    if target < at {
        return target;
    }
    let prev = if idx > 0 { text.line_in(idx - 1, state).map_or(0, |(s, _)| s) } else { 0 };
    if prev < at { prev } else { text.prev(at, Unit::Character) }
}

/// Moves `start..end` by `count` pages of `page` lines, clearing `state.upstream_caret` when
/// normalizing a non-degenerate range so a start already at a page boundary stays on that page.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn move_page_range(
    text: Text<'_>,
    state: &mut DrawnState<'_>,
    start: &mut usize,
    end: &mut usize,
    page: usize,
    count: i32,
) -> i32 {
    let degenerate = start == end;
    let mut cur = if degenerate {
        text.clamp(*start)
    } else {
        state.upstream_caret = false;
        page_start_at(text, state, *start, page)
    };
    let forward = count > 0;
    let mut moved = 0i32;
    for _ in 0..count.unsigned_abs() {
        let next = if forward {
            page_next_at(text, state, cur, page)
        } else {
            page_prev_at(text, state, cur, page)
        };
        if next == cur {
            break;
        }
        cur = next;
        moved = moved.saturating_add(1);
    }
    if moved != 0 {
        *start = cur;
        *end = if degenerate || cur >= text.len() { cur } else { page_next_at(text, state, cur, page) };
    }
    if forward { moved } else { -moved }
}

fn flag_in_range(
    drawn: &[DrawnLine<'_>],
    text_len: usize,
    a: usize,
    b: usize,
    is_set: impl Fn(&DrawnLine<'_>) -> bool,
) -> Option<bool> {
    let (a, b) = (a.min(b).min(text_len), a.max(b).min(text_len));
    if a == b {
        return Some(marked_run_at(drawn, text_len, a, &is_set, |_, d| is_set(d)).2);
    }
    let idx = drawn.partition_point(|d| d.end <= a);
    let mut cursor = a;
    for d in &drawn[idx..] {
        if d.start >= b {
            break;
        }
        if d.start >= d.end || !is_set(d) {
            continue;
        }
        if d.start > cursor {
            return None;
        }
        cursor = b.min(d.end);
        if cursor >= b {
            return Some(true);
        }
    }
    if cursor > a { None } else { Some(false) }
}

/// Spelling state across byte range `a..b` over sorted, non-overlapping `drawn` lines:
/// `Some(true)` = all misspelled, `Some(false)` = all clean, `None` = mixed.
pub fn spelling_in_range(drawn: &[DrawnLine<'_>], text_len: usize, a: usize, b: usize) -> Option<bool> {
    flag_in_range(drawn, text_len, a, b, |d| d.node.data().is_spelling_error())
}

/// Highlight (`mark`) state across byte range `a..b` over sorted, non-overlapping `drawn` lines:
/// `Some(true)` = all highlighted, `Some(false)` = all plain, `None` = mixed.
pub fn highlight_in_range(drawn: &[DrawnLine<'_>], text_len: usize, a: usize, b: usize) -> Option<bool> {
    flag_in_range(drawn, text_len, a, b, |d| d.node.data().is_highlighted())
}

/// Whether byte `at` sits at the end of a non-empty drawn visual line.
pub fn is_visual_line_end(drawn: &[DrawnLine<'_>], at: usize) -> bool {
    drawn
        .iter()
        .enumerate()
        .any(|(k, d)| d.end == at && d.start < at && !continues_next(drawn, k))
}

pub(super) fn bands(vlines: &[(usize, usize)]) -> Vec<Band> {
    let mut out: Vec<Band> = Vec::new();
    for (idx, &(start, end)) in vlines.iter().enumerate() {
        if let Some(last) = out.last_mut()
            && last.end == start
        {
            last.end = end;
            last.count += 1;
            continue;
        }
        out.push(Band { start, end, first: idx, count: 1 });
    }
    out
}

fn line_is_rtl(line: &NodeRef<'_>) -> bool {
    line.data().text_direction() == Some(TextDirection::RightToLeft)
}

pub(super) fn line_is_hard_end(text: Text<'_>, end: usize) -> bool {
    end > 0 && text.0.as_bytes().get(end - 1) == Some(&b'\n')
}

#[inline]
fn rect_is_finite(rect: Rect) -> bool {
    rect.x0.is_finite()
        && rect.y0.is_finite()
        && rect.x1.is_finite()
        && rect.y1.is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
}

fn transform_finite_rect(node: &NodeRef<'_>, rect: Rect) -> Option<Rect> {
    if !rect_is_finite(rect) {
        return None;
    }
    let transformed = node.transform().transform_rect_bbox(rect);
    rect_is_finite(transformed).then_some(transformed)
}

fn caret_x_in_line(line: &NodeRef<'_>, rel_byte: usize, trailing_edge: bool) -> f64 {
    let data = line.data();
    let rtl = line_is_rtl(line);
    let w = data.bounds().map(|r| r.width()).filter(|w| w.is_finite()).unwrap_or(0.0);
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
        let matched = rel_byte < next || (rel_byte == seen && len == 0);
        seen = next;
        if !matched {
            continue;
        }
        let pos = positions[k];
        let width = widths[k];
        if !pos.is_finite() || !width.is_finite() {
            continue;
        }
        let x0 = f64::from(pos);
        let x1 = x0 + f64::from(width);
        let cluster_rtl = if k + 1 < lengths.len()
            && width > 0.0
            && widths[k + 1].is_finite()
            && widths[k + 1] > 0.0
            && positions[k + 1].is_finite()
        {
            positions[k + 1] < pos
        } else if k > 0
            && width > 0.0
            && widths[k - 1].is_finite()
            && widths[k - 1] > 0.0
            && positions[k - 1].is_finite()
        {
            pos < positions[k - 1]
        } else {
            rtl
        };
        return if cluster_rtl { x1 } else { x0 };
    }
    if (rel_byte == 0) != rtl { 0.0 } else { w }
}

fn span_x_in_line(line: &NodeRef<'_>, rel_start: usize, rel_end: usize) -> (f64, f64) {
    let data = line.data();
    let w = data.bounds().map(|r| r.width()).filter(|w| w.is_finite()).unwrap_or(0.0);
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
            let pos = positions[k];
            let width = widths[k];
            if pos.is_finite() && width.is_finite() {
                let x0 = f64::from(pos);
                let x1 = x0 + f64::from(width).max(0.0);
                min_x = min_x.min(x0);
                max_x = max_x.max(x1);
            }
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

/// Transformed bounding boxes (in root/window coordinates) for the drawn portion of `a..b`.
pub fn bounding_boxes(node: &NodeRef<'_>, text: Text<'_>, a: usize, b: usize) -> Vec<Rect> {
    let (a, b) = (text.clamp(a.min(b)), text.clamp(a.max(b)));
    let state = drawn_state(node, text);
    let drawn = &state.lines;
    if drawn.is_empty() {
        return Vec::new();
    }
    if a == b {
        let idx = drawn.partition_point(|d| d.end < a);
        // Only `drawn[idx]` can satisfy `start < end == a` on a sorted, non-overlapping slice.
        if state.upstream_caret
            && a == state.caret_byte
            && let Some(d) = drawn.get(idx)
            && a == d.end
            && d.start < d.end
            && !continues_next(drawn, idx)
            && !line_is_hard_end(text, d.end)
            && let Some(mut rect) = d.node.data().bounds().filter(|&r| rect_is_finite(r))
        {
            let x = caret_x_in_line(&d.node, a - d.start, true);
            let left = rect.x0 + x;
            rect.x0 = left;
            rect.x1 = left;
            return transform_finite_rect(&d.node, rect).into_iter().collect();
        }
        let hit = drawn[idx..]
            .iter()
            .enumerate()
            .take_while(|&(_, d)| d.start <= a)
            .find(|&(off, d)| {
                let k = idx + off;
                (d.start <= a && a < d.end)
                    || (d.start == a && d.end == a)
                    || (a == d.end
                        && !line_is_hard_end(text, d.end)
                        && drawn.get(k + 1).is_none_or(|nx| nx.start != a))
            });
        let Some((_, d)) = hit else {
            return Vec::new();
        };
        let Some(mut rect) = d.node.data().bounds().filter(|&r| rect_is_finite(r)) else {
            return Vec::new();
        };
        let x = caret_x_in_line(&d.node, a.saturating_sub(d.start), false);
        let left = rect.x0 + x;
        rect.x0 = left;
        rect.x1 = left;
        return transform_finite_rect(&d.node, rect).into_iter().collect();
    }
    let mut out = Vec::new();
    let start_idx = drawn.partition_point(|d| d.end <= a);
    for d in &drawn[start_idx..] {
        if d.start >= b {
            break;
        }
        let ov_start = a.max(d.start);
        let ov_end = b.min(d.end);
        if ov_start >= ov_end {
            continue;
        }
        let Some(mut rect) = d.node.data().bounds().filter(|&r| rect_is_finite(r)) else {
            continue;
        };
        if ov_start > d.start || ov_end < d.end {
            let orig_left = rect.x0;
            let (x0, x1) = span_x_in_line(&d.node, ov_start - d.start, ov_end - d.start);
            rect.x0 = orig_left + x0;
            rect.x1 = orig_left + x1;
        }
        if let Some(transformed) = transform_finite_rect(&d.node, rect) {
            out.push(transformed);
        }
    }
    out
}

/// Byte offset in `text` at `point` (in `node`'s local coordinate space).
pub fn byte_at_point(node: &NodeRef<'_>, text: Text<'_>, point: Point, for_char: bool) -> Option<usize> {
    if !point.x.is_finite() || !point.y.is_finite() {
        return None;
    }
    let drawn = drawn_lines(node, text);
    let d = drawn.iter().min_by(|a, b| {
        let dist = |ln: &DrawnLine<'_>| match ln.node.data().bounds() {
            Some(r) if rect_is_finite(r) => {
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
            _ => (f64::INFINITY, f64::INFINITY),
        };
        let (ya, xa) = dist(a);
        let (yb, xb) = dist(b);
        ya.total_cmp(&yb).then_with(|| xa.total_cmp(&xb))
    })?;
    let bounds = d.node.data().bounds().filter(|&r| rect_is_finite(r))?;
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
        if w.is_finite() && x0.is_finite() && w > 0.0 {
            let x1 = x0 + w;
            if x1.is_finite() {
                min_x = min_x.min(x0);
                max_x = max_x.max(x1);
                if rel_x >= x0 && rel_x < x1 {
                    return Some(text.clamp(d.start + byte_off));
                }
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
    let leading = if rtl { rel_x >= max_x } else { rel_x <= min_x };
    if leading {
        return Some(d.start);
    }
    if for_char && trim == 0 && line_end > d.start {
        return Some(text.prev(line_end, Unit::Character).max(d.start));
    }
    Some(line_end)
}