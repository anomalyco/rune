//! The window accessibility adapter: what an assistive client asked, and the tree changes it sends.

use super::*;

impl Host {
    /// Runs what assistive clients asked; an action or stale first activation builds or draws
    /// the frame that runs it.
    pub(super) fn a11y_receive(&mut self, event_loop: &ActiveEventLoop) {
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_mut() else { return };
        let Some(adapter) = w.a11y.as_mut() else { return };
        if !adapter.receive_core(self.app.rt_mut(), self.geometry.title) { return; }
        if self.life.shown() && (self.life.covered() || w.minimized()) {
            self.covered_frame();
            self.shell(event_loop);
        } else {
            w.request_redraw();
            self.reset_frame_hold();
        }
    }

    /// Sends the tree's changes at the end of the turn, after its frames. Linux first makes the
    /// adapter the window opened without, in the turn after its first frame, so the tree is
    /// ready the moment a client asks for it.
    pub(in crate::window) fn a11y_turn(&mut self) {
        let _stages = self.observability.scope_stages(self.frame_reports.last_seq());
        let _a11y = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::A11y);
        #[cfg(target_os = "linux")]
        self.a11y_after_frame();
        let window_moving = self.window_motion_moving();
        self.app.rt_mut().host.window_motion_moving = window_moving;
        let Some(adapter) = self.win.as_mut().and_then(|w| w.a11y.as_mut()) else { return };
        adapter.sync_core(self.app.rt_mut());
    }

    /// The window's focus and place, which the accessibility adapter reports.
    pub(super) fn a11y_window_event(&mut self, event: &WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        let Some(adapter) = w.a11y.as_mut() else { return };
        match event {
            WindowEvent::Focused(focused) => adapter.focus(*focused),
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let rect = |p: winit::dpi::PhysicalPosition<i32>, s: winit::dpi::PhysicalSize<u32>| [f64::from(p.x), f64::from(p.y), f64::from(s.width), f64::from(s.height)];
                let (Ok(outer), Ok(inner)) = (w.window.outer_position(), w.window.inner_position()) else { return };
                adapter.bounds(rect(outer, w.window.outer_size()), rect(inner, w.window.inner_size()));
            }
            _ => {}
        }
    }
}
