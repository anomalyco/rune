//! Directional arrowhead markers ([`EdgeMarker`], [`EdgeMarkers`], [`EdgeMarkerKind`]) painted at
//! the start and/or end of committed edges inside [`build_edges_shape`](super::layers::build_edges_shape).

use rune::{Color, LineCap, Path, Shape};

/// Default marker length in world points from base to apex.
pub const DEFAULT_EDGE_MARKER_SIZE: f32 = 8.0;

/// Minimum world-space path length required before markers are drawn (skips collapsed paths).
const MIN_MARKER_PATH_LENGTH: f32 = 1.0;

/// Minimum scaled marker length in world points emitted on ultra-short paths.
const MIN_SCALED_MARKER_SIZE: f32 = 0.25;

/// Half-width of a marker's wings as a fraction of its length from base to apex.
const MARKER_HALF_WIDTH_RATIO: f32 = 0.42;

/// Conservative multiplier mapping a marker's configured `size` to its maximum axis-aligned
/// distance from the underlying path. `Chevron` reaches the worst case on tight bends where
/// `base_center = tip - dir * size` leaves the path, placing wings at
/// `sqrt(1 + MARKER_HALF_WIDTH_RATIO^2) ≈ 1.08462` times `size` from `tip` (`FilledTriangle`
/// anchors `base` on the path, keeping wings within `0.42 * (257 / 256) ≈ 0.422` times `size`).
/// Rounding up to `1.125` (`9 / 8`, exact in binary floating point) absorbs `f32` rounding in
/// `sample_at`, `normalize2`, and `make_marker`.
pub(super) const MAX_MARKER_OVERHANG_FACTOR: f32 = 1.125;

/// Geometric shape drawn for a directional edge endpoint marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EdgeMarkerKind {
    /// Solid filled triangular arrowhead pointing toward the endpoint.
    #[default]
    FilledTriangle,
    /// Open stroked V-shaped chevron pointing toward the endpoint (never dashed).
    Chevron,
}

/// Configuration for a single directional marker at an edge's start or end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeMarker {
    kind: EdgeMarkerKind,
    size: f32,
    inset: Option<f32>,
}

impl Default for EdgeMarker {
    fn default() -> Self {
        Self::filled_triangle()
    }
}

impl From<EdgeMarkerKind> for EdgeMarker {
    fn from(kind: EdgeMarkerKind) -> Self {
        Self::new(kind)
    }
}

impl EdgeMarker {
    /// Creates a marker of `kind` with [`DEFAULT_EDGE_MARKER_SIZE`] and automatic port-radius inset.
    pub fn new(kind: EdgeMarkerKind) -> Self {
        Self { kind, size: DEFAULT_EDGE_MARKER_SIZE, inset: None }
    }

    /// Creates a default-sized [`EdgeMarkerKind::FilledTriangle`] marker.
    pub fn filled_triangle() -> Self {
        Self::new(EdgeMarkerKind::FilledTriangle)
    }

    /// Creates a default-sized [`EdgeMarkerKind::Chevron`] marker.
    pub fn chevron() -> Self {
        Self::new(EdgeMarkerKind::Chevron)
    }

    /// Sets the marker length in world points from base to apex when finite and strictly positive.
    pub fn with_size(mut self, size: f32) -> Self {
        if size.is_finite() && size > 0.0 {
            self.size = size;
        }
        self
    }

    /// Pulls the marker apex back from the port anchor by `inset` world points when finite and
    /// non-negative, overriding the endpoint port's visual radius.
    pub fn with_inset(mut self, inset: f32) -> Self {
        if inset.is_finite() && inset >= 0.0 {
            self.inset = Some(inset);
        }
        self
    }

    /// Resets the inset so the marker apex sits at the endpoint port's resolved visual radius.
    pub fn with_default_inset(mut self) -> Self {
        self.inset = None;
        self
    }

    /// Marker geometry kind.
    pub fn kind(&self) -> EdgeMarkerKind {
        self.kind
    }

    /// Marker length in world points from base to apex.
    pub fn size(&self) -> f32 {
        self.size
    }

    /// Explicit pullback distance in world points, or `None` to inherit the endpoint port radius.
    pub fn inset(&self) -> Option<f32> {
        self.inset
    }
}

/// Optional directional markers attached to the `start` (`from`) and `end` (`to`) of an edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EdgeMarkers {
    start: Option<EdgeMarker>,
    end: Option<EdgeMarker>,
}

impl EdgeMarkers {
    /// No markers at either endpoint.
    pub fn none() -> Self {
        Self::default()
    }

    /// Single filled triangle pointing into the target (`end`) endpoint.
    pub fn directed() -> Self {
        Self { start: None, end: Some(EdgeMarker::filled_triangle()) }
    }

