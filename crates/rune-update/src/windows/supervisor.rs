//! Out-of-process Windows `--apply-update` supervisor driving the pure
//! [`crate::handoff::windows::step`] state machine.
//!
//! Responsibilities:
//! - Parse frozen `v1`-compatible `--apply-update` CLI arguments (`0` extra CLI flags before `--`).
//! - Prewarm staged `.exe` / `.dll` `.text`/`.rdata` pages into the OS standby list (`#851`) while
//!   waiting on the exiting parent PID via `WaitForSingleObject`.
//! - Publish the staged bundle via KTM TxF (or `Mode::Plain` fallback) with 128-try
//!   `ERROR_SHARING_VIOLATION` backoff (`50 × 10 ms + 77 × 250 ms`, 127 sleeps).
//! - Confirm the published bundle's identity at `root` and refresh `HKCU` `DisplayVersion`.
//! - Relaunch the replacement executable (when `--relaunch`), verifying readiness via
//!   `$RUNE_READY_DIR` receipt, visible top-level Win32 window (`v2 -> v1` downgrade parity), or
//!   `single_instance` exit-`0` handoff to a live primary instance under `root`, rolling back and
//!   retiring crashed bundles on early failure, then retiring `.old-<pid>` and sweeping leftovers.

use std::ffi::OsString;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::time::Duration;

use rune_core::time::{UNIX_EPOCH, system_now};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

use crate::apply::{WindowsApplyArgs, parse_windows_apply_argv};
use crate::handoff::windows::{
    HandoffEffect, HandoffEvent, HandoffState, PublishFailure, post_publish_mismatch_outcome, step,
};
use crate::store::UpdateStore;

pub use super::handoff_spawn::{FAULT_CROSS_DEVICE_EXDEV, hand_off_staged};
use super::handoff_spawn::{ReadyDirGuard, prepare_ready_dir, spawn_app, wait_new_ready};
use super::receipt::ApplyLog;
use super::txf::Mode;
use super::{beside, bundle, plain, receipt, sweep};

/// Environment variable passing an optional companion DLL name to a `v2` Windows helper without
/// adding CLI flags before `--` (`R-02`).
pub const COMPANION_DLL_ENV: &str = "RUNE_UPDATE_COMPANION_DLL";

/// `FaultSite::Custom` key injecting `ERROR_SHARING_VIOLATION` during publish retries.
pub const FAULT_WIN_PUBLISH_SHARING_VIOLATION: &str = "win_publish_sharing_violation";
/// Test-only environment variable overriding the `HKCU` Uninstall registry base key so torture
/// tests and helper subprocesses never enumerate the real Windows Uninstall hive.
#[cfg(any(test, feature = "test-hooks"))]
pub const TEST_UNINSTALL_KEY_ENV: &str = "RUNE_UPDATE_TEST_UNINSTALL_KEY";

/// Default wait budget for the exiting parent process (120 seconds).
pub const EXIT_WAIT_MS: u32 = 120_000;
/// Total directory publish retry attempts across transient sharing/scanner holds.
pub const RENAME_TRIES: u32 = 128;
/// Number of initial fast 10 ms retries before switching to 250 ms backoff.
pub const QUICK_TRIES: u32 = 50;

/// Host hook invoked after a Windows update swap succeeds to refresh install metadata
/// (Apps & features `DisplayVersion`, shortcuts, toast CLSIDs).
pub type PostPublishRefreshFn = Arc<dyn Fn(&Path) -> Result<bool, String> + Send + Sync>;

