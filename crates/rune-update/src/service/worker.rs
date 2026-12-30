//! Background worker and periodic tick scheduler for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::{Instant, SystemTime, now, system_now};

use crate::feed::{ChannelSwitch, Feed};
use crate::hooks::UpdateHooks;
use crate::machine::{Attempt, Event, Target, View};
use crate::platform::{Platform, StageStep};
use crate::store::{ApplyFailureKind, FailedApply, QuietState, StoreData, UpdateStore};

/// Caller ticket returned by [`super::UpdaterService::check`] and [`super::UpdaterService::install`].
pub type Ticket = u64;

/// Factory creating the platform updater on the background worker thread (`None` when unsupported).
pub type MakePlatform = Box<dyn FnOnce() -> Option<Arc<dyn Platform>> + Send>;

/// Result reported by the host application's quit-consent flow (`App::on_quit_request`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitDecision {
    /// All windows consented (or user clicked "Save & Quit"): proceed to `Effect::Restart`.
    Approved,
    /// User cancelled or OS session-end intervened: return cleanly to `Ready`.
    Cancelled,
    /// Host synchronously deferred without approving: return cleanly to `Ready`.
    Deferred,
}

/// What initiated an install awaiting quit consent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOrigin {
    /// Triggered explicitly by a caller via [`super::UpdaterService::install`].
    Manual,
    /// Triggered automatically by `auto_install_on_ready` or `Platform::auto_install`.
    Automatic,
}

/// Host callback wired to `AppHandle::request_quit_then(QuitReason::Update, ...)` when the
/// updater machine emits [`crate::machine::Effect::AskQuit`].
pub type QuitRequester = Arc<dyn Fn(Attempt, Box<dyn FnOnce(QuitDecision) + Send>) + Send + Sync>;

/// Like [`QuitRequester`], also reporting whether the install was triggered manually or
/// automatically so hosts can handle the two differently when a user becomes active.
pub type QuitRequesterWithOrigin =
    Arc<dyn Fn(Attempt, InstallOrigin, Box<dyn FnOnce(QuitDecision) + Send>) + Send + Sync>;

/// Staging progress published from the background worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub step: StageStep,
    pub downloaded: u64,
    pub total: u64,
}

impl Progress {
    pub fn fraction(&self) -> Option<f64> {
        (self.total > 0)
            .then(|| (self.downloaded.min(self.total) as f64 / self.total as f64).clamp(0.0, 1.0))
    }
}

/// UI-facing snapshot of updater state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: View,
    pub progress: Option<Progress>,
    pub staging: Option<String>,
    pub version: String,
    pub channel: String,
    /// Active post-update quiet-period deadline when `UpdaterConfig::quiet_after_update` is set.
    pub quiet_until: Option<SystemTime>,
}

/// Settled answer for a caller [`Ticket`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Checked(View),
    Installed(Result<(), String>),
}

pub(super) struct ChannelSwitchPayload {
    pub(super) channel: String,
    pub(super) previous_channel: String,
    pub(super) switch: ChannelSwitch,
    pub(super) feed: Option<Arc<dyn Feed>>,
}

pub(super) struct PendingChannelSwitch {
    pub(super) ticket: Ticket,
    pub(super) previous_channel: String,
    pub(super) payload: ChannelSwitchPayload,
}

pub(super) enum Job {
    Init(MakePlatform),
    Check(Attempt),
    SwitchChannel {
        attempt: Attempt,
        channel: String,
        previous_channel: String,
        switch: ChannelSwitch,
        feed: Option<Arc<dyn Feed>>,
    },
    Stage(Attempt, Option<String>),
    Install(Attempt, Option<String>, Option<u64>, Option<Vec<u8>>),
    External(Attempt, String),
    PersistReady(String),
    PersistClear,
    PersistQuiet(QuietState),
}

pub(super) struct StartedPayload {
    pub(super) platform: Arc<dyn Platform>,
    pub(super) event: Event,
    pub(super) failed_apply: Option<FailedApply>,
    pub(super) staged_digest: Option<String>,
    pub(super) quiet_state: Option<QuietState>,
}

