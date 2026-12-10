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

pub mod view;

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

const HEADER_FLAG_PRIVACY_STRICT: u16 = 1 << 0;
const HEADER_FLAG_TRUNCATED: u16 = 1 << 1;
const HEADER_FLAGS_KNOWN: u16 = HEADER_FLAG_PRIVACY_STRICT | HEADER_FLAG_TRUNCATED;

const MAX_CAPTURE_FRAMES: u32 = 16_384;
const MAX_CAPTURE_ELEMENTS: u32 = 32_768;
const MAX_SEMANTIC_NODES: u32 = 32_768;
const MAX_SEMANTIC_DELTAS: u32 = 256;

const MIN_BYTES_PER_FRAME: usize = 8;
const MIN_BYTES_PER_ELEMENT: usize = 6;
const MIN_BYTES_PER_SEMANTIC_NODE: usize = 12;
const MIN_BYTES_PER_SEMANTIC_DELTA: usize = 12;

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
        self.flags & HEADER_FLAG_PRIVACY_STRICT != 0
    }

    pub const fn is_truncated(&self) -> bool {
        self.flags & HEADER_FLAG_TRUNCATED != 0
    }
}

/// Decoded `.runecap` header + validated JSON body.
#[derive(Clone, Debug)]
pub struct DecodedRunecap {
    pub header: RunecapHeader,
    pub payload: Value,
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
        return Err(format!(
            ".runecap header {field}={count} exceeds bound {bound}"
        ));
    }
    Ok(())
}