/// Optional host configuration passed into [`run_apply_args`] or [`run_if_asked_with`].
#[derive(Clone, Default)]
pub struct SupervisorConfig {
    /// Companion library filename inside thin-launcher bundles (e.g. `"my-app.dll"`).
    pub companion_dll: Option<String>,
    /// Optional product spec for refreshing Apps & features `DisplayVersion` after publish.
    #[cfg(feature = "win-install")]
    pub product: Option<crate::win_install::ProductSpec>,
    /// Optional isolated `HKCU` registry base key overriding `UNINSTALL_KEY` (used in tests).
    #[cfg(feature = "win-install")]
    pub registry_base: Option<String>,
    /// Optional host callback overriding `win_install::refresh` after publish succeeds.
    pub on_post_publish_refresh: Option<PostPublishRefreshFn>,
    /// Optional persistent store for receipt/sweep coordination.
    pub store: Option<Arc<dyn UpdateStore>>,
    /// Override exit-wait budget in milliseconds (`None` uses [`EXIT_WAIT_MS`] or `FaultPlan`).
    pub exit_wait_ms: Option<u32>,
    /// Override replacement readiness timeout (`None` uses `WINDOWS_READY_TIMEOUT` = 30 s, or
    /// `FaultPlan` in tests).
    pub ready_timeout: Option<Duration>,
}

struct SwapToken {
    old_dir: PathBuf,
    mode: Mode,
}

/// Entrypoint invoked early in `main` via [`crate::apply::run_if_asked`].
pub fn run_if_asked(_data_dir: impl FnOnce() -> Option<PathBuf>) {
    run_if_asked_with(SupervisorConfig::default);
}

/// Entrypoint preserving compiled-in host configuration (`companion_dll`, `ProductSpec`, etc.)
/// across `v1 -> v2` handoffs while still allowing explicit `RUNE_UPDATE_*` env overrides from
/// `v2` callers.
pub fn run_if_asked_with(make_cfg: impl FnOnce() -> SupervisorConfig) {
    let args_os: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args_os.first().and_then(|a| a.to_str()) != Some("--apply-update") {
        return;
    }
    let Some(args) = parse_windows_apply_argv(&args_os) else {
        std::process::exit(2);
    };
    let mut cfg = make_cfg();
    if let Some(dll) = std::env::var_os(COMPANION_DLL_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        cfg.companion_dll = Some(dll);
    }
    #[cfg(all(feature = "win-install", any(test, feature = "test-hooks")))]
    if let Some(base) = std::env::var_os(TEST_UNINSTALL_KEY_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
    {
        cfg.registry_base = Some(base);
    }
    std::process::exit(run_apply_args(&args, &cfg));
}

/// Infers `<exe_stem>.dll` when `configured` is `None` and a regular non-reparse companion library
/// matching `exe_name`'s stem exists inside `staged_dir` (`v1 -> v2` thin-launcher fallback).
pub(crate) fn infer_companion_dll(
    staged_dir: &Path,
    exe_name: &str,
    configured: Option<&str>,
) -> Option<String> {
    if let Some(dll) = configured.filter(|s| !s.is_empty()) {
        return Some(dll.to_owned());
    }
    let stem = Path::new(exe_name).file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    let candidate = format!("{stem}.dll");
    let path = staged_dir.join(&candidate);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && meta.is_file())
        .then_some(candidate)
}

