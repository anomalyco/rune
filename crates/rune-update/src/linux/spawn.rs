//! Process, pipe, `pidfd_open`, dual-prefix `RUNE_UPDATE_*` + legacy env emission, and
//! positive-identity GUI sibling-sweep primitives for the Linux `--apply-update` supervisor.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::apply::{LinuxApplyArgs, build_linux_apply_argv};

use super::LinuxUpdateConfig;
use super::appimage::{self, PidfdOpen, pidfd_open, wait_child_timeout, wait_pgid_gone};
use super::env;
use super::receipt::StagedMeta;

/// Fixed inherited child fds set up by `pre_exec` (`dup2` clears `FD_CLOEXEC`).
pub(super) const READY_CHILD_FD: libc::c_int = 3;
pub(super) const WAIT_CHILD_FD: libc::c_int = 4;
pub(super) const CTRL_CHILD_FD: libc::c_int = 3;

const DEFAULT_PARENT_CTRL_TIMEOUT: Duration = Duration::from_secs(45);
const DEFAULT_SUPERVISOR_ROLLBACK_WAIT: Duration = Duration::from_secs(5);
const MAX_STDERR_BYTES: usize = 4096;
const REAP_GRACE: Duration = Duration::from_millis(200);

pub(super) fn create_pipe_cloexec(nonblock_read: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe2(2)`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` succeeded and returned two newly owned descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe2` succeeded and returned two newly owned descriptors.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    if nonblock_read {
        // SAFETY: `read_fd` is an open pipe descriptor owned by this function.
        unsafe {
            let flags = libc::fcntl(read_fd.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
    }
    Ok((read_fd, write_fd))
}

fn relocate_fd_above(fd: OwnedFd, min_fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() >= min_fd {
        return Ok(fd);
    }
    // SAFETY: duplicates `fd` onto a descriptor `>= min_fd` with `FD_CLOEXEC`.
    let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min_fd) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duped` is a newly created descriptor returned by `F_DUPFD_CLOEXEC`.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

/// Owned handle to the spawned replacement child and its readiness/stderr read ends.
/// `wait_w` is NOT stored here — it lives exclusively in pre-`'G'` states of
/// [`crate::handoff::linux::HandoffState`] so illegal post-`'G'` wake attempts cannot happen.
pub(super) struct SpawnedChild {
    pub(super) child: Child,
    pub(super) pidfd: Option<OwnedFd>,
    pub(super) ready_r: OwnedFd,
    pub(super) stderr_r: Option<OwnedFd>,
}

fn emit_handoff_env(cmd: &mut Command, prefix: &str, old_pid: u32) {
    let p = prefix.trim_end_matches('_');
    if p.is_empty() {
        return;
    }
    cmd.env(format!("{p}_READY_FD"), READY_CHILD_FD.to_string())
        .env(format!("{p}_WAIT_FD"), WAIT_CHILD_FD.to_string())
        .env(format!("{p}_WARMED"), "1")
        .env(format!("{p}_STDERR_PIPE"), "1");
    if old_pid != 0 {
        cmd.env(format!("{p}_PREV_PID"), old_pid.to_string());
    }
}

/// Spawns `dest` directly (zero `/bin/sh`) dual-emitting canonical `RUNE_UPDATE_*` AND any
/// configured `legacy_env_prefix` (`OPENCODE_UPDATE_*`) variables, with scrubbed env and a
/// checked `setsid()` session. Returns `(SpawnedChild, wait_w)`.
pub(super) fn spawn_child_overlapped(
    dest: &Path,
    args: &[OsString],
    old_pid: u32,
    cwd: &Path,
    old_appdir: Option<&Path>,
    extract_and_run: bool,
    exec_tmpdir_parent: &Path,
    legacy_env_prefix: Option<&str>,
) -> Result<(SpawnedChild, OwnedFd), String> {
    let (ready_r, ready_w) =
        create_pipe_cloexec(true).map_err(|e| format!("ready pipe failed: {e}"))?;
    let (wait_r, wait_w) =
        create_pipe_cloexec(false).map_err(|e| format!("wait pipe failed: {e}"))?;
    let (stderr_r, stderr_w) =
        create_pipe_cloexec(true).map_err(|e| format!("stderr pipe failed: {e}"))?;

    let ready_w = relocate_fd_above(ready_w, 6).map_err(|e| format!("dup ready_w: {e}"))?;
    let wait_r = relocate_fd_above(wait_r, 7).map_err(|e| format!("dup wait_r: {e}"))?;
    let ready_w_raw = ready_w.as_raw_fd();
    let wait_r_raw = wait_r.as_raw_fd();

    let mut cmd = Command::new(dest);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_w));
    env::apply_scrubbed_env(&mut cmd, old_appdir, legacy_env_prefix);

    // R-01: always emit canonical `RUNE_UPDATE_*`, and dual-emit `legacy_env_prefix` when set.
    emit_handoff_env(&mut cmd, rune_core::handoff::CANONICAL_ENV_PREFIX, old_pid);
    if let Some(legacy) = legacy_env_prefix
        && legacy.trim_end_matches('_') != rune_core::handoff::CANONICAL_ENV_PREFIX
    {
        emit_handoff_env(&mut cmd, legacy, old_pid);
    }
    if old_pid != 0 {
        cmd.env("RUNE_RELAUNCH_AFTER", old_pid.to_string());
    }
    if extract_and_run {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        if let Some(tmp) = env::pick_exec_tmpdir(exec_tmpdir_parent) {
            cmd.env("TMPDIR", tmp);
        }
    }

    // SAFETY: closure invokes only async-signal-safe POSIX calls (`setsid`, `dup2`, `sigprocmask`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(ready_w_raw, READY_CHILD_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(wait_r_raw, WAIT_CHILD_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            let _ = libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("could not spawn replacement {}: {e}", dest.display()))?;
    drop(ready_w);
    drop(wait_r);

    let pidfd = match pidfd_open(child.id()) {
        PidfdOpen::Opened(fd) => Some(fd),
        _ => None,
    };
    Ok((
        SpawnedChild {
            child,
            pidfd,
            ready_r,
            stderr_r: Some(stderr_r),
        },
        wait_w,
    ))
}

