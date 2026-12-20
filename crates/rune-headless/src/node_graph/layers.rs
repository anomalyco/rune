//! Live vector [`Shape`] builders and state sync for grid, edge, and overlay layers.

use std::collections::HashMap;

use rune::{Color, LineCap, LineJoin, Live, LiveShape, Path, Shape, StrokeStyle};

use super::geometry::{
    edge_bounds, edge_path, extract_path_subpaths, normalize_rect, opposite_side,
    projected_edge_path, rects_intersect,
};
use super::groups::compute_effective_rects_with_index;
use super::look::{EdgeStroke, NodeGraphLook, PortStyle};
use super::machine::NodeGraphPhase;
use super::markers::{
    EdgeMarkers, paint_marker_core, paint_marker_halo, resolve_edge_markers, trim_open_polyline,
};
use super::ports::resolve_port_radius;
use super::routing::compute_edge_slots;
use super::state::NodeGraphState;
use super::types::{
    EdgeStyle, GraphEdge, GraphNode, GraphNodeId, GridStyle, PortEndpoint, PortSide, PortSpec,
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

/// Resolved endpoint anchors (and optional routed world-space path) for rendering an edge.
pub(crate) struct ResolvedEdge<'a> {
    pub edge: &'a GraphEdge,
    pub stroke: Option<&'a EdgeStroke>,
    pub markers: EdgeMarkers,
    pub from_port_radius: f32,
    pub to_port_radius: f32,
    pub from_world: [f32; 2],
    pub from_side: PortSide,
    pub to_world: [f32; 2],
    pub to_side: PortSide,
    pub custom_path: Option<Path>,
    pub selected: bool,
    pub hovered: bool,
}

