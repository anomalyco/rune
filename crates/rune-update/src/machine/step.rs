//! Top-level transition entry and caller-initiated check/install/cancel handlers.

#![forbid(unsafe_code)]

use super::settle::settle;
use super::{
    Attempt, CHANNEL_CHANGED, DownloadingInfo, EXTERNAL_UNAVAILABLE, Effect, Event,
    ExternalCheckingPlan, ExternalRefresh, Meta, NOT_READY, Plan, Refresh, STOPPED, State,
    Transition, View, Waiter, active_attempt, check_waiters, download_required_state,
    installing_state, issue, plus, push_reject_installs, ready_state, view, with_checks,
};

pub fn transition(state: &State, event: Event) -> Transition {
    if let State::Disposed(_) = state {
        return after_dispose(state, event);
    }
    if event == Event::Disposed {
        return dispose(state);
    }
    if let Event::ApplyFailed(message) = event {
        return match state {
            State::Idle(meta) => (
                State::Error {
                    meta: Box::new(meta.clone()),
                    message,
                },
                Vec::new(),
            ),
            _ => (state.clone(), Vec::new()),
        };
    }
    if let State::Starting { waiters } = state {
        return starting(waiters, event);
    }
    if *state == State::Disabled {
        return match event {
            Event::CheckRequested(w) | Event::ChannelSwitchRequested(w) => {
                with_checks(state.clone(), vec![w], Vec::new())
            }
            Event::InstallRequested(w) => (
                state.clone(),
                vec![Effect::RejectInstalls(vec![w], NOT_READY.into())],
            ),
            _ => (state.clone(), Vec::new()),
        };
    }
    match event {
        Event::CheckRequested(w) => check_requested(state, w),
        Event::ChannelSwitchRequested(w) => channel_switch_requested(state, w),
        Event::InstallRequested(w) => install_requested(state, w),
        Event::WaiterCancelled(w) => waiter_cancelled(state, w),
        settled => {
            if attempt_of(&settled) != active_attempt(state) {
                return (state.clone(), Vec::new());
            }
            settle(state, settled)
        }
    }
}

fn starting(waiters: &[Waiter], event: Event) -> Transition {
    match event {
        Event::Started {
            current,
            persisted,
            external,
        } => {
            let mut effects = if persisted.as_deref() == Some(current.as_str()) {
                vec![Effect::PersistClear]
            } else {
                Vec::new()
            };
            let idle = State::Idle(Meta {
                current,
                issued: 0,
                external,
            });
            if waiters.is_empty() {
                return (idle, effects);
            }
            let (meta, attempt) = issue(&idle);
            effects.push(Effect::Check(attempt));
            (
                State::Checking {
                    meta: Box::new(meta),
                    attempt,
                    waiters: waiters.to_vec(),
                },
                effects,
            )
        }
        Event::Unavailable => with_checks(State::Disabled, waiters.to_vec(), Vec::new()),
        Event::CheckRequested(w) => (
            State::Starting {
                waiters: plus(waiters, w),
            },
            Vec::new(),
        ),
        Event::InstallRequested(w) => (
            State::Starting {
                waiters: waiters.to_vec(),
            },
            vec![Effect::RejectInstalls(vec![w], NOT_READY.into())],
        ),
        Event::WaiterCancelled(w) => (
            State::Starting {
                waiters: waiters.iter().copied().filter(|x| *x != w).collect(),
            },
            Vec::new(),
        ),
        _ => (
            State::Starting {
                waiters: waiters.to_vec(),
            },
            Vec::new(),
        ),
    }
}

fn after_dispose(state: &State, event: Event) -> Transition {
    match event {
        Event::CheckRequested(w) | Event::ChannelSwitchRequested(w) => {
            with_checks(state.clone(), vec![w], Vec::new())
        }
        Event::InstallRequested(w) => (
            state.clone(),
            vec![Effect::RejectInstalls(vec![w], STOPPED.into())],
        ),
        _ => (state.clone(), Vec::new()),
    }
}

// Platform work still running is cancelled and every caller hears now. The restart handoff
// is left to finish.
fn dispose(state: &State) -> Transition {
    let last = view(state);
    let mut effects = Vec::new();
    if let Some(attempt) = active_attempt(state)
        && !matches!(
            state,
            State::Installing {
                plan: Plan::Restarting { .. },
                ..
            }
        )
    {
        effects.push(Effect::Cancel(attempt));
    }
    if let State::Installing { info, .. } = state
        && !info.installs.is_empty()
    {
        effects.push(Effect::RejectInstalls(
            info.installs.clone(),
            STOPPED.into(),
        ));
    }
    with_checks(State::Disposed(last), check_waiters(state), effects)
}

