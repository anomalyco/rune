//! Exhaustive `(state, event)` graph walks over Linux, macOS, and Windows `HandoffState` +
//! Windows `PlainSwapState` and `repair_plan` using `LinearToken` drop-bomb guards.
//!
//! Proves zero leaked pipes, children, or swaps across EVERY valid AND invalid transition,
//! bounded FUSE -> extract retry (`<= 1`), strict rollback-before-reopen ordering, and exact
//! failure accounting.

#![forbid(unsafe_code)]

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::handoff::{ReleasedResources, linux, macos, windows};

static TOKEN_ID: AtomicU64 = AtomicU64::new(1);

/// Linear resource token whose `Drop` panics unless explicitly disarmed by the effect handler.
#[derive(Debug, PartialEq, Eq)]
struct LinearToken {
    kind: &'static str,
    id: u64,
    disarmed: bool,
}

impl LinearToken {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            id: TOKEN_ID.fetch_add(1, Ordering::Relaxed),
            disarmed: false,
        }
    }

    fn disarm(mut self, expected_kind: &'static str) {
        assert_eq!(self.kind, expected_kind, "wrong token kind released");
        assert!(!self.disarmed, "token double-disarmed");
        self.disarmed = true;
    }
}

impl Drop for LinearToken {
    fn drop(&mut self) {
        if !self.disarmed {
            panic!("LEAKED LinearToken({}, id={})", self.kind, self.id);
        }
    }
}

fn disarm_released(released: ReleasedResources<LinearToken, LinearToken, LinearToken>) {
    for s in released.swaps {
        s.disarm("swap");
    }
    for c in released.children {
        c.disarm("child");
    }
    for p in released.pipes {
        p.disarm("pipe");
    }
}

// ---------------------------------------------------------------------------
// Linux HandoffState exhaustive walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LinuxTag {
    Init,
    WaitingQuitOnlyExit,
    WaitingQuitOnlySwap,
    WaitingInitialSpawn,
    RetryingExtract,
    WaitingChildMain { tried_extract: bool },
    WaitingOldExit,
    WaitingGoAck,
    WaitingFirstFrame,
    Done,
    Failed,
}

fn linux_tag(s: &linux::HandoffState<LinearToken, LinearToken, LinearToken>) -> LinuxTag {
    match s {
        linux::HandoffState::Init => LinuxTag::Init,
        linux::HandoffState::WaitingQuitOnlyExit => LinuxTag::WaitingQuitOnlyExit,
        linux::HandoffState::WaitingQuitOnlySwap => LinuxTag::WaitingQuitOnlySwap,
        linux::HandoffState::WaitingInitialSpawn => LinuxTag::WaitingInitialSpawn,
        linux::HandoffState::RetryingExtract => LinuxTag::RetryingExtract,
        linux::HandoffState::WaitingChildMain { tried_extract, .. } => LinuxTag::WaitingChildMain {
            tried_extract: *tried_extract,
        },
        linux::HandoffState::WaitingOldExit { .. } => LinuxTag::WaitingOldExit,
        linux::HandoffState::WaitingGoAck { .. } => LinuxTag::WaitingGoAck,
        linux::HandoffState::WaitingFirstFrame { .. } => LinuxTag::WaitingFirstFrame,
        linux::HandoffState::Done => LinuxTag::Done,
        linux::HandoffState::Failed => LinuxTag::Failed,
    }
}

fn build_linux_state(tag: LinuxTag) -> linux::HandoffState<LinearToken, LinearToken, LinearToken> {
    match tag {
        LinuxTag::Init => linux::HandoffState::Init,
        LinuxTag::WaitingQuitOnlyExit => linux::HandoffState::WaitingQuitOnlyExit,
        LinuxTag::WaitingQuitOnlySwap => linux::HandoffState::WaitingQuitOnlySwap,
        LinuxTag::WaitingInitialSpawn => linux::HandoffState::WaitingInitialSpawn,
        LinuxTag::RetryingExtract => linux::HandoffState::RetryingExtract,
        LinuxTag::WaitingChildMain { tried_extract } => linux::HandoffState::WaitingChildMain {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            wait_pipe: LinearToken::new("pipe"),
            tried_extract,
        },
        LinuxTag::WaitingOldExit => linux::HandoffState::WaitingOldExit {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            wait_pipe: LinearToken::new("pipe"),
        },
        LinuxTag::WaitingGoAck => linux::HandoffState::WaitingGoAck {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
        },
        LinuxTag::WaitingFirstFrame => linux::HandoffState::WaitingFirstFrame {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
        },
        LinuxTag::Done => linux::HandoffState::Done,
        LinuxTag::Failed => linux::HandoffState::Failed,
    }
}

