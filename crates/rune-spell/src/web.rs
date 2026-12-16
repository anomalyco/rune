//! A page's spell checker. No browser lets a page ask its own checker, so on browser
//! `wasm32-unknown-unknown` the page lazily fetches `spell.wasm` (configurable via
//! [`super::set_web_spell_url`], default `"spell.wasm"`) alongside `spell/<tag>.aff` and
//! `spell/<tag>.dic` the first time a field checks text in a tag named via
//! [`super::set_web_dictionaries`]. Until both `spell.wasm` and a dictionary are ready, nothing is
//! marked; once they arrive, every waiting window is woken to check again. A word is misspelled
//! when every active loaded dictionary says so.

#![forbid(unsafe_code)]

use std::sync::{Arc, Weak};

/// Maximum guest traps per module lifecycle that evict trapped `Ready` dictionaries for a clean
/// reload before failing closed to `Dict::Failed`.
pub(crate) const MAX_TRAP_RELOADS: u8 = 2;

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
    trap_reloads: u8,
}

impl<T> Default for DictStore<T> {
    fn default() -> Self {
        Self {
            dicts: Vec::new(),
            trap_reloads: 0,
        }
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

    /// Handles a guest trap affecting `Ready` dictionaries matching `pred`.
    ///
    /// For up to [`MAX_TRAP_RELOADS`] traps per module lifecycle (when at least one ready
    /// dictionary matched), removes matching `Ready` slots so the next `prepare` performs a clean
    /// reload on a fresh guest instance; once the reload budget is exhausted, marks matching slots
    /// `Dict::Failed` so deterministic traps fail closed without looping.
    ///
    /// Returns `true` if matching slots were evicted for reload, `false` if failed closed or no
    /// slot matched.
    pub(crate) fn handle_trap(&mut self, pred: impl Fn(&T) -> bool) -> bool {
        let has_match = self
            .dicts
            .iter()
            .any(|(_, slot)| matches!(slot, Dict::Ready(val) if pred(val)));
        if !has_match {
            return false;
        }
        if self.trap_reloads < MAX_TRAP_RELOADS {
            self.trap_reloads += 1;
            self.dicts
                .retain(|(_, slot)| !matches!(slot, Dict::Ready(val) if pred(val)));
            true
        } else {
            for (_, slot) in &mut self.dicts {
                if let Dict::Ready(ref val) = *slot
                    && pred(val)
                {
                    *slot = Dict::Failed;
                }
            }
            false
        }
    }

    /// Evicts every dictionary whose tag does not match any entry in `keep`, returning evicted
    /// `Ready` values (so the caller can release guest handles outside borrows) and deduplicated
    /// waiters from any evicted `Loading`/`PendingModule` entries.
    pub(crate) fn evict_deselected(
        &mut self,
        keep: &[String],
    ) -> (Vec<T>, Vec<Weak<rune_core::live::Wake>>) {
        let mut evicted = Vec::new();
        let mut woken = Vec::new();
        let mut retained = Vec::with_capacity(self.dicts.len());
        for (tag, slot) in self.dicts.drain(..) {
            if keep.iter().any(|wanted| super::tags_match(&tag, wanted)) {
                retained.push((tag, slot));
            } else {
                match slot {
                    Dict::Ready(val) => evicted.push(val),
                    Dict::Loading(waiters) | Dict::PendingModule { waiters, .. } => {
                        extend_waiters_dedup(&mut woken, waiters);
                    }
                    Dict::Failed => {}
                }
            }
        }
        self.dicts = retained;
        (evicted, woken)
    }

    /// Clears all tracked dictionaries (e.g. after `set_web_spell_url` resets the module), resets
    /// the trap-reload budget, and returns deduplicated waiters from any in-flight entries so no
    /// window is left stranded.
    pub(crate) fn reset(&mut self) -> Vec<Weak<rune_core::live::Wake>> {
        self.trap_reloads = 0;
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

    /// All ready dictionaries regardless of active language selection (e.g. so `learn` updates
    /// every currently loaded guest dictionary consistently).
    pub(crate) fn all_ready(&self) -> Vec<&T> {
        self.dicts
            .iter()
            .filter_map(|(_, d)| match d {
                Dict::Ready(d) => Some(d),
                Dict::Loading(_) | Dict::PendingModule { .. } | Dict::Failed => None,
            })
            .collect()
    }
}

/// Outcome of checking one word against a single dictionary handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckOutcome {
    /// Dictionary accepted the word.
    Correct,
    /// Dictionary rejected the word (misspelled in this dictionary).
    Misspelled,
    /// Dictionary could not be consulted (e.g. unavailable handle or rejected input).
    Skipped,
    /// Guest instance trapped; abort checking immediately and fail open.
    Trapped(u64),
}

/// Checks `text` using `hunspell::misspelled_with` across `handles`, failing open when no active
/// dictionary could check a word (`checked_any == false`) or when a guest traps.
/// Returns `(misspelled_ranges, trapped_instance_gen)`.
pub(crate) fn misspelled_across<H: Copy>(
    handles: &[H],
    text: &str,
    mut check: impl FnMut(H, &str) -> CheckOutcome,
) -> (Vec<(usize, usize)>, Option<u64>) {
    if handles.is_empty() {
        return (Vec::new(), None);
    }
    let mut trapped = None;
    let found = crate::hunspell::misspelled_with(text, |word| {
        if trapped.is_some() {
            return true;
        }
        let mut checked_any = false;
        for &handle in handles {
            match check(handle, word) {
                CheckOutcome::Correct => return true,
                CheckOutcome::Misspelled => {
                    checked_any = true;
                }
                CheckOutcome::Skipped => {}
                CheckOutcome::Trapped(gen_id) => {
                    trapped = Some(gen_id);
                    return true;
                }
            }
        }
        // Fail open if no dictionary could actually check this word.
        !checked_any
    });
    if trapped.is_some() {
        return (Vec::new(), trapped);
    }
    (found, None)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
mod wasm {
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    use wasm_bindgen::prelude::wasm_bindgen;

    use crate::wasm_host::bridge;
    use crate::wasm_host::{self, DictHandle, GuestError};
    use crate::wasm_state::{MAX_IN_FLIGHT_WORDS, MAX_WORDS_PER_BATCH, WorkerCache};

    use super::{CheckOutcome, DictStore, PendingDict, extend_waiters_dedup, misspelled_across, push_waiter};

    const MAX_DICT_FILE_BYTES: u32 = 32 * 1024 * 1024;
    const FETCH_TIMEOUT_MS: u32 = 30_000;
    const MAX_LEARNED_WORDS: usize = 4096;
    const MAX_LEARNED_WORD_BYTES: usize = 256;

    #[wasm_bindgen(module = "/src/web.js")]
    extern "C" {
        #[wasm_bindgen(js_name = fetchBytes)]
        fn fetch_bytes(url: &str, max_bytes: f64, timeout_ms: u32) -> js_sys::Promise;
    }

    pub(crate) const OFF_THREAD: bool = false;

    #[derive(Default)]
    struct State {
        tags: Vec<String>,
        store: DictStore<DictHandle>,
        store_gen: u64,
        learned: Vec<String>,
        cache: WorkerCache,
        check_waiters: Vec<Weak<rune_core::live::Wake>>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::default();
    }

    pub(crate) fn set_tags(tags: Vec<String>) {
        STATE.with_borrow_mut(|s| { s.tags = tags; s.cache.invalidate(); });
        sync_active_languages();
    }
    pub(crate) fn set_spell_url(url: &str) { wasm_host::set_url(url); }
    pub(crate) fn sync_active_languages() { evict_deselected(&crate::languages()); }
    fn notify_waiters(waiters: &[Weak<rune_core::live::Wake>]) {
        for w in waiters.iter().filter_map(Weak::upgrade) { w.notify(); }
    }
    fn notify_check_waiters() {
        let waiters = STATE.with_borrow_mut(|s| { s.check_waiters.retain(|w| w.strong_count() > 0); s.check_waiters.clone() });
        notify_waiters(&waiters);
    }
    fn on_guest_trapped(gen_id: u64) {
        STATE.with_borrow_mut(|s| { s.cache.invalidate(); s.store.handle_trap(|h| h.instance_gen == gen_id); });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_check_waiters();
    }
    pub(crate) fn on_worker_trapped(gen_id: u64) { on_guest_trapped(gen_id); }

    /// Called by `bridge` synchronously on `pagehide` after the Worker is terminated and all
    /// pending requests are rejected, resetting ready handles so BFCache `pageshow` reloads cleanly.
    pub(crate) fn on_worker_page_hide() {
        let woken = STATE.with_borrow_mut(|s| {
            s.store_gen = s.store_gen.wrapping_add(1);
            s.cache.invalidate();
            s.store.reset()
        });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
        notify_check_waiters();
    }

    fn free_handle(handle: DictHandle) {
        if bridge::is_worker_active() {
            bridge::free_dict(handle);
        } else if let Err(GuestError::Trapped(gen_id)) = wasm_host::free_dict(handle) {
            on_guest_trapped(gen_id);
        }
    }

    fn evict_deselected(active: &[String]) {
        let (evicted, woken) = STATE.with_borrow_mut(|s| {
            let (evicted, woken) = s.store.evict_deselected(active);
            if !evicted.is_empty() {
                s.cache.invalidate();
            }
            (evicted, woken)
        });
        for handle in evicted {
            free_handle(handle);
        }
        notify_waiters(&woken);
    }

    fn load_fallback(tag: &str, payload: &PendingDict) -> Option<DictHandle> {
        let learned = STATE.with_borrow(|s| s.learned.clone());
        match bridge::load_dict_fallback(&payload.aff, &payload.dic, &learned) {
            Ok(handle) => Some(handle),
            Err(GuestError::Rejected) => {
                bridge::warn_dict_failed(tag, Some(&"invalid Hunspell dictionary or dictionary limit reached"));
                None
            }
            Err(GuestError::Trapped(gen_id)) => {
                on_guest_trapped(gen_id);
                bridge::warn_dict_failed(tag, Some(&"spell.wasm trapped while loading dictionary"));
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
            s.cache.invalidate();
            (s.store.finish(tag, handle), None)
        });
        if let Some(h) = stale {
            free_handle(h);
        }
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&waiting);
    }

    fn start_dict_load(tag: String, store_gen: u64, payload: PendingDict) {
        if bridge::can_use_worker() {
            let (learned, learned_len) = STATE.with_borrow(|s| (s.learned.clone(), s.learned.len()));
            let Some(encoded) = bridge::encode_load_dict(&payload.aff, &payload.dic, &learned) else {
                bridge::warn_dict_failed(&tag, Some(&"invalid Hunspell dictionary or dictionary limit reached"));
                finish_dict(&tag, store_gen, None);
                return;
            };
            bridge::load_dict_encoded(encoded, move |res| match res {
                Ok(handle) => {
                    // Replay any words learned while this dictionary was loading asynchronously
                    // onto the FIFO Worker port before publishing `handle` as ready.
                    let delta: Vec<String> = STATE.with_borrow(|s| {
                        s.learned.get(learned_len..).unwrap_or(&[]).to_vec()
                    });
                    for word in &delta {
                        bridge::add_word(&[handle], word);
                    }
                    finish_dict(&tag, store_gen, Some(handle));
                }
                Err(GuestError::Unavailable) if bridge::is_fallback() => {
                    let handle = load_fallback(&tag, &payload);
                    finish_dict(&tag, store_gen, handle);
                }
                Err(GuestError::Rejected) => {
                    bridge::warn_dict_failed(&tag, Some(&"invalid Hunspell dictionary or dictionary limit reached"));
                    finish_dict(&tag, store_gen, None);
                }
                Err(GuestError::Trapped(gen_id)) => {
                    on_guest_trapped(gen_id);
                    bridge::warn_dict_failed(&tag, Some(&"spell.wasm trapped while loading dictionary"));
                    finish_dict(&tag, store_gen, None);
                }
                Err(GuestError::Unavailable) => finish_dict(&tag, store_gen, None),
            });
            return;
        }
        let handle = load_fallback(&tag, &payload);
        finish_dict(&tag, store_gen, handle);
    }

    pub(crate) fn on_module_ready() {
        let (pending, store_gen) = STATE.with_borrow_mut(|s| (s.store.take_pending_for_module(), s.store_gen));
        if bridge::can_use_worker() {
            for (tag, payload) in pending {
                if STATE.with_borrow(|s| s.store_gen != store_gen) { break; }
                start_dict_load(tag, store_gen, payload);
            }
            return;
        }
        let mut woken = Vec::new();
        for (tag, payload) in pending {
            if STATE.with_borrow(|s| s.store_gen != store_gen) { break; }
            let handle = load_fallback(&tag, &payload);
            let (waiters, stale) = STATE.with_borrow_mut(|s| {
                if s.store_gen == store_gen && s.store.is_in_flight(&tag) {
                    s.cache.invalidate();
                    (s.store.finish(&tag, handle), None)
                } else { (Vec::new(), handle) }
            });
            if let Some(h) = stale { free_handle(h); }
            extend_waiters_dedup(&mut woken, waiters);
        }
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    pub(crate) fn on_module_failed() {
        let woken = STATE.with_borrow_mut(|s| { s.cache.invalidate(); s.store.fail_all_pending() });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    pub(crate) fn on_module_reset() {
        let woken = STATE.with_borrow_mut(|s| { s.store_gen = s.store_gen.wrapping_add(1); s.cache.invalidate(); s.store.reset() });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
        notify_waiters(&woken);
    }

    pub(crate) fn prepare(wake: Option<&Arc<rune_core::live::Wake>>) -> bool {
        let tags = crate::languages();
        evict_deselected(&tags);
        if tags.is_empty() || wasm_host::is_failed() {
            return true;
        }
        let wasm_ready = wasm_host::ensure_requested();
        let (dicts_ready, to_load, store_gen) = STATE.with_borrow_mut(|s| {
            if let Some(w) = wake {
                push_waiter(&mut s.check_waiters, w);
            }
            let (ready, to_load) = s.store.prepare(&tags, wake);
            (ready, to_load, s.store_gen)
        });
        for tag in to_load {
            load(tag, store_gen);
        }
        wasm_ready && dicts_ready
    }

    fn load(tag: String, store_gen: u64) {
        let aff = fetch_bytes(&["spell/", tag.as_str(), ".aff"].concat(), f64::from(MAX_DICT_FILE_BYTES), FETCH_TIMEOUT_MS);
        let dic = fetch_bytes(&["spell/", tag.as_str(), ".dic"].concat(), f64::from(MAX_DICT_FILE_BYTES), FETCH_TIMEOUT_MS);
        rune_core::web_promise::spawn_local(async move {
            let bytes = |v: Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>| v.ok().map(|b| js_sys::Uint8Array::new(&b).to_vec());
            let (aff, dic) = (bytes(rune_core::web_promise::JsFuture::from(aff).await), bytes(rune_core::web_promise::JsFuture::from(dic).await));
            if STATE.with_borrow(|s| s.store_gen != store_gen) { return; }
            let decoded = match (aff, dic) {
                (Some(aff), Some(dic)) => crate::hunspell::decode_pair(&aff, &dic)
                    .map(|(aff, dic)| PendingDict { aff, dic })
                    .or_else(|| { bridge::warn_dict_failed(&tag, Some(&"unsupported encoding or invalid UTF-8")); None }),
                _ => { bridge::warn_dict_failed(&tag, None); None }
            };
            let Some(payload) = decoded else { finish_dict(&tag, store_gen, None); return; };
            if wasm_host::is_failed() { finish_dict(&tag, store_gen, None); return; }
            if !wasm_host::is_ready() {
                STATE.with_borrow_mut(|s| { if s.store_gen == store_gen { s.store.park_for_module(&tag, payload); } });
                return;
            }
            start_dict_load(tag, store_gen, payload);
        });
    }

    fn active_handles() -> Vec<DictHandle> {
        let active = crate::languages();
        STATE.with_borrow(|s| s.store.active_ready(&active).into_iter().copied().collect())
    }

    fn dispatch_suggest_async(handles: &[DictHandle], word: String, dict_epoch: u64) {
        let per_dict_limit = (crate::MAX_SUGGESTIONS * 2 + 2) as u32;
        let key = word.clone();
        bridge::suggest(handles, &word, per_dict_limit, move |res| match res {
            Ok(list) => {
                if STATE.with_borrow_mut(|s| {
                    (s.cache.dict_epoch == dict_epoch).then(|| s.cache.insert_suggest_result(&key, list)).is_some()
                }) {
                    notify_check_waiters();
                }
            }
            Err(GuestError::Trapped(gen_id)) => on_guest_trapped(gen_id),
            Err(_) => STATE.with_borrow_mut(|s| {
                if s.cache.dict_epoch == dict_epoch {
                    s.cache.in_flight_suggests.remove(key.as_str());
                }
            }),
        });
    }

    pub(crate) fn misspelled(text: &str) -> Vec<(usize, usize)> {
        let handles = active_handles();
        if handles.is_empty() {
            return Vec::new();
        }
        if bridge::is_worker_active() {
            let mut to_check: Vec<String> = Vec::new();
            let (found, dict_epoch) = STATE.with_borrow_mut(|s| {
                let mut hit_budget = false;
                let found = crate::hunspell::misspelled_with(text, |word| {
                    if let Some(&correct) = s.cache.words.get(word) {
                        return correct;
                    }
                    if !s.cache.in_flight_words.contains(word) {
                        if s.cache.in_flight_words.len() < MAX_IN_FLIGHT_WORDS {
                            s.cache.in_flight_words.insert(Box::<str>::from(word));
                            to_check.push(word.to_owned());
                        } else {
                            hit_budget = true;
                        }
                    }
                    true
                });
                if hit_budget {
                    s.cache.has_deferred_words = true;
                }
                (found, s.cache.dict_epoch)
            });
            let per_dict_limit = (crate::MAX_SUGGESTIONS * 2 + 2) as u32;
            for chunk in to_check.chunks(MAX_WORDS_PER_BATCH) {
                let batch = chunk.to_vec();
                let prefetch_handles = handles.clone();
                bridge::check_words(&handles, chunk, per_dict_limit, move |res| match res {
                    Ok(reply) => {
                        let (needs_wake, prefetch) = STATE.with_borrow_mut(|s| {
                            s.cache.apply_check_reply(dict_epoch, &batch, reply)
                        });
                        for w in prefetch {
                            dispatch_suggest_async(&prefetch_handles, w, dict_epoch);
                        }
                        if needs_wake {
                            crate::GENERATION.fetch_add(1, Ordering::AcqRel);
                            notify_check_waiters();
                        }
                    }
                    Err(GuestError::Trapped(gen_id)) => on_guest_trapped(gen_id),
                    Err(_) => {
                        let should_retry = STATE.with_borrow_mut(|s| {
                            s.cache.clear_failed_batch(dict_epoch, &batch)
                        });
                        if should_retry || bridge::is_fallback() {
                            crate::GENERATION.fetch_add(1, Ordering::AcqRel);
                            notify_check_waiters();
                        }
                    }
                });
            }
            return found;
        }
        let (found, trapped) = misspelled_across(&handles, text, |h, w| match wasm_host::check_word(h, w) {
            Ok(true) => CheckOutcome::Correct,
            Ok(false) => CheckOutcome::Misspelled,
            Err(GuestError::Trapped(g)) => CheckOutcome::Trapped(g),
            Err(GuestError::Rejected | GuestError::Unavailable) => CheckOutcome::Skipped,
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
        if bridge::is_worker_active() {
            let (cached, epoch) = STATE.with_borrow_mut(|s| {
                if let Some(found) = s.cache.suggests.get(word) {
                    return (Some(found.clone()), None);
                }
                let epoch = s.cache.in_flight_suggests.insert(Box::<str>::from(word)).then_some(s.cache.dict_epoch);
                (None, epoch)
            });
            if let Some(found) = cached {
                return found;
            }
            // Newly misspelled words already receive inline suggestions from `OP_CHECK_WORDS`;
            // rare misses (e.g. >16th misspelled word in one batch) trigger an off-thread refresh.
            if let Some(epoch) = epoch {
                dispatch_suggest_async(&handles, word.to_owned(), epoch);
            }
            return Vec::new();
        }
        let per_dict_limit = (crate::MAX_SUGGESTIONS * 2 + 2) as u32;
        match bridge::suggest_fallback(&handles, word, per_dict_limit) {
            Ok(out) => out,
            Err(gen_id) => {
                on_guest_trapped(gen_id);
                Vec::new()
            }
        }
    }

    pub(crate) fn learn(word: &str) {
        let word = word.trim();
        if word.is_empty() || word.len() > MAX_LEARNED_WORD_BYTES {
            return;
        }
        let handles: Vec<DictHandle> = STATE.with_borrow_mut(|s| {
            if s.learned.len() < MAX_LEARNED_WORDS && !s.learned.iter().any(|w| w == word) {
                s.learned.push(word.to_owned());
            }
            s.cache.invalidate();
            s.store.all_ready().into_iter().copied().collect()
        });
        if bridge::is_worker_active() {
            bridge::add_word(&handles, word);
            return;
        }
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

    pub(crate) fn preferred() -> Vec<String> { bridge::browser_preferred_languages() }
    pub(crate) fn english_name(tag: &str) -> String { tag.to_owned() }
    pub(crate) fn name_in(_: &str, _: &str) -> Option<String> { None }
    pub(crate) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool { false }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(super) use wasm::{
    OFF_THREAD, available, english_name, learn, misspelled, name_in, on_module_failed,
    on_module_ready, on_module_reset, on_worker_page_hide, on_worker_trapped, preferred, prepare,
    set_spell_url, set_tags, sort_in, suggest, sync_active_languages,
};