//! Versioned binary header reader, strictly bounds-checked decoder, and semantic JSON helpers for
//! `.runecap` v1 bundles.
//!
//! All header counts and payload sizes are validated against hard upper bounds AND against
//! `payload_len` before allocating payload buffers or decoding arrays.

use serde_json::{Map, Value, json};

use super::decode::runecap_from_json;
use super::{
    CaptureError, CaptureHeader, HEADER_FLAGS_KNOWN, MAX_CAPTURE_ELEMENTS, MAX_CAPTURE_FRAMES,
    MAX_DECODE_BYTES, MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MIN_BYTES_PER_ELEMENT,
    MIN_BYTES_PER_FRAME, MIN_BYTES_PER_SEMANTIC_DELTA, MIN_BYTES_PER_SEMANTIC_NODE,
    RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, Runecap, SemanticDelta, SemanticFlags,
    SemanticNode, SemanticSnapshot,
};

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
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

/// Packs [`SemanticFlags`] booleans into the canonical v1 bitmask (`f.b`).
pub(super) const fn semantic_flags_bits(f: &SemanticFlags) -> u32 {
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
    bits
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
    let mut obj = Map::new();
    obj.insert("b".into(), json!(semantic_flags_bits(f)));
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
