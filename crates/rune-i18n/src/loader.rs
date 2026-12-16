//! Asynchronous locale switching over [`rune_core::LazySlot`] with fenced [`Attempt`]s.
//!
//! [`LocaleLoader`] ensures every missing locale in the target's BCP 47 fallback chain is fetched
//! and validated into the [`Catalog`] before flipping [`I18n::set_locale`], so the UI never
//! flashes a half-switched language. On browser `wasm32-unknown-unknown`, blobs are fetched via
//! `globalThis.fetch` (with `AbortController` cancellation) and a single shared promise-dispatch
//! closure (zero extra crates); native apps and tests can plug in a custom [`LocaleFetcher`].

#![forbid(unsafe_code)]

use core::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::Waker;
use rune_core::lazy::{Attempt, LazyCompleter, LazyOptions, LazySlot, LazyStep};
use rune_core::machine::Effects;

use crate::catalog::Catalog;
use crate::i18n::I18n;

/// Globally unique monotonic cancel-group counter so multiple [`LocaleLoader`] instances never
/// collide in the browser pending-promise registry.
static NEXT_CANCEL_ID: AtomicU64 = AtomicU64::new(1);

fn next_cancel_id() -> u64 {
    let id = NEXT_CANCEL_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        NEXT_CANCEL_ID.fetch_add(1, Ordering::Relaxed)
    } else {
        id
    }
}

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
    active_cancel_id: Option<u64>,
    fetcher: Option<LocaleFetcher>,
}

impl Deref for LocaleLoader {
    type Target = LazySlot<usize, String>;

    fn deref(&self) -> &Self::Target {
        &self.slot
    }
}

