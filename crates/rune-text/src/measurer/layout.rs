//! Device-pixel query and geometry implementation for [`CustomTextLayout`].

use std::ops::Range;

use parley::layout::Affinity;
use parley::BoundingBox;
use rune_core::color::Color;
use rune_core::tok::TextStyle;

use crate::layout::decorations::{Deco, Decoration, PaintedDeco};
use crate::{BlockLine, Hit, LineHeightMode};

use super::{CaretSide, LineEnd, MeasuredLine, MeasuredText, finite_or_zero, non_neg_finite, sanitize_scale};

/// Internal wrapper storing a provider-produced [`MeasuredText`] alongside its display `scale`,
/// cached device-pixel bounds, and a `LAYOUTS_GAUGE` heap lease so [`crate::TextFlow::Custom`]
/// matches Parley's device-pixel units and Rust-heap telemetry.
#[doc(hidden)]
pub struct CustomTextLayout {
    pub measured: MeasuredText,
    pub scale: f32,
    pub width: f32,
    pub full_width: f32,
    pub height: f32,
    lease: procwatch::Lease,
}

impl Clone for CustomTextLayout {
    fn clone(&self) -> Self {
        let measured = self.measured.clone();
        let lease = crate::layout::cache::LAYOUTS_GAUGE.track(measured_heap_bytes(&measured));
        Self { measured, scale: self.scale, width: self.width, full_width: self.full_width, height: self.height, lease }
    }
}

