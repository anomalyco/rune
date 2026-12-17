//! Lazy `OnceLock` hook tables decoupling `crate::runtime`, `crate::frame::profile`,
//! `crate::platform::ready_signal`, and mobile `--inspect-socket` hosts (`platform/android` and
//! `platform/ios`) from `crate::tooling` (plus trivial non-generic predicates/scopes from
//! `crate::playground` and `crate::hot`).
//!
//! While these modules share the `rune` crate, the first call lazily invokes
//! `host_hooks_bootstrap::ensure_runtime_tooling_hooks()` (or `ensure_mobile_inspect_hooks()`).
//! Once `rune-devtools` splits out, the host crate calls `register` directly (or leaves the table
//! unregistered for lean builds).

#![forbid(unsafe_code)]

#[cfg(debug_assertions)]
use std::panic::Location;
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use crate::frame::profile::Phase;
#[cfg(any(not(target_arch = "wasm32"), debug_assertions))]
use crate::time::Instant;

#[cfg(any(
    all(
        any(target_os = "android", target_os = "ios"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
        ),
    ),
    all(test, not(target_arch = "wasm32")),
))]
pub(crate) mod mobile_inspect;
mod slots;

pub(crate) use slots::*;

/// Raw stall-measurement snapshot passed between [`Stall`] and `perf_warn`'s stall backend.
#[cfg(debug_assertions)]
#[derive(Clone, Copy)]
pub(crate) enum StallStamp {
    Real(Instant, crate::frame::profile::ThreadCpuMark, Option<u64>),
    #[cfg(test)]
    Fake {
        wall_ms: f64,
        cpu_ms: Option<f64>,
        wait_ms: Option<f64>,
        major_faults: Option<u64>,
    },
}

/// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
pub(crate) struct RuntimeToolingHooks {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) budget_on: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) budget_add: fn(Phase, f64),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) budget_commit_start: fn() -> Option<(Instant, bool)>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) budget_commit_end: fn((Instant, bool), u16),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) process_age: fn() -> Option<Duration>,
    #[cfg(all(
        not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test,
        ),
    ))]
    pub(crate) dev_tooling_enabled: fn() -> bool,
    #[cfg(debug_assertions)]
    pub(crate) perf_warn_warm: fn(),
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    pub(crate) record_first_view: fn(Duration),
    #[cfg(debug_assertions)]
    pub(crate) live_text_ignored: fn(Option<&Location<'_>>, &str),
    #[cfg(debug_assertions)]
    pub(crate) overbuilt: fn(&str, Option<&Location<'_>>, usize, usize),
    #[cfg(debug_assertions)]
    pub(crate) virtual_remount_fallback: fn(&str, &str),
    #[cfg(debug_assertions)]
    pub(crate) poll_round_cap: fn(usize),
    #[cfg(debug_assertions)]
    pub(crate) handler_site: fn(&str, &str) -> String,
    #[cfg(debug_assertions)]
    pub(crate) stall_start: fn() -> Option<StallStamp>,
    #[cfg(debug_assertions)]
    pub(crate) stall_end: fn(StallStamp, &mut dyn FnMut() -> (String, String)),
    #[cfg(debug_assertions)]
    pub(crate) stall_end_named: fn(StallStamp, &'static str),
    #[cfg(debug_assertions)]
    pub(crate) new_idle_meter: fn() -> Box<dyn IdleMeterBackend>,
    #[cfg(debug_assertions)]
    pub(crate) new_commit_meter: fn() -> Box<dyn CommitMeterBackend>,
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    pub(crate) interaction_on: fn() -> bool,
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    pub(crate) interaction_active: fn() -> bool,
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    pub(crate) interaction_add: fn(Phase, f64),
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    pub(crate) new_interaction_tracker: fn() -> Box<dyn InteractionTrackerBackend>,
    #[cfg(any(feature = "devtools", test))]
    pub(crate) is_playground_stage: fn(&str) -> bool,
    #[cfg(feature = "hot")]
    pub(crate) hot_original_only: fn(&mut dyn FnMut()),
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    pub(crate) hot_originals_only: fn() -> bool,
}

#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
static HOOKS: OnceLock<RuntimeToolingHooks> = OnceLock::new();

/// Registers the runtime tooling callback table. The first registration wins.
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
pub(crate) fn register(hooks: RuntimeToolingHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
#[inline]
fn get() -> Option<&'static RuntimeToolingHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static RuntimeToolingHooks> {
    crate::runtime::host_hooks_bootstrap::ensure_runtime_tooling_hooks();
    HOOKS.get()
}

#[inline(always)]
pub(crate) fn budget_on() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        return (hooks.budget_on)();
    }
    false
}

#[inline(always)]
pub(crate) fn budget_add(phase: Phase, ms: f64) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        (hooks.budget_add)(phase, ms);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (phase, ms);
    }
}

/// Times one commit against `RUNE_COMMIT_BUDGET_MS` without heap allocation.
pub(crate) struct BudgetCommit {
    #[cfg(not(target_arch = "wasm32"))]
    state: Option<(Instant, bool)>,
}

