//! Localisable accessible labels, descriptions, role descriptions, and live-region announcements
//! for [`NodeGraph`](super::NodeGraph) and [`ErasedNodeGraph`](super::ErasedNodeGraph).

use std::rc::Rc;

use super::navigation::ArrowKeys;
use super::types::{ConnectionError, MarqueeAction, PortDirection};
use crate::zoom_pan::WheelMode;

/// Shared label-override closure type for [`NodeGraph`](super::NodeGraph) and
/// [`ErasedNodeGraph`](super::ErasedNodeGraph).
///
/// Returning `None` or a blank (empty / whitespace-only) string keeps the default English text so
/// controls never lose their accessible names.
pub type NodeGraphLabelsFn = Rc<dyn Fn(NodeGraphLabel<'_>) -> Option<String>>;

/// Something [`NodeGraph`](super::NodeGraph) names or announces to assistive technology.
///
/// Pass a closure to [`NodeGraph::labels`](super::NodeGraph::labels) (or
/// [`NodeGraph::labels_rc`](super::NodeGraph::labels_rc)) to translate or rename any variant.
/// Returning `None` (or an empty or whitespace-only string) keeps the default English text.
///
/// ```
/// use rune_headless::node_graph::NodeGraphLabel;
///
/// let name = |label: NodeGraphLabel<'_>| -> Option<String> {
///     match label {
///         NodeGraphLabel::Canvas => Some("Graphe de nœuds".into()),
///         NodeGraphLabel::Edge { from, to } => Some(format!("De {from} vers {to}")),
///         _ => None,
///     }
/// };
/// assert_eq!(name(NodeGraphLabel::Canvas).as_deref(), Some("Graphe de nœuds"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NodeGraphLabel<'a> {
    /// Default accessible name of the canvas region when `.label(...)` is unset
    /// (English: `"Node graph"`).
    Canvas,
    /// ARIA role description for the canvas region (English: `"node graph"`).
    CanvasRole,
    /// Accessible description of the canvas region, summarizing counts and pointer/keyboard hints.
    ///
    /// When `read_only` is `true`, the default English string omits the deletion hint.
    CanvasDescription {
        nodes: usize,
        edges: usize,
        marquee_action: MarqueeAction,
        wheel_mode: WheelMode,
        read_only: bool,
    },
    /// ARIA role description for a standard graph node (English: `"graph node"`).
    NodeRole,
    /// ARIA role description for a group node (English: `"node group"`).
    GroupRole,
    /// Accessible description of a graph node or group.
    ///
    /// When `read_only` is `true`, the default English string omits the move hint.
    NodeDescription {
        ports: usize,
        selected: bool,
        arrow_keys: ArrowKeys,
        read_only: bool,
    },
    /// ARIA role description for a connection port handle (English: `"connection port"`).
    PortRole,
    /// Accessible name of a connection port handle
    /// (English: `"{label} input port"` / `"{label} output port"`).
    Port {
        label: &'a str,
        direction: PortDirection,
    },
    /// Accessible description of a connection port handle.
    ///
    /// When `read_only` is `true`, the default English string omits the connection hint.
    PortDescription {
        node: &'a str,
        data_type: Option<&'a str>,
        keyboard_target: bool,
        read_only: bool,
    },
    /// Fallback accessible name for an unlabeled edge (English: `"From {from} to {to}"`).
    Edge {
        from: &'a str,
        to: &'a str,
    },
    /// ARIA role description for a focusable edge stop (English: `"connection"`).
    EdgeRole,
    /// ARIA role description for an interactive midpoint edge label pill (English: `"edge label"`).
    EdgeLabelRole,
    /// Accessible description for a focusable edge stop.
    ///
    /// When `read_only` is `true`, the default English string omits the deletion hint.
    EdgeDescription {
        read_only: bool,
    },
    /// Live-region announcement when selecting an edge stop (English: `"Selected {edge}"`).
    AnnounceEdgeSelected {
        edge: &'a str,
    },
    /// Live-region announcement when keyboard navigation moves focus to a node
    /// (English: `"Node {title}"`).
    AnnounceNodeFocused {
        title: &'a str,
    },
    /// Live-region announcement when `Escape` cancels an active graph interaction
    /// (English: `"Cancelled graph interaction"`).
    AnnounceInteractionCancelled,
    /// Live-region announcement when `Escape` exits box-zoom mode
    /// (English: `"Exited box zoom mode"`).
    AnnounceBoxZoomExited,
    /// Live-region announcement when `Escape` clears the selection
    /// (English: `"Cleared selection"`).
    AnnounceSelectionCleared,
    /// Live-region announcement after selecting all items (English: `"Selected {count} items"`).
    AnnounceSelectedCount {
        count: usize,
    },
    /// Live-region announcement after deleting the selection (English: `"Deleted selection"`).
    AnnounceSelectionDeleted,
    /// Live-region announcement when a connection is created (English: `"Connected ports"`).
    AnnounceConnected,
    /// Live-region announcement when starting a keyboard connection from `port`.
    AnnounceConnectionStarted {
        port: &'a str,
    },
    /// Live-region announcement when cancelling a keyboard connection
    /// (English: `"Cancelled connection"`).
    AnnounceConnectionCancelled,
    /// Live-region announcement when a custom connection validator rejects a connection
    /// (English: `"Connection rejected"`).
    AnnounceConnectionRejected,
    /// Live-region announcement when built-in validation rejects a connection
    /// (English: `"Cannot connect: {error}"`).
    AnnounceConnectionError {
        error: &'a ConnectionError,
    },
}

