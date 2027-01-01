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
#[doc(hidden)] pub mod app_args;
mod chrome_spec;
#[doc(hidden)] pub mod config;
#[doc(hidden)] pub mod crash;
#[doc(hidden)] pub mod dev_state;
#[doc(hidden)] pub mod frame_sink;
#[doc(hidden)] pub mod handle;
#[doc(hidden)] pub mod headless;
#[doc(hidden)] pub mod hooks;
#[doc(hidden)] pub mod io_source;
mod keymap;
#[doc(hidden)] pub mod launch_reason;
mod observability;
#[doc(hidden)] pub mod options;
mod pacing;
mod quit_request;
#[doc(hidden)] pub mod remote_notification;
#[doc(hidden)] pub mod requests;
#[doc(hidden)] pub mod run;
pub(crate) mod runtime_init;
#[doc(hidden)] pub mod saved_state;
#[doc(hidden)] pub mod service;
#[doc(hidden)] pub mod settle;
#[doc(hidden)] pub mod spec;
#[doc(hidden)] pub mod start;
#[doc(hidden)] pub mod tooling_hooks;
#[doc(hidden)] pub mod web;
#[doc(hidden)] pub mod web_island;

pub use app_args::{
    RELAUNCH_DROPS, extra_args, is_headless, set_app_id, set_extra_args, without_relaunch_drops,
};
pub use chrome_spec::Chrome;
pub use observability::StallReport;
pub use crash::{
    CrashFrame, CrashKind, CrashReport, MAX_CRASH_REPORTS, PendingCrashReport,
    acknowledge_crash_report, acknowledge_crash_report_in, peek_crash_reports,
    peek_crash_reports_in, take_crash_reports, take_crash_reports_in,
};
pub use frame_sink::{
    CaptureEncode, CapturedFrame, CapturedGpuFrame, FnFrameSink, FrameSink, GpuFrameRequest,
    GpuFrameSink, capture_color_info, frame_sink_fn,
};
pub use handle::AppHandle;
pub use hooks::CloseResponse;
pub use io_source::{IoAction, IoControl, IoInterest, IoReadiness, IoSourceError, IoSourceHandle, NativeIoSource, io_sources_supported};
pub use launch_reason::{LaunchReason, launch_reason, launched_at_login};
pub use quit_request::{QuitKeyEvent, QuitKeyResponse, QuitResponse};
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
#[doc(hidden)] pub use app_args::{ExtraArgsGuard, app_id, set_process_extra_args};
#[cfg(any(test, feature = "test-hooks"))]
use app_args::{app_id_in, set_app_id_in};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use app_args::{extra_args_in, set_extra_args_in};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use runtime_init::runtime_for;
#[doc(hidden)] pub use runtime_init::runtime_for_configured;
#[doc(hidden)] pub use spec::{apply_scene, resolve_scene, try_apply_scene, with_scene};
#[doc(hidden)] pub use start::{RunScope, StartError, die, finish_start, finish_try_start_report, started};
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub use start::exit_process;
#[allow(unused_imports)]
#[doc(hidden)] pub use start::WITHOUT_TOOLING;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub use start::WindowFactory;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use start::{finish_try_start, with_process_exit_allowed};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use web_island::IslandControl;
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub use web_island::RedrawKey;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test, feature = "test-hooks"))] #[doc(hidden)] pub use web_island::{WebWindowEventTarget, classify_web_window_event};
#[doc(hidden)] pub use config::{ambient_period_from_fps, normalize_trackpad_scroll_multiplier, normalize_wheel_line, OnFrameLanded, RuntimeConfig};
pub use config::SharedPopupHost;
#[cfg(any(debug_assertions, test, feature = "test-hooks"))]
#[doc(hidden)] pub use dev_state::DevState;
#[doc(hidden)] pub use hooks::TurnScope;
#[doc(hidden)] pub use quit_request::{QuitCleanupHook, QuitKeyHook, QuitRequestHook};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use requests::window_request_order;
#[doc(hidden)] pub use requests::{Activation, HandleQuitConsent, QuitDecisionCallback, Shared, SharedCore, WindowRequest, WindowRequests};
#[doc(hidden)] pub use saved_state::SavedStateHooks;
#[doc(hidden)] pub use web::{DEFAULT_TEST_ID_ATTRIBUTE, DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE, OnGpuFallback};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use web::normalize_test_id_attribute;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use web::with_font;

#[doc(hidden)] pub type Update<S> = Box<dyn FnOnce(&mut S, &mut Tx) -> bool + Send>;
/// `App::on_window`'s hook, run after each native window creation.
#[doc(hidden)] pub type OnWindow = Box<dyn FnMut(&crate::WindowHandle)>;
/// `App::on_display_close`'s hook, run once on the UI thread before the event loop drops windows
/// and closes the native display connection.
#[doc(hidden)] pub type OnDisplayClose = Box<dyn FnOnce()>;
/// Default key identifying an app's primary window when [`App::window_key`] is unset.
#[doc(hidden)] pub const DEFAULT_WINDOW_KEY: &str = "main";

