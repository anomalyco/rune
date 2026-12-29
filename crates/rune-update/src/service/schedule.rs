//! Scheduled background check and ready-refresh cadence for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::hooks::ProfileLease;
use crate::machine::{self, Event};
use crate::schedule::{AutoCheckEffect, AutoCheckEvent, AutoCheckState, ready_refresh_interval};

use super::UpdaterService;

impl UpdaterService {
    pub fn set_auto_check_enabled(&mut self, enabled: bool) {
        let was_enabled = self.auto_check_enabled;
        self.auto_check_enabled = enabled;
        if !enabled {
            self.ready_timer.disarm();
        } else if !was_enabled {
            self.sync_ready_refresh_tick();
        }
    }

    pub fn set_app_focused(&mut self, focused: bool) {
        if !self.auto_check.needs_focus_update(focused) {
            return;
        }
        if self.auto_check.step(AutoCheckEvent::FocusChanged {
            focused,
            now: now(),
        }) == AutoCheckEffect::CheckNow
            && self.auto_check_enabled
        {
            self.start_scheduled_check();
        }
    }

    pub(super) fn effective_ready_refresh_interval(&self) -> Duration {
        self.ready_refresh_interval
            .unwrap_or_else(|| ready_refresh_interval(self.build_channel))
    }

    pub(super) fn sync_ready_refresh_tick(&self) {
        self.sync_ready_refresh_tick_at(now());
    }

    pub(super) fn sync_ready_refresh_tick_at(&self, at: Instant) {
        if !self.auto_check_enabled {
            self.ready_timer.disarm();
            return;
        }
        let (Some(ready_refresh), AutoCheckState::ReadyCooldown { staged_at, .. }) =
            (self.ready_refresh_interval, self.auto_check)
        else {
            self.ready_timer.disarm();
            return;
        };
        let remaining = ready_refresh.saturating_sub(at.saturating_duration_since(staged_at));
        self.ready_timer.arm(remaining);
    }

    pub(super) fn handle_tick(&mut self, from_ready_timer: bool) {
        if !self.auto_check_enabled {
            return;
        }
        let current_now = now();
        let ready_refresh = self.effective_ready_refresh_interval();
        let was_ready_cooldown = matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. });
        match self.auto_check.step(AutoCheckEvent::Tick {
            now: current_now,
            ready_refresh,
        }) {
            AutoCheckEffect::CheckNow => {
                self.start_scheduled_check();
                if matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. }) {
                    self.sync_ready_refresh_tick_at(current_now);
                }
            }
            AutoCheckEffect::None => {
                if was_ready_cooldown
                    && !matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. })
                {
                    self.ready_timer.disarm();
                } else if from_ready_timer
                    && let AutoCheckState::ReadyCooldown { staged_at, .. } = self.auto_check
                {
                    let remaining = ready_refresh
                        .saturating_sub(current_now.saturating_duration_since(staged_at));
                    if !remaining.is_zero() {
                        self.ready_timer.arm(remaining);
                    }
                }
            }
        }
    }

    fn start_scheduled_check(&mut self) {
        if self.hooks.holds_profile() == ProfileLease::NotHeld {
            return;
        }
        if machine::check_waiters(&self.state)
            .iter()
            .any(|w| self.own.contains(w))
        {
            return;
        }
        let t = self.ticket();
        self.own.insert(t);
        self.dispatch(Event::CheckRequested(t));
    }

    #[cfg(test)]
    pub(crate) fn scheduled_waiter_counts_for_test(&self) -> (usize, usize) {
        (machine::check_waiters(&self.state).len(), self.own.len())
    }
}
