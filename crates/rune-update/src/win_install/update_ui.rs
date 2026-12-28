//! OS-independent phase and reopen state controller for the Windows `--apply-update` progress
//! window. Used directly by `windows::progress_ui` and unit-tested cross-platform.

#![forbid(unsafe_code)]

use super::ui::{InstallUiText, ProgressWindow};

/// Outcome of attempting to reopen the previous install after a failed update swap/launch.
pub(crate) enum ReopenTarget<C> {
    NotRequested,
    Spawned(C),
    Failed,
}

struct ActiveUpdateUi<C> {
    app_name: String,
    ui: InstallUiText,
    window: Option<ProgressWindow>,
    restored: bool,
    pending_reopen: Option<C>,
}

/// Manages phase updates and deferred post-unlock reopen waiting for an optional
/// [`ProgressWindow`]. No-op when disabled.
pub(crate) struct UpdateProgressController<C>(Option<ActiveUpdateUi<C>>);

impl<C> UpdateProgressController<C> {
    pub(crate) fn disabled() -> Self {
        Self(None)
    }

    pub(crate) fn active(
        app_name: String,
        ui: InstallUiText,
        window: Option<ProgressWindow>,
    ) -> Self {
        Self(Some(ActiveUpdateUi {
            app_name,
            ui,
            window,
            restored: false,
            pending_reopen: None,
        }))
    }

    pub(crate) fn set_closing(&self) {
        if let Some(ref active) = self.0
            && let Some(ref w) = active.window
        {
            w.set_phase(active.ui.resolved_closing(&active.app_name), None);
        }
    }

    pub(crate) fn set_updating(&self) {
        if let Some(ref active) = self.0
            && let Some(ref w) = active.window
        {
            w.set_phase(active.ui.resolved_updating(&active.app_name), None);
        }
    }

    pub(crate) fn set_starting(&self) {
        if let Some(ref active) = self.0
            && let Some(ref w) = active.window
        {
            w.set_phase(active.ui.resolved_starting(&active.app_name), None);
        }
    }

    pub(crate) fn record_publish_failure(&mut self, restored: bool) {
        if let Some(ref mut active) = self.0 {
            active.restored = restored;
        }
    }

    pub(crate) fn close(&mut self) {
        if let Some(ref mut active) = self.0 {
            active.pending_reopen = None;
            active.window = None;
        }
    }

    /// Updates status for a rollback or failure reopen and keeps `pending_reopen` whenever a
    /// `ProgressWindow` handle is live (including during its 500 ms grace period):
    /// - If the reopened app draws before 500 ms, `finish_after_unlock` drops the window inside
    ///   the grace period without flashing.
    /// - If the reopened app takes > 500 ms to cold-start after a fast rollback, the window opens
    ///   showing `"Previous <App> was restored."` (or `"Starting <App>..."` when the install was
    ///   unchanged) until the reopened app becomes visible.
    pub(crate) fn on_reopen(&mut self, outcome: ReopenTarget<C>, force_restored: bool) {
        let Some(ref mut active) = self.0 else {
            return;
        };
        let phase = if force_restored || active.restored {
            active.ui.resolved_restored(&active.app_name)
        } else {
            active.ui.resolved_starting(&active.app_name)
        };
        if let Some(ref w) = active.window {
            w.set_phase(phase, None);
        }
        match outcome {
            ReopenTarget::Spawned(child) if active.window.is_some() => {
                active.pending_reopen = Some(child);
            }
            ReopenTarget::Spawned(_) | ReopenTarget::Failed | ReopenTarget::NotRequested => {
                active.window = None;
            }
        }
    }

    /// Runs after `.install.lock` has been dropped and timing/logs have been flushed: waits for
    /// any pending reopened child to become visible, then closes the progress window.
    pub(crate) fn finish_after_unlock(mut self, wait_visible: impl FnOnce(C)) {
        if let Some(ref mut active) = self.0 {
            if let Some(child) = active.pending_reopen.take() {
                wait_visible(child);
            }
            active.window = None;
        }
    }
}
