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

fn build_marker(
    path: &Path,
    kind: EdgeMarkerKind,
    tip_d: f32,
    base_d: f32,
    size: f32,
    tangent_sign: f32,
) -> Option<ResolvedMarker> {
    if !size.is_finite() || size < MIN_SCALED_MARKER_SIZE {
        return None;
    }
    let tip_sample = path.sample_at(tip_d)?;
    let base_sample = path.sample_at(base_d)?;
    let tip = tip_sample.point;
    let base = base_sample.point;
    if !is_finite2(tip) || !is_finite2(base) {
        return None;
    }
    let dir = normalize2([tip[0] - base[0], tip[1] - base[1]]).or_else(|| {
        normalize2([tip_sample.tangent[0] * tangent_sign, tip_sample.tangent[1] * tangent_sign])
    })?;
    let base_center = [tip[0] - dir[0] * size, tip[1] - dir[1] * size];
    let half_w = size * MARKER_HALF_WIDTH_RATIO;
    let perp = [-dir[1], dir[0]];
    let wing_l = [base_center[0] + perp[0] * half_w, base_center[1] + perp[1] * half_w];
    let wing_r = [base_center[0] - perp[0] * half_w, base_center[1] - perp[1] * half_w];
    (is_finite2(wing_l) && is_finite2(wing_r))
        .then_some(ResolvedMarker { kind, wing_l, tip, wing_r })
}

fn resolve_end_marker(
    path: &Path,
    total_len: f32,
    spec: Option<(EdgeMarkerKind, f32, f32)>,
    scale: f32,
    at_start: bool,
) -> (Option<ResolvedMarker>, f32) {
    let Some((kind, raw_inset, raw_size)) = spec else {
        return (None, 0.0);
    };
    let inset = raw_inset * scale;
    let size = raw_size * scale;
    let (tip_d, base_d, tangent_sign) = if at_start {
        (inset.clamp(0.0, total_len), (inset + size).clamp(0.0, total_len), -1.0)
    } else {
        (
            (total_len - inset).clamp(0.0, total_len),
            (total_len - inset - size).clamp(0.0, total_len),
            1.0,
        )
    };
    match build_marker(path, kind, tip_d, base_d, size, tangent_sign) {
        Some(marker) => {
            let trim = match kind {
                EdgeMarkerKind::FilledTriangle => inset + size,
                EdgeMarkerKind::Chevron => inset,
            };
            (Some(marker), trim)
        }
        None => (None, 0.0),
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
    let (start, trim_start) = resolve_end_marker(path, total_len, s_spec, scale, true);
    let (end, trim_end) = resolve_end_marker(path, total_len, e_spec, scale, false);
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
) -> Vec<[f32; 2]> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let ts = if trim_start.is_finite() && trim_start > 0.0 { trim_start } else { 0.0 };
    let te = if trim_end.is_finite() && trim_end > 0.0 { trim_end } else { 0.0 };
    if ts <= 0.0 && te <= 0.0 {
        return pts.to_vec();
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
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pts.len());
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
    out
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
