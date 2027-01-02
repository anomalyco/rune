//! Sandboxed, off-UI-thread LaTeX math rendering for closed ```` ```latex ```` and
//! ```` ```math ```` Markdown fences (`anomalyco/opencode#64380`), `$$` / `\[` display
//! paragraphs, and inline `$…$`, `\(…\)`, `$$…$$`, and `\[…\]` in text, which stand on the
//! line's baseline (in text style but for `$$` and `\[`) and show their source until rendered
//! or when they fail.
//!
//! - **Zero startup and zero hot-path cost:** the `wasmi` interpreter (native) / Web Worker
//!   (`wasm32`), the deflated `ratex-math.wasm` module, and the deflated KaTeX font pack are never
//!   touched until the first math in a document is drawn. On browser `wasm32`, the two deflated
//!   assets are omitted from the app's `.wasm` binary and fetched lazily from `math/` (or the
//!   base URL configured via [`set_web_math_base_url`]) on the first math render, falling back to
//!   plain-text rendering if offline or unavailable.
//! - **Host-enforced isolation:** every limit (16 KiB input, 40M fuel, 16 MiB linear memory,
//!   250 ms thread-CPU deadline on native / watchdog on web, 4096×4096 max texture dim, 4 MiB max
//!   single bitmap, 2048 dash cap, and full `RM01` wire validation) is enforced outside the guest.
//!   Deterministic failures fall back to syntax-highlighted code and are negatively cached;
//!   transient deadline misses retry up to a bounded cap before caching `TimedOut` (which clears
//!   on [`Client::rest`]).

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune::{Color, Direction, El, Pixels, Waker, col, el};

mod cache;
mod collect;
mod fallback;
mod raster;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod raster_web;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod sandbox;
// Generated file also holds `GUEST_SOURCE_SHA256` checked only by `wasm_hash_tests`.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
#[allow(dead_code)]
mod wasm_hash;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
mod web_assets;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web_worker;
mod wire;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
mod worker_machine;

#[cfg(test)]
mod cache_tests;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod fallback_tests;
#[cfg(test)]
mod inline_tests;

use cache::{CacheEntry, MathCache, Waiting};
#[cfg(test)]
use collect::COLLECTING;
use collect::rows_slot;
pub(crate) use collect::{current_keys as current_collect_keys, with_deferred as with_deferred_collect};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use sandbox::MAX_INPUT_BYTES;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web_worker::MAX_INPUT_BYTES;

/// Sources a full worker queue refused, sent as it drains (each at most 16 KiB of TeX).
const MAX_WAITING: usize = 1024;
/// Tight vertical padding around display math (on top of Markdown's block margins).
const DISPLAY_PAD_Y: f32 = 2.0;

/// Prefix prepended when sending non-display inline TeX to RaTeX (only allocated on cache miss).
const TEXTSTYLE_PREFIX: &str = "\\textstyle ";

/// Style-aware math source key separating inline text-style (`display = false`) and display-style
/// (`display = true`) equations without allocating a `"\\textstyle "` prefix string.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct MathSrcKey {
    pub(super) src: Arc<str>,
    pub(super) display: bool,
}

impl Hash for MathSrcKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.src.as_ref().hash(state);
        self.display.hash(state);
    }
}

impl MathSrcKey {
    #[cfg(test)]
    #[inline]
    pub(super) fn new(src: impl Into<Arc<str>>, display: bool) -> Self {
        Self { src: src.into(), display }
    }
}

/// Zero-allocation lookup view over [`MathSrcKey`] for `HashMap<MathSrcKey, _>` probes.
pub(super) trait MathSrcRef {
    fn as_parts(&self) -> (&str, bool);
}

impl MathSrcRef for MathSrcKey {
    #[inline]
    fn as_parts(&self) -> (&str, bool) {
        (&self.src, self.display)
    }
}

impl MathSrcRef for (&str, bool) {
    #[inline]
    fn as_parts(&self) -> (&str, bool) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn MathSrcRef + 'a> for MathSrcKey {
    #[inline]
    fn borrow(&self) -> &(dyn MathSrcRef + 'a) {
        self
    }
}

impl PartialEq for dyn MathSrcRef + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_parts() == other.as_parts()
    }
}

impl Eq for dyn MathSrcRef + '_ {}

impl Hash for dyn MathSrcRef + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (src, display) = self.as_parts();
        src.hash(state);
        display.hash(state);
    }
}

