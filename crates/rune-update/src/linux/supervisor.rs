//! Native Linux `--apply-update` overlapped `'M'`/`'G'`/`'R'` supervisor driving the pure
//! [`crate::handoff::linux::step`] state machine.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::time::Duration;

use rune_core::handoff::without_relaunch_drops;
use rune_core::time::{Instant, now};

use crate::apply::{LinuxApplyArgs, parse_linux_apply_argv};
use crate::crypto::{DigestProvider, ShaDigestProvider};
use crate::handoff::linux::{HandoffEffect, HandoffEvent, HandoffState, step};
use crate::handoff::{
    EXIT_WAIT_TIMEOUT, FIRST_FRAME_TIMEOUT, MAIN_TIMEOUT_EXTRACT, MAIN_TIMEOUT_FUSE,
};

use super::LinuxUpdateConfig;
use super::dirfd::{self, VerifiedDir};
use super::receipt::{self, StagedMeta};
use super::spawn::{self, SpawnedChild};
use super::swap::{self, SwapError, SwapRecord};
use super::xdg;

#[derive(Clone, Copy)]
struct SupervisorTimeouts {
    exit_wait: Duration,
    main_fuse: Duration,
    main_extract: Duration,
    first_frame: Duration,
}

fn supervisor_timeouts() -> SupervisorTimeouts {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        let t = plan.timeouts;
        return SupervisorTimeouts {
            exit_wait: Duration::from_millis(t.exit_wait_ms.max(50)),
            main_fuse: Duration::from_millis(t.main_timeout_ms.max(50)),
            main_extract: Duration::from_millis(t.main_timeout_ms.saturating_mul(2).max(100)),
            first_frame: Duration::from_millis(t.first_frame_ms.max(50)),
        };
    }
    SupervisorTimeouts {
        exit_wait: EXIT_WAIT_TIMEOUT,
        main_fuse: MAIN_TIMEOUT_FUSE,
        main_extract: MAIN_TIMEOUT_EXTRACT,
        first_frame: FIRST_FRAME_TIMEOUT,
    }
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_supervisor_fault(site: &crate::fault::FaultSite) -> Option<String> {
    use crate::fault::{FaultAction, check_site};
    match check_site(site) {
        Some(FaultAction::Fail(msg)) => Some(msg),
        Some(FaultAction::Crash(code)) => std::process::exit(code),
        Some(FaultAction::HangMs(ms)) => {
            std::thread::sleep(Duration::from_millis(ms));
            None
        }
        _ => None,
    }
}

fn now_realtime_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000)
            .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000)
    } else {
        0
    }
}

struct Timing {
    updates: PathBuf,
    pid: u32,
    wait_pid: u32,
    version: String,
    relaunch: bool,
    started_mono: Instant,
    entered_us: u64,
    swapped_via: Option<&'static str>,
    launched_via: Option<&'static str>,
    marks: Vec<(&'static str, u64, u64)>,
}

impl Timing {
    fn new(a: &LinuxApplyArgs) -> Self {
        let mut t = Self {
            updates: a.updates.clone(),
            pid: std::process::id(),
            wait_pid: a.wait,
            version: a.version.clone(),
            relaunch: a.relaunch,
            started_mono: now(),
            entered_us: now_realtime_us(),
            swapped_via: None,
            launched_via: None,
            marks: Vec::with_capacity(14),
        };
        t.marks.push(("helper.entered", t.entered_us, 0));
        t
    }

    fn mark(&mut self, name: &'static str) {
        let wall_us = now_realtime_us();
        let delta_us = now()
            .saturating_duration_since(self.started_mono)
            .as_micros() as u64;
        self.marks.push((name, wall_us, delta_us));
    }

    fn log(&self, line: &str) {
        std::fs::create_dir_all(&self.updates).ok();
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.updates.join("apply.log"))
        {
            let elapsed = now()
                .saturating_duration_since(self.started_mono)
                .as_micros();
            writeln!(f, "[pid {}] {line} [+{elapsed} us]", self.pid).ok();
        }
    }

