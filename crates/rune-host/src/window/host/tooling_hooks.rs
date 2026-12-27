//! Lazy `OnceLock` hook table decoupling `crate::window` from `crate::tooling`.
//!
//! Desktop window modules (`event_loop`, `geometry`, `host`, `host/init`, `host/stepping`,
//! `host/window_script`, `startup`, and `win32/resize_sync/frame`) call through
//! [`WindowToolingHooks`] instead of calling `tooling`'s trace writer, inspect socket launcher,
//! window-script runner, launch/stall perf timers, interaction flusher, or standalone headless
//! window entrypoints directly. While `window` and `tooling` live in the same crate, the first
//! call invokes the lazy initializer installed via `register_bootstrap` (falling back to
//! `crate::ensure_el_hooks()` when called before a pre-main constructor); once `rune-devtools`
//! splits out, the facade crate installs that bootstrap or leaves the table unregistered for lean
//! builds.
//!
//! `spec/erased` also lowers `AnyWindowSpec` into the non-generic [`ErasedHeadlessSpec`]
//! descriptor types below so `crate::tooling` constructs `HostedWindow` and virtual-desktop
//! `Member` values without `window` naming tooling types. On desktop this module lives under
//! `window/host/` (re-exported as `crate::window::tooling_hooks`); on `wasm32`, `android`, and
//! `ios`, `window/mod.rs` mounts only `hosted_spec` when `tooling`, `hot`, `debug + devtools`, or
//! `test` is enabled, keeping lean non-desktop builds untouched and keeping `window/` at its
//! 40-file breadth ceiling.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod desktop {
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use std::path::{Path, PathBuf};
    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    use std::sync::OnceLock;
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use std::sync::{Arc, Mutex};
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use std::time::Duration;

    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    use crate::AnyWindowSpec;
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use crate::app::Args;
    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    use crate::app::{StartError, WITHOUT_TOOLING};
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use crate::runtime::{AppDriver, RuntimeCore, Waker};
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    use crate::time::Instant;

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub use super::super::Host as InspectHost;
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub use super::super::inspect::{
        CPU_MAX_SURFACE_DIM, test_apply_immediate_resize,
        test_mark_surface_dirty_clears_quiet_and_touches,
    };
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub use super::super::inspect::{OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};

    /// Matches `crate::tooling::inspect_socket::TOOLING_DISABLED_ERROR` so lean builds without
    /// `tooling` or registered hooks reject `--inspect-socket` with the exact same diagnostic.
    const INSPECT_TOOLING_DISABLED_ERROR: &str = "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";

    /// Type-erased event-loop bridge for desktop `--inspect-socket`, backed by
    /// `crate::tooling::inspect_socket::desktop_host::InspectBridge`.
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub trait DesktopInspectBridge {
        /// Earliest timeout, fallback, paced-input, or recording tick deadline so the event loop
        /// sleeps via `WaitUntil` with zero polling.
        fn next_deadline(&self) -> Option<Instant>;
        /// Drains newly arrived socket requests and dispatches each on the UI thread.
        fn drain_requests(
            &mut self,
            hosts: &mut [Option<Box<dyn super::super::super::AnyHost>>],
            event_loop: &winit::event_loop::ActiveEventLoop,
            now: Instant,
        );
        /// Evaluates active paced batches, live recordings, offscreen fallbacks, and condition waits.
        fn poll_waits(
            &mut self,
            hosts: &mut [Option<Box<dyn super::super::super::AnyHost>>],
            now: Instant,
        );
        /// Cancels pending frame captures across all live hosts before shutting down the inspector
        /// server so parked capture callbacks release their writer handles before teardown.
        fn shutdown_with_hosts(
            &mut self,
            hosts: &mut [Option<Box<dyn super::super::super::AnyHost>>],
        );
    }

    /// Heap-allocated handle to a live [`DesktopInspectBridge`], stored on [`crate::window::Windows`].
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub type InspectBridge = Box<dyn DesktopInspectBridge>;

    /// How long a window may go without drawing its first frame before `--window-script` says it never
    /// started.
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub const WINDOW_SCRIPT_NO_FRAME: Duration = Duration::from_secs(10);

    /// What one `--window-script` replay turn did: the lines it printed, and whether any input ran
    /// (so a frame is owed).
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[derive(Debug, Default, PartialEq)]
    #[doc(hidden)] pub struct WindowScriptTurn {
        pub lines: Vec<String>,
        pub ran: bool,
        pub input: bool,
    }

    /// Dyn-compatible runtime view lent to a [`WindowScriptSession`] while replaying due events.
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub trait WindowScriptTarget {
        fn rt(&self) -> &RuntimeCore;
        fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    }

    /// Type-erased `--window-script` replay session, keeping parsed script `Ev`/`Kind` types inside
    /// `crate::tooling`.
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub trait WindowScriptSession {
        #[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
        fn start(&mut self, at: Instant);
        #[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
        fn next_at(&self) -> Option<Instant>;
        fn replay_due(
            &mut self,
            now: Instant,
            target: &mut dyn WindowScriptTarget,
        ) -> WindowScriptTurn;
    }

    /// Per-frame timing metadata forwarded to a live [`TraceRecorder`].
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[derive(Clone, Copy, Debug, Default)]
    #[doc(hidden)] pub struct TraceFrameTiming {
        #[doc(hidden)] pub target_ms: Option<f64>,
        #[doc(hidden)] pub drawable: Option<u64>,
        #[doc(hidden)] pub continuous: bool,
        #[doc(hidden)] pub hz: Option<f64>,
    }

    /// Parameters required to open a native window trace writer via [`open_trace`].
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub struct TraceOpen<'a> {
        #[doc(hidden)] pub path: &'a PathBuf,
        #[doc(hidden)] pub size: (f32, f32),
        #[doc(hidden)] pub fps: f64,
        #[doc(hidden)] pub scale: f32,
        #[doc(hidden)] pub all: bool,
        #[cfg(target_os = "macos")]
        #[doc(hidden)] pub present: Option<(Arc<dyn crate::frame::present_time::Source>, Instant)>,
        #[doc(hidden)] pub surface: Arc<Mutex<crate::SurfaceStats>>,
        #[doc(hidden)] pub app_stats: Option<fn() -> String>,
    }

    /// Type-erased live trace writer owned by `Host` (and borrowed by Win32 drag-resize sync).
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub trait TraceRecorder {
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
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub type TraceHandle = Box<dyn TraceRecorder>;

    /// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub struct WindowToolingHooks {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        ))]
        #[doc(hidden)] pub dev_tooling_enabled: fn() -> bool,

        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        ))]
        #[doc(hidden)] pub check_inspect_launch_support: fn() -> Result<(), String>,

        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        ))]
        #[doc(hidden)] pub start_inspect_bridge:
            fn(&Path, Waker, Option<String>, bool) -> Result<InspectBridge, String>,

        #[cfg(debug_assertions)]
        #[doc(hidden)] pub launch_run_starts: fn(),

        #[cfg(debug_assertions)]
        #[doc(hidden)] pub launch_first_frame: fn(),

        #[cfg(debug_assertions)]
        #[doc(hidden)] pub perf_warn_timed: fn(&'static str, &mut dyn FnMut()),

        #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
        #[doc(hidden)] pub flush_interaction: fn(),

        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        ))]
        #[doc(hidden)] pub open_trace: fn(TraceOpen<'_>) -> TraceHandle,

        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
        ))]
        #[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
        #[doc(hidden)] pub open_window_script: fn(&Args, Instant) -> Option<Box<dyn WindowScriptSession>>,

        #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        #[doc(hidden)] pub headless_window_spec: fn(AnyWindowSpec, Args, f32) -> Result<(), StartError>,
    }

    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    static HOOKS: OnceLock<WindowToolingHooks> = OnceLock::new();

    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

    /// Registers the window tooling callback table. The first registration wins.
    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub fn register(hooks: WindowToolingHooks) {
        HOOKS.get_or_init(|| hooks);
    }

    /// Registers the lazy initializer invoked once on the first [`WindowToolingHooks`] lookup
    /// before [`register`] has been called. The first registration wins.
    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
    ))]
    #[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
        BOOTSTRAP.set(boot).ok();
    }

    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test, feature = "test-hooks"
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
        test, feature = "test-hooks"
    ))]
    #[cold]
    #[inline(never)]
    fn register_default() -> Option<&'static WindowToolingHooks> {
        if BOOTSTRAP.get().is_none() {
            rune_runtime::runtime::host_hooks::ensure_el_hooks();
        }
        if let Some(boot) = BOOTSTRAP.get() {
            boot();
        }
        HOOKS.get()
    }

    #[inline]
    #[doc(hidden)] pub fn dev_tooling_enabled() -> bool {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        ))]
        if let Some(hooks) = get() {
            return (hooks.dev_tooling_enabled)();
        }
        false
    }

    #[inline]
    #[doc(hidden)] pub fn check_inspect_launch_support() -> Result<(), String> {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks"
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
        test, feature = "test-hooks"
    ))]
    #[inline]
    #[doc(hidden)] pub fn start_inspect_bridge(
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
    #[doc(hidden)] pub fn launch_run_starts() {
        #[cfg(debug_assertions)]
        if let Some(hooks) = get() {
            (hooks.launch_run_starts)();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn launch_first_frame() {
        #[cfg(debug_assertions)]
        if let Some(hooks) = get() {
            (hooks.launch_first_frame)();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn perf_warn_timed<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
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
    #[doc(hidden)] pub fn flush_interaction() {
        #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
        if let Some(hooks) = get() {
            (hooks.flush_interaction)();
        }
    }

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[inline]
    #[doc(hidden)] pub fn open_trace(open: TraceOpen<'_>) -> Option<TraceHandle> {
        get().map(|hooks| (hooks.open_trace)(open))
    }

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn open_window_script(
        args: &Args,
        created: Instant,
    ) -> Option<Box<dyn WindowScriptSession>> {
        get().and_then(|hooks| (hooks.open_window_script)(args, created))
    }

    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn headless_window_spec(
        spec: AnyWindowSpec,
        args: Args,
        scale: f32,
    ) -> Result<(), StartError> {
        if let Some(hooks) = get() {
            return (hooks.headless_window_spec)(spec, args, scale);
        }
        Err(StartError::Window(WITHOUT_TOOLING.into()))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use desktop::*;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks"
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(dead_code)
)]
mod hosted_spec {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::AnyWindowSpec;
    use crate::app::{Args, StartError};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    use crate::overlay::OverlayHost;
    use crate::runtime::{AppDriver, RuntimeCore, Waker};

