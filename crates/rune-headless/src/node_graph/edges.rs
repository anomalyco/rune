//! Midpoint edge label pill positioning, culling, and keyboard/pointer activation wiring.

use std::collections::HashMap;

use rune::{Cursor, El, Tx, el, text};

use super::geometry::rects_intersect;
use super::look::NodeGraphLook;
use super::state::NodeGraphState;
use super::types::{GraphEdge, GraphEdgeId, GraphNodeId};
use super::view::EdgeLabelPressCallback;

/// Minimum scale factor at which midpoint edge label badges are rendered.
pub(super) const EDGE_LABEL_MIN_SCALE: f32 = 0.45;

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

#[allow(clippy::too_many_arguments)]
pub(super) fn push_edge_labels<S: 'static>(
    out: &mut Vec<El>,
    state: &NodeGraphState,
    node_index: &HashMap<&GraphNodeId, usize>,
    eff_rects: &[[f32; 4]],
    graph_key: &str,
    visible_world: [f32; 4],
    scale: f32,
    on_press: Option<&EdgeLabelPressCallback<S>>,
    render_label: &dyn Fn(&GraphEdge, EdgeLabelCtx) -> El,
    look: NodeGraphLook,
) {
    for edge in state.edges() {
        let Some(label) = &edge.label else {
            continue;
        };
        let Some(mid) = state.resolve_edge_midpoint_with_rects(node_index, eff_rects, edge) else {
            continue;
        };
        if !rects_intersect([mid[0] - 60.0, mid[1] - 14.0, 120.0, 28.0], visible_world) {
            continue;
        }
        let selected = state.is_edge_selected(&edge.id);
        let interactive = on_press.is_some();
        let char_count = if label.is_ascii() { label.len() } else { label.chars().count() };
        let pill_w = ((char_count as f32) * 6.5 + 14.0).clamp(32.0, 160.0);
        let pill_h = 20.0;
        let base = render_label(edge, EdgeLabelCtx { selected, interactive, scale })
            .key(edge_label_el_key(graph_key, &edge.id))
            .absolute(mid[0] - pill_w * 0.5, mid[1] - pill_h * 0.5)
            .size(pill_w, pill_h)
            .paint_order(5);
        if let Some(cb) = on_press {
            let cb = cb.clone();
            let edge_id = edge.id.clone();
            let pill = base
                .role("button")
                .role_description("edge label")
                .label(label.clone())
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut S, tx: &mut Tx| cb(s, edge_id.clone(), tx))
                .focus_ring(look.focus_ring_width, 1.0, look.focus_ring);
            out.push(pill);
        } else {
            out.push(base.a11y_hidden());
        }
    }
}