//! Cross-platform web module configuration APIs and pure-Rust explicit state machines governing
//! lazy browser `mermaid.wasm` loading, the off-thread `RW01` Blob Web Worker lifecycle, and the
//! streaming latest-frontier request coalescer.
//!
//! Keeping the module loader machine, worker lifecycle machine, coalescer, `\0asm` header check,
//! and export/import ABI classifier in pure Rust lets native unit tests (`web_state_tests.rs`)
//! exercise every transition, stale-attempt guard, `pagehide`/BFCache `pageshow` cycle, CSP
//! fallback, and coalescing invariant directly while `wasm_host.rs` and `bridge.rs` drive the
//! browser JS/WebAssembly APIs on `wasm32-unknown-unknown`.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static READY_GENERATION: AtomicU64 = AtomicU64::new(0);
static MODULE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Default URL from which browser `wasm32-unknown-unknown` builds fetch `mermaid.wasm`.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const DEFAULT_WEB_MERMAID_URL: &str = "mermaid.wasm";

/// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const MIN_WASM_BYTES: usize = 8;

/// Defensive upper bound for fetched `mermaid.wasm` (16 MiB).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const MAX_WASM_BYTES: usize = 16 * 1024 * 1024;

/// Maximum `RW01` request payload size sent to the Mermaid Web Worker (256 KiB).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
pub(crate) const MAX_INPUT_BYTES: usize = 256 * 1024;

/// Maximum `RW01` reply payload size accepted from the Mermaid Web Worker (2 MiB).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
pub(crate) const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Per-request deadline in milliseconds before a runaway Worker layout is terminated.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
pub(crate) const REQUEST_DEADLINE_MS: i32 = 500;

/// Startup deadline in milliseconds for inline Blob Web Worker instantiation.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
pub(crate) const INIT_DEADLINE_MS: i32 = 5_000;

/// Maximum `REPLY_NEED_MEASURES` -> `OP_SUPPLY_AND_RENDER` round-trips per single diagram job.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
pub(crate) const MAX_MEASURE_ROUNDS: u8 = 8;

/// WebAssembly binary magic header (`\0asm`).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const WASM_MAGIC: [u8; 4] = *b"\0asm";

/// Bitmask requiring the 6 legacy exported functions (`bits 0..6`) plus exported `"memory"` (`bit 6`).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const ALL_EXPORTS_MASK: u32 = (1 << 7) - 1;

/// Additional export bit identifying a zero-import Worker-capable guest (`handle_request`).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const WORKER_EXPORT_BIT: u32 = 1 << 7;

/// Bitmask requiring the zero-import Worker guest exports (`alloc`, `dealloc`, `out_ptr`,
/// `is_supported`, `memory`, `handle_request`) without legacy `render_scene`/`render_svg`.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const WORKER_EXPORTS_MASK: u32 =
    (1 << 0) | (1 << 1) | (1 << 2) | (1 << 5) | (1 << 6) | WORKER_EXPORT_BIT;