    /// Filled triangles pointing into both `start` and `end` endpoints.
    pub fn bidirectional() -> Self {
        Self { start: Some(EdgeMarker::filled_triangle()), end: Some(EdgeMarker::filled_triangle()) }
    }

    /// Sets the marker at the source (`start`) endpoint.
    pub fn with_start(mut self, marker: impl Into<EdgeMarker>) -> Self {
        self.start = Some(marker.into());
        self
    }

    /// Sets the marker at the target (`end`) endpoint.
    pub fn with_end(mut self, marker: impl Into<EdgeMarker>) -> Self {
        self.end = Some(marker.into());
        self
    }

    /// Removes the marker at the source (`start`) endpoint.
    pub fn without_start(mut self) -> Self {
        self.start = None;
        self
    }

    /// Removes the marker at the target (`end`) endpoint.
    pub fn without_end(mut self) -> Self {
        self.end = None;
        self
    }

    /// Marker at the source (`start`) endpoint, if any.
    pub fn start(&self) -> Option<EdgeMarker> {
        self.start
    }

    /// Marker at the target (`end`) endpoint, if any.
    pub fn end(&self) -> Option<EdgeMarker> {
        self.end
    }

    /// Returns `true` when neither endpoint carries a marker.
    pub fn is_empty(&self) -> bool {
        self.start.is_none() && self.end.is_none()
    }

    /// Largest configured marker length in world points across both endpoints (`0.0` when empty).
    pub(super) fn max_size(&self) -> f32 {
        self.start.map_or(0.0, |m| m.size).max(self.end.map_or(0.0, |m| m.size))
    }
}

/// Resolved world-space geometry for a single painted marker.
#[derive(Clone, Copy, Debug)]
pub(super) struct ResolvedMarker {
    kind: EdgeMarkerKind,
    wing_l: [f32; 2],
    tip: [f32; 2],
    wing_r: [f32; 2],
}

/// Marker geometry and single-open-polyline arc-length trims computed in world space.
#[derive(Clone, Copy, Debug)]
pub(super) struct MarkerPlan {
    pub start: Option<ResolvedMarker>,
    pub end: Option<ResolvedMarker>,
    pub trim_start: f32,
    pub trim_end: f32,
}

impl MarkerPlan {
    pub(super) fn has_filled_triangle(&self) -> bool {
        self.start.is_some_and(|m| m.kind == EdgeMarkerKind::FilledTriangle)
            || self.end.is_some_and(|m| m.kind == EdgeMarkerKind::FilledTriangle)
    }
}

