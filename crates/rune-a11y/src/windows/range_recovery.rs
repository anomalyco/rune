//! Chromium-style live-document range re-anchoring (`AXPosition::AsValidPosition` equivalent).
//!
//! When a `Role::Document` or `Role::RootWebArea` stays alive while inner `TextRun`s or embedded
//! controls churn during streaming, expansion, or scrolling, stale `State::Mixed` endpoints and
//! `empty_runs` flags are healed on a cold path instead of returning `UIA_E_ELEMENTNOTAVAILABLE`
//! (which NVDA's `UIAWebTreeInterceptor.makeTextInfo` does not catch, leaving browse mode stuck).

#![forbid(unsafe_code)]

use core::cmp::Ordering;

use rune_core::com::ComResult;

use crate::{A11yTree, NodeId, NodeRef, Role};

use super::embedded::{DocEndpoint, cmp_endpoints, resolve_child, resolve_root};

#[inline]
fn ep_is_live(tree: &A11yTree, root_id: NodeId, ep: &DocEndpoint) -> bool {
    match ep {
        DocEndpoint::DocStart | DocEndpoint::DocEnd => true,
        DocEndpoint::Embedded { child, .. } => resolve_child(tree, root_id, *child).is_ok(),
        DocEndpoint::Text(weak) => weak.node_id() == root_id && weak.upgrade(tree).is_some(),
    }
}

#[cold]
#[inline(never)]
fn reanchor_ep(tree: &A11yTree, root: NodeRef<'_>, ep: &DocEndpoint) -> DocEndpoint {
    match ep {
        DocEndpoint::DocStart | DocEndpoint::DocEnd => ep.clone(),
        DocEndpoint::Embedded { child, .. } => {
            if resolve_child(tree, root.id(), *child).is_ok() {
                ep.clone()
            } else {
                DocEndpoint::DocStart
            }
        }
        DocEndpoint::Text(weak) => {
            if weak.node_id() != root.id() || weak.upgrade(tree).is_some() {
                ep.clone()
            } else {
                let pos = weak
                    .reanchor_document(tree)
                    .map_or_else(|| root.document_range().start(), |r| r.start());
                DocEndpoint::Text(pos.to_degenerate_range().downgrade())
            }
        }
    }
}

#[cold]
#[inline(never)]
fn heal_mixed_cold<'a>(
    tree: &'a A11yTree,
    root_node: NodeRef<'a>,
    start: &DocEndpoint,
    end: &DocEndpoint,
    empty_runs: bool,
) -> ComResult<(NodeRef<'a>, DocEndpoint, DocEndpoint, bool, bool)> {
    let ns = reanchor_ep(tree, root_node, start);
    let mut ne = reanchor_ep(tree, root_node, end);
    let now_empty = empty_runs && root_node.text_runs().next().is_none();
    if cmp_endpoints(tree, root_node, &ns, &ne)? == Ordering::Greater {
        ne = ns.clone();
    }
    Ok((root_node, ns, ne, now_empty, true))
}

/// Resolves a `State::Mixed` range, keeping the `O(1)` fast path when both endpoints and
/// `empty_runs` are live, and re-anchoring stale endpoints on a `#[cold]` path when the owning
/// `Role::Document` or `Role::RootWebArea` is still alive.
pub(super) fn resolve_mixed<'a>(
    tree: &'a A11yTree,
    root: NodeId,
    start: &DocEndpoint,
    end: &DocEndpoint,
    empty_runs: bool,
) -> ComResult<(NodeRef<'a>, DocEndpoint, DocEndpoint, bool, bool)> {
    let root_node = resolve_root(tree, root, empty_runs)?;
    if matches!(root_node.role(), Role::Document | Role::RootWebArea) {
        let root_id = root_node.id();
        let runs_stale = empty_runs && root_node.text_runs().next().is_some();
        if runs_stale || !ep_is_live(tree, root_id, start) || !ep_is_live(tree, root_id, end) {
            return heal_mixed_cold(tree, root_node, start, end, empty_runs);
        }
    }
    Ok((root_node, start.clone(), end.clone(), empty_runs, false))
}
