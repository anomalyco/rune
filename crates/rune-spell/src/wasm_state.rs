//! Pure-Rust explicit state machines, binary/ABI validation, and `RW01` Web Worker wire codec
//! governing lazy browser `spell.wasm` loading and off-thread Hunspell execution.
//!
//! Keeping the module loader state machine, worker lifecycle state machine, `RW01` binary framing,
//! and bounded result caches in pure Rust lets native unit tests exercise every transition, stale
//! attempt/worker guard, fallback path, disposal rejection, and wire boundary directly while
//! `src/wasm_host.rs` and `src/worker_bridge.rs` drive the browser JS/WebAssembly APIs on
//! `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

use rustc_hash::{FxHashMap, FxHashSet};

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

/// Four-byte wire framing magic matching `rune::web::WasmWorker` (`RW01` = Rune Worker v1).
pub(crate) const WIRE_MAGIC: [u8; 4] = *b"RW01";
/// Wire protocol version understood by host and Worker script.
pub(crate) const WIRE_VERSION: u8 = 1;
/// Fixed little-endian header size: `[magic:4][version:1][kind:1][reserved:2][request_id:4][payload_len:4]`.
pub(crate) const WIRE_HEADER_BYTES: usize = 16;
pub(crate) const WIRE_KIND_REQUEST: u8 = 1;
pub(crate) const WIRE_KIND_REPLY_OK: u8 = 2;
pub(crate) const WIRE_KIND_REPLY_ERR: u8 = 3;

/// Worker request opcodes carried in payload byte 0 of an `RW01` request frame.
pub(crate) const OP_LOAD_DICT: u8 = 1;
pub(crate) const OP_FREE_DICT: u8 = 2;
pub(crate) const OP_CHECK_WORDS: u8 = 3;
pub(crate) const OP_SUGGEST: u8 = 4;
pub(crate) const OP_ADD_WORD: u8 = 5;

/// Worker error codes carried in payload byte 0 of a `WIRE_KIND_REPLY_ERR` frame.
pub(crate) const ERR_REJECTED: u8 = 1;
pub(crate) const ERR_TRAPPED: u8 = 2;

/// Per-word status bytes returned by `OP_CHECK_WORDS`.
pub(crate) const WORD_MISSPELLED: u8 = 0;
pub(crate) const WORD_CORRECT: u8 = 1;
pub(crate) const WORD_SKIPPED: u8 = 2;

/// Maximum words cached on the UI thread from off-thread `OP_CHECK_WORDS` replies.
pub(crate) const MAX_WORKER_WORD_CACHE: usize = 16_384;
/// Maximum suggestion lists cached on the UI thread from off-thread `OP_SUGGEST` replies.
pub(crate) const MAX_WORKER_SUGGEST_CACHE: usize = 512;
/// Maximum words prefetched for suggestions per completed check batch.
pub(crate) const MAX_PREFETCH_SUGGESTS_PER_BATCH: usize = 8;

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

/// Explicit lifecycle state for the off-thread `spell.wasm` Web Worker host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SpellWorkerState {
    /// No worker has been started for the current module lifecycle.
    #[default]
    Idle,
    /// Inline `Blob` Web Worker spawned and initializing `spell.wasm`; requests queue safely.
    Starting { worker_id: u64 },
    /// Worker instantiated `spell.wasm` cleanly and serves `RW01` requests off the UI thread.
    Ready { worker_id: u64, instance_gen: u64 },
    /// `Worker`/`Blob` unavailable or startup failed; execute safely on the main-thread fallback.
    Fallback,
    /// Deterministically terminated; rejects all in-flight and new requests until [`SpellWorkerEvent::Reset`].
    Disposed,
}

