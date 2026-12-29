//! Direct `posix_spawn` launch, 2-stage `'M'`/`'R'` `kqueue` readiness-pipe watchdog, dual-prefix
//! environment bridge (`RUNE_UPDATE_*` + optional `legacy_env_prefix` per `R-01`), and fast BSD
//! `proc_listpids` + `proc_pidpath` stale-GUI-only sibling sweep for macOS update handoff.

#![allow(unsafe_code)]

use std::ffi::{CString, OsString};
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::Duration;

use rune_core::handoff::CANONICAL_ENV_PREFIX;
use rune_core::time::{Instant, now};

use super::ls_fallback::normalize_bundle_path;
use super::siblings::{reap_or_terminate, terminate_with_detail};
pub use super::siblings::{terminate_and_reap, terminate_stale_siblings};

/// `<sys/spawn.h>`: `#define POSIX_SPAWN_SETSID 0x0400` (omitted from `libc 0.2`).
const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;
/// Inherited readiness pipe write fd inside the replacement app (`RUNE_UPDATE_READY_FD=3`).
pub const READY_CHILD_FD: libc::c_int = 3;
/// Inherited live-handover socketpair fd inside the replacement app (`RUNE_UPDATE_HANDOVER_FD=4`).
pub const HANDOVER_CHILD_FD: libc::c_int = 4;

/// Custom fault site firing before `posix_spawn` in [`spawn_direct`].
pub const FAULT_MAC_POSIX_SPAWN_ERROR: &str = "mac_posix_spawn_error";

/// Environment keys passed from `MacPlatform::hand_off` to `--apply-update` (zero extra CLI flags).
pub const ENV_LEGACY_PREFIX: &str = "RUNE_UPDATE_LEGACY_PREFIX";
pub const ENV_EXCLUDED_SIBLINGS: &str = "RUNE_UPDATE_EXCLUDED_SIBLINGS";
pub const ENV_GUI_EXES: &str = "RUNE_UPDATE_GUI_EXES";
pub const ENV_LAUNCH_MODE: &str = "RUNE_UPDATE_LAUNCH";

unsafe extern "C" {
    fn posix_spawn_file_actions_addchdir_np(
        file_actions: *mut libc::posix_spawn_file_actions_t,
        path: *const libc::c_char,
    ) -> libc::c_int;
}

type ResponsibilitySetDisclaimFn =
    unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

/// Parameters for direct `posix_spawn` launch of the swapped bundle executable.
pub struct SpawnPlan<'a> {
    pub dest: &'a Path,
    pub exe_rel: &'a Path,
    pub args: &'a [OsString],
    pub wait_pid: u32,
    pub no_activate: bool,
    pub warmed: bool,
    pub legacy_env_prefix: Option<&'a str>,
    pub main_timeout: Duration,
    pub first_frame_timeout: Duration,
}

/// Error returned by [`spawn_direct`], carrying `unreaped_pid` when a spawned child failed to
/// confirm termination after `SIGKILL` during `kqueue` setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnError {
    pub message: String,
    pub unreaped_pid: Option<libc::pid_t>,
}