fn is_finite2(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn normalize2(v: [f32; 2]) -> Option<[f32; 2]> {
    let len = v[0].hypot(v[1]);
    (len.is_finite() && len > 1e-4).then_some([v[0] / len, v[1] / len])
}

fn sanitize_inset(v: f32) -> f32 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

fn make_marker(
    kind: EdgeMarkerKind,
    tip: [f32; 2],
    base_center: [f32; 2],
    dir: [f32; 2],
    half_w: f32,
) -> Option<ResolvedMarker> {
    let perp = [-dir[1], dir[0]];
    let wing_l = [base_center[0] + perp[0] * half_w, base_center[1] + perp[1] * half_w];
    let wing_r = [base_center[0] - perp[0] * half_w, base_center[1] - perp[1] * half_w];
    (is_finite2(wing_l) && is_finite2(wing_r))
        .then_some(ResolvedMarker { kind, wing_l, tip, wing_r })
}

/// Finds an arc-length sample along `path` (walking away from `tip_d` in direction `step_sign`,
/// up to `max_step`) whose Euclidean distance from `tip` reaches `target`, so a filled triangle's
/// base sits directly on the trimmed stroke endpoint even across tight bends.
fn find_triangle_base(
    path: &Path,
    total_len: f32,
    tip_d: f32,
    tip: [f32; 2],
    target: f32,
    max_step: f32,
    step_sign: f32,
) -> Option<(f32, [f32; 2], f32)> {
    let sample_step = |step: f32| -> Option<(f32, [f32; 2], f32)> {
        let d = (tip_d + step_sign * step).clamp(0.0, total_len);
        let p = path.sample_at(d)?.point;
        if !is_finite2(p) {
            return None;
        }
        let chord = (tip[0] - p[0]).hypot(tip[1] - p[1]);
        chord.is_finite().then_some((d, p, chord))
    };
    let initial = target.min(max_step);
    let first = sample_step(initial)?;
    if first.2 >= target - 1e-3 || initial >= max_step - 1e-3 {
        return Some(first);
    }
    let mut lo = initial;
    let mut best = first;
    let mut bracket = None;
    let mut step = initial;
    for _ in 0..8 {
        if step >= max_step - 1e-4 {
            break;
        }
        let inc = (target - best.2).max(target * 0.25);
        step = (step + inc).min(max_step);
        let cand = sample_step(step)?;
        if cand.2 >= target {
            bracket = Some((lo, step, cand));
            break;
        }
        lo = step;
        if cand.2 > best.2 {
            best = cand;
        }
    }
    let Some((mut a, mut b, mut hit)) = bracket else {
        return Some(best);
    };
    for _ in 0..8 {
        let mid = (a + b) * 0.5;
        let Some(cand) = sample_step(mid) else {
            break;
        };
        if cand.2 >= target {
            b = mid;
            hit = cand;
        } else {
            a = mid;
        }
    }
    Some(hit)
}

fn resolve_end_marker(
    path: &Path,
    total_len: f32,
    spec: Option<(EdgeMarkerKind, f32, f32)>,
    scale: f32,
    limit_d: f32,
    at_start: bool,
) -> (Option<ResolvedMarker>, f32) {
    let Some((kind, raw_inset, raw_size)) = spec else {
        return (None, 0.0);
    };
    let inset = raw_inset * scale;
    let size = raw_size * scale;
    if !size.is_finite() || size < MIN_SCALED_MARKER_SIZE {
        return (None, 0.0);
    }
    let (tip_d, max_step, step_sign, tangent_sign) = if at_start {
        let td = inset.clamp(0.0, total_len);
        (td, (limit_d - td).max(0.0), 1.0, -1.0)
    } else {
        let td = (total_len - inset).clamp(0.0, total_len);
        (td, (td - limit_d).max(0.0), -1.0, 1.0)
    };
    let Some(tip_sample) = path.sample_at(tip_d) else {
        return (None, 0.0);
    };
    let tip = tip_sample.point;
    if !is_finite2(tip) {
        return (None, 0.0);
    }
    let fallback = [tip_sample.tangent[0] * tangent_sign, tip_sample.tangent[1] * tangent_sign];
    match kind {
        EdgeMarkerKind::FilledTriangle => {
            let Some((base_d, base, chord)) =
                find_triangle_base(path, total_len, tip_d, tip, size, max_step, step_sign)
            else {
                return (None, 0.0);
            };
            if chord < MIN_SCALED_MARKER_SIZE {
                return (None, 0.0);
            }
            let Some(dir) =
                normalize2([tip[0] - base[0], tip[1] - base[1]]).or_else(|| normalize2(fallback))
            else {
                return (None, 0.0);
            };
            let trim = if at_start { base_d } else { total_len - base_d };
            match make_marker(kind, tip, base, dir, chord * MARKER_HALF_WIDTH_RATIO) {
                Some(marker) => (Some(marker), trim),
                None => (None, 0.0),
            }
        }
        EdgeMarkerKind::Chevron => {
            let base_d = (tip_d + step_sign * size.min(max_step)).clamp(0.0, total_len);
            let Some(base_sample) = path.sample_at(base_d) else {
                return (None, 0.0);
            };
            let base = base_sample.point;
            if !is_finite2(base) {
                return (None, 0.0);
            }
            let Some(dir) =
                normalize2([tip[0] - base[0], tip[1] - base[1]]).or_else(|| normalize2(fallback))
            else {
                return (None, 0.0);
            };
            let base_center = [tip[0] - dir[0] * size, tip[1] - dir[1] * size];
            match make_marker(kind, tip, base_center, dir, size * MARKER_HALF_WIDTH_RATIO) {
                Some(marker) => (Some(marker), inset),
                None => (None, 0.0),
            }
        }
    }
}

/// Samples world-space marker placements and stroke trim distances along `path`.
pub(super) fn resolve_edge_markers(
    path: &Path,
    markers: EdgeMarkers,
    from_port_radius: f32,
    to_port_radius: f32,
) -> Option<MarkerPlan> {
    if markers.is_empty() {
        return None;
    }
    let total_len = path.length();
    if !total_len.is_finite() || total_len < MIN_MARKER_PATH_LENGTH {
        return None;
    }
    let s_spec =
        markers.start.map(|m| (m.kind, sanitize_inset(m.inset.unwrap_or(from_port_radius)), m.size));
    let e_spec =
        markers.end.map(|m| (m.kind, sanitize_inset(m.inset.unwrap_or(to_port_radius)), m.size));
    let need = s_spec.map_or(0.0, |(_, inset, size)| inset + size)
        + e_spec.map_or(0.0, |(_, inset, size)| inset + size);
    if !need.is_finite() {
        return None;
    }
    let scale = if need > total_len { total_len / need } else { 1.0 };
    let (s_limit, e_limit) = match (s_spec, e_spec) {
        (Some((_, si, ss)), Some((_, ei, es))) => {
            let s_tip = (si * scale).clamp(0.0, total_len);
            let e_tip = (total_len - ei * scale).clamp(s_tip, total_len);
            let sum = ss + es;
            let share = if sum > 0.0 { ss / sum } else { 0.5 };
            let split = s_tip + (e_tip - s_tip) * share;
            (split, split)
        }
        _ => (total_len, 0.0),
    };
    let (start, trim_start) = resolve_end_marker(path, total_len, s_spec, scale, s_limit, true);
    let (end, trim_end) = resolve_end_marker(path, total_len, e_spec, scale, e_limit, false);
    if start.is_none() && end.is_none() {
        None
    } else {
        Some(MarkerPlan { start, end, trim_start, trim_end })
    }
}

/// Trims `trim_start` and `trim_end` world points of arc length from an open polyline so edge
/// strokes meet a marker's base (triangle) or apex (chevron) without poking past or doubling up.
pub(super) fn trim_open_polyline(
    pts: &[[f32; 2]],
    trim_start: f32,
    trim_end: f32,
    out: &mut Vec<[f32; 2]>,
) {
    out.clear();
    if pts.len() < 2 {
        return;
    }
    let ts = if trim_start.is_finite() && trim_start > 0.0 { trim_start } else { 0.0 };
    let te = if trim_end.is_finite() && trim_end > 0.0 { trim_end } else { 0.0 };
    if ts <= 0.0 && te <= 0.0 {
        out.extend_from_slice(pts);
        return;
    }
    let mut total = 0.0f64;
    for w in pts.windows(2) {
        let len = (f64::from(w[1][0]) - f64::from(w[0][0]))
            .hypot(f64::from(w[1][1]) - f64::from(w[0][1]));
        if len.is_finite() && len > 0.0 {
            total += len;
        }
    }
    let start_d = f64::from(ts);
    let end_d = total - f64::from(te);
    if !total.is_finite() || end_d <= start_d + 1e-4 {
        return;
    }
    out.reserve(pts.len());
    let mut acc = 0.0f64;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let dx = f64::from(b[0]) - f64::from(a[0]);
        let dy = f64::from(b[1]) - f64::from(a[1]);
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 0.0 {
            continue;
        }
        let seg_start = acc;
        let seg_end = acc + len;
        acc = seg_end;
        if seg_end < start_d {
            continue;
        }
        if seg_start > end_d {
            break;
        }
        if out.is_empty() {
            let t0 = ((start_d - seg_start) / len).clamp(0.0, 1.0);
            out.push([(f64::from(a[0]) + dx * t0) as f32, (f64::from(a[1]) + dy * t0) as f32]);
        }
        if seg_end >= end_d {
            let t1 = ((end_d - seg_start) / len).clamp(0.0, 1.0);
            let p1 = [(f64::from(a[0]) + dx * t1) as f32, (f64::from(a[1]) + dy * t1) as f32];
            if out.last().copied() != Some(p1) {
                out.push(p1);
            }
            break;
        }
        if out.last().copied() != Some(b) {
            out.push(b);
        }
    }
    if out.len() < 2 {
        out.clear();
    }
}