fn disarm_linux_state(s: linux::HandoffState<LinearToken, LinearToken, LinearToken>) {
    match s {
        linux::HandoffState::WaitingChildMain {
            swap,
            child,
            wait_pipe,
            ..
        }
        | linux::HandoffState::WaitingOldExit {
            swap,
            child,
            wait_pipe,
        } => {
            swap.disarm("swap");
            child.disarm("child");
            wait_pipe.disarm("pipe");
        }
        linux::HandoffState::WaitingGoAck { swap, child }
        | linux::HandoffState::WaitingFirstFrame { swap, child } => {
            swap.disarm("swap");
            child.disarm("child");
        }
        _ => {}
    }
}

fn disarm_linux_effect(eff: linux::HandoffEffect<LinearToken, LinearToken, LinearToken>) {
    match eff {
        linux::HandoffEffect::RetrySpawnWithExtract {
            swap,
            failed_child,
            wait_pipe,
            ..
        } => {
            swap.disarm("swap");
            failed_child.disarm("child");
            wait_pipe.disarm("pipe");
        }
        linux::HandoffEffect::SweepSiblingsAndSendGo { wait_pipe } => wait_pipe.disarm("pipe"),
        linux::HandoffEffect::FinalizeSuccess { swap, child } => {
            if let Some(s) = swap {
                s.disarm("swap");
            }
            if let Some(c) = child {
                c.disarm("child");
            }
        }
        linux::HandoffEffect::AbortAndRollbackBeforeMain { swap, child, .. } => {
            if let Some(s) = swap {
                s.disarm("swap");
            }
            if let Some((c, p)) = child {
                c.disarm("child");
                p.disarm("pipe");
            }
        }
        linux::HandoffEffect::AbortParkedChildAndRollback {
            swap,
            child,
            wait_pipe,
            ..
        } => {
            swap.disarm("swap");
            child.disarm("child");
            wait_pipe.disarm("pipe");
        }
        linux::HandoffEffect::RollbackAndRelaunchOld { swap, child, .. } => {
            swap.disarm("swap");
            child.disarm("child");
        }
        linux::HandoffEffect::Unexpected { released, .. } => disarm_released(released),
        linux::HandoffEffect::WaitOldExitForQuitOnly
        | linux::HandoffEffect::PerformQuitOnlySwap
        | linux::HandoffEffect::PrewarmSwapAndSpawn
        | linux::HandoffEffect::WaitChildMain { .. }
        | linux::HandoffEffect::NotifyParentMainAndWaitOldExit
        | linux::HandoffEffect::WaitChildFirstFrame
        | linux::HandoffEffect::FailQuitOnly { .. } => {}
    }
}

fn all_linux_events() -> Vec<linux::HandoffEvent<LinearToken, LinearToken, LinearToken>> {
    vec![
        linux::HandoffEvent::Start { relaunch: false },
        linux::HandoffEvent::Start { relaunch: true },
        linux::HandoffEvent::QuitOnlyOldExited,
        linux::HandoffEvent::QuitOnlyOldTimeout,
        linux::HandoffEvent::QuitOnlySwapped(LinearToken::new("swap")),
        linux::HandoffEvent::QuitOnlySwapFailed("swap fail".into()),
        linux::HandoffEvent::SwappedAndSpawned {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            wait_pipe: LinearToken::new("pipe"),
            tried_extract: false,
        },
        linux::HandoffEvent::SwappedAndSpawned {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            wait_pipe: LinearToken::new("pipe"),
            tried_extract: true,
        },
        linux::HandoffEvent::SwapOrSpawnFailed {
            swap: None,
            reason: "no swap".into(),
        },
        linux::HandoffEvent::SwapOrSpawnFailed {
            swap: Some(LinearToken::new("swap")),
            reason: "spawn fail".into(),
        },
        linux::HandoffEvent::ChildEnteredMain,
        linux::HandoffEvent::ChildFailedBeforeMain("fusermount: permission denied".into()),
        linux::HandoffEvent::ChildFailedBeforeMain("segfault".into()),
        linux::HandoffEvent::CtrlMainFailed("broken pipe".into()),
        linux::HandoffEvent::OldPidExited,
        linux::HandoffEvent::OldPidTimeout,
        linux::HandoffEvent::GoSent,
        linux::HandoffEvent::SendGoFailed("epipe".into()),
        linux::HandoffEvent::ChildFrameReady,
        linux::HandoffEvent::ChildFailedBeforeFrame("gpu crash".into()),
    ]
}

