// Copyright 2014 Google Inc.
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia (`SkDashPath`, `SkContourMeasure`) and `tiny-skia-path`
// under the BSD-3-Clause license; see `crates/rune-svg/LICENSE-BSD-3-CLAUSE`.

//! Fused single-pass bounded contour measurement and path dashing writing directly into a
//! caller-supplied [`PathBuf`] scratch buffer.

use crate::geom::Point;

use super::geom::{
    NormalizedF32, NormalizedF32Exclusive, chop_cubic_at2, chop_quad_at, eval_cubic_pos_at,
    eval_quad_at, pt_distance, pt_is_finite,
};
use super::{MAX_RES_SCALE, MIN_RES_SCALE, PathBuf, PathBuilder, Segment, Verb};

const MAX_T_VALUE: u32 = 0x3FFF_FFFF;
const MAX_DASH_SEGMENTS_CAP: usize = 65_536;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum SegKind {
    Line,
    Quad,
    Cubic,
}

#[derive(Copy, Clone, Debug)]
struct MeasuredSeg {
    distance: f32,
    point_index: usize,
    t_value: u32,
    kind: SegKind,
}

impl MeasuredSeg {
    #[inline]
    fn scalar_t(&self) -> f32 {
        debug_assert!(self.t_value <= MAX_T_VALUE);
        const MAX_T_RECIPROCAL: f32 = 1.0 / MAX_T_VALUE as f32;
        self.t_value as f32 * MAX_T_RECIPROCAL
    }
}

#[derive(Copy, Clone, Debug)]
struct ContourSpan {
    seg_start: usize,
    seg_end: usize,
    pt_start: usize,
    pt_end: usize,
    length: f32,
    is_closed: bool,
}

/// Result of emitting dashed subpaths from measured contours into `out`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EmitDashResult {
    /// At least one non-empty dashed subpath was written into `out`.
    Dashed,
    /// Dash pattern produced no visible subpaths (`out` is cleared).
    Empty,
    /// Emitting across all contours exceeded the caller's global `max_segments` cap (`out` cleared).
    BudgetExceeded,
}

/// Reusable scratch storage for single-pass bounded contour measurement and dashing.
#[derive(Default, Debug)]
pub struct DashScratch {
    segments: Vec<MeasuredSeg>,
    points: Vec<Point>,
    contours: Vec<ContourSpan>,
    builder: PathBuilder,
}

impl DashScratch {
    pub fn clear(&mut self) {
        self.segments.clear();
        self.points.clear();
        self.contours.clear();
        self.builder.clear();
    }

    /// Total heap bytes currently retained by this dash scratch buffer.
    pub fn heap_bytes(&self) -> usize {
        self.segments
            .capacity()
            .saturating_mul(std::mem::size_of::<MeasuredSeg>())
            .saturating_add(self.points.capacity().saturating_mul(std::mem::size_of::<Point>()))
            .saturating_add(self.contours.capacity().saturating_mul(std::mem::size_of::<ContourSpan>()))
            .saturating_add(self.builder.heap_bytes())
    }

    pub fn shrink_scratch(&mut self, max_cap: usize) {
        if self.segments.capacity() > max_cap {
            self.segments.clear();
            self.segments.shrink_to(max_cap / 4);
        }
        if self.points.capacity() > max_cap {
            self.points.clear();
            self.points.shrink_to(max_cap / 4);
        }
        if self.contours.capacity() > max_cap / 8 {
            self.contours.clear();
            self.contours.shrink_to(16);
        }
        self.builder.shrink_scratch(max_cap);
    }
}

struct MeasureCtx<'a> {
    segments: &'a mut Vec<MeasuredSeg>,
    point_index: usize,
    tol: f32,
    budget: &'a mut usize,
}

