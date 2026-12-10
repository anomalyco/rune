//! Path primitives, affine path transformation, arc-length-aligned path morphing ([`MorphPath`],
//! [`morph_paths`]), and per-stroke trim slicing ([`trim_path`]) with wrap-around offsets.

use std::f32::consts::{FRAC_PI_2, TAU};

use crate::shape::{Path, Subpath, dist, rounded_rect_points, slice};

use super::track::{Track, TrackActivity, TrackEasing, f32_time_eps};
use super::transform::Affine2;

/// Optimal cubic Bézier handle ratio for a 90° elliptical arc (`4 * (sqrt(2) - 1) / 3`).
const KAPPA: f32 = 0.552_284_8;

/// Upper bound on resampled vertices per subpath when morphing two arbitrary paths.
const MAX_MORPH_SAMPLES: usize = 512;

/// Exact cyclic alignment threshold; larger rings use coarse-to-fine search.
const EXACT_SHIFT_LIMIT: usize = 128;

/// Builds a closed elliptical [`Path`] centered at `center` with radii `[rx, ry]`.
/// Returns an empty path when any input is non-finite or either radius is `<= 0.0`.
pub fn ellipse_path(center: [f32; 2], radius: [f32; 2]) -> Path {
    let [cx, cy] = center;
    let [rx, ry] = radius;
    if !(cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite() && rx > 0.0 && ry > 0.0)
    {
        return Path::new();
    }
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    Path::new()
        .move_to([cx, cy - ry])
        .cubic_to([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy])
        .cubic_to([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry])
        .cubic_to([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy])
        .cubic_to([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry])
        .close()
}

/// Builds a closed circular [`Path`] centered at `center` with `radius`.
#[inline]
pub fn circle_path(center: [f32; 2], radius: f32) -> Path {
    ellipse_path(center, [radius, radius])
}

/// Builds a closed rounded-rectangle [`Path`] for `rect = [x, y, width, height]` and per-corner
/// `radii = [top_left, top_right, bottom_right, bottom_left]`.
pub fn rounded_rect_path(rect: [f32; 4], radii: [f32; 4]) -> Path {
    let pts = rounded_rect_points(rect, radii);
    if pts.len() < 3 {
        Path::new()
    } else {
        Path::new().polygon(pts)
    }
}

/// Builds a closed regular polygon [`Path`] centered at `center` with `sides >= 3`, starting at
/// `start_angle` radians (`-FRAC_PI_2` puts the first vertex at 12 o'clock).
pub fn regular_polygon_path(
    center: [f32; 2],
    radius: f32,
    sides: usize,
    start_angle: f32,
) -> Path {
    if sides < 3
        || !center[0].is_finite()
        || !center[1].is_finite()
        || !radius.is_finite()
        || radius <= 0.0
        || !start_angle.is_finite()
    {
        return Path::new();
    }
    let sides = sides.min(MAX_MORPH_SAMPLES);
    let mut pts = Vec::with_capacity(sides);
    for i in 0..sides {
        let angle = start_angle + TAU * (i as f32 / sides as f32);
        let (s, c) = angle.sin_cos();
        pts.push([center[0] + radius * c, center[1] + radius * s]);
    }
    Path::new().polygon(pts)
}

/// Builds a closed star [`Path`] centered at `center` with `points >= 2` outer spikes alternating
/// between `outer_radius` and `inner_radius`. `start_angle` defaults to `-FRAC_PI_2` (top) when
/// non-finite.
pub fn star_path(
    center: [f32; 2],
    outer_radius: f32,
    inner_radius: f32,
    points: usize,
    start_angle: f32,
) -> Path {
    if points < 2
        || !center[0].is_finite()
        || !center[1].is_finite()
        || !outer_radius.is_finite()
        || !inner_radius.is_finite()
        || outer_radius <= 0.0
        || inner_radius < 0.0
    {
        return Path::new();
    }
    let start = if start_angle.is_finite() { start_angle } else { -FRAC_PI_2 };
    let count = (points.min(MAX_MORPH_SAMPLES / 2)) * 2;
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let r = if i % 2 == 0 { outer_radius } else { inner_radius };
        let angle = start + TAU * (i as f32 / count as f32);
        let (s, c) = angle.sin_cos();
        pts.push([center[0] + r * c, center[1] + r * s]);
    }
    Path::new().polygon(pts)
}

