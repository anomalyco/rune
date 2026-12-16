//! Lazy `OnceLock` hook table decoupling `crate::window` from `crate::tooling`.
//!
//! Desktop window modules (`event_loop`, `geometry`, `host`, `host/init`, `host/stepping`,
//! `host/window_script`, `startup`, `win32/resize_sync/frame`, and `spec/erased` for standalone
//! overlays) call through [`WindowToolingHooks`] instead of calling `tooling`'s trace writer,
//! inspect socket launcher, window-script runner, launch/stall perf timers, interaction flusher,
//! or standalone headless window/overlay entrypoints directly. While `window` and `tooling` live in the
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

#[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test))]
use crate::AnyWindowSpec;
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
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
use crate::time::Instant;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) use super::Host as InspectHost;
#[cfg(test)]
pub(crate) use super::inspect::{
    CPU_MAX_SURFACE_DIM, test_apply_immediate_resize,
    test_mark_surface_dirty_clears_quiet_and_touches,
};
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) use super::inspect::{OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};

/// Matches `crate::tooling::inspect_socket::TOOLING_DISABLED_ERROR` so lean builds without
/// `tooling` or registered hooks reject `--inspect-socket` with the exact same diagnostic.
const INSPECT_TOOLING_DISABLED_ERROR: &str = "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";

/// Type-erased event-loop bridge for desktop `--inspect-socket`, backed by
/// `crate::tooling::inspect_socket::desktop_host::InspectBridge`.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) trait DesktopInspectBridge {
    /// Earliest timeout, fallback, paced-input, or recording tick deadline so the event loop
    /// sleeps via `WaitUntil` with zero polling.
    fn next_deadline(&self) -> Option<Instant>;
    /// Drains newly arrived socket requests and dispatches each on the UI thread.
    fn drain_requests(
        &mut self,
        hosts: &mut [Option<Box<dyn super::super::AnyHost>>],
        event_loop: &winit::event_loop::ActiveEventLoop,
        now: Instant,
    );
    /// Evaluates active paced batches, live recordings, offscreen fallbacks, and condition waits.
    fn poll_waits(&mut self, hosts: &mut [Option<Box<dyn super::super::AnyHost>>], now: Instant);
    /// Cancels pending frame captures across all live hosts before shutting down the inspector
    /// server so parked capture callbacks release their writer handles before teardown.
    fn shutdown_with_hosts(&mut self, hosts: &mut [Option<Box<dyn super::super::AnyHost>>]);
}

/// Heap-allocated handle to a live [`DesktopInspectBridge`], stored on [`crate::window::Windows`].
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) type InspectBridge = Box<dyn DesktopInspectBridge>;

/// How long a window may go without drawing its first frame before `--window-script` says it never
/// started.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) const WINDOW_SCRIPT_NO_FRAME: Duration = Duration::from_secs(10);

/// What one `--window-script` replay turn did: the lines it printed, and whether any input ran
/// (so a frame is owed).
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
#[derive(Debug, Default, PartialEq)]
pub(crate) struct WindowScriptTurn {
    pub lines: Vec<String>,
    pub ran: bool,
}

/// Dyn-compatible runtime view lent to a [`WindowScriptSession`] while replaying due events.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) trait WindowScriptTarget {
    fn rt(&self) -> &RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
}

/// Type-erased `--window-script` replay session, keeping parsed script `Ev`/`Kind` types inside
/// `crate::tooling`.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test
))]
pub(crate) trait WindowScriptSession {
    #[cfg_attr(test, allow(dead_code))]
    fn start(&mut self, at: Instant);
    #[cfg_attr(test, allow(dead_code))]
    fn next_at(&self) -> Option<Instant>;
    fn replay_due(&mut self, now: Instant, target: &mut dyn WindowScriptTarget)
    -> WindowScriptTurn;
}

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
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) open_window_script: fn(&Args, Instant) -> Option<Box<dyn WindowScriptSession>>,

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) headless_overlay_standalone: fn(OverlayHost, Args, f32) -> Result<(), StartError>,

    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test))]
    pub(crate) headless_window_spec: fn(AnyWindowSpec, Args, f32) -> Result<(), StartError>,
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
    HOOKS.get_or_init(|| hooks);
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
#[cfg_attr(test, allow(dead_code))]
#[inline]
pub(crate) fn open_window_script(
    args: &Args,
    created: Instant,
) -> Option<Box<dyn WindowScriptSession>> {
    get().and_then(|hooks| (hooks.open_window_script)(args, created))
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

#[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test))]
#[inline]
pub(crate) fn headless_window_spec(
    spec: AnyWindowSpec,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    if let Some(hooks) = get() {
        return (hooks.headless_window_spec)(spec, args, scale);
    }
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}
