//! Midpoint edge label pill positioning, keyboard focus stops, culling, and activation wiring.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{BoolHandler, Cursor, El, KeyHandler, LiveRegion, TxHandler, el, text};

use super::geometry::rects_intersect;
use super::groups::build_node_index;
use super::labels::NodeGraphLabel;
use super::look::NodeGraphLook;
use super::navigation::KeyTarget;
use super::state::NodeGraphState;
use super::types::{GraphEdge, GraphEdgeId, GraphNodeId};
use super::view::{NodeGraphEdgeLabelPressHandler, SharedCtx};

/// Minimum scale factor at which midpoint edge label badges are rendered.
pub(super) const EDGE_LABEL_MIN_SCALE: f32 = 0.45;

/// Hit target diameter in world points for unlabeled keyboard-focusable connection stops.
const EDGE_STOP_SIZE: f32 = 18.0;

/// Snapshot passed to custom edge label renderers (`.edge_label_view(...)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeLabelCtx {
    pub selected: bool,
    pub interactive: bool,
    pub scale: f32,
}

/// Element key assigned to a mounted midpoint edge label pill inside a [`NodeGraph`](super::NodeGraph).
pub fn edge_label_el_key(graph_key: &str, edge_id: &GraphEdgeId) -> String {
    format!("{graph_key}:edge-label:{edge_id}")
}

/// Element key assigned to an unlabeled keyboard-focusable edge stop inside a
/// [`NodeGraph`](super::NodeGraph) when `.focusable_edges(true)` is enabled.
pub fn edge_el_key(graph_key: &str, edge_id: &GraphEdgeId) -> String {
    format!("{graph_key}:edge:{edge_id}")
}

/// Resolves an edge's accessible name: its non-blank label when present, otherwise
/// `"From {source title} to {target title}"` (falling back to node IDs for blank titles).
fn edge_accessible_name(
    state: &NodeGraphState,
    node_index: &HashMap<&GraphNodeId, usize>,
    edge: &GraphEdge,
    shared: &SharedCtx,
) -> String {
    if let Some(label) = edge.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_owned();
    }
    let nodes = state.nodes();
    let from_name = node_index
        .get(&edge.from.node)
        .and_then(|&i| nodes.get(i))
        .map(|n| n.title.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| edge.from.node.as_str());
    let to_name = node_index
        .get(&edge.to.node)
        .and_then(|&i| nodes.get(i))
        .map(|n| n.title.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| edge.to.node.as_str());
    shared.label_text(NodeGraphLabel::Edge { from: from_name, to: to_name })
}

/// Minimal headless fallback pill painted solely from [`NodeGraphLook`].
pub(super) fn default_headless_edge_label(
    edge: &GraphEdge,
    ctx: EdgeLabelCtx,
    look: NodeGraphLook,
) -> El {
    let label = edge.label.as_deref().unwrap_or("");
    let border_c = if ctx.selected { look.focus_ring } else { look.edge };
    let mut pill = el()
        .center()
        .px(6.0)
        .radius(4.0)
        .fill(look.port_ring)
        .border(1.0, border_c)
        .child(text(label.to_owned()).color(look.edge_hover).nowrap().truncate().unselectable());
    if ctx.interactive {
        pill = pill.hover_border(look.focus_ring);
    }
    pill
}