/// Returns a copy of `path` with every point transformed by `affine`.
pub fn transform_path(path: &Path, affine: Affine2) -> Path {
    if !affine.is_finite() || affine.is_identity() {
        return path.clone();
    }
    let subpaths = path
        .subpaths
        .iter()
        .map(|s| Subpath {
            points: s.points.iter().map(|&p| affine.transform_point(p)).collect(),
            closed: s.closed,
        })
        .collect();
    Path { subpaths }
}

fn subpath_length(points: &[[f32; 2]], closed: bool) -> f32 {
    if points.len() < 2 {
        return 0.0;
    }
    let open: f32 = points.windows(2).map(|w| dist(w[0], w[1])).sum();
    let close = if closed && points.len() > 2 {
        dist(points[points.len() - 1], points[0])
    } else {
        0.0
    };
    open + close
}

fn centroid(points: &[[f32; 2]]) -> [f32; 2] {
    if points.is_empty() {
        return [0.0, 0.0];
    }
    let (mut sx, mut sy, mut count) = (0.0f64, 0.0f64, 0usize);
    for &p in points {
        if p[0].is_finite() && p[1].is_finite() {
            sx += p[0] as f64;
            sy += p[1] as f64;
            count += 1;
        }
    }
    if count == 0 {
        [0.0, 0.0]
    } else {
        [(sx / count as f64) as f32, (sy / count as f64) as f32]
    }
}

/// Resamples a polyline to exactly `count` points spaced uniformly by arc length.
fn resample_subpath(points: &[[f32; 2]], closed: bool, count: usize) -> Vec<[f32; 2]> {
    if count == 0 || points.is_empty() {
        return Vec::new();
    }
    if points.len() == 1 || count == 1 {
        return vec![points[0]; count];
    }
    let total = subpath_length(points, closed);
    if !total.is_finite() || total <= 1e-6 {
        return vec![points[0]; count];
    }
    let seg_count = if closed { points.len() } else { points.len() - 1 };
    let denom = if closed { count as f32 } else { (count - 1) as f32 };
    let mut out = Vec::with_capacity(count);
    let mut seg_idx = 0usize;
    let mut acc = 0.0f32;
    let mut seg_a = points[0];
    let mut seg_b = points[1 % points.len()];
    let mut seg_len = dist(seg_a, seg_b);

    for i in 0..count {
        let target = total * (i as f32 / denom);
        while seg_idx + 1 < seg_count && acc + seg_len < target {
            acc += seg_len;
            seg_idx += 1;
            seg_a = points[seg_idx];
            seg_b = points[(seg_idx + 1) % points.len()];
            seg_len = dist(seg_a, seg_b);
        }
        let u = if seg_len > 1e-6 { ((target - acc) / seg_len).clamp(0.0, 1.0) } else { 0.0 };
        out.push([seg_a[0] + (seg_b[0] - seg_a[0]) * u, seg_a[1] + (seg_b[1] - seg_a[1]) * u]);
    }
    out
}

fn shift_cost(a: &[[f32; 2]], b: &[[f32; 2]], shift: usize) -> f64 {
    let n = a.len();
    let mut sum = 0.0f64;
    for i in 0..n {
        let pa = a[i];
        let pb = b[(i + shift) % n];
        let dx = (pa[0] - pb[0]) as f64;
        let dy = (pa[1] - pb[1]) as f64;
        sum += dx * dx + dy * dy;
    }
    sum
}

