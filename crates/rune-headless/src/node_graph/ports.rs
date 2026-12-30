//! Headless node wrapper, fallback node/group bodies, and interactive typed port handles.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    BoolHandler, Cursor, Drag, DragHandler, El, Key, KeyHandler, LineCap, LiveRegion, Path, Phase,
    Shape, StateAccess, Tx, canvas, el, text,
};

use super::geometry::port_local_anchor_for_size;
use super::labels::NodeGraphLabel;
use super::look::{NodeGraphLook, PortRenderCtx, PortShape, PortStyle};
use super::machine::{NodeGraphEvent, NodeGraphPhase};
use super::navigation::KeyTarget;
use super::state::NodeGraphState;
use super::types::{
    GraphNode, GraphNodeId, GraphPortId, MarqueeAction, NodeGraphChange, NodeRenderCtx,
    PortDirection,
    PortEndpoint, PortSide, PortSpec,
};
use super::view::SharedCtx;
use crate::zoom_pan::DRAG_THRESHOLD;

/// Element key assigned to a mounted node wrapper inside a [`NodeGraph`](super::NodeGraph).
pub fn node_el_key(graph_key: &str, node_id: &GraphNodeId) -> String {
    [graph_key, ":node:", node_id.as_str()].concat()
}

/// Element key assigned to a mounted port handle inside a [`NodeGraph`](super::NodeGraph).
pub fn port_el_key(graph_key: &str, node_id: &GraphNodeId, port_id: &GraphPortId) -> String {
    [graph_key, ":port:", node_id.as_str(), ":", port_id.as_str()].concat()
}

/// Resolves a port's visual radius using precedence:
/// `state_style` -> `builder_style` -> `look.port_radius`.
pub(super) fn resolve_port_radius(
    state_style: Option<PortStyle>,
    builder_style: impl FnOnce() -> Option<PortStyle>,
    look: NodeGraphLook,
) -> f32 {
    state_style
        .and_then(|s| s.radius())
        .or_else(|| builder_style().and_then(|s| s.radius()))
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(look.port_radius)
}

/// Resolves per-port `(shape, radius, hit_size)` using precedence:
/// `state.port_style` -> builder `port_style_for` -> builder `port_shape` / `NodeGraphLook`.
pub(super) fn resolve_port_metrics(
    state: &NodeGraphState,
    node: &GraphNode,
    port: &PortSpec,
    port_style_for: Option<&dyn Fn(&GraphNode, &PortSpec) -> PortStyle>,
    default_port_shape: PortShape,
    look: NodeGraphLook,
) -> (PortShape, f32, f32) {
    let endpoint = PortEndpoint { node: node.id.clone(), port: port.id.clone() };
    let state_style = state.port_style(&endpoint);
    let builder_style = port_style_for.map(|f| f(node, port));

    let shape = state_style
        .and_then(|s| s.shape())
        .or_else(|| builder_style.and_then(|s| s.shape()))
        .unwrap_or(default_port_shape);
    let radius = resolve_port_radius(state_style, || builder_style, look);
    let hit_size = state_style
        .and_then(|s| s.hit_size())
        .or_else(|| builder_style.and_then(|s| s.hit_size()))
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(look.port_hit_size);

    (shape, radius, hit_size)
}

/// Unit signal-flow direction for a port: outward along `side` for outputs, inward for inputs.
pub(crate) fn port_flow_direction(side: PortSide, direction: PortDirection) -> [f32; 2] {
    let [nx, ny] = side.outward_normal();
    match direction {
        PortDirection::Output => [nx, ny],
        PortDirection::Input => [-nx, -ny],
    }
}

