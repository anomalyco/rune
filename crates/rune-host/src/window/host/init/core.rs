//! Non-generic preparation and assembly helpers shared by [`Host::new`] and
//! [`Host::new_shared`].

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use super::super::app::WindowApp;
use super::super::{Host, SpecGeometry, setup_waker};
use super::{HostInit, HostWaker};
use crate::app::shared_runtime::SharedWindowDefaults;
use crate::app::{Args, Chrome, OnDisplayClose, OnDisplays, OnWindow, SharedCore};
use crate::frame::stage::{HostObservability, WindowObservability};
use crate::overlay::{AppOverlayDefaults, OverlayDefaults, PendingOverlay};
use crate::render::Gpu;
use crate::runtime::api::CoreConfig;
use crate::runtime::{Env, RuntimeCore, Waker};
use crate::window::geometry::WindowHooks;
use crate::window::handle::WindowHandle;
use crate::window::shell_hooks::{IncomingListeners, ShortcutsGuard};
use crate::windows::WindowOptions;

/// Ordered so non-`Copy` fields drop `gpu_pool` -> `native_handle` -> `prepared`, matching the
/// reverse binding order of `HostWaker::prepare`'s tuple destructuring.
pub(in crate::window::host) struct PreparedHostBase {
    pub(in crate::window::host) gpu_pool: Rc<RefCell<Weak<Gpu>>>,
    pub(in crate::window::host) native_handle: WindowHandle,
    pub(in crate::window::host) prepared: HostWaker,
    pub(in crate::window::host) slot: usize,
    pub(in crate::window::host) wayland: bool,
    pub(in crate::window::host) dynamic: bool,
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test,
        feature = "test-hooks"
    ))]
    pub(in crate::window::host) inspect_socket: bool,
}

#[inline]
pub(in crate::window::host) fn should_extract_startup_token(
    launcher: bool,
    open: bool,
    visible: bool,
) -> bool {
    !(cfg!(target_os = "macos") && launcher) && open && visible
}

#[inline(never)]
pub(in crate::window::host) fn prepare_host_base(
    key: &str,
    handle: Option<WindowHandle>,
    overlays: &mut Vec<Box<dyn PendingOverlay>>,
    cx: crate::window::Start<'_>,
    standard_menus: bool,
    extract_startup_token: bool,
) -> PreparedHostBase {
    let dynamic = cx.dynamic;
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test,
        feature = "test-hooks"
    ))]
    let inspect_socket = cx.inspect_socket;
    let (prepared, native_handle, slot, gpu_pool, wayland) = HostWaker::prepare(
        key,
        handle,
        overlays,
        cx,
        standard_menus,
        extract_startup_token,
    );
    PreparedHostBase {
        gpu_pool,
        native_handle,
        prepared,
        slot,
        wayland,
        dynamic,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
            feature = "test-hooks"
        ))]
        inspect_socket,
    }
}

#[inline(never)]
pub(in crate::window::host) fn runtime_size_and_env(
    args: &Args,
    spec_size: (f32, f32),
) -> ((f32, f32), Env) {
    // The window reports the system appearance and scale when it opens.
    (
        args.size.unwrap_or(spec_size),
        Env::new(args.theme.as_deref() != Some("light"), 1.0),
    )
}

#[inline(never)]
pub(in crate::window::host) fn configure_runtime_core_common(
    core: &mut RuntimeCore,
    resize_edges: crate::ResizeEdges,
    borderless: bool,
    trackpad_momentum: Option<bool>,
) {
    core.set_resize_edges_config(resize_edges, borderless);
    core.apply_trackpad_momentum(trackpad_momentum, crate::runtime::NATIVE_TRACKPAD_MOMENTUM);
}

#[inline(never)]
pub(in crate::window::host) fn connect_shared_core(
    shared_core: &Arc<SharedCore>,
    waker: &Waker,
) -> Arc<SharedCore> {
    shared_core.connect(waker.clone());
    shared_core.clone()
}

#[inline(never)]
pub(in crate::window::host) fn app_overlay_defaults(
    defaults: &SharedWindowDefaults,
) -> AppOverlayDefaults {
    AppOverlayDefaults {
        font_smoothing: defaults.font_smoothing,
        wheel_glide: defaults.wheel_glide,
        wheel_curve: defaults.wheel_curve,
        wheel_line: defaults.wheel_line,
        trackpad_scroll_multiplier: defaults.trackpad_scroll_multiplier,
        trackpad_momentum: defaults.trackpad_momentum,
        in_window_popup_menus: defaults.in_window_popup_menus,
    }
}

