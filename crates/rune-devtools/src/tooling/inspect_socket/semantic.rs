//! Bounded per-window semantic tree history, incremental `tree.diff`, and revision-fenced
//! semantic `action` dispatch for `--inspect-socket` v2.

#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::collections::VecDeque;

use crate::a11y::{Action as Ak, ActionData, ActionRequest, TreeId};
use rune_motion::NodeId;
use rune_json::{Value, json};

use crate::a11y::actions::resolve_custom_action_ids;
use crate::a11y::tree::element_id;
use crate::rewind::capture::{
    CaptureIdTable, PrivacyPolicy, SemanticDelta, SemanticNode, SemanticSnapshot,
    diff_semantic_snapshots, sanitize_delta_for_policy, semantic_delta_to_json,
    semantic_node_to_json, snapshot_semantic_core,
};
use crate::runtime::{HashSet, RuntimeCore};

use super::protocol::{ActionTarget, SemanticAction};

/// Maximum number of retained semantic snapshots per window for `tree.diff`.
#[doc(hidden)] pub const MAX_HISTORY_SNAPSHOTS: usize = 32;
/// Combined approximate byte ceiling for retained snapshots, deltas, and their allowlists (2 MiB).
/// `CaptureIdTable` is bounded separately by `MAX_ID_TABLE_ENTRIES` (65,536) plus pruning on eviction.
#[doc(hidden)] pub const MAX_HISTORY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum retained incremental deltas for `capture.save`.
#[doc(hidden)] pub const MAX_RETAINED_DELTAS: usize = 32;

/// Failure mode for revision-fenced semantic action dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ActionDispatchError {
    /// Caller's `revision` does not match the runtime's current committed semantic tree revision.
    StaleRevision { requested: u64, current: u64 },
    /// Runtime has uncommitted mutations, pending relayout, or queued input/actions at `current`.
    StalePending { current: u64 },
    /// Target element was not found or declined the requested accessibility action.
    Rejected(String),
}

/// Checks whether an incoming action's `requested` tree revision matches `current`.
#[inline]
#[doc(hidden)] pub fn check_revision_fence(requested: u64, current: u64) -> Result<(), (u64, u64)> {
    if requested == current {
        Ok(())
    } else {
        Err((requested, current))
    }
}

#[doc(hidden)] pub struct StoredSnapshot {
    policy_mode: PrivacyPolicy,
    snapshot: SemanticSnapshot,
    approx_bytes: usize,
}

#[doc(hidden)] pub struct StoredDelta {
    policy_mode: PrivacyPolicy,
    delta: SemanticDelta,
    approx_bytes: usize,
}

fn estimate_node_bytes(n: &SemanticNode) -> usize {
    std::mem::size_of::<SemanticNode>()
        .saturating_add(n.role.len())
        .saturating_add(n.static_name.as_ref().map_or(0, String::len))
}

fn estimate_snapshot_bytes(s: &SemanticSnapshot, policy: &PrivacyPolicy) -> usize {
    let nodes: usize = s.nodes.iter().map(estimate_node_bytes).sum();
    std::mem::size_of::<StoredSnapshot>()
        .saturating_add(nodes)
        .saturating_add(policy.approx_bytes())
}

fn estimate_delta_bytes(d: &SemanticDelta, policy: &PrivacyPolicy) -> usize {
    let added: usize = d.added.iter().map(estimate_node_bytes).sum();
    let updated: usize = d
        .updated
        .iter()
        .map(|u| {
            let fields: usize = u
                .changed_fields
                .iter()
                .map(|f| std::mem::size_of::<String>().saturating_add(f.len()))
                .sum();
            estimate_node_bytes(&u.node).saturating_add(fields)
        })
        .sum();
    let removed = d.removed.len().saturating_mul(std::mem::size_of::<u32>());
    std::mem::size_of::<StoredDelta>()
        .saturating_add(added)
        .saturating_add(updated)
        .saturating_add(removed)
        .saturating_add(policy.approx_bytes())
}

fn shrink_deque_hysteresis<T>(q: &mut VecDeque<T>) {
    let cap = q.capacity();
    let len = q.len();
    if cap > 64 && len.saturating_mul(4) <= cap {
        q.shrink_to(len.saturating_mul(2).max(16));
    }
}

