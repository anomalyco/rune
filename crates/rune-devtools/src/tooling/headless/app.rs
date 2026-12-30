//! Non-generic boundary between the headless frame loop and the typed `Runtime<S>`,
//! `Shared<S>`, `Compositor<S>` and lifecycle hooks.

use std::sync::Arc;

use crate::app::Shared;
use crate::compose::Compositor;
use crate::el::Tx;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults};
use crate::runtime::{AppDriver, RuntimeCore, Waker};
use crate::tooling::{Kind, script_input_at};

#[doc(hidden)] pub type HeadlessRenderArgs<'a> = crate::frame::compositor::CompositorArgs<'a>;

#[doc(hidden)] pub trait HeadlessApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn run_reopen(&mut self);
    fn run_power(&mut self, event: rune_host::app::shell_hooks::PowerEvent);
    fn run_clipboard_change(&mut self);
    fn ask_close_request(&mut self) -> crate::CloseResponse { crate::CloseResponse::Close }
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    fn run_close_request(&mut self) -> crate::CloseResponse;
    fn run_on_close(&mut self);
    fn run_on_quit(&mut self);
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration>;
    fn keep_visible_during_quit_cleanup(&self) -> bool;
    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup);
    fn has_quit_request(&self) -> bool { false }
    fn ask_quit_request(&mut self, _reason: crate::QuitReason) -> Option<crate::QuitResponse> { None }
    fn run_quit_request(&mut self, reason: crate::QuitReason) -> crate::QuitResponse;
    fn run_open_url(&mut self, url: &str);
    fn run_open_files(&mut self, paths: &[std::path::PathBuf]);
    fn run_service(&mut self, message: &str, input: &crate::ServiceInput);
    fn run_share(&mut self, content: &rune_host::app::shell_hooks::SharedContent);
    fn drain_updates(&mut self, menus: &mut rune_host::app::shell_hooks::MenuGuard);
    fn has_updates(&self) -> bool;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec>;
    fn settle_ready_timeout(&self) -> Option<std::time::Duration>;
    fn is_settle_ready(&mut self) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_supports_cpu(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn compositor_animating(&self) -> bool { false }
    fn compositor_features(&self) -> rune_gpu::Features;
    fn render_compositor(&mut self, args: HeadlessRenderArgs<'_>) -> bool;
    fn render_cpu_compositor(
        &mut self,
        _args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        crate::frame::compositor::CpuCompositorOutcome {
            painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
            animating: false,
        }
    }
    fn release_compositor_gpu(&mut self) {}
    fn drop_compositor(&mut self) {}
    fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String>;
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_owed(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_turn(&mut self) -> bool { false }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        let _ = hz;
        unreachable!("test-only hook")
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        let _ = gate;
        unreachable!("test-only hook")
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        let _ = (gate, awake);
        unreachable!("test-only hook")
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn overlay_ref(&self) -> Option<&crate::overlay::headless::HeadlessOverlay> { None }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn overlay_mut(&mut self) -> Option<&mut crate::overlay::headless::HeadlessOverlay> { None }
    fn tick_overlay(&mut self, t: f64) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if let Some(ov) = self.overlay_mut() { ov.tick_presence(t); }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let _ = t;
    }
    fn overlay_opacity(&self) -> f32 {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        { self.overlay_ref().map_or(1.0, crate::overlay::headless::HeadlessOverlay::opacity) }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        1.0
    }
    fn overlay_fading(&self) -> bool {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        { self.overlay_ref().is_some_and(crate::overlay::headless::HeadlessOverlay::fading) }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        false
    }
}

impl dyn HeadlessApp + '_ {
    #[doc(hidden)] pub fn driver<R>(&mut self, f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_driver(&mut |core, app| {
            out = Some(f.take().unwrap()(core, app));
        });
        out.unwrap()
    }

    #[doc(hidden)] pub fn content_height(&mut self) -> f32 { self.driver(|rt, app| rt.content_height(app)) }
    #[doc(hidden)] pub fn frame(&mut self, dt: f64) -> bool { self.driver(|rt, app| rt.frame(app, dt)) }
    #[doc(hidden)] pub fn settle_layout_passes(&mut self, max_passes: usize) -> (usize, Option<bool>) {
        self.driver(|rt, app| rt.settle_layout_passes(app, max_passes))
    }
    #[doc(hidden)] pub fn open_popup_headless(&mut self) { self.driver(|rt, app| rt.open_popup_headless(app)); }
    #[doc(hidden)] pub fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), rune_el::popup_menu::PopupMenuError> {
        self.driver(|rt, app| rt.resolve_popup(app, picked))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn script_input(&mut self, kind: &Kind, at: (f32, f32)) {
        self.driver(|rt, app| { script_input_at(rt, app, kind, at, None); });
    }
    #[doc(hidden)] pub fn script_input_at(&mut self, kind: &Kind, at: (f32, f32), t: f64) {
        self.driver(|rt, app| { script_input_at(rt, app, kind, at, Some(t)); });
    }
    #[doc(hidden)] pub fn set_live_visible(&mut self, visible: bool) {
        self.driver(|rt, app| rt.set_live_visible(app, visible));
    }
    #[doc(hidden)] pub fn window_focus(&mut self, focused: bool) {
        self.driver(|rt, app| { rt.window_focus(app, focused); });
    }
    #[doc(hidden)] pub fn keys_lost(&mut self) {
        self.driver(|rt, app| rt.keys_lost(app));
    }
    #[doc(hidden)] pub fn cancel_popups(&mut self) {
        self.driver(|rt, app| rt.cancel_popups(app));
    }
    #[doc(hidden)] pub fn cancel_file_dialogs(&mut self) {
        self.driver(|rt, app| rt.cancel_file_dialogs(app));
    }
    #[doc(hidden)] pub fn cancel_shares(&mut self) {
        self.driver(|rt, app| rt.cancel_shares(app));
    }
    #[doc(hidden)] pub fn cancel_auth_sessions(&mut self) {
        self.driver(|rt, app| rt.cancel_auth_sessions(app));
    }
    #[doc(hidden)] pub fn cancel_user_presence(&mut self) {
        self.driver(|rt, app| rt.cancel_user_presence(app));
    }
    #[doc(hidden)] pub fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        self.driver(|rt, app| rt.cancel_frame_captures(app, error));
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn clock_advance(
        &mut self,
        clock: &mut crate::frame::clock::FrameClock,
        at: crate::time::Instant,
        compositing: bool,
    ) -> (bool, f64) {
        self.driver(|rt, app| clock.advance_core(rt, app, at, compositing))
    }
}