impl std::fmt::Debug for CustomTextLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomTextLayout")
            .field("measured", &self.measured)
            .field("scale", &self.scale)
            .field("width", &self.width)
            .field("full_width", &self.full_width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Real Rust-heap bytes held by `measured`'s backing `lines`, `clusters`, and `carets` vectors
/// plus `size_of::<CustomTextLayout>()`.
pub(crate) fn measured_heap_bytes(measured: &MeasuredText) -> usize {
    let mut bytes = std::mem::size_of::<CustomTextLayout>()
        .saturating_add(measured.lines.capacity().saturating_mul(std::mem::size_of::<MeasuredLine>()));
    for line in &measured.lines {
        bytes = bytes
            .saturating_add(line.clusters.capacity().saturating_mul(std::mem::size_of::<super::VisualCluster>()))
            .saturating_add(line.carets.capacity().saturating_mul(std::mem::size_of::<super::CaretStop>()));
    }
    bytes
}

impl CustomTextLayout {
    /// Wraps `measured` (logical points) for device-pixel queries at `scale`.
    pub fn new(measured: MeasuredText, scale: f32) -> Self {
        let s = sanitize_scale(scale);
        let width = measured.width() * s;
        let full_width = measured.full_width() * s;
        let height = measured.height() * s;
        let lease = crate::layout::cache::LAYOUTS_GAUGE.track(measured_heap_bytes(&measured));
        Self { measured, scale: s, width, full_width, height, lease }
    }

    #[cfg(test)]
    pub(crate) fn new_with_gauge(
        measured: MeasuredText,
        scale: f32,
        gauge: &'static procwatch::Gauge,
    ) -> Self {
        let s = sanitize_scale(scale);
        let width = measured.width() * s;
        let full_width = measured.full_width() * s;
        let height = measured.height() * s;
        let lease = gauge.track(measured_heap_bytes(&measured));
        Self { measured, scale: s, width, full_width, height, lease }
    }

    /// Real Rust-heap bytes accounted to `rune.text.layouts` for this custom layout.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[inline]
    pub fn spec_height_with_mode(
        &self,
        style: TextStyle,
        scale: f32,
        exact: bool,
        mode: LineHeightMode,
    ) -> f32 {
        self.measured.spec_height_px(style, scale, exact, mode)
    }

    /// Height in device px clamped to `max_lines` when `max_lines > 0` and the layout exceeds it.
    pub fn clamped_height(
        &self,
        max_lines: usize,
        style: TextStyle,
        scale: f32,
        exact: bool,
        mode: LineHeightMode,
    ) -> f32 {
        let full = self.spec_height_with_mode(style, scale, exact, mode);
        if max_lines == 0 || self.measured.lines.len() <= max_lines {
            return full;
        }
        let last = &self.measured.lines[max_lines - 1];
        let clamped_px = (finite_or_zero(last.top) + non_neg_finite(last.height)) * sanitize_scale(scale);
        let rounded = if exact { (clamped_px * 64.0).round() / 64.0 } else { clamped_px.ceil() };
        rounded.max(0.0).min(full)
    }

    /// First visual line's alphabetic baseline offset in device px.
    #[inline]
    pub fn first_baseline(&self) -> Option<f32> {
        let b = self.measured.lines.first()?.baseline * self.scale;
        b.is_finite().then_some(b)
    }

    /// Caret bounding box in device px at byte `at` with `side` affinity and caret width `size`.
    pub fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        let s = self.scale;
        let Some(li) = self.line_index_for_cursor(at, side) else {
            return BoundingBox::new(0.0, 0.0, f64::from(size), 0.0);
        };
        let line = &self.measured.lines[li];
        let x_px = f64::from(caret_x_on_line(line, at, side) * s);
        let y0 = f64::from(finite_or_zero(line.top) * s);
        let y1 = f64::from((finite_or_zero(line.top) + non_neg_finite(line.height)) * s);
        BoundingBox::new(x_px, y0, x_px + f64::from(size), y1)
    }

    /// Vertical line box `(top, bottom)` in device px for the visual line holding `(at, side)`.
    pub fn line_bounds(&self, at: usize, side: Affinity) -> (f32, f32) {
        let Some(li) = self.line_index_for_cursor(at, side) else {
            return (0.0, 0.0);
        };
        let line = &self.measured.lines[li];
        let top = finite_or_zero(line.top) * self.scale;
        let bot = (finite_or_zero(line.top) + non_neg_finite(line.height)) * self.scale;
        (top, bot)
    }

    /// Horizontal line span `(x0, x1)` in device px for the visual line holding `(at, side)`.
    pub fn line_x_bounds(&self, at: usize, side: Affinity) -> Option<(f32, f32)> {
        let li = self.line_index_for_cursor(at, side)?;
        let line = &self.measured.lines[li];
        let (x0, x1) = line_x_span_pt(line);
        Some((x0 * self.scale, x1 * self.scale))
    }

    /// Hit-tests device-pixel coordinate `(x, y)` against this custom layout.
    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let Some(li) = self.line_index_for_y(y / self.scale) else {
            return Hit { index: 0, side: Affinity::Downstream, before: None };
        };
        hit_line(&self.measured.lines[li], x / self.scale)
    }

    /// Start (`!end`) or end (`end`) byte of the visual line containing `at`.
    pub fn line_edge(&self, at: usize, end: bool) -> usize {
        self.line_edge_with_affinity(at, Affinity::Downstream, end).0
    }

    /// Like [`Self::line_edge`], preserving affinity on soft-wrapped line ends.
    pub fn line_edge_with_affinity(&self, at: usize, side: Affinity, end: bool) -> (usize, Affinity) {
        let Some(li) = self.line_index_for_cursor(at, side) else {
            return (0, Affinity::Downstream);
        };
        let line = &self.measured.lines[li];
        if !end {
            if let Some(first) = line.carets.iter().min_by_key(|c| (c.byte, c.side == CaretSide::Upstream)) {
                return (first.byte, first.side.to_affinity());
            }
            return (line.bytes.start, Affinity::Downstream);
        }
        match line.end {
            LineEnd::SoftWrap => {
                if let Some(stop) = line.carets.iter().rev().find(|c| c.byte == line.bytes.end) {
                    return (stop.byte, stop.side.to_affinity());
                }
                (line.bytes.end, Affinity::Upstream)
            }
            LineEnd::HardBreak => {
                if let Some(last) = line.carets.iter().max_by_key(|c| c.byte) {
                    return (last.byte, last.side.to_affinity());
                }
                if let Some(last_c) = line.clusters.last() {
                    return (last_c.bytes.end, Affinity::Downstream);
                }
                (line.bytes.end, Affinity::Downstream)
            }
            LineEnd::EndOfText => {
                if let Some(last) = line.carets.iter().max_by_key(|c| c.byte) {
                    return (last.byte, last.side.to_affinity());
                }
                (line.bytes.end, Affinity::Downstream)
            }
        }
    }

    /// Returns `(line_index, total_lines)` with `total_lines >= 1`, honoring soft-wrap affinity.
    pub fn visual_line(&self, at: usize, side: Affinity) -> (usize, usize) {
        let n = self.measured.lines.len();
        if n == 0 {
            return (0, 1);
        }
        let trailing_hard = self
            .measured
            .lines
            .last()
            .filter(|l| l.end == LineEnd::HardBreak && !l.bytes.is_empty())
            .map(|l| l.bytes.end);
        let total = n + usize::from(trailing_hard.is_some());
        if let Some(end) = trailing_hard
            && at >= end
        {
            return (n, total);
        }
        let li = self.line_index_for_cursor(at, side).unwrap_or(0);
        (li.min(total - 1), total)
    }

    /// Whether `(at, side)` lies on the first (`top`) or last (`!top`) visual line.
    #[inline]
    pub fn at_visual_edge(&self, at: usize, side: Affinity, top: bool) -> bool {
        let (line, total) = self.visual_line(at, side);
        if top { line == 0 } else { line + 1 >= total }
    }

    /// Moves one visual line down (`down`) or up (`!down`), keeping `goal` x (device px).
    pub fn move_line_strict(
        &self,
        at: usize,
        side: Affinity,
        down: bool,
        goal: Option<f32>,
    ) -> Option<(usize, Affinity, f32)> {
        self.move_line_inner(at, side, down, goal, true)
    }

    /// Non-strict vertical move matching `TextFlow::move_line`.
    pub fn move_line(&self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        self.move_line_inner(at, Affinity::Downstream, down, goal, false)
            .map(|(idx, _, gx)| (idx, gx))
    }

    fn move_line_inner(
        &self,
        at: usize,
        side: Affinity,
        down: bool,
        goal: Option<f32>,
        strict: bool,
    ) -> Option<(usize, Affinity, f32)> {
        let n = self.measured.lines.len();
        if n == 0 {
            return (!down && !strict).then_some((0, Affinity::Downstream, goal.unwrap_or(0.0)));
        }
        let li = self.line_index_for_cursor(at, side)?;
        let gx_px = goal.unwrap_or_else(|| caret_x_on_line(&self.measured.lines[li], at, side) * self.scale);
        let next = if down {
            if li + 1 >= n {
                return None;
            }
            li + 1
        } else if li == 0 {
            return (!strict).then_some((0, Affinity::Downstream, gx_px));
        } else {
            li - 1
        };
        let hit = hit_line(&self.measured.lines[next], gx_px / self.scale);
        Some((hit.index, hit.side, gx_px))
    }

    /// Hit-tests device-pixel `x` on the first (`first`) or last (`!first`) visual line.
    pub fn edge_line_hit(&self, x: f32, first: bool) -> (usize, Affinity) {
        let line = if first {
            self.measured.lines.first()
        } else {
            self.measured.lines.last()
        };
        let Some(line) = line else {
            return (0, Affinity::Downstream);
        };
        let h = hit_line(line, x / self.scale);
        (h.index, h.side)
    }

    /// Selection/highlight bounding boxes `(box_px, baseline_px)` covering byte range `a..b`.
    pub fn range_boxes(&self, a: usize, b: usize) -> Vec<(BoundingBox, f32)> {
        self.range_boxes_with_lines(a, b).into_iter().map(|(bb, base, _)| (bb, base)).collect()
    }

    /// Selection/highlight bounding boxes `(box_px, baseline_px, line_index)` covering byte range `a..b`.
    #[doc(hidden)]
    pub fn range_boxes_with_lines(&self, a: usize, b: usize) -> Vec<(BoundingBox, f32, usize)> {
        let mut out = Vec::new();
        if a >= b {
            return out;
        }
        let s = self.scale;
        let mut intervals: Vec<(f64, f64)> = Vec::new();
        for (line_idx, line) in self.measured.lines.iter().enumerate() {
            let line_overlaps = line.bytes.start < b && a < line.bytes.end;
            let crosses_hard_break =
                line.end == LineEnd::HardBreak && a <= line.bytes.end && line.bytes.end < b;
            if !line_overlaps && !crosses_hard_break {
                continue;
            }
            intervals.clear();
            let mut matched_cluster = false;
            for cl in &line.clusters {
                if cl.bytes.start < b && a < cl.bytes.end {
                    matched_cluster = true;
                    let cs = finite_or_zero(cl.x.start);
                    let ce = finite_or_zero(cl.x.end);
                    let (lo, hi) = (cs.min(ce), cs.max(ce));
                    if hi > lo {
                        intervals.push((f64::from(lo * s), f64::from(hi * s)));
                    }
                }
            }
            if !matched_cluster && line_overlaps {
                let ca = caret_x_on_line(line, a.max(line.bytes.start), Affinity::Downstream);
                let cb = caret_x_on_line(line, b.min(line.bytes.end), Affinity::Upstream);
                let (lo, hi) = (ca.min(cb), ca.max(cb));
                if hi > lo {
                    intervals.push((f64::from(lo * s), f64::from(hi * s)));
                }
            }
            if crosses_hard_break {
                let (nl_x0, nl_x1) = line_hard_break_span_pt(line, s);
                if nl_x1 > nl_x0 {
                    intervals.push((f64::from(nl_x0 * s), f64::from(nl_x1 * s)));
                }
            }
            if intervals.is_empty() {
                continue;
            }
            intervals.sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
            intervals.dedup_by(|&mut (x0, x1), last| {
                let touches = x0 <= last.1 + 1e-3
                    || (x0 <= last.1 + 0.5
                        && !has_unselected_cluster_between(line, a, b, s, last.1, x0));
                if touches {
                    last.1 = last.1.max(x1);
                }
                touches
            });
            let top = finite_or_zero(line.top) * s;
            let bot = (finite_or_zero(line.top) + non_neg_finite(line.height)) * s;
            let base = finite_or_zero(line.baseline) * s;
            for &(x0, x1) in &intervals {
                if x1 > x0 {
                    out.push((
                        BoundingBox::new(x0, f64::from(top), x1, f64::from(bot)),
                        base,
                        line_idx,
                    ));
                }
            }
        }
        out
    }

    /// Inline bounding boxes covering byte range `a..b` in device px.
    pub fn inline_range_boxes(&self, a: usize, b: usize) -> Vec<BoundingBox> {
        self.range_boxes(a, b).into_iter().map(|(bb, _)| bb).collect()
    }

    /// Horizontal span `(min_x, max_x)` in device px across all lines, or `None` when empty.
    pub fn extent(&self) -> Option<(f32, f32)> {
        let (lo, hi) = self.measured.lines.iter().fold((f32::MAX, f32::NEG_INFINITY), |(lo, hi), l| {
            let (x0, x1) = line_x_span_pt(l);
            (lo.min(x0), hi.max(x1))
        });
        (lo <= hi).then_some((lo * self.scale, hi * self.scale))
    }

    /// Contiguous vertical extent `(top, bottom)` in device px of lines overlapping `start..end`.
    pub fn line_span(&self, start: usize, end: usize, line_px: f32) -> Option<(f32, f32)> {
        if start >= end {
            return None;
        }
        let s = self.scale;
        let mut span: Option<(f32, f32)> = None;
        for line in &self.measured.lines {
            if line.bytes.start < end && start < line.bytes.end {
                let t = finite_or_zero(line.top) * s;
                let h = non_neg_finite(line.height) * s;
                let b = if h > 0.0 { t + h } else { t + line_px };
                span = Some(match span {
                    Some((lo, hi)) => (lo.min(t), hi.max(b)),
                    None => (t, b),
                });
            }
        }
        span
    }

    /// Lines formatted as [`BlockLine`]s in device px.
    pub fn block_lines(&self, line_px: f32) -> Vec<BlockLine> {
        let s = self.scale;
        self.measured
            .lines
            .iter()
            .map(|l| {
                let top = finite_or_zero(l.top) * s;
                let h = non_neg_finite(l.height) * s;
                let bottom = if h > 0.0 { top + h } else { top + line_px };
                BlockLine {
                    top,
                    bottom,
                    baseline: finite_or_zero(l.baseline) * s,
                    last: matches!(l.end, LineEnd::HardBreak | LineEnd::EndOfText),
                }
            })
            .collect()
    }

    /// Content byte window covered by visual lines overlapping device rows `top..bottom`.
    pub fn visible_byte_range(&self, top: f32, bottom: f32) -> Option<(usize, usize)> {
        let s = self.scale;
        let mut range: Option<(usize, usize)> = None;
        for line in &self.measured.lines {
            let ly0 = finite_or_zero(line.top) * s;
            let ly1 = (finite_or_zero(line.top) + non_neg_finite(line.height)) * s;
            if ly1 < top || ly0 > bottom {
                continue;
            }
            let end = line.bytes.end.saturating_add(1);
            range = Some(match range {
                Some((lo, hi)) => (lo.min(line.bytes.start), hi.max(end)),
                None => (line.bytes.start, end),
            });
        }
        range
    }

    /// End byte in `content` covered by the final visual line (for accessibility bounds).
    pub fn end_byte(&self, content: &str) -> Option<usize> {
        if content.is_empty() {
            return Some(0);
        }
        let last = self.measured.lines.last()?;
        if last.bytes.end > content.len() {
            return None;
        }
        let end = last.bytes.end;
        let br = if last.end == LineEnd::HardBreak {
            if content.as_bytes().get(end..end + 2) == Some(b"\r\n") {
                2
            } else if content.as_bytes().get(end) == Some(&b'\n')
                || content.as_bytes().get(end) == Some(&b'\r')
            {
                1
            } else {
                0
            }
        } else {
            0
        };
        Some(end + br)
    }

    fn line_index_for_cursor(&self, at: usize, side: Affinity) -> Option<usize> {
        let lines = &self.measured.lines;
        if lines.is_empty() {
            return None;
        }
        let target_side = CaretSide::from_affinity(side);
        if let Some(i) = lines
            .iter()
            .position(|l| l.carets.iter().any(|c| c.byte == at && c.side == target_side))
        {
            return Some(i);
        }
        if side == Affinity::Upstream
            && let Some(i) = lines
                .iter()
                .position(|l| l.end == LineEnd::SoftWrap && l.bytes.end == at)
        {
            return Some(i);
        }
        if side == Affinity::Downstream
            && let Some(i) = lines.iter().position(|l| l.bytes.start == at)
        {
            return Some(i);
        }
        if let Some(i) = lines.iter().position(|l| l.bytes.start <= at && at < l.bytes.end) {
            return Some(i);
        }
        if let Some(i) = lines.iter().position(|l| l.bytes.start <= at && at == l.bytes.end) {
            return Some(i);
        }
        if at < lines[0].bytes.start {
            return Some(0);
        }
        let mut best = lines.len() - 1;
        for (i, l) in lines.iter().enumerate() {
            if l.bytes.start <= at {
                best = i;
            }
        }
        Some(best)
    }

    fn line_index_for_y(&self, y_pt: f32) -> Option<usize> {
        let lines = &self.measured.lines;
        if lines.is_empty() {
            return None;
        }
        let y_pt = finite_or_zero(y_pt);
        for (i, l) in lines.iter().enumerate() {
            let t = finite_or_zero(l.top);
            let b = t + non_neg_finite(l.height);
            if y_pt >= t && y_pt < b {
                return Some(i);
            }
        }
        if y_pt < finite_or_zero(lines[0].top) {
            return Some(0);
        }
        let mut best = lines.len() - 1;
        let mut best_dist = f32::INFINITY;
        for (i, l) in lines.iter().enumerate() {
            let t = finite_or_zero(l.top);
            let b = t + non_neg_finite(l.height);
            let dist = if y_pt < t { t - y_pt } else if y_pt > b { y_pt - b } else { 0.0 };
            if dist < best_dist {
                best_dist = dist;
                best = i;
            }
        }
        Some(best)
    }
}

