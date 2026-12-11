//! A page's spell checker. No browser lets a page ask its own checker, so on browser
//! `wasm32-unknown-unknown` the page lazily fetches `spell.wasm` (configurable via
//! [`super::set_web_spell_url`], default `"spell.wasm"`) alongside `spell/<tag>.aff` and
//! `spell/<tag>.dic` the first time a field checks text in a tag named via
//! [`super::set_web_dictionaries`]. Until both `spell.wasm` and a dictionary are ready, nothing is
//! marked; once they arrive, every waiting window is woken to check again. A word is misspelled
//! when every active loaded dictionary says so.

#![forbid(unsafe_code)]

use std::sync::{Arc, Weak};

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

/// Decoded Hunspell `.aff`/`.dic` strings parked while waiting for `spell.wasm` to finish
/// streaming compilation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PendingDict {
    pub(crate) aff: String,
    pub(crate) dic: String,
}

/// Per-dictionary fetch/load state. Waiters live inside the `Loading` and `PendingModule`
/// variants of each dictionary they depend on so one dictionary finishing never drains waiters
/// still waiting on another.
pub(crate) enum Dict<T> {
    Loading(Vec<Weak<rune_core::live::Wake>>),
    PendingModule {
        payload: PendingDict,
        waiters: Vec<Weak<rune_core::live::Wake>>,
    },
    Ready(T),
    Failed,
}

/// Pure dictionary registry and per-dictionary waiter table shared by the wasm32 backend and
/// native unit tests.
pub(crate) struct DictStore<T> {
    dicts: Vec<(Box<str>, Dict<T>)>,
}

impl<T> Default for DictStore<T> {
    fn default() -> Self {
        Self { dicts: Vec::new() }
    }
}

fn push_waiter(waiters: &mut Vec<Weak<rune_core::live::Wake>>, wake: &Arc<rune_core::live::Wake>) {
    let mut seen = false;
    waiters.retain(|w| match w.upgrade() {
        Some(existing) => {
            if Arc::ptr_eq(&existing, wake) {
                seen = true;
            }
            true
        }
        None => false,
    });
    if !seen {
        waiters.push(Arc::downgrade(wake));
    }
}

fn extend_waiters_dedup(
    out: &mut Vec<Weak<rune_core::live::Wake>>,
    incoming: Vec<Weak<rune_core::live::Wake>>,
) {
    for w in incoming {
        if let Some(arc) = w.upgrade() {
            push_waiter(out, &arc);
        }
    }
}

impl<T> DictStore<T> {
    /// Ensures every tag in `tags` is tracked, registering `wake` on each dictionary still
    /// loading or awaiting `spell.wasm`. Returns `(all_ready, newly_started_tags)`.
    pub(crate) fn prepare(
        &mut self,
        tags: &[String],
        wake: Option<&Arc<rune_core::live::Wake>>,
    ) -> (bool, Vec<String>) {
        let mut ready = true;
        let mut to_load = Vec::new();
        for tag in tags {
            match self
                .dicts
                .iter_mut()
                .find(|(t, _)| super::tags_match(t, tag))
            {
                Some((_, Dict::Loading(waiters) | Dict::PendingModule { waiters, .. })) => {
                    if let Some(w) = wake {
                        push_waiter(waiters, w);
                    }
                    ready = false;
                }
                Some((_, Dict::Ready(_) | Dict::Failed)) => {}
                None => {
                    let mut waiters = Vec::new();
                    if let Some(w) = wake {
                        waiters.push(Arc::downgrade(w));
                    }
                    self.dicts
                        .push((Box::<str>::from(tag.as_str()), Dict::Loading(waiters)));
                    to_load.push(tag.clone());
                    ready = false;
                }
            }
        }
        (ready, to_load)
    }

    /// Parks a decoded `.aff`/`.dic` pair on a `Loading` dictionary slot while `spell.wasm` is
    /// still compiling, keeping every registered waiter intact.
    pub(crate) fn park_for_module(&mut self, tag: &str, payload: PendingDict) -> bool {
        let Some((_, slot)) = self
            .dicts
            .iter_mut()
            .find(|(t, _)| super::tags_match(t, tag))
        else {
            return false;
        };
        if !matches!(slot, Dict::Loading(_)) {
            return false;
        }
        let Dict::Loading(waiters) = std::mem::replace(slot, Dict::Failed) else {
            unreachable!();
        };
        *slot = Dict::PendingModule { payload, waiters };
        true
    }

