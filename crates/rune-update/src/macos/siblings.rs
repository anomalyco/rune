//! Pure-BSD `proc_listpids` + `proc_pidpath` stale-GUI sibling sweep and child process reaping
//! helpers for macOS update handoff.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::time::Duration;

use rune_core::time::{Instant, now};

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
    wait_pids_kqueue(
        &siblings,
        SIBLING_EXIT_TIMEOUT,
        Duration::from_millis(2),
        &mut pid_not_signallable,
    );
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

struct KqFd(libc::c_int);

impl Drop for KqFd {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an open kqueue descriptor owned exclusively by `KqFd`.
        unsafe { libc::close(self.0) };
    }
}

fn pid_gone(pid: libc::pid_t) -> bool {
    // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn pid_not_signallable(pid: libc::pid_t) -> bool {
    // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
    unsafe { libc::kill(pid, 0) != 0 }
}

fn wait_pids_poll(
    pending: &mut Vec<libc::pid_t>,
    start: Instant,
    timeout: Duration,
    poll_interval: Duration,
    is_done: &mut dyn FnMut(libc::pid_t) -> bool,
) -> bool {
    loop {
        pending.retain(|&pid| !is_done(pid));
        if pending.is_empty() {
            return true;
        }
        let rem = timeout.saturating_sub(now().saturating_duration_since(start));
        if rem.is_zero() {
            return false;
        }
        std::thread::sleep(rem.min(poll_interval));
    }
}