/// Measures all contours of `path` in a single bounded pass, populating `scratch` with measured
/// contour spans and returning the total arc length (accumulated as per-contour `f32` summed in
/// `f64`, matching Skia / Chromium).
pub fn measure_contours(
    path: &PathBuf,
    res_scale: f32,
    budget: &mut usize,
    scratch: &mut DashScratch,
) -> Option<f64> {
    scratch.clear();
    if !res_scale.is_finite() || res_scale <= 0.0 {
        return None;
    }
    let res_scale = res_scale.clamp(MIN_RES_SCALE, MAX_RES_SCALE);
    let tolerance = 0.5 * (1.0 / res_scale);
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return None;
    }

    let mut total = 0.0f64;
    let mut seg_start = 0usize;
    let mut pt_start = 0usize;
    let mut point_index = 0usize;
    let mut distance = 0.0f32;
    let mut prev_p = Point::ZERO;
    let mut has_contour = false;
    let mut have_seen_close = false;

    let mut iter = path.segments();
    while let Some(seg) = iter.next() {
        consume_budget(budget)?;
        match seg {
            Segment::MoveTo(p0) => {
                if !pt_is_finite(p0) {
                    return None;
                }
                if has_contour {
                    finish_measured_contour(
                        scratch,
                        seg_start,
                        pt_start,
                        point_index,
                        distance,
                        have_seen_close,
                        &mut total,
                    )?;
                }
                seg_start = scratch.segments.len();
                pt_start = scratch.points.len();
                scratch.points.push(p0);
                point_index = 0;
                distance = 0.0;
                prev_p = p0;
                has_contour = true;
                have_seen_close = false;
            }
            Segment::LineTo(p0) => {
                if !pt_is_finite(p0) || !has_contour {
                    return None;
                }
                let prev_d = distance;
                distance = push_line_seg(&mut scratch.segments, prev_p, p0, distance, point_index)?;
                if distance > prev_d {
                    scratch.points.push(p0);
                    point_index += 1;
                }
                prev_p = p0;
            }
            Segment::QuadTo(p0, p1) | Segment::ConicTo(p0, p1, _) => {
                if !pt_is_finite(p0) || !pt_is_finite(p1) || !has_contour {
                    return None;
                }
                let prev_d = distance;
                let mut ctx = MeasureCtx {
                    segments: &mut scratch.segments,
                    point_index,
                    tol: tolerance,
                    budget,
                };
                distance = push_quad_segs(&mut ctx, [prev_p, p0, p1], distance, 0, MAX_T_VALUE)?;
                if distance > prev_d {
                    scratch.points.push(p0);
                    scratch.points.push(p1);
                    point_index += 2;
                }
                prev_p = p1;
            }
            Segment::CubicTo(p0, p1, p2) => {
                if !pt_is_finite(p0) || !pt_is_finite(p1) || !pt_is_finite(p2) || !has_contour {
                    return None;
                }
                let prev_d = distance;
                let mut ctx = MeasureCtx {
                    segments: &mut scratch.segments,
                    point_index,
                    tol: tolerance,
                    budget,
                };
                distance =
                    push_cubic_segs(&mut ctx, [prev_p, p0, p1, p2], distance, 0, MAX_T_VALUE)?;
                if distance > prev_d {
                    scratch.points.push(p0);
                    scratch.points.push(p1);
                    scratch.points.push(p2);
                    point_index += 3;
                }
                prev_p = p2;
            }
            Segment::Close => {
                if has_contour {
                    have_seen_close = true;
                    if iter.next_verb() == Some(Verb::Move) || iter.next_verb().is_none() {
                        finish_measured_contour(
                            scratch,
                            seg_start,
                            pt_start,
                            point_index,
                            distance,
                            true,
                            &mut total,
                        )?;
                        has_contour = false;
                        have_seen_close = false;
                    }
                }
            }
        }
    }

    if has_contour {
        finish_measured_contour(
            scratch,
            seg_start,
            pt_start,
            point_index,
            distance,
            have_seen_close,
            &mut total,
        )?;
    }

    total.is_finite().then_some(total)
}

fn finish_measured_contour(
    scratch: &mut DashScratch,
    seg_start: usize,
    pt_start: usize,
    point_index: usize,
    mut distance: f32,
    is_closed: bool,
    total: &mut f64,
) -> Option<()> {
    if !distance.is_finite() {
        return None;
    }
    if is_closed {
        let prev_d = distance;
        let first_pt = scratch.points[pt_start];
        let last_pt = scratch.points[pt_start + point_index];
        distance = push_line_seg(
            &mut scratch.segments,
            last_pt,
            first_pt,
            distance,
            point_index,
        )?;
        if distance > prev_d {
            scratch.points.push(first_pt);
        }
    }
    *total += f64::from(distance);
    if !total.is_finite() {
        return None;
    }
    let pt_end = scratch.points.len();
    let seg_end = scratch.segments.len();
    if pt_end > pt_start {
        scratch.contours.push(ContourSpan {
            seg_start,
            seg_end,
            pt_start,
            pt_end,
            length: distance,
            is_closed,
        });
    }
    Some(())
}

