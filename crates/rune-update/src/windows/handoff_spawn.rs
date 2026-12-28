//! Out-of-process Windows `--apply-update` helper staging, replacement spawn, and readiness wait.
//!
//! Responsibilities:
//! - Hardlink (or copy on cross-device `EXDEV`) `<staged>\<exe_name>` and any companion `.dll`
//!   into `updates/<helper_prefix><pid>.{exe,dll}`, carry `install.json`, and spawn the helper.
//! - Exclusively allocate a fresh per-supervisor `updates\ready-<helper_pid>` directory (failing
//!   closed on creation error and never reusing inherited `RUNE_READY_DIR` or reparse points).
//! - Spawn the swapped app and verify readiness via `$RUNE_READY_DIR` receipt, visible non-console
//!   top-level Win32 window (`v2 -> v1` downgrade parity), or `single_instance` exit-`0` forward
//!   to a live instance of the exact swapped executable `root\<exe>`.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune_core::handoff::{READY_DIR_ENV, without_relaunch_drops};
use rune_core::time::{Instant, now};
use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_FAILED,
    WAIT_OBJECT_0,
};
use rune_win32::Win32::Graphics::Dwm::{DWM_CLOAKED_SHELL, DWMWA_CLOAKED, DwmGetWindowAttribute};
use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use rune_win32::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForMultipleObjects, WaitForSingleObject,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetClassNameW, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
};
use rune_win32::core::BOOL;

use crate::apply::WindowsApplyArgs;

use super::bundle;
use super::receipt::ApplyLog;
use super::supervisor::COMPANION_DLL_ENV;
#[cfg(any(test, feature = "test-hooks"))]
use super::supervisor::TEST_UNINSTALL_KEY_ENV;

/// `FaultSite::Custom` key forcing `hard_link` to fail with cross-device fallback (`fs::copy`).
pub const FAULT_CROSS_DEVICE_EXDEV: &str = "cross_device_exdev";

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
const READY_WAIT_CAP_MS: u32 = 50;
const READY_WAIT_FALLBACK_MS: u32 = 15;
/// Bounded grace window for `write_atomic_with` to rename a pending receipt `.tmp` file before
/// falling back to `visible_window` (prevents a stale `.tmp` from hanging readiness).
const READY_TMP_GRACE: Duration = Duration::from_millis(100);

#[allow(unsafe_code)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstChangeNotificationW(
        path_name: *const u16,
        watch_subtree: BOOL,
        notify_filter: u32,
    ) -> HANDLE;
    fn FindNextChangeNotification(change_handle: HANDLE) -> BOOL;
    fn FindCloseChangeNotification(change_handle: HANDLE) -> BOOL;
}

struct DirChangeGuard(HANDLE);

impl DirChangeGuard {
    #[allow(unsafe_code)]
    fn open(dir: &Path) -> Option<Self> {
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path alive for the call; `Drop` closes it.
        let handle =
            unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME) };
        (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }

    #[allow(unsafe_code)]
    fn arm_next(&mut self) -> bool {
        // SAFETY: `self.0` is an owned live handle from `FindFirstChangeNotificationW`.
        unsafe { FindNextChangeNotification(self.0) != 0 }
    }
}

impl Drop for DirChangeGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned live change-notification handle closed once on drop.
        unsafe {
            let _ = FindCloseChangeNotification(self.0);
        }
    }
}

static READY_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct ReadyDirGuard {
    pub(super) ready_dir: PathBuf,
}

