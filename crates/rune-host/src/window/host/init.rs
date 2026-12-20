//! [`Host`] construction (`HostWaker`, `HostInit`, `Host::new`, and `Host::from_app`).

use std::cell::RefCell;
use std::rc::Rc;
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use winit::event_loop::EventLoopProxy;
use winit::keyboard::ModifiersState;

use crate::frame::clock::FrameClock;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::Gpu;
use crate::runtime::{Env, Waker};
use crate::app::{Args, Chrome, runtime_for_configured};
use crate::window::DriverBridge;
use crate::window::file_drop::FileDrop;
use crate::window::handle::WindowHandle;
use crate::window::shell_hooks::{IncomingListeners, ShortcutsGuard};
use crate::window::state::{Life, ReopenState, Rest};
use crate::window::{WakeEvent, WakeGate};
use crate::windows::{WindowOptions, WindowSpec};

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
use super::PacingConfig;
use super::app::{TypedWindowApp, WindowApp};
use super::{Host, SpecGeometry, any_host, gpu_loss, setup_waker};
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
use super::window_script;

#[doc(hidden)] pub struct HostWaker {
    app_woken: WakeGate,
    #[doc(hidden)] pub waker: Waker,
    live_proxy: EventLoopProxy<WakeEvent>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    frame_proxy: EventLoopProxy<WakeEvent>,
}

impl HostWaker {
    #[doc(hidden)] pub fn prepare(
        key: &str,
        handle: Option<WindowHandle>,
        overlays: &mut Vec<Box<dyn crate::overlay::PendingOverlay>>,
        cx: crate::window::Start<'_>,
        standard_menus: bool,
        extract_startup_token: bool,
    ) -> (Self, WindowHandle, usize, Rc<RefCell<Weak<Gpu>>>, bool) {
        #[cfg(feature = "media")]
        crate::render::runtime_hooks::enable_video_playback();
        cx.overlays.append(overlays);
        let native_handle = handle.unwrap_or_else(|| WindowHandle::new(key));
        let crate::window::Start { proxy, slot, gpu: gpu_pool, wayland, .. } = cx;
        // Before the menu guard, so custom items in Edit or Window join these menus.
        #[cfg(target_os = "macos")]
        crate::overlay::runtime_hooks::shell_presenters::native_menu_install_standard_menus(standard_menus);
        #[cfg(not(target_os = "macos"))]
        let _ = standard_menus;
        native_handle.bind(proxy.clone(), slot, extract_startup_token);
        let live_proxy = proxy.clone();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let frame_proxy = proxy.clone();
        let app_woken = WakeGate::new();
        let waker = app_woken.waker(move || proxy.send_event(WakeEvent::App(slot)).is_ok());
        let prepared = Self {
            app_woken,
            waker,
            live_proxy,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            frame_proxy,
        };
        (prepared, native_handle, slot, gpu_pool, wayland)
    }
}

