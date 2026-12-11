//! Pure-Rust wire protocol, limit validation, and lifecycle state machine for
//! `rune::web::WasmWorker`: a reusable browser Web Worker host for separately built `.wasm`
//! modules.
//!
//! Kept under `platform/web_math` so every wire framing invariant, byte cap, monotonic request-ID
//! check, stale-reply guard, deadline timeout, backoff, and teardown transition compiles and runs
//! in native unit tests off `wasm32`.

use std::collections::VecDeque;
use std::fmt;

use crate::machine::{Attempt, Effects, Seq};

/// Four-byte wire framing magic (`RW01` = Rune Worker v1).
pub const WIRE_MAGIC: [u8; 4] = *b"RW01";
/// Wire protocol version understood by this host and its Worker script.
pub const WIRE_VERSION: u8 = 1;
/// Fixed little-endian header size in bytes:
/// `[magic:4][version:1][kind:1][reserved:2][request_id:4][payload_len:4]`.
pub const WIRE_HEADER_BYTES: usize = 16;

/// WebAssembly binary magic prefix (`\0asm`).
pub const WASM_MAGIC: [u8; 4] = *b"\0asm";
/// Minimum valid WebAssembly binary size (`\0asm` magic + 4-byte version).
pub const MIN_WASM_BYTES: usize = 8;

/// Default maximum `.wasm` module size accepted by fetch or raw-bytes init (4 MiB).
pub const DEFAULT_MAX_WASM_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum input payload bytes per request (64 KiB).
pub const DEFAULT_MAX_INPUT_BYTES: usize = 64 * 1024;
/// Default maximum output payload bytes per reply (1 MiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// Default maximum requests buffered while a worker starts or executes.
pub const DEFAULT_MAX_QUEUED: usize = 64;
/// Default browser `fetch()` timeout for a remote `.wasm` module (30 s).
pub const DEFAULT_FETCH_TIMEOUT_MS: u32 = 30_000;
/// Default deadline for Worker startup and `WebAssembly.instantiate` (5 s).
pub const DEFAULT_INIT_DEADLINE_MS: u32 = 5_000;
/// Default per-request execution deadline before `worker.terminate()` (250 ms).
pub const DEFAULT_REQUEST_DEADLINE_MS: u32 = 250;
/// Default maximum crash-restart backoff wait (8 s).
pub const DEFAULT_MAX_BACKOFF_MS: u32 = 8_000;

const MAX_EXPORT_NAME_LEN: usize = 128;
const MAX_MODULE_URL_LEN: usize = 4096;

/// Wire message kind encoded in header byte 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WireKind {
    /// Host -> Worker request payload.
    Request = 1,
    /// Worker -> Host successful reply payload.
    ReplyOk = 2,
    /// Worker -> Host guest error reply.
    ReplyErr = 3,
}

impl WireKind {
    const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Request),
            2 => Some(Self::ReplyOk),
            3 => Some(Self::ReplyErr),
            _ => None,
        }
    }
}

/// A validated binary wire frame exchanged between the host and the Web Worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireFrame {
    pub kind: WireKind,
    pub request_id: u32,
    pub payload: Vec<u8>,
}

/// Errors produced when encoding or validating a binary `RW01` wire frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    TooShort,
    BadMagic,
    UnsupportedVersion(u8),
    InvalidKind(u8),
    NonZeroReserved(u16),
    ZeroRequestId,
    LengthMismatch { declared: usize, actual: usize },
    InputTooLarge { len: usize, max: usize },
    OutputTooLarge { len: usize, max: usize },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("wire frame shorter than 16-byte header"),
            Self::BadMagic => f.write_str("wire frame magic mismatch"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported wire version {v}"),
            Self::InvalidKind(k) => write!(f, "invalid wire message kind {k}"),
            Self::NonZeroReserved(r) => write!(f, "non-zero reserved wire flags 0x{r:04x}"),
            Self::ZeroRequestId => f.write_str("wire request id must be non-zero"),
            Self::LengthMismatch { declared, actual } => {
                write!(f, "wire payload length mismatch: declared {declared}, actual {actual}")
            }
            Self::InputTooLarge { len, max } => {
                write!(f, "request payload {len} B exceeds max input cap {max} B")
            }
            Self::OutputTooLarge { len, max } => {
                write!(f, "reply payload {len} B exceeds max output cap {max} B")
            }
        }
    }
}

