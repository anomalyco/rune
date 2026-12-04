//! Headless [`HostedWindow`] construction for secondary windows sharing an app's `S`.

use std::rc::Rc;
use std::sync::Arc;

use crate::app::Shared;
use crate::runtime::{Env, HostRuntime, SharedState, shared_runtime_for_spec};
use crate::tooling::Args;
use crate::tooling::virtual_desktop::resolved_size;
use crate::{SharedWindowSpec, WindowHandle};

use super::HeadlessWake;
use super::app::{HeadlessApp, TypedHeadlessApp};
use super::windows::{HostedWindow, HostedWindowParts};

impl HostedWindow {
    #[allow(clippy::too_many_arguments)]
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
        let size = resolved_size(args.size, spec.options.physical_size, scale, spec.size, selected);
        let transparent = spec.options.transparent;
        let on_top = spec.options.always_on_top;
        let defaults = shared_state.defaults();
        let shared: Arc<Shared<S>> = Arc::default();
        shared.core.connect(wake.waker());
        let shortcuts = crate::shortcuts::Guard::attach(&shared, wake.waker(), true, false);
        let menus = crate::native_menu::MenuGuard::attach(&shared, true);
        let on_frame_stage = spec
            .on_frame_stage
            .take()
            .map(|mut f| Box::new(move |e: &crate::FrameStageEvent| f(e)) as crate::frame::stage::OnFrameStage);
        let on_frame_encoded = spec
            .on_frame_encoded
            .take()
            .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
        let observability = crate::frame::stage::HostObservability::new(
            crate::frame::stage::WindowObservability {
                on_frame_stage,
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
        let on_ready = spec
            .on_ready
            .filter(|_| args.realtime)
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let typed: Box<dyn HeadlessApp> = Box::new(TypedHeadlessApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: wake.waker(),
            shared_defaults: Some(defaults),
            comp: None,
            on_close_request: spec.on_close_request,
            on_quit_request: None,
            on_close: spec.on_close,
            on_quit: None,
            on_reopen: None,
            on_power: None,
            on_open_url: None,
            on_open_files: None,
            settle_ready: None,
        });

        let visible = spec.options.visible;
        let borderless = spec.options.borderless;
        let keep_running = spec.keep_running;
        let spec_min = spec.min_size;
        HostedWindow::finish(HostedWindowParts {
            key: spec.key,
            app: typed,
            handle: Some(handle),
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            chrome: spec.chrome,
            titlebar: spec.titlebar,
            borderless,
            transparent,
            fit_height: spec.fit_content_height,
            color_scheme: spec.color_scheme,
            resize_anchor: spec.resize_anchor,
            scroll_bars: args.scroll_bars,
            key_warnings: args.tree.is_some(),
            app_options: spec.options,
            on_top,
            initial_gpu: None,
            on_ready,
            on_frame_encoded,
            observability,
            keep_running,
            size,
            spec_min,
            visible,
            scale,
        })
    }
}
