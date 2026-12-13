//! Node wrapper, default themed card, and interactive typed port handle builders.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Cursor, Drag, El, Key, LiveRegion, Phase, Tx, col, el, row, text};

use super::geometry::port_local_anchor_for_size;
use super::layers::kit_tone_color;
use super::machine::{NodeGraphEvent, NodeGraphPhase};
use super::state::NodeGraphState;
use super::types::{
    DEFAULT_PORT_RADIUS, GraphNode, GraphNodeId, GraphPortId, NodeGraphChange, NodeRenderCtx,
    PortDirection, PortEndpoint, PortSide, PortSpec,
};
use super::view::SharedCtx;
use crate::Kit;

/// Hit target diameter for each port handle in world points.
const PORT_HIT_SIZE: f32 = 18.0;

/// Element key assigned to a mounted node wrapper inside a [`NodeGraph`](super::NodeGraph).
pub fn node_el_key(graph_key: &str, node_id: &GraphNodeId) -> String {
    [graph_key, ":node:", node_id.as_str()].concat()
}

/// Element key assigned to a mounted port handle inside a [`NodeGraph`](super::NodeGraph).
pub fn port_el_key(graph_key: &str, node_id: &GraphNodeId, port_id: &GraphPortId) -> String {
    [graph_key, ":port:", node_id.as_str(), ":", port_id.as_str()].concat()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_node_el<S: 'static>(
    state: &NodeGraphState,
    node: &GraphNode,
    index: usize,
    total_nodes: usize,
    world_pos: [f32; 2],
    eff_size: [f32; 2],
    depth: usize,
    selected: bool,
    dragging: bool,
    drop_target: bool,
    scale: f32,
    custom_view: Option<&dyn Fn(&GraphNode, NodeRenderCtx, &Kit) -> El>,
    shared: &Rc<SharedCtx<S>>,
    k: &Kit,
) -> El {
    let [w, h] = eff_size;
    let display_node: Cow<'_, GraphNode> = if eff_size == node.size {
        Cow::Borrowed(node)
    } else {
        let mut sized = node.clone();
        sized.size = eff_size;
        Cow::Owned(sized)
    };
    let body = match custom_view {
        Some(render) => render(
            &display_node,
            NodeRenderCtx {
                selected,
                dragging,
                drop_target,
                read_only: shared.read_only,
                scale,
            },
            k,
        ),
        None if node.is_group() => {
            default_group_card(&display_node, selected, dragging, drop_target, k)
        }
        None => default_node_card(&display_node, selected, dragging, k),
    };

    let mut children = Vec::with_capacity(node.ports.len() + 1);
    children.push(body.size(w, h));
    for port in &node.ports {
        if let Some(anchor) = port_local_anchor_for_size(node, eff_size, &port.id) {
            children.push(build_port_el(state, node, port, anchor, shared, k));
        }
    }

    let node_id = node.id.clone();
    let drag_ctx = shared.clone();
    let drag_id = node_id.clone();
    let key_ctx = shared.clone();
    let key_id = node_id.clone();

    let depth_bias = (depth.min(20) as i16) * 2;
    let order: i16 = if node.is_group() {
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
    let cursor = if shared.read_only || !node.draggable {
        if node.selectable { Cursor::Pointer } else { Cursor::Default }
    } else if dragging {
        Cursor::Grabbing
    } else {
        Cursor::Move
    };

    let mut wrapper = el()
        .key(node_el_key(&shared.graph_key, &node_id))
        .role("group")
        .role_description(if node.is_group() { "node group" } else { "graph node" })
        .label(node.title.clone())
        .description(format!(
            "{} ports{}. Use arrow keys to move, brackets to switch nodes.",
            node.ports.len(),
            if selected { ", selected" } else { "" }
        ))
        .position_in_set(index + 1, total_nodes.max(1))
        .absolute(world_pos[0], world_pos[1])
        .size(w, h)
        .paint_order(order)
        .focusable(true)
        .focus_selected(selected)
        .cursor(cursor)
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let mods = d.press_mods();
            let additive = mods.shift || mods.cmd || mods.ctrl;
            let allow_live = drag_ctx.on_change.is_none();
            let mut changes = Vec::new();
            match d.phase {
                Phase::Down => {
                    let graph = (drag_ctx.lens)(s);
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
                Phase::Move => {
                    if !drag_ctx.read_only {
                        let (snapped, pointer_world, excluded_ids) = {
                            let graph = (drag_ctx.lens)(s);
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
                            let graph = (drag_ctx.lens)(s);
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
                            let graph = (drag_ctx.lens)(s);
                            if graph.phase().is_dragging_nodes() {
                                graph.hit_test_group(pointer_world, &excluded_ids)
                            } else {
                                None
                            }
                        };
                        let drop_target = candidate.filter(|group_id| {
                            excluded_ids
                                .iter()
                                .any(|nid| drag_ctx.validate_reparent(s, nid, Some(group_id)))
                        });
                        let graph = (drag_ctx.lens)(s);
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
                    let graph = (drag_ctx.lens)(s);
                    changes.extend(graph.step_interaction(
                        NodeGraphEvent::NodeCancel,
                        tx,
                        allow_live,
                        |_| true,
                    ));
                }
                Phase::Up => {
                    let drop_info = {
                        let graph = (drag_ctx.lens)(s);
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
                                .filter(|nid| graph.node(nid).is_some_and(|n| n.parent != candidate))
                                .collect();
                            Some((candidate, changing))
                        } else {
                            None
                        }
                    };
                    if let Some((candidate, changing)) = drop_info {
                        let accepted: Vec<GraphNodeId> = changing
                            .into_iter()
                            .filter(|nid| drag_ctx.validate_reparent(s, nid, candidate.as_ref()))
                            .collect();
                        let graph = (drag_ctx.lens)(s);
                        changes.extend(
                            graph.commit_node_drag_with_reparent(&accepted, candidate, tx),
                        );
                    } else {
                        let graph = (drag_ctx.lens)(s);
                        changes.extend(graph.step_interaction(
                            NodeGraphEvent::NodeUp,
                            tx,
                            allow_live,
                            |_| true,
                        ));
                    }
                }
            }
            drag_ctx.emit(s, changes, tx);
        })
        .on_key(move |s: &mut S, ev, tx| key_ctx.handle_key(s, Some(&key_id), ev, tx))
        .children(children);

    if dragging {
        wrapper = wrapper.live_offset(state.drag_live_offset());
    }
    k.focus_ring(wrapper, 2.0, 2.0)
}

