//! Optional post-update quiet period tracking and persistence for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune_core::time::{SystemTime, UNIX_EPOCH, system_now};

use crate::store::{InstalledRelease, QuietState, UpdateStore};

use super::UpdaterService;
use super::worker::{Job, Message, wake_all};

/// Converts a [`SystemTime`] to Unix epoch milliseconds, saturating before the epoch or past `u64`.
pub(super) fn system_time_to_epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Converts Unix epoch milliseconds back into a [`SystemTime`].
pub(super) fn epoch_ms_to_system_time(ms: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

fn new_deadline(now: SystemTime, duration: Duration) -> (Option<u64>, Option<SystemTime>) {
    let Some(raw) = now.checked_add(duration) else {
        return (None, None);
    };
    let ms = system_time_to_epoch_ms(raw);
    let rounded = epoch_ms_to_system_time(ms).filter(|u| *u > now);
    (rounded.map(|_| ms), rounded)
}

/// Computes the next persisted [`QuietState`], the currently active deadline (if any), and whether
/// the persisted record changed.
///
/// A first install (`prev` is `None` and `installed_release` is `None`) records the running
/// version without starting a quiet period. A newly observed version, a changed installed-release
/// digest, or an existing `installed_release` on the first run with quiet periods enabled starts a
/// quiet period of `duration`.
pub(crate) fn resolve_quiet_state(
    current_version: &str,
    installed_release: Option<&InstalledRelease>,
    prev: Option<&QuietState>,
    duration: Duration,
    now: SystemTime,
) -> (QuietState, Option<SystemTime>, bool) {
    let installed_sha = installed_release
        .filter(|r| r.version == current_version)
        .map(|r| r.sha256.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    match prev {
        None => {
            if installed_release.is_some() {
                let (ms, until) = new_deadline(now, duration);
                (
                    QuietState {
                        version: current_version.to_owned(),
                        sha256: installed_sha,
                        quiet_until_epoch_ms: ms,
                    },
                    until,
                    true,
                )
            } else {
                (
                    QuietState {
                        version: current_version.to_owned(),
                        sha256: None,
                        quiet_until_epoch_ms: None,
                    },
                    None,
                    true,
                )
            }
        }
        Some(q) if q.version == current_version => {
            let same_build = match (
                q.sha256.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                installed_sha.as_deref(),
            ) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (None, Some(_)) => false,
                _ => true,
            };
            if !same_build {
                let (ms, until) = new_deadline(now, duration);
                return (
                    QuietState {
                        version: current_version.to_owned(),
                        sha256: installed_sha,
                        quiet_until_epoch_ms: ms,
                    },
                    until,
                    true,
                );
            }
            let Some(ms) = q.quiet_until_epoch_ms else {
                return (q.clone(), None, false);
            };
            let Some(until) = epoch_ms_to_system_time(ms).filter(|u| *u > now) else {
                let mut cleared = q.clone();
                cleared.quiet_until_epoch_ms = None;
                return (cleared, None, true);
            };
            // Clamp if the host shortened `quiet_after_update` or the wall clock jumped backward.
            if let (Some(cap_ms), Some(cap)) = new_deadline(now, duration)
                && until > cap
            {
                let mut clamped = q.clone();
                clamped.quiet_until_epoch_ms = Some(cap_ms);
                return (clamped, Some(cap), true);
            }
            (q.clone(), Some(until), false)
        }
        Some(_) => {
            let (ms, until) = new_deadline(now, duration);
            (
                QuietState {
                    version: current_version.to_owned(),
                    sha256: installed_sha,
                    quiet_until_epoch_ms: ms,
                },
                until,
                true,
            )
        }
    }
}

/// Loads, resolves, and (when changed) persists the quiet-period state on the worker thread.
pub(super) fn init_quiet_state(
    store: &dyn UpdateStore,
    current_version: &str,
    installed_release: Option<&InstalledRelease>,
    duration: Duration,
    now: SystemTime,
) -> Option<QuietState> {
    let prev = match store.read_quiet_state() {
        Ok(state) => state,
        Err(err) => {
            eprintln!("updater: failed to read persisted quiet state: {err}");
            return None;
        }
    };
    let (next, _, dirty) =
        resolve_quiet_state(current_version, installed_release, prev.as_ref(), duration, now);
    if dirty && let Err(err) = store.write_quiet_state(&next) {
        eprintln!("updater: failed to persist quiet state: {err}");
    }
    Some(next)
}

/// Per-service state coordinating the optional post-update quiet period.
pub(super) struct QuietCoord {
    pub(super) state: Option<QuietState>,
    pub(super) cleared_before_start: bool,
    pub(super) timer_seq: Arc<AtomicU64>,
    #[cfg(test)]
    pub(super) clock_override: Option<Arc<dyn Fn() -> SystemTime + Send + Sync>>,
}

impl QuietCoord {
    pub(super) fn new() -> Self {
        Self {
            state: None,
            cleared_before_start: false,
            timer_seq: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            clock_override: None,
        }
    }

    pub(super) fn now(&self) -> SystemTime {
        #[cfg(test)]
        if let Some(ref clock) = self.clock_override {
            return clock();
        }
        system_now()
    }

    fn cancel_timer(&self) {
        self.timer_seq.fetch_add(1, Ordering::AcqRel);
    }
}

impl UpdaterService {
    pub(super) fn apply_initial_quiet(&mut self, state: Option<QuietState>) {
        let Some(mut state) = state else {
            return;
        };
        if self.quiet.cleared_before_start {
            if state.quiet_until_epoch_ms.take().is_some() {
                self.send(Job::PersistQuiet(state.clone()));
            }
            self.quiet.state = Some(state);
            return;
        }
        let now = self.quiet.now();
        let active = state
            .quiet_until_epoch_ms
            .and_then(epoch_ms_to_system_time)
            .filter(|u| *u > now);
        if active.is_none() && state.quiet_until_epoch_ms.take().is_some() {
            self.send(Job::PersistQuiet(state.clone()));
        }
        self.quiet.state = Some(state);
        self.snapshot.quiet_until = active;
        if let Some(until) = active {
            self.arm_quiet_expiry(until, now);
        }
    }

    pub(super) fn refresh_quiet_expiry(&mut self, rearm_if_early: bool) {
        let Some(until) = self.snapshot.quiet_until else {
            return;
        };
        let now = self.quiet.now();
        if now >= until {
            self.end_quiet_period();
        } else if rearm_if_early {
            self.arm_quiet_expiry(until, now);
        }
    }

    pub(super) fn end_quiet_period(&mut self) {
        if self.quiet.state.is_none() && self.platform.get().is_none() {
            self.quiet.cleared_before_start = true;
        }
        self.quiet.cancel_timer();
        if self.snapshot.quiet_until.take().is_some() {
            self.revision += 1;
        }
        if let Some(ref mut state) = self.quiet.state
            && state.quiet_until_epoch_ms.take().is_some()
        {
            let updated = state.clone();
            self.send(Job::PersistQuiet(updated));
        }
    }

    pub(super) fn is_quiet_active(&self) -> bool {
        self.snapshot
            .quiet_until
            .is_some_and(|until| self.quiet.now() < until)
    }

    fn arm_quiet_expiry(&self, until: SystemTime, now: SystemTime) {
        #[cfg(test)]
        if self.quiet.clock_override.is_some() {
            return;
        }
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let Ok(remaining) = until.duration_since(now) else {
            return;
        };
        let delay = remaining.max(Duration::from_millis(1));
        let seq = self.quiet.timer_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let seq_cell = Arc::clone(&self.quiet.timer_seq);
        let stopped = Arc::clone(&self.stopped);
        let messages = self.msg_tx.clone();
        let wakers = Arc::clone(&self.wakers);
        rune_core::task::spawn_after("rune-updater-quiet", delay, move || {
            if stopped.load(Ordering::Acquire) || seq_cell.load(Ordering::Acquire) != seq {
                return;
            }
            if messages.send(Message::QuietExpired).is_ok() {
                wake_all(&wakers);
            }
        })
        .ok();
    }

    #[cfg(test)]
    pub(crate) fn set_quiet_clock_for_test(
        &mut self,
        clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    ) {
        self.quiet.clock_override = Some(clock);
    }
}
