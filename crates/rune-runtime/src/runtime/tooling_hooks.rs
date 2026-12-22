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
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use crate::frame::profile::Phase;
#[cfg(any(not(target_arch = "wasm32"), debug_assertions))]
use crate::time::Instant;

#[cfg(any(
    target_os = "android",
    target_os = "ios",
    all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")),
))]
#[doc(hidden)] pub mod mobile_inspect;
#[doc(hidden)] pub mod slots;

#[doc(hidden)] pub use slots::*;

/// Raw stall-measurement snapshot passed between [`Stall`] and `perf_warn`'s stall backend.
#[cfg(debug_assertions)]
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum StallStamp {
    Real(Instant, crate::frame::profile::ThreadCpuMark, Option<u64>),
        Fake {
        wall_ms: f64,
        cpu_ms: Option<f64>,
        wait_ms: Option<f64>,
        major_faults: Option<u64>,
    },
}

/// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
#[doc(hidden)] pub struct RuntimeToolingHooks {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub budget_on: fn() -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub budget_add: fn(Phase, f64),
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub budget_commit_start: fn() -> Option<(Instant, bool)>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub budget_commit_end: fn((Instant, bool), u16, Option<&str>),
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub process_age: fn() -> Option<Duration>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub dev_tooling_enabled: fn() -> bool,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub perf_warn_warm: fn(),
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    #[doc(hidden)] pub record_first_view: fn(Duration),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub live_text_ignored: fn(Option<&Location<'_>>, &str),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub overbuilt: fn(&str, Option<&Location<'_>>, usize, usize),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub virtual_remount_fallback: fn(&str, &str),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub poll_round_cap: fn(usize),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub handler_site: fn(&str, &str) -> String,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub stall_start: fn() -> Option<StallStamp>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub stall_end: fn(StallStamp, &mut dyn FnMut() -> (String, String)),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub stall_end_named: fn(StallStamp, &'static str),
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub new_idle_meter: fn() -> Box<dyn IdleMeterBackend>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub new_commit_meter: fn() -> Box<dyn CommitMeterBackend>,
    #[doc(hidden)] pub interaction_on: fn() -> bool,
    #[doc(hidden)] pub interaction_active: fn() -> bool,
    #[doc(hidden)] pub interaction_add: fn(Phase, f64),
    #[doc(hidden)] pub new_interaction_tracker: fn() -> Box<dyn InteractionTrackerBackend>,
    #[doc(hidden)] pub is_playground_stage: fn(&str) -> bool,
    #[cfg(feature = "hot")]
    #[doc(hidden)] pub hot_original_only: fn(&mut dyn FnMut()),
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    #[doc(hidden)] pub hot_originals_only: fn() -> bool,
}

