//! Observed diagnostic capture format (`.runecap`) with privacy-by-default ingestion.
//!
//! A `.runecap` bundle freezes already-materialized observations from a window:
//! - Recent quantized geometry and opacity timeline from [`crate::rewind::Rewind`] / [`crate::rewind::Clip`]
//! - Allowlisted semantic tree snapshots and incremental deltas (capture-local IDs, static roles,
//!   revisions, and compact state flags)
//! - Build, viewport, and device-scale identity
//! - Observed frame intervals, surface counters, and watchdog/perf observations (reported strictly
//!   as observations, never rerun timing guarantees)
//! - Unsupported-feature diagnostics detected on the materialized tree
//! - Explicit truncation and coverage metadata so byte-budget trimming is never silent
//!
//! # Privacy contract
//! By default ([`PrivacyPolicy::Strict`]), raw text, element labels, help tooltips, descriptions,
//! selected text, dynamic/unmarked element keys, full element paths, secure input values, caret
//! text offsets, pre-routing IME/keyboard [`crate::WindowEvent`] payloads, and external network
//! payloads are excluded at ingestion time rather than recorded and redacted later at export.
//!
//! # Scope
//! `.runecap` captures observed behavior for offline diagnosis and does not claim deterministic
//! replay of arbitrary live processes or a universal lossless byte size. For deterministic
//! semantic playback of declared fixtures with explicit external effects, see [`super::replay`].

#[doc(hidden)] pub mod decode;
#[doc(hidden)] pub mod encode;
#[doc(hidden)] pub mod format;
#[doc(hidden)] pub mod ingest;
#[doc(hidden)] pub mod json;
#[doc(hidden)] pub mod recorder;
#[doc(hidden)] pub mod summary;
pub mod viewer;


use std::fmt;

pub use encode::encode_runecap;
pub use format::{decode_runecap, decode_runecap_with_limit, read_header};
#[doc(hidden)] pub use format::{
    semantic_delta_to_json, semantic_node_to_json,
    semantic_snapshot_to_json as semantic_snapshot_json,
};
pub use ingest::{freeze_from_runtime, prepare_from_runtime};
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[doc(hidden)] pub use ingest::prepare_runecap_core;
#[doc(hidden)] pub use ingest::snapshot_semantic_core;
#[doc(hidden)] pub use recorder::sanitize_delta_for_policy;
pub use recorder::{CaptureIdTable, CaptureRecorder};
pub use summary::{diff_semantic_snapshots, first_semantic_divergence};

/// Eight-byte magic prefix identifying a `.runecap` v1 binary envelope.
pub const RUNECAP_MAGIC: &[u8; 8] = b"RUNECAP\0";
/// Current `.runecap` binary/schema version.
pub const RUNECAP_VERSION: u16 = 1;
/// Fixed length (in bytes) of the binary `.runecap` header before the JSON payload.
///
/// Layout (little-endian):
/// - `[0..8]`: magic (`b"RUNECAP\0"`)
/// - `[8..10]`: `version: u16`
/// - `[10..12]`: `flags: u16`
/// - `[12..16]`: `payload_len: u32`
/// - `[16..20]`: `frame_count: u32`
/// - `[20..24]`: `element_count: u32`
/// - `[24..28]`: `semantic_node_count: u32`
/// - `[28..32]`: `semantic_delta_count: u32`
/// - `[32..36]`: `reserved: u32` (must be `0` in v1)
/// - `[36..68]`: `blake3: [u8; 32]` over `header[0..36] || payload`
pub const RUNECAP_HEADER_LEN: usize = 68;

/// Header flag: strict allowlist privacy mode was used during ingestion.
pub const HEADER_FLAG_PRIVACY_STRICT: u16 = 1 << 0;
/// Header flag: one or more sections were truncated to stay inside the byte budget or ring cap.
pub const HEADER_FLAG_TRUNCATED: u16 = 1 << 1;
/// Mask of all header flag bits valid in v1.
pub const HEADER_FLAGS_KNOWN: u16 = HEADER_FLAG_PRIVACY_STRICT | HEADER_FLAG_TRUNCATED;

