//! Debug-only warnings for app code that works but runs slow: a `virtualize` list that builds
//! every row to mount a few, a callback that blocks the main thread, a `poll` that says it
//! changed what shows when nothing did, a window that keeps drawing while idle, a slow first
//! frame, something that commits the view on most frames of a scroll, an app stepping its own
//! scroll glide, disabled-feature silent fallbacks (`virtual-list` off on virtualized containers
//! or `retained-paint` off on blinking text carets), and (mistakes rather than slowness) a `memo`
//! whose root already had another
//! key, a `memo` id reused in the same view build, `reveal_selected` on a `virtual_rows`
//! list, or a `live_text` binding dropped on an incompatible element. Each warns once per site,
//! on stderr; `RUNE_PERF_WARN=0` silences them. Release builds
//! contain none of it. `budget` is the exception: an opt-in line per slow commit, in any build.

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod budget;
#[cfg(debug_assertions)]
#[doc(hidden)] pub mod commits;
#[cfg(debug_assertions)]
#[doc(hidden)] pub mod idle;
#[doc(hidden)] pub mod launch;
#[cfg(any(feature = "tooling", feature = "devtools", debug_assertions, test, feature = "test-hooks"))]
#[doc(hidden)] pub mod runq;

#[cfg(debug_assertions)]
#[doc(hidden)] pub use commits::CommitMeter;
#[cfg(debug_assertions)]
#[doc(hidden)] pub use idle::{Drawn, IdleMeter};

#[cfg(debug_assertions)]
use crate::time::Instant;
#[cfg(debug_assertions)]
use std::sync::{Mutex, OnceLock};

/// Blocked wall time (ms; time waiting for a core doesn't count) a callback may take before it warns, and how many times its CPU time
/// that wall time must also be. A callback that computes for 50 ms is slow but not blocked.
#[cfg(debug_assertions)]
#[doc(hidden)] pub const STALL_MS: f64 = 8.0;
#[cfg(debug_assertions)]
#[doc(hidden)] pub const STALL_CPU_RATIO: f64 = 4.0;

/// Rows a `virtualize` list must build, and how many times what it mounts, before it warns.
#[cfg(debug_assertions)]
#[doc(hidden)] pub const OVERBUILD_ROWS: usize = 200;
#[cfg(debug_assertions)]
#[doc(hidden)] pub const OVERBUILD_RATIO: usize = 4;

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn enabled_for(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn enabled() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(on) = FAKE_ENABLED.get() { return on; }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        rune_host::app::ensure_host_hooks();
        enabled_for(rune_core::env::var_os("RUNE_PERF_WARN").as_deref())
    })
}

/// Initializes the cached `RUNE_PERF_WARN` flag up front so the first timed callback does not
/// heap-allocate while reading the environment variable, and starts Windows' thread cycle-rate
/// calibration early without waiting.
#[cfg(debug_assertions)]
#[inline(always)]
#[doc(hidden)] pub fn warm() {
    rune_host::app::ensure_host_hooks();
    #[cfg(debug_assertions)]
    {
        let _ = enabled();
        #[cfg(windows)]
        if enabled() {
            let _ = crate::frame::host_clock::cycles_per_ns();
        }
    }
}

