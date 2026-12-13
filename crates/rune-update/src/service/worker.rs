//! Background worker and periodic tick scheduler for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::{Instant, now};

use crate::hooks::UpdateHooks;
use crate::machine::{Attempt, Event, Target};
use crate::platform::{Platform, StageStep};
use crate::store::{ApplyFailureKind, FailedApply, StoreData, UpdateStore};

use super::{MakePlatform, Progress};

pub(super) enum Job {
    Init(MakePlatform),
    Check(Attempt),
    Stage(Attempt),
    Install(Attempt, Option<String>),
    External(Attempt, String),
    PersistReady(String),
    PersistClear,
}

pub(super) enum Message {
    Started(Arc<dyn Platform>, Event, Option<FailedApply>),
    CandidateDigest(String, Option<String>),
    FailedApply(Option<FailedApply>),
    Tick,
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

pub(super) struct Worker {
    pub(super) messages: Sender<Message>,
    pub(super) wakers: Arc<Mutex<Vec<Waker>>>,
    pub(super) progress: Arc<Mutex<Published>>,
    pub(super) observed: Arc<AtomicBool>,
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) store: Arc<dyn UpdateStore>,
    pub(super) hooks: Arc<dyn UpdateHooks>,
    pub(super) initial_delay: Duration,
    pub(super) check_interval: Duration,
}

impl Worker {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn handle(&self, job: Job, slot: &mut Option<Arc<dyn Platform>>) -> ControlFlow<()> {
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
            _ if self.is_stopped() => return ControlFlow::Continue(()),
            _ => {}
        }
        match job {
            Job::Init(make) => {
                let Some(platform) = make() else {
                    self.send(Message::Event(Event::Unavailable));
                    return ControlFlow::Break(());
                };
                let mut data = match self.store.load() {
                    Ok(d) => d,
                    Err(err) => {
                        eprintln!("updater: failed to load persisted state: {err}");
                        StoreData::default()
                    }
                };
                let mut dirty = data.clear_failed_apply_if_succeeded(platform.version());
                let last_failure = platform.take_last_apply_failure();
                if let Some(ref failure) = last_failure
                    && !failure.version.is_empty()
                    && failure.version != platform.version()
                {
                    data.record_apply_failure(
                        &failure.version,
                        failure.digest.as_deref(),
                        failure.kind,
                    );
                    if failure.kind == ApplyFailureKind::ReplacementCrashed
                        && data.ready_version.as_deref() == Some(failure.version.as_str())
                    {
                        data.ready_version = None;
                    }
                    dirty = true;
                }
                if dirty && let Err(err) = self.store.save(&data) {
                    eprintln!("updater: failed to persist apply failure state: {err}");
                }
                let persisted = data.ready_version.filter(|v| !v.is_empty());
                if !self.send(Message::Started(
                    platform.clone(),
                    Event::Started {
                        current: platform.version().to_owned(),
                        persisted,
                        external: platform.external(),
                    },
                    data.failed_apply,
                )) {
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
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let event = match platform.check() {
                    Ok(target) => {
                        if let Some(Target::Restart(ref ver)) = target
                            && let Some((pv, digest)) = platform.pending_version_digest()
                            && pv == *ver
                        {
                            let _ = self.send(Message::CandidateDigest(pv, digest));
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
            Job::Stage(a) => {
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let event =
                    match platform.stage(&|step, done, total| self.staged(step, done, total)) {
                        Ok(()) => Event::StageSucceeded(a),
                        Err(e) => match platform.fallback_download_url() {
                            Some(url) => Event::StageFallback(a, url, e),
                            None => Event::StageFailed(a, e),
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
            Job::Install(a, target_version) => {
                let Some(platform) = slot.as_ref() else {
                    return ControlFlow::Break(());
                };
                let pending = platform.pending_version_digest();
                let event = match platform.install() {
                    Ok(()) => Event::RestartSucceeded(a),
                    Err(e) => {
                        let classified = platform.take_last_apply_failure();
                        let kind = classified
                            .as_ref()
                            .map_or(ApplyFailureKind::MechanismBlocked, |f| f.kind);
                        let (ver, digest) = if let Some(ref f) = classified
                            && !f.version.is_empty()
                        {
                            (Some(f.version.clone()), f.digest.clone())
                        } else if let Some((pv, pd)) = pending {
                            (Some(pv), pd)
                        } else {
                            (target_version, None)
                        };
                        if let Some(ref v) = ver
                            && !v.is_empty()
                            && v != platform.version()
                            && let Ok(mut data) = self.store.load()
                        {
                            data.record_apply_failure(v, digest.as_deref(), kind);
                            if self.store.save(&data).is_ok() {
                                let _ = self.send(Message::FailedApply(data.failed_apply));
                            }
                        }
                        match platform.fallback_download_url() {
                            Some(url) if kind == ApplyFailureKind::MechanismBlocked => {
                                Event::RestartFallback(a, url, e)
                            }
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
            Job::PersistReady(_) | Job::PersistClear => ControlFlow::Continue(()),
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