/// `App::on_displays`'s hook, run on the UI thread whenever connected displays change.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnDisplays = Box<dyn FnMut(&crate::DisplayEvent, &[crate::Display])>;

/// `App::on_active_space`'s hook, run on the UI thread when the active Space changes on macOS.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnActiveSpace<S> = fn(&mut S, &mut Tx);

/// An `AppSpec` with its lifetime: by default it opens one window and quits when it closes,
/// like `rune::run`.
pub struct App<S: 'static> {
    #[doc(hidden)] pub spec: AppSpec<S>,
    #[doc(hidden)] pub chrome: Chrome,
    #[doc(hidden)] pub titlebar: Option<crate::Titlebar>,
    #[doc(hidden)] pub init: run::AppInit<S>,
    #[doc(hidden)] pub argv: Option<Vec<String>>,
    #[doc(hidden)] pub open: bool,
    #[doc(hidden)] pub windowless_if: Option<Box<dyn FnOnce(LaunchReason) -> bool>>,
    #[doc(hidden)] pub release_gpu: bool,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub release_gpu_minimized: Option<std::time::Duration>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub release_surface_hidden: Option<std::time::Duration>,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub keyboard_dispatch: crate::KeyboardDispatch,
    #[doc(hidden)] pub pointer_dispatch: crate::PointerDispatch,
    #[doc(hidden)] pub resize_sync: crate::ResizeSync,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub resize_edges: crate::ResizeEdges,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub transient: crate::window::spec::TransientSpec,
    #[doc(hidden)] pub gpu_loss_policy: crate::GpuLossPolicy,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub prewarm_effects_explicit: bool,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub accessory: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub standard_menus: bool,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> CloseResponse>,
    #[doc(hidden)] pub on_quit_request: Option<QuitRequestHook<S>>,
    #[doc(hidden)] pub on_quit_key: Option<QuitKeyHook<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub on_quit_cleanup: Option<QuitCleanupHook<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub keep_visible_during_quit_cleanup: bool,
    #[doc(hidden)] pub on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(not(any(target_os = "ios", target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_power: Option<OnPower<S>>,
    #[doc(hidden)] pub on_clipboard_change: Option<OnClipboardChange<S>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub on_active_space: Option<OnActiveSpace<S>>,
    #[doc(hidden)] pub on_open_url: Option<OnOpenUrl<S>>,
    #[doc(hidden)] pub on_open_files: Option<OnOpenFiles<S>>,
    #[doc(hidden)] pub on_open_args: Option<OnOpenArgs<S>>,
    #[doc(hidden)] pub on_spotlight_open: Option<OnSpotlightOpen<S>>,
    #[doc(hidden)] pub on_share: Option<OnShare<S>>,
    #[doc(hidden)] pub on_services: service::ServiceHandlers<S>,
    #[cfg_attr(not(any(target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub on_remote_notification_token: Option<remote_notification::OnRemoteNotificationToken<S>>,
    #[cfg_attr(not(any(target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub on_remote_notification: Option<remote_notification::OnRemoteNotification<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub single_instance_dbus: bool,
    #[doc(hidden)] pub shared: Arc<Shared<S>>,
    /// Late-bound shared state slot created when [`App::shared_window`] registers secondary
    /// windows over `S` at startup.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub shared_state: Option<std::rc::Rc<crate::runtime::SharedState<S>>>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_overlays: Vec<PendingWebOverlay>,
    #[doc(hidden)] pub windows: Vec<crate::AnyWindowSpec>,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub web_islands: Vec<(WebIsland<S>, IslandHandle)>,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub redraw_key: Option<RedrawKey<S>>,
    #[doc(hidden)] pub on_window: Option<OnWindow>,
    #[doc(hidden)] pub on_window_released: Option<OnWindow>,
    #[doc(hidden)] pub on_ready: Option<OnWindow>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_window_geometry: Option<crate::window::geometry::OnWindowGeometry<S>>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub on_edr_headroom: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    #[doc(hidden)] pub placement: crate::window::placement::AppPlacement<S>,
    #[doc(hidden)] pub on_display_close: Option<OnDisplayClose>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub on_displays: Option<OnDisplays>,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    #[doc(hidden)] pub on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    #[doc(hidden)] pub observability: crate::frame::stage::WindowObservability,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub stall_watchdog: Option<std::time::Duration>,
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub on_stall: Option<crate::watchdog::OnStall>,
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    /// `App::layout_seed`'s seed and keeper; only desktop windows use them.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub layout_seed: Option<crate::LayoutSeed>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub keep_layout: Option<Box<dyn FnMut(crate::LayoutSeed)>>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub same_tab_router: Option<Box<dyn Fn(&str) -> bool>>,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub on_gpu_fallback: Option<OnGpuFallback>,
    #[doc(hidden)] pub macos_window: crate::MacWindowOptions,
    #[doc(hidden)] pub windows_window: crate::WindowsWindowOptions,
    #[doc(hidden)] pub linux_window: crate::LinuxWindowOptions,
    #[doc(hidden)] pub exclude_from_capture: Option<bool>,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub system_chrome: crate::SystemChrome,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub confirm_leave: bool,
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub frame_latency: Option<u32>,
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub wide_color: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub wide_color_blend: crate::WideColorBlend,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub vsync: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub retain_large_damage: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    #[doc(hidden)] pub gpu: Option<crate::render::Gpu>,
    #[doc(hidden)] pub compositor: Option<Box<dyn crate::compose::Compositor<S>>>,
    #[doc(hidden)] pub window_options: crate::WindowOptions,
    #[doc(hidden)] pub window_key: Option<String>,
    #[doc(hidden)] pub canvas_id: Option<String>,
    #[doc(hidden)] pub full_viewport: bool,
    #[doc(hidden)] pub fit_content_height: bool,
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub aspect_ratio: Option<(f32, f32)>,
    #[doc(hidden)] pub web_document: bool,
    #[doc(hidden)] pub web_automation: bool,
    #[doc(hidden)] pub click_through_empty: bool,
    #[doc(hidden)] pub preserve_host_focus: bool,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub web_idle_surface_reconfigure: Option<std::time::Duration>,
    /// `App::font_url`'s fonts, which a web app fetches before its first frame.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub font_urls: Vec<String>,
    /// `App::font_url_later`'s fonts, which a web app fetches after its first frame.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub late_font_urls: Vec<String>,
    /// `App::font_url_on_demand` / `App::font_url_for` fonts, fetched on web only when needed.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub on_demand_fonts: Vec<crate::text::LazyFont>,
    /// `App::css_font_url` / `App::css_font_url_with` `(family, url, weight, style)` entries.
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub css_font_urls: Vec<(String, String, String, String)>,
    #[doc(hidden)] pub float_on_open: bool,
    /// `App::app_id`: per-window Wayland `app_id` / X11 `WM_CLASS` override; falls back to `rune::set_app_id`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub app_id: Option<String>,
    /// `App::flash_wait`: bounded Wayland wait for `WindowHandle::flash(true)` before programmatic close/quit.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub flash_wait: Option<std::time::Duration>,
    /// `App::open_inactive`: the first open leaves focus where it is.
    #[doc(hidden)] pub open_inactive: bool,
    /// `App::maximized`, `App::full_screen`: how the window's first open shows it.
    #[doc(hidden)] pub open_as: crate::windows::OpenAs,
    #[doc(hidden)] pub runtime: RuntimeConfig<S>,
    #[doc(hidden)] pub playground: Option<tooling_hooks::ErasedPlayground<S>>,
    /// `playground::attach`, set by `App::playground`: a window calls it through this, so an app
    /// without a playground doesn't link it.
    #[doc(hidden)] pub attach_playground: Option<tooling_hooks::AttachPlayground<S>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub settle_ready: Option<settle::SettleReady<S>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    #[doc(hidden)] pub frame_sink: Option<Box<dyn FrameSink>>,
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    #[doc(hidden)] pub gpu_frame_sink: Option<Box<dyn GpuFrameSink>>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub inspect_socket: Option<String>,
    #[cfg(debug_assertions)]
    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub dev_state: Option<DevState<S>>,
    #[doc(hidden)] pub saved_state: SavedStateHooks<S>,
    #[doc(hidden)] pub crash: crash::CrashConfig<S>,
}

