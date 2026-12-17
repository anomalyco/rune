//! The app's lifetime beside its window. `App` runs an `AppSpec` with or without a window and
//! decides what closing it means; `AppHandle` opens, focuses, closes and feeds the running app
//! from any thread.
//!
//! The state, scene and text live with the app, not the window: closing the window keeps them,
//! and reopening shows the same UI, settled. Closing hides the window where the platform can
//! (macOS, Windows, X11) and destroys it on Wayland, where a hidden toplevel doesn't exist;
//! the GPU device and renderer stay either way.
//!
//! ```no_run
//! # use rune::{AppSpec, el};
//! # struct State { snapshot: String }
//! # enum Request { Activate(String), Snapshot(String), Quit }
//! # fn requests() -> Vec<Request> { Vec::new() }
//! # let spec = AppSpec::new("App", (640.0, 480.0), || State { snapshot: String::new() }, |_, _| el());
//! let app = rune::App::new(spec).windowless().keep_running();
//! let handle = app.handle();
//! std::thread::spawn(move || {
//!     for request in requests() {
//!         match request {
//!             Request::Activate(token) => handle.activate(token),
//!             Request::Snapshot(s) => handle.update(move |ui, _| ui.snapshot = s),
//!             Request::Quit => handle.quit(),
//!         }
//!     }
//! });
//! app.run();
//! ```

use std::sync::Arc;

use crate::el::Tx;

mod active_trim;
#[cfg(test)]
mod active_trim_tests;
mod app_args;
#[cfg(test)]
mod app_id_tests;
mod chrome_spec;
pub(crate) mod config;
pub(crate) mod dev_state;
mod frame_sink;
mod handle;
mod headless;
mod hooks;
mod keymap;
mod observability;
mod options;
mod pacing;
mod quit_request;
pub(crate) mod remote_notification;
#[cfg(test)]
mod remote_notification_tests;
mod requests;
mod run;
mod runtime_init;
pub(crate) mod saved_state;
pub(crate) mod service;
#[cfg(test)]
mod service_tests;
mod settle;
mod spec;
mod start;
pub(crate) mod tooling_hooks;
mod web;
mod web_island;

pub use app_args::{
    RELAUNCH_DROPS, extra_args, is_headless, set_app_id, set_extra_args, without_relaunch_drops,
};
pub use chrome_spec::Chrome;
pub use frame_sink::{
    CaptureEncode, CapturedFrame, CapturedGpuFrame, FnFrameSink, FrameSink, GpuFrameRequest,
    GpuFrameSink, capture_color_info, frame_sink_fn,
};
pub use handle::AppHandle;
pub use hooks::CloseResponse;
pub use quit_request::QuitResponse;
pub use remote_notification::{RemoteNotificationCompletion, RemoteNotificationFetchResult};
pub use saved_state::{MAX_SAVED_STATE_BYTES, SavedState, SavedStateRuntime};
pub use service::ServiceInput;
pub use spec::{AppSpec, initial_state};
pub use start::{
    run, run_windows, run_windows_with, run_windows_with_args, run_windows_with_cpu_first,
    run_with, try_run_windows_with, try_run_windows_with_args, try_run_windows_with_args_report,
    try_run_windows_with_cpu_first, try_run_windows_with_report,
};
pub use web::{FocusExit, GpuFallback, GpuFallbackStage};
pub use web_island::{IslandHandle, WebIsland};
pub(crate) use app_args::{ExtraArgsGuard, app_id, set_process_extra_args};
#[cfg(test)]
use app_args::{app_id_in, set_app_id_in};
#[cfg(test)]
pub(crate) use app_args::{extra_args_in, set_extra_args_in};
#[cfg(test)]
pub(crate) use runtime_init::runtime_for;
pub(crate) use runtime_init::runtime_for_configured;
pub(crate) use spec::{apply_scene, resolve_scene, try_apply_scene, with_scene};
pub(crate) use start::{RunScope, StartError, die, finish_start, finish_try_start_report, started};
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) use start::exit_process;
#[allow(unused_imports)]
pub(crate) use start::WITHOUT_TOOLING;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
pub(crate) use start::WindowFactory;
#[cfg(test)]
pub(crate) use start::{finish_try_start, with_process_exit_allowed};
#[cfg(target_arch = "wasm32")]
pub(crate) use web_island::IslandControl;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) use web_island::RedrawKey;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))] pub(crate) use web_island::{WebWindowEventTarget, classify_web_window_event};
pub(crate) use config::{ambient_period_from_fps, normalize_wheel_line, OnFrameLanded, RuntimeConfig};
#[cfg(any(debug_assertions, test))]
pub(crate) use dev_state::DevState;
pub(crate) use hooks::TurnScope;
pub(crate) use quit_request::{QuitCleanupHook, QuitRequestHook};
#[cfg(test)]
pub(crate) use requests::window_request_order;
pub(crate) use requests::{Activation, HandleQuitConsent, QuitDecisionCallback, Shared, SharedCore, WindowRequest, WindowRequests};
pub(crate) use saved_state::SavedStateHooks;
pub(crate) use web::{DEFAULT_TEST_ID_ATTRIBUTE, DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE, OnGpuFallback};
#[cfg(test)]
pub(crate) use web::normalize_test_id_attribute;
#[cfg(target_arch = "wasm32")]
pub(crate) use web::with_font;

