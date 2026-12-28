//! Opt-in Win32 progress window controller for `--apply-update --relaunch` on Windows.
//!
//! Reuses [`crate::win_install::ui::ProgressWindow`] from the helper executable copied into
//! `updates/`, so the progress window and its embedded icon never hold handles inside the install
//! root being swapped.

#![forbid(unsafe_code)]

use std::process::Child;
use std::time::Duration;

use rune_core::time::now;

use crate::apply::WindowsApplyArgs;
use crate::handoff::windows::PublishFailure;
use crate::win_install::ui::{
    DEFAULT_UPDATE_UI_DELAY, ProgressWindow, resolve_update_app_name, should_open_update_ui,
};
use crate::win_install::update_ui::{ReopenTarget, UpdateProgressController};

use super::handoff_spawn::{ReopenOutcome, has_visible_top_level_window};
use super::supervisor::SupervisorConfig;

/// Maximum time to keep the progress window open while waiting for the reopened previous version
/// to draw its window (after `.install.lock` is released).
const ROLLBACK_REOPEN_WAIT: Duration = Duration::from_secs(5);
const ROLLBACK_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Manages the optional delayed progress window across `--apply-update` supervisor phases.
/// No-op when disabled (install on quit, `--quiet`, or `SupervisorConfig::ui == None`).
pub(super) struct UpdateProgressUi(UpdateProgressController<Child>);

impl UpdateProgressUi {
    /// Starts a delayed progress window if and only if `--relaunch` is active and the host opted
    /// in via [`SupervisorConfig::ui`] (already cleared if `--quiet` was passed before `--`).
    pub(super) fn start(args: &WindowsApplyArgs, cfg: &SupervisorConfig) -> Self {
        if !should_open_update_ui(args.relaunch, cfg.ui.is_some()) {
            return Self(UpdateProgressController::disabled());
        }
        let Some(ui) = cfg.ui.clone() else {
            return Self(UpdateProgressController::disabled());
        };
        #[cfg(feature = "win-install")]
        let product_name = cfg.product.as_ref().map(|p| p.name.as_str());
        #[cfg(not(feature = "win-install"))]
        let product_name: Option<&str> = None;
        let app_name = resolve_update_app_name(product_name, &args.exe);
        let initial_status = if args.wait != 0 {
            ui.resolved_closing(&app_name)
        } else {
            ui.resolved_updating(&app_name)
        };
        let window = ProgressWindow::open_delayed(
            false,
            ui.resolved_update_title(&app_name),
            initial_status,
            ui.resolved_icon_id(),
            DEFAULT_UPDATE_UI_DELAY,
        );
        Self(UpdateProgressController::active(app_name, ui, window))
    }

    pub(super) fn set_closing(&self) {
        self.0.set_closing();
    }

    pub(super) fn set_updating(&self) {
        self.0.set_updating();
    }

    pub(super) fn set_starting(&self) {
        self.0.set_starting();
    }

    pub(super) fn record_publish_failure(&mut self, status: PublishFailure) {
        self.0
            .record_publish_failure(status == PublishFailure::Restored);
    }

    pub(super) fn close(&mut self) {
        self.0.close();
    }

    pub(super) fn on_reopen(&mut self, outcome: ReopenOutcome, force_restored: bool) {
        let target = match outcome {
            ReopenOutcome::NotRequested => ReopenTarget::NotRequested,
            ReopenOutcome::Spawned(child) => ReopenTarget::Spawned(child),
            ReopenOutcome::Failed => ReopenTarget::Failed,
        };
        self.0.on_reopen(target, force_restored);
    }

    pub(super) fn finish_after_unlock(self) {
        self.0.finish_after_unlock(wait_reopened_visible);
    }
}

fn wait_reopened_visible(mut child: Child) {
    let pid = child.id();
    let began = now();
    loop {
        if has_visible_top_level_window(pid) {
            return;
        }
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {}
        }
        if now().saturating_duration_since(began) >= ROLLBACK_REOPEN_WAIT {
            return;
        }
        std::thread::sleep(ROLLBACK_POLL_INTERVAL);
    }
}