/// Spawns restored `dest` after a post-`'G'` / pre-`'R'` rollback (normal detached launch).
pub(super) fn spawn_restored_detached(
    dest: &Path,
    args: &[OsString],
    cwd: &Path,
    old_appdir: Option<&Path>,
    extract_and_run: bool,
    exec_tmpdir_parent: &Path,
    legacy_env_prefix: Option<&str>,
) -> Result<u32, String> {
    let mut cmd = Command::new(dest);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir, legacy_env_prefix);
    if extract_and_run {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        if let Some(tmp) = env::pick_exec_tmpdir(exec_tmpdir_parent) {
            cmd.env("TMPDIR", tmp);
        }
    }
    cmd.spawn()
        .map(|c| c.id())
        .map_err(|e| format!("could not relaunch restored build: {e}"))
}

/// Drains `fd` non-blockingly into `out` up to `cap` bytes, strictly checking `deadline`
/// and capping reads per pass so a noisy child can never starve timeout or cancel checks.
fn drain_nonblocking(fd: RawFd, out: &mut Vec<u8>, cap: usize, deadline: Instant) -> bool {
    let mut buf = [0u8; 512];
    let mut pass_reads: usize = 0;
    loop {
        if now() >= deadline || pass_reads >= 32 {
            return false;
        }
        pass_reads += 1;
        // SAFETY: `fd` is an open non-blocking pipe read end.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            let take = (n as usize).min(cap.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            continue;
        }
        if n == 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

/// Waits for `target_byte` (`b'M'` or `b'R'`) on `child.ready_r`, capturing pre-`'M'` stderr into
/// `stderr_buf`, detecting immediate exit via `pidfd` / `try_wait`, and (when `ctrl_fd` is
/// provided) aborting immediately if the parent closes `ctrl_r` (`POLLERR | POLLHUP`).
pub(super) fn wait_for_ready_byte(
    child: &mut SpawnedChild,
    target_byte: u8,
    timeout: Duration,
    ctrl_fd: Option<RawFd>,
    stderr_buf: &mut Vec<u8>,
) -> Result<(), String> {
    let deadline = now() + timeout;
    let label = if target_byte == b'M' {
        "main entry ('M')"
    } else {
        "first frame ('R')"
    };
    let mut ready_buf = [0u8; 32];

    loop {
        if let Some(ref sfd) = child.stderr_r
            && drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES, deadline)
        {
            child.stderr_r = None;
        }
        let mut ready_reads: usize = 0;
        loop {
            if now() >= deadline || ready_reads >= 32 {
                break;
            }
            ready_reads += 1;
            // SAFETY: `ready_r` is an open non-blocking pipe read end.
            let n = unsafe {
                libc::read(
                    child.ready_r.as_raw_fd(),
                    ready_buf.as_mut_ptr().cast(),
                    ready_buf.len(),
                )
            };
            if n > 0 {
                if ready_buf[..n as usize].contains(&target_byte) {
                    return Ok(());
                }
                continue;
            }
            if n == 0 {
                if let Some(ref sfd) = child.stderr_r {
                    drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES, deadline);
                }
                let detail = appimage::reap_or_kill_child(
                    &mut child.child,
                    &format!("readiness pipe closed before {label}"),
                );
                return Err(format_with_stderr(detail, stderr_buf));
            }
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => break,
                _ => {
                    let err = io::Error::last_os_error();
                    let detail = appimage::reap_or_kill_child(
                        &mut child.child,
                        &format!("readiness pipe error before {label}: {err}"),
                    );
                    return Err(format_with_stderr(detail, stderr_buf));
                }
            }
        }

        if let Ok(Some(status)) = child.child.try_wait() {
            if let Some(ref sfd) = child.stderr_r {
                drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES, deadline);
            }
            return Err(format_with_stderr(
                format!("replacement exited before {label} ({status})"),
                stderr_buf,
            ));
        }

        let rem = deadline.saturating_duration_since(now());
        if rem.is_zero() {
            let detail = appimage::reap_or_kill_child(
                &mut child.child,
                &format!(
                    "timed out after {}ms waiting for {label}",
                    timeout.as_millis()
                ),
            );
            if let Some(ref sfd) = child.stderr_r {
                drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES, deadline);
            }
            return Err(format_with_stderr(detail, stderr_buf));
        }

        let mut pfds = [
            libc::pollfd {
                fd: child.ready_r.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: child.pidfd.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: child.stderr_r.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: ctrl_fd.filter(|&f| f >= 3).unwrap_or(-1),
                events: 0,
                revents: 0,
            },
        ];
        let max_wait = if child.pidfd.is_some() {
            rem.as_millis()
        } else {
            rem.as_millis().min(5)
        };
        let ms = max_wait.min(i32::MAX as u128).max(1) as libc::c_int;
        // SAFETY: `pfds` is a valid 4-element pollfd array.
        let n = unsafe { libc::poll(pfds.as_mut_ptr(), 4, ms) };
        if n > 0 && (pfds[3].revents & (libc::POLLERR | libc::POLLHUP)) != 0 {
            let detail = appimage::reap_or_kill_child(
                &mut child.child,
                &format!("parent closed control pipe before {label}"),
            );
            return Err(format_with_stderr(detail, stderr_buf));
        }
    }
}

