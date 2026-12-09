//! SVG 2 / Canvas 2D polyline dashing for [`StrokeStyle`](super::StrokeStyle).

use super::{
    DASH_EPS, GEOM_EPS, LineCap, MAX_STROKE_DASH_ARRAY, MAX_STROKE_DASH_SEGMENTS,
    MAX_STROKE_DASH_VALUE, dist2_sq, lerp2,
};

/// One contiguous visible subpath produced by [`dash_polyline`].
pub(super) struct DashPiece {
    pub(super) points: Vec<[f64; 2]>,
    pub(super) closed: bool,
    /// Unit tangent direction used when `points.len() == 1` (zero-length dash dot/square).
    pub(super) dot_dir: [f64; 2],
}

/// Outcome of dashing a polyline before contour expansion.
pub(super) enum DashSubpaths {
    /// Draw the contour undashed (invalid pattern or segment budget fallback).
    Solid,
    /// Dash pattern produces zero visible ink.
    Empty,
    /// One or more visible dash subpaths.
    Pieces(Vec<DashPiece>),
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

/// Applies SVG 2 / Canvas 2D dashing along a local `f64` polyline with strict segment bounds.
pub(super) fn dash_polyline(
    points: &[[f64; 2]],
    closed: bool,
    dash: &[f32],
    offset: f32,
    cap: LineCap,
) -> DashSubpaths {
    if dash.len() < 2 || !dash.len().is_multiple_of(2) || !offset.is_finite() {
        return DashSubpaths::Solid;
    }
    let period: f64 = dash.iter().map(|&v| f64::from(v)).sum();
    if !period.is_finite() || period <= 0.0 {
        return DashSubpaths::Solid;
    }
    let all_on_zero = dash.iter().step_by(2).all(|&v| v == 0.0);
    if all_on_zero && cap == LineCap::Butt {
        return DashSubpaths::Empty;
    }

    let n = points.len();
    let edge_count = if closed { n } else { n.saturating_sub(1) };
    let mut total_len = 0.0f64;
    for i in 0..edge_count {
        let a = points[i];
        let b = points[(i + 1) % n];
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        if !d.is_finite() {
            return DashSubpaths::Solid;
        }
        total_len += d;
        if !total_len.is_finite() {
            return DashSubpaths::Solid;
        }
    }

    let (mut dash_idx, mut rem) = initial_dash_state(dash, period, f64::from(offset));
    if total_len <= DASH_EPS {
        let is_on = dash_idx.is_multiple_of(2);
        return if is_on && cap != LineCap::Butt {
            DashSubpaths::Solid
        } else {
            DashSubpaths::Empty
        };
    }

    let est_segments = (total_len / period) * (dash.len() / 2) as f64;
    if !est_segments.is_finite() || est_segments > MAX_STROKE_DASH_SEGMENTS as f64 {
        return if all_on_zero && cap == LineCap::Butt {
            DashSubpaths::Empty
        } else {
            DashSubpaths::Solid
        };
    }

    let started_on = dash_idx.is_multiple_of(2) && rem > DASH_EPS;
    let mut pieces: Vec<DashPiece> = Vec::new();
    let mut cur: Option<Vec<[f64; 2]>> = None;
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
                    if dash_idx.is_multiple_of(2) && cur.is_none() && cap != LineCap::Butt {
                        if pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                            return DashSubpaths::Solid;
                        }
                        let pos = lerp2(a, b, walked / edge_len);
                        pieces.push(DashPiece { points: vec![pos], closed: false, dot_dir: dir });
                    }
                    dash_idx = (dash_idx + 1) % dash.len();
                    rem = f64::from(dash[dash_idx]);
                    zero_guard += 1;
                }
                if rem <= DASH_EPS {
                    return DashSubpaths::Solid;
                }
                continue;
            }

            let step = rem.min(edge_len - walked);
            let p0 = lerp2(a, b, walked / edge_len);
            let p1 = lerp2(a, b, (walked + step) / edge_len);
            if is_on {
                let pts = cur.get_or_insert_with(|| vec![p0]);
                if pts.last().is_none_or(|&prev| dist2_sq(prev, p1) > DASH_EPS * DASH_EPS) {
                    pts.push(p1);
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
                    && let Some(pts) = cur.take()
                {
                    if pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                        return DashSubpaths::Solid;
                    }
                    if pts.len() >= 2 {
                        pieces.push(DashPiece { points: pts, closed: false, dot_dir: dir });
                    }
                }
            }
        }
    }

    let ended_on = cur.as_ref().is_some_and(|pts| pts.len() >= 2);
    if let Some(pts) = cur.take() {
        if pts.len() >= 2 {
            if pieces.len() >= MAX_STROKE_DASH_SEGMENTS {
                return DashSubpaths::Solid;
            }
            pieces.push(DashPiece { points: pts, closed: false, dot_dir: last_dir });
        }
    } else if !closed
        && dash_idx.is_multiple_of(2)
        && rem <= DASH_EPS
        && f64::from(dash[dash_idx]) <= DASH_EPS
        && cap != LineCap::Butt
        && pieces.len() < MAX_STROKE_DASH_SEGMENTS
    {
        // Trailing zero-length dash dot landing on the exact end of an open polyline.
        pieces.push(DashPiece { points: vec![last_pt], closed: false, dot_dir: last_dir });
    }

    if closed && started_on && ended_on {
        if pieces.len() == 1 {
            let p = &mut pieces[0];
            if p.points.len() >= 3
                && dist2_sq(p.points[0], p.points[p.points.len() - 1]) <= GEOM_EPS * GEOM_EPS
            {
                p.points.pop();
                p.closed = true;
            }
        } else if pieces.len() >= 2 {
            let first_has_seg = pieces[0].points.len() >= 2;
            let last_has_seg = pieces[pieces.len() - 1].points.len() >= 2;
            if first_has_seg && last_has_seg {
                let first = pieces.remove(0);
                if let Some(last) = pieces.last_mut() {
                    let skip = usize::from(
                        last.points.last().is_some_and(|&end| {
                            dist2_sq(end, first.points[0]) <= GEOM_EPS * GEOM_EPS
                        }),
                    );
                    last.points.extend_from_slice(&first.points[skip..]);
                }
            }
        }
    }

    if pieces.is_empty() { DashSubpaths::Empty } else { DashSubpaths::Pieces(pieces) }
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