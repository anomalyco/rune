//! Cross-platform web module configuration APIs and pure-Rust explicit state machines governing
//! lazy browser `highlights.wasm` loading, off-thread `RW01` Web Worker lifecycle, wire framing,
//! and bounded result caching.
//!
//! Keeping the module loader state machine, worker lifecycle state machine, `\0asm` header check,
//! export/import validation, `RW01` binary codec, and bounded result cache in pure Rust lets
//! native unit tests (`web_state_tests.rs`) exercise every transition, stale-attempt/worker guard,
//! `pagehide`/BFCache `pageshow` cycle, `250 ms` watchdog timeout, CSP fallback path, URL
//! reconfiguration, and wire boundary directly while `src/wasm_host.rs` and `src/bridge.rs` drive
//! the browser JS/WebAssembly APIs on `wasm32-unknown-unknown`.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static READY_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Configures the URL from which browser `wasm32-unknown-unknown` builds fetch `highlights.wasm`
/// (defaults to `"highlights.wasm"`). No-op on native and non-browser targets.
///
/// Empty, whitespace-only, or unchanged URLs are ignored. Changing the URL while a previous load
/// is in flight supersedes the old attempt immediately; changing the URL after failure or once
/// already ready resets to unloaded so the next highlight request fetches from the new URL.
pub fn set_web_highlights_url(url: impl AsRef<str>) {
    set_web_highlights_url_inner(url.as_ref());
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn set_web_highlights_url_inner(url: &str) {
    crate::wasm_host::set_url(url);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn set_web_highlights_url_inner(_url: &str) {}

/// Returns a monotonic generation counter bumped when browser `wasm32-unknown-unknown` finishes
/// fetching and compiling `highlights.wasm` into a validated `WebAssembly.Module`. Always `0` on
/// native and non-browser targets where lexers are statically compiled into the binary.
///
/// Host caches can include this generation in their cache key (or compare it against their last
/// observed generation after the callback registered via [`set_web_waker`] fires) to upgrade
/// frames that initially highlighted with [`crate::Lang::AUTO`].
pub fn web_ready_generation() -> u64 {
    READY_GENERATION.load(Ordering::Acquire)
}

/// Registers a callback invoked on browser `wasm32-unknown-unknown` when `highlights.wasm`
/// finishes streaming-compiling or an off-thread highlight completes, so the host UI can schedule
/// a redraw and upgrade fallback [`crate::Lang::AUTO`] highlights to the dedicated lexers. No-op
/// on native and non-browser targets.
pub fn set_web_waker(waker: impl Fn() + Send + Sync + 'static) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::wasm_host::set_waker(Arc::new(waker));
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    drop(waker);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn bump_ready_generation() {
    READY_GENERATION.fetch_add(1, Ordering::AcqRel);
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use host_state::*;

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
mod host_state {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::hash::{Hash, Hasher};
    use std::ops::Range;

    use crate::Token;

    /// Default URL from which browser `wasm32-unknown-unknown` builds fetch `highlights.wasm`.
    pub(crate) const DEFAULT_WEB_HIGHLIGHTS_URL: &str = "highlights.wasm";

    /// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
    pub(crate) const MIN_WASM_BYTES: usize = 8;

    /// Defensive upper bound for fetched `highlights.wasm` (4 MiB; vendored binary is ~397 KiB).
    pub(crate) const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;

    /// WebAssembly binary magic header (`\0asm`).
    pub(crate) const WASM_MAGIC: [u8; 4] = *b"\0asm";

    /// Bitmask requiring all 15 exported functions (`bits 0..15`), exported `"memory"` (`bit 15`),
    /// and exported `"inputPtr"` global (`bit 16`).
    pub(crate) const ALL_EXPORTS_MASK: u32 = (1 << 18) - 1;

    /// Four-byte wire framing magic matching `rune::web::WasmWorker` (`RW01` = Rune Worker v1).
    pub(crate) const WIRE_MAGIC: [u8; 4] = *b"RW01";
    /// Wire protocol version understood by host and Worker script.
    pub(crate) const WIRE_VERSION: u8 = 1;
    /// Fixed little-endian header size: `[magic:4][version:1][kind:1][reserved:2][request_id:4][payload_len:4]`.
    pub(crate) const WIRE_HEADER_BYTES: usize = 16;
    pub(crate) const WIRE_KIND_REQUEST: u8 = 1;
    pub(crate) const WIRE_KIND_REPLY_OK: u8 = 2;
    pub(crate) const WIRE_KIND_REPLY_ERR: u8 = 3;

    /// Worker opcode: one-shot `highlight()` in `RECORDS` mode (`(utf16_end, token_type)` pairs).
    pub(crate) const OP_HIGHLIGHT: u8 = 1;
    /// Worker opcode: full-document `liveStage` + `liveInitDoc` + `liveRun` line-table highlight.
    #[cfg(test)]
    pub(crate) const OP_HIGHLIGHT_LINES: u8 = 2;

    /// Worker error codes carried in payload byte 0 of a `WIRE_KIND_REPLY_ERR` frame.
    pub(crate) const ERR_REJECTED: u8 = 1;
    pub(crate) const ERR_TRAPPED: u8 = 2;
    pub(crate) const ERR_OVER_MEMORY: u8 = 3;

    /// Linear-memory recycle threshold (`2 MiB`): Worker one-shot instances exceeding this are
    /// re-instantiated from the compiled `WebAssembly.Module` after job settlement.
    #[cfg(test)]
    pub(crate) const WORKER_RECYCLE_MEMORY_BYTES: usize = 2 * 1024 * 1024;
    /// Hard linear-memory ceiling (`8 MiB`) enforced inside the off-thread Web Worker.
    pub(crate) const WORKER_MAX_MEMORY_BYTES: usize = 8 * 1024 * 1024;
    /// Watchdog deadline (`250 ms`) per off-thread highlight job before terminating the Worker.
    pub(crate) const WORKER_JOB_WATCHDOG_MS: i32 = 250;
    /// Maximum `RW01` reply payload accepted from the Worker (`4 MiB`).
    pub(crate) const MAX_WORKER_REPLY_BYTES: usize = 4 * 1024 * 1024;
    /// Maximum consecutive Worker runtime traps/timeouts before falling back to main-thread pooling.
    pub(crate) const MAX_WORKER_CONSECUTIVE_FAULTS: u8 = 3;
    /// Maximum completed highlight results retained in the UI-thread Worker result cache.
    pub(crate) const MAX_WORKER_CACHE_ENTRIES: usize = 64;
    /// Maximum aggregate bytes retained in the UI-thread Worker result cache (`1 MiB`).
    pub(crate) const MAX_WORKER_CACHE_BYTES: usize = 1024 * 1024;
    /// Maximum distinct snippets tracked in flight concurrently on the Worker.
    pub(crate) const MAX_WORKER_IN_FLIGHT: usize = 32;


    /// Validates the WebAssembly binary magic prefix (`\0asm`) and sane payload size bounds before
    /// handing fetched bytes to `WebAssembly.compile`.
    pub(crate) fn is_valid_wasm_header(prefix: &[u8], total_len: usize) -> bool {
        total_len >= MIN_WASM_BYTES
            && total_len <= MAX_WASM_BYTES
            && prefix.len() >= WASM_MAGIC.len()
            && prefix[..WASM_MAGIC.len()] == WASM_MAGIC
    }

    /// Returns the bit for one required export of `vendor/highlights.wasm`, or `0` if unrelated.
    pub(crate) fn required_export_bit(name: &str, kind: &str) -> u32 {
        match (name, kind) {
            ("liveStage", "function") => 1 << 0,
            ("liveInitDoc", "function") => 1 << 1,
            ("liveApplyEdits", "function") => 1 << 2,
            ("liveRun", "function") => 1 << 3,
            ("liveLineCount", "function") => 1 << 4,
            ("liveLineLen", "function") => 1 << 5,
            ("liveLineByteLen", "function") => 1 << 6,
            ("liveLineTextPtr", "function") => 1 << 7,
            ("liveLineFlags", "function") => 1 << 8,
            ("liveLineTokPtr", "function") => 1 << 9,
            ("liveLineTokCount", "function") => 1 << 10,
            ("liveChangesPtr", "function") => 1 << 11,
            ("liveStats", "function") => 1 << 12,
            ("highlight", "function") => 1 << 13,
            ("highlightStream", "function") => 1 << 14,
            ("memory", "memory") => 1 << 15,
            ("inputPtr", "global") => 1 << 16,
            // Added by `instrumentHighlightsFuel` (`web.js`) before compilation.
            ("fuel", "global") => 1 << 17,
            _ => 0,
        }
    }

    /// Whether the host supplies `(module, name, kind)` when instantiating `vendor/highlights.wasm`.
    pub(crate) fn is_supported_import(module: &str, name: &str, kind: &str) -> bool {
        matches!(
            (module, name, kind),
            (
                "env",
                "is_id_start" | "is_id_continue" | "fence_language" | "fence_lex" | "lex_line",
                "function"
            )
        )
    }

    /// Explicit lifecycle state for browser `highlights.wasm` fetching and compilation.
    #[derive(Debug, Default, PartialEq, Eq)]
    pub(crate) enum ModuleState<M> {
        #[default]
        Unloaded,
        Loading {
            attempt: u64,
        },
        Ready(M),
        Failed,
    }

    /// Inputs to [`ModuleMachine::step`].
    #[derive(Debug)]
    pub(crate) enum ModuleEvent<M> {
        /// A non-`PLAIN`, non-`AUTO` highlight or session requested the compiled module.
        Request,
        /// Fetch, compilation, and export validation for `attempt` succeeded with `module`.
        Loaded { attempt: u64, module: M },
        /// Fetch, response validation, compilation, or export validation for `attempt` failed.
        LoadFailed { attempt: u64 },
        /// Host configured a new URL for `highlights.wasm`.
        SetUrl(String),
    }

    /// Side effect returned by [`ModuleMachine::step`] for the browser host to execute outside any
    /// `RefCell` borrow.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum ModuleEffect {
        /// Spawn an async fetch + compile task for `(attempt, url)`.
        StartFetch { attempt: u64, url: String },
        /// Bump [`web_ready_generation`], start the off-thread Worker, and invoke any registered waker.
        NotifyReady,
        /// Reset any resident idle instance and off-thread Worker after URL reconfiguration.
        ResetForNewUrl,
    }

    /// Pure-Rust explicit state machine owning the module lifecycle, configured URL, and monotonic
    /// attempt counter. Shared between the browser host (`src/wasm_host.rs`) and native unit tests.
    #[derive(Debug)]
    pub(crate) struct ModuleMachine<M> {
        state: ModuleState<M>,
        url: String,
        custom_url: bool,
        next_attempt: u64,
    }

    impl<M> Default for ModuleMachine<M> {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<M> ModuleMachine<M> {
        pub(crate) fn new() -> Self {
            Self {
                state: ModuleState::Unloaded,
                url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
                custom_url: false,
                next_attempt: 0,
            }
        }

        pub(crate) fn can_apply_stamped_url(&self) -> bool {
            !self.custom_url && matches!(self.state, ModuleState::Unloaded)
        }

        pub(crate) fn apply_stamped_url(&mut self, stamped: Option<&str>) -> bool {
            if !self.can_apply_stamped_url() {
                return false;
            }
            let Some(trimmed) = stamped.map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            if trimmed == self.url {
                return false;
            }
            self.url.clear();
            self.url.push_str(trimmed);
            true
        }

        #[cfg(test)]
        pub(crate) fn state(&self) -> &ModuleState<M> {
            &self.state
        }

        #[cfg(test)]
        pub(crate) fn url(&self) -> &str {
            &self.url
        }

        pub(crate) fn ready_module(&self) -> Option<&M> {
            match &self.state {
                ModuleState::Ready(module) => Some(module),
                ModuleState::Unloaded | ModuleState::Loading { .. } | ModuleState::Failed => None,
            }
        }

        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        pub(crate) fn is_failed(&self) -> bool {
            matches!(self.state, ModuleState::Failed)
        }

        fn alloc_attempt(&mut self) -> u64 {
            self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
            self.next_attempt
        }

        pub(crate) fn step(&mut self, event: ModuleEvent<M>) -> Option<ModuleEffect> {
            match event {
                ModuleEvent::Request => match self.state {
                    ModuleState::Unloaded => {
                        let attempt = self.alloc_attempt();
                        self.state = ModuleState::Loading { attempt };
                        Some(ModuleEffect::StartFetch {
                            attempt,
                            url: self.url.clone(),
                        })
                    }
                    ModuleState::Loading { .. } | ModuleState::Ready(_) | ModuleState::Failed => None,
                },
                ModuleEvent::Loaded { attempt, module } => match self.state {
                    ModuleState::Loading { attempt: cur } if cur == attempt => {
                        self.state = ModuleState::Ready(module);
                        Some(ModuleEffect::NotifyReady)
                    }
                    ModuleState::Unloaded
                    | ModuleState::Loading { .. }
                    | ModuleState::Ready(_)
                    | ModuleState::Failed => None,
                },
                ModuleEvent::LoadFailed { attempt } => match self.state {
                    ModuleState::Loading { attempt: cur } if cur == attempt => {
                        self.state = ModuleState::Failed;
                        None
                    }
                    ModuleState::Unloaded
                    | ModuleState::Loading { .. }
                    | ModuleState::Ready(_)
                    | ModuleState::Failed => None,
                },
                ModuleEvent::SetUrl(raw_url) => {
                    let trimmed = raw_url.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    self.custom_url = true;
                    if trimmed == self.url {
                        return None;
                    }
                    self.url.clear();
                    self.url.push_str(trimmed);
                    match self.state {
                        ModuleState::Unloaded => None,
                        ModuleState::Failed => {
                            self.state = ModuleState::Unloaded;
                            None
                        }
                        ModuleState::Ready(_) => {
                            self.state = ModuleState::Unloaded;
                            Some(ModuleEffect::ResetForNewUrl)
                        }
                        ModuleState::Loading { .. } => {
                            let attempt = self.alloc_attempt();
                            self.state = ModuleState::Loading { attempt };
                            Some(ModuleEffect::StartFetch {
                                attempt,
                                url: self.url.clone(),
                            })
                        }
                    }
                }
            }
        }
    }

    /// Explicit lifecycle state for the off-thread `highlights.wasm` Blob Web Worker.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) enum HighlightsWorkerState {
        /// No worker is running; a cached `WebAssembly.Module` can spawn one lazily (including after
        /// a BFCache `pagehide` -> `pageshow` restore).
        #[default]
        Idle,
        /// Inline `Blob` Web Worker spawned and instantiating `highlights.wasm`; requests queue safely.
        Starting { worker_id: u64 },
        /// Worker instantiated `highlights.wasm` and serves `RW01` requests off the UI thread.
        Ready { worker_id: u64 },
        /// `Worker`/`Blob` blocked by CSP, startup failed, or consecutive runtime faults hit the cap;
        /// callers transparently execute on the pooled main-thread `IDLE_INSTANCE`.
        Fallback,
        /// Deterministically terminated; rejects all in-flight and new requests until `Reset`.
        #[cfg_attr(not(test), allow(dead_code))]
        Disposed,
    }

    /// Inputs to [`HighlightsWorkerMachine::step`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum HighlightsWorkerEvent {
        /// Request that the Worker be running (spawning lazily from `Idle` if `supports_worker`).
        Start { supports_worker: bool },
        /// Worker reported `highlights.wasm` instantiated and validated.
        Ready { worker_id: u64 },
        /// One Worker job completed cleanly (resets consecutive fault counter).
        JobCompleted { worker_id: u64 },
        /// Worker startup failed or timed out (e.g. CSP blocked Blob Worker).
        InitFailed { worker_id: u64 },
        /// Worker trapped, threw `onerror`/`onmessageerror`, or sent a malformed frame.
        Faulted { worker_id: u64 },
        /// An in-flight job exceeded [`WORKER_JOB_WATCHDOG_MS`] (`250 ms`).
        TimedOut { worker_id: u64 },
        /// Browser fired `pagehide`: synchronously terminate Worker and return to `Idle` for BFCache.
        PageHide,
        /// Browser fired `pageshow` (`persisted == true` on BFCache restore).
        PageShow { persisted: bool },
        /// Deterministic teardown until [`Self::Reset`].
        #[cfg_attr(not(test), allow(dead_code))]
        Dispose,
        /// Terminate any active Worker and return to `Idle` for a newly configured `highlights.wasm` URL.
        Reset,
    }

    /// Side effect returned by [`HighlightsWorkerMachine::step`] for `bridge.rs` to execute outside
    /// any `RefCell` borrow.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum HighlightsWorkerEffect {
        SpawnWorker { worker_id: u64 },
        FlushQueued { worker_id: u64 },
        TerminateAndFallback { worker_id: u64 },
        TerminateForRestart { worker_id: u64 },
        TerminateForPageHide { worker_id: u64 },
        TerminateAndDispose { worker_id: u64 },
        WakeAfterPageShow,
        RejectPending,
    }

    /// Pure-Rust explicit state machine governing the `highlights.wasm` Web Worker lifecycle.
    #[derive(Debug, Default)]
    pub(crate) struct HighlightsWorkerMachine {
        state: HighlightsWorkerState,
        next_worker_id: u64,
        consecutive_faults: u8,
    }

    impl HighlightsWorkerMachine {
        #[cfg(test)]
        pub(crate) fn state(&self) -> HighlightsWorkerState {
            self.state
        }

        pub(crate) fn is_ready(&self) -> bool {
            matches!(self.state, HighlightsWorkerState::Ready { .. })
        }

        pub(crate) fn is_fallback(&self) -> bool {
            matches!(self.state, HighlightsWorkerState::Fallback)
        }

        pub(crate) fn is_disposed(&self) -> bool {
            matches!(self.state, HighlightsWorkerState::Disposed)
        }

        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        pub(crate) fn active_worker_id(&self) -> Option<u64> {
            match self.state {
                HighlightsWorkerState::Starting { worker_id }
                | HighlightsWorkerState::Ready { worker_id } => Some(worker_id),
                HighlightsWorkerState::Idle
                | HighlightsWorkerState::Fallback
                | HighlightsWorkerState::Disposed => None,
            }
        }

        fn alloc_worker_id(&mut self) -> u64 {
            self.next_worker_id = self.next_worker_id.wrapping_add(1).max(1);
            self.next_worker_id
        }

        pub(crate) fn step(
            &mut self,
            event: HighlightsWorkerEvent,
        ) -> Option<HighlightsWorkerEffect> {
            match event {
                HighlightsWorkerEvent::Start { supports_worker } => match self.state {
                    HighlightsWorkerState::Idle => {
                        if supports_worker {
                            let worker_id = self.alloc_worker_id();
                            self.state = HighlightsWorkerState::Starting { worker_id };
                            Some(HighlightsWorkerEffect::SpawnWorker { worker_id })
                        } else {
                            self.state = HighlightsWorkerState::Fallback;
                            None
                        }
                    }
                    HighlightsWorkerState::Starting { .. }
                    | HighlightsWorkerState::Ready { .. }
                    | HighlightsWorkerState::Fallback
                    | HighlightsWorkerState::Disposed => None,
                },
                HighlightsWorkerEvent::Ready { worker_id } => match self.state {
                    HighlightsWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                        self.state = HighlightsWorkerState::Ready { worker_id };
                        Some(HighlightsWorkerEffect::FlushQueued { worker_id })
                    }
                    _ => None,
                },
                HighlightsWorkerEvent::JobCompleted { worker_id } => match self.state {
                    HighlightsWorkerState::Ready { worker_id: cur } if cur == worker_id => {
                        self.consecutive_faults = 0;
                        None
                    }
                    _ => None,
                },
                HighlightsWorkerEvent::InitFailed { worker_id } => match self.state {
                    HighlightsWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                        self.state = HighlightsWorkerState::Fallback;
                        Some(HighlightsWorkerEffect::TerminateAndFallback { worker_id })
                    }
                    _ => None,
                },
                HighlightsWorkerEvent::Faulted { worker_id }
                | HighlightsWorkerEvent::TimedOut { worker_id } => match self.state {
                    HighlightsWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                        self.state = HighlightsWorkerState::Fallback;
                        Some(HighlightsWorkerEffect::TerminateAndFallback { worker_id })
                    }
                    HighlightsWorkerState::Ready { worker_id: cur } if cur == worker_id => {
                        self.consecutive_faults = self.consecutive_faults.saturating_add(1);
                        if self.consecutive_faults >= MAX_WORKER_CONSECUTIVE_FAULTS {
                            self.state = HighlightsWorkerState::Fallback;
                            Some(HighlightsWorkerEffect::TerminateAndFallback { worker_id })
                        } else {
                            self.state = HighlightsWorkerState::Idle;
                            Some(HighlightsWorkerEffect::TerminateForRestart { worker_id })
                        }
                    }
                    _ => None,
                },
                HighlightsWorkerEvent::PageHide => match self.state {
                    HighlightsWorkerState::Starting { worker_id }
                    | HighlightsWorkerState::Ready { worker_id } => {
                        self.state = HighlightsWorkerState::Idle;
                        Some(HighlightsWorkerEffect::TerminateForPageHide { worker_id })
                    }
                    HighlightsWorkerState::Idle
                    | HighlightsWorkerState::Fallback
                    | HighlightsWorkerState::Disposed => None,
                },
                HighlightsWorkerEvent::PageShow { persisted } => {
                    if persisted && matches!(self.state, HighlightsWorkerState::Idle) {
                        Some(HighlightsWorkerEffect::WakeAfterPageShow)
                    } else {
                        None
                    }
                }
                HighlightsWorkerEvent::Dispose => match self.state {
                    HighlightsWorkerState::Starting { worker_id }
                    | HighlightsWorkerState::Ready { worker_id } => {
                        self.state = HighlightsWorkerState::Disposed;
                        Some(HighlightsWorkerEffect::TerminateAndDispose { worker_id })
                    }
                    HighlightsWorkerState::Idle | HighlightsWorkerState::Fallback => {
                        self.state = HighlightsWorkerState::Disposed;
                        Some(HighlightsWorkerEffect::RejectPending)
                    }
                    HighlightsWorkerState::Disposed => None,
                },
                HighlightsWorkerEvent::Reset => {
                    self.consecutive_faults = 0;
                    match self.state {
                        HighlightsWorkerState::Starting { worker_id }
                        | HighlightsWorkerState::Ready { worker_id } => {
                            self.state = HighlightsWorkerState::Idle;
                            Some(HighlightsWorkerEffect::TerminateAndDispose { worker_id })
                        }
                        HighlightsWorkerState::Fallback | HighlightsWorkerState::Disposed => {
                            self.state = HighlightsWorkerState::Idle;
                            Some(HighlightsWorkerEffect::RejectPending)
                        }
                        HighlightsWorkerState::Idle => None,
                    }
                }
            }
        }
    }

    /// Encodes an `RW01` host->worker request frame (`request_id` must be non-zero).
    pub(crate) fn encode_rw01_request(request_id: u32, payload: &[u8]) -> Option<Vec<u8>> {
        if request_id == 0 {
            return None;
        }
        let len = u32::try_from(payload.len()).ok()?;
        let mut out = Vec::with_capacity(WIRE_HEADER_BYTES.checked_add(payload.len())?);
        out.extend_from_slice(&WIRE_MAGIC);
        out.push(WIRE_VERSION);
        out.push(WIRE_KIND_REQUEST);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&request_id.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(payload);
        Some(out)
    }

    /// Validates and decodes an `RW01` worker->host reply frame, returning `(kind, request_id, payload)`.
    pub(crate) fn decode_rw01_reply(bytes: &[u8], max_payload: usize) -> Option<(u8, u32, &[u8])> {
        if bytes.len() < WIRE_HEADER_BYTES || bytes[..4] != WIRE_MAGIC || bytes[4] != WIRE_VERSION {
            return None;
        }
        let kind = bytes[5];
        if kind != WIRE_KIND_REPLY_OK && kind != WIRE_KIND_REPLY_ERR {
            return None;
        }
        let reserved = u16::from_le_bytes([bytes[6], bytes[7]]);
        if reserved != 0 {
            return None;
        }
        let request_id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if request_id == 0 {
            return None;
        }
        let declared = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        if declared > max_payload || bytes.len() - WIRE_HEADER_BYTES != declared {
            return None;
        }
        Some((kind, request_id, &bytes[WIRE_HEADER_BYTES..]))
    }

    /// Encodes an `OP_HIGHLIGHT` payload: `[op:1][lang_id:1][reserved:2][src_len:4][src_utf8:src_len]`.
    pub(crate) fn encode_highlight_payload(lang_id: u8, src: &str) -> Option<Vec<u8>> {
        if lang_id == 0
            || (lang_id as usize) >= crate::langs::NAME_COUNT
            || src.len() > WORKER_MAX_MEMORY_BYTES / 2
        {
            return None;
        }
        let src_len = u32::try_from(src.len()).ok()?;
        let mut out = Vec::with_capacity(8usize.checked_add(src.len())?);
        out.push(OP_HIGHLIGHT);
        out.push(lang_id);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&src_len.to_le_bytes());
        out.extend_from_slice(src.as_bytes());
        Some(out)
    }

    /// Validates an `OP_HIGHLIGHT` `WIRE_KIND_REPLY_OK` payload (packed 8-byte `(utf16_end, token_type)`
    /// little-endian record pairs).
    pub(crate) fn decode_highlight_reply(payload: &[u8]) -> Option<&[u8]> {
        if payload.len() % 8 != 0 || payload.len() > MAX_WORKER_REPLY_BYTES {
            return None;
        }
        Some(payload)
    }

    /// Encodes an `OP_HIGHLIGHT_LINES` payload: `[op:1][lang_id:1][reserved:2][src_len:4][src_utf8:src_len]`.
    #[cfg(test)]
    pub(crate) fn encode_highlight_lines_payload(lang_id: u8, src: &str) -> Option<Vec<u8>> {
        if lang_id == 0
            || (lang_id as usize) >= crate::langs::NAME_COUNT
            || src.len() > WORKER_MAX_MEMORY_BYTES / 2
        {
            return None;
        }
        let src_len = u32::try_from(src.len()).ok()?;
        let mut out = Vec::with_capacity(8usize.checked_add(src.len())?);
        out.push(OP_HIGHLIGHT_LINES);
        out.push(lang_id);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&src_len.to_le_bytes());
        out.extend_from_slice(src.as_bytes());
        Some(out)
    }

    /// Content key for the UI-thread off-thread highlight result cache.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(crate) struct WorkerCacheKey {
        pub(crate) lang_id: u8,
        pub(crate) src_len: usize,
        pub(crate) hash: u64,
    }

    impl WorkerCacheKey {
        pub(crate) fn new(lang_id: u8, src: &str) -> Self {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            lang_id.hash(&mut h);
            src.len().hash(&mut h);
            src.as_bytes().hash(&mut h);
            Self { lang_id, src_len: src.len(), hash: h.finish() }
        }
    }

    /// Outcome of inserting a completed off-thread Worker highlight result into [`WorkerResultCache`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CacheInsert {
        /// Stored in the bounded UI-thread cache.
        Stored,
        /// Retained bytes exceeded `MAX_WORKER_CACHE_BYTES`; key was recorded in `failed` for
        /// synchronous main-thread fallback so callers never re-submit it in an infinite retry loop.
        TooLargeMarkedFallback,
        /// Cache epoch changed before completion; caller should ignore silently.
        StaleEpoch,
    }

    struct CachedHighlight {
        src: Box<str>,
        runs: Vec<(Range<usize>, Token)>,
        bytes: usize,
    }

    /// Bounded UI-thread cache of completed off-thread `OP_HIGHLIGHT` results plus deduplicated
    /// in-flight and non-retryable failed keys. Invalidated atomically via `epoch` on URL reset or
    /// dispose.
    #[derive(Default)]
    pub(crate) struct WorkerResultCache {
        epoch: u64,
        entries: HashMap<WorkerCacheKey, CachedHighlight>,
        order: VecDeque<WorkerCacheKey>,
        total_bytes: usize,
        in_flight: HashSet<WorkerCacheKey>,
        failed: HashSet<WorkerCacheKey>,
    }

    impl WorkerResultCache {
        pub(crate) fn epoch(&self) -> u64 {
            self.epoch
        }

        #[cfg(test)]
        pub(crate) fn len(&self) -> usize {
            self.entries.len()
        }

        #[cfg(test)]
        pub(crate) fn total_bytes(&self) -> usize {
            self.total_bytes
        }

        pub(crate) fn invalidate(&mut self) {
            self.epoch = self.epoch.wrapping_add(1);
            self.entries.clear();
            self.order.clear();
            self.total_bytes = 0;
            self.in_flight.clear();
            self.failed.clear();
        }

        pub(crate) fn clear_in_flight(&mut self) {
            self.in_flight.clear();
        }

        pub(crate) fn get(&self, key: WorkerCacheKey, src: &str) -> Option<&[(Range<usize>, Token)]> {
            let entry = self.entries.get(&key)?;
            (entry.src.as_ref() == src).then_some(entry.runs.as_slice())
        }

        pub(crate) fn is_failed(&self, key: WorkerCacheKey) -> bool {
            self.failed.contains(&key)
        }

        pub(crate) fn is_in_flight(&self, key: WorkerCacheKey) -> bool {
            self.in_flight.contains(&key)
        }

        pub(crate) fn mark_in_flight(&mut self, key: WorkerCacheKey) -> bool {
            if self.in_flight.len() >= MAX_WORKER_IN_FLIGHT {
                return false;
            }
            self.in_flight.insert(key)
        }

        pub(crate) fn mark_failed(&mut self, epoch: u64, key: WorkerCacheKey) {
            if self.epoch != epoch {
                return;
            }
            self.in_flight.remove(&key);
            if self.failed.len() >= MAX_WORKER_CACHE_ENTRIES {
                self.failed.clear();
            }
            self.failed.insert(key);
        }

        pub(crate) fn insert(
            &mut self,
            epoch: u64,
            key: WorkerCacheKey,
            src: Box<str>,
            mut runs: Vec<(Range<usize>, Token)>,
        ) -> CacheInsert {
            if self.epoch != epoch {
                return CacheInsert::StaleEpoch;
            }
            self.in_flight.remove(&key);
            runs.shrink_to_fit();
            let entry_bytes = src
                .len()
                .saturating_add(runs.capacity().saturating_mul(size_of::<(Range<usize>, Token)>()));
            if entry_bytes > MAX_WORKER_CACHE_BYTES {
                if self.failed.len() >= MAX_WORKER_CACHE_ENTRIES {
                    self.failed.clear();
                }
                self.failed.insert(key);
                return CacheInsert::TooLargeMarkedFallback;
            }
            if let Some(old) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                if let Some(pos) = self.order.iter().position(|&k| k == key) {
                    self.order.remove(pos);
                }
            }
            while !self.order.is_empty()
                && (self.entries.len() >= MAX_WORKER_CACHE_ENTRIES
                    || self.total_bytes.saturating_add(entry_bytes) > MAX_WORKER_CACHE_BYTES)
            {
                if let Some(oldest) = self.order.pop_front()
                    && let Some(evicted) = self.entries.remove(&oldest)
                {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
                }
            }
            self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
            self.order.push_back(key);
            self.entries.insert(key, CachedHighlight { src, runs, bytes: entry_bytes });
            CacheInsert::Stored
        }
    }
}