#[doc(hidden)] pub struct TypedHeadlessApp<S: 'static> {
    #[doc(hidden)] pub rt: HostRuntime<S>,
    #[doc(hidden)] pub shared: Arc<Shared<S>>,
    #[doc(hidden)] pub shared_waker: Waker,
    #[doc(hidden)] pub shared_defaults: Option<SharedWindowDefaults>,
    #[doc(hidden)] pub comp: Option<Box<dyn Compositor<S>>>,
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    #[doc(hidden)] pub on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit_cleanup: Option<crate::app::QuitCleanupHook<S>>,
    #[doc(hidden)] pub keep_visible_during_quit_cleanup: bool,
    #[doc(hidden)] pub on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_power: Option<rune_host::app::shell_hooks::OnPower<S>>,
    #[doc(hidden)] pub on_clipboard_change: Option<rune_host::app::shell_hooks::OnClipboardChange<S>>,
    #[doc(hidden)] pub on_open_url: Option<rune_host::app::shell_hooks::OnOpenUrl<S>>,
    #[doc(hidden)] pub on_open_files: Option<rune_host::app::shell_hooks::OnOpenFiles<S>>,
    #[doc(hidden)] pub on_share: Option<rune_host::app::shell_hooks::OnShare<S>>,
    #[doc(hidden)] pub on_services: crate::app::service::ServiceHandlers<S>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub settle_ready: Option<(std::time::Duration, Box<dyn FnMut(&S) -> bool>)>,
}

