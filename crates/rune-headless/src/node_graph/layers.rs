//! Live vector [`Shape`] builders and state sync for grid, edge, and overlay layers.

use std::collections::BTreeMap;

use rune::{Color, LineCap, LineJoin, Live, LiveShape, Path, Shape, StrokeStyle};

use super::geometry::{
    build_projected_edge_points, edge_extents, fill_standard_edge_path, normalize_rect,
    opposite_side, path_extents, projected_edge_path,
};
use super::groups::compute_effective_rects_into;
use super::look::{EdgeStroke, NodeGraphLook, PortStyle};
use super::machine::NodeGraphPhase;
use super::markers::{
    EdgeMarkers, MAX_MARKER_OVERHANG_FACTOR, MarkerPlan, paint_marker_core, paint_marker_halo,
    resolve_edge_markers, trim_open_polyline,
};
use super::ports::resolve_port_radius;
use super::routing::{
    EdgeSlot, MultigraphBounds, compute_edge_slots_into, multigraph_bounds_outside_vis,
    routed_multigraph_bounds, routed_multigraph_path,
};
use super::scratch::{
    EMPTY_SLOT, EdgeScratch, NodeGraphScratch, NodeIndex, VisibleEdge,
    resolve_edge_endpoints_into, with_node_graph_scratch,
};
use super::state::NodeGraphState;
use super::types::{
    EdgeStyle, GraphEdge, GraphEdgeId, GraphNode, GridStyle, PortEndpoint, PortSide, PortSpec,
};
use super::view::PortStyleFn;

/// Builds the viewport-space repeating dot or line background grid into `buf`.
pub(crate) fn build_grid_shape(
    buf: Shape,
    grid: GridStyle,
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    if !vw.is_finite()
        || !vh.is_finite()
        || vw <= 0.0
        || vh <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
        || !origin_screen[0].is_finite()
        || !origin_screen[1].is_finite()
    {
        return buf;
    }
    match grid {
        GridStyle::None => buf,
        GridStyle::Dots { spacing } => {
            paint_dots_grid(buf, [spacing, spacing], viewport, scale, origin_screen, color)
        }
        GridStyle::DotsXy { spacing } => {
            paint_dots_grid(buf, spacing, viewport, scale, origin_screen, color)
        }
        GridStyle::Lines { spacing } => {
            paint_lines_grid(buf, [spacing, spacing], viewport, scale, origin_screen, color)
        }
        GridStyle::LinesXy { spacing } => {
            paint_lines_grid(buf, spacing, viewport, scale, origin_screen, color)
        }
    }
}

fn paint_dots_grid(
    mut buf: Shape,
    spacing: [f32; 2],
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    let step_x = adaptive_grid_step(spacing[0], scale, 10.0);
    let step_y = adaptive_grid_step(spacing[1], scale, 10.0);
    if step_x <= 0.0 || step_y <= 0.0 {
        return buf;
    }
    let dot = (1.5 * scale.sqrt()).clamp(1.25, 2.5);
    let half = dot * 0.5;
    let start_x = origin_screen[0].rem_euclid(step_x);
    let start_y = origin_screen[1].rem_euclid(step_y);
    let (Some(cols), Some(rows)) = (
        grid_axis_count(vw, start_x, step_x, 12_001),
        grid_axis_count(vh, start_y, step_y, 12_001),
    ) else {
        return buf;
    };
    if cols.saturating_mul(rows) > 12_000 {
        return buf;
    }
    for r in 0..rows {
        let y = start_y + r as f32 * step_y;
        if y > vh + dot {
            break;
        }
        for c in 0..cols {
            let x = start_x + c as f32 * step_x;
            if x > vw + dot {
                break;
            }
            buf = buf.rounded_rect([x - half, y - half, dot, dot], half, color);
        }
    }
    buf
}