pub(super) struct WindowPrepare<'a> {
    pub(super) key: &'a str,
    pub(super) handle: Option<WindowHandle>,
    pub(super) options: WindowOptions,
    pub(super) window_options: &'a mut WindowOptions,
    pub(super) macos_window: &'a mut crate::MacWindowOptions,
    pub(super) windows_window: &'a mut crate::WindowsWindowOptions,
    pub(super) linux_window: &'a mut crate::LinuxWindowOptions,
    pub(super) resize_edges: &'a mut crate::ResizeEdges,
    pub(super) transient: &'a mut crate::window::spec::TransientSpec,
    pub(super) rest_after: &'a mut std::time::Duration,
    pub(super) runtime_core: &'a mut CoreConfig,
    pub(super) overlays: &'a mut Vec<Box<dyn PendingOverlay>>,
    pub(super) argv: Option<Vec<String>>,
    pub(super) args: Args,
    pub(super) on_display_close: Option<OnDisplayClose>,
    pub(super) on_displays: Option<OnDisplays>,
    pub(super) on_created: Option<Box<dyn FnOnce(WindowHandle)>>,
    pub(super) on_window: Option<OnWindow>,
    pub(super) on_window_released: Option<OnWindow>,
    pub(super) on_ready: Option<OnWindow>,
    pub(super) standard_menus: bool,
    pub(super) open: bool,
}

/// Fields are ordered to match the reverse-declaration drop order of `Host::new` locals on unwind
/// (`hooks` -> `base` -> `restored_dev_state` -> `args` -> `options`).
pub(super) struct PreparedWindow {
    pub(super) hooks: WindowHooks,
    pub(super) base: PreparedHostBase,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) restored_dev_state: Option<Vec<u8>>,
    pub(super) args: Args,
    pub(super) options: WindowOptions,
    pub(super) interactive: bool,
}

pub(super) struct WindowHostConfig {
    pub(super) chrome: Chrome,
    pub(super) titlebar: Option<crate::Titlebar>,
    pub(super) logical_position: Option<(f64, f64)>,
    pub(super) initial_placement: Option<crate::WindowPlacement>,
    pub(super) offscreen_placement: crate::OffscreenPlacement,
    pub(super) full_screen_display: Option<crate::DisplayTarget>,
    pub(super) centered: bool,
    pub(super) macos_window: crate::MacWindowOptions,
    pub(super) windows_window: crate::WindowsWindowOptions,
    pub(super) linux_window: crate::LinuxWindowOptions,
    pub(super) exclude_from_capture: Option<bool>,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) system_chrome: crate::SystemChrome,
    pub(super) color_scheme: crate::ColorScheme,
    pub(super) window_backdrop: crate::WindowBackdrop,
    pub(super) resize_anchor: crate::ResizeAnchor,
    pub(super) aspect_ratio: Option<(f32, f32)>,
    pub(super) frame_latency: Option<u32>,
    pub(super) rest_after: std::time::Duration,
    pub(super) wide_color: bool,
    pub(super) wide_color_blend: crate::WideColorBlend,
    pub(super) wide_color_depth: crate::WideColorDepth,
    pub(super) vsync: bool,
    pub(super) present_mode: Option<rune_gpu::PresentMode>,
    pub(super) retain_large_damage: bool,
    pub(super) layer_cache_budget: Option<u64>,
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    ))]
    pub(super) ambient_period: Option<std::time::Duration>,
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    ))]
    pub(super) unfocused_period: Option<std::time::Duration>,
    pub(super) keep_running: bool,
    pub(super) release_gpu: bool,
    pub(super) release_gpu_minimized: Option<std::time::Duration>,
    pub(super) release_surface_hidden: Option<std::time::Duration>,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) keyboard_dispatch: crate::KeyboardDispatch,
    pub(super) pointer_dispatch: crate::PointerDispatch,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(super) resize_sync: crate::ResizeSync,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    pub(super) prewarm_effects: crate::PrewarmEffects,
    pub(super) prewarm_shaders: Vec<crate::ShaderSpec>,
    pub(super) open_at_start: bool,
    pub(super) fit_height: bool,
    pub(super) float_on_open: bool,
    pub(super) app_id: Option<String>,
    pub(super) flash_wait: Option<std::time::Duration>,
    pub(super) transient: crate::window::spec::TransientSpec,
    pub(super) open_inactive: bool,
    pub(super) open_as: crate::windows::OpenAs,
    pub(super) resize_edges: crate::ResizeEdges,
    pub(super) initial_gpu: Option<Gpu>,
}

