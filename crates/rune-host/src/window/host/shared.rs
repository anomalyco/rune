//! Native window host construction for secondary windows sharing an app's `S`.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use super::app::TypedWindowApp;
use super::{Host, HostInit, HostWaker, SpecGeometry};
use crate::SharedWindowSpec;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::app::{Args, Shared};
use crate::runtime::{Env, SharedState};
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

#[doc(hidden)] pub fn take_shared_frame_config<S: 'static>(
    spec: &mut SharedWindowSpec<S>,
    defaults: &SharedWindowDefaults,
    window_key: &str,
) -> SharedFrameConfig<S> {
    let (vsync, present_mode) = match (spec.present_mode, spec.vsync) {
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
    let retain_large_damage = spec.retain_large_damage.unwrap_or(defaults.retain_large_damage);
    let ambient_period = spec.ambient_period.unwrap_or(defaults.ambient_period);
    let unfocused_period = spec.unfocused_period.unwrap_or(defaults.unfocused_period);
    let rest_after = spec
        .options
        .rest_after_override()
        .or(spec.rest_after)
        .unwrap_or(defaults.rest_after);
    let on_frame_drawn = spec
        .on_frame_drawn
        .take()
        .map(|mut f| Box::new(move |rt: &crate::Runtime<S>| f(rt)) as crate::frame::encoded::OnFrameDrawn<S>);
    let on_frame_encoded = spec
        .on_frame_encoded
        .take()
        .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
    let on_frame_presented = spec
        .on_frame_presented
        .take()
        .map(|mut f| Box::new(move |p: &crate::FramePresented| f(p)) as crate::frame::presented::OnFramePresented);
    let on_frame_stage = spec.on_frame_stage.take().map(|(gate, mut f)| {
        crate::frame::stage::StageRegistration {
            gate,
            hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
        }
    });
    let on_frame_observation = spec.on_frame_observation.take().map(|(gate, mut f)| {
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
    SharedFrameConfig {
        vsync,
        present_mode,
        retain_large_damage,
        ambient_period,
        unfocused_period,
        rest_after,
        on_frame_drawn,
        on_frame_encoded,
        on_frame_presented,
        observability,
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
        let mut empty_overlays = Vec::new();
        let dynamic = cx.dynamic;
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let inspect_socket = cx.inspect_socket;
        let (prepared, native_handle, slot, gpu_pool, wayland) = HostWaker::prepare(
            &spec.key,
            Some(handle),
            &mut empty_overlays,
            cx,
            false,
            !(cfg!(target_os = "macos") && spec.macos_window.launcher) && spec.options.visible,
        );
        let shared: Arc<Shared<S>> = Arc::default();
        shared.core.connect(prepared.waker.clone());
        let shared_core = shared.core.clone();
        let shortcuts = ShortcutsGuard::attach(&shared, prepared.waker.clone(), false, wayland);
        let menus = crate::overlay::runtime_hooks::shell_presenters::native_menu_attach(&shared, false);

        let SharedFrameConfig {
            vsync,
            present_mode,
            retain_large_damage,
            ambient_period,
            unfocused_period,
            rest_after,
            on_frame_drawn,
            on_frame_encoded,
            on_frame_presented,
            observability,
        } = take_shared_frame_config(&mut spec, &defaults, native_handle.key());
        #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let _ = (ambient_period, unfocused_period);

        let rt_size = args.size.unwrap_or(spec.size);
        let env = Env::new(args.theme.as_deref() != Some("light"), 1.0);
        let mut shared_rt = {
            let _startup_stages = observability.scope_stages(None);
            shared_runtime_for_spec(
                &spec,
                shared_state,
                rt_size,
                env,
                prepared.waker.clone(),
                args.font_smoothing,
                args.font_smoothing.is_none(),
            )
        };
        shared_rt.core.set_resize_edges_config(spec.resize_edges, spec.options.borderless);
        shared_rt.core.set_trackpad_momentum(defaults.trackpad_momentum.unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM));

        let comp = spec.take_compositor();
        let SharedWindowSpec {
            size,
            min_size,
            on_window_event,
            on_close_request,
            on_open_failed,
            on_close,
            on_active_trim,
            options,
            placement,
            on_edr_headroom,
            open_as,
            macos_window,
            windows_window,
            linux_window,
            transient,
            chrome,
            titlebar,
            color_scheme,
            inhibit_shortcuts,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            fit_content_height,
            open_inactive,
            keep_running,
            prewarm_shaders,
            on_created,
            on_ready,
            ..
        } = spec;

        let crate::window::placement::AppPlacement {
            on_placement,
            logical_position,
            initial_placement,
            centered,
        } = placement;

        let on_created_erased: Option<Box<dyn FnOnce(WindowHandle)>> =
            on_created.map(|f| Box::new(f) as Box<dyn FnOnce(WindowHandle)>);
        let on_ready_erased: Option<crate::app::OnWindow> =
            on_ready.map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let hooks = crate::window::geometry::WindowHooks::new(on_created_erased, None, None, on_ready_erased);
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
            emoji_family: defaults.emoji_family.clone(),
            prewarm_effects: defaults.prewarm_effects,
            prewarm_shaders: defaults.prewarm_shaders.clone(),
            gpu_loss_latch: defaults.gpu_loss_latch.clone(),
        };
        let prewarm_shaders = prewarm_shaders.unwrap_or_else(|| defaults.prewarm_shaders.clone());
        let geometry = SpecGeometry {
            title: Cow::Borrowed(""),
            size,
            min_size,
        };
        let turn_scope = shared_rt.take_turn_scope();
        let typed = Box::new(TypedWindowApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: prepared.waker.clone(),
            shared_defaults: Some(defaults.clone()),
            comp,
            on_frame_drawn,
            on_close_request,
            on_quit_request: None,
            on_quit_key: None,
            on_open_failed,
            on_close,
            on_rest: None,
            on_memory_warning: None,
            on_active_trim,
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
            on_window_event,
            on_geometry: None,
            on_placement,
            on_edr: on_edr_headroom,
            turn_scope,
            turn_scope_key: None,
            keep_layout: None,
            kept_layout: None,
            remote_notifications: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        });
        Self::from_app(
            typed,
            HostInit {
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
                exclude_from_capture: None,
                keep_awake: false,
                inhibit_shortcuts,
                system_chrome: crate::SystemChrome::default(),
                color_scheme,
                window_backdrop,
                resize_anchor,
                aspect_ratio,
                frame_latency: None,
                rest_after,
                wide_color: false,
                wide_color_blend: crate::WideColorBlend::Linear,
                wide_color_depth: crate::WideColorDepth::Float16,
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
                fit_height: fit_content_height,
                float_on_open: false,
                app_id: None,
                flash_wait: None,
                transient,
                open_inactive,
                open_as,
                shortcuts,
                menus,
                slot,
                initial_gpu: None,
                gpu_pool,
                wayland,
                keeps_loop: false,
                incoming: IncomingListeners::default(),
            },
        )
    }
}
