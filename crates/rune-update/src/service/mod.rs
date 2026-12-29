//! Off-UI updater host service (`UpdaterService`) driving [`crate::machine::transition`],
//! [`crate::schedule`], `Plan::AwaitingQuit` -> `Effect::AskQuit` quit-consent handoffs,
//! distinct `handoff_quit()` vs `installs_on_quit()`, and `revision()` vs `progress_revision()`.

#![forbid(unsafe_code)]

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::now;

use crate::config::UpdaterConfig;
use crate::hooks::{DefaultHooks, ProfileLease, UpdateHooks};
use crate::machine::{self, Attempt, Effect, Event, Plan, State, View};
use crate::model::BuildChannel;
use crate::platform::Platform;
use crate::schedule::{AutoCheckEffect, AutoCheckEvent, AutoCheckState, StageBackoff};
use crate::store::{FailedApply, MemoryUpdateStore, UpdateStore};

mod cadence;
mod channel;
mod handover;
pub(crate) mod quiet;
mod quit;
use self::handover::HandoverCoord;
use self::quiet::QuietCoord;
mod recheck;
mod worker;

pub use self::worker::{
    Answer, InstallOrigin, MakePlatform, Progress, QuitDecision, QuitRequester,
    QuitRequesterWithOrigin, Snapshot, Ticket,
};
use self::worker::{
    ChannelSwitchPayload, Job, Message, PendingChannelSwitch, Published, Worker, wake_all,
};
pub use crate::feed::ChannelSwitch;

fn is_ready_view(view: &View) -> bool {
    matches!(view, View::Ready(_) | View::DownloadRequired(_))
}

/// Host service driving the updater state machine and off-UI task queue.
pub struct UpdaterService {
    state: State,
    snapshot: Snapshot,
    revision: u64,
    progress_revision: u64,
    apply_error: Option<String>,
    platform: OnceCell<Arc<dyn Platform>>,
    hooks: Arc<dyn UpdateHooks>,
    quit_requester: Option<QuitRequesterWithOrigin>,
    pending_quit_attempt: Option<Attempt>,
    pending_install_click_epoch_us: Option<u64>,
    jobs: rune_core::task::Queue<Job>,
    msg_tx: Sender<Message>,
    messages: Receiver<Message>,
    progress: Arc<Mutex<Published>>,
    observed: Arc<AtomicBool>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    stopped: Arc<AtomicBool>,
    cancelled_before: Arc<AtomicU64>,
    next: Ticket,
    own: HashSet<Ticket>,
    answers: HashMap<Ticket, Answer>,
    build_channel: BuildChannel,
    ready_refresh_override: Option<Duration>,
    ready_tick_seq: Arc<AtomicU64>,
    auto_check_enabled: bool,
    auto_install_on_ready: bool,
    auto_install_attempted: Option<(String, Option<String>)>,
    auto_install_held: Option<(String, Option<String>)>,
    auto_install_deferred_at_quit: bool,
    install_on_quit_opt_in: bool,
    handover: HandoverCoord,
    quiet: QuietCoord,
    auto_check: AutoCheckState,
    stage_backoff: StageBackoff,
    failed_apply: Option<FailedApply>,
    checked_digest: Option<(String, Option<String>)>,
    staged_digest: Option<(String, Option<String>)>,
    pending_staged_digest: Option<Option<String>>,
    pending_channel_switch: Option<PendingChannelSwitch>,
    pending_channel_job: Option<ChannelSwitchPayload>,
    handoff_quit: bool,
    install_on_quit_active: bool,
    quit_handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for UpdaterService {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.clear_deferred_handover();
        self.finish_quit();
    }
}