    /// Moves every `PendingModule` slot back to `Loading` (preserving its waiters) and returns
    /// their decoded `(tag, payload)` pairs to load into the now-ready `spell.wasm` guest.
    pub(crate) fn take_pending_for_module(&mut self) -> Vec<(String, PendingDict)> {
        let mut pending = Vec::new();
        for (tag, slot) in &mut self.dicts {
            if matches!(slot, Dict::PendingModule { .. }) {
                let Dict::PendingModule { payload, waiters } =
                    std::mem::replace(slot, Dict::Failed)
                else {
                    unreachable!();
                };
                *slot = Dict::Loading(waiters);
                pending.push((tag.to_string(), payload));
            }
        }
        pending
    }

    /// Whether `tag` is currently in flight (`Loading` or `PendingModule`).
    pub(crate) fn is_in_flight(&self, tag: &str) -> bool {
        self.dicts
            .iter()
            .find(|(t, _)| super::tags_match(t, tag))
            .is_some_and(|(_, slot)| matches!(slot, Dict::Loading(_) | Dict::PendingModule { .. }))
    }

    /// Completes a `Loading` or `PendingModule` slot for `tag` with `Some(dict)` (`Ready`) or
    /// `None` (`Failed`), returning ONLY the waiters registered for `tag` while leaving every
    /// other loading dictionary's waiters intact. Already-settled slots are left untouched.
    pub(crate) fn finish(
        &mut self,
        tag: &str,
        result: Option<T>,
    ) -> Vec<Weak<rune_core::live::Wake>> {
        let Some((_, slot)) = self
            .dicts
            .iter_mut()
            .find(|(t, _)| super::tags_match(t, tag))
        else {
            return Vec::new();
        };
        if !matches!(slot, Dict::Loading(_) | Dict::PendingModule { .. }) {
            return Vec::new();
        }
        let next = match result {
            Some(dict) => Dict::Ready(dict),
            None => Dict::Failed,
        };
        match std::mem::replace(slot, next) {
            Dict::Loading(waiters) | Dict::PendingModule { waiters, .. } => waiters,
            Dict::Ready(_) | Dict::Failed => Vec::new(),
        }
    }

    /// Transitions every `Loading` and `PendingModule` dictionary to `Failed` (dropping any
    /// parked `.aff`/`.dic` strings immediately) and returns their deduplicated waiters.
    pub(crate) fn fail_all_pending(&mut self) -> Vec<Weak<rune_core::live::Wake>> {
        let mut woken = Vec::new();
        for (_, slot) in &mut self.dicts {
            if matches!(slot, Dict::Loading(_) | Dict::PendingModule { .. }) {
                match std::mem::replace(slot, Dict::Failed) {
                    Dict::Loading(waiters) | Dict::PendingModule { waiters, .. } => {
                        extend_waiters_dedup(&mut woken, waiters);
                    }
                    Dict::Ready(_) | Dict::Failed => {}
                }
            }
        }
        woken
    }

    /// Marks every `Ready` dictionary matching `pred` as `Failed` (used to invalidate handles
    /// belonging to a trapped guest instance without looping over network fetches).
    pub(crate) fn fail_matching(&mut self, pred: impl Fn(&T) -> bool) {
        for (_, slot) in &mut self.dicts {
            if let Dict::Ready(ref val) = *slot
                && pred(val)
            {
                *slot = Dict::Failed;
            }
        }
    }

    /// Clears all tracked dictionaries (e.g. after `set_web_spell_url` resets the module) and
    /// returns deduplicated waiters from any in-flight entries so no window is left stranded.
    pub(crate) fn reset(&mut self) -> Vec<Weak<rune_core::live::Wake>> {
        let mut woken = Vec::new();
        for (_, slot) in self.dicts.drain(..) {
            match slot {
                Dict::Loading(waiters) | Dict::PendingModule { waiters, .. } => {
                    extend_waiters_dedup(&mut woken, waiters);
                }
                Dict::Ready(_) | Dict::Failed => {}
            }
        }
        woken
    }