/// Resolves `label` through `namer`, falling back to [`default_label`] when `namer` is absent or
/// returns `None` or a blank string.
pub(super) fn resolve_label(
    namer: Option<&NodeGraphLabelsFn>,
    label: NodeGraphLabel<'_>,
) -> String {
    namer
        .and_then(|f| f(label))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_label(label))
}

/// Default English string for `label`.
pub(super) fn default_label(label: NodeGraphLabel<'_>) -> String {
    match label {
        NodeGraphLabel::Canvas => "Node graph".into(),
        NodeGraphLabel::CanvasRole => "node graph".into(),
        NodeGraphLabel::CanvasDescription {
            nodes,
            edges,
            marquee_action,
            wheel_mode,
            read_only,
        } => {
            let marquee_hint = match marquee_action {
                MarqueeAction::Select => "Shift+drag to box select",
                MarqueeAction::Zoom => "Shift+drag to box zoom",
            };
            let wheel_hint = match wheel_mode {
                WheelMode::Pan => "Ctrl/Cmd+scroll to zoom",
                WheelMode::Zoom => "Scroll to zoom, Shift/Ctrl/Cmd+scroll to pan",
            };
            if read_only {
                format!("{nodes} nodes, {edges} edges. Drag to pan, {marquee_hint}, {wheel_hint}.")
            } else {
                format!(
                    "{nodes} nodes, {edges} edges. Drag to pan, {marquee_hint}, {wheel_hint}, Delete to remove selection."
                )
            }
        }
        NodeGraphLabel::NodeRole => "graph node".into(),
        NodeGraphLabel::GroupRole => "node group".into(),
        NodeGraphLabel::NodeDescription { ports, selected, arrow_keys, read_only } => {
            let nav_hint = match (arrow_keys, read_only) {
                (ArrowKeys::Nudge, true) => "Use brackets to switch nodes.",
                (ArrowKeys::Focus, true) => "Use arrow keys or brackets to switch nodes.",
                (ArrowKeys::Nudge, false) => "Use arrow keys to move, brackets to switch nodes.",
                (ArrowKeys::Focus, false) => {
                    "Use arrow keys or brackets to switch nodes, Alt+arrow keys to move."
                }
            };
            let selected_suffix = if selected { ", selected" } else { "" };
            format!("{ports} ports{selected_suffix}. {nav_hint}")
        }
        NodeGraphLabel::PortRole => "connection port".into(),
        NodeGraphLabel::Port { label, direction } => {
            let dir_name = match direction {
                PortDirection::Input => "input",
                PortDirection::Output => "output",
            };
            [label, " ", dir_name, " port"].concat()
        }
        NodeGraphLabel::PortDescription { node, data_type, keyboard_target, read_only } => {
            let hint = if read_only {
                "."
            } else if keyboard_target {
                ". Press Enter or Space to complete connection."
            } else {
                ". Drag or press Enter to connect."
            };
            let type_len = data_type.map_or(0, |t| 7 + t.len());
            let mut out = String::with_capacity(8 + node.len() + type_len + hint.len());
            out.push_str("On node ");
            out.push_str(node);
            if let Some(t) = data_type {
                out.push_str(", type ");
                out.push_str(t);
            }
            out.push_str(hint);
            out
        }
        NodeGraphLabel::Edge { from, to } => format!("From {from} to {to}"),
        NodeGraphLabel::EdgeRole => "connection".into(),
        NodeGraphLabel::EdgeLabelRole => "edge label".into(),
        NodeGraphLabel::EdgeDescription { read_only } => {
            if read_only {
                "Press Enter or Space to select.".into()
            } else {
                "Press Enter or Space to select, Delete to remove.".into()
            }
        }
        NodeGraphLabel::AnnounceEdgeSelected { edge } => format!("Selected {edge}"),
        NodeGraphLabel::AnnounceNodeFocused { title } => format!("Node {title}"),
        NodeGraphLabel::AnnounceInteractionCancelled => "Cancelled graph interaction".into(),
        NodeGraphLabel::AnnounceBoxZoomExited => "Exited box zoom mode".into(),
        NodeGraphLabel::AnnounceSelectionCleared => "Cleared selection".into(),
        NodeGraphLabel::AnnounceSelectedCount { count } => format!("Selected {count} items"),
        NodeGraphLabel::AnnounceSelectionDeleted => "Deleted selection".into(),
        NodeGraphLabel::AnnounceConnected => "Connected ports".into(),
        NodeGraphLabel::AnnounceConnectionStarted { port } => format!(
            "Started connection from {port}. Focus a target port and press Enter, or Escape to cancel."
        ),
        NodeGraphLabel::AnnounceConnectionCancelled => "Cancelled connection".into(),
        NodeGraphLabel::AnnounceConnectionRejected => "Connection rejected".into(),
        NodeGraphLabel::AnnounceConnectionError { error } => format!("Cannot connect: {error}"),
    }
}
