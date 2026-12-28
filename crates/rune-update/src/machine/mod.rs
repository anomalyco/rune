//! Explicit updater lifecycle state machine.
//!
//! One machine per application process answers check and install requests from every window.
//! Callers waiting on a check or install are tracked by [`Waiter`] ticket in the phase that will
//! answer them; `Meta::issued` and each phase's [`Attempt`] fence platform results so stale async
//! replies never mutate state.
//!
//! Restart installations pass through [`Plan::AwaitingQuit`] and emit [`Effect::AskQuit`] so the
//! host application can run `App::on_quit_request` consent before touching disk or spawning the
//! out-of-process `--apply-update` handoff supervisor.

#![forbid(unsafe_code)]

mod settle;
mod step;

pub use step::transition;

pub type Waiter = u64;
pub type Attempt = u64;

/// What a check found newer than the running build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Already published at the install path; this process still runs the previous image.
    Installed(String),
    /// Download and stage it, then restart into it.
    Restart(String),
    /// Offer its manual download at `url`.
    External { version: String, url: String },
}

/// Snapshot of updater state rendered by windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// The worker is still inspecting the install and its signature.
    Starting,
    /// No updater runs in this build (unsupported platform, unsigned build, or policy suppressed).
    Disabled,
    Idle,
    Checking,
    Downloading(String),
    UpToDate,
    Installed(String),
    Ready(String),
    /// A newer release to download manually.
    DownloadRequired(String),
    Installing(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub current: String,
    /// The last attempt id issued; a result for any other attempt is stale.
    pub issued: Attempt,
    /// Whether the platform can open an external download link.
    pub external: bool,
}

/// A silent check running while an external download stays offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalRefresh {
    pub attempt: Attempt,
    pub waiters: Vec<Waiter>,
}

/// A silent check, then possibly a download of a newer release, while a staged update stays ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refresh {
    Checking {
        attempt: Attempt,
        waiters: Vec<Waiter>,
    },
    Staging {
        attempt: Attempt,
        next: String,
        waiters: Box<[Waiter]>,
    },
}

/// Boxed payload for [`Plan::ExternalChecking`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCheckingPlan {
    pub url: String,
    pub attempt: Attempt,
    pub waiters: Vec<Waiter>,
}

/// The step an installation is currently at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Checking {
        attempt: Attempt,
        waiters: Vec<Waiter>,
    },
    Staging {
        attempt: Attempt,
        next: String,
        waiters: Box<[Waiter]>,
    },
    /// Waiting on `App::on_quit_request` consent before touching disk or spawning `--apply-update`.
    AwaitingQuit {
        attempt: Attempt,
    },
    Restarting {
        attempt: Attempt,
    },
    Quitting,
    ExternalChecking(Box<ExternalCheckingPlan>),
    Opening {
        url: String,
        attempt: Attempt,
    },
}

/// Cold metadata and waiter tail for [`State::Downloading`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadingInfo {
    pub meta: Meta,
    pub waiters: Vec<Waiter>,
}

/// Cold metadata and version tail for [`State::Ready`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyInfo {
    pub meta: Meta,
    pub version: String,
}

/// Boxed payload for [`State::DownloadRequired`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRequiredState {
    pub meta: Meta,
    pub version: String,
    pub url: String,
    pub refresh: Option<ExternalRefresh>,
}