#[test]
fn linux_handoff_exhaustive_walk_zero_leaks_and_bounded_fuse_retry() {
    let mut visited: HashSet<LinuxTag> = HashSet::new();
    let mut q: VecDeque<LinuxTag> = VecDeque::new();
    visited.insert(LinuxTag::Init);
    q.push_back(LinuxTag::Init);

    while let Some(tag) = q.pop_front() {
        for ev in all_linux_events() {
            let mut st = build_linux_state(tag);
            let is_fuse_fail = matches!(
                &ev,
                linux::HandoffEvent::ChildFailedBeforeMain(r) if linux::is_fuse_mount_failure(r)
            );
            let eff = linux::step(&mut st, ev);
            let next_tag = linux_tag(&st);

            // Assert bounded FUSE retry: tried_extract==true NEVER retries again!
            if tag
                == (LinuxTag::WaitingChildMain {
                    tried_extract: true,
                })
                && is_fuse_fail
            {
                assert!(
                    matches!(eff, linux::HandoffEffect::AbortAndRollbackBeforeMain { .. }),
                    "second FUSE failure must abort, not retry"
                );
                assert_eq!(next_tag, LinuxTag::Failed);
            }
            if tag == LinuxTag::RetryingExtract
                && let LinuxTag::WaitingChildMain { tried_extract } = next_tag
            {
                assert!(
                    tried_extract,
                    "RetryingExtract must lock tried_extract = true"
                );
            }

            let is_unexpected = matches!(eff, linux::HandoffEffect::Unexpected { .. });
            disarm_linux_effect(eff);
            disarm_linux_state(st);

            if !is_unexpected && visited.insert(next_tag) {
                q.push_back(next_tag);
            }
        }
    }

    assert_eq!(
        visited.len(),
        12,
        "all 12 Linux handoff states must be reachable: {visited:?}"
    );
}

// ---------------------------------------------------------------------------
// macOS HandoffState exhaustive walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MacTag {
    Init,
    WaitingOldExit { relaunch: bool, force_ns: bool },
    Swapping { relaunch: bool, force_ns: bool },
    SpawningDirect,
    WaitingDirectMain,
    WaitingDirectFirstFrame,
    LaunchingNsWorkspace { verify: bool },
    VerifyingNsWorkspaceSurvival,
    RollingBack,
    Done,
    Failed,
}

fn mac_tag(s: &macos::HandoffState<LinearToken, LinearToken, LinearToken>) -> MacTag {
    match s {
        macos::HandoffState::Init => MacTag::Init,
        macos::HandoffState::WaitingOldExit {
            relaunch,
            force_nsworkspace,
        } => MacTag::WaitingOldExit {
            relaunch: *relaunch,
            force_ns: *force_nsworkspace,
        },
        macos::HandoffState::Swapping {
            relaunch,
            force_nsworkspace,
        } => MacTag::Swapping {
            relaunch: *relaunch,
            force_ns: *force_nsworkspace,
        },
        macos::HandoffState::SpawningDirect { .. } => MacTag::SpawningDirect,
        macos::HandoffState::WaitingDirectMain { .. } => MacTag::WaitingDirectMain,
        macos::HandoffState::WaitingDirectFirstFrame { .. } => MacTag::WaitingDirectFirstFrame,
        macos::HandoffState::LaunchingNsWorkspace {
            verify_survival, ..
        } => MacTag::LaunchingNsWorkspace {
            verify: *verify_survival,
        },
        macos::HandoffState::VerifyingNsWorkspaceSurvival { .. } => {
            MacTag::VerifyingNsWorkspaceSurvival
        }
        macos::HandoffState::RollingBack { .. } => MacTag::RollingBack,
        macos::HandoffState::Done => MacTag::Done,
        macos::HandoffState::Failed => MacTag::Failed,
    }
}

