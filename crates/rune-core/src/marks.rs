//! Launch and quit marks: when the process reached each step Rune takes on the way to a
//! window's first frame and out of the last one, for an app that writes a launch trace or
//! guards its launch time. Each name keeps the first time it was reached: the event loop
//! starting, the first window made, the GPU's adapter, device and surface, the renderer's
//! pipelines, the text system's fonts, the first frame built, encoded, presented and shown, then
//! the quit starting, its hooks, the windows closing and hiding, the GPU going with them and the
//! loop ending. Beside them, a few totals for everything before the first frame presents:
//! glyphs rasterised and the time it took ([`metrics`]), and which uber shader was built
//! ([`notes`]).
//!
//! Recording costs a lock the first time a name is reached and nothing after; the totals stop
//! once the first frame presents.
//!
//! ## Launch marks and what an app can move
//!
//! Pair [`marks()`] with `rune::process_age()` (captured at the start of `main`) to split launch
//! time between the OS/framework and the app's own code:
//!
//! - **Event loop & OS start (framework / OS):**
//!   - `loop.built`: winit's `EventLoop::build()` finished (on macOS, `NSApplication.shared`).
//!     Call `rune::prewarm_gpu()` first in `main` so GPU setup runs beside it.
//!   - `loop.run`: entered `event_loop.run_app`.
//!   - `loop.resumed`: `ApplicationHandler::resumed` entered (on macOS, after
//!     `-[NSApplication finishLaunching]` completes Launch Services and Dock handoff by default;
//!     `RUNE_WINDOW_BEFORE_LAUNCH=1` opts bundled apps into `applicationWillFinishLaunching:`
//!     for benchmarking only). Not movable by the app.
//! - **App state, fonts & setup (app-controlled):**
//!   - `text.begin` → `text.fonts`: `TextSystem::for_window` loading built-in or `AppSpec::fonts`
//!     fonts (after `AppSpec::init`, which runs between `loop.resumed` and `text.begin`).
//!   - `app.setup` → `app.setup.done`: `AppSpec::setup`. Move slow work (network, indexing, status
//!     items, secondary windows) out of `init`/`setup` into `App::on_ready`.
//! - **Native window & chrome (framework / OS):**
//!   - `window.create`: `Host::try_create` entered.
//!   - `window.native`: `event_loop.create_window` finished (`NSWindow` + view / `HWND` / X11 or
//!     Wayland surface). Framework/OS cost.
//!   - `window.frame_installed`, `window.framed`, `window.a11y`: native frame/titlebar setup,
//!     initial visibility/cloaking, and accessibility adapter installation.
//! - **GPU & surface (framework / OS; app can prewarm or pick `CpuFirst`):**
//!   - `gpu.begin`, `gpu.instance`, `gpu.adapter`, `gpu.device`, `gpu.surface`, `renderer.begin`,
//!     `renderer.ready` (and `gpu.window.*` on CPU-first background GPU handover).
//!   - `window.created`: right before `App::on_window` / `WindowSpec::on_created` callbacks run;
//!     work inside those callbacks is app-controlled and delays the first frame.
//! - **First frame (mixed):**
//!   - `frame.first.build`: first `view` build and layout commit (app-controlled: keep the initial
//!     tree small and use `App::layout_seed` when the first view reads layout rects).
//!   - `frame.first.encoded`, `frame.first.presented` (or `frame.first.layout`, `frame.first.masks`,
//!     `frame.first.painted`, `frame.first.cpu` on CPU-first), `frame.first.ime` (macOS post-frame
//!     IME sync), `frame.first.gpu_done`, `frame.first.on_display` (real display timestamp when
//!     reported by Metal or Wayland `wp_presentation`), `text.complete`, `window.uncovered` /
//!     `window.shown`.
//! - **After the first frame (opt-in startup spans):** `startup.<step>.begin` /
//!   `startup.<step>.end` pairs and outcome notes for each step a window takes once its first
//!   frame is up, and `startup.input.first`. See [`spans()`] and [`record_spans`].

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use crate::time::Instant;

