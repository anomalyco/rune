//! Non-generic native window host, wrapping a type-erased [`WindowApp`].

use std::cell::RefCell;
use std::rc::Rc;
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use winit::event_loop::EventLoopProxy;
use winit::keyboard::ModifiersState;

use super::file_drop::FileDrop;
use super::handle::WindowHandle;
use super::state::{Life, ReopenState, Rest};
use super::surface::Win;
use super::{WakeEvent, WakeGate, sync_screen_origin_core};
use crate::window::DriverBridge;
use crate::frame::clock::FrameClock;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::{Gpu, Renderer};
use crate::runtime::{Env, Waker};
use crate::time::Instant;
use crate::tooling::{Args, Chrome, runtime_for_configured};
use crate::windows::{WindowOptions, WindowSpec};

pub(in crate::window) mod any_host;
pub(in crate::window) mod app;
pub(in crate::window) mod create;
pub(in crate::window) mod draw;
pub(in crate::window) mod events;
pub(in crate::window) mod gpu_loss;
pub(in crate::window) mod lifecycle;
pub(in crate::window) mod render;
pub(in crate::window) mod shared;
pub(in crate::window) mod shell_requests;
pub(in crate::window) mod stepping;
pub(in crate::window) mod window_script;

#[cfg(test)]
#[path = "host/frame_move_tests.rs"]
mod frame_move_tests;

pub(in crate::window) use app::{CompositorFrame, WindowApp};
use app::TypedWindowApp;

/// The only parts of `AppSpec<S>` the window host reads after construction.
#[derive(Clone, Copy, Debug)]
pub(in crate::window) struct SpecGeometry {
    pub title: &'static str,
    pub size: (f32, f32),
    pub min_size: Option<(f32, f32)>,
}