fn build_mac_state(tag: MacTag) -> macos::HandoffState<LinearToken, LinearToken, LinearToken> {
    match tag {
        MacTag::Init => macos::HandoffState::Init,
        MacTag::WaitingOldExit { relaunch, force_ns } => macos::HandoffState::WaitingOldExit {
            relaunch,
            force_nsworkspace: force_ns,
        },
        MacTag::Swapping { relaunch, force_ns } => macos::HandoffState::Swapping {
            relaunch,
            force_nsworkspace: force_ns,
        },
        MacTag::SpawningDirect => macos::HandoffState::SpawningDirect {
            swap: LinearToken::new("swap"),
        },
        MacTag::WaitingDirectMain => macos::HandoffState::WaitingDirectMain {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            ready_pipe: LinearToken::new("pipe"),
        },
        MacTag::WaitingDirectFirstFrame => macos::HandoffState::WaitingDirectFirstFrame {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            ready_pipe: LinearToken::new("pipe"),
        },
        MacTag::LaunchingNsWorkspace { verify } => macos::HandoffState::LaunchingNsWorkspace {
            swap: LinearToken::new("swap"),
            verify_survival: verify,
        },
        MacTag::VerifyingNsWorkspaceSurvival => macos::HandoffState::VerifyingNsWorkspaceSurvival {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
        },
        MacTag::RollingBack => macos::HandoffState::RollingBack {
            swap: LinearToken::new("swap"),
            reason: "failed".into(),
        },
        MacTag::Done => macos::HandoffState::Done,
        MacTag::Failed => macos::HandoffState::Failed,
    }
}

fn disarm_mac_state(s: macos::HandoffState<LinearToken, LinearToken, LinearToken>) {
    match s {
        macos::HandoffState::SpawningDirect { swap }
        | macos::HandoffState::LaunchingNsWorkspace { swap, .. }
        | macos::HandoffState::RollingBack { swap, .. } => swap.disarm("swap"),
        macos::HandoffState::WaitingDirectMain {
            swap,
            child,
            ready_pipe,
        }
        | macos::HandoffState::WaitingDirectFirstFrame {
            swap,
            child,
            ready_pipe,
        } => {
            swap.disarm("swap");
            child.disarm("child");
            ready_pipe.disarm("pipe");
        }
        macos::HandoffState::VerifyingNsWorkspaceSurvival { swap, child } => {
            swap.disarm("swap");
            child.disarm("child");
        }
        _ => {}
    }
}

fn disarm_mac_effect(eff: macos::HandoffEffect<LinearToken, LinearToken, LinearToken>) {
    match eff {
        macos::HandoffEffect::LaunchNsWorkspace {
            failed_child,
            ready_pipe,
            ..
        }
        | macos::HandoffEffect::RollbackBundle {
            failed_child,
            ready_pipe,
            ..
        } => {
            if let Some(c) = failed_child {
                c.disarm("child");
            }
            if let Some(p) = ready_pipe {
                p.disarm("pipe");
            }
        }
        macos::HandoffEffect::ReopenRestoredAndFail { swap, .. }
        | macos::HandoffEffect::FinishRollbackFailed { swap, .. }
        | macos::HandoffEffect::FinalizeQuitOnly { swap } => swap.disarm("swap"),
        macos::HandoffEffect::FinalizeRelaunch {
            swap,
            child,
            ready_pipe,
            ..
        } => {
            swap.disarm("swap");
            child.disarm("child");
            if let Some(p) = ready_pipe {
                p.disarm("pipe");
            }
        }
        macos::HandoffEffect::Unexpected { released, .. } => disarm_released(released),
        macos::HandoffEffect::WaitOldExit { .. }
        | macos::HandoffEffect::SwapBundle
        | macos::HandoffEffect::SpawnDirect
        | macos::HandoffEffect::WaitChildMain
        | macos::HandoffEffect::WaitChildFirstFrame
        | macos::HandoffEffect::VerifyNsWorkspaceSurvival { .. }
        | macos::HandoffEffect::FailBeforeSwap { .. } => {}
    }
}