impl std::error::Error for WireError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WireHeader {
    pub(crate) kind: WireKind,
    pub(crate) request_id: u32,
    pub(crate) payload_len: usize,
}

fn encode_frame(kind: WireKind, request_id: u32, payload: &[u8]) -> Result<Vec<u8>, WireError> {
    if request_id == 0 {
        return Err(WireError::ZeroRequestId);
    }
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| WireError::LengthMismatch { declared: payload.len(), actual: payload.len() })?;
    let mut out = Vec::with_capacity(WIRE_HEADER_BYTES + payload.len());
    out.extend_from_slice(&WIRE_MAGIC);
    out.push(WIRE_VERSION);
    out.push(kind as u8);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&request_id.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

pub(crate) fn parse_header(frame: &[u8]) -> Result<WireHeader, WireError> {
    if frame.len() < WIRE_HEADER_BYTES {
        return Err(WireError::TooShort);
    }
    if frame[0..4] != WIRE_MAGIC {
        return Err(WireError::BadMagic);
    }
    if frame[4] != WIRE_VERSION {
        return Err(WireError::UnsupportedVersion(frame[4]));
    }
    let kind = WireKind::from_byte(frame[5]).ok_or(WireError::InvalidKind(frame[5]))?;
    let reserved = u16::from_le_bytes([frame[6], frame[7]]);
    if reserved != 0 {
        return Err(WireError::NonZeroReserved(reserved));
    }
    let request_id = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
    if request_id == 0 {
        return Err(WireError::ZeroRequestId);
    }
    let payload_len = u32::from_le_bytes([frame[12], frame[13], frame[14], frame[15]]) as usize;
    Ok(WireHeader { kind, request_id, payload_len })
}

/// Encodes a host -> Worker binary request frame, enforcing `max_input_bytes`.
pub fn encode_request_frame(
    request_id: u32,
    payload: &[u8],
    max_input_bytes: usize,
) -> Result<Vec<u8>, WireError> {
    if payload.len() > max_input_bytes {
        return Err(WireError::InputTooLarge { len: payload.len(), max: max_input_bytes });
    }
    encode_frame(WireKind::Request, request_id, payload)
}

/// Encodes a Worker -> host binary reply frame, enforcing `max_output_bytes`.
pub fn encode_reply_frame(
    request_id: u32,
    ok: bool,
    payload: &[u8],
    max_output_bytes: usize,
) -> Result<Vec<u8>, WireError> {
    if payload.len() > max_output_bytes {
        return Err(WireError::OutputTooLarge { len: payload.len(), max: max_output_bytes });
    }
    let kind = if ok { WireKind::ReplyOk } else { WireKind::ReplyErr };
    encode_frame(kind, request_id, payload)
}

/// Validates and decodes a host -> Worker binary request frame against `max_input_bytes`.
pub fn decode_request_frame(frame: &[u8], max_input_bytes: usize) -> Result<WireFrame, WireError> {
    let header = parse_header(frame)?;
    if header.kind != WireKind::Request {
        return Err(WireError::InvalidKind(header.kind as u8));
    }
    if header.payload_len > max_input_bytes {
        return Err(WireError::InputTooLarge { len: header.payload_len, max: max_input_bytes });
    }
    let actual = frame.len() - WIRE_HEADER_BYTES;
    if actual != header.payload_len {
        return Err(WireError::LengthMismatch { declared: header.payload_len, actual });
    }
    Ok(WireFrame {
        kind: header.kind,
        request_id: header.request_id,
        payload: frame[WIRE_HEADER_BYTES..].to_vec(),
    })
}

