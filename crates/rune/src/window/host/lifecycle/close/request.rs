//! Native and programmatic close requests and application quit hooks.

use super::{ActiveEventLoop, CloseDecision, Host, Life, Shell, WindowApp, close_request_core, quit_request_core};

impl Host {
    /// Handles a native `WindowEvent::CloseRequested`. Runs [`crate::App::on_close_request`] inside a
    /// normal update transaction before hiding the window or changing `Life`/`FirstFrame`;
    /// `CloseResponse::Defer` keeps the window open, applies any `Tx` requests made in the hook,
    /// and schedules a redraw (or covered frame / pending wakes).
    pub(in crate::window) fn close_requested(&mut self, event_loop: &ActiveEventLoop) {
        self.close_requested_with_native_dialogs(event_loop, true);
    }

    pub(in crate::window::host::lifecycle) fn close_requested_with_native_dialogs(&mut self, event_loop: &ActiveEventLoop, native_dialogs: bool) {
        if crate::quit::cleanup::is_active()
            && (self.closed_for_quit_cleanup || self.app.keep_visible_during_quit_cleanup())
        {
            return;
        }
        let closes = self.closes();
        let decision = close_request_core(
            &mut *self.app,
            &mut self.clipboard,
            closes,
            event_loop.exiting(),
            &mut self.ends_app,
        );
        match decision {
            CloseDecision::Close => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                self.cancel_wayland_flash();
                self.close(event_loop);
            }
            CloseDecision::Defer => {
                self.shell_with_native_dialogs(event_loop, native_dialogs);
                if self.life.finished() || event_loop.exiting() || self.gpu_loss_failed() {
                    return;
                }
                if let Some(w) = self.shown_win() {
                    if !self.life.covered() && !w.minimized() {
                        w.request_redraw();
                    } else {
                        let _guard = (!native_dialogs).then(crate::compose::suppress_offscreen_dialogs);
                        self.covered_frame();
                        self.shell_with_native_dialogs(event_loop, native_dialogs);
                    }
                } else {
                    self.app.rt_mut().schedule_pending_wakes();
                }
            }
        }
    }

    /// Handles an OS application-level quit request on this host. Runs [`crate::App::on_quit_request`]
    /// inside a normal update transaction, applies any `Tx` shell requests (for example `Tx::quit`
    /// or `Tx::show_window`), and on `QuitResponse::Defer` requests a redraw (or covered frame /
    /// pending wakes) so a confirmation dialog draws immediately once AppKit leaves modal mode.
    pub(in crate::window) fn quit_request_in_turn(&mut self, event_loop: &ActiveEventLoop, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let response = quit_request_core(
            &mut *self.app,
            &mut self.clipboard,
            self.life.finished(),
            event_loop.exiting(),
            reason,
        )?;
        self.shell(event_loop);
        if response == crate::QuitResponse::Defer
            && !self.life.finished()
            && !event_loop.exiting()
            && !crate::quit::quitting()
            && !crate::quit::cleanup::has_pending_quit()
        {
            if let Some(w) = self.shown_win() {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                    self.shell(event_loop);
                }
            } else {
                self.app.rt_mut().schedule_pending_wakes();
            }
        }
        Some(response)
    }

    /// Runs `App::on_quit_cleanup` inside a normal update transaction, flushes clipboard
    /// updates, records any `Tx::relaunch` upgrade, and triggers a redraw (or covered frame /
    /// pending wakes) so a kept-visible progress window paints immediately.
    pub(in crate::window) fn quit_cleanup_hook_in_turn(
        &mut self,
        _event_loop: &ActiveEventLoop,
        cleanup: crate::QuitCleanup,
    ) {
        let (redraw, relaunch) =
            quit_cleanup_hook_core(&mut *self.app, &mut self.clipboard, self.life, cleanup);
        if relaunch {
            let reason = crate::quit::quit_reason().unwrap_or(crate::QuitReason::User);
            let _ = crate::quit::send(crate::quit::Event::Start {
                ending: false,
                after: crate::quit::After::Relaunch,
                reason,
            });
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        if redraw {
            if let Some(w) = self.shown_win() {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                }
            } else {
                self.app.rt_mut().schedule_pending_wakes();
            }
        } else if !self.life.finished() {
            self.app.rt_mut().schedule_pending_wakes();
        }
    }

    /// Programmatic window close (`WindowHandle::close`, `AppHandle::close`, `Tx::close_window`):
    /// defers on Wayland while an opted-in, non-latched `flash(true)` wait is still pending.
    pub(in crate::window) fn close_programmatic(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.try_defer_close_for_wayland_flash(event_loop) {
            return;
        }
        self.close(event_loop);
    }
}

/// Pure policy deciding whether `Host::close` defers hiding and destroying the last main window
/// so it can stay visible rendering `App::on_quit_cleanup` progress UI.
pub(in crate::window) const fn should_defer_close_for_quit_cleanup(
    quitting: bool,
    already_closed_for_cleanup: bool,
    keep_running: bool,
    keeps_loop: bool,
    keep_visible_during_quit_cleanup: bool,
    hold_last_window_visible: bool,
) -> bool {
    !quitting
        && !already_closed_for_cleanup
        && !keep_running
        && keeps_loop
        && keep_visible_during_quit_cleanup
        && hold_last_window_visible
}

/// Runs a window's `App::on_quit_cleanup` with its completion token, flushes clipboard requests
/// made there, and returns `(should_redraw, requested_relaunch)`.
pub(in crate::window) fn quit_cleanup_hook_core(
    app: &mut dyn WindowApp,
    clipboard: &mut crate::clipboard::Client,
    life: Life,
    cleanup: crate::QuitCleanup,
) -> (bool, bool) {
    if !app.run_on_quit_cleanup(cleanup) {
        return (false, false);
    }
    clipboard.flush_core(app.rt_mut());
    let relaunch = app
        .rt_mut()
        .shell_request
        .take()
        .and_then(Shell::after)
        == Some(crate::quit::After::Relaunch);
    (life.shown(), relaunch)
}
