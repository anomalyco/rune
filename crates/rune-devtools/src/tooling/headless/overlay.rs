//! Headless [`HostedWindow`] hosting for native overlays (`App::overlay` and `AppHandle::overlay`).

use std::sync::Arc;

use crate::app::Shared;
use crate::desktop::displays::VirtualDesktop;
use crate::overlay::OverlayHost;
use crate::overlay::headless::{HeadlessOverlay, HeadlessOverlayChanges};
use crate::runtime::{AppDriver, RuntimeCore};
use crate::tooling::{Args, StartError};
use crate::window::{Life, Sight};

use super::HeadlessWake;
use super::app::{HeadlessApp, HeadlessRenderArgs};
use super::windows::{HostedWindow, OpenedGuard, WindowChanges};

#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct OverlayHeadlessApp {
    overlay: HeadlessOverlay,
}

impl HeadlessApp for OverlayHeadlessApp {
    fn rt(&self) -> &RuntimeCore { self.overlay.rt() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.overlay.rt_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.overlay.with_driver(f);
    }
    fn run_reopen(&mut self) {}
    fn run_power(&mut self, _event: rune_host::app::shell_hooks::PowerEvent) {}
    fn run_clipboard_change(&mut self) {}
    fn run_close_request(&mut self) -> crate::CloseResponse { crate::CloseResponse::Defer }
    fn run_on_close(&mut self) {}
    fn run_on_quit(&mut self) {}
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> { None }
    fn keep_visible_during_quit_cleanup(&self) -> bool { false }
    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup) { cleanup.finish(); }
    fn run_quit_request(&mut self, _reason: crate::QuitReason) -> crate::QuitResponse {
        crate::QuitResponse::Quit
    }
    fn run_open_url(&mut self, _url: &str) {}
    fn run_open_files(&mut self, _paths: &[std::path::PathBuf]) {}
    fn run_service(&mut self, _message: &str, _input: &crate::ServiceInput) {}
    fn run_share(&mut self, _content: &rune_host::app::shell_hooks::SharedContent) {}
    fn drain_updates(&mut self, _menus: &mut rune_host::app::shell_hooks::MenuGuard) {}
    fn has_updates(&self) -> bool { self.overlay.pending() }
    fn has_pending_shared_windows(&self) -> bool { false }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> { Vec::new() }
    fn settle_ready_timeout(&self) -> Option<std::time::Duration> { None }
    fn is_settle_ready(&mut self) -> bool { true }
    fn has_compositor(&self) -> bool { self.overlay.has_compositor() }
    fn compositor_features(&self) -> rune_gpu::Features { self.overlay.compositor_features() }
    fn render_compositor(&mut self, args: HeadlessRenderArgs<'_>) -> bool {
        self.overlay.render_compositor(args)
    }
    fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        self.overlay.compositor_summary(device)
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        crate::motion_gate::HeadlessOverlayGateExt::new_gate(&mut self.overlay, hz)
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        crate::motion_gate::HeadlessOverlayGateExt::gate_before(&mut self.overlay, gate);
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        crate::motion_gate::HeadlessOverlayGateExt::gate_frame(&mut self.overlay, gate, awake);
    }
    fn overlay_mut(&mut self) -> Option<&mut HeadlessOverlay> { Some(&mut self.overlay) }
    fn overlay_ref(&self) -> Option<&HeadlessOverlay> { Some(&self.overlay) }
}

impl HostedWindow {
    /// Builds a hosted headless member wrapping an [`OverlayHost`]. When `selected` is true
    /// (`--window <overlay>`), the overlay starts shown unless its handle queued a hide, and
    /// `--size` sets the virtual display against which its placement resolves.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn from_overlay(
        host: OverlayHost,
        args: &Args,
        selected: bool,
        apply_scene: bool,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Result<Self, StartError> {
        rune_host::app::headless_run::note_headless_runtime();
        let virtual_area = if selected { args.size } else { None };
        let overlay = HeadlessOverlay::prepare(
            host,
            args,
            apply_scene,
            selected,
            virtual_area,
            scale,
            dark,
            wake.waker(),
        )
        .map_err(StartError::Headless)?;
        let key = overlay.key().to_owned();
        let size = overlay.size();
        let drawing = overlay.drawing();
        let finished = overlay.finished();
        let click_through = overlay.click_through();
        let shared: Arc<Shared<()>> = Arc::default();
        shared.core.connect(wake.waker());
        let shortcuts = rune_host::app::shell_hooks::ShortcutsGuard::attach(&shared, wake.waker(), true, false);
        let menus = rune_host::app::shell_hooks::MenuGuard::attach(&shared, true);
        let shared_core = shared.core.clone();
        let shortcuts_core = shared.shortcuts.core_arc();
        let mut app_options = crate::WindowOptions::default();
        app_options.transparent = true;
        app_options.borderless = true;
        app_options.always_on_top = true;
        app_options.visible = drawing;
        app_options.click_through = click_through;
        let mut life = if drawing {
            Life::Shown { sight: Sight::Seen }
        } else {
            Life::Unopened
        };
        if finished {
            life.finish();
        }
        shared_core.set_visible(drawing);
        let typed: Box<dyn HeadlessApp> = Box::new(OverlayHeadlessApp { overlay });
        let observability = crate::frame::stage::new_host_observability(Default::default(), Some(&key));
        Ok(HostedWindow {
            key,
            app: typed,
            handle: None,
            shared_core,
            shortcuts_core,
            shortcuts,
            menus,
            transparent: true,
            cpu_first: crate::CpuFirst::Auto,
            resize_anchor: crate::ResizeAnchor::TopLeft,
            app_options,
            keep_running: true,
            on_top: true,
            overlay_defaults: None,
            initial_gpu: None,
            frame_sink: None,
            gpu_frame_sink: None,
            on_ready: None,
            on_frame_encoded: None,
            observability,
            life,
            size,
            limits: ((1.0, 1.0), None),
            frame_anim: None,
            idle: true,
            early_place: None,
            placed: None,
            resize_from: size,
            opened_on_frame: None,
            last_down: (0.0, 0.0),
            drag_target: None,
            quit_hook_ran: false,
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            inspect: Default::default(),
        })
    }

