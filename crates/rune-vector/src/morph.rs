//! Path primitives, affine path transformation, arc-length-aligned path morphing ([`MorphPath`],
//! [`morph_paths`]), and per-stroke trim slicing ([`trim_path`]) with wrap-around offsets.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune_shape::{Path, Subpath, dist, rounded_rect_points};

use super::track::{Track, TrackActivity, TrackEasing, f32_time_eps};
use super::transform::Affine2;

/// Optimal cubic Bézier handle ratio for a 90° elliptical arc (`4 * (sqrt(2) - 1) / 3`).
const KAPPA: f32 = 0.552_284_8;

/// Upper bound on resampled vertices per subpath when morphing two arbitrary paths.
const MAX_MORPH_SAMPLES: usize = 512;

/// Exact cyclic alignment threshold; larger rings use coarse-to-fine search.
const EXACT_SHIFT_LIMIT: usize = 128;

mod scratch;

pub(crate) use scratch::{
    MAX_POOLED_POINTS, MAX_POOLED_SUBPATHS, TrimScratch, clear_and_cap_vec, recycle_path,
    take_points,
};
use scratch::{recycle_aligned, recycle_points, with_morph_scratch};

fn all_finite(values: &[f32]) -> bool {
    values.iter().all(|v| v.is_finite())
}

/// Writes a closed elliptical [`Path`] into `out`, recycling subpath buffers through `spare`.
/// Leaves `out` empty when any input is non-finite or either radius is `<= 0.0`.
pub(crate) fn ellipse_path_into(
    center: [f32; 2], radius: [f32; 2], spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path,
) {
    recycle_path(out, spare);
    let ([cx, cy], [rx, ry]) = (center, radius);
    if !all_finite(&[cx, cy, rx, ry]) || rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    let mut path = std::mem::take(out);
    let mut points = take_points(spare, 64);
    points.push([cx, cy - ry]);
    path.subpaths.push(Subpath { points, closed: false });
    *out = path
        .cubic_to([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy])
        .cubic_to([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry])
        .cubic_to([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy])
        .cubic_to([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry])
        .close();
}

/// Builds a closed elliptical [`Path`] centered at `center` with radii `[rx, ry]`.
/// Returns an empty path when any input is non-finite or either radius is `<= 0.0`.
pub fn ellipse_path(center: [f32; 2], radius: [f32; 2]) -> Path {
    with_morph_scratch(|s| {
        let mut out = Path::new();
        ellipse_path_into(center, radius, &mut s.spare, &mut out);
        out
    })
}

/// Builds a closed circular [`Path`] centered at `center` with `radius`.
#[inline]
pub fn circle_path(center: [f32; 2], radius: f32) -> Path {
    ellipse_path(center, [radius, radius])
}

/// Writes a closed rounded-rectangle [`Path`] into `out`, recycling `out`'s subpath buffers
/// through `spare`. Sharp rectangles reuse a recycled `points` vector directly; non-zero radii
/// delegate to [`rune_shape::rounded_rect_points`] while reusing `out.subpaths`.
pub(crate) fn rounded_rect_path_into(
    rect: [f32; 4], radii: [f32; 4], spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path,
) {
    recycle_path(out, spare);
    let [x, y, w, h] = rect;
    if !(w > 0.0 && h > 0.0 && all_finite(&[x, y, w, h])) {
        return;
    }
    if radii.iter().all(|v| !v.is_finite() || *v <= 0.0) {
        let mut points = take_points(spare, 4);
        points.extend_from_slice(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
        out.subpaths.push(Subpath { points, closed: true });
        return;
    }
    let points = rounded_rect_points(rect, radii);
    if points.len() >= 3 {
        out.subpaths.push(Subpath { points, closed: true });
    }
}

/// Builds a closed rounded-rectangle [`Path`] for `rect = [x, y, width, height]` and per-corner
/// `radii = [top_left, top_right, bottom_right, bottom_left]`.
pub fn rounded_rect_path(rect: [f32; 4], radii: [f32; 4]) -> Path {
    with_morph_scratch(|s| {
        let mut out = Path::new();
        rounded_rect_path_into(rect, radii, &mut s.spare, &mut out);
        out
    })
}

/// The closed polygon through `count` points evenly spaced around `center` from `start` radians,
/// point `i` at `radius(i)`.
fn ring(center: [f32; 2], count: usize, start: f32, radius: impl Fn(usize) -> f32) -> Path {
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let (s, c) = (start + TAU * (i as f32 / count as f32)).sin_cos();
        pts.push([center[0] + radius(i) * c, center[1] + radius(i) * s]);
    }
    Path::new().polygon(pts)
}