/// Whether any non-selected cluster on `line` occupies positive horizontal space inside
/// `(gap_start_px, gap_end_px)`, preventing adjacent bidi intervals from bridging across it.
fn has_unselected_cluster_between(
    line: &MeasuredLine,
    a: usize,
    b: usize,
    scale: f32,
    gap_start_px: f64,
    gap_end_px: f64,
) -> bool {
    line.clusters.iter().any(|cl| {
        if cl.bytes.start < b && a < cl.bytes.end {
            return false;
        }
        let cs = finite_or_zero(cl.x.start);
        let ce = finite_or_zero(cl.x.end);
        let lo = f64::from(cs.min(ce) * scale);
        let hi = f64::from(cs.max(ce) * scale);
        hi > lo && hi > gap_start_px + 1e-4 && lo < gap_end_px - 1e-4
    })
}

/// Whether `line`'s clusters (or caret stops) progress right-to-left in logical order.
fn line_is_rtl(line: &MeasuredLine) -> bool {
    if line.clusters.len() >= 2 {
        let mut first: Option<(usize, f32)> = None;
        let mut last: Option<(usize, f32)> = None;
        for cl in &line.clusters {
            let mid = (finite_or_zero(cl.x.start) + finite_or_zero(cl.x.end)) * 0.5;
            if first.is_none_or(|(b, _)| cl.bytes.start < b) {
                first = Some((cl.bytes.start, mid));
            }
            if last.is_none_or(|(b, _)| cl.bytes.start > b) {
                last = Some((cl.bytes.start, mid));
            }
        }
        if let (Some((fb, fx)), Some((lb, lx))) = (first, last)
            && fb < lb
            && (lx - fx).abs() > 1e-4
        {
            return lx < fx;
        }
    } else if let [cl] = line.clusters.as_slice() {
        let cs = finite_or_zero(cl.x.start);
        let ce = finite_or_zero(cl.x.end);
        if (ce - cs).abs() > 1e-4 && ce < cs {
            return true;
        }
    }
    if line.bytes.start < line.bytes.end && !line.carets.is_empty() {
        let sx = caret_x_on_line(line, line.bytes.start, Affinity::Downstream);
        let ex = caret_x_on_line(line, line.bytes.end, Affinity::Downstream);
        if (ex - sx).abs() > 1e-4 {
            return ex < sx;
        }
    }
    false
}