/// Emits dashed subpaths from the contours previously measured into `scratch` directly into `out`,
/// enforcing a global `max_segments` cap across all contour restarts.
pub fn emit_dashed(
    scratch: &mut DashScratch,
    intervals: &[f32],
    offset: f32,
    max_segments: usize,
    out: &mut PathBuf,
) -> EmitDashResult {
    if intervals.len() < 2
        || (intervals.len() & 1) != 0
        || !offset.is_finite()
        || intervals.iter().any(|&v| !v.is_finite() || v < 0.0)
    {
        out.clear();
        return EmitDashResult::Empty;
    }
    let interval_len_f64: f64 = intervals.iter().map(|&v| f64::from(v)).sum();
    if !interval_len_f64.is_finite()
        || interval_len_f64 <= 0.0
        || interval_len_f64 > f64::from(f32::MAX)
    {
        out.clear();
        return EmitDashResult::Empty;
    }
    let interval_len = interval_len_f64 as f32;
    let max_segments = max_segments.min(MAX_DASH_SEGMENTS_CAP);
    let on_per_cycle = (intervals.len() / 2) as f64;
    let mut min_emitted = 0.0f64;
    for c in &scratch.contours {
        if c.length.is_finite() && c.length > 0.0 {
            let cycles = ((f64::from(c.length) / interval_len_f64).floor() - 1.0).max(0.0);
            min_emitted += cycles * on_per_cycle;
            if !min_emitted.is_finite() || min_emitted > max_segments as f64 {
                out.clear();
                return EmitDashResult::BudgetExceeded;
            }
        }
    }

    let adj_offset = adjust_dash_offset(offset, interval_len);
    let (first_len, first_index) = find_first_interval(intervals, adj_offset);

    scratch.builder.clear();
    let mut emitted_segments = 0usize;

    for contour_idx in 0..scratch.contours.len() {
        let c = scratch.contours[contour_idx];
        let mut skip_first_segment = c.is_closed;
        let mut added_segment = false;
        let length = c.length;
        let mut index = first_index;
        let mut distance = 0.0f32;
        let mut d_len = first_len;
        let mut no_progress_steps = 0usize;

        while distance < length {
            added_segment = false;
            if (index & 1) == 0 && !skip_first_segment {
                emitted_segments += 1;
                if emitted_segments > max_segments {
                    scratch.builder.clear();
                    out.clear();
                    return EmitDashResult::BudgetExceeded;
                }
                added_segment = true;
                push_contour_segment(
                    &scratch.segments[c.seg_start..c.seg_end],
                    &scratch.points[c.pt_start..c.pt_end],
                    c.length,
                    distance,
                    distance + d_len,
                    true,
                    &mut scratch.builder,
                );
            }

            // Advance through sub-ULP entries (e.g. `4.0 + 1e-8 == 4.0` in `f32`) and only stop
            // if a full pattern cycle makes zero forward progress.
            let next_dist = distance + d_len;
            if next_dist > distance {
                no_progress_steps = 0;
            } else {
                no_progress_steps += 1;
                if no_progress_steps >= intervals.len() {
                    break;
                }
            }
            distance = next_dist;
            skip_first_segment = false;

            index += 1;
            if index == intervals.len() {
                index = 0;
            }
            d_len = intervals[index];
        }

        if c.is_closed && (first_index & 1) == 0 && first_len >= 0.0 {
            if !added_segment {
                emitted_segments += 1;
                if emitted_segments > max_segments {
                    scratch.builder.clear();
                    out.clear();
                    return EmitDashResult::BudgetExceeded;
                }
            }
            push_contour_segment(
                &scratch.segments[c.seg_start..c.seg_end],
                &scratch.points[c.pt_start..c.pt_end],
                c.length,
                0.0,
                first_len,
                !added_segment,
                &mut scratch.builder,
            );
        }
    }

    if scratch.builder.finish_into(out) {
        EmitDashResult::Dashed
    } else {
        EmitDashResult::Empty
    }
}