/// Finds the cyclic vertex rotation of `b` minimizing squared distance to `a` so closed contour
/// morphs stay untwisted.
fn best_cyclic_shift(a: &[[f32; 2]], b: &[[f32; 2]]) -> usize {
    let n = a.len();
    if n <= 1 || b.len() != n {
        return 0;
    }
    if n <= EXACT_SHIFT_LIMIT {
        let mut best = 0usize;
        let mut best_cost = shift_cost(a, b, 0);
        for shift in 1..n {
            let cost = shift_cost(a, b, shift);
            if cost < best_cost {
                best_cost = cost;
                best = shift;
            }
        }
        return best;
    }
    let stride = (n / 64).max(2);
    let mut best = 0usize;
    let mut best_cost = shift_cost(a, b, 0);
    let mut shift = stride;
    while shift < n {
        let cost = shift_cost(a, b, shift);
        if cost < best_cost {
            best_cost = cost;
            best = shift;
        }
        shift += stride;
    }
    let center = best;
    for delta in 1..=stride {
        for cand in [(center + delta) % n, (center + n - (delta % n)) % n] {
            let cost = shift_cost(a, b, cand);
            if cost < best_cost {
                best_cost = cost;
                best = cand;
            }
        }
    }
    best
}

#[derive(Clone, Debug, PartialEq)]
struct AlignedSubpath {
    from: Vec<[f32; 2]>,
    to: Vec<[f32; 2]>,
    closed: bool,
}

fn align_paths(from: &Path, to: &Path) -> Vec<AlignedSubpath> {
    let count = from.subpaths.len().max(to.subpaths.len());
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        match (from.subpaths.get(i), to.subpaths.get(i)) {
            (Some(sa), Some(sb)) => {
                if sa.points.is_empty() && sb.points.is_empty() {
                    continue;
                }
                let closed = sa.closed || sb.closed;
                let min_pts = if closed { 3 } else { 2 };
                let n = sa.points.len().max(sb.points.len()).clamp(min_pts, MAX_MORPH_SAMPLES);
                let ra = if sa.points.is_empty() {
                    vec![centroid(&sb.points); n]
                } else {
                    resample_subpath(&sa.points, sa.closed, n)
                };
                let mut rb = if sb.points.is_empty() {
                    vec![centroid(&sa.points); n]
                } else {
                    resample_subpath(&sb.points, sb.closed, n)
                };
                if closed {
                    let shift = best_cyclic_shift(&ra, &rb);
                    rb.rotate_left(shift);
                }
                out.push(AlignedSubpath { from: ra, to: rb, closed });
            }
            (Some(sa), None) if !sa.points.is_empty() => {
                let c = centroid(&sa.points);
                let n = sa.points.len().min(MAX_MORPH_SAMPLES);
                let ra = resample_subpath(&sa.points, sa.closed, n);
                out.push(AlignedSubpath { from: ra, to: vec![c; n], closed: sa.closed });
            }
            (None, Some(sb)) if !sb.points.is_empty() => {
                let c = centroid(&sb.points);
                let n = sb.points.len().min(MAX_MORPH_SAMPLES);
                let rb = resample_subpath(&sb.points, sb.closed, n);
                out.push(AlignedSubpath { from: vec![c; n], to: rb, closed: sb.closed });
            }
            _ => {}
        }
    }
    out
}

fn blend_aligned(aligned: &[AlignedSubpath], t: f32) -> Path {
    let t = t.clamp(-0.5, 1.5);
    let subpaths = aligned
        .iter()
        .map(|sub| Subpath {
            points: sub
                .from
                .iter()
                .zip(sub.to.iter())
                .map(|(&a, &b)| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t])
                .collect(),
            closed: sub.closed,
        })
        .collect();
    Path { subpaths }
}