fn build_port_el<S: 'static>(
    state: &NodeGraphState,
    node: &GraphNode,
    port: &PortSpec,
    anchor: [f32; 2],
    shared: &Rc<SharedCtx<S>>,
    k: &Kit,
) -> El {
    let endpoint = PortEndpoint { node: node.id.clone(), port: port.id.clone() };
    let is_source = state.phase().connecting_from() == Some(&endpoint);
    let is_kbd_target =
        matches!(state.phase(), NodeGraphPhase::KeyboardConnecting { from } if from != &endpoint);
    let dot_color = if is_source { k.c.border_focus } else { kit_tone_color(k, port.tone) };
    let dot_size = if is_source { DEFAULT_PORT_RADIUS * 2.4 } else { DEFAULT_PORT_RADIUS * 2.0 };
    let ring_color = if is_source { k.c.bg_base } else { k.c.layer_01 };

    let dir_name = match port.direction {
        PortDirection::Input => "input",
        PortDirection::Output => "output",
    };
    let hint = if is_kbd_target {
        ". Press Enter or Space to complete connection."
    } else {
        ". Drag or press Enter to connect."
    };
    let type_len = port.data_type.as_deref().map_or(0, |t| 7 + t.len());
    let mut description = String::with_capacity(8 + node.title.len() + type_len + hint.len());
    description.push_str("On node ");
    description.push_str(&node.title);
    if let Some(t) = port.data_type.as_deref() {
        description.push_str(", type ");
        description.push_str(t);
    }
    description.push_str(hint);

    let drag_ctx = shared.clone();
    let drag_ep = endpoint.clone();
    let key_ctx = shared.clone();
    let key_ep = endpoint;
    let port_label = port.label.clone();

    let dot = el()
        .size(dot_size, dot_size)
        .radius(dot_size * 0.5)
        .fill(dot_color)
        .border(1.5, ring_color)
        .hover_border(k.c.border_focus)
        .a11y_hidden();

    let handle = el()
        .key(port_el_key(&shared.graph_key, &node.id, &port.id))
        .role("button")
        .role_description("connection port")
        .label([port.label.as_str(), " ", dir_name, " port"].concat())
        .description(description)
        .absolute(anchor[0] - PORT_HIT_SIZE * 0.5, anchor[1] - PORT_HIT_SIZE * 0.5)
        .size(PORT_HIT_SIZE, PORT_HIT_SIZE)
        .center()
        .radius(PORT_HIT_SIZE * 0.5)
        .focusable(true)
        .cursor(if shared.read_only { Cursor::Default } else { Cursor::Crosshair })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            handle_port_drag(&drag_ctx, &drag_ep, s, d, tx);
        })
        .on_key(move |s: &mut S, ev, tx| {
            let no_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt;
            let activate = no_mods
                && (matches!(ev.key, Key::Enter) || matches!(&ev.key, Key::Text(t) if t == " "));
            if activate && !key_ctx.read_only {
                handle_port_keyboard_connect(&key_ctx, &key_ep, &port_label, s, tx);
                return true;
            }
            key_ctx.handle_key(s, Some(&key_ep.node), ev, tx)
        })
        .child(dot);

    k.focus_ring(handle, 2.0, 1.0)
}

