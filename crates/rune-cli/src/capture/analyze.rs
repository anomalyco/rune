//! Offline `.runecap` analyzers: first-bad-frame detection (parity with
//! `rune::rewind::capture::Runecap::first_bad_frame`) and first semantic-snapshot divergence.

use std::collections::BTreeMap;

use rune_json::Value;

use crate::json::{json, opt_values_eq};

use super::IDLE_GAP_THRESHOLD_MS;
use super::types::{CliSemanticNode, CliSemanticSnapshot, RunecapPayload, SemanticDiff};

/// Finds the earliest observed bad frame (matching `rune::rewind::capture::Runecap::first_bad_frame`)
/// using true observed frame indices (`droppedOldestFrames + localIndex`) and filtering idle gaps.
pub fn find_first_bad_frame(payload: &RunecapPayload) -> Option<Value> {
    let base_frame = payload.coverage.dropped_oldest_frames;
    let rel_ms_for = |obs_idx: u64| -> Value {
        obs_idx
            .checked_sub(base_frame)
            .and_then(|k| usize::try_from(k).ok())
            .and_then(|k| payload.frame_rel_ms.get(k))
            .map_or(Value::Null, |ms| json!(ms))
    };

    let mut best: Option<(u64, Value)> = None;
    let mut consider = |idx: u64, val: Value| {
        if best.as_ref().is_none_or(|(b, _)| idx < *b) {
            best = Some((idx, val));
        }
    };

    if let Some(jump) = &payload.first_jump {
        let obs = base_frame.saturating_add(jump.local_frame as u64);
        consider(
            obs,
            json!({
                "frameIndex": obs,
                "relMs": jump.rel_ms,
                "kind": "geometry_jump",
                "elementIds": jump.element_ids,
            }),
        );
    }

    let mut active: Vec<f64> = payload
        .frame_intervals
        .iter()
        .map(|&(_, dt)| dt)
        .filter(|&dt| dt.is_finite() && dt >= 0.0 && dt < IDLE_GAP_THRESHOLD_MS)
        .collect();
    if !active.is_empty() {
        // Upper median: `total_cmp` is a total order, so the value at `len / 2` matches
        // `select_nth_unstable_by` without instantiating `core::slice::sort::select`.
        let mid = active.len() / 2;
        rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a.total_cmp(b).is_lt());
        let median = active[mid];
        let threshold = (median * 2.5).max(25.0);
        if let Some(&(frame_idx, dt)) = payload
            .frame_intervals
            .iter()
            .filter(|&&(_, dt)| dt.is_finite() && dt < IDLE_GAP_THRESHOLD_MS && dt > threshold)
            .min_by_key(|&&(fidx, _)| fidx)
        {
            consider(
                frame_idx,
                json!({
                    "frameIndex": frame_idx,
                    "relMs": rel_ms_for(frame_idx),
                    "kind": "frame_interval_spike",
                    "intervalMs": dt,
                    "medianMs": median,
                }),
            );
        }
    }

    if let Some(earliest) = payload
        .perf_observations
        .iter()
        .min_by_key(|p| p.frame_index)
    {
        let obs_idx = u64::from(earliest.frame_index);
        consider(
            obs_idx,
            json!({
                "frameIndex": obs_idx,
                "relMs": rel_ms_for(obs_idx),
                "kind": "perf_observation",
                "observationKind": earliest.kind,
                "valueMs": earliest.value_ms,
                "detailCode": earliest.detail_code,
            }),
        );
    }

    best.map(|(_, v)| v)
}

