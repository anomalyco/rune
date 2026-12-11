//! Cross-platform web module configuration APIs and the explicit state machine governing lazy
//! browser `highlights.wasm` loading.
//!
//! Keeping the state machine and `\0asm` header validation in pure Rust (parameterized over the
//! compiled module type `M`) lets native unit tests exercise every transition, stale-attempt
//! guard, URL reconfiguration path, and header check directly while `src/wasm_host.rs` supplies
//! `M = js_sys::WebAssembly::Module` on `wasm32-unknown-unknown`.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static READY_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Default URL from which browser `wasm32-unknown-unknown` builds fetch `highlights.wasm`.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const DEFAULT_WEB_HIGHLIGHTS_URL: &str = "highlights.wasm";

/// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const MIN_WASM_BYTES: usize = 8;

/// Defensive upper bound for fetched `highlights.wasm` (4 MiB; vendored binary is ~183 KiB).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;

/// WebAssembly binary magic header (`\0asm`).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const WASM_MAGIC: [u8; 4] = *b"\0asm";

/// Configures the URL from which browser `wasm32-unknown-unknown` builds fetch `highlights.wasm`
/// (defaults to `"highlights.wasm"`). No-op on native and non-browser targets.
///
/// Empty or whitespace-only URLs are ignored. Changing the URL while a previous load is in flight
/// or after a previous load failed supersedes the old attempt so the new URL is used; once the
/// module is already compiled and ready, later URL changes are ignored.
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
/// fetching and compiling `highlights.wasm` into a ready `WebAssembly.Module`. Always `0` on
/// native and non-browser targets where lexers are statically compiled into the binary.
///
/// Host caches can include this generation in their cache key (or compare it against their last
/// observed generation after the callback registered via [`set_web_waker`] fires) to upgrade
/// frames that initially highlighted with [`crate::Lang::AUTO`].
pub fn web_ready_generation() -> u64 {
    READY_GENERATION.load(Ordering::Acquire)
}

/// Registers a callback invoked on browser `wasm32-unknown-unknown` when `highlights.wasm`
/// finishes streaming-compiling and transitions to ready, so the host UI can schedule a redraw
/// and upgrade fallback [`crate::Lang::AUTO`] highlights to the dedicated lexers. No-op on native
/// and non-browser targets.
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

/// Validates the WebAssembly binary magic prefix (`\0asm`) and sane payload size bounds before
/// handing fetched bytes to `WebAssembly.compile`.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn is_valid_wasm_header(prefix: &[u8], total_len: usize) -> bool {
    total_len >= MIN_WASM_BYTES
        && total_len <= MAX_WASM_BYTES
        && prefix.len() >= WASM_MAGIC.len()
        && prefix[..WASM_MAGIC.len()] == WASM_MAGIC
}

/// Explicit lifecycle state for browser `highlights.wasm` fetching and compilation.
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
    /// A non-`PLAIN`, non-`AUTO` highlight or session requested the compiled module.
    Request,
    /// Fetch and compilation for `attempt` succeeded with `module`.
    Loaded { attempt: u64, module: M },
    /// Fetch, response validation, or compilation for `attempt` failed.
    LoadFailed { attempt: u64 },
    /// Host configured a new URL for `highlights.wasm`.
    SetUrl(String),
}

/// Side effect returned by [`ModuleMachine::step`] for the browser host to execute outside any
/// `RefCell` borrow.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEffect {
    /// Spawn an async fetch + compile task for `(attempt, url)`.
    StartFetch { attempt: u64, url: String },
    /// Bump [`web_ready_generation`] and invoke any registered waker.
    NotifyReady,
}

/// Pure-Rust explicit state machine owning the module lifecycle, configured URL, and monotonic
/// attempt counter. Shared between the browser host (`src/wasm_host.rs`) and native unit tests.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug)]
pub(crate) struct ModuleMachine<M> {
    state: ModuleState<M>,
    url: String,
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
            url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
            next_attempt: 0,
        }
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
                if matches!(self.state, ModuleState::Ready(_)) {
                    return None;
                }
                let trimmed = raw_url.trim();
                if trimmed.is_empty() || trimmed == self.url {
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
                    ModuleState::Loading { .. } => {
                        let attempt = self.alloc_attempt();
                        self.state = ModuleState::Loading { attempt };
                        Some(ModuleEffect::StartFetch {
                            attempt,
                            url: self.url.clone(),
                        })
                    }
                    ModuleState::Ready(_) => None,
                }
            }
        }
    }
}