pub(in crate::window) struct Host {
    /// The app's waker ran and its event isn't handled yet (`WakeEvent::App`): work it brought (a
    /// streamed token, a tool's result) may already be readable, so no frame is loop-only until
    /// the event's `drain` has polled it.
    pub(in crate::window) app_woken: WakeGate,
    /// `App::chrome`, as the app set it (`chrome::frame_chrome` lays a titlebar over it).
    pub(in crate::window) chrome: Chrome,
    /// `App::titlebar`, unless the window is borderless.
    pub(in crate::window) titlebar: Option<crate::Titlebar>,
    pub(in crate::window) options: WindowOptions,
    /// Explicit logical outer position (`App::logical_position`, `WindowHandle::set_logical_position`).
    pub(in crate::window) logical_position: Option<(f64, f64)>,
    /// Centre the window on its screen at initial creation (`App::centered`).
    pub(in crate::window) centered: bool,
    pub(in crate::window) placement: Option<crate::windows::PlaceRequest>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) macos_window: crate::MacWindowOptions,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(in crate::window) windows_window: crate::WindowsWindowOptions,
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    pub(in crate::window) exclude_from_capture: Option<bool>,
    /// Per-window native color scheme (`App::color_scheme`, `Tx::set_color_scheme`,
    /// `WindowHandle::set_color_scheme`), retained across native window recreation.
    pub(in crate::window) color_scheme: crate::ColorScheme,
    /// Requested whole-window system backdrop (`App::window_backdrop`, `Tx::set_window_backdrop`,
    /// `WindowHandle::set_window_backdrop`), retained across native window recreation.
    pub(in crate::window) window_backdrop: crate::WindowBackdrop,
    /// Fixed edge or corner for programmatic/content resizes (`App::resize_anchor`,
    /// `Tx::set_resize_anchor`, `WindowHandle::set_resize_anchor`), retained across recreation.
    pub(in crate::window) resize_anchor: crate::ResizeAnchor,
    /// Content aspect ratio (`App::aspect_ratio`, `Tx::set_window_aspect_ratio`,
    /// `WindowHandle::set_aspect_ratio`), retained across native window recreation.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(in crate::window) aspect_ratio: Option<(f32, f32)>,
    /// Optional macOS swap-chain frame latency (`App::frame_latency`).
    pub(in crate::window) frame_latency: Option<u32>,
    /// Opt-in wide-color extended-range linear sRGB surface (`App::wide_color`).
    pub(in crate::window) wide_color: bool,
    /// Swap-chain vsync on desktop platforms (`App::vsync`, default `true`).
    pub(in crate::window) vsync: bool,
    /// Last winit theme applied to the live `self.win`, avoiding redundant `set_theme` calls.
    pub(in crate::window) applied_theme: Option<winit::window::Theme>,
    pub(in crate::window) native_handle: WindowHandle,
    pub(in crate::window) hooks: super::geometry::WindowHooks,
    pub(in crate::window) frame_reports: crate::frame::encoded::FrameReports,
    pub(in crate::window) observability: crate::frame::stage::HostObservability,
    pub(in crate::window) frame_presented: crate::frame::presented::FramePresentReports,
    #[cfg(target_os = "macos")]
    pub(in crate::window) pacing_config: PacingConfig,
    /// Shown, hidden or closed for good; `win` holds the window while it has one.
    pub(in crate::window) life: Life,
    /// False for windows `App::window` added: they live as long as the loop, never keep it.
    pub(in crate::window) keeps_loop: bool,
    pub(in crate::window) geometry: SpecGeometry,
    /// The last sample `App::on_window_geometry` heard.
    pub(in crate::window) geometry_watch: super::geometry::GeometryWatch,
    /// Coalesced dirty watcher for `App::on_placement`.
    pub(in crate::window) placement_watch: super::placement::PlacementWatch,
    pub(in crate::window) args: Args,
    pub(in crate::window) keep_running: bool,
    /// What the window still owes after its first frame (`post_frame`).
    #[cfg(target_os = "windows")]
    pub(in crate::window) chores: super::win32::post_frame::Chores,
    /// Its close ends the app (`Windows::window_event`): the last window of a fast-exiting app.
    pub(in crate::window) ends_app: bool,
    /// Whether a turn is inside `App::turn_scope` now.
    pub(in crate::window) turn: any_host::Turn,
    /// Its place among the windows receiving links (`App::on_open_url`) and files (`App::on_open_files`).
    pub(in crate::window) _incoming: crate::open_url::incoming::Listeners,
    pub(in crate::window) release_gpu: bool,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(in crate::window) cpu_first: crate::CpuFirst,
    pub(in crate::window) keyboard_dispatch: crate::KeyboardDispatch,
    pub(in crate::window) pointer_dispatch: crate::PointerDispatch,
    #[cfg(target_os = "windows")]
    pub(in crate::window) resize_sync: crate::ResizeSync,
    /// Per-window terminal GPU-loss state (`App::gpu_loss_policy`).
    pub(in crate::window) terminal_loss: crate::render::loss_latch::TerminalLoss,
    pub(in crate::window) prewarm_effects: crate::PrewarmEffects,
    pub(in crate::window) open_at_start: bool,
    /// `App::float_on_open`: each window maps at a fixed size, then takes its own limits.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub(in crate::window) float_on_open: bool,
    /// `App::app_id`: per-window Wayland `app_id` / X11 `WM_CLASS` override; falls back to `rune::set_app_id`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub(in crate::window) app_id: Option<String>,
    pub(in crate::window) transient: crate::window::spec::TransientSpec,
    /// `App::open_inactive`: the first open leaves focus where it is.
    pub(in crate::window) open_inactive: bool,
    /// Opening mode (`App::maximized`, `App::full_screen`) and restored frame across recreation.
    pub(in crate::window) reopen: ReopenState,
    pub(in crate::window) shared: Arc<crate::app::SharedCore>,
    pub(in crate::window) overlay_defaults: crate::overlay::OverlayDefaults,
    pub(in crate::window) shortcuts: crate::shortcuts::Guard,
    pub(in crate::window) menus: crate::native_menu::MenuGuard,
    pub(in crate::window) popup: crate::popup_menu::Presenter,
    pub(in crate::window) file_dialog: crate::file_dialog::Presenter,
    pub(in crate::window) app: Box<dyn WindowApp>,
    /// Before `win` and `gpu`: fields drop in order, and the trace waits for the window's last
    /// present times.
    pub(in crate::window) trace: Option<crate::tooling::Trace>,
    pub(in crate::window) trace_start: Option<Instant>,
    pub(in crate::window) trace_frames: usize,
    /// `--window-script`: the script this window replays (`window_script`).
    pub(in crate::window) window_script: Option<window_script::WindowScript>,
    pub(in crate::window) meter: SurfaceMeter,
    /// Before `win`: drops and releases the platform hold (including Wayland `zwp_idle_inhibitor_v1`) before `Win` drops.
    pub(in crate::window) idle_inhibit: crate::platform::idle_inhibit::IdleInhibit,
    pub(in crate::window) win: Option<Win>,
    pub(in crate::window) gpu: Option<(Arc<Gpu>, Renderer)>,
    pub(in crate::window) initial_gpu: Option<Arc<Gpu>>,
    pub(in crate::window) gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    /// A window has shown before: the next one opens settled.
    pub(in crate::window) shown: bool,
    /// Why the first window couldn't be created when this host won't stay alive without one.
    pub(in crate::window) startup_error: Option<String>,
    pub(in crate::window) started: bool,
    pub(in crate::window) clock: FrameClock,
    pub(in crate::window) idle: bool,
    /// Non-blocking redraw hold armed by `Tx::hold_frame` while waiting for an off-thread reply.
    pub(in crate::window) frame_hold: super::state::FrameHoldState,
    /// Whether the renderer holds what it gives back at rest (`rest`).
    pub(in crate::window) rest: Rest,
    /// What the GPU still has in flight after a give-back at rest (`give_back`), retired on later
    /// turns without waiting on the UI thread.
    pub(in crate::window) retire: super::retire::Retire,
    pub(in crate::window) mods: ModifiersState,
    pub(in crate::window) control_click: bool,
    pub(in crate::window) files: FileDrop,
    pub(in crate::window) clipboard: crate::clipboard::Client,
    pub(in crate::window) frame_capture: crate::frame::capture::CaptureClient,
    pub(in crate::window) subtree_readbacks: crate::render::subtree_readback::SubtreeReadbackQueue,
    pub(in crate::window) secure_input: crate::input::secure_input::SecureInput,
    pub(in crate::window) ime: crate::input::host_events::ImeSync,
    /// While a new window's first frame is drawn: its text input starts once that frame is with
    /// the window server, not inside it. On macOS, allowing the IME for a window of the app in
    /// front (one started from the Dock) loads AppKit's text input services: about 15,000 µs.
    pub(in crate::window) ime_waits: bool,
    /// macOS, while a new window's first frame is drawn: its display link is made once that
    /// frame is with the window server. The frame is drawn at once, unpaced, and making the
    /// link asks the window server three times (about 2,000 µs).
    #[cfg(target_os = "macos")]
    pub(in crate::window) pacing_waits: bool,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(in crate::window) wayland: bool,
    /// The frame moving or jumping to where a handler asked (`stepping::FrameMove`).
    pub(in crate::window) frame_move: Option<stepping::FrameMove>,
    /// Present times of every window this host opens while tracing.
    #[cfg(target_os = "macos")]
    pub(in crate::window) present_log: Option<Arc<crate::frame::present_time::metal::Log>>,
    #[cfg(target_os = "macos")]
    pub(in crate::window) frame_wake: Waker,
}

