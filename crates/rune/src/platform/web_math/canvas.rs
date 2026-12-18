//! Pure-Rust web `<canvas>` lookup, validation, and bounded open-shadow-root traversal helpers.
//!
//! Kept under `platform/web_math` so unit tests run on native targets without a browser.

use std::collections::VecDeque;

/// Maximum number of open shadow roots inspected during a single `canvas_id` lookup.
pub(crate) const MAX_SHADOW_ROOTS: usize = 512;

/// Maximum total DOM elements inspected across the document and open shadow roots during a single
/// `canvas_id` lookup.
pub(crate) const MAX_SHADOW_NODES: usize = 16_384;

/// Failure returned when resolving or validating a target `<canvas>` before mounting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanvasLookupError {
    /// The caller supplied an empty or whitespace-only `canvas_id`.
    EmptyId,
    /// `window.document` is unavailable.
    NoDocument,
    /// No element matched `canvas_id` in the document or visited open shadow roots.
    NotFound { truncated: bool },
    /// An element matched `canvas_id`, but it is not an `HTMLCanvasElement`.
    NotCanvas,
    /// The target `<canvas>` is detached from the active document tree (`!isConnected`).
    Disconnected,
}

impl CanvasLookupError {
    /// Formats a clear diagnostic describing the lookup/validation failure for `id`.
    pub(crate) fn message(self, id: &str) -> String {
        match self {
            Self::EmptyId => "web canvas_id must not be empty".into(),
            Self::NoDocument => "document is unavailable".into(),
            Self::NotFound { truncated: false } => {
                format!("canvas #{id} not found in document or open shadow roots")
            }
            Self::NotFound { truncated: true } => format!(
                "canvas #{id} not found in document or open shadow roots \
                 (shadow-root traversal limit reached; pass the element directly via \
                 App::canvas or rune::web::mount_canvas)"
            ),
            Self::NotCanvas => format!("element #{id} is not a <canvas>"),
            Self::Disconnected => {
                if id.trim().is_empty() {
                    "target <canvas> element is not connected to the document".into()
                } else {
                    format!("canvas #{id} is not connected to the document")
                }
            }
        }
    }
}

/// Formats the duplicate-mount diagnostic for a `<canvas>` whose HTML `id` may be empty.
pub(crate) fn already_mounted_message(id: &str) -> String {
    if id.trim().is_empty() {
        "target <canvas> element is already mounted by a Rune island".into()
    } else {
        format!("canvas #{id} is already mounted by a Rune island")
    }
}

/// Classification of the element returned by a `canvas_id` lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedCanvasKind {
    /// Matched an `HTMLCanvasElement` with the given `Node.isConnected` state.
    Canvas { connected: bool },
    /// Matched a non-canvas element (for example `<div>`).
    OtherElement,
}

/// Validates that a caller-supplied `canvas_id` is neither empty nor whitespace-only.
pub(crate) fn validate_canvas_id(id: &str) -> Result<(), CanvasLookupError> {
    if id.trim().is_empty() {
        return Err(CanvasLookupError::EmptyId);
    }
    Ok(())
}

/// Validates that a directly passed `HTMLCanvasElement` is currently connected to a document.
pub(crate) fn validate_direct_canvas(connected: bool) -> Result<(), CanvasLookupError> {
    if connected {
        Ok(())
    } else {
        Err(CanvasLookupError::Disconnected)
    }
}

/// Validates the classification of an element discovered by `canvas_id` lookup.
pub(crate) fn validate_found_element(
    kind: Option<ResolvedCanvasKind>,
    truncated: bool,
) -> Result<(), CanvasLookupError> {
    match kind {
        None => Err(CanvasLookupError::NotFound { truncated }),
        Some(ResolvedCanvasKind::OtherElement) => Err(CanvasLookupError::NotCanvas),
        Some(ResolvedCanvasKind::Canvas { connected: false }) => {
            Err(CanvasLookupError::Disconnected)
        }
        Some(ResolvedCanvasKind::Canvas { connected: true }) => Ok(()),
    }
}