fn handle_port_drag<S: 'static>(
    ctx: &SharedCtx<S>,
    ep: &PortEndpoint,
    s: &mut S,
    d: &mut Drag,
    tx: &mut Tx,
) {
    if ctx.read_only {
        return;
    }
    match d.phase {
        Phase::Down => {
            tx.focus(port_el_key(&ctx.graph_key, &ep.node, &ep.port), false);
            let graph = (ctx.lens)(s);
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
                let graph = (ctx.lens)(s);
                let sc = graph.scale().max(f32::EPSILON);
                let origin = graph.port_world_position(ep).unwrap_or([0.0, 0.0]);
                let half = PORT_HIT_SIZE * 0.5;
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
                    let graph = (ctx.lens)(s);
                    graph.validate_connection(ep, target_ep).ok()
                };
                req.is_some_and(|r| ctx.validate_extra(s, &r))
            } else {
                false
            };
            let graph = (ctx.lens)(s);
            graph.step_interaction(
                NodeGraphEvent::PortDragMove { world, target, valid },
                tx,
                true,
                |_| true,
            );
        }
        Phase::Up if d.cancelled() => {
            let graph = (ctx.lens)(s);
            graph.step_interaction(NodeGraphEvent::PortDragCancel, tx, true, |_| true);
        }
        Phase::Up => {
            let candidate = {
                let graph = (ctx.lens)(s);
                if let NodeGraphPhase::Connecting { from, target: Some(to), valid: true, .. } =
                    graph.phase()
                {
                    graph.validate_connection(from, to).ok()
                } else {
                    None
                }
            };
            let allowed = candidate.as_ref().is_some_and(|req| ctx.validate_extra(s, req));
            let graph = (ctx.lens)(s);
            let changes = graph.step_interaction(
                NodeGraphEvent::PortDragUp,
                tx,
                false,
                |_| allowed,
            );
            if changes.iter().any(|c| matches!(c, NodeGraphChange::Connect { .. })) {
                tx.announce("Connected ports", LiveRegion::Polite);
            }
            ctx.emit(s, changes, tx);
        }
    }
}

fn handle_port_keyboard_connect<S: 'static>(
    ctx: &SharedCtx<S>,
    ep: &PortEndpoint,
    port_label: &str,
    s: &mut S,
    tx: &mut Tx,
) {
    let pending = {
        let graph = (ctx.lens)(s);
        if let NodeGraphPhase::KeyboardConnecting { from } = graph.phase() {
            Some(from.clone())
        } else {
            None
        }
    };
    match pending {
        None => {
            let graph = (ctx.lens)(s);
            graph.step_interaction(
                NodeGraphEvent::StartKeyboardConnect { from: ep.clone() },
                tx,
                false,
                |_| true,
            );
            tx.announce(
                format!(
                    "Started connection from {port_label}. Focus a target port and press Enter, or Escape to cancel."
                ),
                LiveRegion::Polite,
            );
        }
        Some(from) if &from == ep => {
            let graph = (ctx.lens)(s);
            graph.cancel_interaction(tx);
            tx.announce("Cancelled connection", LiveRegion::Polite);
        }
        Some(from) => {
            let validation = {
                let graph = (ctx.lens)(s);
                graph.validate_connection(&from, ep)
            };
            match validation {
                Ok(req) if ctx.validate_extra(s, &req) => {
                    let graph = (ctx.lens)(s);
                    graph.cancel_interaction(tx);
                    if let Ok(edge) = graph.connect(req.from, req.to) {
                        tx.instant();
                        tx.announce("Connected ports", LiveRegion::Polite);
                        ctx.emit(s, vec![NodeGraphChange::Connect { edge }], tx);
                    }
                }
                Ok(_) => tx.announce("Connection rejected", LiveRegion::Polite),
                Err(err) => tx.announce(format!("Cannot connect: {err}"), LiveRegion::Polite),
            }
        }
    }
}