fn all_mac_events() -> Vec<macos::HandoffEvent<LinearToken, LinearToken, LinearToken>> {
    vec![
        macos::HandoffEvent::Start {
            relaunch: false,
            force_nsworkspace: false,
        },
        macos::HandoffEvent::Start {
            relaunch: false,
            force_nsworkspace: true,
        },
        macos::HandoffEvent::Start {
            relaunch: true,
            force_nsworkspace: false,
        },
        macos::HandoffEvent::Start {
            relaunch: true,
            force_nsworkspace: true,
        },
        macos::HandoffEvent::OldPidExited,
        macos::HandoffEvent::OldPidTimeout,
        macos::HandoffEvent::Swapped(LinearToken::new("swap")),
        macos::HandoffEvent::SwapFailed("exdev".into()),
        macos::HandoffEvent::DirectSpawned {
            child: LinearToken::new("child"),
            ready_pipe: LinearToken::new("pipe"),
        },
        macos::HandoffEvent::DirectSpawnFailed("enoexec".into()),
        macos::HandoffEvent::ChildEnteredMain,
        macos::HandoffEvent::ChildFailedBeforeMain("amfi".into()),
        macos::HandoffEvent::ChildFrameReady,
        macos::HandoffEvent::ChildFailedBeforeFrame("metal crash".into()),
        macos::HandoffEvent::NsWorkspaceOpened(LinearToken::new("child")),
        macos::HandoffEvent::NsWorkspaceOpenFailed("ls err".into()),
        macos::HandoffEvent::NsWorkspaceSurvived,
        macos::HandoffEvent::NsWorkspaceCrashed("sigabrt".into()),
        macos::HandoffEvent::RollbackSucceeded,
        macos::HandoffEvent::RollbackFailed("eperm".into()),
    ]
}

#[test]
fn macos_handoff_exhaustive_walk_zero_leaks_and_rollback_before_reopen() {
    let mut visited: HashSet<MacTag> = HashSet::new();
    let mut q: VecDeque<MacTag> = VecDeque::new();
    visited.insert(MacTag::Init);
    q.push_back(MacTag::Init);

    while let Some(tag) = q.pop_front() {
        for ev in all_mac_events() {
            let mut st = build_mac_state(tag);
            let is_rb_fail = matches!(&ev, macos::HandoffEvent::RollbackFailed(_));
            let eff = macos::step(&mut st, ev);
            let next_tag = mac_tag(&st);

            // Rollback strictly precedes ReopenRestoredAndFail!
            if matches!(eff, macos::HandoffEffect::ReopenRestoredAndFail { .. }) {
                assert_eq!(
                    tag,
                    MacTag::RollingBack,
                    "reopen must only happen after RollbackSucceeded"
                );
            }
            if tag == MacTag::RollingBack && is_rb_fail {
                assert!(matches!(
                    eff,
                    macos::HandoffEffect::FinishRollbackFailed { .. }
                ));
            }

            let is_unexpected = matches!(eff, macos::HandoffEffect::Unexpected { .. });
            disarm_mac_effect(eff);
            disarm_mac_state(st);

            if !is_unexpected && visited.insert(next_tag) {
                q.push_back(next_tag);
            }
        }
    }

    assert!(visited.contains(&MacTag::Done));
    assert!(visited.contains(&MacTag::Failed));
    assert!(visited.contains(&MacTag::RollingBack));
    assert!(visited.contains(&MacTag::VerifyingNsWorkspaceSurvival));
    assert_eq!(
        visited.len(),
        18,
        "all 18 macOS handoff states reachable: {visited:?}"
    );
}

// ---------------------------------------------------------------------------
// Windows HandoffState + PlainSwapState + repair_plan exhaustive walks
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum WinTag {
    Init,
    WaitingOldExit { relaunch: bool },
    Publishing { relaunch: bool },
    LaunchingNew,
    WaitingNewReady,
    RollingBack,
    Done,
    Failed,
}

fn win_tag(s: &windows::HandoffState<LinearToken, LinearToken, LinearToken>) -> WinTag {
    match s {
        windows::HandoffState::Init => WinTag::Init,
        windows::HandoffState::WaitingOldExit { relaunch } => WinTag::WaitingOldExit {
            relaunch: *relaunch,
        },
        windows::HandoffState::Publishing { relaunch } => WinTag::Publishing {
            relaunch: *relaunch,
        },
        windows::HandoffState::LaunchingNew { .. } => WinTag::LaunchingNew,
        windows::HandoffState::WaitingNewReady { .. } => WinTag::WaitingNewReady,
        windows::HandoffState::RollingBack { .. } => WinTag::RollingBack,
        windows::HandoffState::Done => WinTag::Done,
        windows::HandoffState::Failed => WinTag::Failed,
    }
}

