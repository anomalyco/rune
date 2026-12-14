//! Explicit interaction state machine and keyboard decoder for [`NodeGraph`](super::NodeGraph).

use rune::machine::Effects;
use rune::{Key, KeyEvent};

use super::geometry::normalize_rect;
use super::navigation::ArrowKeys;
use super::types::{GraphNodeId, PortEndpoint};
use crate::zoom_pan::{DRAG_THRESHOLD, ZoomPanKeyAction, ZoomPanView, decode_zoom_pan_key};

/// Active interaction mode of a [`NodeGraphState`](super::NodeGraphState).
///
/// Only the data valid for the active mode exists in memory — no parallel booleans or loose
/// option fields encode the interaction state.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum NodeGraphPhase {
    #[default]
    Idle,
    /// Pointer pressed on the empty canvas background without Shift (pans after threshold,
    /// fits on double-click, clears/selects edge on plain click).
    Panning {
        before: ZoomPanView,
        travel: [f32; 2],
        moved: bool,
        down_world: [f32; 2],
        additive: bool,
    },
    /// Pointer dragging one or more nodes (committed as a single undoable edit on release).
    DraggingNodes {
        anchor: GraphNodeId,
        /// `(node_id, starting_local_position)` for each root-most moving node.
        origins: Vec<(GraphNodeId, [f32; 2])>,
        /// World-space offset applied to every entry in `origins`.
        delta: [f32; 2],
        moved: bool,
        /// Highlighted candidate parent group under the pointer when accepted by the validator.
        drop_target: Option<GraphNodeId>,
    },
    /// Pointer dragging a draft connection wire starting from `from`.
    Connecting {
        from: PortEndpoint,
        cursor_world: [f32; 2],
        target: Option<PortEndpoint>,
        valid: bool,
    },
    /// Keyboard-initiated connection awaiting activation of a destination port (or `Escape`).
    KeyboardConnecting {
        from: PortEndpoint,
    },
    /// `Shift` + drag marquee box selection on the canvas background.
    Marquee {
        start_world: [f32; 2],
        current_world: [f32; 2],
        additive: bool,
    },
}

impl NodeGraphPhase {
    /// True while actively panning the background after exceeding the drag threshold.
    pub fn is_panning(&self) -> bool {
        matches!(self, Self::Panning { moved: true, .. })
    }

    /// True while actively dragging nodes past the drag threshold.
    pub fn is_dragging_nodes(&self) -> bool {
        matches!(self, Self::DraggingNodes { moved: true, .. })
    }

    /// Returns the active wire drag's origin endpoint, if connecting by pointer or keyboard.
    pub fn connecting_from(&self) -> Option<&PortEndpoint> {
        match self {
            Self::Connecting { from, .. } | Self::KeyboardConnecting { from } => Some(from),
            _ => None,
        }
    }

    /// Returns the currently highlighted drop-target group during a node drag, if any.
    pub fn drop_target(&self) -> Option<&GraphNodeId> {
        match self {
            Self::DraggingNodes { drop_target, moved: true, .. } => drop_target.as_ref(),
            _ => None,
        }
    }
}

/// Input event fed into [`step_phase`].
#[derive(Clone, Debug, PartialEq)]
pub enum NodeGraphEvent {
    BgDown {
        view: ZoomPanView,
        world: [f32; 2],
        marquee: bool,
        additive: bool,
    },
    BgMove {
        travel: [f32; 2],
        world: [f32; 2],
    },
    BgUp {
        clicks: u32,
    },
    BgCancel,

    NodeDown {
        anchor: GraphNodeId,
        origins: Vec<(GraphNodeId, [f32; 2])>,
    },
    NodeMove {
        travel_px: [f32; 2],
        world_delta: [f32; 2],
    },
    /// Updates the live validated drop-target group highlight during a node drag.
    SetDropTarget(Option<GraphNodeId>),
    NodeUp,
    NodeCancel,