#[cfg(debug_assertions)]
struct NoopIdleMeter;
#[cfg(debug_assertions)]
impl IdleMeterBackend for NoopIdleMeter {
    fn polled(&mut self, changed: bool) -> bool { changed }
    fn begins(&mut self, _: bool, _: bool, _: bool) {}
    fn ends(&mut self, _: f64, _: bool, _: Drawn<'_>, _: &dyn Fn() -> Option<String>) {}
}

#[cfg(debug_assertions)]
struct NoopCommitMeter;
#[cfg(debug_assertions)]
impl CommitMeterBackend for NoopCommitMeter {
    fn poll(&mut self) {}
    fn handler(&mut self, _: &'static str, _: Option<&str>, _: Option<&'static Location<'static>>) {}
    fn read(&mut self, _: &str, _: Option<&'static Location<'static>>) {}
    fn frame_ends(&mut self, _: bool, _: bool, _: Option<&str>) {}
}

struct NoopInteractionTracker;
impl InteractionTrackerBackend for NoopInteractionTracker {
    fn note(
        &mut self,
        action: &'static str,
        rank: u8,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> InteractionNote {
        let empty = std::sync::Arc::<str>::from("");
        InteractionNote {
            route: InteractionName { hash: 0, text: std::sync::Arc::clone(&empty) },
            control: InteractionName { hash: 0, text: empty },
            action,
            rank,
        }
    }
    fn frame_begins(&mut self, _: bool, _: usize, _: RebuiltSubtreesFn<'_>) {}
    fn ran(&mut self, _: InteractionNote, _: Option<crate::time::Instant>, _: crate::time::Instant, _: std::time::Duration) {}
    fn set_reused(&mut self, _: &mut dyn Iterator<Item = (usize, usize)>) {}
    fn committed(&mut self, _: u16) {}
    fn built_and_send(&mut self, _: u32, _: usize) {}
    fn finish_and_send(&mut self, _: crate::time::Instant, _: Option<crate::time::Instant>, _: usize, _: RebuiltSubtreesFn<'_>) {}
    fn flush_and_send(&mut self, _: usize, _: RebuiltSubtreesFn<'_>) {}
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

#[cfg(debug_assertions)]
fn default_stall_end(_: StallStamp, _: &mut dyn FnMut() -> (String, String)) {}
#[cfg(debug_assertions)]
fn default_idle_meter() -> Box<dyn IdleMeterBackend> { Box::new(NoopIdleMeter) }
#[cfg(debug_assertions)]
fn default_commit_meter() -> Box<dyn CommitMeterBackend> { Box::new(NoopCommitMeter) }
fn default_interaction_tracker() -> Box<dyn InteractionTrackerBackend> { Box::new(NoopInteractionTracker) }
#[cfg(feature = "hot")]
fn default_hot_original_only(f: &mut dyn FnMut()) { f() }

/// No-op defaults for [`RuntimeToolingHooks`], used by lean builds (such as browser `wasm32`) to
/// override individual predicates like `is_playground_stage` without rooting desktop tooling.
#[doc(hidden)]
pub const DEFAULT_RUNTIME_TOOLING_HOOKS: RuntimeToolingHooks = RuntimeToolingHooks {
    #[cfg(not(target_arch = "wasm32"))]
    budget_on: || false,
    #[cfg(not(target_arch = "wasm32"))]
    budget_add: |_, _| {},
    #[cfg(not(target_arch = "wasm32"))]
    budget_commit_start: || None,
    #[cfg(not(target_arch = "wasm32"))]
    budget_commit_end: |_, _, _| {},
    #[cfg(not(target_arch = "wasm32"))]
    process_age: || None,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    dev_tooling_enabled: || false,
    #[cfg(debug_assertions)]
    perf_warn_warm: || {},
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    record_first_view: |_| {},
    #[cfg(debug_assertions)]
    live_text_ignored: |_, _| {},
    #[cfg(debug_assertions)]
    overbuilt: |_, _, _, _| {},
    #[cfg(debug_assertions)]
    virtual_remount_fallback: |_, _| {},
    #[cfg(debug_assertions)]
    poll_round_cap: |_| {},
    #[cfg(debug_assertions)]
    handler_site: |name, path| format!("{name} {path}"),
    #[cfg(debug_assertions)]
    stall_start: || None,
    #[cfg(debug_assertions)]
    stall_end: default_stall_end,
    #[cfg(debug_assertions)]
    stall_end_named: |_, _| {},
    #[cfg(debug_assertions)]
    new_idle_meter: default_idle_meter,
    #[cfg(debug_assertions)]
    new_commit_meter: default_commit_meter,
    interaction_on: || false,
    interaction_active: || false,
    interaction_add: |_, _| {},
    new_interaction_tracker: default_interaction_tracker,
    is_playground_stage: |_| false,
    #[cfg(feature = "hot")]
    hot_original_only: default_hot_original_only,
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    hot_originals_only: || false,
};

#[allow(dead_code)]
static HOOKS: OnceLock<RuntimeToolingHooks> = OnceLock::new();

/// Registers the runtime tooling callback table. The first registration wins.
#[allow(dead_code)]
#[doc(hidden)] pub fn register(hooks: RuntimeToolingHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[allow(dead_code)]
#[inline]
fn get() -> Option<&'static RuntimeToolingHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[allow(dead_code)]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static RuntimeToolingHooks> {
    crate::runtime::host_hooks::ensure_runtime_tooling_hooks();
    HOOKS.get()
}

#[inline(always)]
#[doc(hidden)] pub fn budget_on() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        return (hooks.budget_on)();
    }
    false
}

#[inline(always)]
#[doc(hidden)] pub fn budget_add(phase: Phase, ms: f64) {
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
#[doc(hidden)] pub struct BudgetCommit {
    #[cfg(not(target_arch = "wasm32"))]
    state: Option<(Instant, bool)>,
}

impl BudgetCommit {
    #[inline(always)]
    #[doc(hidden)] pub fn start() -> Self {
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
    #[doc(hidden)] pub fn end(self, why: u16, window: Option<&str>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(state) = self.state
            && let Some(hooks) = get()
        {
            (hooks.budget_commit_end)(state, why, window);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (why, window);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn process_age() -> Option<Duration> {
    get().and_then(|hooks| (hooks.process_age)())
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn dev_tooling_enabled() -> bool {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        any(test, feature = "test-helpers"),
    ))]
    if let Some(hooks) = get() {
        return (hooks.dev_tooling_enabled)();
    }
    false
}

#[inline(always)]
#[doc(hidden)] pub fn perf_warn_warm() {
    #[cfg(debug_assertions)]
    if let Some(hooks) = get() {
        (hooks.perf_warn_warm)();
    }
}

/// Times the first commit after launch; records its duration on drop in native debug builds.
#[doc(hidden)] pub struct FirstView {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    start: Option<Instant>,
}

impl FirstView {
    #[inline(always)]
    #[doc(hidden)] pub fn start(first: bool) -> Self {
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
#[doc(hidden)] pub fn live_text_ignored(site: Option<&Location<'_>>, reason: &str) {
    if let Some(hooks) = get() {
        (hooks.live_text_ignored)(site, reason);
    }
}

#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn overbuilt(path: &str, site: Option<&Location<'_>>, built: usize, mounted: usize) {
    if let Some(hooks) = get() {
        (hooks.overbuilt)(path, site, built, mounted);
    }
}

