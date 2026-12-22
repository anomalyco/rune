//! Device-pixel query and geometry implementation for [`CustomTextLayout`].

use crate::Affinity;
use crate::BoundingBox;
use rune_core::tok::TextStyle;

use crate::{BlockLine, Hit, LineHeightMode};

use super::hit::{
    LINEAR_THRESHOLD, caret_x_on_sorted_line, has_unselected_cluster_between, hit_line,
    line_hard_break_span_pt, line_x_span_pt,
};
use super::{CaretSide, LineEnd, MeasuredLine, MeasuredText, finite_or_zero, non_neg_finite, sanitize_scale};

/// Construction-time monotonicity invariants enabling fail-closed binary-search queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineOrder {
    /// Non-overlapping ascending `line.bytes` and sorted `line.carets` within each line's range.
    bytes: bool,
    /// Non-overlapping ascending `cluster.bytes` within every line.
    clusters: bool,
    /// Finite non-overlapping ascending `[top, top + height)` intervals (with finite `top + height`).
    y: bool,
}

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
    order: LineOrder,
}

impl Clone for CustomTextLayout {
    fn clone(&self) -> Self {
        let measured = self.measured.clone();
        let lease = crate::layout::cache::LAYOUTS_GAUGE.track(measured_heap_bytes(&measured));
        Self {
            measured,
            scale: self.scale,
            width: self.width,
            full_width: self.full_width,
            height: self.height,
            lease,
            order: self.order,
        }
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
        Self::with_gauge(measured, scale, &crate::layout::cache::LAYOUTS_GAUGE)
    }

    #[cfg(test)]
    pub(crate) fn new_with_gauge(
        measured: MeasuredText,
        scale: f32,
        gauge: &'static procwatch::Gauge,
    ) -> Self {
        Self::with_gauge(measured, scale, gauge)
    }

    fn with_gauge(measured: MeasuredText, scale: f32, gauge: &'static procwatch::Gauge) -> Self {
        let s = sanitize_scale(scale);
        let width = measured.width() * s;
        let full_width = measured.full_width() * s;
        let height = measured.height() * s;
        let order = compute_line_order(&measured.lines);
        let lease = gauge.track(measured_heap_bytes(&measured));
        Self { measured, scale: s, width, full_width, height, lease, order }
    }

    #[inline]
    fn caret_x(&self, line: &MeasuredLine, at: usize, side: Affinity) -> f32 {
        caret_x_on_sorted_line(line, at, side, self.order.bytes, self.order.clusters)
    }