struct HostWaker {
    app_woken: WakeGate,
    waker: Waker,
    live_proxy: EventLoopProxy<WakeEvent>,
    #[cfg(target_os = "macos")]
    frame_proxy: EventLoopProxy<WakeEvent>,
}

impl HostWaker {
    fn prepare(
        key: &str,
        handle: Option<WindowHandle>,
        overlays: &mut Vec<Box<dyn crate::overlay::PendingOverlay>>,
        cx: super::Start<'_>,
        standard_menus: bool, extract_startup_token: bool,
    ) -> (Self, WindowHandle, usize, Rc<RefCell<Weak<Gpu>>>, bool) {
        crate::video::enable_playback();
        cx.overlays.append(overlays);
        let native_handle = handle.unwrap_or_else(|| WindowHandle::new(key));
        let super::Start { proxy, slot, gpu: gpu_pool, wayland, .. } = cx;
        // Before the menu guard, so custom items in Edit or Window join these menus.
        #[cfg(target_os = "macos")]
        crate::native_menu::install_standard_menus(standard_menus);
        #[cfg(not(target_os = "macos"))]
        let _ = standard_menus;
        native_handle.bind(proxy.clone(), slot, extract_startup_token);
        let live_proxy = proxy.clone();
        #[cfg(target_os = "macos")]
        let frame_proxy = proxy.clone();
        let app_woken = WakeGate::new();
        let waker = app_woken.waker(move || proxy.send_event(WakeEvent::App(slot)).is_ok());
        let prepared = Self {
            app_woken,
            waker,
            live_proxy,
            #[cfg(target_os = "macos")]
            frame_proxy,
        };
        (prepared, native_handle, slot, gpu_pool, wayland)
    }
}

