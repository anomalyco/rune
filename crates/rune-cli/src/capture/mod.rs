//! Offline `.runecap` v1 diagnostic bundle reader, first-bad-frame analyzer, semantic diff tool,
//! and live `capture.save` trigger over `--inspect-socket`.
//!
//! # Wire contract parity
//! `rune-cli` intentionally omits a Cargo dependency on `rune` so the CLI stays free of GPU/window
//! crates. Keep every constant, header layout offset, flag cross-check, hard cap, `frameIntervals`
//! tuple (`[frameIndex, dtMs]`), and `IDLE_GAP_THRESHOLD_MS` heuristic synchronized with the
//! canonical implementation in `crates/rune/src/rewind/capture/{mod,format,decode,summary}.rs`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

mod parse;
mod scan;
mod sections;
mod types;
pub mod view;

pub use types::{
    CliCoverage, CliFirstJump, CliIdentity, CliOmitted, CliPerfObservation, CliPrivacy,
    CliSemanticFlags, CliSemanticNode, CliSemanticSnapshot, CliTruncation, CliUnsupportedFeature,
    DecodedRunecap, RunecapHeader, RunecapPayload, SemanticDiff,
};

use crate::CliError;
use crate::args::{CaptureCommand, CaptureDiffArgs, CaptureInspectArgs, CaptureSaveArgs};
use crate::inspect_mcp::send_inspect_rpc;

/// Eight-byte magic prefix matching `rune::rewind::capture::RUNECAP_MAGIC`.
pub const RUNECAP_MAGIC: &[u8; 8] = b"RUNECAP\0";
/// Supported `.runecap` format version (`rune::rewind::capture::RUNECAP_VERSION`).
pub const RUNECAP_VERSION: u16 = 1;
/// Fixed header byte size before canonical JSON payload (`rune::rewind::capture::RUNECAP_HEADER_LEN`).
pub const RUNECAP_HEADER_LEN: usize = 68;
/// Default safety limit when reading `.runecap` files (16 MiB).
pub const MAX_DECODE_BYTES: usize = 16 * 1024 * 1024;
/// Interval threshold (ms) matching `rune::rewind::capture::IDLE_GAP_THRESHOLD_MS`.
pub const IDLE_GAP_THRESHOLD_MS: f64 = 500.0;

pub(super) const HEADER_FLAG_PRIVACY_STRICT: u16 = 1 << 0;
pub(super) const HEADER_FLAG_TRUNCATED: u16 = 1 << 1;
const HEADER_FLAGS_KNOWN: u16 = HEADER_FLAG_PRIVACY_STRICT | HEADER_FLAG_TRUNCATED;

pub(super) const MAX_CAPTURE_FRAMES: u32 = 16_384;
pub(super) const MAX_CAPTURE_ELEMENTS: u32 = 32_768;
pub(super) const MAX_SEMANTIC_NODES: u32 = 32_768;
pub(super) const MAX_SEMANTIC_DELTAS: u32 = 256;
pub(super) const MAX_FRAME_INTERVALS: usize = 1_024;
pub(super) const MAX_PERF_OBSERVATIONS: usize = 256;
pub(super) const MAX_OBSERVED_EVENTS: usize = 512;
pub(super) const MAX_UNSUPPORTED_FEATURES: usize = 128;

const MIN_BYTES_PER_FRAME: usize = 8;
const MIN_BYTES_PER_ELEMENT: usize = 6;
const MIN_BYTES_PER_SEMANTIC_NODE: usize = 12;
const MIN_BYTES_PER_SEMANTIC_DELTA: usize = 12;