fn build_win_state(tag: WinTag) -> windows::HandoffState<LinearToken, LinearToken, LinearToken> {
    match tag {
        WinTag::Init => windows::HandoffState::Init,
        WinTag::WaitingOldExit { relaunch } => windows::HandoffState::WaitingOldExit { relaunch },
        WinTag::Publishing { relaunch } => windows::HandoffState::Publishing { relaunch },
        WinTag::LaunchingNew => windows::HandoffState::LaunchingNew {
            swap: LinearToken::new("swap"),
        },
        WinTag::WaitingNewReady => windows::HandoffState::WaitingNewReady {
            swap: LinearToken::new("swap"),
            child: LinearToken::new("child"),
            ready_pipe: LinearToken::new("pipe"),
        },
        WinTag::RollingBack => windows::HandoffState::RollingBack {
            swap: LinearToken::new("swap"),
            reason: "failed".into(),
        },
        WinTag::Done => windows::HandoffState::Done,
        WinTag::Failed => windows::HandoffState::Failed,
    }
}

fn disarm_win_state(s: windows::HandoffState<LinearToken, LinearToken, LinearToken>) {
    match s {
        windows::HandoffState::LaunchingNew { swap }
        | windows::HandoffState::RollingBack { swap, .. } => swap.disarm("swap"),
        windows::HandoffState::WaitingNewReady {
            swap,
            child,
            ready_pipe,
        } => {
            swap.disarm("swap");
            child.disarm("child");
            ready_pipe.disarm("pipe");
        }
        _ => {}
    }
}

fn disarm_win_effect(eff: windows::HandoffEffect<LinearToken, LinearToken, LinearToken>) {
    match eff {
        windows::HandoffEffect::RollbackSwap {
            failed_child,
            ready_pipe,
            ..
        } => {
            if let Some(c) = failed_child {
                c.disarm("child");
            }
            if let Some(p) = ready_pipe {
                p.disarm("pipe");
            }
        }
        windows::HandoffEffect::ReopenRestoredAndFail { swap, .. }
        | windows::HandoffEffect::FinishRollbackFailed { swap, .. }
        | windows::HandoffEffect::FinalizeQuitOnly { swap } => swap.disarm("swap"),
        windows::HandoffEffect::FinalizeRelaunch {
            swap,
            child,
            ready_pipe,
        } => {
            swap.disarm("swap");
            child.disarm("child");
            ready_pipe.disarm("pipe");
        }
        windows::HandoffEffect::Unexpected { released, .. } => disarm_released(released),
        windows::HandoffEffect::WaitOldExit { .. }
        | windows::HandoffEffect::PublishSwap
        | windows::HandoffEffect::SpawnNew
        | windows::HandoffEffect::WaitNewReady { .. }
        | windows::HandoffEffect::FailBeforeSwap { .. } => {}
    }
}

fn all_win_events() -> Vec<windows::HandoffEvent<LinearToken, LinearToken, LinearToken>> {
    vec![
        windows::HandoffEvent::Start { relaunch: false },
        windows::HandoffEvent::Start { relaunch: true },
        windows::HandoffEvent::OldPidExited,
        windows::HandoffEvent::OldPidTimeout,
        windows::HandoffEvent::Published(LinearToken::new("swap")),
        windows::HandoffEvent::PublishFailed {
            reason: "txf rolled back".into(),
            status: windows::PublishFailure::Unchanged,
        },
        windows::HandoffEvent::PublishFailed {
            reason: "plain restored old".into(),
            status: windows::PublishFailure::Restored,
        },
        windows::HandoffEvent::PublishFailed {
            reason: "plain restore failed".into(),
            status: windows::PublishFailure::Unrestored,
        },
        windows::HandoffEvent::Spawned {
            child: LinearToken::new("child"),
            ready_pipe: LinearToken::new("pipe"),
        },
        windows::HandoffEvent::SpawnFailed("defender block".into()),
        windows::HandoffEvent::NewReady,
        windows::HandoffEvent::NewFailedBeforeReady("dll init fail".into()),
        windows::HandoffEvent::RollbackSucceeded,
        windows::HandoffEvent::RollbackFailed("access denied".into()),
    ]
}

