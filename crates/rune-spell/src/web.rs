//! A page's spell checker. No browser lets a page ask its own checker, so the page checks with
//! Hunspell dictionaries (spellbook, in the module) it fetches the first time a field asks:
//! `spell/<tag>.aff` and `spell/<tag>.dic` beside the page, for the tags the app named
//! ([`super::set_web_dictionaries`]). Until a dictionary is in, nothing is marked; when it
//! arrives the window checks again. A word is misspelled when every dictionary loaded says so.

use std::sync::{Arc, Weak};

/// Per-dictionary fetch state. Waiters live inside the `Loading` variant of each dictionary they
/// depend on so one dictionary finishing never drains waiters still waiting on another.
pub(crate) enum Dict<T> {
    Loading(Vec<Weak<rune_core::live::Wake>>),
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

impl<T> DictStore<T> {
    /// Ensures every tag in `tags` is tracked, registering `wake` on each dictionary still
    /// loading. Returns `(all_ready, newly_started_tags)`.
    pub(crate) fn prepare(
        &mut self,
        tags: &[String],
        wake: Option<&Arc<rune_core::live::Wake>>,
    ) -> (bool, Vec<String>) {
        let mut ready = true;
        let mut to_load = Vec::new();
        for tag in tags {
            match self.dicts.iter_mut().find(|(t, _)| super::tags_match(t, tag)) {
                Some((_, Dict::Loading(waiters))) => {
                    if let Some(w) = wake {
                        push_waiter(waiters, w);
                    }
                    ready = false;
                }
                Some(_) => {}
                None => {
                    let mut waiters = Vec::new();
                    if let Some(w) = wake {
                        waiters.push(Arc::downgrade(w));
                    }
                    self.dicts.push((Box::<str>::from(tag.as_str()), Dict::Loading(waiters)));
                    to_load.push(tag.clone());
                    ready = false;
                }
            }
        }
        (ready, to_load)
    }

    /// Completes `tag` with `Some(dict)` (`Ready`) or `None` (`Failed`), returning ONLY the
    /// waiters registered for `tag` while leaving every other loading dictionary's waiters intact.
    pub(crate) fn finish(&mut self, tag: &str, result: Option<T>) -> Vec<Weak<rune_core::live::Wake>> {
        let next = match result {
            Some(dict) => Dict::Ready(dict),
            None => Dict::Failed,
        };
        if let Some((_, slot)) = self.dicts.iter_mut().find(|(t, _)| super::tags_match(t, tag)) {
            match std::mem::replace(slot, next) {
                Dict::Loading(waiters) => waiters,
                Dict::Ready(_) | Dict::Failed => Vec::new(),
            }
        } else {
            Vec::new()
        }
    }

    /// Ready dictionaries matching `active`.
    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")), allow(dead_code))]
    pub(crate) fn active_ready(&self, active: &[String]) -> Vec<&T> {
        super::active_dicts(&self.dicts, active)
            .into_iter()
            .filter_map(|d| match d {
                Dict::Ready(d) => Some(d),
                Dict::Loading(_) | Dict::Failed => None,
            })
            .collect()
    }

