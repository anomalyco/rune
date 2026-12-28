//! Asynchronous settlement handlers for check, stage, quit-consent, restart, and external phases.

#![forbid(unsafe_code)]

use super::{
    DownloadingInfo, EXTERNAL_UNAVAILABLE, Effect, Event, Meta, Plan, QUIT_CANCELLED, Refresh,
    State, Target, Transition, Waiter, download_required_state, installing_state, issue, meta,
    push_reject_installs, push_resolve_installs, ready_state, with_checks,
};

pub(super) fn settle(state: &State, event: Event) -> Transition {
    match state {
        State::Checking { meta, waiters, .. } => match event {
            Event::CheckSucceeded(_, target) => discovered(state, target, waiters.clone()),
            Event::CheckSucceededRebuild(_, next) => {
                discovered(state, Some(Target::Restart(next)), waiters.clone())
            }
            Event::CheckFailed(_, message) => with_checks(
                State::Error {
                    meta: meta.clone(),
                    message,
                },
                waiters.clone(),
                Vec::new(),
            ),
            _ => (state.clone(), Vec::new()),
        },
        State::Downloading {
            info,
            attempt,
            version,
        } => match event {
            Event::StageSucceeded(_) => with_checks(
                ready_state(info.meta.clone(), version.clone(), None),
                info.waiters.clone(),
                vec![Effect::PersistSet(version.clone())],
            ),
            Event::StageSuperseded(_, next) if next != *version => {
                let (meta, new_attempt) = issue(state);
                (
                    State::Downloading {
                        info: Box::new(DownloadingInfo {
                            meta,
                            waiters: info.waiters.clone(),
                        }),
                        attempt: new_attempt,
                        version: next,
                    },
                    vec![Effect::Cancel(*attempt), Effect::Stage(new_attempt)],
                )
            }
            Event::StageFallback(_, url, message) => with_checks(
                download_required_state(info.meta.clone(), version.clone(), url, None),
                info.waiters.clone(),
                vec![
                    Effect::PersistClear,
                    Effect::Log(
                        true,
                        format!("staging failed, falling back to download link: {message}"),
                    ),
                ],
            ),
            Event::StageFailed(_, message) => with_checks(
                State::Error {
                    meta: Box::new(info.meta.clone()),
                    message,
                },
                info.waiters.clone(),
                Vec::new(),
            ),
            _ => (state.clone(), Vec::new()),
        },
        State::Ready {
            info,
            refresh: Some(refresh),
        } => refresh_settled(&info.meta, &info.version, refresh, state, event),
        State::DownloadRequired(d) => {
            let Some(r) = &d.refresh else {
                return (state.clone(), Vec::new());
            };
            match event {
                Event::CheckSucceeded(_, target) => discovered(state, target, r.waiters.clone()),
                Event::CheckSucceededRebuild(_, next) => {
                    discovered(state, Some(Target::Restart(next)), r.waiters.clone())
                }
                Event::CheckFailed(_, message) => {
                    let offered = download_required_state(
                        d.meta.clone(),
                        d.version.clone(),
                        d.url.clone(),
                        None,
                    );
                    with_checks(
                        offered,
                        r.waiters.clone(),
                        vec![external_refresh_failed(&message)],
                    )
                }
                _ => (state.clone(), Vec::new()),
            }
        }
        State::Installing {
            info,
            plan: plan @ (Plan::ExternalChecking(_) | Plan::Opening { .. }),
        } => external_settled(
            &info.meta,
            &info.version,
            plan,
            &info.installs,
            state,
            event,
        ),
        State::Installing { info, plan } => restart_settled(
            &info.meta,
            &info.version,
            plan,
            &info.installs,
            state,
            event,
        ),
        _ => (state.clone(), Vec::new()),
    }
}