pub(super) struct WindowHostFinish {
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) overlay_defaults: OverlayDefaults,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) observability: HostObservability,
    pub(super) on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    pub(super) geometry: SpecGeometry,
    pub(super) shortcuts: ShortcutsGuard,
    pub(super) menus: crate::overlay::runtime_hooks::shell_presenters::MenuGuard,
    pub(super) keeps_loop: bool,
    pub(super) incoming: IncomingListeners,
}

#[inline(never)]
pub(super) fn prepare_window(
    mut input: WindowPrepare<'_>,
    cx: crate::window::Start<'_>,
) -> PreparedWindow {
    if let Some(after) = input.options.apply_pending_extra(
        input.macos_window,
        input.windows_window,
        input.linux_window,
        input.resize_edges,
        input.transient,
    ) {
        *input.rest_after = after;
    }
    input.window_options.copy_runtime_overrides(&input.options);
    let args = input
        .argv
        .map_or(input.args, crate::app::tooling_hooks::parse_from);
    if let Some(hook) = input.on_display_close {
        cx.on_display_close.push(hook);
    }
    if let Some(hook) = input.on_displays {
        cx.on_displays.push(hook);
    }
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    let restored_dev_state = cx.dev_states.remove(input.key);
    if let Some(mode) = args.font_smoothing {
        input.runtime_core.font_smoothing = mode;
        for overlay in input.overlays.iter_mut() {
            overlay.inherit_font_smoothing(mode);
        }
        input.runtime_core.respect_user_font_smoothing = false;
    }
    let extract_startup_token = should_extract_startup_token(
        input.macos_window.launcher,
        input.open,
        input.options.visible,
    );
    let base = prepare_host_base(
        input.key,
        input.handle,
        input.overlays,
        cx,
        input.standard_menus,
        extract_startup_token,
    );
    let hooks = WindowHooks::new(
        input.on_created,
        input.on_window,
        input.on_window_released,
        input.on_ready,
    );
    let interactive = args.script.is_none()
        && args.window_script.is_none()
        && args.trace.is_none()
        && args.frames.is_none();
    PreparedWindow {
        hooks,
        base,
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        restored_dev_state,
        args,
        options: input.options,
        interactive,
    }
}

#[inline(never)]
pub(super) fn prepare_observability(
    observability: WindowObservability,
    native_handle: &WindowHandle,
) -> HostObservability {
    crate::frame::stage::new_host_observability(observability, Some(native_handle.key()))
}

#[inline(never)]
pub(super) fn overlay_defaults_from_shared(
    defaults: &SharedWindowDefaults,
    poll: Option<Arc<dyn std::any::Any + Send + Sync>>,
    gpu_loss_latch: Option<&Arc<crate::render::loss_latch::GpuLossLatch>>,
) -> OverlayDefaults {
    OverlayDefaults {
        fonts: defaults.fonts,
        families: defaults.families,
        poll,
        app: app_overlay_defaults(defaults),
        emoji_family: defaults.emoji_family.clone(),
        prewarm_effects: defaults.prewarm_effects,
        prewarm_shaders: defaults.prewarm_shaders.clone(),
        gpu_loss_latch: gpu_loss_latch.cloned(),
    }
}

#[inline(never)]
pub(super) fn runtime_boot_inputs(
    args: &Args,
    spec_size: (f32, f32),
    shared_core: &Arc<SharedCore>,
) -> ((f32, f32), Env, Waker) {
    let (size, env) = runtime_size_and_env(args, spec_size);
    (size, env, setup_waker(shared_core))
}

#[inline(never)]
pub(super) fn run_boot_runtime_scoped(
    waker: &Waker,
    interactive: bool,
    build: &mut dyn FnMut(),
) {
    if interactive {
        rune_text::fonts::face_weights::with_boot_async_system_fallbacks(waker.clone(), build);
        return;
    }
    build();
}

#[inline(never)]
pub(super) fn configure_window_runtime(
    core: &mut RuntimeCore,
    key: &str,
    wide_color_depth: crate::WideColorDepth,
    resize_edges: crate::ResizeEdges,
    borderless: bool,
    trackpad_momentum: Option<bool>,
) {
    core.set_window_key(Some(key));
    core.set_wide_color_depth(wide_color_depth);
    configure_runtime_core_common(core, resize_edges, borderless, trackpad_momentum);
}

