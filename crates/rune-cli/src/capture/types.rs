//! Typed `.runecap` v1 data structures for `rune-cli` offline inspection and diffing.

use serde_json::{Map, Value, json};

/// Validated binary header of a `.runecap` v1 file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunecapHeader {
    pub version: u16,
    pub flags: u16,
    pub payload_len: u32,
    pub frame_count: u32,
    pub element_count: u32,
    pub semantic_node_count: u32,
    pub semantic_delta_count: u32,
    pub blake3: [u8; 32],
}

impl RunecapHeader {
    pub const fn is_privacy_strict(&self) -> bool {
        self.flags & super::HEADER_FLAG_PRIVACY_STRICT != 0
    }

    pub const fn is_truncated(&self) -> bool {
        self.flags & super::HEADER_FLAG_TRUNCATED != 0
    }
}

/// Decoded `.runecap` header + validated bounded payload.
#[derive(Clone, Debug)]
pub struct DecodedRunecap {
    pub header: RunecapHeader,
    pub payload: RunecapPayload,
    pub total_bytes: usize,
}

/// First semantic difference found between two allowlisted semantic snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticDiff {
    pub expected_revision: u64,
    pub actual_revision: u64,
    pub kind: String,
    pub capture_id: u64,
    pub static_name: Option<String>,
    pub changed_fields: Vec<String>,
    pub detail: String,
}