impl Drop for ReadyDirGuard {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.ready_dir).ok();
    }
}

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
    hand_off_staged_with_telemetry(
        root,
        staged_dir,
        updates,
        exe_name,
        companion_dll,
        helper_prefix,
        version,
        sha256,
        relaunch,
        relaunch_args,
        crate::apply::handoff_click_epoch_us(relaunch),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn hand_off_staged_with_telemetry(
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
    click_epoch_us: Option<u64>,
    verify_quick_us: Option<u64>,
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
    crate::apply::set_telemetry_env(&mut cmd, click_epoch_us, verify_quick_us);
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

/// Exclusively allocates a fresh per-supervisor `updates\ready-<helper_pid>[-<seq>]` directory,
/// failing closed on any creation error and never reusing an inherited `RUNE_READY_DIR` or
/// pre-existing reparse point (`WIN-06`).
pub(super) fn prepare_ready_dir(updates: &Path) -> Result<ReadyDirGuard, String> {
    std::fs::create_dir_all(updates)
        .map_err(|e| format!("could not create updates dir {}: {e}", updates.display()))?;
    let meta = std::fs::symlink_metadata(updates)
        .map_err(|e| format!("could not inspect updates dir {}: {e}", updates.display()))?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
        return Err(format!(
            "updates dir {} is not a regular directory",
            updates.display()
        ));
    }

    let pid = std::process::id();
    for attempt in 0..32u32 {
        let dir = if attempt == 0 {
            updates.join(format!("ready-{pid}"))
        } else {
            let seq = READY_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            updates.join(format!("ready-{pid}-{seq}"))
        };
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(ReadyDirGuard { ready_dir: dir }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "could not create readiness dir {}: {e}",
                    dir.display()
                ));
            }
        }
    }
    Err(format!(
        "could not allocate a fresh readiness dir under {}",
        updates.display()
    ))
}

pub(super) struct ReadyOutcome {
    pub(super) launched_via: &'static str,
    pub(super) source: String,
}

fn build_spawn_app_command(
    args: &WindowsApplyArgs,
    ready_dir: Option<&Path>,
) -> (PathBuf, Command) {
    let exe = args.root.join(&args.exe);
    let cwd = if args.cwd.is_dir() {
        &args.cwd
    } else {
        &args.root
    };
    let mut cmd = Command::new(&exe);
    cmd.args(without_relaunch_drops(args.rest.clone()))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS);
    if let Some(dir) = ready_dir {
        cmd.env(READY_DIR_ENV, dir);
    } else {
        cmd.env_remove(READY_DIR_ENV);
    }
    crate::apply::set_telemetry_env(&mut cmd, None, None);
    (exe, cmd)
}

pub(super) fn spawn_app(
    args: &WindowsApplyArgs,
    ready_dir: Option<&Path>,
    log: &ApplyLog,
) -> Result<(Child, u64), String> {
    let (exe, mut cmd) = build_spawn_app_command(args, ready_dir);
    let began = now();
    let child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start {}: {e}", exe.display()))?;
    let elapsed_us = now().saturating_duration_since(began).as_micros();
    log.line(&format!(
        "started {} (pid {}); spawn took {elapsed_us} us",
        exe.display(),
        child.id()
    ));
    Ok((child, u64::try_from(elapsed_us).unwrap_or(u64::MAX)))
}

pub(super) enum ReopenOutcome {
    NotRequested,
    Spawned(Child),
    Failed,
}

pub(super) fn reopen_and_record_failure_outcome(
    args: &WindowsApplyArgs,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    reason: &str,
    reopen: bool,
    log: &ApplyLog,
) -> ReopenOutcome {
    super::receipt::record_apply_failure_classified(
        &args.updates,
        &args.version,
        digest,
        kind,
        reason,
    );
    if !reopen {
        return ReopenOutcome::NotRequested;
    }
    match spawn_app(args, None, log) {
        Ok((child, _)) => ReopenOutcome::Spawned(child),
        Err(err) => {
            log.line(&format!("reopening previous install failed: {err}"));
            let full = format!("{reason}; relaunch failed: {err}");
            super::receipt::record_apply_failure_classified(
                &args.updates,
                &args.version,
                digest,
                kind,
                &full,
            );
            ReopenOutcome::Failed
        }
    }
}