/// Default maximum encoded `.runecap` bundle size (512 KiB).
///
/// This is an explicit cap, not a lossless fidelity guarantee: whenever retained data exceeds the
/// budget, oldest entries are dropped deterministically and recorded in [`TruncationReport`].
pub const DEFAULT_CAPTURE_MAX_BYTES: usize = 512 * 1024;
/// Minimum allowed byte budget for [`CaptureOptions::max_bytes`].
pub const MIN_CAPTURE_MAX_BYTES: usize = 512;
/// Default safety ceiling when decoding an untrusted `.runecap` file (16 MiB).
pub const MAX_DECODE_BYTES: usize = 16 * 1024 * 1024;

/// Hard pre-allocation bounds validated from the header before decoding payload arrays.
pub const MAX_CAPTURE_FRAMES: u32 = 16_384;
pub const MAX_CAPTURE_ELEMENTS: u32 = 32_768;
pub const MAX_SEMANTIC_NODES: u32 = 32_768;
pub const MAX_SEMANTIC_DELTAS: u32 = 256;
pub const MAX_FRAME_INTERVALS: usize = 1_024;
pub const MAX_PERF_OBSERVATIONS: usize = 256;
pub const MAX_OBSERVED_EVENTS: usize = 512;
pub const MAX_UNSUPPORTED_FEATURES: usize = 128;
/// Maximum entries kept in a single [`CaptureIdTable`] before rejecting unreferenced growth.
pub const MAX_ID_TABLE_ENTRIES: usize = 65_536;
/// Frame interval threshold (ms) above which a gap represents an idle resting pause rather than
/// an active-frame stall spike.
pub const IDLE_GAP_THRESHOLD_MS: f32 = 500.0;

/// Minimum encoded JSON bytes needed per entry, preventing small payloads from claiming huge counts.
#[doc(hidden)] pub const MIN_BYTES_PER_FRAME: usize = 8;
#[doc(hidden)] pub const MIN_BYTES_PER_ELEMENT: usize = 6;
#[doc(hidden)] pub const MIN_BYTES_PER_SEMANTIC_NODE: usize = 12;
#[doc(hidden)] pub const MIN_BYTES_PER_SEMANTIC_DELTA: usize = 12;

/// Parsed fixed binary `.runecap` header validated before payload allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureHeader {
    pub version: u16,
    pub flags: u16,
    pub payload_len: u32,
    pub frame_count: u32,
    pub element_count: u32,
    pub semantic_node_count: u32,
    pub semantic_delta_count: u32,
    pub blake3: [u8; 32],
}

impl CaptureHeader {
    /// Whether the header declares strict privacy-safe ingestion.
    #[inline]
    pub const fn is_privacy_strict(&self) -> bool {
        self.flags & HEADER_FLAG_PRIVACY_STRICT != 0
    }

    /// Whether the header declares truncation.
    #[inline]
    pub const fn is_truncated(&self) -> bool {
        self.flags & HEADER_FLAG_TRUNCATED != 0
    }
}

