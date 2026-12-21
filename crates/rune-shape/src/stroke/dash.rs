//! SVG 2 / Canvas 2D polyline dashing for [`StrokeStyle`](super::StrokeStyle), backed by reused
//! flat TLS scratch buffers to avoid per-piece `Vec` allocations.

use super::{
    DASH_EPS, GEOM_EPS, LineCap, MAX_STROKE_DASH_ARRAY, MAX_STROKE_DASH_SEGMENTS,
    MAX_STROKE_DASH_VALUE, dist2_sq, lerp2,
};

/// Index range into [`DashScratch::pts`] for one contiguous visible subpath produced by
/// [`dash_polyline_into`].
#[derive(Clone, Copy)]
pub(super) struct DashPieceRange {
    pub(super) start: u32,
    pub(super) len: u32,
    pub(super) closed: bool,
    /// Unit tangent direction used when `len == 1` (zero-length dash dot/square).
    pub(super) dot_dir: [f64; 2],
}

/// Outcome of streaming SVG 2 / Canvas 2D dashes along a single open straight segment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DashStraightOutcome {
    /// Draw the segment undashed (invalid pattern or segment budget cap).
    Solid,
    /// Pattern produced zero ink or finished emitting all dash segments into `on_segment`.
    Done,
}

/// Outcome of dashing a polyline into [`DashScratch`].
#[derive(Clone, Copy)]
pub(super) enum DashOutcome {
    /// Draw the contour undashed (invalid pattern or segment budget fallback).
    Solid,
    /// Dash pattern produces zero visible ink.
    Empty,
    /// One or more visible dash subpaths populated in [`DashScratch::pieces`].
    Pieces,
}

/// Flat TLS scratch buffers reused across dashed stroke expansions and AABB clustering so
/// steady-state dashing performs zero per-piece `Vec` heap allocations.
pub(super) struct DashScratch {
    pub(super) pts: Vec<[f64; 2]>,
    pub(super) pieces: Vec<DashPieceRange>,
    pub(super) boxes: Vec<[f64; 4]>,
    pub(super) parent: Vec<usize>,
    pub(super) order: Vec<usize>,
    pub(super) group_members: Vec<usize>,
    pub(super) group_ranges: Vec<(u32, u32)>,
    pub(super) group_counts: Vec<u32>,
}

impl DashScratch {
    pub(super) const fn new() -> Self {
        Self {
            pts: Vec::new(),
            pieces: Vec::new(),
            boxes: Vec::new(),
            parent: Vec::new(),
            order: Vec::new(),
            group_members: Vec::new(),
            group_ranges: Vec::new(),
            group_counts: Vec::new(),
        }
    }

    pub(super) fn trim_retained(&mut self, max_cap: usize) {
        trim_vec(&mut self.pts, max_cap);
        trim_vec(&mut self.pieces, max_cap);
        trim_vec(&mut self.boxes, max_cap);
        trim_vec(&mut self.parent, max_cap);
        trim_vec(&mut self.order, max_cap);
        trim_vec(&mut self.group_members, max_cap);
        trim_vec(&mut self.group_ranges, max_cap);
        trim_vec(&mut self.group_counts, max_cap);
    }