/// Validates and decodes a Worker -> host binary reply frame against `max_output_bytes`.
pub fn decode_reply_frame(frame: &[u8], max_output_bytes: usize) -> Result<WireFrame, WireError> {
    let header = parse_header(frame)?;
    if !matches!(header.kind, WireKind::ReplyOk | WireKind::ReplyErr) {
        return Err(WireError::InvalidKind(header.kind as u8));
    }
    if header.payload_len > max_output_bytes {
        return Err(WireError::OutputTooLarge { len: header.payload_len, max: max_output_bytes });
    }
    let actual = frame.len() - WIRE_HEADER_BYTES;
    if actual != header.payload_len {
        return Err(WireError::LengthMismatch { declared: header.payload_len, actual });
    }
    Ok(WireFrame {
        kind: header.kind,
        request_id: header.request_id,
        payload: frame[WIRE_HEADER_BYTES..].to_vec(),
    })
}

/// Export names for a zero-import raw-byte guest `.wasm` module:
/// `alloc(len) -> ptr`, `call(len) -> out_len`, `out_ptr() -> ptr`, and `memory`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmWorkerExports {
    pub alloc: String,
    pub call: String,
    pub out_ptr: String,
    pub memory: String,
}

impl Default for WasmWorkerExports {
    fn default() -> Self {
        Self {
            alloc: "alloc_input".into(),
            call: "run".into(),
            out_ptr: "out_ptr".into(),
            memory: "memory".into(),
        }
    }
}

impl WasmWorkerExports {
    /// Export layout matching Rune's `ratex-math.wasm` guest (`alloc_input`, `render_tex`,
    /// `out_ptr`, `memory`).
    pub fn math_compat() -> Self {
        Self {
            alloc: "alloc_input".into(),
            call: "render_tex".into(),
            out_ptr: "out_ptr".into(),
            memory: "memory".into(),
        }
    }

    /// Validates that every configured export name is a safe ASCII identifier.
    pub fn validate(&self) -> Result<(), WasmWorkerError> {
        for name in [&self.alloc, &self.call, &self.out_ptr, &self.memory] {
            if !is_valid_export_name(name) {
                return Err(WasmWorkerError::InvalidConfig("invalid wasm export identifier"));
            }
        }
        Ok(())
    }
}

pub(crate) fn is_valid_export_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_EXPORT_NAME_LEN {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return false;
    }
    bytes[1..].iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

/// Limits, deadlines, and guest ABI export names for a `rune::web::WasmWorker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmWorkerConfig {
    pub max_wasm_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_queued: usize,
    pub fetch_timeout_ms: u32,
    pub init_deadline_ms: u32,
    pub request_deadline_ms: u32,
    pub max_backoff_ms: u32,
    pub exports: WasmWorkerExports,
}

impl Default for WasmWorkerConfig {
    fn default() -> Self {
        Self {
            max_wasm_bytes: DEFAULT_MAX_WASM_BYTES,
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_queued: DEFAULT_MAX_QUEUED,
            fetch_timeout_ms: DEFAULT_FETCH_TIMEOUT_MS,
            init_deadline_ms: DEFAULT_INIT_DEADLINE_MS,
            request_deadline_ms: DEFAULT_REQUEST_DEADLINE_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
            exports: WasmWorkerExports::default(),
        }
    }
}

impl WasmWorkerConfig {
    pub fn with_max_wasm_bytes(mut self, bytes: usize) -> Self { self.max_wasm_bytes = bytes; self }
    pub fn with_max_input_bytes(mut self, bytes: usize) -> Self { self.max_input_bytes = bytes; self }
    pub fn with_max_output_bytes(mut self, bytes: usize) -> Self { self.max_output_bytes = bytes; self }
    pub fn with_max_queued(mut self, count: usize) -> Self { self.max_queued = count; self }
    pub fn with_fetch_timeout_ms(mut self, ms: u32) -> Self { self.fetch_timeout_ms = ms; self }
    pub fn with_init_deadline_ms(mut self, ms: u32) -> Self { self.init_deadline_ms = ms; self }
    pub fn with_request_deadline_ms(mut self, ms: u32) -> Self { self.request_deadline_ms = ms; self }
    pub fn with_max_backoff_ms(mut self, ms: u32) -> Self { self.max_backoff_ms = ms; self }
    pub fn with_exports(mut self, exports: WasmWorkerExports) -> Self { self.exports = exports; self }