/// Escapes ASCII and Unicode control characters (including ESC `0x1B`, CR/LF, DEL `0x7F`, and
/// C1 controls `U+0080..=U+009F` such as 8-bit CSI `U+009B`) so untrusted `.runecap` strings
/// cannot inject terminal escape sequences or forge extra summary lines.
pub(crate) fn escape_terminal_str(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() {
            for esc in ch.escape_default() {
                out.push(esc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Reads at most `max_bytes` from `path` using a bounded `Read::take` stream (avoids TOCTOU
/// races and unbounded reads on growing files or special streams).
pub fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, CliError> {
    let file = File::open(path)
        .map_err(|e| CliError::new(format!("failed to open {}: {e}", path.display())))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", path.display())))?;
    if buf.len() > max_bytes {
        return Err(CliError::new(format!(
            "{} exceeds safety limit of {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(buf)
}

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn check_count(
    field: &str,
    count: u32,
    hard_cap: u32,
    payload_len: usize,
    min_bytes_each: usize,
) -> Result<(), String> {
    let by_size = payload_len / min_bytes_each.max(1);
    let bound = (hard_cap as usize).min(by_size);
    if (count as usize) > bound {
        return Err(count_over_bound(field, count, bound));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn count_over_bound(field: &str, count: u32, bound: usize) -> String {
    format!(".runecap header {field}={count} exceeds bound {bound}")
}

/// `.runecap <name> mismatch: ...`, built off the decode success path.
#[cold]
#[inline(never)]
fn count_mismatch(name: &str, expected: u32, actual: usize) -> String {
    format!(".runecap {name} mismatch: header declares {expected}, payload has {actual}")
}

/// Validates a `.runecap` 68-byte binary header before allocating any payload buffer.
pub fn parse_header(bytes: &[u8], max_bytes: usize) -> Result<RunecapHeader, String> {
    if bytes.len() < RUNECAP_HEADER_LEN {
        return Err(format!(
            "truncated .runecap header: got {} bytes, need {RUNECAP_HEADER_LEN}",
            bytes.len()
        ));
    }
    if &bytes[0..8] != RUNECAP_MAGIC {
        return Err("invalid .runecap magic header".into());
    }
    let version = read_u16_le(bytes, 8);
    if version != RUNECAP_VERSION {
        return Err(format!(
            "unsupported .runecap version {version} (supported: {RUNECAP_VERSION})"
        ));
    }
    let flags = read_u16_le(bytes, 10);
    if flags & !HEADER_FLAGS_KNOWN != 0 {
        return Err(format!(
            "unknown .runecap header flag bits: {:#06x}",
            flags & !HEADER_FLAGS_KNOWN
        ));
    }
    let payload_len = read_u32_le(bytes, 12);
    let frame_count = read_u32_le(bytes, 16);
    let element_count = read_u32_le(bytes, 20);
    let semantic_node_count = read_u32_le(bytes, 24);
    let semantic_delta_count = read_u32_le(bytes, 28);
    let reserved = read_u32_le(bytes, 32);
    if reserved != 0 {
        return Err(format!(
            "non-zero .runecap reserved header field: {reserved}"
        ));
    }

    let max_payload = max_bytes.saturating_sub(RUNECAP_HEADER_LEN);
    let payload_usize = payload_len as usize;
    if payload_usize > max_payload {
        return Err(format!(
            ".runecap payload {payload_usize} bytes exceeds limit {max_payload}"
        ));
    }
    check_count(
        "frame_count",
        frame_count,
        MAX_CAPTURE_FRAMES,
        payload_usize,
        MIN_BYTES_PER_FRAME,
    )?;
    check_count(
        "element_count",
        element_count,
        MAX_CAPTURE_ELEMENTS,
        payload_usize,
        MIN_BYTES_PER_ELEMENT,
    )?;
    check_count(
        "semantic_node_count",
        semantic_node_count,
        MAX_SEMANTIC_NODES,
        payload_usize,
        MIN_BYTES_PER_SEMANTIC_NODE,
    )?;
    check_count(
        "semantic_delta_count",
        semantic_delta_count,
        MAX_SEMANTIC_DELTAS,
        payload_usize,
        MIN_BYTES_PER_SEMANTIC_DELTA,
    )?;

    let mut blake3 = [0u8; 32];
    blake3.copy_from_slice(&bytes[36..68]);
    Ok(RunecapHeader {
        version,
        flags,
        payload_len,
        frame_count,
        element_count,
        semantic_node_count,
        semantic_delta_count,
        blake3,
    })
}

/// Validates and decodes raw `.runecap` bytes under `max_bytes` (including count and flag parity).
pub fn decode_bytes(bytes: &[u8], max_bytes: usize) -> Result<DecodedRunecap, String> {
    if bytes.len() > max_bytes {
        return Err(format!(
            ".runecap size {} bytes exceeds limit {max_bytes}",
            bytes.len()
        ));
    }
    let header = parse_header(bytes, max_bytes)?;
    let payload_bytes = &bytes[RUNECAP_HEADER_LEN..];
    if payload_bytes.len() != header.payload_len as usize {
        return Err(format!(
            ".runecap payload length mismatch: header declares {}, got {}",
            header.payload_len,
            payload_bytes.len()
        ));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&bytes[0..36]);
    hasher.update(payload_bytes);
    if hasher.finalize().as_bytes() != &header.blake3 {
        return Err(".runecap BLAKE3 checksum mismatch".into());
    }

    let payload = parse::decode_payload(payload_bytes)?;

    let check_len = |actual: usize, expected: u32, name: &str| -> Result<(), String> {
        if actual != expected as usize {
            return Err(count_mismatch(name, expected, actual));
        }
        Ok(())
    };
    check_len(payload.frame_rel_ms.len(), header.frame_count, "frame_count")?;
    check_len(payload.element_count, header.element_count, "element_count")?;
    check_len(
        payload.semantic.nodes.len(),
        header.semantic_node_count,
        "semantic_node_count",
    )?;
    check_len(
        payload.semantic_delta_count,
        header.semantic_delta_count,
        "semantic_delta_count",
    )?;

    if header.is_truncated() != payload.truncation.truncated {
        return Err(format!(
            ".runecap header flag truncated={} disagrees with payload value {}",
            header.is_truncated(),
            payload.truncation.truncated
        ));
    }
    let payload_strict = payload.privacy.is_strict();
    if header.is_privacy_strict() != payload_strict {
        return Err(format!(
            ".runecap header flag privacy_strict={} disagrees with payload value {payload_strict}",
            header.is_privacy_strict()
        ));
    }

    Ok(DecodedRunecap {
        header,
        payload,
        total_bytes: bytes.len(),
    })
}

/// Reads and validates a `.runecap` file from disk using bounded streaming I/O.
pub fn read_file(path: &Path) -> Result<DecodedRunecap, CliError> {
    let bytes = read_file_bounded(path, MAX_DECODE_BYTES)?;
    decode_bytes(&bytes, MAX_DECODE_BYTES)
        .map_err(|e| CliError::new(format!("{}: {e}", path.display())))
}

/// Encodes a test `.runecap` v1 binary buffer with valid counts and BLAKE3 checksum.
#[cfg(test)]
pub(crate) fn pack_for_test(payload: &Value, flags: u16) -> Vec<u8> {
    let raw = serde_json::to_vec(payload).unwrap();
    let fc = payload["timelineFrames"].as_array().map_or(0, Vec::len) as u32;
    let ec = payload["timelineElements"].as_array().map_or(0, Vec::len) as u32;
    let sc = payload["semantic"]["nodes"].as_array().map_or(0, Vec::len) as u32;
    let dc = payload["semanticDeltas"].as_array().map_or(0, Vec::len) as u32;
    pack_raw_for_test(&raw, flags, fc, ec, sc, dc)
}

/// Encodes raw JSON bytes into a `.runecap` v1 binary buffer with explicit header counts and valid
/// BLAKE3 checksum for adversarial parser tests.
#[cfg(test)]
pub(crate) fn pack_raw_for_test(
    raw: &[u8],
    flags: u16,
    frame_count: u32,
    element_count: u32,
    semantic_node_count: u32,
    semantic_delta_count: u32,
) -> Vec<u8> {
    let mut prefix = [0u8; 36];
    prefix[0..8].copy_from_slice(RUNECAP_MAGIC);
    prefix[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    prefix[10..12].copy_from_slice(&flags.to_le_bytes());
    prefix[12..16].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    prefix[16..20].copy_from_slice(&frame_count.to_le_bytes());
    prefix[20..24].copy_from_slice(&element_count.to_le_bytes());
    prefix[24..28].copy_from_slice(&semantic_node_count.to_le_bytes());
    prefix[28..32].copy_from_slice(&semantic_delta_count.to_le_bytes());
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(raw);
    let mut out = Vec::with_capacity(RUNECAP_HEADER_LEN + raw.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(hasher.finalize().as_bytes());
    out.extend_from_slice(raw);
    out
}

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
        // O(N) selection of the upper median: `total_cmp` is a total order, so the value at
        // `len / 2` is the one a full sort would put there.
        let mid = active.len() / 2;
        let (_, &mut median, _) = active.select_nth_unstable_by(mid, f64::total_cmp);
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
                detail: format!("capture node #{id} present in expected snapshot is missing"),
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
                detail: format!("unexpected capture node #{id} added"),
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

/// Finds the first difference between two serialized allowlisted semantic snapshots.
pub fn first_semantic_diff(expected: &Value, actual: &Value) -> Option<SemanticDiff> {
    let exp_rev = expected["revision"].as_u64().unwrap_or(0);
    let act_rev = actual["revision"].as_u64().unwrap_or(0);
    let exp_nodes = expected["nodes"].as_array().map_or(&[][..], Vec::as_slice);
    let act_nodes = actual["nodes"].as_array().map_or(&[][..], Vec::as_slice);

    let exp_map: BTreeMap<u64, &Value> = exp_nodes
        .iter()
        .filter_map(|n| n["id"].as_u64().map(|id| (id, n)))
        .collect();
    let act_map: BTreeMap<u64, &Value> = act_nodes
        .iter()
        .filter_map(|n| n["id"].as_u64().map(|id| (id, n)))
        .collect();

    for (&id, &en) in &exp_map {
        if !act_map.contains_key(&id) {
            return Some(SemanticDiff {
                expected_revision: exp_rev,
                actual_revision: act_rev,
                kind: "removed".into(),
                capture_id: id,
                static_name: en["name"].as_str().map(str::to_owned),
                changed_fields: Vec::new(),
                detail: format!("capture node #{id} present in expected snapshot is missing"),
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
                static_name: an["name"].as_str().map(str::to_owned),
                changed_fields: Vec::new(),
                detail: format!("unexpected capture node #{id} added"),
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
                if en.get(wire) != an.get(wire) {
                    changed.push(label.to_owned());
                }
            }
            if !changed.is_empty() {
                return Some(SemanticDiff {
                    expected_revision: exp_rev,
                    actual_revision: act_rev,
                    kind: "updated".into(),
                    capture_id: id,
                    static_name: an["name"].as_str().map(str::to_owned),
                    detail: format!("capture node #{id} changed fields: {}", changed.join(", ")),
                    changed_fields: changed,
                });
            }
        }
    }
    None
}

/// Formats an offline human-readable summary for `rune capture inspect`, escaping control
/// characters from untrusted file strings before printing to the terminal.
pub fn format_inspect_summary(decoded: &DecodedRunecap) -> String {
    let p = &decoded.payload;
    let id = &p.identity;
    let cov = &p.coverage;
    let trunc = &p.truncation;
    let mut out = String::new();
    writeln!(
        out,
        "Observed Diagnostic Capture (.runecap v{}, {} bytes)",
        decoded.header.version, decoded.total_bytes
    )
    .ok();
    writeln!(
        out,
        "  kind: {} | exact_replay_supported: {}",
        escape_terminal_str(&p.capture_kind),
        p.exact_replay_supported
    )
    .ok();
    writeln!(
        out,
        "  build: rune {} ({}/{}) build_id={}",
        escape_terminal_str(&id.rune_version),
        escape_terminal_str(&id.target_os),
        escape_terminal_str(&id.target_arch),
        escape_terminal_str(id.build_id.as_deref().unwrap_or("none"))
    )
    .ok();
    writeln!(
        out,
        "  viewport: {}x{} pt @ {}x | frame {} | semantic revision {}",
        id.viewport_pt[0],
        id.viewport_pt[1],
        id.device_scale,
        id.presented_frame,
        id.commit_revision
    )
    .ok();
    writeln!(
        out,
        "  privacy: {} (strict_header={})",
        escape_terminal_str(&p.privacy.mode),
        decoded.header.is_privacy_strict()
    )
    .ok();
    writeln!(
        out,
        "  truncated: {} (budget={} bytes, reasons={})",
        decoded.header.is_truncated(),
        trunc.byte_budget,
        escape_terminal_str(&json!(trunc.reasons).to_string())
    )
    .ok();
    writeln!(
        out,
        "  coverage: frames={}/{} (dropped_oldest={}), intervals={}/{}, semantic_nodes={}/{}, deltas={}/{}",
        cov.retained_frames,
        cov.observed_frames,
        cov.dropped_oldest_frames,
        cov.retained_intervals,
        cov.observed_intervals,
        cov.retained_semantic_nodes,
        cov.observed_semantic_nodes,
        cov.retained_semantic_deltas,
        cov.observed_semantic_deltas
    )
    .ok();
    match find_first_bad_frame(p) {
        Some(bad) => writeln!(
            out,
            "  first_bad_frame: {}",
            escape_terminal_str(&bad.to_string())
        )
        .ok(),
        None => writeln!(out, "  first_bad_frame: none detected").ok(),
    };
    if !p.unsupported_features.is_empty() {
        let uf_json: Vec<Value> = p
            .unsupported_features
            .iter()
            .map(CliUnsupportedFeature::to_json)
            .collect();
        writeln!(
            out,
            "  unsupported_features: {}",
            escape_terminal_str(&Value::Array(uf_json).to_string())
        )
        .ok();
    }
    out
}

fn resolve_save_path(out: &Path) -> Result<PathBuf, CliError> {
    let has_ext = out
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("runecap"));
    if !has_ext {
        return Err(CliError::usage(
            "`rune capture save --out` path must end with the .runecap extension",
        ));
    }
    if out.is_absolute() {
        Ok(out.to_path_buf())
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| CliError::new(format!("failed to resolve current directory: {e}")))?;
        Ok(cwd.join(out))
    }
}

/// Dispatches `rune capture <subcommand>`.
pub fn run(cmd: &CaptureCommand) -> Result<(), CliError> {
    match cmd {
        CaptureCommand::Inspect(opts) => run_inspect(opts),
        CaptureCommand::Diff(opts) => run_diff(opts),
        CaptureCommand::Save(opts) => run_save(opts),
        CaptureCommand::View(opts) => view::run_view(opts),
    }
}

fn write_json_pretty_stdout(value: &Value, err_prefix: &str) -> Result<(), CliError> {
    use std::io::{self, BufWriter, Write};
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    serde_json::to_writer_pretty(&mut writer, value)
        .map_err(|e| CliError::new(format!("{err_prefix}: {e}")))?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|e| CliError::new(format!("{err_prefix}: {e}")))
}

fn run_inspect(opts: &CaptureInspectArgs) -> Result<(), CliError> {
    let decoded = read_file(&opts.path)?;
    let first_bad = find_first_bad_frame(&decoded.payload);
    if opts.json {
        let uf: Vec<Value> = decoded
            .payload
            .unsupported_features
            .iter()
            .map(CliUnsupportedFeature::to_json)
            .collect();
        let out = json!({
            "version": decoded.header.version,
            "bytes": decoded.total_bytes,
            "privacyStrict": decoded.header.is_privacy_strict(),
            "truncated": decoded.header.is_truncated(),
            "identity": decoded.payload.identity.to_json(),
            "privacy": decoded.payload.privacy.to_json(),
            "coverage": decoded.payload.coverage.to_json(),
            "truncation": decoded.payload.truncation.to_json(),
            "unsupportedFeatures": uf,
            "firstBadFrame": first_bad,
        });
        write_json_pretty_stdout(&out, "failed to serialize summary")?;
    } else {
        print!("{}", format_inspect_summary(&decoded));
    }
    Ok(())
}

fn run_diff(opts: &CaptureDiffArgs) -> Result<(), CliError> {
    let base = read_file(&opts.base)?;
    let other = read_file(&opts.other)?;
    let diff = first_semantic_diff_typed(&base.payload.semantic, &other.payload.semantic);
    if opts.json {
        let out = json!({
            "matched": diff.is_none(),
            "divergence": diff.as_ref().map(SemanticDiff::to_json),
            "baseFirstBadFrame": find_first_bad_frame(&base.payload),
            "otherFirstBadFrame": find_first_bad_frame(&other.payload),
        });
        write_json_pretty_stdout(&out, "failed to serialize diff")?;
    } else if let Some(d) = &diff {
        println!(
            "DIVERGED (expected rev {}, actual rev {}): {}",
            d.expected_revision,
            d.actual_revision,
            escape_terminal_str(&d.detail)
        );
    } else {
        println!("MATCHED: allowlisted semantic trees are identical.");
    }
    if diff.is_some() {
        Err(CliError::with_code("", 4))
    } else {
        Ok(())
    }
}

fn run_save(opts: &CaptureSaveArgs) -> Result<(), CliError> {
    let abs_out = resolve_save_path(&opts.out)?;
    let mut params = serde_json::Map::new();
    params.insert("path".into(), json!(abs_out.to_string_lossy()));
    if let Some(w) = &opts.window {
        params.insert("window".into(), json!(w));
    }
    if let Some(mb) = opts.max_bytes {
        params.insert("maxBytes".into(), json!(mb));
    }
    if let Some(bid) = &opts.build_id {
        params.insert("buildId".into(), json!(bid));
    }
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "capture.save",
        "params": Value::Object(params),
    });
    let resp = send_inspect_rpc(&opts.socket, &req)?;
    if let Some(err) = resp.get("error") {
        return Err(CliError::new(format!(
            "capture.save failed ({}): {}",
            err["code"],
            err["message"].as_str().unwrap_or("unknown error")
        )));
    }
    let result = &resp["result"];
    if opts.json {
        write_json_pretty_stdout(result, "serialize error")?;
    } else {
        println!(
            "Saved .runecap to {} ({} bytes, truncated={}, frames={})",
            result["path"].as_str().unwrap_or(""),
            result["bytes"],
            result["truncated"],
            result["retainedFrames"]
        );
    }
    Ok(())
}
