//! Native window host construction for secondary windows sharing an app's `S`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use super::app::{TypedWindowApp, WindowApp};
use super::{Host, HostInit, HostWaker, SpecGeometry};
use crate::SharedWindowSpec;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::app::{Args, Shared};
use crate::render::Gpu;
use crate::runtime::{Env, RuntimeCore, SharedState};
use crate::window::WindowHandle;
use crate::window::shell_hooks::{IncomingListeners, ShortcutsGuard};

#[doc(hidden)] pub struct SharedFrameConfig<S: 'static> {
    #[doc(hidden)] pub vsync: bool,
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[doc(hidden)] pub retain_large_damage: bool,
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[doc(hidden)] pub on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    #[doc(hidden)] pub on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    #[doc(hidden)] pub on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    #[doc(hidden)] pub observability: crate::frame::stage::HostObservability,
}

struct SharedFrameConfigInput {
    vsync: Option<bool>,
    present_mode: Option<rune_gpu::PresentMode>,
    retain_large_damage: Option<bool>,
    ambient_period: Option<Option<std::time::Duration>>,
    unfocused_period: Option<Option<std::time::Duration>>,
    rest_after: Option<std::time::Duration>,
    rest_after_override: Option<std::time::Duration>,
    #[allow(clippy::type_complexity)]
    on_frame_encoded: Option<Box<dyn FnMut(&crate::FrameEncoded) + Send>>,
    #[allow(clippy::type_complexity)]
    on_frame_presented: Option<Box<dyn FnMut(&crate::FramePresented) + Send>>,
    #[allow(clippy::type_complexity)]
    on_frame_stage: Option<(Option<crate::FrameGate>, Box<dyn FnMut(&crate::FrameStageEvent) + Send>)>,
    #[allow(clippy::type_complexity)]
    on_frame_observation: Option<(crate::FrameGate, Box<dyn FnMut(crate::FrameObservation<'_>) + Send>)>,
}

struct SharedFrameConfigCore {
    vsync: bool,
    present_mode: Option<rune_gpu::PresentMode>,
    retain_large_damage: bool,
    ambient_period: Option<std::time::Duration>,
    unfocused_period: Option<std::time::Duration>,
    rest_after: std::time::Duration,
    on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    observability: crate::frame::stage::HostObservability,
}

struct PreparedSharedHost {
    prepared: HostWaker,
    native_handle: WindowHandle,
    slot: usize,
    gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    wayland: bool,
    dynamic: bool,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    inspect_socket: bool,
    rt_size: (f32, f32),
    env: Env,
}

struct SharedHostFinish {
    prep: PreparedSharedHost,
    shared_core: Arc<crate::app::SharedCore>,
    defaults: SharedWindowDefaults,
    frame: SharedFrameConfigCore,
    shortcuts: ShortcutsGuard,
    menus: crate::overlay::runtime_hooks::shell_presenters::MenuGuard,
    args: Args,
    size: (f32, f32),
    min_size: Option<(f32, f32)>,
    options: crate::windows::WindowOptions,
    logical_position: Option<(f64, f64)>,
    initial_placement: Option<crate::WindowPlacement>,
    centered: bool,
    open_as: crate::windows::OpenAs,
    macos_window: crate::MacWindowOptions,
    windows_window: crate::WindowsWindowOptions,
    linux_window: crate::LinuxWindowOptions,
    transient: crate::window::spec::TransientSpec,
    chrome: crate::app::Chrome,
    titlebar: Option<crate::Titlebar>,
    color_scheme: crate::ColorScheme,
    inhibit_shortcuts: bool,
    window_backdrop: crate::WindowBackdrop,
    resize_anchor: crate::ResizeAnchor,
    aspect_ratio: Option<(f32, f32)>,
    fit_content_height: bool,
    open_inactive: bool,
    keep_running: bool,
    prewarm_shaders: Option<Vec<crate::ShaderSpec>>,
    #[allow(clippy::type_complexity)]
    on_created: Option<Box<dyn FnOnce(WindowHandle) + Send>>,
    #[allow(clippy::type_complexity)]
    on_ready: Option<Box<dyn FnMut(&WindowHandle) + Send>>,
}

#[inline(never)]
fn build_shared_frame_config_core(
    input: SharedFrameConfigInput,
    defaults: &SharedWindowDefaults,
    window_key: &str,
) -> SharedFrameConfigCore {
    let (vsync, present_mode) = match (input.present_mode, input.vsync) {
        (Some(mode), _) => (
            !matches!(
                mode,
                rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
            ),
            Some(mode),
        ),
        (None, Some(vsync)) => (vsync, None),
        (None, None) => (defaults.vsync, defaults.present_mode),
    };
    let retain_large_damage = input.retain_large_damage.unwrap_or(defaults.retain_large_damage);
    let ambient_period = input.ambient_period.unwrap_or(defaults.ambient_period);
    let unfocused_period = input.unfocused_period.unwrap_or(defaults.unfocused_period);
    let rest_after = input
        .rest_after_override
        .or(input.rest_after)
        .unwrap_or(defaults.rest_after);
    let on_frame_encoded = input
        .on_frame_encoded
        .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
    let on_frame_presented = input
        .on_frame_presented
        .map(|mut f| Box::new(move |p: &crate::FramePresented| f(p)) as crate::frame::presented::OnFramePresented);
    let on_frame_stage = input.on_frame_stage.map(|(gate, mut f)| {
        crate::frame::stage::StageRegistration {
            gate,
            hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
        }
    });
    let on_frame_observation = input.on_frame_observation.map(|(gate, mut f)| {
        crate::frame::stage::ObservationRegistration {
            gate,
            hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
        }
    });
    let observability = crate::frame::stage::new_host_observability(
        crate::frame::stage::WindowObservability {
            on_frame_stage,
            on_frame_observation,
            ..Default::default()
        },
        Some(window_key),
    );
    SharedFrameConfigCore {
        vsync,
        present_mode,
        retain_large_damage,
        ambient_period,
        unfocused_period,
        rest_after,
        on_frame_encoded,
        on_frame_presented,
        observability,
    }
}

#[inline(never)]
fn prepare_shared_host(
    key: &str,
    handle: WindowHandle,
    cx: crate::window::Start<'_>,
    extract_startup_token: bool,
    spec_size: (f32, f32),
    args: &Args,
) -> PreparedSharedHost {
    let mut empty_overlays = Vec::new();
    let dynamic = cx.dynamic;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    let inspect_socket = cx.inspect_socket;
    let (prepared, native_handle, slot, gpu_pool, wayland) = HostWaker::prepare(
        key,
        Some(handle),
        &mut empty_overlays,
        cx,
        false,
        extract_startup_token,
    );
    let rt_size = args.size.unwrap_or(spec_size);
    let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
    PreparedSharedHost {
        prepared,
        native_handle,
        slot,
        gpu_pool,
        wayland,
        dynamic,
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        inspect_socket,
        rt_size,
        env,
    }
}

#[inline(never)]
fn configure_shared_runtime_core(
    core: &mut RuntimeCore,
    resize_edges: crate::ResizeEdges,
    borderless: bool,
    defaults: &SharedWindowDefaults,
) {
    core.set_resize_edges_config(resize_edges, borderless);
    core.set_trackpad_momentum(
        defaults
            .trackpad_momentum
            .unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM),
    );
}

#[inline(never)]
fn finish_shared_host(typed: Box<dyn WindowApp>, p: SharedHostFinish) -> Host {
    let SharedFrameConfigCore {
        vsync,
        present_mode,
        retain_large_damage,
        ambient_period,
        unfocused_period,
        rest_after,
        on_frame_encoded,
        on_frame_presented,
        observability,
    } = p.frame;
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
    let _ = (ambient_period, unfocused_period);
    let on_created_erased: Option<Box<dyn FnOnce(WindowHandle)>> =
        p.on_created.map(|f| Box::new(f) as Box<dyn FnOnce(WindowHandle)>);
    let on_ready_erased: Option<crate::app::OnWindow> =
        p.on_ready.map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
    let hooks = crate::window::geometry::WindowHooks::new(on_created_erased, None, None, on_ready_erased);
    let defaults = p.defaults;
    let overlay_defaults = crate::overlay::OverlayDefaults {
        fonts: defaults.fonts,
        families: defaults.families,
        poll: None,
        app: crate::overlay::AppOverlayDefaults {
            font_smoothing: defaults.font_smoothing,
            wheel_glide: defaults.wheel_glide,
            wheel_curve: defaults.wheel_curve,
            wheel_line: defaults.wheel_line,
            trackpad_momentum: defaults.trackpad_momentum,
            in_window_popup_menus: defaults.in_window_popup_menus,
        },
        emoji_family: defaults.emoji_family,
        prewarm_effects: defaults.prewarm_effects,
        prewarm_shaders: defaults.prewarm_shaders.clone(),
        gpu_loss_latch: defaults.gpu_loss_latch.clone(),
    };
    let prewarm_shaders = p.prewarm_shaders.unwrap_or(defaults.prewarm_shaders);
    let geometry = SpecGeometry {
        title: Cow::Borrowed(""),
        size: p.size,
        min_size: p.min_size,
    };
    let prep = p.prep;
    Host::from_app(
        typed,
        HostInit {
            prepared: prep.prepared,
            shared: p.shared_core,
            overlay_defaults,
            chrome: p.chrome,
            titlebar: p.titlebar,
            options: p.options,
            logical_position: p.logical_position,
            initial_placement: p.initial_placement,
            centered: p.centered,
            macos_window: p.macos_window,
            windows_window: p.windows_window,
            linux_window: p.linux_window,
            exclude_from_capture: None,
            keep_awake: false,
            inhibit_shortcuts: p.inhibit_shortcuts,
            system_chrome: crate::SystemChrome::default(),
            color_scheme: p.color_scheme,
            window_backdrop: p.window_backdrop,
            resize_anchor: p.resize_anchor,
            aspect_ratio: p.aspect_ratio,
            frame_latency: None,
            rest_after,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            wide_color_depth: crate::WideColorDepth::Float16,
            vsync,
            present_mode,
            retain_large_damage,
            native_handle: prep.native_handle,
            hooks,
            on_frame_encoded,
            observability,
            on_frame_presented,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            ambient_period,
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            unfocused_period,
            geometry,
            args: p.args,
            keep_running: p.keep_running,
            dynamic: prep.dynamic,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            inspect_socket: prep.inspect_socket,
            release_gpu: false,
            release_gpu_minimized: None,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first: crate::CpuFirst::Auto,
            keyboard_dispatch: crate::KeyboardDispatch::Batched,
            pointer_dispatch: crate::PointerDispatch::Batched,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            resize_sync: crate::ResizeSync::Auto,
            gpu_loss_policy: defaults.gpu_loss_policy,
            gpu_loss_latch: defaults.gpu_loss_latch,
            prewarm_effects: defaults.prewarm_effects,
            prewarm_shaders,
            open_at_start: true,
            fit_height: p.fit_content_height,
            float_on_open: false,
            app_id: None,
            flash_wait: None,
            transient: p.transient,
            open_inactive: p.open_inactive,
            open_as: p.open_as,
            shortcuts: p.shortcuts,
            menus: p.menus,
            slot: prep.slot,
            initial_gpu: None,
            gpu_pool: prep.gpu_pool,
            wayland: prep.wayland,
            keeps_loop: false,
            incoming: IncomingListeners::default(),
        },
    )
}

#[doc(hidden)] pub fn take_shared_frame_config<S: 'static>(
    spec: &mut SharedWindowSpec<S>,
    defaults: &SharedWindowDefaults,
    window_key: &str,
) -> SharedFrameConfig<S> {
    let core = build_shared_frame_config_core(
        SharedFrameConfigInput {
            vsync: spec.vsync,
            present_mode: spec.present_mode,
            retain_large_damage: spec.retain_large_damage,
            ambient_period: spec.ambient_period,
            unfocused_period: spec.unfocused_period,
            rest_after: spec.rest_after,
            rest_after_override: spec.options.rest_after_override(),
            on_frame_encoded: spec.on_frame_encoded.take(),
            on_frame_presented: spec.on_frame_presented.take(),
            on_frame_stage: spec.on_frame_stage.take(),
            on_frame_observation: spec.on_frame_observation.take(),
        },
        defaults,
        window_key,
    );
    let on_frame_drawn = spec
        .on_frame_drawn
        .take()
        .map(|mut f| Box::new(move |rt: &crate::Runtime<S>| f(rt)) as crate::frame::encoded::OnFrameDrawn<S>);
    SharedFrameConfig {
        vsync: core.vsync,
        present_mode: core.present_mode,
        retain_large_damage: core.retain_large_damage,
        ambient_period: core.ambient_period,
        unfocused_period: core.unfocused_period,
        rest_after: core.rest_after,
        on_frame_drawn,
        on_frame_encoded: core.on_frame_encoded,
        on_frame_presented: core.on_frame_presented,
        observability: core.observability,
    }
}

