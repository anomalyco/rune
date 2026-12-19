//! Pure-Rust wire protocol, limit validation, and lifecycle state machine for
//! `rune::web::WasmWorker`: a reusable browser Web Worker host for separately built `.wasm`
//! modules.
//!
//! Kept under `platform/web_math` so every wire framing invariant, byte cap, monotonic request-ID
//! check, stale-reply guard, deadline timeout, backoff, and teardown transition compiles and runs
//! in native unit tests off `wasm32`.

#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;

#[cfg(any(target_arch = "wasm32", test))]
#[path = "wasm_worker/state.rs"]
mod state;
#[cfg(any(target_arch = "wasm32", test))]
#[allow(unused_imports)]
pub(crate) use state::{
    WorkerEffect, WorkerEvent, WorkerMachine, WorkerState, backoff_ms, drive_machine,
};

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
/// Optional guest export name queried during initialization to check ABI compatibility
/// (`rw_abi() -> u32`).
pub const RW_ABI_EXPORT: &str = "rw_abi";
/// Supported `rw_abi()` version for `rune::web::WasmWorker` guest modules.
pub const RW_ABI_VERSION: u32 = 1;

const WASM_VERSION: [u8; 4] = [0x01, 0x00, 0x00, 0x00];
const WASM_SECTION_TYPE: u8 = 1;
const WASM_SECTION_IMPORT: u8 = 2;
const WASM_SECTION_FUNCTION: u8 = 3;
const WASM_SECTION_EXPORT: u8 = 7;
const WASM_EXPORT_KIND_FUNC: u8 = 0x00;
const WASM_TYPE_FUNC: u8 = 0x60;
const WASM_VALTYPE_I32: u8 = 0x7F;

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
///
/// Before serving any request, `WasmWorker` validates that the module declares no host imports,
/// exports each required entry with the matching kind, and—when the optional [`RW_ABI_EXPORT`]
/// (`rw_abi`) export is present—that it is a zero-argument function with WebAssembly signature
/// `() -> i32` returning [`RW_ABI_VERSION`]. Violations fail without retry with
/// [`WasmWorkerError::InvalidModule`].
///
/// # Guest export contract
///
/// | Default export | Kind | Wasm signature | Requirement |
/// | --- | --- | --- | --- |
/// | `alloc_input` | `function` | `(len: i32) -> (ptr: i32)` | Required; non-zero pointer in `memory` when `len > 0` |
/// | `run` | `function` | `(len: i32) -> (out_len: i32)` | Required; processes `[ptr..ptr + len]` |
/// | `out_ptr` | `function` | `() -> (ptr: i32)` | Required; non-zero pointer when `out_len > 0` |
/// | `memory` | `memory` | linear memory | Required |
/// | `rw_abi` | `function` | `() -> (version: i32)` | Optional; must return [`RW_ABI_VERSION`] (`1`) |
///
/// ```text
/// ;; Minimal zero-import echo guest in WebAssembly text format (WAT):
/// (module
///   (memory (export "memory") 1)
///   (func (export "rw_abi") (result i32) (i32.const 1))
///   (func (export "alloc_input") (param $len i32) (result i32) (i32.const 16))
///   (func (export "out_ptr") (result i32) (i32.const 16))
///   (func (export "run") (param $len i32) (result i32) (local.get $len)))
/// ```
///
/// On the host, customize export names with safe configuration (also re-exported as
/// `rune::web::WasmWorkerExports` on `wasm32`):
///
/// ```rust
/// use rune::{ModuleConfig, ModuleExports};
///
/// let config = ModuleConfig::default().with_exports(ModuleExports {
///     call: "render".into(),
///     ..ModuleExports::default()
/// });
/// assert!(config.validate().is_ok());
/// ```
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
    /// Optional expected 32-byte BLAKE3 digest verified before compiling or instantiating the
    /// `.wasm` module.
    pub blake3: Option<[u8; 32]>,
    /// Optional exact byte length required for the `.wasm` module before compiling or
    /// instantiating.
    pub expected_size: Option<usize>,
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
            blake3: None,
            expected_size: None,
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
    /// Pins the expected 32-byte BLAKE3 digest verified with `rune_core::blake3` before instantiation.
    pub fn blake3(mut self, digest: [u8; 32]) -> Self { self.blake3 = Some(digest); self }
    /// Pins the exact byte length required for the `.wasm` module before instantiation.
    pub fn expected_size(mut self, bytes: usize) -> Self { self.expected_size = Some(bytes); self }

    /// Returns `true` when either a BLAKE3 digest or exact byte length pin is configured.
    pub(crate) fn has_integrity_pin(&self) -> bool {
        self.blake3.is_some() || self.expected_size.is_some()
    }

    /// Validates all caps, deadlines, and export identifiers.
    pub fn validate(&self) -> Result<(), WasmWorkerError> {
        if self.max_wasm_bytes < MIN_WASM_BYTES || self.max_wasm_bytes > u32::MAX as usize {
            return Err(WasmWorkerError::InvalidConfig("max_wasm_bytes out of valid range"));
        }
        if let Some(expected) = self.expected_size
            && (expected < MIN_WASM_BYTES || expected > self.max_wasm_bytes)
        {
            return Err(WasmWorkerError::InvalidConfig(
                "expected_size must be between MIN_WASM_BYTES and max_wasm_bytes",
            ));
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
    Integrity,
    InputTooLarge { len: usize, max: usize },
    OutputTooLarge { len: usize, max: usize },
    QueueFull { capacity: usize },
    InitFailed,
    InitTimedOut,
    RequestTimedOut,
    WorkerCrashed,
    GuestFailed,
    Wire(WireError),
    Unsupported,
    Disposed,
}

impl fmt::Display for WasmWorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid wasm worker config: {msg}"),
            Self::InvalidModule(msg) => write!(f, "invalid wasm module: {msg}"),
            Self::FetchFailed => f.write_str("failed to fetch wasm module"),
            Self::Integrity => f.write_str("wasm module integrity verification failed"),
            Self::InputTooLarge { len, max } => write!(f, "request input {len} B exceeds max cap {max} B"),
            Self::OutputTooLarge { len, max } => write!(f, "worker output {len} B exceeds max cap {max} B"),
            Self::QueueFull { capacity } => write!(f, "wasm worker request queue is full (capacity {capacity})"),
            Self::InitFailed => f.write_str("wasm worker failed to initialize module"),
            Self::InitTimedOut => f.write_str("wasm worker timed out during initialization"),
            Self::RequestTimedOut => f.write_str("wasm worker request timed out"),
            Self::WorkerCrashed => f.write_str("wasm worker crashed"),
            Self::GuestFailed => f.write_str("wasm guest reported an error"),
            Self::Wire(err) => write!(f, "wasm worker wire error: {err}"),
            Self::Unsupported => f.write_str("compute module backend is unsupported on this target"),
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

fn read_uleb128_u32(bytes: &[u8], mut pos: usize) -> Result<(u32, usize), WasmWorkerError> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let Some(&byte) = bytes.get(pos) else {
            return Err(WasmWorkerError::InvalidModule("truncated wasm LEB128 integer"));
        };
        pos += 1;
        if shift == 28 && (byte & 0xF0) != 0 {
            return Err(WasmWorkerError::InvalidModule("wasm LEB128 u32 overflow"));
        }
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, pos));
        }
        shift += 7;
    }
}