/// Configures the URL from which browser `wasm32-unknown-unknown` builds fetch `mermaid.wasm`
/// (defaults to `"mermaid.wasm"`). No-op on native and non-browser targets.
///
/// Empty, whitespace-only, or unchanged URLs are ignored. Changing the URL while a previous load
/// is in flight supersedes the old attempt immediately; changing the URL after failure or once
/// already ready resets to unloaded so the next Mermaid render fetches from the new URL.
pub fn set_web_mermaid_url(url: impl AsRef<str>) {
    set_web_mermaid_url_inner(url.as_ref());
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn set_web_mermaid_url_inner(url: &str) {
    crate::wasm_host::set_url(url);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn set_web_mermaid_url_inner(_url: &str) {}

/// Returns a monotonic generation counter bumped on browser `wasm32-unknown-unknown` when
/// `mermaid.wasm` transitions readiness or an off-thread Web Worker finishes laying out a diagram.
/// Always `0` on native and non-browser targets where diagram parsers and layout are statically
/// compiled into the binary.
///
/// Host UI caches (such as `Markdown` memos) include this generation in their cache key so
/// fallback code blocks upgrade in place once `mermaid.wasm` loads or a Worker layout settles.
pub fn web_ready_generation() -> u64 {
    READY_GENERATION.load(Ordering::Acquire)
}

/// Internal module-epoch generation bumped only when `mermaid.wasm` itself loads, fails, or is
/// reconfigured. Scene and fence caches key on this counter rather than [`web_ready_generation`]
/// so completing one off-thread diagram never invalidates already-settled sibling diagrams.
pub(crate) fn web_module_generation() -> u64 {
    MODULE_GENERATION.load(Ordering::Acquire)
}

/// Registers a callback invoked on browser `wasm32-unknown-unknown` when `mermaid.wasm` finishes
/// streaming-compiling or an off-thread Web Worker layout completes, so the host UI can schedule a
/// redraw and upgrade fallback code blocks to rendered Mermaid diagrams. No-op on native targets.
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

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn bump_module_generation() {
    MODULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    READY_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Validates the WebAssembly binary magic prefix (`\0asm`) and sane payload size bounds before
/// handing fetched bytes to `WebAssembly.compile`.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn is_valid_wasm_header(prefix: &[u8], total_len: usize) -> bool {
    total_len >= MIN_WASM_BYTES
        && total_len <= MAX_WASM_BYTES
        && prefix.len() >= WASM_MAGIC.len()
        && prefix[..WASM_MAGIC.len()] == WASM_MAGIC
}

/// Returns the bit for one recognized export of `mermaid.wasm`, or `0` if unrelated.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn required_export_bit(name: &str, kind: &str) -> u32 {
    match (name, kind) {
        ("alloc", "function") => 1 << 0,
        ("dealloc", "function") => 1 << 1,
        ("out_ptr", "function") => 1 << 2,
        ("render_scene", "function") => 1 << 3,
        ("render_svg", "function") => 1 << 4,
        ("is_supported", "function") => 1 << 5,
        ("memory", "memory") => 1 << 6,
        ("handle_request", "function") => WORKER_EXPORT_BIT,
        _ => 0,
    }
}

/// Whether the legacy main-thread host supplies `(module, name, kind)` when instantiating an
/// older `mermaid.wasm` build that still imports synchronous measurement callbacks.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn is_supported_import(module: &str, name: &str, kind: &str) -> bool {
    matches!(
        (module, name, kind),
        ("env", "measure_text" | "measure_lines", "function")
    )
}

/// Execution ABI detected for a validated `mermaid.wasm` binary.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleAbi {
    /// Zero-import `mermaid.wasm` exporting `handle_request`; eligible for the off-thread `RW01`
    /// Blob Web Worker (and main-thread synchronous fallback if CSP blocks `Worker`/`Blob`).
    ZeroImportWorker,
    /// Legacy `mermaid.wasm` importing `env.measure_text` / `env.measure_lines`; executed on the
    /// main-thread host-import fallback for 100% backward compatibility.
    LegacyImports,
}

/// Classifies a compiled `mermaid.wasm` binary from its export bitmask and import declarations,
/// returning `None` if required exports are missing or any unexpected import is declared.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn classify_module_abi(
    export_mask: u32,
    import_count: usize,
    all_imports_supported: bool,
) -> Option<ModuleAbi> {
    if import_count == 0 {
        return ((export_mask & WORKER_EXPORTS_MASK) == WORKER_EXPORTS_MASK)
            .then_some(ModuleAbi::ZeroImportWorker);
    }
    if (export_mask & ALL_EXPORTS_MASK) != ALL_EXPORTS_MASK {
        return None;
    }
    all_imports_supported.then_some(ModuleAbi::LegacyImports)
}

/// Explicit lifecycle state for browser `mermaid.wasm` fetching and compilation.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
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
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug)]
pub(crate) enum ModuleEvent<M> {
    /// A supported Mermaid diagram requested the compiled module.
    Request,
    /// Fetch, compilation, and export/import validation for `attempt` succeeded with `module`.
    Loaded { attempt: u64, module: M },
    /// Fetch, response validation, compilation, or export/import validation for `attempt` failed.
    LoadFailed { attempt: u64 },
    /// Host configured a new URL for `mermaid.wasm`.
    SetUrl(String),
}

/// Side effect returned by [`ModuleMachine::step`] for the browser host to execute outside any
/// `RefCell` borrow.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEffect {
    /// Spawn an async fetch + compile task for `(attempt, url)`.
    StartFetch { attempt: u64, url: String },
    /// Clear cached instances/worker state, bump module + ready generations, and invoke any
    /// registered waker so host caches and fallback UI views refresh cleanly.
    NotifyStateChanged,
}