    /// Validates all caps, deadlines, and export identifiers.
    pub fn validate(&self) -> Result<(), WasmWorkerError> {
        if self.max_wasm_bytes < MIN_WASM_BYTES || self.max_wasm_bytes > u32::MAX as usize {
            return Err(WasmWorkerError::InvalidConfig("max_wasm_bytes out of valid range"));
        }
        if self.max_input_bytes == 0 || self.max_input_bytes > u32::MAX as usize {
            return Err(WasmWorkerError::InvalidConfig("max_input_bytes out of valid range"));
        }
        if self.max_output_bytes == 0 || self.max_output_bytes > u32::MAX as usize {
            return Err(WasmWorkerError::InvalidConfig("max_output_bytes out of valid range"));
        }
        if self.max_queued == 0 {
            return Err(WasmWorkerError::InvalidConfig("max_queued must be at least 1"));
        }
        if self.fetch_timeout_ms == 0 {
            return Err(WasmWorkerError::InvalidConfig("fetch_timeout_ms must be non-zero"));
        }
        if self.init_deadline_ms == 0 {
            return Err(WasmWorkerError::InvalidConfig("init_deadline_ms must be non-zero"));
        }
        if self.request_deadline_ms == 0 {
            return Err(WasmWorkerError::InvalidConfig("request_deadline_ms must be non-zero"));
        }
        self.exports.validate()
    }
}

/// Errors reported by `rune::web::WasmWorker` operations and lifecycle transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmWorkerError {
    InvalidConfig(&'static str),
    InvalidModule(&'static str),
    FetchFailed,
    InputTooLarge { len: usize, max: usize },
    OutputTooLarge { len: usize, max: usize },
    QueueFull { capacity: usize },
    InitFailed,
    InitTimedOut,
    RequestTimedOut,
    WorkerCrashed,
    GuestFailed,
    Wire(WireError),
    Disposed,
}

impl fmt::Display for WasmWorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid wasm worker config: {msg}"),
            Self::InvalidModule(msg) => write!(f, "invalid wasm module: {msg}"),
            Self::FetchFailed => f.write_str("failed to fetch wasm module"),
            Self::InputTooLarge { len, max } => write!(f, "request input {len} B exceeds max cap {max} B"),
            Self::OutputTooLarge { len, max } => write!(f, "worker output {len} B exceeds max cap {max} B"),
            Self::QueueFull { capacity } => write!(f, "wasm worker request queue is full (capacity {capacity})"),
            Self::InitFailed => f.write_str("wasm worker failed to initialize module"),
            Self::InitTimedOut => f.write_str("wasm worker timed out during initialization"),
            Self::RequestTimedOut => f.write_str("wasm worker request timed out"),
            Self::WorkerCrashed => f.write_str("wasm worker crashed"),
            Self::GuestFailed => f.write_str("wasm guest reported an error"),
            Self::Wire(err) => write!(f, "wasm worker wire error: {err}"),
            Self::Disposed => f.write_str("wasm worker has been terminated"),
        }
    }
}

impl std::error::Error for WasmWorkerError {}

/// High-level observable status of a `rune::web::WasmWorker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmWorkerStatus {
    Unloaded,
    Loading,
    Idle,
    Starting,
    Ready,
    Busy,
    Backoff,
    Failed,
    Disposed,
}