/// Morphs between two flattened [`Path`]s using uniform arc-length resampling and shortest-shift
/// cyclic alignment for closed subpaths (preventing twist artifacts).
///
/// Extra subpaths collapse smoothly to or expand from their own centroid. Moderate overshoot
/// values (`-0.5..=1.5`) from spring curves are preserved.
pub fn morph_paths(from: &Path, to: &Path, t: f32) -> Path {
    if !t.is_finite() || t == 0.0 || from == to {
        return from.clone();
    }
    if t == 1.0 {
        return to.clone();
    }
    let aligned = align_paths(from, to);
    blend_aligned(&aligned, t)
}

#[derive(Clone, Debug, PartialEq)]
struct MorphSegment {
    t0: f32,
    t1: f32,
    easing: TrackEasing,
    aligned: Vec<AlignedSubpath>,
}

/// Pre-aligned keyframed path morph sequence.
///
/// Unlike ad-hoc [`morph_paths`] calls, adjacent keyframe poses are resampled and cyclically
/// aligned once when constructed so per-frame sampling is pure `O(N)` linear vertex blending.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphPath {
    track: Track<Path>,
    segments: Vec<MorphSegment>,
}

impl MorphPath {
    /// Compiles a [`Track<Path>`] into a pre-aligned [`MorphPath`].
    pub fn from_track(track: Track<Path>) -> Self {
        let keys: Vec<_> = track.iter_keys().collect();
        let mut segments = Vec::with_capacity(keys.len().saturating_sub(1));
        for w in keys.windows(2) {
            let (k0, k1) = (w[0], w[1]);
            let aligned = if k0.value == k1.value || matches!(k0.easing, TrackEasing::Hold) {
                Vec::new()
            } else {
                align_paths(&k0.value, &k1.value)
            };
            segments.push(MorphSegment {
                t0: k0.time,
                t1: k1.time,
                easing: k0.easing,
                aligned,
            });
        }
        Self { track, segments }
    }

    /// Convenience constructor morphing from `from` (`t = 0.0`) to `to` (`t = duration`) with
    /// `easing`.
    pub fn between(from: Path, to: Path, duration: f32, easing: impl Into<TrackEasing>) -> Self {
        Self::from_track(Track::at(0.0, from).to(duration, to, easing))
    }

    /// Duration in seconds (`0.0` for constant poses).
    #[inline]
    pub fn duration(&self) -> f32 {
        self.track.duration()
    }

    /// True when every pose is identical.
    #[inline]
    pub fn is_constant(&self) -> bool {
        self.track.is_constant()
    }

    /// Flat-hold activity query used by [`VectorPlayer`](super::VectorPlayer) for idle-sleep.
    #[inline]
    pub fn activity_at(&self, time_secs: f64, forward: bool) -> TrackActivity {
        self.track.activity_at(time_secs, forward)
    }

    /// Total flattened vertices owned across all keyframes and aligned morph segments.
    pub(super) fn vertex_count(&self) -> usize {
        let track_verts = if let Some(p) = self.track.as_constant() {
            p.subpaths.iter().map(|s| s.points.len()).fold(0usize, usize::saturating_add)
        } else {
            self.track
                .iter_keys()
                .map(|k| {
                    k.value
                        .subpaths
                        .iter()
                        .map(|s| s.points.len())
                        .fold(0usize, usize::saturating_add)
                })
                .fold(0usize, usize::saturating_add)
        };
        let seg_verts = self
            .segments
            .iter()
            .flat_map(|seg| seg.aligned.iter())
            .map(|sub| sub.from.len().saturating_add(sub.to.len()))
            .fold(0usize, usize::saturating_add);
        track_verts.saturating_add(seg_verts)
    }

    /// Number of keyframe poses stored on this morph track.
    #[inline]
    pub(super) fn key_count(&self) -> usize {
        self.track.key_count()
    }