/// Polygon vertices in `[0, size] x [0, size]` for vector built-in port shapes (`Diamond` /
/// `Triangle`); returns `None` for box-based shapes (`Circle` / `Square`).
pub(crate) fn port_shape_polygon(
    shape: PortShape,
    size: f32,
    side: PortSide,
    direction: PortDirection,
) -> Option<Vec<[f32; 2]>> {
    let c = size * 0.5;
    let r = (c - 0.75).max(0.5);
    match shape {
        PortShape::Circle | PortShape::Square => None,
        PortShape::Diamond => Some(vec![[c, c - r], [c + r, c], [c, c + r], [c - r, c]]),
        PortShape::Triangle => {
            let [dx, dy] = port_flow_direction(side, direction);
            let [px, py] = [-dy, dx];
            let apex = [c + dx * r, c + dy * r];
            let back_x = c - dx * (r * 0.75);
            let back_y = c - dy * (r * 0.75);
            let wing = r * 0.85;
            let b1 = [back_x + px * wing, back_y + py * wing];
            let b2 = [back_x - px * wing, back_y - py * wing];
            Some(vec![apex, b1, b2])
        }
    }
}

/// Built-in decorative port handle visual painted from [`PortRenderCtx`] and [`NodeGraphLook`].
pub(super) fn default_port_visual(
    port: &PortSpec,
    ctx: PortRenderCtx,
    look: NodeGraphLook,
) -> El {
    let dot_color = if ctx.connecting_source { look.focus_ring } else { look.port_tone(port.tone) };
    let dot_size = if ctx.connecting_source { ctx.radius * 2.4 } else { ctx.radius * 2.0 };
    let ring_color = if ctx.connecting_source { look.port_active_ring } else { look.port_ring };
    let visual = match ctx.shape {
        PortShape::Circle => el()
            .size(dot_size, dot_size)
            .radius(dot_size * 0.5)
            .fill(dot_color)
            .border(1.5, ring_color)
            .hover_border(look.focus_ring)
            .a11y_hidden(),
        PortShape::Square => el()
            .size(dot_size, dot_size)
            .radius((dot_size * 0.2).min(2.0))
            .fill(dot_color)
            .border(1.5, ring_color)
            .hover_border(look.focus_ring)
            .a11y_hidden(),
        PortShape::Diamond | PortShape::Triangle => {
            let pts = port_shape_polygon(ctx.shape, dot_size, port.side, port.direction)
                .unwrap_or_default();
            let path = Path::new().polygon(pts.clone());
            let shape = Shape::new()
                .fill_path(&path, dot_color)
                .stroke_with(pts, true, 1.5, LineCap::Round, ring_color);
            canvas(shape).size(dot_size, dot_size).a11y_hidden()
        }
    };
    visual.instant_changes()
}