/// Per-window bounded semantic snapshot & delta ring stored inside [`super::HostInspectState`].
#[derive(Default)]
#[doc(hidden)] pub struct SemanticTracker {
    ids: CaptureIdTable,
    history: VecDeque<StoredSnapshot>,
    history_bytes: usize,
    /// Capture-local ID -> `NodeId` mapping valid strictly for `current_map_revision`.
    current_map_revision: Option<u64>,
    local_to_node: Vec<(u32, NodeId)>,
    /// Recent policy-tagged incremental deltas recorded between consecutive snapshots.
    deltas: VecDeque<StoredDelta>,
    deltas_bytes: usize,
}

impl std::fmt::Debug for SemanticTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SemanticTracker")
            .field("snapshots", &self.history.len())
            .field("deltas", &self.deltas.len())
            .field("retained_bytes", &self.retained_bytes())
            .field("current_map_revision", &self.current_map_revision)
            .finish()
    }
}

impl SemanticTracker {
    /// Approximate total heap bytes retained across snapshots, deltas, allowlists, and ID map.
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.history_bytes
            .saturating_add(self.deltas_bytes)
            .saturating_add(self.ids.approx_bytes())
            .saturating_add(
                self.local_to_node
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, NodeId)>()),
            )
    }

    /// Read-only access to the unified capture-local ID table for `capture.save`.
    #[doc(hidden)] pub fn id_table(&self) -> &CaptureIdTable {
        &self.ids
    }

    /// Records the current materialized semantic tree for `rt` under `policy`, maintaining both
    /// entry caps and the combined byte ceiling. Replaces same-revision tail entries in place so
    /// focus or live-geometry updates at the same commit count are never masked.
    #[doc(hidden)] pub fn observe(&mut self, rt: &RuntimeCore, policy: &PrivacyPolicy) -> SemanticSnapshot {
        let rev = rt.commit_generation();
        let (snap, id_map, _unmarked, _secure) = snapshot_semantic_core(rt, &mut self.ids, policy);
        self.current_map_revision = Some(rev);
        self.local_to_node = id_map;

        let approx_bytes = estimate_snapshot_bytes(&snap, policy);
        if let Some(back) = self.history.back_mut()
            && back.snapshot.revision == rev
            && back.policy_mode == *policy
        {
            self.history_bytes = self
                .history_bytes
                .saturating_sub(back.approx_bytes)
                .saturating_add(approx_bytes);
            back.snapshot = snap.clone();
            back.approx_bytes = approx_bytes;
            self.enforce_caps();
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
                let d_bytes = estimate_delta_bytes(&delta, policy);
                self.deltas.push_back(StoredDelta {
                    policy_mode: policy.clone(),
                    delta,
                    approx_bytes: d_bytes,
                });
                self.deltas_bytes = self.deltas_bytes.saturating_add(d_bytes);
            }
        }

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
        let mut evicted_any = false;
        while self.deltas.len() > MAX_RETAINED_DELTAS {
            if let Some(old) = self.deltas.pop_front() {
                self.deltas_bytes = self.deltas_bytes.saturating_sub(old.approx_bytes);
                evicted_any = true;
            }
        }
        while self.history.len() > MAX_HISTORY_SNAPSHOTS {
            if let Some(old) = self.history.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(old.approx_bytes);
                evicted_any = true;
            }
        }
        // Under byte pressure, evict oldest deltas first, then oldest snapshots (keep newest 1).
        while self.history_bytes.saturating_add(self.deltas_bytes) > MAX_HISTORY_BYTES {
            if let Some(old) = self.deltas.pop_front() {
                self.deltas_bytes = self.deltas_bytes.saturating_sub(old.approx_bytes);
                evicted_any = true;
            } else if self.history.len() > 1
                && let Some(old) = self.history.pop_front()
            {
                self.history_bytes = self.history_bytes.saturating_sub(old.approx_bytes);
                evicted_any = true;
            } else {
                break;
            }
        }
        if evicted_any {
            shrink_deque_hysteresis(&mut self.history);
            shrink_deque_hysteresis(&mut self.deltas);
            self.prune_ids();
        }
    }

    fn prune_ids(&mut self) {
        let mut keep = HashSet::default();
        for &(cid, _) in &self.local_to_node {
            keep.insert(cid);
        }
        for h in &self.history {
            for n in &h.snapshot.nodes {
                keep.insert(n.id);
            }
        }
        for d in &self.deltas {
            for n in &d.delta.added {
                keep.insert(n.id);
            }
            for u in &d.delta.updated {
                keep.insert(u.node.id);
            }
            for &id in &d.delta.removed {
                keep.insert(id);
            }
        }
        self.ids.retain_ids(&keep);
    }

    /// Drops retained history and deltas when the last inspect client disconnects, keeping memory
    /// low while idle without affecting live rendering.
    #[doc(hidden)] pub fn trim_idle(&mut self) {
        while self.history.len() > 1 {
            if let Some(old) = self.history.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(old.approx_bytes);
            }
        }
        self.deltas.clear();
        self.deltas_bytes = 0;
        self.history.shrink_to_fit();
        self.deltas.shrink_to_fit();
        if self.local_to_node.capacity() > 256
            && self.local_to_node.len().saturating_mul(4) <= self.local_to_node.capacity()
        {
            let target = self.local_to_node.len().saturating_mul(2).max(64);
            self.local_to_node.shrink_to(target);
        }
        self.prune_ids();
    }

    /// Computes a `tree.diff` JSON payload against `since_revision` (incremental when retained in
    /// the bounded ring with a matching privacy policy, or an explicit `full: true` snapshot with
    /// `reason` otherwise).
    #[doc(hidden)] pub fn diff_json(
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
                if payload.is_object() {
                    payload["window"] = json!(window);
                    payload["frame"] = json!(frame);
                    payload["idle"] = json!(idle);
                    payload["full"] = json!(false);
                    payload["privacyMode"] = json!(policy.mode_str());
                    payload["baseRevision"] = json!(req_rev);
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
    #[doc(hidden)] pub fn resolve_node(&self, expected_revision: u64, capture_id: u32) -> Option<NodeId> {
        if self.current_map_revision != Some(expected_revision) {
            return None;
        }
        self.local_to_node
            .iter()
            .find(|&&(cid, _)| cid == capture_id)
            .map(|&(_, nid)| nid)
    }

    /// Copies out recent incremental semantic deltas sanitized strictly to `target` policy so
    /// previously allowlisted keys never leak into a stricter `capture.save` bundle.
    #[doc(hidden)] pub fn recent_deltas_for_policy(&self, target: &PrivacyPolicy) -> Vec<SemanticDelta> {
        self.deltas
            .iter()
            .map(|d| sanitize_delta_for_policy(&d.delta, &d.policy_mode, target))
            .collect()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn history_len(&self) -> usize {
        self.history.len()
    }
}