fn skip_valtype(bytes: &[u8], pos: usize) -> Result<usize, WasmWorkerError> {
    let Some(&tag) = bytes.get(pos) else {
        return Err(WasmWorkerError::InvalidModule("truncated wasm value type"));
    };
    match tag {
        0x69..=0x74 | 0x7B..=0x7F => Ok(pos + 1),
        0x63 | 0x64 => match bytes.get(pos + 1).copied() {
            Some(0x69..=0x74) => Ok(pos + 2),
            _ => {
                // Concrete heaptype is a non-negative s33 (1..=5 bytes, 5th byte < 0x10,
                // final byte bit 6 clear); read_uleb128_u32 checks the first two bounds.
                let (_, end) = read_uleb128_u32(bytes, pos + 1)?;
                if (bytes[end - 1] & 0x40) != 0 {
                    return Err(WasmWorkerError::InvalidModule("invalid wasm heap type"));
                }
                Ok(end)
            }
        },
        _ => Err(WasmWorkerError::InvalidModule("unsupported wasm value type")),
    }
}

fn find_rw_abi_export(export_sec: &[u8]) -> Result<Option<u32>, WasmWorkerError> {
    let (count, mut pos) = read_uleb128_u32(export_sec, 0)?;
    let mut found = None;
    for _ in 0..count {
        let (name_len, name_start) = read_uleb128_u32(export_sec, pos)?;
        let name_end = name_start
            .checked_add(name_len as usize)
            .filter(|&end| end <= export_sec.len())
            .ok_or(WasmWorkerError::InvalidModule("truncated wasm export name"))?;
        let Some(&kind) = export_sec.get(name_end) else {
            return Err(WasmWorkerError::InvalidModule("truncated wasm export entry"));
        };
        let (idx, next) = read_uleb128_u32(export_sec, name_end + 1)?;
        if &export_sec[name_start..name_end] == RW_ABI_EXPORT.as_bytes()
            && (kind != WASM_EXPORT_KIND_FUNC || found.replace(idx).is_some())
        {
            return Err(WasmWorkerError::InvalidModule("invalid rw_abi export"));
        }
        pos = next;
    }
    if pos != export_sec.len() {
        return Err(WasmWorkerError::InvalidModule("malformed wasm export section"));
    }
    Ok(found)
}

