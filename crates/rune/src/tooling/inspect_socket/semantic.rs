//! Bounded per-window semantic tree history, incremental `tree.diff`, and revision-fenced
//! semantic `action` dispatch for `--inspect-socket` v2.

#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::collections::VecDeque;

use accesskit::{Action as Ak, ActionData, ActionRequest, TreeId};
use rune_motion::NodeId;
use serde_json::{Value, json};

use crate::a11y::actions::resolve_custom_action_ids;
use crate::a11y::tree::element_id;
use crate::rewind::capture::{
    CaptureIdTable, PrivacyPolicy, SemanticDelta, SemanticSnapshot, diff_semantic_snapshots,
    semantic_delta_to_json, semantic_node_to_json, snapshot_semantic_core,
};
use crate::runtime::RuntimeCore;

use super::protocol::{ActionTarget, SemanticAction};

/// Maximum number of retained semantic snapshots per window for `tree.diff`.
pub(crate) const MAX_HISTORY_SNAPSHOTS: usize = 32;
/// Approximate byte ceiling for retained semantic snapshots per window (2 MiB).
pub(crate) const MAX_HISTORY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum retained incremental deltas for `capture.save`.
pub(crate) const MAX_RETAINED_DELTAS: usize = 32;

/// Failure mode for revision-fenced semantic action dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ActionDispatchError {
    /// Caller's `revision` does not match the runtime's current semantic tree revision.
    StaleRevision { requested: u64, current: u64 },
    /// Target element was not found or declined the requested accessibility action.
    Rejected(String),
}

/// Checks whether an incoming action's `requested` tree revision matches `current`.
#[inline]
pub(crate) fn check_revision_fence(requested: u64, current: u64) -> Result<(), (u64, u64)> {
    if requested == current {
        Ok(())
    } else {
        Err((requested, current))
    }
}

struct StoredSnapshot {
    policy_mode: PrivacyPolicy,
    snapshot: SemanticSnapshot,
    approx_bytes: usize,
}

fn estimate_snapshot_bytes(s: &SemanticSnapshot) -> usize {
    let base = std::mem::size_of::<SemanticSnapshot>();
    let nodes: usize = s
        .nodes
        .iter()
        .map(|n| {
            std::mem::size_of::<crate::rewind::capture::SemanticNode>()
                + n.role.len()
                + n.static_name.as_ref().map_or(0, String::len)
        })
        .sum();
    base.saturating_add(nodes)
}

/// Per-window bounded semantic snapshot ring stored inside [`super::HostInspectState`].
#[derive(Default)]
pub(crate) struct SemanticTracker {
    ids: CaptureIdTable,
    history: VecDeque<StoredSnapshot>,
    history_bytes: usize,
    /// Capture-local ID -> `NodeId` mapping valid strictly for `current_map_revision`.
    current_map_revision: Option<u64>,
    local_to_node: Vec<(u32, NodeId)>,
    /// Recent incremental deltas recorded between consecutive snapshots.
    deltas: VecDeque<SemanticDelta>,
}

impl std::fmt::Debug for SemanticTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SemanticTracker")
            .field("snapshots", &self.history.len())
            .field("history_bytes", &self.history_bytes)
            .field("current_map_revision", &self.current_map_revision)
            .finish()
    }
}

impl SemanticTracker {
    /// Records the current materialized semantic tree for `rt` under `policy`, maintaining both
    /// the entry cap and the byte ceiling. Returns the recorded snapshot.
    pub(crate) fn observe(&mut self, rt: &RuntimeCore, policy: &PrivacyPolicy) -> SemanticSnapshot {
        let rev = rt.commit.commits;
        let (snap, id_map, _unmarked, _secure) = snapshot_semantic_core(rt, &mut self.ids, policy);
        self.current_map_revision = Some(rev);
        self.local_to_node = id_map;

        if let Some(back) = self.history.back()
            && back.snapshot.revision == rev
            && back.policy_mode == *policy
        {
            return snap;
        }

        if let Some(prev) = self
            .history
            .iter()
            .rev()
            .find(|h| h.policy_mode == *policy && h.snapshot.revision != rev)
        {
            let delta = diff_semantic_snapshots(&prev.snapshot, &snap);
            if !delta.added.is_empty() || !delta.updated.is_empty() || !delta.removed.is_empty() {
                if self.deltas.len() >= MAX_RETAINED_DELTAS {
                    self.deltas.pop_front();
                }
                self.deltas.push_back(delta);
            }
        }

        let approx_bytes = estimate_snapshot_bytes(&snap);
        self.history.push_back(StoredSnapshot {
            policy_mode: policy.clone(),
            snapshot: snap.clone(),
            approx_bytes,
        });
        self.history_bytes = self.history_bytes.saturating_add(approx_bytes);
        self.enforce_caps();
        snap
    }

