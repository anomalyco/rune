//! Versioned binary header + canonical JSON payload encoder and strictly bounds-checked decoder
//! for `.runecap` v1 bundles.
//!
//! All header counts and payload sizes are validated against hard upper bounds AND against
//! `payload_len` before allocating payload buffers or decoding arrays.

use serde_json::{Map, Value, json};

use super::decode::runecap_from_json;
use super::{
    CaptureError, CaptureHeader, HEADER_FLAG_PRIVACY_STRICT, HEADER_FLAG_TRUNCATED,
    HEADER_FLAGS_KNOWN, MAX_CAPTURE_ELEMENTS, MAX_CAPTURE_FRAMES, MAX_DECODE_BYTES,
    MAX_FRAME_INTERVALS, MAX_OBSERVED_EVENTS, MAX_PERF_OBSERVATIONS, MAX_SEMANTIC_DELTAS,
    MAX_SEMANTIC_NODES, MAX_UNSUPPORTED_FEATURES, MIN_BYTES_PER_ELEMENT, MIN_BYTES_PER_FRAME,
    MIN_BYTES_PER_SEMANTIC_DELTA, MIN_BYTES_PER_SEMANTIC_NODE, MIN_CAPTURE_MAX_BYTES,
    ObservedEvent, ObservedEventKind, RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, Runecap,
    SemanticDelta, SemanticFlags, SemanticNode, SemanticSnapshot, TruncationReason,
};

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn push_reason(reasons: &mut Vec<TruncationReason>, reason: TruncationReason) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// Validates and reads the 68-byte `.runecap` binary header without allocating.
pub fn read_header(bytes: &[u8], max_bytes: usize) -> Result<CaptureHeader, CaptureError> {
    if bytes.len() < RUNECAP_HEADER_LEN {
        return Err(CaptureError::TruncatedHeader {
            actual: bytes.len(),
            expected: RUNECAP_HEADER_LEN,
        });
    }
    if &bytes[0..8] != RUNECAP_MAGIC {
        return Err(CaptureError::BadMagic);
    }
    let version = read_u16_le(bytes, 8);
    if version != RUNECAP_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            found: version,
            supported: RUNECAP_VERSION,
        });
    }
    let flags = read_u16_le(bytes, 10);
    if flags & !HEADER_FLAGS_KNOWN != 0 {
        return Err(CaptureError::UnknownFlags(flags & !HEADER_FLAGS_KNOWN));
    }
    let payload_len = read_u32_le(bytes, 12);
    let frame_count = read_u32_le(bytes, 16);
    let element_count = read_u32_le(bytes, 20);
    let semantic_node_count = read_u32_le(bytes, 24);
    let semantic_delta_count = read_u32_le(bytes, 28);
    let reserved = read_u32_le(bytes, 32);
    if reserved != 0 {
        return Err(CaptureError::NonZeroReserved(reserved));
    }

    let max_payload = max_bytes.saturating_sub(RUNECAP_HEADER_LEN);
    let payload_len_usize = payload_len as usize;
    if payload_len_usize > max_payload {
        return Err(CaptureError::PayloadTooLarge {
            size: payload_len_usize,
            limit: max_payload,
        });
    }

    check_count(
        "frame_count",
        frame_count,
        MAX_CAPTURE_FRAMES,
        payload_len_usize,
        MIN_BYTES_PER_FRAME,
    )?;
    check_count(
        "element_count",
        element_count,
        MAX_CAPTURE_ELEMENTS,
        payload_len_usize,
        MIN_BYTES_PER_ELEMENT,
    )?;
    check_count(
        "semantic_node_count",
        semantic_node_count,
        MAX_SEMANTIC_NODES,
        payload_len_usize,
        MIN_BYTES_PER_SEMANTIC_NODE,
    )?;
    check_count(
        "semantic_delta_count",
        semantic_delta_count,
        MAX_SEMANTIC_DELTAS,
        payload_len_usize,
        MIN_BYTES_PER_SEMANTIC_DELTA,
    )?;

    let mut digest = [0u8; 32];
    digest.copy_from_slice(&bytes[36..68]);
    Ok(CaptureHeader {
        version,
        flags,
        payload_len,
        frame_count,
        element_count,
        semantic_node_count,
        semantic_delta_count,
        blake3: digest,
    })
}