fn check_requested(state: &State, w: Waiter) -> Transition {
    match state {
        State::Idle(_) | State::UpToDate(_) | State::Installed { .. } | State::Error { .. } => {
            let (meta, attempt) = issue(state);
            (
                State::Checking {
                    meta: Box::new(meta),
                    attempt,
                    waiters: vec![w],
                },
                vec![Effect::Check(attempt)],
            )
        }
        State::Checking {
            meta,
            attempt,
            waiters,
        } => (
            State::Checking {
                meta: meta.clone(),
                attempt: *attempt,
                waiters: plus(waiters, w),
            },
            Vec::new(),
        ),
        State::Downloading {
            info,
            attempt,
            version,
        } => (
            State::Downloading {
                info: Box::new(DownloadingInfo {
                    meta: info.meta.clone(),
                    waiters: plus(&info.waiters, w),
                }),
                attempt: *attempt,
                version: version.clone(),
            },
            Vec::new(),
        ),
        State::Ready {
            info,
            refresh: Some(refresh),
        } => {
            let refresh = match refresh {
                Refresh::Checking { attempt, waiters } => Refresh::Checking {
                    attempt: *attempt,
                    waiters: plus(waiters, w),
                },
                Refresh::Staging {
                    attempt,
                    next,
                    waiters,
                } => Refresh::Staging {
                    attempt: *attempt,
                    next: next.clone(),
                    waiters: plus(waiters, w).into_boxed_slice(),
                },
            };
            (
                ready_state(info.meta.clone(), info.version.clone(), Some(refresh)),
                Vec::new(),
            )
        }
        State::Ready {
            info,
            refresh: None,
        } => {
            let (meta, attempt) = issue(state);
            (
                ready_state(
                    meta,
                    info.version.clone(),
                    Some(Refresh::Checking {
                        attempt,
                        waiters: vec![w],
                    }),
                ),
                vec![Effect::Check(attempt)],
            )
        }
        State::DownloadRequired(d) => match &d.refresh {
            Some(r) => {
                let refresh = ExternalRefresh {
                    attempt: r.attempt,
                    waiters: plus(&r.waiters, w),
                };
                (
                    download_required_state(
                        d.meta.clone(),
                        d.version.clone(),
                        d.url.clone(),
                        Some(refresh),
                    ),
                    Vec::new(),
                )
            }
            None => {
                let (meta, attempt) = issue(state);
                let refresh = ExternalRefresh {
                    attempt,
                    waiters: vec![w],
                };
                (
                    download_required_state(meta, d.version.clone(), d.url.clone(), Some(refresh)),
                    vec![Effect::Check(attempt)],
                )
            }
        },
        _ => with_checks(state.clone(), vec![w], Vec::new()),
    }
}

fn channel_switch_requested(state: &State, w: Waiter) -> Transition {
    if matches!(
        state,
        State::Installing {
            plan: Plan::Restarting { .. } | Plan::Quitting,
            ..
        }
    ) {
        return with_checks(state.clone(), vec![w], Vec::new());
    }
    let mut effects = Vec::new();
    if let Some(old_attempt) = active_attempt(state) {
        effects.push(Effect::Cancel(old_attempt));
    }
    if matches!(
        state,
        State::Downloading { .. }
            | State::Ready { .. }
            | State::DownloadRequired(_)
            | State::Installing { .. }
    ) {
        effects.push(Effect::PersistClear);
    }
    if let State::Installing { info, .. } = state {
        push_reject_installs(&mut effects, &info.installs, CHANNEL_CHANGED.into());
    }
    let old_waiters = check_waiters(state);
    if !old_waiters.is_empty() {
        effects.push(Effect::ResolveChecks(old_waiters, View::Idle));
    }
    let (meta, attempt) = issue(state);
    effects.push(Effect::Check(attempt));
    (
        State::Checking {
            meta: Box::new(meta),
            attempt,
            waiters: vec![w],
        },
        effects,
    )
}

