//! Out-of-process Windows `--apply-update` supervisor driving the pure
//! [`crate::handoff::windows::step`] state machine.
//!
//! Responsibilities:
//! - Parse frozen `v1`-compatible `--apply-update` CLI arguments (`0` extra CLI flags before `--`).
//! - Prewarm staged `.exe` / `.dll` `.text`/`.rdata` pages into the OS standby list (`#851`) while
//!   waiting on the exiting parent PID via `WaitForSingleObject`.
//! - Publish the staged bundle via KTM TxF (probed at most once per operation), `Mode::Plain`
//!   whole-dir swap for `0..QUICK_TRIES` (`50 × 10 ms`), or `Mode::InPlace` child-entry fallback
//!   on directory-hold refusals, with 128-try backoff (`50 × 10 ms + 77 × 250 ms`, 127 sleeps).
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
use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0,
};
use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use rune_win32::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

use crate::apply::{WindowsApplyArgs, parse_windows_apply_argv};
use crate::crypto::{DigestProvider, ShaDigestProvider};
use crate::handoff::windows::{
    HandoffEffect, HandoffEvent, HandoffState, PublishFailure, step,
};
use crate::store::UpdateStore;
use crate::tx::windows::{PublishError, format_publish_error, is_dir_hold_error};

pub use super::handoff_spawn::{FAULT_CROSS_DEVICE_EXDEV, hand_off_staged};
use super::handoff_spawn::{
    ReadyDirGuard, prepare_ready_dir, reopen_and_record_failure, spawn_app, wait_new_ready,
};
use super::receipt::ApplyLog;
#[cfg(test)]
pub(crate) use super::recovery::recover_post_publish_mismatch;
use super::recovery;
use super::timing::{CountingDigest, WindowsTiming, tx_mode_label};
use super::txf::Mode;
use super::{beside, bundle, plain, receipt};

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
/// Number of initial fast 10 ms retries before switching to 250 ms backoff / in-place fallback.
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
    run_if_asked_with_digest(make_cfg, &ShaDigestProvider);
}

/// Like [`run_if_asked_with`], identifying and verifying bundles through `digest` without adding
/// fields to [`SupervisorConfig`].
pub fn run_if_asked_with_digest(
    make_cfg: impl FnOnce() -> SupervisorConfig,
    digest: &dyn DigestProvider,
) {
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
    std::process::exit(run_apply_args_with_digest(&args, &cfg, digest));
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
    run_apply_args_with_digest(args, cfg, &ShaDigestProvider)
}

/// Like [`run_apply_args`], identifying and verifying bundles through `digest_provider` without
/// adding fields to [`SupervisorConfig`].
pub fn run_apply_args_with_digest(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    digest_provider: &dyn DigestProvider,
) -> i32 {
    run_apply_args_inner(
        args,
        cfg,
        digest_provider,
        crate::apply::click_epoch_us_from_env(),
        crate::apply::verify_quick_us_from_env(),
    )
}