fn check_count(
    field: &'static str,
    count: u32,
    hard_cap: u32,
    payload_len: usize,
    min_bytes_each: usize,
) -> Result<(), CaptureError> {
    let by_size = payload_len / min_bytes_each.max(1);
    let bound = (hard_cap as usize).min(by_size);
    if (count as usize) > bound {
        return Err(CaptureError::CountOutOfBounds {
            field,
            count,
            max: bound,
        });
    }
    Ok(())
}

fn enforce_hard_caps(cap: &mut Runecap) {
    // Enforce hard decoder/header ceilings before writing header counts (deltas before timeline).
    if cap.semantic_deltas.len() > MAX_SEMANTIC_DELTAS as usize {
        let drop_n = cap.semantic_deltas.len() - MAX_SEMANTIC_DELTAS as usize;
        cap.semantic_deltas.drain(..drop_n);
        cap.coverage.dropped_semantic_deltas = cap
            .coverage
            .dropped_semantic_deltas
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticDeltasBudget,
        );
    }
    if cap.observed_events.len() > MAX_OBSERVED_EVENTS {
        let drop_n = cap.observed_events.len() - MAX_OBSERVED_EVENTS;
        cap.observed_events.drain(..drop_n);
        cap.coverage.dropped_events = cap.coverage.dropped_events.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(&mut cap.truncation.reasons, TruncationReason::EventsBudget);
    }
    if cap.frame_intervals.len() > MAX_FRAME_INTERVALS {
        let drop_n = cap.frame_intervals.len() - MAX_FRAME_INTERVALS;
        cap.frame_intervals.drain(..drop_n);
        cap.coverage.dropped_intervals =
            cap.coverage.dropped_intervals.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::IntervalsBudget,
        );
    }
    if cap.perf_observations.len() > MAX_PERF_OBSERVATIONS {
        let drop_n = cap.perf_observations.len() - MAX_PERF_OBSERVATIONS;
        cap.perf_observations.drain(..drop_n);
        cap.coverage.dropped_perf_observations = cap
            .coverage
            .dropped_perf_observations
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::PerfObservationsBudget,
        );
    }
    if cap.timeline_frames.len() > MAX_CAPTURE_FRAMES as usize {
        let drop_n = cap.timeline_frames.len() - MAX_CAPTURE_FRAMES as usize;
        drop_oldest_timeline_frames(cap, drop_n);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
    }
    if cap.timeline_elements.len() > MAX_CAPTURE_ELEMENTS as usize {
        cap.timeline_elements
            .truncate(MAX_CAPTURE_ELEMENTS as usize);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
    }
    if cap.semantic.nodes.len() > MAX_SEMANTIC_NODES as usize {
        let drop_n = cap.semantic.nodes.len() - MAX_SEMANTIC_NODES as usize;
        cap.semantic.nodes.truncate(MAX_SEMANTIC_NODES as usize);
        cap.coverage.dropped_semantic_nodes = cap
            .coverage
            .dropped_semantic_nodes
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticNodesBudget,
        );
    }
    if cap.unsupported_features.len() > MAX_UNSUPPORTED_FEATURES {
        cap.unsupported_features.truncate(MAX_UNSUPPORTED_FEATURES);
        cap.truncation.truncated = true;
    }
}