/// Runs the Windows `--apply-update` supervisor state machine to completion and returns its exit code.
pub fn run_apply_args(args: &WindowsApplyArgs, cfg: &SupervisorConfig) -> i32 {
    let mut effective_cfg = cfg.clone();
    effective_cfg.companion_dll =
        infer_companion_dll(&args.staged, &args.exe, cfg.companion_dll.as_deref());

    let log = ApplyLog::new(&args.updates);
    log.line(&format!(
        "installing {} from {} into {} (process age {} us)",
        args.version,
        args.staged.display(),
        args.root.display(),
        process_age_us()
    ));

    let mut warm_guard = if args.relaunch {
        bundle::warm_standby_image_pages(
            &args.staged,
            &args.exe,
            effective_cfg.companion_dll.as_deref(),
        )
    } else {
        None
    };

    let old_dir = beside(&args.root, &format!("old-{}", std::process::id()));
    use crate::store::ApplyFailureKind;
    let digest = (!args.sha256.is_empty()).then_some(args.sha256.as_str());
    let mut failure_kind = ApplyFailureKind::MechanismBlocked;
    let mut allow_reopen = true;
    let record_fail = |kind: ApplyFailureKind, msg: &str| {
        receipt::record_apply_failure_classified(&args.updates, &args.version, digest, kind, msg);
    };

    let mut state: HandoffState<SwapToken, Child, ReadyDirGuard> = HandoffState::Init;
    let mut event = HandoffEvent::Start {
        relaunch: args.relaunch,
    };

    loop {
        match step(&mut state, event) {
            HandoffEffect::WaitOldExit { .. } => {
                let wait_ms = resolve_exit_wait_ms(&effective_cfg);
                if args.wait == 0 || wait_for_exit(args.wait, wait_ms) {
                    log.line(&format!("process {} exited", args.wait));
                    event = HandoffEvent::OldPidExited;
                } else {
                    log.line(&format!(
                        "process {} did not exit; nothing changed",
                        args.wait
                    ));
                    failure_kind = ApplyFailureKind::MechanismBlocked;
                    event = HandoffEvent::OldPidTimeout;
                }
            }
            HandoffEffect::PublishSwap => {
                if let Some(guard) = warm_guard.take() {
                    guard.finish();
                }
                // Hold the exclusive install lock across prior-id capture, publish, post-publish
                // identity verification, and rollback so no concurrent updater can interleave.
                let _install_lock = match crate::tx::InstallLock::acquire(&args.root, false) {
                    Ok(lock) => lock,
                    Err(e) => {
                        let reason = format!("install lock busy or unavailable: {e}");
                        log.line(&reason);
                        failure_kind = ApplyFailureKind::MechanismBlocked;
                        event = HandoffEvent::PublishFailed {
                            reason,
                            status: PublishFailure::Unchanged,
                        };
                        continue;
                    }
                };
                let dll = effective_cfg.companion_dll.as_deref();
                let expected = match bundle::identify(&args.staged, &args.exe, dll) {
                    Ok(id) => id,
                    Err(e) => {
                        let reason = format!("staged bundle is unavailable: {e}");
                        log.line(&reason);
                        failure_kind = ApplyFailureKind::MechanismBlocked;
                        event = HandoffEvent::PublishFailed {
                            reason,
                            status: PublishFailure::Unchanged,
                        };
                        continue;
                    }
                };
                log.line("staged build identified");
                let prior_id = bundle::identify(&args.root, &args.exe, dll).ok();
                match publish_with_retry(&args.root, &args.staged, &old_dir, &log) {
                    Ok(mode) => {
                        if !bundle::matches_id(&args.root, &args.exe, dll, &expected) {
                            let recovery = recover_post_publish_mismatch(
                                args,
                                &old_dir,
                                dll,
                                prior_id.as_ref(),
                                effective_cfg.store.as_deref(),
                                &log,
                            );
                            failure_kind = recovery.kind;
                            allow_reopen = recovery.relaunch_verified;
                            event = HandoffEvent::PublishFailed {
                                reason: recovery.reason,
                                status: recovery.status,
                            };
                            continue;
                        }
                        receipt::clear_apply_failure(&args.updates);
                        log.line(&format!("{} is in place ({})", args.version, mode.label()));
                        event = HandoffEvent::Published(SwapToken {
                            old_dir: old_dir.clone(),
                            mode,
                        });
                    }
                    Err((e, status)) => {
                        let reason = format!("couldn't publish {}: {e}", args.version);
                        log.line(&reason);
                        failure_kind = if status == PublishFailure::Unrestored {
                            ApplyFailureKind::RollbackFailed
                        } else {
                            ApplyFailureKind::MechanismBlocked
                        };
                        event = HandoffEvent::PublishFailed { reason, status };
                    }
                }
            }
            HandoffEffect::SpawnNew => match prepare_ready_dir(&args.updates) {
                Ok(ready_guard) => match spawn_app(args, Some(&ready_guard.ready_dir), &log) {
                    Ok(child) => {
                        event = HandoffEvent::Spawned {
                            child,
                            ready_pipe: ready_guard,
                        };
                    }
                    Err(reason) => {
                        drop(ready_guard);
                        log.line(&reason);
                        failure_kind = ApplyFailureKind::MechanismBlocked;
                        event = HandoffEvent::SpawnFailed(reason);
                    }
                },
                Err(reason) => {
                    log.line(&reason);
                    failure_kind = ApplyFailureKind::MechanismBlocked;
                    event = HandoffEvent::SpawnFailed(reason);
                }
            },
            HandoffEffect::WaitNewReady { timeout } => {
                let ready_budget = resolve_ready_timeout(&effective_cfg, timeout);
                let expected_exe = args.root.join(&args.exe);
                let result = match &mut state {
                    HandoffState::WaitingNewReady {
                        child, ready_pipe, ..
                    } => wait_new_ready(child, &ready_pipe.ready_dir, &expected_exe, ready_budget),
                    _ => Err("missing child handle during WaitNewReady".to_owned()),
                };
                match result {
                    Ok(()) => {
                        log.line("replacement process ready");
                        event = HandoffEvent::NewReady;
                    }
                    Err(reason) => {
                        log.line(&format!(
                            "replacement process failed before ready: {reason}"
                        ));
                        failure_kind = ApplyFailureKind::ReplacementCrashed;
                        event = HandoffEvent::NewFailedBeforeReady(reason);
                    }
                }
            }
            HandoffEffect::RollbackSwap {
                failed_child,
                ready_pipe,
                reason,
            } => {
                drop(ready_pipe);
                if let Some(mut child) = failed_child {
                    child.kill().ok();
                    child.wait().ok();
                }
                log.line(&format!("rolling back {} after: {reason}", args.version));
                match rollback_published(
                    &args.root,
                    &old_dir,
                    &args.staged,
                    &args.exe,
                    effective_cfg.store.as_deref(),
                    &log,
                ) {
                    Ok(()) => {
                        log.line("rollback restored previous install");
                        event = HandoffEvent::RollbackSucceeded;
                    }
                    Err(err) => {
                        log.line(&format!("rollback failed: {err}"));
                        event = HandoffEvent::RollbackFailed(err);
                    }
                }
            }
            HandoffEffect::ReopenRestoredAndFail { swap, reason } => {
                let _ = swap.mode;
                reopen_and_record_failure(args, digest, failure_kind, &reason, args.relaunch, &log);
                return 1;
            }
            HandoffEffect::FinishRollbackFailed {
                swap,
                reason,
                rollback_error,
            } => {
                let _ = swap.mode;
                let msg = format!("{reason}; rollback failed: {rollback_error}");
                record_fail(ApplyFailureKind::RollbackFailed, &msg);
                return 1;
            }
            HandoffEffect::FailBeforeSwap {
                reason,
                retire_stage,
                reopen_old,
            } => {
                if let Some(guard) = warm_guard.take() {
                    guard.finish();
                }
                if retire_stage {
                    retire_staged_if_safe(&args.root, &args.staged, &args.exe, &log);
                }
                reopen_and_record_failure(
                    args,
                    digest,
                    failure_kind,
                    &reason,
                    reopen_old && allow_reopen,
                    &log,
                );
                return 1;
            }
            HandoffEffect::FinalizeQuitOnly { swap } => {
                finalize_cleanup(args, &effective_cfg, &swap.old_dir, &log);
                return 0;
            }
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe,
            } => {
                drop(ready_pipe);
                drop(child);
                finalize_cleanup(args, &effective_cfg, &swap.old_dir, &log);
                return 0;
            }
            HandoffEffect::Unexpected { reason, .. } => {
                record_fail(ApplyFailureKind::MechanismBlocked, reason);
                return 1;
            }
        }
    }
}