fn refresh_settled(
    meta: &Meta,
    version: &str,
    refresh: &Refresh,
    state: &State,
    event: Event,
) -> Transition {
    let ready = ready_state(meta.clone(), version.to_owned(), None);
    match (refresh, event) {
        (Refresh::Checking { waiters, .. }, Event::CheckSucceeded(_, target)) => {
            if keeps_staged(version, target.as_ref()) {
                return with_checks(ready, waiters.clone(), Vec::new());
            }
            let Some(Target::Restart(next)) = target else {
                return discovered(state, target, waiters.clone());
            };
            let (meta, attempt) = issue(state);
            (
                ready_state(
                    meta,
                    version.to_owned(),
                    Some(Refresh::Staging {
                        attempt,
                        next,
                        waiters: waiters.clone().into_boxed_slice(),
                    }),
                ),
                vec![Effect::Stage(attempt)],
            )
        }
        (Refresh::Checking { waiters, .. }, Event::CheckSucceededRebuild(_, next)) => {
            let (meta, attempt) = issue(state);
            (
                ready_state(
                    meta,
                    version.to_owned(),
                    Some(Refresh::Staging {
                        attempt,
                        next,
                        waiters: waiters.clone().into_boxed_slice(),
                    }),
                ),
                vec![Effect::Stage(attempt)],
            )
        }
        (Refresh::Staging { next, waiters, .. }, Event::StageSucceeded(_)) => with_checks(
            ready_state(meta.clone(), next.clone(), None),
            waiters.to_vec(),
            vec![Effect::PersistSet(next.clone())],
        ),
        (
            Refresh::Staging {
                attempt,
                next,
                waiters,
            },
            Event::StageSuperseded(_, newer),
        ) if newer != *next => {
            let (meta, new_attempt) = issue(state);
            (
                ready_state(
                    meta,
                    version.to_owned(),
                    Some(Refresh::Staging {
                        attempt: new_attempt,
                        next: newer,
                        waiters: waiters.clone(),
                    }),
                ),
                vec![Effect::Cancel(*attempt), Effect::Stage(new_attempt)],
            )
        }
        (
            Refresh::Checking { waiters, .. },
            Event::CheckFailed(_, message) | Event::StageFailed(_, message),
        ) => with_checks(
            ready,
            waiters.clone(),
            vec![staged_refresh_failed(version, &message)],
        ),
        (
            Refresh::Staging { waiters, .. },
            Event::CheckFailed(_, message)
            | Event::StageFailed(_, message)
            | Event::StageFallback(_, _, message),
        ) => with_checks(
            ready,
            waiters.to_vec(),
            vec![staged_refresh_failed(version, &message)],
        ),
        _ => (state.clone(), Vec::new()),
    }
}