/// Minimal headless fallback node/group body painted solely from [`NodeGraphLook`].
pub(super) fn default_headless_node_view(
    node: &GraphNode,
    ctx: NodeRenderCtx,
    is_group: bool,
    drop_target: bool,
    look: NodeGraphLook,
) -> El {
    let [w, h] = node.size;
    let active = ctx.selected || ctx.dragging;
    let (fill, border_w, border_c, radius) = if is_group {
        let bw = if drop_target {
            2.0
        } else if active {
            1.5
        } else {
            1.0
        };
        let bc = if drop_target || active { look.focus_ring } else { look.edge };
        let fc = if drop_target { look.marquee_fill } else { look.port_ring.alpha(0.45) };
        (fc, bw, bc, 8.0)
    } else {
        let bw = if active { 1.5 } else { 1.0 };
        let bc = if active { look.focus_ring } else { look.edge };
        (look.port_ring, bw, bc, 6.0)
    };
    el().size(w, h)
        .radius(radius)
        .fill(fill)
        .border(border_w, border_c)
        .px(10.0)
        .pt(6.0)
        .clip_soft(0.0)
        .child(text(node.title.clone()).color(look.edge_hover).nowrap().truncate().unselectable())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_node_el(
    state: &NodeGraphState,
    node: &GraphNode,
    is_group: bool,
    index: usize,
    total_nodes: usize,
    world_pos: [f32; 2],
    eff_size: [f32; 2],
    depth: usize,
    selected: bool,
    dragging: bool,
    drop_target: bool,
    scale: f32,
    render_node: &dyn Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
    default_port_shape: PortShape,
    port_style_for: Option<&dyn Fn(&GraphNode, &PortSpec) -> PortStyle>,
    port_renderer: &dyn Fn(&PortSpec, PortRenderCtx) -> El,
    shared: &Rc<SharedCtx>,
    look: NodeGraphLook,
) -> El {
    let [w, h] = eff_size;
    let display_node: Cow<'_, GraphNode> = if eff_size == node.size {
        Cow::Borrowed(node)
    } else {
        let mut sized = node.clone();
        sized.size = eff_size;
        Cow::Owned(sized)
    };
    let body = render_node(
        &display_node,
        NodeRenderCtx { selected, dragging, read_only: shared.read_only, scale },
        is_group,
        drop_target,
    );

    let mut children = Vec::with_capacity(if shared.show_ports { node.ports.len() + 1 } else { 1 });
    children.push(body.size(w, h));
    if shared.show_ports {
        for port in &node.ports {
            if let Some(anchor) = port_local_anchor_for_size(node, eff_size, &port.id) {
                children.push(build_port_el(
                    state,
                    node,
                    port,
                    anchor,
                    selected,
                    scale,
                    default_port_shape,
                    port_style_for,
                    port_renderer,
                    shared,
                    look,
                ));
            }
        }
    }

    let node_id = node.id.clone();
    let drag_ctx = shared.clone();
    let drag_id = node_id.clone();
    let key_ctx = shared.clone();
    let key_id = node_id.clone();

    let depth_bias = (depth.min(20) as i16) * 2;
    let order: i16 = if is_group {
        if dragging {
            100 + depth_bias
        } else {
            -100 + depth_bias + i16::from(selected || drop_target)
        }
    } else if dragging {
        120 + depth_bias
    } else if selected {
        60 + depth_bias
    } else {
        10 + depth_bias
    };
    let node_draggable = node.draggable;
    let cursor = if state.box_zoom_mode() {
        Cursor::Crosshair
    } else if shared.read_only || !node_draggable {
        if node.selectable { Cursor::Pointer } else { Cursor::Default }
    } else if dragging {
        Cursor::Grabbing
    } else {
        Cursor::Move
    };

    let role_desc = shared.label_text(if is_group {
        NodeGraphLabel::GroupRole
    } else {
        NodeGraphLabel::NodeRole
    });
    let node_desc = shared.label_text(NodeGraphLabel::NodeDescription {
        ports: node.ports.len(),
        selected,
        arrow_keys: shared.arrow_keys,
        read_only: shared.read_only,
    });
    let mut wrapper = el()
        .key(node_el_key(&shared.graph_key, &node_id))
        .role("group")
        .role_description(role_desc)
        .label(node.title.clone())
        .description(node_desc)
        .position_in_set(index + 1, total_nodes.max(1))
        .absolute(world_pos[0], world_pos[1])
        .unmirrored()
        .size(w, h)
        .paint_order(order)
        .focusable(true)
        .focus_selected(selected)
        .cursor(cursor)
        .on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
            let mods = d.press_mods();
            let additive = mods.shift || mods.cmd || mods.ctrl;
            let allow_live = drag_ctx.on_change.is_none();
            let mut changes = Vec::new();
            let mut should_activate = false;
            match d.phase {
                Phase::Down => {
                    let graph = (drag_ctx.lens)(s.reborrow());
                    let shift_zoom = (drag_ctx.read_only || !node_draggable)
                        && mods.shift
                        && drag_ctx.marquee_action == MarqueeAction::Zoom;
                    if graph.box_zoom_mode() || shift_zoom {
                        tx.focus(drag_ctx.graph_key.clone(), false);
                        let origin = graph.effective_world_position(&drag_id).unwrap_or([0.0, 0.0]);
                        let world = [origin[0] + d.start_x, origin[1] + d.start_y];
                        graph.active_marquee_action = MarqueeAction::Zoom;
                        changes.extend(graph.step_interaction(
                            NodeGraphEvent::BgDown {
                                view: graph.camera().view(),
                                world,
                                marquee: true,
                                additive: false,
                            },
                            tx,
                            true,
                            |_| true,
                        ));
                    } else {
                        tx.focus(node_el_key(&drag_ctx.graph_key, &drag_id), false);
                        let already_selected = graph.is_node_selected(&drag_id);
                        if (additive || !already_selected) && graph.select_node(&drag_id, additive) {
                            changes.push(graph.selection_change());
                        }
                        if !drag_ctx.read_only {
                            let origins = graph.drag_origins_for(&drag_id);
                            if !origins.is_empty() {
                                changes.extend(graph.step_interaction(
                                    NodeGraphEvent::NodeDown { anchor: drag_id.clone(), origins },
                                    tx,
                                    allow_live,
                                    |_| true,
                                ));
                            }
                        }
                    }
                }
                Phase::Move => {
                    let marquee_start = match (drag_ctx.lens)(s.reborrow()).phase() {
                        NodeGraphPhase::Marquee { start_world, .. } => Some(*start_world),
                        _ => None,
                    };
                    if let Some(start_world) = marquee_start {
                        let graph = (drag_ctx.lens)(s.reborrow());
                        let sc = graph.scale().max(f32::EPSILON);
                        let world = [start_world[0] + d.dx / sc, start_world[1] + d.dy / sc];
                        changes.extend(graph.step_interaction(
                            NodeGraphEvent::BgMove { travel: [d.dx, d.dy], world },
                            tx,
                            true,
                            |_| true,
                        ));
                    } else if !drag_ctx.read_only {
                        let (snapped, pointer_world, excluded_ids) = {
                            let graph = (drag_ctx.lens)(s.reborrow());
                            let sc = graph.scale().max(f32::EPSILON);
                            let raw = [d.dx / sc, d.dy / sc];
                            let anchor_origin =
                                graph.world_position(&drag_id).unwrap_or([0.0, 0.0]);
                            let pointer_world = [
                                anchor_origin[0] + d.start_x + raw[0],
                                anchor_origin[1] + d.start_y + raw[1],
                            ];
                            let (snapped, excluded_ids) =
                                if let NodeGraphPhase::DraggingNodes { origins, .. } = graph.phase()
                                {
                                    let ids = origins.iter().map(|(id, _)| id.clone()).collect();
                                    (graph.compute_drag_delta(origins, raw), ids)
                                } else {
                                    (raw, Vec::new())
                                };
                            (snapped, pointer_world, excluded_ids)
                        };
                        {
                            let graph = (drag_ctx.lens)(s.reborrow());
                            changes.extend(graph.step_interaction(
                                NodeGraphEvent::NodeMove {
                                    travel_px: [d.dx, d.dy],
                                    world_delta: snapped,
                                },
                                tx,
                                allow_live,
                                |_| true,
                            ));
                        }
                        let candidate = {
                            let graph = (drag_ctx.lens)(s.reborrow());
                            if graph.phase().is_dragging_nodes() {
                                graph.hit_test_group(pointer_world, &excluded_ids)
                            } else {
                                None
                            }
                        };
                        let drop_target = candidate.filter(|group_id| {
                            excluded_ids
                                .iter()
                                .any(|nid| drag_ctx.validate_reparent(s.as_state_ref(), nid, Some(group_id)))
                        });
                        let graph = (drag_ctx.lens)(s.reborrow());
                        if graph.phase().is_dragging_nodes() {
                            changes.extend(graph.step_interaction(
                                NodeGraphEvent::SetDropTarget(drop_target),
                                tx,
                                allow_live,
                                |_| true,
                            ));
                        }
                    }
                }
                Phase::Up if d.cancelled() => {
                    let graph = (drag_ctx.lens)(s.reborrow());
                    let ev = if matches!(graph.phase(), NodeGraphPhase::Marquee { .. }) {
                        NodeGraphEvent::BgCancel
                    } else {
                        NodeGraphEvent::NodeCancel
                    };
                    changes.extend(graph.step_interaction(ev, tx, allow_live, |_| true));
                }
                Phase::Up => {
                    let in_marquee = matches!(
                        (drag_ctx.lens)(s.reborrow()).phase(),
                        NodeGraphPhase::Marquee { .. }
                    );
                    if in_marquee {
                        let graph = (drag_ctx.lens)(s.reborrow());
                        let was_box_zoom = graph.box_zoom_mode();
                        changes.extend(graph.step_interaction(
                            NodeGraphEvent::BgUp { clicks: d.clicks },
                            tx,
                            true,
                            |_| true,
                        ));
                        if !was_box_zoom
                            && d.dx.hypot(d.dy) < DRAG_THRESHOLD
                            && graph.select_node(&drag_id, true)
                        {
                            changes.push(graph.selection_change());
                        }
                        drag_ctx.emit(&mut s, changes, tx);
                        return;
                    }
                    let drop_info = {
                        let graph = (drag_ctx.lens)(s.reborrow());
                        if let NodeGraphPhase::DraggingNodes { origins, moved: true, .. } =
                            graph.phase()
                        {
                            let sc = graph.scale().max(f32::EPSILON);
                            let anchor_origin =
                                graph.world_position(&drag_id).unwrap_or([0.0, 0.0]);
                            let pointer_world = [
                                anchor_origin[0] + d.start_x + d.dx / sc,
                                anchor_origin[1] + d.start_y + d.dy / sc,
                            ];
                            let excluded: Vec<GraphNodeId> =
                                origins.iter().map(|(id, _)| id.clone()).collect();
                            let candidate = graph.hit_test_group(pointer_world, &excluded);
                            let changing: Vec<GraphNodeId> = excluded
                                .into_iter()
                                .filter(|nid| {
                                    graph.should_reparent_node_on_drop(nid, candidate.as_ref())
                                })
                                .collect();
                            Some((candidate, changing))
                        } else {
                            None
                        }
                    };
                    let was_drag = drop_info.is_some();
                    if let Some((candidate, changing)) = drop_info {
                        let accepted: Vec<GraphNodeId> = changing
                            .into_iter()
                            .filter(|nid| drag_ctx.validate_reparent(s.as_state_ref(), nid, candidate.as_ref()))
                            .collect();
                        let graph = (drag_ctx.lens)(s.reborrow());
                        changes.extend(
                            graph.commit_node_drag_with_reparent(&accepted, candidate, tx),
                        );
                    } else {
                        let graph = (drag_ctx.lens)(s.reborrow());
                        changes.extend(graph.step_interaction(
                            NodeGraphEvent::NodeUp,
                            tx,
                            allow_live,
                            |_| true,
                        ));
                    }
                    let moved = was_drag || d.dx.hypot(d.dy) >= DRAG_THRESHOLD;
                    let plain_mods = !mods.shift && !mods.cmd && !mods.ctrl && !mods.alt;
                    should_activate = !moved && plain_mods && d.clicks == 2;
                }
            }
            drag_ctx.emit(&mut s, changes, tx);
            if should_activate && let Some(cb) = &drag_ctx.on_node_activate {
                cb(s, drag_id.clone(), tx);
            }
        }))
        .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
            key_ctx.handle_key(&mut s, KeyTarget::Node(&key_id), ev, tx)
        }))
        .children(children);

    if shared.follow_focus {
        let focus_ctx = shared.clone();
        let focus_id = node_id;
        wrapper = wrapper.on_focus_change_handler(BoolHandler::from_erased(
            move |s, focused, tx| {
                if focused && tx.focus_visible() {
                    (focus_ctx.lens)(s).reveal_node(&focus_id, tx);
                }
            },
        ));
    }
    if dragging {
        wrapper = wrapper.live_offset(state.drag_live_offset());
    }
    wrapper.focus_ring(look.focus_ring_width, 2.0, look.focus_ring)
}