/// Inputs to [`SpellWorkerMachine::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpellWorkerEvent {
    /// Module is compiled; start the worker if `supports_worker`, else enter fallback.
    Start { supports_worker: bool },
    /// Worker `worker_id` finished instantiating `spell.wasm` under `instance_gen`.
    Ready { worker_id: u64, instance_gen: u64 },
    /// Worker `worker_id` failed init or hit its init deadline; fall back safely to main thread.
    InitFailed { worker_id: u64 },
    /// Live worker `worker_id` crashed, trapped, emitted a malformed frame, or timed out.
    Faulted { worker_id: u64 },
    /// Deterministic teardown (page unload, module failure, or explicit disposal).
    Dispose,
    /// Reset for a new module URL so the next load starts cleanly from `Idle`.
    Reset,
}

/// Side effect returned by [`SpellWorkerMachine::step`] for `worker_bridge.rs` to perform outside
/// any `RefCell` borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpellWorkerEffect {
    SpawnWorker { worker_id: u64 },
    FlushQueued { instance_gen: u64 },
    TerminateAndFallback { worker_id: u64 },
    TerminateAndTrap { worker_id: u64, instance_gen: u64 },
    TerminateAndDispose { worker_id: u64 },
    RejectPendingUnavailable,
}

/// Pure-Rust explicit state machine governing the `spell.wasm` Web Worker lifecycle.
#[derive(Debug, Default)]
pub(crate) struct SpellWorkerMachine {
    state: SpellWorkerState,
    next_worker_id: u64,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl SpellWorkerMachine {
    pub(crate) fn state(&self) -> SpellWorkerState {
        self.state
    }

    pub(crate) fn is_worker_active(&self) -> bool {
        matches!(self.state, SpellWorkerState::Starting { .. } | SpellWorkerState::Ready { .. })
    }

    pub(crate) fn is_fallback(&self) -> bool {
        matches!(self.state, SpellWorkerState::Fallback)
    }

    pub(crate) fn is_disposed(&self) -> bool {
        matches!(self.state, SpellWorkerState::Disposed)
    }

    pub(crate) fn ready_gen(&self) -> Option<u64> {
        match self.state {
            SpellWorkerState::Ready { instance_gen, .. } => Some(instance_gen),
            _ => None,
        }
    }

    fn alloc_worker_id(&mut self) -> u64 {
        self.next_worker_id = self.next_worker_id.wrapping_add(1).max(1);
        self.next_worker_id
    }

    pub(crate) fn step(&mut self, event: SpellWorkerEvent) -> Option<SpellWorkerEffect> {
        match event {
            SpellWorkerEvent::Start { supports_worker } => match self.state {
                SpellWorkerState::Idle => {
                    if supports_worker {
                        let worker_id = self.alloc_worker_id();
                        self.state = SpellWorkerState::Starting { worker_id };
                        Some(SpellWorkerEffect::SpawnWorker { worker_id })
                    } else {
                        self.state = SpellWorkerState::Fallback;
                        None
                    }
                }
                SpellWorkerState::Starting { .. }
                | SpellWorkerState::Ready { .. }
                | SpellWorkerState::Fallback
                | SpellWorkerState::Disposed => None,
            },
            SpellWorkerEvent::Ready { worker_id, instance_gen } => match self.state {
                SpellWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = SpellWorkerState::Ready { worker_id, instance_gen };
                    Some(SpellWorkerEffect::FlushQueued { instance_gen })
                }
                _ => None,
            },
            SpellWorkerEvent::InitFailed { worker_id } => match self.state {
                SpellWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = SpellWorkerState::Fallback;
                    Some(SpellWorkerEffect::TerminateAndFallback { worker_id })
                }
                _ => None,
            },
            SpellWorkerEvent::Faulted { worker_id } => match self.state {
                SpellWorkerState::Starting { worker_id: cur } if cur == worker_id => {
                    self.state = SpellWorkerState::Fallback;
                    Some(SpellWorkerEffect::TerminateAndFallback { worker_id })
                }
                SpellWorkerState::Ready { worker_id: cur, instance_gen } if cur == worker_id => {
                    self.state = SpellWorkerState::Idle;
                    Some(SpellWorkerEffect::TerminateAndTrap { worker_id, instance_gen })
                }
                _ => None,
            },
            SpellWorkerEvent::Dispose => match self.state {
                SpellWorkerState::Starting { worker_id } | SpellWorkerState::Ready { worker_id, .. } => {
                    self.state = SpellWorkerState::Disposed;
                    Some(SpellWorkerEffect::TerminateAndDispose { worker_id })
                }
                SpellWorkerState::Idle | SpellWorkerState::Fallback => {
                    self.state = SpellWorkerState::Disposed;
                    Some(SpellWorkerEffect::RejectPendingUnavailable)
                }
                SpellWorkerState::Disposed => None,
            },
            SpellWorkerEvent::Reset => match self.state {
                SpellWorkerState::Starting { worker_id } | SpellWorkerState::Ready { worker_id, .. } => {
                    self.state = SpellWorkerState::Idle;
                    Some(SpellWorkerEffect::TerminateAndDispose { worker_id })
                }
                SpellWorkerState::Fallback | SpellWorkerState::Disposed => {
                    self.state = SpellWorkerState::Idle;
                    Some(SpellWorkerEffect::RejectPendingUnavailable)
                }
                SpellWorkerState::Idle => None,
            },
        }
    }
}

