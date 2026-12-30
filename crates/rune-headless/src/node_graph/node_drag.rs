//! Pointer drag handler for mounted node wrappers: box-zoom marquee initiation, canvas panning
//! fallback for read-only or non-draggable nodes, node dragging with live group reparenting, and
//! tap selection / double-click activation.

use rune::{Drag, Phase, StateAccess, Tx};

use super::machine::{NodeGraphEvent, NodeGraphPhase};
use super::ports::node_el_key;
use super::types::{GraphNodeId, MarqueeAction};
use super::view::SharedCtx;
use crate::zoom_pan::DRAG_THRESHOLD;

pub(super) fn handle_node_drag(
    drag_ctx: &SharedCtx,
    drag_id: &GraphNodeId,
    node_draggable: bool,
    mut s: StateAccess<'_>,
    d: &mut Drag,
    tx: &mut Tx,
) {
    let mods = d.press_mods();
    let additive = mods.shift || mods.cmd || mods.ctrl;
    let pan_on_drag = drag_ctx.read_only || !node_draggable;
    let allow_live = drag_ctx.on_change.is_none();
    let mut changes = Vec::new();
    let mut should_activate = false;
    match d.phase {
        Phase::Down => {
            let graph = (drag_ctx.lens)(s.reborrow());
            let shift_zoom =
                pan_on_drag && mods.shift && drag_ctx.marquee_action == MarqueeAction::Zoom;
            if graph.box_zoom_mode() || shift_zoom {
                tx.focus(drag_ctx.graph_key.clone(), false);
                let origin = graph.effective_world_position(drag_id).unwrap_or([0.0, 0.0]);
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
            } else if pan_on_drag {
                // Defer focus and selection until pointer-up so dragging a read-only or
                // non-draggable node pans the canvas without selecting or activating it.
                let origin = graph.effective_world_position(drag_id).unwrap_or([0.0, 0.0]);
                let world = [origin[0] + d.start_x, origin[1] + d.start_y];
                changes.extend(graph.step_interaction(
                    NodeGraphEvent::BgDown {
                        view: graph.camera().view(),
                        world,
                        marquee: false,
                        additive,
                    },
                    tx,
                    true,
                    |_| true,
                ));
            } else {
                tx.focus(node_el_key(&drag_ctx.graph_key, drag_id), false);
                let already_selected = graph.is_node_selected(drag_id);
                if (additive || !already_selected) && graph.select_node(drag_id, additive) {
                    changes.push(graph.selection_change());
                }
                let origins = graph.drag_origins_for(drag_id);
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
            let bg_start = match (drag_ctx.lens)(s.reborrow()).phase() {
                NodeGraphPhase::Marquee { start_world, .. }
                | NodeGraphPhase::Panning { down_world: start_world, .. } => Some(*start_world),
                _ => None,
            };
            if let Some(start_world) = bg_start {
                let graph = (drag_ctx.lens)(s.reborrow());
                let sc = graph.scale().max(f32::EPSILON);
                let world = [start_world[0] + d.dx / sc, start_world[1] + d.dy / sc];
                changes.extend(graph.step_interaction(
                    NodeGraphEvent::BgMove { travel: [d.dx, d.dy], world },
                    tx,
                    true,
                    |_| true,
                ));
            } else if !pan_on_drag {
                let (snapped, pointer_world, excluded_ids) = {
                    let graph = (drag_ctx.lens)(s.reborrow());
                    let sc = graph.scale().max(f32::EPSILON);
                    let raw = [d.dx / sc, d.dy / sc];
                    let anchor_origin = graph.world_position(drag_id).unwrap_or([0.0, 0.0]);
                    let pointer_world = [
                        anchor_origin[0] + d.start_x + raw[0],
                        anchor_origin[1] + d.start_y + raw[1],
                    ];
                    let (snapped, excluded_ids) =
                        if let NodeGraphPhase::DraggingNodes { origins, .. } = graph.phase() {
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
            let ev = if matches!(
                graph.phase(),
                NodeGraphPhase::Marquee { .. } | NodeGraphPhase::Panning { .. }
            ) {
                NodeGraphEvent::BgCancel
            } else {
                NodeGraphEvent::NodeCancel
            };
            changes.extend(graph.step_interaction(ev, tx, allow_live, |_| true));
        }
        Phase::Up => {
            let in_marquee =
                matches!((drag_ctx.lens)(s.reborrow()).phase(), NodeGraphPhase::Marquee { .. });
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
                    && graph.select_node(drag_id, true)
                {
                    changes.push(graph.selection_change());
                }
                drag_ctx.emit(&mut s, changes, tx);
                return;
            }
            let pan_moved = match (drag_ctx.lens)(s.reborrow()).phase() {
                NodeGraphPhase::Panning { moved, .. } => Some(*moved),
                _ => None,
            };
            if let Some(moved) = pan_moved {
                let graph = (drag_ctx.lens)(s.reborrow());
                // Use `BgCancel` for an unmoved tap so `step_phase` returns to `Idle` without
                // emitting `ClickBackground` or `FitGraph` (on double-click).
                let ev = if moved {
                    NodeGraphEvent::BgUp { clicks: d.clicks }
                } else {
                    NodeGraphEvent::BgCancel
                };
                changes.extend(graph.step_interaction(ev, tx, true, |_| true));
                if !moved && d.dx.hypot(d.dy) < DRAG_THRESHOLD {
                    tx.focus(node_el_key(&drag_ctx.graph_key, drag_id), false);
                    let already_selected = graph.is_node_selected(drag_id);
                    if (additive || !already_selected) && graph.select_node(drag_id, additive) {
                        changes.push(graph.selection_change());
                    }
                    let plain_mods = !mods.shift && !mods.cmd && !mods.ctrl && !mods.alt;
                    should_activate = plain_mods && d.clicks == 2;
                }
                drag_ctx.emit(&mut s, changes, tx);
                if should_activate && let Some(cb) = &drag_ctx.on_node_activate {
                    cb(s, drag_id.clone(), tx);
                }
                return;
            }
            if pan_on_drag {
                // Pan was already cancelled (e.g. via Escape); do not select or activate.
                return;
            }
            let drop_info = {
                let graph = (drag_ctx.lens)(s.reborrow());
                if let NodeGraphPhase::DraggingNodes { origins, moved: true, .. } = graph.phase() {
                    let sc = graph.scale().max(f32::EPSILON);
                    let anchor_origin = graph.world_position(drag_id).unwrap_or([0.0, 0.0]);
                    let pointer_world = [
                        anchor_origin[0] + d.start_x + d.dx / sc,
                        anchor_origin[1] + d.start_y + d.dy / sc,
                    ];
                    let excluded: Vec<GraphNodeId> =
                        origins.iter().map(|(id, _)| id.clone()).collect();
                    let candidate = graph.hit_test_group(pointer_world, &excluded);
                    let changing: Vec<GraphNodeId> = excluded
                        .into_iter()
                        .filter(|nid| graph.should_reparent_node_on_drop(nid, candidate.as_ref()))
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
                    .filter(|nid| {
                        drag_ctx.validate_reparent(s.as_state_ref(), nid, candidate.as_ref())
                    })
                    .collect();
                let graph = (drag_ctx.lens)(s.reborrow());
                changes.extend(graph.commit_node_drag_with_reparent(&accepted, candidate, tx));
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
}