/// Builds the internal `IslandRegistry` key for a canvas target.
///
/// Direct `HtmlCanvasElement` mounts (and anonymous canvases without an HTML `id`) receive a unique
/// synthetic key so distinct canvases sharing the same `id` inside separate shadow roots can
/// coexist; DOM element identity checks still reject mounting the same node twice.
pub(crate) fn registry_key_for_canvas(canvas_id: &str, direct: bool, seq: u64) -> String {
    if direct || canvas_id.trim().is_empty() {
        format!("__rune-canvas-{seq}")
    } else {
        canvas_id.to_owned()
    }
}

/// Tracks visited-root and visited-node caps during iterative open-shadow-root traversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BoundedTraversal {
    roots_visited: usize,
    nodes_visited: usize,
    max_roots: usize,
    max_nodes: usize,
    pub(crate) truncated: bool,
}

impl BoundedTraversal {
    /// Creates a new traversal budget bounded by `max_roots` and `max_nodes`.
    pub(crate) fn new(max_roots: usize, max_nodes: usize) -> Self {
        Self {
            roots_visited: 0,
            nodes_visited: 0,
            max_roots,
            max_nodes,
            truncated: false,
        }
    }

    /// Consumes one root slot; returns `false` and marks `truncated` once `max_roots` is reached.
    pub(crate) fn visit_root(&mut self) -> bool {
        if self.roots_visited >= self.max_roots {
            self.truncated = true;
            return false;
        }
        self.roots_visited += 1;
        true
    }

    /// Consumes one node slot; returns `false` and marks `truncated` once `max_nodes` is reached.
    pub(crate) fn visit_node(&mut self) -> bool {
        if self.nodes_visited >= self.max_nodes {
            self.truncated = true;
            return false;
        }
        self.nodes_visited += 1;
        true
    }
}

/// Performs iterative breadth-first search over `queue`, returning the first match from `get_by_id`
/// along with whether either `max_roots` or `max_nodes` capped the traversal.
pub(crate) fn find_in_open_shadow_roots<R, E>(
    mut queue: VecDeque<R>,
    max_roots: usize,
    max_nodes: usize,
    mut get_by_id: impl FnMut(&R) -> Option<E>,
    mut collect_nested: impl FnMut(&R, &mut BoundedTraversal, &mut VecDeque<R>),
) -> (Option<E>, bool) {
    let mut budget = BoundedTraversal::new(max_roots, max_nodes);
    while let Some(root) = queue.pop_front() {
        if !budget.visit_root() {
            break;
        }
        if let Some(found) = get_by_id(&root) {
            return (Some(found), budget.truncated);
        }
        collect_nested(&root, &mut budget, &mut queue);
    }
    (None, budget.truncated)
}

/// Whether a queued target `(queued_key, queued_canvas)` collides with an incoming mount
/// `(incoming_key, incoming_canvas)` by ID registry key or DOM node identity.
#[inline]
pub(crate) fn targets_conflict<C: PartialEq>(
    queued_key: Option<&str>,
    queued_canvas: Option<&C>,
    incoming_key: Option<&str>,
    incoming_canvas: Option<&C>,
) -> bool {
    incoming_key.is_some_and(|key| queued_key == Some(key))
        || incoming_canvas.is_some_and(|el| queued_canvas.is_some_and(|c| c == el))
}

/// Recursively checks whether an incoming `(incoming_key, incoming_canvas)` collides with a queued
/// pending island node, any of its queued `shared_targets`, or any nested `extra_windows`.
pub(crate) fn pending_targets_conflict<N, C, FKey, FCanvas, FShared, FExtras>(
    node: &N,
    incoming_key: Option<&str>,
    incoming_canvas: Option<&C>,
    node_key: &FKey,
    node_canvas: &FCanvas,
    shared_conflicts: &FShared,
    extras: &FExtras,
) -> bool
where
    C: PartialEq,
    FKey: Fn(&N) -> Option<&str>,
    FCanvas: Fn(&N) -> Option<&C>,
    FShared: Fn(&N) -> bool,
    FExtras: Fn(&N) -> &[N],
{
    targets_conflict(
        node_key(node),
        node_canvas(node),
        incoming_key,
        incoming_canvas,
    ) || shared_conflicts(node)
        || extras(node).iter().any(|extra| {
            pending_targets_conflict(
                extra,
                incoming_key,
                incoming_canvas,
                node_key,
                node_canvas,
                shared_conflicts,
                extras,
            )
        })
}
#[cfg(test)]
#[path = "canvas_tests.rs"]
mod tests;
