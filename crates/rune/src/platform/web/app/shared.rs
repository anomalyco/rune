//! Shared-state web host adapter (`SharedWebApp<S>`) bridging `SharedIslandRuntime<S>` into the
//! non-generic `WebApp` trait.

use std::sync::Arc;

use wasm_bindgen::JsValue;

use crate::app::SharedCore;
use crate::runtime::{AppDriver, RuntimeCore};

use super::{CompositorFrame, WebApp, pasted_image_fn};

/// Web host adapter for apps and sibling islands that share one state `S` via
/// [`super::super::web_math::islands::SharedIslandRuntime`].
pub(in crate::platform::web) struct SharedWebApp<S: 'static> {
    pub(in crate::platform::web) rt: super::super::web_math::islands::SharedIslandRuntime<S>,
    pub(in crate::platform::web) shared_core: Arc<SharedCore>,
    pub(in crate::platform::web) initial_shared: Vec<(crate::WebIsland<S>, crate::IslandHandle)>,
    pub(in crate::platform::web) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
}

impl<S: 'static> WebApp for SharedWebApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.rt() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.rt_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }
    fn drain_updates_checked(&mut self) -> (bool, bool) { self.rt.drain_updates_checked() }
    fn drain_island_updates_checked(&mut self, island_id: u64, is_alive: &dyn Fn() -> bool) -> (bool, bool) {
        self.rt.drain_island_updates_checked(island_id, is_alive)
    }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool { self.rt.try_invoke_on_panic(report) }
    fn has_compositor(&self) -> bool { false }
    fn compositor_features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }
    fn compositor_animating(&self) -> bool { false }
    fn compositor_draws_own(&self) -> bool { false }
    fn render_compositor(&mut self, _args: CompositorFrame<'_>) -> bool { false }
    fn release_compositor_gpu(&mut self) {}
    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.with_runtime_temporarily(|rt| hook(rt));
        }
    }
    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>) {
        clipboard.paste_event_core(self.rt.rt_mut(), content, image.map(pasted_image_fn));
    }
    fn has_quit_request(&self) -> bool { self.rt.has_quit_request() }
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> { self.rt.run_on_quit_request(reason) }
    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) { self.rt.run_on_quit_with_reason(reason); }
    fn run_on_rest(&mut self) -> bool { self.rt.run_on_rest() }
    fn run_on_active_trim(&mut self) -> bool { self.rt.run_on_active_trim() }
    fn state_group(&self) -> Option<u64> { Some(self.rt.state_group()) }
    fn sync_shared_state(&mut self) -> bool { self.rt.sync_from_shared() }
    fn install_state_notify(&mut self, notify: Box<dyn Fn(u64)>) { self.rt.set_on_mutate(notify); }
    fn take_queued_web_islands(&mut self) -> Vec<super::super::islands::PendingIsland> {
        let mut queued = std::mem::take(&mut self.initial_shared);
        queued.extend(self.rt.take_queued_islands());
        if queued.is_empty() {
            return Vec::new();
        }
        queued
            .into_iter()
            .map(|(island, handle)| {
                super::super::islands::pending_from_shared(&self.rt, island, handle, self.shared_core.clone())
            })
            .collect()
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> { self.rt.save_dev_state() }
}