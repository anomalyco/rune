//! Localisable accessible labels, descriptions, role descriptions, and live-region announcements
//! for [`NodeGraph`](super::NodeGraph) and [`ErasedNodeGraph`](super::ErasedNodeGraph).

use std::fmt::Write as _;
use std::rc::Rc;

use super::navigation::ArrowKeys;
use super::types::{ConnectionError, PortDirection};
use crate::zoom_pan::WheelMode;

/// Shared label-override closure type for [`NodeGraph`](super::NodeGraph) and
/// [`ErasedNodeGraph`](super::ErasedNodeGraph).
pub type NodeGraphLabelsFn = Rc<dyn Fn(NodeGraphLabel<'_>) -> Option<String>>;

/// Accessible labels, descriptions, role descriptions, and live-region announcements emitted by
/// [`NodeGraph`](super::NodeGraph) and [`ErasedNodeGraph`](super::ErasedNodeGraph).
///
/// Pass a closure to [`NodeGraph::labels`](super::NodeGraph::labels) (or
/// [`NodeGraph::labels_rc`](super::NodeGraph::labels_rc)) to translate or rename any variant.
/// Returning `None` or a blank string falls back to the English default from
/// [`default_node_graph_label`].
///
/// ```
/// use rune_headless::node_graph::NodeGraphLabel;
///
/// let name = |label: NodeGraphLabel<'_>| -> Option<String> {
///     match label {
///         NodeGraphLabel::CanvasLabel => Some("Graphe de nœuds".into()),
///         NodeGraphLabel::AnnounceSelectionCleared => Some("Sélection effacée".into()),
///         _ => None,
///     }
/// };
/// assert_eq!(name(NodeGraphLabel::CanvasLabel).as_deref(), Some("Graphe de nœuds"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NodeGraphLabel<'a> {
    /// Canvas `aria-roledescription` (English: `"node graph"`).
    CanvasRoleDescription,
    /// Fallback canvas accessible name used when `.label(...)` is not set
    /// (English: `"Node graph"`).
    CanvasLabel,
    /// Canvas accessible description summarising graph counts and active interactions.
    ///
    /// In read-only mode, the English default omits deletion instructions.
    CanvasDescription {
        nodes: usize,
        edges: usize,
        wheel_mode: WheelMode,
        read_only: bool,
    },
    /// Node `aria-roledescription` (English: `"graph node"`).
    NodeRoleDescription,
    /// Group node `aria-roledescription` (English: `"node group"`).
    GroupRoleDescription,
    /// Node accessible description summarising port count, selection state, and keyboard hints.
    ///
    /// In read-only mode, the English default omits node-movement instructions.
    NodeDescription {
        ports: usize,
        selected: bool,
        arrow_keys: ArrowKeys,
        read_only: bool,
    },
    /// Port handle `aria-roledescription` (English: `"connection port"`).
    PortRoleDescription,
    /// Port handle accessible name (English: `"{label} input port"` / `"{label} output port"`).
    PortLabel {
        label: &'a str,
        direction: PortDirection,
    },
    /// Port handle accessible description naming its owner node, optional data type, and wiring
    /// hints.
    ///
    /// In read-only mode, the English default omits connection instructions.
    PortDescription {
        node_title: &'a str,
        data_type: Option<&'a str>,
        keyboard_target: bool,
        read_only: bool,
    },
    /// Focusable edge stop `aria-roledescription` (English: `"connection"`).
    EdgeRoleDescription,
    /// Interactive midpoint edge label pill `aria-roledescription` (English: `"edge label"`).
    EdgeLabelRoleDescription,
    /// Fallback accessible name for an unlabeled edge (English: `"From {from} to {to}"`).
    EdgeLabel {
        from: &'a str,
        to: &'a str,
    },
    /// Focusable edge stop accessible description.
    ///
    /// English: `"Press Enter or Space to select, Delete to remove."` when editable, or
    /// `"Press Enter or Space to select."` when `read_only`.
    EdgeDescription {
        read_only: bool,
    },
    /// Live-region announcement when keyboard navigation focuses a node
    /// (English: `"Node {title}"`).
    AnnounceNodeFocused {
        title: &'a str,
    },
    /// Live-region announcement when pressing a focusable edge stop selects it
    /// (English: `"Selected {label}"`).
    AnnounceEdgeSelected {
        label: &'a str,
    },
    /// Live-region announcement after selecting all nodes and edges
    /// (English: `"Selected {count} items"`).
    AnnounceSelectedAll {
        count: usize,
    },
    /// Live-region announcement after Escape clears the current selection
    /// (English: `"Cleared selection"`).
    AnnounceSelectionCleared,
    /// Live-region announcement after Delete removes the selected nodes or edges
    /// (English: `"Deleted selection"`).
    AnnounceSelectionDeleted,
    /// Live-region announcement after Escape cancels an active drag, marquee, or connection
    /// (English: `"Cancelled graph interaction"`).
    AnnounceInteractionCancelled,
    /// Live-region announcement after a port connection is created
    /// (English: `"Connected ports"`).
    AnnounceConnectedPorts,
    /// Live-region announcement when keyboard port wiring starts from `port_label`
    /// (English: `"Started connection from {port_label}. Focus a target port and press Enter, or Escape to cancel."`).
    AnnounceConnectionStarted {
        port_label: &'a str,
    },
    /// Live-region announcement when keyboard port wiring is cancelled on its source port
    /// (English: `"Cancelled connection"`).
    AnnounceConnectionCancelled,
    /// Live-region announcement when an application connection validator rejects a wire
    /// (English: `"Connection rejected"`).
    AnnounceConnectionRejected,
    /// Live-region announcement when built-in port validation rejects a wire
    /// (English: `"Cannot connect: {error}"`).
    AnnounceConnectionError {
        error: &'a ConnectionError,
    },
}

