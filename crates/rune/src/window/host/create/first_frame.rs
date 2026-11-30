//! The frame a window first comes on screen with, and the menu bar and display link that wait
//! for it.

use super::*;

impl Host {
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub(in crate::window::host) fn first_frame_after_create(&mut self, event_loop: &ActiveEventLoop, visible: bool, launcher: bool, focus: bool) {
        if launcher { self.win.as_mut().unwrap().first_frame.prepare(crate::time::now()); }
        self.app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
        #[cfg(target_os = "linux")]
        self.apply_window_color_scheme();
        self.sync_window_backdrop(false);
        self.apply_placement(event_loop);
        #[cfg(target_os = "macos")]
        if visible && let Some(w) = &mut self.win && w.native.panel.is_some() { w.show(focus); }
        if let (Some(w), Some((gpu, ..))) = (self.win.as_mut(), self.gpu.as_ref()) {
            #[cfg(target_os = "macos")]
            if let Some(pacing) = &mut w.native.pacing { pacing.update_display(&w.window); }
            let size = w.window.inner_size();
            let scale = w.window.scale_factor() as f32;
            if size.width > 0 && size.height > 0 {
                w.resize_surface(Some(&**gpu), size);
                self.app.rt_mut().set_viewport((w.config.width as f32 / scale, w.config.height as f32 / scale), scale);
            }
            sync_screen_origin_core(self.app.rt_mut(), &w.window);
            let focused = w.window.has_focus();
            #[cfg(target_os = "macos")]
            {
                self.pacing_config.focused = focused;
                if let Some(pacing) = &mut w.native.pacing {
                    pacing.set_focused(focused);
                }
            }
            if focused {
                self.app.window_focus(true);
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && self.options.transparent {
            self.sync_window_backdrop(false);
        }
        // The first frame, now, so the window comes on screen with it instead of empty for a
        // frame or two. AppKit has ordered the window in, but it reaches the screen with this
        // turn's Core Animation commit, so nothing reports it visible yet.
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut drew = false;
        #[cfg(target_os = "macos")]
        if visible && !self.closing_at_creation() && !self.life.finished() && !event_loop.exiting()
            && self.win.as_ref().is_some_and(|w| w.native.panel.is_none() && w.window.is_minimized() != Some(true))
        {
            let presents = self.meter.totals().presents;
            self.ime_waits = true;
            self.pacing_waits = self.win.as_ref().is_some_and(|w| w.native.pacing.is_none());
            let opened_with = self.app.rt().titlebar_set();
            self.redraw();
            // The view's first run may set the titlebar (`Cx::set_titlebar`, `Cx::titlebar_height`):
            // the traffic lights move and the view's inset with them. The shell would do that
            // after this turn, but while AppKit launches the app the next frame is 50,000 µs
            // away and the first one would stand on screen with the lights where `App::chrome`
            // put them. So the frame is drawn again before either reaches the screen: at once,
            // as a frame for a new size is (the frame pacing would put a plain redraw off).
            // A view that set the titlebar the window opened with (the app gave `App::titlebar`
            // the one its view sets) moved nothing: that frame is drawn once.
            if crate::platform::macos::launching() && self.app.rt_mut().take_titlebar_changed()
                && self.app.rt().titlebar_set().changes(opened_with, self.titlebar)
            {
                if let Some(w) = &self.win { sync_chrome_core(self.app.rt_mut(), w, self.chrome, self.titlebar); }
                if self.app.rt().stale() {
                    self.draw(true);
                    if let Some(l) = self.win.as_mut() && !crate::platform::macos::in_live_resize(&l.window) { l.set_live_resize(false); }
                }
            }
            self.ime_waits = false;
            self.pacing_waits = false;
            drew = self.meter.totals().presents > presents;
            if drew { crate::platform::macos::flush_while_launching(); }
            // The text input the first frame left out, now that the frame is on its way.
            if let Some(l) = self.win.as_ref() {
                crate::input::host_events::sync_ime(&l.window, self.app.rt_mut(), &mut self.ime, l.window.has_focus());
                static FIRST_IME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                crate::marks::mark_once(&FIRST_IME, "frame.first.ime");
            }
            self.shell(event_loop);
        }
        // The launch's menu bar, which waited for that frame: winit's default menu, the
        // standard items, then this window's own.
        #[cfg(target_os = "macos")]
        {
            if crate::native_menu::bar_ready() && visible && let Some(w) = &self.win { crate::native_menu::list_window(&w.window); }
            self.menus.drain();
            // The display link that waited for the first frame, or for a window not drawn here.
            if let Some(w) = self.win.as_mut() && w.native.pacing.is_none() {
                w.native.pacing = crate::platform::display_link::DisplayLink::new(&w.window, self.frame_wake.clone())
                    .map(|p| self.pacing_config.apply(p));
            }
        }
        if !drew && (visible || launcher) && let Some(w) = &self.win {
            w.request_redraw();
        }
    }
}