    fn enforce_caps(&mut self) {
        while self.history.len() > 1
            && (self.history.len() > MAX_HISTORY_SNAPSHOTS
                || self.history_bytes > MAX_HISTORY_BYTES)
        {
            if let Some(evicted) = self.history.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(evicted.approx_bytes);
            }
        }
    }

    /// Computes a `tree.diff` JSON payload against `since_revision` (incremental when retained in
    /// the bounded ring with a matching privacy policy, or an explicit `full: true` snapshot with
    /// `reason` otherwise).
    pub(crate) fn diff_json(
        &mut self,
        rt: &RuntimeCore,
        window: &str,
        frame: u64,
        idle: bool,
        since_revision: Option<u64>,
        policy: &PrivacyPolicy,
    ) -> Value {
        let base = since_revision.and_then(|target| {
            self.history
                .iter()
                .rev()
                .find(|h| h.snapshot.revision == target && h.policy_mode == *policy)
                .map(|h| h.snapshot.clone())
        });
        let current = self.observe(rt, policy);
        let current_rev = current.revision;

        match (since_revision, base) {
            (Some(req_rev), Some(prev)) => {
                let delta = diff_semantic_snapshots(&prev, &current);
                let mut payload = semantic_delta_to_json(&delta);
                if let Value::Object(ref mut m) = payload {
                    m.insert("window".into(), json!(window));
                    m.insert("frame".into(), json!(frame));
                    m.insert("idle".into(), json!(idle));
                    m.insert("full".into(), json!(false));
                    m.insert("privacyMode".into(), json!(policy.mode_str()));
                    m.insert("baseRevision".into(), json!(req_rev));
                }
                payload
            }
            (Some(req_rev), None) => json!({
                "window": window,
                "frame": frame,
                "idle": idle,
                "baseRevision": req_rev,
                "revision": current_rev,
                "full": true,
                "reason": "base_evicted_or_unknown",
                "privacyMode": policy.mode_str(),
                "nodes": current.nodes.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
                "added": [],
                "updated": [],
                "removed": [],
            }),
            (None, _) => json!({
                "window": window,
                "frame": frame,
                "idle": idle,
                "baseRevision": Value::Null,
                "revision": current_rev,
                "full": true,
                "reason": "no_base_requested",
                "privacyMode": policy.mode_str(),
                "nodes": current.nodes.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
                "added": [],
                "updated": [],
                "removed": [],
            }),
        }
    }

    /// Resolves a capture-local `node_id` strictly for `expected_revision`.
    pub(crate) fn resolve_node(&self, expected_revision: u64, capture_id: u32) -> Option<NodeId> {
        if self.current_map_revision != Some(expected_revision) {
            return None;
        }
        self.local_to_node
            .iter()
            .find(|&&(cid, _)| cid == capture_id)
            .map(|&(_, nid)| nid)
    }

    /// Copies out recent incremental semantic deltas for `capture.save`.
    pub(crate) fn recent_deltas(&self) -> Vec<SemanticDelta> {
        self.deltas.iter().cloned().collect()
    }

    /// Number of retained snapshots in the ring.
    #[cfg(test)]
    pub(crate) fn history_len(&self) -> usize {
        self.history.len()
    }
}

/// Dispatches a semantic accessibility action fenced strictly by `requested_revision`.
///
/// Rejects stale revisions before resolving any target or mutating runtime queues.
pub(crate) fn dispatch_semantic_action(
    rt: &mut RuntimeCore,
    tracker: &SemanticTracker,
    requested_revision: u64,
    target: &ActionTarget,
    action: SemanticAction,
    custom_id: Option<&str>,
) -> Result<(), ActionDispatchError> {
    let current = rt.commit.commits;
    if let Err((req, cur)) = check_revision_fence(requested_revision, current) {
        return Err(ActionDispatchError::StaleRevision {
            requested: req,
            current: cur,
        });
    }

    let node_idx = match target {
        ActionTarget::NodeId(cid) => {
            let Some(nid) = tracker.resolve_node(current, *cid) else {
                return Err(ActionDispatchError::Rejected(format!(
                    "capture nodeId {cid} is not present at revision {current}; query `tree` or `tree.diff` first"
                )));
            };
            let Some(idx) = rt.tree.index_of_id(nid) else {
                return Err(ActionDispatchError::Rejected(format!(
                    "capture nodeId {cid} is no longer mounted at revision {current}"
                )));
            };
            idx
        }
        ActionTarget::Key(key) => {
            let Some(idx) = rt.live_named(None, key) else {
                return Err(ActionDispatchError::Rejected(format!(
                    "live element key {key:?} not found at revision {current}"
                )));
            };
            idx
        }
    };

    let nid = rt.tree.nodes[node_idx].id;
    let (ak_action, data) = match action {
        SemanticAction::Click => (Ak::Click, None),
        SemanticAction::Focus => (Ak::Focus, None),
        SemanticAction::Expand => (Ak::Expand, None),
        SemanticAction::Collapse => (Ak::Collapse, None),
        SemanticAction::Increment => (Ak::Increment, None),
        SemanticAction::Decrement => (Ak::Decrement, None),
        SemanticAction::ScrollIntoView => (Ak::ScrollIntoView, None),
        SemanticAction::ContextMenu => (Ak::ShowContextMenu, None),
        SemanticAction::Custom => {
            let Some(wanted) = custom_id.filter(|s| !s.is_empty()) else {
                return Err(ActionDispatchError::Rejected(
                    "custom action requires a non-empty \"customId\"".into(),
                ));
            };
            let actions = rt.tree.nodes[node_idx]
                .handlers
                .get()
                .and_then(|h| h.custom_a11y_actions.as_deref())
                .map_or(&[][..], Vec::as_slice);
            let ids = resolve_custom_action_ids(actions);
            let Some(pos) = actions.iter().position(|a| a.id == wanted) else {
                return Err(ActionDispatchError::Rejected(format!(
                    "element does not declare custom action {wanted:?}"
                )));
            };
            (Ak::CustomAction, Some(ActionData::CustomAction(ids[pos])))
        }
    };

    let req = ActionRequest {
        action: ak_action,
        target_tree: TreeId::ROOT,
        target_node: element_id(nid),
        data,
    };
    if rt.a11y_action(&req) {
        Ok(())
    } else {
        Err(ActionDispatchError::Rejected(format!(
            "target declined action {:?} at revision {current}",
            action.as_str()
        )))
    }
}