/// Finds the first difference between two typed allowlisted semantic snapshots.
pub fn first_semantic_diff_typed(
    expected: &CliSemanticSnapshot,
    actual: &CliSemanticSnapshot,
) -> Option<SemanticDiff> {
    let exp_map: BTreeMap<u32, &CliSemanticNode> =
        expected.nodes.iter().map(|n| (n.id, n)).collect();
    let act_map: BTreeMap<u32, &CliSemanticNode> =
        actual.nodes.iter().map(|n| (n.id, n)).collect();

    for (&id, &en) in &exp_map {
        if !act_map.contains_key(&id) {
            return Some(SemanticDiff {
                expected_revision: expected.revision,
                actual_revision: actual.revision,
                kind: "removed".into(),
                capture_id: u64::from(id),
                static_name: en.static_name.clone(),
                changed_fields: Vec::new(),
                detail: missing_detail(u64::from(id)),
            });
        }
    }
    for (&id, &an) in &act_map {
        if !exp_map.contains_key(&id) {
            return Some(SemanticDiff {
                expected_revision: expected.revision,
                actual_revision: actual.revision,
                kind: "added".into(),
                capture_id: u64::from(id),
                static_name: an.static_name.clone(),
                changed_fields: Vec::new(),
                detail: added_detail(u64::from(id)),
            });
        }
    }
    for (&id, &an) in &act_map {
        if let Some(&en) = exp_map.get(&id) {
            let mut changed = Vec::new();
            if en.parent != an.parent {
                changed.push("parent".to_owned());
            }
            if en.role != an.role {
                changed.push("role".to_owned());
            }
            if en.static_name != an.static_name {
                changed.push("static_name".to_owned());
            }
            if en.rect_q != an.rect_q {
                changed.push("rect".to_owned());
            }
            if en.opacity_q != an.opacity_q {
                changed.push("opacity".to_owned());
            }
            if en.flags != an.flags {
                changed.push("flags".to_owned());
            }
            if !changed.is_empty() {
                return Some(SemanticDiff {
                    expected_revision: expected.revision,
                    actual_revision: actual.revision,
                    kind: "updated".into(),
                    capture_id: u64::from(id),
                    static_name: an.static_name.clone(),
                    detail: format!("capture node #{id} changed fields: {}", changed.join(", ")),
                    changed_fields: changed,
                });
            }
        }
    }
    None
}

#[cold]
#[inline(never)]
fn missing_detail(id: u64) -> String {
    format!("capture node #{id} present in expected snapshot is missing")
}

#[cold]
#[inline(never)]
fn added_detail(id: u64) -> String {
    format!("unexpected capture node #{id} added")
}

/// Finds the first difference between two serialized allowlisted semantic snapshots.
pub fn first_semantic_diff(expected: &Value, actual: &Value) -> Option<SemanticDiff> {
    let exp_rev = expected.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let act_rev = actual.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let exp_nodes = expected.get("nodes").and_then(Value::as_array).unwrap_or(&[]);
    let act_nodes = actual.get("nodes").and_then(Value::as_array).unwrap_or(&[]);

    let exp_map: BTreeMap<u64, &Value> = exp_nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_u64).map(|id| (id, n)))
        .collect();
    let act_map: BTreeMap<u64, &Value> = act_nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_u64).map(|id| (id, n)))
        .collect();

    for (&id, &en) in &exp_map {
        if !act_map.contains_key(&id) {
            return Some(SemanticDiff {
                expected_revision: exp_rev,
                actual_revision: act_rev,
                kind: "removed".into(),
                capture_id: id,
                static_name: en.get("name").and_then(Value::as_str).map(str::to_owned),
                changed_fields: Vec::new(),
                detail: missing_detail(id),
            });
        }
    }
    for (&id, &an) in &act_map {
        if !exp_map.contains_key(&id) {
            return Some(SemanticDiff {
                expected_revision: exp_rev,
                actual_revision: act_rev,
                kind: "added".into(),
                capture_id: id,
                static_name: an.get("name").and_then(Value::as_str).map(str::to_owned),
                changed_fields: Vec::new(),
                detail: added_detail(id),
            });
        }
    }
    for (&id, &an) in &act_map {
        if let Some(&en) = exp_map.get(&id) {
            let mut changed = Vec::new();
            for (wire, label) in [
                ("p", "parent"),
                ("role", "role"),
                ("name", "static_name"),
                ("r", "rect"),
                ("o", "opacity"),
                ("f", "flags"),
            ] {
                if !opt_values_eq(en.get(wire), an.get(wire)) {
                    changed.push(label.to_owned());
                }
            }
            if !changed.is_empty() {
                return Some(SemanticDiff {
                    expected_revision: exp_rev,
                    actual_revision: act_rev,
                    kind: "updated".into(),
                    capture_id: id,
                    static_name: an.get("name").and_then(Value::as_str).map(str::to_owned),
                    detail: format!("capture node #{id} changed fields: {}", changed.join(", ")),
                    changed_fields: changed,
                });
            }
        }
    }
    None
}
