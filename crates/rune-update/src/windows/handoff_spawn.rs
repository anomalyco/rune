//! Out-of-process Windows `--apply-update` helper staging, replacement spawn, and readiness wait.
//!
//! Responsibilities:
//! - Hardlink (or copy on cross-device `EXDEV`) `<staged>\<exe_name>` and any companion `.dll`
//!   into `updates/<helper_prefix><pid>.{exe,dll}`, carry `install.json`, and spawn the helper.
//! - Allocate a fresh per-supervisor `updates\ready-<helper_pid>` directory (`remove_on_drop =
//!   true`, never reusing inherited `RUNE_READY_DIR`).
//! - Spawn the swapped app and verify readiness via `$RUNE_READY_DIR` receipt, visible top-level
//!   Win32 window (`v2 -> v1` downgrade parity), or `single_instance` exit-`0` forward to a live
//!   instance under `root`.

use std::ffi::OsString;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rune_core::handoff::{READY_DIR_ENV, without_relaunch_drops};
use rune_core::time::now;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_sys::core::BOOL;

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

pub(super) struct ReadyToken {
    pub(super) ready_dir: PathBuf,
    remove_on_drop: bool,
}

impl Drop for ReadyToken {
    fn drop(&mut self) {
        if self.remove_on_drop {
            std::fs::remove_dir_all(&self.ready_dir).ok();
        }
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

/// Always allocates a fresh per-supervisor `updates\ready-<helper_pid>` directory (`remove_on_drop =
/// true`) rather than inheriting `RUNE_READY_DIR` from the parent environment (`WIN-06`).
pub(super) fn prepare_ready_dir(updates: &Path) -> ReadyToken {
    let dir = updates.join(format!("ready-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).ok();
    ReadyToken {
        ready_dir: dir,
        remove_on_drop: true,
    }
}

pub(super) fn spawn_app(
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
    } else {
        cmd.env_remove(READY_DIR_ENV);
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

pub(super) fn wait_new_ready(
    child: &mut Child,
    ready_dir: &Path,
    root: &Path,
    timeout: Duration,
) -> Result<(), String> {
    let pid = child.id();
    let pid_suffix = format!(".{pid}");
    let began = now();
    loop {
        if has_ready_receipt(ready_dir, &pid_suffix) || has_visible_top_level_window(pid) {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Re-check once after exit in case the receipt landed right before termination.
                if has_ready_receipt(ready_dir, &pid_suffix) {
                    return Ok(());
                }
                // `single_instance` exit-0 forward: a racing primary instance under `root` took
                // ownership of the handoff, so the updated app is live and healthy.
                if status.success() && has_running_instance_under(root) {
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
            if has_ready_receipt(ready_dir, &pid_suffix) || has_visible_top_level_window(pid) {
                return Ok(());
            }
            return Err(format!(
                "replacement did not signal ready within {} ms",
                timeout.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn has_running_instance_under(root: &Path) -> bool {
    #[cfg(feature = "win-install")]
    {
        !crate::win_install::running_under(root).is_empty()
    }
    #[cfg(not(feature = "win-install"))]
    {
        let _ = root;
        false
    }
}

/// Returns `true` if `target_pid` currently owns any visible unowned top-level Win32 window.
///
/// Ensures `v2 -> v1` downgrades (where an older `v1` binary never writes `$RUNE_READY_DIR`) are
/// recognized as healthy once their main window becomes visible.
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
            {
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

fn has_ready_receipt(dir: &Path, pid_suffix: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        !name.starts_with('.') && name.ends_with(pid_suffix) && e.path().is_file()
    })
}