/// Encodes an `RW01` host->worker request frame (`request_id` must be non-zero).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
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
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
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

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn encode_load_dict_payload(aff: &str, dic: &str, learned: &[String]) -> Option<Vec<u8>> {
    let aff_len = u32::try_from(aff.len()).ok()?;
    let dic_len = u32::try_from(dic.len()).ok()?;
    let learned_count = u32::try_from(learned.len()).ok()?;
    let mut total = 1usize.checked_add(12)?.checked_add(aff.len())?.checked_add(dic.len())?;
    for w in learned {
        total = total.checked_add(4)?.checked_add(w.len())?;
    }
    let mut out = Vec::with_capacity(total);
    out.push(OP_LOAD_DICT);
    out.extend_from_slice(&aff_len.to_le_bytes());
    out.extend_from_slice(&dic_len.to_le_bytes());
    out.extend_from_slice(&learned_count.to_le_bytes());
    out.extend_from_slice(aff.as_bytes());
    out.extend_from_slice(dic.as_bytes());
    for w in learned {
        let wlen = u32::try_from(w.len()).ok()?;
        out.extend_from_slice(&wlen.to_le_bytes());
        out.extend_from_slice(w.as_bytes());
    }
    Some(out)
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn decode_load_dict_reply(payload: &[u8]) -> Option<i32> {
    if payload.len() != 4 {
        return None;
    }
    let id = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    (id >= 0).then_some(id)
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn encode_free_dict_payload(dict_id: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(OP_FREE_DICT);
    out.extend_from_slice(&dict_id.to_le_bytes());
    out
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn encode_check_words_payload(dict_ids: &[i32], words: &[String]) -> Option<Vec<u8>> {
    let dc = u32::try_from(dict_ids.len()).ok()?;
    let wc = u32::try_from(words.len()).ok()?;
    let mut total = 1usize.checked_add(4)?.checked_add(dict_ids.len().checked_mul(4)?)?.checked_add(4)?;
    for w in words {
        total = total.checked_add(4)?.checked_add(w.len())?;
    }
    let mut out = Vec::with_capacity(total);
    out.push(OP_CHECK_WORDS);
    out.extend_from_slice(&dc.to_le_bytes());
    for &id in dict_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&wc.to_le_bytes());
    for w in words {
        let wlen = u32::try_from(w.len()).ok()?;
        out.extend_from_slice(&wlen.to_le_bytes());
        out.extend_from_slice(w.as_bytes());
    }
    Some(out)
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn decode_check_words_reply(payload: &[u8], expected_count: usize) -> Option<Vec<u8>> {
    if payload.len() != expected_count.checked_add(4)? {
        return None;
    }
    let count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if count != expected_count {
        return None;
    }
    let statuses = &payload[4..];
    if !statuses.iter().all(|&b| matches!(b, WORD_MISSPELLED | WORD_CORRECT | WORD_SKIPPED)) {
        return None;
    }
    Some(statuses.to_vec())
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn encode_suggest_payload(dict_ids: &[i32], max_per_dict: u32, word: &str) -> Option<Vec<u8>> {
    let dc = u32::try_from(dict_ids.len()).ok()?;
    let wlen = u32::try_from(word.len()).ok()?;
    let total = 1usize
        .checked_add(4)?
        .checked_add(dict_ids.len().checked_mul(4)?)?
        .checked_add(8)?
        .checked_add(word.len())?;
    let mut out = Vec::with_capacity(total);
    out.push(OP_SUGGEST);
    out.extend_from_slice(&dc.to_le_bytes());
    for &id in dict_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&max_per_dict.to_le_bytes());
    out.extend_from_slice(&wlen.to_le_bytes());
    out.extend_from_slice(word.as_bytes());
    Some(out)
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn encode_add_word_payload(dict_ids: &[i32], word: &str) -> Option<Vec<u8>> {
    let dc = u32::try_from(dict_ids.len()).ok()?;
    let wlen = u32::try_from(word.len()).ok()?;
    let total = 1usize
        .checked_add(4)?
        .checked_add(dict_ids.len().checked_mul(4)?)?
        .checked_add(4)?
        .checked_add(word.len())?;
    let mut out = Vec::with_capacity(total);
    out.push(OP_ADD_WORD);
    out.extend_from_slice(&dc.to_le_bytes());
    for &id in dict_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&wlen.to_le_bytes());
    out.extend_from_slice(word.as_bytes());
    Some(out)
}

/// Bounded UI-thread result cache for off-thread worker word checks and suggestions, invalidated
/// atomically via `dict_epoch` whenever active dictionaries, learned words, or worker instances
/// change.
#[derive(Default)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) struct WorkerCache {
    pub(crate) dict_epoch: u64,
    /// `true` = accepted (correct), `false` = misspelled.
    pub(crate) words: FxHashMap<Box<str>, bool>,
    pub(crate) in_flight_words: FxHashSet<Box<str>>,
    pub(crate) suggests: FxHashMap<Box<str>, Vec<String>>,
    pub(crate) in_flight_suggests: FxHashSet<Box<str>>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl WorkerCache {
    pub(crate) fn invalidate(&mut self) {
        self.dict_epoch = self.dict_epoch.wrapping_add(1);
        self.words.clear();
        self.in_flight_words.clear();
        self.suggests.clear();
        self.in_flight_suggests.clear();
    }

    pub(crate) fn insert_word_result(&mut self, word: &str, correct: bool) {
        self.in_flight_words.remove(word);
        if self.words.len() >= MAX_WORKER_WORD_CACHE {
            self.words.clear();
        }
        self.words.insert(Box::<str>::from(word), correct);
    }

    pub(crate) fn insert_suggest_result(&mut self, word: &str, list: Vec<String>) {
        self.in_flight_suggests.remove(word);
        if self.suggests.len() >= MAX_WORKER_SUGGEST_CACHE {
            self.suggests.clear();
        }
        self.suggests.insert(Box::<str>::from(word), list);
    }

    pub(crate) fn apply_check_statuses(
        &mut self,
        epoch: u64,
        words: &[String],
        statuses: &[u8],
    ) -> (bool, Vec<String>) {
        if self.dict_epoch != epoch {
            return (false, Vec::new());
        }
        let mut any_bad = false;
        let mut to_prefetch = Vec::new();
        for (w, &status) in words.iter().zip(statuses) {
            match status {
                WORD_CORRECT => self.insert_word_result(w, true),
                WORD_MISSPELLED => {
                    self.insert_word_result(w, false);
                    any_bad = true;
                    if to_prefetch.len() < MAX_PREFETCH_SUGGESTS_PER_BATCH
                        && !self.suggests.contains_key(w.as_str())
                        && !self.in_flight_suggests.contains(w.as_str())
                    {
                        self.in_flight_suggests.insert(Box::<str>::from(w.as_str()));
                        to_prefetch.push(w.clone());
                    }
                }
                _ => {
                    self.in_flight_words.remove(w.as_str());
                }
            }
        }
        (any_bad, to_prefetch)
    }

    pub(crate) fn clear_in_flight_words(&mut self, epoch: u64, words: &[String]) {
        if self.dict_epoch == epoch {
            for w in words {
                self.in_flight_words.remove(w.as_str());
            }
        }
    }
}

#[cfg(test)]
mod worker_state_tests {
    use super::*;

    #[test]
    fn spell_worker_machine_lifecycle_fallback_fault_and_disposal() {
        let mut m = SpellWorkerMachine::default();
        assert_eq!(m.state(), SpellWorkerState::Idle);
        assert!(!m.is_worker_active());
        assert!(!m.is_fallback());

        // Unavailable Worker enters Fallback cleanly without spawning.
        let mut no_worker = SpellWorkerMachine::default();
        assert_eq!(no_worker.step(SpellWorkerEvent::Start { supports_worker: false }), None);
        assert!(no_worker.is_fallback());
        assert_eq!(
            no_worker.step(SpellWorkerEvent::Dispose),
            Some(SpellWorkerEffect::RejectPendingUnavailable)
        );
        assert!(no_worker.is_disposed());

        // Normal start -> Ready -> Faulted -> Reset.
        assert_eq!(
            m.step(SpellWorkerEvent::Start { supports_worker: true }),
            Some(SpellWorkerEffect::SpawnWorker { worker_id: 1 })
        );
        assert!(m.is_worker_active());
        // Stale worker_id events are ignored.
        assert_eq!(m.step(SpellWorkerEvent::Ready { worker_id: 99, instance_gen: 7 }), None);
        assert_eq!(m.step(SpellWorkerEvent::InitFailed { worker_id: 99 }), None);
        assert_eq!(
            m.step(SpellWorkerEvent::Ready { worker_id: 1, instance_gen: 7 }),
            Some(SpellWorkerEffect::FlushQueued { instance_gen: 7 })
        );
        assert_eq!(m.ready_gen(), Some(7));

        // Live worker fault terminates worker and reports Trap for instance_gen 7.
        assert_eq!(
            m.step(SpellWorkerEvent::Faulted { worker_id: 1 }),
            Some(SpellWorkerEffect::TerminateAndTrap { worker_id: 1, instance_gen: 7 })
        );
        assert_eq!(m.state(), SpellWorkerState::Idle);

        // Respawn -> InitFailed transitions safely to main-thread Fallback.
        assert_eq!(
            m.step(SpellWorkerEvent::Start { supports_worker: true }),
            Some(SpellWorkerEffect::SpawnWorker { worker_id: 2 })
        );
        assert_eq!(
            m.step(SpellWorkerEvent::InitFailed { worker_id: 2 }),
            Some(SpellWorkerEffect::TerminateAndFallback { worker_id: 2 })
        );
        assert!(m.is_fallback());

        // Reset restores Idle; Dispose while Starting terminates deterministically.
        assert_eq!(m.step(SpellWorkerEvent::Reset), Some(SpellWorkerEffect::RejectPendingUnavailable));
        assert_eq!(m.state(), SpellWorkerState::Idle);
        assert_eq!(
            m.step(SpellWorkerEvent::Start { supports_worker: true }),
            Some(SpellWorkerEffect::SpawnWorker { worker_id: 3 })
        );
        assert_eq!(
            m.step(SpellWorkerEvent::Dispose),
            Some(SpellWorkerEffect::TerminateAndDispose { worker_id: 3 })
        );
        assert!(m.is_disposed());
        assert_eq!(m.step(SpellWorkerEvent::Start { supports_worker: true }), None);
    }

    #[test]
    fn rw01_spell_wire_codecs_roundtrip_and_reject_malformed_frames() {
        let load = encode_load_dict_payload("SET UTF-8\n", "1\nhello\n", &["rune".to_owned()]).unwrap();
        let req = encode_rw01_request(42, &load).unwrap();
        assert_eq!(&req[..4], &WIRE_MAGIC);
        assert_eq!(req[4], WIRE_VERSION);
        assert_eq!(req[5], WIRE_KIND_REQUEST);
        assert_eq!(u32::from_le_bytes(req[8..12].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(req[12..16].try_into().unwrap()) as usize, load.len());
        assert!(encode_rw01_request(0, &load).is_none());

        // Valid OK reply with dict_id = 3.
        let mut reply = Vec::new();
        reply.extend_from_slice(&WIRE_MAGIC);
        reply.push(WIRE_VERSION);
        reply.push(WIRE_KIND_REPLY_OK);
        reply.extend_from_slice(&0u16.to_le_bytes());
        reply.extend_from_slice(&42u32.to_le_bytes());
        reply.extend_from_slice(&4u32.to_le_bytes());
        reply.extend_from_slice(&3i32.to_le_bytes());
        let (kind, id, body) = decode_rw01_reply(&reply, 64).unwrap();
        assert_eq!((kind, id), (WIRE_KIND_REPLY_OK, 42));
        assert_eq!(decode_load_dict_reply(body), Some(3));

        // Reject bad magic, wrong kind, non-zero reserved, zero id, length mismatch, oversized.
        let mut bad = reply.clone();
        bad[0] = b'X';
        assert!(decode_rw01_reply(&bad, 64).is_none());
        let mut bad_kind = reply.clone();
        bad_kind[5] = WIRE_KIND_REQUEST;
        assert!(decode_rw01_reply(&bad_kind, 64).is_none());
        let mut bad_res = reply.clone();
        bad_res[6] = 1;
        assert!(decode_rw01_reply(&bad_res, 64).is_none());
        assert!(decode_rw01_reply(&reply, 2).is_none());

        // Check-words reply codec validates count and status domain.
        let mut cw = Vec::new();
        cw.extend_from_slice(&3u32.to_le_bytes());
        cw.extend_from_slice(&[WORD_CORRECT, WORD_MISSPELLED, WORD_SKIPPED]);
        assert_eq!(decode_check_words_reply(&cw, 3), Some(vec![WORD_CORRECT, WORD_MISSPELLED, WORD_SKIPPED]));
        assert!(decode_check_words_reply(&cw, 2).is_none());
        cw[4] = 9;
        assert!(decode_check_words_reply(&cw, 3).is_none());

        // Remaining request payload encoders and WorkerCache epoch invalidation / prefetch cap.
        assert_eq!(encode_free_dict_payload(2)[0], OP_FREE_DICT);
        assert_eq!(encode_check_words_payload(&[0], &["teh".to_owned()]).unwrap()[0], OP_CHECK_WORDS);
        assert_eq!(encode_suggest_payload(&[0], 5, "teh").unwrap()[0], OP_SUGGEST);
        assert_eq!(encode_add_word_payload(&[0], "rune").unwrap()[0], OP_ADD_WORD);

        let mut cache = WorkerCache::default();
        let epoch0 = cache.dict_epoch;
        let words = vec!["hello".to_owned(), "teh".to_owned()];
        let (any_bad, prefetch) = cache.apply_check_statuses(epoch0, &words, &[WORD_CORRECT, WORD_MISSPELLED]);
        assert!(any_bad);
        assert_eq!(prefetch, vec!["teh".to_owned()]);
        assert_eq!(cache.words.get("hello"), Some(&true));
        assert_eq!(cache.words.get("teh"), Some(&false));
        cache.insert_suggest_result("teh", vec!["the".to_owned()]);
        assert_eq!(cache.suggests.get("teh"), Some(&vec!["the".to_owned()]));
        // Stale epoch reply is ignored after invalidation.
        cache.invalidate();
        assert!(cache.words.is_empty() && cache.suggests.is_empty());
        let (stale_bad, stale_pf) = cache.apply_check_statuses(epoch0, &words, &[WORD_MISSPELLED, WORD_MISSPELLED]);
        assert!(!stale_bad && stale_pf.is_empty());
        cache.clear_in_flight_words(cache.dict_epoch, &words);
    }
}