/// Logical-point horizontal span `(x0, x1)` for a selected [`LineEnd::HardBreak`]: placed on the
/// logical end side of `line` (left edge for RTL progression, right edge for LTR), matching the
/// end caret.
fn line_hard_break_span_pt(line: &MeasuredLine, scale: f32) -> (f32, f32) {
    let (span_start, span_end) = line_x_span_pt(line);
    let caret_end = caret_x_on_line(line, line.bytes.end, Affinity::Downstream);
    let adv = non_neg_finite(line.full_advance).max(non_neg_finite(line.advance));
    let nl_w = custom_newline_width_pt(line, scale);
    if line_is_rtl(line) {
        let end_x = span_start.min(caret_end).min(span_end - adv);
        (end_x - nl_w, end_x)
    } else {
        let end_x = span_end.max(caret_end).max(span_start + adv);
        (end_x, end_x + nl_w)
    }
}

/// Positive logical-point width allocated to a selected [`LineEnd::HardBreak`], matching
/// Parley's quarter-line-height newline selection advance.
fn custom_newline_width_pt(line: &MeasuredLine, scale: f32) -> f32 {
    let h = non_neg_finite(line.height);
    if h > 0.0 {
        return h * 0.25;
    }
    if let Some(w) = line
        .clusters
        .iter()
        .map(|c| (finite_or_zero(c.x.end) - finite_or_zero(c.x.start)).abs())
        .find(|&w| w > 0.0)
    {
        return w * 0.5;
    }
    1.0 / sanitize_scale(scale)
}

