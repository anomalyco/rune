//! Redirects Rust `stdout` and `stderr` to Android logcat under tag `Rune`, and installs a
//! panic hook that logs panics at `ANDROID_LOG_ERROR` priority.
//!
//! Only descriptors currently pointing at `/dev/null` (as on Zygote-forked Android processes) are
//! redirected. Live host descriptors (pipes, TTYs, regular files, sockets) are left untouched so
//! simulators and hosts that mirror `__android_log_write` back to `stderr` (such as APKSim) do not
//! deadlock in a feedback loop, and callers can also opt out explicitly via
//! `rune::android_main!(entry, redirect_stdio = false)`.

#![allow(unsafe_code)]

use std::mem::MaybeUninit;

#[cfg(target_os = "android")]
use std::ffi::{CStr, CString};
#[cfg(target_os = "android")]
use std::io::{BufRead, BufReader};
#[cfg(target_os = "android")]
use std::os::fd::FromRawFd;
#[cfg(target_os = "android")]
use std::sync::Once;

#[cfg(target_os = "android")]
#[link(name = "log")]
unsafe extern "C" {}

/// Which standard output descriptors should be redirected into the logcat pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RedirectPlan {
    pub(super) stdout: bool,
    pub(super) stderr: bool,
}

impl RedirectPlan {
    pub(super) const NONE: Self = Self { stdout: false, stderr: false };

    pub(super) fn any(self) -> bool {
        self.stdout || self.stderr
    }
}

/// Returns `true` when `fd_stat` and `null_stat` both describe the `/dev/null` character device.
///
/// Matches either the exact `(st_dev, st_ino)` inode or a shared non-zero `st_rdev` so `/dev/null`
/// opened across separate `devtmpfs` mounts still matches, while synthetic character devices with
/// `st_rdev == 0` do not falsely collide.
pub(super) fn is_same_null_device(fd_stat: &libc::stat, null_stat: &libc::stat) -> bool {
    // 32-bit Android defines `stat::st_mode` as `u32` while `S_IFMT`/`S_IFCHR` are `u16`.
    #[allow(clippy::unnecessary_cast)]
    let fd_is_chr = (fd_stat.st_mode as u32 & libc::S_IFMT as u32) == libc::S_IFCHR as u32;
    #[allow(clippy::unnecessary_cast)]
    let null_is_chr = (null_stat.st_mode as u32 & libc::S_IFMT as u32) == libc::S_IFCHR as u32;
    if !fd_is_chr || !null_is_chr {
        return false;
    }
    (fd_stat.st_dev == null_stat.st_dev && fd_stat.st_ino == null_stat.st_ino)
        || (null_stat.st_rdev != 0 && fd_stat.st_rdev == null_stat.st_rdev)
}