/// Errors produced when encoding, validating, or decoding a `.runecap` bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// Input was shorter than [`RUNECAP_HEADER_LEN`].
    TruncatedHeader { actual: usize, expected: usize },
    /// Leading magic bytes did not equal [`RUNECAP_MAGIC`].
    BadMagic,
    /// Unsupported binary format version.
    UnsupportedVersion { found: u16, supported: u16 },
    /// Unknown flag bits set in header.
    UnknownFlags(u16),
    /// Non-zero reserved field in v1 header.
    NonZeroReserved(u32),
    /// Declared payload size or total input exceeded caller's limit.
    PayloadTooLarge { size: usize, limit: usize },
    /// Declared payload size did not match trailing byte length.
    PayloadLengthMismatch { declared: usize, actual: usize },
    /// Header count exceeded its hard limit or could not fit inside `payload_len`.
    CountOutOfBounds {
        field: &'static str,
        count: u32,
        max: usize,
    },
    /// Computed BLAKE3 digest did not match header digest.
    ChecksumMismatch,
    /// Payload was not valid UTF-8 JSON matching the v1 schema.
    InvalidPayload(String),
    /// Header count disagreed with the decoded payload array length.
    HeaderCountMismatch {
        field: &'static str,
        header: u32,
        actual: usize,
    },
    /// Header flag bit disagreed with the decoded payload metadata.
    HeaderFlagMismatch {
        flag: &'static str,
        header: bool,
        payload: bool,
    },
    /// Byte budget could not fit even the minimal capture header and metadata.
    BudgetTooSmall { required: usize, limit: usize },
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { actual, expected } => {
                write!(
                    f,
                    "truncated .runecap header: got {actual} bytes, need {expected}"
                )
            }
            Self::BadMagic => f.write_str("invalid .runecap magic header"),
            Self::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported .runecap version {found} (supported: {supported})"
                )
            }
            Self::UnknownFlags(bits) => write!(f, "unknown .runecap header flag bits: {bits:#06x}"),
            Self::NonZeroReserved(v) => write!(f, "non-zero .runecap reserved header field: {v}"),
            Self::PayloadTooLarge { size, limit } => {
                write!(
                    f,
                    ".runecap payload {size} bytes exceeds limit of {limit} bytes"
                )
            }
            Self::PayloadLengthMismatch { declared, actual } => {
                write!(
                    f,
                    ".runecap payload length mismatch: header declares {declared} bytes, got {actual}"
                )
            }
            Self::CountOutOfBounds { field, count, max } => {
                write!(f, ".runecap header {field}={count} exceeds bound {max}")
            }
            Self::ChecksumMismatch => f.write_str(".runecap BLAKE3 checksum mismatch"),
            Self::InvalidPayload(msg) => write!(f, "invalid .runecap payload: {msg}"),
            Self::HeaderCountMismatch {
                field,
                header,
                actual,
            } => {
                write!(
                    f,
                    ".runecap {field} mismatch: header declares {header}, payload has {actual}"
                )
            }
            Self::HeaderFlagMismatch {
                flag,
                header,
                payload,
            } => write!(
                f,
                ".runecap header flag {flag}={header} disagrees with payload value {payload}"
            ),
            Self::BudgetTooSmall { required, limit } => {
                write!(
                    f,
                    ".runecap byte budget {limit} is too small for minimal bundle ({required} bytes)"
                )
            }
        }
    }
}

impl std::error::Error for CaptureError {}

/// Ingestion-time privacy policy controlling which identifiers may enter a capture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PrivacyPolicy {
    /// Default strict mode: capture-local integer IDs and compile-time `El::trace_name` labels
    /// only. Dynamic keys, paths, labels, raw text, secure element names, pre-routing IME/key
    /// events, and external payloads are dropped at ingestion.
    #[default]
    Strict,
    /// Strict mode plus an explicit allowlist of non-sensitive element key strings (still drops
    /// all raw text, labels, dynamic unlisted keys, secure fields, IME/key events, and external
    /// payloads at ingestion).
    Allowlist { keys: Vec<String> },
}

impl PrivacyPolicy {
    /// Whether this policy excludes all dynamic/unmarked keys (no explicit allowlist entries).
    pub fn is_strict(&self) -> bool {
        match self {
            Self::Strict => true,
            Self::Allowlist { keys } => keys.is_empty(),
        }
    }

    /// Approximate heap bytes owned by this policy (used for memory budget accounting).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn approx_bytes(&self) -> usize {
        match self {
            Self::Strict => 0,
            Self::Allowlist { keys } => keys
                .iter()
                .map(|k| std::mem::size_of::<String>().saturating_add(k.len()))
                .sum(),
        }
    }

    /// Returns the wire identifier for this policy.
    pub fn mode_str(&self) -> &'static str {
        match self {
            Self::Strict => "strict_allowlist",
            Self::Allowlist { keys } if keys.is_empty() => "strict_allowlist",
            Self::Allowlist { .. } => "explicit_key_allowlist",
        }
    }

    /// Whether an element key `key` is explicitly allowed by this policy.
    pub fn allows_key(&self, key: &str) -> bool {
        match self {
            Self::Strict => false,
            Self::Allowlist { keys } => keys.iter().any(|k| k == key),
        }
    }

    /// Resolves the allowed static/allowlisted name for a non-secure element.
    ///
    /// Returns `(Some(name), false)` when allowed, `(None, true)` when a dynamic key existed and
    /// was suppressed, or `(None, false)` when the element had no name or key.
    pub fn filter_name(
        &self,
        secure: bool,
        trace_name: Option<&str>,
        key: Option<&str>,
    ) -> (Option<String>, bool) {
        if secure {
            let had_any = trace_name.is_some() || key.is_some();
            return (None, had_any);
        }
        if let Some(s) = trace_name.filter(|s| !s.is_empty()) {
            return (Some(s.to_owned()), false);
        }
        if let Some(k) = key.filter(|k| !k.is_empty()) {
            if self.allows_key(k) {
                return (Some(k.to_owned()), false);
            }
            return (None, true);
        }
        (None, false)
    }
}