#[cfg(test)]
pub(crate) fn reopen_and_record_failure(
    args: &WindowsApplyArgs,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    reason: &str,
    reopen: bool,
    log: &ApplyLog,
) {
    let _ = reopen_and_record_failure_outcome(args, digest, kind, reason, reopen, log);
}

#[allow(unsafe_code)]
pub(super) fn wait_for_exit(pid: u32, timeout_ms: u32) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitWake {
    DirChanged,
    ChildOrTimeout,
}

#[derive(Debug, PartialEq, Eq)]
enum ReadyDirScan {
    Ready(String),
    PendingTmp,
    Empty,
}

/// Returns the remaining grace duration when `visible_window` should be deferred so an in-flight
/// `write_atomic_with` rename can finish instead of racing `remove_dir_all` on return.
///
/// Legacy `v1` apps never touch `ready_dir` (`!pending_tmp && wake != WaitWake::DirChanged`), so
/// they receive `None` immediately (zero extra delay). Once started, `grace_began` never resets,
/// so a stale or flapping `.tmp` file cannot extend readiness indefinitely.
fn should_defer_visible_window(
    pending_tmp: bool,
    wake: WaitWake,
    now_instant: Instant,
    grace_began: &mut Option<Instant>,
    grace_limit: Duration,
) -> Option<Duration> {
    if !pending_tmp && wake != WaitWake::DirChanged {
        return None;
    }
    let began = *grace_began.get_or_insert(now_instant);
    let remaining = grace_limit.saturating_sub(now_instant.saturating_duration_since(began));
    (!remaining.is_zero()).then_some(remaining)
}

pub(super) fn wait_new_ready(
    child: &mut Child,
    ready_dir: &Path,
    expected_exe: &Path,
    timeout: Duration,
) -> Result<ReadyOutcome, String> {
    wait_new_ready_with(
        child,
        ready_dir,
        expected_exe,
        timeout,
        READY_TMP_GRACE,
        has_visible_top_level_window,
    )
}