fn install_requested(state: &State, w: Waiter) -> Transition {
    match state {
        State::Installing {
            plan: Plan::Quitting,
            ..
        } => (state.clone(), vec![Effect::ResolveInstalls(vec![w])]),
        State::Installing { info, plan } => (
            installing_state(
                info.meta.clone(),
                info.version.clone(),
                plan.clone(),
                plus(&info.installs, w),
            ),
            Vec::new(),
        ),
        State::Ready {
            info,
            refresh: Some(refresh),
        } => {
            let plan = match refresh.clone() {
                Refresh::Checking { attempt, waiters } => Plan::Checking { attempt, waiters },
                Refresh::Staging {
                    attempt,
                    next,
                    waiters,
                } => Plan::Staging {
                    attempt,
                    next,
                    waiters,
                },
            };
            (
                installing_state(info.meta.clone(), info.version.clone(), plan, vec![w]),
                Vec::new(),
            )
        }
        // A verified update is already staged and ready: request quit consent before touching
        // disk or spawning `--apply-update`.
        State::Ready {
            info,
            refresh: None,
        } => {
            let (meta, attempt) = issue(state);
            (
                installing_state(
                    meta,
                    info.version.clone(),
                    Plan::AwaitingQuit { attempt },
                    vec![w],
                ),
                vec![Effect::AskQuit(attempt)],
            )
        }
        State::DownloadRequired(d) if !d.meta.external => (
            state.clone(),
            vec![Effect::RejectInstalls(vec![w], EXTERNAL_UNAVAILABLE.into())],
        ),
        State::DownloadRequired(d) => match &d.refresh {
            Some(r) => {
                let plan = Plan::ExternalChecking(Box::new(ExternalCheckingPlan {
                    url: d.url.clone(),
                    attempt: r.attempt,
                    waiters: r.waiters.clone(),
                }));
                (
                    installing_state(d.meta.clone(), d.version.clone(), plan, vec![w]),
                    Vec::new(),
                )
            }
            None => {
                let (meta, attempt) = issue(state);
                let plan = Plan::ExternalChecking(Box::new(ExternalCheckingPlan {
                    url: d.url.clone(),
                    attempt,
                    waiters: Vec::new(),
                }));
                (
                    installing_state(meta, d.version.clone(), plan, vec![w]),
                    vec![Effect::Check(attempt)],
                )
            }
        },
        _ => (
            state.clone(),
            vec![Effect::RejectInstalls(vec![w], NOT_READY.into())],
        ),
    }
}

fn waiter_cancelled(state: &State, w: Waiter) -> Transition {
    let mut next = state.clone();
    match &mut next {
        State::Checking { waiters, .. } => waiters.retain(|x| *x != w),
        State::Downloading { info, .. } => info.waiters.retain(|x| *x != w),
        State::Ready {
            refresh: Some(Refresh::Checking { waiters, .. }),
            ..
        } => waiters.retain(|x| *x != w),
        State::Ready {
            refresh: Some(Refresh::Staging { waiters, .. }),
            ..
        } => {
            *waiters = waiters.iter().copied().filter(|x| *x != w).collect();
        }
        State::DownloadRequired(d) => {
            if let Some(r) = &mut d.refresh {
                r.waiters.retain(|x| *x != w);
            }
        }
        State::Installing { info, plan } => {
            info.installs.retain(|x| *x != w);
            match plan {
                Plan::Checking { waiters, .. } => waiters.retain(|x| *x != w),
                Plan::Staging { waiters, .. } => {
                    *waiters = waiters.iter().copied().filter(|x| *x != w).collect()
                }
                Plan::ExternalChecking(p) => p.waiters.retain(|x| *x != w),
                Plan::AwaitingQuit { .. }
                | Plan::Restarting { .. }
                | Plan::Quitting
                | Plan::Opening { .. } => {}
            }
        }
        _ => {}
    }
    (next, Vec::new())
}

fn attempt_of(event: &Event) -> Option<Attempt> {
    match event {
        Event::CheckSucceeded(a, _)
        | Event::CheckSucceededRebuild(a, _)
        | Event::CheckFailed(a, _)
        | Event::StageSucceeded(a)
        | Event::StageFailed(a, _)
        | Event::StageFallback(a, _, _)
        | Event::QuitApproved(a)
        | Event::QuitCancelled(a)
        | Event::QuitDeferred(a)
        | Event::RestartSucceeded(a)
        | Event::RestartFailed(a, _)
        | Event::RestartInvalidated(a, _)
        | Event::RestartFallback(a, _, _)
        | Event::ExternalSucceeded(a)
        | Event::ExternalFailed(a, _) => Some(*a),
        _ => None,
    }
}