impl Drop for LocaleLoader {
    fn drop(&mut self) {
        self.cancel_active();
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
            active_cancel_id: None,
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
    /// - Otherwise cancels any superseded attempt, starts a fenced [`Attempt`] fetching every
    ///   missing locale in the fallback chain, and leaves the active locale untouched until
    ///   [`Self::poll`] observes the winning attempt succeed with every fallback locale loaded.
    pub fn switch_to(&mut self, locale: usize, now: f64) -> LazyStep {
        if locale >= self.i18n.locales().len() {
            self.cancel_active();
            return self.fail_immediately(format!("no locale {locale}"), now, false);
        }

        let missing = self.i18n.catalog().missing_chain(locale);
        if missing.is_empty() {
            self.cancel_active();
            return self.resolve_present(locale, now);
        }

        self.cancel_active();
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
    /// `Ready(expected)` **and** every locale in `expected`'s BCP 47 fallback chain is now present
    /// in the catalog. If a custom fetcher resolves the wrong locale or leaves any parent missing,
    /// the loader settles to `Failed` without switching the active locale. Any timed-out or failed
    /// attempt's pending browser callbacks and `AbortController` are cancelled immediately.
    pub fn poll(&mut self, now: f64) -> LazyStep {
        let step = self.slot.poll(now);
        if step.changed
            && let Some(&resolved) = self.slot.value()
        {
            self.cancel_active();
            let Some(expected) = self.pending_target else {
                return step;
            };
            if resolved != expected {
                return self.fail_immediately(
                    format!("locale fetcher resolved locale {resolved}, expected {expected}"),
                    now,
                    true,
                );
            }
            let still_missing = self.i18n.catalog().missing_chain(expected);
            if !still_missing.is_empty() {
                return self.fail_immediately(
                    format!(
                        "locale {expected} finished loading with missing fallback locales {still_missing:?}"
                    ),
                    now,
                    true,
                );
            }
            self.i18n.set_locale(expected);
            self.pending_target = None;
            return step;
        }
        if let Some(attempt) = step.started_attempt()
            && let Some(target) = self.pending_target
        {
            self.cancel_active();
            let missing = self.i18n.catalog().missing_chain(target);
            if missing.is_empty() {
                self.i18n.set_locale(target);
                self.pending_target = None;
                return self.slot.resolve(attempt, target);
            }
            self.launch(attempt, target, missing);
            return step;
        }
        if self.slot.active_attempt().is_none() {
            self.cancel_active();
        }
        step
    }

    /// Explicitly retries the last requested locale after a failure (or supersedes an in-flight
    /// load for it) at logical clock time `now`.
    pub fn retry(&mut self, now: f64) -> LazyStep {
        let Some(target) = self.pending_target else {
            return LazyStep::default();
        };
        self.cancel_active();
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

    /// Resets the loader back to `Idle`, superseding and cancelling any in-flight attempt without
    /// changing the currently active locale.
    pub fn reset(&mut self) -> LazyStep {
        self.cancel_active();
        self.pending_target = None;
        self.slot.reset()
    }

    fn cancel_active(&mut self) {
        if let Some(cancel_id) = self.active_cancel_id.take() {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            web_fetch::cancel_pending_attempt(cancel_id);
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let _ = cancel_id;
        }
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

    fn fail_immediately(&mut self, err: String, now: f64, keep_target: bool) -> LazyStep {
        if !keep_target {
            self.pending_target = None;
        }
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

    fn launch(&mut self, attempt: Attempt, target: usize, missing: Vec<usize>) {
        let catalog = self.i18n.catalog();
        let completer = self.slot.completer(attempt);
        let requests = self.build_requests(catalog, &missing);
        if let Some(fetcher) = &self.fetcher {
            fetcher(catalog, target, requests, completer);
            return;
        }
        let cancel_id = next_cancel_id();
        self.active_cancel_id = Some(cancel_id);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            web_fetch::start_chain(catalog, target, requests, completer, cancel_id);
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
mod web_fetch {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::rc::Rc;

    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use rune_core::lazy::LazyCompleter;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen::{JsCast, JsValue};

    use super::LocaleFetchTarget;
    use crate::catalog::Catalog;

    #[wasm_bindgen(
        inline_js = "export function await_promise(p, token, dispatch) { p.then(v => dispatch(token, true, v), e => dispatch(token, false, e)); }"
    )]
    extern "C" {
        fn await_promise(p: &Promise, token: u32, dispatch: &Function);
    }

    type SharedCompleter = Rc<RefCell<Option<LazyCompleter<usize, String>>>>;
    type Handler = Box<dyn FnOnce(Result<JsValue, JsValue>)>;

    thread_local! {
        static NEXT_TOKEN: Cell<u32> = const { Cell::new(1) };
        static PENDING_HANDLERS: RefCell<HashMap<u32, (u64, Handler)>> =
            RefCell::new(HashMap::new());
        static DISPATCH: Closure<dyn FnMut(u32, bool, JsValue)> = Closure::new(
            |token: u32, ok: bool, val: JsValue| {
                let entry = PENDING_HANDLERS.with_borrow_mut(|map| map.remove(&token));
                if let Some((_, handler)) = entry {
                    handler(if ok { Ok(val) } else { Err(val) });
                }
            },
        );
        static ACTIVE_CONTROLLERS: RefCell<Vec<(u64, JsValue)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn start_chain(
        catalog: &'static Catalog,
        target: usize,
        requests: Vec<LocaleFetchTarget>,
        completer: LazyCompleter<usize, String>,
        cancel_id: u64,
    ) {
        let signal = create_abort_controller().map(|(controller, signal)| {
            ACTIVE_CONTROLLERS.with_borrow_mut(|list| list.push((cancel_id, controller)));
            signal
        });
        let shared = Rc::new(RefCell::new(Some(completer)));
        fetch_next(catalog, target, VecDeque::from(requests), shared, cancel_id, signal);
    }

    /// Cancels an in-flight browser fetch attempt: immediately removes and drops every pending
    /// Rust handler tagged with `cancel_id` (freeing per-attempt state even for never-settling
    /// promises) and aborts the attempt's `AbortController`. When the aborted promise's rejection
    /// microtask later calls the single shared `DISPATCH` closure, the missing token is a silent
    /// no-op with zero wasm-bindgen dropped-closure exceptions.
    pub(super) fn cancel_pending_attempt(cancel_id: u64) {
        let dropped: Vec<Handler> = PENDING_HANDLERS.with_borrow_mut(|map| {
            let keys: Vec<u32> = map
                .iter()
                .filter_map(|(&k, &(cid, _))| (cid == cancel_id).then_some(k))
                .collect();
            keys.into_iter()
                .filter_map(|k| map.remove(&k).map(|(_, h)| h))
                .collect()
        });
        drop(dropped);

        if let Some(ctrl) = remove_controller(cancel_id)
            && let Ok(abort_val) = Reflect::get(&ctrl, &JsValue::from_str("abort"))
            && let Ok(abort_fn) = abort_val.dyn_into::<Function>()
        {
            drop(abort_fn.call0(&ctrl));
        }
    }

    fn remove_controller(cancel_id: u64) -> Option<JsValue> {
        ACTIVE_CONTROLLERS.with_borrow_mut(|list| {
            list.iter()
                .position(|(id, _)| *id == cancel_id)
                .map(|idx| list.swap_remove(idx).1)
        })
    }

    fn create_abort_controller() -> Option<(JsValue, JsValue)> {
        let global = js_sys::global();
        let ctor: Function = Reflect::get(&global, &JsValue::from_str("AbortController"))
            .ok()?
            .dyn_into()
            .ok()?;
        let controller = Reflect::construct(&ctor, &Array::new()).ok()?;
        let signal = Reflect::get(&controller, &JsValue::from_str("signal")).ok()?;
        (!signal.is_undefined() && !signal.is_null()).then_some((controller, signal))
    }

    fn is_current(shared: &SharedCompleter) -> bool {
        shared.borrow().as_ref().is_some_and(LazyCompleter::is_current)
    }

    fn reject_shared(shared: &SharedCompleter, cancel_id: u64, err: String) {
        drop(remove_controller(cancel_id));
        if let Some(c) = shared.borrow_mut().take() {
            c.reject(err);
        }
    }

    fn fetch_next(
        catalog: &'static Catalog,
        target: usize,
        mut remaining: VecDeque<LocaleFetchTarget>,
        shared: SharedCompleter,
        cancel_id: u64,
        signal: Option<JsValue>,
    ) {
        if !is_current(&shared) {
            drop(remove_controller(cancel_id));
            return;
        }
        let Some(req) = remaining.pop_front() else {
            drop(remove_controller(cancel_id));
            if let Some(c) = shared.borrow_mut().take() {
                c.resolve(target);
            }
            return;
        };

        let shared_for_text = Rc::clone(&shared);
        let signal_for_spans = signal.clone();
        fetch_text(req.text_url.clone(), cancel_id, signal, move |text_res| {
            if !is_current(&shared_for_text) {
                drop(remove_controller(cancel_id));
                return;
            }
            let text = match text_res {
                Ok(t) => t,
                Err(err) => {
                    reject_shared(&shared_for_text, cancel_id, err);
                    return;
                }
            };
            let shared_for_spans = Rc::clone(&shared_for_text);
            let signal_next = signal_for_spans.clone();
            fetch_bytes(
                req.spans_url.clone(),
                cancel_id,
                signal_for_spans,
                move |spans_res| {
                    if !is_current(&shared_for_spans) {
                        drop(remove_controller(cancel_id));
                        return;
                    }
                    let spans = match spans_res {
                        Ok(b) => b,
                        Err(err) => {
                            reject_shared(&shared_for_spans, cancel_id, err);
                            return;
                        }
                    };
                    if let Err(err) = catalog.load_blob_owned(req.locale, text, spans) {
                        reject_shared(&shared_for_spans, cancel_id, err);
                        return;
                    }
                    fetch_next(
                        catalog,
                        target,
                        remaining,
                        shared_for_spans,
                        cancel_id,
                        signal_next,
                    );
                },
            );
        });
    }

    fn fetch_text(
        url: String,
        cancel_id: u64,
        signal: Option<JsValue>,
        on_done: impl FnOnce(Result<String, String>) + 'static,
    ) {
        let on_done = Rc::new(RefCell::new(Some(on_done)));
        let promise = match call_global_fetch(&url, signal.as_ref()) {
            Ok(p) => p,
            Err(err) => {
                finish(&on_done, Err(err));
                return;
            }
        };
        let done_ok = Rc::clone(&on_done);
        let done_err = Rc::clone(&on_done);
        let url_ok = url.clone();
        settle_promise(
            &promise,
            cancel_id,
            move |resp| {
                let body_p = match check_ok_and_call(&resp, &url_ok, "text") {
                    Ok(p) => p,
                    Err(err) => {
                        finish(&done_ok, Err(err));
                        return;
                    }
                };
                let done_body_ok = Rc::clone(&done_ok);
                let done_body_err = Rc::clone(&done_ok);
                let url_body = url_ok.clone();
                settle_promise(
                    &body_p,
                    cancel_id,
                    move |val| match val.as_string() {
                        Some(s) => finish(&done_body_ok, Ok(s)),
                        None => finish(
                            &done_body_ok,
                            Err(format!("Response.text({url_body}) did not yield a string")),
                        ),
                    },
                    move |_| finish(&done_body_err, Err(format!("Response.text({url_ok}) failed"))),
                );
            },
            move |_| finish(&done_err, Err(format!("fetch({url}) failed"))),
        );
    }

    fn fetch_bytes(
        url: String,
        cancel_id: u64,
        signal: Option<JsValue>,
        on_done: impl FnOnce(Result<Vec<u8>, String>) + 'static,
    ) {
        let on_done = Rc::new(RefCell::new(Some(on_done)));
        let promise = match call_global_fetch(&url, signal.as_ref()) {
            Ok(p) => p,
            Err(err) => {
                finish(&on_done, Err(err));
                return;
            }
        };
        let done_ok = Rc::clone(&on_done);
        let done_err = Rc::clone(&on_done);
        let url_ok = url.clone();
        settle_promise(
            &promise,
            cancel_id,
            move |resp| {
                let ab_p = match check_ok_and_call(&resp, &url_ok, "arrayBuffer") {
                    Ok(p) => p,
                    Err(err) => {
                        finish(&done_ok, Err(err));
                        return;
                    }
                };
                let done_ab_ok = Rc::clone(&done_ok);
                let done_ab_err = Rc::clone(&done_ok);
                settle_promise(
                    &ab_p,
                    cancel_id,
                    move |ab| {
                        let arr = Uint8Array::new(&ab);
                        let mut out = vec![0u8; arr.length() as usize];
                        arr.copy_to(&mut out);
                        finish(&done_ab_ok, Ok(out));
                    },
                    move |_| {
                        finish(
                            &done_ab_err,
                            Err(format!("Response.arrayBuffer({url_ok}) failed")),
                        )
                    },
                );
            },
            move |_| finish(&done_err, Err(format!("fetch({url}) failed"))),
        );
    }

    fn finish<T>(slot: &Rc<RefCell<Option<impl FnOnce(T)>>>, value: T) {
        if let Some(f) = slot.borrow_mut().take() {
            f(value);
        }
    }

    fn call_global_fetch(url: &str, signal: Option<&JsValue>) -> Result<Promise, String> {
        let global = js_sys::global();
        let fetch_fn = Reflect::get(&global, &JsValue::from_str("fetch"))
            .ok()
            .and_then(|v| v.dyn_into::<Function>().ok())
            .ok_or_else(|| "globalThis.fetch is unavailable".to_owned())?;
        let ret = if let Some(sig) = signal {
            let init = Object::new();
            if Reflect::set(init.as_ref(), &JsValue::from_str("signal"), sig).is_ok() {
                fetch_fn.call2(&global, &JsValue::from_str(url), init.as_ref())
            } else {
                fetch_fn.call1(&global, &JsValue::from_str(url))
            }
        } else {
            fetch_fn.call1(&global, &JsValue::from_str(url))
        };
        ret.map_err(|_| format!("fetch({url}) threw"))?
            .dyn_into::<Promise>()
            .map_err(|_| format!("fetch({url}) did not return a Promise"))
    }

    fn check_ok_and_call(resp: &JsValue, url: &str, method_name: &str) -> Result<Promise, String> {
        let ok = Reflect::get(resp, &JsValue::from_str("ok"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !ok {
            let status = Reflect::get(resp, &JsValue::from_str("status"))
                .ok()
                .and_then(|v| v.as_f64())
                .map_or(0u16, |n| n as u16);
            return Err(format!("fetch({url}) returned HTTP {status}"));
        }
        let method: Function = Reflect::get(resp, &JsValue::from_str(method_name))
            .ok()
            .and_then(|v| v.dyn_into().ok())
            .ok_or_else(|| format!("Response.{method_name} missing for {url}"))?;
        method
            .call0(resp)
            .map_err(|_| format!("Response.{method_name}({url}) threw"))?
            .dyn_into::<Promise>()
            .map_err(|_| format!("Response.{method_name}({url}) did not return a Promise"))
    }

    fn allocate_token(map: &HashMap<u32, (u64, Handler)>) -> u32 {
        NEXT_TOKEN.with(|cell| {
            let mut token = cell.get();
            while token == 0 || map.contains_key(&token) {
                token = token.wrapping_add(1);
            }
            cell.set(token.wrapping_add(1));
            token
        })
    }

    /// Registers a one-shot handler under `cancel_id` and routes `promise` settlement through the
    /// single thread-local `DISPATCH` closure: `O(1)` closure memory forever, zero per-promise
    /// `Closure` leaks, zero `Rc` cycles, and silent no-op settlement after cancellation.
    fn settle_promise(
        promise: &Promise,
        cancel_id: u64,
        on_ok: impl FnOnce(JsValue) + 'static,
        on_err: impl FnOnce(JsValue) + 'static,
    ) {
        let handler: Handler = Box::new(move |res| match res {
            Ok(val) => on_ok(val),
            Err(err) => on_err(err),
        });
        let token = PENDING_HANDLERS.with_borrow_mut(|map| {
            let token = allocate_token(map);
            map.insert(token, (cancel_id, handler));
            token
        });
        DISPATCH.with(|closure| {
            if let Some(func) = closure.as_ref().dyn_ref::<Function>() {
                await_promise(promise, token, func);
            }
        });
    }
}

#[cfg(test)]
#[path = "i18n_loader_tests.rs"]
mod tests;