fn validate_rw_abi_signature(
    type_section: Option<&[u8]>,
    func_section: Option<&[u8]>,
    export_sec: &[u8],
) -> Result<(), WasmWorkerError> {
    let Some(func_idx) = find_rw_abi_export(export_sec)? else {
        return Ok(());
    };
    let func_sec = func_section.ok_or(WasmWorkerError::InvalidModule("invalid rw_abi export"))?;
    let (func_count, mut pos) = read_uleb128_u32(func_sec, 0)?;
    let mut type_idx = None;
    for i in 0..func_count {
        let (ty, next) = read_uleb128_u32(func_sec, pos)?;
        if i == func_idx {
            type_idx = Some(ty);
        }
        pos = next;
    }
    if pos != func_sec.len() {
        return Err(WasmWorkerError::InvalidModule("malformed wasm function section"));
    }
    let type_idx = type_idx.ok_or(WasmWorkerError::InvalidModule("invalid rw_abi export"))?;

    let type_sec = type_section.ok_or(WasmWorkerError::InvalidModule("invalid rw_abi export"))?;
    let (type_count, mut pos) = read_uleb128_u32(type_sec, 0)?;
    let mut valid_abi_type = false;
    for i in 0..type_count {
        let Some(&form) = type_sec.get(pos) else {
            return Err(WasmWorkerError::InvalidModule("truncated wasm type entry"));
        };
        if form != WASM_TYPE_FUNC {
            return Err(WasmWorkerError::InvalidModule("unsupported wasm type entry"));
        }
        pos += 1;
        let (param_count, next) = read_uleb128_u32(type_sec, pos)?;
        pos = next;
        for _ in 0..param_count {
            pos = skip_valtype(type_sec, pos)?;
        }
        let (result_count, next) = read_uleb128_u32(type_sec, pos)?;
        pos = next;
        let results_start = pos;
        for _ in 0..result_count {
            pos = skip_valtype(type_sec, pos)?;
        }
        if i == type_idx {
            valid_abi_type = param_count == 0
                && result_count == 1
                && pos - results_start == 1
                && type_sec.get(results_start) == Some(&WASM_VALTYPE_I32);
        }
    }
    if pos != type_sec.len() {
        return Err(WasmWorkerError::InvalidModule("malformed wasm type section"));
    }
    if !valid_abi_type {
        return Err(WasmWorkerError::InvalidModule("invalid rw_abi export"));
    }
    Ok(())
}

/// Validates a `.wasm` binary payload's magic header (`\0asm`), core v1 binary version, byte
/// bounds, section framing, zero-import contract (rejecting any import section with one or more
/// entries), and—when an [`RW_ABI_EXPORT`] (`rw_abi`) export is present—that it is a unique
/// function export with WebAssembly signature `() -> i32`.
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
    if bytes[WASM_MAGIC.len()..MIN_WASM_BYTES] != WASM_VERSION {
        return Err(WasmWorkerError::InvalidModule("unsupported wasm binary version"));
    }
    let mut pos = MIN_WASM_BYTES;
    let mut seen_import_section = false;
    let mut type_section = None;
    let mut func_section = None;
    let mut export_section = None;
    while pos < bytes.len() {
        let section_id = bytes[pos];
        pos += 1;
        let (section_len, payload_start) = read_uleb128_u32(bytes, pos)?;
        let payload_end = payload_start
            .checked_add(section_len as usize)
            .filter(|&end| end <= bytes.len())
            .ok_or(WasmWorkerError::InvalidModule("wasm section exceeds payload bounds"))?;
        let payload = &bytes[payload_start..payload_end];
        match section_id {
            WASM_SECTION_TYPE => {
                if type_section.replace(payload).is_some() {
                    return Err(WasmWorkerError::InvalidModule("duplicate wasm type section"));
                }
            }
            WASM_SECTION_IMPORT => {
                if seen_import_section {
                    return Err(WasmWorkerError::InvalidModule("duplicate wasm import section"));
                }
                seen_import_section = true;
                let (import_count, count_end) = read_uleb128_u32(payload, 0)?;
                if import_count > 0 {
                    return Err(WasmWorkerError::InvalidModule(
                        "wasm module must not declare imports",
                    ));
                }
                if count_end != payload.len() {
                    return Err(WasmWorkerError::InvalidModule("malformed wasm import section"));
                }
            }
            WASM_SECTION_FUNCTION => {
                if func_section.replace(payload).is_some() {
                    return Err(WasmWorkerError::InvalidModule("duplicate wasm function section"));
                }
            }
            WASM_SECTION_EXPORT => {
                if export_section.replace(payload).is_some() {
                    return Err(WasmWorkerError::InvalidModule("duplicate wasm export section"));
                }
            }
            _ => {}
        }
        pos = payload_end;
    }
    if let Some(export_sec) = export_section {
        validate_rw_abi_signature(type_section, func_section, export_sec)?;
    }
    Ok(())
}