fn line_x_span_pt(line: &MeasuredLine) -> (f32, f32) {
    if !line.clusters.is_empty() {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for cl in &line.clusters {
            let cs = finite_or_zero(cl.x.start);
            let ce = finite_or_zero(cl.x.end);
            lo = lo.min(cs.min(ce));
            hi = hi.max(cs.max(ce));
        }
        if lo <= hi {
            return (lo, hi);
        }
    }
    if !line.carets.is_empty() {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for c in &line.carets {
            let x = finite_or_zero(c.x);
            lo = lo.min(x);
            hi = hi.max(x);
        }
        if lo <= hi {
            return (lo, hi.max(lo + non_neg_finite(line.advance)));
        }
    }
    (0.0, non_neg_finite(line.advance))
}

fn caret_x_on_line(line: &MeasuredLine, at: usize, side: Affinity) -> f32 {
    let target_side = CaretSide::from_affinity(side);
    if !line.carets.is_empty() {
        if let Some(c) = line.carets.iter().find(|c| c.byte == at && c.side == target_side) {
            return finite_or_zero(c.x);
        }
        if let Some(c) = line.carets.iter().find(|c| c.byte == at) {
            return finite_or_zero(c.x);
        }
        // Nearest caret stop without splitting mid-cluster.
        let mut best = &line.carets[0];
        let mut best_dist = best.byte.abs_diff(at);
        for c in &line.carets[1..] {
            let dist = c.byte.abs_diff(at);
            if dist < best_dist
                || (dist == best_dist && ((side == Affinity::Upstream && c.byte < best.byte)
                    || (side == Affinity::Downstream && c.byte > best.byte)))
            {
                best = c;
                best_dist = dist;
            }
        }
        return finite_or_zero(best.x);
    }
    if !line.clusters.is_empty() {
        if let Some(cl) = line.clusters.iter().find(|c| c.bytes.start == at) {
            return finite_or_zero(cl.x.start);
        }
        if let Some(cl) = line.clusters.iter().rev().find(|c| c.bytes.end == at) {
            return finite_or_zero(cl.x.end);
        }
        if let Some(cl) = line.clusters.iter().find(|c| c.bytes.start < at && at < c.bytes.end) {
            return finite_or_zero(if side == Affinity::Upstream { cl.x.end } else { cl.x.start });
        }
        let first = &line.clusters[0];
        if at < first.bytes.start {
            return finite_or_zero(first.x.start);
        }
        return line.clusters.last().map_or(0.0, |c| finite_or_zero(c.x.end));
    }
    if at <= line.bytes.start { 0.0 } else { non_neg_finite(line.advance) }
}