pub(super) enum Message {
    Started(Box<StartedPayload>),
    CandidateDigest(Attempt, String, Option<String>),
    StagedDigest(Attempt, Option<String>),
    ChannelSwitchFailed(Attempt, String, String),
    FailedApply(Option<FailedApply>),
    Tick,
    ReadyTick,
    QuietExpired,
    Event(Event),
}

#[derive(Default)]
pub(super) struct Published {
    pub(super) progress: Option<Progress>,
    pub(super) at: Option<Instant>,
}

struct TickTarget {
    messages: Sender<Message>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    stopped: Arc<AtomicBool>,
    interval: Duration,
}

impl TickTarget {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn send_tick(&self) -> bool {
        if self.messages.send(Message::Tick).is_err() {
            return false;
        }
        wake_all(&self.wakers);
        true
    }
}

fn schedule_first_tick(target: TickTarget, initial_delay: Duration) {
    if target.is_stopped() {
        return;
    }
    if initial_delay.is_zero() {
        let next_interval = target.interval;
        if target.send_tick() {
            schedule_tick(target, next_interval);
        }
        return;
    }
    schedule_tick(target, initial_delay);
}

fn schedule_tick(target: TickTarget, delay: Duration) {
    if target.is_stopped() || delay.is_zero() {
        return;
    }
    let next_interval = target.interval;
    rune_core::task::spawn_after("rune-updater-tick", delay, move || {
        if target.is_stopped() || !target.send_tick() {
            return;
        }
        schedule_tick(target, next_interval);
    })
    .ok();
}

pub(super) fn schedule_ready_tick(
    messages: Sender<Message>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    stopped: Arc<AtomicBool>,
    seq_cell: Arc<AtomicU64>,
    seq: u64,
    delay: Duration,
) {
    if stopped.load(Ordering::Acquire) || delay.is_zero() {
        return;
    }
    rune_core::task::spawn_after("rune-updater-ready-tick", delay, move || {
        if stopped.load(Ordering::Acquire) || seq_cell.load(Ordering::Acquire) != seq {
            return;
        }
        if messages.send(Message::ReadyTick).is_ok() {
            wake_all(&wakers);
        }
    })
    .ok();
}

pub(super) struct Worker {
    pub(super) messages: Sender<Message>,
    pub(super) wakers: Arc<Mutex<Vec<Waker>>>,
    pub(super) progress: Arc<Mutex<Published>>,
    pub(super) observed: Arc<AtomicBool>,
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) cancelled_before: Arc<AtomicU64>,
    pub(super) store: Arc<dyn UpdateStore>,
    pub(super) hooks: Arc<dyn UpdateHooks>,
    pub(super) initial_delay: Duration,
    pub(super) check_interval: Duration,
    pub(super) download_recheck_interval: Option<Duration>,
    pub(super) quiet_after_update: Option<Duration>,
}

impl Worker {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn is_cancelled(&self, attempt: Attempt) -> bool {
        self.cancelled_before.load(Ordering::Acquire) >= attempt
    }

    /// Atomically persists an apply failure into `self.store` while retaining any on-disk receipt
    /// if persistence fails, and always returning an effective in-memory [`FailedApply`] so the
    /// running service enforces quarantine immediately.
    fn record_failure_durably(
        &self,
        platform: &dyn Platform,
        clear_running_success: bool,
        failure: Option<(&str, Option<&str>, ApplyFailureKind)>,
        clear_receipt_on_ok: bool,
    ) -> (Option<StoreData>, Option<FailedApply>, bool) {
        let mut loaded_snapshot: Option<StoreData> = None;
        let persist_res = self.store.modify(&mut |data| {
            let mut dirty =
                clear_running_success && data.clear_failed_apply_if_succeeded(platform.version());
            if let Some((ver, digest, kind)) = failure
                && !ver.is_empty()
                && !data.is_failure_already_running(platform.version(), ver, digest)
            {
                data.record_apply_failure(ver, digest, kind);
                if kind == ApplyFailureKind::ReplacementCrashed
                    && data.ready_version.as_deref() == Some(ver)
                {
                    data.ready_version = None;
                }
                dirty = true;
            }
            loaded_snapshot = Some(data.clone());
            dirty
        });
        match persist_res {
            Ok(_) => {
                if clear_receipt_on_ok {
                    platform.clear_last_apply_failure();
                }
                let fa = loaded_snapshot
                    .as_ref()
                    .and_then(|d| d.failed_apply.clone());
                (loaded_snapshot, fa, true)
            }
            Err(err) => {
                eprintln!("updater: failed to load/update persisted state: {err}");
                let in_mem = failure
                    .filter(|(v, d, _)| {
                        !v.is_empty()
                            && (*v != platform.version() || d.is_some_and(|s| !s.trim().is_empty()))
                    })
                    .map(|(v, d, kind)| FailedApply {
                        version: v.to_owned(),
                        digest: d
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        count: 1,
                        kind,
                    });
                (None, in_mem, false)
            }
        }
    }