/// Encodes `cap` into a `.runecap` v1 binary buffer within `max_bytes`, enforcing hard header caps
/// and deterministically dropping oldest observations with explicit truncation & coverage markers.
pub fn encode_runecap(cap: &mut Runecap, max_bytes: usize) -> Result<Vec<u8>, CaptureError> {
    let budget = max_bytes.clamp(MIN_CAPTURE_MAX_BYTES, MAX_DECODE_BYTES);
    if max_bytes < MIN_CAPTURE_MAX_BYTES {
        return Err(CaptureError::BudgetTooSmall {
            required: MIN_CAPTURE_MAX_BYTES,
            limit: max_bytes,
        });
    }
    cap.schema_version = RUNECAP_VERSION;
    cap.truncation.byte_budget = budget;
    enforce_hard_caps(cap);
    sync_retained_counts(cap);

    // Try encoding directly, then progressively trim oldest entries until within `budget`.
    loop {
        let mut candidate = pack_once(cap)?;
        let mut required = candidate.len();
        if candidate.len() <= budget {
            for _ in 0..3 {
                if cap.truncation.encoded_bytes == candidate.len() {
                    return Ok(candidate);
                }
                cap.truncation.encoded_bytes = candidate.len();
                candidate = pack_once(cap)?;
                required = candidate.len();
                if candidate.len() > budget {
                    break;
                }
            }
            if candidate.len() <= budget {
                return Ok(candidate);
            }
        }
        if !trim_one_step(cap, required.saturating_sub(budget)) {
            return Err(CaptureError::BudgetTooSmall {
                required,
                limit: budget,
            });
        }
        sync_retained_counts(cap);
    }
}

fn trim_one_step(cap: &mut Runecap, excess: usize) -> bool {
    // 1. Trim semantic deltas before timeline so first-bad-frame geometry history survives longest.
    if !cap.semantic_deltas.is_empty() {
        let drop_n = (cap.semantic_deltas.len() / 2).max(1);
        cap.semantic_deltas.drain(..drop_n);
        cap.coverage.dropped_semantic_deltas = cap
            .coverage
            .dropped_semantic_deltas
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticDeltasBudget,
        );
        return true;
    }
    // 2. Drop oldest coarse observed events.
    if !cap.observed_events.is_empty() {
        let drop_n = (cap.observed_events.len() / 2).max(1);
        cap.observed_events.drain(..drop_n);
        cap.coverage.dropped_events = cap.coverage.dropped_events.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(&mut cap.truncation.reasons, TruncationReason::EventsBudget);
        return true;
    }
    // 3. Drop oldest frame intervals.
    if !cap.frame_intervals.is_empty() {
        let drop_n = (cap.frame_intervals.len() / 2).max(1);
        cap.frame_intervals.drain(..drop_n);
        cap.coverage.dropped_intervals =
            cap.coverage.dropped_intervals.saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::IntervalsBudget,
        );
        return true;
    }
    // 4. Drop oldest perf observations.
    if !cap.perf_observations.is_empty() {
        let drop_n = (cap.perf_observations.len() / 2).max(1);
        cap.perf_observations.drain(..drop_n);
        cap.coverage.dropped_perf_observations = cap
            .coverage
            .dropped_perf_observations
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::PerfObservationsBudget,
        );
        return true;
    }
    // 5. Fold and drop oldest timeline frames.
    if !cap.timeline_frames.is_empty() {
        let drop_n = if excess > 4096 && cap.timeline_frames.len() > 4 {
            cap.timeline_frames.len() / 2
        } else {
            1
        };
        drop_oldest_timeline_frames(cap, drop_n);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
        return true;
    }
    // 6. Drop excess timeline element declarations when no frames remain.
    if !cap.timeline_elements.is_empty() {
        let keep = cap.timeline_elements.len() / 2;
        cap.timeline_elements.truncate(keep);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::TimelineBudget,
        );
        return true;
    }
    // 7. Last resort: drop trailing semantic nodes from the snapshot.
    if !cap.semantic.nodes.is_empty() {
        let drop_n = (cap.semantic.nodes.len() / 2).max(1);
        let new_len = cap.semantic.nodes.len() - drop_n;
        cap.semantic.nodes.truncate(new_len);
        cap.coverage.dropped_semantic_nodes = cap
            .coverage
            .dropped_semantic_nodes
            .saturating_add(drop_n as u64);
        cap.truncation.truncated = true;
        push_reason(
            &mut cap.truncation.reasons,
            TruncationReason::SemanticNodesBudget,
        );
        return true;
    }
    false
}