impl UpdaterService {
    /// Starts the updater service on a serial [`rune_core::task::queue`].
    pub fn start(
        config: &UpdaterConfig,
        make: MakePlatform,
        store: Option<Arc<dyn UpdateStore>>,
        hooks: Option<Arc<dyn UpdateHooks>>,
        quit_requester: Option<QuitRequester>,
        waker: Option<Waker>,
    ) -> Self {
        let state = machine::init();
        let (msg_tx, messages) = std::sync::mpsc::channel();
        let progress = Arc::new(Mutex::new(Published::default()));
        let observed = Arc::new(AtomicBool::new(false));
        let wakers = Arc::new(Mutex::new(waker.into_iter().collect()));
        let stopped = Arc::new(AtomicBool::new(false));
        let cancelled_before = Arc::new(AtomicU64::new(0));
        let store: Arc<dyn UpdateStore> =
            store.unwrap_or_else(|| Arc::new(MemoryUpdateStore::default()));
        let hooks: Arc<dyn UpdateHooks> = hooks.unwrap_or_else(|| Arc::new(DefaultHooks));
        let _ = crate::hooks::restore_handover_state(hooks.as_ref());

        let worker = Worker {
            messages: msg_tx.clone(),
            wakers: wakers.clone(),
            progress: progress.clone(),
            observed: observed.clone(),
            stopped: stopped.clone(),
            cancelled_before: cancelled_before.clone(),
            store: store.clone(),
            hooks: hooks.clone(),
            initial_delay: config.initial_delay,
            check_interval: config.check_interval,
            download_recheck_interval: config.download_recheck_interval,
            quiet_after_update: config.quiet_after_update.filter(|d| !d.is_zero()),
        };
        let mut platform_slot: Option<Arc<dyn Platform>> = None;
        let mut active_channel = config.feed_channel.clone();
        let queue_name = format!("{}-updater", config.app_slug);
        let jobs = rune_core::task::queue(queue_name, move |job: Job| {
            worker.handle(job, &mut platform_slot, &mut active_channel)
        });
        let init_ok = jobs.send(Job::Init(make)).is_ok();
        let snapshot = Snapshot {
            state: machine::view(&state),
            progress: None,
            staging: None,
            version: config.current_version.clone(),
            channel: config.feed_channel.clone(),
            quiet_until: None,
        };
        let mut service = Self {
            state,
            snapshot,
            revision: 0,
            progress_revision: 0,
            apply_error: None,
            platform: OnceCell::new(),
            hooks,
            quit_requester: quit_requester.map(|req| -> QuitRequesterWithOrigin {
                Arc::new(move |attempt, _origin, reply| req(attempt, reply))
            }),
            pending_quit_attempt: None,
            pending_install_click_epoch_us: None,
            jobs,
            msg_tx,
            messages,
            progress,
            observed,
            wakers,
            stopped,
            cancelled_before,
            next: 0,
            own: HashSet::new(),
            answers: HashMap::new(),
            build_channel: config.build_channel,
            ready_refresh_override: config.ready_refresh_interval.filter(|d| !d.is_zero()),
            ready_tick_seq: Arc::new(AtomicU64::new(0)),
            auto_check_enabled: config.auto_check,
            auto_install_on_ready: config.auto_install_on_ready,
            auto_install_attempted: None,
            auto_install_held: None,
            auto_install_deferred_at_quit: false,
            install_on_quit_opt_in: config.install_on_quit,
            handover: HandoverCoord::new(config.restart_style, config.handover_space_policy),
            quiet: QuietCoord::new(),
            auto_check: AutoCheckState::default(),
            stage_backoff: StageBackoff::Ready,
            failed_apply: None,
            checked_digest: None,
            staged_digest: None,
            pending_staged_digest: None,
            pending_channel_switch: None,
            pending_channel_job: None,
            handoff_quit: false,
            install_on_quit_active: false,
            quit_handle: None,
        };
        if !init_ok {
            service.dispatch(Event::Unavailable);
        }
        service
    }