    #[doc(hidden)] pub fn start_overlay_on_desktop(&mut self, desktop: &VirtualDesktop) -> bool {
        let Some(ov) = self.app.overlay_mut() else { return false };
        let scale = ov.rt().window_scale();
        ov.resolve_frame(desktop, scale);
        self.size = ov.size();
        self.resize_from = self.size;
        self.placed = ov.placed();
        self.app_options.click_through = ov.click_through();
        true
    }

    #[doc(hidden)] pub fn drain_overlay_requests(&mut self, desktop: &VirtualDesktop, t: f64) -> Option<WindowChanges> {
        let HeadlessOverlayChanges { front, keys, release_keys: _ } =
            self.app.overlay_mut()?.drain(desktop, t);
        let ov = self.app.overlay_ref()?;
        let drawing = ov.drawing();
        let finished = ov.finished();
        self.size = ov.size();
        self.placed = ov.placed();
        self.app_options.click_through = ov.click_through();
        if finished {
            if self.life.shown() {
                self.life.hide(crate::platform::reopen::stamp);
            }
            self.life.finish();
        } else if drawing && !self.life.shown() {
            let _shown = self.life.show();
        } else if !drawing && self.life.shown() {
            self.life.hide(crate::platform::reopen::stamp);
        }
        self.shared_core.set_visible(drawing);
        if drawing {
            self.app.open_popup_headless();
        } else {
            self.app.cancel_popups();
            self.app
                .rt_mut()
                .refuse_file_dialog_unsupported("cannot open a file dialog while the overlay is hidden");
        }
        Some(WindowChanges { front, keys, ..WindowChanges::default() })
    }

    #[doc(hidden)] pub fn z_rank(&self) -> u8 {
        self.app.overlay_ref().map_or_else(|| u8::from(self.on_top), HeadlessOverlay::z_rank)
    }

    #[doc(hidden)] pub fn has_pending_overlays(&self) -> bool {
        self.overlay_defaults.is_some() && self.shared_core.has_overlays()
    }

    #[doc(hidden)] pub fn take_pending_overlays(&mut self) -> Vec<crate::AnyWindowSpec> {
        let Some(defaults) = self.overlay_defaults.as_ref() else { return Vec::new() };
        self.shared_core
            .take_overlays()
            .into_iter()
            .filter_map(|build| build(defaults))
            .map(|pending| crate::AnyWindowSpec::overlay(pending.into_overlay_host()))
            .collect()
    }
}

/// `StartError::Headless("<path>: <io error>")`, outlined off the standalone entrypoint.
#[cold]
#[inline(never)]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
fn io_error(path: &std::path::Path, e: &std::io::Error) -> StartError {
    StartError::Headless(format!("{}: {e}", path.display()))
}

/// Standalone headless entrypoint for a single selected overlay (used for `--list-scenes`,
/// `--list-stories`, or single-overlay direct invocation).
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn headless_overlay_standalone(
    host: OverlayHost,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    if let Some(path) = &args.list_stories {
        let text = "[]";
        if let Some(path) = path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| io_error(parent, &e))?;
            }
            std::fs::write(path, text)
                .map_err(|e| io_error(path, &e))?;
        } else {
            println!("{text}");
        }
        return Ok(());
    }
    if args.list_scenes {
        HeadlessOverlay::print_scenes(&host, args.json);
        return Ok(());
    }
    if args.html.is_some() {
        return Err(StartError::Headless("--html export is not supported for overlays".into()));
    }
    if args.plan.is_some() {
        return Err(StartError::Headless("--plan is not supported for overlays".into()));
    }
    let fallback_size = args.size.unwrap_or((800.0, 600.0));
    super::run_headless_pool(args, scale, fallback_size, move |args, scale, dark, wake| {
        Ok(vec![HostedWindow::from_overlay(host, args, true, true, scale, dark, wake)?])
    })
}