#[allow(clippy::too_many_arguments)]
fn build_port_el(
    state: &NodeGraphState,
    node: &GraphNode,
    port: &PortSpec,
    anchor: [f32; 2],
    node_selected: bool,
    scale: f32,
    default_port_shape: PortShape,
    port_style_for: Option<&dyn Fn(&GraphNode, &PortSpec) -> PortStyle>,
    port_renderer: &dyn Fn(&PortSpec, PortRenderCtx) -> El,
    shared: &Rc<SharedCtx>,
    look: NodeGraphLook,
) -> El {
    let endpoint = PortEndpoint { node: node.id.clone(), port: port.id.clone() };
    let is_source = state.phase().connecting_from() == Some(&endpoint);
    let is_kbd_target =
        matches!(state.phase(), NodeGraphPhase::KeyboardConnecting { from } if from != &endpoint);
    let (shape, radius, hit_size) =
        resolve_port_metrics(state, node, port, port_style_for, default_port_shape, look);
    let port_ctx = PortRenderCtx {
        node_selected,
        connecting_source: is_source,
        keyboard_target: is_kbd_target,
        read_only: shared.read_only,
        scale,
        shape,
        radius,
        hit_size,
    };

    let visual = port_renderer(port, port_ctx).inert().a11y_hidden();
    let base = el()
        .key(port_el_key(&shared.graph_key, &node.id, &port.id))
        .absolute(anchor[0] - hit_size * 0.5, anchor[1] - hit_size * 0.5)
        .unmirrored()
        .size(hit_size, hit_size)
        .center()
        .radius(hit_size * 0.5)
        .child(visual);
    if shared.read_only {
        return base.inert().a11y_hidden();
    }

    let accessible_label = shared.label_text(NodeGraphLabel::Port {
        label: &port.label,
        direction: port.direction,
    });
    let description = shared.label_text(NodeGraphLabel::PortDescription {
        node: &node.title,
        data_type: port.data_type.as_deref(),
        keyboard_target: is_kbd_target,
        read_only: false,
    });

    let drag_ctx = shared.clone();
    let drag_ep = endpoint.clone();
    let key_ctx = shared.clone();
    let key_ep = endpoint;
    let port_label = port.label.clone();

    base.role("button")
        .role_description(shared.label_text(NodeGraphLabel::PortRole))
        .label(accessible_label)
        .description(description)
        .focusable(true)
        .cursor(Cursor::Crosshair)
        .on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
            handle_port_drag(&drag_ctx, &drag_ep, hit_size, &mut s, d, tx);
        }))
        .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
            let no_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt;
            let activate = no_mods
                && (matches!(ev.key, Key::Enter) || matches!(&ev.key, Key::Text(t) if t == " "));
            if activate {
                handle_port_keyboard_connect(&key_ctx, &key_ep, &port_label, &mut s, tx);
                return true;
            }
            key_ctx.handle_key(&mut s, KeyTarget::Port(&key_ep.node), ev, tx)
        }))
        .focus_ring(look.focus_ring_width, 1.0, look.focus_ring)
}