/// Options controlling `.runecap` freezing and bounded encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureOptions {
    /// Maximum encoded byte length (including the 68-byte header).
    pub max_bytes: usize,
    /// Ingestion-time privacy policy (defaults to [`PrivacyPolicy::Strict`]).
    pub privacy: PrivacyPolicy,
    /// Optional non-sensitive build/commit identifier supplied by the app.
    pub build_id: Option<String>,
    /// Optional non-sensitive window key (never a user document title by default).
    pub window_label: Option<String>,
    /// Optional extra unsupported features from an already-materialized `FrameSnapshot`.
    pub extra_unsupported: Vec<String>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_CAPTURE_MAX_BYTES,
            privacy: PrivacyPolicy::Strict,
            build_id: None,
            window_label: None,
            extra_unsupported: Vec::new(),
        }
    }
}

/// Counts of sensitive inputs suppressed at ingestion time (never persisted).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OmittedInputs {
    pub ime_text_events: u64,
    pub key_events: u64,
    pub secure_events: u64,
    pub unmarked_keys: u64,
    pub secure_nodes: u64,
    pub external_payloads: u64,
}

/// Explicit privacy report embedded inside every `.runecap`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyReport {
    pub mode: String,
    pub raw_text_excluded: bool,
    pub dynamic_keys_excluded: bool,
    pub secure_input_excluded: bool,
    pub ime_text_events_excluded: bool,
    pub external_effects_excluded: bool,
    pub omitted: OmittedInputs,
}

impl PrivacyReport {
    /// Whether this report satisfies the strict header flag (`HEADER_FLAG_PRIVACY_STRICT`).
    pub fn is_strict(&self) -> bool {
        self.mode == "strict_allowlist"
            && self.raw_text_excluded
            && self.dynamic_keys_excluded
            && self.secure_input_excluded
            && self.ime_text_events_excluded
            && self.external_effects_excluded
    }
}

/// Build, viewport, scale, and commit/present identity at capture freeze time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureIdentity {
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

/// Observed window surface totals snapshot (from `SurfaceCounts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObservedSurfaceCounts {
    pub redraws: u64,
    pub unpaced: u64,
    pub presents: u64,
    pub skipped: u64,
    pub occluded: u64,
    pub timeouts: u64,
    pub outdated: u64,
    pub configures: u64,
}

/// One observed frame interval anchored to its observed frame index (invariant under ring drain
/// and oldest-frame trimming).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameIntervalSample {
    /// Zero-based observed frame index (`coverage.dropped_oldest_frames + local_timeline_index`).
    pub frame_index: u64,
    /// Interval from the previous observed frame in milliseconds (quantized to 0.01 ms).
    pub dt_ms: f32,
}

/// One observed performance/watchdog record (never a promise about rerun timing).
#[derive(Clone, Debug, PartialEq)]
pub struct PerfObservation {
    pub frame_index: u32,
    pub kind: String,
    pub value_ms: Option<f32>,
    pub detail_code: String,
}

/// Coarse non-text input/lifecycle category retained by [`CaptureRecorder`].
#[derive(Clone, Debug, PartialEq)]
pub enum ObservedEventKind {
    PointerButton { pressed: bool },
    PointerMove,
    Wheel,
    Touch,
    Gesture,
    Focused(bool),
    Occluded(bool),
    Resized { width: u32, height: u32 },
    ScaleFactorChanged { scale_q: u32 },
    CloseRequested,
}

