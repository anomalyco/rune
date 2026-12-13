//! Out-of-process Windows `--apply-update` supervisor driving the pure
//! [`crate::handoff::windows::step`] state machine.
//!
//! Responsibilities:
//! - Parse frozen `v1`-compatible `--apply-update` CLI arguments (`0` extra CLI flags before `--`).
//! - Wait on the exiting parent PID via `WaitForSingleObject`.
//! - Publish the staged bundle via KTM TxF (or `Mode::Plain` fallback) with 128-try
//!   `ERROR_SHARING_VIOLATION` backoff (`50 × 10 ms + 77 × 250 ms`, 127 sleeps).
//! - Confirm the published bundle's identity at `root` and refresh `HKCU` `DisplayVersion`.
//! - Relaunch the replacement executable (when `--relaunch`), optionally verifying `$RUNE_READY_DIR`
//!   readiness and rolling back on early failure, then retire `.old-<pid>` and sweep leftovers.

use std::ffi::OsString;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use rune_core::handoff::{READY_DIR_ENV, without_relaunch_drops};
use rune_core::time::{UNIX_EPOCH, now, system_now};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

use crate::apply::{WindowsApplyArgs, parse_windows_apply_argv};
use crate::handoff::windows::{HandoffEffect, HandoffEvent, HandoffState, PublishFailure, step};
use crate::store::UpdateStore;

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

const DETACHED_PROCESS: u32 = 0x0000_0008;
/// Default wait budget for the exiting parent process (120 seconds).
pub const EXIT_WAIT_MS: u32 = 120_000;
/// Total directory publish retry attempts across transient sharing/scanner holds.
pub const RENAME_TRIES: u32 = 128;
/// Number of initial fast 10 ms retries before switching to 250 ms backoff.
pub const QUICK_TRIES: u32 = 50;

/// Optional host configuration passed into [`run_apply_args`].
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
    /// Optional persistent store for receipt/sweep coordination.
    pub store: Option<Arc<dyn UpdateStore>>,
    /// Override exit-wait budget in milliseconds (`None` uses [`EXIT_WAIT_MS`] or `FaultPlan`).
    pub exit_wait_ms: Option<u32>,
}

struct SwapToken {
    old_dir: PathBuf,
    mode: Mode,
}

struct ReadyToken {
    ready_dir: PathBuf,
    remove_on_drop: bool,
}

impl Drop for ReadyToken {
    fn drop(&mut self) {
        if self.remove_on_drop {
            std::fs::remove_dir_all(&self.ready_dir).ok();
        }
    }
}

/// Entrypoint invoked early in `main` via [`crate::apply::run_if_asked`].
pub fn run_if_asked(_data_dir: impl FnOnce() -> Option<PathBuf>) {
    let args_os: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args_os.first().and_then(|a| a.to_str()) != Some("--apply-update") {
        return;
    }
    let Some(args) = parse_windows_apply_argv(&args_os) else {
        std::process::exit(2);
    };
    let companion_dll = std::env::var_os(COMPANION_DLL_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty());
    #[cfg_attr(
        not(all(feature = "win-install", any(test, feature = "test-hooks"))),
        allow(unused_mut)
    )]
    let mut cfg = SupervisorConfig {
        companion_dll,
        ..SupervisorConfig::default()
    };
    #[cfg(all(feature = "win-install", any(test, feature = "test-hooks")))]
    {
        cfg.registry_base = std::env::var_os(TEST_UNINSTALL_KEY_ENV)
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty());
    }
    std::process::exit(run_apply_args(&args, &cfg));
}