pub(super) fn stat_dev_null() -> Option<libc::stat> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `c"/dev/null"` is a valid NUL-terminated path and `st` points to writable `stat` storage.
    if unsafe { libc::stat(c"/dev/null".as_ptr(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `stat` returned 0, so `st` is fully initialized.
    Some(unsafe { st.assume_init() })
}

pub(super) fn fd_is_dev_null(fd: libc::c_int, null_stat: &libc::stat) -> bool {
    if fd < 0 {
        return false;
    }
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` points to writable `stat` storage; an invalid `fd` returns -1 (`EBADF`).
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstat` returned 0, so `st` is fully initialized.
    let fd_stat = unsafe { st.assume_init() };
    is_same_null_device(&fd_stat, null_stat)
}

/// Decides independently whether `stdout_fd` and `stderr_fd` should be redirected to logcat.
pub(super) fn redirect_plan_for_fds(
    redirect_stdio: bool,
    stdout_fd: libc::c_int,
    stderr_fd: libc::c_int,
) -> RedirectPlan {
    if !redirect_stdio {
        return RedirectPlan::NONE;
    }
    let Some(null_stat) = stat_dev_null() else {
        return RedirectPlan::NONE;
    };
    RedirectPlan {
        stdout: fd_is_dev_null(stdout_fd, &null_stat),
        stderr: fd_is_dev_null(stderr_fd, &null_stat),
    }
}

unsafe fn dup2_retry(oldfd: libc::c_int, newfd: libc::c_int) {
    loop {
        // SAFETY: caller guarantees `oldfd` is open and `newfd` is a valid target descriptor.
        if unsafe { libc::dup2(oldfd, newfd) } != -1 {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
}

/// Redirects each descriptor selected by `plan` onto `write_fd` via `dup2`, retrying on `EINTR`.
///
/// # Safety
/// `write_fd` must be an open file descriptor, and each of `stdout_fd` and `stderr_fd` selected by
/// `plan` must be a valid target descriptor number owned by the caller.
pub(super) unsafe fn redirect_fds_to_pipe(
    plan: RedirectPlan,
    stdout_fd: libc::c_int,
    stderr_fd: libc::c_int,
    write_fd: libc::c_int,
) {
    if plan.stdout {
        // SAFETY: guaranteed by caller contract.
        unsafe { dup2_retry(write_fd, stdout_fd) };
    }
    if plan.stderr {
        // SAFETY: guaranteed by caller contract.
        unsafe { dup2_retry(write_fd, stderr_fd) };
    }
}

#[cfg(target_os = "android")]
fn write_log(priority: rune_core::android_ffi::android_LogPriority, text: &str) {
    const STACK_CAP: usize = 512;
    let bytes = text.as_bytes();
    let mut stack = [0u8; STACK_CAP];
    let heap: CString;
    let cstr: &CStr = if bytes.len() < STACK_CAP {
        for (dst, &b) in stack[..bytes.len()].iter_mut().zip(bytes) {
            *dst = if b == 0 { b' ' } else { b };
        }
        stack[bytes.len()] = 0;
        let Ok(c) = CStr::from_bytes_with_nul(&stack[..=bytes.len()]) else {
            return;
        };
        c
    } else {
        let mut buf = Vec::with_capacity(bytes.len() + 1);
        buf.extend(bytes.iter().map(|&b| if b == 0 { b' ' } else { b }));
        let Ok(c) = CString::new(buf) else {
            return;
        };
        heap = c;
        &heap
    };
    // SAFETY: both tag and message are valid NUL-terminated C strings.
    unsafe {
        rune_core::android_ffi::__android_log_write(
            priority.0 as std::os::raw::c_int,
            c"Rune".as_ptr(),
            cstr.as_ptr(),
        );
    }
}

#[cfg(target_os = "android")]
fn pump_pipe(read_fd: libc::c_int) {
    // SAFETY: `read_fd` is an owned open file descriptor from `pipe`.
    let file = unsafe { std::fs::File::from_raw_fd(read_fd) };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                if !line.is_empty() {
                    write_log(
                        rune_core::android_ffi::android_LogPriority::ANDROID_LOG_INFO,
                        &line,
                    );
                }
                if line.capacity() > 4096 {
                    line.shrink_to(1024);
                }
            }
        }
    }
}

/// Installs the panic log hook and, when `redirect_stdio` is `true`, forwards any of
/// `stdout`/`stderr` currently pointing at `/dev/null` to Android logcat once per process.
#[cfg(target_os = "android")]
pub(super) fn install(redirect_stdio: bool) {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            write_log(
                rune_core::android_ffi::android_LogPriority::ANDROID_LOG_ERROR,
                &format!("panic: {info}"),
            );
            prev_hook(info);
        }));

        let plan = redirect_plan_for_fds(redirect_stdio, libc::STDOUT_FILENO, libc::STDERR_FILENO);
        if !plan.any() {
            return;
        }

        let mut fds: [libc::c_int; 2] = [0; 2];
        // SAFETY: `fds` is a valid 2-int buffer for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        let read_fd = fds[0];
        let write_fd = fds[1];
        // SAFETY: `read_fd` is a valid open descriptor returned by `pipe`.
        unsafe {
            libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        // Spawn the reader before `dup2` so a spawn failure leaves stdout/stderr untouched and
        // closes both pipe ends cleanly instead of stranding a full pipe.
        let spawned = std::thread::Builder::new()
            .name("rune-logcat".into())
            .spawn(move || pump_pipe(read_fd));
        if spawned.is_err() {
            // SAFETY: the closure did not run, so this thread still owns both pipe descriptors.
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return;
        }
        // SAFETY: `write_fd` is open and `STDOUT_FILENO`/`STDERR_FILENO` are valid process stdio
        // descriptors; `dup2` replaces only the ones selected by `plan` atomically.
        unsafe {
            redirect_fds_to_pipe(plan, libc::STDOUT_FILENO, libc::STDERR_FILENO, write_fd);
            libc::close(write_fd);
        }
    });
}
