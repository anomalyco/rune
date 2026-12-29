//! Scheduled check cadence and ready-refresh timer helpers for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::schedule::{AutoCheckEffect, AutoCheckEvent, AutoCheckState, ready_refresh_interval};

use super::UpdaterService;
use super::worker::schedule_ready_tick;

impl UpdaterService {
    /// Returns the active background refresh cooldown while an update is staged.
    pub(super) fn effective_ready_refresh(&self) -> Duration {
        self.ready_refresh_override
            .unwrap_or_else(|| ready_refresh_interval(self.build_channel))
    }

    pub(super) fn handle_scheduled_tick(&mut self, ready_only: bool) {
        self.handle_scheduled_tick_at(now(), ready_only);
    }

    pub(super) fn handle_scheduled_tick_at(&mut self, at: Instant, ready_only: bool) {
        if !self.auto_check_enabled {
            return;
        }
        if ready_only && !matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. }) {
            return;
        }
        let ready_refresh = self.effective_ready_refresh();
        if self.auto_check.step(AutoCheckEvent::Tick {
            now: at,
            ready_refresh,
        }) == AutoCheckEffect::CheckNow
        {
            self.start_scheduled_check();
        }
        self.arm_ready_refresh_tick_at(at);
    }

    pub(super) fn arm_ready_refresh_tick_if_configured(&self) {
        if self.ready_refresh_override.is_some() {
            self.arm_ready_refresh_tick_at(now());
        }
    }

    fn arm_ready_refresh_tick_at(&self, at: Instant) {
        let Some(interval) = self.ready_refresh_override else {
            return;
        };
        if !self.auto_check_enabled || self.stopped.load(Ordering::Acquire) {
            return;
        }
        let AutoCheckState::ReadyCooldown { staged_at, .. } = self.auto_check else {
            return;
        };
        let elapsed = at.saturating_duration_since(staged_at);
        let delay = interval
            .saturating_sub(elapsed)
            .max(Duration::from_millis(1));
        let seq = self.ready_tick_seq.fetch_add(1, Ordering::AcqRel) + 1;
        schedule_ready_tick(
            self.msg_tx.clone(),
            self.wakers.clone(),
            self.stopped.clone(),
            self.ready_tick_seq.clone(),
            seq,
            delay,
        );
    }

    pub(super) fn cancel_ready_refresh_tick(&self) {
        if self.ready_refresh_override.is_some() {
            self.ready_tick_seq.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[cfg(test)]
    pub(crate) fn effective_ready_refresh_for_test(&self) -> Duration {
        self.effective_ready_refresh()
    }

    #[cfg(test)]
    pub(crate) fn set_focus_at_for_test(&mut self, focused: bool, at: Instant) {
        if self
            .auto_check
            .step(AutoCheckEvent::FocusChanged { focused, now: at })
            == AutoCheckEffect::CheckNow
            && self.auto_check_enabled
        {
            self.start_scheduled_check();
        }
    }

    #[cfg(test)]
    pub(crate) fn tick_at_for_test(&mut self, at: Instant, ready_only: bool) {
        self.handle_scheduled_tick_at(at, ready_only);
    }
}