/// Runs the Windows `--apply-update` supervisor state machine to completion and returns its exit code.
pub fn run_apply_args(args: &WindowsApplyArgs, cfg: &SupervisorConfig) -> i32 {
    let log = ApplyLog::new(&args.updates);
    log.line(&format!(
        "installing {} from {} into {} (process age {} us)",
        args.version,
        args.staged.display(),
        args.root.display(),
        process_age_us()
    ));

    let old_dir = beside(&args.root, &format!("old-{}", std::process::id()));
    let mut state: HandoffState<SwapToken, Child, ReadyToken> = HandoffState::Init;
    let mut event = HandoffEvent::Start {
        relaunch: args.relaunch,
    };

    loop {
        match step(&mut state, event) {
            HandoffEffect::WaitOldExit { .. } => {
                let wait_ms = resolve_exit_wait_ms(cfg);
                if args.wait == 0 || wait_for_exit(args.wait, wait_ms) {
                    log.line(&format!("process {} exited", args.wait));
                    event = HandoffEvent::OldPidExited;
                } else {
                    log.line(&format!(
                        "process {} did not exit; nothing changed",
                        args.wait
                    ));
                    event = HandoffEvent::OldPidTimeout;
                }
            }
            HandoffEffect::PublishSwap => {
                let expected =
                    match bundle::identify(&args.staged, &args.exe, cfg.companion_dll.as_deref()) {
                        Ok(id) => id,
                        Err(e) => {
                            let reason = format!("staged bundle is unavailable: {e}");
                            log.line(&reason);
                            event = HandoffEvent::PublishFailed {
                                reason,
                                status: PublishFailure::Unchanged,
                            };
                            continue;
                        }
                    };
                log.line("staged build identified");
                match publish_with_retry(&args.root, &args.staged, &old_dir, &log) {
                    Ok(mode) => {
                        if !bundle::matches_id(
                            &args.root,
                            &args.exe,
                            cfg.companion_dll.as_deref(),
                            &expected,
                        ) {
                            let reason =
                                "staged bundle could not be confirmed at install path".to_owned();
                            log.line(&reason);
                            event = HandoffEvent::PublishFailed {
                                reason,
                                status: PublishFailure::Unrestored,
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
                        event = HandoffEvent::PublishFailed { reason, status };
                    }
                }
            }
            HandoffEffect::SpawnNew => {
                let (ready_dir, remove_on_drop) = prepare_ready_dir(&args.updates);
                match spawn_app(args, Some(&ready_dir), &log) {
                    Ok(child) => {
                        event = HandoffEvent::Spawned {
                            child,
                            ready_pipe: ReadyToken {
                                ready_dir,
                                remove_on_drop,
                            },
                        };
                    }
                    Err(reason) => {
                        if remove_on_drop {
                            std::fs::remove_dir_all(&ready_dir).ok();
                        }
                        log.line(&reason);
                        event = HandoffEvent::SpawnFailed(reason);
                    }
                }
            }
            HandoffEffect::WaitNewReady { timeout } => {
                let ready_budget = resolve_first_frame_timeout(timeout);
                let result = match &mut state {
                    HandoffState::WaitingNewReady {
                        child, ready_pipe, ..
                    } => wait_new_ready(child, &ready_pipe.ready_dir, ready_budget),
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
                match rollback_published(&args.root, &old_dir, &args.staged, &log) {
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
                receipt::record_apply_failure(&args.updates, &args.version, &reason);
                if args.relaunch {
                    spawn_app(args, None, &log).ok();
                }
                return 1;
            }
            HandoffEffect::FinishRollbackFailed {
                swap,
                reason,
                rollback_error,
            } => {
                let _ = swap.mode;
                let msg = format!("{reason}; rollback failed: {rollback_error}");
                receipt::record_apply_failure(&args.updates, &args.version, &msg);
                return 1;
            }
            HandoffEffect::FailBeforeSwap {
                reason,
                retire_stage,
                reopen_old,
            } => {
                receipt::record_apply_failure(&args.updates, &args.version, &reason);
                if retire_stage {
                    retire_staged_if_safe(&args.root, &args.staged, &args.exe, &log);
                }
                if reopen_old {
                    spawn_app(args, None, &log).ok();
                }
                return 1;
            }
            HandoffEffect::FinalizeQuitOnly { swap } => {
                finalize_cleanup(args, cfg, &swap.old_dir, &log);
                return 0;
            }
            HandoffEffect::FinalizeRelaunch {
                swap,
                child,
                ready_pipe,
            } => {
                drop(ready_pipe);
                drop(child);
                finalize_cleanup(args, cfg, &swap.old_dir, &log);
                return 0;
            }
            HandoffEffect::Unexpected { reason, .. } => {
                receipt::record_apply_failure(&args.updates, &args.version, reason);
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

fn prepare_ready_dir(updates: &Path) -> (PathBuf, bool) {
    if let Some(dir) = std::env::var_os(READY_DIR_ENV).filter(|v| !v.is_empty()) {
        return (PathBuf::from(dir), false);
    }
    let dir = updates.join(format!("ready-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).ok();
    (dir, true)
}

fn spawn_app(
    args: &WindowsApplyArgs,
    ready_dir: Option<&Path>,
    log: &ApplyLog,
) -> Result<Child, String> {
    let exe = args.root.join(&args.exe);
    let cwd = if args.cwd.is_dir() {
        &args.cwd
    } else {
        &args.root
    };
    let began = now();
    let mut cmd = Command::new(&exe);
    cmd.args(without_relaunch_drops(args.rest.clone()))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS);
    if let Some(dir) = ready_dir {
        cmd.env(READY_DIR_ENV, dir);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start {}: {e}", exe.display()))?;
    let elapsed_us = now().saturating_duration_since(began).as_micros();
    log.line(&format!(
        "started {} (pid {}); spawn took {elapsed_us} us",
        exe.display(),
        child.id()
    ));
    Ok(child)
}

fn wait_new_ready(child: &mut Child, ready_dir: &Path, timeout: Duration) -> Result<(), String> {
    let pid_suffix = format!(".{}", child.id());
    let began = now();
    loop {
        if has_ready_receipt(ready_dir, &pid_suffix) {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Re-check once after exit in case the receipt landed right before termination.
                if has_ready_receipt(ready_dir, &pid_suffix) {
                    return Ok(());
                }
                return Err(format!(
                    "replacement exited with {status} before signaling ready"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("checking replacement status: {e}")),
        }
        if now().saturating_duration_since(began) >= timeout {
            return Err(format!(
                "replacement did not signal ready within {} ms",
                timeout.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn has_ready_receipt(dir: &Path, pid_suffix: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        !name.starts_with('.') && name.ends_with(pid_suffix) && e.path().is_file()
    })
}

fn rollback_published(
    root: &Path,
    old_dir: &Path,
    staged: &Path,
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
                    if !staged.exists() {
                        std::fs::rename(&discard, staged).ok();
                    } else {
                        plain::retire_retrying(&discard, None).ok();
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

fn resolve_first_frame_timeout(default: Duration) -> Duration {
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

/// `FaultSite::Custom` key forcing `hard_link` to fail with cross-device fallback (`fs::copy`).
pub const FAULT_CROSS_DEVICE_EXDEV: &str = "cross_device_exdev";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Hardlinks (or copies on cross-device `EXDEV`) `<staged>\<exe_name>` (and `<staged>\<companion_dll>`
/// when present) into `updates/<helper_prefix><pid>.{exe,dll}`, carries `install.json`, and spawns
/// the helper with exact frozen `v1` `--apply-update` CLI arguments.
#[allow(clippy::too_many_arguments)]
pub fn hand_off_staged(
    root: &Path,
    staged_dir: &Path,
    updates: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    helper_prefix: &str,
    version: &str,
    sha256: &str,
    relaunch: bool,
    relaunch_args: &[OsString],
) -> Result<Child, String> {
    rune_core::marks::mark("update.handoff.start");
    if rune_core::handoff::is_inside_install_dir(updates, root) {
        return Err(format!(
            "updates dir {} must be outside install root {}",
            updates.display(),
            root.display()
        ));
    }
    std::fs::create_dir_all(updates).map_err(|e| format!("could not create update dir: {e}"))?;

    let receipt_src = root.join("install.json");
    match std::fs::copy(&receipt_src, staged_dir.join("install.json")) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && receipt_src.is_dir() => {}
        Err(e) => return Err(format!("could not carry install.json: {e}")),
    }

    let pid = std::process::id();
    let helper = updates.join(format!("{helper_prefix}{pid}.exe"));
    let helper_dll = helper.with_extension("dll");
    bundle::remove_file_safe(&helper).map_err(|e| format!("could not clear helper exe: {e}"))?;
    bundle::remove_file_safe(&helper_dll)
        .map_err(|e| format!("could not clear helper dll: {e}"))?;

    link_or_copy(&staged_dir.join(exe_name), &helper)
        .map_err(|e| format!("could not prepare helper exe: {e}"))?;
    if let Some(dll_name) = companion_dll {
        let staged_dll = staged_dir.join(dll_name);
        if staged_dll.is_file() {
            link_or_copy(&staged_dll, &helper_dll)
                .map_err(|e| format!("could not prepare helper dll: {e}"))?;
        }
    }
    rune_core::marks::mark("update.handoff.linked");

    let apply_args = WindowsApplyArgs {
        wait: pid,
        root: root.to_path_buf(),
        staged: staged_dir.to_path_buf(),
        exe: exe_name.to_owned(),
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        updates: updates.to_path_buf(),
        cwd: std::env::current_dir().unwrap_or_else(|_| root.to_path_buf()),
        relaunch,
        rest: relaunch_args.to_vec(),
    };
    let argv = crate::apply::build_windows_apply_argv(&apply_args);
    let mut cmd = Command::new(&helper);
    cmd.args(&argv)
        .current_dir(updates)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dll_name) = companion_dll {
        cmd.env(COMPANION_DLL_ENV, dll_name);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        if let Some(key) = std::env::var_os(TEST_UNINSTALL_KEY_ENV).filter(|v| !v.is_empty()) {
            cmd.env(TEST_UNINSTALL_KEY_ENV, key);
        }
        if let Some(plan) = crate::fault::current_plan() {
            let plan_path = updates.join(format!("fault-plan-{pid}.json"));
            plan.propagate_to_command(&mut cmd, &plan_path).ok();
        }
    }

    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
    let child = cmd
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| cmd.creation_flags(flags).spawn())
        .map_err(|e| format!("could not start update helper: {e}"))?;
    rune_core::marks::mark("update.handoff.spawned");
    Ok(child)
}

fn link_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    let force_exdev = crate::fault::check_site(&crate::fault::FaultSite::Custom(
        FAULT_CROSS_DEVICE_EXDEV.to_owned(),
    ))
    .is_some();
    #[cfg(not(any(test, feature = "test-hooks")))]
    let force_exdev = false;

    if !force_exdev && std::fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dst).map(|_| ())
}