/// Cold metadata, version, and install waiters for [`State::Installing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallingInfo {
    pub meta: Meta,
    pub version: String,
    pub installs: Vec<Waiter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Starting {
        waiters: Vec<Waiter>,
    },
    Disabled,
    Idle(Meta),
    Checking {
        meta: Box<Meta>,
        attempt: Attempt,
        waiters: Vec<Waiter>,
    },
    Downloading {
        info: Box<DownloadingInfo>,
        attempt: Attempt,
        version: String,
    },
    UpToDate(Meta),
    Installed {
        meta: Box<Meta>,
        version: String,
    },
    Ready {
        info: Box<ReadyInfo>,
        refresh: Option<Refresh>,
    },
    DownloadRequired(Box<DownloadRequiredState>),
    Installing {
        info: Box<InstallingInfo>,
        plan: Plan,
    },
    Error {
        meta: Box<Meta>,
        message: String,
    },
    Disposed(View),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The worker inspected the running install: its version, any persisted staged version, and
    /// whether external download links can be opened.
    Started {
        current: String,
        persisted: Option<String>,
        external: bool,
    },
    /// This build has no updater.
    Unavailable,
    CheckRequested(Waiter),
    /// Cancel any in-progress check/stage attempt, discard staged state, and start a fresh check
    /// after switching the feed channel at runtime.
    ChannelSwitchRequested(Waiter),
    InstallRequested(Waiter),
    WaiterCancelled(Waiter),
    /// The feed's current release when it differs from the running one, `None` when up to date.
    CheckSucceeded(Attempt, Option<Target>),
    /// Like [`Self::CheckSucceeded`] for a same-version rebuilt payload whose digest differs from
    /// the currently staged bundle: forces re-staging instead of keeping the old stage.
    CheckSucceededRebuild(Attempt, String),
    CheckFailed(Attempt, String),
    StageSucceeded(Attempt),
    /// A verified newer release appeared while this attempt was downloading: cancel it and stage
    /// the newer version while preserving any already-staged release and all waiting callers.
    StageSuperseded(Attempt, String),
    StageFailed(Attempt, String),
    /// In-app staging failed on a platform with a manual download link: fall back to `DownloadRequired`.
    StageFallback(Attempt, String, String),
    /// Host `App::on_quit_request` approved the update restart for this attempt.
    QuitApproved(Attempt),
    /// Host `App::on_quit_request` cancelled the update restart (user clicked Cancel or SessionEnd).
    QuitCancelled(Attempt),
    /// Host synchronously deferred the quit request without approval; return cleanly to `Ready`.
    QuitDeferred(Attempt),
    RestartSucceeded(Attempt),
    RestartFailed(Attempt, String),
    /// Install failed and invalidated/removed the staged bundle; leave `Ready` and clear persisted state.
    RestartInvalidated(Attempt, String),
    /// In-app install failed on a platform with a manual download link: report error and offer download.
    RestartFallback(Attempt, String, String),
    ExternalSucceeded(Attempt),
    ExternalFailed(Attempt, String),
    /// An out-of-process update helper failed to put the staged bundle in place.
    ApplyFailed(String),
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Check(Attempt),
    Stage(Attempt),
    /// Ask the host application for quit consent (`App::on_quit_request`) before relaunching.
    AskQuit(Attempt),
    Restart(Attempt),
    /// Open the external download at the URL.
    External(Attempt, String),
    Cancel(Attempt),
    PersistSet(String),
    PersistClear,
    ResolveChecks(Vec<Waiter>, View),
    ResolveInstalls(Vec<Waiter>),
    RejectInstalls(Vec<Waiter>, String),
    Log(bool, String),
}

pub type Transition = (State, Vec<Effect>);

pub(super) const NOT_READY: &str = "Update is not ready to install";
pub(super) const STOPPED: &str = "Updater stopped";
pub(super) const QUIT_CANCELLED: &str = "Update cancelled";
pub(super) const EXTERNAL_UNAVAILABLE: &str = "External installer is unavailable";
pub(super) const CHANNEL_CHANGED: &str = "Feed channel changed";

/// The starting state, until the worker reports whether this build updates.
pub fn init() -> State {
    State::Starting {
        waiters: Vec::new(),
    }
}

pub(super) fn ready_state(meta: Meta, version: String, refresh: Option<Refresh>) -> State {
    State::Ready {
        info: Box::new(ReadyInfo { meta, version }),
        refresh,
    }
}

pub(super) fn download_required_state(
    meta: Meta,
    version: String,
    url: String,
    refresh: Option<ExternalRefresh>,
) -> State {
    State::DownloadRequired(Box::new(DownloadRequiredState {
        meta,
        version,
        url,
        refresh,
    }))
}

pub(super) fn installing_state(
    meta: Meta,
    version: String,
    plan: Plan,
    installs: Vec<Waiter>,
) -> State {
    State::Installing {
        info: Box::new(InstallingInfo {
            meta,
            version,
            installs,
        }),
        plan,
    }
}

pub fn view(state: &State) -> View {
    match state {
        State::Starting { .. } => View::Starting,
        State::Disabled => View::Disabled,
        State::Idle(_) => View::Idle,
        State::Checking { .. } => View::Checking,
        State::Downloading { version, .. } => View::Downloading(version.clone()),
        State::UpToDate(_) => View::UpToDate,
        State::Installed { version, .. } => View::Installed(version.clone()),
        State::Ready { info, .. } => View::Ready(info.version.clone()),
        State::DownloadRequired(d) => View::DownloadRequired(d.version.clone()),
        State::Installing { info, .. } => View::Installing(info.version.clone()),
        State::Error { message, .. } => View::Error(message.clone()),
        State::Disposed(last) => last.clone(),
    }
}

