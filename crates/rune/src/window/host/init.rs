//! [`Host`] construction: its waker (`HostWaker`), the window's own options, and `Host::new`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use winit::event_loop::EventLoopProxy;

use crate::render::Gpu;
use crate::runtime::{Env, Waker};
use crate::tooling::{Args, runtime_for_configured};
use crate::window::handle::WindowHandle;
use crate::window::{WakeEvent, WakeGate};
use crate::windows::WindowSpec;

use super::app::TypedWindowApp;
use super::create::setup::{HostFrameParts, HostGpu, HostLook, HostPlacement, HostRun, HostSetup};
use super::{Host, SpecGeometry, setup_waker};

/// The window's construction inputs, built by `Host::new` and handed to `Host::setup`.
///
/// `Host` is built in one place (`create::setup`); this name is what the host module has
/// imported for those inputs since windows were built here.
pub(super) use super::create::setup::HostSetup as HostInit;

pub(in crate::window) struct HostWaker {
    pub(super) app_woken: WakeGate,
    pub(super) waker: Waker,
    pub(super) live_proxy: EventLoopProxy<WakeEvent>,
    #[cfg(target_os = "macos")]
    pub(super) frame_proxy: EventLoopProxy<WakeEvent>,
}

impl HostWaker {
    pub(super) fn prepare(
        key: &str,
        handle: Option<WindowHandle>,
        overlays: &mut Vec<Box<dyn crate::overlay::PendingOverlay>>,
        cx: crate::window::Start<'_>,
        standard_menus: bool,
        extract_startup_token: bool,
    ) -> (Self, WindowHandle, usize, Rc<RefCell<Weak<Gpu>>>, bool) {
        crate::video::enable_playback();
        cx.overlays.append(overlays);
        let native_handle = handle.unwrap_or_else(|| WindowHandle::new(key));
        let crate::window::Start { proxy, slot, gpu: gpu_pool, wayland, .. } = cx;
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


impl Host {
    pub(in crate::window) fn new<S: 'static>(
        window_spec: WindowSpec<S>,
        handle: Option<WindowHandle>,
        args: Args,
        cx: crate::window::Start<'_>,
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
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        let cpu_first = app.cpu_first;
        let keyboard_dispatch = app.keyboard_dispatch;
        let pointer_dispatch = app.pointer_dispatch;
        #[cfg(target_os = "windows")]
        let resize_sync = app.resize_sync;
        let (open, keep_running, release_gpu, fit_height, float_on_open) = (
            app.open, app.keep_running, app.release_gpu, app.fit_content_height, app.float_on_open,
        );
        let app_id = app.app_id.take();
        let transient = std::mem::take(&mut app.transient);
        let (open_inactive, open_as, chrome, titlebar, resize_edges) = (app.open_inactive, app.open_as, app.chrome, app.titlebar, app.resize_edges);
        let (on_close_request, on_quit_request, on_close, on_rest, on_reopen, on_power, on_quit) = (
            app.on_close_request, app.on_quit_request, app.on_close, app.on_rest, app.on_reopen, app.on_power, app.on_quit,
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
        let host_defaults = shared_defaults.clone();
        let shared_state = app.shared_state.take();
        // The one overlay default a shared window's own defaults don't carry.
        let overlay_poll = app
            .spec
            .poll
            .map(|poll| Arc::new(poll) as Arc<dyn std::any::Any + Send + Sync>);
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        let (spec, mut rt, shared, dev_state) = {
            let _startup_stages = observability.scope_stages(None);
            let (spec, state, shared, runtime, dev_state) =
                crate::window::dev_state::init_state_with_dev_state(app, args.scene.as_deref(), restored_dev_state);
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
        rt.core_mut().set_window_key(Some(&key));
        rt.core_mut().set_resize_edges_config(resize_edges, options.borderless);
        rt.core_mut().set_trackpad_momentum(shared_defaults.trackpad_momentum.unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM));
        if let Some(attach) = attach_playground { attach(&mut rt, playground, &spec, args.playground.clone(), args.variant.clone(), true); }
        if let Some(seed) = layout_seed.clone() { rt.core_mut().offer_layout_seed(seed); }
        shared.core.connect(prepared.waker.clone());
        let shortcuts = crate::shortcuts::Guard::attach(&shared, prepared.waker.clone(), false, wayland);
        let menus = crate::native_menu::MenuGuard::attach(&shared, false);
        let shared_core = shared.core.clone();
        let geometry = SpecGeometry { title: spec.title, size: spec.size, min_size: spec.min_size };
        let mut rt = match shared_state {
            Some(ss) => crate::runtime::HostRuntime::from_owned_with_shared(
                rt,
                ss,
                prepared.waker.clone(),
                shared_defaults.clone(),
            ),
            None => crate::runtime::HostRuntime::Owned(rt),
        };
        // Host::in_turn owns turn_scope on native windows; taking it off rt avoids nested entry
        // while keeping the inherited copy installed on SharedState.
        let turn_scope = rt.take_turn_scope();
        let typed = Box::new(TypedWindowApp {
            rt, shared, shared_waker: prepared.waker.clone(), shared_defaults: Some(shared_defaults), comp, on_frame_drawn, on_close_request, on_quit_request, on_close, on_rest, on_quit, on_reopen, on_power, on_open_args, on_spotlight_open, on_geometry, on_placement, turn_scope, turn_scope_key: None,
            keep_layout, kept_layout: layout_seed,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state,
        });
        let mut host = Self::setup(typed, HostSetup {
            prepared,
            shared: shared_core,
            options,
            defaults: host_defaults,
            native_handle,
            hooks,
            geometry,
            args,
            frame: HostFrameParts { on_frame_encoded, on_frame_presented, observability, vsync },
            look: HostLook {
                chrome,
                titlebar,
                macos_window,
                windows_window,
                color_scheme,
                window_backdrop,
                resize_anchor,
                aspect_ratio,
            },
            placement: HostPlacement {
                logical_position,
                initial_placement,
                centered,
                transient,
                open_inactive,
                open_as,
            },
            run: HostRun { keep_running, fit_height, keep_awake },
            gpu: HostGpu { gpu_pool, wayland },
            shortcuts,
            menus,
            slot,
        });
        // Only a typed `App` supplies these; everything else came from its own
        // `SharedWindowDefaults` or from the default a secondary window also starts from.
        host.overlay_defaults.poll = overlay_poll;
        host.exclude_from_capture = exclude_from_capture;
        host.frame_latency = frame_latency;
        host.wide_color = wide_color;
        host.keeps_loop = keeps_loop;
        host.release_gpu = release_gpu;
        host.open_at_start = open;
        host.float_on_open = float_on_open;
        host.app_id = app_id;
        host._incoming = incoming;
        host.initial_gpu = initial_gpu;
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        {
            host.cpu_first = cpu_first;
        }
        host.keyboard_dispatch = keyboard_dispatch;
        host.pointer_dispatch = pointer_dispatch;
        #[cfg(target_os = "windows")]
        {
            host.resize_sync = resize_sync;
        }
        #[cfg(target_os = "macos")]
        {
            host.pacing_config.ambient_period = ambient_period;
            host.pacing_config.unfocused_period = unfocused_period;
        }
        host
    }

}