    pub(super) fn handle(
        &self,
        job: Job,
        slot: &mut Option<Arc<dyn Platform>>,
        active_channel: &mut String,
    ) -> ControlFlow<()> {
        // Always drain already-queued persistence jobs even during shutdown so pending store
        // writes are never dropped; skip network/staging/check work once stopped.
        match job {
            Job::PersistReady(version) => {
                if let Err(err) = self.store.write_ready(&version) {
                    eprintln!("updater: failed to persist ready version: {err}");
                }
                return ControlFlow::Continue(());
            }
            Job::PersistClear => {
                if let Err(err) = self.store.clear_ready() {
                    eprintln!("updater: failed to clear persisted ready version: {err}");
                }
                return ControlFlow::Continue(());
            }
            Job::PersistQuiet(state) => {
                if let Err(err) = self.store.write_quiet_state(&state) {
                    eprintln!("updater: failed to persist quiet state: {err}");
                }
                return ControlFlow::Continue(());
            }
            _ if self.is_stopped() => return ControlFlow::Continue(()),
            _ => {}
        }
        match job {
            Job::Init(make) => {
                let Some(platform) = make() else {
                    self.send(Message::Event(Event::Unavailable));
                    return ControlFlow::Break(());
                };
                // Peek without deleting the receipt so a failed store load/save preserves it on
                // disk for the next launch while still enforcing quarantine immediately in memory.
                let last_failure = platform.peek_last_apply_failure();
                let (loaded_snapshot, failed_apply, _) = self.record_failure_durably(
                    platform.as_ref(),
                    true,
                    last_failure
                        .as_ref()
                        .map(|f| (f.version.as_str(), f.digest.as_deref(), f.kind)),
                    last_failure.is_some(),
                );
                let quiet_state = self.quiet_after_update.and_then(|duration| {
                    super::quiet::init_quiet_state(
                        self.store.as_ref(),
                        platform.version(),
                        loaded_snapshot
                            .as_ref()
                            .and_then(|d| d.installed_release.as_ref()),
                        duration,
                        system_now(),
                    )
                });
                let persisted = loaded_snapshot
                    .and_then(|d| d.ready_version)
                    .filter(|v| !v.is_empty());
                let initial_staged_digest =
                    persisted.as_ref().and_then(|_| platform.staged_digest());
                if !self.send(Message::Started(Box::new(StartedPayload {
                    platform: platform.clone(),
                    event: Event::Started {
                        current: platform.version().to_owned(),
                        persisted,
                        external: platform.external(),
                    },
                    failed_apply,
                    staged_digest: initial_staged_digest,
                    quiet_state,
                }))) {
                    return ControlFlow::Break(());
                }
                if let Some(failure) = last_failure
                    && !self.send(Message::Event(Event::ApplyFailed(failure.message)))
                {
                    return ControlFlow::Break(());
                }
                *slot = Some(platform);
                schedule_first_tick(
                    TickTarget {
                        messages: self.messages.clone(),
                        wakers: self.wakers.clone(),
                        stopped: self.stopped.clone(),
                        interval: self.check_interval,
                    },
                    self.initial_delay,
                );
                ControlFlow::Continue(())
            }
            Job::Check(a) => {
                if self.is_cancelled(a) {
                    return ControlFlow::Continue(());
                }
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let check_res = platform.check();
                if self.is_cancelled(a) {
                    return ControlFlow::Continue(());
                }
                let event = match check_res {
                    Ok(target) => {
                        if let Some(Target::Restart(ref ver)) = target
                            && let Some((pv, digest)) = platform.pending_version_digest()
                            && pv == *ver
                        {
                            let _ = self.send(Message::CandidateDigest(a, pv, digest));
                        }
                        Event::CheckSucceeded(a, target)
                    }
                    Err(e) => Event::CheckFailed(a, e),
                };
                let ok = self.send(Message::Event(event));
                rune_core::task::idle();
                if ok {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            Job::Stage(a, staging_version) => {
                if self.is_cancelled(a) {
                    return ControlFlow::Continue(());
                }
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let recheck = match (self.download_recheck_interval, staging_version) {
                    (Some(interval), Some(version)) => super::recheck::spawn_recheck(
                        Arc::clone(platform),
                        Arc::clone(&self.store),
                        Arc::clone(&self.stopped),
                        Arc::clone(&self.cancelled_before),
                        a,
                        version,
                        interval,
                    ),
                    _ => None,
                };
                let stage_res = platform.stage(&|step, done, total| {
                    if let Some(ref guard) = recheck {
                        guard.set_downloading(step.downloads());
                    }
                    if !self.is_cancelled(a) {
                        self.staged(step, done, total);
                    }
                });
                let superseded = recheck.and_then(super::recheck::RecheckGuard::finish);
                if self.is_cancelled(a) {
                    return ControlFlow::Continue(());
                }
                let event = match stage_res {
                    Ok(()) => {
                        let _ = self.send(Message::StagedDigest(a, platform.staged_digest()));
                        Event::StageSucceeded(a)
                    }
                    Err(_) if superseded.is_some() => {
                        let Some((newer, digest)) = superseded else {
                            return ControlFlow::Continue(());
                        };
                        let _ = self.send(Message::CandidateDigest(a, newer.clone(), digest));
                        Event::StageSuperseded(a, newer)
                    }
                    Err(e) => match platform
                        .fallback_download_url()
                        .map(|u| u.trim().to_owned())
                        .filter(|u| !u.is_empty())
                    {
                        Some(url) if platform.stage_allows_external_fallback() => {
                            Event::StageFallback(a, url, e)
                        }
                        _ => Event::StageFailed(a, e),
                    },
                };
                let ok = self.send(Message::Event(event));
                rune_core::task::idle();
                if ok {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            Job::Install(a, target_version, click_epoch_us, handover_state) => {
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let staged_dig = platform.staged_digest();
                let pending = platform.pending_version_digest();
                let install_res = match handover_state.as_deref() {
                    Some(state) => platform.install_handover(state, click_epoch_us),
                    None => platform.install_with_click_epoch_us(click_epoch_us),
                };
                let event = match install_res {
                    Ok(()) => Event::RestartSucceeded(a),
                    Err(e) => {
                        let classified = platform.peek_last_apply_failure();
                        if e == crate::machine::QUIT_CANCELLED && classified.is_none() {
                            if self.send(Message::Event(Event::RestartFailed(a, e))) {
                                return ControlFlow::Continue(());
                            }
                            return ControlFlow::Break(());
                        }
                        let kind = classified
                            .as_ref()
                            .map_or(ApplyFailureKind::MechanismBlocked, |f| f.kind);
                        let (ver, digest) = if let Some(ref f) = classified
                            && !f.version.is_empty()
                        {
                            (Some(f.version.clone()), f.digest.clone().or(staged_dig))
                        } else if let Some(tv) = target_version {
                            let d = staged_dig.or_else(|| {
                                pending
                                    .as_ref()
                                    .filter(|(pv, _)| *pv == tv)
                                    .and_then(|(_, pd)| pd.clone())
                            });
                            (Some(tv), d)
                        } else if let Some((pv, pd)) = pending {
                            (Some(pv), staged_dig.or(pd))
                        } else {
                            (None, staged_dig)
                        };
                        let (_, effective_failure, persisted_ok) = self.record_failure_durably(
                            platform.as_ref(),
                            false,
                            ver.as_deref().map(|v| (v, digest.as_deref(), kind)),
                            classified.is_some(),
                        );
                        if effective_failure.is_some() {
                            let _ = self.send(Message::FailedApply(effective_failure.clone()));
                        }
                        let fallback_eligible = persisted_ok
                            && kind == ApplyFailureKind::MechanismBlocked
                            && ver.as_deref().is_some_and(|v| {
                                effective_failure
                                    .as_ref()
                                    .is_some_and(|f| f.is_mechanism_blocked(v))
                            })
                            && platform.is_install_intact();
                        match platform
                            .fallback_download_url()
                            .map(|u| u.trim().to_owned())
                            .filter(|u| !u.is_empty())
                        {
                            Some(url) if fallback_eligible => Event::RestartFallback(a, url, e),
                            _ if !platform.has_staged() => Event::RestartInvalidated(a, e),
                            _ => Event::RestartFailed(a, e),
                        }
                    }
                };
                if self.send(Message::Event(event)) {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            Job::External(a, url) => {
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let event = match crate::platform::open_external_with_hooks(
                    &url,
                    self.hooks.as_ref(),
                    |clean| platform.external_install_system(clean),
                ) {
                    Ok(()) => Event::ExternalSucceeded(a),
                    Err(e) => Event::ExternalFailed(a, e),
                };
                if self.send(Message::Event(event)) {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            Job::SwitchChannel {
                attempt,
                channel,
                switch,
                feed,
                ..
            } => {
                if self.is_cancelled(attempt) {
                    return ControlFlow::Continue(());
                }
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                if let Err(err) = platform.set_feed_channel(&channel, switch, feed) {
                    let ok = self.send(Message::ChannelSwitchFailed(
                        attempt,
                        active_channel.clone(),
                        err,
                    ));
                    rune_core::task::idle();
                    return if ok {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    };
                }
                if *active_channel != channel {
                    if let Err(err) = self.store.clear_ready() {
                        eprintln!(
                            "updater: failed to clear persisted ready version on channel switch: {err}"
                        );
                    }
                    *active_channel = channel;
                }
                if self.is_cancelled(attempt) {
                    return ControlFlow::Continue(());
                }
                let check_res = platform.check();
                if self.is_cancelled(attempt) {
                    return ControlFlow::Continue(());
                }
                let event = match check_res {
                    Ok(target) => {
                        if let Some(Target::Restart(ref ver)) = target
                            && let Some((pv, digest)) = platform.pending_version_digest()
                            && pv == *ver
                        {
                            let _ = self.send(Message::CandidateDigest(attempt, pv, digest));
                        }
                        Event::CheckSucceeded(attempt, target)
                    }
                    Err(e) => Event::CheckFailed(attempt, e),
                };
                let ok = self.send(Message::Event(event));
                rune_core::task::idle();
                if ok {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            Job::PersistReady(_) | Job::PersistClear | Job::PersistQuiet(_) => {
                ControlFlow::Continue(())
            }
        }
    }

    fn staged(&self, step: StageStep, done: u64, total: u64) {
        let published = {
            let Ok(mut slot) = self.progress.lock() else {
                return;
            };
            let prev = slot.progress.filter(|p| p.step == step);
            let stepped = prev.is_none();
            let finished = total > 0
                && done >= total
                && prev.is_none_or(|p| p.downloaded < p.total || p.total == 0);
            let due = slot
                .at
                .is_none_or(|at| now().saturating_duration_since(at) >= Duration::from_millis(100));
            if stepped || finished || due {
                slot.progress = Some(Progress {
                    step,
                    downloaded: done,
                    total,
                });
                slot.at = Some(now());
                true
            } else {
                false
            }
        };
        if published && self.observed.load(Ordering::Relaxed) {
            wake_all(&self.wakers);
        }
    }

    fn send(&self, msg: Message) -> bool {
        if self.messages.send(msg).is_err() {
            return false;
        }
        wake_all(&self.wakers);
        true
    }
}

pub(super) fn wake_all(wakers: &Mutex<Vec<Waker>>) {
    let snapshot: Vec<Waker> = {
        let Ok(guard) = wakers.lock() else {
            return;
        };
        guard.to_vec()
    };
    for w in snapshot {
        w();
    }
}