pub(crate) fn run_apply_args_inner(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    digest_provider: &dyn DigestProvider,
    click_epoch_us: Option<u64>,
    verify_quick_us: Option<u64>,
) -> i32 {
    let mut effective_cfg = cfg.clone();
    effective_cfg.companion_dll =
        infer_companion_dll(&args.staged, &args.exe, cfg.companion_dll.as_deref());

    let helper_age_us = process_age_us();
    let mut timing = WindowsTiming::new(args, helper_age_us, click_epoch_us, verify_quick_us);
    let counting = CountingDigest::new(digest_provider);
    let log = ApplyLog::new_buffered(&args.updates);
    log.line(&format!(
        "installing {} from {} into {} (process age {} us)",
        args.version,
        args.staged.display(),
        args.root.display(),
        helper_age_us
    ));

    let old_dir = beside(&args.root, &format!("old-{}", std::process::id()));
    use crate::store::ApplyFailureKind;
    let digest = (!args.sha256.is_empty()).then_some(args.sha256.as_str());
    let mut failure_kind = ApplyFailureKind::MechanismBlocked;
    let mut allow_reopen = true;
    let mut install_lock: Option<crate::tx::InstallLock> = None;
    let record_fail = |kind: ApplyFailureKind, msg: &str| {
        receipt::record_apply_failure_classified(&args.updates, &args.version, digest, kind, msg);
    };

    let mut state: HandoffState<SwapToken, Child, ReadyDirGuard> = HandoffState::Init;
    let mut event = HandoffEvent::Start {
        relaunch: args.relaunch,
    };

    let code = loop {
        match step(&mut state, event) {
            HandoffEffect::WaitOldExit { .. } => {
                let wait_ms = resolve_exit_wait_ms(&effective_cfg);
                // Pre-acquire before waiting (parent never holds it); retry in `PublishSwap` if busy.
                if args.wait != 0 && install_lock.is_none() {
                    let lock_began = rune_core::time::now();
                    install_lock = crate::tx::InstallLock::acquire(&args.root, false).ok();
                    timing.lock_us = Some(crate::apply::elapsed_us_since(lock_began));
                }
                timing.pre_wait_us = Some(timing.elapsed_us());
                // Start chunked standby warming only after `InstallLock` and `pre_wait_us`, and
                // only when waiting on a parent PID so it overlaps strictly with `WaitOldExit`.
                let warm_guard = if args.relaunch && args.wait != 0 {
                    let warm_began = rune_core::time::now();
                    let guard = bundle::warm_standby_image_pages(
                        &args.staged,
                        &args.exe,
                        effective_cfg.companion_dll.as_deref(),
                    );
                    timing.warm_us = Some(crate::apply::elapsed_us_since(warm_began));
                    guard
                } else {
                    None
                };
                let exit_began = rune_core::time::now();
                let exited = args.wait == 0 || wait_for_exit(args.wait, wait_ms);
                timing.exit_wait_us = if args.wait == 0 {
                    Some(0)
                } else {
                    Some(crate::apply::elapsed_us_since(exit_began))
                };
                // Cancel remaining prefetch chunks (and join/close any unmapped `<staged>` handles)
                // immediately when the wait ends, before `PublishSwap` or `FailBeforeSwap`.
                if let Some(guard) = warm_guard {
                    guard.finish();
                }
                if exited {
                    timing.mark("helper.old_exited");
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
                // Hold `.install.lock` until exit (child readiness never acquires it).
                if install_lock.is_none() {
                    let lock_began = rune_core::time::now();
                    let res = crate::tx::InstallLock::acquire(&args.root, false);
                    timing.lock_us = Some(crate::apply::elapsed_us_since(lock_began));
                    match res {
                        Ok(lock) => install_lock = Some(lock),
                        Err(e) => {
                            let reason = format!("install lock busy or unavailable: {e}");
                            log.line(&reason);
                            failure_kind = ApplyFailureKind::MechanismBlocked;
                            allow_reopen = false;
                            event = HandoffEvent::PublishFailed {
                                reason,
                                status: PublishFailure::Unchanged,
                            };
                            continue;
                        }
                    }
                }
                let dll = effective_cfg.companion_dll.as_deref();
                let has_dll = dll.is_some();
                let staged_began = rune_core::time::now();
                let before = counting.sha256_calls();
                let staged_res =
                    super::stamp::identify_for_swap_with(&args.staged, &args.exe, dll, &counting);
                timing.identify_staged_us = Some(crate::apply::elapsed_us_since(staged_began));
                timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                let mut expected = match staged_res {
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
                timing.mark("helper.staged_identified");
                log.line("staged build identified");
                let prior_began = rune_core::time::now();
                let before = counting.sha256_calls();
                let mut prior_id =
                    super::stamp::identify_for_swap_with(&args.root, &args.exe, dll, &counting)
                        .ok();
                timing.identify_prior_us = Some(crate::apply::elapsed_us_since(prior_began));
                timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                timing.mark("helper.prior_identified");
                // `Mode::InPlace` moves child entries into the existing pinned `root` (keeping
                // `root`'s directory `FileIdInfo` and updating each moved file's `ChangeTime`),
                // so upgrade stamp-only identities to full SHA-256 right before entering the rare
                // `InPlace` fallback—only while each untouched directory still matches its stamp.
                let place_began = rune_core::time::now();
                let mut staged_verify_failed = false;
                let publish_res = publish_with_retry_for_inner(
                    &args.root,
                    &args.staged,
                    &old_dir,
                    Some(&args.exe),
                    dll,
                    &log,
                    &mut || {
                        let before = counting.sha256_calls();
                        let staged_up =
                            expected.upgrade_to_full(&args.staged, &args.exe, dll, &counting);
                        timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                        match staged_up {
                            Ok(Some(full)) => expected = full,
                            Ok(None) => {}
                            Err(err) => {
                                staged_verify_failed = true;
                                return Err(err);
                            }
                        }
                        // Keep `prior_id` upgrade failure non-blocking so an intact staged install
                        // can still proceed; leaving `prior_id` as an un-upgraded `Stamp` ensures
                        // any subsequent rollback still fails closed to `Unrestored`.
                        let before = counting.sha256_calls();
                        let upgraded_prior = prior_id.as_ref().and_then(|prior| {
                            prior
                                .upgrade_to_full(&args.root, &args.exe, dll, &counting)
                                .ok()
                                .flatten()
                        });
                        timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                        if let Some(full) = upgraded_prior {
                            prior_id = Some(full);
                        }
                        Ok(())
                    },
                );
                match publish_res {
                    Ok(mode) => {
                        timing.tx_mode = Some(tx_mode_label(mode));
                        timing.swapped_via = Some(mode.label());
                        let before = counting.sha256_calls();
                        let matched = expected.matches(&args.root, &args.exe, dll, &counting);
                        timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                        timing.place_us = Some(crate::apply::elapsed_us_since(place_began));
                        if !matched {
                            log.flush_and_disable_buffering();
                            let before = counting.sha256_calls();
                            let rec = recovery::recover_post_publish_mismatch_with(
                                args,
                                &old_dir,
                                dll,
                                prior_id.as_ref(),
                                effective_cfg.store.as_deref(),
                                &counting,
                                &log,
                            );
                            timing.record_dll_hashes(before, counting.sha256_calls(), has_dll);
                            failure_kind = rec.kind;
                            allow_reopen = rec.relaunch_verified;
                            event = HandoffEvent::PublishFailed {
                                reason: rec.reason,
                                status: rec.status,
                            };
                            continue;
                        }
                        timing.mark("helper.swapped");
                        receipt::clear_apply_failure(&args.updates);
                        log.line(&format!("{} is in place ({})", args.version, mode.label()));
                        event = HandoffEvent::Published(SwapToken {
                            old_dir: old_dir.clone(),
                            mode,
                        });
                    }
                    Err((err, status)) => {
                        timing.place_us = Some(crate::apply::elapsed_us_since(place_began));
                        let (diag, kind) = if staged_verify_failed {
                            (
                                format!(
                                    "staged bundle verification failed before in-place swap: {}",
                                    err.io
                                ),
                                ApplyFailureKind::VerificationFailed,
                            )
                        } else {
                            let diag = format_publish_error(
                                err.phase, &err.path, &args.root, &args.exe, dll, &err.io,
                            );
                            let kind = if status == PublishFailure::Unrestored {
                                ApplyFailureKind::RollbackFailed
                            } else {
                                ApplyFailureKind::MechanismBlocked
                            };
                            (diag, kind)
                        };
                        log.line(&format!("couldn't publish {}: {diag}", args.version));
                        failure_kind = kind;
                        event = HandoffEvent::PublishFailed {
                            reason: diag,
                            status,
                        };
                    }
                }
            }
            HandoffEffect::SpawnNew => match prepare_ready_dir(&args.updates) {
                Ok(ready_guard) => match spawn_app(args, Some(&ready_guard.ready_dir), &log) {
                    Ok((child, spawn_us)) => {
                        timing.spawn_us = Some(spawn_us);
                        timing.mark("helper.spawned");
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
                let ready_began = rune_core::time::now();
                let result = match &mut state {
                    HandoffState::WaitingNewReady {
                        child, ready_pipe, ..
                    } => wait_new_ready(child, &ready_pipe.ready_dir, &expected_exe, ready_budget),
                    _ => Err("missing child handle during WaitNewReady".to_owned()),
                };
                timing.ready_wait_us = Some(crate::apply::elapsed_us_since(ready_began));
                match result {
                    Ok(outcome) => {
                        timing.launched_via = Some(outcome.launched_via);
                        timing.ready_source = outcome.source;
                        timing.mark("helper.ready_frame");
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
                log.flush_and_disable_buffering();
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
                let prefer_inplace = matches!(
                    &state,
                    HandoffState::RollingBack { swap, .. } if swap.mode == Mode::InPlace
                );
                log.line(&format!("rolling back {} after: {reason}", args.version));
                log.flush_and_disable_buffering();
                match recovery::rollback_published(
                    &args.root,
                    &old_dir,
                    &args.staged,
                    &args.exe,
                    effective_cfg.companion_dll.as_deref(),
                    prefer_inplace,
                    effective_cfg.store.as_deref(),
                    &log,
                ) {
                    Ok(()) => {
                        timing.mark("helper.rolled_back");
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
                timing.flush_json(false, Some(&reason), counting.sha256_calls());
                break 1;
            }
            HandoffEffect::FinishRollbackFailed {
                swap,
                reason,
                rollback_error,
            } => {
                let _ = swap.mode;
                let msg = format!("{reason}; rollback failed: {rollback_error}");
                record_fail(ApplyFailureKind::RollbackFailed, &msg);
                timing.flush_json(false, Some(&msg), counting.sha256_calls());
                break 1;
            }
            HandoffEffect::FailBeforeSwap {
                reason,
                retire_stage,
                reopen_old,
            } => {
                log.flush_and_disable_buffering();
                if retire_stage {
                    recovery::retire_staged_if_safe(&args.root, &args.staged, &args.exe, &log);
                }
                reopen_and_record_failure(
                    args,
                    digest,
                    failure_kind,
                    &reason,
                    reopen_old && allow_reopen,
                    &log,
                );
                timing.flush_json(false, Some(&reason), counting.sha256_calls());
                break 1;
            }
            HandoffEffect::FinalizeQuitOnly { swap } => {
                log.flush_and_disable_buffering();
                recovery::finalize_cleanup(args, &effective_cfg, &swap.old_dir, digest_provider, &log);
                timing.mark("helper.finalized");
                timing.flush_json(true, None, counting.sha256_calls());
                break 0;
            }
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe,
            } => {
                drop(ready_pipe);
                drop(child);
                timing.flush_json(true, None, counting.sha256_calls());
                recovery::finalize_cleanup(args, &effective_cfg, &swap.old_dir, digest_provider, &log);
                timing.mark("helper.finalized");
                timing.flush_json(true, None, counting.sha256_calls());
                break 0;
            }
            HandoffEffect::Unexpected { reason, .. } => {
                record_fail(ApplyFailureKind::MechanismBlocked, reason);
                timing.flush_json(false, Some(reason), counting.sha256_calls());
                break 1;
            }
        }
    };
    drop(install_lock);
    code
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
    publish_with_retry_for(root, staged, old, None, None, log).map_err(|(e, s)| (e.io, s))
}

/// Retries publish with per-operation KTM TxF latching on `tx_not_supported` and automatic
/// `Mode::InPlace` fallback at `attempt == QUICK_TRIES` when `MoveOldAside` is blocked by a
/// directory-hold Win32 error while `root` remains intact (`PublishFailure::Unchanged`).
pub fn publish_with_retry_for(
    root: &Path,
    staged: &Path,
    old: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    log: &ApplyLog,
) -> Result<Mode, (PublishError, PublishFailure)> {
    publish_with_retry_for_inner(root, staged, old, exe_name, companion_dll, log, &mut || {
        Ok(())
    })
}

pub(crate) fn publish_with_retry_for_inner(
    root: &Path,
    staged: &Path,
    old: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    log: &ApplyLog,
    on_inplace: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<Mode, (PublishError, PublishFailure)> {
    let mut try_txf = true;
    let mut use_inplace = false;
    let mut last: Option<(PublishError, PublishFailure)> = None;

    for attempt in 0..RENAME_TRIES {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some((err, fast_sleep)) = fault_sharing_violation(attempt) {
            if attempt.is_multiple_of(10) {
                log.line(&format!("swap refused at try {}: {err}", attempt + 1));
            }
            last = Some((PublishError::new("move", root, err), PublishFailure::Unchanged));
            if attempt + 1 < RENAME_TRIES {
                if attempt == 0 {
                    log.flush_and_disable_buffering();
                }
                if fast_sleep {
                    std::thread::yield_now();
                } else {
                    let ms = if attempt < QUICK_TRIES { 10 } else { 250 };
                    std::thread::sleep(Duration::from_millis(ms));
                }
            }
            continue;
        }

        if attempt == QUICK_TRIES
            && let Some((ref prev_err, prev_status)) = last
            && prev_status == PublishFailure::Unchanged
            && root.exists()
            && is_dir_hold_error(&prev_err.io)
        {
            if let Err(err) = on_inplace() {
                return Err((
                    PublishError::new("verify", staged, err),
                    PublishFailure::Unchanged,
                ));
            }
            use_inplace = true;
            log.line("whole-dir rename blocked after quick retries; switching to in-place fallback");
        }

        match plain::publish_ext(
            root,
            staged,
            old,
            exe_name,
            companion_dll,
            &mut try_txf,
            use_inplace,
        ) {
            Ok(mode) => {
                if attempt > 0 {
                    log.line(&format!("folders swapped at try {}", attempt + 1));
                }
                return Ok(mode);
            }
            Err((err, status)) => {
                if attempt.is_multiple_of(10) {
                    log.line(&format!("swap refused at try {}: {}", attempt + 1, err.io));
                }
                let stop_inplace = use_inplace
                    && !is_dir_hold_error(&err.io)
                    && err.io.kind() != std::io::ErrorKind::PermissionDenied;
                last = Some((err, status));
                if !root.exists() || !status.root_intact() || stop_inplace {
                    break;
                }
            }
        }
        if attempt + 1 < RENAME_TRIES {
            if attempt == 0 {
                log.flush_and_disable_buffering();
            }
            let ms = if attempt < QUICK_TRIES { 10 } else { 250 };
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
    Err(last.unwrap_or_else(|| {
        (
            PublishError::new("move", root, std::io::Error::other("rename failed")),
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
                rune_win32::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ),
            true,
        )),
        crate::fault::FaultAction::RetryThenSucceed { attempts } if attempt < attempts => Some((
            std::io::Error::from_raw_os_error(
                rune_win32::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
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