fn default_group_card(
    node: &GraphNode,
    selected: bool,
    dragging: bool,
    drop_target: bool,
    k: &Kit,
) -> El {
    let [w, h] = node.size;
    let border_width = if drop_target {
        2.0
    } else if selected || dragging {
        1.5
    } else {
        1.0
    };
    let border_color = if drop_target || selected || dragging {
        k.c.border_focus
    } else {
        k.c.border_strong
    };
    let fill_color = if drop_target {
        k.alpha(k.c.border_focus, 0.12)
    } else {
        k.alpha(k.c.layer_02, 0.45)
    };
    let accent = kit_tone_color(k, node.tone);

    let header = row()
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(el().size(7.0, 7.0).radius(3.5).fill(accent).a11y_hidden())
        .child(
            text(node.title.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .grow(1.0)
                .shrink()
                .nowrap()
                .truncate()
                .unselectable(),
        );

    let mut content = col().w_full().h_full().child(header);
    if let Some(sub) = &node.subtitle {
        content = content.child(
            el().w_full().px(10.0).child(
                text(sub.clone())
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .nowrap()
                    .truncate()
                    .unselectable(),
            ),
        );
    }

    let mut card = el()
        .size(w, h)
        .radius(k.radius.lg)
        .fill(fill_color)
        .border(border_width, border_color)
        .hover_border(if selected || drop_target { k.c.border_focus } else { k.c.border_strong })
        .clip_soft(0.0)
        .child(content);

    let label_max_w = (w * 0.44).max(24.0);
    for port in &node.ports {
        let Some([lx, ly]) = port_local_anchor_for_size(node, node.size, &port.id) else {
            continue;
        };
        if ly < 32.0 && matches!(port.side, PortSide::Left | PortSide::Right) {
            continue;
        }
        let label_el = port_caption_el(port.side, port.label.clone(), [lx, ly], [w, h], label_max_w, k);
        card = card.child(label_el);
    }
    card
}

fn default_node_card(node: &GraphNode, selected: bool, dragging: bool, k: &Kit) -> El {
    let [w, h] = node.size;
    let border_width = if selected || dragging { 1.5 } else { 1.0 };
    let border_color = if selected || dragging { k.c.border_focus } else { k.c.border_base };
    let accent = kit_tone_color(k, node.tone);

    let header = row()
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .fill(k.c.layer_02)
        .child(el().size(7.0, 7.0).radius(3.5).fill(accent).a11y_hidden())
        .child(
            text(node.title.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .grow(1.0)
                .shrink()
                .nowrap()
                .truncate()
                .unselectable(),
        );

    let divider = el().w_full().h(1.0).fill(k.c.border_muted).a11y_hidden();

    let mut content = col().w_full().h_full().child(header).child(divider);
    if let Some(sub) = &node.subtitle {
        content = content.child(
            el().w_full().px(10.0).pt(5.0).child(
                text(sub.clone())
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .nowrap()
                    .truncate()
                    .unselectable(),
            ),
        );
    }

    let mut card = el()
        .size(w, h)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(border_width, border_color)
        .hover_border(if selected { k.c.border_focus } else { k.c.border_strong })
        .clip_soft(0.0)
        .child(content);

    let label_max_w = (w * 0.44).max(24.0);
    for port in &node.ports {
        let Some([lx, ly]) = port_local_anchor_for_size(node, node.size, &port.id) else {
            continue;
        };
        if ly < 32.0 && matches!(port.side, PortSide::Left | PortSide::Right) {
            continue;
        }
        let caption = match &port.data_type {
            Some(dt) if w >= 180.0 => [port.label.as_str(), " (", dt.as_str(), ")"].concat(),
            _ => port.label.clone(),
        };
        let label_el = port_caption_el(port.side, caption, [lx, ly], [w, h], label_max_w, k);
        card = card.child(label_el);
    }

    let layers = if dragging { &k.elevation.floating } else { &k.elevation.raised };
    k.elevate(card, layers)
}

fn port_caption_el(
    side: PortSide,
    caption: String,
    anchor: [f32; 2],
    size: [f32; 2],
    label_max_w: f32,
    k: &Kit,
) -> El {
    let [lx, ly] = anchor;
    let [w, h] = size;
    let t = text(caption)
        .font(k.ty.small)
        .color(k.c.text_muted)
        .nowrap()
        .truncate()
        .unselectable();
    let max_x = (w - label_max_w - 4.0).max(4.0);
    match side {
        PortSide::Left => el()
            .absolute(10.0, ly - 8.0)
            .w(label_max_w)
            .h(16.0)
            .center_y()
            .a11y_hidden()
            .child(t),
        PortSide::Right => row()
            .absolute(w - label_max_w - 10.0, ly - 8.0)
            .w(label_max_w)
            .h(16.0)
            .center_y()
            .justify_end()
            .a11y_hidden()
            .child(t),
        PortSide::Top => el()
            .absolute((lx - label_max_w * 0.5).clamp(4.0, max_x), 32.0)
            .w(label_max_w)
            .h(14.0)
            .center()
            .a11y_hidden()
            .child(t),
        PortSide::Bottom => el()
            .absolute((lx - label_max_w * 0.5).clamp(4.0, max_x), (h - 18.0).max(32.0))
            .w(label_max_w)
            .h(14.0)
            .center()
            .a11y_hidden()
            .child(t),
    }
}
