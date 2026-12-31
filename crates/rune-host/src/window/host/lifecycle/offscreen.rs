//! Offscreen compositor wake turns and host-side native dialog refusal.

use super::*;

#[doc(hidden)] pub fn offscreen_work(
    app: &mut dyn WindowApp,
    clipboard: &mut dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient,
    gpu: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
) -> Option<crate::compose::OffscreenUpdate> {
    if !app.has_compositor() {
        return None;
    }
    let _guard = crate::compose::suppress_offscreen_dialogs();
    let result = app.compositor_offscreen_wake(gpu)?;
    clipboard.flush_core(app.rt_mut());
    Some(result)
}

impl Host {
    /// Runs one compositor offscreen wake turn, invalidates window damage when the offscreen pass
    /// consumed the window's renderer (atlas uploads), and flushes effects with native dialogs
    /// refused so synthetic gestures cannot activate desktop UI.
    #[doc(hidden)] pub fn run_offscreen_turn(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Option<crate::compose::OffscreenUpdate> {
        if self.app.has_compositor() {
            self.revoke_stall_present();
        }
        let gpu = self.gpu.as_mut().map(|(gpu, renderer)| (&**gpu, renderer));
        let result = offscreen_work(&mut *self.app, &mut self.clipboard, gpu)?;
        if result.used_window_renderer && let Some(w) = &mut self.win {
            w.damage.reset();
            w.presented = None;
        }
        self.shell_with_native_dialogs(event_loop, false);
        self.clipboard.flush_core(self.app.rt_mut());
        Some(result)
    }

    /// Refuses offscreen-queued native UI requests without touching genuine unshown user pickers
    /// and schedules a redraw when the window is visible and any refusal callback ran.
    #[doc(hidden)] pub fn refuse_offscreen_in_shell(&mut self) {
        let shown = self.win.as_ref().filter(|_| self.life.shown());
        if self.app.driver(|rt, app| rt.refuse_offscreen_requests(app, false)) && let Some(w) = shown {
            w.request_redraw();
        }
    }
}