    pub fn add_waker(&self, waker: Waker) {
        if let Ok(mut guard) = self.wakers.lock() {
            guard.push(waker);
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Bumps whenever the view changes or an answer lands; silent background progress never moves it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Bumps as staging advances *only* while a manual caller waits on the check.
    pub fn progress_revision(&self) -> u64 {
        self.progress_revision
    }

    pub fn is_manual_check_active(&self) -> bool {
        machine::check_waiters(&self.state)
            .iter()
            .any(|w| !self.own.contains(w))
    }

    pub fn staging_version_now(&self) -> Option<&str> {
        match &self.state {
            State::Downloading { version, .. } => Some(version.as_str()),
            State::Ready {
                refresh: Some(machine::Refresh::Staging { next, .. }),
                ..
            } => Some(next.as_str()),
            State::Installing {
                plan: Plan::Staging { next, .. },
                ..
            } => Some(next.as_str()),
            _ => None,
        }
    }

    pub fn take_apply_error(&mut self) -> Option<String> {
        self.apply_error.take()
    }

    /// Last persisted failed-apply classification and strike count, if any.
    pub fn failed_apply(&self) -> Option<&FailedApply> {
        self.failed_apply.as_ref()
    }

    fn ready_version_now(&self) -> Option<&str> {
        match &self.snapshot.state {
            View::Ready(v) => Some(v.as_str()),
            _ => None,
        }
    }

    fn checked_digest_for(&self, version: &str) -> Option<String> {
        self.checked_digest
            .as_ref()
            .filter(|(v, _)| v == version)
            .and_then(|(_, d)| d.clone())
            .or_else(|| {
                self.platform
                    .get()
                    .and_then(|p| p.pending_version_digest())
                    .filter(|(v, _)| v == version)
                    .and_then(|(_, d)| d)
            })
    }

    fn staged_digest_for(&self, version: &str) -> Option<String> {
        self.staged_digest
            .as_ref()
            .filter(|(v, _)| v == version)
            .and_then(|(_, d)| d.clone())
            .or_else(|| self.platform.get().and_then(|p| p.staged_digest()))
            .or_else(|| {
                self.checked_digest
                    .as_ref()
                    .filter(|(v, _)| v == version)
                    .and_then(|(_, d)| d.clone())
            })
    }

    fn is_checked_quarantined(&self, version: &str) -> bool {
        self.failed_apply
            .as_ref()
            .is_some_and(|f| f.is_quarantined(version, self.checked_digest_for(version).as_deref()))
    }

    fn is_staged_quarantined(&self, version: &str) -> bool {
        self.failed_apply
            .as_ref()
            .is_some_and(|f| f.is_quarantined(version, self.staged_digest_for(version).as_deref()))
    }

    /// Returns `true` when `state` is refreshing an already-staged `version` whose staged digest
    /// differs from the newly checked candidate digest (same-version rebuild).
    fn needs_same_version_restage(&self, version: &str) -> bool {
        let refreshing_same = match &self.state {
            State::Ready {
                info,
                refresh: Some(machine::Refresh::Checking { .. }),
            } => info.version == version,
            State::Installing {
                info,
                plan: Plan::Checking { .. },
            } => info.version == version,
            _ => false,
        };
        if refreshing_same
            && let (Some(staged), Some(checked)) = (
                self.staged_digest_for(version),
                self.checked_digest_for(version),
            )
        {
            !staged.eq_ignore_ascii_case(&checked)
        } else {
            false
        }
    }

    pub fn check(&mut self) -> Ticket {
        self.stage_backoff.reset();
        self.end_quiet_period();
        let t = self.ticket();
        self.dispatch(Event::CheckRequested(t));
        t
    }

    pub fn install(&mut self) -> Ticket {
        rune_core::marks::mark("update.click");
        if self.pending_install_click_epoch_us.is_none() {
            self.pending_install_click_epoch_us = crate::apply::resolve_click_epoch_us();
        }
        self.stage_backoff.reset();
        let t = self.ticket();
        self.dispatch(Event::InstallRequested(t));
        t
    }

    pub fn take_answer(&mut self, t: Ticket) -> Option<Answer> {
        self.answers.remove(&t)
    }

    pub fn forget(&mut self, t: Ticket) {
        self.answers.remove(&t);
        if self
            .pending_channel_switch
            .as_ref()
            .is_some_and(|p| p.ticket == t)
        {
            self.own.insert(t);
        }
        self.dispatch(Event::WaiterCancelled(t));
    }

    /// True once an active relaunch handoff handed off and the app must quit into the replacement
    /// build. Strictly distinct from [`Self::installs_on_quit`].
    pub fn handoff_quit(&self) -> bool {
        self.handoff_quit
    }

    /// Consumes the relaunch-quit latch once.
    pub fn take_handoff_quit(&mut self) -> bool {
        std::mem::take(&mut self.handoff_quit)
    }

    /// Whether quitting while a verified update is staged will apply it passively on exit without
    /// relaunching (`R-08`: strictly separate from [`Self::handoff_quit`]).
    pub fn installs_on_quit(&self) -> bool {
        self.install_on_quit_active
            || self.can_install_deferred_on_quit()
            || (!self.handoff_quit
                && !machine::is_relaunch_handoff_active(&self.state)
                && machine::can_install_on_quit(&self.state)
                && !self
                    .ready_version_now()
                    .is_some_and(|v| self.is_staged_quarantined(v))
                && self
                    .platform
                    .get()
                    .is_some_and(|p| self.install_on_quit_opt_in && p.supports_install_on_quit()))
    }

    pub fn relaunches(&self) -> bool {
        self.platform.get().is_some_and(|p| p.relaunches())
    }

    pub fn supports_install_on_quit(&self) -> bool {
        self.platform
            .get()
            .is_some_and(|p| p.supports_install_on_quit())
    }

    pub fn set_auto_check_enabled(&mut self, enabled: bool) {
        self.auto_check_enabled = enabled;
        if enabled {
            self.arm_ready_refresh_tick_if_configured();
        } else {
            self.cancel_ready_refresh_tick();
        }
    }

    pub fn set_install_on_quit(&mut self, enabled: bool) {
        self.install_on_quit_opt_in = enabled;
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

    fn start_scheduled_check(&mut self) {
        if self.hooks.holds_profile() == ProfileLease::NotHeld {
            return;
        }
        let t = self.ticket();
        self.own.insert(t);
        self.dispatch(Event::CheckRequested(t));
    }

    /// Drains worker messages and updates the UI snapshot. Returns `true` if `revision()` changed
    /// or a relaunch handoff quit is pending.
    pub fn poll(&mut self) -> bool {
        let before = self.revision;
        let had_pending_quit = self.pending_quit_attempt.is_some();
        loop {
            match self.messages.try_recv() {
                Ok(Message::Started(started)) => {
                    self.snapshot.version = started.platform.version().to_owned();
                    self.failed_apply = started.failed_apply;
                    if let Event::Started {
                        persisted: Some(ref ver),
                        ..
                    } = started.event
                    {
                        self.staged_digest = Some((ver.clone(), started.staged_digest));
                    }
                    self.platform.set(started.platform).ok();
                    self.apply_initial_quiet(started.quiet_state);
                    self.revision += 1;
                    self.dispatch(started.event);
                    self.flush_pending_channel_switch();
                }
                Ok(Message::CandidateDigest(attempt, ver, digest)) => {
                    if machine::active_attempt(&self.state) == Some(attempt) {
                        self.checked_digest = Some((ver, digest));
                    }
                }
                Ok(Message::StagedDigest(attempt, digest)) => {
                    if machine::active_attempt(&self.state) == Some(attempt) {
                        self.pending_staged_digest = Some(digest);
                    }
                }
                Ok(Message::ChannelSwitchFailed(attempt, active_channel, err)) => {
                    self.handle_channel_switch_failed(attempt, active_channel, err);
                }
                Ok(Message::FailedApply(failed_apply)) => {
                    self.failed_apply = failed_apply;
                }
                Ok(Message::Tick) => self.handle_scheduled_tick(false),
                Ok(Message::ReadyTick) => self.handle_scheduled_tick(true),
                Ok(Message::QuietExpired) => {
                    self.auto_install_held = None;
                    self.refresh_quiet_expiry(true);
                }
                Ok(Message::Event(event)) => {
                    if event == Event::Unavailable {
                        self.cancel_pending_channel_switch(View::Disabled);
                    }
                    self.dispatch(event);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        self.flush_deferred_handover();
        let progress = match self.staging_version_now() {
            Some(_) => self.progress.lock().ok().and_then(|p| p.progress),
            None => None,
        };
        if progress != self.snapshot.progress {
            self.snapshot.progress = progress;
            if self.observed.load(Ordering::Relaxed) {
                self.progress_revision += 1;
            }
        }
        self.refresh_quiet_expiry(false);
        self.maybe_start_auto_install();
        self.revision != before
            || self.handoff_quit
            || (!had_pending_quit && self.pending_quit_attempt.is_some())
    }

    fn observe(&mut self) {
        let observed = self.is_manual_check_active();
        if self.observed.swap(observed, Ordering::Relaxed) != observed {
            self.progress_revision += 1;
        }
    }

    fn ticket(&mut self) -> Ticket {
        self.next += 1;
        self.next
    }

    fn staging_version(&self, attempt: Attempt) -> Option<&str> {
        match &self.state {
            State::Downloading {
                attempt: a,
                version,
                ..
            } if *a == attempt => Some(version.as_str()),
            State::Ready {
                refresh:
                    Some(machine::Refresh::Staging {
                        attempt: a, next, ..
                    }),
                ..
            } if *a == attempt => Some(next.as_str()),
            State::Installing {
                plan: Plan::Staging {
                    attempt: a, next, ..
                },
                ..
            } if *a == attempt => Some(next.as_str()),
            _ => None,
        }
    }

    fn scheduled_check_only(&self, attempt: Attempt) -> bool {
        let waiters = match &self.state {
            State::Checking {
                attempt: a,
                waiters,
                ..
            } if *a == attempt => waiters,
            State::Ready {
                refresh:
                    Some(machine::Refresh::Checking {
                        attempt: a,
                        waiters,
                    }),
                ..
            } if *a == attempt => waiters,
            _ => return false,
        };
        !waiters.is_empty() && waiters.iter().all(|w| self.own.contains(w))
    }

    fn dispatch(&mut self, mut event: Event) {
        let was_ready = is_ready_view(&self.snapshot.state);
        let stage_succeeded = matches!(&event, Event::StageSucceeded(_));
        let check_settled = matches!(
            &event,
            Event::CheckSucceeded(_, _) | Event::CheckFailed(_, _)
        );
        match &event {
            Event::ApplyFailed(why) => self.apply_error = Some(why.clone()),
            Event::QuitApproved(a) | Event::QuitCancelled(a) => {
                if self.pending_quit_attempt == Some(*a) {
                    self.pending_quit_attempt = None;
                    self.auto_install_deferred_at_quit = false;
                }
            }
            Event::QuitDeferred(a) => {
                if self.pending_quit_attempt == Some(*a) {
                    self.auto_install_deferred_at_quit =
                        self.current_install_origin() == InstallOrigin::Automatic;
                    self.pending_quit_attempt = None;
                }
            }
            Event::Disposed => {
                self.pending_quit_attempt = None;
                self.cancel_pending_channel_switch(self.snapshot.state.clone());
            }
            Event::StageSucceeded(_) => self.stage_backoff.reset(),
            Event::StageFailed(attempt, err) | Event::StageFallback(attempt, _, err) => {
                if let Some(version) = self.staging_version(*attempt).map(str::to_owned) {
                    self.stage_backoff
                        .record_failure(version, err.clone(), now());
                }
            }
            Event::CheckSucceeded(attempt, Some(machine::Target::Restart(version))) => {
                if self.scheduled_check_only(*attempt) {
                    if self.is_checked_quarantined(version) {
                        event = Event::CheckSucceeded(*attempt, None);
                    } else if let Some(reason) =
                        self.stage_backoff.blocks(version, now()).map(str::to_owned)
                    {
                        event = Event::CheckFailed(*attempt, reason);
                    } else if self.needs_same_version_restage(version) {
                        event = Event::CheckSucceededRebuild(*attempt, version.clone());
                    }
                } else if self.needs_same_version_restage(version) {
                    event = Event::CheckSucceededRebuild(*attempt, version.clone());
                }
            }
            _ => {}
        }

        if matches!(event, Event::Disposed) {
            self.clear_deferred_handover();
        }
        let handover_abort = self.handover.settle_event(&event);
        let (next, effects) = machine::transition(&self.state, event);
        self.state = next;
        let view = machine::view(&self.state);
        let is_ready = is_ready_view(&view);
        if !matches!(self.state, State::Disposed(_)) {
            if (stage_succeeded && is_ready)
                || (!was_ready && is_ready)
                || (is_ready
                    && check_settled
                    && !matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. }))
            {
                self.auto_check
                    .step(AutoCheckEvent::EnteredReady { now: now() });
                self.arm_ready_refresh_tick_if_configured();
            } else if was_ready && !is_ready {
                self.auto_check.step(AutoCheckEvent::LeftReady);
                self.cancel_ready_refresh_tick();
            }
        }
        if stage_succeeded && let View::Ready(ref ver) = view {
            let staged_dig = self
                .pending_staged_digest
                .take()
                .flatten()
                .or_else(|| self.platform.get().and_then(|p| p.staged_digest()));
            self.staged_digest = Some((ver.clone(), staged_dig));
        } else if !matches!(view, View::Ready(_)) {
            self.pending_staged_digest = None;
            if !matches!(self.state, State::Installing { .. }) {
                self.staged_digest = None;
            }
        }
        if view != self.snapshot.state && !matches!(self.state, State::Disposed(_)) {
            self.snapshot.state = view;
            self.revision += 1;
        }
        let staging = self.staging_version_now();
        if staging != self.snapshot.staging.as_deref() {
            self.snapshot.staging = staging.map(str::to_owned);
            self.revision += 1;
        }
        if let Some(reason) = handover_abort {
            self.hooks.on_handover_abort(&reason);
        }
        for effect in effects {
            self.run(effect);
        }
        if !matches!(self.state, State::Installing { .. }) {
            self.pending_install_click_epoch_us = None;
        }
        self.observe();
    }

    fn run(&mut self, effect: Effect) {
        match effect {
            Effect::Check(a) => {
                if let Some(payload) = self.pending_channel_job.take() {
                    self.send(Job::SwitchChannel {
                        attempt: a,
                        channel: payload.channel,
                        previous_channel: payload.previous_channel,
                        switch: payload.switch,
                        feed: payload.feed,
                    });
                } else {
                    self.send(Job::Check(a));
                }
            }
            Effect::Stage(a) => {
                if let Ok(mut p) = self.progress.lock() {
                    *p = Published::default();
                }
                let version = self.staging_version(a).map(str::to_owned);
                self.send(Job::Stage(a, version));
            }
            Effect::AskQuit(a) => {
                if self.pending_quit_attempt != Some(a) {
                    self.pending_quit_attempt = Some(a);
                    self.revision += 1;
                }
                if let Some(requester) = self.quit_requester.clone() {
                    let tx = self.msg_tx.clone();
                    let wakers = self.wakers.clone();
                    let origin = self.current_install_origin();
                    requester(
                        a,
                        origin,
                        Box::new(move |decision| {
                            let ev = match decision {
                                QuitDecision::Approved => Event::QuitApproved(a),
                                QuitDecision::Cancelled => Event::QuitCancelled(a),
                                QuitDecision::Deferred => Event::QuitDeferred(a),
                            };
                            if tx.send(Message::Event(ev)).is_ok() {
                                wake_all(&wakers);
                            }
                        }),
                    );
                }
            }
            Effect::Restart(a) => self.start_or_defer_restart(a),
            Effect::External(a, url) => self.send(Job::External(a, url)),
            Effect::Cancel(a) => {
                self.cancelled_before.fetch_max(a, Ordering::AcqRel);
                if let Some(platform) = self.platform.get() {
                    platform.cancel_in_flight();
                }
            }
            Effect::Log(is_error, msg) => self.hooks.on_log(is_error, &msg),
            Effect::PersistSet(version) => {
                self.send(Job::PersistReady(version));
            }
            Effect::PersistClear => {
                self.send(Job::PersistClear);
            }
            Effect::ResolveChecks(tickets, view) => {
                self.answer(tickets, |_| Answer::Checked(view.clone()));
            }
            Effect::ResolveInstalls(tickets) => {
                self.answer(tickets, |_| Answer::Installed(Ok(())));
                if matches!(
                    self.state,
                    State::Installing {
                        plan: Plan::Quitting,
                        ..
                    }
                ) {
                    self.handoff_quit = true;
                }
            }
            Effect::RejectInstalls(tickets, why) => {
                self.answer(tickets, |_| Answer::Installed(Err(why.clone())));
            }
        }
    }

    fn answer(&mut self, tickets: Vec<Ticket>, f: impl Fn(Ticket) -> Answer) {
        for t in tickets {
            if !self.own.remove(&t) {
                self.answers.insert(t, f(t));
                self.revision += 1;
            }
        }
    }

    fn send(&mut self, job: Job) {
        if let Err(err) = self.jobs.send(job) {
            let reason = "Updater background queue is unavailable".to_owned();
            let event = match err.0 {
                Job::Init(_) => Event::Unavailable,
                Job::Check(a) => Event::CheckFailed(a, reason),
                Job::SwitchChannel {
                    attempt,
                    previous_channel,
                    ..
                } => {
                    if self.snapshot.channel != previous_channel {
                        self.snapshot.channel = previous_channel;
                        self.revision += 1;
                    }
                    Event::CheckFailed(attempt, reason)
                }
                Job::Stage(a, _) => Event::StageFailed(a, reason),
                Job::Install(a, _, _, _) => Event::RestartFailed(a, reason),
                Job::External(a, _) => Event::ExternalFailed(a, reason),
                Job::PersistReady(_) | Job::PersistClear | Job::PersistQuiet(_) => return,
            };
            self.dispatch(event);
        }
    }
}