mod spans;
pub use spans::{
    Span, first_input, next_span, pair_spans, record_spans, span_end, span_note, span_start, spans,
    spans_on, timed,
};

#[derive(Default)]
struct Book {
    marks: Vec<(&'static str, Instant)>,
    metrics: Vec<(&'static str, u64)>,
    notes: Vec<(&'static str, &'static str)>,
}

#[derive(Default)]
struct LocalStore {
    book: Book,
    totals_done: bool,
    missed: bool,
    text_complete: bool,
    input_ready: bool,
    on_display: bool,
    key_arrived: bool,
    key_handled: bool,
    press_arrived: bool,
    press_handled: bool,
    spans: bool,
    first_input: bool,
}

static BOOK: Mutex<Book> = Mutex::new(Book { marks: Vec::new(), metrics: Vec::new(), notes: Vec::new() });
/// Totals stop at the first presented frame.
static TOTALS_DONE: AtomicBool = AtomicBool::new(false);
static TEST_SCOPES: AtomicUsize = AtomicUsize::new(0);

crate::tls::thread_local! {
    static LOCAL: RefCell<Option<LocalStore>> = const { RefCell::new(None) };
}

#[inline]
fn with_local<R>(f: impl FnOnce(&mut LocalStore) -> R) -> Option<R> {
    if TEST_SCOPES.load(Ordering::Relaxed) == 0 {
        return None;
    }
    LOCAL.with(|slot| slot.borrow_mut().as_mut().map(f))
}

/// Isolates launch marks, metrics, notes, and one-shot flags on the current thread for the
/// lifetime of the guard, preventing parallel tests from interfering through the process-global
/// store.
#[doc(hidden)]
#[must_use = "hold the returned TestScope for the duration of the marks test"]
pub struct TestScope {
    prev: Option<LocalStore>,
}

/// Installs a fresh thread-local launch-marks store until the returned [`TestScope`] drops.
#[doc(hidden)]
pub fn test_scope() -> TestScope {
    TEST_SCOPES.fetch_add(1, Ordering::AcqRel);
    let prev = LOCAL.with(|slot| slot.borrow_mut().replace(LocalStore::default()));
    TestScope { prev }
}

impl Drop for TestScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        LOCAL.with(|slot| *slot.borrow_mut() = prev);
        TEST_SCOPES.fetch_sub(1, Ordering::AcqRel);
    }
}

fn book() -> std::sync::MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

fn record_mark(book: &mut Book, name: &'static str, at: Instant) {
    if !book.marks.iter().any(|(n, _)| *n == name) {
        book.marks.push((name, at));
        // A page's marks are the browser's too: its performance timeline and DevTools show them.
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        page_mark(name);
    }
}

/// Records `name` at now, unless it was reached before. An app marks its own steps here too.
pub fn mark(name: &'static str) {
    mark_at(name, crate::time::now());
}

