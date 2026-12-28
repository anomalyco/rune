//! Native macOS `--apply-update` supervisor driving the pure [`crate::handoff::macos::step`]
//! state machine over linear resource tokens `<SwapHandle, SpawnedChild, ReadyPipe>`.
//!
//! 1. Starts detached `F_RDADVISE` page-cache warming overlapping with parent shutdown.
//! 2. Waits for the exiting parent PID via `kqueue(EVFILT_PROC, NOTE_EXIT)`.
//! 3. Atomically swaps the staged `.app` into `dest` via `renamex_np(RENAME_SWAP)` (or 3-step fallback).
//! 4. Launches directly via `posix_spawn` with 2-stage `'M'`/`'R'` `kqueue` watchdog, falling back
//!    to `NSWorkspace` + 500 ms survival check on pre-`'M'` failures, and atomically rolling back
//!    via a second `RENAME_SWAP` + reopening the restored bundle on post-`'M'`/pre-`'R'` failures.
//! 5. Writes microsecond milestones to `<updates>/apply-timing.json` and `<updates>/apply.log`,
//!    runs `LSRegisterURL` off the critical path, and deletes the displaced previous bundle and
//!    `ready-*` workspace only after the replacement is live.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use rune_core::handoff::without_relaunch_drops;
use rune_core::time::{Instant, now};

use crate::apply::{MacosApplyArgs, parse_macos_apply_argv};
use crate::handoff::macos::{HandoffEffect, HandoffEvent, HandoffState, LaunchVia, step};
use crate::handoff::{EXIT_WAIT_TIMEOUT, FALLBACK_SURVIVAL_WINDOW, FIRST_FRAME_TIMEOUT};
use crate::tx::SwapHandle;
use crate::tx::macos::DestDirLock;

use super::spawn::{
    ENV_EXCLUDED_SIBLINGS, ENV_GUI_EXES, ENV_LAUNCH_MODE, ENV_LEGACY_PREFIX, ReadyPipe, SpawnPlan,
    SpawnedChild, terminate_and_reap, terminate_stale_siblings,
};
use super::timing::Timing;
use super::warm::{WarmConfig, WarmDone, spawn_page_cache_warm};
use super::{bundle, ls_fallback, receipt};

/// Optional `v2` supervisor configuration passed out-of-band (via env or direct call), keeping
/// `--apply-update` CLI argv 100% frozen and `v1`-compatible (`R-02`).
#[derive(Clone, Debug)]
pub struct SupervisorOptions {
    pub legacy_env_prefix: Option<String>,
    pub gui_exe_names: Vec<String>,
    pub excluded_sibling_binaries: Vec<String>,
    pub warm: WarmConfig,
    /// Optional host-specific launch-mode override env var (e.g. `MYAPP_UPDATE_LAUNCH`)
    /// checked alongside `RUNE_UPDATE_LAUNCH` for `"nsworkspace"`.
    pub launch_mode_env: Option<String>,
    pub force_nsworkspace: bool,
    pub exit_wait_timeout: Duration,
    pub main_timeout: Duration,
    pub first_frame_timeout: Duration,
    pub fallback_survival_window: Duration,
}

impl Default for SupervisorOptions {
    fn default() -> Self {
        Self {
            legacy_env_prefix: None,
            gui_exe_names: Vec::new(),
            excluded_sibling_binaries: Vec::new(),
            warm: WarmConfig::default(),
            launch_mode_env: None,
            force_nsworkspace: false,
            exit_wait_timeout: EXIT_WAIT_TIMEOUT,
            main_timeout: FIRST_FRAME_TIMEOUT,
            first_frame_timeout: FIRST_FRAME_TIMEOUT,
            fallback_survival_window: FALLBACK_SURVIVAL_WINDOW,
        }
    }
}

impl SupervisorOptions {
    /// Builds supervisor options from `RUNE_UPDATE_*` environment variables (and active
    /// `FaultPlan::timeouts` under `test`/`test-hooks`).
    pub fn from_env() -> Self {
        Self::default().merge_env()
    }

    /// Overlays explicit `RUNE_UPDATE_*` (and `self.launch_mode_env`) environment variables on
    /// top of compiled-in `self`, preserving host defaults across `v1 -> v2` handoffs where the
    /// older parent passes zero `RUNE_UPDATE_*` env vars.
    pub fn merge_env(&self) -> Self {
        let mut merged = self.merge_env_with(rune_core::env::var_os);
        apply_fault_plan_timeouts(&mut merged);
        merged
    }