fn format_with_stderr(prefix: String, stderr_buf: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr_buf);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        prefix
    } else {
        format!("{prefix}: {trimmed}")
    }
}

/// Consumes `wait_w`, writing the single-byte `'G'` wake token to the parked child.
pub(super) fn send_go(wait_w: OwnedFd) -> Result<(), String> {
    let byte = *b"G";
    loop {
        // SAFETY: `wait_w` is our owned pipe write descriptor and `byte` is a 1-byte buffer.
        let n = unsafe { libc::write(wait_w.as_raw_fd(), byte.as_ptr().cast(), 1) };
        if n == 1 {
            return Ok(());
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(format!(
            "failed to send 'G' wake token to replacement: {}",
            io::Error::last_os_error()
        ));
    }
}

/// Drops `wait_w` without sending `'G'` (causing a parked child to call `_exit(0)` cleanly),
/// then reaps or terminates its entire process group.
pub(super) fn abort_parked_child(child: &mut SpawnedChild, wait_w: OwnedFd) {
    drop(wait_w);
    let pgid = child.child.id() as libc::pid_t;
    let deadline = now() + REAP_GRACE;
    if matches!(wait_child_timeout(&mut child.child, REAP_GRACE), Ok(Some(_)))
        && wait_pgid_gone(pgid, deadline)
    {
        return;
    }
    let _ = appimage::reap_or_kill_child(&mut child.child, "aborted parked child");
}

/// Writes `'M'` to the parent control pipe; returns `Err` if the parent already closed the pipe.
pub(super) fn write_ctrl_main(ctrl_fd: RawFd) -> Result<(), String> {
    if ctrl_fd < 3 {
        return Err("missing parent control pipe fd".into());
    }
    let b = *b"M";
    loop {
        // SAFETY: `ctrl_fd` is the parent control pipe write end passed via `--ctrl-fd`.
        let n = unsafe { libc::write(ctrl_fd, b.as_ptr().cast(), 1) };
        if n == 1 {
            return Ok(());
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(format!(
            "parent control pipe closed before 'M' handover: {}",
            io::Error::last_os_error()
        ));
    }
}

pub(super) fn write_ctrl_error(ctrl_fd: RawFd, msg: &str) {
    if ctrl_fd < 3 {
        return;
    }
    let mut payload = Vec::with_capacity(1 + msg.len().min(3800));
    payload.push(b'E');
    payload.extend_from_slice(&msg.as_bytes()[..msg.len().min(3800)]);
    let mut written = 0;
    while written < payload.len() {
        // SAFETY: `ctrl_fd` is the parent control pipe write end passed via `--ctrl-fd`.
        let n = unsafe {
            libc::write(
                ctrl_fd,
                payload[written..].as_ptr().cast(),
                payload.len() - written,
            )
        };
        if n > 0 {
            written += n as usize;
        } else if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        } else {
            break;
        }
    }
}

fn parent_ctrl_timeout() -> Duration {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        let scaled = plan.timeouts.main_timeout_ms.saturating_mul(3).max(500);
        return Duration::from_millis(scaled);
    }
    DEFAULT_PARENT_CTRL_TIMEOUT
}