fn finalize_cleanup(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    old_dir: &Path,
    log: &ApplyLog,
) {
    // Refresh HKCU DisplayVersion strictly after readiness (or quit-only swap) succeeds so an
    // early-crash rollback never leaves the failed version registered in Windows Uninstall.
    refresh_uninstall_entry(args, cfg, log);
    match plain::retire_retrying(old_dir, Some(&args.exe)) {
        Ok(m) => log.line(&format!("retired previous bundle ({})", m.label())),
        Err(e) => log.line(&format!("previous bundle kept for later launch: {e}")),
    }
    let swept = sweep::sweep_post_apply(
        &args.root,
        &args.staged,
        &args.version,
        &args.exe,
        cfg.companion_dll.as_deref(),
        cfg.store.as_deref(),
    );
    if swept > 0 {
        log.line(&format!("swept {swept} superseded update bundle(s)"));
    }
}

fn refresh_uninstall_entry(args: &WindowsApplyArgs, cfg: &SupervisorConfig, log: &ApplyLog) {
    if let Some(ref cb) = cfg.on_post_publish_refresh {
        match cb(&args.root) {
            Ok(true) => log.line("refreshed install metadata via host hook"),
            Ok(false) => log.line("host refresh hook reported no-op"),
            Err(e) => log.line(&format!("host refresh hook failed: {e}")),
        }
        return;
    }
    #[cfg(feature = "win-install")]
    {
        #[cfg(any(test, feature = "test-hooks"))]
        let env_base = std::env::var_os(TEST_UNINSTALL_KEY_ENV)
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty());
        #[cfg(not(any(test, feature = "test-hooks")))]
        let env_base: Option<String> = None;
        let isolated_base = cfg.registry_base.as_deref().or(env_base.as_deref());
        let base_key = isolated_base.unwrap_or(crate::win_install::UNINSTALL_KEY);
        let resolved = cfg
            .product
            .clone()
            .map(|mut p| {
                p.version = args.version.clone();
                p
            })
            .or_else(|| {
                crate::win_install::registry::find_product_by_root_under(
                    base_key,
                    &args.root,
                    &args.exe,
                    cfg.companion_dll.as_deref(),
                    &args.version,
                )
            });
        if let Some(updated) = resolved {
            let res = match isolated_base {
                Some(base) => crate::win_install::refresh_under(base, &updated, &args.root),
                None => crate::win_install::refresh(&updated, &args.root),
            };
            match res {
                Ok(true) => log.line("refreshed uninstall entry DisplayVersion"),
                Ok(false) => log.line("install root not registered; skipped uninstall refresh"),
                Err(e) => log.line(&format!("couldn't refresh uninstall entry: {e}")),
            }
        }
    }
    #[cfg(not(feature = "win-install"))]
    let _ = (args, cfg, log);
}