/// Prints `message` the first time `site` warns.
#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn warn_once(site: String, message: impl FnOnce() -> String) {
    let mut message = Some(message);
    warn_once_dyn(site, &mut || message.take().expect("warn_once message runs once")());
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn warn_once_dyn(site: String, message: &mut dyn FnMut() -> String) {
    // Keys are labels built here from the app's own node paths and call sites, never external input.
    static WARNED: Mutex<Option<rune_core::fx::FxHashSet<String>>> = Mutex::new(None);
    #[cfg(any(test, feature = "test-hooks"))]
    let site = format!("{:?} {site}", std::thread::current().id());
    if !enabled() || !WARNED.lock().unwrap().get_or_insert_default().insert(site) { return }
    let message = format!("rune: {}. (debug builds only; RUNE_PERF_WARN=0 silences)", message());
    #[cfg(any(test, feature = "test-hooks"))]
    LOG.with_borrow_mut(|log| log.push(message.clone()));
    eprintln!("{message}");
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The warnings this thread printed since the last call.
#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[doc(hidden)] pub fn take_log() -> Vec<String> {
    rune_host::app::ensure_host_hooks();
    LOG.take()
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static FAKE_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Overrides `enabled()` on this thread until dropped, so tests can verify `RUNE_PERF_WARN=0`
/// without racing the process-wide `OnceLock`.
#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[doc(hidden)] pub struct FakeEnabled {
    #[doc(hidden)] pub previous: Option<bool>,
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
impl FakeEnabled {
    #[doc(hidden)] pub fn new(on: bool) -> Self {
        rune_host::app::ensure_host_hooks();
        Self { previous: FAKE_ENABLED.replace(Some(on)) }
    }
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
impl Drop for FakeEnabled {
    fn drop(&mut self) {
        FAKE_ENABLED.set(self.previous);
    }
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct FakeSample {
    #[doc(hidden)] pub wall_ms: f64,
    #[doc(hidden)] pub cpu_ms: Option<f64>,
    #[doc(hidden)] pub wait_ms: Option<f64>,
    #[doc(hidden)] pub major_faults: Option<u64>,
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static FAKE_STALL: std::cell::Cell<Option<FakeSample>> = const { std::cell::Cell::new(None) };
}

/// Replaces `Stall`'s wall, CPU, run-queue and major page-fault readings on this thread with
/// synthetic counters until dropped, so tests do not depend on OS scheduling or host load.
#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[doc(hidden)] pub struct FakeStallClock {
    #[doc(hidden)] pub previous: Option<FakeSample>,
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
impl FakeStallClock {
    #[doc(hidden)] pub fn new() -> Self {
        rune_host::app::ensure_host_hooks();
        let previous = FAKE_STALL.replace(Some(FakeSample {
            wall_ms: 0.0,
            cpu_ms: Some(0.0),
            wait_ms: Some(0.0),
            major_faults: Some(0),
        }));
        Self { previous }
    }

    #[doc(hidden)] pub fn advance(wall_ms: f64, cpu_ms: f64, wait_ms: Option<f64>) {
        Self::advance_with_major_faults(wall_ms, cpu_ms, wait_ms, 0);
    }

    #[doc(hidden)] pub fn advance_with_major_faults(
        wall_ms: f64,
        cpu_ms: f64,
        wait_ms: Option<f64>,
        major_faults: u64,
    ) {
        FAKE_STALL.with(|cell| {
            if let Some(mut sample) = cell.get() {
                sample.wall_ms += wall_ms;
                sample.cpu_ms = sample.cpu_ms.map(|a| a + cpu_ms);
                sample.wait_ms = match (sample.wait_ms, wait_ms) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
                sample.major_faults = sample.major_faults.map(|n| n.saturating_add(major_faults));
                cell.set(Some(sample));
            }
        });
    }

    #[doc(hidden)] pub fn advance_without_major_faults(wall_ms: f64, cpu_ms: f64, wait_ms: Option<f64>) {
        FAKE_STALL.with(|cell| {
            if let Some(mut sample) = cell.get() {
                sample.wall_ms += wall_ms;
                sample.cpu_ms = sample.cpu_ms.map(|a| a + cpu_ms);
                sample.wait_ms = match (sample.wait_ms, wait_ms) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
                sample.major_faults = None;
                cell.set(Some(sample));
            }
        });
    }

    #[doc(hidden)] pub fn advance_without_cpu(wall_ms: f64) {
        FAKE_STALL.with(|cell| {
            if let Some(mut sample) = cell.get() {
                sample.wall_ms += wall_ms;
                sample.cpu_ms = None;
                cell.set(Some(sample));
            }
        });
    }
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
impl Drop for FakeStallClock {
    fn drop(&mut self) {
        FAKE_STALL.set(self.previous);
    }
}

/// A `virtualize` list at `path`, set up at `site`, was handed `built` rows and mounts
/// `mounted` of them.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn overbuilt(path: &str, site: Option<&std::panic::Location>, built: usize, mounted: usize) {
    if built <= OVERBUILD_ROWS || built <= OVERBUILD_RATIO * mounted { return }
    let site = site.map_or_else(String::new, |s| format!(" (.virtualize at {s})"));
    warn_once(format!("overbuild {path}"), || format!(
        "virtualized list {path:?}{site} built {built} rows to mount {mounted}: build only the \
         mounted rows with `.virtual_rows(count, estimated_row_height, key, build)`"
    ));
}

