//! Programmatic `Shell::Quit` (`Tx::quit()`), cross-platform `QuitConsentState`
//! (`Tx::request_quit*`, `Tx::request_relaunch*`, `Tx::cancel_quit`, `AppHandle::request_quit*`,
//! `AppHandle::request_quit_then`, `AppHandle::cancel_quit`, last-main-window `CloseRequested`),
//! and bounded `App::on_quit_cleanup` lifecycle for non-`--desktop` headless [`WindowPool`] runs.

use std::sync::Arc;
use std::time::Duration;

use crate::app::QuitDecisionCallback;
use crate::app::HandleQuitConsent;
use crate::desktop::displays::VirtualDesktop;
use crate::quit::QuitConsentTx;
use crate::el::Shell;
use crate::quit::cleanup::CleanupBarrier;
use crate::quit::request::{
    ConsentAction, ConsentEffect, ConsentEvent, ConsentToken, QuitConsentState,
    step as consent_step,
};
use crate::quit::{After, ScopedQuit, with_scoped_quit};
use crate::tooling::Args;
use crate::{CloseResponse, QuitReason, QuitResponse};

use super::{HeadlessWake, HostedWindow, WindowPool};

/// Explicit quit and cleanup phase for a headless [`WindowPool`].
#[derive(Default)]
#[doc(hidden)] pub enum PoolQuit {
    #[default]
    Running,
    /// `on_quit` and every registered live `on_quit_cleanup` hook ran once; waiting for the shared
    /// [`CleanupBarrier`], virtual deadline `t >= deadline`, or a `SessionEnd` quit request.
    WaitingCleanup {
        barrier: Arc<CleanupBarrier>,
        deadline: f64,
    },
    /// Every hosted window has been hidden and finished; the headless frame loop exits cleanly.
    Exited,
}

impl Drop for PoolQuit {
    fn drop(&mut self) {
        if let Self::WaitingCleanup { barrier, .. } = self {
            barrier.close();
        }
    }
}

/// Per-`WindowPool` quit-consent driver backed by the shared [`QuitConsentState`] machine so
/// parallel headless tests stay isolated from process-wide globals.
#[doc(hidden)] pub struct PoolConsent {
    state: QuitConsentState,
    next_token: u64,
    callbacks: Vec<(ConsentToken, QuitDecisionCallback)>,
    quit_after: After,
    quit_reason: Option<QuitReason>,
}

impl Default for PoolConsent {
    fn default() -> Self {
        Self {
            state: QuitConsentState::Idle,
            next_token: 0,
            callbacks: Vec::new(),
            quit_after: After::Exit,
            quit_reason: None,
        }
    }
}

impl PoolConsent {
    fn register(&mut self, cb: QuitDecisionCallback) -> ConsentToken {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = ConsentToken(self.next_token);
        self.callbacks.push((token, cb));
        token
    }

    fn resolve(&mut self, token: ConsentToken, allow: bool) {
        if let Some(idx) = self.callbacks.iter().position(|(t, _)| *t == token) {
            let (_, cb) = self.callbacks.swap_remove(idx);
            cb.resolve(allow);
        }
    }

    fn reset(&mut self) {
        let effects = consent_step(&mut self.state, ConsentEvent::Reset);
        for effect in effects {
            if let ConsentEffect::ResolveToken { token, allow } = effect {
                self.resolve(token, allow);
            }
        }
        for (_, cb) in self.callbacks.drain(..) {
            cb.resolve(false);
        }
    }

    fn on_os_session_end(&mut self) {
        let effects = consent_step(&mut self.state, ConsentEvent::OsSessionEnd);
        for effect in effects {
            if let ConsentEffect::ResolveToken { token, allow } = effect {
                self.resolve(token, allow);
            }
        }
    }
}

impl Drop for PoolConsent {
    fn drop(&mut self) {
        self.reset();
    }
}