fn hit_line(line: &MeasuredLine, x_pt: f32) -> Hit {
    let x_pt = finite_or_zero(x_pt);
    let cluster_at = line
        .clusters
        .iter()
        .find(|c| {
            let lo = finite_or_zero(c.x.start).min(finite_or_zero(c.x.end));
            let hi = finite_or_zero(c.x.start).max(finite_or_zero(c.x.end));
            x_pt >= lo && x_pt < hi
        })
        .map(|c| c.bytes.start);

    if !line.carets.is_empty() {
        let mut best = &line.carets[0];
        let mut best_dist = (finite_or_zero(best.x) - x_pt).abs();
        for c in &line.carets[1..] {
            let cx = finite_or_zero(c.x);
            let dist = (cx - x_pt).abs();
            let better = if (dist - best_dist).abs() <= 1e-5 {
                let best_is_soft_end =
                    line.end == LineEnd::SoftWrap && best.byte == line.bytes.end && best.side == CaretSide::Upstream;
                let c_is_soft_end =
                    line.end == LineEnd::SoftWrap && c.byte == line.bytes.end && c.side == CaretSide::Upstream;
                c_is_soft_end && !best_is_soft_end
            } else {
                dist < best_dist
            };
            if better {
                best = c;
                best_dist = dist;
            }
        }
        let before = cluster_at.or_else(|| {
            (best.side == CaretSide::Upstream)
                .then(|| line.clusters.iter().rev().find(|c| c.bytes.end == best.byte).map(|c| c.bytes.start))
                .flatten()
        });
        return Hit { index: best.byte, side: best.side.to_affinity(), before };
    }

    if !line.clusters.is_empty() {
        let first = &line.clusters[0];
        if x_pt <= finite_or_zero(first.x.start) {
            return Hit { index: first.bytes.start, side: Affinity::Downstream, before: cluster_at };
        }
        for cl in &line.clusters {
            let s = finite_or_zero(cl.x.start);
            let e = finite_or_zero(cl.x.end);
            let mid = (s + e) * 0.5;
            if x_pt < mid {
                return Hit { index: cl.bytes.start, side: Affinity::Downstream, before: cluster_at };
            }
            if x_pt <= e {
                let is_soft_end = line.end == LineEnd::SoftWrap && cl.bytes.end == line.bytes.end;
                let side = if is_soft_end { Affinity::Upstream } else { Affinity::Downstream };
                let before = cluster_at.or(Some(cl.bytes.start));
                return Hit { index: cl.bytes.end, side, before };
            }
        }
        if let Some(last) = line.clusters.last() {
            let is_soft_end = line.end == LineEnd::SoftWrap && last.bytes.end == line.bytes.end;
            let side = if is_soft_end { Affinity::Upstream } else { Affinity::Downstream };
            let before = cluster_at.or_else(|| is_soft_end.then_some(last.bytes.start));
            return Hit { index: last.bytes.end, side, before };
        }
    }

    Hit { index: line.bytes.start, side: Affinity::Downstream, before: None }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_highlight_boxes(
    custom: &CustomTextLayout,
    range: Range<usize>,
    rows: Range<f32>,
    origin: [f32; 2],
    pad: f32,
    vpad: f32,
    radius: f32,
    color: Color,
    ring: Option<(Color, f32)>,
    byte: u32,
    out: &mut Vec<PaintedDeco>,
) {
    for (bb, _, line_idx) in custom.range_boxes_with_lines(range.start, range.end) {
        let w = (bb.x1 - bb.x0) as f32;
        if w <= 0.0 {
            continue;
        }
        if (bb.y1 as f32) < rows.start || (bb.y0 as f32) > rows.end {
            continue;
        }
        let x0 = origin[0] + bb.x0 as f32;
        let top = (origin[1] + bb.y0 as f32 - vpad).round();
        let bot = (origin[1] + bb.y1 as f32 + vpad).round();
        let rect = [x0 - pad, top, w + 2.0 * pad, (bot - top).max(0.0)];
        out.push(PaintedDeco::new(Deco { rect, color, radius }, ring, byte).with_line(line_idx as u32).as_highlight());
    }
}

