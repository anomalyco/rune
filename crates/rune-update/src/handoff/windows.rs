//! Pure Windows `--apply-update` supervisor and non-transacted `PlainSwap` state machines.
//!
//! Includes:
//! - [`PlainSwapState`] / [`step_plain_swap`]: explicit fallback rename + rollback machine used on
//!   ReFS / exFAT / TxF-disabled volumes, plus [`repair_plan`] for crash recovery at `OldAside`.
//! - [`HandoffState`] / [`step`]: full Windows update handoff machine parameterized over linear
//!   resource tokens `<Swap, Child, Pipe>`, guaranteeing rollback strictly precedes reopen.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::handoff::{EXIT_WAIT_TIMEOUT, ReleasedResources, WINDOWS_READY_TIMEOUT};

/// Non-transacted two-step directory swap state machine (`Mode::Plain`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlainSwapState {
    Staged,
    MovingOldAside,
    PlacingNew,
    RollingBack { reason: String },
    Committed,
    RolledBack,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlainSwapEvent {
    Begin,
    OldMovedAside,
    MoveOldFailed(String),
    NewPlaced,
    PlaceNewFailed(String),
    OldRestored,
    RestoreFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlainSwapEffect {
    MoveOldAside,
    PlaceNew,
    RestoreOld,
    DoneCommitted,
    DoneRolledBack {
        reason: String,
    },
    DoneFailed {
        reason: String,
        rollback_error: Option<String>,
    },
    Unexpected {
        reason: &'static str,
    },
}

/// Pure transition function for [`PlainSwapState`].
pub fn step_plain_swap(state: &mut PlainSwapState, event: PlainSwapEvent) -> PlainSwapEffect {
    let prev = std::mem::replace(state, PlainSwapState::Failed);
    match (prev, event) {
        (PlainSwapState::Staged, PlainSwapEvent::Begin) => {
            *state = PlainSwapState::MovingOldAside;
            PlainSwapEffect::MoveOldAside
        }
        (PlainSwapState::MovingOldAside, PlainSwapEvent::OldMovedAside) => {
            *state = PlainSwapState::PlacingNew;
            PlainSwapEffect::PlaceNew
        }
        (PlainSwapState::MovingOldAside, PlainSwapEvent::MoveOldFailed(reason)) => {
            *state = PlainSwapState::Failed;
            PlainSwapEffect::DoneFailed {
                reason,
                rollback_error: None,
            }
        }
        (PlainSwapState::PlacingNew, PlainSwapEvent::NewPlaced) => {
            *state = PlainSwapState::Committed;
            PlainSwapEffect::DoneCommitted
        }
        (PlainSwapState::PlacingNew, PlainSwapEvent::PlaceNewFailed(reason)) => {
            *state = PlainSwapState::RollingBack { reason };
            PlainSwapEffect::RestoreOld
        }
        (PlainSwapState::RollingBack { reason }, PlainSwapEvent::OldRestored) => {
            *state = PlainSwapState::RolledBack;
            PlainSwapEffect::DoneRolledBack { reason }
        }
        (PlainSwapState::RollingBack { reason }, PlainSwapEvent::RestoreFailed(rollback_error)) => {
            *state = PlainSwapState::Failed;
            PlainSwapEffect::DoneFailed {
                reason,
                rollback_error: Some(rollback_error),
            }
        }
        _ => {
            *state = PlainSwapState::Failed;
            PlainSwapEffect::Unexpected {
                reason: "unexpected plain swap transition",
            }
        }
    }
}

/// Recovery action decided on startup when an earlier `Mode::Plain` swap was interrupted by a
/// hard kill between `MoveOldAside` and `PlaceNew`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairAction {
    /// Install root is already present; no recovery needed.
    NothingNeeded,
    /// Install root is absent and the staged bundle passes identity verification: finish placing it.
    PromoteVerifiedStage,
    /// Install root is absent and no valid stage exists, but `.old-*` backup exists: restore it.
    RestorePrevious,
    /// Neither root, valid stage, nor previous backup exists.
    Unrecoverable,
}

/// Pure startup recovery planner for an interrupted `Mode::Plain` swap.
pub const fn repair_plan(
    root_exists: bool,
    stage_valid: bool,
    previous_exists: bool,
) -> RepairAction {
    if root_exists {
        return RepairAction::NothingNeeded;
    }
    if stage_valid {
        return RepairAction::PromoteVerifiedStage;
    }
    if previous_exists {
        return RepairAction::RestorePrevious;
    }
    RepairAction::Unrecoverable
}