    pub(super) fn clear_all(&mut self) {
        self.pts = Vec::new();
        self.pieces = Vec::new();
        self.boxes = Vec::new();
        self.parent = Vec::new();
        self.order = Vec::new();
        self.group_members = Vec::new();
        self.group_ranges = Vec::new();
        self.group_counts = Vec::new();
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.pts.capacity() * std::mem::size_of::<[f64; 2]>()
            + self.pieces.capacity() * std::mem::size_of::<DashPieceRange>()
            + self.boxes.capacity() * std::mem::size_of::<[f64; 4]>()
            + self.parent.capacity() * std::mem::size_of::<usize>()
            + self.order.capacity() * std::mem::size_of::<usize>()
            + self.group_members.capacity() * std::mem::size_of::<usize>()
            + self.group_ranges.capacity() * std::mem::size_of::<(u32, u32)>()
            + self.group_counts.capacity() * std::mem::size_of::<u32>()
    }
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

/// Normalizes a raw dash slice per SVG 2 / Canvas 2D rules (empty slice = solid).
pub(super) fn normalize_dash_array(raw: &[f32]) -> Vec<f32> {
    if raw.is_empty() || raw.len() > MAX_STROKE_DASH_ARRAY {
        return Vec::new();
    }
    let even_len = if raw.len().is_multiple_of(2) { raw.len() } else { raw.len() * 2 };
    if even_len > MAX_STROKE_DASH_ARRAY {
        return Vec::new();
    }
    let mut vals = Vec::with_capacity(even_len);
    let mut sum = 0.0f64;
    for &v in raw {
        if !v.is_finite() || v < 0.0 {
            return Vec::new();
        }
        let clamped = v.min(MAX_STROKE_DASH_VALUE);
        vals.push(clamped);
        sum += f64::from(clamped);
    }
    if !sum.is_finite() || sum <= 0.0 {
        return Vec::new();
    }
    if !raw.len().is_multiple_of(2) {
        vals.extend_from_within(..);
    }
    // Every gap is zero -> continuous solid stroke with no breaks.
    if vals.iter().skip(1).step_by(2).all(|&g| g == 0.0) {
        return Vec::new();
    }
    vals
}

/// Applies SVG 2 / Canvas 2D dashing along a local `f64` polyline with strict segment bounds,
/// storing all dash vertices contiguously inside `out`.
///
/// When `padded_clip` is `Some([x0, y0, x1, y1])` (in the same recentered coordinate space as
/// `points`), off-screen edge spans are skipped in `O(1)` while preserving exact unclipped `f64`
/// phase and straddling-dash endpoints, and `*clipped_any` records whether any edge was trimmed or
/// culled (reset to `false` on `DashOutcome::Solid` fallback or unconditional empty patterns).
#[allow(clippy::too_many_arguments)]
pub(super) fn dash_polyline_into(
    points: &[[f64; 2]],
    closed: bool,
    dash: &[f32],
    offset: f32,
    cap: LineCap,
    padded_clip: Option<[f64; 4]>,
    clipped_any: &mut bool,
    out: &mut DashScratch,
) -> DashOutcome {
    out.pts.clear();
    out.pieces.clear();
    *clipped_any = false;
    if dash.len() < 2 || !dash.len().is_multiple_of(2) || !offset.is_finite() {
        return DashOutcome::Solid;
    }
    let period: f64 = dash.iter().map(|&v| f64::from(v)).sum();
    if !period.is_finite() || period <= 0.0 {
        return DashOutcome::Solid;
    }
    let all_on_zero = dash.iter().step_by(2).all(|&v| v == 0.0);
    if all_on_zero && cap == LineCap::Butt {
        return DashOutcome::Empty;
    }
    let pos_gaps = dash.iter().skip(1).step_by(2).filter(|&&g| f64::from(g) > DASH_EPS).count();

    let n = points.len();
    let edge_count = if closed { n } else { n.saturating_sub(1) };
    let mut total_len = 0.0f64;
    let mut visible_len = 0.0f64;
    let mut any_hit = padded_clip.is_none();
    for i in 0..edge_count {
        let a = points[i];
        let b = points[(i + 1) % n];
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        if !d.is_finite() {
            *clipped_any = false;
            return DashOutcome::Solid;
        }
        total_len += d;
        if !total_len.is_finite() {
            *clipped_any = false;
            return DashOutcome::Solid;
        }
        if let Some(rect) = padded_clip {
            if let Some((t0, t1)) = clip_segment_t_range(a, b, rect) {
                any_hit = true;
                visible_len += (t1 - t0) * d;
                *clipped_any |= t0 > 0.0 || t1 < 1.0;
            } else {
                *clipped_any = true;
            }
        }
    }

    let (mut dash_idx, mut rem) = initial_dash_state(dash, period, f64::from(offset));
    if total_len <= DASH_EPS {
        let is_on = dash_idx.is_multiple_of(2);
        if is_on && cap != LineCap::Butt {
            if any_hit {
                *clipped_any = false;
                return DashOutcome::Solid;
            }
            *clipped_any = true;
            return DashOutcome::Empty;
        }
        *clipped_any = false;
        return DashOutcome::Empty;
    }
    if !any_hit {
        return DashOutcome::Empty;
    }
    if pos_gaps == 0 {
        *clipped_any = false;
        return DashOutcome::Solid;
    }

    let budget_len = if padded_clip.is_some() { visible_len } else { total_len };
    if dash_budget_exceeded(budget_len, period, dash, pos_gaps, cap) {
        *clipped_any = false;
        return if all_on_zero && cap == LineCap::Butt {
            DashOutcome::Empty
        } else {
            DashOutcome::Solid
        };
    }

    let started_on = dash_idx.is_multiple_of(2) && rem > DASH_EPS;
    let mut cur_start: Option<u32> = None;
    let mut cur_visible = false;
    let mut last_dir = [1.0f64, 0.0f64];
    let mut last_pt = points[0];
    let mut last_edge_clipped_end = false;

    for i in 0..edge_count {
        let a = points[i];
        let b = points[(i + 1) % n];
        let edge_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if edge_len <= DASH_EPS {
            continue;
        }
        let dir = [(b[0] - a[0]) / edge_len, (b[1] - a[1]) / edge_len];
        let mut walked = 0.0f64;
        let (s0, s1, clipped_end) = if let Some(rect) = padded_clip {
            let Some((t0, t1)) = clip_segment_t_range(a, b, rect) else {
                *clipped_any = true;
                last_edge_clipped_end = true;
                if !flush_dash_piece(&mut cur_start, &mut cur_visible, last_dir, out) {
                    *clipped_any = false;
                    return DashOutcome::Solid;
                }
                advance_dash_offscreen(dash, period, &mut dash_idx, &mut rem, edge_len);
                last_dir = dir;
                last_pt = b;
                continue;
            };
            *clipped_any |= t0 > 0.0 || t1 < 1.0;
            let (s0, s1) = (t0 * edge_len, t1 * edge_len);
            if s0 > 0.0 {
                let Some(jump) = prefix_period_jump(s0, edge_len, period) else {
                    *clipped_any = false;
                    return DashOutcome::Solid;
                };
                if jump > 0.0 {
                    if !flush_dash_piece(&mut cur_start, &mut cur_visible, last_dir, out) {
                        *clipped_any = false;
                        return DashOutcome::Solid;
                    }
                    walked = jump;
                }
            }
            (s0, s1, t1 < 1.0)
        } else {
            (0.0, edge_len, false)
        };
        last_dir = dir;
        last_pt = b;
        last_edge_clipped_end = clipped_end;

        while walked < edge_len - DASH_EPS {
            if clipped_end && walked > s1 + DASH_EPS && cur_start.is_none() {
                advance_dash_offscreen(dash, period, &mut dash_idx, &mut rem, edge_len - walked);
                break;
            }
            let is_on = dash_idx.is_multiple_of(2);
            if rem <= DASH_EPS {
                let mut zero_guard = 0usize;
                while rem <= DASH_EPS && zero_guard < dash.len() {
                    if dash_idx.is_multiple_of(2)
                        && cur_start.is_none()
                        && cap != LineCap::Butt
                        && (padded_clip.is_none() || (walked >= s0 - DASH_EPS && walked <= s1 + DASH_EPS))
                    {
                        if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS || out.pts.len() >= (1 << 28) {
                            *clipped_any = false;
                            return DashOutcome::Solid;
                        }
                        let start = out.pts.len() as u32;
                        out.pts.push(lerp2(a, b, walked / edge_len));
                        out.pieces.push(DashPieceRange { start, len: 1, closed: false, dot_dir: dir });
                    }
                    dash_idx = (dash_idx + 1) % dash.len();
                    rem = f64::from(dash[dash_idx]);
                    zero_guard += 1;
                }
                if rem <= DASH_EPS {
                    *clipped_any = false;
                    return DashOutcome::Solid;
                }
                if !dash_idx.is_multiple_of(2)
                    && !flush_dash_piece(&mut cur_start, &mut cur_visible, dir, out)
                {
                    *clipped_any = false;
                    return DashOutcome::Solid;
                }
                continue;
            }

            let step = rem.min(edge_len - walked);
            let next = walked + step;
            if !next.is_finite() || next <= walked {
                *clipped_any = false;
                return DashOutcome::Solid;
            }
            let p0 = lerp2(a, b, walked / edge_len);
            let p1 = lerp2(a, b, next / edge_len);
            if is_on {
                if cur_start.is_none() {
                    if out.pts.len() >= (1 << 28) {
                        *clipped_any = false;
                        return DashOutcome::Solid;
                    }
                    cur_start = Some(out.pts.len() as u32);
                    cur_visible = false;
                    out.pts.push(p0);
                }
                if padded_clip.is_none() || (next >= s0 && walked <= s1) {
                    cur_visible = true;
                }
                if out.pts.last().is_none_or(|&prev| dist2_sq(prev, p1) > DASH_EPS * DASH_EPS) {
                    if out.pts.len() >= (1 << 28) {
                        *clipped_any = false;
                        return DashOutcome::Solid;
                    }
                    out.pts.push(p1);
                }
            }
            walked = next;
            rem -= step;

            if rem <= DASH_EPS {
                let finished_on = is_on;
                dash_idx = (dash_idx + 1) % dash.len();
                rem = f64::from(dash[dash_idx]);
                if finished_on
                    && rem > DASH_EPS
                    && !flush_dash_piece(&mut cur_start, &mut cur_visible, dir, out)
                {
                    *clipped_any = false;
                    return DashOutcome::Solid;
                }
            }
        }
    }

    let ended_on = cur_visible && cur_start.is_some_and(|start| out.pts.len() - (start as usize) >= 2);
    if cur_start.is_some() {
        if !flush_dash_piece(&mut cur_start, &mut cur_visible, last_dir, out) {
            *clipped_any = false;
            return DashOutcome::Solid;
        }
    } else if !closed
        && !last_edge_clipped_end
        && dash_idx.is_multiple_of(2)
        && rem <= DASH_EPS
        && f64::from(dash[dash_idx]) <= DASH_EPS
        && cap != LineCap::Butt
        && out.pieces.len() < MAX_STROKE_DASH_SEGMENTS
        && out.pts.len() < (1 << 28)
    {
        // Trailing zero-length dash dot landing on the exact end of an open polyline.
        let start = out.pts.len() as u32;
        out.pts.push(last_pt);
        out.pieces.push(DashPieceRange { start, len: 1, closed: false, dot_dir: last_dir });
    }

    if closed && started_on && ended_on {
        if out.pieces.len() == 1 {
            let p = &mut out.pieces[0];
            let st = p.start as usize;
            let en = st + p.len as usize;
            if p.len >= 3 && dist2_sq(out.pts[st], out.pts[en - 1]) <= GEOM_EPS * GEOM_EPS {
                p.len -= 1;
                p.closed = true;
            }
        } else if out.pieces.len() >= 2 {
            let first = out.pieces[0];
            let last_idx = out.pieces.len() - 1;
            let last = out.pieces[last_idx];
            if first.len >= 2 && last.len >= 2 {
                let f_st = first.start as usize;
                let f_en = f_st + first.len as usize;
                let l_en = (last.start + last.len) as usize;
                debug_assert_eq!(l_en, out.pts.len());
                if dist2_sq(out.pts[l_en - 1], out.pts[f_st]) <= GEOM_EPS * GEOM_EPS
                    && (!*clipped_any || dist2_sq(out.pts[f_st], points[0]) <= GEOM_EPS * GEOM_EPS)
                {
                    let added = (f_en - (f_st + 1)) as u32;
                    out.pts.extend_from_within(f_st + 1..f_en);
                    out.pieces[last_idx].len += added;
                    out.pieces.remove(0);
                }
            }
        }
    }

    if out.pieces.is_empty() { DashOutcome::Empty } else { DashOutcome::Pieces }
}

/// Streams SVG 2 / Canvas 2D dash endpoints for a single open straight segment directly into
/// `on_segment` without touching `DashScratch` or allocating on the heap.
///
/// Mirrors [`dash_polyline_into`] on every edge case (modulo-wrapped `offset`, zero-length
/// `Round` dots including trailing dots at `p1`, zero-length gaps merging adjacent dashes, and
/// `MAX_STROKE_DASH_SEGMENTS` solid fallback). When `padded_clip` is `Some`, it must already be
/// recentered around the midpoint `anchor` of `p0` and `p1`. Caller must ensure `p0` and `p1` are
/// finite and `cap != LineCap::Square`.
#[allow(clippy::too_many_arguments)]
pub(super) fn dash_straight_segment(
    p0: [f32; 2],
    p1: [f32; 2],
    dash: &[f32],
    offset: f32,
    cap: LineCap,
    padded_clip: Option<[f64; 4]>,
    clipped_any: &mut bool,
    on_segment: &mut impl FnMut([f32; 2], [f32; 2]),
) -> DashStraightOutcome {
    *clipped_any = false;
    if dash.len() < 2 || !dash.len().is_multiple_of(2) || !offset.is_finite() {
        return DashStraightOutcome::Solid;
    }
    let period: f64 = dash.iter().map(|&v| f64::from(v)).sum();
    if !period.is_finite() || period <= 0.0 {
        return DashStraightOutcome::Solid;
    }
    let all_on_zero = dash.iter().step_by(2).all(|&v| v == 0.0);
    if all_on_zero && cap == LineCap::Butt {
        return DashStraightOutcome::Done;
    }
    let pos_gaps = dash.iter().skip(1).step_by(2).filter(|&&g| f64::from(g) > DASH_EPS).count();

    let (x0, y0) = (f64::from(p0[0]), f64::from(p0[1]));
    let (x1, y1) = (f64::from(p1[0]), f64::from(p1[1]));
    let anchor = [x0.min(x1) + (x0.max(x1) - x0.min(x1)) * 0.5, y0.min(y1) + (y0.max(y1) - y0.min(y1)) * 0.5];
    let a = [x0 - anchor[0], y0 - anchor[1]];
    let b = [x1 - anchor[0], y1 - anchor[1]];
    let edge_len = (b[0] - a[0]).hypot(b[1] - a[1]);
    if !edge_len.is_finite() {
        return DashStraightOutcome::Solid;
    }

    let (mut dash_idx, mut rem) = initial_dash_state(dash, period, f64::from(offset));
    if edge_len <= DASH_EPS {
        if dash_idx.is_multiple_of(2) && cap != LineCap::Butt {
            if let Some(rect) = padded_clip && clip_segment_t_range(a, a, rect).is_none() {
                *clipped_any = true;
                return DashStraightOutcome::Done;
            }
            on_segment(p0, p0);
        }
        return DashStraightOutcome::Done;
    }
    let (s0, s1, clipped_end, budget_len) = if let Some(rect) = padded_clip {
        let Some((t0, t1)) = clip_segment_t_range(a, b, rect) else {
            *clipped_any = true;
            return DashStraightOutcome::Done;
        };
        *clipped_any = t0 > 0.0 || t1 < 1.0;
        (t0 * edge_len, t1 * edge_len, t1 < 1.0, (t1 - t0) * edge_len)
    } else {
        (0.0, edge_len, false, edge_len)
    };
    if pos_gaps == 0 {
        *clipped_any = false;
        return DashStraightOutcome::Solid;
    }
    let mut walked = if s0 > 0.0 {
        let Some(jump) = prefix_period_jump(s0, edge_len, period) else {
            *clipped_any = false;
            return DashStraightOutcome::Solid;
        };
        jump
    } else {
        0.0
    };

    if dash_budget_exceeded(budget_len, period, dash, pos_gaps, cap) {
        *clipped_any = false;
        return if all_on_zero && cap == LineCap::Butt {
            DashStraightOutcome::Done
        } else {
            DashStraightOutcome::Solid
        };
    }

    let mut cur_start: Option<[f64; 2]> = None;
    let mut cur_end = a;
    let mut cur_visible = false;
    let mut pieces = 0usize;

    while walked < edge_len - DASH_EPS {
        if clipped_end && walked > s1 + DASH_EPS && cur_start.is_none() {
            break;
        }
        let is_on = dash_idx.is_multiple_of(2);
        if rem <= DASH_EPS {
            let mut zero_guard = 0usize;
            while rem <= DASH_EPS && zero_guard < dash.len() {
                if dash_idx.is_multiple_of(2)
                    && cur_start.is_none()
                    && cap != LineCap::Butt
                    && (padded_clip.is_none() || (walked >= s0 - DASH_EPS && walked <= s1 + DASH_EPS))
                {
                    if pieces >= MAX_STROKE_DASH_SEGMENTS {
                        *clipped_any = false;
                        return DashStraightOutcome::Solid;
                    }
                    let pt = lerp2(a, b, walked / edge_len);
                    let w = [(pt[0] + anchor[0]) as f32, (pt[1] + anchor[1]) as f32];
                    on_segment(w, w);
                    pieces += 1;
                }
                dash_idx = (dash_idx + 1) % dash.len();
                rem = f64::from(dash[dash_idx]);
                zero_guard += 1;
            }
            if rem <= DASH_EPS {
                *clipped_any = false;
                return DashStraightOutcome::Solid;
            }
            if !dash_idx.is_multiple_of(2)
                && !flush_straight_piece(&mut cur_start, cur_end, &mut cur_visible, anchor, &mut pieces, on_segment)
            {
                *clipped_any = false;
                return DashStraightOutcome::Solid;
            }
            continue;
        }

        let step = rem.min(edge_len - walked);
        let next = walked + step;
        if !next.is_finite() || next <= walked {
            *clipped_any = false;
            return DashStraightOutcome::Solid;
        }
        let p0_step = lerp2(a, b, walked / edge_len);
        let p1_step = lerp2(a, b, next / edge_len);
        if is_on {
            if cur_start.is_none() {
                cur_start = Some(p0_step);
                cur_end = p0_step;
                cur_visible = false;
            }
            if padded_clip.is_none() || (next >= s0 && walked <= s1) {
                cur_visible = true;
            }
            if dist2_sq(cur_end, p1_step) > DASH_EPS * DASH_EPS {
                cur_end = p1_step;
            }
        }
        walked = next;
        rem -= step;

        if rem <= DASH_EPS {
            let finished_on = is_on;
            dash_idx = (dash_idx + 1) % dash.len();
            rem = f64::from(dash[dash_idx]);
            if finished_on
                && rem > DASH_EPS
                && !flush_straight_piece(&mut cur_start, cur_end, &mut cur_visible, anchor, &mut pieces, on_segment)
            {
                *clipped_any = false;
                return DashStraightOutcome::Solid;
            }
        }
    }

    if cur_start.is_some() {
        if !flush_straight_piece(&mut cur_start, cur_end, &mut cur_visible, anchor, &mut pieces, on_segment) {
            *clipped_any = false;
            return DashStraightOutcome::Solid;
        }
    } else if !clipped_end
        && dash_idx.is_multiple_of(2)
        && rem <= DASH_EPS
        && f64::from(dash[dash_idx]) <= DASH_EPS
        && cap != LineCap::Butt
        && pieces < MAX_STROKE_DASH_SEGMENTS
    {
        // Trailing zero-length dash dot landing on the exact end of the segment.
        let wb = [(b[0] + anchor[0]) as f32, (b[1] + anchor[1]) as f32];
        on_segment(wb, wb);
    }

    DashStraightOutcome::Done
}

/// Overflow- and NaN-safe `f64` Liang-Barsky clip returning the overlapping `[t0, t1]` parameter
/// range along segment `a..=b`, or `None` when `rect` is empty/non-finite or disjoint.
fn clip_segment_t_range(a: [f64; 2], b: [f64; 2], rect: [f64; 4]) -> Option<(f64, f64)> {
    let [rx0, ry0, rx1, ry1] = rect;
    if !(rx0 < rx1 && ry0 < ry1)
        || !rx0.is_finite()
        || !ry0.is_finite()
        || !rx1.is_finite()
        || !ry1.is_finite()
    {
        return None;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (p, q) in [(-dx, a[0] - rx0), (dx, rx1 - a[0]), (-dy, a[1] - ry0), (dy, ry1 - a[1])] {
        if !q.is_finite() {
            return None;
        }
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if r.is_nan() {
            return None;
        }
        if p < 0.0 {
            if r > t1 {
                return None;
            }
            t0 = t0.max(r);
        } else {
            if r < t0 {
                return None;
            }
            t1 = t1.min(r);
        }
    }
    Some((t0.clamp(0.0, 1.0), t1.clamp(0.0, 1.0)))
}

/// Whole-period prefix jump before `s0`, leaving at least two full periods of run-in so any
/// mid-dash landing finishes across a positive gap before `s0` while any straddling dash starts
/// from its exact unclipped endpoint without changing `(dash_idx, rem)`. Returns `None` if ULP
/// collapse or rounding to `>= edge_len - DASH_EPS` would leave `s0 - jump > 4 * period`, so the
/// caller falls back immediately to solid instead of walking the prefix from `0.0`.
#[inline]
pub(super) fn prefix_period_jump(s0: f64, edge_len: f64, period: f64) -> Option<f64> {
    let lead = 2.0 * period;
    if !lead.is_finite() || !s0.is_finite() {
        return None;
    }
    if s0 <= lead {
        return Some(0.0);
    }
    if s0 + period <= s0 {
        return None;
    }
    let periods = ((s0 - lead) / period).floor();
    let jump = if periods >= 1.0 { periods * period } else { 0.0 };
    if !jump.is_finite()
        || jump >= edge_len - DASH_EPS
        || (jump > 0.0 && jump + period <= jump)
        || s0 - jump > 4.0 * period
    {
        return None;
    }
    Some(jump)
}

/// Advances `(dash_idx, rem)` forward by `dist` in `O(dash.len())` time using exact `rem_euclid`.
fn advance_dash_offscreen(dash: &[f32], period: f64, dash_idx: &mut usize, rem: &mut f64, dist: f64) {
    if !dist.is_finite() || dist <= DASH_EPS || !period.is_finite() || period <= 0.0 {
        return;
    }
    let mut left = dist.rem_euclid(period);
    if !left.is_finite() || left <= DASH_EPS || left >= period - DASH_EPS {
        return;
    }
    for _ in 0..=dash.len() {
        if left < *rem - DASH_EPS {
            *rem -= left;
            return;
        }
        left -= *rem;
        *dash_idx = (*dash_idx + 1) % dash.len();
        *rem = f64::from(dash[*dash_idx]);
        if left <= DASH_EPS {
            return;
        }
    }
}

#[inline]
fn dash_budget_exceeded(budget_len: f64, period: f64, dash: &[f32], pos_gaps: usize, cap: LineCap) -> bool {
    let zero_on = if cap != LineCap::Butt {
        dash.iter().step_by(2).filter(|&&v| f64::from(v) <= DASH_EPS).count()
    } else {
        0
    };
    let pieces_per_period = pos_gaps.max(zero_on).max(1);
    let est = (budget_len / period) * pieces_per_period as f64;
    !est.is_finite() || est > MAX_STROKE_DASH_SEGMENTS as f64
}

#[inline]
fn flush_dash_piece(
    cur_start: &mut Option<u32>,
    cur_visible: &mut bool,
    dir: [f64; 2],
    out: &mut DashScratch,
) -> bool {
    let Some(start) = cur_start.take() else { return true; };
    let visible = std::mem::take(cur_visible);
    let len = (out.pts.len() as u32) - start;
    if visible && len >= 2 {
        if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
            return false;
        }
        out.pieces.push(DashPieceRange { start, len, closed: false, dot_dir: dir });
    } else {
        out.pts.truncate(start as usize);
    }
    true
}

#[inline]
fn flush_straight_piece(
    cur_start: &mut Option<[f64; 2]>,
    cur_end: [f64; 2],
    cur_visible: &mut bool,
    anchor: [f64; 2],
    pieces: &mut usize,
    on_segment: &mut impl FnMut([f32; 2], [f32; 2]),
) -> bool {
    let Some(s) = cur_start.take() else { return true; };
    if std::mem::take(cur_visible) && dist2_sq(s, cur_end) > DASH_EPS * DASH_EPS {
        if *pieces >= MAX_STROKE_DASH_SEGMENTS {
            return false;
        }
        on_segment(
            [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32],
            [(cur_end[0] + anchor[0]) as f32, (cur_end[1] + anchor[1]) as f32],
        );
        *pieces += 1;
    }
    true
}

/// Resolves `(dash_index, remaining_in_interval)` for `offset` wrapped modulo `period`.
fn initial_dash_state(dash: &[f32], period: f64, offset: f64) -> (usize, f64) {
    let mut phase = offset.rem_euclid(period);
    if !phase.is_finite() || phase >= period {
        phase = 0.0;
    }
    if phase == 0.0 {
        return (0, f64::from(dash[0]));
    }
    for (idx, &raw) in dash.iter().enumerate() {
        let len = f64::from(raw);
        if phase < len {
            return (idx, len - phase);
        }
        phase -= len;
        if phase <= DASH_EPS {
            let next = (idx + 1) % dash.len();
            return (next, f64::from(dash[next]));
        }
    }
    (0, f64::from(dash[0]))
}