fn resolved_dash_style(stroke: Option<&EdgeStroke>, scale: f32) -> Option<StrokeStyle> {
    let dash = stroke?.dash();
    if dash.is_empty() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let mut scaled = Vec::with_capacity(dash.len());
    for &len in dash {
        let v = len * scale;
        if !v.is_finite() || v <= 0.0 {
            return None;
        }
        scaled.push(v);
    }
    let style = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_dash_array(&scaled);
    if !style.is_dashed() {
        return None;
    }
    let period: f32 = style.dash_array().iter().copied().sum();
    (period.is_finite() && period >= 1.0).then_some(style)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_world_edge(
    mut buf: Shape,
    world_path: &Path,
    item: &ResolvedEdge<'_>,
    width: f32,
    stroke_color: Color,
    halo_color: Color,
    dash_style: Option<&StrokeStyle>,
    world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
) -> Shape {
    let plan = resolve_edge_markers(
        world_path,
        item.markers,
        item.from_port_radius,
        item.to_port_radius,
    );
    let mut subpaths = extract_path_subpaths(world_path);
    if let Some(plan) = &plan
        && subpaths.len() == 1
        && !subpaths[0].1
    {
        subpaths[0].0 = trim_open_polyline(&subpaths[0].0, plan.trim_start, plan.trim_end);
    }
    let stroke_cap = if plan.is_some_and(|p| p.has_filled_triangle()) {
        LineCap::Butt
    } else {
        LineCap::Round
    };
    let effective_dash = dash_style.map(|s| {
        if stroke_cap == LineCap::Round { s.clone() } else { s.clone().with_cap(stroke_cap) }
    });
    let projected: Vec<(Vec<[f32; 2]>, bool)> = subpaths
        .into_iter()
        .filter(|(pts, _)| pts.len() >= 2)
        .map(|(pts, closed)| (pts.into_iter().map(world_to_screen).collect(), closed))
        .collect();
    if item.selected {
        for (pts, closed) in &projected {
            buf = if let Some(style) = &effective_dash {
                buf.stroke_styled(pts.clone(), *closed, width + 3.0, style.clone(), halo_color)
            } else {
                buf.stroke_with(pts.clone(), *closed, width + 3.0, stroke_cap, halo_color)
            };
        }
        if let Some(plan) = plan {
            for marker in [plan.start, plan.end].into_iter().flatten() {
                buf = paint_marker_halo(buf, marker, width, halo_color, &world_to_screen);
            }
        }
    }
    for (pts, closed) in projected {
        buf = if let Some(style) = &effective_dash {
            buf.stroke_styled(pts, closed, width, style.clone(), stroke_color)
        } else {
            buf.stroke_with(pts, closed, width, stroke_cap, stroke_color)
        };
    }
    if let Some(plan) = plan {
        for marker in [plan.start, plan.end].into_iter().flatten() {
            buf = paint_marker_core(buf, marker, width, stroke_color, &world_to_screen);
        }
    }
    buf
}

/// Builds all visible committed edges in viewport space into `buf`.
#[inline]
pub(crate) fn build_edges_shape<'a>(
    buf: Shape,
    edges: &[ResolvedEdge<'a>],
    visible_world: [f32; 4],
    scale: f32,
    world_to_screen: impl Fn([f32; 2]) -> [f32; 2],
    look: NodeGraphLook,
) -> Shape {
    build_edges_shape_inner(buf, edges, visible_world, scale, &world_to_screen, look)
}

#[inline(never)]
fn build_edges_shape_inner(
    mut buf: Shape,
    edges: &[ResolvedEdge<'_>],
    visible_world: [f32; 4],
    scale: f32,
    world_to_screen: &dyn Fn([f32; 2]) -> [f32; 2],
    look: NodeGraphLook,
) -> Shape {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Paint resting edges first, then hovered, then selected so highlights read cleanly.
    for pass in 0..3u8 {
        for item in edges {
            let bucket = if item.selected {
                2
            } else if item.hovered {
                1
            } else {
                0
            };
            if bucket != pass {
                continue;
            }
            let edge_w = item.stroke.and_then(EdgeStroke::width).unwrap_or(look.edge_width);
            let base_w = (edge_w * scale).clamp(1.25_f32.min(edge_w), 4.0_f32.max(edge_w * 2.0));
            let (color, width) = if item.selected {
                (look.edge_selected, base_w + look.edge_selected_extra)
            } else if item.hovered {
                (look.edge_hover, base_w + look.edge_hover_extra)
            } else {
                let c = item.edge.color.unwrap_or_else(|| look.edge_tone(item.edge.tone));
                (c, base_w)
            };
            let opacity = item.stroke.map_or(1.0, EdgeStroke::opacity);
            let stroke_color = color.alpha((color.a * opacity).clamp(0.0, 1.0));
            let halo_color = color.alpha((color.a * 0.22 * opacity).clamp(0.0, 1.0));
            let dash_style = resolved_dash_style(item.stroke, safe_scale);
            let max_stroke_px = if item.selected { width + 3.0 } else { width };
            let edge_pad = 24.0_f32.max(max_stroke_px * 0.5 / safe_scale) + item.markers.max_size();
            if let Some(custom) = &item.custom_path {
                let Some(raw) = custom.bounds() else {
                    continue;
                };
                let bounds = [
                    raw[0] - edge_pad,
                    raw[1] - edge_pad,
                    raw[2] + edge_pad * 2.0,
                    raw[3] + edge_pad * 2.0,
                ];
                if !rects_intersect(bounds, visible_world) {
                    continue;
                }
                buf = paint_world_edge(
                    buf,
                    custom,
                    item,
                    width,
                    stroke_color,
                    halo_color,
                    dash_style.as_ref(),
                    world_to_screen,
                );
            } else {
                let bounds = edge_bounds(
                    item.edge.style,
                    item.from_world,
                    item.from_side,
                    item.to_world,
                    item.to_side,
                    edge_pad,
                );
                if !rects_intersect(bounds, visible_world) {
                    continue;
                }
                if !item.markers.is_empty() {
                    let world_path = edge_path(
                        item.edge.style,
                        item.from_world,
                        item.from_side,
                        item.to_world,
                        item.to_side,
                    );
                    buf = paint_world_edge(
                        buf,
                        &world_path,
                        item,
                        width,
                        stroke_color,
                        halo_color,
                        dash_style.as_ref(),
                        world_to_screen,
                    );
                } else {
                    let path = projected_edge_path(
                        item.edge.style,
                        item.from_world,
                        item.from_side,
                        item.to_world,
                        item.to_side,
                        world_to_screen,
                    );
                    if let Some(style) = &dash_style {
                        if item.selected {
                            buf = buf.stroke_path_styled(&path, width + 3.0, style, halo_color);
                        }
                        buf = buf.stroke_path_styled(&path, width, style, stroke_color);
                    } else {
                        if item.selected {
                            buf = buf.stroke_path(&path, width + 3.0, LineCap::Round, halo_color);
                        }
                        buf = buf.stroke_path(&path, width, LineCap::Round, stroke_color);
                    }
                }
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
            let path = projected_edge_path(
                EdgeStyle::Bezier,
                from_world,
                from_side,
                to_world,
                to_side,
                world_to_screen,
            );
            let to_s = world_to_screen(to_world);
            buf = buf.stroke_path(&path, width + 3.0, LineCap::Round, color.alpha(0.22));
            buf = buf.stroke_path(&path, width, LineCap::Round, color);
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

    pub(crate) fn prepare_build(&self, look: NodeGraphLook, grid: GridStyle, overscan: f32) {
        self.cached_look.set(look.sanitized());
        self.cached_grid.set(grid);
        self.cached_overscan.set(if overscan.is_finite() { overscan.max(0.0) } else { 0.0 });
        self.sync_live_shapes();
    }

    /// Rebuilds the cached live vector layers (`grid`, `edges`, `overlay`) from the current state.
    pub fn sync_live_shapes(&self) {
        self.sync_grid_shape();
        let needs_layout = !self.edges.is_empty() || overlay_needs_rects(&self.phase);
        let shared = needs_layout.then(|| {
            compute_effective_rects_with_index(&self.nodes, &self.group_layouts, &self.phase)
        });
        let layout = shared.as_ref().map(|(rects, index)| (rects.as_slice(), index));
        self.sync_edges_shape_with_layout(layout);
        self.sync_overlay_shape_with_layout(layout);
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
        let shared = (!self.edges.is_empty()).then(|| {
            compute_effective_rects_with_index(&self.nodes, &self.group_layouts, &self.phase)
        });
        self.sync_edges_shape_with_layout(
            shared.as_ref().map(|(rects, index)| (rects.as_slice(), index)),
        );
    }

    fn sync_edges_shape_with_layout(
        &self,
        layout: Option<(&[[f32; 4]], &HashMap<&GraphNodeId, usize>)>,
    ) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let vis = self.visible_world_rect(geom.viewport, self.cached_overscan.get());
        let look = self.cached_look.get();
        let resolved: Vec<ResolvedEdge<'_>> = if let Some((rects, index)) = layout
            && !self.edges.is_empty()
        {
            let slots = self.edge_routing.is_multigraph().then(|| compute_edge_slots(&self.edges));
            let port_style_for = self.cached_port_style_for.borrow().clone();
            let port_style_for = port_style_for.as_deref();
            self.edges
                .iter()
                .enumerate()
                .filter_map(|(i, edge)| {
                    let &from_idx = index.get(&edge.from.node)?;
                    let &to_idx = index.get(&edge.to.node)?;
                    let (from_world, from_side) =
                        self.port_world_pos_with_rects(index, rects, &edge.from)?;
                    let (to_world, to_side) =
                        self.port_world_pos_with_rects(index, rects, &edge.to)?;
                    let slot = slots.as_ref().map(|s| s[i]);
                    let custom_path = self.routed_edge_path_with_slot(
                        edge,
                        from_world,
                        from_side,
                        rects[from_idx],
                        to_world,
                        to_side,
                        rects[to_idx],
                        slot,
                    );
                    let markers = self.resolved_edge_markers(&edge.id);
                    let from_port_radius = if markers.start().is_some_and(|m| m.inset().is_none()) {
                        resolved_marker_port_radius(
                            self,
                            from_idx,
                            &edge.from,
                            port_style_for,
                            look,
                        )
                    } else {
                        look.port_radius
                    };
                    let to_port_radius = if markers.end().is_some_and(|m| m.inset().is_none()) {
                        resolved_marker_port_radius(self, to_idx, &edge.to, port_style_for, look)
                    } else {
                        look.port_radius
                    };
                    Some(ResolvedEdge {
                        edge,
                        stroke: self.edge_strokes.get(&edge.id),
                        markers,
                        from_port_radius,
                        to_port_radius,
                        from_world,
                        from_side,
                        to_world,
                        to_side,
                        custom_path,
                        selected: self.selected_edges.contains(&edge.id),
                        hovered: self.hovered_edge.as_ref() == Some(&edge.id),
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        self.edges_shape.update(|buf| {
            build_edges_shape(
                buf,
                &resolved,
                vis,
                scale,
                |p| geom.world_to_screen(scale, pan, p),
                look,
            )
        });
    }

    pub(super) fn sync_overlay_shape(&self) {
        let shared = overlay_needs_rects(&self.phase).then(|| {
            compute_effective_rects_with_index(&self.nodes, &self.group_layouts, &self.phase)
        });
        self.sync_overlay_shape_with_layout(
            shared.as_ref().map(|(rects, index)| (rects.as_slice(), index)),
        );
    }

    fn sync_overlay_shape_with_layout(
        &self,
        layout: Option<(&[[f32; 4]], &HashMap<&GraphNodeId, usize>)>,
    ) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let look = self.cached_look.get();
        let preview = match (&self.phase, layout) {
            (
                NodeGraphPhase::Connecting { from, cursor_world, target, valid },
                Some((rects, index)),
            ) => {
                if let Some((from_world, from_side)) =
                    self.port_world_pos_with_rects(index, rects, from)
                {
                    if let Some(target_ep) = target
                        && let Some((to_world, to_side)) =
                            self.port_world_pos_with_rects(index, rects, target_ep)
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
                if let Some(world_rect) = index.get(gid).and_then(|&idx| rects.get(idx).copied()) {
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