/// Dispatches a semantic accessibility action fenced strictly by `requested_revision` and clean
/// runtime state (`!rt.stale() && !rt.has_pending_input() && !rt.has_pending_clipboard()`).
#[doc(hidden)] pub fn dispatch_semantic_action(
    rt: &mut RuntimeCore,
    tracker: &SemanticTracker,
    requested_revision: u64,
    target: &ActionTarget,
    action: SemanticAction,
    custom_id: Option<&str>,
) -> Result<(), ActionDispatchError> {
    let current = rt.commit_generation();
    if let Err((req, cur)) = check_revision_fence(requested_revision, current) {
        return Err(ActionDispatchError::StaleRevision {
            requested: req,
            current: cur,
        });
    }
    if rt.stale() || rt.has_pending_input() || rt.has_pending_clipboard() {
        return Err(ActionDispatchError::StalePending { current });
    }

    let node_idx = match target {
        ActionTarget::NodeId(cid) => {
            let Some(nid) = tracker.resolve_node(current, *cid) else {
                return Err(ActionDispatchError::Rejected(format!(
                    "capture nodeId {cid} is not present at revision {current}; query `tree` or `tree.diff` first"
                )));
            };
            let Some(idx) = rt.semantic_view().index_of_id(nid) else {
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

    let view = rt.semantic_view();
    let nid = view.nodes()[node_idx].id;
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
            let actions = view.nodes()[node_idx]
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
