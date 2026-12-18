//! Native and programmatic close requests and application quit hooks.

use crate::window::DriverBridge;

use super::{ActiveEventLoop, CloseDecision, Host, Life, Shell, WindowApp, close_request_core, quit_request_core};

impl Host {
    /// Handles a native `WindowEvent::CloseRequested`. Runs [`crate::App::on_close_request`] inside a
    /// normal update transaction before hiding the window or changing `Life`/`FirstFrame`;
    /// `CloseResponse::Defer` keeps the window open, applies any `Tx` requests made in the hook,
    /// and schedules a redraw (or covered frame / pending wakes).
    #[doc(hidden)] pub fn close_requested(&mut self, event_loop: &ActiveEventLoop) {
        self.close_requested_with_native_dialogs(event_loop, true);
    }

    #[doc(hidden)] pub fn close_requested_with_native_dialogs(&mut self, event_loop: &ActiveEventLoop, native_dialogs: bool) {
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
                if closes
                    && self.app.rt().shell_request.is_none()
                    && should_ask_quit_consent_on_last_window_close(
                        crate::quit::quitting(),
                        event_loop.exiting(),
                        self.keep_running,
                        self.keeps_loop,
                        crate::quit::cleanup::live_main_hosts(),
                        crate::quit::has_quit_request_hooks(),
                    )
                {
                    self.ends_app = false;
                    self.clipboard.flush_core(self.app.rt_mut());
                    if crate::quit::request_last_window_close(self.slot) {
                        return;
                    }
                }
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

    /// Runs [`crate::App::on_quit_key`] inside a normal update transaction, flushes clipboard and
    /// `Tx` shell requests, and schedules redraws/pending wakes (for hold or linger timers).
    #[doc(hidden)]
    pub fn quit_key_in_turn(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: crate::QuitKeyEvent,
    ) -> Option<crate::QuitKeyResponse> {
        if self.life.finished() || event_loop.exiting() {
            return None;
        }
        let response = self.app.run_on_quit_key(event)?;
        self.clipboard.flush_core(self.app.rt_mut());
        self.shell(event_loop);
        if !self.life.finished() && !event_loop.exiting() && !crate::quit::quitting() {
            self.app.rt_mut().schedule_pending_wakes();
            if let Some(w) = self.shown_win() {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                    self.shell(event_loop);
                }
            }
        }
        Some(response)
    }

    /// Handles an OS application-level quit request on this host. Runs [`crate::App::on_quit_request`]
    /// inside a normal update transaction, applies any `Tx` shell requests (for example `Tx::quit`
    /// or `Tx::show_window`), and on `QuitResponse::Defer` requests a redraw (or covered frame /
    /// pending wakes) so a confirmation dialog draws immediately once AppKit leaves modal mode.
    #[doc(hidden)] pub fn quit_request_in_turn(&mut self, event_loop: &ActiveEventLoop, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let response = quit_request_core(
            &mut *self.app,
            &mut self.clipboard,
            self.life.finished(),
            event_loop.exiting(),
            reason,
        )?;
        let hook_called_quit = matches!(self.app.rt().shell_request, Some(Shell::Quit | Shell::Relaunch));
        self.shell(event_loop);
        let response = if hook_called_quit { crate::QuitResponse::Quit } else { response };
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
    #[doc(hidden)] pub fn quit_cleanup_hook_in_turn(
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
    #[doc(hidden)] pub fn close_programmatic(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.try_defer_close_for_wayland_flash(event_loop) {
            return;
        }
        self.close(event_loop);
    }

    /// Begins programmatic quit (`Windows::exiting` carries out its effects), cancels any open
    /// pop-up or file dialog (a tracking menu holds the event loop until it ends), and exits the
    /// event loop unless suppressed.
    #[doc(hidden)] pub fn quit_from(&mut self, event_loop: &ActiveEventLoop, after: crate::quit::After) {
        self.quit_from_with_reason(event_loop, after, crate::QuitReason::User);
    }

    #[doc(hidden)] pub fn quit_from_with_reason(
        &mut self,
        event_loop: &ActiveEventLoop,
        after: crate::quit::After,
        reason: crate::QuitReason,
    ) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.try_defer_quit_for_wayland_flash(event_loop, after) {
            return;
        }
        let exit_now = crate::quit::request_programmatic_quit_with_reason(after, reason);
        if exit_now || crate::quit::quitting() || crate::quit::cleanup::has_pending_quit() {
            self.app.popup_cancel(&mut self.popup);
            self.app.file_dialog_cancel(&mut self.file_dialog);
            if crate::runtime::hooks::share_registered() { self.app.share_cancel(); }
            if crate::runtime::hooks::user_presence_registered() { self.app.user_presence_cancel(); }
        }
        if exit_now {
            event_loop.exit();
        }
    }

    #[doc(hidden)] pub fn apply_handle_quit_consent(
        &mut self,
        event_loop: &ActiveEventLoop,
        consent: crate::app::HandleQuitConsent,
    ) {
        match consent {
            crate::app::HandleQuitConsent::Request { after, reason } => {
                if let Some((merged_reason, merged_after)) =
                    crate::quit::request_app_quit(reason, after)
                {
                    self.quit_from_with_reason(event_loop, merged_after, merged_reason);
                }
            }
            crate::app::HandleQuitConsent::Handoff { reason, on_decision } => {
                if let Some(cb) = on_decision.into_inner() {
                    crate::quit::request_quit_then(reason, cb);
                }
            }
            crate::app::HandleQuitConsent::Cancel => {
                crate::quit::cancel_quit();
            }
        }
    }

    #[doc(hidden)] pub fn apply_tx_quit_consent(
        &mut self,
        event_loop: &ActiveEventLoop,
        consent: crate::quit::QuitConsentTx,
    ) {
        match consent {
            crate::quit::QuitConsentTx::Request { after, reason } => {
                if let Some((merged_reason, merged_after)) =
                    crate::quit::request_app_quit(reason, after)
                {
                    self.quit_from_with_reason(event_loop, merged_after, merged_reason);
                }
            }
            crate::quit::QuitConsentTx::Cancel => {
                crate::quit::cancel_quit();
            }
        }
    }
}

/// Pure policy deciding whether an allowed `WindowEvent::CloseRequested` on this host must
/// route through `App::on_quit_request` (`ConsentAction::CloseLastWindow`) before closing.
#[doc(hidden)] pub const fn should_ask_quit_consent_on_last_window_close(
    quitting: bool,
    exiting: bool,
    keep_running: bool,
    keeps_loop: bool,
    live_main_hosts: usize,
    has_quit_request_hooks: bool,
) -> bool {
    !quitting
        && !exiting
        && !keep_running
        && keeps_loop
        && live_main_hosts == 1
        && has_quit_request_hooks
}

/// Pure policy deciding whether `Host::close` defers hiding and destroying the last main window
/// so it can stay visible rendering `App::on_quit_cleanup` progress UI.
#[doc(hidden)] pub const fn should_defer_close_for_quit_cleanup(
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
#[doc(hidden)] pub fn quit_cleanup_hook_core(
    app: &mut dyn WindowApp,
    clipboard: &mut dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient,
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
