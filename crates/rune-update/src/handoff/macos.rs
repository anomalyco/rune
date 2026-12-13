//! Pure macOS `--apply-update` Mach-O handoff supervisor state machine.
//!
//! Models the exact `kqueue` exit wait -> atomic `RENAME_SWAP` -> direct `posix_spawn` (`'M'`/`'R'`
//! watchdog) -> `NSWorkspace` survival fallback -> atomic rollback-before-reopen lifecycle,
//! parameterized over linear resource tokens `<Swap, Child, Pipe>`.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::handoff::{EXIT_WAIT_TIMEOUT, FALLBACK_SURVIVAL_WINDOW, ReleasedResources};

/// Launch mechanism that brought the replacement `.app` bundle live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchVia {
    PosixSpawn,
    NsWorkspace,
    NsWorkspaceFallback,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffState<Swap, Child, Pipe> {
    Init,
    WaitingOldExit {
        relaunch: bool,
        force_nsworkspace: bool,
    },
    Swapping {
        relaunch: bool,
        force_nsworkspace: bool,
    },
    SpawningDirect {
        swap: Swap,
    },
    WaitingDirectMain {
        swap: Swap,
        child: Child,
        ready_pipe: Pipe,
    },
    WaitingDirectFirstFrame {
        swap: Swap,
        child: Child,
        ready_pipe: Pipe,
    },
    LaunchingNsWorkspace {
        swap: Swap,
        verify_survival: bool,
    },
    VerifyingNsWorkspaceSurvival {
        swap: Swap,
        child: Child,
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
        force_nsworkspace: bool,
    },
    OldPidExited,
    OldPidTimeout,
    Swapped(Swap),
    SwapFailed(String),
    DirectSpawned {
        child: Child,
        ready_pipe: Pipe,
    },
    DirectSpawnFailed(String),
    ChildEnteredMain,
    ChildFailedBeforeMain(String),
    ChildFrameReady,
    ChildFailedBeforeFrame(String),
    NsWorkspaceOpened(Child),
    NsWorkspaceOpenFailed(String),
    NsWorkspaceSurvived,
    NsWorkspaceCrashed(String),
    RollbackSucceeded,
    RollbackFailed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffEffect<Swap, Child, Pipe> {
    WaitOldExit {
        timeout: Duration,
    },
    SwapBundle,
    SpawnDirect,
    WaitChildMain,
    WaitChildFirstFrame,
    LaunchNsWorkspace {
        failed_child: Option<Child>,
        ready_pipe: Option<Pipe>,
        verify_survival: bool,
        reason: Option<String>,
    },
    VerifyNsWorkspaceSurvival {
        window: Duration,
    },
    RollbackBundle {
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
        reopen_old: bool,
    },
    FinalizeQuitOnly {
        swap: Swap,
    },
    FinalizeRelaunch {
        swap: Swap,
        child: Child,
        ready_pipe: Option<Pipe>,
        via: LaunchVia,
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
        HandoffState::SpawningDirect { swap }
        | HandoffState::LaunchingNsWorkspace { swap, .. }
        | HandoffState::RollingBack { swap, .. } => out.swaps.push(swap),
        HandoffState::WaitingDirectMain {
            swap,
            child,
            ready_pipe,
        }
        | HandoffState::WaitingDirectFirstFrame {
            swap,
            child,
            ready_pipe,
        } => {
            out.swaps.push(swap);
            out.children.push(child);
            out.pipes.push(ready_pipe);
        }
        HandoffState::VerifyingNsWorkspaceSurvival { swap, child } => {
            out.swaps.push(swap);
            out.children.push(child);
        }
        HandoffState::Init
        | HandoffState::WaitingOldExit { .. }
        | HandoffState::Swapping { .. }
        | HandoffState::Done
        | HandoffState::Failed => {}
    }
}

fn collect_event_resources<Swap, Child, Pipe>(
    event: HandoffEvent<Swap, Child, Pipe>,
    out: &mut ReleasedResources<Swap, Child, Pipe>,
) {
    match event {
        HandoffEvent::Swapped(swap) => out.swaps.push(swap),
        HandoffEvent::DirectSpawned { child, ready_pipe } => {
            out.children.push(child);
            out.pipes.push(ready_pipe);
        }
        HandoffEvent::NsWorkspaceOpened(child) => out.children.push(child),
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
        (
            HandoffState::Init,
            HandoffEvent::Start {
                relaunch,
                force_nsworkspace,
            },
        ) => {
            *state = HandoffState::WaitingOldExit {
                relaunch,
                force_nsworkspace,
            };
            HandoffEffect::WaitOldExit {
                timeout: EXIT_WAIT_TIMEOUT,
            }
        }
        (
            HandoffState::WaitingOldExit {
                relaunch,
                force_nsworkspace,
            },
            HandoffEvent::OldPidExited,
        ) => {
            *state = HandoffState::Swapping {
                relaunch,
                force_nsworkspace,
            };
            HandoffEffect::SwapBundle
        }
        (HandoffState::WaitingOldExit { .. }, HandoffEvent::OldPidTimeout) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailBeforeSwap {
                reason: format!(
                    "previous process did not exit within {}s",
                    EXIT_WAIT_TIMEOUT.as_secs()
                ),
                reopen_old: false,
            }
        }
        (
            HandoffState::Swapping {
                relaunch: false, ..
            },
            HandoffEvent::Swapped(swap),
        ) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeQuitOnly { swap }
        }
        (
            HandoffState::Swapping {
                relaunch: true,
                force_nsworkspace: true,
            },
            HandoffEvent::Swapped(swap),
        ) => {
            *state = HandoffState::LaunchingNsWorkspace {
                swap,
                verify_survival: false,
            };
            HandoffEffect::LaunchNsWorkspace {
                failed_child: None,
                ready_pipe: None,
                verify_survival: false,
                reason: None,
            }
        }
        (
            HandoffState::Swapping {
                relaunch: true,
                force_nsworkspace: false,
            },
            HandoffEvent::Swapped(swap),
        ) => {
            *state = HandoffState::SpawningDirect { swap };
            HandoffEffect::SpawnDirect
        }
        (HandoffState::Swapping { relaunch, .. }, HandoffEvent::SwapFailed(reason)) => {
            *state = HandoffState::Failed;
            HandoffEffect::FailBeforeSwap {
                reason,
                reopen_old: relaunch,
            }
        }
        (
            HandoffState::SpawningDirect { swap },
            HandoffEvent::DirectSpawned { child, ready_pipe },
        ) => {
            *state = HandoffState::WaitingDirectMain {
                swap,
                child,
                ready_pipe,
            };
            HandoffEffect::WaitChildMain
        }
        (HandoffState::SpawningDirect { swap }, HandoffEvent::DirectSpawnFailed(reason)) => {
            *state = HandoffState::LaunchingNsWorkspace {
                swap,
                verify_survival: true,
            };
            HandoffEffect::LaunchNsWorkspace {
                failed_child: None,
                ready_pipe: None,
                verify_survival: true,
                reason: Some(reason),
            }
        }
        (
            HandoffState::WaitingDirectMain {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::ChildEnteredMain,
        ) => {
            *state = HandoffState::WaitingDirectFirstFrame {
                swap,
                child,
                ready_pipe,
            };
            HandoffEffect::WaitChildFirstFrame
        }
        (
            HandoffState::WaitingDirectMain {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::ChildFailedBeforeMain(reason),
        ) => {
            *state = HandoffState::LaunchingNsWorkspace {
                swap,
                verify_survival: true,
            };
            HandoffEffect::LaunchNsWorkspace {
                failed_child: Some(child),
                ready_pipe: Some(ready_pipe),
                verify_survival: true,
                reason: Some(reason),
            }
        }
        (
            HandoffState::WaitingDirectFirstFrame {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::ChildFrameReady,
        ) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe: Some(ready_pipe),
                via: LaunchVia::PosixSpawn,
            }
        }
        (
            HandoffState::WaitingDirectFirstFrame {
                swap,
                child,
                ready_pipe,
            },
            HandoffEvent::ChildFailedBeforeFrame(reason),
        ) => {
            *state = HandoffState::RollingBack {
                swap,
                reason: reason.clone(),
            };
            HandoffEffect::RollbackBundle {
                failed_child: Some(child),
                ready_pipe: Some(ready_pipe),
                reason,
            }
        }
        (
            HandoffState::LaunchingNsWorkspace {
                swap,
                verify_survival: false,
            },
            HandoffEvent::NsWorkspaceOpened(child),
        ) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe: None,
                via: LaunchVia::NsWorkspace,
            }
        }
        (
            HandoffState::LaunchingNsWorkspace {
                swap,
                verify_survival: true,
            },
            HandoffEvent::NsWorkspaceOpened(child),
        ) => {
            *state = HandoffState::VerifyingNsWorkspaceSurvival { swap, child };
            HandoffEffect::VerifyNsWorkspaceSurvival {
                window: FALLBACK_SURVIVAL_WINDOW,
            }
        }
        (
            HandoffState::LaunchingNsWorkspace { swap, .. },
            HandoffEvent::NsWorkspaceOpenFailed(reason),
        ) => {
            *state = HandoffState::RollingBack {
                swap,
                reason: reason.clone(),
            };
            HandoffEffect::RollbackBundle {
                failed_child: None,
                ready_pipe: None,
                reason,
            }
        }
        (
            HandoffState::VerifyingNsWorkspaceSurvival { swap, child },
            HandoffEvent::NsWorkspaceSurvived,
        ) => {
            *state = HandoffState::Done;
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe: None,
                via: LaunchVia::NsWorkspaceFallback,
            }
        }
        (
            HandoffState::VerifyingNsWorkspaceSurvival { swap, child },
            HandoffEvent::NsWorkspaceCrashed(reason),
        ) => {
            *state = HandoffState::RollingBack {
                swap,
                reason: reason.clone(),
            };
            HandoffEffect::RollbackBundle {
                failed_child: Some(child),
                ready_pipe: None,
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
                reason: "unexpected macos handoff state transition",
            }
        }
    }
}