/// Exact cache key (no keyless `u64` hash collisions). Keyed by `(raw_tex, display)` so inline
/// `$...$` / `\(...\)` cache hits never allocate a `"\\textstyle "` prefix `String`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MathKey {
    src: Arc<str>,
    display: bool,
    em_bits: u32,
    ink: [u8; 4],
    scale_bits: u32,
}

impl Hash for MathKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.src.as_ref().hash(state);
        self.display.hash(state);
        self.em_bits.hash(state);
        self.ink.hash(state);
        self.scale_bits.hash(state);
    }
}

impl MathKey {
    #[cfg(test)]
    fn new(src: &str, body_pt: f32, ink: Color, scale: f32) -> Self {
        BorrowedMathKey::new(src, true, body_pt, ink, scale).expect("valid math key").to_owned_key()
    }

    #[inline]
    pub(super) fn src_key(&self) -> MathSrcKey {
        MathSrcKey { src: self.src.clone(), display: self.display }
    }

    /// Returns the TeX input fed to RaTeX, prepending `"\\textstyle "` only on cache-miss renders
    /// for inline text-style equations.
    pub(super) fn ratex_tex(&self) -> Cow<'_, str> {
        if self.display {
            Cow::Borrowed(self.src.as_ref())
        } else {
            let mut out = String::with_capacity(TEXTSTYLE_PREFIX.len() + self.src.len());
            out.push_str(TEXTSTYLE_PREFIX);
            out.push_str(&self.src);
            Cow::Owned(out)
        }
    }
}

/// Zero-allocation lookup key for probing `MathCache::entries` without allocating an `Arc<str>`.
struct BorrowedMathKey<'a> {
    src: &'a str,
    display: bool,
    em_bits: u32,
    ink: [u8; 4],
    scale_bits: u32,
}

impl<'a> BorrowedMathKey<'a> {
    #[inline]
    fn new(src: &'a str, display: bool, body_pt: f32, ink: Color, scale: f32) -> Option<Self> {
        let (em_pt, ink, scale) = raster::resolve_params(body_pt, ink, scale)?;
        Some(Self { src, display, em_bits: em_pt.to_bits(), ink, scale_bits: scale.to_bits() })
    }

    #[inline]
    fn to_owned_key(&self) -> MathKey {
        MathKey {
            src: Arc::from(self.src),
            display: self.display,
            em_bits: self.em_bits,
            ink: self.ink,
            scale_bits: self.scale_bits,
        }
    }
}

trait MathKeyRef {
    fn key_parts(&self) -> (&str, bool, u32, [u8; 4], u32);
}

impl MathKeyRef for MathKey {
    #[inline]
    fn key_parts(&self) -> (&str, bool, u32, [u8; 4], u32) {
        (self.src.as_ref(), self.display, self.em_bits, self.ink, self.scale_bits)
    }
}

impl MathKeyRef for BorrowedMathKey<'_> {
    #[inline]
    fn key_parts(&self) -> (&str, bool, u32, [u8; 4], u32) {
        (self.src, self.display, self.em_bits, self.ink, self.scale_bits)
    }
}

impl PartialEq for dyn MathKeyRef + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn MathKeyRef + '_ {}

impl Hash for dyn MathKeyRef + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (src, display, em_bits, ink, scale_bits) = self.key_parts();
        src.hash(state);
        display.hash(state);
        em_bits.hash(state);
        ink.hash(state);
        scale_bits.hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn MathKeyRef + 'a> for MathKey {
    #[inline]
    fn borrow(&self) -> &(dyn MathKeyRef + 'a) {
        self
    }
}

/// A rendered math bitmap ready to paint, with monotonic identity for memo keys.
#[derive(Clone)]
pub(crate) struct RenderedMath {
    pub(crate) id: u64,
    pub(crate) pixels: Pixels,
    pub(crate) width_pt: f32,
    pub(crate) height_pt: f32,
    /// The baseline below the bitmap's top edge, and the clear margin around the ink, in points.
    pub(crate) baseline_pt: f32,
    pub(crate) margin_pt: f32,
    byte_len: usize,
}

#[derive(Clone)]
pub(crate) enum MathStatus {
    Ready(RenderedMath),
    Pending,
    Failed,
}

enum RenderOutcome {
    Ready(raster::Rasterized),
    Failed,
    TimedOut,
}

