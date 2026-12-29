//! Process update-handoff primitives: the 2/3-stage `'M'`/`'G'`/`'R'` readiness pipe protocol,
//! atomic `$RUNE_READY_DIR` JSON readiness receipts, relaunch flag filtering, and Windows
//! startup environment/working-directory hygiene helpers.
//!
//! # Readiness pipe protocol (macOS & Linux)
//!
//! An update supervisor hands a write-end pipe descriptor via `RUNE_UPDATE_READY_FD` (or a
//! caller-provided legacy prefix such as `OPENCODE_UPDATE_READY_FD`, with `RUNE_UPDATE_*` taking
//! precedence):
//!
//! 1. **Stage `'M'` (main entered):** [`enter_main`] (called once while single-threaded at the
//!    top of `main`) or [`enter_if_not_yet`] (lazy fallback before event-loop creation) secures
//!    the descriptor (`FD_CLOEXEC`, `O_NONBLOCK`, `F_SETNOSIGPIPE` on macOS / `SIGPIPE = SIG_IGN`
//!    on Linux), writes `b'M'`, and records the `update.ready.main` launch mark.
//! 2. **Stage `'G'` (Linux handover gate, optional):** when `RUNE_UPDATE_WAIT_FD` is set on
//!    Linux, the process blocks until the supervisor writes `b'G'`. On EOF, error, or any other
//!    byte the process terminates immediately via `libc::_exit(0)` without running destructors,
//!    touching app storage, or connecting to the display server. When `RUNE_UPDATE_STDERR_PIPE=1`
//!    is also set, fd `2` is redirected to `/dev/null` immediately after `'G'`.
//! 3. **Stage `'R'` (ready):** [`signal_ready`] atomically takes the stored descriptor, writes
//!    `b'R'`, closes it, and records `update.ready.frame`. Subsequent calls fast-path on a single
//!    relaxed atomic load.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::atomic::AtomicI32;
#[cfg(windows)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Environment variable naming the directory where a Rune process writes its atomic readiness
/// receipt (`<bundle_id>.<pid>`).
///
/// Update supervisors should supply a unique per-launch directory (or remove each receipt once
/// verified) so receipts kept across immediate single-instance forward exits never collide across
/// OS PID reuse.
pub const READY_DIR_ENV: &str = "RUNE_READY_DIR";

/// Canonical prefix for Rune update-handoff environment variables (`RUNE_UPDATE_*`).
pub const CANONICAL_ENV_PREFIX: &str = "RUNE_UPDATE";

/// The flags an app started again never carries over, each with its value (the next argument, or
/// after `=`): they drive input or act for the person, so a relaunch (`Tx::relaunch`, an updater's
/// restart) takes the real pointer and keys instead of repeating them. Flags that isolate a run
/// (`--harness-writes`, `--dirs-root`) or trace it stay. A program that restarts the app itself
/// strips them with [`without_relaunch_drops`] rather than keeping its own list.
pub const RELAUNCH_DROPS: &[&str] = &["--window-script", "--inspect-socket"];

static ENTERED: AtomicBool = AtomicBool::new(false);
#[cfg(any(target_os = "macos", target_os = "linux"))]
static READY_FD: AtomicI32 = AtomicI32::new(-1);
static PREV_PID: AtomicU32 = AtomicU32::new(0);
static UPDATE_WARMED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static WARMED_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static READY_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Reads update-handoff environment variables while single-threaded at process startup, caches
/// and scrubs `RUNE_READY_DIR` (readable via [`ready_dir_cached`] / [`resolve_ready_dir`]), scrubs
/// both `RUNE_UPDATE_*` and any `legacy_env_prefix` variables (e.g. `Some("OPENCODE_UPDATE")`)
/// so spawned children never inherit them, secures and writes `'M'` to the readiness pipe fd,
/// and (on Linux) waits on the `'G'` handover gate if provided.
///
/// Idempotent: only the first call (or an earlier [`enter_if_not_yet`]) takes effect.
///
/// # Safety
///
/// Must be called while the process is still single-threaded at startup (before spawning any
/// background threads or worker pools) so calling `std::env::remove_var` cannot race with
/// concurrent environment reads or writes.
#[allow(unsafe_code)]
pub unsafe fn enter_main(legacy_env_prefix: Option<&str>) {
    if ENTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let env = read_startup_env(legacy_env_prefix);
    // SAFETY: caller upheld the single-threaded startup precondition of `enter_main`.
    unsafe {
        scrub_startup_env(legacy_env_prefix);
    }
    finish_enter(env);
}