fn restart_settled(
    meta: &Meta,
    version: &str,
    plan: &Plan,
    installs: &[Waiter],
    state: &State,
    event: Event,
) -> Transition {
    match (plan, event) {
        (Plan::Checking { waiters, .. }, Event::CheckSucceeded(_, target)) => {
            if keeps_staged(version, target.as_ref()) {
                return ask_quit(state, version, waiters.clone(), Vec::new());
            }
            let next = match target {
                Some(Target::Restart(next)) => next,
                external => {
                    let (next, mut effects) = discovered(state, external, waiters.clone());
                    push_resolve_installs(&mut effects, installs);
                    return (next, effects);
                }
            };
            let (meta, attempt) = issue(state);
            let plan = Plan::Staging {
                attempt,
                next,
                waiters: waiters.clone().into_boxed_slice(),
            };
            (
                installing_state(meta, version.to_owned(), plan, installs.to_vec()),
                vec![Effect::Stage(attempt)],
            )
        }
        (Plan::Checking { waiters, .. }, Event::CheckSucceededRebuild(_, next)) => {
            let (meta, attempt) = issue(state);
            let plan = Plan::Staging {
                attempt,
                next,
                waiters: waiters.clone().into_boxed_slice(),
            };
            (
                installing_state(meta, version.to_owned(), plan, installs.to_vec()),
                vec![Effect::Stage(attempt)],
            )
        }
        (Plan::Checking { waiters, .. }, Event::CheckFailed(_, message)) => ask_quit(
            state,
            version,
            waiters.clone(),
            vec![staged_refresh_failed(version, &message)],
        ),
        (
            Plan::Staging { waiters, .. },
            Event::StageFailed(_, message) | Event::StageFallback(_, _, message),
        ) => ask_quit(
            state,
            version,
            waiters.to_vec(),
            vec![staged_refresh_failed(version, &message)],
        ),
        (Plan::Staging { next, waiters, .. }, Event::StageSucceeded(_)) => ask_quit(
            state,
            next,
            waiters.to_vec(),
            vec![Effect::PersistSet(next.clone())],
        ),
        (
            Plan::Staging {
                attempt,
                next,
                waiters,
            },
            Event::StageSuperseded(_, newer),
        ) if newer != *next => {
            let (meta, new_attempt) = issue(state);
            let plan = Plan::Staging {
                attempt: new_attempt,
                next: newer,
                waiters: waiters.clone(),
            };
            (
                installing_state(meta, version.to_owned(), plan, installs.to_vec()),
                vec![Effect::Cancel(*attempt), Effect::Stage(new_attempt)],
            )
        }
        (Plan::AwaitingQuit { .. }, Event::QuitApproved(_)) => {
            let (meta, attempt) = issue(state);
            (
                installing_state(
                    meta,
                    version.to_owned(),
                    Plan::Restarting { attempt },
                    installs.to_vec(),
                ),
                vec![Effect::Restart(attempt)],
            )
        }
        (Plan::AwaitingQuit { .. }, Event::QuitCancelled(_) | Event::QuitDeferred(_)) => {
            let mut effects = Vec::new();
            push_reject_installs(&mut effects, installs, QUIT_CANCELLED.into());
            (ready_state(meta.clone(), version.to_owned(), None), effects)
        }
        (Plan::Restarting { .. }, Event::RestartSucceeded(_)) => {
            let mut effects = Vec::new();
            push_resolve_installs(&mut effects, installs);
            (
                installing_state(meta.clone(), version.to_owned(), Plan::Quitting, Vec::new()),
                effects,
            )
        }
        (Plan::Restarting { .. }, Event::RestartFallback(_, url, message)) => {
            let mut effects = vec![
                Effect::PersistClear,
                Effect::Log(
                    true,
                    format!("install failed, falling back to download link: {message}"),
                ),
            ];
            push_reject_installs(&mut effects, installs, message);
            (
                download_required_state(meta.clone(), version.to_owned(), url, None),
                effects,
            )
        }
        (Plan::Restarting { .. }, Event::RestartInvalidated(_, message)) => {
            let mut effects = vec![Effect::PersistClear];
            push_reject_installs(&mut effects, installs, message.clone());
            (
                State::Error {
                    meta: Box::new(meta.clone()),
                    message,
                },
                effects,
            )
        }
        (Plan::Restarting { .. }, Event::RestartFailed(_, message)) => {
            let mut effects = Vec::new();
            push_reject_installs(&mut effects, installs, message);
            (ready_state(meta.clone(), version.to_owned(), None), effects)
        }
        _ => (state.clone(), Vec::new()),
    }
}