fn paint_lines_grid(
    mut buf: Shape,
    spacing: [f32; 2],
    viewport: [f32; 2],
    scale: f32,
    origin_screen: [f32; 2],
    color: Color,
) -> Shape {
    let [vw, vh] = viewport;
    let step_x = adaptive_grid_step(spacing[0], scale, 12.0);
    let step_y = adaptive_grid_step(spacing[1], scale, 12.0);
    if step_x > 0.0 {
        let start_x = origin_screen[0].rem_euclid(step_x);
        if let Some(cols) = grid_axis_count(vw, start_x, step_x, 512) {
            for c in 0..cols {
                let x = start_x + c as f32 * step_x;
                if x > vw + 1.0 {
                    break;
                }
                buf = buf.line([x, 0.0], [x, vh], 1.0, LineCap::Butt, color);
            }
        }
    }
    if step_y > 0.0 {
        let start_y = origin_screen[1].rem_euclid(step_y);
        if let Some(rows) = grid_axis_count(vh, start_y, step_y, 512) {
            for r in 0..rows {
                let y = start_y + r as f32 * step_y;
                if y > vh + 1.0 {
                    break;
                }
                buf = buf.line([0.0, y], [vw, y], 1.0, LineCap::Butt, color);
            }
        }
    }
    buf
}

fn grid_axis_count(extent: f32, start: f32, step: f32, cap: usize) -> Option<usize> {
    let raw = ((extent - start) / step).ceil().max(0.0);
    if !raw.is_finite() {
        return None;
    }
    if raw >= cap as f32 {
        return Some(cap);
    }
    Some((raw as usize).saturating_add(1).min(cap))
}

fn adaptive_grid_step(spacing: f32, scale: f32, min_screen_px: f32) -> f32 {
    if !spacing.is_finite() || spacing <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return 0.0;
    }
    let mut step = spacing * scale;
    if !step.is_finite() || step <= 0.0 {
        return 0.0;
    }
    let mut guard = 0;
    while step < min_screen_px && guard < 8 {
        let next = step * 2.0;
        if !next.is_finite() || next <= step {
            return 0.0;
        }
        step = next;
        guard += 1;
    }
    if step.is_finite() && step > 0.0 { step } else { 0.0 }
}

fn resolved_dash_style(stroke: Option<&EdgeStroke>, scale: f32, scaled: &mut Vec<f32>) -> Option<StrokeStyle> {
    let dash = stroke?.dash();
    if dash.is_empty() || !scale.is_finite() || scale <= 0.0 { return None; }
    scaled.clear();
    for &len in dash {
        let v = len * scale;
        if !v.is_finite() || v <= 0.0 { return None; }
        scaled.push(v);
    }
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round).with_dash_array(scaled.as_slice());
    if !style.is_dashed() { return None; }
    let period: f32 = style.dash_array().iter().copied().sum();
    (period.is_finite() && period >= 1.0).then_some(style)
}

fn resolve_edge_paint(
    edge: &GraphEdge, stroke: Option<&EdgeStroke>, look: NodeGraphLook, scale: f32,
    selected: bool, hovered: bool,
) -> (f32, Color, Color) {
    let edge_w = stroke.and_then(EdgeStroke::width).unwrap_or(look.edge_width);
    let base_w = (edge_w * scale).clamp(1.25_f32.min(edge_w), 4.0_f32.max(edge_w * 2.0));
    let (color, width) = if selected {
        (look.edge_selected, base_w + look.edge_selected_extra)
    } else if hovered {
        (look.edge_hover, base_w + look.edge_hover_extra)
    } else {
        (edge.color.unwrap_or_else(|| look.edge_tone(edge.tone)), base_w)
    };
    let opacity = stroke.map_or(1.0, EdgeStroke::opacity);
    let stroke_color = color.alpha((color.a * opacity).clamp(0.0, 1.0));
    let halo_color = color.alpha((color.a * 0.22 * opacity).clamp(0.0, 1.0));
    (width, stroke_color, halo_color)
}