pub(crate) type Update<S> = Box<dyn FnOnce(&mut S, &mut Tx) -> bool + Send>;
/// `App::on_window`'s hook, run after each native window creation.
pub(crate) type OnWindow = Box<dyn FnMut(&crate::WindowHandle)>;
/// `App::on_display_close`'s hook, run once on the UI thread before the event loop drops windows
/// and closes the native display connection.
pub(crate) type OnDisplayClose = Box<dyn FnOnce()>;
/// Default key identifying an app's primary window when [`App::window_key`] is unset.
pub(crate) const DEFAULT_WINDOW_KEY: &str = "main";

/// `App::on_displays`'s hook, run on the UI thread whenever connected displays change.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) type OnDisplays = Box<dyn FnMut(&crate::DisplayEvent, &[crate::Display])>;

/// An `AppSpec` with its lifetime: by default it opens one window and quits when it closes,
/// like `rune::run`.
pub struct App<S: 'static> {
    pub(crate) spec: AppSpec<S>,
    pub(crate) chrome: Chrome,
    pub(crate) titlebar: Option<crate::Titlebar>,
    init: run::AppInit<S>,
    argv: Option<Vec<String>>,
    pub(crate) open: bool,
    pub(crate) release_gpu: bool,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) release_gpu_minimized: Option<std::time::Duration>,
    pub(crate) cpu_first: crate::CpuFirst,
    pub(crate) keyboard_dispatch: crate::KeyboardDispatch,
    pub(crate) pointer_dispatch: crate::PointerDispatch,
    pub(crate) resize_sync: crate::ResizeSync,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) resize_edges: crate::ResizeEdges,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) transient: crate::window::spec::TransientSpec,
    pub(crate) gpu_loss_policy: crate::GpuLossPolicy,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) prewarm_effects_explicit: bool,
    pub(crate) prewarm_shaders: Vec<crate::ShaderSpec>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) accessory: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) standard_menus: bool,
    pub(crate) keep_running: bool,
    pub(crate) on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    pub(crate) on_quit_request: Option<QuitRequestHook<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    pub(crate) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(crate) on_quit: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) on_quit_cleanup: Option<QuitCleanupHook<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) keep_visible_during_quit_cleanup: bool,
    pub(crate) on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(not(any(target_os = "ios", target_os = "android", test)), allow(dead_code))]
    pub(crate) on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(crate) on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    pub(crate) on_power: Option<OnPower<S>>,
    pub(crate) on_clipboard_change: Option<OnClipboardChange<S>>,
    pub(crate) on_open_url: Option<OnOpenUrl<S>>,
    pub(crate) on_open_files: Option<OnOpenFiles<S>>,
    pub(crate) on_open_args: Option<OnOpenArgs<S>>,
    pub(crate) on_spotlight_open: Option<OnSpotlightOpen<S>>,
    pub(crate) on_share: Option<OnShare<S>>,
    pub(crate) on_services: service::ServiceHandlers<S>,
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) on_remote_notification_token: Option<remote_notification::OnRemoteNotificationToken<S>>,
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) on_remote_notification: Option<remote_notification::OnRemoteNotification<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) single_instance_dbus: bool,
    pub(crate) shared: Arc<Shared<S>>,
    /// Late-bound shared state slot created when [`App::shared_window`] registers secondary
    /// windows over `S` at startup.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) shared_state: Option<std::rc::Rc<crate::runtime::SharedState<S>>>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(crate) overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) web_overlays: Vec<PendingWebOverlay>,
    pub(crate) windows: Vec<crate::AnyWindowSpec>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) web_islands: Vec<(WebIsland<S>, IslandHandle)>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) redraw_key: Option<RedrawKey<S>>,
    pub(crate) on_window: Option<OnWindow>,
    pub(crate) on_window_released: Option<OnWindow>,
    pub(crate) on_ready: Option<OnWindow>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) on_window_geometry: Option<crate::window::geometry::OnWindowGeometry<S>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) on_edr_headroom: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    pub(crate) placement: crate::window::placement::AppPlacement<S>,
    pub(crate) on_display_close: Option<OnDisplayClose>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) on_displays: Option<OnDisplays>,
    pub(crate) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(crate) on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    pub(crate) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    pub(crate) observability: crate::frame::stage::WindowObservability,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) ambient_period: Option<std::time::Duration>,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) unfocused_period: Option<std::time::Duration>,
    /// `App::layout_seed`'s seed and keeper; only desktop windows use them.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) layout_seed: Option<crate::LayoutSeed>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) keep_layout: Option<Box<dyn FnMut(crate::LayoutSeed)>>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[allow(clippy::type_complexity)]
    pub(crate) same_tab_router: Option<Box<dyn Fn(&str) -> bool>>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) on_gpu_fallback: Option<OnGpuFallback>,
    pub(crate) macos_window: crate::MacWindowOptions,
    pub(crate) windows_window: crate::WindowsWindowOptions,
    pub(crate) linux_window: crate::LinuxWindowOptions,
    pub(crate) exclude_from_capture: Option<bool>,
    pub(crate) keep_awake: bool,
    pub(crate) inhibit_shortcuts: bool,
    pub(crate) system_chrome: crate::SystemChrome,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) confirm_leave: bool,
    pub(crate) color_scheme: crate::ColorScheme,
    pub(crate) window_backdrop: crate::WindowBackdrop,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) frame_latency: Option<u32>,
    pub(crate) rest_after: std::time::Duration,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) wide_color: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) wide_color_blend: crate::WideColorBlend,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) wide_color_depth: crate::WideColorDepth,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) vsync: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) present_mode: Option<rune_gpu::PresentMode>,
    pub(crate) gpu: Option<crate::render::Gpu>,
    pub(crate) compositor: Option<Box<dyn crate::compose::Compositor<S>>>,
    pub(crate) window_options: crate::WindowOptions,
    pub(crate) window_key: Option<String>,
    pub(crate) canvas_id: Option<String>,
    pub(crate) full_viewport: bool,
    pub(crate) fit_content_height: bool,
    pub(crate) resize_anchor: crate::ResizeAnchor,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) aspect_ratio: Option<(f32, f32)>,
    pub(crate) web_document: bool,
    pub(crate) web_automation: bool,
    pub(crate) click_through_empty: bool,
    pub(crate) preserve_host_focus: bool,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) web_idle_surface_reconfigure: Option<std::time::Duration>,
    /// `App::font_url`'s fonts, which a web app fetches before its first frame.
    #[cfg(target_arch = "wasm32")]
    pub(crate) font_urls: Vec<String>,
    /// `App::font_url_later`'s fonts, which a web app fetches after its first frame.
    #[cfg(target_arch = "wasm32")]
    pub(crate) late_font_urls: Vec<String>,
    /// `App::font_url_on_demand` / `App::font_url_for` fonts, fetched on web only when needed.
    #[cfg(target_arch = "wasm32")]
    pub(crate) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(crate) float_on_open: bool,
    /// `App::app_id`: per-window Wayland `app_id` / X11 `WM_CLASS` override; falls back to `rune::set_app_id`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) app_id: Option<String>,
    /// `App::flash_wait`: bounded Wayland wait for `WindowHandle::flash(true)` before programmatic close/quit.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) flash_wait: Option<std::time::Duration>,
    /// `App::open_inactive`: the first open leaves focus where it is.
    pub(crate) open_inactive: bool,
    /// `App::maximized`, `App::full_screen`: how the window's first open shows it.
    pub(crate) open_as: crate::windows::OpenAs,
    pub(crate) runtime: RuntimeConfig<S>,
    pub(crate) playground: Option<tooling_hooks::ErasedPlayground<S>>,
    /// `playground::attach`, set by `App::playground`: a window calls it through this, so an app
    /// without a playground doesn't link it.
    pub(crate) attach_playground: Option<tooling_hooks::AttachPlayground<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) settle_ready: Option<settle::SettleReady<S>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    pub(crate) frame_sink: Option<Box<dyn FrameSink>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    pub(crate) gpu_frame_sink: Option<Box<dyn GpuFrameSink>>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", test)), allow(dead_code))]
    pub(crate) inspect_socket: Option<String>,
    #[cfg(debug_assertions)]
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) dev_state: Option<DevState<S>>,
    pub(crate) saved_state: SavedStateHooks<S>,
}