/// Safe, non-scrubbing lazy entry point for apps that did not call [`enter_main`] at the top of
/// `main` (or for sites where worker threads may already exist).
///
/// Reads `RUNE_READY_DIR` and `RUNE_UPDATE_*` without mutating the process environment.
/// No-op if [`enter_main`], [`enter_if_not_yet`], or [`enter_if_not_yet_with_legacy`] has already
/// run.
pub fn enter_if_not_yet() {
    enter_if_not_yet_with_legacy(None);
}

/// Safe, non-scrubbing entry point equivalent to [`enter_if_not_yet`] that also checks
/// `legacy_env_prefix` (for example `Some("OPENCODE_UPDATE")`) behind `RUNE_UPDATE_*`.
///
/// Never calls `std::env::remove_var`. No-op if startup handoff has already run.
pub fn enter_if_not_yet_with_legacy(legacy_env_prefix: Option<&str>) {
    if ENTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let env = read_startup_env(legacy_env_prefix);
    finish_enter(env);
}

struct StartupEnv {
    ready_dir: Option<PathBuf>,
    prev_pid: Option<u32>,
    warmed: bool,
    #[cfg(target_os = "linux")]
    wait_fd: Option<libc::c_int>,
    #[cfg(target_os = "linux")]
    detach_stderr_pipe: bool,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    raw_ready_fd: Option<OsString>,
}

fn read_startup_env(legacy_env_prefix: Option<&str>) -> StartupEnv {
    let ready_dir = crate::env::var_os(READY_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let prev_pid = read_dual_env("PREV_PID", legacy_env_prefix).and_then(|prev| {
        prev.to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&p| p != 0)
    });
    let warmed = read_dual_env("WARMED", legacy_env_prefix).is_some_and(|v| v == "1");
    #[cfg(target_os = "linux")]
    let wait_fd = parse_handoff_fd(read_dual_env("WAIT_FD", legacy_env_prefix).as_deref());
    #[cfg(target_os = "linux")]
    let detach_stderr_pipe =
        read_dual_env("STDERR_PIPE", legacy_env_prefix).is_some_and(|v| v == "1");
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let raw_ready_fd = read_dual_env("READY_FD", legacy_env_prefix);
    crate::handover::capture_startup_fd();
    StartupEnv {
        ready_dir,
        prev_pid,
        warmed,
        #[cfg(target_os = "linux")]
        wait_fd,
        #[cfg(target_os = "linux")]
        detach_stderr_pipe,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        raw_ready_fd,
    }
}

#[allow(unsafe_code)]
unsafe fn scrub_startup_env(legacy_env_prefix: Option<&str>) {
    // SAFETY: caller of `enter_main` guaranteed single-threaded startup before any threads exist.
    unsafe {
        remove_env_var(READY_DIR_ENV);
        for suffix in ["PREV_PID", "WARMED", "WAIT_FD", "STDERR_PIPE", "READY_FD", "HANDOVER_FD", "HANDOVER_PIPE"] {
            let primary_key = env_key(CANONICAL_ENV_PREFIX, suffix);
            remove_env_var(&primary_key);
            if let Some(legacy_key) = legacy_env_prefix
                .filter(|p| !p.trim_end_matches('_').is_empty())
                .map(|p| env_key(p, suffix))
                .filter(|k| k != &primary_key)
            {
                remove_env_var(&legacy_key);
            }
        }
    }
}