/// Timestamp-free, frame-indexed coarse window event (contains zero text, keys, or IME data).
#[derive(Clone, Debug, PartialEq)]
pub struct ObservedEvent {
    pub frame_index: u32,
    pub kind: ObservedEventKind,
}

/// One GPU-specific or unsupported feature detected on already-materialized nodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedFeature {
    pub feature: String,
    pub count: u32,
    pub sample_capture_id: Option<u32>,
}

/// Compact semantic state flags (excludes text content, labels, tooltips, and secrets).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SemanticFlags {
    pub focusable: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub inert: bool,
    pub exiting: bool,
    pub moving: bool,
    pub clips: bool,
    pub scrolling: bool,
    pub item_selected: bool,
    pub busy: bool,
    pub secure: bool,
    pub expanded: Option<bool>,
    pub level: Option<u32>,
    pub scroll_axes: [bool; 2],
    pub material_fallback: bool,
    pub has_blur: bool,
    pub has_backdrop_blur: bool,
}

/// Privacy-safe allowlisted semantic tree node using capture-local integer IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticNode {
    /// Capture-local element identifier (`1..=N`).
    pub id: u32,
    /// Capture-local parent identifier, if any.
    pub parent: Option<u32>,
    /// Static element role name (e.g. `"box"`, `"button"`, `"text"`, `"input"`).
    pub role: String,
    /// Compile-time `El::trace_name` or explicitly allowlisted key (`None` for secure/unmarked).
    pub static_name: Option<String>,
    /// Quantized drawn rect `[x, y, w, h]` in hundredths of a point.
    pub rect_q: [i32; 4],
    /// Quantized effective opacity in thousandths (`0..=1000`).
    pub opacity_q: i32,
    /// Compact boolean and structural flags.
    pub flags: SemanticFlags,
}

/// Allowlisted semantic tree snapshot anchored at one commit revision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SemanticSnapshot {
    pub revision: u64,
    pub nodes: Vec<SemanticNode>,
}

/// Field-level update to an existing [`SemanticNode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticNodeUpdate {
    pub node: SemanticNode,
    pub changed_fields: Vec<String>,
}

/// Incremental semantic delta between `base_revision` and `revision`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SemanticDelta {
    pub base_revision: u64,
    pub revision: u64,
    pub added: Vec<SemanticNode>,
    pub updated: Vec<SemanticNodeUpdate>,
    pub removed: Vec<u32>,
}

/// One element registered in the quantized rewind timeline (capture-local ID only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineElement {
    pub id: u32,
    pub static_name: Option<String>,
    /// Quantized state `[x, y, w, h, opacity]` just before `timeline_frames[0]`, if present.
    pub initial_q: Option<[i32; 5]>,
}

/// One element's change inside a [`TimelineFrame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineDelta {
    pub id: u32,
    /// Low 5 bits select `[x, y, w, h, opacity]`; `0` means the element left the screen.
    pub mask: u8,
    pub values: [i32; 5],
    /// True when the single-frame displacement heuristic flagged a jump.
    pub jump: bool,
}

/// One quantized frame from `Rewind`.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineFrame {
    /// Milliseconds relative to the frozen end of the clip (`<= 0.0`, quantized to 0.01 ms).
    pub rel_ms: f64,
    pub deltas: Vec<TimelineDelta>,
}

/// Machine-readable reasons why part of a `.runecap` capture was truncated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TruncationReason {
    RewindRingEvicted,
    TimelineBudget,
    IntervalsBudget,
    PerfObservationsBudget,
    EventsBudget,
    SemanticDeltasBudget,
    SemanticNodesBudget,
}