    fn flush_json(&self, ok: bool, error: Option<&str>) {
        std::fs::create_dir_all(&self.updates).ok();
        let Ok(bytes) = crate::json::encode_timing_json_pretty(
            self.pid,
            self.wait_pid,
            &self.version,
            self.relaunch,
            ok,
            error,
            self.swapped_via,
            self.launched_via,
            self.entered_us,
            &self.marks,
        ) else {
            return;
        };
        let tmp = self.updates.join(format!("apply-timing.tmp-{}", self.pid));
        if std::fs::write(&tmp, &bytes).is_ok()
            && std::fs::rename(&tmp, self.updates.join("apply-timing.json")).is_err()
        {
            std::fs::remove_file(&tmp).ok();
        }
    }
}

/// Verifies that `ready_dir` is strictly a user-owned `0700` non-symlink `ready-*` child inside
/// `updates` (or any verified target-volume `0700` `.<prefix>.updates-<uid>` root beside `dest`)
/// before any recursive cleanup is allowed.
pub(super) fn verified_owned_ready_dir(a: &LinuxApplyArgs, cfg: &LinuxUpdateConfig) -> bool {
    let uid = dirfd::effective_uid();
    let Some(name) = a.ready_dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !name.starts_with("ready-") || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return false;
    }
    let Some(parent) = a.ready_dir.parent() else {
        return false;
    };
    let in_updates = parent == a.updates.as_path();
    let accepted_roots = receipt::accepted_target_volume_root_names(
        &cfg.stage_root_prefix,
        &cfg.legacy_stage_root_prefixes,
        uid,
    );
    let in_target_vol = a.dest.parent().is_some_and(|dp| {
        accepted_roots
            .iter()
            .any(|root_name| dp.join(root_name) == parent)
    });
    if !in_updates && !in_target_vol {
        return false;
    }
    VerifiedDir::open_private_0700(parent, uid).is_ok()
        && VerifiedDir::open_private_0700(&a.ready_dir, uid).is_ok()
}

fn retire_failed_stage(a: &LinuxApplyArgs, cfg: &LinuxUpdateConfig) {
    if !verified_owned_ready_dir(a, cfg) {
        return;
    }
    receipt::clear_staged_receipt(&a.updates);
    std::fs::remove_dir_all(&a.ready_dir).ok();
}

/// Annotates known AppImage FUSE mount failure messages (`libfuse.so`, `AppImages require FUSE`)
/// so the pure `crate::handoff::linux::is_fuse_mount_failure` predicate triggers 1-shot
/// `APPIMAGE_EXTRACT_AND_RUN=1` retry cleanly.
fn normalize_pre_main_error(reason: String) -> String {
    if !crate::handoff::linux::is_fuse_mount_failure(&reason)
        && (reason.contains("libfuse.so") || reason.contains("AppImages require FUSE"))
    {
        format!("{reason} (Cannot mount AppImage)")
    } else {
        reason
    }
}

/// Executes the Linux `--apply-update` supervisor using the current process's argv.
pub fn run(data_dir: Option<PathBuf>, config_override: Option<&LinuxUpdateConfig>) -> i32 {
    run_with_digest(data_dir, config_override, &ShaDigestProvider)
}

/// Like [`run`], verifying cross-device swaps through `digest`.
pub fn run_with_digest(
    data_dir: Option<PathBuf>, config_override: Option<&LinuxUpdateConfig>, digest: &dyn DigestProvider,
) -> i32 {
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_with_argv_and_digest(&argv, data_dir, config_override, digest)
}