/// A virtual list or `virtual_items` container at `path`, set up at `site`, ran with the
/// `virtual-list` feature disabled (outside unit-test builds).
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn virtual_list_feature_disabled(
    path: &str,
    site: Option<&std::panic::Location>,
    lazy: bool,
) {
    let site = site.map_or_else(String::new, |s| format!(" (at {s})"));
    let effect = if lazy {
        "builds no rows or items"
    } else {
        "is not windowed and mounts every row"
    };
    warn_once(format!("virtual-list-disabled {path}"), || format!(
        "virtual list {path:?}{site} {effect} because the `virtual-list` feature is disabled: \
         enable `virtual-list` on `rune` (turned off by `default-features = false`)"
    ));
}

/// A focused text field's caret blink fell back to a full paint build because the
/// `retained-paint` feature is disabled (outside unit-test builds).
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn retained_paint_caret_blink_fallback() {
    warn_once("retained-paint-caret-blink".to_owned(), || {
        "focused text caret blink triggered a full paint build because the `retained-paint` \
         feature is disabled: enable `retained-paint` (and `partial-damage` for partial GPU \
         redraws) on `rune` (turned off by `default-features = false`)"
            .to_owned()
    });
}

/// A virtual list at `path` shifted its window on a scroll-only commit (`CommitWhy::VIRTUAL`)
/// but could not take the cheap remount path, forcing a full view rebuild.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn virtual_remount_fallback(path: &str, reason: &str) {
    warn_once(format!("remount-fallback {path}"), || format!(
        "virtual list {path:?} forced a full view rebuild on scroll instead of remounting: {reason}"
    ));
}

/// A scrollport at `viewport` (set up at `site`) repainted in full on `count` of `frames` frames
/// of a scroll because `culprit` inside it spilled its spatial scroll scope for `reason`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn scroll_spill(
    viewport: &str,
    site: Option<&std::panic::Location>,
    culprit: &str,
    reason: &str,
    count: u32,
    frames: u32,
) {
    let culprit_site = handler_site(reason, culprit);
    warn_once(format!("scroll spill {viewport} {culprit_site}"), || {
        let at = site.map_or_else(String::new, |s| format!(" (.scroll at {s})"));
        format!(
            "scrollport {viewport:?}{at} repainted in full on {count} of {frames} frames of its \
             scroll because {reason} on {culprit:?} prevented scroll-only frames: {}",
            scroll_spill_fix(reason),
        )
    });
}

#[cfg(debug_assertions)]
fn scroll_spill_fix(reason: &str) -> &'static str {
    match reason {
        "`backdrop_blur`" => "move it out of the scroller, or give it a plain fill there",
        "a mask" | "a soft-edge fade layer" | "a nested soft-edge fade" => {
            "move the mask or fade outside the scroller, or bake it into the asset"
        }
        "a custom shader" | "an effect" | "a render effect" | "`blur`" => {
            "move it outside the scroller, or replace it with a plain fill or pre-rendered image"
        }
        "a rotation or transform" => {
            "move the transformed element outside the scroller, or use a pre-rotated asset"
        }
        "an unfolded opacity layer" => {
            "apply alpha directly to leaf fills and text instead of wrapping overlapping children in `.opacity(..)`"
        }
        "`El::cache`" => "remove `.cache()` inside the scroller so Rune can shift its instances on the GPU",
        "`above`" | "a raised element" => "move the overlay outside the scroller, or anchor it from outside",
        "a native surface" | "a native view" | "a web image" => {
            "move it outside the scroller if it does not need to scroll with the content"
        }
        _ => "move it outside the scroller, or simplify its styling so it needs no offscreen layer",
    }
}