#[doc(hidden)] pub struct HostInit {
    #[doc(hidden)] pub prepared: HostWaker,
    #[doc(hidden)] pub shared: Arc<crate::app::SharedCore>,
    #[doc(hidden)] pub overlay_defaults: crate::overlay::OverlayDefaults,
    #[doc(hidden)] pub chrome: Chrome,
    #[doc(hidden)] pub titlebar: Option<crate::Titlebar>,
    #[doc(hidden)] pub options: WindowOptions,
    #[doc(hidden)] pub logical_position: Option<(f64, f64)>,
    #[doc(hidden)] pub initial_placement: Option<crate::WindowPlacement>,
    #[doc(hidden)] pub centered: bool,
    #[doc(hidden)] pub macos_window: crate::MacWindowOptions,
    #[doc(hidden)] pub windows_window: crate::WindowsWindowOptions,
    #[doc(hidden)] pub linux_window: crate::LinuxWindowOptions,
    #[doc(hidden)] pub exclude_from_capture: Option<bool>,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[doc(hidden)] pub system_chrome: crate::SystemChrome,
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    #[doc(hidden)] pub aspect_ratio: Option<(f32, f32)>,
    #[doc(hidden)] pub frame_latency: Option<u32>,
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[doc(hidden)] pub wide_color: bool,
    #[doc(hidden)] pub wide_color_blend: crate::WideColorBlend,
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    #[doc(hidden)] pub vsync: bool,
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[doc(hidden)] pub retain_large_damage: bool,
    #[doc(hidden)] pub native_handle: WindowHandle,
    #[doc(hidden)] pub hooks: crate::window::geometry::WindowHooks,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub observability: crate::frame::stage::HostObservability,
    #[doc(hidden)] pub on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[doc(hidden)] pub geometry: SpecGeometry,
    #[doc(hidden)] pub args: Args,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub dynamic: bool,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub inspect_socket: bool,
    #[doc(hidden)] pub release_gpu: bool,
    #[doc(hidden)] pub release_gpu_minimized: Option<std::time::Duration>,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub keyboard_dispatch: crate::KeyboardDispatch,
    #[doc(hidden)] pub pointer_dispatch: crate::PointerDispatch,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)] pub resize_sync: crate::ResizeSync,
    #[doc(hidden)] pub gpu_loss_policy: crate::GpuLossPolicy,
    #[doc(hidden)] pub gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[doc(hidden)] pub open_at_start: bool,
    #[doc(hidden)] pub fit_height: bool,
    #[doc(hidden)] pub float_on_open: bool,
    #[doc(hidden)] pub app_id: Option<String>,
    #[doc(hidden)] pub flash_wait: Option<std::time::Duration>,
    #[doc(hidden)] pub transient: crate::window::spec::TransientSpec,
    #[doc(hidden)] pub open_inactive: bool,
    #[doc(hidden)] pub open_as: crate::windows::OpenAs,
    #[doc(hidden)] pub shortcuts: ShortcutsGuard,
    #[doc(hidden)] pub menus: crate::overlay::runtime_hooks::shell_presenters::MenuGuard,
    #[doc(hidden)] pub slot: usize,
    #[doc(hidden)] pub initial_gpu: Option<Arc<Gpu>>,
    #[doc(hidden)] pub gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    #[doc(hidden)] pub wayland: bool,
    #[doc(hidden)] pub keeps_loop: bool,
    #[doc(hidden)] pub incoming: IncomingListeners,
}

