//! Keyboard navigation policy ([`ArrowKeys`]), spatial nearest-node search, viewport reveal
//! panning ([`NodeGraphState::reveal_rect`], [`NodeGraphState::reveal_node`]), and shared key
//! dispatch for [`NodeGraph`](super::NodeGraph).

use rune::{KeyEvent, LiveRegion, StateAccess, Tx};

use super::labels::NodeGraphLabel;
use super::machine::{NodeGraphKeyAction, NodeGraphPhase, decode_node_graph_key_with};
use super::ports::node_el_key;
use super::state::NodeGraphState;
use super::types::{COARSE_NUDGE_MULTIPLIER, GraphEdgeId, GraphNodeId, NodeGraphChange};
use super::view::SharedCtx;
use crate::zoom_pan::{ZOOM_STEP, ZoomPanKeyAction};

/// Default viewport margin in screen points preserved around a revealed node or rectangle.
pub const DEFAULT_REVEAL_MARGIN: f32 = 24.0;

/// Policy controlling what plain arrow keys do while a [`NodeGraph`](super::NodeGraph) or node
/// has keyboard focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArrowKeys {
    /// Plain arrow keys nudge the selected node(s); `Shift` multiplies by
    /// [`COARSE_NUDGE_MULTIPLIER`] (default).
    #[default]
    Nudge,
    /// Plain arrow keys move keyboard focus and selection spatially to the nearest node in that
    /// direction; `Alt`/`Option` + arrow keys nudge the selected node(s) (with `Shift` for the
    /// coarse step).
    Focus,
}

