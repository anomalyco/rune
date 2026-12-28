//! Torture and exhaustive quotient-graph BFS suite for `machine`, `policy`, and `model`.
//!
//! Runs `10,000` seeded random `State x Event` traces (`> 500,000` transitions) under a shadow
//! ledger verifying invariants `I-M1`..`I-M6` (with 1-minimal `shrink_trace` reporting on any
//! failure), plus an exhaustive BFS over all reachable abstract modes.

#![forbid(unsafe_code)]

use std::collections::{HashSet, VecDeque};

use crate::machine::{
    self, Attempt, Effect, Event, Plan, Refresh, State, Target, View, Waiter, active_attempt,
    can_install_on_quit, check_waiters, is_relaunch_handoff_active,
};
use crate::model::{BuildChannel, Checksum, PatchFormat};
use crate::policy::{self, Decision, StartInputs};
use crate::tests::rng::{SplitMix64, fuzz_iters, fuzz_seed, shrink_trace};

#[derive(Clone, Debug, Default)]
struct ShadowLedger {
    pending_checks: HashSet<Waiter>,
    pending_installs: HashSet<Waiter>,
    seen_attempts: HashSet<Attempt>,
    max_attempt: Attempt,
    disposed: bool,
}

impl ShadowLedger {
    fn step_and_check(&mut self, state: &State, event: Event) -> Result<State, String> {
        let prev_active = active_attempt(state);
        let prev_is_restarting = matches!(
            state,
            State::Installing {
                plan: Plan::Restarting { .. },
                ..
            }
        );
        let prev_is_awaiting_quit = matches!(
            state,
            State::Installing {
                plan: Plan::AwaitingQuit { .. },
                ..
            }
        );
        let prev_refresh_staging_attempt = match state {
            State::Ready {
                refresh: Some(Refresh::Staging { attempt, .. }),
                ..
            } => Some(*attempt),
            _ => None,
        };
        let prev_check_waiters: HashSet<Waiter> = check_waiters(state).into_iter().collect();

        // Record caller ticket issuance / cancellation before inspecting effects.
        match &event {
            Event::CheckRequested(w) => {
                if !self.pending_checks.insert(*w) {
                    return Err(format!("duplicate test waiter {w} in pending_checks"));
                }
            }
            Event::InstallRequested(w) => {
                if !self.pending_installs.insert(*w) {
                    return Err(format!("duplicate test waiter {w} in pending_installs"));
                }
            }
            Event::WaiterCancelled(w) => {
                self.pending_checks.remove(w);
                self.pending_installs.remove(w);
            }
            _ => {}
        }

        let is_stale_settled = is_settled_event(&event)
            && !matches!(
                state,
                State::Starting { .. } | State::Disabled | State::Disposed(_)
            )
            && event_attempt(&event) != prev_active;

        let (next, effects) = machine::transition(state, event.clone());

        // I-M1: Stale settled events must be strict no-ops.
        if is_stale_settled {
            if next != *state || !effects.is_empty() {
                return Err(format!(
                    "I-M1 stale event {event:?} mutated state or emitted effects {effects:?}"
                ));
            }
        }

        // I-M4: InstallRequested during Refresh::Staging must adopt in-flight stage without
        // emitting a duplicate Effect::Stage and without losing check waiters.
        if let (Some(stage_a), Event::InstallRequested(_)) = (prev_refresh_staging_attempt, &event)
        {
            match &next {
                State::Installing {
                    plan:
                        Plan::Staging {
                            attempt, waiters, ..
                        },
                    ..
                } if *attempt == stage_a => {
                    let next_checks: HashSet<Waiter> = waiters.iter().copied().collect();
                    if next_checks != prev_check_waiters {
                        return Err(
                            "I-M4 Refresh::Staging -> Plan::Staging lost check waiters".into()
                        );
                    }
                }
                other => {
                    return Err(format!(
                        "I-M4 expected Plan::Staging({stage_a}) on InstallRequested, got {other:?}"
                    ));
                }
            }
            if effects.iter().any(|e| matches!(e, Effect::Stage(_))) {
                return Err("I-M4 emitted duplicate Effect::Stage during Refresh::Staging".into());
            }
        }

        // Verify effects against I-M1, I-M2, I-M3, I-M5.
        let mut issued_this_step: Option<Attempt> = None;
        for eff in &effects {
            match eff {
                Effect::Check(a)
                | Effect::Stage(a)
                | Effect::AskQuit(a)
                | Effect::Restart(a)
                | Effect::External(a, _) => {
                    if self.disposed {
                        return Err(format!("I-M5 platform effect {eff:?} after Disposed"));
                    }
                    if *a <= self.max_attempt || !self.seen_attempts.insert(*a) {
                        return Err(format!(
                            "I-M1 non-monotonic/duplicate attempt {a} (max={})",
                            self.max_attempt
                        ));
                    }
                    self.max_attempt = *a;
                    if issued_this_step.replace(*a).is_some() {
                        return Err(format!(
                            "I-M1 multiple platform attempts issued in one step: {effects:?}"
                        ));
                    }
                    // I-M3: Effect::Restart is ONLY legal on QuitApproved from Plan::AwaitingQuit.
                    if matches!(eff, Effect::Restart(_)) {
                        if !prev_is_awaiting_quit || !matches!(event, Event::QuitApproved(_)) {
                            return Err(format!(
                                "I-M3 Effect::Restart emitted outside QuitApproved from AwaitingQuit: state={state:?}, event={event:?}"
                            ));
                        }
                    }
                }
                Effect::Cancel(a) => {
                    if prev_is_restarting && event == Event::Disposed {
                        return Err(
                            "I-M5 Dispose cancelled an active Plan::Restarting handoff".into()
                        );
                    }
                    if Some(*a) != prev_active {
                        return Err(format!(
                            "I-M1 Cancel({a}) did not match prev_active {prev_active:?}"
                        ));
                    }
                }
                Effect::PersistSet(_) | Effect::PersistClear => {
                    if self.disposed {
                        return Err(format!("I-M5 persistence effect {eff:?} after Disposed"));
                    }
                }
                Effect::ResolveChecks(ws, v) => {
                    if ws.is_empty() {
                        return Err("I-M2 empty ResolveChecks emitted".into());
                    }
                    if *v != machine::view(&next) {
                        return Err(format!(
                            "I-M2 ResolveChecks view {v:?} != view(&next) {:?}",
                            machine::view(&next)
                        ));
                    }
                    for w in ws {
                        if !self.pending_checks.remove(w) {
                            return Err(format!(
                                "I-M2 ResolveChecks resolved unknown/double waiter {w}"
                            ));
                        }
                    }
                }
                Effect::ResolveInstalls(ws) | Effect::RejectInstalls(ws, _) => {
                    if ws.is_empty() {
                        return Err("I-M2 empty install waiter resolution emitted".into());
                    }
                    for w in ws {
                        if !self.pending_installs.remove(w) {
                            return Err(format!(
                                "I-M2 install resolution referenced unknown/double waiter {w}"
                            ));
                        }
                    }
                }
                Effect::Log(_, _) => {}
            }
        }

        if let Some(a) = issued_this_step
            && active_attempt(&next) != Some(a)
        {
            return Err(format!(
                "I-M1 issued attempt {a} does not match active_attempt(&next)={:?}",
                active_attempt(&next)
            ));
        }

        // I-M3: QuitCancelled / QuitDeferred from AwaitingQuit returns to Ready { refresh: None }
        // without clearing persisted state.
        if prev_is_awaiting_quit
            && matches!(event, Event::QuitCancelled(a) | Event::QuitDeferred(a) if Some(a) == prev_active)
        {
            if !matches!(next, State::Ready { refresh: None, .. }) {
                return Err(format!(
                    "I-M3 QuitCancelled/Deferred did not return to Ready: {next:?}"
                ));
            }
            if effects.iter().any(|e| matches!(e, Effect::PersistClear)) {
                return Err("I-M3 QuitCancelled/Deferred cleared persisted staged bundle".into());
            }
        }

        // I-M5: Track Disposed and assert zero pending waiters remain.
        if event == Event::Disposed {
            self.disposed = true;
            if !matches!(next, State::Disposed(_)) {
                return Err(format!(
                    "I-M5 Disposed event did not enter State::Disposed: {next:?}"
                ));
            }
            if !self.pending_checks.is_empty() || !self.pending_installs.is_empty() {
                return Err(format!(
                    "I-M2 leaked waiters after Disposed: checks={:?}, installs={:?}",
                    self.pending_checks, self.pending_installs
                ));
            }
        }

        // I-M2: State's stored waiters must match shadow ledger sets exactly.
        let stored_checks: HashSet<Waiter> = check_waiters(&next).into_iter().collect();
        if stored_checks != self.pending_checks {
            return Err(format!(
                "I-M2 check waiter drift: stored={stored_checks:?} shadow={:?}",
                self.pending_checks
            ));
        }
        let stored_installs: HashSet<Waiter> = match &next {
            State::Installing { info, .. } => info.installs.iter().copied().collect(),
            _ => HashSet::new(),
        };
        if stored_installs != self.pending_installs {
            return Err(format!(
                "I-M2 install waiter drift: stored={stored_installs:?} shadow={:?}",
                self.pending_installs
            ));
        }

        // I-M6: install_on_quit and relaunch handoff are strictly disjoint.
        if can_install_on_quit(&next) && is_relaunch_handoff_active(&next) {
            return Err(format!(
                "I-M6 install_on_quit overlaps active relaunch in {next:?}"
            ));
        }
        if matches!(next, State::Installing { .. }) && can_install_on_quit(&next) {
            return Err(format!(
                "I-M6 can_install_on_quit true during Installing: {next:?}"
            ));
        }

        Ok(next)
    }
}