fn wait_new_ready_with(
    child: &mut Child,
    ready_dir: &Path,
    expected_exe: &Path,
    timeout: Duration,
    tmp_grace: Duration,
    mut has_visible_window: impl FnMut(u32) -> bool,
) -> Result<ReadyOutcome, String> {
    let pid = child.id();
    let pid_suffix = format!(".{pid}");
    let began = now();
    // Arm the directory watch before the first scan so a receipt written concurrently cannot be
    // missed between `scan_ready_dir` and `WaitForMultipleObjects`.
    let mut dir_watch = DirChangeGuard::open(ready_dir);
    let mut last_wake = WaitWake::ChildOrTimeout;
    let mut tmp_grace_began = None;
    let receipt_ok = |source| ReadyOutcome {
        launched_via: "ready_receipt",
        source,
    };
    let window_ok = || ReadyOutcome {
        launched_via: "visible_window",
        source: "unknown".to_owned(),
    };
    loop {
        let scan = scan_ready_dir(ready_dir, &pid_suffix);
        if let ReadyDirScan::Ready(source) = scan {
            return Ok(receipt_ok(source));
        }
        let pending_tmp = scan == ReadyDirScan::PendingTmp;
        let grace_remaining = if has_visible_window(pid) {
            let Some(rem) = should_defer_visible_window(
                pending_tmp,
                last_wake,
                now(),
                &mut tmp_grace_began,
                tmp_grace,
            ) else {
                return Ok(window_ok());
            };
            Some(rem)
        } else {
            None
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                // Re-check once after exit in case the receipt landed right before termination.
                if let Some(source) = read_ready_receipt_source(ready_dir, &pid_suffix) {
                    return Ok(receipt_ok(source));
                }
                // `single_instance` exit-0 forward: a racing primary instance of the exact swapped
                // executable (`root\<exe>`) took ownership of the handoff.
                if status.success() && has_running_exe(expected_exe) {
                    return Ok(ReadyOutcome {
                        launched_via: "single_instance",
                        source: "unknown".to_owned(),
                    });
                }
                return Err(format!(
                    "replacement exited with {status} before signaling ready"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("checking replacement status: {e}")),
        }
        let remaining = timeout.saturating_sub(now().saturating_duration_since(began));
        if remaining.is_zero() {
            if let Some(source) = read_ready_receipt_source(ready_dir, &pid_suffix) {
                return Ok(receipt_ok(source));
            }
            if has_visible_window(pid) {
                return Ok(window_ok());
            }
            return Err(format!(
                "replacement did not signal ready within {} ms",
                timeout.as_millis()
            ));
        }
        let (wait_budget, cap_ms) = match grace_remaining {
            Some(grace_rem) => (remaining.min(grace_rem), READY_WAIT_FALLBACK_MS),
            None => (
                remaining,
                if dir_watch.is_some() {
                    READY_WAIT_CAP_MS
                } else {
                    READY_WAIT_FALLBACK_MS
                },
            ),
        };
        let wait_ms = u32::try_from(wait_budget.as_millis().min(u128::from(cap_ms)))
            .unwrap_or(cap_ms)
            .max(1);
        last_wake = wait_for_child_or_dir(child.as_raw_handle(), &mut dir_watch, wait_ms);
    }
}

#[allow(unsafe_code)]
fn wait_for_child_or_dir(
    child_handle: HANDLE,
    dir_watch: &mut Option<DirChangeGuard>,
    wait_ms: u32,
) -> WaitWake {
    let (handles, count) = match dir_watch.as_ref() {
        Some(watch) => ([child_handle, watch.0], 2u32),
        None => ([child_handle, core::ptr::null_mut()], 1u32),
    };
    // SAFETY: `child_handle` belongs to the live `Child`, and `watch.0` (when `count == 2`)
    // belongs to the live `DirChangeGuard`.
    let res = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, wait_ms) };
    if count == 2 && res == WAIT_OBJECT_0 + 1 {
        // Re-arm before the caller re-scans `ready_dir` so a rename between scan and the next
        // `WaitForMultipleObjects` cannot be missed.
        if let Some(watch) = dir_watch.as_mut()
            && !watch.arm_next()
        {
            *dir_watch = None;
        }
        return WaitWake::DirChanged;
    }
    if res == WAIT_FAILED {
        std::thread::sleep(Duration::from_millis(u64::from(
            wait_ms.min(READY_WAIT_FALLBACK_MS),
        )));
    }
    WaitWake::ChildOrTimeout
}

fn has_running_exe(expected_exe: &Path) -> bool {
    #[cfg(feature = "win-install")]
    {
        !crate::win_install::running_exe(expected_exe).is_empty()
    }
    #[cfg(not(feature = "win-install"))]
    {
        let _ = expected_exe;
        false
    }
}

fn is_excluded_window_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("ConsoleWindowClass")
        || class.eq_ignore_ascii_case("PseudoConsoleWindow")
}

#[allow(unsafe_code)]
fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `DWMWA_CLOAKED` writes one `u32` into `cloaked`.
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    hr >= 0 && (cloaked & !DWM_CLOAKED_SHELL) != 0
}

/// Returns `true` if `target_pid` currently owns any visible, uncloaked, unowned, non-console
/// top-level Win32 window.
///
/// Ensures `v2 -> v1` downgrades (where an older `v1` binary never writes `$RUNE_READY_DIR`) are
/// recognized as healthy once their main window becomes visible, while excluding console windows.
#[allow(unsafe_code)]
pub(crate) fn has_visible_top_level_window(target_pid: u32) -> bool {
    struct Walk {
        target_pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the stack-local `Walk` alive for the entire synchronous
        // `EnumWindows` traversal.
        unsafe {
            let walk = &mut *(lparam as *mut Walk);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &raw mut pid);
            if pid == walk.target_pid
                && IsWindowVisible(hwnd) != 0
                && GetWindow(hwnd, GW_OWNER).is_null()
                && !is_window_cloaked(hwnd)
            {
                let mut class_buf = [0u16; 128];
                let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
                if len > 0 {
                    let class = String::from_utf16_lossy(&class_buf[..len as usize]);
                    if is_excluded_window_class(&class) {
                        return 1;
                    }
                }
                walk.found = true;
                return 0;
            }
            1
        }
    }
    let mut walk = Walk {
        target_pid,
        found: false,
    };
    // SAFETY: `each` only accesses `walk`, which lives on this stack frame until `EnumWindows` returns.
    unsafe {
        EnumWindows(Some(each), (&raw mut walk) as isize);
    }
    walk.found
}