fn finish_enter(env: StartupEnv) {
    READY_DIR.set(env.ready_dir).ok();
    if let Some(pid) = env.prev_pid {
        PREV_PID.store(pid, Ordering::Release);
    }
    if env.warmed {
        UPDATE_WARMED.store(true, Ordering::Release);
    }
    #[cfg(windows)]
    crate::handover::read_captured_fd();

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let Some(fd) = parse_handoff_fd(env.raw_ready_fd.as_deref()) else {
            #[cfg(target_os = "linux")]
            if let Some(wfd) = env.wait_fd {
                // Supervisor supplied a handover wait gate without a valid READY_FD; abort
                // immediately so this parked process never touches app storage or display.
                close_fd(wfd);
                exit_immediate(0);
            }
            return;
        };

        secure_handoff_fds(
            fd,
            #[cfg(target_os = "linux")]
            env.wait_fd,
        );

        if !write_ready_byte(fd, b'M') {
            close_fd(fd);
            #[cfg(target_os = "linux")]
            if let Some(wfd) = env.wait_fd {
                close_fd(wfd);
                exit_immediate(0);
            }
            return;
        }

        #[cfg(target_os = "linux")]
        if let Some(wfd) = env.wait_fd {
            let go = read_go_token(wfd);
            close_fd(wfd);
            if !go {
                close_fd(fd);
                exit_immediate(0);
            }
            if env.detach_stderr_pipe {
                // Strictly after `'G'` the old process has already exited; detaching stderr is
                // best-effort so a `/dev/null` error never kills a newly promoted app, and
                // `cloexec = false` keeps fd 2 open across `execve` for spawned children.
                let _ = redirect_fd_to_devnull(2, false);
            }
        }

        crate::handover::read_captured_fd();
        READY_FD.store(fd, Ordering::Release);
        crate::marks::mark("update.ready.main");
    }
}

/// Signals readiness (`'R'`) to the waiting update supervisor and closes the pipe descriptor.
///
/// Fast-paths on a single relaxed atomic load once signalled (or when no readiness pipe was
/// provided); safe and idempotent to call from any thread or multiple lifecycle sites.
pub fn signal_ready() {
    #[cfg(windows)]
    crate::handover::signal_frame_ready();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if READY_FD.load(Ordering::Relaxed) < 3 {
            return;
        }
        let fd = READY_FD.swap(-1, Ordering::AcqRel);
        if fd < 3 {
            return;
        }
        let _ = write_ready_byte(fd, b'R');
        close_fd(fd);
        crate::marks::mark("update.ready.frame");
    }
}

/// Whether the update supervisor already issued page-cache prewarm (`RUNE_UPDATE_WARMED=1` or
/// legacy equivalent captured at startup).
pub fn is_update_warmed() -> bool {
    UPDATE_WARMED.load(Ordering::Acquire)
        || crate::env::var_os("RUNE_UPDATE_WARMED").is_some_and(|v| v == "1")
}

/// Records the mapped base address of a Windows PE module already queued for standby
/// `PrefetchVirtualMemory` in this process so `rune-update` skips prefetching it a second time.
/// Returns `true` for the first caller that claims `base`.
#[cfg(windows)]
#[doc(hidden)]
pub fn mark_image_base_warmed(base: usize) -> bool {
    base != 0
        && WARMED_IMAGE_BASE
            .compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

/// Returns `true` if `base` was previously registered with [`mark_image_base_warmed`].
#[cfg(windows)]
#[doc(hidden)]
pub fn is_image_base_warmed(base: usize) -> bool {
    base != 0 && WARMED_IMAGE_BASE.load(Ordering::Acquire) == base
}

/// Atomically takes and clears the previous process's PID recorded from `*_PREV_PID` (`0` if
/// absent or already taken).
pub fn take_prev_pid() -> u32 {
    PREV_PID.swap(0, Ordering::AcqRel)
}

/// Reads the previous process's PID without clearing it (`0` if absent or already taken).
pub fn peek_prev_pid() -> u32 {
    PREV_PID.load(Ordering::Acquire)
}

/// Returns the `RUNE_READY_DIR` path captured at startup by [`enter_main`] (or
/// [`enter_if_not_yet`]), if one was set.
///
/// Returns `None` when startup handoff has not run yet or when `RUNE_READY_DIR` was unset/empty.
pub fn ready_dir_cached() -> Option<&'static Path> {
    READY_DIR.get().and_then(Option::as_deref)
}