impl From<String> for SpawnError {
    fn from(message: String) -> Self {
        Self {
            message,
            unreaped_pid: None,
        }
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Linear handle representing a spawned replacement process.
#[derive(Debug)]
pub struct SpawnedChild {
    pub pid: libc::pid_t,
    pub direct: bool,
    pub reaped: bool,
}

impl SpawnedChild {
    pub const fn direct(pid: libc::pid_t) -> Self {
        Self {
            pid,
            direct: true,
            reaped: false,
        }
    }
    pub const fn workspace(pid: libc::pid_t) -> Self {
        Self {
            pid,
            direct: false,
            reaped: false,
        }
    }
}

/// Linear readiness pipe + `kqueue` watcher paired with a direct `posix_spawn` child.
pub struct ReadyPipe {
    read_fd: OwnedFd,
    kq: OwnedFd,
    child_exited: bool,
    saw_main: bool,
    saw_ready: bool,
    main_timeout: Duration,
    first_frame_timeout: Duration,
    spawned_at: Instant,
}

struct SpawnAttr(libc::posix_spawnattr_t);

impl SpawnAttr {
    fn new() -> io::Result<Self> {
        let mut raw: libc::posix_spawnattr_t = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer for `posix_spawnattr_init`.
        let rc = unsafe { libc::posix_spawnattr_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self(raw))
    }
}

impl Drop for SpawnAttr {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `posix_spawnattr_init` and destroyed once here.
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}

struct SpawnActions(libc::posix_spawn_file_actions_t);

impl SpawnActions {
    fn new() -> io::Result<Self> {
        let mut raw: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer for `posix_spawn_file_actions_init`.
        let rc = unsafe { libc::posix_spawn_file_actions_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self(raw))
    }
}

impl Drop for SpawnActions {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `posix_spawn_file_actions_init` and destroyed once here.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

fn create_ready_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe(2)` succeeded and returned two newly owned file descriptors.
    let (read_fd, write_fd) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: `fd` is an open pipe descriptor owned by this function.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let read_fd = relocate_away_from_reserved_fds(read_fd)?;
    let write_fd = relocate_away_from_reserved_fds(write_fd)?;
    // SAFETY: `read_fd` is an open pipe descriptor; `O_NONBLOCK` ensures `kqueue` drain never blocks.
    let ok = unsafe {
        let flags = libc::fcntl(read_fd.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok((read_fd, write_fd))
}

pub(super) fn relocate_away_from_reserved_fds(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() != READY_CHILD_FD && fd.as_raw_fd() != HANDOVER_CHILD_FD {
        return Ok(fd);
    }
    // SAFETY: duplicates `fd` onto `>= HANDOVER_CHILD_FD + 1` with `FD_CLOEXEC` so `adddup2`
    // always runs with `oldfd != newfd`.
    let duped =
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, HANDOVER_CHILD_FD + 1) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duped` is a newly created descriptor returned by `F_DUPFD_CLOEXEC`.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

fn is_handoff_env_key(key: &str, legacy_prefix: Option<&str>) -> bool {
    const SUFFIXES: &[&str] = &[
        "READY_FD",
        "WAIT_FD",
        "PREV_PID",
        "WARMED",
        "STDERR_PIPE",
        "HANDOVER_FD",
    ];
    if matches!(
        key,
        "RUNE_RELAUNCH_AFTER"
            | "RUNE_INSTANCE_HANDED"
            | "RUNE_OPEN_INACTIVE"
            | "__CFBundleIdentifier"
            | ENV_LEGACY_PREFIX
            | ENV_EXCLUDED_SIBLINGS
            | ENV_GUI_EXES
            | ENV_LAUNCH_MODE
            | super::warm::ENV_WARM_DYLIB_PREFIX
            | super::warm::ENV_WARM_FONTS
            | super::warm::ENV_WARM_DATA_FILES
            | super::warm::ENV_WARM_DISABLE_ENV_VARS
            | crate::apply::CLICK_EPOCH_US_ENV
            | crate::apply::VERIFY_QUICK_US_ENV
    ) {
        return true;
    }
    #[cfg(feature = "privileged-helper")]
    if super::privileged::is_privileged_env_key(key) {
        return true;
    }
    if key
        .strip_prefix("RUNE_UPDATE_")
        .is_some_and(|r| SUFFIXES.contains(&r))
    {
        return true;
    }
    legacy_prefix
        .map(|p| p.trim_end_matches('_'))
        .filter(|p| !p.is_empty())
        .is_some_and(|prefix| {
            key.strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('_'))
                .is_some_and(|r| SUFFIXES.contains(&r))
        })
}

/// Builds the scrubbed `envp` vector for `posix_spawn`, dual-emitting `RUNE_UPDATE_*` and
/// optional `<legacy_env_prefix>_*` per `R-01`.
pub fn build_envp(plan: &SpawnPlan<'_>) -> Vec<CString> {
    build_envp_from(plan, std::env::vars_os())
}

fn build_envp_from(
    plan: &SpawnPlan<'_>,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<CString> {
    let legacy = plan
        .legacy_env_prefix
        .map(|p| p.trim_end_matches('_'))
        .filter(|p| !p.is_empty() && *p != CANONICAL_ENV_PREFIX);
    let mut env: Vec<CString> = Vec::new();
    for (k, v) in vars {
        if k.to_str().is_some_and(|ks| is_handoff_env_key(ks, legacy)) {
            continue;
        }
        let mut entry = Vec::with_capacity(k.as_bytes().len() + 1 + v.as_bytes().len());
        entry.extend_from_slice(k.as_bytes());
        entry.push(b'=');
        entry.extend_from_slice(v.as_bytes());
        if let Ok(cstr) = CString::new(entry) {
            env.push(cstr);
        }
    }
    let mut push_kv = |kv: String| {
        if let Ok(cstr) = CString::new(kv) {
            env.push(cstr);
        }
    };
    push_kv(format!("{CANONICAL_ENV_PREFIX}_READY_FD={READY_CHILD_FD}"));
    if plan.wait_pid != 0 {
        push_kv(format!("{CANONICAL_ENV_PREFIX}_PREV_PID={}", plan.wait_pid));
    }
    if plan.warmed {
        push_kv(format!("{CANONICAL_ENV_PREFIX}_WARMED=1"));
    }
    if let Some(prefix) = legacy {
        push_kv(format!("{prefix}_READY_FD={READY_CHILD_FD}"));
        if plan.wait_pid != 0 {
            push_kv(format!("{prefix}_PREV_PID={}", plan.wait_pid));
        }
        if plan.warmed {
            push_kv(format!("{prefix}_WARMED=1"));
        }
    }
    if plan.no_activate {
        push_kv("RUNE_OPEN_INACTIVE=1".to_owned());
    }
    env
}

fn configure_attr() -> io::Result<SpawnAttr> {
    let mut attr = SpawnAttr::new()?;
    let flags: libc::c_short = POSIX_SPAWN_SETSID
        | (libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short)
        | (libc::POSIX_SPAWN_SETSIGDEF as libc::c_short)
        | (libc::POSIX_SPAWN_SETSIGMASK as libc::c_short);
    // SAFETY: `attr.0` is initialized by `posix_spawnattr_init`.
    let rc = unsafe { libc::posix_spawnattr_setflags(&mut attr.0, flags) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    // SAFETY: `sigset_t` is a plain integer bitmask initialized by `sigemptyset`/`sigfillset`.
    let (empty_mask, default_sigs): (libc::sigset_t, libc::sigset_t) = unsafe {
        let mut e: libc::sigset_t = std::mem::zeroed();
        let mut d: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut e);
        libc::sigfillset(&mut d);
        (e, d)
    };
    // SAFETY: `attr.0`, `empty_mask`, and `default_sigs` are valid initialized values.
    unsafe {
        let rc = libc::posix_spawnattr_setsigmask(&mut attr.0, &empty_mask);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let rc = libc::posix_spawnattr_setsigdefault(&mut attr.0, &default_sigs);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let _ = libc::posix_spawnattr_set_qos_class_np(
            &mut attr.0,
            libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
        );
        let sym = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"responsibility_spawnattrs_setdisclaim".as_ptr(),
        );
        if !sym.is_null() {
            let set_disclaim =
                std::mem::transmute::<*mut libc::c_void, ResponsibilitySetDisclaimFn>(sym);
            let _ = set_disclaim(&mut attr.0, 1);
        }
    }
    Ok(attr)
}

fn configure_actions(write_fd: RawFd, handover_fd: Option<RawFd>) -> io::Result<SpawnActions> {
    let mut actions = SpawnActions::new()?;
    // SAFETY: `actions.0` is initialized; static C paths and live `write_fd != READY_CHILD_FD`.
    unsafe {
        for rc in [
            posix_spawn_file_actions_addchdir_np(&mut actions.0, c"/".as_ptr()),
            libc::posix_spawn_file_actions_addopen(
                &mut actions.0,
                0,
                c"/dev/null".as_ptr(),
                libc::O_RDONLY,
                0,
            ),
            libc::posix_spawn_file_actions_addopen(
                &mut actions.0,
                1,
                c"/dev/null".as_ptr(),
                libc::O_WRONLY,
                0,
            ),
            libc::posix_spawn_file_actions_addopen(
                &mut actions.0,
                2,
                c"/dev/null".as_ptr(),
                libc::O_WRONLY,
                0,
            ),
            libc::posix_spawn_file_actions_adddup2(&mut actions.0, write_fd, READY_CHILD_FD),
        ] {
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
        }
        if let Some(hfd) = handover_fd {
            let rc = libc::posix_spawn_file_actions_adddup2(&mut actions.0, hfd, HANDOVER_CHILD_FD);
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
        }
    }
    Ok(actions)
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_spawn_fault() -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::AfterSwapBeforeSpawn) {
        return Some(msg);
    }
    if let Some(FaultAction::Fail(msg)) =
        check_site(&FaultSite::Custom(FAULT_MAC_POSIX_SPAWN_ERROR.to_owned()))
    {
        return Some(msg);
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_spawn_fault() -> Option<String> {
    None
}

/// Spawns `dest/<exe_rel>` directly via `posix_spawn` and prepares its `kqueue` readiness monitor.
pub fn spawn_direct(plan: &SpawnPlan<'_>) -> Result<(SpawnedChild, ReadyPipe), SpawnError> {
    spawn_direct_with_handover(plan, None)
}

/// Like [`spawn_direct`], optionally passing `handover_fd` as [`HANDOVER_CHILD_FD`] and setting
/// `RUNE_UPDATE_HANDOVER_FD`.
pub(super) fn spawn_direct_with_handover(
    plan: &SpawnPlan<'_>,
    handover_fd: Option<RawFd>,
) -> Result<(SpawnedChild, ReadyPipe), SpawnError> {
    if let Some(err) = check_spawn_fault() {
        return Err(SpawnError::from(format!(
            "injected posix_spawn fault: {err}"
        )));
    }
    let exe_path = normalize_bundle_path(&plan.dest.join(plan.exe_rel));
    let exe_c = CString::new(exe_path.as_os_str().as_bytes())
        .map_err(|_| SpawnError::from("executable path contains NUL".to_owned()))?;
    let mut argv_storage = Vec::with_capacity(plan.args.len() + 1);
    argv_storage.push(exe_c.clone());
    for arg in plan.args {
        if !arg.to_str().is_some_and(|s| s.starts_with("-psn_"))
            && let Ok(c) = CString::new(arg.as_bytes())
        {
            argv_storage.push(c);
        }
    }
    let mut argv_ptrs: Vec<*mut libc::c_char> =
        argv_storage.iter().map(|s| s.as_ptr().cast_mut()).collect();
    argv_ptrs.push(std::ptr::null_mut());
    let mut envp_storage = build_envp(plan);
    if handover_fd.is_some()
        && let Ok(c) = CString::new(format!(
            "{}={HANDOVER_CHILD_FD}",
            rune_core::handover::HANDOVER_FD_ENV
        ))
    {
        envp_storage.push(c);
    }
    let mut envp_ptrs: Vec<*mut libc::c_char> =
        envp_storage.iter().map(|s| s.as_ptr().cast_mut()).collect();
    envp_ptrs.push(std::ptr::null_mut());

    let (read_fd, write_fd) = create_ready_pipe().map_err(|e| format!("ready pipe failed: {e}"))?;
    let attr = configure_attr().map_err(|e| format!("posix_spawnattr failed: {e}"))?;
    let actions = configure_actions(write_fd.as_raw_fd(), handover_fd)
        .map_err(|e| format!("posix_spawn_file_actions failed: {e}"))?;

    let mut child_pid: libc::pid_t = 0;
    // SAFETY: `exe_c`, `actions.0`, `attr.0`, `argv_ptrs`, and `envp_ptrs` stay valid and NULL-terminated.
    let rc = unsafe {
        libc::posix_spawn(
            &mut child_pid,
            exe_c.as_ptr(),
            &actions.0,
            &attr.0,
            argv_ptrs.as_ptr(),
            envp_ptrs.as_ptr(),
        )
    };
    drop(write_fd);
    drop(actions);
    drop(attr);
    if rc != 0 {
        return Err(SpawnError::from(format!(
            "posix_spawn failed: {}",
            io::Error::from_raw_os_error(rc)
        )));
    }

    let mut child = SpawnedChild::direct(child_pid);
    // SAFETY: `kqueue(2)` returns a new file descriptor or -1.
    let kq_raw = unsafe { libc::kqueue() };
    if kq_raw < 0 {
        let err = io::Error::last_os_error();
        let unreaped_pid = (!terminate_and_reap(&mut child)).then_some(child.pid);
        return Err(SpawnError {
            message: format!("kqueue failed: {err}"),
            unreaped_pid,
        });
    }
    // SAFETY: `kq_raw >= 0` is a newly created kqueue descriptor owned here.
    let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
    let read_ev = kevent_entry(
        read_fd.as_raw_fd() as libc::uintptr_t,
        libc::EVFILT_READ,
        libc::EV_ADD,
        0,
    );
    // SAFETY: `kq` is open and `&read_ev` points to one initialized `kevent`.
    if unsafe {
        libc::kevent(
            kq.as_raw_fd(),
            &read_ev,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    } < 0
    {
        let err = io::Error::last_os_error();
        let unreaped_pid = (!terminate_and_reap(&mut child)).then_some(child.pid);
        return Err(SpawnError {
            message: format!("kevent(EVFILT_READ) failed: {err}"),
            unreaped_pid,
        });
    }
    let proc_ev = kevent_entry(
        child_pid as libc::uintptr_t,
        libc::EVFILT_PROC,
        libc::EV_ADD | libc::EV_ONESHOT,
        libc::NOTE_EXIT,
    );
    // SAFETY: `kq` is open and `&proc_ev` points to one initialized `kevent`.
    let child_exited = unsafe {
        libc::kevent(
            kq.as_raw_fd(),
            &proc_ev,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    } < 0
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);

    Ok((
        child,
        ReadyPipe {
            read_fd,
            kq,
            child_exited,
            saw_main: false,
            saw_ready: false,
            main_timeout: plan.main_timeout,
            first_frame_timeout: plan.first_frame_timeout,
            spawned_at: now(),
        },
    ))
}

enum PipeDrain {
    Progressed,
    Eof,
    WouldBlock,
    Err(io::Error),
}

fn drain_pipe(pipe: &mut ReadyPipe) -> PipeDrain {
    let mut buf = [0u8; 32];
    let mut progressed = false;
    loop {
        // SAFETY: `pipe.read_fd` is an open non-blocking pipe read end and `buf` is writable.
        let n = unsafe { libc::read(pipe.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            for &b in &buf[..n as usize] {
                if b == b'M' && !pipe.saw_main {
                    pipe.saw_main = true;
                    progressed = true;
                } else if b == b'R' {
                    pipe.saw_main = true;
                    pipe.saw_ready = true;
                    return PipeDrain::Progressed;
                }
            }
            if progressed {
                return PipeDrain::Progressed;
            }
            continue;
        }
        if n == 0 {
            return if progressed {
                PipeDrain::Progressed
            } else {
                PipeDrain::Eof
            };
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => {
                return if progressed {
                    PipeDrain::Progressed
                } else {
                    PipeDrain::WouldBlock
                };
            }
            _ => return PipeDrain::Err(err),
        }
    }
}

/// Waits on `kqueue` for `'M'` (`enter_main`) before `pipe.main_timeout`.
pub fn wait_for_main(child: &mut SpawnedChild, pipe: &mut ReadyPipe) -> Result<(), String> {
    if pipe.saw_main {
        Ok(())
    } else {
        wait_for_stage(child, pipe, false)
    }
}

/// Waits on `kqueue` for `'R'` (Frame-1 ready) before `pipe.first_frame_timeout`.
pub fn wait_for_first_frame(child: &mut SpawnedChild, pipe: &mut ReadyPipe) -> Result<(), String> {
    if pipe.saw_ready {
        Ok(())
    } else {
        wait_for_stage(child, pipe, true)
    }
}

fn wait_for_stage(
    child: &mut SpawnedChild,
    pipe: &mut ReadyPipe,
    waiting_frame: bool,
) -> Result<(), String> {
    let stage_start = if waiting_frame {
        now()
    } else {
        pipe.spawned_at
    };
    let timeout = if waiting_frame {
        pipe.first_frame_timeout
    } else {
        pipe.main_timeout
    };
    loop {
        match drain_pipe(pipe) {
            PipeDrain::Progressed
                if (!waiting_frame && pipe.saw_main) || (waiting_frame && pipe.saw_ready) =>
            {
                return Ok(());
            }
            PipeDrain::Progressed | PipeDrain::WouldBlock => {}
            PipeDrain::Eof => {
                return Err(reap_or_terminate(
                    child,
                    "readiness pipe closed unexpectedly",
                ));
            }
            PipeDrain::Err(e) => {
                return Err(reap_or_terminate(
                    child,
                    &format!("readiness pipe error: {e}"),
                ));
            }
        }
        if pipe.child_exited {
            return Err(reap_or_terminate(
                child,
                "child exited before signaling readiness",
            ));
        }
        let elapsed = now().saturating_duration_since(stage_start);
        if elapsed >= timeout {
            let reaped = terminate_and_reap(child);
            let label = if waiting_frame {
                "first frame"
            } else {
                "main entry"
            };
            let mut msg = format!(
                "timed out after {}ms waiting for {label}",
                timeout.as_millis()
            );
            if !reaped {
                msg.push_str(&format!(
                    " (child pid {} did not confirm termination after SIGKILL)",
                    child.pid
                ));
            }
            return Err(msg);
        }
        let rem = timeout.saturating_sub(elapsed);
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` array is valid as an out-parameter for `kevent(2)`.
        let mut out: [libc::kevent; 2] = unsafe { std::mem::zeroed() };
        // SAFETY: `pipe.kq` is open and `out` has capacity 2 with valid timeout pointer `&ts`.
        let n = unsafe {
            libc::kevent(
                pipe.kq.as_raw_fd(),
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                2,
                &ts,
            )
        };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            let err = io::Error::last_os_error();
            return Err(terminate_with_detail(
                child,
                format!("kqueue wait failed: {err}"),
            ));
        }
        for ev in &out[..n as usize] {
            if ev.filter == libc::EVFILT_PROC {
                pipe.child_exited = true;
            }
        }
    }
}

fn kevent_entry(ident: libc::uintptr_t, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident,
        filter,
        flags,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;
    use std::time::Duration;

    use super::{SpawnPlan, build_envp_from, is_handoff_env_key};

    fn sample_plan(no_activate: bool) -> SpawnPlan<'static> {
        SpawnPlan {
            dest: Path::new("/Applications/Demo.app"),
            exe_rel: Path::new("Contents/MacOS/demo"),
            args: &[],
            wait_pid: 100,
            no_activate,
            warmed: false,
            legacy_env_prefix: None,
            main_timeout: Duration::from_secs(5),
            first_frame_timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn handoff_env_scrubs_update_telemetry_keys() {
        assert!(is_handoff_env_key(crate::apply::CLICK_EPOCH_US_ENV, None));
        assert!(is_handoff_env_key(crate::apply::VERIFY_QUICK_US_ENV, None));
        assert!(is_handoff_env_key("RUNE_OPEN_INACTIVE", None));
        assert!(!is_handoff_env_key("PATH", None));
    }

    #[test]
    fn build_envp_scrubs_inherited_open_inactive_on_active_relaunch() {
        let inherited = [
            (OsString::from("PATH"), OsString::from("/usr/bin")),
            (OsString::from("RUNE_OPEN_INACTIVE"), OsString::from("1")),
        ];
        let active: Vec<String> = build_envp_from(&sample_plan(false), inherited.clone())
            .into_iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect();
        assert!(active.contains(&"PATH=/usr/bin".to_owned()));
        assert!(!active.iter().any(|kv| kv.starts_with("RUNE_OPEN_INACTIVE=")));

        let inactive: Vec<String> = build_envp_from(&sample_plan(true), inherited)
            .into_iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            inactive
                .iter()
                .filter(|kv| kv.starts_with("RUNE_OPEN_INACTIVE="))
                .count(),
            1,
        );
        assert!(inactive.contains(&"RUNE_OPEN_INACTIVE=1".to_owned()));
    }
}
