//! Retirement of the shared app-owner window while keep-alive peer windows remain live.

use winit::event_loop::ActiveEventLoop;

use super::{DestroyedOutcome, FinishDestroyedState, finish_destroyed_core};
use crate::el::Shell;
use crate::window::DriverBridge;
use crate::window::host::Host;
use crate::window::state::MinimizeEvent;

/// Whether a closing window should retire as the shared app owner instead of finishing.
#[doc(hidden)]
pub const fn should_retire_as_app_owner(
    quitting: bool,
    exiting: bool,
    keep_running: bool,
    already_retired: bool,
    has_live_shared_peers: bool,
) -> bool {
    !quitting && !exiting && !keep_running && !already_retired && has_live_shared_peers
}

impl Host {
    /// Finishes the host, or retires it as the app owner when live shared peers keep running.
    pub(super) fn finish_or_retire(&mut self, event_loop: &ActiveEventLoop) {
        if self.try_retire_as_app_owner(event_loop.exiting(), false) {
            return;
        }
        self.finish_host();
        if self.keeps_loop {
            crate::quit::cleanup::on_main_host_finished();
        }
    }

    pub(in crate::window::host) fn try_retire_as_app_owner(&mut self, exiting: bool, already_destroyed: bool) -> bool {
        if !should_retire_as_app_owner(
            crate::quit::quitting(),
            exiting,
            self.keep_running,
            self.retired_app_owner,
            self.app.has_live_shared_peers(),
        ) {
            return false;
        }
        self.retire_as_app_owner(already_destroyed);
        true
    }

    /// Completes `WindowEvent::Destroyed` for a host, retiring the shared app owner instead of
    /// finishing its shared state when keep-alive peers remain.
    pub(super) fn destroyed_outcome(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_existed: bool,
    ) -> DestroyedOutcome {
        if self.retired_app_owner {
            self.release_dropping_gpu();
            return DestroyedOutcome::Finished { quit_after: None };
        }
        if let Some(outcome) = self.destroyed_retire_outcome(event_loop, window_existed) {
            return outcome;
        }
        finish_destroyed_core(FinishDestroyedState {
            life: &mut self.life,
            keep_running: self.keep_running,
            window_existed,
            closed_for_quit_cleanup: &mut self.closed_for_quit_cleanup,
            shared: &self.shared,
            native_handle: &self.native_handle,
            popup: &mut self.popup,
            file_dialog: &mut self.file_dialog,
            app: &mut *self.app,
            clipboard: &mut self.clipboard,
        })
    }

    fn destroyed_retire_outcome(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_existed: bool,
    ) -> Option<DestroyedOutcome> {
        if !should_retire_as_app_owner(
            crate::quit::quitting(),
            event_loop.exiting(),
            self.keep_running,
            self.retired_app_owner,
            self.app.has_live_shared_peers(),
        ) {
            return None;
        }
        let run_close = self.life.closes(self.keep_running, window_existed)
            && !self.closed_for_quit_cleanup;
        self.app.keys_lost();
        self.app.rt_mut().reset_window_focus();
        self.app.rt_mut().minimize_step(MinimizeEvent::Lost);
        self.app.rt_mut().cancel_timer_frame();
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.cancel_registered_sheets();
        self.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
        self.app.rt_mut().cancel_pointer();
        if run_close {
            self.app.rt_mut().cancel_pending_pastes();
            self.app.run_on_close();
            self.clipboard.flush_core(self.app.rt_mut());
        }
        let quit_after = self.app.rt_mut().shell_request.take().and_then(Shell::after);
        self.retire_as_app_owner(true);
        Some(DestroyedOutcome::Finished { quit_after })
    }

    /// Retires a closing or destroyed primary window while peer windows keep the app alive:
    /// removes its taskbar entry, tears down its native window and GPU resources, and releases
    /// its main-host slot without finishing `life` or closing the shared app state.
    #[doc(hidden)]
    pub fn retire_as_app_owner(&mut self, already_destroyed: bool) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(window) = self.native_handle.native_window() {
            crate::window::shell_hooks::taskbar_remove_window(&window);
        }
        self.retired_app_owner = true;
        self.closed_for_quit_cleanup = true;
        let was_main = std::mem::replace(&mut self.keeps_loop, false);
        self.first_present.cancel();
        self.shutdown_stall_present();
        self.stop_showing();
        self.wind_down();
        self.app.rt_mut().set_window_key(None);
        self.app.clear_menu_focus();
        #[cfg(target_os = "macos")]
        let pending_hide = !already_destroyed && self.win.as_ref().is_some_and(|w| {
            use winit::platform::macos::WindowExtMacOS;
            w.window.has_pending_hide()
        });
        #[cfg(not(target_os = "macos"))]
        let pending_hide = {
            let _ = already_destroyed;
            false
        };
        if pending_hide {
            self.release_on_hide();
        } else {
            // Release before marking the handle closed so `on_window_released` runs while the
            // handle still reflects the window being released, matching normal close teardown.
            self.release_dropping_gpu();
        }
        self.native_handle.mark_closed(None);
        if was_main {
            crate::quit::cleanup::on_main_host_finished();
        }
    }
}