fn external_settled(
    meta: &Meta,
    version: &str,
    plan: &Plan,
    installs: &[Waiter],
    state: &State,
    event: Event,
) -> Transition {
    let offered = |version: &str, url: &str| {
        download_required_state(meta.clone(), version.to_owned(), url.to_owned(), None)
    };
    match (plan, event) {
        (
            Plan::ExternalChecking(p),
            Event::CheckSucceeded(_, Some(Target::External { version, url })),
        ) => open(state, &version, &url, p.waiters.clone(), Vec::new()),
        (Plan::ExternalChecking(p), Event::CheckSucceeded(_, target)) => {
            let (next, mut effects) = discovered(state, target, p.waiters.clone());
            push_reject_installs(&mut effects, installs, EXTERNAL_UNAVAILABLE.into());
            (next, effects)
        }
        (Plan::ExternalChecking(p), Event::CheckSucceededRebuild(_, next)) => {
            let (next, mut effects) =
                discovered(state, Some(Target::Restart(next)), p.waiters.clone());
            push_reject_installs(&mut effects, installs, EXTERNAL_UNAVAILABLE.into());
            (next, effects)
        }
        (Plan::ExternalChecking(p), Event::CheckFailed(_, message)) => open(
            state,
            version,
            &p.url,
            p.waiters.clone(),
            vec![external_refresh_failed(&message)],
        ),
        (Plan::Opening { url, .. }, Event::ExternalSucceeded(_)) => {
            let mut effects = Vec::new();
            push_resolve_installs(&mut effects, installs);
            (offered(version, url), effects)
        }
        (Plan::Opening { url, .. }, Event::ExternalFailed(_, message)) => {
            let mut effects = Vec::new();
            push_reject_installs(&mut effects, installs, message);
            (offered(version, url), effects)
        }
        _ => (state.clone(), Vec::new()),
    }
}

fn discovered(state: &State, target: Option<Target>, waiters: Vec<Waiter>) -> Transition {
    let m = meta(state);
    match target {
        Some(Target::Installed(version)) => with_checks(
            State::Installed {
                meta: Box::new(m),
                version,
            },
            waiters,
            vec![Effect::PersistClear],
        ),
        Some(Target::Restart(version)) => {
            let (meta, attempt) = issue(state);
            (
                State::Downloading {
                    info: Box::new(DownloadingInfo { meta, waiters }),
                    attempt,
                    version,
                },
                vec![Effect::Stage(attempt)],
            )
        }
        Some(Target::External { version, url }) => with_checks(
            download_required_state(m, version, url, None),
            waiters,
            vec![Effect::PersistClear],
        ),
        None => with_checks(State::UpToDate(m), waiters, vec![Effect::PersistClear]),
    }
}

fn open(
    state: &State,
    version: &str,
    url: &str,
    waiters: Vec<Waiter>,
    mut effects: Vec<Effect>,
) -> Transition {
    let (meta, attempt) = issue(state);
    let installs = match state {
        State::Installing { info, .. } => info.installs.clone(),
        _ => Vec::new(),
    };
    effects.push(Effect::External(attempt, url.to_owned()));
    with_checks(
        installing_state(
            meta,
            version.to_owned(),
            Plan::Opening {
                url: url.to_owned(),
                attempt,
            },
            installs,
        ),
        waiters,
        effects,
    )
}

fn ask_quit(
    state: &State,
    version: &str,
    waiters: Vec<Waiter>,
    mut effects: Vec<Effect>,
) -> Transition {
    let (meta, attempt) = issue(state);
    let installs = match state {
        State::Installing { info, .. } => info.installs.clone(),
        _ => Vec::new(),
    };
    effects.push(Effect::AskQuit(attempt));
    with_checks(
        installing_state(
            meta,
            version.to_owned(),
            Plan::AwaitingQuit { attempt },
            installs,
        ),
        waiters,
        effects,
    )
}

fn keeps_staged(staged: &str, target: Option<&Target>) -> bool {
    match target {
        None => true,
        Some(Target::Restart(t)) => t == staged,
        Some(Target::External { .. } | Target::Installed(_)) => false,
    }
}

fn staged_refresh_failed(staged: &str, message: &str) -> Effect {
    Effect::Log(
        true,
        format!("updater refresh failed, keeping staged update {staged}: {message}"),
    )
}

fn external_refresh_failed(message: &str) -> Effect {
    Effect::Log(
        true,
        format!("external updater refresh failed, keeping download available: {message}"),
    )
}