fn adjust_dash_offset(offset: f32, len: f32) -> f32 {
    if !offset.is_finite() || !len.is_finite() || len <= 0.0 {
        return 0.0;
    }
    let rem = offset.rem_euclid(len);
    if rem.is_finite() && rem >= 0.0 && rem < len { rem } else { 0.0 }
}

fn find_first_interval(dash_array: &[f32], mut dash_offset: f32) -> (f32, usize) {
    for (i, &gap) in dash_array.iter().enumerate() {
        if dash_offset > gap || (dash_offset == gap && gap != 0.0) {
            dash_offset -= gap;
        } else {
            return ((gap - dash_offset).max(0.0), i);
        }
    }
    (dash_array[0], 0)
}

fn push_contour_segment(
    segments: &[MeasuredSeg],
    points: &[Point],
    length: f32,
    mut start_d: f32,
    mut stop_d: f32,
    start_with_move_to: bool,
    pb: &mut PathBuilder,
) {
    if start_d < 0.0 {
        start_d = 0.0;
    }
    if stop_d > length {
        stop_d = length;
    }
    if start_d > stop_d || start_d.is_nan() || stop_d.is_nan() || segments.is_empty() {
        return;
    }

    let Some((seg_index, mut start_t)) = distance_to_segment(segments, start_d) else {
        return;
    };
    let mut seg = segments[seg_index];
    let Some((stop_seg_index, stop_t)) = distance_to_segment(segments, stop_d) else {
        return;
    };
    let stop_seg = segments[stop_seg_index];

    if start_with_move_to {
        let p = eval_segment_pos(&points[seg.point_index..], seg.kind, start_t);
        pb.move_to(p.x, p.y);
    }

    if seg.point_index == stop_seg.point_index {
        segment_to(&points[seg.point_index..], seg.kind, start_t, stop_t, pb);
    } else {
        let mut new_seg_index = seg_index;
        loop {
            segment_to(
                &points[seg.point_index..],
                seg.kind,
                start_t,
                NormalizedF32::ONE,
                pb,
            );
            let old_point_index = seg.point_index;
            loop {
                new_seg_index += 1;
                if segments[new_seg_index].point_index != old_point_index {
                    break;
                }
            }
            seg = segments[new_seg_index];
            start_t = NormalizedF32::ZERO;
            if seg.point_index >= stop_seg.point_index {
                break;
            }
        }
        segment_to(
            &points[seg.point_index..],
            seg.kind,
            NormalizedF32::ZERO,
            stop_t,
            pb,
        );
    }
}

fn distance_to_segment(segments: &[MeasuredSeg], distance: f32) -> Option<(usize, NormalizedF32)> {
    let mut index = find_segment(segments, distance);
    index ^= index >> 31;
    let index = index as usize;
    let seg = segments[index];

    let mut start_t = 0.0f32;
    let mut start_d = 0.0f32;
    if index > 0 {
        start_d = segments[index - 1].distance;
        if segments[index - 1].point_index == seg.point_index {
            start_t = segments[index - 1].scalar_t();
        }
    }

    let t = start_t + (seg.scalar_t() - start_t) * (distance - start_d) / (seg.distance - start_d);
    Some((index, NormalizedF32::new(t)?))
}

