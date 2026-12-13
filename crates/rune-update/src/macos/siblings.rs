//! Pure-BSD `proc_listpids` + `proc_pidpath` stale-GUI sibling sweep and child process reaping
//! helpers for macOS update handoff.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::Duration;

use rune_core::time::now;

use super::ls_fallback::normalize_bundle_path;
use super::spawn::SpawnedChild;

const PROC_ALL_PIDS: u32 = 1;
const SIBLING_EXIT_TIMEOUT: Duration = Duration::from_millis(250);

/// Pure-BSD (< 0.3 ms, zero AppKit XPC) scan for stale sibling GUI processes inside `dest` or
/// `old_bundle`, preserving `excluded_sibling_binaries` and any processes outside those bundles.
pub fn terminate_stale_siblings(
    wait_pid: u32,
    dest: &Path,
    old_bundle: &Path,
    exe_rel: &Path,
    gui_exe_names: &[String],
    excluded_sibling_binaries: &[String],
) -> usize {
    // SAFETY: `proc_listpids` with null buffer returns the required byte capacity.
    let needed = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return 0;
    }
    let mut pids = vec![0 as libc::pid_t; (needed as usize / size_of::<libc::pid_t>()) + 64];
    let buf_bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: `pids` is writable for `buf_bytes` bytes.
    let filled =
        unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), buf_bytes) };
    if filled <= 0 {
        return 0;
    }
    let count = (filled as usize / size_of::<libc::pid_t>()).min(pids.len());
    let self_pid = std::process::id() as libc::pid_t;
    let dest_exe = normalize_bundle_path(&dest.join(exe_rel));
    let old_exe = normalize_bundle_path(&old_bundle.join(exe_rel));
    let dest_macos = normalize_bundle_path(dest).join("Contents/MacOS");
    let old_macos = normalize_bundle_path(old_bundle).join("Contents/MacOS");
    let mut siblings = Vec::new();
    for &pid in &pids[..count] {
        if pid <= 0 || pid == self_pid || (wait_pid != 0 && pid == wait_pid as libc::pid_t) {
            continue;
        }
        if is_swept_gui_pid(
            pid,
            &dest_exe,
            Some(&old_exe),
            &dest_macos,
            Some(&old_macos),
            gui_exe_names,
            excluded_sibling_binaries,
        ) {
            siblings.push(pid);
        }
    }
    if siblings.is_empty() {
        return 0;
    }
    for &pid in &siblings {
        // SAFETY: terminating a stale sibling GUI process owned by this user at the swapped bundle.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let start = now();
    while now().saturating_duration_since(start) < SIBLING_EXIT_TIMEOUT {
        let any_alive = siblings.iter().any(|&pid| {
            // SAFETY: `kill(pid, 0)` only probes process existence.
            unsafe { libc::kill(pid, 0) == 0 }
        });
        if !any_alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    siblings.len()
}

/// Checks via `proc_pidpath(2)` whether `pid` is a GUI executable belonging to `dest` (or
/// `old_bundle`) and NOT listed in `excluded_sibling_binaries`, preventing sidecars from ever
/// receiving `SIGTERM` during Launch Services or BSD sibling sweeps.
pub(super) fn is_swept_gui_pid(
    pid: libc::pid_t,
    dest_exe: &Path,
    old_exe: Option<&Path>,
    dest_macos: &Path,
    old_macos: Option<&Path>,
    gui_exe_names: &[String],
    excluded_sibling_binaries: &[String],
) -> bool {
    let mut path_buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `path_buf` is a valid writable `PROC_PIDPATHINFO_MAXSIZE` byte buffer.
    let len =
        unsafe { libc::proc_pidpath(pid, path_buf.as_mut_ptr().cast(), path_buf.len() as u32) };
    if len <= 0 {
        return false;
    }
    let raw = &path_buf[..(len as usize).min(path_buf.len())];
    let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
    let proc_norm = normalize_bundle_path(Path::new(OsStr::from_bytes(trimmed)));
    let file_name = proc_norm.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if excluded_sibling_binaries.iter().any(|ex| ex == file_name) {
        return false;
    }
    let exact_exe = proc_norm == dest_exe || old_exe.is_some_and(|o| proc_norm == o);
    let named_gui = !gui_exe_names.is_empty()
        && gui_exe_names.iter().any(|g| g == file_name)
        && proc_norm
            .parent()
            .is_some_and(|p| p == dest_macos || old_macos.is_some_and(|o| p == o));
    exact_exe || named_gui
}

pub(super) fn wait_until_gone(pid: libc::pid_t, timeout: Duration) -> bool {
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
        if unsafe { libc::kill(pid, 0) } != 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: final existence probe after timeout.
    let rc = unsafe { libc::kill(pid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn try_reap(pid: libc::pid_t) -> Option<Option<libc::c_int>> {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: non-blocking reap of our direct child `pid`.
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc == pid {
            return Some(Some(status));
        }
        if rc == 0 {
            return None;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ECHILD) => return Some(None),
            _ => {
                // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
                let gone = unsafe { libc::kill(pid, 0) } != 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                return gone.then_some(None);
            }
        }
    }
}

fn wait_until_reaped(pid: libc::pid_t, timeout: Duration) -> bool {
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        if try_reap(pid).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    try_reap(pid).is_some()
}

pub(super) fn reap_or_terminate(child: &mut SpawnedChild, prefix: &str) -> String {
    if child.direct
        && !child.reaped
        && let Some(status_opt) = try_reap(child.pid)
    {
        child.reaped = true;
        if let Some(status) = status_opt {
            if libc::WIFSIGNALED(status) {
                return format!("{prefix} (killed by signal {})", libc::WTERMSIG(status));
            }
            if libc::WIFEXITED(status) {
                return format!("{prefix} (exit code {})", libc::WEXITSTATUS(status));
            }
            return format!("{prefix} (status {status})");
        }
        return prefix.to_owned();
    }
    terminate_with_detail(child, prefix.to_owned())
}

/// Terminates and reaps an unresponsive child (`SIGTERM` -> 150 ms -> `SIGKILL` -> `waitpid` reap)
/// so rollback never races a still-running replacement process.
///
/// Returns `true` (and marks `child.reaped = true`) **only** when exit/reap is confirmed by
/// `waitpid` or `ESRCH`.
#[must_use]
pub fn terminate_and_reap(child: &mut SpawnedChild) -> bool {
    if child.reaped || child.pid <= 0 {
        return true;
    }
    if child.direct && try_reap(child.pid).is_some() {
        child.reaped = true;
        return true;
    }
    // SAFETY: terminating our unresponsive replacement child process.
    unsafe { libc::kill(child.pid, libc::SIGTERM) };
    let confirmed = if child.direct {
        if wait_until_reaped(child.pid, Duration::from_millis(150)) {
            true
        } else {
            // SAFETY: forceful kill after 150 ms grace period.
            unsafe { libc::kill(child.pid, libc::SIGKILL) };
            wait_until_reaped(child.pid, Duration::from_secs(2))
        }
    } else if wait_until_gone(child.pid, Duration::from_millis(150)) {
        true
    } else {
        // SAFETY: forceful kill of unresponsive fallback child.
        unsafe { libc::kill(child.pid, libc::SIGKILL) };
        wait_until_gone(child.pid, Duration::from_secs(2))
    };
    child.reaped = confirmed;
    confirmed
}

pub(super) fn terminate_with_detail(child: &mut SpawnedChild, mut msg: String) -> String {
    if !terminate_and_reap(child) {
        msg.push_str(&format!(
            " (child pid {} did not confirm termination after SIGKILL)",
            child.pid
        ));
    }
    msg
}
