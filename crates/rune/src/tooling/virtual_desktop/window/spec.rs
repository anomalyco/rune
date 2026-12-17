//! Bridges [`crate::AnyWindowSpec`] (lowered via [`crate::window::tooling_hooks::ErasedHeadlessSpec`]
//! on desktop) into virtual-desktop [`Member`](super::Member) instances.
//!
//! The `impl crate::AnyWindowSpec` method here is a temporary inherent forwarder so out-of-fence
//! `tooling/virtual_desktop.rs` keeps its existing `spec.desktop(...)` call site unchanged until
//! `rune-devtools` extraction migrates it to a local helper/extension trait.

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test,
    ),
))]
mod active {
    use std::sync::Arc;

    use crate::app::{Args, StartError, WindowRequests};
    use crate::runtime::{AppDriver, RuntimeCore};
    use crate::window::tooling_hooks::{
        ErasedHeadlessSpec, HostedBuildRequest, HostedWindowBackend, HostedWindowSource,
    };

    use super::super::{
        DesktopApp, DesktopRenderArgs, Member, Window, WindowInit, inherited_window_args,
    };

    pub(crate) struct ErasedDesktopApp(pub(crate) Box<dyn HostedWindowBackend>);

    impl DesktopApp for ErasedDesktopApp {
        fn rt(&self) -> &RuntimeCore {
            self.0.rt()
        }
        fn rt_mut(&mut self) -> &mut RuntimeCore {
            self.0.rt_mut()
        }
        fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
            self.0.with_driver(f);
        }
        fn run_on_close_request(&mut self) -> Option<crate::CloseResponse> {
            self.0.run_on_close_request()
        }
        fn run_on_quit_request(
            &mut self,
            reason: crate::QuitReason,
        ) -> Option<crate::QuitResponse> {
            self.0.run_on_quit_request(reason)
        }
        fn run_on_close(&mut self) {
            self.0.run_on_close();
        }
        fn run_on_reopen(&mut self, has_visible_windows: bool) -> bool {
            self.0.run_reopen(has_visible_windows)
        }
        fn run_on_power(&mut self, event: crate::PowerEvent) {
            self.0.run_power(event);
        }
        fn run_on_clipboard_change(&mut self) {
            self.0.run_clipboard_change();
        }
        fn drain_updates(&mut self, menus: &mut crate::native_menu::MenuGuard) -> WindowRequests {
            let reqs = self.0.drain_desktop_updates(&mut || menus.drain());
            menus.sync_app_menu_title(self.0.rt_mut());
            reqs
        }
        fn has_updates(&self) -> bool {
            self.0.has_updates()
        }
        fn is_shared_stale(&self) -> bool {
            self.0.is_shared_stale()
        }
        fn has_pending_shared_windows(&self) -> bool {
            self.0.has_pending_shared_windows()
        }
        fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
            self.0.take_pending_shared_windows()
        }
        fn has_compositor(&self) -> bool {
            self.0.has_compositor()
        }
        fn compositor_features(&self) -> rune_gpu::Features {
            self.0.compositor_features()
        }
        fn render_compositor(&mut self, args: DesktopRenderArgs<'_>) -> bool {
            self.0.render_compositor(args)
        }
        fn drop_compositor(&mut self) {
            self.0.drop_compositor();
        }
        fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
            self.0.compositor_summary(device)
        }
        #[cfg(test)]
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    fn window_from_erased_source(
        mut source: Box<dyn HostedWindowSource>,
        args: &Args,
        selected: bool,
        scale: f32,
    ) -> Result<Window, StartError> {
        source.apply_pending_extra();
        let own = source.try_resolve_args(inherited_window_args(args, selected))?;
        let mut size = own.size.unwrap_or_else(|| source.spec_size());
        let dark = own.theme.as_deref() != Some("light");
        let key = source.key().to_owned();
        crate::credentials::note_headless_runtime();
        let mut built = source.build(
            HostedBuildRequest {
                scene: own.scene.as_deref(),
                size,
                scale,
                dark,
                font_smoothing: own.font_smoothing.or(args.font_smoothing),
                waker: Arc::new(|| {}),
                connect_shared: false,
                attach_guards: true,
                keep_on_ready: args.realtime,
                sync_window_options: false,
                scope_observability: false,
                take_observation_slot: true,
                playground: own.playground.clone(),
                variant: own.variant.clone(),
            },
            &mut |core| {
                core.set_window_key(Some(&key));
                own.apply_accessibility_preferences_with(args, core);
            },
        )?;
        if own.playground.is_some()
            && let Some(stage) = own.stage
        {
            let mut window = None;
            built.app.with_driver(&mut |_, driver| {
                window = driver.playground().map(|p| p.window_size_for_stage(stage));
            });
            if let Some(window) = window {
                size = window;
                built.app.rt_mut().set_viewport(size, scale);
            }
        }
        Ok(Window::from_app(
            Box::new(ErasedDesktopApp(built.app)),
            WindowInit {
                key: built.key,
                shared_core: built.shared_core,
                overlay_defaults: built.overlay_defaults,
                shortcuts_core: built.shortcuts_core,
                shortcuts: built
                    .shortcuts
                    .expect("desktop window attaches shortcuts guard"),
                menus: built.menus.expect("desktop window attaches menu guard"),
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
                keep_awake: built.keep_awake,
                inhibit_shortcuts: built.inhibit_shortcuts,
                min_size: built.min_size,
                initial_gpu: built.initial_gpu,
                frame_sink: built.frame_sink,
                on_ready: built.on_ready,
                on_frame_encoded: built.on_frame_encoded,
                on_frame_observation: built.on_frame_observation,
                fps: args.fps.max(1.0),
                scroll_bars: own.scroll_bars.or(args.scroll_bars),
                key_warnings: selected && args.tree.is_some(),
                open: built.open,
                keep_running: built.keep_running,
                main: !built.secondary,
                size,
            },
        ))
    }

    impl crate::AnyWindowSpec {
        /// This window as one member of a `--desktop` composite; `selected` takes `--scene`.
        pub(crate) fn desktop(
            self,
            args: &Args,
            selected: bool,
            scale: f32,
        ) -> Result<Box<dyn Member>, StartError> {
            match self.into_headless_spec() {
                ErasedHeadlessSpec::Window(source) => Ok(Box::new(window_from_erased_source(
                    source, args, selected, scale,
                )?)),
                ErasedHeadlessSpec::Shared(source) => Ok(Box::new(Window::from_erased_shared(
                    source, args, selected, scale,
                ))),
                ErasedHeadlessSpec::Overlay(host) => Ok(Box::new(
                    crate::desktop::DesktopOverlay::try_new(host, args, selected, scale)?,
                )),
            }
        }
    }
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test,
    ),
))]
pub(super) use active::ErasedDesktopApp;

#[cfg(not(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test,
    ),
)))]
impl crate::AnyWindowSpec {
    pub(crate) fn desktop(
        self,
        _: &crate::app::Args,
        _: bool,
        _: f32,
    ) -> Result<Box<dyn super::Member>, crate::app::StartError> {
        Err(crate::app::StartError::Window(
            crate::app::WITHOUT_TOOLING.into(),
        ))
    }
}
