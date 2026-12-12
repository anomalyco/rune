//! Host-side per-frame request application, native-view/image DOM sync, and shader prewarming
//! for a running web canvas.

use winit::{platform::web::WindowExtWebSys, window::Window};

use super::super::{Running, file_dialog, fullscreen, gpu::Draw, input, page};

impl Running {

    pub(in crate::platform::web) fn sync_web_images(&mut self) {
        self.web_images.sync(&self.input.handle, self.app.rt().web_images());
    }

    pub(in crate::platform::web) fn sync_native_views(&mut self) {
        let (draws, scale, doc_y) = {
            let rt = self.app.rt();
            let (draws, scale) = crate::native_view::present_draws(rt);
            let doc_y = if self.document {
                f64::from(rt.page_offset()) * f64::from(rt.zoom())
            } else {
                0.0
            };
            (draws, scale, doc_y)
        };
        self.native_views.sync(draws, scale, doc_y);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
    }

    pub(in crate::platform::web) fn drain_native_view_focus(&mut self) -> bool {
        let events = self.native_views.take_focus_events();
        if events.is_empty() {
            return false;
        }
        let changed = self.app.apply_native_view_focus_events(events);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
        changed
    }

    /// Applies the window and host requests a frame owes, then flushes the clipboard work they
    /// queued. Every path that lands a frame's requests goes through here.
    pub(in crate::platform::web) fn commit_requests(&mut self, window: &Window) {
        self.apply_frame_requests(window);
        self.sync_prewarm_shaders();
        self.clipboard.flush_core(self.app.rt_mut());
    }

    /// Drains runtime `Tx::prewarm_shader` requests, merges them into this canvas's retained
    /// prewarm list, and drives compilation on the active GPU renderer so views waiting on
    /// `Cx::shader_status` settle to `Ready` or `Failed` on web.
    pub(in crate::platform::web) fn sync_prewarm_shaders(&mut self) {
        let rt = self.app.rt_mut();
        let incoming = rt.take_prewarm_shaders();
        if !incoming.is_empty() {
            rune_render::element_shader::merge_prewarm_specs(
                &mut self.prewarm_shaders,
                incoming.iter().cloned(),
            );
        }
        if let Draw::Gpu(side) = &mut self.draw {
            if !self.prewarm_shaders.is_empty()
                && side.renderer.prewarm_shaders() != self.prewarm_shaders.as_slice()
            {
                side.renderer.set_prewarm_shaders(self.prewarm_shaders.iter().cloned());
            }
            if !self.prewarm_shaders.is_empty() {
                side.renderer.set_frame_wake(rt.live_wake());
                side.renderer.warm_element_shaders(&side.gpu.device);
                for spec in &incoming {
                    side.renderer.prewarm_shader(&side.gpu.device, spec);
                }
                crate::frame::host_step::watch_element_shaders(&mut side.renderer, &side.gpu, rt);
            }
        }
    }

    fn apply_frame_requests(&mut self, window: &Window) {
        let rt = self.app.rt_mut();
        file_dialog::flush(rt, &self.input.handle);
        rt.refuse_user_presence();
        if rt.share_requested() {
            let shared = self.shared.clone();
            if let Some(shown) = rt.take_share(std::sync::Arc::new(move || shared.wake_app())) {
                crate::share::web::show(shown);
            }
        }
        crate::haptics::flush_live(rt, false);
        let _ = rt.host.window_color_scheme.take();
        let _ = rt.host.window_backdrop_request.take();
        let _ = rt.host.window_size_limits.take();
        let _ = rt.host.window_aspect_ratio.take();
        if let Some(keep_awake) = rt.host.window_keep_awake.take() {
            input::sync_keep_awake(&self.input.handle, keep_awake);
        }
        fullscreen::flush(rt, &self.input.handle);
        let _ = rt.host.represented_file.take_change();
        let _ = rt.host.document_edited.take_change();
        let _ = rt.host.system_chrome.take_change();
        if let Some(&confirm) = rt.host.confirm_leave.take_change() {
            self.lifecycle.set_confirm_leave(confirm);
        }
        rt.host.window_opacity = None;
        if !self.embedded && !self.input.click_through.is_enabled()
            && let Some(title) = rt.host.window_title.take_change()
            && let Some(doc) = web_sys::window().and_then(|w| w.document())
        {
            doc.set_title(title);
        }
        // A page's height is the mirror's, which `sync_input` keeps; the canvas stays the band.
        if self.document {
            rt.host.window_frame = None;
        } else if let Some(req) = rt.host.window_frame.take()
            && let Some((_, h)) = req.size
            && let Some(canvas) = window.canvas()
        {
            canvas.style().set_property("height", page::fmt_px(h).as_str()).ok();
        }
    }
}