/// Pure-Rust explicit state machine owning the module lifecycle, configured URL, and monotonic
/// attempt counter. Shared between the browser host (`src/wasm_host.rs`) and native unit tests.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug)]
pub(crate) struct ModuleMachine<M> {
    state: ModuleState<M>,
    url: String,
    custom_url: bool,
    next_attempt: u64,
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
impl<M> Default for ModuleMachine<M> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
impl<M> ModuleMachine<M> {
    pub(crate) fn new() -> Self {
        Self {
            state: ModuleState::Unloaded,
            url: DEFAULT_WEB_MERMAID_URL.to_owned(),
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
                    Some(ModuleEffect::NotifyStateChanged)
                }
                ModuleState::Unloaded
                | ModuleState::Loading { .. }
                | ModuleState::Ready(_)
                | ModuleState::Failed => None,
            },
            ModuleEvent::LoadFailed { attempt } => match self.state {
                ModuleState::Loading { attempt: cur } if cur == attempt => {
                    self.state = ModuleState::Failed;
                    Some(ModuleEffect::NotifyStateChanged)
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
                    ModuleState::Failed | ModuleState::Ready(_) => {
                        self.state = ModuleState::Unloaded;
                        Some(ModuleEffect::NotifyStateChanged)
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

/// Explicit lifecycle state for the off-thread `mermaid.wasm` `RW01` Blob Web Worker.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MermaidWorkerState {
    /// No worker is running; a compiled zero-import module spawns one lazily on demand (including
    /// after a BFCache `pagehide` -> `pageshow` restore or after a deadline/trap fault).
    #[default]
    Idle,
    /// Inline `Blob` Web Worker spawned and instantiating `mermaid.wasm`; pending slots wait.
    Starting { worker_id: u64 },
    /// Worker instantiated zero-import `mermaid.wasm` cleanly and serves `RW01` frames off-thread.
    Ready { worker_id: u64, instance_gen: u64 },
    /// `Worker`/`Blob` unavailable (CSP/environment), init failed, or loaded module uses legacy
    /// `env.measure_*` imports; run safely on the main-thread fallback.
    Fallback,
    /// Browser fired `pagehide`: Worker terminated and Blob URL revoked; stays quiet until
    /// `pageshow` restores `Idle` for lazy respawn on the next request.
    Suspended,
    /// Deterministically disposed until [`MermaidWorkerEvent::Reset`].
    Disposed,
}

/// Inputs to [`MermaidWorkerMachine::step`].
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MermaidWorkerEvent {
    Start {
        supports_worker: bool,
        zero_import: bool,
    },
    Ready {
        worker_id: u64,
        instance_gen: u64,
    },
    InitFailed {
        worker_id: u64,
    },
    Faulted {
        worker_id: u64,
    },
    PageHide,
    PageShow,
    Dispose,
    Reset,
}

/// Side effect returned by [`MermaidWorkerMachine::step`] for `bridge.rs` to execute outside any
/// `RefCell` borrow.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MermaidWorkerEffect {
    SpawnWorker { worker_id: u64 },
    FlushQueued { worker_id: u64, instance_gen: u64 },
    TerminateAndFallback { worker_id: u64 },
    TerminateAndFault { worker_id: u64, instance_gen: u64 },
    TerminateForPageHide { worker_id: u64 },
    NotifyPageShow,
    TerminateAndDispose { worker_id: u64 },
    ClearPending,
}

/// Pure-Rust explicit state machine governing the `mermaid.wasm` Web Worker lifecycle.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug, Default)]
pub(crate) struct MermaidWorkerMachine {
    state: MermaidWorkerState,
    next_worker_id: u64,
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(dead_code)]
impl MermaidWorkerMachine {
    pub(crate) fn state(&self) -> MermaidWorkerState {
        self.state
    }

    pub(crate) fn is_worker_active(&self) -> bool {
        matches!(
            self.state,
            MermaidWorkerState::Starting { .. } | MermaidWorkerState::Ready { .. }
        )
    }

    pub(crate) fn is_fallback(&self) -> bool {
        matches!(self.state, MermaidWorkerState::Fallback)
    }

    pub(crate) fn is_suspended(&self) -> bool {
        matches!(self.state, MermaidWorkerState::Suspended)
    }

    pub(crate) fn is_disposed(&self) -> bool {
        matches!(self.state, MermaidWorkerState::Disposed)
    }

    pub(crate) fn ready_gen(&self) -> Option<u64> {
        match self.state {
            MermaidWorkerState::Ready { instance_gen, .. } => Some(instance_gen),
            _ => None,
        }
    }

    fn alloc_worker_id(&mut self) -> u64 {
        self.next_worker_id = self.next_worker_id.wrapping_add(1).max(1);
        self.next_worker_id
    }

    pub(crate) fn step(&mut self, event: MermaidWorkerEvent) -> Option<MermaidWorkerEffect> {
        match event {
            MermaidWorkerEvent::Start {
                supports_worker,
                zero_import,
            } => match self.state {
                MermaidWorkerState::Idle => {
                    if supports_worker && zero_import {
                        let worker_id = self.alloc_worker_id();
                        self.state = MermaidWorkerState::Starting { worker_id };
                        Some(MermaidWorkerEffect::SpawnWorker { worker_id })
                    } else {
                        self.state = MermaidWorkerState::Fallback;
                        None
                    }
                }
                MermaidWorkerState::Starting { .. }
                | MermaidWorkerState::Ready { .. }
                | MermaidWorkerState::Fallback
                | MermaidWorkerState::Suspended
                | MermaidWorkerState::Disposed => None,
            },
            MermaidWorkerEvent::Ready {
                worker_id,
                instance_gen,
            } => match self.state {
                MermaidWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = MermaidWorkerState::Ready {
                        worker_id,
                        instance_gen,
                    };
                    Some(MermaidWorkerEffect::FlushQueued {
                        worker_id,
                        instance_gen,
                    })
                }
                _ => None,
            },
            MermaidWorkerEvent::InitFailed { worker_id } => match self.state {
                MermaidWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = MermaidWorkerState::Fallback;
                    Some(MermaidWorkerEffect::TerminateAndFallback { worker_id })
                }
                _ => None,
            },
            MermaidWorkerEvent::Faulted { worker_id } => match self.state {
                MermaidWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = MermaidWorkerState::Fallback;
                    Some(MermaidWorkerEffect::TerminateAndFallback { worker_id })
                }
                MermaidWorkerState::Ready {
                    worker_id: cur,
                    instance_gen,
                } if cur == worker_id => {
                    self.state = MermaidWorkerState::Idle;
                    Some(MermaidWorkerEffect::TerminateAndFault {
                        worker_id,
                        instance_gen,
                    })
                }
                _ => None,
            },
            MermaidWorkerEvent::PageHide => match self.state {
                MermaidWorkerState::Starting { worker_id }
                | MermaidWorkerState::Ready { worker_id, .. } => {
                    self.state = MermaidWorkerState::Suspended;
                    Some(MermaidWorkerEffect::TerminateForPageHide { worker_id })
                }
                MermaidWorkerState::Idle => {
                    self.state = MermaidWorkerState::Suspended;
                    None
                }
                MermaidWorkerState::Fallback
                | MermaidWorkerState::Suspended
                | MermaidWorkerState::Disposed => None,
            },
            MermaidWorkerEvent::PageShow => match self.state {
                MermaidWorkerState::Suspended => {
                    self.state = MermaidWorkerState::Idle;
                    Some(MermaidWorkerEffect::NotifyPageShow)
                }
                MermaidWorkerState::Idle
                | MermaidWorkerState::Starting { .. }
                | MermaidWorkerState::Ready { .. }
                | MermaidWorkerState::Fallback
                | MermaidWorkerState::Disposed => None,
            },
            MermaidWorkerEvent::Dispose => match self.state {
                MermaidWorkerState::Starting { worker_id }
                | MermaidWorkerState::Ready { worker_id, .. } => {
                    self.state = MermaidWorkerState::Disposed;
                    Some(MermaidWorkerEffect::TerminateAndDispose { worker_id })
                }
                MermaidWorkerState::Idle
                | MermaidWorkerState::Fallback
                | MermaidWorkerState::Suspended => {
                    self.state = MermaidWorkerState::Disposed;
                    Some(MermaidWorkerEffect::ClearPending)
                }
                MermaidWorkerState::Disposed => None,
            },
            MermaidWorkerEvent::Reset => match self.state {
                MermaidWorkerState::Starting { worker_id }
                | MermaidWorkerState::Ready { worker_id, .. } => {
                    self.state = MermaidWorkerState::Idle;
                    Some(MermaidWorkerEffect::TerminateAndDispose { worker_id })
                }
                MermaidWorkerState::Fallback
                | MermaidWorkerState::Suspended
                | MermaidWorkerState::Disposed => {
                    self.state = MermaidWorkerState::Idle;
                    Some(MermaidWorkerEffect::ClearPending)
                }
                MermaidWorkerState::Idle => None,
            },
        }
    }
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_imports)]
pub(crate) use crate::coalesce::{
    CompleteOutcome, JobKey, LatestCoalescer, MAX_COALESCER_SLOTS, SlotState, SubmitOutcome,
};

#[cfg(test)]
#[path = "web_state_tests.rs"]
mod tests;