static CACHE: OnceLock<Mutex<MathCache>> = OnceLock::new();
static CLIENTS: Mutex<Vec<std::sync::Weak<ClientState>>> = Mutex::new(Vec::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);
static BASE_URL_EPOCH: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static RESTING_ALL: AtomicBool = AtomicBool::new(false);

fn cache() -> &'static Mutex<MathCache> {
    CACHE.get_or_init(|| Mutex::new(MathCache::default()))
}

fn resume_from_rest() { if let Ok(mut g) = cache().lock() { g.finished.bump_all(); } pump_waiting(); notify_clients(); }

#[derive(Default)]
struct ClientState {
    waker: Mutex<Option<Waker>>,
    seen: AtomicU64,
    resting: std::sync::atomic::AtomicBool,
}

/// One window's (or view's) part in display math: its own wake when a render finishes, its own
/// record of which finishes it has seen, and its say in when cached bitmaps may go. Keep one per
/// window; dropping it leaves.
pub struct Client(Arc<ClientState>);

impl Default for Client {
    fn default() -> Self {
        let state = Arc::new(ClientState::default());
        state.seen.store(GENERATION.load(Ordering::Acquire), Ordering::Relaxed);
        if CLIENTS.lock().is_ok_and(|mut list| {
            list.retain(|c| c.strong_count() > 0);
            list.push(Arc::downgrade(&state));
            RESTING_ALL.swap(false, Ordering::AcqRel)
        }) { resume_from_rest(); }
        Self(state)
    }
}