impl<S: 'static> HeadlessApp for TypedHeadlessApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }
    fn run_reopen(&mut self) {
        if let Some(f) = self.on_reopen { self.rt.update(|s, tx| { f(s, true, tx); }); }
    }
    fn run_power(&mut self, event: rune_host::app::shell_hooks::PowerEvent) {
        if let Some(f) = self.on_power { self.rt.update(|s, tx| f(s, event, tx)); }
    }
    fn run_clipboard_change(&mut self) {
        if let Some(f) = self.on_clipboard_change { self.rt.update(f); }
    }
    fn ask_close_request(&mut self) -> crate::CloseResponse {
        match self.on_close_request {
            Some(f) => {
                let mut resp = crate::CloseResponse::Close;
                self.rt.update(|s, tx| { resp = f(s, tx); });
                resp
            }
            None => crate::CloseResponse::Close,
        }
    }
    fn run_close_request(&mut self) -> crate::CloseResponse {
        let decision = self.ask_close_request();
        if decision == crate::CloseResponse::Close && let Some(f) = self.on_close {
            self.rt.update(f);
        }
        decision
    }
    fn run_on_close(&mut self) {
        if let Some(f) = self.on_close { self.rt.update(f); }
    }
    fn run_on_quit(&mut self) {
        if let Some(f) = self.on_quit { self.rt.update(f); }
    }
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> {
        self.on_quit_cleanup.map(|h| h.timeout)
    }
    fn keep_visible_during_quit_cleanup(&self) -> bool {
        self.keep_visible_during_quit_cleanup
    }
    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup) {
        let Some(hook) = self.on_quit_cleanup.take() else { return; };
        let mut token = Some(cleanup);
        self.rt.update(|s, tx| {
            if let Some(cleanup) = token.take() {
                (hook.f)(s, cleanup, tx);
            }
        });
    }
    fn has_quit_request(&self) -> bool {
        self.on_quit_request.is_some()
    }
    fn ask_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            self.rt.update(|s, tx| { resp = hook.call(s, reason, tx); });
        });
        Some(resp)
    }
    fn run_quit_request(&mut self, reason: crate::QuitReason) -> crate::QuitResponse {
        let decision = crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            match self.on_quit_request {
                Some(hook) => {
                    let mut resp = crate::QuitResponse::Quit;
                    self.rt.update(|s, tx| { resp = hook.call(s, reason, tx); });
                    resp
                }
                None => crate::QuitResponse::Quit,
            }
        });
        if decision == crate::QuitResponse::Quit && let Some(f) = self.on_quit {
            crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), || {
                self.rt.update(f);
            });
        }
        decision
    }
    fn run_open_url(&mut self, url: &str) {
        if let Some(f) = self.on_open_url { self.rt.update(|s, tx| f(s, url, tx)); }
    }
    fn run_open_files(&mut self, paths: &[std::path::PathBuf]) {
        if paths.is_empty() { return; }
        if let Some(f) = self.on_open_files { self.rt.update(|s, tx| f(s, paths, tx)); }
    }
    fn run_service(&mut self, message: &str, input: &crate::ServiceInput) {
        if !self.on_services.has(message) { return; }
        let on_services = &mut self.on_services;
        self.rt.update(|s, tx| on_services.dispatch(message, s, input, tx));
    }
    fn run_share(&mut self, content: &rune_host::app::shell_hooks::SharedContent) {
        if let Some(f) = self.on_share.as_ref() {
            let content = content.clone();
            self.rt.update(|s, tx| f(s, content, tx));
        }
    }
    fn drain_updates(&mut self, menus: &mut rune_host::app::shell_hooks::MenuGuard) {
        for f in self.shared.take_updates() {
            self.rt.update_if(f);
            menus.drain();
        }
        if let Some(f) = self.on_share.as_ref() {
            for content in self.shared.core.take_shares() {
                self.rt.update(|s, tx| f(s, content, tx));
                menus.drain();
            }
        }
        menus.sync_app_menu_title(self.rt.core_mut());
        self.rt.sync_shared_revision();
    }
    fn has_updates(&self) -> bool { self.shared.has_updates() || self.rt.is_shared_stale() }
    fn has_pending_shared_windows(&self) -> bool {
        !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
    }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        self.rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle)
    }
    fn settle_ready_timeout(&self) -> Option<std::time::Duration> {
        self.settle_ready.as_ref().map(|(timeout, _)| *timeout)
    }
    fn is_settle_ready(&mut self) -> bool {
        match self.settle_ready.as_mut() {
            Some((_, pred)) => self.rt.with_scoped_state_ref(|s| pred(s)),
            None => true,
        }
    }
    fn has_compositor(&self) -> bool { self.comp.is_some() }
    fn compositor_supports_cpu(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.supports_cpu())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn compositor_animating(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.animating())
            || self.rt.core().frame.compositor_redraw_requested()
    }
    fn compositor_features(&self) -> rune_gpu::Features {
        self.comp.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
    }
    fn render_compositor(&mut self, args: HeadlessRenderArgs<'_>) -> bool {
        let Some(comp) = self.comp.as_deref_mut() else { return false };
        self.rt.with_runtime_mut(|rt| crate::frame::compositor::render(Some(comp), rt, args))
    }
    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        let Some(comp) = self.comp.as_deref_mut() else {
            return crate::frame::compositor::CpuCompositorOutcome {
                painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
                animating: false,
            };
        };
        self.rt
            .with_runtime_mut(|rt| crate::frame::compositor::render_cpu(Some(comp), rt, args))
    }
    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.comp.as_mut() {
            c.release_gpu();
        }
    }
    fn drop_compositor(&mut self) {
        if let Some(mut c) = self.comp.take() {
            c.release_gpu();
        }
    }
    fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        self.comp.as_mut().and_then(|c| c.summary(device))
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_owed(&self) -> bool { self.rt.text_idle_owed() }
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_turn(&mut self) -> bool { self.rt.text_idle_turn() }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        self.rt.with_runtime_mut(|rt| crate::motion_gate::Sampler::new(rt, hz))
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        self.rt.with_runtime_mut(|rt| gate.before(rt));
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        self.rt.with_runtime_mut(|rt| gate.frame(rt, awake));
    }
}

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
#[doc(hidden)] pub struct ErasedHostedApp(#[doc(hidden)] pub Box<dyn crate::window::tooling_hooks::HostedWindowBackend>);

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "devtools"),
    test, feature = "test-hooks",
))]
impl HeadlessApp for ErasedHostedApp {
    fn rt(&self) -> &RuntimeCore { self.0.rt() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.0.rt_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.0.with_driver(f);
    }
    fn run_reopen(&mut self) { self.0.run_reopen(true); }
    fn run_power(&mut self, event: rune_host::app::shell_hooks::PowerEvent) { self.0.run_power(event); }
    fn run_clipboard_change(&mut self) { self.0.run_clipboard_change(); }
    fn ask_close_request(&mut self) -> crate::CloseResponse {
        self.0.run_on_close_request().unwrap_or(crate::CloseResponse::Close)
    }
    fn run_close_request(&mut self) -> crate::CloseResponse {
        let decision = self.ask_close_request();
        if decision == crate::CloseResponse::Close {
            self.0.run_on_close();
        }
        decision
    }
    fn run_on_close(&mut self) { self.0.run_on_close(); }
    fn run_on_quit(&mut self) { self.0.run_on_quit(); }
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> { self.0.quit_cleanup_timeout() }
    fn keep_visible_during_quit_cleanup(&self) -> bool {
        self.0.keep_visible_during_quit_cleanup()
    }
    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup) {
        self.0.run_on_quit_cleanup(cleanup);
    }
    fn has_quit_request(&self) -> bool { self.0.has_quit_request() }
    fn ask_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        if !self.0.has_quit_request() {
            return None;
        }
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            self.0.run_on_quit_request(reason)
        })
    }
    fn run_quit_request(&mut self, reason: crate::QuitReason) -> crate::QuitResponse {
        let decision = crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            self.0.run_on_quit_request(reason).unwrap_or(crate::QuitResponse::Quit)
        });
        if decision == crate::QuitResponse::Quit {
            crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), || {
                self.0.run_on_quit();
            });
        }
        decision
    }
    fn run_open_url(&mut self, url: &str) { self.0.run_open_url(url); }
    fn run_open_files(&mut self, paths: &[std::path::PathBuf]) { self.0.run_open_files(paths); }
    fn run_service(&mut self, message: &str, input: &crate::ServiceInput) {
        self.0.run_service(message, input);
    }
    fn run_share(&mut self, content: &rune_host::app::shell_hooks::SharedContent) { self.0.run_share(content); }
    fn drain_updates(&mut self, menus: &mut rune_host::app::shell_hooks::MenuGuard) {
        self.0.drain_headless_updates(&mut || menus.drain());
        menus.sync_app_menu_title(self.0.rt_mut());
    }
    fn has_updates(&self) -> bool { self.0.has_updates() }
    fn has_pending_shared_windows(&self) -> bool { self.0.has_pending_shared_windows() }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        self.0.take_pending_shared_windows()
    }
    fn settle_ready_timeout(&self) -> Option<std::time::Duration> { self.0.settle_ready_timeout() }
    fn is_settle_ready(&mut self) -> bool { self.0.is_settle_ready() }
    fn has_compositor(&self) -> bool { self.0.has_compositor() }
    fn compositor_supports_cpu(&self) -> bool { self.0.compositor_supports_cpu() }
    #[cfg(not(target_arch = "wasm32"))]
    fn compositor_animating(&self) -> bool { self.0.compositor_animating() }
    fn compositor_features(&self) -> rune_gpu::Features { self.0.compositor_features() }
    fn render_compositor(&mut self, args: HeadlessRenderArgs<'_>) -> bool {
        self.0.render_compositor(args)
    }
    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        self.0.render_cpu_compositor(args)
    }
    fn release_compositor_gpu(&mut self) { self.0.release_compositor_gpu(); }
    fn drop_compositor(&mut self) { self.0.drop_compositor(); }
    fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        self.0.compositor_summary(device)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_owed(&self) -> bool { self.0.text_idle_owed() }
    #[cfg(not(target_arch = "wasm32"))]
    fn text_idle_turn(&mut self) -> bool { self.0.text_idle_turn() }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        crate::motion_gate::Sampler::new_core(self.0.rt_mut(), hz)
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        gate.before_core(self.0.rt_mut());
    }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        gate.frame_core(self.0.rt_mut(), awake);
    }
}