    /// Samples the morphed [`Path`] at `time_secs` using the pre-aligned vertex pairs.
    pub fn sample(&self, time_secs: f64) -> Path {
        if self.segments.is_empty() {
            return self.track.sample(time_secs);
        }
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        let first_t = self.segments[0].t0 as f64;
        let last_t = self.segments[self.segments.len() - 1].t1 as f64;
        if t <= first_t + f32_time_eps(first_t) || t + f32_time_eps(last_t) >= last_t {
            return self.track.sample(t);
        }
        // Select the last segment whose `t0 <= t` so zero-length step pairs jump cleanly.
        let mut idx = 0usize;
        while idx + 1 < self.segments.len()
            && (self.segments[idx + 1].t0 as f64)
                <= t + f32_time_eps(self.segments[idx + 1].t0 as f64)
        {
            idx += 1;
        }
        let seg = &self.segments[idx];
        let span = (seg.t1 as f64) - (seg.t0 as f64);
        if span <= 1e-9 || seg.aligned.is_empty() {
            return self.track.sample(t);
        }
        let u = ((t - seg.t0 as f64) / span).clamp(0.0, 1.0);
        let eased = seg.easing.eval(u, span);
        if eased == 0.0 || eased == 1.0 {
            return self.track.sample(if eased == 0.0 { seg.t0 as f64 } else { seg.t1 as f64 });
        }
        blend_aligned(&seg.aligned, eased)
    }
}

/// Extracts the normalized `[start, end]` slice (`0.0..=1.0`) shifted by `offset` (wrapping modulo
/// `1.0`) along the combined arc length of `path`'s subpaths.
///
/// Matches [`crate::shape::Shape::trimmed`] when `offset == 0.0` (returns empty when `end <= start`).
/// Wrapping `offset` lets closed rings and tracks animate continuous travelling arcs/dashes.
pub fn trim_path(path: &Path, start: f32, end: f32, offset: f32) -> Path {
    let unit = |v: f32, nan: f32| if v.is_nan() { nan } else { v.clamp(0.0, 1.0) };
    let start = unit(start, 0.0);
    let end = unit(end, 1.0);
    let span = end - start;
    if span <= 1e-6 || path.subpaths.is_empty() {
        return Path::new();
    }
    if span >= 1.0 - 1e-6 {
        return path.clone();
    }
    let off = if offset.is_finite() { offset.rem_euclid(1.0) } else { 0.0 };
    let total: f32 = path.subpaths.iter().map(|s| subpath_length(&s.points, s.closed)).sum();
    if !total.is_finite() || total <= 1e-6 {
        return Path::new();
    }

    let s0 = (start + off).rem_euclid(1.0);
    let e0 = s0 + span;
    let mut subpaths = Vec::new();
    if e0 <= 1.0 {
        append_length_slice(path, s0 * total, e0 * total, &mut subpaths);
    } else {
        append_length_slice(path, s0 * total, total, &mut subpaths);
        append_length_slice(path, 0.0, (e0 - 1.0) * total, &mut subpaths);
    }
    Path { subpaths }
}

fn append_length_slice(path: &Path, from: f32, to: f32, out: &mut Vec<Subpath>) {
    if to <= from + 1e-6 {
        return;
    }
    let mut done = 0.0f32;
    for sub in &path.subpaths {
        let len = subpath_length(&sub.points, sub.closed);
        if len > 0.0 {
            let lo = from.max(done);
            let hi = to.min(done + len);
            if lo <= done + 1e-6 && hi >= done + len - 1e-6 {
                out.push(sub.clone());
            } else if hi > lo + 1e-6 {
                let mut ring = sub.points.clone();
                if sub.closed && let Some(&first) = sub.points.first() {
                    ring.push(first);
                }
                let cut = slice(&ring, lo - done, hi - done);
                if cut.len() >= 2 {
                    out.push(Subpath { points: cut, closed: false });
                }
            }
            done += len;
        }
    }
}