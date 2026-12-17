//! Virtual desktop (`--desktop`) window construction for secondary windows sharing `S`.

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks",
))]
impl super::window::Window {
    #[doc(hidden)] pub fn from_erased_shared(
        source: Box<dyn crate::window::tooling_hooks::HostedSharedSource>,
        args: &crate::app::Args,
        selected: bool,
        scale: f32,
    ) -> Self {
        let size = source.spec_size();
        let dark = args.theme.as_deref() != Some("light");
        let built = source.build(
            crate::window::tooling_hooks::HostedBuildRequest {
                scene: None,
                size,
                scale,
                dark,
                font_smoothing: args.font_smoothing,
                waker: std::sync::Arc::new(|| {}),
                connect_shared: false,
                attach_guards: true,
                keep_on_ready: args.realtime,
                sync_window_options: false,
                scope_observability: false,
                take_observation_slot: true,
                playground: None,
                variant: None,
            },
            &mut |core| args.apply_accessibility_preferences(core),
        );
        Self::from_app(
            Box::new(super::window::ErasedDesktopApp(built.app)),
            super::window::WindowInit {
                key: built.key,
                shared_core: built.shared_core,
                #[cfg(not(any(
                    target_arch = "wasm32",
                    target_os = "ios",
                    target_os = "android"
                )))]
                overlay_defaults: None,
                shortcuts_core: built.shortcuts_core,
                shortcuts: built
                    .shortcuts
                    .expect("shared desktop window attaches shortcuts guard"),
                menus: built
                    .menus
                    .expect("shared desktop window attaches menu guard"),
                handle: built.handle,
                options: built.options,
                native: built.native,
                chrome: built.chrome,
                titlebar: built.titlebar,
                fit_height: built.fit_height,
                centered: built.centered,
                color_scheme: built.color_scheme,
                resize_anchor: built.resize_anchor,
                aspect_ratio: built.aspect_ratio,
                keep_awake: false,
                inhibit_shortcuts: built.inhibit_shortcuts,
                min_size: built.min_size,
                initial_gpu: None,
                frame_sink: None,
                on_ready: built.on_ready,
                on_frame_encoded: built.on_frame_encoded,
                on_frame_observation: built.on_frame_observation,
                fps: args.fps.max(1.0),
                scroll_bars: args.scroll_bars,
                key_warnings: selected && args.tree.is_some(),
                open: true,
                keep_running: built.keep_running,
                main: false,
                size,
            },
        )
    }
}