pub(super) fn compute_edge_pad(max_stroke_px: f32, safe_scale: f32, markers: EdgeMarkers) -> f64 {
    let marker_max = f64::from(markers.max_size());
    if !max_stroke_px.is_finite()
        || !safe_scale.is_finite()
        || safe_scale <= 0.0
        || !marker_max.is_finite()
        || marker_max < 0.0
    {
        return f64::INFINITY;
    }
    let stroke_pad = (f64::from(max_stroke_px) * 0.5 / f64::from(safe_scale)).max(24.0);
    stroke_pad + marker_max * f64::from(MAX_MARKER_OVERHANG_FACTOR)
}

fn padded_box_intersects_vis(
    min_x: f64, min_y: f64, max_x: f64, max_y: f64, edge_pad: f64, vis: [f32; 4],
) -> bool {
    if !edge_pad.is_finite()
        || edge_pad < 0.0
        || !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite())
        || !vis.into_iter().all(f32::is_finite)
    {
        return true;
    }
    let (vx0, vy0) = (f64::from(vis[0]), f64::from(vis[1]));
    let (vx1, vy1) = (vx0 + f64::from(vis[2]), vy0 + f64::from(vis[3]));
    min_x - edge_pad <= vx1 && max_x + edge_pad >= vx0
        && min_y - edge_pad <= vy1 && max_y + edge_pad >= vy0
}

pub(super) fn path_intersects_vis(
    path: &Path, has_markers: bool, edge_pad: f64, vis: [f32; 4],
) -> bool {
    let Some([x0, y0, x1, y1]) = path_extents(path) else { return false };
    // Disconnected multi-subpath paths let `find_triangle_base` jump across subpath gaps, so
    // marker wing span is not bounded by `MAX_MARKER_OVERHANG_FACTOR * size`; keep conservatively.
    if has_markers && path.subpaths.len() > 1 { return true; }
    padded_box_intersects_vis(f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1), edge_pad, vis)
}

