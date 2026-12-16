//! Pure-Rust explicit state machines, binary/ABI validation, and `RW01` Web Worker wire codec
//! governing lazy browser `spell.wasm` loading and off-thread Hunspell execution.
//!
//! Keeping the module loader state machine, worker lifecycle state machine, `RW01` binary framing,
//! and bounded result caches in pure Rust lets native unit tests (`wasm_state_tests.rs`) exercise
//! every transition, stale attempt/worker guard, `pagehide`/BFCache lifecycle, fallback path,
//! disposal rejection, and wire boundary directly while `src/wasm_host.rs` and `src/bridge.rs`
//! drive the browser JS/WebAssembly APIs on `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

use rune_core::fx::{FxHashMap, FxHashSet};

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
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(crate) const ERR_REJECTED: u8 = 1;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(crate) const ERR_TRAPPED: u8 = 2;

/// Per-word status bytes returned by `OP_CHECK_WORDS`.
pub(crate) const WORD_MISSPELLED: u8 = 0;
pub(crate) const WORD_CORRECT: u8 = 1;
pub(crate) const WORD_SKIPPED: u8 = 2;

/// Maximum words sent in one `OP_CHECK_WORDS` batch (well under the Worker's 16,384-word cap).
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(crate) const MAX_WORDS_PER_BATCH: usize = 4_096;
/// Maximum total words tracked in flight concurrently across chunks before deferring the tail.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(crate) const MAX_IN_FLIGHT_WORDS: usize = 16_384;
/// Maximum words cached on the UI thread from off-thread `OP_CHECK_WORDS` replies.
pub(crate) const MAX_WORKER_WORD_CACHE: usize = 16_384;
/// Maximum suggestion lists cached on the UI thread from off-thread replies.
pub(crate) const MAX_WORKER_SUGGEST_CACHE: usize = 512;
/// Maximum misspelled words whose suggestions are computed inline during `OP_CHECK_WORDS`.
pub(crate) const MAX_INLINE_SUGGESTS_PER_BATCH: usize = 16;
/// Maximum transient check-batch retries per `dict_epoch` before settling without looping.
pub(crate) const MAX_BATCH_RETRIES: u8 = 2;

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
    Request,
    Loaded { attempt: u64, module: M },
    LoadFailed { attempt: u64 },
    SetUrl(String),
}

/// Side effect returned by [`ModuleMachine::step`] for the browser host to execute outside any
/// `RefCell` borrow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModuleEffect {
    StartFetch { attempt: u64, url: String },
    ModuleReady,
    ModuleFailed,
    ResetForNewUrl,
}

/// Pure-Rust explicit state machine owning the `spell.wasm` lifecycle, configured URL, and
/// monotonic attempt counter.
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
            url: DEFAULT_WEB_SPELL_URL.to_owned(),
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
    /// No worker is running; a cached `WebAssembly::Module` can spawn one on demand (including
    /// after a BFCache `pagehide` -> `pageshow` restore).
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
    Start { supports_worker: bool },
    Ready { worker_id: u64, instance_gen: u64 },
    InitFailed { worker_id: u64 },
    Faulted { worker_id: u64 },
    /// Browser fired `pagehide`: terminate the Worker and clear handles while returning to `Idle`
    /// so a BFCache `pageshow` restore cleanly re-spawns on demand.
    PageHide,
    Dispose,
    Reset,
}

/// Side effect returned by [`SpellWorkerMachine::step`] for `bridge.rs` to perform outside any
/// `RefCell` borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpellWorkerEffect {
    SpawnWorker { worker_id: u64 },
    FlushQueued { instance_gen: u64 },
    TerminateAndFallback { worker_id: u64 },
    TerminateAndTrap { worker_id: u64, instance_gen: u64 },
    TerminateForPageHide { worker_id: u64 },
    TerminateAndDispose { worker_id: u64 },
    RejectPendingUnavailable,
}