/// A `virtual_rows` list at `path`, set up at `site`, set `.reveal_selected(true)` without
/// `.virtual_selected_row(..)`, so there is no selected row to reveal.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn reveal_selected_on_virtual_rows(path: &str, site: Option<&std::panic::Location>) {
    let site = site.map_or_else(String::new, |s| format!(" (.virtual_rows at {s})"));
    warn_once(format!("reveal_selected_virtual_rows {path}"), || format!(
        "virtual_rows list {path:?}{site} has `.reveal_selected(true)`, which only inspects eager \
         child rows of `El::virtualize` and does nothing here: name the selected row with \
         `.virtual_selected_row(..)`, or call `Tx::scroll_into_view` or `Tx::scroll_into_view_in` \
         from the handler that moves selection"
    ));
}

/// A `virtual_rows_append_only` list at `path`, set up at `site`, changed an existing row's key
/// at `index` from `expected` to `actual` without bumping `virtual_rows_version`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn virtual_rows_append_broken(
    path: &str,
    site: Option<&std::panic::Location>,
    index: usize,
    expected: &str,
    actual: &str,
) {
    let site = site.map_or_else(String::new, |s| format!(" (.virtual_rows_append_only at {s})"));
    warn_once(format!("append-only {path}"), || format!(
        "append-only virtual list {path:?}{site} changed row {index} from {expected:?} to \
         {actual:?}: bump `.virtual_rows_version(..)` on non-append changes, or remove \
         `.virtual_rows_append_only()`"
    ));
}

/// `memo(id, ..)`, called at `site`, built a root already keyed `existing` and renamed it `id`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn memo_key_replaced(id: &str, existing: &str, site: &std::panic::Location) {
    if existing == id { return }
    warn_once(format!("memo key {site}"), || format!(
        "`memo({id:?}, ..)` at {site} replaced its root's key {existing:?} with {id:?}: look it up \
         by {id:?}, or key the memo with the id you want"
    ));
}

/// A memo or region with resolved cache identity `id`, called at `site`, was already used in the
/// same view build and fell back to building uncached.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn memo_id_reused(id: &str, site: &std::panic::Location) {
    warn_once(format!("memo id {site}"), || format!(
        "memo id {id:?} at {site} was already used in this build, so this call built uncached: \
         give each memo in the same scope a distinct id"
    ));
}

/// `.live_text(..)`, called at `site`, was ignored because of `reason` (non-text element,
/// editable field, rich spans, links, pills, highlights, `secure()`, `reveal()`, etc.).
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn live_text_ignored(site: Option<&std::panic::Location>, reason: &str) {
    let dedup = match site {
        Some(s) => format!("live_text {s} {reason}"),
        None => format!("live_text {reason}"),
    };
    warn_once(dedup, || {
        let at = site.map_or_else(String::new, |s| format!(" at {s}"));
        format!(
            "`.live_text(..)`{at} was ignored because {reason}: bind a plain `text(..)` \
             element (wrap, truncate and `max_lines` are supported), or rebuild the rich text \
             from the view when the value changes"
        )
    });
}

/// `.wrap()`, `.set_wrap()`, or `.wrap_anywhere()`, called at `site`, was ignored because the
/// element has no text (text wrapping is separate from flex-container child wrapping).
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn text_wrap_ignored(method: &str, site: &std::panic::Location) {
    warn_once(format!("text_wrap {method} {site}"), || {
        format!(
            "`{method}` at {site} was ignored because this element has no text: `{method}` wraps \
             text inside `text(..)`, `rich(..)`, or `text_input(..)`; to wrap flex children onto \
             new lines, use `.flex_wrap()` / `.set_flex_wrap()`"
        )
    });
}

/// `.align(..)`, `.set_align(..)`, `.align_y(..)`, or `.set_align_y(..)`, called at `site`, was
/// ignored because the element has no text (text alignment does not propagate to or align child
/// elements).
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn text_align_ignored(method: &str, site: &std::panic::Location) {
    warn_once(format!("text_align {method} {site}"), || {
        format!(
            "`{method}` at {site} was ignored because this element has no text: `{method}` aligns \
             text inside `text(..)`, `rich(..)`, or `text_input(..)` and does not propagate to \
             children; to align flex children, use `.items_center()` (cross axis), \
             `.justify_center()` (main axis), `.center()` (both), or `.self_center()` on the child"
        )
    });
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub enum Stamp {
    Real(Instant, crate::frame::profile::ThreadCpuMark, Option<u64>),
    #[cfg(any(test, feature = "test-hooks"))]
    Fake(FakeSample),
}

/// Times one app callback on the main thread: [`Stall::end`] warns when it spent most of its
/// time blocked rather than computing.
#[cfg(debug_assertions)]
#[doc(hidden)] pub struct Stall {
    #[doc(hidden)] pub start: Option<Stamp>,
}