/// Spawns `/proc/self/exe --apply-update ...` detached and waits on the control pipe for `'M'` or
/// `'E'` when `relaunch` is true.
pub fn spawn_supervisor(
    dest: &Path,
    staged_path: &Path,
    ready_dir: &Path,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    version: &str,
    sha256: &str,
    updates: &Path,
    relaunch: bool,
    extract_and_run: bool,
    unpacked_bin_name: Option<&str>,
    args: &[OsString],
    cfg: &LinuxUpdateConfig,
) -> Result<(), String> {
    spawn_supervisor_with_exe(
        Path::new("/proc/self/exe"),
        std::process::id(),
        dest,
        staged_path,
        ready_dir,
        expected_parent,
        expected_meta,
        version,
        sha256,
        updates,
        relaunch,
        extract_and_run,
        unpacked_bin_name,
        args,
        cfg,
    )
}

/// Same as [`spawn_supervisor`] with explicit `helper_exe` and `wait_pid` (used by torture tests
/// exercising the real `rune-update-probe` binary as `--apply-update` supervisor).
pub fn spawn_supervisor_with_exe(
    helper_exe: &Path,
    wait_pid: u32,
    dest: &Path,
    staged_path: &Path,
    ready_dir: &Path,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    version: &str,
    sha256: &str,
    updates: &Path,
    relaunch: bool,
    extract_and_run: bool,
    unpacked_bin_name: Option<&str>,
    args: &[OsString],
    cfg: &LinuxUpdateConfig,
) -> Result<(), String> {
    let ctrl_pipe = if relaunch {
        let (r, w) = create_pipe_cloexec(false).map_err(|e| format!("ctrl pipe failed: {e}"))?;
        Some((
            r,
            relocate_fd_above(w, 6).map_err(|e| format!("dup ctrl_w: {e}"))?,
        ))
    } else {
        None
    };
    let old_appdir = rune_core::env::var_os("APPDIR").map(PathBuf::from);
    let owd = rune_core::env::var_os("OWD").map(PathBuf::from);
    let safe_cwd = env::safe_cwd(old_appdir.as_deref(), owd.as_deref(), dest.parent());
    let staged_name = staged_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "staged payload has no valid file name".to_owned())?;
    let staged_helper = env::stage_helper_outside_appdir(
        helper_exe,
        old_appdir.as_deref(),
        wait_pid,
        ready_dir,
        updates,
        dest,
        expected_parent,
        cfg,
    )?;

    // R-02: emit exact frozen v1 CLI argv sequence via `build_linux_apply_argv`.
    let argv = build_linux_apply_argv(&LinuxApplyArgs {
        wait: wait_pid,
        dest: dest.to_path_buf(),
        ready_dir: ready_dir.to_path_buf(),
        staged_name: staged_name.to_owned(),
        parent_dev: expected_parent.0,
        parent_ino: expected_parent.1,
        staged_dev: expected_meta.dev,
        staged_ino: expected_meta.ino,
        staged_size: expected_meta.size,
        staged_ctime: expected_meta.ctime_nsec,
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        updates: updates.to_path_buf(),
        cwd: safe_cwd.clone(),
        ctrl_fd: if relaunch { CTRL_CHILD_FD } else { -1 },
        relaunch,
        extract_and_run,
        unpacked: unpacked_bin_name.is_some(),
        bin_name: unpacked_bin_name.unwrap_or("").to_owned(),
        rest: args.to_vec(),
    });

    let mut cmd = Command::new(staged_helper.as_deref().unwrap_or(helper_exe));
    cmd.args(&argv)
        .current_dir(&safe_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cfg.apply_supervisor_env(&mut cmd);
    if let Some(ref helper_path) = staged_helper {
        cmd.env(env::HELPER_CLEANUP_ENV, helper_path);
    } else {
        cmd.env_remove(env::HELPER_CLEANUP_ENV);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    if rune_core::env::var_os(crate::fault::FAULT_PLAN_ENV).is_none()
        && let Some(plan) = crate::fault::current_plan()
    {
        let plan_file = updates.join(format!(".fault-plan-{}.json", std::process::id()));
        plan.propagate_to_command(&mut cmd, &plan_file)
            .map_err(|e| format!("propagating fault plan failed: {e}"))?;
    }

    let ctrl_w_raw = ctrl_pipe.as_ref().map(|(_, w)| w.as_raw_fd());
    // SAFETY: closure invokes only async-signal-safe POSIX calls (`setsid`, `dup2`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(raw) = ctrl_w_raw
                && libc::dup2(raw, CTRL_CHILD_FD) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut attempt = 0u8;
    let supervisor = loop {
        match cmd.spawn() {
            Ok(child) => break child,
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                if let Some(ref helper_path) = staged_helper {
                    std::fs::remove_file(helper_path).ok();
                }
                return Err(format!("could not start the update supervisor: {e}"));
            }
        }
    };

    let Some((ctrl_r, ctrl_w)) = ctrl_pipe else {
        return Ok(());
    };
    drop(ctrl_w);
    match wait_for_ctrl_reply(ctrl_r, parent_ctrl_timeout()) {
        Ok(()) => Ok(()),
        Err(err) => {
            reap_supervisor_after_failure(supervisor);
            Err(err)
        }
    }
}