/// Outcome of the install directory swap when publishing fails on Windows.
///
/// Reopening the previous build is only safe when the install root is confirmed intact
/// (`Unchanged` or `Restored`). If a non-transacted `PlainSwap` failed to restore the previous
/// bundle (`Unrestored`), the supervisor must record the failure without attempting to reopen an
/// absent or broken install root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishFailure {
    /// Publish failed before modifying the install root (or a TxF transaction rolled back cleanly).
    Unchanged,
    /// Non-transacted `PlainSwap` failed to place the new bundle and restored the previous bundle.
    Restored,
    /// Non-transacted `PlainSwap` failed to restore the previous bundle; install root is not intact.
    Unrestored,
}

impl PublishFailure {
    pub const fn root_intact(self) -> bool {
        matches!(self, Self::Unchanged | Self::Restored)
    }
}

/// Fail-closed outcome decision after a Windows publish swap completes on disk but post-publish
/// identity verification fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostPublishMismatchOutcome {
    /// Status reported to [`HandoffEvent::PublishFailed`].
    pub status: PublishFailure,
    /// Whether the supervisor may relaunch `root/<exe>` (strictly `true` only when `relaunch` was
    /// requested and rollback restored a bundle verified against the pre-publish prior identity).
    pub relaunch_verified: bool,
}

/// Decides the [`PublishFailure`] status and fail-closed relaunch action after post-publish
/// identity verification fails and rollback from `.old-*` has been attempted under the install
/// lock.
///
/// Reports [`PublishFailure::Restored`] and permits relaunch only when rollback succeeded and the
/// restored bundle positively matches the pre-publish prior identity. Any unverified or corrupt
/// bundle yields [`PublishFailure::Unrestored`] with `relaunch_verified = false`.
pub const fn post_publish_mismatch_outcome(
    relaunch: bool,
    rollback_succeeded: bool,
    restored_matches_prior: bool,
) -> PostPublishMismatchOutcome {
    let restored = rollback_succeeded && restored_matches_prior;
    let status = if restored {
        PublishFailure::Restored
    } else {
        PublishFailure::Unrestored
    };
    PostPublishMismatchOutcome {
        status,
        relaunch_verified: relaunch && restored,
    }
}

