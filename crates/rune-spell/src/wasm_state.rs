//! Pure-Rust explicit state machine and binary/ABI validation governing lazy browser `spell.wasm`
//! loading.
//!
//! Keeping the state machine, `\0asm` header check, and export/import validation parameterized
//! over the compiled module type `M` lets native unit tests exercise every transition, stale
//! attempt guard, URL reconfiguration path, and binary check directly while `src/wasm_host.rs`
//! supplies `M = js_sys::WebAssembly::Module` on `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

/// Default URL from which browser `wasm32-unknown-unknown` builds fetch `spell.wasm`.
pub(crate) const DEFAULT_WEB_SPELL_URL: &str = "spell.wasm";

/// Minimum valid WebAssembly binary size: 4-byte `\0asm` magic plus 4-byte version.
pub(crate) const MIN_WASM_BYTES: usize = 8;

/// Defensive upper bound for fetched `spell.wasm` (4 MiB).
pub(crate) const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;

/// WebAssembly binary magic header (`\0asm`).
pub(crate) const WASM_MAGIC: [u8; 4] = *b"\0asm";

/// Bitmask requiring all 8 exported functions (`bits 0..8`) plus exported `"memory"` (`bit 8`).
pub(crate) const ALL_EXPORTS_MASK: u32 = (1 << 9) - 1;

/// Validates the WebAssembly binary magic prefix (`\0asm`) and sane payload size bounds before
/// handing fetched bytes to `WebAssembly.compile`.
pub(crate) fn is_valid_wasm_header(prefix: &[u8], total_len: usize) -> bool {
    total_len >= MIN_WASM_BYTES
        && total_len <= MAX_WASM_BYTES
        && prefix.len() >= WASM_MAGIC.len()
        && prefix[..WASM_MAGIC.len()] == WASM_MAGIC
}

/// Returns the bit for one required export of `spell.wasm`, or `0` if unrelated.
pub(crate) fn required_export_bit(name: &str, kind: &str) -> u32 {
    match (name, kind) {
        ("alloc", "function") => 1 << 0,
        ("dealloc", "function") => 1 << 1,
        ("out_ptr", "function") => 1 << 2,
        ("load_dict", "function") => 1 << 3,
        ("free_dict", "function") => 1 << 4,
        ("check_word", "function") => 1 << 5,
        ("suggest", "function") => 1 << 6,
        ("add_word", "function") => 1 << 7,
        ("memory", "memory") => 1 << 8,
        _ => 0,
    }
}

/// `spell.wasm` is completely self-contained with zero host imports.
pub(crate) fn is_supported_import(_module: &str, _name: &str, _kind: &str) -> bool {
    false
}

/// Explicit lifecycle state for browser `spell.wasm` fetching and compilation.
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
    /// Spellcheck requested the compiled `spell.wasm` module.
    Request,
    /// Fetch, compilation, and export/import validation for `attempt` succeeded with `module`.
    Loaded { attempt: u64, module: M },
    /// Fetch, response validation, compilation, or export/import validation for `attempt` failed.
    LoadFailed { attempt: u64 },
    /// Host configured a new URL for `spell.wasm`.
    SetUrl(String),
}

/// Side effect returned by [`ModuleMachine::step`] for the browser host to execute outside any
/// `RefCell` borrow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEffect {
    /// Spawn an async fetch + compile task for `(attempt, url)`.
    StartFetch { attempt: u64, url: String },
    /// Flush any dictionaries already fetched into the newly ready `spell.wasm` module and wake
    /// waiting windows.
    ModuleReady,
    /// Fail pending/loading dictionaries because `spell.wasm` could not load and wake waiting
    /// windows so spellcheck settles cleanly.
    ModuleFailed,
    /// Clear the cached guest instance and reset web dictionary state after a URL change so the
    /// next spellcheck fetches cleanly from the new URL.
    ResetForNewUrl,
}

/// Pure-Rust explicit state machine owning the `spell.wasm` lifecycle, configured URL, and
/// monotonic attempt counter. Shared between `src/wasm_host.rs` and native unit tests.
#[derive(Debug)]
pub(crate) struct ModuleMachine<M> {
    state: ModuleState<M>,
    url: String,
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
            url: DEFAULT_WEB_SPELL_URL.to_owned(),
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
                    Some(ModuleEffect::ModuleReady)
                }
                ModuleState::Unloaded
                | ModuleState::Loading { .. }
                | ModuleState::Ready(_)
                | ModuleState::Failed => None,
            },
            ModuleEvent::LoadFailed { attempt } => match self.state {
                ModuleState::Loading { attempt: cur } if cur == attempt => {
                    self.state = ModuleState::Failed;
                    Some(ModuleEffect::ModuleFailed)
                }
                ModuleState::Unloaded
                | ModuleState::Loading { .. }
                | ModuleState::Ready(_)
                | ModuleState::Failed => None,
            },
            ModuleEvent::SetUrl(raw_url) => {
                let trimmed = raw_url.trim();
                if trimmed.is_empty() || trimmed == self.url {
                    return None;
                }
                self.url.clear();
                self.url.push_str(trimmed);
                match self.state {
                    ModuleState::Unloaded => None,
                    ModuleState::Failed | ModuleState::Ready(_) => {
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