    /// Pure testable variant of [`Self::merge_env`] reading environment values via `get`.
    pub fn merge_env_with(&self, get: impl Fn(&str) -> Option<OsString>) -> Self {
        let get_str = |key: &str| -> Option<String> { get(key)?.into_string().ok() };
        let split_csv = |key: &str| -> Option<Vec<String>> {
            let v = get_str(key)?;
            let items: Vec<String> = v
                .split(':')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            (!items.is_empty()).then_some(items)
        };
        let legacy_env_prefix = get_str(ENV_LEGACY_PREFIX)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| self.legacy_env_prefix.clone());
        let env_launch_ns = get(ENV_LAUNCH_MODE).is_some_and(|v| v == "nsworkspace")
            || self
                .launch_mode_env
                .as_deref()
                .is_some_and(|key| get(key).is_some_and(|v| v == "nsworkspace"));
        Self {
            legacy_env_prefix,
            gui_exe_names: split_csv(ENV_GUI_EXES).unwrap_or_else(|| self.gui_exe_names.clone()),
            excluded_sibling_binaries: split_csv(ENV_EXCLUDED_SIBLINGS)
                .unwrap_or_else(|| self.excluded_sibling_binaries.clone()),
            warm: self.warm.merge_env_with(&get),
            launch_mode_env: self.launch_mode_env.clone(),
            force_nsworkspace: self.force_nsworkspace || env_launch_ns,
            exit_wait_timeout: self.exit_wait_timeout,
            main_timeout: self.main_timeout,
            first_frame_timeout: self.first_frame_timeout,
            fallback_survival_window: self.fallback_survival_window,
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
fn apply_fault_plan_timeouts(opts: &mut SupervisorOptions) {
    if let Some(plan) = crate::fault::current_plan() {
        let t = plan.timeouts;
        if t.exit_wait_ms > 0 {
            opts.exit_wait_timeout = Duration::from_millis(t.exit_wait_ms);
        }
        if t.main_timeout_ms > 0 {
            opts.main_timeout = Duration::from_millis(t.main_timeout_ms);
        }
        if t.first_frame_ms > 0 {
            opts.first_frame_timeout = Duration::from_millis(t.first_frame_ms);
        }
        if t.fallback_survival_ms > 0 {
            opts.fallback_survival_window = Duration::from_millis(t.fallback_survival_ms);
        }
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn apply_fault_plan_timeouts(_opts: &mut SupervisorOptions) {}

/// Intercepts `--apply-update …` early in `main` before AppKit / `NSApplication` initializes and
/// exits directly with the supervisor's status code.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    run_if_asked_with(data_dir, SupervisorOptions::default());
}

/// Intercepts `--apply-update …` early in `main`, merging explicit `RUNE_UPDATE_*` env vars on top
/// of `default_opts` so `v1 -> v2` handoffs preserve compiled-in host options.
pub fn run_if_asked_with(
    data_dir: impl FnOnce() -> Option<PathBuf>,
    default_opts: SupervisorOptions,
) {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().and_then(|s| s.to_str()) != Some("--apply-update") {
        return;
    }
    let Some(parsed) = parse_macos_apply_argv(&args) else {
        std::process::exit(2);
    };
    std::process::exit(run_supervisor(&parsed, &default_opts, data_dir()));
}

/// Runs the macOS update handoff supervisor state machine to completion and returns exit code
/// (`0` on success, `1` on failure/rollback).
pub fn run_supervisor(
    a: &MacosApplyArgs,
    opts: &SupervisorOptions,
    data_dir: Option<PathBuf>,
) -> i32 {
    let opts = opts.merge_env();
    let mut timing = Timing::new(a);
    timing.log(&format!(
        "installing {} from {} into {} (wait pid {}, relaunch={})",
        a.version,
        a.staged.display(),
        a.dest.display(),
        a.wait,
        a.relaunch
    ));

    let warmed = a.relaunch && !opts.warm.is_disabled();
    let warm_done = a.relaunch.then(|| {
        spawn_page_cache_warm(
            a.staged.clone(),
            a.exe_rel.clone(),
            data_dir,
            opts.warm.clone(),
            timing.started_mono,
        )
    });

    let clean_args: Vec<OsString> = without_relaunch_drops(a.rest.clone())
        .into_iter()
        .filter(|arg| !arg.to_str().is_some_and(|s| s.starts_with("-psn_")))
        .collect();

    // Held across swap -> verify -> commit/rollback so no competing installer can mutate `dest`.
    // Skipped on the privileged-helper path because the daemon takes LOCK_EX on `dest.parent()`.
    let mut _install_lock: Option<DestDirLock> = None;
    #[cfg(feature = "privileged-helper")]
    let priv_handoff = super::privileged::PrivilegedHandoff::from_env();
    #[cfg(feature = "privileged-helper")]
    let mut priv_swap: Option<super::privileged::PrivilegedSwap> = None;
    let mut suppress_fail_record = false;
    let mut state: HandoffState<SwapHandle, SpawnedChild, ReadyPipe> = HandoffState::Init;
    let mut effect = step(
        &mut state,
        HandoffEvent::Start {
            relaunch: a.relaunch,
            force_nsworkspace: opts.force_nsworkspace,
        },
    );

    use crate::store::ApplyFailureKind;
    let digest = (!a.sha256.is_empty()).then_some(a.sha256.as_str());
    let mut failure_kind = ApplyFailureKind::MechanismBlocked;
    let record_fail = |kind: ApplyFailureKind, msg: &str| {
        receipt::record_apply_failure_classified(&a.updates, &a.version, digest, kind, msg);
    };

    loop {
        match effect {
            HandoffEffect::WaitOldExit { .. } => {
                let exited = a.wait == 0 || wait_for_exit(a.wait, opts.exit_wait_timeout);
                let next_ev = if exited {
                    timing.mark("helper.old_exited");
                    timing.log(&format!("process {} exited", a.wait));
                    HandoffEvent::OldPidExited
                } else {
                    failure_kind = ApplyFailureKind::MechanismBlocked;
                    HandoffEvent::OldPidTimeout
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::SwapBundle => {
                #[cfg(feature = "privileged-helper")]
                let priv_res = priv_handoff.as_ref().map(|cfg| match cfg {
                    Ok(h) => h.prepare_and_swap(&a.version).map(|ps| {
                        priv_swap = Some(ps);
                        SwapHandle {
                            live_path: a.dest.clone(),
                            staged_path: a.staged.clone(),
                            backup_path: PathBuf::new(),
                            strategy: "privileged_xpc",
                        }
                    }),
                    Err(e) => Err((ApplyFailureKind::MechanismBlocked, false, e.clone())),
                });
                #[cfg(not(feature = "privileged-helper"))]
                let priv_res: Option<Result<SwapHandle, (ApplyFailureKind, bool, String)>> = None;
                let swap_outcome = if let Some(res) = priv_res {
                    res.map_err(|(kind, suppress, msg)| {
                        suppress_fail_record = suppress;
                        (kind, msg)
                    })
                } else {
                    if _install_lock.is_none() {
                        match DestDirLock::acquire(&a.dest, false) {
                            Ok(lock) => _install_lock = Some(lock),
                            Err(e) => {
                                let msg = format!("could not acquire install lock: {e}");
                                timing.log(&msg);
                                effect = step(&mut state, HandoffEvent::SwapFailed(msg));
                                continue;
                            }
                        }
                    }
                    bundle::swap_atomic_typed(&a.staged, &a.dest)
                };
                let next_ev = match swap_outcome {
                    Ok(swapped) => {
                        timing.swapped_via = Some(swapped.strategy);
                        timing.mark("helper.swapped");
                        timing.log(&format!(
                            "swapped {} into place via {}",
                            a.version, swapped.strategy
                        ));
                        receipt::clear_staged_receipt(&a.updates);
                        receipt::clear_apply_failure(&a.updates);
                        receipt::write_installed_receipt(
                            &a.updates,
                            &a.dest.join(&a.exe_rel),
                            &a.version,
                            &a.sha256,
                        );
                        HandoffEvent::Swapped(swapped)
                    }
                    Err((kind, e)) => {
                        timing.log(&format!("swap failed: {e}"));
                        failure_kind = kind;
                        HandoffEvent::SwapFailed(e)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::SpawnDirect => {
                let old_bundle = match &state {
                    HandoffState::SpawningDirect { swap } => swap.backup_path.clone(),
                    _ => PathBuf::new(),
                };
                let killed = terminate_stale_siblings(
                    a.wait,
                    &a.dest,
                    &old_bundle,
                    &a.exe_rel,
                    &opts.gui_exe_names,
                    &opts.excluded_sibling_binaries,
                );
                if killed > 0 {
                    timing.log(&format!("terminated {killed} stale sibling process(es)"));
                }
                let plan = SpawnPlan {
                    dest: &a.dest,
                    exe_rel: &a.exe_rel,
                    args: &clean_args,
                    wait_pid: a.wait,
                    no_activate: a.no_activate,
                    warmed,
                    legacy_env_prefix: opts.legacy_env_prefix.as_deref(),
                    main_timeout: opts.main_timeout,
                    first_frame_timeout: opts.first_frame_timeout,
                };
                let next_ev = match super::spawn::spawn_direct(&plan) {
                    Ok((child, ready_pipe)) => {
                        timing.mark("helper.spawned");
                        HandoffEvent::DirectSpawned { child, ready_pipe }
                    }
                    Err(err) => {
                        if let Some(pid) = err.unreaped_pid {
                            return abort_unreaped(
                                a,
                                &mut timing,
                                warm_done.as_ref(),
                                pid,
                                &err.message,
                            );
                        }
                        timing.log(&format!(
                            "direct posix_spawn failed ({}); falling back to NSWorkspace",
                            err.message
                        ));
                        HandoffEvent::DirectSpawnFailed(err.message)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::WaitChildMain => {
                let res = match &mut state {
                    HandoffState::WaitingDirectMain {
                        child, ready_pipe, ..
                    } => super::spawn::wait_for_main(child, ready_pipe),
                    _ => Err("invalid state for WaitChildMain".to_owned()),
                };
                let next_ev = match res {
                    Ok(()) => {
                        timing.mark("helper.ready_main");
                        HandoffEvent::ChildEnteredMain
                    }
                    Err(reason) => {
                        timing.log(&format!(
                            "direct posix_spawn failed before main ({reason}); falling back to NSWorkspace"
                        ));
                        HandoffEvent::ChildFailedBeforeMain(reason)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::WaitChildFirstFrame => {
                let res = match &mut state {
                    HandoffState::WaitingDirectFirstFrame {
                        child, ready_pipe, ..
                    } => super::spawn::wait_for_first_frame(child, ready_pipe),
                    _ => Err("invalid state for WaitChildFirstFrame".to_owned()),
                };
                let next_ev = match res {
                    Ok(()) => {
                        timing.mark("helper.ready_frame");
                        HandoffEvent::ChildFrameReady
                    }
                    Err(reason) => {
                        timing.log(&format!(
                            "replacement failed before Frame 1 ({reason}); rolling back to previous bundle"
                        ));
                        failure_kind = ApplyFailureKind::ReplacementCrashed;
                        HandoffEvent::ChildFailedBeforeFrame(reason)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::LaunchNsWorkspace {
                mut failed_child,
                ready_pipe,
                reason,
                ..
            } => {
                if let Some(ref mut child) = failed_child
                    && !terminate_and_reap(child)
                {
                    drop(ready_pipe);
                    return abort_unreaped(
                        a,
                        &mut timing,
                        warm_done.as_ref(),
                        child.pid,
                        reason.as_deref().unwrap_or("direct spawn failed"),
                    );
                }
                drop(ready_pipe);
                if let Some(why) = reason {
                    timing.log(&format!("entering NSWorkspace launch after: {why}"));
                }
                ls_fallback::drain_launch_services(
                    a.wait,
                    &a.dest,
                    &a.exe_rel,
                    &opts.gui_exe_names,
                    &opts.excluded_sibling_binaries,
                );
                timing.mark("helper.asn_cleared");
                let ls_status = ls_fallback::ls_register_bundle(&a.dest);
                timing.mark("helper.ls_registered");
                if ls_status != 0 {
                    timing.log(&format!("LSRegisterURL returned OSStatus {ls_status}"));
                }
                let log = |m: &str| timing.log(m);
                let next_ev = match ls_fallback::open_bundle_retrying(
                    &a.dest,
                    &clean_args,
                    !a.no_activate,
                    a.wait,
                    &log,
                ) {
                    Ok(new_pid) => {
                        timing.mark("helper.open_returned");
                        HandoffEvent::NsWorkspaceOpened(SpawnedChild::workspace(new_pid))
                    }
                    Err(err) => {
                        timing.log(&format!(
                            "NSWorkspace launch failed ({err}); rolling back to previous bundle"
                        ));
                        failure_kind = ApplyFailureKind::MechanismBlocked;
                        HandoffEvent::NsWorkspaceOpenFailed(err)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::VerifyNsWorkspaceSurvival { .. } => {
                let pid = match &state {
                    HandoffState::VerifyingNsWorkspaceSurvival { child, .. } => child.pid,
                    _ => -1,
                };
                let next_ev = match ls_fallback::verify_pid_survives(
                    pid,
                    opts.fallback_survival_window,
                ) {
                    Ok(()) => {
                        timing.mark("helper.fallback_verified");
                        HandoffEvent::NsWorkspaceSurvived
                    }
                    Err(why) => {
                        timing.log(&format!(
                            "NSWorkspace fallback pid {pid} failed startup check ({why}); rolling back"
                        ));
                        failure_kind = ApplyFailureKind::ReplacementCrashed;
                        HandoffEvent::NsWorkspaceCrashed(why)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::RollbackBundle {
                mut failed_child,
                ready_pipe,
                reason,
            } => {
                if let Some(ref mut child) = failed_child
                    && !terminate_and_reap(child)
                {
                    drop(ready_pipe);
                    return abort_unreaped(a, &mut timing, warm_done.as_ref(), child.pid, &reason);
                }
                drop(ready_pipe);
                // Persist the error receipt BEFORE rolling back / reopening so the restored app
                // reads the failure immediately on boot.
                record_fail(failure_kind, &reason);
                let rb_res = match &state {
                    HandoffState::RollingBack { swap, .. } => {
                        #[cfg(feature = "privileged-helper")]
                        let r = match priv_swap.as_ref() {
                            Some(ps) => ps.rollback(),
                            None => bundle::rollback_swap(swap),
                        };
                        #[cfg(not(feature = "privileged-helper"))]
                        let r = bundle::rollback_swap(swap);
                        r
                    }
                    _ => Err("invalid state for RollbackBundle".to_owned()),
                };
                let next_ev = match rb_res {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
                        HandoffEvent::RollbackSucceeded
                    }
                    Err(rb_err) => {
                        timing.log(&format!("rollback also failed: {rb_err}"));
                        HandoffEvent::RollbackFailed(rb_err)
                    }
                };
                effect = step(&mut state, next_ev);
            }

            HandoffEffect::ReopenRestoredAndFail { swap: _, reason } => {
                ls_fallback::ls_register_bundle(&a.dest);
                let log = |m: &str| timing.log(m);
                if let Err(relaunch_err) = ls_fallback::open_bundle_retrying(
                    &a.dest,
                    &clean_args,
                    !a.no_activate,
                    a.wait,
                    &log,
                ) {
                    timing.log(&format!(
                        "reopening restored bundle after rollback failed: {relaunch_err}"
                    ));
                }
                timing.collect_warm(warm_done.as_ref());
                timing.flush_json(false, Some(&reason));
                return 1;
            }

            HandoffEffect::FinishRollbackFailed {
                swap: _,
                reason,
                rollback_error,
            } => {
                let full = format!("{reason} (rollback also failed: {rollback_error})");
                record_fail(ApplyFailureKind::RollbackFailed, &full);
                timing.collect_warm(warm_done.as_ref());
                timing.flush_json(false, Some(&full));
                return 1;
            }

            HandoffEffect::FailBeforeSwap { reason, reopen_old } => {
                timing.log(&reason);
                if !suppress_fail_record {
                    record_fail(failure_kind, &reason);
                }
                if reopen_old {
                    ls_fallback::drain_launch_services(
                        a.wait,
                        &a.dest,
                        &a.exe_rel,
                        &opts.gui_exe_names,
                        &opts.excluded_sibling_binaries,
                    );
                    let log = |m: &str| timing.log(m);
                    ls_fallback::open_bundle_retrying(
                        &a.dest,
                        &clean_args,
                        !a.no_activate,
                        a.wait,
                        &log,
                    )
                    .ok();
                }
                timing.collect_warm(warm_done.as_ref());
                timing.flush_json(false, Some(&reason));
                return 1;
            }

            HandoffEffect::FinalizeQuitOnly { swap } => {
                #[cfg(feature = "privileged-helper")]
                if let Some(ref ps) = priv_swap
                    && let Err(e) = ps.commit()
                {
                    timing.log(&format!("privileged helper commit failed: {e}"));
                }
                ls_fallback::ls_register_bundle(&a.dest);
                timing.mark("helper.ls_registered");
                timing.flush_json(true, None);
                cleanup_post_commit(&swap, &a.ready_dir);
                return 0;
            }

            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe,
                via,
            } => {
                drop(ready_pipe);
                timing.launched_via = Some(match via {
                    LaunchVia::PosixSpawn => "posix_spawn",
                    LaunchVia::NsWorkspace => "nsworkspace",
                    LaunchVia::NsWorkspaceFallback => "nsworkspace_fallback",
                });
                timing.log(&format!(
                    "{} launched {} (pid {})",
                    timing.launched_via.unwrap_or("unknown"),
                    a.dest.display(),
                    child.pid
                ));
                timing.collect_warm(warm_done.as_ref());
                timing.flush_json(true, None);
                if via == LaunchVia::PosixSpawn {
                    // Off the critical path: refresh Launch Services after Frame 1 is live.
                    let ls_status = ls_fallback::ls_register_bundle(&a.dest);
                    timing.mark("helper.ls_registered");
                    if ls_status != 0 {
                        timing.log(&format!(
                            "post-frame LSRegisterURL returned OSStatus {ls_status}"
                        ));
                    }
                    timing.collect_warm(warm_done.as_ref());
                    timing.flush_json(true, None);
                }
                #[cfg(feature = "privileged-helper")]
                if let Some(ref ps) = priv_swap
                    && let Err(e) = ps.commit()
                {
                    timing.log(&format!("privileged helper commit failed: {e}"));
                }
                cleanup_post_commit(&swap, &a.ready_dir);
                return 0;
            }

            HandoffEffect::Unexpected {
                mut released,
                reason,
            } => {
                for child in &mut released.children {
                    if !terminate_and_reap(child) {
                        timing.log(&format!(
                            "warning: released child pid {} did not confirm termination",
                            child.pid
                        ));
                    }
                }
                record_fail(ApplyFailureKind::MechanismBlocked, reason);
                timing.log(reason);
                timing.collect_warm(warm_done.as_ref());
                timing.flush_json(false, Some(reason));
                return 1;
            }
        }
    }
}

fn abort_unreaped(
    a: &MacosApplyArgs,
    timing: &mut Timing,
    warm_done: Option<&WarmDone>,
    pid: libc::pid_t,
    context: &str,
) -> i32 {
    let msg = format!(
        "{context}; child pid {pid} did not confirm termination after SIGKILL (preserving backup without racing live child)"
    );
    timing.log(&msg);
    let digest = (!a.sha256.is_empty()).then_some(a.sha256.as_str());
    receipt::record_apply_failure_classified(
        &a.updates,
        &a.version,
        digest,
        crate::store::ApplyFailureKind::RollbackFailed,
        &msg,
    );
    timing.collect_warm(warm_done);
    timing.flush_json(false, Some(&msg));
    1
}

fn cleanup_post_commit(swap: &SwapHandle, ready_dir: &PathBuf) {
    if !swap.backup_path.as_os_str().is_empty() {
        std::fs::remove_dir_all(&swap.backup_path).ok();
    }
    if !ready_dir.as_os_str().is_empty() {
        std::fs::remove_dir_all(ready_dir).ok();
    }
}

#[allow(unsafe_code)]
fn pid_gone(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Waits for `pid` to exit using macOS `kqueue(EVFILT_PROC, NOTE_EXIT)` with a post-register
/// `kill(pid, 0)` race check and bounded polling fallback.
#[allow(unsafe_code)]
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let start = now();
    // SAFETY: `kqueue(2)` returns a new file descriptor or -1.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return wait_for_exit_poll(pid, start, timeout);
    }

    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is an open kqueue fd and `&change` points to one initialized `kevent`.
    let reg = unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if reg < 0 {
        let err = io::Error::last_os_error().raw_os_error();
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        if err == Some(libc::ESRCH) {
            return true;
        }
        return wait_for_exit_poll(pid, start, timeout);
    }

    if pid_gone(pid) {
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        return true;
    }

    let exited = loop {
        let elapsed = now().saturating_duration_since(start);
        if elapsed >= timeout {
            break pid_gone(pid);
        }
        let rem = timeout.saturating_sub(elapsed);
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` is valid as an out-parameter for `kevent(2)`.
        let mut out: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is valid; `out` and `ts` are valid pointers for one event with timeout.
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &ts) };
        if n > 0 {
            break true;
        }
        if n == 0 {
            continue;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break wait_for_exit_poll(pid, start, timeout);
    };

    // SAFETY: `kq` is an open file descriptor closed once here.
    unsafe { libc::close(kq) };
    exited
}

fn wait_for_exit_poll(pid: u32, start: Instant, timeout: Duration) -> bool {
    while now().saturating_duration_since(start) < timeout {
        if pid_gone(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    pid_gone(pid)
}