fn is_pending_receipt_tmp(name: &str, pid_suffix: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    let Some(stem) = name.strip_suffix(".tmp") else {
        return false;
    };
    // Matches `write_atomic_with`'s `<bundle>.<pid>.<writer_pid>.<seq>.tmp` (and
    // `<bundle>.<pid>.tmp`) without matching longer PIDs sharing a prefix (e.g. `.42` vs `.420`).
    stem.ends_with(pid_suffix)
        || stem
            .match_indices(pid_suffix)
            .any(|(idx, _)| stem.as_bytes().get(idx + pid_suffix.len()) == Some(&b'.'))
}

fn scan_ready_dir(dir: &Path, pid_suffix: &str) -> ReadyDirScan {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return ReadyDirScan::Empty;
    };
    let mut pending_tmp = false;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if name.ends_with(pid_suffix) {
            let path = entry.path();
            if path.is_file() {
                let source = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| {
                        let doc = rune_json::parse(text.trim()).ok()?;
                        let src = doc.root().get("source")?.as_str()?;
                        (!src.is_empty()).then(|| src.to_owned())
                    })
                    .unwrap_or_else(|| "unknown".to_owned());
                return ReadyDirScan::Ready(source);
            }
        }
        if !pending_tmp
            && is_pending_receipt_tmp(&name, pid_suffix)
            && entry.file_type().is_ok_and(|ft| ft.is_file())
        {
            pending_tmp = true;
        }
    }
    if pending_tmp {
        ReadyDirScan::PendingTmp
    } else {
        ReadyDirScan::Empty
    }
}