fn payload_privacy_is_strict(privacy: &Value) -> bool {
    privacy["mode"].as_str() == Some("strict_allowlist")
        && privacy["rawTextExcluded"].as_bool() == Some(true)
        && privacy["dynamicKeysExcluded"].as_bool() == Some(true)
        && privacy["secureInputExcluded"].as_bool() == Some(true)
        && privacy["imeTextEventsExcluded"].as_bool() == Some(true)
        && privacy["externalEffectsExcluded"].as_bool() == Some(true)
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
    let payload: Value =
        serde_json::from_slice(payload_bytes).map_err(|e| format!("invalid .runecap JSON: {e}"))?;

    let check_len = |actual: Option<usize>, expected: u32, name: &str| -> Result<(), String> {
        let Some(n) = actual else {
            return Err(format!("missing array field {name} in .runecap payload"));
        };
        if n != expected as usize {
            return Err(format!(
                ".runecap {name} mismatch: header declares {expected}, payload has {n}"
            ));
        }
        Ok(())
    };
    check_len(
        payload["timelineFrames"].as_array().map(Vec::len),
        header.frame_count,
        "frame_count",
    )?;
    check_len(
        payload["timelineElements"].as_array().map(Vec::len),
        header.element_count,
        "element_count",
    )?;
    check_len(
        payload["semantic"]["nodes"].as_array().map(Vec::len),
        header.semantic_node_count,
        "semantic_node_count",
    )?;
    check_len(
        payload["semanticDeltas"].as_array().map(Vec::len),
        header.semantic_delta_count,
        "semantic_delta_count",
    )?;

    let Some(payload_truncated) = payload["truncation"]["truncated"].as_bool() else {
        return Err("missing boolean truncation.truncated in .runecap payload".into());
    };
    if header.is_truncated() != payload_truncated {
        return Err(format!(
            ".runecap header flag truncated={} disagrees with payload value {payload_truncated}",
            header.is_truncated()
        ));
    }
    let payload_strict = payload_privacy_is_strict(&payload["privacy"]);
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
    let mut prefix = [0u8; 36];
    prefix[0..8].copy_from_slice(RUNECAP_MAGIC);
    prefix[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    prefix[10..12].copy_from_slice(&flags.to_le_bytes());
    prefix[12..16].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    prefix[16..20].copy_from_slice(&fc.to_le_bytes());
    prefix[20..24].copy_from_slice(&ec.to_le_bytes());
    prefix[24..28].copy_from_slice(&sc.to_le_bytes());
    prefix[28..32].copy_from_slice(&dc.to_le_bytes());
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(&raw);
    let mut out = Vec::with_capacity(RUNECAP_HEADER_LEN + raw.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(hasher.finalize().as_bytes());
    out.extend_from_slice(&raw);
    out
}

/// Finds the earliest observed bad frame (matching `rune::rewind::capture::Runecap::first_bad_frame`)
/// using true observed frame indices (`droppedOldestFrames + localIndex`) and filtering idle gaps.
pub fn find_first_bad_frame(payload: &Value) -> Option<Value> {
    let base_frame = payload["coverage"]["droppedOldestFrames"]
        .as_u64()
        .unwrap_or(0);
    let frames_slice = payload["timelineFrames"].as_array().map(Vec::as_slice);
    let rel_ms_for = |obs_idx: u64| -> Value {
        obs_idx
            .checked_sub(base_frame)
            .and_then(|k| usize::try_from(k).ok())
            .and_then(|k| frames_slice.and_then(|fs| fs.get(k)))
            .and_then(|f| f.get(0))
            .cloned()
            .unwrap_or(Value::Null)
    };

    let mut best: Option<(u64, Value)> = None;
    let mut consider = |idx: u64, val: Value| {
        if best.as_ref().is_none_or(|(b, _)| idx < *b) {
            best = Some((idx, val));
        }
    };

    if let Some(frames) = frames_slice {
        for (idx, frame) in frames.iter().enumerate() {
            let rel_ms = frame.get(0).and_then(Value::as_f64);
            let mut jump_ids = Vec::new();
            if let Some(deltas) = frame.get(1).and_then(Value::as_array) {
                for d in deltas {
                    if d.get(2).and_then(Value::as_u64).unwrap_or(0) != 0
                        && let Some(id) = d.get(0).and_then(Value::as_u64)
                    {
                        jump_ids.push(id);
                    }
                }
            }
            if !jump_ids.is_empty() {
                let obs = base_frame.saturating_add(idx as u64);
                consider(
                    obs,
                    json!({
                        "frameIndex": obs,
                        "relMs": rel_ms,
                        "kind": "geometry_jump",
                        "elementIds": jump_ids,
                    }),
                );
                break;
            }
        }
    }

    if let Some(ivs) = payload["frameIntervals"].as_array() {
        let samples: Vec<(u64, f64)> = ivs
            .iter()
            .filter_map(|pair| {
                let fidx = pair.get(0).and_then(Value::as_u64)?;
                let dt = pair
                    .get(1)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0)?;
                Some((fidx, dt))
            })
            .collect();
        let mut active: Vec<f64> = samples
            .iter()
            .map(|&(_, dt)| dt)
            .filter(|&dt| dt < IDLE_GAP_THRESHOLD_MS)
            .collect();
        if !active.is_empty() {
            active.sort_by(f64::total_cmp);
            let median = active[active.len() / 2];
            let threshold = (median * 2.5).max(25.0);
            if let Some(&(frame_idx, dt)) = samples
                .iter()
                .filter(|&&(_, dt)| dt < IDLE_GAP_THRESHOLD_MS && dt > threshold)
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
    }

    if let Some(obs) = payload["perfObservations"].as_array()
        && let Some(earliest) = obs
            .iter()
            .filter_map(|p| p["f"].as_u64().map(|f| (f, p)))
            .min_by_key(|(f, _)| *f)
    {
        consider(
            earliest.0,
            json!({
                "frameIndex": earliest.0,
                "relMs": rel_ms_for(earliest.0),
                "kind": "perf_observation",
                "observationKind": earliest.1["k"],
                "valueMs": earliest.1["ms"],
                "detailCode": earliest.1["d"],
            }),
        );
    }

    best.map(|(_, v)| v)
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

/// Formats an offline human-readable summary for `rune capture inspect`.
pub fn format_inspect_summary(decoded: &DecodedRunecap) -> String {
    let p = &decoded.payload;
    let id = &p["identity"];
    let priv_ = &p["privacy"];
    let cov = &p["coverage"];
    let trunc = &p["truncation"];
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
        p["captureKind"].as_str().unwrap_or("unknown"),
        p["exactReplaySupported"].as_bool().unwrap_or(false)
    )
    .ok();
    writeln!(
        out,
        "  build: rune {} ({}/{}) build_id={}",
        id["runeVersion"].as_str().unwrap_or("?"),
        id["targetOs"].as_str().unwrap_or("?"),
        id["targetArch"].as_str().unwrap_or("?"),
        id["buildId"].as_str().unwrap_or("none")
    )
    .ok();
    writeln!(
        out,
        "  viewport: {}x{} pt @ {}x | frame {} | semantic revision {}",
        id["viewportPt"][0],
        id["viewportPt"][1],
        id["deviceScale"],
        id["presentedFrame"],
        id["commitRevision"]
    )
    .ok();
    writeln!(
        out,
        "  privacy: {} (strict_header={})",
        priv_["mode"].as_str().unwrap_or("unknown"),
        decoded.header.is_privacy_strict()
    )
    .ok();
    writeln!(
        out,
        "  truncated: {} (budget={} bytes, reasons={})",
        decoded.header.is_truncated(),
        trunc["byteBudget"],
        trunc["reasons"]
    )
    .ok();
    writeln!(
        out,
        "  coverage: frames={}/{} (dropped_oldest={}), intervals={}/{}, semantic_nodes={}/{}, deltas={}/{}",
        cov["retainedFrames"],
        cov["observedFrames"],
        cov["droppedOldestFrames"],
        cov["retainedIntervals"],
        cov["observedIntervals"],
        cov["retainedSemanticNodes"],
        cov["observedSemanticNodes"],
        cov["retainedSemanticDeltas"],
        cov["observedSemanticDeltas"]
    )
    .ok();
    match find_first_bad_frame(p) {
        Some(bad) => writeln!(out, "  first_bad_frame: {bad}").ok(),
        None => writeln!(out, "  first_bad_frame: none detected").ok(),
    };
    if let Some(uf) = p["unsupportedFeatures"].as_array()
        && !uf.is_empty()
    {
        writeln!(out, "  unsupported_features: {}", Value::Array(uf.clone())).ok();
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

fn run_inspect(opts: &CaptureInspectArgs) -> Result<(), CliError> {
    let decoded = read_file(&opts.path)?;
    let first_bad = find_first_bad_frame(&decoded.payload);
    if opts.json {
        let out = json!({
            "version": decoded.header.version,
            "bytes": decoded.total_bytes,
            "privacyStrict": decoded.header.is_privacy_strict(),
            "truncated": decoded.header.is_truncated(),
            "identity": decoded.payload["identity"],
            "privacy": decoded.payload["privacy"],
            "coverage": decoded.payload["coverage"],
            "truncation": decoded.payload["truncation"],
            "unsupportedFeatures": decoded.payload["unsupportedFeatures"],
            "firstBadFrame": first_bad,
        });
        let text = serde_json::to_string_pretty(&out)
            .map_err(|e| CliError::new(format!("failed to serialize summary: {e}")))?;
        println!("{text}");
    } else {
        print!("{}", format_inspect_summary(&decoded));
    }
    Ok(())
}

fn run_diff(opts: &CaptureDiffArgs) -> Result<(), CliError> {
    let base = read_file(&opts.base)?;
    let other = read_file(&opts.other)?;
    let diff = first_semantic_diff(&base.payload["semantic"], &other.payload["semantic"]);
    if opts.json {
        let out = json!({
            "matched": diff.is_none(),
            "divergence": diff.as_ref().map(SemanticDiff::to_json),
            "baseFirstBadFrame": find_first_bad_frame(&base.payload),
            "otherFirstBadFrame": find_first_bad_frame(&other.payload),
        });
        let text = serde_json::to_string_pretty(&out)
            .map_err(|e| CliError::new(format!("failed to serialize diff: {e}")))?;
        println!("{text}");
    } else if let Some(d) = &diff {
        println!(
            "DIVERGED (expected rev {}, actual rev {}): {}",
            d.expected_revision, d.actual_revision, d.detail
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
        let text = serde_json::to_string_pretty(result)
            .map_err(|e| CliError::new(format!("serialize error: {e}")))?;
        println!("{text}");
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