fn retire_staged_if_safe(root: &Path, staged: &Path, exe_name: &str, log: &ApplyLog) {
    let Some(parent) = root.parent() else { return };
    if staged == root || staged.parent() != Some(parent) {
        return;
    }
    let Some(stage_name) = staged.file_name().map(|n| n.to_string_lossy()) else {
        return;
    };
    let root_name = super::dir_name(root);
    let ready_prefix = format!(".{root_name}.ready-");
    let staging_prefix = format!(".{root_name}.staging-");
    let safe = super::strip_prefix_ci(&stage_name, &ready_prefix).is_some()
        || super::strip_prefix_ci(&stage_name, &staging_prefix).is_some();
    if safe {
        match plain::retire_retrying(staged, Some(exe_name)) {
            Ok(_) => log.line(&format!("retired failed stage {}", staged.display())),
            Err(e) => log.line(&format!("kept failed stage {}: {e}", staged.display())),
        }
    }
}

pub(crate) fn reopen_and_record_failure(
    args: &WindowsApplyArgs,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    reason: &str,
    reopen: bool,
    log: &ApplyLog,
) {
    receipt::record_apply_failure_classified(&args.updates, &args.version, digest, kind, reason);
    if reopen && let Err(err) = spawn_app(args, None, log) {
        log.line(&format!("reopening previous install failed: {err}"));
        let full = format!("{reason}; relaunch failed: {err}");
        receipt::record_apply_failure_classified(&args.updates, &args.version, digest, kind, &full);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PostPublishMismatchRecovery {
    pub(crate) reason: String,
    pub(crate) status: PublishFailure,
    pub(crate) kind: crate::store::ApplyFailureKind,
    pub(crate) relaunch_verified: bool,
}

pub(crate) fn recover_post_publish_mismatch(
    args: &WindowsApplyArgs,
    old_dir: &Path,
    companion_dll: Option<&str>,
    prior_id: Option<&bundle::BundleId>,
    store: Option<&dyn UpdateStore>,
    log: &ApplyLog,
) -> PostPublishMismatchRecovery {
    use crate::store::ApplyFailureKind;

    let base = "staged bundle could not be confirmed at install path";
    log.line(base);
    let (rollback_ok, detail) = if old_dir.join(&args.exe).is_file() {
        log.line(&format!(
            "rolling back {} after post-publish identity mismatch",
            args.version
        ));
        match rollback_published(&args.root, old_dir, &args.staged, &args.exe, store, log) {
            Ok(()) => (true, None),
            Err(err) => (false, Some(format!("rollback failed: {err}"))),
        }
    } else if old_dir.exists() {
        let m = format!(
            "previous backup at {} is missing {}",
            old_dir.display(),
            args.exe
        );
        (false, Some(m))
    } else {
        let m = format!("previous backup unavailable at {}", old_dir.display());
        (false, Some(m))
    };

    let restored_ok = rollback_ok
        && prior_id.is_some_and(|id| bundle::matches_id(&args.root, &args.exe, companion_dll, id));
    let outcome = post_publish_mismatch_outcome(args.relaunch, rollback_ok, restored_ok);
    let detail = if rollback_ok && !restored_ok {
        Some("restored bundle failed prior identity verification".to_owned())
    } else {
        detail
    };
    let reason = match detail {
        Some(ref msg) => {
            log.line(msg);
            format!("{base}; {msg}")
        }
        None => {
            log.line("rollback restored verified previous install after identity mismatch");
            base.to_owned()
        }
    };
    let kind = if outcome.status == PublishFailure::Restored {
        ApplyFailureKind::VerificationFailed
    } else {
        ApplyFailureKind::RollbackFailed
    };
    if outcome.status == PublishFailure::Unrestored && args.relaunch {
        log.line("refusing to relaunch unverified install after rollback failure");
    }
    PostPublishMismatchRecovery {
        reason,
        status: outcome.status,
        kind,
        relaunch_verified: outcome.relaunch_verified,
    }
}

/// Restores `old_dir` back into `root`, retires the crashed replacement bundle (`discard`,
/// leaving `.failed-<pid>` for the next `sweep` if mapped by a hardlinked helper), and clears
/// `.<root>.stage-receipt.json` + store staged receipt ONLY when they reference `failed_stage`.
fn rollback_published(
    root: &Path,
    old_dir: &Path,
    failed_stage: &Path,
    exe_name: &str,
    store: Option<&dyn UpdateStore>,
    log: &ApplyLog,
) -> Result<(), String> {
    let discard = beside(root, &format!("failed-{}", std::process::id()));
    for attempt in 0..32u32 {
        let res = if root.exists() {
            plain::publish(root, old_dir, &discard).map(|_| ())
        } else {
            std::fs::rename(old_dir, root).map_err(|e| (e, PublishFailure::Unrestored))
        };
        match res {
            Ok(()) => {
                if discard.exists() {
                    match plain::retire_retrying(&discard, Some(exe_name)) {
                        Ok(_) => log.line("retired crashed replacement bundle"),
                        Err(e) => log.line(&format!(
                            "crashed bundle kept as {} for next sweep: {e}",
                            discard.display()
                        )),
                    }
                }
                if let Some(stage_name) = failed_stage.file_name().and_then(|n| n.to_str()) {
                    if let Some(store) = store {
                        receipt::clear_stage_if_dir(root, store, stage_name);
                    } else {
                        #[cfg(feature = "win-install")]
                        crate::win_install::clear_stage_receipt(root, Some(stage_name));
                    }
                }
                return Ok(());
            }
            Err((e, _)) if attempt + 1 < 32 => {
                if attempt % 8 == 0 {
                    log.line(&format!("rollback retry {}: {e}", attempt + 1));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err((e, _)) => return Err(e.to_string()),
        }
    }
    Err("rollback retries exhausted".to_owned())
}

#[allow(unsafe_code)]
fn wait_for_exit(pid: u32, timeout_ms: u32) -> bool {
    // SAFETY: `OpenProcess` with `PROCESS_SYNCHRONIZE` returns a handle we close once below, or
    // null when the PID is already gone (`ERROR_INVALID_PARAMETER`).
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return std::io::Error::last_os_error().raw_os_error()
            == Some(ERROR_INVALID_PARAMETER as i32);
    }
    // SAFETY: `handle` is an owned live `PROCESS_SYNCHRONIZE` handle closed before returning.
    unsafe {
        let done = WaitForSingleObject(handle, timeout_ms) == WAIT_OBJECT_0;
        CloseHandle(handle);
        done
    }
}

/// Retries `publish` up to [`RENAME_TRIES`] (128) times across transient `ERROR_SHARING_VIOLATION`
/// / scanner holds: 127 inter-attempt sleeps (`50 × 10 ms + 77 × 250 ms`).
pub fn publish_with_retry(
    root: &Path,
    staged: &Path,
    old: &Path,
    log: &ApplyLog,
) -> Result<Mode, (std::io::Error, PublishFailure)> {
    let mut last: Option<(std::io::Error, PublishFailure)> = None;
    for attempt in 0..RENAME_TRIES {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some((err, fast_sleep)) = fault_sharing_violation(attempt) {
            if attempt % 10 == 0 {
                log.line(&format!("swap refused at try {}: {err}", attempt + 1));
            }
            last = Some((err, PublishFailure::Unchanged));
            if attempt + 1 < RENAME_TRIES {
                if fast_sleep {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(if attempt < QUICK_TRIES {
                        10
                    } else {
                        250
                    }));
                }
            }
            continue;
        }

        match plain::publish(root, staged, old) {
            Ok(mode) => {
                if attempt > 0 {
                    log.line(&format!("folders swapped at try {}", attempt + 1));
                }
                return Ok(mode);
            }
            Err((e, status)) => {
                if attempt % 10 == 0 {
                    log.line(&format!("swap refused at try {}: {e}", attempt + 1));
                }
                last = Some((e, status));
                if !root.exists() || !status.root_intact() {
                    break;
                }
            }
        }
        if attempt + 1 < RENAME_TRIES {
            std::thread::sleep(Duration::from_millis(if attempt < QUICK_TRIES {
                10
            } else {
                250
            }));
        }
    }
    Err(last.unwrap_or_else(|| {
        (
            std::io::Error::other("rename failed"),
            PublishFailure::Unchanged,
        )
    }))
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_sharing_violation(attempt: u32) -> Option<(std::io::Error, bool)> {
    let site = crate::fault::FaultSite::Custom(FAULT_WIN_PUBLISH_SHARING_VIOLATION.to_owned());
    let action = crate::fault::check_site(&site)
        .or_else(|| crate::fault::check_site(&crate::fault::FaultSite::SharingViolation))?;
    match action {
        crate::fault::FaultAction::Fail(_) => Some((
            std::io::Error::from_raw_os_error(
                windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ),
            true,
        )),
        crate::fault::FaultAction::RetryThenSucceed { attempts } if attempt < attempts => Some((
            std::io::Error::from_raw_os_error(
                windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ),
            attempts > 25,
        )),
        _ => None,
    }
}

fn resolve_exit_wait_ms(cfg: &SupervisorConfig) -> u32 {
    if let Some(ms) = cfg.exit_wait_ms {
        return ms;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        return u32::try_from(plan.timeouts.exit_wait_ms).unwrap_or(EXIT_WAIT_MS);
    }
    EXIT_WAIT_MS
}

fn resolve_ready_timeout(cfg: &SupervisorConfig, default: Duration) -> Duration {
    if let Some(explicit) = cfg.ready_timeout {
        return explicit;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        return Duration::from_millis(plan.timeouts.first_frame_ms);
    }
    default
}

#[allow(unsafe_code)]
fn process_age_us() -> u64 {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut made, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle and the four `FILETIME` pointers
    // refer to valid stack locals.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &raw mut made,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    } == 0
    {
        return 0;
    }
    let made_us = ((u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime)) / 10;
    let now_us = system_now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
        + 11_644_473_600_000_000;
    now_us.saturating_sub(made_us)
}