impl Client {
    /// This window's waker, called when a background render finishes.
    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut w) = self.0.waker.lock() {
            *w = Some(waker);
        }
    }

    /// True once after renders finished since this window last asked: its view should commit, so
    /// rows that drew those sources (and only those, [`version`]) build again. Also sends renders a
    /// full worker queue held back.
    pub fn changed(&self) -> bool {
        pump_waiting();
        let now = GENERATION.load(Ordering::Acquire);
        self.0.seen.swap(now, Ordering::AcqRel) != now
    }

    /// This window shows math again (after [`Client::rest`]).
    pub fn hold(&self) {
        self.0.resting.store(false, Ordering::Release);
        if CLIENTS.lock().is_ok_and(|_guard| RESTING_ALL.swap(false, Ordering::AcqRel)) { resume_from_rest(); }
    }

    /// This window shows no math now. Cached bitmaps go only once every window rests: another
    /// window's rows still draw them.
    pub fn rest(&self) {
        self.0.resting.store(true, Ordering::Release);
        let all_rest = CLIENTS.lock().is_ok_and(|mut list| {
            let mut all = true;
            list.retain(|weak| {
                let Some(client) = weak.upgrade() else { return false };
                all &= client.resting.load(Ordering::Acquire);
                true
            });
            RESTING_ALL.store(all, Ordering::Release);
            all
        });
        if all_rest {
            let (mut dropped_bitmaps, mut cleared_timed_out, mut still_resting) = (Vec::new(), false, false);
            if let Ok(mut guard) = cache().lock() && RESTING_ALL.load(Ordering::Acquire) {
                (dropped_bitmaps, cleared_timed_out) = guard.take_bitmaps();
                for job in &mut guard.waiting { job.retries = 0; }
                let MathCache { entries, finished, .. } = &mut *guard;
                let kept: std::collections::HashSet<(&str, bool)> =
                    entries.keys().map(|k| (k.src.as_ref(), k.display)).collect();
                finished.retain(|sk| kept.contains(&(sk.src.as_ref(), sk.display)));
                still_resting = true;
            }
            drop(dropped_bitmaps);
            if cleared_timed_out { BASE_URL_EPOCH.fetch_add(1, Ordering::Release); }
            if still_resting {
                cache::prune_waiting_reloads();
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                sandbox::request_rest();
                raster::clear_font_store();
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // `Client` is `!Clone`, so dropping it always ends this window's lease even if
        // `notify_clients` momentarily holds an upgraded `Arc<ClientState>`.
        let waker = self.0.waker.lock().ok().and_then(|mut w| w.take());
        drop(waker);
        self.rest();
    }
}

type PendingMath = Vec<(MathSrcKey, u64)>;

/// Builds `f` (a row of a host's own memo, under its `key`), noting which display math it drew
/// that is still rendering, for [`version`].
pub fn collect<R>(key: &str, f: impl FnOnce() -> R) -> R {
    collect::collect(key, f)
}

/// Global math-readiness version for windowed callers running outside any [`collect`] scope.
pub(crate) fn generation() -> u64 {
    combine_version(GENERATION.load(Ordering::Acquire), BASE_URL_EPOCH.load(Ordering::Acquire))
}

#[inline]
fn combine_version(row_ver: u64, base_url_epoch: u64) -> u64 {
    if base_url_epoch == 0 { row_ver } else { row_ver.wrapping_add(base_url_epoch.rotate_left(32)) }
}

fn version_with_epoch(key: &str, base_url_epoch: u64) -> u64 {
    let runtime_id = rune::current_runtime_id();
    let cur_gen = GENERATION.load(Ordering::Acquire);
    let row_ver = rows_slot().borrow_mut().version_with_gen(runtime_id, key, cur_gen, |waiting| {
        let Some(c) = CACHE.get() else { return false };
        c.lock().is_ok_and(|guard| guard.finished.advance(waiting))
    });
    combine_version(row_ver, base_url_epoch)
}

/// The display-math version of the row [`collect`] built under `key`, for the host memo's key: it
/// moves only when a source that row drew while it was still rendering finishes (or when
/// [`set_web_math_base_url`] resets a previously loaded/failed browser math asset bundle). A
/// bitmap leaving the cache never moves it.
pub fn version(key: &str) -> u64 {
    version_with_epoch(key, BASE_URL_EPOCH.load(Ordering::Acquire))
}

#[cfg(test)]
fn finish_job(key: MathKey, rendered: Option<raster::Rasterized>) {
    let outcome = rendered.map_or(RenderOutcome::Failed, RenderOutcome::Ready);
    finish_job_outcome(key, 0.0, Color::BLACK, 1.0, outcome, cache::MAX_TIMEOUT_RETRIES);
}

fn finish_job_outcome(key: MathKey, em_pt: f32, ink: Color, scale: f32, outcome: RenderOutcome, retries: u8) {
    let (mut queued_retry, mut changed) = (false, true);
    let mut entry = match outcome {
        RenderOutcome::Ready(r) => Some(CacheEntry::Ready(RenderedMath {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed), pixels: r.pixels, width_pt: r.width_pt,
            height_pt: r.height_pt, baseline_pt: r.baseline_pt, margin_pt: r.margin_pt, byte_len: r.byte_len,
        })),
        RenderOutcome::Failed => Some(CacheEntry::Failed),
        RenderOutcome::TimedOut => None,
    };
    let evicted = if let Ok(mut guard) = cache().lock() {
        let src_key = key.src_key();
        match entry.take() {
            None if !matches!(guard.entries.get(&key).map(|c| &c.entry), Some(CacheEntry::Pending)) => {
                changed = false;
                Vec::new()
            }
            None if RESTING_ALL.load(Ordering::Acquire) => {
                guard.remove_entry(&key);
                guard.finished.record(src_key);
                Vec::new()
            }
            None if retries < cache::MAX_TIMEOUT_RETRIES && guard.waiting.len() < MAX_WAITING => {
                if !guard.waiting.iter().any(|w| w.key == key) {
                    guard.waiting.push_back(Waiting { key, em_pt, ink, scale, retries: retries.saturating_add(1) });
                }
                queued_retry = true;
                Vec::new()
            }
            None => {
                let ev = if retries < cache::MAX_TIMEOUT_RETRIES { guard.remove_entry(&key); Vec::new() }
                    else { guard.insert_returning_evicted(key, CacheEntry::TimedOut) };
                guard.finished.record(src_key);
                ev
            }
            Some(e) if matches!(e, CacheEntry::Ready(_)) && RESTING_ALL.load(Ordering::Acquire) => {
                guard.remove_entry(&key);
                guard.finished.record(src_key);
                entry = Some(e);
                Vec::new()
            }
            Some(e) => { let ev = guard.insert_returning_evicted(key, e); guard.finished.record(src_key); ev }
        }
    } else { Vec::new() };
    drop((evicted, entry));
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if !queued_retry { pump_waiting(); } else { cache::drain_waiting_reloads_native(); }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = queued_retry;
    if changed { notify_clients(); }
}