#[test]
fn windows_handoff_and_plain_swap_exhaustive_walks() {
    // 1. Windows HandoffState exhaustive walk.
    let mut visited: HashSet<WinTag> = HashSet::new();
    let mut q: VecDeque<WinTag> = VecDeque::new();
    visited.insert(WinTag::Init);
    q.push_back(WinTag::Init);

    while let Some(tag) = q.pop_front() {
        for ev in all_win_events() {
            let mut st = build_win_state(tag);
            let pub_fail_status = match &ev {
                windows::HandoffEvent::PublishFailed { status, .. } => Some(*status),
                _ => None,
            };
            let eff = windows::step(&mut st, ev);
            let next_tag = win_tag(&st);
            if let (WinTag::Publishing { relaunch }, Some(status)) = (tag, pub_fail_status) {
                let want_reopen = relaunch && status.root_intact();
                assert!(
                    matches!(
                        eff,
                        windows::HandoffEffect::FailBeforeSwap {
                            retire_stage: false,
                            reopen_old,
                            ..
                        } if reopen_old == want_reopen
                    ),
                    "PublishFailed({status:?}, relaunch={relaunch}) expected reopen_old={want_reopen}, got {eff:?}"
                );
            }

            if let windows::HandoffEffect::WaitNewReady { timeout } = &eff {
                assert_eq!(*timeout, crate::handoff::WINDOWS_READY_TIMEOUT);
            }
            if matches!(eff, windows::HandoffEffect::ReopenRestoredAndFail { .. }) {
                assert_eq!(
                    tag,
                    WinTag::RollingBack,
                    "Windows reopen must strictly follow rollback"
                );
            }
            let is_unexpected = matches!(eff, windows::HandoffEffect::Unexpected { .. });
            disarm_win_effect(eff);
            disarm_win_state(st);

            if !is_unexpected && visited.insert(next_tag) {
                q.push_back(next_tag);
            }
        }
    }
    assert_eq!(
        visited.len(),
        10,
        "all 10 Windows handoff states reachable: {visited:?}"
    );

    // 2. PlainSwapState exhaustive walk asserting exact effects on every transition.
    use windows::{PlainSwapEffect, PlainSwapEvent, PlainSwapState};
    let mut plain_seen: HashSet<u8> = HashSet::new();
    let disc = |s: &PlainSwapState| -> u8 {
        match s {
            PlainSwapState::Staged => 0,
            PlainSwapState::MovingOldAside => 1,
            PlainSwapState::PlacingNew => 2,
            PlainSwapState::RollingBack { .. } => 3,
            PlainSwapState::Committed => 4,
            PlainSwapState::RolledBack => 5,
            PlainSwapState::Failed => 6,
        }
    };
    let mut pq = VecDeque::from([PlainSwapState::Staged]);
    plain_seen.insert(0);
    while let Some(st) = pq.pop_front() {
        let events = [
            PlainSwapEvent::Begin,
            PlainSwapEvent::OldMovedAside,
            PlainSwapEvent::MoveOldFailed("locked".into()),
            PlainSwapEvent::NewPlaced,
            PlainSwapEvent::PlaceNewFailed("enospc".into()),
            PlainSwapEvent::OldRestored,
            PlainSwapEvent::RestoreFailed("io".into()),
        ];
        for ev in events {
            let mut cur = st.clone();
            let eff = windows::step_plain_swap(&mut cur, ev.clone());
            match (&st, &ev) {
                (PlainSwapState::Staged, PlainSwapEvent::Begin) => {
                    assert_eq!(eff, PlainSwapEffect::MoveOldAside);
                    assert_eq!(cur, PlainSwapState::MovingOldAside);
                }
                (PlainSwapState::MovingOldAside, PlainSwapEvent::OldMovedAside) => {
                    assert_eq!(eff, PlainSwapEffect::PlaceNew);
                    assert_eq!(cur, PlainSwapState::PlacingNew);
                }
                (PlainSwapState::MovingOldAside, PlainSwapEvent::MoveOldFailed(r)) => {
                    assert_eq!(
                        eff,
                        PlainSwapEffect::DoneFailed {
                            reason: r.clone(),
                            rollback_error: None,
                        }
                    );
                    assert_eq!(cur, PlainSwapState::Failed);
                }
                (PlainSwapState::PlacingNew, PlainSwapEvent::NewPlaced) => {
                    assert_eq!(eff, PlainSwapEffect::DoneCommitted);
                    assert_eq!(cur, PlainSwapState::Committed);
                }
                (PlainSwapState::PlacingNew, PlainSwapEvent::PlaceNewFailed(r)) => {
                    assert_eq!(eff, PlainSwapEffect::RestoreOld);
                    assert_eq!(cur, PlainSwapState::RollingBack { reason: r.clone() });
                }
                (PlainSwapState::RollingBack { reason }, PlainSwapEvent::OldRestored) => {
                    assert_eq!(
                        eff,
                        PlainSwapEffect::DoneRolledBack {
                            reason: reason.clone()
                        }
                    );
                    assert_eq!(cur, PlainSwapState::RolledBack);
                }
                (PlainSwapState::RollingBack { reason }, PlainSwapEvent::RestoreFailed(rb)) => {
                    assert_eq!(
                        eff,
                        PlainSwapEffect::DoneFailed {
                            reason: reason.clone(),
                            rollback_error: Some(rb.clone()),
                        }
                    );
                    assert_eq!(cur, PlainSwapState::Failed);
                }
                _ => {
                    assert!(matches!(eff, PlainSwapEffect::Unexpected { .. }));
                    assert_eq!(cur, PlainSwapState::Failed);
                }
            }
            if !matches!(eff, PlainSwapEffect::Unexpected { .. }) && plain_seen.insert(disc(&cur)) {
                pq.push_back(cur);
            }
        }
    }
    assert_eq!(plain_seen.len(), 7, "all 7 PlainSwapState modes reachable");

    // 3. All 8 / 8 repair_plan truth-table combinations (2^3).
    use windows::{RepairAction, repair_plan};
    let cases = [
        (true, true, true, RepairAction::NothingNeeded),
        (true, true, false, RepairAction::NothingNeeded),
        (true, false, true, RepairAction::NothingNeeded),
        (true, false, false, RepairAction::NothingNeeded),
        (false, true, true, RepairAction::PromoteVerifiedStage),
        (false, true, false, RepairAction::PromoteVerifiedStage),
        (false, false, true, RepairAction::RestorePrevious),
        (false, false, false, RepairAction::Unrecoverable),
    ];
    for (root_exists, stage_valid, previous_exists, expected) in cases {
        assert_eq!(
            repair_plan(root_exists, stage_valid, previous_exists),
            expected,
            "repair_plan({root_exists}, {stage_valid}, {previous_exists})"
        );
    }
}