impl Host {
    #[doc(hidden)] pub fn new<S: 'static>(
        window_spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        args: Args,
        cx: crate::window::Start<'_>,
        keeps_loop: bool,
        incoming: IncomingListeners,
    ) -> Self {
        let WindowSpec { mut app, mut options, key, on_created } = window_spec;
        if let Some(after) = options.apply_pending_extra(
            &mut app.macos_window,
            &mut app.windows_window,
            &mut app.linux_window,
            &mut app.resize_edges,
            &mut app.transient,
        ) {
            app.rest_after = after;
        }
        app.window_options.copy_runtime_overrides(&options);
        let mut args = app.resolve_args(args);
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
        let dynamic = cx.dynamic;
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let inspect_socket = cx.inspect_socket;
        let (prepared, native_handle, slot, gpu_pool, wayland) =
            HostWaker::prepare(&key, handle, &mut app.overlays, cx, app.standard_menus, !(cfg!(target_os = "macos") && app.macos_window.launcher) && app.open && options.visible);
        let hooks = crate::window::geometry::WindowHooks::new(
            on_created,
            app.on_window.take(),
            app.on_window_released.take(),
            app.on_ready.take(),
        );
        let (on_frame_encoded, on_frame_drawn) = (
            app.on_frame_encoded.take(),
            app.on_frame_drawn.take(),
        );
        let observability = crate::frame::stage::new_host_observability(
            app.observability.take(),
            Some(native_handle.key()),
        );
        let on_frame_presented = app.on_frame_presented.take();
        #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        let ambient_period = app.ambient_period;
        #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        let unfocused_period = app.unfocused_period;
        let macos_window = std::mem::take(&mut app.macos_window);
        let windows_window = std::mem::take(&mut app.windows_window);
        let linux_window = std::mem::take(&mut app.linux_window);
        let exclude_from_capture = app.exclude_from_capture;
        let keep_awake = app.keep_awake;
        let inhibit_shortcuts = app.inhibit_shortcuts;
        let system_chrome = app.system_chrome;
        let color_scheme = app.color_scheme;
        let window_backdrop = app.window_backdrop;
        let resize_anchor = app.resize_anchor;
        let aspect_ratio = app.aspect_ratio;
        let frame_latency = app.frame_latency;
        let rest_after = app.rest_after;
        let wide_color = app.wide_color;
        let wide_color_blend = app.wide_color_blend;
        let wide_color_depth = app.wide_color_depth;
        let vsync = app.vsync;
        let present_mode = app.present_mode;
        let retain_large_damage = app.retain_large_damage;
        let gpu_loss_policy = app.gpu_loss_policy;
        let gpu_loss_latch = app.gpu_loss_latch.take();
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        let cpu_first = app.cpu_first;
        let keyboard_dispatch = app.keyboard_dispatch;
        let pointer_dispatch = app.pointer_dispatch;
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let resize_sync = app.resize_sync;
        let (open, keep_running, release_gpu, release_gpu_minimized, prewarm_effects, fit_height, float_on_open) = (
            app.open, app.keep_running, app.release_gpu, app.release_gpu_minimized, app.prewarm_effects, app.fit_content_height, app.float_on_open,
        );
        let app_id = app.app_id.take();
        let flash_wait = app.flash_wait;
        let transient = std::mem::take(&mut app.transient);
        let (open_inactive, open_as, chrome, titlebar, resize_edges) = (app.open_inactive, app.open_as, app.chrome, app.titlebar, app.resize_edges);
        let (on_close_request, on_quit_request, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_reopen, on_power, on_clipboard_change, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup) = (
            app.on_close_request, app.on_quit_request, app.on_open_failed, app.on_close, app.on_rest, app.on_memory_warning, app.on_active_trim, app.on_reopen, app.on_power, app.on_clipboard_change, app.on_quit, app.on_quit_cleanup, app.keep_visible_during_quit_cleanup,
        );
        let on_quit_key = app.on_quit_key;
        let on_active_space = app.on_active_space;
        let on_open_args = app.on_open_args.take();
        let on_spotlight_open = app.on_spotlight_open.take();
        let on_share = app.on_share.take();
        let on_services = std::mem::take(&mut app.on_services);
        #[cfg(target_os = "macos")]
        let remote_notifications = (app.on_remote_notification_token.is_some() || app.on_remote_notification.is_some()).then(|| crate::app::remote_notification::RemoteNotificationHost::from_app(&mut app));
        #[cfg(not(target_os = "macos"))]
        let remote_notifications = None;
        let on_window_event = app.on_window_event;
        let on_geometry = app.on_window_geometry;
        let on_edr = app.on_edr_headroom;
        let crate::window::placement::AppPlacement {
            on_placement,
            logical_position,
            initial_placement,
            centered,
        } = std::mem::take(&mut app.placement);
        let (initial_gpu, comp) = (app.gpu.take().map(Arc::new), app.compositor.take());
        let (layout_seed, keep_layout) = (app.layout_seed.take(), app.keep_layout.take());
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let shared_defaults = crate::app::shared_runtime::SharedWindowDefaults::from_app(&app);
        let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
        let shared_state = app.shared_state.take();
        let overlay_defaults = crate::overlay::OverlayDefaults::from_spec(
            &app.spec,
            crate::overlay::AppOverlayDefaults {
                font_smoothing: app.runtime.font_smoothing,
                wheel_glide: app.runtime.wheel_glide,
                wheel_curve: app.runtime.wheel_curve,
                wheel_line: app.runtime.wheel_line,
                trackpad_momentum: app.runtime.trackpad_momentum,
                in_window_popup_menus: app.runtime.in_window_popup_menus,
            },
            app.runtime.emoji_family.clone(),
            prewarm_effects,
            gpu_loss_latch.clone(),
        )
        .with_prewarm_shaders(prewarm_shaders.clone());
        let interactive = args.script.is_none()
            && args.window_script.is_none()
            && args.trace.is_none()
            && args.frames.is_none();
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        let (spec, mut rt, shared, dev_state) = {
            let _startup_stages = observability.scope_stages(None);
            let (spec, state, shared, runtime, dev_state) =
                crate::window::dev_state::init_state_with_dev_state(app, args.scene.as_deref(), restored_dev_state);
            let size = args.size.unwrap_or(spec.size);
            // The window reports the system appearance and scale when it opens.
            let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
            let build_rt = || runtime_for_configured(&spec, state, size, env, setup_waker(&shared.core), Some(runtime));
            let rt = if interactive {
                rune_text::fonts::face_weights::with_boot_async_system_fallbacks(
                    prepared.waker.clone(),
                    build_rt,
                )
            } else {
                build_rt()
            };
            (spec, rt, shared, dev_state)
        };
        #[cfg(not(all(debug_assertions, not(target_os = "android"))))]
        let (spec, mut rt, shared) = {
            let _startup_stages = observability.scope_stages(None);
            let (spec, state, shared, runtime) = app.into_parts(args.scene.as_deref());
            let size = args.size.unwrap_or(spec.size);
            // The window reports the system appearance and scale when it opens.
            let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
            let build_rt = || runtime_for_configured(&spec, state, size, env, setup_waker(&shared.core), Some(runtime));
            let rt = if interactive {
                rune_text::fonts::face_weights::with_boot_async_system_fallbacks(
                    prepared.waker.clone(),
                    build_rt,
                )
            } else {
                build_rt()
            };
            (spec, rt, shared)
        };
        rt.core_mut().set_window_key(Some(&key));
        rt.core_mut().set_wide_color_depth(wide_color_depth);
        rt.core_mut().set_resize_edges_config(resize_edges, options.borderless);
        rt.core_mut().set_trackpad_momentum(shared_defaults.trackpad_momentum.unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM));
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, args.playground.clone(), args.variant.clone(), true)
                .unwrap_or_else(|e| crate::app::die(&e));
        }
        if args.playground.is_some() && let Some(stage) = args.stage.take() && let Some(window) = rt.hooks.playground.as_deref().map(|live| live.driver().window_size_for_stage(stage)) {
            args.size = Some(window);
            rt.set_viewport(window, 1.0);
        }
        if let Some(seed) = layout_seed.clone() { rt.core_mut().offer_layout_seed(seed); }
        shared.core.connect(prepared.waker.clone());
        let shortcuts = ShortcutsGuard::attach(&shared, prepared.waker.clone(), false, wayland);
        let mut menus = crate::overlay::runtime_hooks::shell_presenters::native_menu_attach(&shared, false);
        menus.sync_app_menu_title(rt.core_mut());
        let shared_core = shared.core.clone();
        let geometry = SpecGeometry { title: spec.title, size: spec.size, min_size: spec.min_size };
        let mut rt = match shared_state {
            Some(ss) => crate::app::shared_runtime::HostRuntime::from_owned_with_shared(
                rt,
                ss,
                prepared.waker.clone(),
                shared_defaults.clone(),
            ),
            None => crate::app::shared_runtime::HostRuntime::Owned(rt),
        };
        // Host::in_turn owns turn_scope on native windows; taking it off rt avoids nested entry
        // while keeping the inherited copy installed on SharedState.
        let turn_scope = rt.take_turn_scope();
        let typed = Box::new(TypedWindowApp {
            rt, shared, shared_waker: prepared.waker.clone(), shared_defaults: Some(shared_defaults), comp, on_frame_drawn, on_close_request, on_quit_request, on_quit_key, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_active_space, on_open_args, on_spotlight_open, on_share, on_services, on_window_event, on_geometry, on_placement, on_edr, turn_scope, turn_scope_key: None,
            keep_layout, kept_layout: layout_seed,
            remote_notifications,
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
            linux_window,
            exclude_from_capture,
            keep_awake,
            inhibit_shortcuts,
            system_chrome,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            rest_after,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            vsync,
            present_mode,
            retain_large_damage,
            native_handle,
            hooks,
            on_frame_encoded,
            observability,
            on_frame_presented,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            ambient_period,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            unfocused_period,
            geometry,
            args,
            keep_running,
            dynamic,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            inspect_socket,
            release_gpu,
            release_gpu_minimized,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            resize_sync,
            gpu_loss_policy,
            gpu_loss_latch,
            prewarm_effects,
            prewarm_shaders,
            open_at_start: open,
            fit_height,
            float_on_open,
            app_id,
            flash_wait,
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

    #[doc(hidden)] pub fn from_app(mut app: Box<dyn WindowApp>, init: HostInit) -> Self {
        let HostInit {
            prepared: HostWaker {
                app_woken,
                waker,
                live_proxy,
                #[cfg(any(target_os = "macos", target_os = "windows"))]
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
            linux_window,
            exclude_from_capture,
            keep_awake,
            inhibit_shortcuts,
            system_chrome,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            rest_after,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            vsync,
            present_mode,
            retain_large_damage,
            native_handle,
            hooks,
            on_frame_encoded,
            observability,
            on_frame_presented,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            ambient_period,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            unfocused_period,
            mut geometry,
            mut args,
            keep_running,
            dynamic,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            inspect_socket,
            release_gpu,
            release_gpu_minimized,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            resize_sync,
            gpu_loss_policy,
            gpu_loss_latch,
            prewarm_effects,
            prewarm_shaders,
            open_at_start,
            fit_height,
            float_on_open,
            app_id,
            flash_wait,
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
        let frame_reports = crate::frame::encoded::FrameReports::with_observability(
            on_frame_encoded,
            track_presented || observability.wants_stages(),
            observability.observation_slot(),
            Some(native_handle.key()),
        );
        app.rt_mut().set_subtree_capture_hosted(true);
        app.rt_mut().set_gpu_resources_hosted(true);
        app.rt_mut().host.set_color_scheme(color_scheme);
        app.rt_mut().host.set_theme_override(match args.theme.as_deref() {
            Some("light") => Some(crate::ColorScheme::Light),
            Some("dark") => Some(crate::ColorScheme::Dark),
            _ => None,
        });
        app.rt_mut().host.set_resize_anchor(resize_anchor);
        app.rt_mut().host.keep_awake = keep_awake;
        native_handle.seed_keep_awake(keep_awake);
        app.rt_mut().host.inhibit_shortcuts = inhibit_shortcuts;
        native_handle.seed_inhibit_shortcuts(inhibit_shortcuts);
        app.rt_mut().seed_system_chrome(system_chrome);
        native_handle.seed_system_chrome(system_chrome);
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
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let window_script = {
            let replays = args.window_script.is_some() && match args.window.as_deref() {
                Some(key) => native_handle.key() == key,
                None => window_script::claim_first(),
            };
            let script = replays.then(|| window_script::open(&args, crate::time::now())).flatten();
            if replays { println!("rune-script-window {}", native_handle.key()); }
            script
        };
        let shortcuts_proxy = live_proxy.clone();
        {
            let rt = app.rt_mut();
            crate::input::host_events::refresh_accessibility_preferences(rt);
            let accent_dark = crate::platform::accent::initial_dark(args.theme.as_deref());
            crate::platform::accent::watch_for_scheme(color_scheme, accent_dark);
            rt.set_system_accent(crate::platform::accent::current_for_scheme(color_scheme, accent_dark));
            crate::platform::scroll_bars::watch();
            rt.set_system_scroll_bars_state(crate::platform::scroll_bars::current().with_override(args.scroll_bars));
            rt.frame.enable_trace_channels(args.trace.is_some());
            rt.set_live_waker(Arc::new(move || { live_proxy.send_event(WakeEvent::Live(slot)).ok(); }));
            let interactive = args.script.is_none() && args.window_script.is_none() && args.trace.is_none() && args.frames.is_none();
            if interactive {
                rt.enable_async_system_fallbacks();
            }
            rt.set_os_drag(rune_transfer::drag_out::supported(wayland));
            rt.transparent = options.transparent;
            rt.track_marks = has_comp;
            rt.wall_start = Some(crate::time::now());
            rt.host.open_urls_natively = interactive;
            if interactive {
                rt.host.set_open_with_waker(waker.clone());
            }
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
        let recover_wake = gpu_loss::RecoverLossWake::new(&shared);
        let clipboard = crate::overlay::runtime_hooks::shell_presenters::ClipboardSlot::new(waker.clone());
        let mut frame_capture = crate::frame::capture::CaptureClient::default();
        frame_capture.connect(waker.clone());
        app.rt_mut().host.trash.connect(waker.clone());
        let popup = crate::overlay::runtime_hooks::shell_presenters::PopupMenuSlot::new(waker.clone());
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let inspect_active = inspect_socket || args.inspect_socket.is_some();
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        let inspect_active = false;
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let inspect_background_lock =
            inspect_active && args.inspect_background && super::tooling_hooks::dev_tooling_enabled();
        let virtual_file_dialogs = crate::overlay::runtime_hooks::shell_presenters::virtual_file_dialogs_for(
            super::tooling_hooks::dev_tooling_enabled(),
            inspect_active,
        );
        let file_dialog = crate::overlay::runtime_hooks::shell_presenters::FileDialogSlot::new(waker.clone())
            .with_virtual_dialogs(virtual_file_dialogs);
        shared.set_native_window(Some(Arc::downgrade(&native_handle.native)));
        native_handle.native.click_through.store(options.click_through, std::sync::atomic::Ordering::Release);
        #[cfg(target_os = "windows")]
        {
            native_handle.native.no_activate.store(windows_window.no_activate, Ordering::Release);
            native_handle.native.tool_window.store(windows_window.tool_window, Ordering::Release);
            native_handle.native.skip_taskbar.store(windows_window.skip_taskbar, Ordering::Release);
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
        let idle_inhibit = crate::platform::idle_inhibit::IdleInhibit::new(keep_awake, geometry.title.as_ref());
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
            linux_window,
            exclude_from_capture,
            color_scheme,
            window_backdrop,
            backdrop_wants_transparent: false,
            recreating_for_transparency: false,
            resize_anchor,
            aspect_ratio,
            frame_latency,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            vsync,
            present_mode,
            retain_large_damage,
            applied_theme: None,
            native_handle,
            hooks,
            frame_reports,
            observability,
            gpu_telemetry: None,
            frame_presented,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            pacing_config: PacingConfig { ambient_period, unfocused_period, focused: true },
            slot,
            life: Life::Unopened,
            keeps_loop,
            geometry,
            geometry_watch: Default::default(),
            placement_watch: Default::default(),
            edr_watch: Default::default(),
            args,
            keep_running,
            dynamic,
            #[cfg(target_os = "windows")]
            chores: Default::default(),
            #[cfg(target_os = "macos")]
            mac_chores: Default::default(),
            ends_app: false,
            closed_for_quit_cleanup: false,
            turn: any_host::Turn::Between,
            a11y_turn: super::events::A11yTurnState::default(),
            _incoming: incoming,
            release_gpu,
            release_gpu_minimized,
            minimized_gpu: super::minimized_gpu::MinimizedGpu::default(),
            minimized_gpu_seq: crate::machine::Seq::new(),
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first,
            keyboard_dispatch,
            pointer_dispatch,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            resize_sync,
            terminal_loss,
            recover_wake,
            prewarm_effects,
            prewarm_shaders,
            open_at_start,
            float_on_open,
            app_id,
            flash_wait,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            deferred_flash_close: Default::default(),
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
            #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
            parked_gpu_policy_epoch: 0,
            initial_gpu, gpu_pool,
            shown: false,
            startup_error: None,
            started: false,
            clock: FrameClock::new(crate::time::now()),
            idle: true,
            in_draw: false,
            #[cfg(target_os = "macos")]
            in_sync_resize_draw: false,
            frame_hold: Default::default(),
            rest: Rest::default(),
            rest_after,
            retire: Default::default(),
            gpu_dropped: false,
            mods: ModifiersState::empty(),
            control_click: false,
            files: FileDrop::default(),
            clipboard,
            frame_capture,
            after_presented: Default::default(),
            #[cfg(target_os = "macos")]
            metal_pose_lease: None,
            wake: waker,
            subtree_readbacks: Default::default(),
            secure_input: Default::default(),
            ime_waits: false,
            #[cfg(target_os = "macos")]
            pacing_waits: false,
            ime: Default::default(),
            wayland,
            frame_move: None,
            opacity: super::super::opacity::WindowOpacity::new(),
            opacity_zero_hittest: false,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            trace: None,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            trace_start: None,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            trace_frames: 0,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            window_script,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            inspect: super::inspect_state::HostInspectState::new(inspect_background_lock),
            meter,
            idle_inhibit,
            shortcuts_inhibit: crate::platform::shortcuts_inhibit::ShortcutsInhibit::new(inhibit_shortcuts, Arc::new(move || { shortcuts_proxy.send_event(WakeEvent::App(slot)).ok(); })),
            #[cfg(target_os = "macos")]
            present_log,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            frame_wake: Arc::new(move || { frame_proxy.send_event(WakeEvent::DisplayTick(slot)).ok(); }),
        }
    }
}