/// Pure-Rust explicit state machine governing the `spell.wasm` Web Worker lifecycle.
#[derive(Debug, Default)]
pub(crate) struct SpellWorkerMachine {
    state: SpellWorkerState,
    next_worker_id: u64,
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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
            SpellWorkerEvent::PageHide => match self.state {
                SpellWorkerState::Starting { worker_id } | SpellWorkerState::Ready { worker_id, .. } => {
                    self.state = SpellWorkerState::Idle;
                    Some(SpellWorkerEffect::TerminateForPageHide { worker_id })
                }
                SpellWorkerState::Idle | SpellWorkerState::Fallback | SpellWorkerState::Disposed => None,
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

/// Decoded `OP_CHECK_WORDS` reply: per-word statuses plus inline suggestions for misspelled words.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) struct CheckWordsReply {
    pub(crate) statuses: Vec<u8>,
    pub(crate) suggestions: Vec<(usize, Vec<String>)>,
}

/// Encodes an `RW01` host->worker request frame (`request_id` must be non-zero).
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) fn decode_load_dict_reply(payload: &[u8]) -> Option<i32> {
    if payload.len() != 4 {
        return None;
    }
    let id = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    (id >= 0).then_some(id)
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) fn encode_free_dict_payload(dict_id: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(OP_FREE_DICT);
    out.extend_from_slice(&dict_id.to_le_bytes());
    out
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) fn encode_check_words_payload(
    dict_ids: &[i32],
    words: &[String],
    max_per_dict_suggest: u32,
) -> Option<Vec<u8>> {
    let dc = u32::try_from(dict_ids.len()).ok()?;
    let wc = u32::try_from(words.len()).ok()?;
    let mut total = 1usize
        .checked_add(4)?
        .checked_add(dict_ids.len().checked_mul(4)?)?
        .checked_add(8)?;
    for w in words {
        total = total.checked_add(4)?.checked_add(w.len())?;
    }
    let mut out = Vec::with_capacity(total);
    out.push(OP_CHECK_WORDS);
    out.extend_from_slice(&dc.to_le_bytes());
    for &id in dict_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&max_per_dict_suggest.to_le_bytes());
    out.extend_from_slice(&wc.to_le_bytes());
    for w in words {
        let wlen = u32::try_from(w.len()).ok()?;
        out.extend_from_slice(&wlen.to_le_bytes());
        out.extend_from_slice(w.as_bytes());
    }
    Some(out)
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) fn decode_check_words_reply(payload: &[u8], expected_count: usize) -> Option<CheckWordsReply> {
    let statuses_end = 4usize.checked_add(expected_count)?;
    if payload.len() < statuses_end {
        return None;
    }
    let count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if count != expected_count {
        return None;
    }
    let statuses = &payload[4..statuses_end];
    if !statuses.iter().all(|&b| matches!(b, WORD_MISSPELLED | WORD_CORRECT | WORD_SKIPPED)) {
        return None;
    }
    if payload.len() == statuses_end {
        return Some(CheckWordsReply { statuses: statuses.to_vec(), suggestions: Vec::new() });
    }
    let mut off = statuses_end;
    if payload.len() - off < 4 {
        return None;
    }
    let sug_count = u32::from_le_bytes([payload[off], payload[off + 1], payload[off + 2], payload[off + 3]]) as usize;
    off += 4;
    if sug_count > MAX_INLINE_SUGGESTS_PER_BATCH {
        return None;
    }
    let mut suggestions = Vec::with_capacity(sug_count);
    for _ in 0..sug_count {
        if payload.len() - off < 8 {
            return None;
        }
        let idx = u32::from_le_bytes([payload[off], payload[off + 1], payload[off + 2], payload[off + 3]]) as usize;
        off += 4;
        let blen = u32::from_le_bytes([payload[off], payload[off + 1], payload[off + 2], payload[off + 3]]) as usize;
        off += 4;
        if idx >= expected_count || payload.len() - off < blen {
            return None;
        }
        let list = crate::wire::decode_suggestions(&payload[off..off + blen]).ok()?;
        off += blen;
        suggestions.push((idx, list));
    }
    if off != payload.len() {
        return None;
    }
    Some(CheckWordsReply { statuses: statuses.to_vec(), suggestions })
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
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
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) struct WorkerCache {
    pub(crate) dict_epoch: u64,
    /// `true` = accepted (correct), `false` = misspelled.
    pub(crate) words: FxHashMap<Box<str>, bool>,
    pub(crate) in_flight_words: FxHashSet<Box<str>>,
    pub(crate) suggests: FxHashMap<Box<str>, Vec<String>>,
    pub(crate) in_flight_suggests: FxHashSet<Box<str>>,
    /// True when a large document hit `MAX_IN_FLIGHT_WORDS` and still has deferred uncached words.
    pub(crate) has_deferred_words: bool,
    retries: u8,
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
impl WorkerCache {
    pub(crate) fn invalidate(&mut self) {
        self.dict_epoch = self.dict_epoch.wrapping_add(1);
        self.words.clear();
        self.in_flight_words.clear();
        self.suggests.clear();
        self.in_flight_suggests.clear();
        self.has_deferred_words = false;
        self.retries = 0;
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

    /// Applies a decoded `OP_CHECK_WORDS` reply (statuses + inline suggestions) and returns
    /// `(needs_recheck_wake, extra_words_to_prefetch)` where `needs_recheck_wake` is true if any
    /// word was misspelled OR deferred large-document words are waiting for the next wave.
    pub(crate) fn apply_check_reply(
        &mut self,
        epoch: u64,
        words: &[String],
        reply: CheckWordsReply,
    ) -> (bool, Vec<String>) {
        if self.dict_epoch != epoch {
            return (false, Vec::new());
        }
        for (idx, list) in reply.suggestions {
            if let Some(w) = words.get(idx) {
                self.insert_suggest_result(w, list);
            }
        }
        let mut any_bad = false;
        let mut to_prefetch = Vec::new();
        for (w, &status) in words.iter().zip(&reply.statuses) {
            match status {
                WORD_CORRECT => self.insert_word_result(w, true),
                WORD_MISSPELLED => {
                    self.insert_word_result(w, false);
                    any_bad = true;
                    if to_prefetch.len() < MAX_INLINE_SUGGESTS_PER_BATCH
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
        let wake_more = std::mem::take(&mut self.has_deferred_words);
        (any_bad || wake_more, to_prefetch)
    }

    /// Clears `words` from `in_flight_words` after a non-trap batch failure and returns `true`
    /// while bounded retries remain for this `dict_epoch` so the caller can invalidate provisional
    /// unmarked results and re-check cleanly.
    pub(crate) fn clear_failed_batch(&mut self, epoch: u64, words: &[String]) -> bool {
        if self.dict_epoch != epoch {
            return false;
        }
        for w in words {
            self.in_flight_words.remove(w.as_str());
        }
        if self.retries < MAX_BATCH_RETRIES {
            self.retries += 1;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
#[path = "wasm_state_tests.rs"]
mod tests;