struct HostInit {
    prepared: HostWaker,
    shared: Arc<crate::app::SharedCore>,
    overlay_defaults: crate::overlay::OverlayDefaults,
    chrome: Chrome,
    titlebar: Option<crate::Titlebar>,
    options: WindowOptions,
    logical_position: Option<(f64, f64)>,
    initial_placement: Option<crate::WindowPlacement>,
    centered: bool,
    macos_window: crate::MacWindowOptions,
    windows_window: crate::WindowsWindowOptions,
    exclude_from_capture: Option<bool>,
    keep_awake: bool,
    color_scheme: crate::ColorScheme,
    window_backdrop: crate::WindowBackdrop,
    resize_anchor: crate::ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
    frame_latency: Option<u32>,
    wide_color: bool,
    vsync: bool,
    native_handle: WindowHandle,
    hooks: super::geometry::WindowHooks,
    on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    observability: crate::frame::stage::HostObservability,
    on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    #[cfg(target_os = "macos")]
    ambient_period: Option<std::time::Duration>,
    #[cfg(target_os = "macos")]
    unfocused_period: Option<std::time::Duration>,
    geometry: SpecGeometry,
    args: Args,
    keep_running: bool,
    release_gpu: bool,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    cpu_first: crate::CpuFirst,
    keyboard_dispatch: crate::KeyboardDispatch,
    pointer_dispatch: crate::PointerDispatch,
    #[cfg(target_os = "windows")]
    resize_sync: crate::ResizeSync,
    gpu_loss_policy: crate::GpuLossPolicy,
    gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    prewarm_effects: crate::PrewarmEffects,
    open_at_start: bool,
    fit_height: bool,
    float_on_open: bool,
    app_id: Option<String>,
    transient: crate::window::spec::TransientSpec,
    open_inactive: bool,
    open_as: crate::windows::OpenAs,
    shortcuts: crate::shortcuts::Guard,
    menus: crate::native_menu::MenuGuard,
    slot: usize,
    initial_gpu: Option<Arc<Gpu>>, gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    wayland: bool,
    keeps_loop: bool,
    incoming: crate::open_url::incoming::Listeners,
}