    #[inline]
    fn line_has_caret(&self, line: &MeasuredLine, at: usize, side: CaretSide) -> bool {
        if self.order.bytes {
            has_caret_sorted(&line.carets, at, side)
        } else {
            line.carets.iter().any(|c| c.byte == at && c.side == side)
        }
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
            return BoundingBox::new(0.0, 0.0, size, 0.0);
        };
        let line = &self.measured.lines[li];
        let x_px = f64::from(self.caret_x(line, at, side) * s);
        let y0 = f64::from(finite_or_zero(line.top) * s);
        let y1 = f64::from((finite_or_zero(line.top) + non_neg_finite(line.height)) * s);
        BoundingBox::new(x_px as f32, y0 as f32, x_px as f32 + size, y1 as f32)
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
                if let Some(last_c) = line.clusters.iter().max_by_key(|c| c.bytes.end) {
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
        let gx_px = goal.unwrap_or_else(|| self.caret_x(&self.measured.lines[li], at, side) * self.scale);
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
        let lines = &self.measured.lines;
        let (first, last) = if self.order.bytes && lines.len() > LINEAR_THRESHOLD {
            let lo = lines.partition_point(|l| l.bytes.end < a);
            let hi = lo + lines[lo..].partition_point(|l| l.bytes.start < b);
            (lo, hi)
        } else {
            (0, lines.len())
        };
        let s = self.scale;
        let mut intervals: Vec<(f64, f64)> = Vec::new();
        for (offset, line) in lines[first..last].iter().enumerate() {
            let line_idx = first + offset;
            let line_overlaps = line.bytes.start < b && a < line.bytes.end;
            let crosses_hard_break =
                line.end == LineEnd::HardBreak && a <= line.bytes.end && line.bytes.end < b;
            if !line_overlaps && !crosses_hard_break {
                continue;
            }
            intervals.clear();
            let mut matched_cluster = false;
            let clusters = if self.order.clusters && line.clusters.len() > LINEAR_THRESHOLD {
                let clo = line.clusters.partition_point(|c| c.bytes.end <= a);
                let chi = clo + line.clusters[clo..].partition_point(|c| c.bytes.start < b);
                &line.clusters[clo..chi]
            } else {
                line.clusters.as_slice()
            };
            for cl in clusters {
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
                let ca = self.caret_x(line, a.max(line.bytes.start), Affinity::Downstream);
                let cb = self.caret_x(line, b.min(line.bytes.end), Affinity::Upstream);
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
            rune_core::sort::small_sort_unstable_by(&mut intervals, |p, q| p.0.total_cmp(&q.0).is_lt());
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
                        BoundingBox::new(x0 as f32, top, x1 as f32, bot),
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
        let lines = &self.measured.lines;
        let slice = if self.order.bytes && lines.len() > LINEAR_THRESHOLD {
            let lo = lines.partition_point(|l| l.bytes.end <= start);
            let hi = lo + lines[lo..].partition_point(|l| l.bytes.start < end);
            &lines[lo..hi]
        } else {
            lines.as_slice()
        };
        let s = self.scale;
        let mut span: Option<(f32, f32)> = None;
        for line in slice {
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
        let lines = &self.measured.lines;
        let s = self.scale;
        let slice = if self.order.y && lines.len() > LINEAR_THRESHOLD {
            let first = if top.is_nan() {
                0
            } else {
                lines.partition_point(|l| (l.top + l.height) * s < top)
            };
            let last = if bottom.is_nan() {
                lines.len()
            } else {
                first + lines[first..].partition_point(|l| l.top * s <= bottom)
            };
            if first == last {
                return None;
            }
            if self.order.bytes {
                return Some((lines[first].bytes.start, lines[last - 1].bytes.end.saturating_add(1)));
            }
            &lines[first..last]
        } else {
            lines.as_slice()
        };
        let mut range: Option<(usize, usize)> = None;
        for line in slice {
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
        if self.order.bytes && lines.len() > LINEAR_THRESHOLD {
            return Some(line_index_for_cursor_monotonic(lines, at, side, target_side));
        }
        if let Some(i) = lines.iter().position(|l| self.line_has_caret(l, at, target_side)) {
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
        if self.order.y && lines.len() > LINEAR_THRESHOLD {
            return Some(line_index_for_y_monotonic(lines, y_pt));
        }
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

fn compute_line_order(lines: &[MeasuredLine]) -> LineOrder {
    let mut bytes = true;
    let mut clusters = true;
    let mut y = true;
    let mut prev_byte_end = 0usize;
    let mut prev_y_bottom = f32::NEG_INFINITY;
    for (idx, line) in lines.iter().enumerate() {
        if bytes {
            if line.bytes.start <= line.bytes.end && (idx == 0 || prev_byte_end <= line.bytes.start)
            {
                let mut prev_caret = line.bytes.start;
                for caret in &line.carets {
                    if !(prev_caret..=line.bytes.end).contains(&caret.byte) {
                        bytes = false;
                        break;
                    }
                    prev_caret = caret.byte;
                }
                prev_byte_end = line.bytes.end;
            } else {
                bytes = false;
            }
        }
        if clusters {
            let mut prev_cluster_end = 0usize;
            for (ci, cluster) in line.clusters.iter().enumerate() {
                if cluster.bytes.start > cluster.bytes.end
                    || (ci > 0 && prev_cluster_end > cluster.bytes.start)
                {
                    clusters = false;
                    break;
                }
                prev_cluster_end = cluster.bytes.end;
            }
        }
        if y {
            let bottom = line.top + line.height;
            if line.top.is_finite()
                && line.height.is_finite()
                && line.height >= 0.0
                && bottom.is_finite()
                && prev_y_bottom <= line.top
            {
                prev_y_bottom = bottom;
            } else {
                y = false;
            }
        }
        if !bytes && !clusters && !y {
            break;
        }
    }
    LineOrder { bytes, clusters, y }
}

fn has_caret_sorted(carets: &[super::CaretStop], at: usize, side: CaretSide) -> bool {
    let slice = if carets.len() > LINEAR_THRESHOLD {
        let start = carets.partition_point(|c| c.byte < at);
        &carets[start..]
    } else {
        carets
    };
    for caret in slice {
        if caret.byte == at && caret.side == side {
            return true;
        }
        if caret.byte > at {
            break;
        }
    }
    false
}

fn line_index_for_cursor_monotonic(
    lines: &[MeasuredLine],
    at: usize,
    side: Affinity,
    target_side: CaretSide,
) -> usize {
    let lo = lines.partition_point(|l| l.bytes.end < at);
    let hi = lo + lines[lo..].partition_point(|l| l.bytes.start <= at);
    if lo < hi {
        let window = &lines[lo..hi];
        if let Some(off) = window.iter().position(|l| has_caret_sorted(&l.carets, at, target_side))
        {
            return lo + off;
        }
        if side == Affinity::Upstream {
            let end_hi = if window[window.len() - 1].bytes.end == at {
                window.len()
            } else {
                window.len() - 1
            };
            if let Some(off) = window[..end_hi].iter().position(|l| l.end == LineEnd::SoftWrap) {
                return lo + off;
            }
        } else {
            let start_off = usize::from(window[0].bytes.start < at);
            if start_off < window.len() {
                return lo + start_off;
            }
        }
        if at < window[window.len() - 1].bytes.end {
            return hi - 1;
        }
        return lo;
    }
    hi.saturating_sub(1)
}

fn line_index_for_y_monotonic(lines: &[MeasuredLine], y_pt: f32) -> usize {
    let idx = lines.partition_point(|l| l.top + l.height <= y_pt);
    if let Some(line) = lines.get(idx)
        && y_pt >= line.top
    {
        return idx;
    }
    if idx == 0 {
        return 0;
    }
    let prev_bottom = lines[idx - 1].top + lines[idx - 1].height;
    let prev_dist = if y_pt > prev_bottom { y_pt - prev_bottom } else { 0.0 };
    let next_dist = lines.get(idx).map_or(f32::INFINITY, |l| l.top - y_pt);
    if prev_dist <= next_dist {
        if !prev_dist.is_finite() {
            return lines.len() - 1;
        }
        return lines[..idx].partition_point(|l| y_pt - (l.top + l.height) > prev_dist);
    }
    idx
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod index_tests;
