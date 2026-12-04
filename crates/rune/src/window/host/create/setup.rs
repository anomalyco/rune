//! The one construction site for a native window's host: what it takes from its
//! `WindowOptions`, from the app-level [`SharedWindowDefaults`], and from the window it was
//! created for.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;

use winit::keyboard::ModifiersState;

use crate::frame::clock::FrameClock;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::Gpu;
use crate::runtime::SharedWindowDefaults;
use crate::tooling::Args;
use crate::window::file_drop::FileDrop;
use crate::window::handle::WindowHandle;
use crate::window::state::{Life, ReopenState, Rest};
use crate::window::{DriverBridge, WakeEvent};
use crate::windows::WindowOptions;

#[cfg(target_os = "macos")]
use crate::window::host::PacingConfig;
use crate::window::host::app::WindowApp;
use crate::window::host::init::HostWaker;
use crate::window::host::{Host, SpecGeometry, any_host, gpu_loss, window_script};

/// Everything a window's construction needs beyond what its [`WindowOptions`] and the app-level
/// [`SharedWindowDefaults`] already say.
///
/// Grouped by what it is for, so `Host::new` and `Host::new_shared` name only the parts their
/// window actually differs in instead of repeating every field of a `Host`. Only a typed `App`
/// supplies the rest (capture exclusion, keep-awake, dispatch policy, a starting device), so
/// `Host::new` applies those to the host this returns.
pub(in crate::window) struct HostSetup {
    pub(in crate::window) prepared: HostWaker,
    pub(in crate::window) shared: Arc<crate::app::SharedCore>,
    pub(in crate::window) options: WindowOptions,
    pub(in crate::window) defaults: SharedWindowDefaults,
    pub(in crate::window) native_handle: WindowHandle,
    pub(in crate::window) hooks: crate::window::geometry::WindowHooks,
    pub(in crate::window) geometry: SpecGeometry,
    pub(in crate::window) args: Args,
    pub(in crate::window) frame: HostFrameParts,
    pub(in crate::window) look: HostLook,
    pub(in crate::window) placement: HostPlacement,
    pub(in crate::window) run: HostRun,
    pub(in crate::window) gpu: HostGpu,
    pub(in crate::window) shortcuts: crate::shortcuts::Guard,
    pub(in crate::window) menus: crate::native_menu::MenuGuard,
    pub(in crate::window) slot: usize,
}

/// Frame reporting and stage observability the window carries.
pub(in crate::window) struct HostFrameParts {
    pub(in crate::window) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(in crate::window) on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    pub(in crate::window) observability: crate::frame::stage::HostObservability,
    pub(in crate::window) vsync: bool,
}

/// How the window looks and composites.
pub(in crate::window) struct HostLook {
    pub(in crate::window) chrome: crate::Chrome,
    pub(in crate::window) titlebar: Option<crate::Titlebar>,
    pub(in crate::window) macos_window: crate::MacWindowOptions,
    pub(in crate::window) windows_window: crate::WindowsWindowOptions,
    pub(in crate::window) color_scheme: crate::ColorScheme,
    pub(in crate::window) window_backdrop: crate::WindowBackdrop,
    pub(in crate::window) resize_anchor: crate::ResizeAnchor,
    pub(in crate::window) aspect_ratio: Option<(f32, f32)>,
}

/// Where the window opens and what it opens as.
pub(in crate::window) struct HostPlacement {
    pub(in crate::window) logical_position: Option<(f64, f64)>,
    pub(in crate::window) initial_placement: Option<crate::WindowPlacement>,
    pub(in crate::window) centered: bool,
    pub(in crate::window) transient: crate::window::spec::TransientSpec,
    pub(in crate::window) open_inactive: bool,
    pub(in crate::window) open_as: crate::windows::OpenAs,
}

/// How long the window lives and where it takes part in the process.
pub(in crate::window) struct HostRun {
    pub(in crate::window) keep_running: bool,
    pub(in crate::window) fit_height: bool,
    pub(in crate::window) keep_awake: bool,
}

/// The device pool this window publishes to.
pub(in crate::window) struct HostGpu {
    pub(in crate::window) gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    pub(in crate::window) wayland: bool,
}