/// Identifies which interactive element received a keyboard event inside a [`NodeGraph`](super::NodeGraph).
#[derive(Clone, Copy, Debug)]
pub(super) enum KeyTarget<'a> {
    Canvas,
    Node(&'a GraphNodeId),
    Port(&'a GraphNodeId),
    Edge(&'a GraphEdgeId),
}

/// Minimum 1D screen-point shift bringing `[min, max]` inside `[0, viewport]` with `margin`.
fn reveal_axis_delta(min: f32, max: f32, viewport: f32, margin: f32) -> f32 {
    let span = max - min;
    let m = margin.clamp(0.0, viewport * 0.5);
    let lo = m;
    let hi = viewport - m;
    let band = hi - lo;
    let delta = if span <= band {
        if min < lo {
            lo - min
        } else if max > hi {
            hi - max
        } else {
            0.0
        }
    } else if span <= viewport {
        if min < 0.0 {
            -min
        } else if max > viewport {
            viewport - max
        } else {
            0.0
        }
    } else if min > 0.0 {
        -min
    } else if max < viewport {
        viewport - max
    } else {
        0.0
    };
    if delta.abs() < 1e-3 { 0.0 } else { delta }
}

impl NodeGraphState {
    /// Pans the camera by the minimum screen delta needed so world-space `rect` (`[x, y, w, h]`)
    /// is fully visible inside the viewport with [`DEFAULT_REVEAL_MARGIN`] screen points of
    /// breathing room, without changing zoom.
    ///
    /// Returns `true` if the camera panned, or `false` if `rect` was already visible (or the
    /// viewport has not been measured yet).
    pub fn reveal_rect(&mut self, rect: [f32; 4], tx: &mut Tx) -> bool {
        self.reveal_rect_with_margin(rect, DEFAULT_REVEAL_MARGIN, tx)
    }

    /// Like [`Self::reveal_rect`], using an explicit screen-point `margin`.
    pub fn reveal_rect_with_margin(&mut self, rect: [f32; 4], margin: f32, tx: &mut Tx) -> bool {
        if !rect.iter().all(|v| v.is_finite()) {
            return false;
        }
        let viewport = self.camera.geom().viewport;
        if !viewport[0].is_finite()
            || !viewport[1].is_finite()
            || viewport[0] <= 0.0
            || viewport[1] <= 0.0
        {
            return false;
        }
        let m = if margin.is_finite() { margin.max(0.0) } else { 0.0 };
        let tl = self.world_to_screen([rect[0], rect[1]]);
        let br = self.world_to_screen([rect[0] + rect[2].max(0.0), rect[1] + rect[3].max(0.0)]);
        let min_x = tl[0].min(br[0]);
        let max_x = tl[0].max(br[0]);
        let min_y = tl[1].min(br[1]);
        let max_y = tl[1].max(br[1]);
        let dx = reveal_axis_delta(min_x, max_x, viewport[0], m);
        let dy = reveal_axis_delta(min_y, max_y, viewport[1], m);
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        let moved = self.camera.pan_by([dx, dy], tx);
        if moved {
            self.sync_live_shapes();
        }
        moved
    }

    /// Pans the camera by the minimum delta needed so node `id` is fully visible with
    /// [`DEFAULT_REVEAL_MARGIN`] screen points of breathing room, without changing zoom.
    ///
    /// Returns `true` if the camera panned, or `false` if `id` does not exist or is already
    /// visible.
    pub fn reveal_node(&mut self, id: &GraphNodeId, tx: &mut Tx) -> bool {
        let Some(rect) = self.effective_node_rect(id) else {
            return false;
        };
        self.reveal_rect(rect, tx)
    }

    /// Finds the nearest node whose centre lies strictly in direction `(dx, dy)` from `from`,
    /// penalizing perpendicular offset and breaking ties deterministically by insertion order.
    pub fn nearest_node_in_direction(
        &self,
        from: &GraphNodeId,
        dx: i8,
        dy: i8,
    ) -> Option<GraphNodeId> {
        let len = f32::from(dx).hypot(f32::from(dy));
        if len < f32::EPSILON {
            return None;
        }
        let ux = f32::from(dx) / len;
        let uy = f32::from(dy) / len;
        let from_idx = self.nodes.iter().position(|n| &n.id == from)?;
        let rects = self.compute_effective_rects();
        let fr = rects[from_idx];
        let fx = fr[0] + fr[2] * 0.5;
        let fy = fr[1] + fr[3] * 0.5;

        let mut best: Option<(usize, f32, f32)> = None;
        for (idx, (node, rect)) in self.nodes.iter().zip(rects.iter()).enumerate() {
            if idx == from_idx || !node.selectable {
                continue;
            }
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            let vx = cx - fx;
            let vy = cy - fy;
            let along = vx * ux + vy * uy;
            if along <= 1e-3 {
                continue;
            }
            let perp = (vx * -uy + vy * ux).abs();
            let score = along.hypot(perp * 2.0);
            let better = match best {
                None => true,
                Some((_, best_score, best_perp)) => {
                    score < best_score - 1e-4
                        || ((score - best_score).abs() <= 1e-4 && perp < best_perp - 1e-4)
                }
            };
            if better {
                best = Some((idx, score, perp));
            }
        }
        best.map(|(idx, _, _)| self.nodes[idx].id.clone())
    }
}

impl SharedCtx {
    fn focus_and_select_node(&self, state: &mut StateAccess<'_>, next: GraphNodeId, tx: &mut Tx) {
        let (ch, title) = {
            let graph = (self.lens)(state.reborrow());
            let changed = graph.select_node(&next, false);
            let ch = changed.then(|| graph.selection_change());
            if self.follow_focus {
                graph.reveal_node(&next, tx);
            }
            let title = graph.node(&next).map(|n| n.title.clone()).unwrap_or_default();
            (ch, title)
        };
        tx.focus(node_el_key(&self.graph_key, &next), true);
        if !title.is_empty() {
            tx.announce(
                self.label_text(NodeGraphLabel::AnnounceNodeFocused { title: &title }),
                LiveRegion::Polite,
            );
        }
        if let Some(ch) = ch {
            self.emit(state, vec![ch], tx);
        }
    }

    pub(super) fn handle_key(
        &self,
        state: &mut StateAccess<'_>,
        target: KeyTarget<'_>,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(action) = decode_node_graph_key_with(ev, self.arrow_keys) else {
            return false;
        };
        let focused_node = match target {
            KeyTarget::Node(id) | KeyTarget::Port(id) => Some(id),
            KeyTarget::Canvas | KeyTarget::Edge(_) => None,
        };
        match action {
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::ZoomIn) => {
                let graph = (self.lens)(state.reborrow());
                graph.camera_mut().zoom_by(ZOOM_STEP, tx);
                graph.sync_live_shapes();
                true
            }
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::ZoomOut) => {
                let graph = (self.lens)(state.reborrow());
                graph.camera_mut().zoom_by(1.0 / ZOOM_STEP, tx);
                graph.sync_live_shapes();
                true
            }
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::Fit) => {
                (self.lens)(state.reborrow()).fit_graph(tx);
                true
            }
            NodeGraphKeyAction::Escape => {
                let result = {
                    let graph = (self.lens)(state.reborrow());
                    if !matches!(graph.phase(), NodeGraphPhase::Idle) {
                        let changes = graph.cancel_interaction(tx);
                        graph.set_box_zoom_mode(false);
                        Some((changes, NodeGraphLabel::AnnounceInteractionCancelled))
                    } else if graph.box_zoom_mode() {
                        graph.set_box_zoom_mode(false);
                        Some((Vec::new(), NodeGraphLabel::AnnounceBoxZoomExited))
                    } else if graph.clear_selection() {
                        Some((
                            vec![graph.selection_change()],
                            NodeGraphLabel::AnnounceSelectionCleared,
                        ))
                    } else {
                        None
                    }
                };
                if let Some((changes, msg)) = result {
                    tx.announce(self.label_text(msg), LiveRegion::Polite);
                    self.emit(state, changes, tx);
                    true
                } else {
                    false
                }
            }
            NodeGraphKeyAction::SelectAll => {
                let selected = {
                    let graph = (self.lens)(state.reborrow());
                    if graph.select_all() {
                        let count = graph.selected_nodes().len() + graph.selected_edges().len();
                        Some((count, graph.selection_change()))
                    } else {
                        None
                    }
                };
                if let Some((count, ch)) = selected {
                    tx.announce(
                        self.label_text(NodeGraphLabel::AnnounceSelectedCount { count }),
                        LiveRegion::Polite,
                    );
                    self.emit(state, vec![ch], tx);
                }
                true
            }
            NodeGraphKeyAction::DeleteSelection => {
                if self.read_only {
                    return matches!(target, KeyTarget::Edge(_));
                }
                let changes = match target {
                    KeyTarget::Edge(edge_id) => {
                        let graph = (self.lens)(state.reborrow());
                        if graph.is_edge_selected(edge_id) {
                            let removed = graph.remove_edges(&[edge_id.clone()]);
                            if removed.is_empty() {
                                Vec::new()
                            } else {
                                vec![
                                    NodeGraphChange::RemoveEdges { ids: removed },
                                    graph.selection_change(),
                                ]
                            }
                        } else if graph.edge(edge_id).is_some_and(|e| e.selectable) {
                            let removed = graph.remove_edges(&[edge_id.clone()]);
                            if removed.is_empty() {
                                Vec::new()
                            } else {
                                vec![NodeGraphChange::RemoveEdges { ids: removed }]
                            }
                        } else {
                            Vec::new()
                        }
                    }
                    KeyTarget::Canvas | KeyTarget::Node(_) | KeyTarget::Port(_) => {
                        (self.lens)(state.reborrow()).delete_selection()
                    }
                };
                if changes.is_empty() {
                    return matches!(target, KeyTarget::Edge(_));
                }
                tx.focus(self.graph_key.clone(), true);
                tx.announce(
                    self.label_text(NodeGraphLabel::AnnounceSelectionDeleted),
                    LiveRegion::Polite,
                );
                self.emit(state, changes, tx);
                true
            }
            NodeGraphKeyAction::ActivateNode => {
                let KeyTarget::Node(nid) = target else {
                    return false;
                };
                if !tx.key_on_focused() {
                    return false;
                }
                let Some(cb) = &self.on_node_activate else {
                    return false;
                };
                if !matches!((self.lens)(state.reborrow()).phase(), NodeGraphPhase::Idle) {
                    return false;
                }
                cb(state.reborrow(), nid.clone(), tx);
                true
            }
            NodeGraphKeyAction::Nudge { dx, dy, coarse } => {
                if self.read_only {
                    return false;
                }
                let change = {
                    let graph = (self.lens)(state.reborrow());
                    if graph.selected_nodes().is_empty()
                        && let Some(nid) = focused_node
                    {
                        graph.select_node(nid, false);
                    }
                    let (base_x, base_y) = match graph.snap_grid_xy() {
                        Some([sx, sy]) => (
                            if sx > 0.0 { sx } else { self.nudge_step },
                            if sy > 0.0 { sy } else { self.nudge_step },
                        ),
                        None => (self.nudge_step, self.nudge_step),
                    };
                    let mult = if coarse { COARSE_NUDGE_MULTIPLIER } else { 1.0 };
                    graph.nudge_selection([dx as f32 * base_x * mult, dy as f32 * base_y * mult])
                };
                if let Some(change) = change {
                    tx.instant();
                    self.emit(state, vec![change], tx);
                    true
                } else {
                    false
                }
            }
            NodeGraphKeyAction::FocusNode { dx, dy } => {
                let next = {
                    let graph = (self.lens)(state.reborrow());
                    let anchor = focused_node.or_else(|| graph.selected_nodes().iter().next());
                    match anchor {
                        Some(from) => graph.nearest_node_in_direction(from, dx, dy),
                        None => graph.nodes().iter().find(|n| n.selectable).map(|n| n.id.clone()),
                    }
                };
                if let Some(next) = next {
                    self.focus_and_select_node(state, next, tx);
                }
                true
            }
            NodeGraphKeyAction::CycleNode { forward } => {
                let next = {
                    let graph = (self.lens)(state.reborrow());
                    let anchor = focused_node.or_else(|| graph.selected_nodes().iter().next());
                    graph.adjacent_node_id(anchor, forward)
                };
                let Some(next) = next else {
                    return false;
                };
                self.focus_and_select_node(state, next, tx);
                true
            }
        }
    }
}