/// Resolves the active `RUNE_READY_DIR` path: returns the value cached by [`enter_main`] /
/// [`enter_if_not_yet`] (even after `enter_main` scrubbed the environment variable), falling back
/// to reading `RUNE_READY_DIR` from the environment only if startup handoff was never called.
pub fn resolve_ready_dir() -> Option<Cow<'static, Path>> {
    if let Some(cached) = READY_DIR.get() {
        return cached.as_deref().map(Cow::Borrowed);
    }
    crate::env::var_os(READY_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(|v| Cow::Owned(PathBuf::from(v)))
}

/// Builds `<PREFIX>_<SUFFIX>`, trimming any trailing `_` from `prefix`.
fn env_key(prefix: &str, suffix: &str) -> String {
    let trimmed = prefix.trim_end_matches('_');
    let mut key = String::with_capacity(trimmed.len() + 1 + suffix.len());
    key.push_str(trimmed);
    key.push('_');
    key.push_str(suffix);
    key
}

/// Resolves canonical `RUNE_UPDATE_<suffix>` with optional `<legacy_env_prefix>_<suffix>`
/// fallback without mutating the process environment.
fn read_dual_env(suffix: &str, legacy_env_prefix: Option<&str>) -> Option<OsString> {
    let primary_key = env_key(CANONICAL_ENV_PREFIX, suffix);
    let primary = crate::env::var_os(&primary_key);
    let legacy = legacy_env_prefix
        .filter(|p| !p.trim_end_matches('_').is_empty())
        .map(|p| env_key(p, suffix))
        .filter(|k| k != &primary_key)
        .as_deref()
        .and_then(crate::env::var_os);
    primary.or(legacy)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn parse_handoff_fd(raw: Option<&OsStr>) -> Option<i32> {
    raw.and_then(OsStr::to_str)
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&fd| fd >= 3)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unsafe_code)]
unsafe fn remove_env_var(key: &str) {
    // SAFETY: caller guaranteed single-threaded startup before any threads exist.
    unsafe { std::env::remove_var(key) };
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[allow(unsafe_code)]
unsafe fn remove_env_var(_key: &str) {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn secure_handoff_fds(fd: libc::c_int, #[cfg(target_os = "linux")] wait_fd: Option<libc::c_int>) {
    // SAFETY: `fd >= 3` was explicitly handed to this process via `*_READY_FD` (and `wfd >= 3`
    // via `*_WAIT_FD` on Linux). `FD_CLOEXEC` prevents grandchild/sidecar inheritance,
    // `O_NONBLOCK` keeps pipe writes non-blocking, and closed-peer writes yield `EPIPE` rather
    // than terminating the process via `SIGPIPE`.
    unsafe {
        #[cfg(target_os = "linux")]
        let _ = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        #[cfg(target_os = "macos")]
        let _ = libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1);
        #[cfg(target_os = "linux")]
        if let Some(wfd) = wait_fd {
            let _ = libc::fcntl(wfd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn close_fd(fd: libc::c_int) {
    // SAFETY: `fd` is uniquely owned by this module and closed once here.
    unsafe {
        let _ = libc::close(fd);
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn exit_immediate(code: libc::c_int) -> ! {
    // SAFETY: terminates the process immediately without running `atexit` handlers or touching
    // app storage/display when the update supervisor aborted handover.
    unsafe { libc::_exit(code) }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn read_go_token(fd: libc::c_int) -> bool {
    let mut byte = [0u8; 1];
    loop {
        // SAFETY: `fd` is this process's open blocking wait-gate pipe read descriptor.
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if n == 1 {
            return byte[0] == b'G';
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn redirect_fd_to_devnull(target_fd: libc::c_int, cloexec: bool) -> bool {
    let dup_flags = if cloexec { libc::O_CLOEXEC } else { 0 };
    let fd_flags = if cloexec { libc::FD_CLOEXEC } else { 0 };
    // SAFETY: replaces `target_fd` with `/dev/null` via `dup3` (opening `/dev/null` itself with
    // `O_CLOEXEC` so the temporary fd never leaks). Passing `cloexec == false` for `STDERR_FILENO`
    // keeps fd 2 open across `execve` so spawned shells, `git`, and sidecars never start with a
    // closed stderr descriptor.
    unsafe {
        let devnull = loop {
            let fd = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break fd;
        };
        if devnull < 0 {
            return false;
        }
        if devnull == target_fd {
            return loop {
                let rc = libc::fcntl(target_fd, libc::F_SETFD, fd_flags);
                if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break rc >= 0;
            };
        }
        let rc = loop {
            let r = libc::dup3(devnull, target_fd, dup_flags);
            if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        // Never retry `close` on `EINTR` on Linux (the descriptor is already closed).
        let _ = libc::close(devnull);
        rc >= 0
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn write_ready_byte(fd: libc::c_int, byte: u8) -> bool {
    const MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(8);
    const ERROR_EVENTS: libc::c_short = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;

    let buf = [byte];
    let mut wait_started = None;
    loop {
        // SAFETY: `fd` is the owned readiness pipe write descriptor and `buf` is a 1-byte buffer.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), 1) };
        if n == 1 {
            return true;
        }
        if n >= 0 {
            return false;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => {
                let mut now = crate::time::now();
                let started = *wait_started.get_or_insert(now);
                let mut pollfd = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                loop {
                    let remaining = MAX_WAIT.saturating_sub(now.saturating_duration_since(started));
                    if remaining.is_zero() {
                        return false;
                    }
                    let timeout_ms = remaining
                        .as_nanos()
                        .div_ceil(1_000_000)
                        .clamp(1, i32::MAX as u128) as libc::c_int;
                    pollfd.revents = 0;
                    // SAFETY: `pollfd` is a valid 1-element `pollfd` referencing the owned open `fd`.
                    let rc = unsafe { libc::poll(&raw mut pollfd, 1, timeout_ms) };
                    if rc < 0 {
                        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            now = crate::time::now();
                            continue;
                        }
                        return false;
                    }
                    if rc == 0
                        || (pollfd.revents & ERROR_EVENTS) != 0
                        || (pollfd.revents & libc::POLLOUT) == 0
                    {
                        return false;
                    }
                    break;
                }
            }
            _ => return false,
        }
    }
}

/// One-line JSON readiness receipt written atomically into `$RUNE_READY_DIR/<bundle_id>.<pid>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyReceipt {
    pub pid: u32,
    pub bundle_id: String,
    pub ready_ms: u64,
    pub rune_version: String,
}

impl ReadyReceipt {
    /// Creates a readiness receipt with the given process id, bundle identifier, startup age in
    /// milliseconds, and Rune version string.
    pub fn new(
        pid: u32,
        bundle_id: impl Into<String>,
        ready_ms: u64,
        rune_version: impl Into<String>,
    ) -> Self {
        Self {
            pid,
            bundle_id: bundle_id.into(),
            ready_ms,
            rune_version: rune_version.into(),
        }
    }

    /// Writes the single-line JSON object (without trailing newline) to `out`.
    #[inline]
    pub fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        self.write_json_with_source_inner(out, None)
    }

    /// Writes the single-line JSON object (without trailing newline) to `out`, appending an
    /// optional `"source"` field when `source` is `Some`.
    #[inline]
    pub fn write_json_with_source(
        &self,
        out: &mut impl Write,
        source: Option<&str>,
    ) -> io::Result<()> {
        self.write_json_with_source_inner(out, source)
    }

    #[inline(never)]
    fn write_json_with_source_inner(
        &self,
        out: &mut dyn Write,
        source: Option<&str>,
    ) -> io::Result<()> {
        write!(out, r#"{{"pid":{},"bundle_id":"#, self.pid)?;
        write_json_str(out, &self.bundle_id)?;
        write!(out, r#","ready_ms":{},"rune":"#, self.ready_ms)?;
        write_json_str(out, &self.rune_version)?;
        if let Some(source) = source {
            out.write_all(br#","source":"#)?;
            write_json_str(out, source)?;
        }
        out.write_all(b"}")
    }

    /// Serializes this receipt as a single JSON line (without trailing newline).
    pub fn to_json(&self) -> String {
        let mut buf = Vec::with_capacity(64 + self.bundle_id.len() + self.rune_version.len());
        self.write_json(&mut buf).ok();
        String::from_utf8(buf).unwrap_or_default()
    }

    /// Sanitised receipt filename `<bundle_id>.<pid>` (replacing path separators with `_`).
    pub fn file_name(&self) -> String {
        let safe_id = if self.bundle_id.contains(['/', '\\']) {
            Cow::Owned(self.bundle_id.replace(['/', '\\'], "_"))
        } else {
            Cow::Borrowed(self.bundle_id.as_str())
        };
        format!("{safe_id}.{}", self.pid)
    }

    /// Atomically writes the receipt into the process's `RUNE_READY_DIR` (preferring the path
    /// cached by [`enter_main`] before scrubbing, and falling back to `RUNE_READY_DIR` in the
    /// environment only if [`enter_main`] was never called). Returns `None` when unset.
    pub fn write_from_env(&self) -> Option<io::Result<PathBuf>> {
        let dir = resolve_ready_dir()?;
        self.write_in(Some(dir.as_os_str()))
    }

    /// Atomically writes the receipt into `dir` (creating `dir` with `0700` on macOS/Linux if
    /// missing) through a temporary file renamed into place. Returns `None` when `dir` is `None`
    /// or empty.
    pub fn write_in(&self, dir: Option<&OsStr>) -> Option<io::Result<PathBuf>> {
        self.write_in_with_source(dir, None)
    }

    /// Like [`Self::write_in`], appending an optional `"source"` field when `source` is `Some`.
    pub fn write_in_with_source(
        &self,
        dir: Option<&OsStr>,
        source: Option<&str>,
    ) -> Option<io::Result<PathBuf>> {
        let dir = Path::new(dir.filter(|d| !d.is_empty())?);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _ = (dir, source);
            Some(Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "filesystem readiness receipts are unsupported on browser wasm32",
            )))
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        Some(self.write_atomic(dir, source))
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn write_atomic(&self, dir: &Path, source: Option<&str>) -> io::Result<PathBuf> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;

        let path = dir.join(self.file_name());
        crate::fs::write_atomic_with(&path, false, |file| {
            let mut writer = io::BufWriter::with_capacity(256, file);
            self.write_json_with_source(&mut writer, source)?;
            writer.write_all(b"\n")?;
            writer.flush()
        })?;
        Ok(path)
    }
}

fn is_relaunch_drop_flag(s: &str) -> bool {
    let Some(stem) = s.strip_prefix("--rune-").or_else(|| s.strip_prefix("--")) else {
        return false;
    };
    RELAUNCH_DROPS.iter().any(|f| f.strip_prefix("--") == Some(stem))
}

/// `args` without each [`RELAUNCH_DROPS`] flag (or its `--rune-*` alias) and its value, given as
/// `--flag VALUE` or `--flag=VALUE`. A bare `--` ends Rune option parsing, so `--` and every
/// argument after it stay untouched, matching Rune's tooling parser. Every other argument stays,
/// byte for byte and in order.
pub fn without_relaunch_drops(args: Vec<OsString>) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--" {
            out.push(a);
            out.extend(it);
            break;
        }
        if a.to_str().is_some_and(is_relaunch_drop_flag) {
            it.next();
            continue;
        }
        if a == "--inspect-background" || a == "--rune-inspect-background" {
            continue;
        }
        if a.to_str().is_some_and(|s| {
            s.split_once('=').is_some_and(|(k, _)| is_relaunch_drop_flag(k))
        }) {
            continue;
        }
        out.push(a);
    }
    out
}

/// Strips Windows Program Compatibility Assistant layers (`DetectorsAppHealth` and `Installer`)
/// from a `__COMPAT_LAYER` value while preserving every user-configured layer.
///
/// Returns:
/// - `None` when neither PCA layer was present (caller should leave `__COMPAT_LAYER` untouched).
/// - `Some(String::new())` when only PCA layers were present (caller should remove the variable).
/// - `Some(kept)` when user layers remain alongside stripped PCA layers (caller should update the
///   variable to `kept`).
pub fn strip_pca_compat_layers(layers: &str) -> Option<String> {
    let total = layers.split_whitespace().count();
    let kept: Vec<&str> = layers
        .split_whitespace()
        .filter(|layer| !matches!(*layer, "DetectorsAppHealth" | "Installer"))
        .collect();
    if kept.len() == total {
        return None;
    }
    Some(kept.join(" "))
}

#[derive(Debug, PartialEq, Eq)]
enum NormComponent {
    Prefix(String),
    Root,
    Parent,
    Normal(String),
}

fn normalize_components(path: &Path) -> Vec<NormComponent> {
    let mut out = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => {
                let lower = prefix.as_os_str().to_string_lossy().to_lowercase();
                let stripped = lower
                    .strip_prefix(r"\\?\unc\")
                    .map(|rest| format!(r"\\{rest}"))
                    .or_else(|| lower.strip_prefix(r"\\?\").map(str::to_owned))
                    .unwrap_or(lower);
                out.push(NormComponent::Prefix(stripped));
            }
            Component::RootDir => out.push(NormComponent::Root),
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(NormComponent::Normal(_)) => {
                    out.pop();
                }
                Some(NormComponent::Root | NormComponent::Prefix(_)) => {}
                _ => out.push(NormComponent::Parent),
            },
            Component::Normal(seg) => {
                out.push(NormComponent::Normal(seg.to_string_lossy().to_lowercase()));
            }
        }
    }
    out
}

/// Case-insensitive component-wise prefix check: returns `true` when `candidate` is `install_dir`
/// itself or a descendant of `install_dir`.
///
/// Compares normalized path components rather than raw string prefixes so a sibling such as
/// `C:\AppData` never false-matches `C:\App`, and `..` segments that escape `install_dir` return
/// `false`. Returns `false` when `install_dir` has no normalized components.
pub fn is_inside_install_dir(candidate: &Path, install_dir: &Path) -> bool {
    let base = normalize_components(install_dir);
    if base.is_empty() {
        return false;
    }
    let target = normalize_components(candidate);
    target.len() >= base.len() && target[..base.len()] == base[..]
}

/// Writes `s` as an RFC 8259 JSON string literal without requiring the optional `json` feature.
fn write_json_str(out: &mut dyn Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => br#"\""#,
            b'\\' => br#"\\"#,
            0x08 => br#"\b"#,
            0x0c => br#"\f"#,
            b'\n' => br#"\n"#,
            b'\r' => br#"\r"#,
            b'\t' => br#"\t"#,
            0x00..=0x1f => {
                if start < i {
                    out.write_all(&bytes[start..i])?;
                }
                write!(out, "\\u{:04x}", b)?;
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.write_all(&bytes[start..i])?;
        }
        out.write_all(esc)?;
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_all(&bytes[start..])?;
    }
    out.write_all(b"\"")
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