impl<S: 'static> App<S> {
    pub fn new(spec: AppSpec<S>) -> Self {
        ensure_host_hooks();
        if spec.on_key.is_some() {
            rune_core::render_used::mark_layer_isolation();
        }
        let shared: Arc<Shared<S>> = Arc::default();
        shared.shortcuts.named(spec.title);
        App {
            spec,
            chrome: Chrome::DEFAULT,
            titlebar: None,
            init: run::AppInit::Spec,
            argv: None,
            open: true,
            release_gpu: false,
            release_gpu_minimized: None,
            cpu_first: crate::CpuFirst::Auto,
            keyboard_dispatch: crate::KeyboardDispatch::Batched,
            pointer_dispatch: crate::PointerDispatch::Batched,
            resize_sync: crate::ResizeSync::Auto,
            resize_edges: crate::ResizeEdges::Auto,
            transient: crate::window::spec::TransientSpec::default(),
            gpu_loss_policy: crate::GpuLossPolicy::Recover,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_loss_latch: None,
            prewarm_effects: crate::PrewarmEffects::NONE,
            prewarm_effects_explicit: false,
            prewarm_shaders: Vec::new(),
            accessory: false,
            standard_menus: false,
            keep_running: false,
            on_close_request: None,
            on_quit_request: None,
            on_open_failed: None,
            on_close: None,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            on_rest: None,
            on_active_trim: None,
            on_memory_warning: None,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
            on_open_url: None,
            on_open_files: None,
            on_open_args: None,
            on_spotlight_open: None,
            on_share: None,
            on_services: service::ServiceHandlers::default(),
            on_remote_notification_token: None,
            on_remote_notification: None,
            single_instance_dbus: true,
            shared,
            shared_state: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            overlays: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            web_overlays: Vec::new(),
            windows: Vec::new(),
            web_islands: Vec::new(),
            redraw_key: None,
            on_window: None,
            on_window_released: None,
            on_ready: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_window_event: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_window_geometry: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_edr_headroom: None,
            placement: Default::default(),
            on_display_close: None,
            on_displays: None,
            on_frame_encoded: None,
            on_frame_presented: None,
            on_frame_drawn: None,
            observability: crate::frame::stage::WindowObservability::default(),
            ambient_period: None,
            unfocused_period: None,
            layout_seed: None,
            keep_layout: None,
            same_tab_router: None,
            on_gpu_fallback: None,
            macos_window: crate::MacWindowOptions::default(),
            windows_window: crate::WindowsWindowOptions::default(),
            linux_window: crate::LinuxWindowOptions::default(),
            exclude_from_capture: None,
            keep_awake: false,
            inhibit_shortcuts: false,
            system_chrome: crate::SystemChrome::default(),
            confirm_leave: false,
            color_scheme: crate::ColorScheme::System,
            window_backdrop: crate::WindowBackdrop::None,
            frame_latency: None,
            rest_after: crate::window::rest::REST_AFTER,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            wide_color_depth: crate::WideColorDepth::Float16,
            vsync: true,
            present_mode: None,
            gpu: None,
            compositor: None,
            window_options: crate::WindowOptions::default(),
            window_key: None,
            canvas_id: None,
            full_viewport: false,
            fit_content_height: false,
            resize_anchor: crate::ResizeAnchor::TopLeft,
            aspect_ratio: None,
            web_document: false,
            web_automation: false,
            click_through_empty: false,
            preserve_host_focus: false,
            web_idle_surface_reconfigure: Some(DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE),
            #[cfg(target_arch = "wasm32")]
            font_urls: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            late_font_urls: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            on_demand_fonts: Vec::new(),
            float_on_open: false,
            app_id: None,
            flash_wait: None,
            open_inactive: false,
            open_as: crate::windows::OpenAs::Normal,
            runtime: RuntimeConfig::default(),
            playground: None,
            attach_playground: None,
            settle_ready: None,
            frame_sink: None,
            gpu_frame_sink: None,
            inspect_socket: None,
            #[cfg(debug_assertions)]
            dev_state: None,
            saved_state: SavedStateHooks::with_staged_root(),
        }
    }

    /// Creates an [`App`] from `spec`, building the first state with `init` instead of
    /// [`AppSpec::init`].
    ///
    /// Unlike [`AppSpec::init`] (`fn() -> S`), `init` may capture and move non-`Copy` handles
    /// created before `App::run` (such as channels, observers, or frame gates) into `S` without
    /// thread-local globals. Scenes (`--scene`) and saved-state restoration still apply on top.
    /// Equivalent to `App::new(spec).init(init)`.
    pub fn new_with(spec: AppSpec<S>, init: impl FnOnce() -> S + 'static) -> Self {
        Self::new(spec).init(init)
    }

    /// Resolved key for this app's primary window (`App::window_key`, defaulting to `"main"`).
    pub(crate) fn primary_window_key(&self) -> &str {
        self.window_key.as_deref().unwrap_or(DEFAULT_WINDOW_KEY)
    }

    /// Adds a transparent overlay with its own state, hidden until `OverlayHandle::show`.
    /// Bare specs preserve primary-display edge placement and never request key focus;
    /// `OverlaySpec::options` selects displays, placement and native input policy.
    /// Uses this app's fonts and font smoothing (`OverlaySpec::font_smoothing` overrides it).
    /// Headless runs host overlays under `spec.name` (listed by `--list-windows`,
    /// selectable with `--window` and script `"window"`, and composited on `--desktop`).
    pub fn overlay<T: 'static>(&mut self, spec: crate::OverlaySpec<T>, state: T) -> crate::overlay::OverlayHandle<T> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let mut spec = spec;
            if spec.runtime.emoji_family.is_none() {
                spec.runtime.emoji_family = self.runtime.emoji_family.clone();
            }
            if spec.runtime.script_fallbacks.is_empty() {
                spec.runtime.script_fallbacks = self.runtime.script_fallbacks.clone();
            }
            if spec.runtime.family_features.is_empty() {
                spec.runtime.family_features = self.runtime.family_features.clone();
            }
            let defaults = crate::overlay::AppOverlayDefaults {
                font_smoothing: self.runtime.font_smoothing,
                wheel_glide: self.runtime.wheel_glide,
                wheel_curve: self.runtime.wheel_curve,
                wheel_line: self.runtime.wheel_line,
                trackpad_momentum: self.runtime.trackpad_momentum,
                in_window_popup_menus: self.runtime.in_window_popup_menus,
            };
            let (mut overlay, handle) = crate::overlay::OverlayHost::new(spec, state, &self.spec, defaults);
            overlay.set_prewarm_effects(self.prewarm_effects);
            overlay.inherit_prewarm_shaders(&self.prewarm_shaders);
            if let Some(latch) = &self.gpu_loss_latch {
                overlay.set_gpu_loss_latch(Some(Arc::clone(latch)));
            }
            self.overlays.push(Box::new(overlay));
            handle
        }
        #[cfg(target_arch = "wasm32")]
        {
            let defaults = self.web_overlay_defaults();
            let (pending, handle) = PendingWebOverlay::new(spec, state, &defaults);
            self.web_overlays.push(pending);
            handle
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            let _ = (spec, state);
            crate::overlay::OverlayHandle::disconnected()
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn web_overlay_defaults(&self) -> WebOverlayDefaults {
        WebOverlayDefaults {
            fonts: self.spec.fonts,
            families: self.spec.families,
            emoji_family: self.runtime.emoji_family.clone(),
            script_fallbacks: self.runtime.script_fallbacks.clone(),
            family_features: self.runtime.family_features.clone(),
            font_smoothing: self.runtime.font_smoothing,
            wheel_glide: self.runtime.wheel_glide,
            wheel_curve: self.runtime.wheel_curve,
            wheel_line: self.runtime.wheel_line,
            trackpad_momentum: self.runtime.trackpad_momentum,
            in_window_popup_menus: self.runtime.in_window_popup_menus,
        }
    }

    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(dead_code))]
    pub(crate) fn has_pending_headless_overlays(&self) -> bool {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        { !self.overlays.is_empty() || self.shared.core.has_overlays() }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        false
    }

    /// Adds an ordinary window with its own state type to this app's event loop, such as a
    /// settings window beside the main one. `spec.options` applies (`visible: false` creates it
    /// hidden, or defers native creation until the first show on Wayland where there is no hidden
    /// toplevel; `App::windowless` on its app defers creation everywhere), and either handle opens
    /// it later.
    /// Focus, input, clocks and redraws stay with each window; quitting, the Dock icon and
    /// accessory mode stay with the process.
    ///
    /// Closing it hides it and runs its `on_close`, like `keep_running`: reopening shows the
    /// same state (Wayland destroys and recreates the window). It never keeps the app running
    /// alone: the app still ends with its own window, and `Tx::quit` from either quits both.
    /// Headless tools select it with `--window KEY`; otherwise `--scene` and `--size` are left
    /// to the primary window.
    pub fn window<T: 'static>(&mut self, spec: crate::WindowSpec<T>) -> (AppHandle<T>, crate::WindowHandle) {
        let (app, window) = (spec.app.handle(), crate::WindowHandle::new(&spec.key));
        self.windows.push(crate::AnyWindowSpec::secondary(spec, window.clone()));
        (app, window)
    }

    /// Adds a secondary native window that renders and mutates this app's own state `S` with a
    /// separate view function, retained tree, focus, clocks, and accessibility tree.
    ///
    /// Mutating `S` in either window (via a handler, `poll`, or [`AppHandle::update`])
    /// automatically marks every window sharing `S` dirty and wakes it for the next frame.
    /// Closing the secondary window drops only that window without dropping `S` or closing the
    /// primary window (so it can be opened again later with [`Tx::open_shared_window`] or
    /// [`AppHandle::open_shared_window`]); opt into hide-on-close with
    /// [`SharedWindowSpec::keep_running`](crate::SharedWindowSpec::keep_running). It never keeps
    /// the app running alone.
    pub fn shared_window(&mut self, spec: crate::SharedWindowSpec<S>) -> crate::WindowHandle {
        let shared_state = self
            .shared_state
            .get_or_insert_with(crate::runtime::SharedState::empty)
            .clone();
        let window = crate::WindowHandle::new(&spec.key);
        self.windows.push(crate::AnyWindowSpec::shared_secondary(
            spec,
            shared_state,
            window.clone(),
        ));
        window
    }

    /// Sets how long Rune's shared native clipboard worker (and on Linux, its Wayland
    /// data-control or X11 selection thread and connection) stays alive after its last request
    /// while Rune owns no selection and holds no pending secret clear.
    ///
    /// `None` (the default) keeps the clipboard worker alive for the life of the process once
    /// started. `Some(duration)` closes the idle backend connection and exits the clipboard
    /// threads `duration` after the last request or after an owned selection is lost
    /// (`cancelled` on Wayland, `SelectionClear` on X11); the next copy or paste restarts them
    /// on demand.
    ///
    /// Applies process-wide from here on, including to an idle clipboard worker already
    /// running. Ignored on the web.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (640.0, 480.0), || (), |_, _| el()))
    ///     .clipboard_keep_alive(Some(Duration::from_secs(10)))
    ///     .run();
    /// ```
    pub fn clipboard_keep_alive(self, keep_alive: Option<std::time::Duration>) -> Self {
        shell_hooks::clipboard_set_keep_alive(keep_alive);
        self
    }

    /// Bounds how long programmatic window close (`WindowHandle::close`, `AppHandle::close`,
    /// `Tx::close_window`) and app quit (`AppHandle::quit`, `Tx::quit`) wait on Wayland for a
    /// pending [`WindowHandle::flash(true)`](crate::WindowHandle::flash) request to finish
    /// compositor processing (`xdg_activation_v1.activate` followed by `wl_display.sync`).
    ///
    /// Defaults to `None` (no wait). `Some(Duration::ZERO)` behaves like `None`. While waiting,
    /// the Wayland `wl_surface` stays mapped before `on_close`, `on_quit`, or teardown run. Once
    /// a wait expires without confirmation, the close or quit proceeds and this window latches so
    /// later `flash(true)` calls still issue non-blocking requests without holding up closes or
    /// quits until a later request completes or the window is shown again.
    ///
    /// User-initiated `CloseRequested`, `flash(false)`, `WindowEvent::Destroyed`,
    /// `QuitReason::SessionEnd`, fatal display errors, and terminal GPU loss bypass or cancel the
    /// wait immediately. No-op off Wayland, in headless mode, and on the web.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Alerts", (480.0, 320.0), || (), |_, _| el()))
    ///     .flash_wait(Some(Duration::from_secs(5)))
    ///     .run();
    /// ```
    pub fn flash_wait(mut self, wait: Option<std::time::Duration>) -> Self {
        self.flash_wait = wait.filter(|d| !d.is_zero());
        self
    }

    /// Blending transfer space used when [`Self::wide_color`] is enabled (default
    /// [`WideColorBlend::Linear`](crate::WideColorBlend::Linear)).
    ///
    /// Pass [`WideColorBlend::Srgb`](crate::WideColorBlend::Srgb) to keep gamma-space sRGB
    /// blending (`Rgba16Float` with `EXTENDED_SRGB`, `srgb_blend = true`) matching SDR CSS and
    /// Core Animation compositing while preserving out-of-sRGB-gamut Display P3 UI colours
    /// ([`Color::p3`](crate::Color::p3), [`oklch_wide`](crate::oklch_wide)). Ignored when
    /// `wide_color` is `false`. On surfaces that only advertise `EXTENDED_SRGB_LINEAR` (such as
    /// DX12 scRGB), wide-color surfaces fall back to linear-light blending (`srgb_blend = false`).
    /// Note: Display P3 raster images and video currently clamp to the sRGB gamut while gamma
    /// blending is active.
    pub fn wide_color_blend(mut self, blend: crate::WideColorBlend) -> Self {
        self.wide_color_blend = blend;
        self
    }

    /// Drawable storage format used when [`Self::wide_color`] is enabled (default
    /// [`WideColorDepth::Float16`](crate::WideColorDepth::Float16)).
    ///
    /// Pass [`WideColorDepth::Compact`](crate::WideColorDepth::Compact) to halve opaque native
    /// Metal drawable memory to 4 bytes per pixel using 10-bit extended-range `BGR10_XR_sRGB`
    /// (for [`WideColorBlend::Linear`](crate::WideColorBlend::Linear)) or `BGR10_XR` (for
    /// [`WideColorBlend::Srgb`](crate::WideColorBlend::Srgb)) on Apple GPUs (`Apple3+`).
    /// Ignored when `wide_color` is `false`, on transparent windows, on `GpuBackend::Wgpu`, and on
    /// non-Metal backends, all of which keep `Rgba16Float`.
    pub fn wide_color_depth(mut self, depth: crate::WideColorDepth) -> Self {
        self.wide_color_depth = depth;
        self
    }

    /// Allow the window, Android `RuneView` surface, or web canvas to composite translucent pixels
    /// over what sits behind it (desktop windows on native, translucent Android windows/overlays,
    /// or host HTML/CSS/WebGL content on web). Defaults to `false` (opaque).
    ///
    /// Shorthand for setting [`WindowOptions::transparent`](crate::WindowOptions::transparent);
    /// calling [`Self::window_options`] afterward replaces `WindowOptions` unless that value also
    /// enables `transparent`.
    pub fn transparent(mut self, transparent: bool) -> Self {
        self.window_options.transparent = transparent;
        self
    }

    /// A handle for other threads; requests made before `run` apply once it starts.
    pub fn handle(&self) -> AppHandle<S> {
        AppHandle {
            shared: self.shared.clone(),
        }
    }
}