/// Builds a closed regular polygon [`Path`] centered at `center` with `sides >= 3`, starting at
/// `start_angle` radians (`-FRAC_PI_2` puts the first vertex at 12 o'clock).
pub fn regular_polygon_path(center: [f32; 2], radius: f32, sides: usize, start_angle: f32) -> Path {
    if sides < 3 || !all_finite(&[center[0], center[1], radius, start_angle]) || radius <= 0.0 {
        return Path::new();
    }
    let sides = sides.min(MAX_MORPH_SAMPLES);
    ring(center, sides, start_angle, |_| radius)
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
    let radii = [outer_radius, inner_radius];
    let ok = points >= 2 && outer_radius > 0.0 && inner_radius >= 0.0;
    if !ok || !all_finite(&[center[0], center[1], outer_radius, inner_radius]) {
        return Path::new();
    }
    let start = Some(start_angle).filter(|a| a.is_finite());
    let count = points.min(MAX_MORPH_SAMPLES / 2) * 2;
    ring(center, count, start.unwrap_or(-FRAC_PI_2), |i| radii[i % 2])
}

/// Returns a copy of `path` with every point transformed by `affine`.
pub fn transform_path(path: &Path, affine: Affine2) -> Path {
    if !affine.is_finite() || affine.is_identity() {
        return path.clone();
    }
    let xf = |s: &Subpath| {
        let points = s.points.iter().map(|&p| affine.transform_point(p));
        let (points, closed) = (points.collect(), s.closed);
        Subpath { points, closed }
    };
    let subpaths = path.subpaths.iter().map(xf).collect();
    Path { subpaths }
}

fn subpath_length(points: &[[f32; 2]], closed: bool) -> f32 {
    if points.len() < 2 {
        return 0.0;
    }
    let open: f32 = points.windows(2).map(|w| dist(w[0], w[1])).sum();
    let (wrap, last) = (closed && points.len() > 2, points[points.len() - 1]);
    open + if wrap { dist(last, points[0]) } else { 0.0 }
}

fn centroid(points: &[[f32; 2]]) -> [f32; 2] {
    let (mut sx, mut sy, mut count) = (0.0f64, 0.0f64, 0usize);
    let finite = points
        .iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite());
    for &p in finite {
        sx += p[0] as f64;
        sy += p[1] as f64;
        count += 1;
    }
    // No finite point leaves both sums at zero, so the centroid is the origin.
    let n = count.max(1) as f64;
    [(sx / n) as f32, (sy / n) as f32]
}

fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Resamples a polyline into `out` with `count` points spaced uniformly by arc length, caching
/// per-segment lengths in `seg_dists` in the exact summation order of [`subpath_length`].
fn resample_subpath_into(
    points: &[[f32; 2]], closed: bool, count: usize, seg_dists: &mut Vec<f32>, out: &mut Vec<[f32; 2]>,
) {
    out.clear();
    if count == 0 || points.is_empty() { return; }
    if points.len() == 1 || count == 1 { out.resize(count, points[0]); return; }
    // An open polyline has one segment fewer, and its last sample lands on its end.
    let open = usize::from(!closed);
    let (seg_count, denom) = (points.len() - open, (count - open) as f32);
    seg_dists.clear();
    seg_dists.reserve(seg_count);
    let mut total = 0.0f32;
    for w in points.windows(2) {
        let d = dist(w[0], w[1]);
        seg_dists.push(d);
        total += d;
    }
    if closed {
        let wrap = dist(points[points.len() - 1], points[0]);
        seg_dists.push(wrap);
        if points.len() > 2 {
            total += wrap;
        }
    }
    if !total.is_finite() || total <= 1e-6 {
        out.resize(count, points[0]);
        return;
    }
    out.reserve(count);
    let (mut seg_idx, mut acc) = (0usize, 0.0f32);
    let (mut seg_a, mut seg_b) = (points[0], points[1]);
    let mut seg_len = seg_dists[0];

    for i in 0..count {
        let target = total * (i as f32 / denom);
        while seg_idx + 1 < seg_count && acc + seg_len < target {
            acc += seg_len;
            seg_idx += 1;
            seg_a = points[seg_idx];
            seg_b = if seg_idx + 1 < points.len() { points[seg_idx + 1] } else { points[0] };
            seg_len = seg_dists[seg_idx];
        }
        let f = ((target - acc) / seg_len).clamp(0.0, 1.0);
        out.push(lerp(seg_a, seg_b, if seg_len > 1e-6 { f } else { 0.0 }));
    }
}