fn handle_port_drag(
    ctx: &SharedCtx,
    ep: &PortEndpoint,
    hit_size: f32,
    s: &mut StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
) {
    if ctx.read_only {
        return;
    }
    match d.phase {
        Phase::Down => {
            tx.focus(port_el_key(&ctx.graph_key, &ep.node, &ep.port), false);
            let graph = (ctx.lens)(s.reborrow());
            if let Some(origin) = graph.port_world_position(ep) {
                graph.step_interaction(
                    NodeGraphEvent::PortDragDown { from: ep.clone(), world: origin },
                    tx,
                    true,
                    |_| true,
                );
            }
        }
        Phase::Move => {
            let (world, target, base_valid) = {
                let graph = (ctx.lens)(s.reborrow());
                let sc = graph.scale().max(f32::EPSILON);
                let origin = graph.port_world_position(ep).unwrap_or([0.0, 0.0]);
                let half = hit_size * 0.5;
                let grab_x = (d.start_x - half).clamp(-half, half);
                let grab_y = (d.start_y - half).clamp(-half, half);
                let world = [origin[0] + grab_x + d.dx / sc, origin[1] + grab_y + d.dy / sc];
                let snap = graph.nearest_port_target(ep, world, |_| true);
                (
                    world,
                    snap.as_ref().map(|(target_ep, _)| target_ep.clone()),
                    snap.is_some_and(|(_, v)| v),
                )
            };
            let valid = if base_valid
                && let Some(target_ep) = &target
            {
                let req = {
                    let graph = (ctx.lens)(s.reborrow());
                    graph.validate_connection(ep, target_ep).ok()
                };
                req.is_some_and(|r| ctx.validate_extra(s.as_state_ref(), &r))
            } else {
                false
            };
            let graph = (ctx.lens)(s.reborrow());
            graph.step_interaction(
                NodeGraphEvent::PortDragMove { world, target, valid },
                tx,
                true,
                |_| true,
            );
        }
        Phase::Up if d.cancelled() => {
            let graph = (ctx.lens)(s.reborrow());
            graph.step_interaction(NodeGraphEvent::PortDragCancel, tx, true, |_| true);
        }
        Phase::Up => {
            let candidate = {
                let graph = (ctx.lens)(s.reborrow());
                if let NodeGraphPhase::Connecting { from, target: Some(to), valid: true, .. } =
                    graph.phase()
                {
                    graph.validate_connection(from, to).ok()
                } else {
                    None
                }
            };
            let allowed = candidate
                .as_ref()
                .is_some_and(|req| ctx.validate_extra(s.as_state_ref(), req));
            let changes = {
                let graph = (ctx.lens)(s.reborrow());
                graph.step_interaction(NodeGraphEvent::PortDragUp, tx, false, |_| allowed)
            };
            if changes.iter().any(|c| matches!(c, NodeGraphChange::Connect { .. })) {
                tx.announce(ctx.label_text(NodeGraphLabel::AnnounceConnected), LiveRegion::Polite);
            }
            ctx.emit(s, changes, tx);
        }
    }
}