impl Host {
    pub(in crate::window) fn new<S: 'static>(
        window_spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        args: Args,
        cx: super::Start<'_>,
        keeps_loop: bool,
        incoming: crate::open_url::incoming::Listeners,
    ) -> Self {
        let WindowSpec { mut app, options, key, on_created } = window_spec;
        let args = app.resolve_args(args);
        if let Some(hook) = app.on_display_close.take() {
            cx.on_display_close.push(hook);
        }
        if let Some(hook) = app.on_displays.take() {
            cx.on_displays.push(hook);
        }
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        let restored_dev_state = cx.dev_states.remove(&key);
        if let Some(mode) = args.font_smoothing {
            app = app.font_smoothing(mode);
            app.runtime.respect_user_font_smoothing = false;
        }
        let (prepared, native_handle, slot, gpu_pool, wayland) =
            HostWaker::prepare(&key, handle, &mut app.overlays, cx, app.standard_menus, !(cfg!(target_os = "macos") && app.macos_window.launcher) && app.open && options.visible);
        let hooks = super::geometry::WindowHooks::new(
            on_created,
            app.on_window.take(),
            app.on_window_released.take(),
            app.on_ready.take(),
        );
        let (on_frame_encoded, on_frame_drawn) = (
            app.on_frame_encoded.take(),
            app.on_frame_drawn.take(),
        );
        let observability = crate::frame::stage::HostObservability::new(
            app.observability.take(),
            Some(native_handle.key()),
        );
        let on_frame_presented = app.on_frame_presented.take();
        #[cfg(target_os = "macos")]
        let ambient_period = app.ambient_period;
        #[cfg(target_os = "macos")]
        let unfocused_period = app.unfocused_period;
        let macos_window = std::mem::take(&mut app.macos_window);
        let windows_window = std::mem::take(&mut app.windows_window);
        let exclude_from_capture = app.exclude_from_capture;
        let keep_awake = app.keep_awake;
        let color_scheme = app.color_scheme;
        let window_backdrop = app.window_backdrop;
        let resize_anchor = app.resize_anchor;
        let aspect_ratio = app.aspect_ratio;
        let frame_latency = app.frame_latency;
        let wide_color = app.wide_color;
        let vsync = app.vsync;
        let gpu_loss_policy = app.gpu_loss_policy;
        let gpu_loss_latch = app.gpu_loss_latch.take();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let cpu_first = app.cpu_first;
        let keyboard_dispatch = app.keyboard_dispatch;
        let pointer_dispatch = app.pointer_dispatch;
        #[cfg(target_os = "windows")]
        let resize_sync = app.resize_sync;
        let (open, keep_running, release_gpu, prewarm_effects, fit_height, float_on_open) = (
            app.open, app.keep_running, app.release_gpu, app.prewarm_effects, app.fit_content_height, app.float_on_open,
        );
        let app_id = app.app_id.take();
        let transient = std::mem::take(&mut app.transient);
        let (open_inactive, open_as, chrome, titlebar, resize_edges) = (app.open_inactive, app.open_as, app.chrome, app.titlebar, app.resize_edges);
        let (on_close_request, on_quit_request, on_close, on_rest, on_reopen, on_power, on_quit, turn_scope) = (
            app.on_close_request, app.on_quit_request, app.on_close, app.on_rest, app.on_reopen, app.on_power, app.on_quit, app.turn_scope,
        );
        let on_open_args = app.on_open_args.take();
        let on_spotlight_open = app.on_spotlight_open.take();
        let on_geometry = app.on_window_geometry;
        let crate::window::placement::AppPlacement {
            on_placement,
            logical_position,
            initial_placement,
            centered,
        } = std::mem::take(&mut app.placement);
        let (initial_gpu, comp) = (app.gpu.take().map(Arc::new), app.compositor.take());
        let (layout_seed, keep_layout) = (app.layout_seed.take(), app.keep_layout.take());
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = crate::runtime::SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        let overlay_defaults = crate::overlay::OverlayDefaults::from_spec(
            &app.spec,
            crate::overlay::AppOverlayDefaults {
                font_smoothing: app.runtime.font_smoothing,
                wheel_glide: app.runtime.wheel_glide,
                wheel_curve: app.runtime.wheel_curve,
                wheel_line: app.runtime.wheel_line,
            },
            app.runtime.emoji_family.clone(),
            prewarm_effects,
            gpu_loss_latch.clone(),
        );
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        let (spec, mut rt, shared, dev_state) = {
            let _startup_stages = observability.scope_stages(None);
            let (spec, state, shared, runtime, dev_state) =
                super::dev_state::init_state_with_dev_state(app, args.scene.as_deref(), restored_dev_state);
            let size = args.size.unwrap_or(spec.size);
            // The window reports the system appearance and scale when it opens.
            let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
            let rt = runtime_for_configured(&spec, state, size, env, setup_waker(&shared.core), Some(runtime));
            (spec, rt, shared, dev_state)
        };
        #[cfg(not(all(debug_assertions, not(target_os = "android"))))]
        let (spec, mut rt, shared) = {
            let _startup_stages = observability.scope_stages(None);
            let (spec, state, shared, runtime) = app.into_parts(args.scene.as_deref());
            let size = args.size.unwrap_or(spec.size);
            // The window reports the system appearance and scale when it opens.
            let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
            let rt = runtime_for_configured(&spec, state, size, env, setup_waker(&shared.core), Some(runtime));
            (spec, rt, shared)
        };
        rt.core_mut().set_resize_edges_config(resize_edges, options.borderless);
        rt.core_mut().set_trackpad_momentum(crate::runtime::NATIVE_TRACKPAD_MOMENTUM);
        if let Some(attach) = attach_playground { attach(&mut rt, playground, &spec, args.playground.clone(), args.variant.clone(), true); }
        if let Some(seed) = layout_seed.clone() { rt.core_mut().offer_layout_seed(seed); }
        shared.core.connect(prepared.waker.clone());
        let shortcuts = crate::shortcuts::Guard::attach(&shared, prepared.waker.clone(), false, wayland);
        let menus = crate::native_menu::MenuGuard::attach(&shared, false);
        let shared_core = shared.core.clone();
        let geometry = SpecGeometry { title: spec.title, size: spec.size, min_size: spec.min_size };
        let rt = match shared_state {
            Some(ss) => crate::runtime::HostRuntime::from_owned_with_shared(
                rt,
                ss,
                prepared.waker.clone(),
                shared_defaults.clone(),
            ),
            None => crate::runtime::HostRuntime::Owned(rt),
        };
        let typed = Box::new(TypedWindowApp {
            rt, shared, shared_waker: prepared.waker.clone(), shared_defaults: Some(shared_defaults), comp, on_frame_drawn, on_close_request, on_quit_request, on_close, on_rest, on_quit, on_reopen, on_power, on_open_args, on_spotlight_open, on_geometry, on_placement, turn_scope,
            keep_layout, kept_layout: layout_seed,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state,
        });
        Self::from_app(typed, HostInit {
            prepared,
            shared: shared_core,
            overlay_defaults,
            chrome,
            titlebar,
            options,
            logical_position,
            initial_placement,
            centered,
            macos_window,
            windows_window,
            exclude_from_capture,
            keep_awake,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            wide_color,
            vsync,
            native_handle,
            hooks,
            on_frame_encoded,
            observability,
            on_frame_presented,
            #[cfg(target_os = "macos")]
            ambient_period,
            #[cfg(target_os = "macos")]
            unfocused_period,
            geometry,
            args,
            keep_running,
            release_gpu,
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(target_os = "windows")]
            resize_sync,
            gpu_loss_policy,
            gpu_loss_latch,
            prewarm_effects,
            open_at_start: open,
            fit_height,
            float_on_open,
            app_id,
            transient,
            open_inactive,
            open_as,
            shortcuts,
            menus,
            slot,
            initial_gpu, gpu_pool,
            wayland,
            keeps_loop,
            incoming,
        })
    }

    fn from_app(mut app: Box<dyn WindowApp>, init: HostInit) -> Self {
        let HostInit {
            prepared: HostWaker {
                app_woken,
                waker,
                live_proxy,
                #[cfg(target_os = "macos")]
                frame_proxy,
            },
            shared,
            overlay_defaults,
            chrome,
            titlebar,
            options,
            logical_position,
            initial_placement,
            centered,
            macos_window,
            windows_window,
            exclude_from_capture,
            keep_awake,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            wide_color,
            vsync,
            native_handle,
            hooks,
            on_frame_encoded,
            observability,
            on_frame_presented,
            #[cfg(target_os = "macos")]
            ambient_period,
            #[cfg(target_os = "macos")]
            unfocused_period,
            mut geometry,
            mut args,
            keep_running,
            release_gpu,
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(target_os = "windows")]
            resize_sync,
            gpu_loss_policy,
            gpu_loss_latch,
            prewarm_effects,
            open_at_start,
            fit_height,
            float_on_open,
            app_id,
            transient,
            open_inactive,
            open_as,
            shortcuts,
            menus,
            slot,
            initial_gpu, gpu_pool,
            wayland,
            keeps_loop,
            incoming,
        } = init;
        let titlebar = titlebar.filter(|_| !options.borderless);
        // `RUNE_OPEN_INACTIVE`: a tool's launch (an accessibility probe, a capture) leaves the user's
        // focus and keyboard where they are, as `App::open_inactive` does.
        let open_inactive = open_inactive || std::env::var_os("RUNE_OPEN_INACTIVE").is_some();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut frame_presented = crate::frame::presented::FramePresentReports::new(on_frame_presented, Some(native_handle.key()));
        let track_presented = frame_presented.wanted();
        let frame_reports = crate::frame::encoded::FrameReports::with_presented_seq(
            on_frame_encoded,
            track_presented || observability.wants_stages(),
            Some(native_handle.key()),
        );
        app.rt_mut().set_subtree_capture_hosted(true);
        app.rt_mut().host.set_resize_anchor(resize_anchor);
        app.rt_mut().host.keep_awake = keep_awake;
        native_handle.seed_keep_awake(keep_awake);
        if fit_height {
            let size = args.size.unwrap_or(geometry.size);
            geometry.min_size = options.fit_min_size(geometry.min_size);
            // Opens at the content's height; the first frame corrects any difference its
            // real scale makes.
            app.rt_mut().host.set_fit_height(true);
            let (min, max) = options.size_limits(geometry.min_size);
            let fitted = crate::window::frame::clamp_size((size.0, app.content_height()), min, max);
            app.rt_mut().set_viewport(fitted, 1.0);
            geometry.size = fitted;
            args.size = None;
        }
        #[cfg(target_os = "macos")]
        let present_log = (args.trace.is_some() || frame_presented.wanted())
            .then(|| Arc::new(crate::frame::present_time::metal::Log::new(args.trace.is_some(), frame_presented.wanted())));
        #[cfg(target_os = "macos")]
        if let Some(log) = &present_log && frame_presented.wanted() {
            frame_presented.set_source(log.clone());
        }
        let has_comp = app.has_compositor();
        let meter = SurfaceMeter::new(native_handle.key(), native_handle.native.stats.clone());
        // One window replays: the one `--window` names, else the first window the app opens.
        let replays = args.window_script.is_some() && match args.window.as_deref() {
            Some(key) => native_handle.key() == key,
            None => window_script::claim_first(),
        };
        let window_script = replays.then(|| crate::tooling::read_window_script(&args).map(|events| window_script::WindowScript::new(events, crate::time::now()))).flatten();
        if replays { println!("rune-script-window {}", native_handle.key()); }
        {
            let rt = app.rt_mut();
            crate::input::host_events::refresh_accessibility_preferences(rt);
            crate::platform::accent::watch();
            rt.set_system_accent(crate::system_accent());
            crate::platform::scroll_bars::watch();
            rt.set_system_scroll_bars_state(crate::platform::scroll_bars::current().with_override(args.scroll_bars));
            rt.frame.enable_trace_channels(args.trace.is_some());
            rt.set_live_waker(Arc::new(move || { live_proxy.send_event(WakeEvent::Live(slot)).ok(); }));
            let interactive = args.script.is_none() && args.window_script.is_none() && args.trace.is_none() && args.frames.is_none();
            if interactive {
                rt.enable_async_system_fallbacks();
            }
            rt.set_os_drag(crate::drag_out::supported(wayland));
            rt.transparent = options.transparent;
            rt.track_marks = has_comp;
            rt.wall_start = Some(crate::time::now());
            rt.host.open_urls_natively = interactive;
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            {
                rt.host.defer_open_urls = interactive && wayland;
            }
            rt.frame.set_record_events(false);
            rt.host.surface_stats = Some(meter.shared());
            rt.host.represented_file.seed(macos_window.represented_file.clone());
            rt.host.document_edited.seed(macos_window.document_edited);
        }
        app.set_live_visible(false);
        let mut terminal_loss = crate::render::loss_latch::TerminalLoss::new(gpu_loss_policy, gpu_loss_latch);
        terminal_loss.connect_wake(gpu_loss::publish_and_wake(shared.clone(), waker.clone()));
        let mut clipboard = crate::clipboard::Client::default();
        clipboard.connect(waker.clone());
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(waker.clone());
        let popup = crate::popup_menu::Presenter::new(waker.clone());
        let file_dialog = crate::file_dialog::Presenter::new(waker);
        #[cfg(target_os = "windows")]
        {
            native_handle.native.no_activate.store(windows_window.no_activate, Ordering::Release);
            native_handle.native.tool_window.store(windows_window.tool_window, Ordering::Release);
        }
        let mut reopen = ReopenState::new(open_as);
        if let Some(saved) = initial_placement {
            let (pos, size) = super::placement::placement_to_reopen_state(
                saved,
                cfg!(target_os = "macos"),
                wayland,
            );
            reopen.seed_initial(
                pos.filter(|_| options.position.is_none() && logical_position.is_none() && !centered),
                size.filter(|_| options.physical_size.is_none() && args.size.is_none() && !fit_height),
            );
        }
        Host {
            app_woken,
            chrome,
            titlebar,
            options,
            logical_position,
            centered,
            placement: None,
            macos_window,
            windows_window,
            exclude_from_capture,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            wide_color,
            vsync,
            applied_theme: None,
            native_handle,
            hooks,
            frame_reports,
            observability,
            frame_presented,
            #[cfg(target_os = "macos")]
            pacing_config: PacingConfig { ambient_period, unfocused_period, focused: true },
            life: Life::Unopened,
            keeps_loop,
            geometry,
            geometry_watch: Default::default(),
            placement_watch: Default::default(),
            args,
            keep_running,
            #[cfg(target_os = "windows")]
            chores: Default::default(),
            ends_app: false,
            turn: any_host::Turn::Between,
            _incoming: incoming,
            release_gpu,
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(target_os = "windows")]
            resize_sync,
            terminal_loss,
            prewarm_effects,
            open_at_start,
            float_on_open,
            app_id,
            transient,
            open_inactive,
            reopen,
            shared,
            overlay_defaults,
            shortcuts,
            menus,
            popup,
            file_dialog,
            app,
            win: None,
            gpu: None, initial_gpu, gpu_pool,
            shown: false,
            startup_error: None,
            started: false,
            clock: FrameClock::new(crate::time::now()),
            idle: true,
            frame_hold: Default::default(),
            rest: Rest::default(),
            retire: Default::default(),
            mods: ModifiersState::empty(),
            control_click: false,
            files: FileDrop::default(),
            clipboard,
            frame_capture,
            subtree_readbacks: Default::default(),
            secure_input: Default::default(),
            ime_waits: false,
            #[cfg(target_os = "macos")]
            pacing_waits: false,
            ime: Default::default(),
            wayland,
            frame_move: None,
            trace: None,
            trace_start: None,
            trace_frames: 0,
            window_script,
            meter,
            idle_inhibit: crate::platform::idle_inhibit::IdleInhibit::new(keep_awake, geometry.title),
            #[cfg(target_os = "macos")]
            present_log,
            #[cfg(target_os = "macos")]
            frame_wake: Arc::new(move || { frame_proxy.send_event(WakeEvent::DisplayTick(slot)).ok(); }),
        }
    }

    /// Notes live user input reaching this window so an opt-in `App::ambient_fps` or
    /// `App::unfocused_fps` cap lifts immediately on the next display refresh.
    pub(in crate::window) fn note_input(&mut self, at: Instant) {
        #[cfg(target_os = "macos")]
        if let Some(w) = &mut self.win
            && let Some(pacing) = &mut w.native.pacing
        {
            pacing.note_input(at);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = at;
    }

    /// Tells the runtime where the window's content is on screen, drawing a frame when that
    /// moves an `El::on_screen_layout` element.
    pub(in crate::window) fn sync_origin(&mut self) {
        let Some(w) = &self.win else { return };
        if sync_screen_origin_core(self.app.rt_mut(), &w.window) {
            w.request_redraw();
        }
    }

    /// Captures the live native window's state and restored bounds into `self.reopen` so a
    /// window recreated after hide/release or Wayland unmapping opens the same way. Skips
    /// hidden/unopened windows and unconfigured Wayland windows before their first frame.
    pub(in crate::window) fn record_live_window_state(&mut self) {
        let Some(w) = self.shown_win() else { return };
        if self.wayland && !w.first_frame.notified() { return; }
        let allow_position = self.placement.is_none() && !self.wayland;
        let track_size = !self.app.rt().host.fit_height();
        self.reopen.record_live(
            w.live_state(self.wayland),
            super::state::reopen::use_physical_size(self.wayland),
            allow_position,
            track_size,
        );
    }

    /// Effective CPU-first policy for this window, with `RUNE_CPU_FIRST` taking precedence over
    /// `App::cpu_first` / `WindowSpec::cpu_first`.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(in crate::window) fn effective_cpu_first(&self) -> crate::CpuFirst {
        self.cpu_first.effective()
    }

    /// Effective Windows drag-resize sync policy for this window, with `RUNE_RESIZE_SYNC` taking
    /// precedence over `App::resize_sync` / `WindowSpec::resize_sync`.
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn resize_sync_enabled(&self) -> bool {
        self.resize_sync.effective().is_enabled()
    }

    /// Publishes what `AppHandle::is_visible` reports.
    pub(in crate::window) fn publish(&self) {
        let visible = self.life.shown() && self.win.is_some();
        self.shared.set_visible(visible);
    }
}

/// Per-window macOS `DisplayLink` pacing configuration carried across link creation and retry.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
pub(in crate::window) struct PacingConfig {
    pub(in crate::window) ambient_period: Option<std::time::Duration>,
    pub(in crate::window) unfocused_period: Option<std::time::Duration>,
    pub(in crate::window) focused: bool,
}

#[cfg(target_os = "macos")]
impl PacingConfig {
    pub(in crate::window) fn apply(
        self,
        pacing: crate::platform::display_link::DisplayLink,
    ) -> crate::platform::display_link::DisplayLink {
        pacing
            .with_ambient_period(self.ambient_period)
            .with_unfocused_period(self.unfocused_period)
            .with_focused(self.focused)
    }
}

/// `setup`'s waker: `AppHandle::wake`, so a drain that also holds updates that changed nothing
/// still polls and redraws for it.
pub(in crate::window) fn setup_waker(shared: &Arc<crate::app::SharedCore>) -> Waker {
    let shared = shared.clone();
    Arc::new(move || shared.wake_app())
}
