//! Asynchronous locale switching over [`rune_core::LazySlot`] with fenced [`Attempt`]s.
//!
//! [`LocaleLoader`] ensures every missing locale in the target's BCP 47 fallback chain is fetched
//! and validated into the [`Catalog`] before flipping [`I18n::set_locale`], so the UI never
//! flashes a half-switched language. On browser `wasm32-unknown-unknown`, blobs are fetched via
//! `globalThis.fetch` and `wasm-bindgen-futures`; native apps and tests can plug in a custom
//! [`LocaleFetcher`].

#![forbid(unsafe_code)]

use core::ops::Deref;
use std::sync::Arc;

use rune_core::Waker;
use rune_core::lazy::{Attempt, LazyCompleter, LazyOptions, LazySlot, LazyStep};
use rune_core::machine::Effects;

use crate::catalog::Catalog;
use crate::i18n::I18n;

/// One missing locale blob pair (`<id>.<hash>.txt` and `<id>.<hash>.spans`) to fetch for a
/// [`LocaleLoader`] transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleFetchTarget {
    /// Catalog index of the missing locale.
    pub locale: usize,
    /// Locale identifier from `locales.json` (e.g. `"ar"` or `"fr_ca"`).
    pub id: &'static str,
    /// Resolved URL or relative path for the locale's UTF-8 message text blob.
    pub text_url: String,
    /// Resolved URL or relative path for the locale's little-endian `(start, len)` span table.
    pub spans_url: String,
}