fn handle_port_keyboard_connect(
    ctx: &SharedCtx,
    ep: &PortEndpoint,
    port_label: &str,
    s: &mut StateAccess<'_>,
    tx: &mut Tx,
) {
    let pending = {
        let graph = (ctx.lens)(s.reborrow());
        if let NodeGraphPhase::KeyboardConnecting { from } = graph.phase() {
            Some(from.clone())
        } else {
            None
        }
    };
    match pending {
        None => {
            let graph = (ctx.lens)(s.reborrow());
            graph.step_interaction(
                NodeGraphEvent::StartKeyboardConnect { from: ep.clone() },
                tx,
                false,
                |_| true,
            );
            tx.announce(
                ctx.label_text(NodeGraphLabel::AnnounceConnectionStarted { port: port_label }),
                LiveRegion::Polite,
            );
        }
        Some(from) if &from == ep => {
            let graph = (ctx.lens)(s.reborrow());
            graph.cancel_interaction(tx);
            tx.announce(
                ctx.label_text(NodeGraphLabel::AnnounceConnectionCancelled),
                LiveRegion::Polite,
            );
        }
        Some(from) => {
            let validation = {
                let graph = (ctx.lens)(s.reborrow());
                graph.validate_connection(&from, ep)
            };
            match validation {
                Ok(req) if ctx.validate_extra(s.as_state_ref(), &req) => {
                    let connected = {
                        let graph = (ctx.lens)(s.reborrow());
                        graph.cancel_interaction(tx);
                        graph.connect(req.from, req.to).ok()
                    };
                    if let Some(edge) = connected {
                        tx.instant();
                        tx.announce(
                            ctx.label_text(NodeGraphLabel::AnnounceConnected),
                            LiveRegion::Polite,
                        );
                        ctx.emit(s, vec![NodeGraphChange::Connect { edge }], tx);
                    }
                }
                Ok(_) => tx.announce(
                    ctx.label_text(NodeGraphLabel::AnnounceConnectionRejected),
                    LiveRegion::Polite,
                ),
                Err(err) => tx.announce(
                    ctx.label_text(NodeGraphLabel::AnnounceConnectionError { error: &err }),
                    LiveRegion::Polite,
                ),
            }
        }
    }
}