/// Executes the Linux `--apply-update` supervisor against an explicit argv slice (`"--apply-update"`).
pub fn run_with_argv(
    argv: &[OsString], data_dir: Option<PathBuf>, config_override: Option<&LinuxUpdateConfig>,
) -> i32 {
    run_with_argv_and_digest(argv, data_dir, config_override, &ShaDigestProvider)
}

/// Like [`run_with_argv`], verifying cross-device swaps through `digest_provider`.
pub fn run_with_argv_and_digest(
    argv: &[OsString], data_dir: Option<PathBuf>, config_override: Option<&LinuxUpdateConfig>,
    digest_provider: &dyn DigestProvider,
) -> i32 {
    let Some(mut a) = parse_linux_apply_argv(argv) else {
        return 2;
    };
    if a.sha256.len() != 64 {
        return 2;
    }

    let cfg = match config_override {
        Some(c) => {
            let mut merged = c.clone();
            merged.merge_supervisor_env(&a.bin_name);
            merged
        }
        None => LinuxUpdateConfig::from_supervisor_env(&a.bin_name),
    };
    if a.unpacked && a.bin_name.is_empty() {
        a.bin_name = cfg.package_name.clone();
    }
    let _helper_cleanup = super::env::claim_staged_helper_cleanup(&a, &cfg);

    // Ignore SIGPIPE so closed control/wait pipes return EPIPE cleanly instead of terminating.
    // SAFETY: setting `SIGPIPE` disposition to `SIG_IGN` is POSIX-defined and async-signal-safe.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };

    let timeouts = supervisor_timeouts();
    let mut timing = Timing::new(&a);
    timing.log(&format!(
        "installing {} from {}/{} into {} (wait pid {}, relaunch={}, unpacked={}, extract_and_run={})",
        a.version,
        a.ready_dir.display(),
        a.staged_name,
        a.dest.display(),
        a.wait,
        a.relaunch,
        a.unpacked,
        a.extract_and_run
    ));

    let old_appdir = rune_core::env::var_os("APPDIR").map(PathBuf::from);
    let clean_args: Vec<OsString> = without_relaunch_drops(a.rest.clone());
    let expected_parent = (a.parent_dev, a.parent_ino);
    let expected_meta = StagedMeta {
        dev: a.staged_dev,
        ino: a.staged_ino,
        size: a.staged_size,
        ctime_nsec: a.staged_ctime,
    };
    let exec_tmpdir_parent = a
        .ready_dir
        .parent()
        .unwrap_or(a.updates.as_path())
        .to_path_buf();
    let launch_exe = if a.unpacked {
        a.dest.join("bin").join(&a.bin_name)
    } else {
        a.dest.clone()
    };
    let legacy_prefix = cfg.updater.legacy_env_prefix.as_deref();

    let mut state: HandoffState<SwapRecord, SpawnedChild, OwnedFd> = HandoffState::Init;
    let mut effect = step(
        &mut state,
        HandoffEvent::Start {
            relaunch: a.relaunch,
        },
    );
    use crate::store::ApplyFailureKind;
    let mut stderr_buf: Vec<u8> = Vec::new();
    let digest = (!a.sha256.is_empty()).then_some(a.sha256.as_str());
    let mut failure_kind = ApplyFailureKind::MechanismBlocked;
    let record_fail = |kind: ApplyFailureKind, msg: &str| {
        receipt::record_apply_failure_classified(&a.updates, &a.version, digest, kind, msg);
    };

    loop {
        let next_event = match effect {
            HandoffEffect::WaitOldExitForQuitOnly => {
                if spawn::wait_for_old_exit(a.wait, timeouts.exit_wait) {
                    timing.mark("helper.old_exited");
                    timing.log(&format!("process {} exited (install-on-quit)", a.wait));
                    HandoffEvent::QuitOnlyOldExited
                } else {
                    HandoffEvent::QuitOnlyOldTimeout
                }
            }
            HandoffEffect::PerformQuitOnlySwap => {
                let swap_res = if a.unpacked {
                    swap::prewarm_and_swap_unpacked(
                        &a.dest,
                        &a.ready_dir,
                        &a.staged_name,
                        &a.bin_name,
                        expected_parent,
                        expected_meta,
                        data_dir.as_deref(),
                        &a.updates,
                        &cfg.prewarm_data_files,
                        false,
                    )
                } else {
                    swap::prewarm_and_swap(
                        &a.dest,
                        &a.ready_dir,
                        &a.staged_name,
                        expected_parent,
                        expected_meta,
                        &a.sha256,
                        data_dir.as_deref(),
                        &a.updates,
                        &cfg.prewarm_data_files,
                        false,
                        digest_provider,
                    )
                };
                match swap_res {
                    Ok(swap) => {
                        timing.swapped_via = Some(swap.method);
                        timing.mark("helper.swapped");
                        timing.log(&format!("swapped {} via {}", a.version, swap.method));
                        HandoffEvent::QuitOnlySwapped(swap)
                    }
                    Err(err @ SwapError::PreserveStage(_)) => {
                        let kind = err.kind();
                        let SwapError::PreserveStage(reason) = err else {
                            unreachable!()
                        };
                        timing.log(&reason);
                        record_fail(kind, &reason);
                        timing.flush_json(false, Some(&reason));
                        return 1;
                    }
                    Err(err) => {
                        failure_kind = err.kind();
                        let reason = match err {
                            SwapError::RetireStage(r)
                            | SwapError::Verification(r)
                            | SwapError::RollbackFailed(r)
                            | SwapError::PreserveStage(r) => r,
                        };
                        HandoffEvent::QuitOnlySwapFailed(reason)
                    }
                }
            }
            HandoffEffect::PrewarmSwapAndSpawn => {
                let swap_res = if a.unpacked {
                    swap::prewarm_and_swap_unpacked(
                        &a.dest,
                        &a.ready_dir,
                        &a.staged_name,
                        &a.bin_name,
                        expected_parent,
                        expected_meta,
                        data_dir.as_deref(),
                        &a.updates,
                        &cfg.prewarm_data_files,
                        true,
                    )
                } else {
                    swap::prewarm_and_swap(
                        &a.dest,
                        &a.ready_dir,
                        &a.staged_name,
                        expected_parent,
                        expected_meta,
                        &a.sha256,
                        data_dir.as_deref(),
                        &a.updates,
                        &cfg.prewarm_data_files,
                        true,
                        digest_provider,
                    )
                };
                match swap_res {
                    Ok(swap) => {
                        timing.swapped_via = Some(swap.method);
                        timing.mark("helper.swapped");
                        timing.log(&format!(
                            "prewarmed + swapped {} via {}",
                            a.version, swap.method
                        ));
                        #[cfg(any(test, feature = "test-hooks"))]
                        if let Some(msg) =
                            check_supervisor_fault(&crate::fault::FaultSite::AfterSwapBeforeSpawn)
                        {
                            effect = step(
                                &mut state,
                                HandoffEvent::SwapOrSpawnFailed {
                                    swap: Some(swap),
                                    reason: msg,
                                },
                            );
                            continue;
                        }
                        match spawn::spawn_child_overlapped(
                            &launch_exe,
                            &clean_args,
                            a.wait,
                            &a.cwd,
                            old_appdir.as_deref(),
                            !a.unpacked && a.extract_and_run,
                            &exec_tmpdir_parent,
                            legacy_prefix,
                        ) {
                            Ok((child, wait_pipe)) => {
                                timing.mark("helper.spawned");
                                timing
                                    .log(&format!("spawned replacement pid {}", child.child.id()));
                                HandoffEvent::SwappedAndSpawned {
                                    swap,
                                    child,
                                    wait_pipe,
                                    tried_extract: a.unpacked || a.extract_and_run,
                                }
                            }
                            Err(reason) => HandoffEvent::SwapOrSpawnFailed {
                                swap: Some(swap),
                                reason,
                            },
                        }
                    }
                    Err(err @ SwapError::PreserveStage(_)) => {
                        let kind = err.kind();
                        let SwapError::PreserveStage(reason) = err else {
                            unreachable!()
                        };
                        timing.log(&reason);
                        record_fail(kind, &reason);
                        spawn::write_ctrl_error(a.ctrl_fd, &reason);
                        timing.flush_json(false, Some(&reason));
                        return 1;
                    }
                    Err(err) => {
                        failure_kind = err.kind();
                        let reason = match err {
                            SwapError::RetireStage(r)
                            | SwapError::Verification(r)
                            | SwapError::RollbackFailed(r)
                            | SwapError::PreserveStage(r) => r,
                        };
                        HandoffEvent::SwapOrSpawnFailed { swap: None, reason }
                    }
                }
            }
            HandoffEffect::RetrySpawnWithExtract {
                swap,
                mut failed_child,
                wait_pipe,
                reason,
            } => {
                timing.log(&format!(
                    "FUSE pre-'M' launch failed ({reason}); retrying with APPIMAGE_EXTRACT_AND_RUN=1"
                ));
                drop(wait_pipe);
                spawn::reap_or_kill_child(&mut failed_child.child, "fuse pre-'M' retry");
                stderr_buf.clear();
                match spawn::spawn_child_overlapped(
                    &launch_exe,
                    &clean_args,
                    a.wait,
                    &a.cwd,
                    old_appdir.as_deref(),
                    true,
                    &exec_tmpdir_parent,
                    legacy_prefix,
                ) {
                    Ok((child, wait_pipe)) => {
                        timing.mark("helper.spawned_extract_retry");
                        timing.log(&format!(
                            "re-spawned replacement pid {} (extract-and-run)",
                            child.child.id()
                        ));
                        HandoffEvent::SwappedAndSpawned {
                            swap,
                            child,
                            wait_pipe,
                            tried_extract: true,
                        }
                    }
                    Err(reason) => {
                        failure_kind = crate::store::ApplyFailureKind::MechanismBlocked;
                        HandoffEvent::SwapOrSpawnFailed {
                            swap: Some(swap),
                            reason,
                        }
                    }
                }
            }
            HandoffEffect::WaitChildMain { tried_extract } => {
                let HandoffState::WaitingChildMain { child, .. } = &mut state else {
                    return 1;
                };
                let timeout = if tried_extract {
                    timeouts.main_extract
                } else {
                    timeouts.main_fuse
                };
                match spawn::wait_for_ready_byte(
                    child,
                    b'M',
                    timeout,
                    Some(a.ctrl_fd),
                    &mut stderr_buf,
                ) {
                    Ok(()) => {
                        timing.mark("helper.ready_main");
                        timing.log("replacement entered main ('M') and parked on wait gate");
                        HandoffEvent::ChildEnteredMain
                    }
                    Err(reason) => {
                        failure_kind = crate::store::ApplyFailureKind::ReplacementCrashed;
                        HandoffEvent::ChildFailedBeforeMain(normalize_pre_main_error(reason))
                    }
                }
            }
            HandoffEffect::NotifyParentMainAndWaitOldExit => {
                #[cfg(any(test, feature = "test-hooks"))]
                if let Some(msg) = check_supervisor_fault(&crate::fault::FaultSite::AfterMBeforeG) {
                    failure_kind = crate::store::ApplyFailureKind::MechanismBlocked;
                    effect = step(&mut state, HandoffEvent::CtrlMainFailed(msg));
                    continue;
                }
                if let Err(reason) = spawn::write_ctrl_main(a.ctrl_fd) {
                    timing.log(&format!(
                        "failed sending 'M' to parent ({reason}); aborting handover"
                    ));
                    failure_kind = crate::store::ApplyFailureKind::MechanismBlocked;
                    HandoffEvent::CtrlMainFailed(reason)
                } else {
                    timing.mark("helper.ctrl_main_sent");
                    if spawn::wait_for_old_exit(a.wait, timeouts.exit_wait) {
                        timing.mark("helper.old_exited");
                        timing.log(&format!("process {} exited", a.wait));
                        HandoffEvent::OldPidExited
                    } else {
                        failure_kind = crate::store::ApplyFailureKind::MechanismBlocked;
                        HandoffEvent::OldPidTimeout
                    }
                }
            }
            HandoffEffect::SweepSiblingsAndSendGo { wait_pipe } => {
                let HandoffState::WaitingGoAck { swap, child } = &mut state else {
                    drop(wait_pipe);
                    return 1;
                };
                let displaced = a
                    .unpacked
                    .then(|| swap.displaced_exe_path(&a.bin_name))
                    .flatten();
                let killed = spawn::sweep_stale_siblings(
                    a.wait,
                    child.child.id(),
                    &a.dest,
                    displaced.as_deref(),
                    &cfg,
                );
                if killed > 0 {
                    timing.log(&format!("terminated {killed} stale GUI sibling(s)"));
                }
                match spawn::send_go(wait_pipe) {
                    Ok(()) => {
                        timing.mark("helper.go_sent");
                        timing.log("sent 'G' wake token to parked replacement");
                        HandoffEvent::GoSent
                    }
                    Err(reason) => {
                        failure_kind = crate::store::ApplyFailureKind::MechanismBlocked;
                        HandoffEvent::SendGoFailed(reason)
                    }
                }
            }
            HandoffEffect::WaitChildFirstFrame => {
                let HandoffState::WaitingFirstFrame { child, .. } = &mut state else {
                    return 1;
                };
                #[cfg(any(test, feature = "test-hooks"))]
                if let Some(msg) = check_supervisor_fault(&crate::fault::FaultSite::AfterGBeforeR) {
                    failure_kind = crate::store::ApplyFailureKind::ReplacementCrashed;
                    effect = step(&mut state, HandoffEvent::ChildFailedBeforeFrame(msg));
                    continue;
                }
                match spawn::wait_for_ready_byte(
                    child,
                    b'R',
                    timeouts.first_frame,
                    None,
                    &mut stderr_buf,
                ) {
                    Ok(()) => {
                        timing.launched_via = Some("direct_overlapped");
                        timing.mark("helper.ready_frame");
                        timing.log("replacement presented Frame 1 ('R')");
                        HandoffEvent::ChildFrameReady
                    }
                    Err(reason) => {
                        failure_kind = crate::store::ApplyFailureKind::ReplacementCrashed;
                        HandoffEvent::ChildFailedBeforeFrame(reason)
                    }
                }
            }
            HandoffEffect::FinalizeSuccess { swap, child } => {
                drop(child);
                receipt::write_installed_receipt(&a.updates, &launch_exe, &a.version, &a.sha256);
                receipt::clear_staged_receipt(&a.updates);
                receipt::clear_apply_failure(&a.updates);
                if let Some(swap) = swap {
                    swap.retire_sibling_backup();
                    drop(swap);
                }
                std::fs::remove_dir_all(&a.ready_dir).ok();
                if a.unpacked {
                    xdg::refresh_xdg_if_registered(&a.dest, &cfg);
                }
                timing.mark("helper.finalized");
                timing.flush_json(true, None);
                return 0;
            }
            HandoffEffect::AbortAndRollbackBeforeMain {
                swap,
                child,
                mut reason,
            } => {
                timing.log(&format!(
                    "pre-'M' failure ({reason}); rolling back with zero blackout"
                ));
                if let Some((mut c, wait_pipe)) = child {
                    drop(wait_pipe);
                    spawn::reap_or_kill_child(&mut c.child, "pre-'M' abort");
                }
                let mut kind = failure_kind;
                let safe_to_retire = match swap {
                    Some(swap) => match swap.rollback() {
                        Ok(()) => {
                            timing.mark("helper.rolled_back");
                            timing.log("atomic rollback complete; previous build untouched");
                            true
                        }
                        Err(rb_err) => {
                            timing.log(&format!("rollback failed: {rb_err}"));
                            reason = format!("{reason}; rollback failed: {rb_err}");
                            kind = ApplyFailureKind::RollbackFailed;
                            false
                        }
                    },
                    None => verified_owned_ready_dir(&a, &cfg),
                };
                if safe_to_retire {
                    retire_failed_stage(&a, &cfg);
                }
                record_fail(kind, &reason);
                spawn::write_ctrl_error(a.ctrl_fd, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::AbortParkedChildAndRollback {
                swap,
                mut child,
                wait_pipe,
                mut reason,
            } => {
                timing.log(&format!(
                    "handover aborted ({reason}); stopping parked child & rolling back"
                ));
                spawn::abort_parked_child(&mut child, wait_pipe);
                let mut kind = failure_kind;
                match swap.rollback() {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
                        retire_failed_stage(&a, &cfg);
                    }
                    Err(rb_err) => {
                        timing.log(&format!("rollback failed: {rb_err}"));
                        reason = format!("{reason}; rollback failed: {rb_err}");
                        kind = ApplyFailureKind::RollbackFailed;
                    }
                }
                record_fail(kind, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::RollbackAndRelaunchOld {
                swap,
                mut child,
                mut reason,
            } => {
                timing.log(&format!(
                    "post-'G'/pre-'R' failure ({reason}); rolling back & relaunching previous build"
                ));
                spawn::reap_or_kill_child(&mut child.child, "pre-'R' abort");
                match swap.rollback() {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
                        retire_failed_stage(&a, &cfg);
                        // Persist apply-error.json strictly BEFORE relaunching the restored build
                        // so its startup `take_last_error()` read never races with the supervisor.
                        record_fail(failure_kind, &reason);
                        match spawn::spawn_restored_detached(
                            &launch_exe,
                            &clean_args,
                            &a.cwd,
                            old_appdir.as_deref(),
                            !a.unpacked && a.extract_and_run,
                            &exec_tmpdir_parent,
                            legacy_prefix,
                        ) {
                            Ok(pid) => timing
                                .log(&format!("relaunched restored previous build (pid {pid})")),
                            Err(e) => {
                                timing.log(&format!("failed to relaunch restored build: {e}"));
                                reason = format!("{reason}; relaunch failed: {e}");
                                record_fail(failure_kind, &reason);
                            }
                        }
                    }
                    Err(rb_err) => {
                        timing.log(&format!("rollback failed: {rb_err}"));
                        reason = format!("{reason}; rollback failed: {rb_err}");
                        record_fail(ApplyFailureKind::RollbackFailed, &reason);
                    }
                }
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::FailQuitOnly {
                reason,
                retire_stage,
            } => {
                timing.log(&format!("install-on-quit failed: {reason}"));
                if retire_stage {
                    retire_failed_stage(&a, &cfg);
                }
                record_fail(failure_kind, &reason);
                timing.flush_json(false, Some(&reason));
                return 1;
            }
            HandoffEffect::Unexpected {
                mut released,
                reason,
            } => {
                timing.log(&format!("unexpected supervisor state transition: {reason}"));
                released.pipes.clear();
                for mut c in released.children {
                    spawn::reap_or_kill_child(&mut c.child, "unexpected transition");
                }
                let mut kind = ApplyFailureKind::MechanismBlocked;
                for s in released.swaps {
                    if s.rollback().is_err() {
                        kind = ApplyFailureKind::RollbackFailed;
                    }
                }
                record_fail(kind, reason);
                timing.flush_json(false, Some(reason));
                return 1;
            }
        };
        effect = step(&mut state, next_event);
    }
}