fn shift_cost(a: &[[f32; 2]], b: &[[f32; 2]], shift: usize) -> f64 {
    let n = a.len();
    debug_assert_eq!(b.len(), n);
    if n == 0 {
        debug_assert_eq!(shift, 0);
        return 0.0;
    }
    debug_assert!(shift < n);
    let split = n - shift;
    let mut sum = 0.0f64;
    for (&pa, &pb) in a[..split].iter().zip(&b[shift..]) {
        let (dx, dy) = ((pa[0] - pb[0]) as f64, (pa[1] - pb[1]) as f64);
        sum += dx * dx + dy * dy;
    }
    for (&pa, &pb) in a[split..].iter().zip(&b[..shift]) {
        let (dx, dy) = ((pa[0] - pb[0]) as f64, (pa[1] - pb[1]) as f64);
        sum += dx * dx + dy * dy;
    }
    sum
}

fn points_finite(points: &[[f32; 2]]) -> bool {
    points.iter().all(|p| p[0].is_finite() && p[1].is_finite())
}

/// Squared distance for `b` rotated left by `shift`, stopping once `sum >= limit`.
///
/// Callers must verify every coordinate in `a` and `b` is finite so each `dx * dx + dy * dy` term
/// is non-negative (never `NaN`) and partial sums accumulate in the exact order of [`shift_cost`].
fn shift_cost_bounded(a: &[[f32; 2]], b: &[[f32; 2]], shift: usize, limit: f64) -> f64 {
    let n = a.len();
    debug_assert_eq!(b.len(), n);
    if n == 0 {
        debug_assert_eq!(shift, 0);
        return 0.0;
    }
    debug_assert!(shift < n);
    let split = n - shift;
    let mut sum = 0.0f64;
    for (sa, sb) in [(&a[..split], &b[shift..]), (&a[split..], &b[..shift])] {
        let (ca, cb) = (sa.chunks_exact(8), sb.chunks_exact(8));
        let (ra, rb) = (ca.remainder(), cb.remainder());
        for (ba, bb) in ca.zip(cb) {
            for i in 0..8 {
                let (dx, dy) = ((ba[i][0] - bb[i][0]) as f64, (ba[i][1] - bb[i][1]) as f64);
                sum += dx * dx + dy * dy;
            }
            if sum >= limit {
                return sum;
            }
        }
        for (&pa, &pb) in ra.iter().zip(rb) {
            let (dx, dy) = ((pa[0] - pb[0]) as f64, (pa[1] - pb[1]) as f64);
            sum += dx * dx + dy * dy;
        }
        if sum >= limit {
            return sum;
        }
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
    let finite = points_finite(a) && points_finite(b);
    let zero = (0, shift_cost(a, b, 0));
    if finite && zero.1 == 0.0 {
        return 0;
    }
    // The cheapest of `shifts`, keeping `best` (shift, cost) on ties.
    let cheapest = |best: (usize, f64), shifts: &mut dyn Iterator<Item = usize>| {
        shifts.fold(best, |best, shift| {
            let cost = if finite {
                shift_cost_bounded(a, b, shift, best.1)
            } else {
                shift_cost(a, b, shift)
            };
            if cost < best.1 { (shift, cost) } else { best }
        })
    };
    if n <= EXACT_SHIFT_LIMIT {
        return cheapest(zero, &mut (1..n)).0;
    }
    let stride = (n / 64).max(2);
    let coarse = cheapest(zero, &mut (stride..n).step_by(stride));
    let c = coarse.0;
    let mut near = (1..=stride).flat_map(|d| [(c + d) % n, (c + n - (d % n)) % n]);
    cheapest(coarse, &mut near).0
}

#[derive(Clone, Debug, PartialEq)]
struct AlignedSubpath {
    from: Vec<[f32; 2]>,
    to: Vec<[f32; 2]>,
    closed: bool,
}

/// Resamples `sub` to `n` points into a buffer from `spare`, or fills `n` copies of `other`'s
/// centroid when `sub` is empty.
fn resample_or_centroid_into(
    sub: &Subpath, other: &Subpath, n: usize, seg_dists: &mut Vec<f32>, spare: &mut Vec<Vec<[f32; 2]>>,
) -> Vec<[f32; 2]> {
    let mut out = take_points(spare, n);
    if sub.points.is_empty() {
        out.resize(n, centroid(&other.points));
    } else {
        resample_subpath_into(&sub.points, sub.closed, n, seg_dists, &mut out);
    }
    out
}

/// A subpath with no counterpart: its resampled points and as many copies of its centroid,
/// which it collapses to, or with `grow` grows from.
fn lone_into(
    sub: &Subpath, grow: bool, seg_dists: &mut Vec<f32>, spare: &mut Vec<Vec<[f32; 2]>>,
) -> AlignedSubpath {
    let n = sub.points.len().min(MAX_MORPH_SAMPLES);
    let c = centroid(&sub.points);
    let mut own = take_points(spare, n);
    resample_subpath_into(&sub.points, sub.closed, n, seg_dists, &mut own);
    let mut collapsed = take_points(spare, n);
    collapsed.resize(n, c);
    let (from, to) = if grow { (collapsed, own) } else { (own, collapsed) };
    AlignedSubpath { from, to, closed: sub.closed }
}

fn align_paths_into(
    from: &Path, to: &Path, paired: bool, seg_dists: &mut Vec<f32>,
    spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Vec<AlignedSubpath>,
) {
    recycle_aligned(out, spare);
    let count = from.subpaths.len().max(to.subpaths.len());
    out.reserve(count);
    for i in 0..count {
        let aligned = match (from.subpaths.get(i), to.subpaths.get(i)) {
            (Some(sa), Some(sb)) if !(sa.points.is_empty() && sb.points.is_empty()) => {
                let closed = sa.closed || sb.closed;
                let min_pts = if closed { 3 } else { 2 };
                let exact = sa.points.len() == sb.points.len()
                    && sa.closed == sb.closed
                    && sa.points.len() >= min_pts
                    && (paired || sa.points.len() <= MAX_MORPH_SAMPLES);
                let (ra, mut rb) = if exact {
                    let mut ra = take_points(spare, sa.points.len());
                    ra.extend_from_slice(&sa.points);
                    let mut rb = take_points(spare, sb.points.len());
                    rb.extend_from_slice(&sb.points);
                    (ra, rb)
                } else {
                    let n = sa.points.len().max(sb.points.len()).clamp(min_pts, MAX_MORPH_SAMPLES);
                    let ra = resample_or_centroid_into(sa, sb, n, seg_dists, spare);
                    let rb = resample_or_centroid_into(sb, sa, n, seg_dists, spare);
                    (ra, rb)
                };
                if closed && !(paired && exact) {
                    let shift = best_cyclic_shift(&ra, &rb);
                    rb.rotate_left(shift);
                }
                AlignedSubpath { from: ra, to: rb, closed }
            }
            (Some(sa), None) if !sa.points.is_empty() => lone_into(sa, false, seg_dists, spare),
            (None, Some(sb)) if !sb.points.is_empty() => lone_into(sb, true, seg_dists, spare),
            _ => continue,
        };
        out.push(aligned);
    }
}

fn copy_path_into(src: &Path, spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path) {
    out.subpaths.reserve(src.subpaths.len());
    for sub in &src.subpaths {
        let mut points = take_points(spare, sub.points.len());
        points.extend_from_slice(&sub.points);
        out.subpaths.push(Subpath { points, closed: sub.closed });
    }
}

fn blend_aligned_into(
    aligned: &[AlignedSubpath], t: f32, spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path,
) {
    let t = t.clamp(-0.5, 1.5);
    out.subpaths.reserve(aligned.len());
    for sub in aligned {
        let mut points = take_points(spare, sub.from.len().min(sub.to.len()));
        points.extend(sub.from.iter().zip(&sub.to).map(|(&a, &b)| lerp(a, b, t)));
        out.subpaths.push(Subpath { points, closed: sub.closed });
    }
}

/// Copies the pose of `track.sample(time_secs)` into empty `out` via recycled buffers whenever
/// `track.sample` resolves to a stored keyframe, falling back to `track.sample` only for a
/// fractional segment inside the leading `f32_time_eps` window.
fn track_path_into(
    track: &Track<Path>, time_secs: f64, spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path,
) {
    if let Some(p) = track.as_constant() {
        copy_path_into(p, spare, out);
        return;
    }
    let key = |i| track.iter_keys().nth(i);
    let keys = track.key_count();
    let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
    if keys <= 1 || key(0).is_some_and(|k| t + f32_time_eps(k.time as f64) <= k.time as f64) {
        if let Some(k) = key(0) {
            copy_path_into(&k.value, spare, out);
        }
        return;
    }
    let last = keys - 1;
    let at_end = key(last).is_some_and(|k| t + f32_time_eps(k.time as f64) >= k.time as f64);
    let seg = if at_end {
        last
    } else {
        track
            .iter_keys()
            .skip(1)
            .take_while(|k| (k.time as f64) <= t + f32_time_eps(k.time as f64))
            .count()
    };
    if seg >= last {
        if let Some(k) = key(last) {
            copy_path_into(&k.value, spare, out);
        }
        return;
    }
    if let (Some(k0), Some(k1)) = (key(seg), key(seg + 1)) {
        let span = k1.time as f64 - k0.time as f64;
        if span <= 1e-9 {
            copy_path_into(&k1.value, spare, out);
            return;
        }
        let eased = k0.easing.eval(((t - k0.time as f64) / span).clamp(0.0, 1.0), span);
        if !eased.is_finite() || eased == 0.0 || k0.value == k1.value {
            copy_path_into(&k0.value, spare, out);
            return;
        }
        if eased == 1.0 {
            copy_path_into(&k1.value, spare, out);
            return;
        }
    }
    *out = track.sample(time_secs);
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
    with_morph_scratch(|s| {
        align_paths_into(from, to, false, &mut s.seg_dists, &mut s.spare, &mut s.aligned);
        let mut out = Path::new();
        blend_aligned_into(&s.aligned, t, &mut s.spare, &mut out);
        recycle_aligned(&mut s.aligned, &mut s.spare);
        out
    })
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

/// Total vertices across `path`'s subpaths, saturating.
#[cfg(feature = "json")]
fn path_vertices(path: &Path) -> usize {
    path.subpaths
        .iter()
        .map(|s| s.points.len())
        .fold(0, usize::saturating_add)
}

impl MorphPath {
    /// Compiles a [`Track<Path>`] into a pre-aligned [`MorphPath`].
    pub fn from_track(track: Track<Path>) -> Self {
        Self::from_track_inner(track, false)
    }

    /// Compiles a [`Track<Path>`] pairing equal-count subpaths strictly index-for-index (Lottie).
    #[cfg(feature = "json")]
    pub(crate) fn from_track_paired(track: Track<Path>) -> Self {
        Self::from_track_inner(track, true)
    }

    fn from_track_inner(track: Track<Path>, paired: bool) -> Self {
        let keys: Vec<_> = track.iter_keys().collect();
        let mut segments = Vec::with_capacity(keys.len().saturating_sub(1));
        if keys.len() >= 2 {
            with_morph_scratch(|s| {
                let mut no_spare = Vec::new();
                for w in keys.windows(2) {
                    let (k0, k1) = (w[0], w[1]);
                    let (a, b) = (&k0.value, &k1.value);
                    let hold = a == b || matches!(k0.easing, TrackEasing::Hold);
                    let mut aligned = Vec::new();
                    if !hold {
                        align_paths_into(a, b, paired, &mut s.seg_dists, &mut no_spare, &mut aligned);
                    }
                    let (t0, t1, easing) = (k0.time, k1.time, k0.easing);
                    segments.push(MorphSegment { t0, t1, easing, aligned });
                }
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
    #[cfg(feature = "json")]
    pub(super) fn vertex_count(&self) -> usize {
        let keys = self.track.iter_keys().map(|k| path_vertices(&k.value));
        let track_verts = match self.track.as_constant() {
            Some(p) => path_vertices(p),
            None => keys.fold(0, usize::saturating_add),
        };
        let aligned = self.segments.iter().flat_map(|seg| seg.aligned.iter());
        let seg_verts = aligned.map(|sub| sub.from.len().saturating_add(sub.to.len()));
        track_verts.saturating_add(seg_verts.fold(0, usize::saturating_add))
    }

    /// Number of keyframe poses stored on this morph track.
    #[cfg(feature = "json")]
    #[inline]
    pub(super) fn key_count(&self) -> usize {
        self.track.key_count()
    }

    /// Samples the morphed [`Path`] at `time_secs` into `out`, reusing buffers via `spare`.
    pub(crate) fn sample_into(
        &self, time_secs: f64, spare: &mut Vec<Vec<[f32; 2]>>, out: &mut Path,
    ) {
        recycle_path(out, spare);
        let (Some(first), Some(last)) = (self.segments.first(), self.segments.last()) else {
            track_path_into(&self.track, time_secs, spare, out);
            return;
        };
        let t = if time_secs.is_finite() && time_secs > 0.0 {
            time_secs
        } else {
            0.0
        };
        let (first_t, last_t) = (first.t0 as f64, last.t1 as f64);
        if t <= first_t + f32_time_eps(first_t) || t + f32_time_eps(last_t) >= last_t {
            track_path_into(&self.track, t, spare, out);
            return;
        }
        // Select the last segment whose `t0 <= t` so zero-length step pairs jump cleanly.
        let starts = |seg: &MorphSegment| seg.t0 as f64 <= t + f32_time_eps(seg.t0 as f64);
        let later = self.segments[1..].iter();
        let idx = later.take_while(|seg| starts(seg)).count();
        let seg = &self.segments[idx];
        let (t0, t1) = (seg.t0 as f64, seg.t1 as f64);
        let span = t1 - t0;
        if span <= 1e-9 || seg.aligned.is_empty() {
            track_path_into(&self.track, t, spare, out);
            return;
        }
        let eased = seg.easing.eval(((t - t0) / span).clamp(0.0, 1.0), span);
        if eased == 0.0 || eased == 1.0 {
            let endpoint = if eased == 0.0 { t0 } else { t1 };
            track_path_into(&self.track, endpoint, spare, out);
            return;
        }
        blend_aligned_into(&seg.aligned, eased, spare, out);
    }

    /// Samples the morphed [`Path`] at `time_secs` using the pre-aligned vertex pairs.
    pub fn sample(&self, time_secs: f64) -> Path {
        with_morph_scratch(|s| {
            let mut out = Path::new();
            self.sample_into(time_secs, &mut s.spare, &mut out);
            out
        })
    }
}
/// Extracts the normalized `[start, end]` slice (`0.0..=1.0`) shifted by `offset` (wrapping modulo
/// `1.0`) along the combined arc length of `path`'s subpaths.
///
/// Matches [`rune_shape::Shape::trimmed`] when `offset == 0.0` (returns empty when `end <= start`).
/// Wrapping `offset` lets closed rings and tracks animate continuous travelling arcs/dashes.
pub fn trim_path(path: &Path, start: f32, end: f32, offset: f32) -> Path {
    with_morph_scratch(|s| {
        let mut out = Path::new();
        let mut scratch = TrimScratch {
            lengths: &mut s.lengths,
            ring: &mut s.ring,
            spare: &mut s.spare,
        };
        trim_path_into(path, start, end, offset, &mut scratch, &mut out);
        out
    })
}

/// Writes the trimmed `[start, end]` slice of `path` (shifted by wrapping `offset`) into `out`,
/// caching each subpath length once in `scratch.lengths`, reusing `scratch.ring` for closed
/// subpaths, and recycling output vertex buffers through `scratch.spare`.
pub(crate) fn trim_path_into(
    path: &Path, start: f32, end: f32, offset: f32, scratch: &mut TrimScratch<'_>, out: &mut Path,
) {
    scratch.lengths.clear();
    scratch.ring.clear();
    recycle_path(out, scratch.spare);

    let unit = |v: f32, nan: f32| if v.is_nan() { nan } else { v.clamp(0.0, 1.0) };
    let (start, end) = (unit(start, 0.0), unit(end, 1.0));
    let span = end - start;
    if span <= 1e-6 || path.subpaths.is_empty() {
        return;
    }
    if span >= 1.0 - 1e-6 {
        copy_path_into(path, scratch.spare, out);
        return;
    }
    // `rem_euclid` keeps a finite offset finite and turns a non-finite one into NaN.
    let off = offset.rem_euclid(1.0);
    let off = if off.is_finite() { off } else { 0.0 };
    scratch.lengths.reserve(path.subpaths.len());
    let mut total = 0.0f32;
    for sub in &path.subpaths {
        let len = subpath_length(&sub.points, sub.closed);
        scratch.lengths.push(len);
        total += len;
    }
    if !total.is_finite() || total <= 1e-6 {
        return;
    }

    let s0 = (start + off).rem_euclid(1.0);
    let e0 = s0 + span;
    if e0 <= 1.0 {
        append_length_slice_into(path, s0 * total, e0 * total, scratch, out);
    } else {
        append_length_slice_into(path, s0 * total, total, scratch, out);
        append_length_slice_into(path, 0.0, (e0 - 1.0) * total, scratch, out);
    }
}

/// Bit-identical in-place equivalent of `rune_shape::slice`, reusing `out`'s allocation.
fn slice_into(points: &[[f32; 2]], from: f32, to: f32, out: &mut Vec<[f32; 2]>) {
    out.clear();
    let lerp_at = |a: [f32; 2], b: [f32; 2], at: f32, d: f32| {
        let k = if d > 0.0 { (at / d).clamp(0.0, 1.0) } else { 0.0 };
        [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
    };
    let mut done = 0.0f32;
    for w in points.windows(2) {
        let d = dist(w[0], w[1]);
        if out.is_empty() && from < done + d {
            out.push(lerp_at(w[0], w[1], from - done, d));
        }
        if !out.is_empty() {
            if to <= done + d {
                out.push(lerp_at(w[0], w[1], to - done, d));
                return;
            }
            out.push(w[1]);
        }
        done += d;
    }
}

fn append_length_slice_into(
    path: &Path, from: f32, to: f32, scratch: &mut TrimScratch<'_>, out: &mut Path,
) {
    if to <= from + 1e-6 {
        return;
    }
    let mut done = 0.0f32;
    for (sub, &len) in path.subpaths.iter().zip(scratch.lengths.iter()) {
        if len > 0.0 {
            let lo = from.max(done);
            let hi = to.min(done + len);
            if lo <= done + 1e-6 && hi >= done + len - 1e-6 {
                let mut points = take_points(scratch.spare, sub.points.len());
                points.extend_from_slice(&sub.points);
                out.subpaths.push(Subpath { points, closed: sub.closed });
            } else if hi > lo + 1e-6 {
                let src: &[[f32; 2]] = if sub.closed {
                    scratch.ring.clear();
                    scratch.ring.reserve(sub.points.len() + 1);
                    scratch.ring.extend_from_slice(&sub.points);
                    if let Some(&first) = sub.points.first() {
                        scratch.ring.push(first);
                    }
                    scratch.ring.as_slice()
                } else {
                    &sub.points
                };
                let mut cut = take_points(scratch.spare, 0);
                slice_into(src, lo - done, hi - done, &mut cut);
                if cut.len() >= 2 {
                    out.subpaths.push(Subpath { points: cut, closed: false });
                } else {
                    recycle_points(cut, scratch.spare);
                }
            }
            done += len;
        }
    }
}

#[cfg(test)]
pub(crate) struct EvalScratchStats {
    pub(crate) geom_len: usize,
    pub(crate) geom_cap: usize,
    pub(crate) stroke_base_len: usize,
    pub(crate) stroke_base_cap: usize,
    pub(crate) trimmed_len: usize,
    pub(crate) trimmed_cap: usize,
    pub(crate) lengths_len: usize,
    pub(crate) lengths_cap: usize,
    pub(crate) ring_len: usize,
    pub(crate) ring_cap: usize,
    pub(crate) spare_len: usize,
    pub(crate) spare_cap: usize,
    pub(crate) spare_min_cap: usize,
    pub(crate) spare_max_cap: usize,
    pub(crate) spare_total_len: usize,
}

#[cfg(test)]
#[path = "morph_scratch_tests.rs"]
mod morph_scratch_tests;

#[cfg(test)]
#[path = "morph_fast_tests.rs"]
mod morph_fast_tests;
