//! Pure Linux `--apply-update` overlapped `'M'`/`'G'`/`'R'` supervisor state machine.
//!
//! Parameterized over linear resource tokens `<Swap, Child, Pipe>`:
//! - `Pipe` (the `'G'` wait-gate write end) exists strictly in pre-`'G'` states
//!   (`WaitingChildMain` and `WaitingOldExit`) and is consumed when transitioning to
//!   `WaitingFirstFrame`.
//! - A FUSE mount failure before `'M'` transitions through [`HandoffState::RetryingExtract`] at
//!   most once (`tried_extract` becomes `true` permanently after the retry).
//! - Pre-`'M'` failures roll back with zero blackout (old app still running).
//! - Post-`'G'` / pre-`'R'` failures roll back and relaunch the restored previous build.

#![forbid(unsafe_code)]

use crate::handoff::{EXIT_WAIT_TIMEOUT, ReleasedResources};

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffState<Swap, Child, Pipe> {
    Init,
    WaitingQuitOnlyExit,
    WaitingQuitOnlySwap,
    WaitingInitialSpawn,
    RetryingExtract,
    WaitingChildMain {
        swap: Swap,
        child: Child,
        wait_pipe: Pipe,
        tried_extract: bool,
    },
    WaitingOldExit {
        swap: Swap,
        child: Child,
        wait_pipe: Pipe,
    },
    WaitingGoAck {
        swap: Swap,
        child: Child,
    },
    WaitingFirstFrame {
        swap: Swap,
        child: Child,
    },
    Done,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffEvent<Swap, Child, Pipe> {
    Start {
        relaunch: bool,
    },
    QuitOnlyOldExited,
    QuitOnlyOldTimeout,
    QuitOnlySwapped(Swap),
    QuitOnlySwapFailed(String),
    SwappedAndSpawned {
        swap: Swap,
        child: Child,
        wait_pipe: Pipe,
        tried_extract: bool,
    },
    SwapOrSpawnFailed {
        swap: Option<Swap>,
        reason: String,
    },
    ChildEnteredMain,
    ChildFailedBeforeMain(String),
    CtrlMainFailed(String),
    OldPidExited,
    OldPidTimeout,
    GoSent,
    SendGoFailed(String),
    ChildFrameReady,
    ChildFailedBeforeFrame(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffEffect<Swap, Child, Pipe> {
    WaitOldExitForQuitOnly,
    PerformQuitOnlySwap,
    PrewarmSwapAndSpawn,
    RetrySpawnWithExtract {
        swap: Swap,
        failed_child: Child,
        wait_pipe: Pipe,
        reason: String,
    },
    WaitChildMain {
        tried_extract: bool,
    },
    NotifyParentMainAndWaitOldExit,
    SweepSiblingsAndSendGo {
        wait_pipe: Pipe,
    },
    WaitChildFirstFrame,
    FinalizeSuccess {
        swap: Option<Swap>,
        child: Option<Child>,
    },
    AbortAndRollbackBeforeMain {
        swap: Option<Swap>,
        child: Option<(Child, Pipe)>,
        reason: String,
    },
    AbortParkedChildAndRollback {
        swap: Swap,
        child: Child,
        wait_pipe: Pipe,
        reason: String,
    },
    RollbackAndRelaunchOld {
        swap: Swap,
        child: Child,
        reason: String,
    },
    FailQuitOnly {
        reason: String,
        retire_stage: bool,
    },
    Unexpected {
        released: ReleasedResources<Swap, Child, Pipe>,
        reason: &'static str,
    },
}

/// Returns `true` when a pre-`'M'` error indicates a FUSE mount failure eligible for a single
/// `APPIMAGE_EXTRACT_AND_RUN=1` retry.
pub fn is_fuse_mount_failure(reason: &str) -> bool {
    reason.contains("fusermount") || reason.contains("Cannot mount AppImage")
}

fn collect_state_resources<Swap, Child, Pipe>(
    state: HandoffState<Swap, Child, Pipe>,
    out: &mut ReleasedResources<Swap, Child, Pipe>,
) {
    match state {
        HandoffState::WaitingChildMain {
            swap,
            child,
            wait_pipe,
            ..
        }
        | HandoffState::WaitingOldExit {
            swap,
            child,
            wait_pipe,
        } => {
            out.swaps.push(swap);
            out.children.push(child);
            out.pipes.push(wait_pipe);
        }
        HandoffState::WaitingGoAck { swap, child }
        | HandoffState::WaitingFirstFrame { swap, child } => {
            out.swaps.push(swap);
            out.children.push(child);
        }
        HandoffState::Init
        | HandoffState::WaitingQuitOnlyExit
        | HandoffState::WaitingQuitOnlySwap
        | HandoffState::WaitingInitialSpawn
        | HandoffState::RetryingExtract
        | HandoffState::Done
        | HandoffState::Failed => {}
    }
}

fn collect_event_resources<Swap, Child, Pipe>(
    event: HandoffEvent<Swap, Child, Pipe>,
    out: &mut ReleasedResources<Swap, Child, Pipe>,
) {
    match event {
        HandoffEvent::QuitOnlySwapped(swap) => out.swaps.push(swap),
        HandoffEvent::SwappedAndSpawned {
            swap,
            child,
            wait_pipe,
            ..
        } => {
            out.swaps.push(swap);
            out.children.push(child);
            out.pipes.push(wait_pipe);
        }
        HandoffEvent::SwapOrSpawnFailed {
            swap: Some(swap), ..
        } => out.swaps.push(swap),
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
        (HandoffState::Init, HandoffEvent::Start { relaunch: false }) => {
            *state = HandoffState::WaitingQuitOnlyExit;
            HandoffEffect::WaitOldExitForQuitOnly
        }
        (HandoffState::Init, HandoffEvent::Start { relaunch: true }) => {
            *state = HandoffState::WaitingInitialSpawn;
            HandoffEffect::PrewarmSwapAndSpawn
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlyOldExited) => {
            *state = HandoffState::WaitingQuitOnlySwap;
            HandoffEffect::PerformQuitOnlySwap
        }
        (HandoffState::WaitingQuitOnlyExit, HandoffEvent::QuitOnlyOldTimeout) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailQuitOnly {
                reason: format!(
                    "previous process did not exit within {}s",
                    EXIT_WAIT_TIMEOUT.as_secs()
                ),
                retire_stage: false,
            }
        }
        (HandoffState::WaitingQuitOnlySwap, HandoffEvent::QuitOnlySwapped(swap)) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeSuccess {
                swap: Some(swap),
                child: None,
            }
        }
        (HandoffState::WaitingQuitOnlySwap, HandoffEvent::QuitOnlySwapFailed(reason)) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailQuitOnly {
                reason,
                retire_stage: true,
            }
        }
        (
            HandoffState::WaitingInitialSpawn,
            HandoffEvent::SwappedAndSpawned {
                swap,
                child,
                wait_pipe,
                tried_extract,
            },
        ) => {
            *state = HandoffState::WaitingChildMain {
                swap,
                child,
                wait_pipe,
                tried_extract,
            };
            HandoffEffect::WaitChildMain { tried_extract }
        }
        (
            HandoffState::RetryingExtract,
            HandoffEvent::SwappedAndSpawned {
                swap,
                child,
                wait_pipe,
                ..
            },
        ) => {
            // Lock `tried_extract = true` so FUSE -> extract retry is strictly bounded to <= 1.
            *state = HandoffState::WaitingChildMain {
                swap,
                child,
                wait_pipe,
                tried_extract: true,
            };
            HandoffEffect::WaitChildMain {
                tried_extract: true,
            }
        }
        (
            HandoffState::WaitingInitialSpawn | HandoffState::RetryingExtract,
            HandoffEvent::SwapOrSpawnFailed { swap, reason },
        ) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortAndRollbackBeforeMain {
                swap,
                child: None,
                reason,
            }
        }
        (
            HandoffState::WaitingChildMain {
                swap,
                child,
                wait_pipe,
                ..
            },
            HandoffEvent::ChildEnteredMain,
        ) => {
            *state = HandoffState::WaitingOldExit {
                swap,
                child,
                wait_pipe,
            };
            HandoffEffect::NotifyParentMainAndWaitOldExit
        }
        (
            HandoffState::WaitingChildMain {
                swap,
                child,
                wait_pipe,
                tried_extract,
            },
            HandoffEvent::ChildFailedBeforeMain(reason),
        ) => {
            if !tried_extract && is_fuse_mount_failure(&reason) {
                *state = HandoffState::RetryingExtract;
                HandoffEffect::RetrySpawnWithExtract {
                    swap,
                    failed_child: child,
                    wait_pipe,
                    reason,
                }
            } else {
                *state = HandoffState::Failed;
                HandoffEffect::AbortAndRollbackBeforeMain {
                    swap: Some(swap),
                    child: Some((child, wait_pipe)),
                    reason,
                }
            }
        }
        (
            HandoffState::WaitingOldExit {
                swap,
                child,
                wait_pipe,
            },
            HandoffEvent::OldPidExited,
        ) => {
            *state = HandoffState::WaitingGoAck { swap, child };
            HandoffEffect::SweepSiblingsAndSendGo { wait_pipe }
        }
        (
            HandoffState::WaitingOldExit {
                swap,
                child,
                wait_pipe,
            },
            HandoffEvent::CtrlMainFailed(reason),
        ) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortParkedChildAndRollback {
                swap,
                child,
                wait_pipe,
                reason,
            }
        }
        (
            HandoffState::WaitingOldExit {
                swap,
                child,
                wait_pipe,
            },
            HandoffEvent::OldPidTimeout,
        ) => {
            *state = HandoffState::Failed;
            HandoffEffect::AbortParkedChildAndRollback {
                swap,
                child,
                wait_pipe,
                reason: format!(
                    "previous process did not exit within {}s",
                    EXIT_WAIT_TIMEOUT.as_secs()
                ),
            }
        }
        (HandoffState::WaitingGoAck { swap, child }, HandoffEvent::GoSent) => {
            *state = HandoffState::WaitingFirstFrame { swap, child };
            HandoffEffect::WaitChildFirstFrame
        }
        (HandoffState::WaitingGoAck { swap, child }, HandoffEvent::SendGoFailed(reason))
        | (
            HandoffState::WaitingFirstFrame { swap, child },
            HandoffEvent::ChildFailedBeforeFrame(reason),
        ) => {
            *state = HandoffState::Failed;
            HandoffEffect::RollbackAndRelaunchOld {
                swap,
                child,
                reason,
            }
        }
        (HandoffState::WaitingFirstFrame { swap, child }, HandoffEvent::ChildFrameReady) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeSuccess {
                swap: Some(swap),
                child: Some(child),
            }
        }
        (other_state, other_event) => {
            *state = HandoffState::Failed;
            let mut released = ReleasedResources::default();
            collect_state_resources(other_state, &mut released);
            collect_event_resources(other_event, &mut released);
            HandoffEffect::Unexpected {
                released,
                reason: "unexpected linux handoff state transition",
            }
        }
    }
}