fn drop_oldest_timeline_frames(cap: &mut Runecap, drop_n: usize) {
    let n = drop_n.min(cap.timeline_frames.len());
    for frame in cap.timeline_frames.drain(..n) {
        for d in frame.deltas {
            if let Some(el) = cap.timeline_elements.iter_mut().find(|e| e.id == d.id) {
                if d.mask == 0 {
                    el.initial_q = None;
                } else {
                    let mut q = el.initial_q.unwrap_or([0; 5]);
                    for (bit, slot) in q.iter_mut().enumerate() {
                        if d.mask & (1 << bit) != 0 {
                            *slot = d.values[bit];
                        }
                    }
                    el.initial_q = Some(q);
                }
            }
        }
    }
    cap.coverage.dropped_oldest_frames =
        cap.coverage.dropped_oldest_frames.saturating_add(n as u64);
    // Drop timeline elements no longer referenced by base state or remaining frames.
    let mut keep_ids = std::collections::BTreeSet::new();
    for el in &cap.timeline_elements {
        if el.initial_q.is_some() {
            keep_ids.insert(el.id);
        }
    }
    for f in &cap.timeline_frames {
        for d in &f.deltas {
            keep_ids.insert(d.id);
        }
    }
    cap.timeline_elements.retain(|el| keep_ids.contains(&el.id));
}

fn sync_retained_counts(cap: &mut Runecap) {
    cap.coverage.retained_frames = cap.timeline_frames.len() as u32;
    cap.coverage.retained_elements = cap.timeline_elements.len() as u32;
    cap.coverage.retained_semantic_nodes = cap.semantic.nodes.len() as u32;
    cap.coverage.retained_semantic_deltas = cap.semantic_deltas.len() as u32;
    cap.coverage.retained_intervals = cap.frame_intervals.len() as u32;
    cap.coverage.retained_perf_observations = cap.perf_observations.len() as u32;
    cap.coverage.retained_events = cap.observed_events.len() as u32;
    cap.coverage.retained_window_secs =
        match (cap.timeline_frames.first(), cap.timeline_frames.last()) {
            (Some(a), Some(b)) => ((b.rel_ms - a.rel_ms) / 1000.0).max(0.0),
            _ => 0.0,
        };
}

