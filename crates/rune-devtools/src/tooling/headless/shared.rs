//! Headless [`HostedWindow`](super::windows::HostedWindow) construction for secondary windows
//! sharing an app's `S`.

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks",
))]
#[cfg_attr(
    not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
    allow(dead_code)
)]
impl super::windows::HostedWindow {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn from_erased_shared(
        source: Box<dyn crate::window::tooling_hooks::HostedSharedSource>,
        args: &crate::app::Args,
        selected: bool,
        scale: f32,
        dark: bool,
        wake: super::HeadlessWake,
    ) -> Self {
        let spec_size = source.spec_size();
        let physical_size = source.physical_size();
        let size = if selected {
            args.size
                .or_else(|| physical_size.map(|(w, h)| (w as f32 / scale, h as f32 / scale)))
                .unwrap_or(spec_size)
        } else {
            physical_size
                .map(|(w, h)| (w as f32 / scale, h as f32 / scale))
                .unwrap_or(spec_size)
        };
        if selected {
            rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
        }
        let built = source.build(
            crate::window::tooling_hooks::HostedBuildRequest {
                scene: None,
                size,
                scale,
                dark,
                font_smoothing: args.font_smoothing,
                waker: wake.waker(),
                connect_shared: true,
                attach_guards: true,
                keep_on_ready: args.realtime || args.headless_inspect_socket(),
                sync_window_options: false,
                scope_observability: true,
                take_observation_slot: false,
                playground: None,
                variant: None,
            },
            &mut |_| {},
        );
        let transparent = built.options.transparent;
        let on_top = built.options.always_on_top;
        let limits = (
            built
                .options
                .min_size
                .or(built.min_size)
                .unwrap_or((0.0, 0.0)),
            built.options.max_size,
        );
        let mut typed: Box<dyn super::app::HeadlessApp> =
            Box::new(super::app::ErasedHostedApp(built.app));
        let has_comp = typed.has_compositor();
        typed.rt_mut().track_marks = has_comp;
        typed
            .rt_mut()
            .headless_chrome(built.chrome, built.titlebar, built.options.borderless);
        typed.rt_mut().transparent = transparent;
        typed.rt_mut().host.set_fit_height(built.fit_height);
        typed.rt_mut().host.set_resize_anchor(built.resize_anchor);
        if let Some(bars) = args.scroll_bars {
            typed.rt_mut().set_system_scroll_bars(bars);
        }
        args.apply_accessibility_preferences(typed.rt_mut());
        if built.fit_height {
            let height = crate::window::frame::clamp_size(
                (size.0, typed.content_height()),
                limits.0,
                limits.1,
            )
            .1;
            typed.rt_mut().set_viewport((size.0, height), scale);
        }
        if args.tree.is_some() {
            typed.rt_mut().enable_key_warnings();
        }
        let visible = built.options.visible;
        typed.set_live_visible(visible);
        built.shared_core.set_visible(visible);
        let resize_from = typed.rt().window_viewport();
        let life = if visible {
            crate::window::Life::Shown {
                sight: crate::window::Sight::Seen,
            }
        } else {
            crate::window::Life::Unopened
        };
        Self {
            key: built.key,
            app: typed,
            handle: built.handle,
            shared_core: built.shared_core,
            shortcuts_core: built.shortcuts_core,
            shortcuts: built
                .shortcuts
                .expect("shared hosted window attaches shortcuts guard"),
            menus: built
                .menus
                .expect("shared hosted window attaches menu guard"),
            transparent,
            cpu_first: crate::CpuFirst::Auto,
            resize_anchor: built.resize_anchor,
            app_options: built.options,
            keep_running: built.keep_running,
            on_top,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            overlay_defaults: None,
            initial_gpu: None,
            frame_sink: None,
            gpu_frame_sink: None,
            on_ready: built.on_ready,
            on_frame_encoded: built.on_frame_encoded,
            observability: built
                .observability
                .expect("shared hosted window builds observability"),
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
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")
            ))]
            inspect: Default::default(),
        }
    }
}