#[test]
fn windows_post_publish_mismatch_outcome_and_handoff_relaunch() {
    use windows::{
        HandoffEffect, HandoffEvent, HandoffState, PostPublishMismatchOutcome, PublishFailure,
        post_publish_mismatch_outcome,
    };

    let cases = [
        (true, true, true, PublishFailure::Restored, true, true),
        (true, true, false, PublishFailure::Unrestored, false, false),
        (true, false, true, PublishFailure::Unrestored, true, false),
        (true, false, false, PublishFailure::Unrestored, false, false),
        (false, true, true, PublishFailure::Restored, false, false),
        (false, true, false, PublishFailure::Unrestored, false, false),
        (false, false, true, PublishFailure::Unrestored, false, false),
        (
            false,
            false,
            false,
            PublishFailure::Unrestored,
            false,
            false,
        ),
    ];

    for (
        relaunch,
        rollback_ok,
        root_exe_exists,
        want_status,
        want_relaunch_runnable,
        want_reopen_old,
    ) in cases
    {
        let outcome = post_publish_mismatch_outcome(relaunch, rollback_ok, root_exe_exists);
        assert_eq!(
            outcome,
            PostPublishMismatchOutcome {
                status: want_status,
                relaunch_runnable: want_relaunch_runnable,
            },
            "post_publish_mismatch_outcome({relaunch}, {rollback_ok}, {root_exe_exists})"
        );

        let mut st: HandoffState<LinearToken, LinearToken, LinearToken> = HandoffState::Init;
        assert!(matches!(
            windows::step(&mut st, HandoffEvent::Start { relaunch }),
            HandoffEffect::WaitOldExit { .. }
        ));
        assert!(matches!(
            windows::step(&mut st, HandoffEvent::OldPidExited),
            HandoffEffect::PublishSwap
        ));
        let eff = windows::step(
            &mut st,
            HandoffEvent::PublishFailed {
                reason: "staged bundle could not be confirmed at install path".into(),
                status: outcome.status,
            },
        );
        assert_eq!(st, HandoffState::Failed);
        match eff {
            HandoffEffect::FailBeforeSwap {
                retire_stage,
                reopen_old,
                ..
            } => {
                assert!(!retire_stage);
                assert_eq!(reopen_old, want_reopen_old);
                let final_relaunch = reopen_old || (outcome.relaunch_runnable && root_exe_exists);
                assert_eq!(final_relaunch, relaunch && root_exe_exists);
            }
            other => panic!("expected FailBeforeSwap, got {other:?}"),
        }
    }
}