fn pack_once(cap: &Runecap) -> Result<Vec<u8>, CaptureError> {
    let payload_val = runecap_to_json(cap);
    let payload = serde_json::to_vec(&payload_val)
        .map_err(|e| CaptureError::InvalidPayload(e.to_string()))?;
    let payload_len = u32::try_from(payload.len()).map_err(|_| CaptureError::PayloadTooLarge {
        size: payload.len(),
        limit: u32::MAX as usize,
    })?;
    let mut flags = 0u16;
    if cap.privacy.is_strict() {
        flags |= HEADER_FLAG_PRIVACY_STRICT;
    }
    if cap.truncation.truncated {
        flags |= HEADER_FLAG_TRUNCATED;
    }
    let mut header_prefix = [0u8; 36];
    header_prefix[0..8].copy_from_slice(RUNECAP_MAGIC);
    header_prefix[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    header_prefix[10..12].copy_from_slice(&flags.to_le_bytes());
    header_prefix[12..16].copy_from_slice(&payload_len.to_le_bytes());
    header_prefix[16..20].copy_from_slice(&(cap.timeline_frames.len() as u32).to_le_bytes());
    header_prefix[20..24].copy_from_slice(&(cap.timeline_elements.len() as u32).to_le_bytes());
    header_prefix[24..28].copy_from_slice(&(cap.semantic.nodes.len() as u32).to_le_bytes());
    header_prefix[28..32].copy_from_slice(&(cap.semantic_deltas.len() as u32).to_le_bytes());
    // [32..36] reserved = 0.

    let mut hasher = blake3::Hasher::new();
    hasher.update(&header_prefix);
    hasher.update(&payload);
    let digest = hasher.finalize();

    let mut out = Vec::with_capacity(RUNECAP_HEADER_LEN + payload.len());
    out.extend_from_slice(&header_prefix);
    out.extend_from_slice(digest.as_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decodes a `.runecap` bundle using [`MAX_DECODE_BYTES`] as the safety limit.
pub fn decode_runecap(bytes: &[u8]) -> Result<Runecap, CaptureError> {
    decode_runecap_with_limit(bytes, MAX_DECODE_BYTES)
}

/// Decodes a `.runecap` bundle with strict pre-allocation header and BLAKE3 validation.
pub fn decode_runecap_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Runecap, CaptureError> {
    if bytes.len() > max_bytes {
        return Err(CaptureError::PayloadTooLarge {
            size: bytes.len(),
            limit: max_bytes,
        });
    }
    let header = read_header(bytes, max_bytes)?;
    let payload = &bytes[RUNECAP_HEADER_LEN..];
    if payload.len() != header.payload_len as usize {
        return Err(CaptureError::PayloadLengthMismatch {
            declared: header.payload_len as usize,
            actual: payload.len(),
        });
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(&bytes[0..36]);
    hasher.update(payload);
    if hasher.finalize().as_bytes() != &header.blake3 {
        return Err(CaptureError::ChecksumMismatch);
    }

    let value: Value = serde_json::from_slice(payload)
        .map_err(|e| CaptureError::InvalidPayload(format!("json decode: {e}")))?;
    let cap = runecap_from_json(&value)?;

    if cap.timeline_frames.len() != header.frame_count as usize {
        return Err(CaptureError::HeaderCountMismatch {
            field: "frame_count",
            header: header.frame_count,
            actual: cap.timeline_frames.len(),
        });
    }
    if cap.timeline_elements.len() != header.element_count as usize {
        return Err(CaptureError::HeaderCountMismatch {
            field: "element_count",
            header: header.element_count,
            actual: cap.timeline_elements.len(),
        });
    }
    if cap.semantic.nodes.len() != header.semantic_node_count as usize {
        return Err(CaptureError::HeaderCountMismatch {
            field: "semantic_node_count",
            header: header.semantic_node_count,
            actual: cap.semantic.nodes.len(),
        });
    }
    if cap.semantic_deltas.len() != header.semantic_delta_count as usize {
        return Err(CaptureError::HeaderCountMismatch {
            field: "semantic_delta_count",
            header: header.semantic_delta_count,
            actual: cap.semantic_deltas.len(),
        });
    }
    if header.is_truncated() != cap.truncation.truncated {
        return Err(CaptureError::HeaderFlagMismatch {
            flag: "truncated",
            header: header.is_truncated(),
            payload: cap.truncation.truncated,
        });
    }
    if header.is_privacy_strict() != cap.privacy.is_strict() {
        return Err(CaptureError::HeaderFlagMismatch {
            flag: "privacy_strict",
            header: header.is_privacy_strict(),
            payload: cap.privacy.is_strict(),
        });
    }
    Ok(cap)
}

pub(crate) fn semantic_node_to_json(n: &SemanticNode) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(n.id));
    if let Some(p) = n.parent {
        obj.insert("p".into(), json!(p));
    }
    obj.insert("role".into(), json!(n.role));
    if let Some(name) = &n.static_name {
        obj.insert("name".into(), json!(name));
    }
    obj.insert("r".into(), json!(n.rect_q));
    obj.insert("o".into(), json!(n.opacity_q));
    obj.insert("f".into(), flags_to_json(&n.flags));
    Value::Object(obj)
}

fn flags_to_json(f: &SemanticFlags) -> Value {
    let mut bits = 0u32;
    if f.focusable {
        bits |= 1 << 0;
    }
    if f.focused {
        bits |= 1 << 1;
    }
    if f.focus_visible {
        bits |= 1 << 2;
    }
    if f.inert {
        bits |= 1 << 3;
    }
    if f.exiting {
        bits |= 1 << 4;
    }
    if f.moving {
        bits |= 1 << 5;
    }
    if f.clips {
        bits |= 1 << 6;
    }
    if f.scrolling {
        bits |= 1 << 7;
    }
    if f.item_selected {
        bits |= 1 << 8;
    }
    if f.busy {
        bits |= 1 << 9;
    }
    if f.secure {
        bits |= 1 << 10;
    }
    if f.scroll_axes[0] {
        bits |= 1 << 11;
    }
    if f.scroll_axes[1] {
        bits |= 1 << 12;
    }
    if f.material_fallback {
        bits |= 1 << 13;
    }
    if f.has_blur {
        bits |= 1 << 14;
    }
    if f.has_backdrop_blur {
        bits |= 1 << 15;
    }
    let mut obj = Map::new();
    obj.insert("b".into(), json!(bits));
    if let Some(exp) = f.expanded {
        obj.insert("exp".into(), json!(exp));
    }
    if let Some(lvl) = f.level {
        obj.insert("lvl".into(), json!(lvl));
    }
    Value::Object(obj)
}

pub(crate) fn semantic_snapshot_to_json(s: &SemanticSnapshot) -> Value {
    json!({
        "revision": s.revision,
        "nodes": s.nodes.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
    })
}

pub(crate) fn semantic_delta_to_json(d: &SemanticDelta) -> Value {
    json!({
        "baseRevision": d.base_revision,
        "revision": d.revision,
        "added": d.added.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
        "updated": d.updated.iter().map(|u| json!({
            "node": semantic_node_to_json(&u.node),
            "changedFields": u.changed_fields,
        })).collect::<Vec<_>>(),
        "removed": d.removed,
    })
}

fn event_to_json(ev: &ObservedEvent) -> Value {
    let (k, a, b) = match ev.kind {
        ObservedEventKind::PointerButton { pressed } => ("ptr_btn", i64::from(pressed), 0i64),
        ObservedEventKind::PointerMove => ("ptr_move", 0, 0),
        ObservedEventKind::Wheel => ("wheel", 0, 0),
        ObservedEventKind::Touch => ("touch", 0, 0),
        ObservedEventKind::Gesture => ("gesture", 0, 0),
        ObservedEventKind::Focused(v) => ("focused", i64::from(v), 0),
        ObservedEventKind::Occluded(v) => ("occluded", i64::from(v), 0),
        ObservedEventKind::Resized { width, height } => {
            ("resized", i64::from(width), i64::from(height))
        }
        ObservedEventKind::ScaleFactorChanged { scale_q } => ("scale", i64::from(scale_q), 0),
        ObservedEventKind::CloseRequested => ("close_req", 0, 0),
    };
    json!([ev.frame_index, k, a, b])
}

fn runecap_to_json(cap: &Runecap) -> Value {
    let elements: Vec<Value> = cap
        .timeline_elements
        .iter()
        .map(|el| {
            let mut m = Map::new();
            m.insert("id".into(), json!(el.id));
            if let Some(name) = &el.static_name {
                m.insert("name".into(), json!(name));
            }
            if let Some(q) = el.initial_q {
                m.insert("q".into(), json!(q));
            }
            Value::Object(m)
        })
        .collect();
    let frames: Vec<Value> = cap
        .timeline_frames
        .iter()
        .map(|f| {
            let ds: Vec<Value> = f
                .deltas
                .iter()
                .map(|d| {
                    let mut vals = Vec::with_capacity(5);
                    for (bit, &val) in d.values.iter().enumerate() {
                        if d.mask & (1 << bit) != 0 {
                            vals.push(val);
                        }
                    }
                    json!([d.id, d.mask, u8::from(d.jump), vals])
                })
                .collect();
            json!([f.rel_ms, ds])
        })
        .collect();
    let surface = cap.surface_counts.map(|s| {
        json!({
            "redraws": s.redraws,
            "unpaced": s.unpaced,
            "presents": s.presents,
            "skipped": s.skipped,
            "occluded": s.occluded,
            "timeouts": s.timeouts,
            "outdated": s.outdated,
            "configures": s.configures,
        })
    });
    let perfs: Vec<Value> = cap
        .perf_observations
        .iter()
        .map(|p| {
            json!({
                "f": p.frame_index,
                "k": p.kind,
                "ms": p.value_ms,
                "d": p.detail_code,
            })
        })
        .collect();
    let unsupported: Vec<Value> = cap
        .unsupported_features
        .iter()
        .map(|u| {
            json!({
                "feature": u.feature,
                "count": u.count,
                "sampleId": u.sample_capture_id,
            })
        })
        .collect();
    let reasons: Vec<&str> = cap.truncation.reasons.iter().map(|r| r.as_str()).collect();
    json!({
        "schemaVersion": cap.schema_version,
        "captureKind": cap.capture_kind,
        "exactReplaySupported": cap.exact_replay_supported,
        "identity": {
            "runeVersion": cap.identity.rune_version,
            "targetOs": cap.identity.target_os,
            "targetArch": cap.identity.target_arch,
            "viewportPt": cap.identity.viewport_pt,
            "deviceScale": cap.identity.device_scale,
            "darkSystem": cap.identity.dark_system,
            "reducedMotion": cap.identity.reduced_motion,
            "commitRevision": cap.identity.commit_revision,
            "presentedFrame": cap.identity.presented_frame,
            "windowLabel": cap.identity.window_label,
            "buildId": cap.identity.build_id,
        },
        "privacy": {
            "mode": cap.privacy.mode,
            "rawTextExcluded": cap.privacy.raw_text_excluded,
            "dynamicKeysExcluded": cap.privacy.dynamic_keys_excluded,
            "secureInputExcluded": cap.privacy.secure_input_excluded,
            "imeTextEventsExcluded": cap.privacy.ime_text_events_excluded,
            "externalEffectsExcluded": cap.privacy.external_effects_excluded,
            "omitted": {
                "imeTextEvents": cap.privacy.omitted.ime_text_events,
                "keyEvents": cap.privacy.omitted.key_events,
                "secureEvents": cap.privacy.omitted.secure_events,
                "unmarkedKeys": cap.privacy.omitted.unmarked_keys,
                "secureNodes": cap.privacy.omitted.secure_nodes,
                "externalPayloads": cap.privacy.omitted.external_payloads,
            },
        },
        "coverage": {
            "observedFrames": cap.coverage.observed_frames,
            "retainedFrames": cap.coverage.retained_frames,
            "droppedOldestFrames": cap.coverage.dropped_oldest_frames,
            "observedWindowSecs": cap.coverage.observed_window_secs,
            "retainedWindowSecs": cap.coverage.retained_window_secs,
            "observedElements": cap.coverage.observed_elements,
            "retainedElements": cap.coverage.retained_elements,
            "observedSemanticNodes": cap.coverage.observed_semantic_nodes,
            "retainedSemanticNodes": cap.coverage.retained_semantic_nodes,
            "droppedSemanticNodes": cap.coverage.dropped_semantic_nodes,
            "observedSemanticDeltas": cap.coverage.observed_semantic_deltas,
            "retainedSemanticDeltas": cap.coverage.retained_semantic_deltas,
            "droppedSemanticDeltas": cap.coverage.dropped_semantic_deltas,
            "observedIntervals": cap.coverage.observed_intervals,
            "retainedIntervals": cap.coverage.retained_intervals,
            "droppedIntervals": cap.coverage.dropped_intervals,
            "observedPerfObservations": cap.coverage.observed_perf_observations,
            "retainedPerfObservations": cap.coverage.retained_perf_observations,
            "droppedPerfObservations": cap.coverage.dropped_perf_observations,
            "observedEvents": cap.coverage.observed_events,
            "retainedEvents": cap.coverage.retained_events,
            "droppedEvents": cap.coverage.dropped_events,
        },
        "truncation": {
            "truncated": cap.truncation.truncated,
            "byteBudget": cap.truncation.byte_budget,
            "encodedBytes": cap.truncation.encoded_bytes,
            "reasons": reasons,
        },
        "timelineElements": elements,
        "timelineFrames": frames,
        "semantic": semantic_snapshot_to_json(&cap.semantic),
        "semanticDeltas": cap.semantic_deltas.iter().map(semantic_delta_to_json).collect::<Vec<_>>(),
        "frameIntervals": cap.frame_intervals.iter().map(|s| json!([s.frame_index, s.dt_ms])).collect::<Vec<_>>(),
        "surfaceCounts": surface,
        "perfObservations": perfs,
        "observedEvents": cap.observed_events.iter().map(event_to_json).collect::<Vec<_>>(),
        "unsupportedFeatures": unsupported,
    })
}