/// Returns the currently active fenced attempt id, if any asynchronous phase is in flight.
pub fn active_attempt(state: &State) -> Option<Attempt> {
    match state {
        State::Checking { attempt, .. } | State::Downloading { attempt, .. } => Some(*attempt),
        State::Ready {
            refresh: Some(Refresh::Checking { attempt, .. } | Refresh::Staging { attempt, .. }),
            ..
        } => Some(*attempt),
        State::DownloadRequired(d) => d.refresh.as_ref().map(|r| r.attempt),
        State::Installing {
            plan:
                Plan::Checking { attempt, .. }
                | Plan::Staging { attempt, .. }
                | Plan::AwaitingQuit { attempt }
                | Plan::Restarting { attempt }
                | Plan::Opening { attempt, .. },
            ..
        } => Some(*attempt),
        State::Installing {
            plan: Plan::ExternalChecking(p),
            ..
        } => Some(p.attempt),
        _ => None,
    }
}

/// True when an in-app relaunch handoff is already in progress or quitting into the update.
/// Callers must never start a separate install-on-quit pass while this returns `true`.
pub fn is_relaunch_handoff_active(state: &State) -> bool {
    matches!(
        state,
        State::Installing {
            plan: Plan::Restarting { .. } | Plan::Quitting,
            ..
        }
    )
}

/// True when a staged bundle is idle and eligible for an install-on-quit pass without overlapping
/// an active relaunch handoff, quit prompt, or active disk stage.
pub fn can_install_on_quit(state: &State) -> bool {
    matches!(
        state,
        State::Ready {
            refresh: None | Some(Refresh::Checking { .. }),
            ..
        }
    )
}

pub(super) fn meta(state: &State) -> Meta {
    match state {
        State::Idle(m) | State::UpToDate(m) => m.clone(),
        State::Installed { meta, .. }
        | State::Checking { meta, .. }
        | State::Error { meta, .. } => (**meta).clone(),
        State::Downloading { info, .. } => info.meta.clone(),
        State::Ready { info, .. } => info.meta.clone(),
        State::DownloadRequired(d) => d.meta.clone(),
        State::Installing { info, .. } => info.meta.clone(),
        State::Starting { .. } | State::Disabled | State::Disposed(_) => Meta {
            current: String::new(),
            issued: 0,
            external: false,
        },
    }
}

pub(super) fn issue(state: &State) -> (Meta, Attempt) {
    let mut m = meta(state);
    m.issued += 1;
    let attempt = m.issued;
    (m, attempt)
}

/// The callers waiting on the check `state` runs (a plain check, a silent refresh or an
/// installation's last check, and the download each may start).
pub fn check_waiters(state: &State) -> Vec<Waiter> {
    match state {
        State::Starting { waiters } | State::Checking { waiters, .. } => waiters.clone(),
        State::Downloading { info, .. } => info.waiters.clone(),
        State::Ready {
            refresh: Some(Refresh::Checking { waiters, .. }),
            ..
        } => waiters.clone(),
        State::Ready {
            refresh: Some(Refresh::Staging { waiters, .. }),
            ..
        } => waiters.to_vec(),
        State::DownloadRequired(d) => d
            .refresh
            .as_ref()
            .map_or_else(Vec::new, |r| r.waiters.clone()),
        State::Installing {
            plan: Plan::Checking { waiters, .. },
            ..
        } => waiters.clone(),
        State::Installing {
            plan: Plan::Staging { waiters, .. },
            ..
        } => waiters.to_vec(),
        State::Installing {
            plan: Plan::ExternalChecking(p),
            ..
        } => p.waiters.clone(),
        _ => Vec::new(),
    }
}

pub(super) fn plus(waiters: &[Waiter], w: Waiter) -> Vec<Waiter> {
    let mut out = waiters.to_vec();
    out.push(w);
    out
}

pub(super) fn push_resolve_installs(effects: &mut Vec<Effect>, installs: &[Waiter]) {
    if !installs.is_empty() {
        effects.push(Effect::ResolveInstalls(installs.to_vec()));
    }
}

pub(super) fn push_reject_installs(
    effects: &mut Vec<Effect>,
    installs: &[Waiter],
    message: String,
) {
    if !installs.is_empty() {
        effects.push(Effect::RejectInstalls(installs.to_vec(), message));
    }
}

pub(super) fn with_checks(
    state: State,
    waiters: Vec<Waiter>,
    mut effects: Vec<Effect>,
) -> Transition {
    if !waiters.is_empty() {
        effects.push(Effect::ResolveChecks(waiters, view(&state)));
    }
    (state, effects)
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Refresh>() <= 56);
    assert!(std::mem::size_of::<Plan>() <= 56);
    assert!(std::mem::size_of::<State>() <= 72);
    assert!(std::mem::size_of::<View>() <= 32);
    assert!(std::mem::size_of::<Event>() <= 72);
};
