//! Versioned binary header reader, strictly bounds-checked decoder, and semantic JSON helpers for
//! `.runecap` v1 bundles.
//!
//! All header counts and payload sizes are validated against hard upper bounds AND against
//! `payload_len` before allocating payload buffers or decoding arrays.

use rune_json::{Value, json};

use super::decode::decode_runecap_payload;
use super::{
    CaptureError, CaptureHeader, HEADER_FLAGS_KNOWN, MAX_CAPTURE_ELEMENTS, MAX_CAPTURE_FRAMES,
    MAX_DECODE_BYTES, MAX_SEMANTIC_DELTAS, MAX_SEMANTIC_NODES, MIN_BYTES_PER_ELEMENT,
    MIN_BYTES_PER_FRAME, MIN_BYTES_PER_SEMANTIC_DELTA, MIN_BYTES_PER_SEMANTIC_NODE,
    RUNECAP_HEADER_LEN, RUNECAP_MAGIC, RUNECAP_VERSION, Runecap, SemanticDelta, SemanticFlags,
    SemanticNode, SemanticSnapshot,
};

/// `(field, hard cap, minimum payload bytes per entry)` for each header count, in header order.
const HEADER_COUNTS: [(&str, u32, usize); 4] = [
    ("frame_count", MAX_CAPTURE_FRAMES, MIN_BYTES_PER_FRAME),
    ("element_count", MAX_CAPTURE_ELEMENTS, MIN_BYTES_PER_ELEMENT),
    (
        "semantic_node_count",
        MAX_SEMANTIC_NODES,
        MIN_BYTES_PER_SEMANTIC_NODE,
    ),
    (
        "semantic_delta_count",
        MAX_SEMANTIC_DELTAS,
        MIN_BYTES_PER_SEMANTIC_DELTA,
    ),
];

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
    let counts = [16, 20, 24, 28].map(|off| read_u32_le(bytes, off));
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

    for ((field, hard_cap, min_bytes_each), count) in HEADER_COUNTS.into_iter().zip(counts) {
        let max = (hard_cap as usize).min(payload_len_usize / min_bytes_each.max(1));
        if (count as usize) > max {
            return Err(CaptureError::CountOutOfBounds { field, count, max });
        }
    }
    let [
        frame_count,
        element_count,
        semantic_node_count,
        semantic_delta_count,
    ] = counts;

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

    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&bytes[0..36]);
    hasher.update(payload);
    if hasher.finalize().as_bytes() != &header.blake3 {
        return Err(CaptureError::ChecksumMismatch);
    }

    let cap = decode_runecap_payload(payload)?;

    let counts = [
        (header.frame_count, cap.timeline_frames.len()),
        (header.element_count, cap.timeline_elements.len()),
        (header.semantic_node_count, cap.semantic.nodes.len()),
        (header.semantic_delta_count, cap.semantic_deltas.len()),
    ];
    for ((field, _, _), (declared, actual)) in HEADER_COUNTS.into_iter().zip(counts) {
        if actual != declared as usize {
            return Err(CaptureError::HeaderCountMismatch {
                field,
                header: declared,
                actual,
            });
        }
    }
    for (flag, declared, payload) in [
        ("truncated", header.is_truncated(), cap.truncation.truncated),
        (
            "privacy_strict",
            header.is_privacy_strict(),
            cap.privacy.is_strict(),
        ),
    ] {
        if declared != payload {
            return Err(CaptureError::HeaderFlagMismatch {
                flag,
                header: declared,
                payload,
            });
        }
    }
    Ok(cap)
}

/// Packs [`SemanticFlags`] booleans into the canonical v1 bitmask (`f.b`).
pub(super) const fn semantic_flags_bits(f: &SemanticFlags) -> u32 {
    (f.focusable as u32)
        | ((f.focused as u32) << 1)
        | ((f.focus_visible as u32) << 2)
        | ((f.inert as u32) << 3)
        | ((f.exiting as u32) << 4)
        | ((f.moving as u32) << 5)
        | ((f.clips as u32) << 6)
        | ((f.scrolling as u32) << 7)
        | ((f.item_selected as u32) << 8)
        | ((f.busy as u32) << 9)
        | ((f.secure as u32) << 10)
        | ((f.scroll_axes[0] as u32) << 11)
        | ((f.scroll_axes[1] as u32) << 12)
        | ((f.material_fallback as u32) << 13)
        | ((f.has_blur as u32) << 14)
        | ((f.has_backdrop_blur as u32) << 15)
}

pub(crate) fn semantic_node_to_json(n: &SemanticNode) -> Value {
    let mut obj = Vec::with_capacity(7);
    obj.push(("id".into(), json!(n.id)));
    if let Some(p) = n.parent {
        obj.push(("p".into(), json!(p)));
    }
    obj.push(("role".into(), json!(&n.role)));
    if let Some(name) = &n.static_name {
        obj.push(("name".into(), json!(name)));
    }
    obj.push(("r".into(), json!(n.rect_q)));
    obj.push(("o".into(), json!(n.opacity_q)));
    obj.push(("f".into(), flags_to_json(&n.flags)));
    Value::Object(obj)
}

fn flags_to_json(f: &SemanticFlags) -> Value {
    let mut obj = Vec::with_capacity(3);
    obj.push(("b".into(), json!(semantic_flags_bits(f))));
    if let Some(exp) = f.expanded {
        obj.push(("exp".into(), json!(exp)));
    }
    if let Some(lvl) = f.level {
        obj.push(("lvl".into(), json!(lvl)));
    }
    Value::Object(obj)
}

pub(crate) fn semantic_snapshot_to_json(s: &SemanticSnapshot) -> serde_json::Value {
    let value = json!({
        "revision": s.revision,
        "nodes": s.nodes.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
    });
    // Transitional bridge while `rewind::replay::ReplayPlan::to_json` still uses `serde_json`.
    serde_json::from_str(&value.to_string()).unwrap_or(serde_json::Value::Null)
}

pub(crate) fn semantic_delta_to_json(d: &SemanticDelta) -> Value {
    json!({
        "baseRevision": d.base_revision,
        "revision": d.revision,
        "added": d.added.iter().map(semantic_node_to_json).collect::<Vec<_>>(),
        "updated": d.updated.iter().map(|u| json!({
            "node": semantic_node_to_json(&u.node),
            "changedFields": &u.changed_fields,
        })).collect::<Vec<_>>(),
        "removed": &d.removed,
    })
}