/// Reaps the supervisor child after a pre-`'M'` error or timeout (`ctrl_r` has already been
/// dropped, signaling `POLLERR/POLLHUP` to the supervisor): waits up to `5 s` synchronously, and
/// if a slow filesystem rollback is still in flight, hands `supervisor` to a detached reaper
/// thread instead of signaling it — preserving 100% rollback ownership with zero zombie leaks.
fn reap_supervisor_after_failure(mut supervisor: Child) {
    if matches!(
        wait_child_timeout(&mut supervisor, DEFAULT_SUPERVISOR_ROLLBACK_WAIT),
        Ok(Some(_))
    ) {
        return;
    }
    std::thread::Builder::new()
        .name("updater-reap".into())
        .spawn(move || {
            supervisor.wait().ok();
        })
        .ok();
}

fn wait_for_ctrl_reply(ctrl_r: OwnedFd, timeout: Duration) -> Result<(), String> {
    let deadline = now() + timeout;
    let mut pollfd = libc::pollfd {
        fd: ctrl_r.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let rem = deadline.saturating_duration_since(now());
        if rem.is_zero() {
            return Err("timed out waiting for replacement build to boot".into());
        }
        let ms = rem.as_millis().min(i32::MAX as u128).max(1) as libc::c_int;
        // SAFETY: `pollfd` is a valid 1-element pollfd slice.
        let n = unsafe { libc::poll(&mut pollfd, 1, ms) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(format!(
                "control pipe poll failed: {}",
                io::Error::last_os_error()
            ));
        }
        if n == 0 {
            continue;
        }
        let mut first = [0u8; 1];
        // SAFETY: `ctrl_r` is our open control pipe read descriptor.
        let got = unsafe { libc::read(ctrl_r.as_raw_fd(), first.as_mut_ptr().cast(), 1) };
        if got == 1 {
            if first[0] == b'M' {
                return Ok(());
            }
            if first[0] == b'E' {
                let mut err_bytes = Vec::new();
                File::from(ctrl_r)
                    .take(4096)
                    .read_to_end(&mut err_bytes)
                    .ok();
                let msg = String::from_utf8_lossy(&err_bytes).trim().to_owned();
                return Err(if msg.is_empty() {
                    "replacement build failed before entering main".to_owned()
                } else {
                    msg
                });
            }
            return Err(format!(
                "unexpected control byte from supervisor: {}",
                first[0]
            ));
        }
        if got == 0 {
            return Err("update supervisor exited before confirming startup".into());
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(format!(
                "control pipe read failed: {}",
                io::Error::last_os_error()
            ));
        }
    }
}
/// Spawns a detached `--rune-relaunch-after <wait_pid> <target_exe> [-- <args...>]` helper in its
/// own session so `/usr/bin/<package>` is launched only after the old process exits.
pub(super) fn spawn_relaunch_after(
    helper_exe: &Path,
    wait_pid: u32,
    target_exe: &Path,
    args: &[OsString],
) -> Result<(), String> {
    let safe_cwd = env::safe_cwd(None, None, target_exe.parent());
    let mut cmd = Command::new(helper_exe);
    cmd.arg(super::deb::RELAUNCH_AFTER_FLAG)
        .arg(wait_pid.to_string())
        .arg(target_exe);
    if !args.is_empty() {
        cmd.arg("--").args(args);
    }
    cmd.current_dir(&safe_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: closure invokes only the async-signal-safe POSIX call `setsid`.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start relaunch helper: {e}"))
}

pub use super::detect::sweep_stale_siblings;

pub(super) use super::appimage::reap_or_kill_child;

pub(super) use super::appimage::wait_for_old_exit;