    /// Non-generic runtime/callback backend for a lowered `WindowSpec<S>` or
    /// `SharedWindowSpec<S>`, consumed by `crate::tooling::headless` and
    /// `crate::tooling::virtual_desktop`.
    #[doc(hidden)] pub trait HostedWindowBackend {
        fn rt(&self) -> &RuntimeCore;
        fn rt_mut(&mut self) -> &mut RuntimeCore;
        fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
        fn run_reopen(&mut self, has_visible_windows: bool) -> bool;
        fn run_power(&mut self, event: crate::app::shell_hooks::PowerEvent);
        fn run_clipboard_change(&mut self);
        fn run_on_close_request(&mut self) -> Option<crate::CloseResponse>;
        fn has_quit_request(&self) -> bool;
        fn run_on_quit_request(&mut self, reason: crate::QuitReason)
        -> Option<crate::QuitResponse>;
        fn run_on_close(&mut self);
        fn run_on_quit(&mut self);
        fn quit_cleanup_timeout(&self) -> Option<Duration>;
        fn keep_visible_during_quit_cleanup(&self) -> bool;
        fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup);
        fn run_open_url(&mut self, url: &str);
        fn run_open_files(&mut self, paths: &[PathBuf]);
        fn run_service(&mut self, message: &str, input: &crate::ServiceInput);
        fn run_share(&mut self, content: &crate::app::shell_hooks::SharedContent);
        fn drain_headless_updates(&mut self, drain_menus: &mut dyn FnMut());
        fn drain_desktop_updates(
            &mut self,
            drain_menus: &mut dyn FnMut(),
        ) -> crate::app::WindowRequests;
        fn has_updates(&self) -> bool;
        fn is_shared_stale(&self) -> bool;
        fn has_pending_shared_windows(&self) -> bool;
        fn take_pending_shared_windows(&mut self) -> Vec<AnyWindowSpec>;
        fn settle_ready_timeout(&self) -> Option<Duration>;
        fn is_settle_ready(&mut self) -> bool;
        fn has_compositor(&self) -> bool;
        fn compositor_supports_cpu(&self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        fn compositor_animating(&self) -> bool;
        fn compositor_features(&self) -> rune_gpu::Features;
        fn render_compositor(&mut self, args: crate::frame::compositor::CompositorArgs<'_>)
        -> bool;
        fn render_cpu_compositor(
            &mut self,
            args: crate::frame::compositor::CpuCompositorArgs<'_>,
        ) -> crate::frame::compositor::CpuCompositorOutcome;
        fn release_compositor_gpu(&mut self);
        fn drop_compositor(&mut self);
        fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String>;
        #[cfg(not(target_arch = "wasm32"))]
        fn text_idle_owed(&self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        fn text_idle_turn(&mut self) -> bool;
    }

    /// Parameters controlling how [`HostedWindowSource::build`] or [`HostedSharedSource::build`]
    /// materializes a runtime and optional guards/observability.
    #[doc(hidden)] pub struct HostedBuildRequest<'a> {
        #[doc(hidden)] pub scene: Option<&'a str>,
        #[doc(hidden)] pub size: (f32, f32),
        #[doc(hidden)] pub scale: f32,
        #[doc(hidden)] pub dark: bool,
        #[doc(hidden)] pub font_smoothing: Option<crate::FontSmoothing>,
        #[doc(hidden)] pub waker: Waker,
        #[doc(hidden)] pub connect_shared: bool,
        #[doc(hidden)] pub attach_guards: bool,
        #[doc(hidden)] pub keep_on_ready: bool,
        #[doc(hidden)] pub sync_window_options: bool,
        #[doc(hidden)] pub scope_observability: bool,
        #[doc(hidden)] pub take_observation_slot: bool,
        #[doc(hidden)] pub playground: Option<Option<String>>,
        #[doc(hidden)] pub variant: Option<String>,
    }

    /// Non-generic window parts materialized from a typed `WindowSpec<S>` or
    /// `SharedWindowSpec<S>`.
    #[doc(hidden)] pub struct HostedBuiltWindow {
        #[doc(hidden)] pub key: String,
        #[doc(hidden)] pub app: Box<dyn HostedWindowBackend>,
        #[doc(hidden)] pub handle: Option<crate::WindowHandle>,
        #[doc(hidden)] pub secondary: bool,
        #[doc(hidden)] pub options: crate::WindowOptions,
        #[doc(hidden)] pub shared_core: Arc<crate::app::SharedCore>,
        #[doc(hidden)] pub shortcuts_core: Arc<crate::app::shell_hooks::ShortcutsCore>,
        #[doc(hidden)] pub shortcuts: Option<crate::app::shell_hooks::ShortcutsGuard>,
        #[doc(hidden)] pub menus: Option<crate::app::shell_hooks::MenuGuard>,
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        #[doc(hidden)] pub overlay_defaults: Option<crate::overlay::OverlayDefaults>,
        #[doc(hidden)] pub native: crate::MacWindowOptions,
        #[doc(hidden)] pub chrome: crate::app::Chrome,
        #[doc(hidden)] pub titlebar: Option<crate::Titlebar>,
        #[doc(hidden)] pub fit_height: bool,
        #[doc(hidden)] pub centered: bool,
        #[doc(hidden)] pub color_scheme: crate::ColorScheme,
        #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
        #[doc(hidden)] pub aspect_ratio: Option<(f32, f32)>,
        #[doc(hidden)] pub keep_awake: bool,
        #[doc(hidden)] pub inhibit_shortcuts: bool,
        #[doc(hidden)] pub cpu_first: crate::CpuFirst,
        #[doc(hidden)] pub open: bool,
        #[doc(hidden)] pub keep_running: bool,
        #[doc(hidden)] pub min_size: Option<(f32, f32)>,
        #[doc(hidden)] pub initial_gpu: Option<Arc<crate::render::Gpu>>,
        #[doc(hidden)] pub frame_sink: Option<Box<dyn crate::app::FrameSink>>,
        #[doc(hidden)] pub gpu_frame_sink: Option<Box<dyn crate::app::GpuFrameSink>>,
        #[doc(hidden)] pub on_ready: Option<crate::app::OnWindow>,
        #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
        #[doc(hidden)] pub observability: Option<crate::frame::stage::HostObservability>,
        #[doc(hidden)] pub on_frame_observation: Option<crate::frame::stage::ObservationSlot>,
        #[cfg(feature = "hot")]
        #[doc(hidden)] pub state_addr: String,
    }

    /// Type-erased `WindowSpec<S>` builder handed from `window::spec::erased` to `crate::tooling`.
    #[doc(hidden)] pub trait HostedWindowSource {
        fn key(&self) -> &str;
        fn spec_size(&self) -> (f32, f32);
        fn physical_size(&self) -> Option<(u32, u32)>;
        fn apply_physical_size(&mut self, scale: f32);
        fn apply_pending_extra(&mut self);
        fn has_playground(&self) -> bool;
        fn fit_content_height(&self) -> bool;
        fn web_document(&self) -> bool;
        fn scene_names(&self) -> Vec<&'static str>;
        fn take_story_manifest(&mut self) -> rune_json::Value;
        fn try_resolve_args(&mut self, inherited: Args) -> Result<Args, StartError>;
        fn build(
            self: Box<Self>,
            req: HostedBuildRequest<'_>,
            on_core: &mut dyn FnMut(&mut RuntimeCore),
        ) -> Result<HostedBuiltWindow, StartError>;
    }

    /// Type-erased `SharedWindowSpec<S>` builder handed from `window::spec::erased` to
    /// `crate::tooling`.
    #[doc(hidden)] pub trait HostedSharedSource {
        fn key(&self) -> &str;
        fn spec_size(&self) -> (f32, f32);
        fn physical_size(&self) -> Option<(u32, u32)>;
        fn build(
            self: Box<Self>,
            req: HostedBuildRequest<'_>,
            on_core: &mut dyn FnMut(&mut RuntimeCore),
        ) -> HostedBuiltWindow;
    }

    /// Non-generic representation of [`AnyWindowSpec`] consumed by headless and virtual-desktop
    /// hosting.
    #[doc(hidden)] pub enum ErasedHeadlessSpec {
        Window(Box<dyn HostedWindowSource>),
        Shared(Box<dyn HostedSharedSource>),
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        Overlay(OverlayHost),
    }
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks"
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(unused_imports)
)]
#[doc(hidden)] pub use hosted_spec::*;