/// Validates a `.wasm` binary payload's magic header (`\0asm`) and byte bounds.
pub fn validate_wasm_bytes(bytes: &[u8], max_wasm_bytes: usize) -> Result<(), WasmWorkerError> {
    if bytes.len() < MIN_WASM_BYTES {
        return Err(WasmWorkerError::InvalidModule("wasm payload shorter than 8-byte header"));
    }
    if bytes.len() > max_wasm_bytes {
        return Err(WasmWorkerError::InvalidModule("wasm payload exceeds max_wasm_bytes"));
    }
    if bytes[..WASM_MAGIC.len()] != WASM_MAGIC {
        return Err(WasmWorkerError::InvalidModule("wasm payload missing \\0asm magic"));
    }
    Ok(())
}

/// Normalizes and validates a `.wasm` module URL, rejecting empty strings, control characters,
/// and disallowed script/data schemes.
pub fn validate_module_url(raw: &str) -> Result<String, WasmWorkerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MODULE_URL_LEN {
        return Err(WasmWorkerError::InvalidConfig("module URL must be non-empty and <= 4096 bytes"));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(WasmWorkerError::InvalidConfig("module URL contains control characters"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("vbscript:") {
        return Err(WasmWorkerError::InvalidConfig("disallowed module URL scheme"));
    }
    Ok(trimmed.to_owned())
}

/// Wait before restarting after `failures` crashes/timeouts since a Worker last became ready:
/// immediate (`0.0`) after the first failure, then 250 ms doubling up to `max_backoff_ms`.
pub(crate) fn backoff_ms(failures: u32, max_backoff_ms: u32) -> f64 {
    if failures <= 1 || max_backoff_ms == 0 {
        return 0.0;
    }
    (250.0 * f64::from(1u32 << (failures - 2).min(10))).min(f64::from(max_backoff_ms))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerState<J> {
    Unloaded,
    Fetching { attempt: Attempt },
    ModuleFailed,
    Idle,
    Backoff { attempt: Attempt, due: f64 },
    Starting { worker: Attempt, due: f64 },
    Ready { worker: Attempt },
    Busy { worker: Attempt, job: J, request_id: Attempt, due: f64 },
    Disposed,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerEvent<J> {
    Enqueue { job: J, input_len: usize, now: f64 },
    ModuleFetched { attempt: Attempt, ok: bool, now: f64 },
    SpawnFailed { worker: Attempt, now: f64 },
    Ready { worker: Attempt, now: f64 },
    InitFailed { worker: Attempt, now: f64 },
    Crashed { worker: Attempt, now: f64 },
    PostFailed { request_id: Attempt, now: f64 },
    ReplyFrame { worker: Attempt, frame: Vec<u8>, fatal: bool, now: f64 },
    Due { attempt: Attempt, now: f64 },
    Dispose,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerEffect<J> {
    FetchModule { attempt: Attempt },
    AbortFetch { attempt: Attempt },
    Spawn { worker: Attempt },
    Kill { worker: Attempt },
    Post { worker: Attempt, request_id: Attempt, job: J },
    Timer { attempt: Attempt, due: f64 },
    Complete { job: J, result: Result<Vec<u8>, WasmWorkerError> },
}

/// Explicit pure-Rust state machine for a single terminable WebAssembly Worker host.
#[derive(Clone, Debug)]
pub(crate) struct WorkerMachine<J> {
    config: WasmWorkerConfig,
    state: WorkerState<J>,
    queue: VecDeque<J>,
    seq: Seq,
    failures: u32,
}

impl<J: Clone> WorkerMachine<J> {
    pub(crate) fn new_ready(config: WasmWorkerConfig) -> Self {
        Self { config, state: WorkerState::Idle, queue: VecDeque::new(), seq: Seq::default(), failures: 0 }
    }

    pub(crate) fn new_lazy(config: WasmWorkerConfig) -> Self {
        Self { config, state: WorkerState::Unloaded, queue: VecDeque::new(), seq: Seq::default(), failures: 0 }
    }

    pub(crate) fn config(&self) -> &WasmWorkerConfig {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> &WorkerState<J> {
        &self.state
    }

    pub(crate) fn status(&self) -> WasmWorkerStatus {
        match &self.state {
            WorkerState::Unloaded => WasmWorkerStatus::Unloaded,
            WorkerState::Fetching { .. } => WasmWorkerStatus::Loading,
            WorkerState::ModuleFailed => WasmWorkerStatus::Failed,
            WorkerState::Idle => WasmWorkerStatus::Idle,
            WorkerState::Backoff { .. } => WasmWorkerStatus::Backoff,
            WorkerState::Starting { .. } => WasmWorkerStatus::Starting,
            WorkerState::Ready { .. } => WasmWorkerStatus::Ready,
            WorkerState::Busy { .. } => WasmWorkerStatus::Busy,
            WorkerState::Disposed => WasmWorkerStatus::Disposed,
        }
    }

    pub(crate) fn is_disposed(&self) -> bool {
        matches!(self.state, WorkerState::Disposed)
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.queue.len() + usize::from(matches!(self.state, WorkerState::Busy { .. }))
    }

    pub(crate) fn check_admit(&self, input_len: usize) -> Result<(), WasmWorkerError> {
        if matches!(self.state, WorkerState::Disposed) {
            return Err(WasmWorkerError::Disposed);
        }
        if matches!(self.state, WorkerState::ModuleFailed) {
            return Err(WasmWorkerError::FetchFailed);
        }
        if input_len > self.config.max_input_bytes {
            return Err(WasmWorkerError::InputTooLarge { len: input_len, max: self.config.max_input_bytes });
        }
        if self.queue.len() >= self.config.max_queued {
            return Err(WasmWorkerError::QueueFull { capacity: self.config.max_queued });
        }
        Ok(())
    }

    pub(crate) fn step(&mut self, event: WorkerEvent<J>) -> Effects<WorkerEffect<J>> {
        let mut fx = Effects::none();
        match (std::mem::replace(&mut self.state, WorkerState::Idle), event) {
            (WorkerState::Disposed, _) => {
                self.state = WorkerState::Disposed;
            }
            (state, WorkerEvent::Dispose) => {
                self.state = WorkerState::Disposed;
                self.failures = 0;
                match state {
                    WorkerState::Fetching { attempt } => fx.push(WorkerEffect::AbortFetch { attempt }),
                    WorkerState::Starting { worker, .. } | WorkerState::Ready { worker } => {
                        fx.push(WorkerEffect::Kill { worker });
                    }
                    WorkerState::Busy { worker, job, .. } => {
                        fx.push(WorkerEffect::Kill { worker });
                        fx.push(WorkerEffect::Complete { job, result: Err(WasmWorkerError::Disposed) });
                    }
                    WorkerState::Unloaded
                    | WorkerState::ModuleFailed
                    | WorkerState::Idle
                    | WorkerState::Backoff { .. }
                    | WorkerState::Disposed => {}
                }
                self.fail_queue(WasmWorkerError::Disposed, &mut fx);
            }
            (state, WorkerEvent::Enqueue { job, input_len, now }) => {
                self.state = state;
                if let Err(err) = self.check_admit(input_len) {
                    fx.push(WorkerEffect::Complete { job, result: Err(err) });
                    return fx;
                }
                self.queue.push_back(job);
                match self.state {
                    WorkerState::Unloaded => {
                        let attempt = self.next_nonzero_attempt();
                        self.state = WorkerState::Fetching { attempt };
                        fx.push(WorkerEffect::FetchModule { attempt });
                    }
                    WorkerState::Idle => self.spawn(now, &mut fx),
                    WorkerState::Ready { worker } => self.dispatch(worker, now, &mut fx),
                    WorkerState::Fetching { .. }
                    | WorkerState::Starting { .. }
                    | WorkerState::Busy { .. }
                    | WorkerState::Backoff { .. }
                    | WorkerState::ModuleFailed
                    | WorkerState::Disposed => {}
                }
            }
            (WorkerState::Fetching { attempt }, WorkerEvent::ModuleFetched { attempt: a, ok, now })
                if a == attempt =>
            {
                if ok {
                    if self.queue.is_empty() {
                        self.state = WorkerState::Idle;
                    } else {
                        self.spawn(now, &mut fx);
                    }
                } else {
                    self.state = WorkerState::ModuleFailed;
                    self.fail_queue(WasmWorkerError::FetchFailed, &mut fx);
                }
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::Ready { worker: w, now })
                if w == worker =>
            {
                self.failures = 0;
                self.dispatch(worker, now, &mut fx);
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::SpawnFailed { worker: w, now })
            | (WorkerState::Starting { worker, .. }, WorkerEvent::InitFailed { worker: w, now })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.fail_queue(WasmWorkerError::InitFailed, &mut fx);
                self.restart(now, &mut fx);
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::Crashed { worker: w, now })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.fail_queue(WasmWorkerError::WorkerCrashed, &mut fx);
                self.restart(now, &mut fx);
            }
            (WorkerState::Starting { worker, due }, WorkerEvent::Due { attempt, now })
                if attempt == worker =>
            {
                if now < due {
                    self.state = WorkerState::Starting { worker, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else {
                    fx.push(WorkerEffect::Kill { worker });
                    self.fail_queue(WasmWorkerError::InitTimedOut, &mut fx);
                    self.restart(now, &mut fx);
                }
            }
            (WorkerState::Ready { worker }, WorkerEvent::Crashed { worker: w, now })
            | (WorkerState::Ready { worker }, WorkerEvent::ReplyFrame { worker: w, fatal: true, now, .. })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.restart(now, &mut fx);
            }
            (
                WorkerState::Busy { worker, job, request_id, due },
                WorkerEvent::ReplyFrame { worker: w, frame, fatal, now },
            ) if w == worker => {
                match parse_header(&frame) {
                    Ok(header) if header.request_id != request_id.0 => {
                        if fatal {
                            self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
                        } else {
                            self.state = WorkerState::Busy { worker, job, request_id, due };
                        }
                    }
                    Ok(_) => match decode_reply_frame(&frame, self.config.max_output_bytes) {
                        Ok(decoded) => {
                            let result = match decoded.kind {
                                WireKind::ReplyOk => Ok(decoded.payload),
                                WireKind::ReplyErr | WireKind::Request => Err(WasmWorkerError::GuestFailed),
                            };
                            if fatal {
                                fx.push(WorkerEffect::Kill { worker });
                                fx.push(WorkerEffect::Complete { job, result });
                                self.restart(now, &mut fx);
                            } else {
                                fx.push(WorkerEffect::Complete { job, result });
                                self.dispatch(worker, now, &mut fx);
                            }
                        }
                        Err(WireError::OutputTooLarge { len, max }) => {
                            let err = WasmWorkerError::OutputTooLarge { len, max };
                            if fatal {
                                self.crash_busy(worker, job, err, now, &mut fx);
                            } else {
                                fx.push(WorkerEffect::Complete { job, result: Err(err) });
                                self.dispatch(worker, now, &mut fx);
                            }
                        }
                        Err(wire_err) => {
                            self.crash_busy(worker, job, WasmWorkerError::Wire(wire_err), now, &mut fx);
                        }
                    },
                    Err(wire_err) => {
                        self.crash_busy(worker, job, WasmWorkerError::Wire(wire_err), now, &mut fx);
                    }
                }
            }
            (WorkerState::Busy { worker, job, request_id, due }, WorkerEvent::Due { attempt, now })
                if attempt == request_id =>
            {
                if now < due {
                    self.state = WorkerState::Busy { worker, job, request_id, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else {
                    self.crash_busy(worker, job, WasmWorkerError::RequestTimedOut, now, &mut fx);
                }
            }
            (WorkerState::Busy { worker, job, .. }, WorkerEvent::Crashed { worker: w, now })
                if w == worker =>
            {
                self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
            }
            (
                WorkerState::Busy { worker, job, request_id, .. },
                WorkerEvent::PostFailed { request_id: a, now },
            ) if a == request_id => {
                self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
            }
            (WorkerState::Backoff { attempt, due }, WorkerEvent::Due { attempt: a, now })
                if a == attempt =>
            {
                if now < due {
                    self.state = WorkerState::Backoff { attempt, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else if !self.queue.is_empty() {
                    self.spawn(now, &mut fx);
                } else {
                    self.state = WorkerState::Idle;
                }
            }
            (state, _) => {
                self.state = state;
            }
        }
        fx
    }

    fn next_nonzero_attempt(&mut self) -> Attempt {
        let next = self.seq.next();
        if next.0 == 0 { self.seq.next() } else { next }
    }

    fn spawn(&mut self, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        let worker = self.next_nonzero_attempt();
        let due = now + f64::from(self.config.init_deadline_ms);
        self.state = WorkerState::Starting { worker, due };
        fx.push(WorkerEffect::Spawn { worker });
        fx.push(WorkerEffect::Timer { attempt: worker, due });
    }

    fn dispatch(&mut self, worker: Attempt, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        let Some(job) = self.queue.pop_front() else {
            self.state = WorkerState::Ready { worker };
            return;
        };
        let request_id = self.next_nonzero_attempt();
        let due = now + f64::from(self.config.request_deadline_ms);
        fx.push(WorkerEffect::Post { worker, request_id, job: job.clone() });
        fx.push(WorkerEffect::Timer { attempt: request_id, due });
        self.state = WorkerState::Busy { worker, job, request_id, due };
    }

    fn crash_busy(
        &mut self,
        worker: Attempt,
        job: J,
        err: WasmWorkerError,
        now: f64,
        fx: &mut Effects<WorkerEffect<J>>,
    ) {
        fx.push(WorkerEffect::Kill { worker });
        fx.push(WorkerEffect::Complete { job, result: Err(err) });
        self.restart(now, fx);
    }

    fn fail_queue(&mut self, err: WasmWorkerError, fx: &mut Effects<WorkerEffect<J>>) {
        for job in self.queue.drain(..) {
            fx.push(WorkerEffect::Complete { job, result: Err(err) });
        }
    }

    fn restart(&mut self, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        self.failures = self.failures.saturating_add(1);
        let wait = backoff_ms(self.failures, self.config.max_backoff_ms);
        if wait > 0.0 {
            let attempt = self.next_nonzero_attempt();
            let due = now + wait;
            self.state = WorkerState::Backoff { attempt, due };
            fx.push(WorkerEffect::Timer { attempt, due });
        } else if self.queue.is_empty() {
            self.state = WorkerState::Idle;
        } else {
            self.spawn(now, fx);
        }
    }
}

/// Runs `first` and any synchronous follow-up events, skipping remaining non-completion
/// effects if a reentrant callback disposes the machine mid-loop.
pub(crate) fn drive_machine<J: Clone>(
    first: WorkerEvent<J>,
    mut step: impl FnMut(WorkerEvent<J>) -> Effects<WorkerEffect<J>>,
    mut is_disposed: impl FnMut() -> bool,
    mut on_dispose: impl FnMut(),
    mut run: impl FnMut(WorkerEffect<J>, &mut VecDeque<WorkerEvent<J>>),
) {
    let mut events = VecDeque::from([first]);
    while let Some(event) = events.pop_front() {
        let is_dispose = matches!(event, WorkerEvent::Dispose);
        let effects = step(event);
        if is_dispose {
            on_dispose();
        }
        for effect in effects {
            if !is_dispose && is_disposed() {
                events.clear();
                if let WorkerEffect::Complete { job, .. } = effect {
                    run(
                        WorkerEffect::Complete { job, result: Err(WasmWorkerError::Disposed) },
                        &mut events,
                    );
                }
                continue;
            }
            run(effect, &mut events);
        }
    }
}

#[cfg(test)]
#[path = "wasm_worker_tests.rs"]
mod tests;