#[cfg(debug_assertions)]
impl Stall {
    #[cfg_attr(not(debug_assertions), inline(always))]
    #[doc(hidden)] pub fn start() -> Self {
        Stall {
            #[cfg(debug_assertions)]
            start: if enabled() {
                #[cfg(any(test, feature = "test-hooks"))]
                if let Some(sample) = FAKE_STALL.get() {
                    return Stall { start: Some(Stamp::Fake(sample)) };
                }
                // Sample major page faults before the wall clock so any fault incurred while
                // reading the clocks falls inside the measured window.
                let major_faults = runq::major_page_faults();
                // Record the raw cycle/nanosecond mark rather than converted milliseconds: on
                // Windows the cycle rate is unknown for the first 20 ms, and a mark taken then
                // still converts at the end once the rate is known.
                crate::frame::profile::thread_cpu_mark()
                    .map(|mark| Stamp::Real(crate::time::now(), mark, major_faults))
            } else {
                None
            },
        }
    }

    /// `what` names the callback in the message, as "`poll`" or "`on_press` on \"#0/save\"";
    /// it warns once per `site`.
    #[inline]
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    #[doc(hidden)] pub fn end(self, what: impl FnOnce() -> (String, String)) {
        #[cfg(debug_assertions)]
        match self.start {
            Some(Stamp::Real(wall, mark, start_faults)) => {
                let wall = wall.elapsed().as_secs_f64() * 1000.0;
                if wall > STALL_MS {
                    let mut what = Some(what);
                    end_slow(wall, mark, start_faults, &mut || what.take().expect("stall description runs once")());
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            Some(Stamp::Fake(before)) => {
                let mut what = Some(what);
                end_fake(before, &mut || what.take().expect("stall description runs once")());
            }
            None => {}
        }
    }

    /// Non-generic [`Self::end`] for a callback identified by a static `name`.
    #[cfg_attr(not(debug_assertions), inline(always))]
    #[doc(hidden)] pub fn end_named(self, name: &'static str) {
        #[cfg(not(debug_assertions))]
        let _ = name;
        #[cfg(debug_assertions)]
        match self.start {
            Some(Stamp::Real(wall, mark, start_faults)) => {
                let wall = wall.elapsed().as_secs_f64() * 1000.0;
                if wall > STALL_MS {
                    end_slow(wall, mark, start_faults, &mut || {
                        (name.to_owned(), if name.contains(' ') { name.to_owned() } else { format!("`{name}`") })
                    });
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            Some(Stamp::Fake(before)) => {
                end_fake(before, &mut || {
                    (name.to_owned(), if name.contains(' ') { name.to_owned() } else { format!("`{name}`") })
                });
            }
            None => {}
        }
    }
}

#[cfg(all(any(test, feature = "test-hooks"), debug_assertions))]
#[doc(hidden)] pub fn end_fake(before: FakeSample, what: &mut dyn FnMut() -> (String, String)) {
    let Some(after) = FAKE_STALL.get() else { return };
    let wall = after.wall_ms - before.wall_ms;
    if wall > STALL_MS {
        let cpu = before.cpu_ms.zip(after.cpu_ms).map(|(a, b)| b - a);
        let waited = before.wait_ms.zip(after.wait_ms).map(|(a, b)| b - a);
        let major_faults = runq::major_page_faults_delta(before.major_faults, after.major_faults);
        end_slow_measured(wall, cpu, waited, false, major_faults, what);
    }
}

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn end_slow(
    wall: f64,
    mark: crate::frame::profile::ThreadCpuMark,
    start_faults: Option<u64>,
    what: &mut dyn FnMut() -> (String, String),
) {
    let cpu = crate::frame::profile::thread_cpu_since(mark).map(|ns| ns / 1e6);
    let end_faults = start_faults.and_then(|_| runq::major_page_faults());
    let major_faults = runq::major_page_faults_delta(start_faults, end_faults);
    end_slow_measured(wall, cpu, None, runq::overloaded(), major_faults, what);
}

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn end_slow_measured(
    wall: f64,
    cpu: Option<f64>,
    waited: Option<f64>,
    loaded: bool,
    major_faults: u64,
    what: &mut dyn FnMut() -> (String, String),
) {
    // Without a thread CPU reading (Windows before its 20 ms cycle-rate window, Windows on ARM,
    // or a failed OS call), computing cannot be told from blocking: stay quiet.
    let Some(cpu) = cpu else { return };
    let Some(blocked) = runq::blocked_ms(wall, cpu, waited, loaded, major_faults) else { return };
    let (site, name) = what();
    warn_once(format!("stall {site}"), || {
        let queued = waited.filter(|w| *w >= 1.0).map_or_else(String::new, |w| format!(", waited {w:.0} ms for a core"));
        format!(
            "{name} blocked {blocked:.0} ms (CPU {cpu:.0} ms{queued}) on the main thread: move IO off it \
             with `rune::Latest` or a thread"
        )
    });
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stamp_to_hook(stamp: Stamp) -> crate::runtime::tooling_hooks::StallStamp {
    match stamp {
        Stamp::Real(wall, mark, faults) => {
            crate::runtime::tooling_hooks::StallStamp::Real(wall, mark, faults)
        }
        #[cfg(any(test, feature = "test-hooks"))]
        Stamp::Fake(sample) => crate::runtime::tooling_hooks::StallStamp::Fake {
            wall_ms: sample.wall_ms,
            cpu_ms: sample.cpu_ms,
            wait_ms: sample.wait_ms,
            major_faults: sample.major_faults,
        },
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stamp_from_hook(stamp: crate::runtime::tooling_hooks::StallStamp) -> Stamp {
    match stamp {
        crate::runtime::tooling_hooks::StallStamp::Real(wall, mark, faults) => {
            Stamp::Real(wall, mark, faults)
        }
        #[cfg(any(test, feature = "test-hooks"))]
        crate::runtime::tooling_hooks::StallStamp::Fake {
            wall_ms,
            cpu_ms,
            wait_ms,
            major_faults,
        } => Stamp::Fake(FakeSample {
            wall_ms,
            cpu_ms,
            wait_ms,
            major_faults,
        }),
        #[cfg(not(any(test, feature = "test-hooks")))]
        crate::runtime::tooling_hooks::StallStamp::Fake { .. } => {
            unreachable!("Fake stall stamps are only constructed under cfg(test)")
        }
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stall_start_raw() -> Option<crate::runtime::tooling_hooks::StallStamp> {
    Stall::start().start.map(stamp_to_hook)
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stall_end_raw(
    stamp: crate::runtime::tooling_hooks::StallStamp,
    what: &mut dyn FnMut() -> (String, String),
) {
    Stall { start: Some(stamp_from_hook(stamp)) }.end(what);
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stall_end_named_raw(
    stamp: crate::runtime::tooling_hooks::StallStamp,
    name: &'static str,
) {
    Stall { start: Some(stamp_from_hook(stamp)) }.end_named(name);
}

/// Runs `f`, an app callback named `name` (a call site of its own), under a [`Stall`].
#[cfg(debug_assertions)]
#[inline(always)]
#[doc(hidden)] pub fn timed<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    let stall = Stall::start();
    let out = f();
    stall.end_named(name);
    out
}

/// A handler's site: its name and the element's path with the digits taken out, so the rows of
/// one list share it.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn handler_site(name: &str, path: &str) -> String {
    // One exact-capacity buffer: the digit-free runs of `path` are copied as slices.
    let mut site = String::with_capacity(name.len() + 1 + path.len());
    site.push_str(name);
    site.push(' ');
    for run in path.split(|c: char| c.is_ascii_digit()) {
        site.push_str(run);
    }
    site
}

/// Warns once in debug builds when a turn hits its follow-up round cap (`MAX_POLL_ROUNDS`)
/// with work still waiting, deferring continuation instead of spinning.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn poll_round_cap(rounds: usize) {
    warn_once("poll_round_cap".into(), || {
        format!(
            "turn hit MAX_POLL_ROUNDS ({rounds}) with queued work still waiting; deferring continuation to the next wake"
        )
    });
}
