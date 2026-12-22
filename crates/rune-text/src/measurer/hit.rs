//! Hit-testing, caret positioning, BiDi/RTL cluster geometry, and highlight boxes for
//! [`CustomTextLayout`].

use std::ops::Range;

use crate::Affinity;
use rune_core::color::Color;

use crate::Hit;
use crate::layout::decorations::{Deco, Decoration, PaintedDeco};

use super::{
    CaretSide, CustomTextLayout, LineEnd, MeasuredLine, VisualCluster, finite_or_zero,
    non_neg_finite, sanitize_scale,
};

/// Whether any non-selected cluster on `line` occupies positive horizontal space inside
/// `(gap_start_px, gap_end_px)`, preventing adjacent bidi intervals from bridging across it.
pub(super) fn has_unselected_cluster_between(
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

/// Whether `cl` progresses right-to-left on `line`, handling reversed spans (`x.start > x.end`),
/// visual-order ascending RTL spans, and mixed BiDi runs (`"Hi שלום"`).
fn cluster_is_rtl(line: &MeasuredLine, cl: &VisualCluster) -> bool {
    let s = finite_or_zero(cl.x.start);
    let e = finite_or_zero(cl.x.end);
    if s > e + 1e-5 {
        return true;
    }
    let (lo, hi) = (s.min(e), s.max(e));
    let mid = (lo + hi) * 0.5;
    let next = line
        .clusters
        .iter()
        .find(|c| c.bytes.start == cl.bytes.end && c.bytes.end > c.bytes.start)
        .and_then(|c| {
            let (cs, ce) = (finite_or_zero(c.x.start), finite_or_zero(c.x.end));
            let (nlo, nhi) = (cs.min(ce), cs.max(ce));
            let nmid = (nlo + nhi) * 0.5;
            ((nmid - mid).abs() > 1e-4).then(|| ((nlo - hi).max(lo - nhi).max(0.0), nmid))
        });
    let prev = line
        .clusters
        .iter()
        .rev()
        .find(|c| c.bytes.end == cl.bytes.start && c.bytes.end > c.bytes.start)
        .and_then(|c| {
            let (cs, ce) = (finite_or_zero(c.x.start), finite_or_zero(c.x.end));
            let (plo, phi) = (cs.min(ce), cs.max(ce));
            let pmid = (plo + phi) * 0.5;
            ((pmid - mid).abs() > 1e-4).then(|| ((plo - hi).max(lo - phi).max(0.0), pmid))
        });
    match (next, prev) {
        (Some((ng, nmid)), Some((pg, pmid))) => {
            if ng <= pg + 1e-4 { nmid < mid } else { pmid > mid }
        }
        (Some((_, nmid)), None) => nmid < mid,
        (None, Some((_, pmid))) => pmid > mid,
        (None, None) => line_is_rtl(line),
    }
}

#[inline]
fn cluster_x_bounds(cl: &VisualCluster) -> (f32, f32) {
    let s = finite_or_zero(cl.x.start);
    let e = finite_or_zero(cl.x.end);
    (s.min(e), s.max(e))
}

/// Returns `(lo, hi, rtl, leading_x, trailing_x)` for `cl` on `line` in logical points.
fn cluster_edges(line: &MeasuredLine, cl: &VisualCluster) -> (f32, f32, bool, f32, f32) {
    let (lo, hi) = cluster_x_bounds(cl);
    let rtl = cluster_is_rtl(line, cl);
    let (leading_x, trailing_x) = if rtl { (hi, lo) } else { (lo, hi) };
    (lo, hi, rtl, leading_x, trailing_x)
}

/// Logical-point horizontal span `(x0, x1)` for a selected [`LineEnd::HardBreak`]: placed on the
/// logical end side of `line` (left edge for RTL progression, right edge for LTR), matching the
/// end caret.
pub(super) fn line_hard_break_span_pt(line: &MeasuredLine, scale: f32) -> (f32, f32) {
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

pub(super) fn line_x_span_pt(line: &MeasuredLine) -> (f32, f32) {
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

/// Slice length at or below which linear scans avoid binary-search branch overhead.
pub(super) const LINEAR_THRESHOLD: usize = 8;

pub(super) fn caret_x_on_line(line: &MeasuredLine, at: usize, side: Affinity) -> f32 {
    caret_x_on_sorted_line(line, at, side, false, false)
}

/// Like [`caret_x_on_line`], binary-searching `line.carets` when `carets_sorted` is `true`
/// (non-decreasing `byte`) and `line.clusters` when `clusters_sorted` is `true` (non-overlapping,
/// non-decreasing byte ranges). Small slices (`<= LINEAR_THRESHOLD`) and unsorted lines use the
/// exact linear scan.
pub(super) fn caret_x_on_sorted_line(
    line: &MeasuredLine,
    at: usize,
    side: Affinity,
    carets_sorted: bool,
    clusters_sorted: bool,
) -> f32 {
    let target_side = CaretSide::from_affinity(side);
    if !line.carets.is_empty() {
        if carets_sorted && line.carets.len() > LINEAR_THRESHOLD {
            return caret_x_on_sorted_carets(&line.carets, at, side, target_side);
        }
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
                || (dist == best_dist
                    && ((side == Affinity::Upstream && c.byte < best.byte)
                        || (side == Affinity::Downstream && c.byte > best.byte)))
            {
                best = c;
                best_dist = dist;
            }
        }
        return finite_or_zero(best.x);
    }
    if !line.clusters.is_empty() {
        if clusters_sorted && line.clusters.len() > LINEAR_THRESHOLD {
            return caret_x_on_sorted_clusters(line, at, side);
        }
        if side == Affinity::Upstream {
            if let Some(cl) = line.clusters.iter().rev().find(|c| c.bytes.end == at) {
                return cluster_edges(line, cl).4;
            }
            if let Some(cl) = line.clusters.iter().find(|c| c.bytes.start == at) {
                return cluster_edges(line, cl).3;
            }
        } else {
            if let Some(cl) = line.clusters.iter().find(|c| c.bytes.start == at) {
                return cluster_edges(line, cl).3;
            }
            if let Some(cl) = line.clusters.iter().rev().find(|c| c.bytes.end == at) {
                return cluster_edges(line, cl).4;
            }
        }
        if let Some(cl) = line.clusters.iter().find(|c| c.bytes.start < at && at < c.bytes.end) {
            let (_, _, _, leading_x, trailing_x) = cluster_edges(line, cl);
            return if side == Affinity::Upstream { trailing_x } else { leading_x };
        }
        if let Some(first) = line.clusters.iter().min_by_key(|c| c.bytes.start)
            && at < first.bytes.start
        {
            return cluster_edges(line, first).3;
        }
        if let Some(prev) = line.clusters.iter().filter(|c| c.bytes.end <= at).max_by_key(|c| c.bytes.end) {
            return cluster_edges(line, prev).4;
        }
        if let Some(last) = line.clusters.iter().max_by_key(|c| c.bytes.end) {
            return cluster_edges(line, last).4;
        }
    }
    if at <= line.bytes.start { 0.0 } else { non_neg_finite(line.advance) }
}

fn caret_x_on_sorted_carets(
    carets: &[super::CaretStop],
    at: usize,
    side: Affinity,
    target_side: CaretSide,
) -> f32 {
    let pos = carets.partition_point(|c| c.byte < at);
    if pos < carets.len() && carets[pos].byte == at {
        if let Some(c) = carets[pos..]
            .iter()
            .take_while(|c| c.byte == at)
            .find(|c| c.side == target_side)
        {
            return finite_or_zero(c.x);
        }
        return finite_or_zero(carets[pos].x);
    }
    if pos == 0 {
        return finite_or_zero(carets[0].x);
    }
    let left_byte = carets[pos - 1].byte;
    let left = carets[..pos].partition_point(|c| c.byte < left_byte);
    if pos == carets.len() {
        return finite_or_zero(carets[left].x);
    }
    let left_dist = at - left_byte;
    let right_dist = carets[pos].byte - at;
    let chosen = if left_dist < right_dist || (left_dist == right_dist && side == Affinity::Upstream) {
        left
    } else {
        pos
    };
    finite_or_zero(carets[chosen].x)
}

fn caret_x_on_sorted_clusters(line: &MeasuredLine, at: usize, side: Affinity) -> f32 {
    let clusters = &line.clusters;
    let lo = clusters.partition_point(|c| c.bytes.end < at);
    let hi = lo + clusters[lo..].partition_point(|c| c.bytes.start <= at);
    if lo < hi {
        let window = &clusters[lo..hi];
        let end_match = if window[window.len() - 1].bytes.end == at {
            Some(&window[window.len() - 1])
        } else if window.len() >= 2 {
            Some(&window[window.len() - 2])
        } else {
            None
        };
        let start_match = if window[0].bytes.start == at {
            Some(&window[0])
        } else if window.len() >= 2 {
            Some(&window[1])
        } else {
            None
        };
        if side == Affinity::Upstream {
            if let Some(cl) = end_match {
                return cluster_edges(line, cl).4;
            }
            if let Some(cl) = start_match {
                return cluster_edges(line, cl).3;
            }
        } else {
            if let Some(cl) = start_match {
                return cluster_edges(line, cl).3;
            }
            if let Some(cl) = end_match {
                return cluster_edges(line, cl).4;
            }
        }
        let (_, _, _, leading_x, trailing_x) = cluster_edges(line, &window[0]);
        return if side == Affinity::Upstream { trailing_x } else { leading_x };
    }
    if hi == 0 {
        return cluster_edges(line, &clusters[0]).3;
    }
    cluster_edges(line, &clusters[hi - 1]).4
}

fn hit_cluster_edge(
    line: &MeasuredLine,
    cl: &VisualCluster,
    left_edge: bool,
    cluster_at: Option<usize>,
    prefer_before: bool,
) -> Hit {
    let (_, _, rtl, _, trailing_x) = cluster_edges(line, cl);
    let trailing = if left_edge { rtl } else { !rtl };
    if trailing {
        let is_soft_end = line.end == LineEnd::SoftWrap && cl.bytes.end == line.bytes.end;
        let split_bidi = !is_soft_end
            && line
                .clusters
                .iter()
                .find(|c| c.bytes.start == cl.bytes.end && c.bytes.end > c.bytes.start)
                .is_some_and(|next| (cluster_edges(line, next).3 - trailing_x).abs() > 1e-3);
        let upstream = is_soft_end || split_bidi;
        let side = if upstream { Affinity::Upstream } else { Affinity::Downstream };
        let before = cluster_at.or_else(|| (prefer_before || upstream).then_some(cl.bytes.start));
        Hit { index: cl.bytes.end, side, before }
    } else {
        Hit { index: cl.bytes.start, side: Affinity::Downstream, before: cluster_at }
    }
}

pub(super) fn hit_line(line: &MeasuredLine, x_pt: f32) -> Hit {
    let x_pt = finite_or_zero(x_pt);
    let cluster_at = line
        .clusters
        .iter()
        .find(|c| {
            let (lo, hi) = cluster_x_bounds(c);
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
        let mut min_cl = &line.clusters[0];
        let mut max_cl = &line.clusters[0];
        let (mut min_lo, mut max_hi) = cluster_x_bounds(min_cl);
        let mut containing = (x_pt >= min_lo && x_pt < max_hi).then_some((min_cl, min_lo, max_hi));
        let mut nearest = (
            min_cl,
            (min_lo - x_pt).max(x_pt - max_hi).max(0.0),
            min_lo,
            max_hi,
        );
        for cl in &line.clusters[1..] {
            let (lo, hi) = cluster_x_bounds(cl);
            if lo < min_lo {
                min_lo = lo;
                min_cl = cl;
            }
            if hi > max_hi {
                max_hi = hi;
                max_cl = cl;
            }
            if containing.is_none() && x_pt >= lo && x_pt < hi {
                containing = Some((cl, lo, hi));
            }
            let dist = (lo - x_pt).max(x_pt - hi).max(0.0);
            if dist < nearest.1 {
                nearest = (cl, dist, lo, hi);
            }
        }
        if x_pt <= min_lo {
            return hit_cluster_edge(line, min_cl, true, cluster_at, false);
        }
        if x_pt >= max_hi {
            return hit_cluster_edge(line, max_cl, false, cluster_at, false);
        }
        let (cl, lo, hi) = containing.unwrap_or((nearest.0, nearest.2, nearest.3));
        return hit_cluster_edge(line, cl, x_pt < (lo + hi) * 0.5, cluster_at, true);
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
        let w = bb.x1 - bb.x0;
        if w <= 0.0 {
            continue;
        }
        if (bb.y1) < rows.start || (bb.y0) > rows.end {
            continue;
        }
        let x0 = origin[0] + bb.x0;
        let top = (origin[1] + bb.y0 - vpad).round();
        let bot = (origin[1] + bb.y1 + vpad).round();
        let rect = [x0 - pad, top, w + 2.0 * pad, (bot - top).max(0.0)];
        out.push(
            PaintedDeco::new(Deco { rect, color, radius }, ring, byte)
                .with_line(line_idx as u32)
                .as_highlight(),
        );
    }
}
