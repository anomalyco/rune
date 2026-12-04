//! Native window host construction for secondary windows sharing an app's `S`.

use std::rc::Rc;
use std::sync::Arc;

use super::app::TypedWindowApp;
use super::create::setup::{HostFrameParts, HostGpu, HostLook, HostPlacement, HostRun};
use super::{Host, HostInit, HostWaker, SpecGeometry};
use crate::SharedWindowSpec;
use crate::app::Shared;
use crate::runtime::{Env, HostRuntime, SharedState, SharedWindowDefaults, shared_runtime_for_spec};
use crate::tooling::Args;
use crate::window::WindowHandle;

pub(super) struct SharedFrameConfig<S: 'static> {
    pub(super) vsync: bool,
    pub(super) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) on_frame_presented: Option<crate::frame::presented::OnFramePresented>,
    pub(super) observability: crate::frame::stage::HostObservability,
}

pub(super) fn take_shared_frame_config<S: 'static>(
    spec: &mut SharedWindowSpec<S>,
    defaults: &SharedWindowDefaults,
    window_key: &str,
) -> SharedFrameConfig<S> {
    let vsync = spec.vsync.unwrap_or(defaults.vsync);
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
    let on_frame_stage = spec
        .on_frame_stage
        .take()
        .map(|mut f| Box::new(move |e: &crate::FrameStageEvent| f(e)) as crate::frame::stage::OnFrameStage);
    let observability = crate::frame::stage::HostObservability::new(
        crate::frame::stage::WindowObservability {
            on_frame_stage,
            ..Default::default()
        },
        Some(window_key),
    );
    SharedFrameConfig {
        vsync,
        on_frame_drawn,
        on_frame_encoded,
        on_frame_presented,
        observability,
    }
}

impl Host {
    pub(in crate::window) fn new_shared<S: 'static>(
        mut spec: SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
        args: Args,
        cx: crate::window::Start<'_>,
    ) -> Self {
        let defaults = shared_state.defaults();
        let mut empty_overlays = Vec::new();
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
        let shortcuts = crate::shortcuts::Guard::attach(&shared, prepared.waker.clone(), false, wayland);
        let menus = crate::native_menu::MenuGuard::attach(&shared, false);

        let SharedFrameConfig {
            vsync,
            on_frame_drawn,
            on_frame_encoded,
            on_frame_presented,
            observability,
        } = take_shared_frame_config(&mut spec, &defaults, native_handle.key());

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

        let SharedWindowSpec {
            size,
            min_size,
            on_close_request,
            on_close,
            options,
            placement,
            open_as,
            macos_window,
            windows_window,
            transient,
            chrome,
            titlebar,
            color_scheme,
            window_backdrop,
            resize_anchor,
            aspect_ratio,
            fit_content_height,
            open_inactive,
            keep_running,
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
        let geometry = SpecGeometry {
            title: "",
            size,
            min_size,
        };
        let turn_scope = shared_rt.take_turn_scope();
        let typed = Box::new(TypedWindowApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: prepared.waker.clone(),
            shared_defaults: Some(defaults.clone()),
            comp: None,
            on_frame_drawn,
            on_close_request,
            on_quit_request: None,
            on_close,
            on_rest: None,
            on_quit: None,
            on_reopen: None,
            on_power: None,
            on_open_args: None,
            on_spotlight_open: None,
            on_geometry: None,
            on_placement,
            turn_scope,
            turn_scope_key: None,
            keep_layout: None,
            kept_layout: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        });
        Self::setup(
            typed,
            HostInit {
                prepared,
                shared: shared_core,
                options,
                defaults,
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
                run: HostRun { keep_running, fit_height: fit_content_height, keep_awake: false },
                gpu: HostGpu { gpu_pool, wayland },
                shortcuts,
                menus,
                slot,
            },
        )
    }
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