impl SemanticDiff {
    pub fn to_json(&self) -> Value {
        json!({
            "expectedRevision": self.expected_revision,
            "actualRevision": self.actual_revision,
            "kind": self.kind,
            "captureId": self.capture_id,
            "staticName": self.static_name,
            "changedFields": self.changed_fields,
            "detail": self.detail,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliIdentity {
    pub rune_version: String,
    pub target_os: String,
    pub target_arch: String,
    pub viewport_pt: [f32; 2],
    pub device_scale: f32,
    pub dark_system: bool,
    pub reduced_motion: bool,
    pub commit_revision: u64,
    pub presented_frame: u64,
    pub window_label: Option<String>,
    pub build_id: Option<String>,
}

impl CliIdentity {
    pub fn to_json(&self) -> Value {
        json!({
            "runeVersion": self.rune_version,
            "targetOs": self.target_os,
            "targetArch": self.target_arch,
            "viewportPt": self.viewport_pt,
            "deviceScale": self.device_scale,
            "darkSystem": self.dark_system,
            "reducedMotion": self.reduced_motion,
            "commitRevision": self.commit_revision,
            "presentedFrame": self.presented_frame,
            "windowLabel": self.window_label,
            "buildId": self.build_id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOmitted {
    pub ime_text_events: u64,
    pub key_events: u64,
    pub secure_events: u64,
    pub unmarked_keys: u64,
    pub secure_nodes: u64,
    pub external_payloads: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliPrivacy {
    pub mode: String,
    pub raw_text_excluded: bool,
    pub dynamic_keys_excluded: bool,
    pub secure_input_excluded: bool,
    pub ime_text_events_excluded: bool,
    pub external_effects_excluded: bool,
    pub omitted: CliOmitted,
}

impl CliPrivacy {
    pub fn is_strict(&self) -> bool {
        self.mode == "strict_allowlist"
            && self.raw_text_excluded
            && self.dynamic_keys_excluded
            && self.secure_input_excluded
            && self.ime_text_events_excluded
            && self.external_effects_excluded
    }

    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode,
            "rawTextExcluded": self.raw_text_excluded,
            "dynamicKeysExcluded": self.dynamic_keys_excluded,
            "secureInputExcluded": self.secure_input_excluded,
            "imeTextEventsExcluded": self.ime_text_events_excluded,
            "externalEffectsExcluded": self.external_effects_excluded,
            "omitted": {
                "imeTextEvents": self.omitted.ime_text_events,
                "keyEvents": self.omitted.key_events,
                "secureEvents": self.omitted.secure_events,
                "unmarkedKeys": self.omitted.unmarked_keys,
                "secureNodes": self.omitted.secure_nodes,
                "externalPayloads": self.omitted.external_payloads,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliCoverage {
    pub observed_frames: u64,
    pub retained_frames: u32,
    pub dropped_oldest_frames: u64,
    pub observed_window_secs: f64,
    pub retained_window_secs: f64,
    pub observed_elements: u64,
    pub retained_elements: u32,
    pub observed_semantic_nodes: u64,
    pub retained_semantic_nodes: u32,
    pub dropped_semantic_nodes: u64,
    pub observed_semantic_deltas: u64,
    pub retained_semantic_deltas: u32,
    pub dropped_semantic_deltas: u64,
    pub observed_intervals: u64,
    pub retained_intervals: u32,
    pub dropped_intervals: u64,
    pub observed_perf_observations: u64,
    pub retained_perf_observations: u32,
    pub dropped_perf_observations: u64,
    pub observed_events: u64,
    pub retained_events: u32,
    pub dropped_events: u64,
}

impl CliCoverage {
    pub fn to_json(&self) -> Value {
        json!({
            "observedFrames": self.observed_frames,
            "retainedFrames": self.retained_frames,
            "droppedOldestFrames": self.dropped_oldest_frames,
            "observedWindowSecs": self.observed_window_secs,
            "retainedWindowSecs": self.retained_window_secs,
            "observedElements": self.observed_elements,
            "retainedElements": self.retained_elements,
            "observedSemanticNodes": self.observed_semantic_nodes,
            "retainedSemanticNodes": self.retained_semantic_nodes,
            "droppedSemanticNodes": self.dropped_semantic_nodes,
            "observedSemanticDeltas": self.observed_semantic_deltas,
            "retainedSemanticDeltas": self.retained_semantic_deltas,
            "droppedSemanticDeltas": self.dropped_semantic_deltas,
            "observedIntervals": self.observed_intervals,
            "retainedIntervals": self.retained_intervals,
            "droppedIntervals": self.dropped_intervals,
            "observedPerfObservations": self.observed_perf_observations,
            "retainedPerfObservations": self.retained_perf_observations,
            "droppedPerfObservations": self.dropped_perf_observations,
            "observedEvents": self.observed_events,
            "retainedEvents": self.retained_events,
            "droppedEvents": self.dropped_events,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliTruncation {
    pub truncated: bool,
    pub byte_budget: usize,
    pub encoded_bytes: usize,
    pub reasons: Vec<String>,
}

impl CliTruncation {
    pub fn to_json(&self) -> Value {
        json!({
            "truncated": self.truncated,
            "byteBudget": self.byte_budget,
            "encodedBytes": self.encoded_bytes,
            "reasons": self.reasons,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliSemanticFlags {
    pub bits: u32,
    pub expanded: Option<bool>,
    pub level: Option<u32>,
}

impl CliSemanticFlags {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("b".into(), json!(self.bits));
        if let Some(exp) = self.expanded {
            obj.insert("exp".into(), json!(exp));
        }
        if let Some(lvl) = self.level {
            obj.insert("lvl".into(), json!(lvl));
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliSemanticNode {
    pub id: u32,
    pub parent: Option<u32>,
    pub role: String,
    pub static_name: Option<String>,
    pub rect_q: [i32; 4],
    pub opacity_q: i32,
    pub flags: CliSemanticFlags,
}

impl CliSemanticNode {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(self.id));
        if let Some(p) = self.parent {
            obj.insert("p".into(), json!(p));
        }
        obj.insert("role".into(), json!(self.role));
        if let Some(name) = &self.static_name {
            obj.insert("name".into(), json!(name));
        }
        obj.insert("r".into(), json!(self.rect_q));
        obj.insert("o".into(), json!(self.opacity_q));
        obj.insert("f".into(), self.flags.to_json());
        Value::Object(obj)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliSemanticSnapshot {
    pub revision: u64,
    pub nodes: Vec<CliSemanticNode>,
}

impl CliSemanticSnapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "revision": self.revision,
            "nodes": self.nodes.iter().map(CliSemanticNode::to_json).collect::<Vec<_>>(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliFirstJump {
    pub local_frame: usize,
    pub rel_ms: f64,
    pub element_ids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliPerfObservation {
    pub frame_index: u32,
    pub kind: String,
    pub value_ms: Option<f32>,
    pub detail_code: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliUnsupportedFeature {
    pub feature: String,
    pub count: u32,
    pub sample_id: Option<u32>,
}

impl CliUnsupportedFeature {
    pub fn to_json(&self) -> Value {
        json!({
            "feature": self.feature,
            "count": self.count,
            "sampleId": self.sample_id,
        })
    }
}

/// Bounded typed `.runecap` v1 payload decoded directly from JSON bytes without a DOM tree.
#[derive(Clone, Debug)]
pub struct RunecapPayload {
    pub capture_kind: String,
    pub exact_replay_supported: bool,
    pub identity: CliIdentity,
    pub privacy: CliPrivacy,
    pub coverage: CliCoverage,
    pub truncation: CliTruncation,
    pub element_count: usize,
    pub frame_rel_ms: Vec<f64>,
    pub first_jump: Option<CliFirstJump>,
    pub semantic: CliSemanticSnapshot,
    pub semantic_delta_count: usize,
    pub frame_intervals: Vec<(u64, f64)>,
    pub perf_observations: Vec<CliPerfObservation>,
    pub unsupported_features: Vec<CliUnsupportedFeature>,
}
