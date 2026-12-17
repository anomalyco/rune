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
    use crate::app::Args;
    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test))]
    use crate::app::{StartError, WITHOUT_TOOLING};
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
    pub(crate) use super::super::Host as InspectHost;
    #[cfg(test)]
    pub(crate) use super::super::inspect::{
        CPU_MAX_SURFACE_DIM, test_apply_immediate_resize,
        test_mark_surface_dirty_clears_quiet_and_touches,
    };
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    pub(crate) use super::super::inspect::{OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};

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

    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test
    ))]
    static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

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

    /// Registers the lazy initializer invoked once on the first [`WindowToolingHooks`] lookup
    /// before [`register`] has been called. The first registration wins.
    #[cfg(any(
        debug_assertions,
        feature = "tooling",
        feature = "hot",
        feature = "devtools",
        test
    ))]
    pub(crate) fn register_bootstrap(boot: fn()) {
        BOOTSTRAP.set(boot).ok();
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
        if BOOTSTRAP.get().is_none() {
            rune_runtime::runtime::host_hooks::ensure_el_hooks();
        }
        if let Some(boot) = BOOTSTRAP.get() {
            boot();
        }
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
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use desktop::*;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)),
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
    pub(crate) trait HostedWindowBackend {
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
    pub(crate) struct HostedBuildRequest<'a> {
        pub(crate) scene: Option<&'a str>,
        pub(crate) size: (f32, f32),
        pub(crate) scale: f32,
        pub(crate) dark: bool,
        pub(crate) font_smoothing: Option<crate::FontSmoothing>,
        pub(crate) waker: Waker,
        pub(crate) connect_shared: bool,
        pub(crate) attach_guards: bool,
        pub(crate) keep_on_ready: bool,
        pub(crate) sync_window_options: bool,
        pub(crate) scope_observability: bool,
        pub(crate) take_observation_slot: bool,
        pub(crate) playground: Option<Option<String>>,
        pub(crate) variant: Option<String>,
    }

    /// Non-generic window parts materialized from a typed `WindowSpec<S>` or
    /// `SharedWindowSpec<S>`.
    pub(crate) struct HostedBuiltWindow {
        pub(crate) key: String,
        pub(crate) app: Box<dyn HostedWindowBackend>,
        pub(crate) handle: Option<crate::WindowHandle>,
        pub(crate) secondary: bool,
        pub(crate) options: crate::WindowOptions,
        pub(crate) shared_core: Arc<crate::app::SharedCore>,
        pub(crate) shortcuts_core: Arc<crate::app::shell_hooks::ShortcutsCore>,
        pub(crate) shortcuts: Option<crate::app::shell_hooks::ShortcutsGuard>,
        pub(crate) menus: Option<crate::app::shell_hooks::MenuGuard>,
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        pub(crate) overlay_defaults: Option<crate::overlay::OverlayDefaults>,
        pub(crate) native: crate::MacWindowOptions,
        pub(crate) chrome: crate::app::Chrome,
        pub(crate) titlebar: Option<crate::Titlebar>,
        pub(crate) fit_height: bool,
        pub(crate) centered: bool,
        pub(crate) color_scheme: crate::ColorScheme,
        pub(crate) resize_anchor: crate::ResizeAnchor,
        pub(crate) aspect_ratio: Option<(f32, f32)>,
        pub(crate) keep_awake: bool,
        pub(crate) inhibit_shortcuts: bool,
        pub(crate) cpu_first: crate::CpuFirst,
        pub(crate) open: bool,
        pub(crate) keep_running: bool,
        pub(crate) min_size: Option<(f32, f32)>,
        pub(crate) initial_gpu: Option<Arc<crate::render::Gpu>>,
        pub(crate) frame_sink: Option<Box<dyn crate::app::FrameSink>>,
        pub(crate) gpu_frame_sink: Option<Box<dyn crate::app::GpuFrameSink>>,
        pub(crate) on_ready: Option<crate::app::OnWindow>,
        pub(crate) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
        pub(crate) observability: Option<crate::frame::stage::HostObservability>,
        pub(crate) on_frame_observation: Option<crate::frame::stage::ObservationSlot>,
        #[cfg(feature = "hot")]
        pub(crate) state_addr: String,
    }

    /// Type-erased `WindowSpec<S>` builder handed from `window::spec::erased` to `crate::tooling`.
    pub(crate) trait HostedWindowSource {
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
    pub(crate) trait HostedSharedSource {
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
    pub(crate) enum ErasedHeadlessSpec {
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
    test
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)),
    allow(unused_imports)
)]
pub(crate) use hosted_spec::*;