fn notify_clients() {
    GENERATION.fetch_add(1, Ordering::Release);
    let clients: Vec<Arc<ClientState>> =
        CLIENTS.lock().map(|list| list.iter().filter_map(std::sync::Weak::upgrade).collect()).unwrap_or_default();
    for client in clients {
        let waker = client.waker.lock().ok().and_then(|w| w.clone());
        if let Some(w) = waker {
            w();
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn read_stamped_math_urls() -> (Option<String>, Option<String>) {
    let Some(window) = web_sys::window() else {
        return (None, None);
    };
    let Ok(map) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("__runeAssetUrls")) else {
        return (None, None);
    };
    if !map.is_object() {
        return (None, None);
    }
    let read = |key: &str| {
        js_sys::Reflect::get(&map, &wasm_bindgen::JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_string())
    };
    (read("math/ratex-math.wasm.deflate"), read("math/katex-fonts.pack.deflate"))
}

/// Marks every render buffered in `MathCache::waiting` as `Failed` (called on browser `wasm32`
/// when lazy asset fetching fails so no `Pending` entries remain stuck in the cache).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn fail_waiting() {
    let (waiting, reloads): (Vec<Waiting>, Vec<_>) =
        CACHE.get().and_then(|c| c.lock().ok().map(|mut g| (g.waiting.drain(..).collect(), g.take_waiting_reloads()))).unwrap_or_default();
    for item in reloads { item.target.rearm_gpu_only_reload(); }
    for job in waiting {
        finish_job_outcome(job.key, job.em_pt, job.ink, job.scale, RenderOutcome::Failed, job.retries);
    }
}

/// Sets the base URL used on browser `wasm32` targets to lazily fetch `ratex-math.wasm.deflate`
/// and `katex-fonts.pack.deflate` on the first math render (defaults to `"math/"`).
///
/// Has no effect on native targets, which embed both assets directly.
pub fn set_web_math_base_url(base_url: impl AsRef<str>) {
    set_web_math_base_url_inner(base_url.as_ref());
}

fn set_web_math_base_url_inner(base_url: &str) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let outcome = web_worker::set_base_url(base_url);
        if outcome.changed {
            raster::clear_font_store();
            let cleared_failed =
                CACHE.get().and_then(|c| c.lock().ok().map(|mut guard| guard.clear_failed())).unwrap_or(false);
            if outcome.had_prior_state || cleared_failed {
                BASE_URL_EPOCH.fetch_add(1, Ordering::Release);
                notify_clients();
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _ = base_url;
}

/// Sends what a full queue held back while it has room (on the UI thread: the web worker's queue
/// lives there).
fn pump_waiting() {
    while !RESTING_ALL.load(Ordering::Acquire) {
        let Some(job) = CACHE.get().and_then(|c| c.lock().ok()?.waiting.pop_front()) else { break };
        if !send(job.key.clone(), job.em_pt, job.ink, job.scale, job.retries) {
            if let Ok(mut guard) = cache().lock() {
                guard.waiting.push_front(job);
            }
            return;
        }
    }
    cache::pump_waiting_reloads();
}

fn send(key: MathKey, em_pt: f32, ink: Color, scale: f32, retries: u8) -> bool {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    return sandbox::enqueue(key, em_pt, ink, scale, retries);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    return web_worker::enqueue(key, em_pt, ink, scale, retries);
}

/// Whether a fenced code block's info-string language names display math (`latex` or `math`),
/// matching `anomalyco/opencode`'s `isMathFence` (`packages/ui/src/context/marked-parser.tsx`).
pub fn is_math_fence(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("latex") || l.eq_ignore_ascii_case("math"))
}

/// Fast ASCII check for whether `src` might contain a `latex` or `math` code fence (used to
/// avoid invalidating whole-doc/row memos on documents that have no math fences).
pub fn may_have_math_fence(src: &str) -> bool {
    if !src.contains("```") && !src.contains("~~~") {
        return false;
    }
    let b = src.as_bytes();
    b.windows(5).any(|w| w.eq_ignore_ascii_case(b"latex"))
        || b.windows(4).any(|w| w.eq_ignore_ascii_case(b"math"))
}

/// Fast check for whether `src` might hold any math: a `latex` or `math` fence, or the `$`,
/// `\(` or `\[` that inline math and display paragraphs open with. Hosts that memoise rows of
/// Markdown use it to tell which rows ask the math cache (see [`collect`] and [`version`]).
pub fn may_have_math(src: &str) -> bool {
    may_have_inline_math(src) || may_have_math_fence(src)
}

pub(crate) fn may_have_inline_math(src: &str) -> bool {
    src.contains('$') || src.contains("\\(") || src.contains("\\[")
}

/// Extracts `(trimmed_tex, display)` from inline math as written (`$…$`, `\(…\)`, `$$…$$`,
/// `\[…\]`) with zero allocation: `$$` and `\[` keep display style, the others set text style
/// (`display = false`), as KaTeX's inline mode does.
fn inline_tex(raw: &str) -> Option<(&str, bool)> {
    let (tex, display) = if let Some(t) = raw.strip_prefix("$$").and_then(|t| t.strip_suffix("$$")) {
        (t, true)
    } else if let Some(t) = raw.strip_prefix("\\[").and_then(|t| t.strip_suffix("\\]")) {
        (t, true)
    } else if let Some(t) = raw.strip_prefix("\\(").and_then(|t| t.strip_suffix("\\)")) {
        (t, false)
    } else {
        (raw.strip_prefix('$').and_then(|t| t.strip_suffix('$'))?, false)
    };
    let tex = tex.trim();
    (!tex.is_empty()).then_some((tex, display))
}

/// [`poll_or_enqueue`] for inline math as written (`raw`, delimiters and all) at `body_pt`.
pub(crate) fn poll_inline(raw: &str, body_pt: f32, ink: Color, scale: f32) -> MathStatus {
    match inline_tex(raw) {
        Some((tex, display)) => poll_or_enqueue_styled(tex, display, body_pt, ink, scale),
        None => MathStatus::Failed,
    }
}

/// Whether `source` currently has a ready rendered display-style math bitmap in the cache (used by
/// `Markdown::find` so conversation search skips rendered fenced math without skipping fallback
/// code or conflating an inline `$x$` render with a display `$$x$$` fence).
pub(crate) fn is_rendered(source: &str) -> bool {
    is_rendered_styled(source, true)
}

#[cfg(test)]
pub(super) fn is_rendered_inline(source: &str) -> bool {
    is_rendered_styled(source, false)
}

fn is_rendered_styled(source: &str, display: bool) -> bool {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(c) = CACHE.get() else {
        return false;
    };
    c.lock()
        .ok()
        .is_some_and(|guard| guard.is_rendered_styled(trimmed, display))
}

/// Looks up `(source, body_pt, ink, scale)` without blocking the UI thread, enqueueing a
/// background render on the first miss. A source still rendering is noted for the row being
/// built ([`collect`]).
pub(crate) fn poll_or_enqueue(source: &str, body_pt: f32, ink: Color, scale: f32) -> MathStatus {
    poll_or_enqueue_styled(source, true, body_pt, ink, scale)
}

fn poll_or_enqueue_styled(source: &str, display: bool, body_pt: f32, ink: Color, scale: f32) -> MathStatus {
    let trimmed = source.trim();
    let wire_len = trimmed.len().saturating_add(if display { 0 } else { TEXTSTYLE_PREFIX.len() });
    if trimmed.is_empty() || wire_len > MAX_INPUT_BYTES {
        return MathStatus::Failed;
    }
    let Some(lookup) = BorrowedMathKey::new(trimmed, display, body_pt, ink, scale) else {
        return MathStatus::Failed;
    };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if web_worker::assets_failed() {
        return MathStatus::Failed;
    }
    pump_waiting();
    let commit = rune::commit_generation();
    enum Outcome {
        Hit(MathStatus),
        Miss(MathKey),
    }
    let (outcome, seen, evicted) = {
        let Ok(mut guard) = cache().lock() else { return MathStatus::Failed };
        guard.commit = guard.commit.max(commit);
        // Read with the status, so a render finishing before the row's build ends still moves it.
        let seen = guard.finished.get(trimmed, display);
        if let Some(status) = guard.hit_borrowed(&lookup, commit) {
            (Outcome::Hit(status), seen, Vec::new())
        } else if RESTING_ALL.load(Ordering::Acquire) {
            (Outcome::Hit(MathStatus::Pending), seen, Vec::new())
        } else {
            let key = lookup.to_owned_key();
            let evicted = guard.insert_returning_evicted(key.clone(), CacheEntry::Pending);
            (Outcome::Miss(key), seen, evicted)
        }
    };
    drop(evicted);
    let (status, pending_src) = match outcome {
        Outcome::Hit(status) => (status, None),
        Outcome::Miss(key) => {
            let status = if send(key.clone(), body_pt, ink, scale, 0) {
                MathStatus::Pending
            } else {
                // The queue is full: the render waits its turn (still Pending), or, past that, this build
                // shows the code and the next build of the row asks again.
                let Ok(mut guard) = cache().lock() else { return MathStatus::Failed };
                if !RESTING_ALL.load(Ordering::Acquire) && guard.waiting.len() < MAX_WAITING {
                    guard.waiting.push_back(Waiting { key: key.clone(), em_pt: body_pt, ink, scale, retries: 0 });
                    MathStatus::Pending
                } else {
                    guard.remove_entry(&key);
                    MathStatus::Failed
                }
            };
            (status, Some(key.src))
        }
    };
    if matches!(status, MathStatus::Pending) {
        collect::note_pending(pending_src, trimmed, display, seen);
    }
    status
}

/// Builds the display-math element for a ready `RenderedMath` inside `style`, honouring
/// `avail_width`, `scroll_wide`, and `wide_fade`.
pub(crate) fn view(
    source: &str,
    rendered: &RenderedMath,
    wide_fade: f32,
    avail_width: Option<f32>,
    scroll_wide: bool,
) -> El {
    let img = el()
        .key("math")
        .role("img")
        .label(source.trim().to_owned())
        .size(rendered.width_pt, rendered.height_pt)
        .pixels(&rendered.pixels);
    let needs_scroll = match avail_width.filter(|w| w.is_finite() && *w >= 0.0) {
        Some(avail) => rendered.width_pt > avail,
        None => scroll_wide,
    };
    if !needs_scroll {
        return col()
            .dir(Direction::Ltr)
            .w_full()
            .py(DISPLAY_PAD_Y)
            .center()
            .child(img);
    }
    let mut scroller = col().key("scroll").w_full().scroll_x();
    if wide_fade.is_finite() && wide_fade > 0.0 {
        scroller = scroller.scroll_edge_fade(wide_fade);
    }
    col()
        .dir(Direction::Ltr)
        .w_full()
        .py(DISPLAY_PAD_Y)
        .child(scroller.child(img))
}

/// Serializes tests that inspect process-wide math `FONTS` / `WORKER` state.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn font_test_lock() -> &'static Mutex<()> {
    &raster::FONT_TEST_LOCK
}