fn project_marker(
    marker: ResolvedMarker,
    world_to_screen: &impl Fn([f32; 2]) -> [f32; 2],
) -> Option<[[f32; 2]; 3]> {
    let wl = world_to_screen(marker.wing_l);
    let tip = world_to_screen(marker.tip);
    let wr = world_to_screen(marker.wing_r);
    (is_finite2(wl) && is_finite2(tip) && is_finite2(wr)).then_some([wl, tip, wr])
}

/// Paints the selection halo for a resolved marker behind its core stroke/fill.
pub(super) fn paint_marker_halo(
    buf: Shape,
    marker: ResolvedMarker,
    edge_width: f32,
    halo_color: Color,
    world_to_screen: &impl Fn([f32; 2]) -> [f32; 2],
) -> Shape {
    let Some(pts) = project_marker(marker, world_to_screen) else {
        return buf;
    };
    match marker.kind {
        EdgeMarkerKind::FilledTriangle => buf.stroke_with(pts, true, 3.0, LineCap::Round, halo_color),
        EdgeMarkerKind::Chevron => {
            buf.stroke_with(pts, false, edge_width + 3.0, LineCap::Round, halo_color)
        }
    }
}

/// Paints the solid core fill (triangle) or stroke (chevron, never dashed) for a resolved marker.
pub(super) fn paint_marker_core(
    buf: Shape,
    marker: ResolvedMarker,
    edge_width: f32,
    stroke_color: Color,
    world_to_screen: &impl Fn([f32; 2]) -> [f32; 2],
) -> Shape {
    let Some(pts) = project_marker(marker, world_to_screen) else {
        return buf;
    };
    match marker.kind {
        EdgeMarkerKind::FilledTriangle => buf.fill(pts, stroke_color),
        EdgeMarkerKind::Chevron => {
            buf.stroke_with(pts, false, edge_width, LineCap::Round, stroke_color)
        }
    }
}