impl HostedWindow {
    #[doc(hidden)] pub fn run_quit_request(&mut self, reason: QuitReason) -> QuitResponse {
        let resp = self.app.run_quit_request(reason);
        if resp == QuitResponse::Quit {
            self.quit_hook_ran = true;
        }
        resp
    }

    #[doc(hidden)] pub fn run_on_quit_once(&mut self) {
        if self.quit_hook_ran || self.finished() {
            return;
        }
        self.quit_hook_ran = true;
        self.app.run_on_quit();
    }

    #[doc(hidden)] pub fn finish_for_quit(&mut self) {
        self.on_ready = None;
        self.hide();
        self.app.cancel_popups();
        self.app.cancel_file_dialogs();
        self.app.cancel_shares();
        self.app.cancel_auth_sessions();
        self.app.cancel_user_presence();
        self.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
        self.app.rt_mut().shell_request = None;
        let _ = self.app.rt_mut().take_quit_consent();
        let _ = self.app.rt_mut().take_user_close_request();
        if !self.life.finished() {
            self.app.release_compositor_gpu();
        }
        self.life.finish();
    }
}

impl WindowPool {
    /// `true` once an accepted quit has started (`WaitingCleanup` or `Exited`).
    #[doc(hidden)] pub fn quitting(&self) -> bool {
        !matches!(self.quit, PoolQuit::Running)
    }

    /// `true` while awaiting outstanding `App::on_quit_cleanup` tokens or their shared timeout.
    #[doc(hidden)] pub fn cleanup_waiting(&self) -> bool {
        matches!(self.quit, PoolQuit::WaitingCleanup { .. })
    }

    /// `true` once all hosted windows have finished for quit and the headless loop should exit.
    #[doc(hidden)] pub fn exited(&self) -> bool {
        matches!(self.quit, PoolQuit::Exited)
    }

    /// Virtual-time deadline (`seconds`) of an active `on_quit_cleanup` wait, if any.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn cleanup_deadline(&self) -> Option<f64> {
        match self.quit {
            PoolQuit::WaitingCleanup { deadline, .. } => Some(deadline),
            PoolQuit::Running | PoolQuit::Exited => None,
        }
    }

    #[doc(hidden)] pub fn has_quit_request_hooks(&self) -> bool {
        self.windows
            .iter()
            .any(|w| !w.finished() && w.app.has_quit_request())
    }

    #[doc(hidden)] pub fn live_main_windows(&self) -> usize {
        self.windows
            .iter()
            .filter(|w| !w.finished() && !w.keep_running)
            .count()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn consent_state(&self) -> QuitConsentState {
        self.consent.state
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn quit_after(&self) -> After {
        self.consent.quit_after
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn quit_reason(&self) -> Option<QuitReason> {
        self.consent.quit_reason
    }

    /// Begins a quit across all live hosted windows (`Tx::quit()` bypasses `on_quit_request` and
    /// skips `on_close`), running `on_quit` once per live window followed by any registered
    /// `on_quit_cleanup` hooks on non-`SessionEnd` quits. Repeated interactive quits coalesce
    /// without re-running hooks or extending an active deadline; `SessionEnd` cuts an active wait
    /// short immediately.
    #[doc(hidden)] pub fn begin_quit(&mut self, reason: QuitReason, now_t: f64) {
        self.begin_quit_with_after(After::Exit, reason, now_t);
    }

    #[doc(hidden)] pub fn begin_quit_with_after(
        &mut self,
        after: After,
        reason: QuitReason,
        now_t: f64,
    ) {
        let reason = self.consent.quit_reason.map_or(reason, |prev| prev.merge(reason));
        if reason.is_session_end() {
            self.consent.on_os_session_end();
        }
        self.consent.quit_after = self.consent.quit_after.max(after);
        self.consent.quit_reason = Some(reason);
        match &self.quit {
            PoolQuit::Exited => return,
            PoolQuit::WaitingCleanup { barrier, .. } => {
                if reason.is_session_end() {
                    barrier.close();
                    self.finish_quit();
                }
                return;
            }
            PoolQuit::Running => {}
        }

        let mut slots = Vec::new();
        let mut max_timeout = Duration::ZERO;
        if !reason.is_session_end() {
            for (i, w) in self.windows.iter().enumerate() {
                if !w.finished()
                    && let Some(timeout) = w.app.quit_cleanup_timeout()
                {
                    slots.push(i);
                    max_timeout = max_timeout.max(timeout);
                }
            }
        }

        if slots.is_empty() {
            with_scoped_quit(ScopedQuit::Quitting(reason), || {
                for w in &mut self.windows {
                    w.run_on_quit_once();
                }
            });
            self.finish_quit();
            return;
        }

        for w in &mut self.windows {
            if w.finished() {
                continue;
            }
            w.on_ready = None;
            w.app.cancel_popups();
            w.app.cancel_file_dialogs();
            w.app.cancel_shares();
            w.app.cancel_auth_sessions();
            w.app.cancel_user_presence();
            w.app.rt_mut().shell_request = None;
            let _ = w.app.rt_mut().take_quit_consent();
            let _ = w.app.rt_mut().take_user_close_request();
            if !w.app.keep_visible_during_quit_cleanup() {
                w.hide();
            }
        }
        self.settle_active();

        let barrier = CleanupBarrier::new(slots.len(), Some(self.wake.waker()));
        let tokens = barrier.tokens(slots.len());
        let deadline = now_t + max_timeout.as_secs_f64();
        self.quit = PoolQuit::WaitingCleanup {
            barrier: Arc::clone(&barrier),
            deadline,
        };
        with_scoped_quit(ScopedQuit::Quitting(reason), || {
            for w in &mut self.windows {
                w.run_on_quit_once();
            }
            for (slot, token) in slots.into_iter().zip(tokens) {
                if let Some(w) = self.windows.get_mut(slot)
                    && !w.finished()
                {
                    w.app.run_on_quit_cleanup(token);
                }
            }
        });
        self.poll_quit_cleanup(now_t);
    }

    /// Checks whether an active `on_quit_cleanup` wait completed (`remaining == 0`, winning ties)
    /// or reached its virtual deadline `now_t >= deadline`. Returns `true` when the pool finishes
    /// exiting on this call.
    #[doc(hidden)] pub fn poll_quit_cleanup(&mut self, now_t: f64) -> bool {
        let PoolQuit::WaitingCleanup { barrier, deadline } = &self.quit else {
            return false;
        };
        if barrier.remaining() == 0 || now_t >= *deadline {
            barrier.close();
            self.finish_quit();
            return true;
        }
        false
    }

    fn finish_quit(&mut self) {
        self.quit = PoolQuit::Exited;
        self.consent.reset();
        self.pointer_captured = None;
        self.active = None;
        for w in &mut self.windows {
            w.finish_for_quit();
        }
    }

    fn apply_consent_effects(
        &mut self,
        effects: crate::machine::Effects<ConsentEffect>,
        now_t: f64,
    ) {
        let mut wake = false;
        let mut execute = None;
        let mut suppress_exit = false;
        for effect in effects {
            match effect {
                ConsentEffect::ResolveToken { token, allow } => {
                    self.consent.resolve(token, allow);
                }
                ConsentEffect::WakeLoop => wake = true,
                ConsentEffect::ExecuteAction { reason, action } => execute = Some((reason, action)),
                ConsentEffect::SuppressExit => suppress_exit = true,
                ConsentEffect::ReturnMacNow
                | ConsentEffect::WakeAndReturnMacLater
                | ConsentEffect::ReturnMacLater
                | ConsentEffect::ScheduleMacReply
                | ConsentEffect::SendMacReply { .. } => {}
            }
        }
        if wake {
            self.run_consent_asking(now_t);
            return;
        }
        if let Some((reason, action)) = execute
            && !suppress_exit
        {
            match action {
                ConsentAction::Exit => self.begin_quit_with_after(After::Exit, reason, now_t),
                ConsentAction::Relaunch => {
                    self.begin_quit_with_after(After::Relaunch, reason, now_t);
                }
                ConsentAction::CloseLastWindow { slot } => {
                    self.finish_last_window_close(slot, reason, now_t);
                }
                ConsentAction::Handoff { .. } => {}
            }
        }
    }

    fn finish_last_window_close(&mut self, slot: usize, reason: QuitReason, now_t: f64) {
        if let Some(w) = self.windows.get_mut(slot)
            && !w.finished()
        {
            // Preserve `on_close` -> `on_quit` -> `on_quit_cleanup` ordering:
            // run `on_close` first, then start quit while `w` is still alive for `on_quit` and
            // `on_quit_cleanup`.
            w.app.run_on_close();
            if !w.app.keep_visible_during_quit_cleanup() {
                w.hide();
            }
        }
        self.begin_quit_with_after(After::Exit, reason, now_t);
    }

    fn run_consent_asking(&mut self, now_t: f64) {
        let Some((reason, _, _)) = self.consent.state.asking() else {
            return;
        };
        let mut deferred = false;
        for i in 0..self.windows.len() {
            if self.windows[i].finished() {
                continue;
            }
            let (resp, hook_shell, hook_consent) = {
                let w = &mut self.windows[i];
                let prev_shell = w.app.rt_mut().shell_request.take();
                let prev_consent = w.app.rt_mut().take_quit_consent();
                let resp = w.app.ask_quit_request(reason);
                let hook_shell = w.app.rt_mut().shell_request.take();
                let hook_consent = w.app.rt_mut().take_quit_consent();
                w.app.rt_mut().shell_request = prev_shell;
                if let Some(prev) = prev_consent {
                    w.app.rt_mut().quit_consent = Some(prev);
                }
                (resp, hook_shell, hook_consent)
            };
            let mut hook_called_quit = false;
            if let Some(shell @ (Shell::Quit | Shell::Relaunch)) = hook_shell {
                hook_called_quit = true;
                let after = shell.after().unwrap_or(After::Exit);
                self.handle_programmatic_quit(after, now_t);
                if self.consent.state.asking().is_none() {
                    return;
                }
            }
            if matches!(hook_consent, Some(QuitConsentTx::Cancel)) {
                self.cancel_quit();
                return;
            }
            if !hook_called_quit && resp == Some(QuitResponse::Defer) {
                deferred = true;
                break;
            }
        }
        let effects = consent_step(&mut self.consent.state, ConsentEvent::Decided { allow: !deferred });
        self.apply_consent_effects(effects, now_t);
    }

    /// Processes an unconditional programmatic quit (`Tx::quit`, `AppHandle::quit`,
    /// `AppHandle::relaunch`) through `QuitConsentState`, preserving deferred `Handoff` chaining,
    /// `HandoffApproved` `QuitReason`, and `PendingRelaunch` upgrades.
    #[doc(hidden)] pub fn handle_programmatic_quit(&mut self, after: After, now_t: f64) {
        let effects = consent_step(&mut self.consent.state, ConsentEvent::ProgrammaticQuit { after });
        if effects.is_empty() {
            self.begin_quit_with_after(after, QuitReason::User, now_t);
            return;
        }
        self.apply_consent_effects(effects, now_t);
    }

    /// Processes a consent-gated `Tx::request_quit*`, `Tx::request_relaunch*`, or `Tx::cancel_quit`.
    #[doc(hidden)] pub fn handle_tx_consent(
        &mut self,
        consent: QuitConsentTx,
        now_t: f64,
    ) {
        match consent {
            QuitConsentTx::Request { after, reason } => {
                let has_hooks = self.has_quit_request_hooks();
                let quitting = self.quitting();
                let effects = consent_step(
                    &mut self.consent.state,
                    ConsentEvent::AppQuitRequested {
                        has_hooks,
                        quitting,
                        reason,
                        action: ConsentAction::from_after(after),
                    },
                );
                self.apply_consent_effects(effects, now_t);
            }
            QuitConsentTx::Cancel => self.cancel_quit(),
        }
    }

    /// Processes a consent-gated `AppHandle::request_quit*`, `AppHandle::request_quit_then`, or
    /// `AppHandle::cancel_quit`.
    #[doc(hidden)] pub fn handle_app_consent(
        &mut self,
        consent: HandleQuitConsent,
        now_t: f64,
    ) {
        match consent {
            HandleQuitConsent::Request { after, reason } => {
                self.handle_tx_consent(QuitConsentTx::Request { after, reason }, now_t);
            }
            HandleQuitConsent::Handoff { reason, on_decision } => {
                let has_hooks = self.has_quit_request_hooks();
                let quitting = self.quitting();
                let token = self.consent.register(on_decision);
                let effects = consent_step(
                    &mut self.consent.state,
                    ConsentEvent::AppQuitRequested {
                        has_hooks,
                        quitting,
                        reason,
                        action: ConsentAction::Handoff { token },
                    },
                );
                self.apply_consent_effects(effects, now_t);
            }
            HandleQuitConsent::Cancel => self.cancel_quit(),
        }
    }

    /// Cancels any pending deferred quit or approved handoff in this headless pool.
    #[doc(hidden)] pub fn cancel_quit(&mut self) {
        let effects = consent_step(&mut self.consent.state, ConsentEvent::CancelQuit);
        for effect in effects {
            if let ConsentEffect::ResolveToken { token, allow } = effect {
                self.consent.resolve(token, allow);
            }
        }
    }

    /// Handles a close request on `slot`: runs `on_close_request` first; if allowed and `slot` is
    /// the last main window while `on_quit_request` hooks exist, routes through
    /// `QuitConsentState` (`ConsentAction::CloseLastWindow { slot }`), preserving
    /// `on_close` -> `on_quit` -> `on_quit_cleanup` ordering. Closing 1 of 2+ main windows skips
    /// `on_quit_request`.
    #[doc(hidden)] pub fn close_requested_at(&mut self, slot: usize, now_t: f64) {
        if self.quitting() {
            return;
        }
        let keep_running = {
            let Some(w) = self.windows.get_mut(slot) else {
                return;
            };
            if !w.life.closes(w.keep_running, true) {
                return;
            }
            if w.app.ask_close_request() == CloseResponse::Defer {
                return;
            }
            w.keep_running
        };
        let is_last_main = !keep_running && self.live_main_windows() == 1;
        if is_last_main && self.has_quit_request_hooks() {
            let effects = consent_step(
                &mut self.consent.state,
                ConsentEvent::AppQuitRequested {
                    has_hooks: true,
                    quitting: false,
                    reason: QuitReason::User,
                    action: ConsentAction::CloseLastWindow { slot },
                },
            );
            self.apply_consent_effects(effects, now_t);
            return;
        }
        if let Some(w) = self.windows.get_mut(slot) {
            w.close();
        }
    }

    /// Dispatches a scripted `Kind::QuitRequest` across live windows while respecting an active
    /// `on_quit_cleanup` phase and any `Tx::quit()` called inside `on_quit_request` / `on_quit`.
    /// Returns `true` when all live windows accepted the quit (or a hook issued `Tx::quit()`),
    /// and `false` when a window deferred or a quit was already in progress.
    #[doc(hidden)] pub fn handle_quit_request(
        &mut self,
        reason: QuitReason,
        now_t: f64,
    ) -> bool {
        if reason.is_session_end() {
            self.consent.on_os_session_end();
        }
        if self.quitting() {
            if reason.is_session_end() {
                self.begin_quit(reason, now_t);
            }
            return false;
        }
        let mut quit_triggered = false;
        let mut deferred = false;
        for w in &mut self.windows {
            if w.finished() {
                continue;
            }
            let prev_shell = w.app.rt_mut().shell_request.take();
            let resp = w.run_quit_request(reason);
            let hook_shell = w.app.rt().shell_request;
            if hook_shell == Some(Shell::Quit) {
                w.app.rt_mut().shell_request = prev_shell;
                quit_triggered = true;
                break;
            }
            w.app.rt_mut().shell_request = prev_shell.max(hook_shell);
            if resp == QuitResponse::Defer {
                deferred = true;
                break;
            }
        }
        if quit_triggered {
            self.begin_quit(reason, now_t);
            return true;
        }
        if !deferred {
            self.consent.quit_reason = Some(match self.consent.quit_reason {
                Some(prev) => prev.merge(reason),
                None => reason,
            });
            return true;
        }
        false
    }

    fn force_finish_cleanup(&mut self) {
        if let PoolQuit::WaitingCleanup { barrier, .. } = &self.quit {
            barrier.close();
        }
        self.finish_quit();
    }

    /// Runs any pending `on_quit` and `on_quit_cleanup` hooks across live windows and waits on the
    /// wall clock up to the active cleanup barrier's remaining deadline before a headless session
    /// returns. Idempotent once `self.exited()`, preserves any already-active deadline, and counts
    /// synchronous `on_quit` / `on_quit_cleanup` work against the timeout budget.
    #[doc(hidden)] pub fn shutdown_for_exit(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        now_t: f64,
    ) {
        if self.exited() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = crate::time::now();
        let was_quitting = self.quitting();
        let base_t = if now_t.is_finite() { now_t } else { 0.0 };
        if !was_quitting {
            let reason = self.consent.quit_reason.unwrap_or(QuitReason::User);
            self.begin_quit(reason, base_t);
        }
        if !self.cleanup_waiting() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Never revive or extend an already-active cleanup deadline when given a non-finite
            // clock value (`+inf`, `NaN`, or `-inf`).
            if was_quitting && !now_t.is_finite() {
                self.force_finish_cleanup();
                return;
            }
            let Some(deadline) = self.cleanup_deadline() else {
                return;
            };
            let budget_s = deadline - base_t;
            if !budget_s.is_finite() || budget_s <= 0.0 {
                self.force_finish_cleanup();
                return;
            }
            let wake = self.wake.clone();
            let step_s = super::super::AWAIT_KEY_POLL_STEP.as_secs_f64();
            loop {
                let elapsed = started.elapsed().as_secs_f64();
                let cur_t = base_t + elapsed;
                self.drain_all(args, desktop, cur_t, None).ok();
                if self.exited() {
                    return;
                }
                if budget_s - elapsed <= 0.0 {
                    self.force_finish_cleanup();
                    return;
                }
                for w in &mut self.windows {
                    if !w.finished() {
                        w.app.frame(0.0);
                    }
                }
                self.poll_quit_cleanup(base_t + started.elapsed().as_secs_f64());
                if !self.cleanup_waiting() {
                    return;
                }
                let remaining_s = budget_s - started.elapsed().as_secs_f64();
                if !remaining_s.is_finite() || remaining_s <= 0.0 {
                    self.force_finish_cleanup();
                    return;
                }
                let wait = Duration::try_from_secs_f64(remaining_s.min(step_s))
                    .unwrap_or(Duration::ZERO);
                if wait.is_zero() {
                    self.force_finish_cleanup();
                    return;
                }
                wake.wait_timeout(wait);
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = was_quitting;
            self.drain_all(args, desktop, base_t, None).ok();
            self.poll_quit_cleanup(base_t);
            if self.cleanup_waiting() {
                self.force_finish_cleanup();
            }
        }
    }

    /// Waits on the wall clock for `--realtime` frame `k`, waking early to drain updates/requests
    /// and stopping immediately if the app exits via `Tx::quit()` or an active `on_quit_cleanup`
    /// barrier completes or reaches its deadline before `frame_deadline`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn wait_realtime_frame(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        wall: crate::time::Instant,
        real_t: f64,
        k: usize,
        early_place: &mut Option<crate::windows::PlaceRequest>,
    ) -> Result<(), crate::tooling::StartError> {
        let frame_deadline = Duration::try_from_secs_f64(real_t)
            .ok()
            .and_then(|wait| wall.checked_add(wait))
            .ok_or_else(|| {
                crate::tooling::StartError::Headless(format!(
                    "--realtime frame {k}: {real_t} s is beyond the clock"
                ))
            })?;
        let wake = self.wake.clone();
        loop {
            let cleanup_t = self.cleanup_deadline();
            let cleanup_deadline = cleanup_t
                .and_then(|t| Duration::try_from_secs_f64(t).ok())
                .and_then(|wait| wall.checked_add(wait));
            let target = cleanup_deadline.map_or(frame_deadline, |cd| cd.min(frame_deadline));
            let remaining = target.saturating_duration_since(crate::time::now());
            if remaining.is_zero() {
                if let (Some(ct), Some(cd)) = (cleanup_t, cleanup_deadline)
                    && cd <= frame_deadline
                {
                    self.poll_quit_cleanup(ct);
                }
                return Ok(());
            }
            if wake.wait_timeout(remaining) {
                let wake_t = wall.elapsed().as_secs_f64().min(real_t);
                if let Some(place) = self.drain_all(args, desktop, wake_t, Some(k))? {
                    *early_place = Some(place);
                }
                if self.exited() {
                    return Ok(());
                }
            }
        }
    }
}

/// Runs `on_quit` and bounded `on_quit_cleanup` for standalone [`HostedWindow`]s exiting outside
/// a [`WindowPool`] (such as `--plan` or a mid-batch `into_headless` failure). Returns
/// immediately when `windows` is empty.
#[doc(hidden)] pub fn shutdown_hosted_windows(
    windows: Vec<HostedWindow>,
    args: &Args,
    scale: f32,
    dark: bool,
    wake: HeadlessWake,
) {
    if windows.is_empty() {
        return;
    }
    let z = (0..windows.len()).collect();
    let desktop = VirtualDesktop::single(f64::from(scale));
    let mut pool = WindowPool {
        windows,
        z,
        active: None,
        pointer_captured: None,
        popup_pointer: Default::default(),
        capture: None,
        target_key: None,
        scale,
        dark,
        wake,
        clipboard: rune_transfer::clipboard::memory(),
        script_prefs: Default::default(),
        quit: PoolQuit::default(),
        consent: PoolConsent::default(),
    };
    pool.shutdown_for_exit(args, &desktop, 0.0);
}