/// Pure Windows `--apply-update` supervisor state machine.
#[derive(Debug, PartialEq, Eq)]
pub enum HandoffState<Swap, Child, Pipe> {
    Init,
    WaitingOldExit {
        relaunch: bool,
    },
    Publishing {
        relaunch: bool,
    },
    LaunchingNew {
        swap: Swap,
    },
    WaitingNewReady {
        swap: Swap,
        child: Child,
        ready_pipe: Pipe,
    },
    RollingBack {
        swap: Swap,
        reason: String,
    },
    Done,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffEvent<Swap, Child, Pipe> {
    Start {
        relaunch: bool,
    },
    OldPidExited,
    OldPidTimeout,
    Published(Swap),
    PublishFailed {
        reason: String,
        status: PublishFailure,
    },
    Spawned {
        child: Child,
        ready_pipe: Pipe,
    },
    SpawnFailed(String),
    NewReady,
    NewFailedBeforeReady(String),
    RollbackSucceeded,
    RollbackFailed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffEffect<Swap, Child, Pipe> {
    WaitOldExit {
        timeout: Duration,
    },
    PublishSwap,
    SpawnNew,
    WaitNewReady {
        timeout: Duration,
    },
    RollbackSwap {
        failed_child: Option<Child>,
        ready_pipe: Option<Pipe>,
        reason: String,
    },
    ReopenRestoredAndFail {
        swap: Swap,
        reason: String,
    },
    FinishRollbackFailed {
        swap: Swap,
        reason: String,
        rollback_error: String,
    },
    FailBeforeSwap {
        reason: String,
        retire_stage: bool,
        reopen_old: bool,
    },
    FinalizeQuitOnly {
        swap: Swap,
    },
    FinalizeRelaunch {
        swap: Swap,
        child: Child,
        ready_pipe: Pipe,
    },
    Unexpected {
        released: ReleasedResources<Swap, Child, Pipe>,
        reason: &'static str,
    },
}

fn collect_state_resources<Swap, Child, Pipe>(
    state: HandoffState<Swap, Child, Pipe>,
    out: &mut ReleasedResources<Swap, Child, Pipe>,
) {
    match state {
        HandoffState::LaunchingNew { swap } | HandoffState::RollingBack { swap, .. } => {
            out.swaps.push(swap);
        }
        HandoffState::WaitingNewReady {
            swap,
            child,
            ready_pipe,
        } => {
            out.swaps.push(swap);
            out.children.push(child);
            out.pipes.push(ready_pipe);
        }
        HandoffState::Init
        | HandoffState::WaitingOldExit { .. }
        | HandoffState::Publishing { .. }
        | HandoffState::Done
        | HandoffState::Failed => {}
    }
}

fn collect_event_resources<Swap, Child, Pipe>(
    event: HandoffEvent<Swap, Child, Pipe>,
    out: &mut ReleasedResources<Swap, Child, Pipe>,
) {
    match event {
        HandoffEvent::Published(swap) => out.swaps.push(swap),
        HandoffEvent::Spawned { child, ready_pipe } => {
            out.children.push(child);
            out.pipes.push(ready_pipe);
        }
        _ => {}
    }
}

/// Pure transition function: zero I/O, zero sleeps, and zero implicit drops of linear tokens.
pub fn step<Swap, Child, Pipe>(
    state: &mut HandoffState<Swap, Child, Pipe>,
    event: HandoffEvent<Swap, Child, Pipe>,
) -> HandoffEffect<Swap, Child, Pipe> {
    let prev = std::mem::replace(state, HandoffState::Failed);
    match (prev, event) {
        (HandoffState::Init, HandoffEvent::Start { relaunch }) => {
            *state = HandoffState::WaitingOldExit { relaunch };
            HandoffEffect::WaitOldExit {
                timeout: EXIT_WAIT_TIMEOUT,
            }
        }
        (HandoffState::WaitingOldExit { relaunch }, HandoffEvent::OldPidExited) => {
            *state = HandoffState::Publishing { relaunch };
            HandoffEffect::PublishSwap
        }
        (HandoffState::WaitingOldExit { .. }, HandoffEvent::OldPidTimeout) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailBeforeSwap {
                reason: format!(
                    "previous process did not exit within {}s",
                    EXIT_WAIT_TIMEOUT.as_secs()
                ),
                retire_stage: false,
                reopen_old: false,
            }
        }
        (HandoffState::Publishing { relaunch: false }, HandoffEvent::Published(swap)) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeQuitOnly { swap }
        }
        (HandoffState::Publishing { relaunch: true }, HandoffEvent::Published(swap)) => {
            *state = HandoffState::LaunchingNew { swap };
            HandoffEffect::SpawnNew
        }
        (HandoffState::Publishing { relaunch }, HandoffEvent::PublishFailed { reason, status }) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailBeforeSwap {
                reason,
                retire_stage: false,
                reopen_old: relaunch && status.root_intact(),
            }
        }
        (HandoffState::LaunchingNew { swap }, HandoffEvent::Spawned { child, ready_pipe }) => {
            *state = HandoffState::WaitingNewReady {
                swap,
                child,
                ready_pipe,
            };
            HandoffEffect::WaitNewReady {
                timeout: WINDOWS_READY_TIMEOUT,
            }
        }
        (HandoffState::LaunchingNew { swap }, HandoffEvent::SpawnFailed(reason)) => {
            *state = HandoffState::RollingBack {
                swap,
                reason: reason.clone(),
            };
            HandoffEffect::RollbackSwap {
                failed_child: None,
                ready_pipe: None,
                reason,
            }
        }
        (
            HandoffState::WaitingNewReady {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::NewReady,
        ) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe,
            }
        }
        (
            HandoffState::WaitingNewReady {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::NewFailedBeforeReady(reason),
        ) => {
            *state = HandoffState::RollingBack {
                swap,
                reason: reason.clone(),
            };
            HandoffEffect::RollbackSwap {
                failed_child: Some(child),
                ready_pipe: Some(ready_pipe),
                reason,
            }
        }
        (HandoffState::RollingBack { swap, reason }, HandoffEvent::RollbackSucceeded) => {
            *state = HandoffState::Failed;
            HandoffEffect::ReopenRestoredAndFail { swap, reason }
        }
        (
            HandoffState::RollingBack { swap, reason },
            HandoffEvent::RollbackFailed(rollback_error),
        ) => {
            *state = HandoffState::Failed;
            HandoffEffect::FinishRollbackFailed {
                swap,
                reason,
                rollback_error,
            }
        }
        (other_state, other_event) => {
            *state = HandoffState::Failed;
            let mut released = ReleasedResources::default();
            collect_state_resources(other_state, &mut released);
            collect_event_resources(other_event, &mut released);
            HandoffEffect::Unexpected {
                released,
                reason: "unexpected windows handoff state transition",
            }
        }
    }
}