/// Waits up to `timeout` for every PID in `pids` to satisfy `is_done` using a single macOS
/// `kqueue` (`EVFILT_PROC` | `EV_ADD | EV_ONESHOT`, `NOTE_EXIT`), falling back to bounded polling
/// only when `kqueue`/`kevent` fails, a PID rejects registration (e.g. `EPERM`), or `NOTE_EXIT`
/// fires slightly before `is_done` observes completion (such as `waitpid(WNOHANG)`).
fn wait_pids_kqueue(
    pids: &[libc::pid_t],
    timeout: Duration,
    poll_interval: Duration,
    is_done: &mut dyn FnMut(libc::pid_t) -> bool,
) -> bool {
    if pids.is_empty() {
        return true;
    }
    let mut pending: Vec<libc::pid_t> = pids.iter().copied().filter(|&pid| !is_done(pid)).collect();
    pending.sort_unstable();
    pending.dedup();
    if pending.is_empty() {
        return true;
    }
    if timeout.is_zero() {
        return false;
    }
    let start = now();
    if pending.iter().any(|&pid| pid <= 0) {
        return wait_pids_poll(&mut pending, start, timeout, poll_interval, is_done);
    }
    // SAFETY: `kqueue(2)` takes no arguments and returns a new fd or `-1` on error.
    let raw_kq = unsafe { libc::kqueue() };
    if raw_kq < 0 {
        return wait_pids_poll(&mut pending, start, timeout, poll_interval, is_done);
    }
    let kq = KqFd(raw_kq);

    let mut watched = Vec::with_capacity(pending.len());
    let mut fallback = Vec::new();
    let mut idx = 0usize;
    while idx < pending.len() {
        let pid = pending[idx];
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT | libc::EV_RECEIPT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: `libc::kevent` is a plain C struct; zero-initialization is valid.
        let mut receipt: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq.0` is open; `change` and `receipt` point to valid single elements.
        let n = unsafe {
            libc::kevent(
                kq.0,
                &raw const change,
                1,
                &raw mut receipt,
                1,
                std::ptr::null(),
            )
        };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                if now().saturating_duration_since(start) >= timeout {
                    return watched
                        .iter()
                        .chain(&fallback)
                        .chain(&pending[idx..])
                        .all(|&p| is_done(p));
                }
                continue;
            }
            drop(kq);
            watched.extend(fallback);
            watched.extend_from_slice(&pending[idx..]);
            return wait_pids_poll(&mut watched, start, timeout, poll_interval, is_done);
        }
        idx += 1;
        if n == 0 {
            fallback.push(pid);
            continue;
        }
        if (receipt.flags & libc::EV_ERROR) != 0 {
            if receipt.data == 0 {
                watched.push(pid);
            } else if receipt.data == libc::ESRCH as libc::intptr_t {
                if !is_done(pid) {
                    fallback.push(pid);
                }
            } else {
                fallback.push(pid);
            }
        } else if receipt.filter == libc::EVFILT_PROC
            && (receipt.fflags & libc::NOTE_EXIT) != 0
        {
            if !is_done(pid) {
                fallback.push(pid);
            }
        } else {
            watched.push(pid);
        }
    }

    // Post-register check catches exits that raced with filter installation.
    watched.retain(|&pid| !is_done(pid));
    if watched.is_empty() && fallback.is_empty() {
        return true;
    }

    // SAFETY: `libc::kevent` is a plain C struct; zero-initialization is valid.
    let zero_ev: libc::kevent = unsafe { std::mem::zeroed() };
    let mut events = vec![zero_ev; watched.len().clamp(1, 64)];
    loop {
        fallback.retain(|&pid| !is_done(pid));
        if watched.is_empty() && fallback.is_empty() {
            return true;
        }
        let rem = timeout.saturating_sub(now().saturating_duration_since(start));
        if rem.is_zero() {
            return watched.iter().chain(&fallback).all(|&pid| is_done(pid));
        }
        if watched.is_empty() {
            drop(kq);
            return wait_pids_poll(&mut fallback, start, timeout, poll_interval, is_done);
        }
        let wait = if fallback.is_empty() {
            rem
        } else {
            rem.min(poll_interval)
        };
        let ts = libc::timespec {
            tv_sec: wait.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
            tv_nsec: wait.subsec_nanos() as libc::c_long,
        };
        let nev = events.len().min(libc::c_int::MAX as usize) as libc::c_int;
        // SAFETY: `kq.0` is open; `events` holds `nev` writable entries and `ts` is valid.
        let n = unsafe {
            libc::kevent(
                kq.0,
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                nev,
                &raw const ts,
            )
        };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            drop(kq);
            watched.extend(fallback);
            return wait_pids_poll(&mut watched, start, timeout, poll_interval, is_done);
        }
        for ev in &events[..n as usize] {
            if ev.filter != libc::EVFILT_PROC {
                continue;
            }
            let pid = ev.ident as libc::pid_t;
            if let Some(pos) = watched.iter().position(|&p| p == pid) {
                watched.swap_remove(pos);
                if !is_done(pid) {
                    fallback.push(pid);
                }
            }
        }
    }
}

pub(super) fn wait_until_gone(pid: libc::pid_t, timeout: Duration) -> bool {
    wait_pids_kqueue(&[pid], timeout, Duration::from_millis(5), &mut pid_gone)
}

/// Waits up to `timeout` for a direct `child` to exit via `wait_pids_kqueue` (`EVFILT_PROC` /
/// `NOTE_EXIT`), keeping `kqueue` `unsafe` code out of `super::bundle`.
pub(super) fn wait_child_timeout(
    child: &mut Child,
    timeout: Duration,
) -> io::Result<Option<ExitStatus>> {
    if let Some(status) = child.try_wait()? {
        return Ok(Some(status));
    }
    if timeout.is_zero() {
        return Ok(None);
    }
    let pid = libc::pid_t::try_from(child.id()).unwrap_or(-1);
    let mut outcome = None;
    wait_pids_kqueue(&[pid], timeout, Duration::from_millis(2), &mut |_| {
        if outcome.is_some() {
            return true;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                outcome = Some(Ok(status));
                true
            }
            Ok(None) => false,
            Err(err) => {
                outcome = Some(Err(err));
                true
            }
        }
    });
    outcome.transpose()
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
    wait_pids_kqueue(&[pid], timeout, Duration::from_millis(5), &mut |p| {
        try_reap(p).is_some()
    })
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