    /// Ready dictionaries matching `active`.
    pub(crate) fn active_ready(&self, active: &[String]) -> Vec<&T> {
        super::active_dicts(&self.dicts, active)
            .into_iter()
            .filter_map(|d| match d {
                Dict::Ready(d) => Some(d),
                Dict::Loading(_) | Dict::PendingModule { .. } | Dict::Failed => None,
            })
            .collect()
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
mod wasm {
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    use wasm_bindgen::prelude::wasm_bindgen;

    use crate::wasm_host::{self, DictHandle, GuestError};

    use super::{DictStore, PendingDict, extend_waiters_dedup};

    /// Maximum byte size accepted for a single web `.aff` or `.dic` file (matching Linux).
    const MAX_DICT_FILE_BYTES: u32 = 32 * 1024 * 1024;
    /// Timeout for fetching a web Hunspell dictionary file (milliseconds).
    const FETCH_TIMEOUT_MS: u32 = 30_000;
    /// Maximum number of in-memory learned words retained for the session (matching Linux).
    const MAX_LEARNED_WORDS: usize = 4096;
    /// Maximum byte length of a single learned word (matching Linux).
    const MAX_LEARNED_WORD_BYTES: usize = 256;

    #[wasm_bindgen(module = "/src/web.js")]
    extern "C" {
        /// Resolves to the `Uint8Array` body of `url`, relative to the page, bounded to
        /// `max_bytes` and aborted after `timeout_ms` ms.
        #[wasm_bindgen(js_name = fetchBytes)]
        fn fetch_bytes(url: &str, max_bytes: f64, timeout_ms: u32) -> js_sys::Promise;
    }

    pub(crate) const OFF_THREAD: bool = false;

    #[derive(Default)]
    struct State {
        /// The tags the page has dictionaries for.
        tags: Vec<String>,
        store: DictStore<DictHandle>,
        store_gen: u64,
        learned: Vec<String>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::default();
    }

    pub(crate) fn set_tags(tags: Vec<String>) {
        STATE.with_borrow_mut(|s| s.tags = tags);
    }

    pub(crate) fn set_spell_url(url: &str) {
        wasm_host::set_url(url);
    }

    fn notify_waiters(waiters: &[Weak<rune_core::live::Wake>]) {
        for w in waiters.iter().filter_map(Weak::upgrade) {
            w.notify();
        }
    }

    fn on_guest_trapped(gen_id: u64) {
        STATE.with_borrow_mut(|s| {
            s.store.fail_matching(|h| h.instance_gen == gen_id);
        });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn load_into_guest(tag: &str, payload: &PendingDict) -> Option<DictHandle> {
        match wasm_host::load_dict(&payload.aff, &payload.dic) {
            Ok(handle) => {
                let learned = STATE.with_borrow(|s| s.learned.clone());
                for word in &learned {
                    if let Err(GuestError::Trapped(gen_id)) = wasm_host::add_word(handle, word) {
                        on_guest_trapped(gen_id);
                        return None;
                    }
                }
                Some(handle)
            }
            Err(GuestError::Rejected) => {
                warn_failed(
                    tag,
                    Some(&"invalid Hunspell dictionary or dictionary limit reached"),
                );
                None
            }
            Err(GuestError::Trapped(gen_id)) => {
                on_guest_trapped(gen_id);
                warn_failed(tag, Some(&"spell.wasm trapped while loading dictionary"));
                None
            }
            Err(GuestError::Unavailable) => None,
        }
    }

    fn finish_dict(tag: &str, store_gen: u64, handle: Option<DictHandle>) {
        let (waiting, stale) = STATE.with_borrow_mut(|s| {
            if s.store_gen != store_gen || !s.store.is_in_flight(tag) {
                return (Vec::new(), handle);
            }
            (s.store.finish(tag, handle), None)
        });
        if let Some(h) = stale {
            wasm_host::free_dict(h);
        }
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&waiting);
    }

    /// Called by `wasm_host` when `spell.wasm` finishes compiling and passes validation.
    pub(crate) fn on_module_ready() {
        let (pending, store_gen) =
            STATE.with_borrow_mut(|s| (s.store.take_pending_for_module(), s.store_gen));
        let mut woken = Vec::new();
        for (tag, payload) in pending {
            if STATE.with_borrow(|s| s.store_gen != store_gen) {
                break;
            }
            let handle = load_into_guest(&tag, &payload);
            let (waiters, stale) = STATE.with_borrow_mut(|s| {
                if s.store_gen == store_gen && s.store.is_in_flight(&tag) {
                    (s.store.finish(&tag, handle), None)
                } else {
                    (Vec::new(), handle)
                }
            });
            if let Some(h) = stale {
                wasm_host::free_dict(h);
            }
            extend_waiters_dedup(&mut woken, waiters);
        }
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    /// Called by `wasm_host` when `spell.wasm` fails to fetch, compile, or validate.
    pub(crate) fn on_module_failed() {
        let woken = STATE.with_borrow_mut(|s| s.store.fail_all_pending());
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    /// Called by `wasm_host` when `set_web_spell_url` resets a ready or failed module.
    pub(crate) fn on_module_reset() {
        let woken = STATE.with_borrow_mut(|s| {
            s.store_gen = s.store_gen.wrapping_add(1);
            s.store.reset()
        });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    /// Whether `spell.wasm` and every active dictionary are settled; any missing piece is fetched
    /// lazily in parallel, and `wake` is notified once it arrives.
    pub(crate) fn prepare(wake: Option<&Arc<rune_core::live::Wake>>) -> bool {
        let tags = crate::languages();
        if tags.is_empty() || wasm_host::is_failed() {
            return true;
        }
        let wasm_ready = wasm_host::ensure_requested();
        let (dicts_ready, to_load, store_gen) = STATE.with_borrow_mut(|s| {
            let (ready, to_load) = s.store.prepare(&tags, wake);
            (ready, to_load, s.store_gen)
        });
        for tag in to_load {
            load(tag, store_gen);
        }
        wasm_ready && dicts_ready
    }

    /// Fetches `tag`'s `.aff`/`.dic` pair; loads into `spell.wasm` once ready (or parks until
    /// `spell.wasm` finishes compiling), then wakes windows waiting on `tag`.
    fn load(tag: String, store_gen: u64) {
        // Exact-size joins: no `format!` machinery for a fixed three-part path.
        let aff = fetch_bytes(
            &["spell/", tag.as_str(), ".aff"].concat(),
            f64::from(MAX_DICT_FILE_BYTES),
            FETCH_TIMEOUT_MS,
        );
        let dic = fetch_bytes(
            &["spell/", tag.as_str(), ".dic"].concat(),
            f64::from(MAX_DICT_FILE_BYTES),
            FETCH_TIMEOUT_MS,
        );
        wasm_bindgen_futures::spawn_local(async move {
            let bytes = |v: Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>| {
                v.ok().map(|b| js_sys::Uint8Array::new(&b).to_vec())
            };
            let aff = bytes(wasm_bindgen_futures::JsFuture::from(aff).await);
            let dic = bytes(wasm_bindgen_futures::JsFuture::from(dic).await);
            if STATE.with_borrow(|s| s.store_gen != store_gen) {
                return;
            }
            let decoded = match (aff, dic) {
                (Some(aff), Some(dic)) => match crate::hunspell::decode_pair(&aff, &dic) {
                    Some((aff, dic)) => Some(PendingDict { aff, dic }),
                    None => {
                        warn_failed(&tag, Some(&"unsupported encoding or invalid UTF-8"));
                        None
                    }
                },
                _ => {
                    warn_failed(&tag, None);
                    None
                }
            };
            let Some(payload) = decoded else {
                finish_dict(&tag, store_gen, None);
                return;
            };
            if wasm_host::is_failed() {
                finish_dict(&tag, store_gen, None);
                return;
            }
            if !wasm_host::is_ready() {
                STATE.with_borrow_mut(|s| {
                    if s.store_gen == store_gen {
                        s.store.park_for_module(&tag, payload);
                    }
                });
                return;
            }
            let handle = load_into_guest(&tag, &payload);
            finish_dict(&tag, store_gen, handle);
        });
    }

    /// Warns that `tag`'s dictionary didn't parse (`error`) or didn't load; outlined, as the
    /// formatting only runs on the failure path.
    #[cold]
    #[inline(never)]
    fn warn_failed(tag: &str, error: Option<&dyn std::fmt::Display>) {
        let message = match error {
            Some(e) => format!("rune: the {tag} dictionary didn't parse: {e}"),
            None => format!("rune: the {tag} dictionary didn't load"),
        };
        web_sys::console::warn_1(&message.into());
    }

    /// Snapshot of ready guest handles for the currently active languages.
    fn active_handles() -> Vec<DictHandle> {
        let active = crate::languages();
        STATE.with_borrow(|s| s.store.active_ready(&active).into_iter().copied().collect())
    }

    pub(crate) fn misspelled(text: &str) -> Vec<(usize, usize)> {
        let handles = active_handles();
        if handles.is_empty() {
            return Vec::new();
        }
        let mut trapped = None;
        let found = crate::hunspell::misspelled_with(text, |word| {
            if trapped.is_some() {
                return true;
            }
            for &handle in &handles {
                match wasm_host::check_word(handle, word) {
                    Ok(true) => return true,
                    Ok(false) => {}
                    Err(GuestError::Trapped(gen_id)) => {
                        trapped = Some(gen_id);
                        return true;
                    }
                    Err(GuestError::Rejected | GuestError::Unavailable) => {}
                }
            }
            false
        });
        if let Some(gen_id) = trapped {
            on_guest_trapped(gen_id);
            return Vec::new();
        }
        found
    }

    pub(crate) fn suggest(word: &str) -> Vec<String> {
        let handles = active_handles();
        if handles.is_empty() {
            return Vec::new();
        }
        let per_dict_limit = (crate::MAX_SUGGESTIONS * 2 + 2) as u32;
        let mut out = Vec::new();
        for handle in handles {
            match wasm_host::suggest(handle, word, per_dict_limit) {
                Ok(found) => {
                    for s in found {
                        if !out.contains(&s) {
                            out.push(s);
                        }
                    }
                }
                Err(GuestError::Trapped(gen_id)) => {
                    on_guest_trapped(gen_id);
                    return Vec::new();
                }
                Err(GuestError::Rejected | GuestError::Unavailable) => {}
            }
        }
        out
    }

    pub(crate) fn learn(word: &str) {
        let word = word.trim();
        if word.is_empty() || word.len() > MAX_LEARNED_WORD_BYTES {
            return;
        }
        let active = crate::languages();
        let handles: Vec<DictHandle> = STATE.with_borrow_mut(|s| {
            if s.learned.len() < MAX_LEARNED_WORDS && !s.learned.iter().any(|w| w == word) {
                s.learned.push(word.to_owned());
            }
            s.store.active_ready(&active).into_iter().copied().collect()
        });
        for handle in handles {
            if let Err(GuestError::Trapped(gen_id)) = wasm_host::add_word(handle, word) {
                on_guest_trapped(gen_id);
                break;
            }
        }
    }

    pub(crate) fn available() -> Vec<String> {
        STATE.with_borrow(|s| s.tags.clone())
    }

    /// The browser's preferred languages (`navigator.languages`).
    pub(crate) fn preferred() -> Vec<String> {
        let navigator = js_sys::Reflect::get(&js_sys::global(), &"navigator".into()).ok();
        let languages = navigator.and_then(|n| js_sys::Reflect::get(&n, &"languages".into()).ok());
        languages
            .filter(js_sys::Array::is_array)
            .map(|l| {
                js_sys::Array::from(&l)
                    .iter()
                    .filter_map(|v| v.as_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn english_name(tag: &str) -> String {
        tag.to_owned()
    }
    pub(crate) fn name_in(_: &str, _: &str) -> Option<String> {
        None
    }
    pub(crate) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool {
        false
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(super) use wasm::{
    OFF_THREAD, available, english_name, learn, misspelled, name_in, on_module_failed,
    on_module_ready, on_module_reset, preferred, prepare, set_spell_url, set_tags, sort_in,
    suggest,
};