fn find_segment(base: &[MeasuredSeg], key: f32) -> i32 {
    let mut lo = 0u32;
    let mut hi = (base.len() - 1) as u32;
    while lo < hi {
        let mid = (hi + lo) >> 1;
        if base[mid as usize].distance < key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if base[hi as usize].distance < key {
        hi += 1;
        hi = !hi;
    } else if key < base[hi as usize].distance {
        hi = !hi;
    }
    hi as i32
}

fn eval_segment_pos(points: &[Point], kind: SegKind, t: NormalizedF32) -> Point {
    match kind {
        SegKind::Line => Point::new(
            interp(points[0].x, points[1].x, t),
            interp(points[0].y, points[1].y, t),
        ),
        SegKind::Quad => eval_quad_at(&[points[0], points[1], points[2]], t),
        SegKind::Cubic => eval_cubic_pos_at(&[points[0], points[1], points[2], points[3]], t),
    }
}

fn segment_to(
    points: &[Point],
    kind: SegKind,
    start_t: NormalizedF32,
    stop_t: NormalizedF32,
    pb: &mut PathBuilder,
) {
    if start_t == stop_t {
        if let Some(pt) = pb.last_point() {
            pb.line_to(pt.x, pt.y);
        }
        return;
    }

    match kind {
        SegKind::Line => {
            if stop_t == NormalizedF32::ONE {
                pb.line_to(points[1].x, points[1].y);
            } else {
                pb.line_to(
                    interp(points[0].x, points[1].x, stop_t),
                    interp(points[0].y, points[1].y, stop_t),
                );
            }
        }
        SegKind::Quad => {
            let mut tmp0 = [Point::ZERO; 5];
            let mut tmp1 = [Point::ZERO; 5];
            if start_t == NormalizedF32::ZERO {
                if stop_t == NormalizedF32::ONE {
                    pb.quad_to_pt(points[1], points[2]);
                } else {
                    let st = NormalizedF32Exclusive::new_bounded(stop_t.get());
                    chop_quad_at(points, st, &mut tmp0);
                    pb.quad_to_pt(tmp0[1], tmp0[2]);
                }
            } else {
                let st = NormalizedF32Exclusive::new_bounded(start_t.get());
                chop_quad_at(points, st, &mut tmp0);
                if stop_t == NormalizedF32::ONE {
                    pb.quad_to_pt(tmp0[3], tmp0[4]);
                } else {
                    let new_t = (stop_t.get() - start_t.get()) / (1.0 - start_t.get());
                    let new_t = NormalizedF32Exclusive::new_bounded(new_t);
                    chop_quad_at(&tmp0[2..], new_t, &mut tmp1);
                    pb.quad_to_pt(tmp1[1], tmp1[2]);
                }
            }
        }
        SegKind::Cubic => {
            let mut tmp0 = [Point::ZERO; 7];
            let mut tmp1 = [Point::ZERO; 7];
            let src = [points[0], points[1], points[2], points[3]];
            if start_t == NormalizedF32::ZERO {
                if stop_t == NormalizedF32::ONE {
                    pb.cubic_to_pt(points[1], points[2], points[3]);
                } else {
                    let st = NormalizedF32Exclusive::new_bounded(stop_t.get());
                    chop_cubic_at2(&src, st, &mut tmp0);
                    pb.cubic_to_pt(tmp0[1], tmp0[2], tmp0[3]);
                }
            } else {
                let st = NormalizedF32Exclusive::new_bounded(start_t.get());
                chop_cubic_at2(&src, st, &mut tmp0);
                if stop_t == NormalizedF32::ONE {
                    pb.cubic_to_pt(tmp0[4], tmp0[5], tmp0[6]);
                } else {
                    let new_t = (stop_t.get() - start_t.get()) / (1.0 - start_t.get());
                    let new_t = NormalizedF32Exclusive::new_bounded(new_t);
                    let tail = [tmp0[3], tmp0[4], tmp0[5], tmp0[6]];
                    chop_cubic_at2(&tail, new_t, &mut tmp1);
                    pb.cubic_to_pt(tmp1[1], tmp1[2], tmp1[3]);
                }
            }
        }
    }
}

#[inline]
fn consume_budget(budget: &mut usize) -> Option<()> {
    *budget = budget.checked_sub(1)?;
    Some(())
}

#[inline]
fn push_line_seg(
    segments: &mut Vec<MeasuredSeg>,
    p0: Point,
    p1: Point,
    distance: f32,
    point_index: usize,
) -> Option<f32> {
    let d = pt_distance(p0, p1);
    if !d.is_finite() {
        return None;
    }
    let next = distance + d;
    if !next.is_finite() {
        return None;
    }
    if next > distance {
        segments.push(MeasuredSeg {
            distance: next,
            point_index,
            t_value: MAX_T_VALUE,
            kind: SegKind::Line,
        });
    }
    Some(next.max(distance))
}

fn push_quad_segs(
    ctx: &mut MeasureCtx<'_>,
    pts: [Point; 3],
    distance: f32,
    min_t: u32,
    max_t: u32,
) -> Option<f32> {
    if ((max_t - min_t) >> 10) != 0 && quad_too_curvy(pts[0], pts[1], pts[2], ctx.tol)? {
        consume_budget(ctx.budget)?;
        let mut tmp = [Point::ZERO; 5];
        let half_t = (min_t + max_t) >> 1;
        chop_quad_at(&pts, NormalizedF32Exclusive::HALF, &mut tmp);
        if !tmp.iter().copied().all(pt_is_finite) {
            return None;
        }
        let d = push_quad_segs(ctx, [tmp[0], tmp[1], tmp[2]], distance, min_t, half_t)?;
        push_quad_segs(ctx, [tmp[2], tmp[3], tmp[4]], d, half_t, max_t)
    } else {
        let d = pt_distance(pts[0], pts[2]);
        if !d.is_finite() {
            return None;
        }
        let next = distance + d;
        if !next.is_finite() {
            return None;
        }
        if next > distance {
            ctx.segments.push(MeasuredSeg {
                distance: next,
                point_index: ctx.point_index,
                t_value: max_t,
                kind: SegKind::Quad,
            });
        }
        Some(next.max(distance))
    }
}

fn push_cubic_segs(
    ctx: &mut MeasureCtx<'_>,
    pts: [Point; 4],
    distance: f32,
    min_t: u32,
    max_t: u32,
) -> Option<f32> {
    if ((max_t - min_t) >> 10) != 0 && cubic_too_curvy(pts[0], pts[1], pts[2], pts[3], ctx.tol)? {
        consume_budget(ctx.budget)?;
        let mut tmp = [Point::ZERO; 7];
        let half_t = (min_t + max_t) >> 1;
        chop_cubic_at2(&pts, NormalizedF32Exclusive::HALF, &mut tmp);
        if !tmp.iter().copied().all(pt_is_finite) {
            return None;
        }
        let d = push_cubic_segs(
            ctx,
            [tmp[0], tmp[1], tmp[2], tmp[3]],
            distance,
            min_t,
            half_t,
        )?;
        push_cubic_segs(ctx, [tmp[3], tmp[4], tmp[5], tmp[6]], d, half_t, max_t)
    } else {
        let d = pt_distance(pts[0], pts[3]);
        if !d.is_finite() {
            return None;
        }
        let next = distance + d;
        if !next.is_finite() {
            return None;
        }
        if next > distance {
            ctx.segments.push(MeasuredSeg {
                distance: next,
                point_index: ctx.point_index,
                t_value: max_t,
                kind: SegKind::Cubic,
            });
        }
        Some(next.max(distance))
    }
}

fn quad_too_curvy(p0: Point, p1: Point, p2: Point, tol: f32) -> Option<bool> {
    let dx = (p1.x * 0.5) - ((p0.x + p2.x) * 0.5) * 0.5;
    let dy = (p1.y * 0.5) - ((p0.y + p2.y) * 0.5) * 0.5;
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    Some(dx.abs().max(dy.abs()) > tol)
}

fn cubic_too_curvy(p0: Point, p1: Point, p2: Point, p3: Point, tol: f32) -> Option<bool> {
    let dx0 = (p0.x + (p3.x - p0.x) * (1.0 / 3.0)) - p1.x;
    let dy0 = (p0.y + (p3.y - p0.y) * (1.0 / 3.0)) - p1.y;
    let dx1 = (p0.x + (p3.x - p0.x) * (2.0 / 3.0)) - p2.x;
    let dy1 = (p0.y + (p3.y - p0.y) * (2.0 / 3.0)) - p2.y;
    if !(dx0.is_finite() && dy0.is_finite() && dx1.is_finite() && dy1.is_finite()) {
        return None;
    }
    Some(dx0.abs().max(dy0.abs()) > tol || dx1.abs().max(dy1.abs()) > tol)
}

#[inline]
fn interp(a: f32, b: f32, t: NormalizedF32) -> f32 {
    a + (b - a) * t.get()
}
