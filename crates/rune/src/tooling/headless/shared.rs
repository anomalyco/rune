//! Headless [`HostedWindow`] construction for secondary windows sharing an app's `S`.

use std::rc::Rc;
use std::sync::Arc;

use crate::app::Shared;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::runtime::{Env, SharedState};
use crate::tooling::Args;
use crate::window::{Life, Sight};
use crate::{SharedWindowSpec, WindowHandle};

use super::HeadlessWake;
use super::app::{HeadlessApp, TypedHeadlessApp};
use super::windows::HostedWindow;

impl HostedWindow {
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    pub(crate) fn from_shared_spec<S: 'static>(
        mut spec: SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
        args: &Args,
        selected: bool,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Self {
        let size = if selected {
            args.size
                .or_else(|| spec.options.physical_size.map(|(w, h)| (w as f32 / scale, h as f32 / scale)))
                .unwrap_or(spec.size)
        } else {
            spec.options
                .physical_size
                .map(|(w, h)| (w as f32 / scale, h as f32 / scale))
                .unwrap_or(spec.size)
        };
        let transparent = spec.options.transparent;
        let on_top = spec.options.always_on_top;
        let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
        let shared: Arc<Shared<S>> = Arc::default();
        shared.core.connect(wake.waker());
        let shortcuts = crate::shortcuts::Guard::attach(&shared, wake.waker(), true, false);
        let menus = crate::native_menu::MenuGuard::attach(&shared, true);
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
        let on_frame_encoded = spec
            .on_frame_encoded
            .take()
            .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
        let observability = crate::frame::stage::new_host_observability(
            crate::frame::stage::WindowObservability {
                on_frame_stage,
                on_frame_observation,
                ..Default::default()
            },
            Some(&spec.key),
        );
        let shared_rt = {
            let _startup = observability.scope_stages(None);
            shared_runtime_for_spec(
                &spec,
                shared_state,
                size,
                Env::new(dark, scale),
                wake.waker(),
                args.font_smoothing,
                false,
            )
        };
        let shared_core = shared.core.clone();
        let shortcuts_core = shared.shortcuts.core.clone();
        let limits = (spec.options.min_size.or(spec.min_size).unwrap_or((0.0, 0.0)), spec.options.max_size);
        let comp = spec.take_compositor();
        let on_ready = spec
            .on_ready
            .filter(|_| args.realtime || args.headless_inspect_socket())
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let mut typed: Box<dyn HeadlessApp> = Box::new(TypedHeadlessApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: wake.waker(),
            shared_defaults: Some(defaults),
            comp,
            on_close_request: spec.on_close_request,
            on_quit_request: None,
            on_close: spec.on_close,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
            on_open_url: None,
            on_open_files: None,
            on_share: None,
            on_services: Default::default(),
            settle_ready: None,
        });
        let has_comp = typed.has_compositor();
        typed.rt_mut().track_marks = has_comp;
        typed.rt_mut().headless_chrome(spec.chrome, spec.titlebar, spec.options.borderless);
        typed.rt_mut().transparent = transparent;
        typed.rt_mut().host.set_fit_height(spec.fit_content_height);
        typed.rt_mut().host.set_resize_anchor(spec.resize_anchor);
        if let Some(bars) = args.scroll_bars {
            typed.rt_mut().set_system_scroll_bars(bars);
        }
        args.apply_accessibility_preferences(typed.rt_mut());
        if spec.fit_content_height {
            let height = crate::window::frame::clamp_size((size.0, typed.content_height()), limits.0, limits.1).1;
            typed.rt_mut().set_viewport((size.0, height), scale);
        }
        if args.tree.is_some() {
            typed.rt_mut().enable_key_warnings();
        }
        let visible = spec.options.visible;
        typed.set_live_visible(visible);
        shared_core.set_visible(visible);
        let resize_from = typed.rt().window_viewport();
        let life = if visible { Life::Shown { sight: Sight::Seen } } else { Life::Unopened };
        HostedWindow {
            key: spec.key,
            app: typed,
            handle: Some(handle),
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            transparent,
            cpu_first: crate::CpuFirst::Auto,
            resize_anchor: spec.resize_anchor,
            app_options: spec.options,
            keep_running: spec.keep_running,
            on_top,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] overlay_defaults: None,
            initial_gpu: None,
            frame_sink: None,
            gpu_frame_sink: None,
            on_ready,
            on_frame_encoded,
            observability,
            life,
            size,
            limits,
            frame_anim: None,
            idle: true,
            early_place: None,
            placed: None,
            resize_from,
            opened_on_frame: None,
            last_down: (0.0, 0.0),
            drag_target: None,
            quit_hook_ran: false,
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
            inspect: Default::default(),
        }
    }
}