#[inline]
pub(super) fn take_playground_stage(args: &mut Args) -> Option<(f32, f32)> {
    if args.playground.is_some() {
        return args.stage.take();
    }
    None
}

#[inline(never)]
pub(super) fn connect_window_runtime(
    core: &mut RuntimeCore,
    args: &mut Args,
    stage_window: Option<(f32, f32)>,
    layout_seed: Option<&crate::LayoutSeed>,
    shared_core: &Arc<SharedCore>,
    waker: &Waker,
) -> Arc<SharedCore> {
    if let Some(window) = stage_window {
        args.size = Some(window);
        core.set_viewport(window, 1.0);
    }
    if let Some(seed) = layout_seed {
        core.offer_layout_seed(seed.clone());
    }
    connect_shared_core(shared_core, waker)
}

#[inline(never)]
pub(super) fn finish_window_host(
    typed: Box<dyn WindowApp>,
    prep: PreparedWindow,
    cfg: WindowHostConfig,
    finish: WindowHostFinish,
) -> Host {
    Host::from_app(
        typed,
        HostInit {
            prepared: prep.base.prepared,
            shared: finish.shared_core,
            overlay_defaults: finish.overlay_defaults,
            chrome: cfg.chrome,
            titlebar: cfg.titlebar,
            options: prep.options,
            logical_position: cfg.logical_position,
            initial_placement: cfg.initial_placement,
            offscreen_placement: cfg.offscreen_placement,
            full_screen_display: cfg.full_screen_display,
            centered: cfg.centered,
            macos_window: cfg.macos_window,
            windows_window: cfg.windows_window,
            linux_window: cfg.linux_window,
            exclude_from_capture: cfg.exclude_from_capture,
            keep_awake: cfg.keep_awake,
            inhibit_shortcuts: cfg.inhibit_shortcuts,
            system_chrome: cfg.system_chrome,
            color_scheme: cfg.color_scheme,
            window_backdrop: cfg.window_backdrop,
            resize_anchor: cfg.resize_anchor,
            aspect_ratio: cfg.aspect_ratio,
            frame_latency: cfg.frame_latency,
            rest_after: cfg.rest_after,
            wide_color: cfg.wide_color,
            wide_color_blend: cfg.wide_color_blend,
            wide_color_depth: cfg.wide_color_depth,
            vsync: cfg.vsync,
            present_mode: cfg.present_mode,
            retain_large_damage: cfg.retain_large_damage,
            layer_cache_budget: cfg.layer_cache_budget,
            native_handle: prep.base.native_handle,
            hooks: prep.hooks,
            on_frame_encoded: finish.on_frame_encoded,
            observability: finish.observability,
            on_frame_presented: finish.on_frame_presented,
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            ))]
            ambient_period: cfg.ambient_period,
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            ))]
            unfocused_period: cfg.unfocused_period,
            geometry: finish.geometry,
            args: prep.args,
            keep_running: cfg.keep_running,
            dynamic: prep.base.dynamic,
            #[cfg(any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "json"),
                test,
                feature = "test-hooks"
            ))]
            inspect_socket: prep.base.inspect_socket,
            release_gpu: cfg.release_gpu,
            release_gpu_minimized: cfg.release_gpu_minimized,
            release_surface_hidden: cfg.release_surface_hidden,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            cpu_first: cfg.cpu_first,
            keyboard_dispatch: cfg.keyboard_dispatch,
            pointer_dispatch: cfg.pointer_dispatch,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            resize_sync: cfg.resize_sync,
            gpu_loss_policy: cfg.gpu_loss_policy,
            gpu_loss_latch: cfg.gpu_loss_latch,
            prewarm_effects: cfg.prewarm_effects,
            prewarm_shaders: cfg.prewarm_shaders,
            open_at_start: cfg.open_at_start,
            fit_height: cfg.fit_height,
            float_on_open: cfg.float_on_open,
            app_id: cfg.app_id,
            flash_wait: cfg.flash_wait,
            transient: cfg.transient,
            open_inactive: cfg.open_inactive,
            open_as: cfg.open_as,
            shortcuts: finish.shortcuts,
            menus: finish.menus,
            slot: prep.base.slot,
            initial_gpu: cfg.initial_gpu.map(Arc::new),
            gpu_pool: prep.base.gpu_pool,
            wayland: prep.base.wayland,
            keeps_loop: finish.keeps_loop,
            incoming: finish.incoming,
        },
    )
}