#[cfg(debug_assertions)]
#[inline]
#[doc(hidden)] pub fn virtual_remount_fallback(path: &str, reason: &str) {
    if let Some(hooks) = get() {
        (hooks.virtual_remount_fallback)(path, reason);
    }
}

#[inline(always)]
#[doc(hidden)] pub fn poll_round_cap(rounds: usize) {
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
#[doc(hidden)] pub fn handler_site(name: &str, path: &str) -> String {
    get().map_or_else(
        || format!("{name} {path}"),
        |hooks| (hooks.handler_site)(name, path),
    )
}

/// Zero-allocation main-thread callback stall timer; zero-sized in release builds.
#[doc(hidden)] pub struct Stall {
    #[cfg(debug_assertions)]
    start: Option<StallStamp>,
}

impl Stall {
    #[inline(always)]
    #[doc(hidden)] pub fn start() -> Self {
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
    #[doc(hidden)] pub fn end(self, what: impl FnOnce() -> (String, String)) {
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
    #[doc(hidden)] pub fn end_named(self, name: &'static str) {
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
#[doc(hidden)] pub fn timed<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    let stall = Stall::start();
    let out = f();
    stall.end_named(name);
    out
}

#[inline(always)]
#[doc(hidden)] pub fn interaction_on() -> bool {
    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        return (hooks.interaction_on)();
    }
    false
}

#[inline(always)]
#[doc(hidden)] pub fn interaction_active() -> bool {
    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        return (hooks.interaction_active)();
    }
    false
}

#[inline(always)]
#[doc(hidden)] pub fn interaction_add(phase: Phase, ms: f64) {
    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    if !cfg!(target_arch = "wasm32")
        && let Some(hooks) = get()
    {
        (hooks.interaction_add)(phase, ms);
    }
    #[cfg(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))))]
    {
        let _ = (phase, ms);
    }
}

#[inline]
#[doc(hidden)] pub fn is_playground_stage(key: &str) -> bool {
    #[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
    if let Some(hooks) = get() {
        return (hooks.is_playground_stage)(key);
    }
    #[cfg(not(any(feature = "devtools", any(test, feature = "test-helpers"))))]
    let _ = key;
    false
}

#[cfg(feature = "hot")]
#[inline]
#[doc(hidden)] pub fn hot_original_only<R>(f: impl FnOnce() -> R) -> R {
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
#[doc(hidden)] pub fn hot_originals_only() -> bool {
    get().is_some_and(|hooks| (hooks.hot_originals_only)())
}