    PortDragDown {
        from: PortEndpoint,
        world: [f32; 2],
    },
    PortDragMove {
        world: [f32; 2],
        target: Option<PortEndpoint>,
        valid: bool,
    },
    PortDragUp,
    PortDragCancel,

    StartKeyboardConnect {
        from: PortEndpoint,
    },
    CancelInteraction,
}

/// Side effect emitted by [`step_phase`] for the caller/state layer to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeGraphEffect {
    Pan { delta: [f32; 2], live_only: bool },
    RestoreView(ZoomPanView),
    FitGraph,
    ClickBackground { world: [f32; 2], additive: bool },
    MoveBegin { origins: Vec<(GraphNodeId, [f32; 2])>, delta: [f32; 2] },
    MoveUpdate { origins: Vec<(GraphNodeId, [f32; 2])>, delta: [f32; 2] },
    MoveCommit { origins: Vec<(GraphNodeId, [f32; 2])>, delta: [f32; 2] },
    MoveCancel { origins: Vec<(GraphNodeId, [f32; 2])> },
    Connect { from: PortEndpoint, to: PortEndpoint },
    MarqueeCommit { world_rect: [f32; 4], additive: bool },
    SyncOverlay,
}

/// Advances `phase` deterministically for `event` using [`DRAG_THRESHOLD`].
pub fn step_phase(phase: &mut NodeGraphPhase, event: NodeGraphEvent) -> Effects<NodeGraphEffect> {
    let prev = std::mem::take(phase);
    match (prev, event) {
        (_, NodeGraphEvent::BgDown { view: _, world, marquee: true, additive }) => {
            *phase = NodeGraphPhase::Marquee {
                start_world: world,
                current_world: world,
                additive,
            };
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (_, NodeGraphEvent::BgDown { view, world, marquee: false, additive }) => {
            *phase = NodeGraphPhase::Panning {
                before: view,
                travel: [0.0, 0.0],
                moved: false,
                down_world: world,
                additive,
            };
            Effects::none()
        }
        (
            NodeGraphPhase::Panning { before, travel, moved, down_world, additive },
            NodeGraphEvent::BgMove { travel: to, .. },
        ) => {
            let delta = [to[0] - travel[0], to[1] - travel[1]];
            if delta == [0.0, 0.0] || (!moved && to[0].hypot(to[1]) < DRAG_THRESHOLD) {
                *phase = NodeGraphPhase::Panning { before, travel, moved, down_world, additive };
                return Effects::none();
            }
            let live_only = moved;
            *phase = NodeGraphPhase::Panning {
                before,
                travel: to,
                moved: true,
                down_world,
                additive,
            };
            Effects::one(NodeGraphEffect::Pan { delta, live_only })
        }
        (
            NodeGraphPhase::Marquee { start_world, additive, .. },
            NodeGraphEvent::BgMove { world, .. },
        ) => {
            *phase = NodeGraphPhase::Marquee { start_world, current_world: world, additive };
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (
            NodeGraphPhase::Panning { moved, down_world, additive, .. },
            NodeGraphEvent::BgUp { clicks },
        ) => {
            if !moved && clicks == 2 {
                Effects::one(NodeGraphEffect::FitGraph)
            } else if !moved {
                Effects::one(NodeGraphEffect::ClickBackground { world: down_world, additive })
            } else {
                Effects::none()
            }
        }
        (
            NodeGraphPhase::Marquee { start_world, current_world, additive },
            NodeGraphEvent::BgUp { .. },
        ) => {
            let world_rect = normalize_rect(start_world, current_world);
            Effects::two(
                NodeGraphEffect::MarqueeCommit { world_rect, additive },
                NodeGraphEffect::SyncOverlay,
            )
        }
        (NodeGraphPhase::Panning { before, moved: true, .. }, NodeGraphEvent::BgCancel) => {
            Effects::one(NodeGraphEffect::RestoreView(before))
        }
        (NodeGraphPhase::Panning { moved: false, .. }, NodeGraphEvent::BgCancel | NodeGraphEvent::CancelInteraction) => {
            Effects::none()
        }
        (NodeGraphPhase::Marquee { .. }, NodeGraphEvent::BgCancel) => {
            Effects::one(NodeGraphEffect::SyncOverlay)
        }

        (_, NodeGraphEvent::NodeDown { anchor, origins }) => {
            *phase = NodeGraphPhase::DraggingNodes {
                anchor,
                origins,
                delta: [0.0, 0.0],
                moved: false,
                drop_target: None,
            };
            Effects::none()
        }
        (
            NodeGraphPhase::DraggingNodes { anchor, origins, delta, moved, drop_target },
            NodeGraphEvent::NodeMove { travel_px, world_delta },
        ) => {
            if !moved && travel_px[0].hypot(travel_px[1]) < DRAG_THRESHOLD {
                *phase =
                    NodeGraphPhase::DraggingNodes { anchor, origins, delta, moved, drop_target };
                return Effects::none();
            }
            if moved && world_delta == delta {
                *phase =
                    NodeGraphPhase::DraggingNodes { anchor, origins, delta, moved, drop_target };
                return Effects::none();
            }
            let origins_out = origins.clone();
            *phase = NodeGraphPhase::DraggingNodes {
                anchor,
                origins,
                delta: world_delta,
                moved: true,
                drop_target,
            };
            if moved {
                Effects::one(NodeGraphEffect::MoveUpdate {
                    origins: origins_out,
                    delta: world_delta,
                })
            } else {
                Effects::one(NodeGraphEffect::MoveBegin {
                    origins: origins_out,
                    delta: world_delta,
                })
            }
        }
        (
            NodeGraphPhase::DraggingNodes { anchor, origins, delta, moved: true, drop_target },
            NodeGraphEvent::SetDropTarget(next_target),
        ) => {
            let changed = drop_target != next_target;
            *phase = NodeGraphPhase::DraggingNodes {
                anchor,
                origins,
                delta,
                moved: true,
                drop_target: next_target,
            };
            if changed {
                Effects::one(NodeGraphEffect::SyncOverlay)
            } else {
                Effects::none()
            }
        }
        (NodeGraphPhase::DraggingNodes { origins, delta, moved: true, .. }, NodeGraphEvent::NodeUp) => {
            Effects::one(NodeGraphEffect::MoveCommit { origins, delta })
        }
        (
            NodeGraphPhase::DraggingNodes { moved: false, .. },
            NodeGraphEvent::NodeUp | NodeGraphEvent::NodeCancel | NodeGraphEvent::CancelInteraction,
        ) => Effects::none(),
        (
            NodeGraphPhase::DraggingNodes { origins, moved: true, .. },
            NodeGraphEvent::NodeCancel | NodeGraphEvent::CancelInteraction,
        ) => Effects::one(NodeGraphEffect::MoveCancel { origins }),

        (_, NodeGraphEvent::PortDragDown { from, world }) => {
            *phase = NodeGraphPhase::Connecting {
                from,
                cursor_world: world,
                target: None,
                valid: false,
            };
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (
            NodeGraphPhase::Connecting { from, .. },
            NodeGraphEvent::PortDragMove { world, target, valid },
        ) => {
            *phase = NodeGraphPhase::Connecting { from, cursor_world: world, target, valid };
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (
            NodeGraphPhase::Connecting { from, target: Some(to), valid: true, .. },
            NodeGraphEvent::PortDragUp,
        ) => Effects::two(
            NodeGraphEffect::Connect { from, to },
            NodeGraphEffect::SyncOverlay,
        ),
        (
            NodeGraphPhase::Connecting { .. },
            NodeGraphEvent::PortDragUp | NodeGraphEvent::PortDragCancel | NodeGraphEvent::CancelInteraction,
        ) => Effects::one(NodeGraphEffect::SyncOverlay),

        (_, NodeGraphEvent::StartKeyboardConnect { from }) => {
            *phase = NodeGraphPhase::KeyboardConnecting { from };
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (NodeGraphPhase::KeyboardConnecting { .. }, NodeGraphEvent::CancelInteraction) => {
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (NodeGraphPhase::Panning { before, moved: true, .. }, NodeGraphEvent::CancelInteraction) => {
            Effects::one(NodeGraphEffect::RestoreView(before))
        }
        (NodeGraphPhase::Marquee { .. }, NodeGraphEvent::CancelInteraction) => {
            Effects::one(NodeGraphEffect::SyncOverlay)
        }
        (NodeGraphPhase::Idle, _) => Effects::none(),
        (other, _) => {
            *phase = other;
            Effects::none()
        }
    }
}

/// High-level keyboard action decoded from a focused node graph pane or node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeGraphKeyAction {
    Zoom(ZoomPanKeyAction),
    DeleteSelection,
    SelectAll,
    Escape,
    /// Activate the currently focused node (`Enter`).
    ActivateNode,
    /// Arrow-key nudge direction `(dx, dy)` in `{-1, 0, 1}` plus `coarse` (`Shift`).
    Nudge { dx: i8, dy: i8, coarse: bool },
    /// Move focus spatially to the nearest node in direction `(dx, dy)` in `{-1, 0, 1}`.
    FocusNode { dx: i8, dy: i8 },
    /// Move focus to the next (`forward = true`) or previous (`forward = false`) node.
    CycleNode { forward: bool },
}

/// Decodes standard node graph keyboard shortcuts using the default [`ArrowKeys::Nudge`] policy.
pub fn decode_node_graph_key(ev: &KeyEvent) -> Option<NodeGraphKeyAction> {
    decode_node_graph_key_with(ev, ArrowKeys::Nudge)
}

/// Decodes standard node graph keyboard shortcuts under the given [`ArrowKeys`] policy.
pub fn decode_node_graph_key_with(
    ev: &KeyEvent,
    arrow_keys: ArrowKeys,
) -> Option<NodeGraphKeyAction> {
    if let Some(zoom) = decode_zoom_pan_key(ev) {
        return Some(NodeGraphKeyAction::Zoom(zoom));
    }
    let m = ev.mods;
    let arrow_dir = match &ev.key {
        Key::Left => Some((-1_i8, 0_i8)),
        Key::Right => Some((1_i8, 0_i8)),
        Key::Up => Some((0_i8, -1_i8)),
        Key::Down => Some((0_i8, 1_i8)),
        _ => None,
    };
    if let Some((dx, dy)) = arrow_dir {
        if !m.cmd && !m.ctrl && !m.logo {
            return match arrow_keys {
                ArrowKeys::Nudge if !m.alt => {
                    Some(NodeGraphKeyAction::Nudge { dx, dy, coarse: m.shift })
                }
                ArrowKeys::Focus if m.alt => {
                    Some(NodeGraphKeyAction::Nudge { dx, dy, coarse: m.shift })
                }
                ArrowKeys::Focus if !m.alt && !m.shift => {
                    Some(NodeGraphKeyAction::FocusNode { dx, dy })
                }
                _ => None,
            };
        }
        return None;
    }
    if m.alt {
        return None;
    }
    match &ev.key {
        Key::Delete | Key::Backspace if !m.cmd && !m.ctrl && !m.logo => {
            Some(NodeGraphKeyAction::DeleteSelection)
        }
        Key::Escape => Some(NodeGraphKeyAction::Escape),
        Key::Enter if !m.cmd && !m.ctrl && !m.logo && !m.shift => {
            Some(NodeGraphKeyAction::ActivateNode)
        }
        Key::Command('a') => Some(NodeGraphKeyAction::SelectAll),
        Key::Text(t) if (m.cmd || m.ctrl) && t.eq_ignore_ascii_case("a") => {
            Some(NodeGraphKeyAction::SelectAll)
        }
        Key::Text(t) if !m.cmd && !m.ctrl && !m.logo && t == "]" => {
            Some(NodeGraphKeyAction::CycleNode { forward: true })
        }
        Key::Text(t) if !m.cmd && !m.ctrl && !m.logo && t == "[" => {
            Some(NodeGraphKeyAction::CycleNode { forward: false })
        }
        _ => None,
    }
}