/// Validates an optional guest `rw_abi()` return value against [`RW_ABI_VERSION`].
///
/// Modules without an `rw_abi` export (`None`) remain accepted alongside modules returning
/// [`RW_ABI_VERSION`]; any other version returns [`WasmWorkerError::InvalidModule`].
pub fn validate_abi_version(version: Option<u32>) -> Result<(), WasmWorkerError> {
    match version {
        None | Some(RW_ABI_VERSION) => Ok(()),
        Some(_) => Err(WasmWorkerError::InvalidModule("unsupported rw_abi version")),
    }
}

/// Maps a worker-reported `invalid_module` reason tag onto a static diagnostic string.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn invalid_module_reason(reason: &str) -> &'static str {
    match reason {
        "imports" => "wasm module must not declare imports",
        "missing_exports" => "wasm module missing required exports",
        "abi_mismatch" => "unsupported rw_abi version",
        "abi_invalid" => "invalid rw_abi export",
        "compile" => "wasm module failed compilation",
        _ => "wasm module failed pre-init validation",
    }
}

/// Validates a `.wasm` payload against `config.max_wasm_bytes`, optional
/// `config.expected_size`, optional `config.blake3` digest (constant-time comparison via
/// [`rune_core::blake3::Hash`]), and [`validate_wasm_bytes`].
///
/// Callers that omit both `expected_size` and `blake3` get the same checks as
/// [`validate_wasm_bytes`].
pub fn verify_wasm_bytes(bytes: &[u8], config: &WasmWorkerConfig) -> Result<(), WasmWorkerError> {
    if bytes.len() > config.max_wasm_bytes {
        return Err(WasmWorkerError::InvalidModule("wasm payload exceeds max_wasm_bytes"));
    }
    if let Some(expected) = config.expected_size
        && bytes.len() != expected
    {
        return Err(WasmWorkerError::Integrity);
    }
    if let Some(expected) = config.blake3 {
        let actual = rune_core::blake3::hash(bytes);
        if actual != rune_core::blake3::Hash::from_bytes(expected) {
            return Err(WasmWorkerError::Integrity);
        }
    }
    validate_wasm_bytes(bytes, config.max_wasm_bytes)
}

/// Classifies the outcome of a browser `.wasm` URL fetch (`None` for transport, HTTP, HTML-MIME,
/// timeout, or `max_wasm_bytes` cap failures; `Some(bytes)` for a bounded payload).
///
/// Pinned configs (`blake3` or `expected_size` set) preserve [`verify_wasm_bytes`] errors so
/// truncated or bad-magic payloads report [`WasmWorkerError::Integrity`]. Unpinned configs also
/// preserve [`WasmWorkerError::InvalidModule`] for bounded payloads with a valid `\0asm` header
/// (such as modules declaring imports), while keeping [`WasmWorkerError::FetchFailed`] for
/// short, oversized, or bad-magic responses.
pub(crate) fn classify_fetched_wasm(
    bytes: Option<&[u8]>,
    config: &WasmWorkerConfig,
) -> Result<(), WasmWorkerError> {
    let Some(bytes) = bytes else {
        return Err(WasmWorkerError::FetchFailed);
    };
    let check = verify_wasm_bytes(bytes, config);
    let bounded_wasm_header = bytes.len() >= MIN_WASM_BYTES
        && bytes.len() <= config.max_wasm_bytes
        && bytes[..WASM_MAGIC.len()] == WASM_MAGIC;
    if config.has_integrity_pin() || bounded_wasm_header {
        check
    } else {
        check.map_err(|_| WasmWorkerError::FetchFailed)
    }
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

#[cfg(test)]
#[path = "wasm_worker/contract_tests.rs"]
mod contract_tests;

#[cfg(test)]
#[path = "wasm_worker_tests.rs"]
mod tests;