/// Default English string for `label`.
pub fn default_node_graph_label(label: NodeGraphLabel<'_>) -> String {
    match label {
        NodeGraphLabel::CanvasRoleDescription => "node graph".into(),
        NodeGraphLabel::CanvasLabel => "Node graph".into(),
        NodeGraphLabel::CanvasDescription { nodes, edges, wheel_mode, read_only } => {
            let wheel_hint = match wheel_mode {
                WheelMode::Pan => "Ctrl/Cmd+scroll to zoom",
                WheelMode::Zoom => "Scroll to zoom, Shift/Ctrl/Cmd+scroll to pan",
            };
            let delete_hint = if read_only { "" } else { ", Delete to remove selection" };
            let mut out = String::with_capacity(64 + wheel_hint.len() + delete_hint.len());
            write!(
                out,
                "{nodes} nodes, {edges} edges. Drag to pan, Shift+drag to box select, {wheel_hint}{delete_hint}."
            )
            .ok();
            out
        }
        NodeGraphLabel::NodeRoleDescription => "graph node".into(),
        NodeGraphLabel::GroupRoleDescription => "node group".into(),
        NodeGraphLabel::NodeDescription { ports, selected, arrow_keys, read_only } => {
            let sel = if selected { ", selected" } else { "" };
            let nav_hint = match (arrow_keys, read_only) {
                (ArrowKeys::Nudge, false) => "Use arrow keys to move, brackets to switch nodes.",
                (ArrowKeys::Focus, false) => {
                    "Use arrow keys or brackets to switch nodes, Alt+arrow keys to move."
                }
                (ArrowKeys::Nudge, true) => "Use brackets to switch nodes.",
                (ArrowKeys::Focus, true) => "Use arrow keys or brackets to switch nodes.",
            };
            let mut out = String::with_capacity(24 + sel.len() + nav_hint.len());
            write!(out, "{ports} ports{sel}. {nav_hint}").ok();
            out
        }
        NodeGraphLabel::PortRoleDescription => "connection port".into(),
        NodeGraphLabel::PortLabel { label, direction } => {
            let dir_name = match direction {
                PortDirection::Input => "input",
                PortDirection::Output => "output",
            };
            [label, " ", dir_name, " port"].concat()
        }
        NodeGraphLabel::PortDescription { node_title, data_type, keyboard_target, read_only } => {
            let hint = if read_only {
                "."
            } else if keyboard_target {
                ". Press Enter or Space to complete connection."
            } else {
                ". Drag or press Enter to connect."
            };
            let type_len = data_type.map_or(0, |t| 7 + t.len());
            let mut out = String::with_capacity(8 + node_title.len() + type_len + hint.len());
            out.push_str("On node ");
            out.push_str(node_title);
            if let Some(t) = data_type {
                out.push_str(", type ");
                out.push_str(t);
            }
            out.push_str(hint);
            out
        }
        NodeGraphLabel::EdgeRoleDescription => "connection".into(),
        NodeGraphLabel::EdgeLabelRoleDescription => "edge label".into(),
        NodeGraphLabel::EdgeLabel { from, to } => ["From ", from, " to ", to].concat(),
        NodeGraphLabel::EdgeDescription { read_only } => {
            if read_only {
                "Press Enter or Space to select.".into()
            } else {
                "Press Enter or Space to select, Delete to remove.".into()
            }
        }
        NodeGraphLabel::AnnounceNodeFocused { title } => ["Node ", title].concat(),
        NodeGraphLabel::AnnounceEdgeSelected { label } => ["Selected ", label].concat(),
        NodeGraphLabel::AnnounceSelectedAll { count } => format!("Selected {count} items"),
        NodeGraphLabel::AnnounceSelectionCleared => "Cleared selection".into(),
        NodeGraphLabel::AnnounceSelectionDeleted => "Deleted selection".into(),
        NodeGraphLabel::AnnounceInteractionCancelled => "Cancelled graph interaction".into(),
        NodeGraphLabel::AnnounceConnectedPorts => "Connected ports".into(),
        NodeGraphLabel::AnnounceConnectionStarted { port_label } => [
            "Started connection from ",
            port_label,
            ". Focus a target port and press Enter, or Escape to cancel.",
        ]
        .concat(),
        NodeGraphLabel::AnnounceConnectionCancelled => "Cancelled connection".into(),
        NodeGraphLabel::AnnounceConnectionRejected => "Connection rejected".into(),
        NodeGraphLabel::AnnounceConnectionError { error } => format!("Cannot connect: {error}"),
    }
}

/// Resolves `label` through `namer`, falling back to [`default_node_graph_label`] on `None` or
/// blank text.
pub fn resolve_node_graph_label(
    namer: Option<&NodeGraphLabelsFn>,
    label: NodeGraphLabel<'_>,
) -> String {
    namer
        .and_then(|f| f(label))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_node_graph_label(label))
}
