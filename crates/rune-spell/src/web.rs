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

    use crate::wasm_host::{self, DictHandle, GuestError};

    use super::{CheckOutcome, DictStore, PendingDict, extend_waiters_dedup, misspelled_across};

    /// Maximum byte size accepted for a single raw web `.aff` or `.dic` file (matching Linux).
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
        sync_active_languages();
    }

    pub(crate) fn set_spell_url(url: &str) {
        wasm_host::set_url(url);
    }

    /// Evicts deselected dictionaries (freeing their guest slots so switching across `> 16`
    /// languages never exhausts `MAX_DICTS`).
    pub(crate) fn sync_active_languages() {
        let active = crate::languages();
        evict_deselected(&active);
    }

    fn notify_waiters(waiters: &[Weak<rune_core::live::Wake>]) {
        for w in waiters.iter().filter_map(Weak::upgrade) {
            w.notify();
        }
    }

    fn on_guest_trapped(gen_id: u64) {
        STATE.with_borrow_mut(|s| {
            s.store.handle_trap(|h| h.instance_gen == gen_id);
        });
        crate::GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn free_handle(handle: DictHandle) {
        if let Err(GuestError::Trapped(gen_id)) = wasm_host::free_dict(handle) {
            on_guest_trapped(gen_id);
        }
    }

    fn evict_deselected(active: &[String]) {
        let (evicted, woken) = STATE.with_borrow_mut(|s| s.store.evict_deselected(active));
        for handle in evicted {
            free_handle(handle);
        }
        notify_waiters(&woken);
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
            free_handle(h);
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
                free_handle(h);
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
        evict_deselected(&tags);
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
        let (found, trapped) = misspelled_across(&handles, text, |handle, word| {
            match wasm_host::check_word(handle, word) {
                Ok(true) => CheckOutcome::Correct,
                Ok(false) => CheckOutcome::Misspelled,
                Err(GuestError::Trapped(gen_id)) => CheckOutcome::Trapped(gen_id),
                Err(GuestError::Rejected | GuestError::Unavailable) => CheckOutcome::Skipped,
            }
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
        let handles: Vec<DictHandle> = STATE.with_borrow_mut(|s| {
            if s.learned.len() < MAX_LEARNED_WORDS && !s.learned.iter().any(|w| w == word) {
                s.learned.push(word.to_owned());
            }
            s.store.all_ready().into_iter().copied().collect()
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
    suggest, sync_active_languages,
};