/// Records `name` at `at`, unless it was reached before. Use this when a step's real timestamp
/// arrives asynchronously (for example `frame.first.on_display` from a presentation handler).
pub fn mark_at(name: &'static str, at: Instant) {
    if with_local(|s| record_mark(&mut s.book, name, at)).is_some() {
        return;
    }
    let mut book = book();
    record_mark(&mut book, name, at);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn page_mark(name: &str) {
    use wasm_bindgen::JsCast;
    let Ok(performance) = js_sys::Reflect::get(&js_sys::global(), &"performance".into()) else { return };
    let Ok(mark) = js_sys::Reflect::get(&performance, &"mark".into()) else { return };
    if let Some(mark) = mark.dyn_ref::<js_sys::Function>() { mark.call1(&performance, &name.into()).ok(); }
}

/// [`mark`] behind a flag of the call site's own, for a step that runs every frame.
#[doc(hidden)]
pub fn mark_once(flag: &AtomicBool, name: &'static str) {
    if !flag.swap(true, Ordering::Relaxed) {
        mark(name);
    }
}

/// Every mark so far, in the order they were first reached.
pub fn marks() -> Vec<(&'static str, Instant)> {
    with_local(|s| s.book.marks.clone()).unwrap_or_else(|| book().marks.clone())
}

/// Totals for the steps before the first presented frame: `text.glyphs` (glyphs rasterised or
/// queued for the GPU's fill), `text.gpu_fills` (of those, queued for the GPU's fill),
/// `text.raster_ns` (the UI thread's time rasterising them, in nanoseconds),
/// `text.outline_ns` (building the outline records Windfoil's masks are filled from),
/// `text.shaped` (texts shaped and broken into lines: layout cache misses) and `text.shape_ns`
/// (the UI thread's time doing it).
pub fn metrics() -> Vec<(&'static str, u64)> {
    with_local(|s| s.book.metrics.clone()).unwrap_or_else(|| book().metrics.clone())
}

/// What Rune chose on the way: `uber` names the uber shader the first renderer drew with,
/// `adapter` names the GPU adapter, and when a CPU-first frame falls back to the GPU
/// (`cpu_first.needs_gpu`), `cpu_first.needs_gpu` records the `NeedsGpu` variant name (plus
/// `cpu_first.needs_gpu.element` with the keyed element path when available).
pub fn notes() -> Vec<(&'static str, &'static str)> {
    with_local(|s| s.book.notes.clone()).unwrap_or_else(|| book().notes.clone())
}

/// Whether totals are still being kept (the first frame hasn't presented).
#[doc(hidden)]
pub fn counting() -> bool {
    with_local(|s| !s.totals_done).unwrap_or_else(|| !TOTALS_DONE.load(Ordering::Relaxed))
}

fn add_metric(book: &mut Book, name: &'static str, amount: u64) {
    match book.metrics.iter_mut().find(|(n, _)| *n == name) {
        Some((_, total)) => *total += amount,
        None => book.metrics.push((name, amount)),
    }
}

/// Adds `amount` to total `name` while totals are kept.
#[doc(hidden)]
pub fn add(name: &'static str, amount: u64) {
    if with_local(|s| if !s.totals_done { add_metric(&mut s.book, name, amount); }).is_some() {
        return;
    }
    if !counting() {
        return;
    }
    let mut book = book();
    add_metric(&mut book, name, amount);
}

/// Adds the time since `started` to total `name` (in nanoseconds) when it drops.
#[doc(hidden)]
pub struct Timed(Option<(&'static str, Instant)>);

impl Timed {
    /// Times until it drops, while totals are kept and `when` holds.
    #[doc(hidden)]
    pub fn start(name: &'static str, when: bool) -> Timed {
        Timed((when && counting()).then(|| (name, crate::time::now())))
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((name, started)) = self.0 {
            add(name, u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        }
    }
}

fn record_note(book: &mut Book, key: &'static str, value: &'static str) {
    if !book.notes.iter().any(|(k, _)| *k == key) {
        book.notes.push((key, value));
    }
}

/// Keeps `value` for `key`, the first one given.
#[doc(hidden)]
pub fn note(key: &'static str, value: &'static str) {
    if with_local(|s| record_note(&mut s.book, key, value)).is_some() {
        return;
    }
    let mut book = book();
    record_note(&mut book, key, value);
}

/// A glyph this frame draws found no room in the atlas, so the frame lacks it.
#[doc(hidden)]
pub fn text_missed() {
    if with_local(|s| s.missed = true).is_some() {
        return;
    }
    MISSED.store(true, Ordering::Relaxed);
}

static MISSED: AtomicBool = AtomicBool::new(false);
static TEXT_COMPLETE: AtomicBool = AtomicBool::new(false);
static INPUT_READY: AtomicBool = AtomicBool::new(false);
static ON_DISPLAY: AtomicBool = AtomicBool::new(false);

/// A frame presented: the first one marks `frame.first.presented` and stops the totals; the first
/// that drew every glyph it laid out marks `text.complete`. Returns whether this was the first
/// presented frame.
#[doc(hidden)]
pub fn presented() -> bool {
    if let Some((first, complete)) = with_local(|s| {
        let first = !std::mem::replace(&mut s.totals_done, true);
        let complete = !std::mem::replace(&mut s.missed, false)
            && !std::mem::replace(&mut s.text_complete, true);
        (first, complete)
    }) {
        if first {
            mark("frame.first.presented");
        }
        if complete {
            mark("text.complete");
        }
        return first;
    }
    let first = !TOTALS_DONE.swap(true, Ordering::Relaxed);
    if first {
        mark("frame.first.presented");
    }
    if !MISSED.swap(false, Ordering::Relaxed) {
        mark_once(&TEXT_COMPLETE, "text.complete");
    }
    first
}

/// Records the first presented drawable's real display time as `frame.first.on_display`.
/// Computes `at` lazily so subsequent frames only touch a single flag.
#[doc(hidden)]
pub fn on_display(at: impl FnOnce() -> Instant) {
    if let Some(first) = with_local(|s| !std::mem::replace(&mut s.on_display, true)) {
        if first {
            mark_at("frame.first.on_display", at());
        }
        return;
    }
    if !ON_DISPLAY.load(Ordering::Relaxed) && !ON_DISPLAY.swap(true, Ordering::Relaxed) {
        mark_at("frame.first.on_display", at());
    }
}

/// Whether `frame.first.on_display` has already been recorded for this process (or current test
/// scope).
#[doc(hidden)]
pub fn on_display_recorded() -> bool {
    with_local(|s| s.on_display).unwrap_or_else(|| ON_DISPLAY.load(Ordering::Relaxed))
}

static KEY_ARRIVED: AtomicBool = AtomicBool::new(false);
static KEY_HANDLED: AtomicBool = AtomicBool::new(false);
static PRESS_ARRIVED: AtomicBool = AtomicBool::new(false);
static PRESS_HANDLED: AtomicBool = AtomicBool::new(false);

/// The launch's first key press and first mouse button press: `input.key.arrived` and
/// `input.press.arrived` as the window hears them, `input.key.handled` and `input.press.handled`
/// as a frame runs them, so a trace says how long the first input waited.
#[doc(hidden)]
pub fn input_arrived(key: bool) {
    if let Some(record) = with_local(|s| {
        let slot = if key { &mut s.key_arrived } else { &mut s.press_arrived };
        !std::mem::replace(slot, true)
    }) {
        if record {
            mark(if key { "input.key.arrived" } else { "input.press.arrived" });
        }
        return;
    }
    if key { mark_once(&KEY_ARRIVED, "input.key.arrived") } else { mark_once(&PRESS_ARRIVED, "input.press.arrived") }
}

/// See [`input_arrived`].
#[doc(hidden)]
pub fn input_handled(key: bool) {
    if let Some(record) = with_local(|s| {
        let slot = if key { &mut s.key_handled } else { &mut s.press_handled };
        !std::mem::replace(slot, true)
    }) {
        if record {
            mark(if key { "input.key.handled" } else { "input.press.handled" });
        }
        return;
    }
    if key { mark_once(&KEY_HANDLED, "input.key.handled") } else { mark_once(&PRESS_HANDLED, "input.press.handled") }
}

/// The event loop is about to wait for input: after the first present, `input.ready`.
#[doc(hidden)]
pub fn loop_waits() {
    if let Some(record) = with_local(|s| s.totals_done && !std::mem::replace(&mut s.input_ready, true)) {
        if record {
            mark("input.ready");
        }
        return;
    }
    if !counting() {
        mark_once(&INPUT_READY, "input.ready");
    }
}

/// Whether `key` has a note.
#[doc(hidden)]
pub fn noted(key: &'static str) -> bool {
    with_local(|s| s.book.notes.iter().any(|(k, _)| *k == key))
        .unwrap_or_else(|| book().notes.iter().any(|(k, _)| *k == key))
}

#[cfg(test)]
#[path = "marks_tests.rs"]
mod tests;