pub(crate) fn read_ready_receipt_source(dir: &Path, pid_suffix: &str) -> Option<String> {
    match scan_ready_dir(dir, pid_suffix) {
        ReadyDirScan::Ready(source) => Some(source),
        ReadyDirScan::PendingTmp | ReadyDirScan::Empty => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_excluded_window_class, prepare_ready_dir};

    #[test]
    fn prepare_ready_dir_fails_closed_when_updates_is_a_file_and_allocates_unique_dirs() {
        let root =
            std::env::temp_dir().join(format!("rune-update-ready-dir-unit-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();

        let blocker = root.join("not-a-dir");
        std::fs::write(&blocker, b"file").unwrap();
        assert!(prepare_ready_dir(&blocker).is_err());

        let updates = root.join("updates");
        let g1 = prepare_ready_dir(&updates).expect("first ready dir");
        let g2 = prepare_ready_dir(&updates).expect("second unique ready dir");
        assert_ne!(g1.ready_dir, g2.ready_dir);
        assert!(g1.ready_dir.is_dir() && g2.ready_dir.is_dir());
        let (p1, p2) = (g1.ready_dir.clone(), g2.ready_dir.clone());
        drop(g1);
        drop(g2);
        assert!(!p1.exists() && !p2.exists());

        assert!(is_excluded_window_class("ConsoleWindowClass"));
        assert!(is_excluded_window_class("consolewindowclass"));
        assert!(is_excluded_window_class("PseudoConsoleWindow"));
        assert!(!is_excluded_window_class("RuneWindow"));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn spawn_app_command_scrubs_telemetry_env_vars() {
        use std::ffi::OsStr;
        use std::path::PathBuf;

        use crate::apply::{CLICK_EPOCH_US_ENV, VERIFY_QUICK_US_ENV, WindowsApplyArgs};

        let args = WindowsApplyArgs {
            root: PathBuf::from("."),
            exe: "app.exe".to_owned(),
            ..WindowsApplyArgs::default()
        };
        let (_exe, cmd) = super::build_spawn_app_command(&args, None);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(CLICK_EPOCH_US_ENV), None)));
        assert!(envs.contains(&(OsStr::new(VERIFY_QUICK_US_ENV), None)));
        assert!(envs.contains(&(OsStr::new(super::READY_DIR_ENV), None)));
        assert_eq!(crate::apply::handoff_click_epoch_us(false), None);
    }

    #[test]
    fn wait_new_ready_wakes_on_receipt_and_releases_watch() {
        use std::os::windows::process::CommandExt as _;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!(
            "rune-update-wait-ready-unit-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        let ready_dir = root.join("ready");
        std::fs::create_dir_all(&ready_dir).unwrap();

        let mut child = Command::new("findstr")
            .arg("^$")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(super::CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn waiting child");
        let pid = child.id();
        let ready_bg = ready_dir.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let receipt =
                rune_core::handoff::ReadyReceipt::new(pid, "com.example.ready", 12, "2.0.0");
            receipt
                .write_in_with_source(Some(ready_bg.as_os_str()), Some("presented"))
                .unwrap()
                .unwrap();
        });

        let began = rune_core::time::now();
        let outcome = super::wait_new_ready(
            &mut child,
            &ready_dir,
            &root.join("missing.exe"),
            Duration::from_secs(5),
        )
        .expect("ready receipt must wake wait_new_ready");
        let elapsed = rune_core::time::now().saturating_duration_since(began);

        writer.join().unwrap();
        child.kill().ok();
        child.wait().ok();

        assert_eq!(outcome.launched_via, "ready_receipt");
        assert_eq!(outcome.source, "presented");
        assert!(elapsed < Duration::from_secs(2), "slow wake: {elapsed:?}");
        // Removing `ready_dir` immediately fails on Windows if `FindCloseChangeNotification` leaked.
        std::fs::remove_dir_all(&ready_dir).expect("watch handle must be closed on return");
        std::fs::remove_dir_all(&root).ok();
    }

    fn spawn_waiting_child() -> std::process::Child {
        use std::os::windows::process::CommandExt as _;
        use std::process::{Command, Stdio};

        Command::new("findstr")
            .arg("^$")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(super::CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn waiting child")
    }

    #[test]
    fn pending_receipt_tmp_matching_scan_and_grace_policy() {
        use std::time::Duration;

        use super::{
            ReadyDirScan, WaitWake, is_pending_receipt_tmp, scan_ready_dir,
            should_defer_visible_window,
        };

        assert!(is_pending_receipt_tmp("com.example.ready.42.42.0.tmp", ".42"));
        assert!(is_pending_receipt_tmp("com.example.ready.42.999.7.tmp", ".42"));
        assert!(is_pending_receipt_tmp("com.example.ready.42.tmp", ".42"));
        assert!(is_pending_receipt_tmp("com.example.420.42.42.0.tmp", ".42"));
        assert!(!is_pending_receipt_tmp("com.example.ready.420.420.0.tmp", ".42"));
        assert!(!is_pending_receipt_tmp("com.example.ready.42", ".42"));
        assert!(!is_pending_receipt_tmp("unrelated.tmp", ".42"));
        assert!(!is_pending_receipt_tmp(".42.tmp", ".42"));

        let t0 = rune_core::time::now();
        let grace = Duration::from_millis(100);
        let mut grace_began = None;
        // Legacy `v1` (no `.tmp`, no directory change) must not defer or arm the grace timer.
        assert_eq!(
            should_defer_visible_window(
                false,
                WaitWake::ChildOrTimeout,
                t0,
                &mut grace_began,
                grace,
            ),
            None
        );
        assert_eq!(grace_began, None);
        assert_eq!(
            should_defer_visible_window(
                true,
                WaitWake::ChildOrTimeout,
                t0,
                &mut grace_began,
                grace,
            ),
            Some(grace)
        );
        assert_eq!(grace_began, Some(t0));
        assert_eq!(
            should_defer_visible_window(
                true,
                WaitWake::ChildOrTimeout,
                t0 + Duration::from_millis(40),
                &mut grace_began,
                grace,
            ),
            Some(Duration::from_millis(60))
        );
        // A `DirChanged` wakeup also defers briefly so a mid-enumeration NTFS rename is re-scanned.
        assert_eq!(
            should_defer_visible_window(
                false,
                WaitWake::DirChanged,
                t0 + Duration::from_millis(50),
                &mut grace_began,
                grace,
            ),
            Some(Duration::from_millis(50))
        );
        // Once expired, neither `.tmp` nor `DirChanged` resets or extends the deadline.
        assert_eq!(
            should_defer_visible_window(
                true,
                WaitWake::DirChanged,
                t0 + Duration::from_millis(100),
                &mut grace_began,
                grace,
            ),
            None
        );
        assert_eq!(
            should_defer_visible_window(
                true,
                WaitWake::DirChanged,
                t0 + Duration::from_millis(150),
                &mut grace_began,
                grace,
            ),
            None
        );

        let dir = std::env::temp_dir().join(format!(
            "rune-update-scan-ready-unit-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(scan_ready_dir(&dir, ".42"), ReadyDirScan::Empty);
        std::fs::write(dir.join(".42.tmp"), b"hidden").unwrap();
        std::fs::write(dir.join("com.example.ready.99.99.0.tmp"), b"other").unwrap();
        assert_eq!(scan_ready_dir(&dir, ".42"), ReadyDirScan::Empty);
        std::fs::write(dir.join("com.example.ready.42.42.0.tmp"), b"partial").unwrap();
        assert_eq!(scan_ready_dir(&dir, ".42"), ReadyDirScan::PendingTmp);
        // A finalized receipt wins over a coexisting leftover `.tmp` in the same scan.
        std::fs::write(dir.join("com.example.ready.42"), br#"{"source":"presented"}"#).unwrap();
        assert_eq!(
            scan_ready_dir(&dir, ".42"),
            ReadyDirScan::Ready("presented".to_owned())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wait_new_ready_defers_visible_window_until_tmp_renames() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!(
            "rune-update-wait-ready-tmp-rename-unit-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        let ready_dir = root.join("ready");
        std::fs::create_dir_all(&ready_dir).unwrap();

        let mut child = spawn_waiting_child();
        let pid = child.id();
        let tmp_path = ready_dir.join(format!("com.example.ready.{pid}.{pid}.0.tmp"));
        let final_path = ready_dir.join(format!("com.example.ready.{pid}"));
        let receipt = rune_core::handoff::ReadyReceipt::new(pid, "com.example.ready", 12, "2.0.0");
        let mut payload = Vec::new();
        receipt
            .write_json_with_source(&mut payload, Some("presented"))
            .unwrap();
        payload.push(b'\n');
        std::fs::write(&tmp_path, payload).unwrap();

        let (notify_tx, notify_rx) = mpsc::channel();
        let mut notify_tx = Some(notify_tx);
        let writer = std::thread::spawn(move || {
            if notify_rx.recv().is_ok() {
                std::thread::sleep(Duration::from_millis(2));
                std::fs::rename(&tmp_path, &final_path).unwrap();
            }
        });

        let mut visible_checks = 0u32;
        let began = rune_core::time::now();
        let outcome = super::wait_new_ready_with(
            &mut child,
            &ready_dir,
            &root.join("missing.exe"),
            Duration::from_secs(5),
            Duration::from_secs(2),
            |_| {
                visible_checks += 1;
                if let Some(tx) = notify_tx.take() {
                    tx.send(()).ok();
                }
                true
            },
        )
        .expect("renamed receipt must resolve wait_new_ready_with");
        let elapsed = rune_core::time::now().saturating_duration_since(began);

        drop(notify_tx);
        writer.join().unwrap();
        child.kill().ok();
        child.wait().ok();

        assert_eq!(outcome.launched_via, "ready_receipt");
        assert_eq!(outcome.source, "presented");
        assert!(visible_checks >= 1);
        assert!(elapsed < Duration::from_secs(2), "slow wake: {elapsed:?}");
        std::fs::remove_dir_all(&ready_dir).expect("watch handle must be closed on return");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn wait_new_ready_v1_immediate_stale_tmp_and_child_exit_mid_tmp() {
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!(
            "rune-update-wait-ready-edge-unit-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        let ready_dir = root.join("ready");
        std::fs::create_dir_all(&ready_dir).unwrap();
        let missing = root.join("missing.exe");

        let mut child = spawn_waiting_child();
        let pid = child.id();

        // Legacy `v1`: no receipt or `.tmp` returns `visible_window` on the first scan with zero
        // deferral wait.
        let mut v1_checks = 0u32;
        let v1_began = rune_core::time::now();
        let v1 = super::wait_new_ready_with(
            &mut child,
            &ready_dir,
            &missing,
            Duration::from_secs(5),
            Duration::from_secs(2),
            |_| {
                v1_checks += 1;
                true
            },
        )
        .expect("legacy v1 visible window must succeed");
        let v1_elapsed = rune_core::time::now().saturating_duration_since(v1_began);
        assert_eq!(v1.launched_via, "visible_window");
        assert_eq!(v1.source, "unknown");
        assert_eq!(v1_checks, 1);
        assert!(
            v1_elapsed < Duration::from_secs(1),
            "v1 delayed: {v1_elapsed:?}"
        );

        // Stale `.tmp` that never renames defers only up to `tmp_grace`, then falls through cleanly
        // to `visible_window` without waiting for the outer timeout.
        let tmp_path = ready_dir.join(format!("com.example.ready.{pid}.{pid}.0.tmp"));
        std::fs::write(&tmp_path, b"partial").unwrap();
        let mut stale_checks = 0u32;
        let stale_began = rune_core::time::now();
        let stale = super::wait_new_ready_with(
            &mut child,
            &ready_dir,
            &missing,
            Duration::from_secs(5),
            Duration::from_millis(30),
            |_| {
                stale_checks += 1;
                true
            },
        )
        .expect("stale tmp must fall back to visible_window after grace");
        let stale_elapsed = rune_core::time::now().saturating_duration_since(stale_began);
        assert_eq!(stale.launched_via, "visible_window");
        assert_eq!(stale.source, "unknown");
        assert!(stale_checks >= 2, "expected grace deferral before fallback");
        assert!(
            stale_elapsed < Duration::from_secs(2),
            "stale tmp waited past grace: {stale_elapsed:?}"
        );

        // Child exiting while a `.tmp` is pending must surface the exit error immediately instead
        // of waiting out the grace window.
        child.kill().ok();
        child.wait().ok();
        let exit_began = rune_core::time::now();
        let exit_res = super::wait_new_ready_with(
            &mut child,
            &ready_dir,
            &missing,
            Duration::from_secs(10),
            Duration::from_secs(5),
            |_| true,
        );
        let exit_elapsed = rune_core::time::now().saturating_duration_since(exit_began);
        let err = exit_res
            .err()
            .expect("child exit mid-tmp must return an error");
        assert!(err.contains("exited"), "unexpected error: {err}");
        assert!(
            exit_elapsed < Duration::from_secs(2),
            "child exit waited for grace: {exit_elapsed:?}"
        );

        std::fs::remove_dir_all(&ready_dir).expect("watch handle must be closed on return");
        std::fs::remove_dir_all(&root).ok();
    }
}