impl<S: 'static> App<S> {
    pub fn new(spec: AppSpec<S>) -> Self {
        ensure_host_hooks();
        if spec.on_key.is_some() {
            rune_core::render_used::mark_layer_isolation();
        }
        let shared: Arc<Shared<S>> = Arc::default();
        shared.shortcuts.named(spec.title.clone());
        App {
            spec,
            chrome: Chrome::DEFAULT,
            titlebar: None,
            init: run::AppInit::Spec,
            argv: None,
            open: true,
            windowless_if: None,
            release_gpu: false,
            release_gpu_minimized: None,
            release_surface_hidden: None,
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
            on_quit_key: None,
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
            on_active_space: None,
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
            stall_watchdog: None,
            #[cfg(not(target_arch = "wasm32"))]
            on_stall: None,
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
            retain_large_damage: false,
            layer_cache_budget: None,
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
            #[cfg(target_arch = "wasm32")]
            css_font_urls: Vec::new(),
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
            crash: crash::CrashConfig::default(),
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
    #[doc(hidden)] pub fn primary_window_key(&self) -> &str {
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
            if spec.runtime.family_size_adjust.is_empty() {
                spec.runtime.family_size_adjust = self.runtime.family_size_adjust.clone();
            }
            let defaults = crate::overlay::AppOverlayDefaults {
                font_smoothing: self.runtime.font_smoothing,
                wheel_glide: self.runtime.wheel_glide,
                wheel_curve: self.runtime.wheel_curve,
                wheel_line: self.runtime.wheel_line, trackpad_scroll_multiplier: self.runtime.trackpad_scroll_multiplier,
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
    #[doc(hidden)] pub fn web_overlay_defaults(&self) -> WebOverlayDefaults {
        WebOverlayDefaults {
            fonts: self.spec.fonts,
            families: self.spec.families,
            emoji_family: self.runtime.emoji_family.clone(),
            script_fallbacks: self.runtime.script_fallbacks.clone(),
            family_features: self.runtime.family_features.clone(),
            family_size_adjust: self.runtime.family_size_adjust.clone(),
            font_smoothing: self.runtime.font_smoothing,
            wheel_glide: self.runtime.wheel_glide,
            wheel_curve: self.runtime.wheel_curve,
            wheel_line: self.runtime.wheel_line, trackpad_scroll_multiplier: self.runtime.trackpad_scroll_multiplier,
            trackpad_momentum: self.runtime.trackpad_momentum,
            in_window_popup_menus: self.runtime.in_window_popup_menus,
        }
    }

    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_pending_headless_overlays(&self) -> bool {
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
        #[cfg(not(target_arch = "wasm32"))]
        window.set_update_owner(spec.app.shared.core.id());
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
    /// [`SharedWindowSpec::keep_running`](crate::SharedWindowSpec::keep_running). It does not
    /// keep the app running alone unless
    /// [`SharedWindowSpec::keep_app_alive`](crate::SharedWindowSpec::keep_app_alive) is set.
    pub fn shared_window(&mut self, spec: crate::SharedWindowSpec<S>) -> crate::WindowHandle {
        let shared_state = self
            .shared_state
            .get_or_insert_with(crate::runtime::SharedState::empty)
            .clone();
        let window = crate::WindowHandle::new(&spec.key);
        #[cfg(not(target_arch = "wasm32"))]
        window.set_update_owner(self.shared.core.id());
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

    /// Sets the process-wide deadline for handing an owned non-secret X11 `CLIPBOARD` offer to
    /// `CLIPBOARD_MANAGER` via `SAVE_TARGETS` during shutdown.
    ///
    /// Defaults to 200 ms (`clipboard::DEFAULT_HANDOFF_TIMEOUT`). Passing `Duration::ZERO` skips
    /// the handoff without waiting. Secret offers and `PRIMARY` are always excluded. To trigger
    /// the handoff explicitly and inspect its outcome, call `clipboard::save_targets`. Ignored on
    /// non-X11 backends and on the web.
    pub fn clipboard_handoff_timeout(self, timeout: std::time::Duration) -> Self {
        rune_transfer::clipboard::set_handoff_timeout(timeout);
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

#[doc(hidden)] pub mod memory;
pub use memory::{
    IslandMemory, IslandMemorySharing, RuntimeMemory, SharedIslandMemory, SurfaceConfigSummary,
};

#[doc(hidden)] pub mod args;
#[doc(hidden)] pub mod headless_run;
pub use args::Args;
pub use headless_run::{
    HeadlessRun, PointerAction, ScriptEvent, ScriptPoint, TimedEvent, WindowFrame, headless_run,
};
#[doc(hidden)] pub mod shell_hooks;
pub use shell_hooks::PowerEvent;
#[doc(hidden)] pub use shell_hooks::{
    OnClipboardChange, OnOpenArgs, OnOpenFiles, OnOpenUrl, OnPower, OnShare, OnSpotlightOpen,
};
#[doc(hidden)] pub mod menu;
#[cfg(target_arch = "wasm32")]
use crate::platform::target_hooks::{PendingWebOverlay, WebOverlayDefaults};

#[inline]
#[doc(hidden)] pub fn ensure_host_hooks() {
    #[cfg(target_arch = "wasm32")]
    crate::platform::target_hooks::ensure_wasm_el_hooks();
    #[cfg(not(target_arch = "wasm32"))]
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
}
mod shortcuts;

#[doc(hidden)] pub mod shared_runtime;
#[doc(hidden)] pub mod flags;
#[doc(hidden)] pub mod headless_stepper;