impl BudgetCommit {
    #[inline(always)]
    pub(crate) fn start() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                state: get().and_then(|hooks| (hooks.budget_commit_start)()),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self {}
        }
    }

    #[inline(always)]
    pub(crate) fn end(self, why: u16) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(state) = self.state
            && let Some(hooks) = get()
        {
            (hooks.budget_commit_end)(state, why);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = why;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn process_age() -> Option<Duration> {
    get().and_then(|hooks| (hooks.process_age)())
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn dev_tooling_enabled() -> bool {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test,
    ))]
    if let Some(hooks) = get() {
        return (hooks.dev_tooling_enabled)();
    }
    false
}

#[inline(always)]
pub(crate) fn perf_warn_warm() {
    #[cfg(debug_assertions)]
    if let Some(hooks) = get() {
        (hooks.perf_warn_warm)();
    }
}

/// Times the first commit after launch; records its duration on drop in native debug builds.
pub(crate) struct FirstView {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    start: Option<Instant>,
}

impl FirstView {
    #[inline(always)]
    pub(crate) fn start(first: bool) -> Self {
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        {
            Self {
                start: first.then(crate::time::now),
            }
        }
        #[cfg(not(all(debug_assertions, not(target_arch = "wasm32"))))]
        {
            let _ = first;
            Self {}
        }
    }
}

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
impl Drop for FirstView {
    fn drop(&mut self) {
        if let Some(start) = self.start
            && let Some(hooks) = get()
        {
            (hooks.record_first_view)(start.elapsed());
        }
    }
}

#[cfg(debug_assertions)]
#[inline]
pub(crate) fn live_text_ignored(site: Option<&Location<'_>>, reason: &str) {
    if let Some(hooks) = get() {
        (hooks.live_text_ignored)(site, reason);
    }
}

#[cfg(debug_assertions)]
#[inline]
pub(crate) fn overbuilt(path: &str, site: Option<&Location<'_>>, built: usize, mounted: usize) {
    if let Some(hooks) = get() {
        (hooks.overbuilt)(path, site, built, mounted);
    }
}

#[cfg(debug_assertions)]
#[inline]
pub(crate) fn virtual_remount_fallback(path: &str, reason: &str) {
    if let Some(hooks) = get() {
        (hooks.virtual_remount_fallback)(path, reason);
    }
}

#[inline(always)]
pub(crate) fn poll_round_cap(rounds: usize) {
    #[cfg(debug_assertions)]
    if let Some(hooks) = get() {
        (hooks.poll_round_cap)(rounds);
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = rounds;
    }
}

#[cfg(debug_assertions)]
#[inline]
pub(crate) fn handler_site(name: &str, path: &str) -> String {
    get().map_or_else(
        || format!("{name} {path}"),
        |hooks| (hooks.handler_site)(name, path),
    )
}

/// Zero-allocation main-thread callback stall timer; zero-sized in release builds.
pub(crate) struct Stall {
    #[cfg(debug_assertions)]
    start: Option<StallStamp>,
}

impl Stall {
    #[inline(always)]
    pub(crate) fn start() -> Self {
        #[cfg(debug_assertions)]
        {
            Self {
                start: get().and_then(|hooks| (hooks.stall_start)()),
            }
        }
        #[cfg(not(debug_assertions))]
        {
            Self {}
        }
    }

    #[inline(always)]
    pub(crate) fn end(self, what: impl FnOnce() -> (String, String)) {
        #[cfg(debug_assertions)]
        if let Some(stamp) = self.start
            && let Some(hooks) = get()
        {
            let mut what = Some(what);
            (hooks.stall_end)(stamp, &mut || {
                what.take().expect("stall description runs once")()
            });
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = what;
        }
    }

    #[inline(always)]
    pub(crate) fn end_named(self, name: &'static str) {
        #[cfg(debug_assertions)]
        if let Some(stamp) = self.start
            && let Some(hooks) = get()
        {
            (hooks.stall_end_named)(stamp, name);
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = name;
        }
    }
}

#[inline(always)]
pub(crate) fn timed<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    let stall = Stall::start();
    let out = f();
    stall.end_named(name);
    out
}

#[inline(always)]
pub(crate) fn interaction_on() -> bool {
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        return (hooks.interaction_on)();
    }
    false
}

#[inline(always)]
pub(crate) fn interaction_active() -> bool {
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        return (hooks.interaction_active)();
    }
    false
}

#[inline(always)]
pub(crate) fn interaction_add(phase: Phase, ms: f64) {
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        (hooks.interaction_add)(phase, ms);
    }
    #[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
    {
        let _ = (phase, ms);
    }
}

#[inline]
pub(crate) fn is_playground_stage(key: &str) -> bool {
    #[cfg(any(feature = "devtools", test))]
    if let Some(hooks) = get() {
        return (hooks.is_playground_stage)(key);
    }
    #[cfg(not(any(feature = "devtools", test)))]
    let _ = key;
    false
}

#[cfg(feature = "hot")]
#[inline]
pub(crate) fn hot_original_only<R>(f: impl FnOnce() -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    if let Some(hooks) = get() {
        (hooks.hot_original_only)(&mut || {
            out = Some(f.take().expect("hot_original_only runs closure once")());
        });
        out.expect("hot_original_only invoked closure")
    } else {
        f.take().expect("hot_original_only runs closure once")()
    }
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn hot_originals_only() -> bool {
    get().is_some_and(|hooks| (hooks.hot_originals_only)())
}