    /// Applies `f` to every ready dictionary matching `active`.
    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell")), allow(dead_code))]
    pub(crate) fn for_each_active_ready_mut(&mut self, active: &[String], mut f: impl FnMut(&mut T)) {
        for (tag, d) in &mut self.dicts {
            if active.iter().any(|wanted| super::tags_match(tag, wanted))
                && let Dict::Ready(d) = d
            {
                f(d);
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
mod wasm {
    use std::cell::RefCell;
    use std::sync::{Arc, Weak};

    use wasm_bindgen::prelude::wasm_bindgen;

    use super::DictStore;

    /// Maximum byte size accepted for a single web `.aff` or `.dic` file (matching Linux).
    const MAX_DICT_FILE_BYTES: u32 = 32 * 1024 * 1024;
    /// Timeout for fetching a web Hunspell dictionary file (milliseconds).
    const FETCH_TIMEOUT_MS: u32 = 30_000;

    #[wasm_bindgen(module = "/src/web.js")]
    extern "C" {
        /// Resolves to the `Uint8Array` body of `url`, relative to the page, bounded to
        /// `max_bytes` and aborted after `timeout_ms` ms.
        #[wasm_bindgen(js_name = fetchBytes)]
        fn fetch_bytes(url: &str, max_bytes: f64, timeout_ms: u32) -> js_sys::Promise;
    }

    pub(in crate) const OFF_THREAD: bool = false;

    #[derive(Default)]
    struct State {
        /// The tags the page has dictionaries for.
        tags: Vec<String>,
        store: DictStore<Box<spellbook::Dictionary>>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::default();
    }

    pub(in crate) fn set_tags(tags: Vec<String>) {
        STATE.with_borrow_mut(|s| s.tags = tags);
    }

    /// Whether every dictionary checking text now is in; one not asked for yet is fetched, and the
    /// window asking (`wake`) is woken once it arrives.
    pub(in crate) fn prepare(wake: Option<&Arc<rune_core::live::Wake>>) -> bool {
        let tags = crate::languages();
        let (ready, to_load) = STATE.with_borrow_mut(|s| s.store.prepare(&tags, wake));
        for tag in to_load {
            load(tag);
        }
        ready
    }

    /// Fetches `tag`'s dictionary; once it's in, windows waiting on `tag` check again.
    fn load(tag: String) {
        // Exact-size joins: no `format!` machinery for a fixed three-part path.
        let aff = fetch_bytes(&["spell/", tag.as_str(), ".aff"].concat(), f64::from(MAX_DICT_FILE_BYTES), FETCH_TIMEOUT_MS);
        let dic = fetch_bytes(&["spell/", tag.as_str(), ".dic"].concat(), f64::from(MAX_DICT_FILE_BYTES), FETCH_TIMEOUT_MS);
        wasm_bindgen_futures::spawn_local(async move {
            let text = |v: Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>| {
                v.ok().and_then(|b| String::from_utf8(js_sys::Uint8Array::new(&b).to_vec()).ok())
            };
            let aff = text(wasm_bindgen_futures::JsFuture::from(aff).await);
            let dic = text(wasm_bindgen_futures::JsFuture::from(dic).await);
            let dict = match (aff, dic) {
                (Some(aff), Some(dic)) => match spellbook::Dictionary::new(&aff, &dic) {
                    Ok(d) => Some(Box::new(d)),
                    Err(e) => {
                        warn_failed(&tag, Some(&e));
                        None
                    }
                },
                _ => {
                    warn_failed(&tag, None);
                    None
                }
            };
            let waiting = STATE.with_borrow_mut(|s| s.store.finish(&tag, dict));
            crate::GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            for w in waiting.iter().filter_map(Weak::upgrade) {
                w.notify();
            }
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

    /// Calls `f` with the active loaded dictionaries, if any.
    fn with_ready<R>(f: impl FnOnce(&[&spellbook::Dictionary]) -> R) -> Option<R> {
        let active = crate::languages();
        STATE.with_borrow(|s| {
            let ready: Vec<&spellbook::Dictionary> = s
                .store
                .active_ready(&active)
                .into_iter()
                .map(|d| &**d)
                .collect();
            (!ready.is_empty()).then(|| f(&ready))
        })
    }

    pub(in crate) fn misspelled(text: &str) -> Vec<(usize, usize)> {
        with_ready(|dicts| crate::hunspell::misspelled(dicts, text)).unwrap_or_default()
    }

    pub(in crate) fn suggest(word: &str) -> Vec<String> {
        with_ready(|dicts| crate::hunspell::suggest(dicts, word)).unwrap_or_default()
    }

    pub(in crate) fn learn(word: &str) {
        let active = crate::languages();
        STATE.with_borrow_mut(|s| {
            s.store.for_each_active_ready_mut(&active, |d| {
                d.add(word).ok();
            });
        });
    }

    pub(in crate) fn available() -> Vec<String> {
        STATE.with_borrow(|s| s.tags.clone())
    }

    /// The browser's preferred languages (`navigator.languages`).
    pub(in crate) fn preferred() -> Vec<String> {
        let navigator = js_sys::Reflect::get(&js_sys::global(), &"navigator".into()).ok();
        let languages = navigator.and_then(|n| js_sys::Reflect::get(&n, &"languages".into()).ok());
        languages
            .filter(js_sys::Array::is_array)
            .map(|l| js_sys::Array::from(&l).iter().filter_map(|v| v.as_string()).collect())
            .unwrap_or_default()
    }

    pub(in crate) fn english_name(tag: &str) -> String { tag.to_owned() }
    pub(in crate) fn name_in(_: &str, _: &str) -> Option<String> { None }
    pub(in crate) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool { false }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "hunspell"))]
pub(super) use wasm::{
    OFF_THREAD, available, english_name, learn, misspelled, name_in, preferred, prepare, set_tags,
    sort_in, suggest,
};