impl Host {
    #[doc(hidden)] pub fn new_shared<S: 'static>(
        mut spec: SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
        args: Args,
        cx: crate::window::Start<'_>,
    ) -> Self {
        let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
        let extract_startup_token =
            !(cfg!(target_os = "macos") && spec.macos_window.launcher) && spec.options.visible;
        let prep = prepare_shared_host(&spec.key, handle, cx, extract_startup_token, spec.size, &args);
        let shared: Arc<Shared<S>> = Arc::default();
        shared.core.connect(prep.prepared.waker.clone());
        let shared_core = shared.core.clone();
        let shortcuts = ShortcutsGuard::attach(&shared, prep.prepared.waker.clone(), false, prep.wayland);
        let menus = crate::overlay::runtime_hooks::shell_presenters::native_menu_attach(&shared, false);
        let frame_cfg = take_shared_frame_config(&mut spec, &defaults, prep.native_handle.key());
        let frame = SharedFrameConfigCore {
            vsync: frame_cfg.vsync,
            present_mode: frame_cfg.present_mode,
            retain_large_damage: frame_cfg.retain_large_damage,
            ambient_period: frame_cfg.ambient_period,
            unfocused_period: frame_cfg.unfocused_period,
            rest_after: frame_cfg.rest_after,
            on_frame_encoded: frame_cfg.on_frame_encoded,
            on_frame_presented: frame_cfg.on_frame_presented,
            observability: frame_cfg.observability,
        };
        let mut shared_rt = {
            let _startup_stages = frame.observability.scope_stages(None);
            shared_runtime_for_spec(
                &spec,
                shared_state,
                prep.rt_size,
                prep.env,
                prep.prepared.waker.clone(),
                args.font_smoothing,
                args.font_smoothing.is_none(),
            )
        };
        configure_shared_runtime_core(&mut shared_rt.core, spec.resize_edges, spec.options.borderless, &defaults);
        let comp = spec.take_compositor();
        let turn_scope = shared_rt.take_turn_scope();
        let typed: Box<dyn WindowApp> = Box::new(TypedWindowApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: prep.prepared.waker.clone(),
            shared_defaults: Some(defaults.clone()),
            comp,
            on_frame_drawn: frame_cfg.on_frame_drawn,
            on_close_request: spec.on_close_request,
            on_quit_request: None,
            on_quit_key: None,
            on_open_failed: spec.on_open_failed,
            on_close: spec.on_close,
            on_rest: None,
            on_memory_warning: None,
            on_active_trim: spec.on_active_trim,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
            on_active_space: None,
            on_open_args: None,
            on_spotlight_open: None,
            on_share: None,
            on_services: Default::default(),
            on_window_event: spec.on_window_event,
            on_geometry: None,
            on_placement: spec.placement.on_placement,
            on_edr: spec.on_edr_headroom,
            turn_scope,
            turn_scope_key: None,
            keep_layout: None,
            kept_layout: None,
            remote_notifications: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        });
        finish_shared_host(
            typed,
            SharedHostFinish {
                prep,
                shared_core,
                defaults,
                frame,
                shortcuts,
                menus,
                args,
                size: spec.size,
                min_size: spec.min_size,
                options: spec.options,
                logical_position: spec.placement.logical_position,
                initial_placement: spec.placement.initial_placement,
                centered: spec.placement.centered,
                open_as: spec.open_as,
                macos_window: spec.macos_window,
                windows_window: spec.windows_window,
                linux_window: spec.linux_window,
                transient: spec.transient,
                chrome: spec.chrome,
                titlebar: spec.titlebar,
                color_scheme: spec.color_scheme,
                inhibit_shortcuts: spec.inhibit_shortcuts,
                window_backdrop: spec.window_backdrop,
                resize_anchor: spec.resize_anchor,
                aspect_ratio: spec.aspect_ratio,
                fit_content_height: spec.fit_content_height,
                open_inactive: spec.open_inactive,
                keep_running: spec.keep_running,
                prewarm_shaders: spec.prewarm_shaders,
                on_created: spec.on_created,
                on_ready: spec.on_ready,
            },
        )
    }
}