fn wire_edge_select_button(
    base: El,
    edge_id: GraphEdgeId,
    name: String,
    selected: bool,
    reveal_rect: [f32; 4],
    shared: &Rc<SharedCtx>,
    look: NodeGraphLook,
) -> El {
    let press_ctx = shared.clone();
    let press_id = edge_id.clone();
    let press_name = name.clone();
    let key_ctx = shared.clone();
    let key_id = edge_id;
    let mut btn = base
        .role("button")
        .role_description(shared.label_text(NodeGraphLabel::EdgeRole))
        .label(name)
        .description(shared.label_text(NodeGraphLabel::EdgeDescription {
            read_only: shared.read_only,
        }))
        .focusable(true)
        .focus_selected(selected)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(TxHandler::from_erased(move |mut s, tx| {
            let change = {
                let graph = (press_ctx.lens)(s.reborrow());
                graph
                    .select_edge(&press_id, false)
                    .then(|| graph.selection_change())
            };
            tx.announce(
                press_ctx.label_text(NodeGraphLabel::AnnounceEdgeSelected { edge: &press_name }),
                LiveRegion::Polite,
            );
            if let Some(ch) = change {
                press_ctx.emit(&mut s, vec![ch], tx);
            }
        }))
        .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
            key_ctx.handle_key(&mut s, KeyTarget::Edge(&key_id), ev, tx)
        }));
    if shared.follow_focus {
        let focus_ctx = shared.clone();
        btn = btn.on_focus_change_handler(BoolHandler::from_erased(move |s, focused, tx| {
            if focused && tx.focus_visible() {
                (focus_ctx.lens)(s).reveal_rect(reveal_rect, tx);
            }
        }));
    }
    btn.focus_ring(look.focus_ring_width, 1.0, look.focus_ring)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_edge_overlays<'a>(
    out: &mut Vec<El>,
    state: &'a NodeGraphState,
    node_index: &HashMap<&'a GraphNodeId, usize>,
    eff_rects: &[[f32; 4]],
    visible_world: [f32; 4],
    scale: f32,
    show_labels: bool,
    focusable_edges: bool,
    on_press: Option<&NodeGraphEdgeLabelPressHandler>,
    render_label: &dyn Fn(&GraphEdge, EdgeLabelCtx) -> El,
    shared: &Rc<SharedCtx>,
    look: NodeGraphLook,
) {
    // `node_index_map()` keeps the last index on duplicate IDs; rebuild a first-match table only
    // when duplicates exist so accessible names match `state.node()` with zero cost otherwise.
    let nodes = state.nodes();
    let first_index = (node_index.len() != nodes.len()).then(|| build_node_index(nodes));
    let name_index = first_index.as_ref().unwrap_or(node_index);
    for edge in state.edges() {
        let has_label = show_labels && edge.label.is_some();
        let make_edge_stop = focusable_edges && edge.selectable;
        if !has_label && !make_edge_stop {
            continue;
        }
        let Some(mid) = state.resolve_edge_midpoint_with_rects(node_index, eff_rects, edge) else {
            continue;
        };
        let selected = state.is_edge_selected(&edge.id);
        let in_view =
            rects_intersect([mid[0] - 60.0, mid[1] - 14.0, 120.0, 28.0], visible_world);
        if !selected && !make_edge_stop && !in_view {
            continue;
        }
        if show_labels && let Some(label) = &edge.label {
            let interactive = on_press.is_some() || make_edge_stop;
            let char_count = if label.is_ascii() { label.len() } else { label.chars().count() };
            let pill_w = ((char_count as f32) * 6.5 + 14.0).clamp(32.0, 160.0);
            let pill_h = 20.0;
            let pill_rect = [mid[0] - pill_w * 0.5, mid[1] - pill_h * 0.5, pill_w, pill_h];
            let base = render_label(edge, EdgeLabelCtx { selected, interactive, scale })
                .key(edge_label_el_key(&shared.graph_key, &edge.id))
                .absolute(pill_rect[0], pill_rect[1])
                .unmirrored()
                .size(pill_w, pill_h)
                .paint_order(5);
            if let Some(cb) = on_press {
                let cb = cb.clone();
                let edge_id = edge.id.clone();
                let press_ctx = shared.clone();
                let key_ctx = shared.clone();
                let key_id = edge.id.clone();
                let accessible_name = edge_accessible_name(state, name_index, edge, shared);
                let mut pill = base
                    .role("button")
                    .role_description(shared.label_text(NodeGraphLabel::EdgeLabelRole))
                    .label(accessible_name)
                    .focusable(true)
                    .focus_selected(selected)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(TxHandler::from_erased(move |mut s, tx| {
                        if make_edge_stop {
                            let change = {
                                let graph = (press_ctx.lens)(s.reborrow());
                                graph
                                    .select_edge(&edge_id, false)
                                    .then(|| graph.selection_change())
                            };
                            if let Some(ch) = change {
                                press_ctx.emit(&mut s, vec![ch], tx);
                            }
                        }
                        cb(s, edge_id.clone(), tx);
                    }))
                    .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                        key_ctx.handle_key(&mut s, KeyTarget::Edge(&key_id), ev, tx)
                    }));
                if shared.follow_focus {
                    let focus_ctx = shared.clone();
                    pill = pill.on_focus_change_handler(BoolHandler::from_erased(
                        move |s, focused, tx| {
                            if focused && tx.focus_visible() {
                                (focus_ctx.lens)(s).reveal_rect(pill_rect, tx);
                            }
                        },
                    ));
                }
                out.push(pill.focus_ring(look.focus_ring_width, 1.0, look.focus_ring));
            } else if make_edge_stop {
                let accessible_name = edge_accessible_name(state, name_index, edge, shared);
                out.push(wire_edge_select_button(
                    base,
                    edge.id.clone(),
                    accessible_name,
                    selected,
                    pill_rect,
                    shared,
                    look,
                ));
            } else {
                out.push(base.a11y_hidden());
            }
        } else if make_edge_stop {
            let stop_rect = [
                mid[0] - EDGE_STOP_SIZE * 0.5,
                mid[1] - EDGE_STOP_SIZE * 0.5,
                EDGE_STOP_SIZE,
                EDGE_STOP_SIZE,
            ];
            let base = el()
                .key(edge_el_key(&shared.graph_key, &edge.id))
                .absolute(stop_rect[0], stop_rect[1])
                .unmirrored()
                .size(EDGE_STOP_SIZE, EDGE_STOP_SIZE)
                .radius(EDGE_STOP_SIZE * 0.5)
                .paint_order(4);
            let accessible_name = edge_accessible_name(state, name_index, edge, shared);
            out.push(wire_edge_select_button(
                base,
                edge.id.clone(),
                accessible_name,
                selected,
                stop_rect,
                shared,
                look,
            ));
        }
    }
}