#[allow(clippy::too_many_arguments)]
fn emit_stroke(
    buf: Shape, pts: Vec<[f32; 2]>, closed: bool, width: f32, cap: LineCap, color: Color,
    style: Option<StrokeStyle>,
) -> Shape {
    match style {
        Some(style) => buf.stroke_styled(pts, closed, width, style, color),
        None => buf.stroke_with(pts, closed, width, cap, color),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_single_stroke(
    mut buf: Shape, pts: Vec<[f32; 2]>, closed: bool, selected: bool, width: f32, cap: LineCap,
    halo_color: Color, stroke_color: Color, style: Option<StrokeStyle>,
) -> Shape {
    if pts.len() < 2 { return buf; }
    if selected { buf = emit_stroke(buf, pts.clone(), closed, width + 3.0, cap, halo_color, style.clone()); }
    emit_stroke(buf, pts, closed, width, cap, stroke_color, style)
}

fn paint_markers(
    mut buf: Shape, plan: Option<MarkerPlan>, halo: bool, width: f32, color: Color,
    world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
) -> Shape {
    if let Some(plan) = plan {
        for marker in [plan.start, plan.end].into_iter().flatten() {
            buf = if halo {
                paint_marker_halo(buf, marker, width, color, &world_to_screen)
            } else {
                paint_marker_core(buf, marker, width, color, &world_to_screen)
            };
        }
    }
    buf
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_world_edge(
    mut buf: Shape, world_path: &mut Path, markers: EdgeMarkers, from_port_radius: f32,
    to_port_radius: f32, selected: bool, width: f32, stroke_color: Color, halo_color: Color,
    dash_style: Option<StrokeStyle>, world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
    trim_pts: &mut Vec<[f32; 2]>, projected: &mut Vec<(Vec<[f32; 2]>, bool)>,
) -> Shape {
    let plan = resolve_edge_markers(world_path, markers, from_port_radius, to_port_radius);
    let (mut valid_count, mut single_idx) = (0usize, 0usize);
    for (idx, sub) in world_path.subpaths.iter().enumerate() {
        if sub.points.len() >= 2 {
            valid_count += 1;
            single_idx = idx;
        }
    }
    let cap = if plan.is_some_and(|p| p.has_filled_triangle()) { LineCap::Butt } else { LineCap::Round };
    let dash = dash_style.map(|s| if cap == LineCap::Round { s } else { s.with_cap(cap) });
    if valid_count == 1 {
        let mut sub = std::mem::take(&mut world_path.subpaths[single_idx]);
        let trim = !sub.closed && plan.is_some_and(|p| {
            (p.trim_start.is_finite() && p.trim_start > 0.0)
                || (p.trim_end.is_finite() && p.trim_end > 0.0)
        });
        if trim && let Some(plan) = plan {
            trim_open_polyline(&sub.points, plan.trim_start, plan.trim_end, trim_pts);
            sub.points.clear();
            sub.points.extend(trim_pts.iter().copied().map(world_to_screen));
        } else {
            for p in &mut sub.points { *p = world_to_screen(*p); }
        }
        if selected {
            if sub.points.len() >= 2 {
                buf = emit_stroke(buf, sub.points.clone(), sub.closed, width + 3.0, cap, halo_color, dash.clone());
            }
            buf = paint_markers(buf, plan, true, width, halo_color, world_to_screen);
        }
        if sub.points.len() >= 2 {
            buf = emit_stroke(buf, sub.points, sub.closed, width, cap, stroke_color, dash);
        }
    } else if valid_count > 1 {
        projected.clear();
        for mut sub in world_path.subpaths.drain(..) {
            if sub.points.len() >= 2 {
                for p in &mut sub.points { *p = world_to_screen(*p); }
                projected.push((sub.points, sub.closed));
            }
        }
        if selected {
            for (pts, closed) in projected.iter() {
                buf = emit_stroke(buf, pts.clone(), *closed, width + 3.0, cap, halo_color, dash.clone());
            }
            buf = paint_markers(buf, plan, true, width, halo_color, world_to_screen);
        }
        let last = projected.len().saturating_sub(1);
        let mut rem_dash = dash;
        for (i, (pts, closed)) in projected.drain(..).enumerate() {
            let style = if i == last { rem_dash.take() } else { rem_dash.clone() };
            buf = emit_stroke(buf, pts, closed, width, cap, stroke_color, style);
        }
    } else if selected {
        buf = paint_markers(buf, plan, true, width, halo_color, world_to_screen);
    }
    world_path.subpaths.clear();
    paint_markers(buf, plan, false, width, stroke_color, world_to_screen)
}

/// Builds all visible committed edges in viewport space into `buf`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn build_edges_shape(
    mut buf: Shape, edges: &[GraphEdge], edge_strokes: &BTreeMap<GraphEdgeId, EdgeStroke>,
    scratch: &mut EdgeScratch, bucket_counts: [usize; 3], safe_scale: f32,
    world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
) -> Shape {
    // Paint resting edges first, then hovered, then selected so highlights read cleanly.
    for (pass_idx, &count) in bucket_counts.iter().enumerate() {
        if count == 0 { continue; }
        let pass = pass_idx as u8;
        let selected = pass == 2;
        for item in &mut scratch.visible_edges {
            if item.bucket != pass { continue; }
            let stroke = if item.has_stroke { edge_strokes.get(&edges[item.edge_idx].id) } else { None };
            let dash = resolved_dash_style(stroke, safe_scale, &mut scratch.dash_scaled);
            if let Some(mut custom) = item.custom_path.take() {
                buf = paint_world_edge(buf, &mut custom, item.markers, item.from_port_radius, item.to_port_radius, selected, item.width, item.stroke_color, item.halo_color, dash, world_to_screen, &mut scratch.trim_pts, &mut scratch.projected);
            } else if !item.markers.is_empty() {
                fill_standard_edge_path(&mut scratch.path, item.style, item.from_world, item.from_side, item.to_world, item.to_side, |p: [f32; 2]| p);
                buf = paint_world_edge(buf, &mut scratch.path, item.markers, item.from_port_radius, item.to_port_radius, selected, item.width, item.stroke_color, item.halo_color, dash, world_to_screen, &mut scratch.trim_pts, &mut scratch.projected);
            } else {
                let pts = build_projected_edge_points(&mut scratch.path, item.style, item.from_world, item.from_side, item.to_world, item.to_side, world_to_screen);
                buf = emit_single_stroke(buf, pts, false, selected, item.width, LineCap::Round, item.halo_color, item.stroke_color, dash);
            }
        }
    }
    buf
}

/// Transient interactive overlay data painted above nodes (draft connection wire, marquee box,
/// or live group drop-target highlight).
pub(crate) enum OverlayPreview {
    None,
    DraftWire {
        from_world: [f32; 2],
        from_side: PortSide,
        to_world: [f32; 2],
        to_side: PortSide,
        valid: bool,
        snapped: bool,
    },
    Marquee {
        world_rect: [f32; 4],
    },
    DropTarget {
        world_rect: [f32; 4],
    },
}

/// Builds the transient overlay vector layer in viewport space into `buf`.
#[inline]
pub(crate) fn build_overlay_shape(
    buf: Shape,
    preview: OverlayPreview,
    scale: f32,
    world_to_screen: impl Fn([f32; 2]) -> [f32; 2],
    look: NodeGraphLook,
) -> Shape {
    build_overlay_shape_inner(buf, preview, scale, &world_to_screen, look)
}

#[inline(never)]
fn build_overlay_shape_inner(
    mut buf: Shape,
    preview: OverlayPreview,
    scale: f32,
    world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
    look: NodeGraphLook,
) -> Shape {
    match preview {
        OverlayPreview::None => buf,
        OverlayPreview::DraftWire {
            from_world,
            from_side,
            to_world,
            to_side,
            valid,
            snapped,
        } => {
            let color = if snapped {
                if valid { look.success } else { look.danger }
            } else {
                look.accent
            };
            let draft_w = look.edge_width + 0.25;
            let width =
                (draft_w * scale).clamp(1.5_f32.min(draft_w), 4.0_f32.max(draft_w * 2.0));
            let mut path = projected_edge_path(EdgeStyle::Bezier, from_world, from_side, to_world, to_side, world_to_screen);
            let to_s = world_to_screen(to_world);
            if let Some(sub) = path.subpaths.pop() {
                buf = emit_single_stroke(buf, sub.points, sub.closed, true, width, LineCap::Round, color.alpha(0.22), color, None);
            }
            let pr = look.port_radius;
            let r = ((pr + if snapped { 3.5 } else { 1.0 }) * scale)
                .clamp(4.0_f32.min(pr), 12.0_f32.max(pr * 2.4));
            buf = buf.rounded_rect(
                [to_s[0] - r, to_s[1] - r, r * 2.0, r * 2.0],
                r,
                color.alpha(0.35),
            );
            let inner = (r * 0.55).max(2.0);
            buf.rounded_rect(
                [to_s[0] - inner, to_s[1] - inner, inner * 2.0, inner * 2.0],
                inner,
                color,
            )
        }
        OverlayPreview::Marquee { world_rect } => {
            let tl = world_to_screen([world_rect[0], world_rect[1]]);
            let br = world_to_screen([
                world_rect[0] + world_rect[2],
                world_rect[1] + world_rect[3],
            ]);
            let rect = normalize_rect(tl, br);
            if rect[2] < 0.5 && rect[3] < 0.5 {
                return buf;
            }
            buf = buf.rounded_rect(rect, 3.0, look.marquee_fill);
            let [x, y, w, h] = rect;
            buf.stroke_with(
                vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
                true,
                1.25,
                LineCap::Butt,
                look.marquee_border,
            )
        }
        OverlayPreview::DropTarget { world_rect } => {
            let tl = world_to_screen([world_rect[0], world_rect[1]]);
            let br = world_to_screen([
                world_rect[0] + world_rect[2],
                world_rect[1] + world_rect[3],
            ]);
            let rect = normalize_rect(tl, br);
            if rect[2] < 0.5 && rect[3] < 0.5 {
                return buf;
            }
            buf = buf.rounded_rect(rect, 6.0, look.marquee_fill);
            let [x, y, w, h] = rect;
            buf.stroke_with(
                vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
                true,
                2.0,
                LineCap::Round,
                look.marquee_border,
            )
        }
    }
}

fn resolved_marker_port_radius(
    state: &NodeGraphState,
    node_idx: usize,
    endpoint: &PortEndpoint,
    port_style_for: Option<&dyn Fn(&GraphNode, &PortSpec) -> PortStyle>,
    look: NodeGraphLook,
) -> f32 {
    resolve_port_radius(
        state.port_style(endpoint),
        || {
            let f = port_style_for?;
            let node = &state.nodes[node_idx];
            let port = node.find_port(&endpoint.port)?;
            Some(f(node, port))
        },
        look,
    )
}

fn overlay_needs_rects(phase: &NodeGraphPhase) -> bool {
    matches!(
        phase,
        NodeGraphPhase::Connecting { .. }
            | NodeGraphPhase::DraggingNodes { moved: true, drop_target: Some(_), .. }
    )
}

impl NodeGraphState {
    pub(crate) fn drag_live_offset(&self) -> &Live<[f32; 2]> {
        &self.drag_live_offset
    }

    pub(crate) fn grid_shape(&self) -> &LiveShape {
        &self.grid_shape
    }

    pub(crate) fn edges_shape(&self) -> &LiveShape {
        &self.edges_shape
    }

    pub(crate) fn overlay_shape(&self) -> &LiveShape {
        &self.overlay_shape
    }

    pub(crate) fn set_cached_port_style_for(&self, resolver: Option<PortStyleFn>) {
        *self.cached_port_style_for.borrow_mut() = resolver;
    }

    pub(crate) fn set_cached_show_ports(&self, show: bool) {
        self.cached_show_ports.set(show);
    }

    pub(crate) fn prepare_build(&self, look: NodeGraphLook, grid: GridStyle, overscan: f32) {
        self.cached_look.set(look.sanitized());
        self.cached_grid.set(grid);
        self.cached_overscan.set(if overscan.is_finite() { overscan.max(0.0) } else { 0.0 });
        self.sync_live_shapes();
    }

    /// Rebuilds the cached live vector layers (`grid`, `edges`, `overlay`) from the current state.
    pub fn sync_live_shapes(&self) {
        self.sync_grid_shape();
        if self.edges.is_empty() && !overlay_needs_rects(&self.phase) {
            self.edges_shape.update(|buf| buf);
            self.sync_overlay_shape_with_layout(None);
            return;
        }
        with_node_graph_scratch(|scratch| {
            compute_effective_rects_into(&self.nodes, &self.group_layouts, &self.phase, scratch);
            if self.edges.is_empty() {
                self.edges_shape.update(|buf| buf);
            } else {
                self.sync_edges_shape_with_scratch(scratch);
            }
            self.sync_overlay_shape_with_layout(Some((&scratch.layout.rects, &scratch.index)));
        });
    }

    pub(super) fn sync_grid_shape(&self) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let origin_s = geom.world_to_screen(scale, pan, [0.0, 0.0]);
        let grid = self.cached_grid.get();
        let color = self.cached_look.get().grid;
        self.grid_shape.update(|buf| {
            build_grid_shape(buf, grid, geom.viewport, scale, origin_s, color)
        });
    }

    pub(super) fn sync_edges_shape(&self) {
        if self.edges.is_empty() {
            self.edges_shape.update(|buf| buf);
            return;
        }
        with_node_graph_scratch(|scratch| {
            compute_effective_rects_into(&self.nodes, &self.group_layouts, &self.phase, scratch);
            self.sync_edges_shape_with_scratch(scratch);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_visible_edge_path(
        &self, edge: &GraphEdge, custom: Option<Path>, slot: Option<EdgeSlot>, from_w: [f32; 2],
        from_side: PortSide, from_rect: [f32; 4], to_w: [f32; 2], to_side: PortSide,
        to_rect: [f32; 4], has_markers: bool, edge_pad: f64, vis: [f32; 4],
    ) -> Option<Option<Path>> {
        if let Some(custom) = custom {
            return path_intersects_vis(&custom, has_markers, edge_pad, vis).then_some(Some(custom));
        }
        if let Some(slot) = slot {
            match routed_multigraph_bounds(
                self.edge_routing, edge, slot, from_w, from_side, from_rect, to_w, to_side, to_rect,
            ) {
                MultigraphBounds::Conservative(raw)
                    if multigraph_bounds_outside_vis(raw, edge_pad, vis) => return None,
                MultigraphBounds::Conservative(_) | MultigraphBounds::Unknown => {
                    if let Some(routed) = routed_multigraph_path(
                        self.edge_routing, edge, slot, from_w, from_side, from_rect,
                        to_w, to_side, to_rect,
                    ) {
                        return path_intersects_vis(&routed, has_markers, edge_pad, vis)
                            .then_some(Some(routed));
                    }
                }
                MultigraphBounds::Standard => {}
            }
        }
        let [min_x, min_y, max_x, max_y] = edge_extents(edge.style, from_w, from_side, to_w, to_side);
        padded_box_intersects_vis(
            f64::from(min_x), f64::from(min_y), f64::from(max_x), f64::from(max_y), edge_pad, vis,
        )
        .then_some(None)
    }

    fn sync_edges_shape_with_scratch(&self, scratch: &mut NodeGraphScratch) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let vis = self.visible_world_rect(geom.viewport, self.cached_overscan.get());
        let look = self.cached_look.get();
        let rects = scratch.layout.rects.as_slice();
        let index = &scratch.index;
        let edge_scratch = &mut scratch.edge;
        let is_multigraph = self.edge_routing.is_multigraph();
        if is_multigraph {
            resolve_edge_endpoints_into(&self.edges, &self.nodes, index, &mut edge_scratch.endpoints);
            compute_edge_slots_into(
                &edge_scratch.endpoints, &mut edge_scratch.slot_keys, &mut edge_scratch.slots,
            );
        }
        edge_scratch.visible_edges.clear();
        let mut bucket_counts = [0usize; 3];
        let show_ports = self.cached_show_ports.get();
        let port_style_for = self.cached_port_style_for.borrow().clone();
        let port_style_for = port_style_for.as_deref();
        for (i, edge) in self.edges.iter().enumerate() {
            let (from_idx, to_idx, slot) = if is_multigraph {
                let (u, v) = edge_scratch.endpoints[i];
                if u == EMPTY_SLOT || v == EMPTY_SLOT { continue; }
                (u, v, Some(edge_scratch.slots[i]))
            } else {
                let Some(u) = index.get(&self.nodes, &edge.from.node) else { continue };
                let Some(v) = index.get(&self.nodes, &edge.to.node) else { continue };
                (u, v, None)
            };
            let Some((from_world, from_side)) = self.port_world_pos_at_idx(rects, from_idx, &edge.from.port) else { continue };
            let Some((to_world, to_side)) = self.port_world_pos_at_idx(rects, to_idx, &edge.to.port) else { continue };
            // Evaluate user callbacks in edge order before culling so `edge_router` and
            // `port_style_for` (which may hold interior-mutable state) match unculled invocation.
            let custom = self.custom_edge_path(edge, from_world, from_side, to_world, to_side);
            let markers = self.resolved_edge_markers(&edge.id);
            let from_port_radius = if !show_ports { 0.0 } else if markers.start().is_some_and(|m| m.inset().is_none()) {
                resolved_marker_port_radius(self, from_idx, &edge.from, port_style_for, look)
            } else { look.port_radius };
            let to_port_radius = if !show_ports { 0.0 } else if markers.end().is_some_and(|m| m.inset().is_none()) {
                resolved_marker_port_radius(self, to_idx, &edge.to, port_style_for, look)
            } else { look.port_radius };
            let selected = !self.selected_edges.is_empty() && self.selected_edges.contains(&edge.id);
            let hovered = self.hovered_edge.as_ref() == Some(&edge.id);
            let stroke = self.edge_strokes.get(&edge.id);
            let (width, stroke_color, halo_color) = resolve_edge_paint(edge, stroke, look, scale, selected, hovered);
            let max_stroke_px = if selected { width + 3.0 } else { width };
            let edge_pad = compute_edge_pad(max_stroke_px, safe_scale, markers);
            let Some(custom_path) = self.resolve_visible_edge_path(
                edge, custom, slot, from_world, from_side, rects[from_idx], to_world, to_side,
                rects[to_idx], !markers.is_empty(), edge_pad, vis,
            ) else { continue };
            let bucket = if selected { 2 } else if hovered { 1 } else { 0 };
            bucket_counts[usize::from(bucket)] += 1;
            edge_scratch.visible_edges.push(VisibleEdge {
                edge_idx: i, style: edge.style, has_stroke: stroke.is_some(), markers,
                from_port_radius, to_port_radius, from_world, from_side, to_world, to_side,
                custom_path, width, stroke_color, halo_color, bucket,
            });
        }
        let world_to_screen = |p: [f32; 2]| geom.world_to_screen(scale, pan, p);
        self.edges_shape.update(|buf| {
            build_edges_shape(
                buf, &self.edges, &self.edge_strokes, edge_scratch, bucket_counts, safe_scale,
                &world_to_screen,
            )
        });
        edge_scratch.visible_edges.clear();
    }

    pub(super) fn sync_overlay_shape(&self) {
        if !overlay_needs_rects(&self.phase) {
            self.sync_overlay_shape_with_layout(None);
            return;
        }
        with_node_graph_scratch(|scratch| {
            compute_effective_rects_into(&self.nodes, &self.group_layouts, &self.phase, scratch);
            self.sync_overlay_shape_with_layout(Some((&scratch.layout.rects, &scratch.index)));
        });
    }

    fn sync_overlay_shape_with_layout(&self, layout: Option<(&[[f32; 4]], &NodeIndex)>) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let look = self.cached_look.get();
        let preview = match (&self.phase, layout) {
            (
                NodeGraphPhase::Connecting { from, cursor_world, target, valid },
                Some((rects, index)),
            ) => {
                if let Some((from_world, from_side)) =
                    self.port_world_pos_with_index(index, rects, from)
                {
                    if let Some(target_ep) = target
                        && let Some((to_world, to_side)) =
                            self.port_world_pos_with_index(index, rects, target_ep)
                    {
                        OverlayPreview::DraftWire {
                            from_world,
                            from_side,
                            to_world,
                            to_side,
                            valid: *valid,
                            snapped: true,
                        }
                    } else {
                        OverlayPreview::DraftWire {
                            from_world,
                            from_side,
                            to_world: *cursor_world,
                            to_side: opposite_side(from_side),
                            valid: false,
                            snapped: false,
                        }
                    }
                } else {
                    OverlayPreview::None
                }
            }
            (NodeGraphPhase::Marquee { start_world, current_world, .. }, _) => {
                OverlayPreview::Marquee {
                    world_rect: normalize_rect(*start_world, *current_world),
                }
            }
            (
                NodeGraphPhase::DraggingNodes { moved: true, drop_target: Some(gid), .. },
                Some((rects, index)),
            ) => {
                if let Some(world_rect) = index.get(&self.nodes, gid).and_then(|idx| rects.get(idx).copied()) {
                    OverlayPreview::DropTarget { world_rect }
                } else {
                    OverlayPreview::None
                }
            }
            _ => OverlayPreview::None,
        };
        self.overlay_shape.update(|buf| {
            build_overlay_shape(
                buf,
                preview,
                scale,
                |p| geom.world_to_screen(scale, pan, p),
                look,
            )
        });
    }
}