//! Non-generic boundary between the headless frame loop and the typed `Runtime<S>`,
//! `Shared<S>`, `Compositor<S>` and lifecycle hooks.

use std::sync::Arc;

use crate::app::{Shared, WindowRequests};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::runtime::{
    AppDriver, HostRuntime, RuntimeCore, SharedWindowDefaults, Waker,
};

/// The headless run hosts the same non-generic app boundary as `--desktop`; this name keeps
/// the frame loop and window pool reading as headless hosts.
pub(super) use crate::tooling::virtual_desktop::HostedApp as HeadlessApp;
use crate::tooling::virtual_desktop::HostedApp;

pub(super) type HeadlessRenderArgs<'a> = crate::frame::compositor::CompositorArgs<'a>;

pub(super) struct TypedHeadlessApp<S: 'static> {
    pub(super) rt: HostRuntime<S>,
    pub(super) shared: Arc<Shared<S>>,
    pub(super) shared_waker: Waker,
    pub(super) shared_defaults: Option<SharedWindowDefaults>,
    pub(super) comp: Option<Box<dyn Compositor<S>>>,
    pub(super) on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    pub(super) on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    pub(super) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_quit: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    pub(super) on_power: Option<crate::power::OnPower<S>>,
    pub(super) on_open_url: Option<crate::open_url::incoming::OnOpenUrl<S>>,
    pub(super) on_open_files: Option<crate::open_url::incoming::OnOpenFiles<S>>,
    #[allow(clippy::type_complexity)]
    pub(super) settle_ready: Option<(std::time::Duration, Box<dyn FnMut(&S) -> bool>)>,
}

impl<S: 'static> HostedApp for TypedHeadlessApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }

    fn close_response(&mut self) -> crate::CloseResponse {
        match self.on_close_request {
            Some(f) => {
                let mut resp = crate::CloseResponse::Close;
                self.rt.update(|s, tx| { resp = f(s, tx); });
                resp
            }
            None => crate::CloseResponse::Close,
        }
    }
    fn run_on_close(&mut self) {
        if let Some(f) = self.on_close { self.rt.update(f); }
    }
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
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
        Some(decision)
    }
    fn run_on_quit(&mut self, reason: crate::QuitReason) {
        if let Some(f) = self.on_quit {
            crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), || {
                self.rt.update(f);
            });
        }
    }
    fn run_on_reopen(&mut self, has_visible_windows: bool) -> bool {
        let Some(f) = self.on_reopen else { return false };
        let mut handled = false;
        self.rt.update(|s, tx| handled = f(s, has_visible_windows, tx));
        handled
    }
    fn run_on_power(&mut self, event: crate::PowerEvent) {
        if let Some(f) = self.on_power { self.rt.update(|s, tx| f(s, event, tx)); }
    }
    fn run_open_url(&mut self, url: &str) {
        if let Some(f) = self.on_open_url { self.rt.update(|s, tx| f(s, url, tx)); }
    }
    fn run_open_files(&mut self, paths: &[std::path::PathBuf]) {
        if paths.is_empty() { return; }
        if let Some(f) = self.on_open_files { self.rt.update(|s, tx| f(s, paths, tx)); }
    }

    fn drain_updates(&mut self, menus: &mut crate::native_menu::MenuGuard) -> WindowRequests {
        // A headless window takes its window requests from `SharedCore` after its updates; this
        // returns an empty batch so the drain helper reads them from the same place.
        for f in self.shared.take_updates() {
            self.rt.update_if(f);
            menus.drain();
        }
        self.rt.sync_shared_revision();
        WindowRequests::default()
    }
    fn has_updates(&self) -> bool { self.shared.has_updates() || self.rt.is_shared_stale() }
    fn is_shared_stale(&self) -> bool { self.rt.is_shared_stale() }
    fn has_pending_shared_windows(&self) -> bool {
        !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
    }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        self.rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle)
    }

    fn has_compositor(&self) -> bool { self.comp.is_some() }
    fn compositor_features(&self) -> wgpu::Features {
        self.comp.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }
    fn render_compositor(&mut self, args: HeadlessRenderArgs<'_>) -> bool {
        let Some(comp) = self.comp.as_deref_mut() else { return false };
        self.rt.with_runtime_mut(|rt| crate::frame::compositor::render(Some(comp), rt, args))
    }
    fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String> {
        self.comp.as_mut().and_then(|c| c.summary(device))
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
    fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler {
        self.rt.with_runtime_mut(|rt| crate::motion_gate::Sampler::new(rt, hz))
    }
    fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) {
        self.rt.with_runtime_mut(|rt| gate.before(rt));
    }
    fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) {
        self.rt.with_runtime_mut(|rt| gate.frame(rt, awake));
    }

    #[cfg(test)]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
