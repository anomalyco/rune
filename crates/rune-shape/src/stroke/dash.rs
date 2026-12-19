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
pub(super) fn dash_polyline_into(
    points: &[[f64; 2]],
    closed: bool,
    dash: &[f32],
    offset: f32,
    cap: LineCap,
    out: &mut DashScratch,
) -> DashOutcome {
    out.pts.clear();
    out.pieces.clear();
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

    let n = points.len();
    let edge_count = if closed { n } else { n.saturating_sub(1) };
    let mut total_len = 0.0f64;
    for i in 0..edge_count {
        let a = points[i];
        let b = points[(i + 1) % n];
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        if !d.is_finite() {
            return DashOutcome::Solid;
        }
        total_len += d;
        if !total_len.is_finite() {
            return DashOutcome::Solid;
        }
    }

    let (mut dash_idx, mut rem) = initial_dash_state(dash, period, f64::from(offset));
    if total_len <= DASH_EPS {
        let is_on = dash_idx.is_multiple_of(2);
        return if is_on && cap != LineCap::Butt {
            DashOutcome::Solid
        } else {
            DashOutcome::Empty
        };
    }

    let est_segments = (total_len / period) * (dash.len() / 2) as f64;
    if !est_segments.is_finite() || est_segments > MAX_STROKE_DASH_SEGMENTS as f64 {
        return if all_on_zero && cap == LineCap::Butt {
            DashOutcome::Empty
        } else {
            DashOutcome::Solid
        };
    }

    let started_on = dash_idx.is_multiple_of(2) && rem > DASH_EPS;
    let mut cur_start: Option<u32> = None;
    let mut last_dir = [1.0f64, 0.0f64];
    let mut last_pt = points[0];

    for i in 0..edge_count {
        let a = points[i];
        let b = points[(i + 1) % n];
        let edge_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if edge_len <= DASH_EPS {
            continue;
        }
        let dir = [(b[0] - a[0]) / edge_len, (b[1] - a[1]) / edge_len];
        last_dir = dir;
        last_pt = b;
        let mut walked = 0.0f64;

        while walked < edge_len - DASH_EPS {
            let is_on = dash_idx.is_multiple_of(2);
            if rem <= DASH_EPS {
                let mut zero_guard = 0usize;
                while rem <= DASH_EPS && zero_guard < dash.len() {
                    if dash_idx.is_multiple_of(2) && cur_start.is_none() && cap != LineCap::Butt {
                        if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS || out.pts.len() >= (1 << 28) {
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
                    return DashOutcome::Solid;
                }
                if !dash_idx.is_multiple_of(2)
                    && let Some(start) = cur_start.take()
                {
                    if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                        return DashOutcome::Solid;
                    }
                    let len = (out.pts.len() as u32) - start;
                    if len >= 2 {
                        out.pieces.push(DashPieceRange { start, len, closed: false, dot_dir: dir });
                    } else {
                        out.pts.truncate(start as usize);
                    }
                }
                continue;
            }

            let step = rem.min(edge_len - walked);
            let p0 = lerp2(a, b, walked / edge_len);
            let p1 = lerp2(a, b, (walked + step) / edge_len);
            if is_on {
                if cur_start.is_none() {
                    if out.pts.len() >= (1 << 28) {
                        return DashOutcome::Solid;
                    }
                    cur_start = Some(out.pts.len() as u32);
                    out.pts.push(p0);
                }
                if out.pts.last().is_none_or(|&prev| dist2_sq(prev, p1) > DASH_EPS * DASH_EPS) {
                    if out.pts.len() >= (1 << 28) {
                        return DashOutcome::Solid;
                    }
                    out.pts.push(p1);
                }
            }
            walked += step;
            rem -= step;

            if rem <= DASH_EPS {
                let finished_on = is_on;
                dash_idx = (dash_idx + 1) % dash.len();
                rem = f64::from(dash[dash_idx]);
                if finished_on
                    && rem > DASH_EPS
                    && let Some(start) = cur_start.take()
                {
                    if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                        return DashOutcome::Solid;
                    }
                    let len = (out.pts.len() as u32) - start;
                    if len >= 2 {
                        out.pieces.push(DashPieceRange { start, len, closed: false, dot_dir: dir });
                    } else {
                        out.pts.truncate(start as usize);
                    }
                }
            }
        }
    }

    let ended_on = cur_start.is_some_and(|start| out.pts.len() - (start as usize) >= 2);
    if let Some(start) = cur_start.take() {
        let len = (out.pts.len() as u32) - start;
        if len >= 2 {
            if out.pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                return DashOutcome::Solid;
            }
            out.pieces.push(DashPieceRange { start, len, closed: false, dot_dir: last_dir });
        } else {
            out.pts.truncate(start as usize);
        }
    } else if !closed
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
                let skip = usize::from(
                    dist2_sq(out.pts[l_en - 1], out.pts[f_st]) <= GEOM_EPS * GEOM_EPS,
                );
                let added = (f_en - (f_st + skip)) as u32;
                out.pts.extend_from_within(f_st + skip..f_en);
                out.pieces[last_idx].len += added;
                // Moves the merged seam piece to index 0 in O(1), keeping forward cyclic contour
                // order; both `expand.rs` consumers are independent of piece start index.
                out.pieces.swap_remove(0);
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
/// `MAX_STROKE_DASH_SEGMENTS` solid fallback). Caller must ensure `p0` and `p1` are finite and
/// `cap != LineCap::Square`.
pub(super) fn dash_straight_segment(
    p0: [f32; 2],
    p1: [f32; 2],
    dash: &[f32],
    offset: f32,
    cap: LineCap,
    on_segment: &mut impl FnMut([f32; 2], [f32; 2]),
) -> DashStraightOutcome {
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
            on_segment(p0, p0);
        }
        return DashStraightOutcome::Done;
    }

    let est_segments = (edge_len / period) * (dash.len() / 2) as f64;
    if !est_segments.is_finite() || est_segments > MAX_STROKE_DASH_SEGMENTS as f64 {
        return if all_on_zero && cap == LineCap::Butt {
            DashStraightOutcome::Done
        } else {
            DashStraightOutcome::Solid
        };
    }

    let mut walked = 0.0f64;
    let mut cur_start: Option<[f64; 2]> = None;
    let mut cur_end = a;
    let mut pieces = 0usize;

    while walked < edge_len - DASH_EPS {
        let is_on = dash_idx.is_multiple_of(2);
        if rem <= DASH_EPS {
            let mut zero_guard = 0usize;
            while rem <= DASH_EPS && zero_guard < dash.len() {
                if dash_idx.is_multiple_of(2) && cur_start.is_none() && cap != LineCap::Butt {
                    if pieces >= MAX_STROKE_DASH_SEGMENTS {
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
                return DashStraightOutcome::Solid;
            }
            if !dash_idx.is_multiple_of(2)
                && let Some(s) = cur_start.take()
            {
                if pieces >= MAX_STROKE_DASH_SEGMENTS {
                    return DashStraightOutcome::Solid;
                }
                if dist2_sq(s, cur_end) > DASH_EPS * DASH_EPS {
                    let wa = [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32];
                    let wb = [(cur_end[0] + anchor[0]) as f32, (cur_end[1] + anchor[1]) as f32];
                    on_segment(wa, wb);
                    pieces += 1;
                }
            }
            continue;
        }

        let step = rem.min(edge_len - walked);
        let p0_step = lerp2(a, b, walked / edge_len);
        let p1_step = lerp2(a, b, (walked + step) / edge_len);
        if is_on {
            if cur_start.is_none() {
                cur_start = Some(p0_step);
                cur_end = p0_step;
            }
            if dist2_sq(cur_end, p1_step) > DASH_EPS * DASH_EPS {
                cur_end = p1_step;
            }
        }
        walked += step;
        rem -= step;

        if rem <= DASH_EPS {
            let finished_on = is_on;
            dash_idx = (dash_idx + 1) % dash.len();
            rem = f64::from(dash[dash_idx]);
            if finished_on
                && rem > DASH_EPS
                && let Some(s) = cur_start.take()
            {
                if pieces >= MAX_STROKE_DASH_SEGMENTS {
                    return DashStraightOutcome::Solid;
                }
                if dist2_sq(s, cur_end) > DASH_EPS * DASH_EPS {
                    let wa = [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32];
                    let wb = [(cur_end[0] + anchor[0]) as f32, (cur_end[1] + anchor[1]) as f32];
                    on_segment(wa, wb);
                    pieces += 1;
                }
            }
        }
    }

    if let Some(s) = cur_start.take() {
        if dist2_sq(s, cur_end) > DASH_EPS * DASH_EPS {
            if pieces >= MAX_STROKE_DASH_SEGMENTS {
                return DashStraightOutcome::Solid;
            }
            let wa = [(s[0] + anchor[0]) as f32, (s[1] + anchor[1]) as f32];
            let wb = [(cur_end[0] + anchor[0]) as f32, (cur_end[1] + anchor[1]) as f32];
            on_segment(wa, wb);
        }
    } else if dash_idx.is_multiple_of(2)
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

#[cfg(test)]
#[path = "dash_seam_tests.rs"]
mod dash_seam_tests;
