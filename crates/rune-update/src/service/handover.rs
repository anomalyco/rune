//! Live-handover coordination and inactive-Space deferral for [`super::UpdaterService`].

#![forbid(unsafe_code)]

#[cfg(test)]
use std::sync::Arc;

use crate::config::{HandoverSpacePolicy, RestartStyle};
use crate::hooks::HandoffKind;
use crate::machine::{Attempt, Event, State};

use super::UpdaterService;
use super::worker::{Job, wake_all};

/// An approved restart held before `on_handover_save` / `on_before_handoff` while the outgoing
/// macOS window is on an inactive Space.
#[derive(Clone, Debug)]
pub(super) struct DeferredRestart {
    pub(super) attempt: Attempt,
    pub(super) target_version: Option<String>,
    pub(super) click_epoch_us: Option<u64>,
}

/// Per-service state for `RestartStyle::Handover` and `HandoverSpacePolicy`.
pub(super) struct HandoverCoord {
    pub(super) style: RestartStyle,
    pub(super) space_policy: HandoverSpacePolicy,
    pub(super) pending_attempt: Option<Attempt>,
    pub(super) deferred: Option<DeferredRestart>,
    pub(super) auto_install_deferred: bool,
    pub(super) watching_space: bool,
    #[cfg(test)]
    pub(super) inactive_space_override: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl HandoverCoord {
    pub(super) fn new(style: RestartStyle, space_policy: HandoverSpacePolicy) -> Self {
        Self {
            style,
            space_policy,
            pending_attempt: None,
            deferred: None,
            auto_install_deferred: false,
            watching_space: false,
            #[cfg(test)]
            inactive_space_override: None,
        }
    }

    /// Returns the abort reason when `event` terminates an active handover attempt in failure.
    pub(super) fn settle_event(&mut self, event: &Event) -> Option<String> {
        match event {
            Event::RestartSucceeded(a) if self.pending_attempt == Some(*a) => {
                self.pending_attempt = None;
                None
            }
            Event::RestartFailed(a, why)
            | Event::RestartInvalidated(a, why)
            | Event::RestartFallback(a, _, why)
                if self.pending_attempt == Some(*a) =>
            {
                self.pending_attempt = None;
                Some(why.clone())
            }
            _ => None,
        }
    }

    pub(super) fn is_window_on_inactive_space(&self) -> bool {
        #[cfg(test)]
        if let Some(ref probe) = self.inactive_space_override {
            return probe();
        }
        rune_core::handover::is_window_on_inactive_space()
    }

    pub(super) fn should_defer_for_space(&self) -> bool {
        self.style == RestartStyle::Handover
            && self.space_policy == HandoverSpacePolicy::WaitForActiveSpace
            && self.is_window_on_inactive_space()
    }
}

impl UpdaterService {
    /// Returns `true` while a [`RestartStyle::Handover`] install (or `auto_install_on_ready`) is
    /// waiting for the outgoing macOS window's Space to become active before saving state,
    /// releasing exclusive resources, or swapping the bundle.
    pub fn is_waiting_for_active_space(&self) -> bool {
        self.handover.deferred.is_some() || self.handover.auto_install_deferred
    }

    #[cfg(test)]
    pub(crate) fn set_inactive_space_probe_for_test(
        &mut self,
        probe: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        self.handover.inactive_space_override = Some(probe);
    }

    pub(super) fn arm_active_space_watch(&mut self) {
        self.handover.watching_space = true;
        #[cfg(test)]
        if self.handover.inactive_space_override.is_some() {
            return;
        }
        let wakers = self.wakers.clone();
        rune_core::handover::watch_active_space(Some(Box::new(move || {
            wake_all(&wakers);
        })));
    }

    pub(super) fn disarm_active_space_watch(&mut self) {
        if !self.handover.watching_space {
            return;
        }
        self.handover.watching_space = false;
        #[cfg(test)]
        if self.handover.inactive_space_override.is_some() {
            return;
        }
        rune_core::handover::watch_active_space(None);
    }

    pub(super) fn clear_deferred_handover(&mut self) {
        self.handover.deferred = None;
        self.handover.auto_install_deferred = false;
        self.disarm_active_space_watch();
    }

    /// Returns `true` when a restart is deferred on an inactive Space (no relaunch handoff has
    /// started yet) and a staged update may still be installed passively on quit.
    pub(super) fn can_install_deferred_on_quit(&self) -> bool {
        let Some(ref deferred) = self.handover.deferred else {
            return false;
        };
        !self.handoff_quit
            && !deferred
                .target_version
                .as_deref()
                .is_some_and(|v| self.is_staged_quarantined(v))
            && self.platform.get().is_some_and(|p| {
                self.install_on_quit_opt_in && p.supports_install_on_quit() && p.has_staged()
            })
    }

    pub(super) fn start_or_defer_restart(&mut self, attempt: Attempt) {
        self.pending_quit_attempt = None;
        self.handover.auto_install_deferred = false;
        let target_version = match &self.state {
            State::Installing { info, .. } => Some(info.version.clone()),
            _ => self.ready_version_now().map(str::to_owned),
        };
        let click_epoch_us = self
            .pending_install_click_epoch_us
            .take()
            .or_else(crate::apply::take_click_epoch_us_from_env);
        if self.handover.should_defer_for_space() {
            self.handover.deferred = Some(DeferredRestart {
                attempt,
                target_version,
                click_epoch_us,
            });
            self.revision += 1;
            self.hooks.on_log(
                false,
                "handover deferred: window is on an inactive Space; waiting until it becomes active",
            );
            self.arm_active_space_watch();
            return;
        }
        self.dispatch_restart_job(attempt, target_version, click_epoch_us);
    }

    pub(super) fn flush_deferred_handover(&mut self) {
        if self.handover.deferred.is_none() {
            if self.handover.auto_install_deferred
                && !matches!(self.snapshot.state, crate::machine::View::Ready(_))
            {
                self.handover.auto_install_deferred = false;
                self.disarm_active_space_watch();
            }
            return;
        }
        if self.handover.should_defer_for_space() {
            self.arm_active_space_watch();
            return;
        }
        let Some(deferred) = self.handover.deferred.take() else {
            return;
        };
        self.disarm_active_space_watch();
        self.revision += 1;
        self.dispatch_restart_job(
            deferred.attempt,
            deferred.target_version,
            deferred.click_epoch_us,
        );
    }

    fn dispatch_restart_job(
        &mut self,
        attempt: Attempt,
        target_version: Option<String>,
        click_epoch_us: Option<u64>,
    ) {
        let handover_state = (self.handover.style == RestartStyle::Handover)
            .then(|| self.hooks.on_handover_save());
        self.hooks.on_before_handoff(HandoffKind::Relaunch);
        self.handover.pending_attempt = handover_state.is_some().then_some(attempt);
        self.send(Job::Install(
            attempt,
            target_version,
            click_epoch_us,
            handover_state,
        ));
    }
}