/// Drains and hibernates the global math worker and clears `FONTS` before releasing `font_test_lock`.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn hibernate_worker_for_test() {
    sandbox::hibernate_for_test();
    raster::clear_font_store();
}

/// Inserts a `Pending` cache entry without enqueueing a worker job, for deterministic unit tests.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn insert_pending_inline_for_test(raw: &str, body_pt: f32, ink: Color, scale: f32) {
    let Some((tex, display)) = inline_tex(raw) else { return };
    let Some(key) = BorrowedMathKey::new(tex, display, body_pt, ink, scale).map(|k| k.to_owned_key()) else { return };
    let evicted = cache().lock().ok().map(|mut guard| guard.insert_returning_evicted(key, CacheEntry::Pending));
    drop(evicted);
}

/// Synchronously populates [`poll_inline`]'s cache entry for deterministic unit tests.
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn warm_inline_for_test(raw: &str, body_pt: f32, ink: Color, scale: f32) {
    let Some((tex, display)) = inline_tex(raw) else { return };
    let Some(key) = BorrowedMathKey::new(tex, display, body_pt, ink, scale).map(|k| k.to_owned_key()) else { return };
    let ratex_input = key.ratex_tex();
    let rendered = eval_wire_for_proof(&ratex_input).and_then(|bytes| {
        let dl = wire::decode(&bytes)?;
        raster::rasterize_with_reload(&dl, body_pt, ink, scale, &key)
    });
    RESTING_ALL.store(false, Ordering::Release);
    finish_job(key, rendered);
}

/// Synchronous host-sandbox helper for external proof/fuzz harnesses (never called from the UI).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn eval_wire_for_proof(source: &str) -> Option<Vec<u8>> {
    rune_core::tls::thread_local! {
        // Reusable Wasmi sandbox for external proof/fuzz harnesses; never called from UI views.
        static PROOF_SB: std::cell::RefCell<Option<sandbox::Sandbox>> = const { std::cell::RefCell::new(None) };
    }
    PROOF_SB.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = sandbox::Sandbox::new();
        }
        slot.as_mut()?.eval_wire(source.trim())
    })
}