/// Custom blob fetcher for [`LocaleLoader::with_fetcher`].
///
/// Implementations fetch every entry in `targets`, publish each into `catalog` via
/// [`Catalog::load_blob_owned`] (or [`Catalog::load_json`]), and settle `completer` with
/// `Ok(target_locale)` on success or `Err(reason)` on failure. Stale attempts are automatically
/// discarded by [`LazyCompleter`].
pub type LocaleFetcher = Arc<
    dyn Fn(&'static Catalog, usize, Vec<LocaleFetchTarget>, LazyCompleter<usize, String>)
        + Send
        + Sync,
>;

/// On-demand locale loader wrapping [`LazySlot<usize, String>`].
///
/// Dereferences to [`LazySlot<usize, String>`] so callers can inspect `.state()`, `.is_loading()`,
/// `.is_ready()`, `.is_failed()`, `.error()`, and `.next_wake_at()` directly.
pub struct LocaleLoader {
    i18n: &'static I18n,
    slot: LazySlot<usize, String>,
    base_url: String,
    pending_target: Option<usize>,
    fetcher: Option<LocaleFetcher>,
}

impl Deref for LocaleLoader {
    type Target = LazySlot<usize, String>;

    fn deref(&self) -> &Self::Target {
        &self.slot
    }
}

impl LocaleLoader {
    /// Creates an idle loader bound to `i18n` with default [`LazyOptions`].
    pub fn new(i18n: &'static I18n) -> Self {
        Self {
            i18n,
            slot: LazySlot::default(),
            base_url: String::new(),
            pending_target: None,
            fetcher: None,
        }
    }

    /// Configures deadline and automatic retry backoff options for subsequent fetches.
    pub fn with_options(mut self, options: LazyOptions) -> Self {
        self.slot.set_options(options);
        self
    }

    /// Attaches a [`Waker`] notified when a background locale fetch completes or fails.
    pub fn with_waker(mut self, waker: Waker) -> Self {
        self.slot.set_waker(waker);
        self
    }

    /// Sets the base URL prepended to each locale's relative asset path (e.g. `"/assets/"`).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Installs a custom [`LocaleFetcher`] (for native disk/network loaders or deterministic
    /// tests) in place of the default browser `fetch` transport.
    pub fn with_fetcher(mut self, fetcher: LocaleFetcher) -> Self {
        self.fetcher = Some(fetcher);
        self
    }

    /// Replaces the attached [`Waker`].
    pub fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    /// Clears any attached [`Waker`].
    pub fn clear_waker(&mut self) {
        self.slot.clear_waker();
    }

    /// The locale index currently being loaded or awaiting [`Self::retry`], if any.
    pub const fn target(&self) -> Option<usize> {
        self.pending_target
    }

    /// Begins switching `i18n` to `locale` at logical clock time `now` (`Tx::clock` seconds).
    ///
    /// - If every locale in `locale`'s BCP 47 fallback chain is already present in the catalog,
    ///   flips [`I18n::set_locale`] immediately and settles to `Ready(locale)`.
    /// - Otherwise starts a fenced [`Attempt`] fetching every missing locale in the fallback chain
    ///   and leaves the active locale untouched until [`Self::poll`] observes the winning attempt
    ///   succeed.
    pub fn switch_to(&mut self, locale: usize, now: f64) -> LazyStep {
        if locale >= self.i18n.locales().len() {
            return self.fail_immediately(format!("no locale {locale}"), now);
        }

        let missing = self.i18n.catalog().missing_chain(locale);
        if missing.is_empty() {
            return self.resolve_present(locale, now);
        }

        self.pending_target = Some(locale);
        let step = self.slot.reload(now);
        if let Some(attempt) = step.started_attempt() {
            self.launch(attempt, locale, missing);
        }
        step
    }

    /// Drains completed off-thread fetches and advances deadline/backoff timers at `now`.
    ///
    /// Flips [`I18n::set_locale`] only when the active, non-superseded attempt transitions to
    /// `Ready(locale)`, and launches any automatic backoff retry started by [`LazySlot::poll`].
    pub fn poll(&mut self, now: f64) -> LazyStep {
        let step = self.slot.poll(now);
        if step.changed
            && let Some(&loaded) = self.slot.value()
        {
            self.i18n.set_locale(loaded);
            self.pending_target = None;
            return step;
        }
        if let Some(attempt) = step.started_attempt()
            && let Some(target) = self.pending_target
        {
            let missing = self.i18n.catalog().missing_chain(target);
            if missing.is_empty() {
                self.i18n.set_locale(target);
                self.pending_target = None;
                return self.slot.resolve(attempt, target);
            }
            self.launch(attempt, target, missing);
        }
        step
    }

    /// Explicitly retries the last requested locale after a failure (or supersedes an in-flight
    /// load for it) at logical clock time `now`.
    pub fn retry(&mut self, now: f64) -> LazyStep {
        let Some(target) = self.pending_target else {
            return LazyStep::default();
        };
        let missing = self.i18n.catalog().missing_chain(target);
        if missing.is_empty() {
            return self.resolve_present(target, now);
        }
        let step = self.slot.retry(now);
        if let Some(attempt) = step.started_attempt() {
            self.launch(attempt, target, missing);
        }
        step
    }

    /// Resets the loader back to `Idle`, superseding any in-flight attempt without changing the
    /// currently active locale.
    pub fn reset(&mut self) -> LazyStep {
        self.pending_target = None;
        self.slot.reset()
    }

    fn resolve_present(&mut self, locale: usize, now: f64) -> LazyStep {
        if self.slot.value() == Some(&locale) && self.i18n.locale_untracked() == locale {
            self.pending_target = None;
            return LazyStep::default();
        }
        let had_timer = self.slot.next_wake_at().is_some();
        let start = self.slot.reload(now);
        if let Some(attempt) = start.started_attempt() {
            self.i18n.set_locale(locale);
            self.pending_target = None;
            let mut step = self.slot.resolve(attempt, locale);
            if !had_timer {
                step.effects = Effects::none();
            }
            return step;
        }
        start
    }

    fn fail_immediately(&mut self, err: String, now: f64) -> LazyStep {
        self.pending_target = None;
        let had_timer = self.slot.next_wake_at().is_some();
        let start = self.slot.reload(now);
        if let Some(attempt) = start.started_attempt() {
            let prev = self.slot.options();
            self.slot.set_options(prev.with_max_retries(0));
            let mut step = self.slot.fail(attempt, err, now);
            self.slot.set_options(prev);
            if !had_timer {
                step.effects = Effects::none();
            }
            return step;
        }
        start
    }

    fn launch(&self, attempt: Attempt, target: usize, missing: Vec<usize>) {
        let catalog = self.i18n.catalog();
        let completer = self.slot.completer(attempt);
        let requests = self.build_requests(catalog, &missing);
        if let Some(fetcher) = &self.fetcher {
            fetcher(catalog, target, requests, completer);
            return;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            wasm_bindgen_futures::spawn_local(fetch_chain_web(
                catalog, target, requests, completer,
            ));
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let _ = (catalog, requests);
            completer.reject(format!("no fetcher configured for missing locale {target}"));
        }
    }

    fn build_requests(&self, catalog: &'static Catalog, missing: &[usize]) -> Vec<LocaleFetchTarget> {
        let locales = catalog.locales();
        missing
            .iter()
            .filter_map(|&idx| {
                let info = locales.get(idx)?;
                let (txt_rel, spans_rel) = match catalog.web_assets(idx) {
                    Some((t, s)) => (t.to_owned(), s.to_owned()),
                    None => (
                        format!("i18n/{}.txt", info.id()),
                        format!("i18n/{}.spans", info.id()),
                    ),
                };
                Some(LocaleFetchTarget {
                    locale: idx,
                    id: info.id(),
                    text_url: join_url(&self.base_url, &txt_rel),
                    spans_url: join_url(&self.base_url, &spans_rel),
                })
            })
            .collect()
    }
}

fn join_url(base: &str, rel: &str) -> String {
    if base.is_empty() {
        return rel.to_owned();
    }
    let prefix = base.trim_end_matches('/');
    let suffix = rel.trim_start_matches('/');
    format!("{prefix}/{suffix}")
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn fetch_chain_web(
    catalog: &'static Catalog,
    target: usize,
    requests: Vec<LocaleFetchTarget>,
    completer: LazyCompleter<usize, String>,
) {
    for req in requests {
        if !completer.is_current() {
            return;
        }
        let text = match fetch_text_web(&req.text_url).await {
            Ok(text) => text,
            Err(err) => {
                completer.reject(err);
                return;
            }
        };
        if !completer.is_current() {
            return;
        }
        let spans = match fetch_bytes_web(&req.spans_url).await {
            Ok(spans) => spans,
            Err(err) => {
                completer.reject(err);
                return;
            }
        };
        if !completer.is_current() {
            return;
        }
        if let Err(err) = catalog.load_blob_owned(req.locale, text, spans) {
            completer.reject(err);
            return;
        }
    }
    completer.resolve(target);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn fetch_response_web(url: &str) -> Result<wasm_bindgen::JsValue, String> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let global = js_sys::global();
    let fetch_fn = Reflect::get(&global, &JsValue::from_str("fetch"))
        .ok()
        .and_then(|v| v.dyn_into::<Function>().ok())
        .ok_or_else(|| "globalThis.fetch is unavailable".to_owned())?;
    let promise: Promise = fetch_fn
        .call1(&global, &JsValue::from_str(url))
        .map_err(|_| format!("fetch({url}) threw"))?
        .dyn_into()
        .map_err(|_| format!("fetch({url}) did not return a Promise"))?;
    let resp = JsFuture::from(promise)
        .await
        .map_err(|_| format!("fetch({url}) failed"))?;
    let ok = Reflect::get(&resp, &JsValue::from_str("ok"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !ok {
        let status = Reflect::get(&resp, &JsValue::from_str("status"))
            .ok()
            .and_then(|v| v.as_f64())
            .map_or(0u16, |n| n as u16);
        return Err(format!("fetch({url}) returned HTTP {status}"));
    }
    Ok(resp)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn fetch_text_web(url: &str) -> Result<String, String> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let resp = fetch_response_web(url).await?;
    let text_fn: Function = Reflect::get(&resp, &JsValue::from_str("text"))
        .ok()
        .and_then(|v| v.dyn_into().ok())
        .ok_or_else(|| format!("Response.text missing for {url}"))?;
    let promise: Promise = text_fn
        .call0(&resp)
        .map_err(|_| format!("Response.text({url}) threw"))?
        .dyn_into()
        .map_err(|_| format!("Response.text({url}) did not return a Promise"))?;
    let val = JsFuture::from(promise)
        .await
        .map_err(|_| format!("Response.text({url}) failed"))?;
    val.as_string()
        .ok_or_else(|| format!("Response.text({url}) did not yield a string"))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn fetch_bytes_web(url: &str) -> Result<Vec<u8>, String> {
    use js_sys::{Function, Promise, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let resp = fetch_response_web(url).await?;
    let ab_fn: Function = Reflect::get(&resp, &JsValue::from_str("arrayBuffer"))
        .ok()
        .and_then(|v| v.dyn_into().ok())
        .ok_or_else(|| format!("Response.arrayBuffer missing for {url}"))?;
    let promise: Promise = ab_fn
        .call0(&resp)
        .map_err(|_| format!("Response.arrayBuffer({url}) threw"))?
        .dyn_into()
        .map_err(|_| format!("Response.arrayBuffer({url}) did not return a Promise"))?;
    let ab = JsFuture::from(promise)
        .await
        .map_err(|_| format!("Response.arrayBuffer({url}) failed"))?;
    let arr = Uint8Array::new(&ab);
    let mut out = vec![0u8; arr.length() as usize];
    arr.copy_to(&mut out);
    Ok(out)
}

#[cfg(test)]
#[path = "i18n_loader_tests.rs"]
mod tests;