fn is_settled_event(event: &Event) -> bool {
    event_attempt(event).is_some()
}

fn event_attempt(event: &Event) -> Option<Attempt> {
    match event {
        Event::CheckSucceeded(a, _)
        | Event::CheckFailed(a, _)
        | Event::StageSucceeded(a)
        | Event::StageSuperseded(a, _)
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

#[derive(Clone, Debug)]
enum FuzzOp {
    Started {
        persisted_same: bool,
        external: bool,
    },
    Unavailable,
    CheckRequested,
    InstallRequested,
    CancelCheck,
    CancelInstall,
    CheckSucceeded {
        stale: bool,
        target_kind: u8,
    },
    CheckFailed {
        stale: bool,
    },
    StageSucceeded {
        stale: bool,
    },
    StageFailed {
        stale: bool,
    },
    StageFallback {
        stale: bool,
    },
    QuitApproved {
        stale: bool,
    },
    QuitCancelled {
        stale: bool,
    },
    QuitDeferred {
        stale: bool,
    },
    RestartSucceeded {
        stale: bool,
    },
    RestartFailed {
        stale: bool,
    },
    RestartInvalidated {
        stale: bool,
    },
    RestartFallback {
        stale: bool,
    },
    ExternalSucceeded {
        stale: bool,
    },
    ExternalFailed {
        stale: bool,
    },
    ApplyFailed,
    Disposed,
}

fn gen_op(rng: &mut SplitMix64) -> FuzzOp {
    let stale = rng.next_usize(6) == 0;
    match rng.next_usize(22) {
        0 => FuzzOp::Started {
            persisted_same: rng.next_bool(),
            external: rng.next_bool(),
        },
        1 => FuzzOp::Unavailable,
        2 => FuzzOp::CheckRequested,
        3 => FuzzOp::InstallRequested,
        4 => FuzzOp::CancelCheck,
        5 => FuzzOp::CancelInstall,
        6 => FuzzOp::CheckSucceeded {
            stale,
            target_kind: rng.next_usize(6) as u8,
        },
        7 => FuzzOp::CheckFailed { stale },
        8 => FuzzOp::StageSucceeded { stale },
        9 => FuzzOp::StageFailed { stale },
        10 => FuzzOp::StageFallback { stale },
        11 => FuzzOp::QuitApproved { stale },
        12 => FuzzOp::QuitCancelled { stale },
        13 => FuzzOp::QuitDeferred { stale },
        14 => FuzzOp::RestartSucceeded { stale },
        15 => FuzzOp::RestartFailed { stale },
        16 => FuzzOp::RestartInvalidated { stale },
        17 => FuzzOp::RestartFallback { stale },
        18 => FuzzOp::ExternalSucceeded { stale },
        19 => FuzzOp::ExternalFailed { stale },
        20 => FuzzOp::ApplyFailed,
        _ => FuzzOp::Disposed,
    }
}

fn run_ops(ops: &[FuzzOp]) -> Result<(), String> {
    let mut state = machine::init();
    let mut ledger = ShadowLedger::default();
    let mut next_waiter: Waiter = 1;

    for op in ops {
        let cur_active = active_attempt(&state).unwrap_or(0);
        let pick_attempt = |stale: bool| -> Attempt {
            if stale {
                cur_active.saturating_add(7)
            } else {
                cur_active
            }
        };
        let event = match op {
            FuzzOp::Started {
                persisted_same,
                external,
            } => Event::Started {
                current: "1.0.0".into(),
                persisted: Some(if *persisted_same { "1.0.0" } else { "1.1.0" }.into()),
                external: *external,
            },
            FuzzOp::Unavailable => Event::Unavailable,
            FuzzOp::CheckRequested => {
                let w = next_waiter;
                next_waiter += 1;
                Event::CheckRequested(w)
            }
            FuzzOp::InstallRequested => {
                let w = next_waiter;
                next_waiter += 1;
                Event::InstallRequested(w)
            }
            FuzzOp::CancelCheck => {
                let w = ledger
                    .pending_checks
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or(999_999);
                Event::WaiterCancelled(w)
            }
            FuzzOp::CancelInstall => {
                let w = ledger
                    .pending_installs
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or(999_998);
                Event::WaiterCancelled(w)
            }
            FuzzOp::CheckSucceeded { stale, target_kind } => {
                let target = match target_kind {
                    0 => None,
                    1 => Some(Target::Restart("1.1.0".into())),
                    2 => Some(Target::Restart("1.2.0".into())),
                    3 => Some(Target::External {
                        version: "1.3.0".into(),
                        url: "https://example.test/app".into(),
                    }),
                    4 => Some(Target::Installed("1.1.0".into())),
                    _ => Some(Target::Restart("1.0.0".into())),
                };
                Event::CheckSucceeded(pick_attempt(*stale), target)
            }
            FuzzOp::CheckFailed { stale } => Event::CheckFailed(pick_attempt(*stale), "net".into()),
            FuzzOp::StageSucceeded { stale } => Event::StageSucceeded(pick_attempt(*stale)),
            FuzzOp::StageFailed { stale } => Event::StageFailed(pick_attempt(*stale), "io".into()),
            FuzzOp::StageFallback { stale } => Event::StageFallback(
                pick_attempt(*stale),
                "https://example.test/dl".into(),
                "fallback".into(),
            ),
            FuzzOp::QuitApproved { stale } => Event::QuitApproved(pick_attempt(*stale)),
            FuzzOp::QuitCancelled { stale } => Event::QuitCancelled(pick_attempt(*stale)),
            FuzzOp::QuitDeferred { stale } => Event::QuitDeferred(pick_attempt(*stale)),
            FuzzOp::RestartSucceeded { stale } => Event::RestartSucceeded(pick_attempt(*stale)),
            FuzzOp::RestartFailed { stale } => {
                Event::RestartFailed(pick_attempt(*stale), "busy".into())
            }
            FuzzOp::RestartInvalidated { stale } => {
                Event::RestartInvalidated(pick_attempt(*stale), "corrupt".into())
            }
            FuzzOp::RestartFallback { stale } => Event::RestartFallback(
                pick_attempt(*stale),
                "https://example.test/dl".into(),
                "fuse".into(),
            ),
            FuzzOp::ExternalSucceeded { stale } => Event::ExternalSucceeded(pick_attempt(*stale)),
            FuzzOp::ExternalFailed { stale } => {
                Event::ExternalFailed(pick_attempt(*stale), "open".into())
            }
            FuzzOp::ApplyFailed => Event::ApplyFailed("helper failed".into()),
            FuzzOp::Disposed => Event::Disposed,
        };
        state = ledger.step_and_check(&state, event)?;
    }

    // Always verify clean final disposal drains every remaining waiter ticket.
    let _ = ledger.step_and_check(&state, Event::Disposed)?;
    Ok(())
}

#[test]
fn machine_random_fuzz_10k_sequences_with_shadow_ledger() {
    let seed = fuzz_seed(0x5255_4e45_0001_b101);
    let iters = fuzz_iters(10_000);
    let steps_per_seq = 55;
    let mut rng = SplitMix64::new(seed);
    let mut total_transitions = 0usize;

    for seq_idx in 0..iters {
        let ops: Vec<FuzzOp> = (0..steps_per_seq).map(|_| gen_op(&mut rng)).collect();
        total_transitions += ops.len() + 1;
        if let Err(err) = run_ops(&ops) {
            let minimal = shrink_trace(&ops, |cand| run_ops(cand).is_err());
            panic!(
                "machine fuzz failed (seed={seed:#x}, seq={seq_idx}): {err}\nminimal trace ({} ops): {minimal:?}",
                minimal.len()
            );
        }
    }
    assert!(total_transitions >= 500_000 || std::env::var_os("RUNE_UPDATE_FUZZ_ITERS").is_some());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AbstractMode {
    Starting,
    Disabled,
    Idle,
    Checking,
    Downloading,
    UpToDate,
    Installed,
    ReadyIdle,
    ReadyRefreshChecking,
    ReadyRefreshStaging,
    DownloadRequiredIdle,
    DownloadRequiredRefreshing,
    InstallingChecking,
    InstallingStaging,
    InstallingAwaitingQuit,
    InstallingRestarting,
    InstallingQuitting,
    InstallingExternalChecking,
    InstallingOpening,
    Error,
    Disposed,
}

fn abstract_mode(state: &State) -> AbstractMode {
    match state {
        State::Starting { .. } => AbstractMode::Starting,
        State::Disabled => AbstractMode::Disabled,
        State::Idle(_) => AbstractMode::Idle,
        State::Checking { .. } => AbstractMode::Checking,
        State::Downloading { .. } => AbstractMode::Downloading,
        State::UpToDate(_) => AbstractMode::UpToDate,
        State::Installed { .. } => AbstractMode::Installed,
        State::Ready { refresh: None, .. } => AbstractMode::ReadyIdle,
        State::Ready {
            refresh: Some(Refresh::Checking { .. }),
            ..
        } => AbstractMode::ReadyRefreshChecking,
        State::Ready {
            refresh: Some(Refresh::Staging { .. }),
            ..
        } => AbstractMode::ReadyRefreshStaging,
        State::DownloadRequired(d) if d.refresh.is_none() => AbstractMode::DownloadRequiredIdle,
        State::DownloadRequired(_) => AbstractMode::DownloadRequiredRefreshing,
        State::Installing {
            plan: Plan::Checking { .. },
            ..
        } => AbstractMode::InstallingChecking,
        State::Installing {
            plan: Plan::Staging { .. },
            ..
        } => AbstractMode::InstallingStaging,
        State::Installing {
            plan: Plan::AwaitingQuit { .. },
            ..
        } => AbstractMode::InstallingAwaitingQuit,
        State::Installing {
            plan: Plan::Restarting { .. },
            ..
        } => AbstractMode::InstallingRestarting,
        State::Installing {
            plan: Plan::Quitting,
            ..
        } => AbstractMode::InstallingQuitting,
        State::Installing {
            plan: Plan::ExternalChecking(_),
            ..
        } => AbstractMode::InstallingExternalChecking,
        State::Installing {
            plan: Plan::Opening { .. },
            ..
        } => AbstractMode::InstallingOpening,
        State::Error { .. } => AbstractMode::Error,
        State::Disposed(_) => AbstractMode::Disposed,
    }
}

#[test]
fn machine_exhaustive_quotient_graph_bfs_covers_all_21_modes() {
    let mut visited: HashSet<AbstractMode> = HashSet::new();
    let mut queue: VecDeque<(State, ShadowLedger, Waiter)> = VecDeque::new();

    let init = machine::init();
    visited.insert(abstract_mode(&init));
    queue.push_back((init, ShadowLedger::default(), 1));

    while let Some((state, ledger, w_base)) = queue.pop_front() {
        let a = active_attempt(&state).unwrap_or(0);
        let events = vec![
            Event::Started {
                current: "1.0.0".into(),
                persisted: Some("1.0.0".into()),
                external: true,
            },
            Event::Unavailable,
            Event::CheckRequested(w_base),
            Event::InstallRequested(w_base + 1),
            Event::CheckSucceeded(a, None),
            Event::CheckSucceeded(a, Some(Target::Restart("1.1.0".into()))),
            Event::CheckSucceeded(a, Some(Target::Restart("1.2.0".into()))),
            Event::CheckSucceeded(
                a,
                Some(Target::External {
                    version: "1.3.0".into(),
                    url: "https://ex/dl".into(),
                }),
            ),
            Event::CheckSucceeded(a, Some(Target::Installed("1.1.0".into()))),
            Event::CheckFailed(a, "err".into()),
            Event::StageSucceeded(a),
            Event::StageFailed(a, "err".into()),
            Event::StageFallback(a, "https://ex/dl".into(), "fb".into()),
            Event::QuitApproved(a),
            Event::QuitCancelled(a),
            Event::QuitDeferred(a),
            Event::RestartSucceeded(a),
            Event::RestartFailed(a, "err".into()),
            Event::RestartInvalidated(a, "inv".into()),
            Event::RestartFallback(a, "https://ex/dl".into(), "fb".into()),
            Event::ExternalSucceeded(a),
            Event::ExternalFailed(a, "err".into()),
            Event::ApplyFailed("apply".into()),
            Event::Disposed,
        ];

        for ev in events {
            let mut l2 = ledger.clone();
            let next = l2
                .step_and_check(&state, ev.clone())
                .unwrap_or_else(|e| panic!("BFS invariant violation on {state:?} + {ev:?}: {e}"));
            let mode = abstract_mode(&next);
            if visited.insert(mode) {
                queue.push_back((next, l2, w_base + 10));
            }
        }
    }

    assert_eq!(
        visited.len(),
        21,
        "expected all 21 abstract modes reachable, got {visited:?}"
    );
}

#[test]
fn machine_quit_consent_cancellation_and_deferral_preserve_ready_state() {
    let mut s = machine::init();
    let (s1, _) = machine::transition(
        &s,
        Event::Started {
            current: "1.0.0".into(),
            persisted: None,
            external: false,
        },
    );
    let (s2, e2) = machine::transition(&s1, Event::CheckRequested(1));
    let a1 = match e2.as_slice() {
        [Effect::Check(a)] => *a,
        other => panic!("expected Check, got {other:?}"),
    };
    let (s3, e3) = machine::transition(
        &s2,
        Event::CheckSucceeded(a1, Some(Target::Restart("1.1.0".into()))),
    );
    let a2 = match e3.as_slice() {
        [Effect::Stage(a)] => *a,
        other => panic!("expected Stage, got {other:?}"),
    };
    let (s4, _) = machine::transition(&s3, Event::StageSucceeded(a2));
    assert_eq!(machine::view(&s4), View::Ready("1.1.0".into()));

    // InstallRequested -> AwaitingQuit + AskQuit (NOT Restart yet!).
    let (s5, e5) = machine::transition(&s4, Event::InstallRequested(2));
    let a3 = match e5.as_slice() {
        [Effect::AskQuit(a)] => *a,
        other => panic!("expected AskQuit, got {other:?}"),
    };
    assert!(
        matches!(s5, State::Installing { plan: Plan::AwaitingQuit { attempt }, .. } if attempt == a3)
    );

    // QuitDeferred returns to Ready without PersistClear and rejects waiter 2.
    let (s6, e6) = machine::transition(&s5, Event::QuitDeferred(a3));
    assert_eq!(machine::view(&s6), View::Ready("1.1.0".into()));
    assert_eq!(
        e6,
        vec![Effect::RejectInstalls(vec![2], "Update cancelled".into())]
    );

    // Second install attempt -> QuitApproved -> Plan::Restarting + Effect::Restart(a5).
    let (s7, e7) = machine::transition(&s6, Event::InstallRequested(3));
    let a4 = match e7.as_slice() {
        [Effect::AskQuit(a)] => *a,
        other => panic!("expected AskQuit, got {other:?}"),
    };
    let (s8, e8) = machine::transition(&s7, Event::QuitApproved(a4));
    let a5 = match e8.as_slice() {
        [Effect::Restart(a)] => *a,
        other => panic!("expected Restart, got {other:?}"),
    };
    assert_ne!(a4, a5);
    assert!(is_relaunch_handoff_active(&s8));
    assert!(!can_install_on_quit(&s8));

    // Stale QuitCancelled(a4) is completely ignored once Restarting(a5).
    let (s9, e9) = machine::transition(&s8, Event::QuitCancelled(a4));
    assert_eq!(s9, s8);
    assert!(e9.is_empty());

    // RestartSucceeded -> Quitting + ResolveInstalls([3]).
    let (s10, e10) = machine::transition(&s9, Event::RestartSucceeded(a5));
    assert_eq!(e10, vec![Effect::ResolveInstalls(vec![3])]);
    assert!(matches!(
        s10,
        State::Installing {
            plan: Plan::Quitting,
            ..
        }
    ));
    s = s10;
    let (_, e_fin) = machine::transition(&s, Event::InstallRequested(4));
    assert_eq!(e_fin, vec![Effect::ResolveInstalls(vec![4])]);
}

#[test]
fn policy_decide_all_16_truth_table_rows_and_opt_in() {
    for bits in 0u8..16 {
        let input = StartInputs {
            headless: (bits & 1) != 0,
            rooted: (bits & 2) != 0,
            harness_writes: (bits & 4) != 0,
            opt_in: (bits & 8) != 0,
        };
        let dec = policy::decide(input);
        let expected = if input.headless {
            Decision::Headless
        } else if !input.rooted {
            Decision::Normal
        } else if input.opt_in {
            Decision::OptedIn
        } else if input.harness_writes {
            Decision::HarnessWindowSuppressed
        } else {
            Decision::ScratchRootSuppressed
        };
        assert_eq!(dec, expected, "mismatch for {input:?}");
        assert_eq!(
            dec.allowed(),
            matches!(expected, Decision::Normal | Decision::OptedIn)
        );
    }

    assert!(policy::opt_in_active(false, false, None, None, Some("1")));
    assert!(!policy::opt_in_active(
        false,
        true,
        Some("https://f"),
        Some("https://r"),
        None
    ));
    assert!(policy::opt_in_active(
        true,
        false,
        Some("https://f"),
        None,
        None
    ));
    assert!(!policy::opt_in_active(
        true,
        false,
        None,
        Some("https://r"),
        None
    ));
    assert!(policy::opt_in_active(
        true,
        true,
        None,
        Some("https://r"),
        None
    ));
    assert!(!policy::opt_in_active(
        true,
        true,
        Some("   "),
        Some(""),
        Some("0")
    ));
}

#[test]
fn model_checksum_patch_format_and_channel_roundtrips() {
    let sha256_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let c256 = Checksum::from_hex_sha256(sha256_hex).unwrap();
    assert_eq!(c256.algorithm(), "sha256");
    assert_eq!(c256.to_hex(), sha256_hex);
    assert_eq!(
        Checksum::parse_tagged(&c256.to_tagged_string()).unwrap(),
        c256
    );

    let sha512_hex = format!("{sha256_hex}{sha256_hex}");
    let c512 = Checksum::from_hex_sha512(&sha512_hex).unwrap();
    assert_eq!(c512.algorithm(), "sha512");
    assert_eq!(c512.to_hex(), sha512_hex);
    assert_eq!(
        Checksum::parse_tagged(&c512.to_tagged_string()).unwrap(),
        c512
    );
    assert!(Checksum::parse_tagged("md5:deadbeef").is_err());

    assert_eq!(
        PatchFormat::from_magic(b"RNPATCH1"),
        Some(PatchFormat::RunePatchV1)
    );
    assert_eq!(
        PatchFormat::from_magic(b"OCPTCH01"),
        Some(PatchFormat::OcPatchV1)
    );
    assert_eq!(PatchFormat::from_magic(b"BADMAGIC"), None);
    assert_eq!(BuildChannel::parse("dev"), BuildChannel::Dev);
    assert_eq!(BuildChannel::parse("beta").default_feed_channel(), "dev");
    assert_eq!(
        BuildChannel::parse("stable").default_feed_channel(),
        "stable"
    );
}