impl Host {
    /// Builds the host every window shares: `WindowOptions` and the app-level [`SharedWindowDefaults`]
    /// supply the settings they already hold, and `Host::new` applies the `App`-only overrides its
    /// typed app prepared to the host this returns.
    pub(in crate::window) fn setup(mut app: Box<dyn WindowApp>, setup: HostSetup) -> Self {
        let HostSetup {
            prepared,
            shared,
            options,
            defaults,
            native_handle,
            hooks,
            geometry,
            args,
            frame,
            look,
            placement,
            run,
            gpu,
            shortcuts,
            menus,
            slot,
        } = setup;
        let HostWaker { app_woken, waker, live_proxy, #[cfg(target_os = "macos")] frame_proxy } = prepared;
        let HostFrameParts { on_frame_encoded, on_frame_presented, observability, vsync } = frame;
        let HostLook {
            chrome,
            titlebar,
            macos_window,
            windows_window,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
        } = look;
        let HostPlacement {
            logical_position,
            initial_placement,
            centered,
            transient,
            open_inactive,
            open_as,
        } = placement;
        let HostRun { keep_running, fit_height, keep_awake } = run;
        let HostGpu { gpu_pool, wayland } = gpu;
        let prewarm_effects = defaults.prewarm_effects;
        let gpu_loss_policy = defaults.gpu_loss_policy;
        let gpu_loss_latch = defaults.gpu_loss_latch.clone();
        // Overlays a window opens inherit the settings its own `SharedWindowDefaults` project, so
        // a secondary window and an app window speak one language; only an app's `poll` (which
        // has no shared-window equivalent) is applied by `Host::new` afterwards.
        let overlay_defaults = crate::overlay::OverlayDefaults {
            fonts: defaults.fonts,
            families: defaults.families,
            poll: None,
            app: crate::runtime::shared_state::OverlayPreferences::from_defaults(&defaults),
            emoji_family: defaults.emoji_family.clone(),
            prewarm_effects: defaults.prewarm_effects,
            gpu_loss_latch: defaults.gpu_loss_latch.clone(),
        };
        let mut geometry = geometry;
        let mut args = args;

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
        app.rt_mut().host.set_color_scheme(color_scheme);
        app.rt_mut().host.set_theme_override(match args.theme.as_deref() {
            Some("light") => Some(crate::ColorScheme::Light),
            Some("dark") => Some(crate::ColorScheme::Dark),
            _ => None,
        });
        app.rt_mut().host.set_resize_anchor(resize_anchor);
        // Seeded before the fit-height measurement, so a view that renders conditional on
        // `cx.keep_awake()` measures the window it will actually open at.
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
        let file_dialog = crate::file_dialog::Presenter::new(waker.clone());
        native_handle.native.click_through.store(options.click_through, std::sync::atomic::Ordering::Release);
        #[cfg(target_os = "windows")]
        {
            native_handle.native.no_activate.store(windows_window.no_activate, Ordering::Release);
            native_handle.native.tool_window.store(windows_window.tool_window, Ordering::Release);
        }
        let mut reopen = ReopenState::new(open_as);
        if let Some(saved) = initial_placement {
            let (pos, size) = crate::window::placement::placement_to_reopen_state(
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
            titlebar: titlebar.filter(|_| !options.borderless),
            options,
            logical_position,
            centered,
            placement: None,
            macos_window,
            windows_window,
            exclude_from_capture: None,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency: None,
            wide_color: false,
            vsync,
            applied_theme: None,
            native_handle,
            hooks,
            frame_reports,
            observability,
            frame_presented,
            #[cfg(target_os = "macos")]
            pacing_config: PacingConfig { ambient_period: None, unfocused_period: None, focused: true },
            life: Life::Unopened,
            keeps_loop: false,
            geometry,
            geometry_watch: Default::default(),
            placement_watch: Default::default(),
            args,
            keep_running,
            #[cfg(target_os = "windows")]
            chores: Default::default(),
            ends_app: false,
            turn: any_host::Turn::Between,
            _incoming: crate::open_url::incoming::Listeners::default(),
            release_gpu: false,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first: crate::CpuFirst::Auto,
            keyboard_dispatch: crate::KeyboardDispatch::Batched,
            pointer_dispatch: crate::PointerDispatch::Batched,
            #[cfg(target_os = "windows")]
            resize_sync: crate::ResizeSync::Auto,
            terminal_loss,
            prewarm_effects,
            open_at_start: true,
            float_on_open: false,
            app_id: None,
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
            gpu: None,
            #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
            parked_gpu: None,
            initial_gpu: None,
            gpu_pool,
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
            after_presented: Default::default(),
            wake: waker,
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
}