mod memory;
pub use memory::{
    IslandMemory, IslandMemorySharing, RuntimeMemory, SharedIslandMemory, SurfaceConfigSummary,
};

pub(crate) mod args;
pub(crate) mod headless_run;
pub use args::Args;
pub use headless_run::{
    HeadlessRun, PointerAction, ScriptEvent, ScriptPoint, TimedEvent, WindowFrame, headless_run,
};
pub(crate) mod shell_hooks;
pub use shell_hooks::PowerEvent;
pub(crate) use shell_hooks::{
    OnClipboardChange, OnOpenArgs, OnOpenFiles, OnOpenUrl, OnPower, OnShare, OnSpotlightOpen,
};
pub(crate) mod menu;
#[cfg(target_arch = "wasm32")]
use crate::platform::target_hooks::{PendingWebOverlay, WebOverlayDefaults};

#[inline]
pub(crate) fn ensure_host_hooks() {
    #[cfg(target_arch = "wasm32")]
    crate::platform::target_hooks::ensure_wasm_el_hooks();
    #[cfg(not(target_arch = "wasm32"))]
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
}
mod shortcuts;

#[cfg(test)]
mod memory_tests;
#[cfg(test)]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
mod try_run_tests;
pub(crate) mod shared_runtime;
pub(crate) mod flags;
pub(crate) mod headless_stepper;