impl TruncationReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RewindRingEvicted => "rewind_ring_evicted",
            Self::TimelineBudget => "timeline_budget",
            Self::IntervalsBudget => "intervals_budget",
            Self::PerfObservationsBudget => "perf_observations_budget",
            Self::EventsBudget => "events_budget",
            Self::SemanticDeltasBudget => "semantic_deltas_budget",
            Self::SemanticNodesBudget => "semantic_nodes_budget",
        }
    }

    pub fn from_str_code(s: &str) -> Option<Self> {
        match s {
            "rewind_ring_evicted" => Some(Self::RewindRingEvicted),
            "timeline_budget" => Some(Self::TimelineBudget),
            "intervals_budget" => Some(Self::IntervalsBudget),
            "perf_observations_budget" => Some(Self::PerfObservationsBudget),
            "events_budget" => Some(Self::EventsBudget),
            "semantic_deltas_budget" => Some(Self::SemanticDeltasBudget),
            "semantic_nodes_budget" => Some(Self::SemanticNodesBudget),
            _ => None,
        }
    }
}

/// Explicit coverage counters comparing observed totals against retained items in the bundle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoverageReport {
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

/// Explicit truncation status attached to every `.runecap`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TruncationReport {
    pub truncated: bool,
    pub byte_budget: usize,
    pub encoded_bytes: usize,
    pub reasons: Vec<TruncationReason>,
}

/// Complete observed diagnostic capture (`.runecap` v1).
#[derive(Clone, Debug, PartialEq)]
pub struct Runecap {
    pub schema_version: u16,
    /// Always `"observed_diagnostic"`.
    pub capture_kind: String,
    /// Always `false` for arbitrary live captures; replay requires declared fixture effects.
    pub exact_replay_supported: bool,
    pub identity: CaptureIdentity,
    pub privacy: PrivacyReport,
    pub coverage: CoverageReport,
    pub truncation: TruncationReport,
    pub timeline_elements: Vec<TimelineElement>,
    pub timeline_frames: Vec<TimelineFrame>,
    pub semantic: SemanticSnapshot,
    pub semantic_deltas: Vec<SemanticDelta>,
    /// Observed frame intervals tagged with true observed frame indices (informational only).
    pub frame_intervals: Vec<FrameIntervalSample>,
    pub surface_counts: Option<ObservedSurfaceCounts>,
    pub perf_observations: Vec<PerfObservation>,
    pub observed_events: Vec<ObservedEvent>,
    pub unsupported_features: Vec<UnsupportedFeature>,
}

/// Why a frame was selected as the earliest suspicious ("first bad") observed frame.
#[derive(Clone, Debug, PartialEq)]
pub enum BadFrameReason {
    /// One or more tracked elements jumped further than neighboring frames.
    GeometryJump {
        max_jump_pt: f32,
        element_ids: Vec<u32>,
    },
    /// Observed frame interval spiked far above the clip median.
    FrameIntervalSpike { interval_ms: f32, median_ms: f32 },
    /// A watchdog or surface perf observation was recorded on this frame.
    PerfObservation {
        kind: String,
        value_ms: Option<f32>,
        detail_code: String,
    },
}

/// Earliest anomalous frame discovered by offline analysis of a [`Runecap`].
#[derive(Clone, Debug, PartialEq)]
pub struct BadFrameFinding {
    /// Observed frame index (`coverage.dropped_oldest_frames + retained_index`).
    pub frame_index: u64,
    /// Relative timestamp inside `timeline_frames`, when that frame is still retained.
    pub rel_ms: Option<f64>,
    pub reason: BadFrameReason,
}

/// First difference found between two allowlisted [`SemanticSnapshot`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticDivergence {
    pub expected_revision: u64,
    pub actual_revision: u64,
    pub kind: String,
    pub capture_id: u32,
    pub static_name: Option<String>,
    pub changed_fields: Vec<String>,
    pub detail: String,
}

/// Compact offline diagnostic summary produced by [`Runecap::summarize`].
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureSummary {
    pub retained_frames: usize,
    pub dropped_frames: u64,
    pub timeline_elements: usize,
    pub semantic_nodes: usize,
    pub semantic_revision: u64,
    pub truncated: bool,
    pub median_interval_ms: Option<f32>,
    pub max_interval_ms: Option<f32>,
    /// Observed intervals `>= IDLE_GAP_THRESHOLD_MS` treated as idle resting pauses.
    pub idle_gap_count: usize,
    pub jump_frame_count: usize,
    pub unsupported_feature_count: usize,
    pub first_bad_frame: Option<BadFrameFinding>,
}
