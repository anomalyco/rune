//! Lazy `OnceLock` hook table decoupling `crate::window` from `crate::tooling`.
//!
//! Desktop window modules (`event_loop`, `geometry`, `host`, `host/init`, `host/stepping`,
//! `host/window_script`, `win32/resize_sync/frame`, and `spec/erased` for standalone overlays)
//! call through [`WindowToolingHooks`] instead of calling `tooling`'s trace writer, inspect
//! socket launcher, window-script runner, launch/stall perf timers, interaction flusher, or
//! standalone overlay headless entrypoint directly. While `window` and `tooling` live in the
//! same crate, the first call lazily invokes `crate::tooling::ensure_window_hooks()`; once
//! `rune-devtools` splits out, the host crate calls [`register`] directly (or leaves the table
//! unregistered for lean builds).
//!
//! Placed under `window/host/` (which is already desktop-only, keeping `wasm32`, `android`, and
//! `ios` builds untouched and keeping `window/` at its 40-file breadth ceiling) and re-exported as
//! `crate::window::tooling_hooks`.

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use std::path::{Path, PathBuf};
#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
use std::sync::OnceLock;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use std::sync::{Arc, Mutex};
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use std::time::Duration;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use crate::app::{Args, StartError, WITHOUT_TOOLING};
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use crate::overlay::OverlayHost;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use crate::runtime::{AppDriver, RuntimeCore, Waker};
#[cfg(all(
    target_os = "macos",
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    )
))]
use crate::time::Instant;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use crate::tooling::{Ev, Kind};

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) use super::inspect::InspectBridge;

/// Matches `crate::tooling::inspect_socket::TOOLING_DISABLED_ERROR` so lean builds without
/// `tooling` or registered hooks reject `--inspect-socket` with the exact same diagnostic.
const INSPECT_TOOLING_DISABLED_ERROR: &str = "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";

/// Per-frame timing metadata forwarded to a live [`TraceRecorder`].
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TraceFrameTiming {
    pub(crate) target_ms: Option<f64>,
    pub(crate) drawable: Option<u64>,
    pub(crate) continuous: bool,
    pub(crate) hz: Option<f64>,
}

/// Parameters required to open a native window trace writer via [`open_trace`].
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) struct TraceOpen<'a> {
    pub(crate) path: &'a PathBuf,
    pub(crate) size: (f32, f32),
    pub(crate) fps: f64,
    pub(crate) scale: f32,
    pub(crate) all: bool,
    #[cfg(target_os = "macos")]
    pub(crate) present: Option<(Arc<dyn crate::frame::present_time::Source>, Instant)>,
    pub(crate) surface: Arc<Mutex<crate::SurfaceStats>>,
    pub(crate) app_stats: Option<fn() -> String>,
}

/// Type-erased live trace writer owned by `Host` (and borrowed by Win32 drag-resize sync).
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) trait TraceRecorder {
    fn frame_timed(
        &mut self,
        rt: &mut RuntimeCore,
        t_ms: f64,
        cpu_ms: f64,
        timing: TraceFrameTiming,
    );
    fn settle_presents(&mut self, wait: Duration);
}

/// Heap-allocated handle to an active [`TraceRecorder`].
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) type TraceHandle = Box<dyn TraceRecorder>;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) type ScriptPointFn =
    fn(&RuntimeCore, &Ev, (f32, f32), &mut Option<(f32, f32)>) -> Result<(f32, f32), String>;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) type ScriptInputAtFn =
    fn(&mut RuntimeCore, &mut dyn AppDriver, &Kind, (f32, f32), Option<f64>) -> bool;

/// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
pub(crate) struct WindowToolingHooks {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test
    ))]
    pub(crate) dev_tooling_enabled: fn() -> bool,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) check_inspect_launch_support: fn() -> Result<(), String>,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) start_inspect_bridge:
        fn(&Path, Waker, Option<String>, bool) -> Result<InspectBridge, String>,

    #[cfg(debug_assertions)]
    pub(crate) launch_run_starts: fn(),

    #[cfg(debug_assertions)]
    pub(crate) launch_first_frame: fn(),

    #[cfg(debug_assertions)]
    pub(crate) perf_warn_timed: fn(&'static str, &mut dyn FnMut()),

    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    pub(crate) flush_interaction: fn(),

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) open_trace: fn(TraceOpen<'_>) -> TraceHandle,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) read_window_script: fn(&Args) -> Option<Vec<Ev>>,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) script_point: ScriptPointFn,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) script_input_at: ScriptInputAtFn,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) headless_overlay_standalone: fn(OverlayHost, Args, f32) -> Result<(), StartError>,
}

#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
static HOOKS: OnceLock<WindowToolingHooks> = OnceLock::new();

/// Registers the window tooling callback table. The first registration wins.
#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
pub(crate) fn register(hooks: WindowToolingHooks) {
    HOOKS.set(hooks).ok();
}

#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
#[inline]
fn get() -> Option<&'static WindowToolingHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cfg(any(
    debug_assertions,
    feature = "tooling",
    feature = "hot",
    feature = "devtools",
    test
))]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static WindowToolingHooks> {
    crate::tooling::ensure_window_hooks();
    HOOKS.get()
}

#[inline]
pub(crate) fn dev_tooling_enabled() -> bool {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test
    ))]
    if let Some(hooks) = get() {
        return (hooks.dev_tooling_enabled)();
    }
    false
}

#[inline]
pub(crate) fn check_inspect_launch_support() -> Result<(), String> {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    if let Some(hooks) = get() {
        return (hooks.check_inspect_launch_support)();
    }
    Err(INSPECT_TOOLING_DISABLED_ERROR.to_owned())
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn start_inspect_bridge(
    path: &Path,
    wake: Waker,
    default_window: Option<String>,
    background_locked: bool,
) -> Result<InspectBridge, String> {
    get().map_or_else(
        || Err(INSPECT_TOOLING_DISABLED_ERROR.to_owned()),
        |hooks| (hooks.start_inspect_bridge)(path, wake, default_window, background_locked),
    )
}

#[inline]
pub(crate) fn launch_run_starts() {
    #[cfg(debug_assertions)]
    if let Some(hooks) = get() {
        (hooks.launch_run_starts)();
    }
}

#[inline]
pub(crate) fn launch_first_frame() {
    #[cfg(debug_assertions)]
    if let Some(hooks) = get() {
        (hooks.launch_first_frame)();
    }
}

#[inline]
pub(crate) fn perf_warn_timed<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    {
        let mut f = Some(f);
        let mut out = None;
        if let Some(hooks) = get() {
            (hooks.perf_warn_timed)(name, &mut || {
                out = Some(f.take().expect("perf_warn_timed runs closure once")());
            });
            out.expect("perf_warn_timed invoked closure")
        } else {
            f.take().expect("perf_warn_timed runs closure once")()
        }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = name;
        f()
    }
}

#[inline]
pub(crate) fn flush_interaction() {
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    if let Some(hooks) = get() {
        (hooks.flush_interaction)();
    }
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn open_trace(open: TraceOpen<'_>) -> Option<TraceHandle> {
    get().map(|hooks| (hooks.open_trace)(open))
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn read_window_script(args: &Args) -> Option<Vec<Ev>> {
    get().and_then(|hooks| (hooks.read_window_script)(args))
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn script_point(
    rt: &RuntimeCore,
    event: &Ev,
    last_down: (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
) -> Result<(f32, f32), String> {
    get().map_or_else(
        || Err(WITHOUT_TOOLING.to_owned()),
        |hooks| (hooks.script_point)(rt, event, last_down, drag_target),
    )
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn script_input_at(
    core: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    kind: &Kind,
    at: (f32, f32),
    t: Option<f64>,
) -> bool {
    get().is_some_and(|hooks| (hooks.script_input_at)(core, app, kind, at, t))
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[inline]
pub(crate) fn headless_overlay_standalone(
    host: OverlayHost,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    if let Some(hooks) = get() {
        return (hooks.headless_overlay_standalone)(host, args, scale);
    }
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}
