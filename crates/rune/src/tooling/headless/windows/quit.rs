//! Programmatic `Shell::Quit` (`Tx::quit()`) and bounded `App::on_quit_cleanup` lifecycle for
//! non-`--desktop` headless [`WindowPool`] runs.

use std::sync::Arc;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::quit::cleanup::CleanupBarrier;
use crate::quit::{ScopedQuit, with_scoped_quit};
#[cfg(not(target_arch = "wasm32"))]
use crate::tooling::Args;
use crate::{QuitReason, QuitResponse};

use super::{HostedWindow, WindowPool};

/// Explicit quit and cleanup phase for a headless [`WindowPool`].
#[derive(Default)]
pub(super) enum PoolQuit {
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

impl HostedWindow {
    pub(super) fn run_quit_request(&mut self, reason: QuitReason) -> QuitResponse {
        let resp = self.app.run_quit_request(reason);
        if resp == QuitResponse::Quit {
            self.quit_hook_ran = true;
        }
        resp
    }

    pub(super) fn run_on_quit_once(&mut self) {
        if self.quit_hook_ran || self.finished() {
            return;
        }
        self.quit_hook_ran = true;
        self.app.run_on_quit();
    }

    pub(super) fn finish_for_quit(&mut self) {
        self.on_ready = None;
        self.hide();
        self.app.cancel_popups();
        self.app.cancel_file_dialogs();
        self.app.cancel_shares();
        self.app.cancel_user_presence();
        self.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
        self.app.rt_mut().shell_request = None;
        let _ = self.app.rt_mut().take_user_close_request();
        if !self.life.finished() {
            self.app.release_compositor_gpu();
        }
        self.life.finish();
    }
}

impl WindowPool {
    /// `true` once an accepted quit has started (`WaitingCleanup` or `Exited`).
    pub(in crate::tooling::headless) fn quitting(&self) -> bool {
        !matches!(self.quit, PoolQuit::Running)
    }

    /// `true` while awaiting outstanding `App::on_quit_cleanup` tokens or their shared timeout.
    pub(in crate::tooling::headless) fn cleanup_waiting(&self) -> bool {
        matches!(self.quit, PoolQuit::WaitingCleanup { .. })
    }

    /// `true` once all hosted windows have finished for quit and the headless loop should exit.
    pub(in crate::tooling::headless) fn exited(&self) -> bool {
        matches!(self.quit, PoolQuit::Exited)
    }

    /// Virtual-time deadline (`seconds`) of an active `on_quit_cleanup` wait, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::tooling::headless) fn cleanup_deadline(&self) -> Option<f64> {
        match self.quit {
            PoolQuit::WaitingCleanup { deadline, .. } => Some(deadline),
            PoolQuit::Running | PoolQuit::Exited => None,
        }
    }

    /// Begins a quit across all live hosted windows (`Tx::quit()` bypasses `on_quit_request` and
    /// skips `on_close`), running `on_quit` once per live window followed by any registered
    /// `on_quit_cleanup` hooks on non-`SessionEnd` quits. Repeated interactive quits coalesce
    /// without re-running hooks or extending an active deadline; `SessionEnd` cuts an active wait
    /// short immediately.
    pub(in crate::tooling::headless) fn begin_quit(&mut self, reason: QuitReason, now_t: f64) {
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
            w.app.cancel_user_presence();
            w.app.rt_mut().shell_request = None;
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
    pub(in crate::tooling::headless) fn poll_quit_cleanup(&mut self, now_t: f64) -> bool {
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
        self.pointer_captured = None;
        self.active = None;
        for w in &mut self.windows {
            w.finish_for_quit();
        }
    }

    /// Dispatches a scripted `Kind::QuitRequest` across live windows while respecting an active
    /// `on_quit_cleanup` phase and any `Tx::quit()` called inside `on_quit_request` / `on_quit`.
    /// Returns `true` when all live windows accepted the quit (or a hook issued `Tx::quit()`),
    /// and `false` when a window deferred or a quit was already in progress.
    pub(in crate::tooling::headless) fn handle_quit_request(
        &mut self,
        reason: QuitReason,
        now_t: f64,
    ) -> bool {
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
        !deferred
    }

    /// Waits on the wall clock for `--realtime` frame `k`, waking early to drain updates/requests
    /// and stopping immediately if the app exits via `Tx::quit()` or an active `on_quit_cleanup`
    /// barrier completes or reaches its deadline before `frame_deadline`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::tooling::headless) fn wait_realtime_frame(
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
