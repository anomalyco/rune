//! Virtual desktop (`--desktop`) window construction for secondary windows sharing `S`.

use std::rc::Rc;
use std::sync::Arc;

use crate::app::Shared;
use crate::app::shared_runtime::{SharedWindowDefaults, shared_runtime_for_spec};
use crate::runtime::{Env, HostRuntime, SharedState};
use crate::tooling::Args;
use crate::{SharedWindowSpec, WindowHandle};

use super::window::{TypedDesktopApp, Window, WindowInit};

impl Window {
    pub(crate) fn new_shared<S: 'static>(
        mut spec: SharedWindowSpec<S>,
        shared_state: Rc<SharedState<S>>,
        handle: WindowHandle,
        args: &Args,
        selected: bool,
        scale: f32,
    ) -> Self {
        let size = spec.size;
        let min_size = spec.min_size;
        let dark = args.theme.as_deref() != Some("light");
        let defaults = shared_state.defaults_clone::<SharedWindowDefaults>();
        let shared: Arc<Shared<S>> = Arc::default();
        let shortcuts = crate::shortcuts::Guard::attach(&shared, Arc::new(|| {}), true, false);
        let menus = crate::native_menu::MenuGuard::attach(&shared, true);
        let mut shared_rt = shared_runtime_for_spec(
            &spec,
            shared_state,
            size,
            Env::new(dark, scale),
            Arc::new(|| {}),
            args.font_smoothing,
            false,
        );
        args.apply_accessibility_preferences(shared_rt.core_mut());
        let (shared_core, shortcuts_core) = (shared.core.clone(), shared.shortcuts.core.clone());
        let comp = spec.take_compositor();
        let on_ready = spec
            .on_ready
            .filter(|_| args.realtime)
            .map(|mut f| Box::new(move |h: &WindowHandle| f(h)) as crate::app::OnWindow);
        let on_frame_encoded = spec
            .on_frame_encoded
            .map(|mut f| Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded);
        let on_frame_observation = spec.on_frame_observation.map(|(gate, mut f)| {
            crate::frame::stage::ObservationSlot::new(crate::frame::stage::ObservationRegistration {
                gate,
                hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
            })
        });
        let typed = Box::new(TypedDesktopApp {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_defaults: Some(defaults),
            comp,
            on_close_request: spec.on_close_request,
            on_quit_request: None,
            on_close: spec.on_close,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
        });
        Self::from_app(
            typed,
            WindowInit {
                key: spec.key,
                shared_core,
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] overlay_defaults: None,
                shortcuts_core,
                shortcuts,
                menus,
                handle: Some(handle),
                options: spec.options,
                native: spec.macos_window,
                chrome: spec.chrome,
                titlebar: spec.titlebar,
                fit_height: spec.fit_content_height,
                centered: spec.placement.centered,
                color_scheme: spec.color_scheme,
                resize_anchor: spec.resize_anchor,
                aspect_ratio: spec.aspect_ratio,
                keep_awake: false,
                inhibit_shortcuts: spec.inhibit_shortcuts,
                min_size,
                initial_gpu: None,
                frame_sink: None,
                on_ready,
                on_frame_encoded,
                on_frame_observation,
                fps: args.fps.max(1.0),
                scroll_bars: args.scroll_bars,
                key_warnings: selected && args.tree.is_some(),
                open: true,
                keep_running: spec.keep_running,
                main: false,
                size,
            },
        )
    }
}
