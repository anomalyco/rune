//! AppKit / Launch Services helpers for macOS update handoff:
//!
//! - `current_app_is_active`: focus probe used before handoff.
//! - `drain_prev_pid_asn`: fast `NSRunningApplication` check invoked before event-loop start so
//!   pinned "Keep in Dock" tiles attach cleanly with zero duplicate Dock icon.
//! - `ls_register_bundle`: off-critical-path `LSRegisterURL` refresh.
//! - `drain_launch_services` + `open_bundle_retrying`: `NSWorkspace` fallback and rollback launch
//!   path.
//! - `verify_pid_survives`: `kqueue(EVFILT_PROC, NOTE_EXIT | NOTE_EXITSTATUS)` 500 ms survival
//!   check for `NSWorkspace` fallback launches.

#![allow(unsafe_code)]

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSError, NSString, NSURL};
use rune_core::time::now;

use crate::tx::macos as tx_mac;

const ASN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const PREV_PID_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const ASN_DRAIN_POLL: Duration = Duration::from_millis(2);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_RETRY_DELAYS_MS: [u64; 4] = [40, 80, 120, 150];
const PROC_ALL_PIDS: u32 = 1;
const SIBLING_EXIT_TIMEOUT: Duration = Duration::from_millis(250);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRunInMode(
        mode: *const c_void,
        seconds: f64,
        return_after_source_handled: u8,
    ) -> i32;
    fn CFRunLoopWakeUp(rl: *mut c_void);
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

/// Whether the running app currently holds OS focus (thread-safe via `NSRunningApplication`).
pub fn current_app_is_active() -> bool {
    autoreleasepool(|_| NSRunningApplication::currentApplication().isActive())
}

/// Waits briefly for Launch Services to retire `prev_pid`'s ASN before AppKit registers the
/// replacement process, preserving pinned "Keep in Dock" tiles without duplicate Dock icons.
pub fn drain_prev_pid_asn(prev_pid: u32) {
    if prev_pid == 0 || prev_pid == std::process::id() {
        return;
    }
    let start = now();
    loop {
        let still_registered = autoreleasepool(|_| {
            // SAFETY: `runningApplicationWithProcessIdentifier:` returns nil or a live
            // `NSRunningApplication` for `prev_pid`.
            let app: Option<Retained<NSRunningApplication>> = unsafe {
                msg_send![
                    class!(NSRunningApplication),
                    runningApplicationWithProcessIdentifier: prev_pid as i32
                ]
            };
            app.is_some()
        });
        if !still_registered {
            return;
        }
        let elapsed = now().saturating_duration_since(start);
        if elapsed >= PREV_PID_DRAIN_TIMEOUT {
            return;
        }
        let rem = PREV_PID_DRAIN_TIMEOUT.saturating_sub(elapsed);
        let step = rem.as_secs_f64().min(ASN_DRAIN_POLL.as_secs_f64());
        // SAFETY: advances the run loop in default mode for up to 2 ms so Launch Services
        // notifications can retire `prev_pid`'s ASN entry.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}

pub fn normalize_bundle_path(path: &Path) -> PathBuf {
    tx_mac::normalize_bundle_path(path)
}

/// Drains residual Launch Services ASN entries for `wait_pid` and any stale sibling registered at
/// the same bundle URL using `NSRunningApplication`/`NSWorkspace` in-process with 2 ms polling
/// bounded to 500 ms.
pub fn drain_launch_services(
    wait_pid: u32,
    dest: &Path,
    exe_rel: &Path,
    gui_exe_names: &[String],
    excluded_sibling_binaries: &[String],
) {
    let target = normalize_bundle_path(dest);
    let dest_exe = normalize_bundle_path(&dest.join(exe_rel));
    let dest_macos = target.join("Contents/MacOS");
    let self_pid = std::process::id() as i32;
    let start = now();
    let mut signalled = false;

    loop {
        let (wait_still_registered, siblings) = autoreleasepool(|_| {
            let wait_app: Option<Retained<NSRunningApplication>> = if wait_pid != 0 {
                // SAFETY: `runningApplicationWithProcessIdentifier:` returns nil or a live
                // `NSRunningApplication` for `wait_pid`.
                unsafe {
                    msg_send![
                        class!(NSRunningApplication),
                        runningApplicationWithProcessIdentifier: wait_pid as i32
                    ]
                }
            } else {
                None
            };
            let workspace = NSWorkspace::sharedWorkspace();
            // SAFETY: `runningApplications` returns a live `NSArray<NSRunningApplication>`.
            let apps: Retained<NSArray<NSRunningApplication>> =
                unsafe { msg_send![&*workspace, runningApplications] };
            let mut matching_pids = Vec::new();
            for app in apps.iter() {
                // SAFETY: standard `NSRunningApplication` accessors.
                let spid: i32 = unsafe { msg_send![&*app, processIdentifier] };
                if spid <= 0 || spid == self_pid || spid == wait_pid as i32 {
                    continue;
                }
                // SAFETY: `bundleURL` returns nil or a live `NSURL`.
                let url: Option<Retained<NSURL>> = unsafe { msg_send![&*app, bundleURL] };
                let Some(url) = url else { continue };
                // SAFETY: `path` returns nil or a live `NSString`.
                let path: Option<Retained<NSString>> = unsafe { msg_send![&*url, path] };
                let Some(path) = path else { continue };
                if normalize_bundle_path(Path::new(&path.to_string())) == target
                    && is_swept_gui_pid(
                        spid,
                        &dest_exe,
                        None,
                        &dest_macos,
                        None,
                        gui_exe_names,
                        excluded_sibling_binaries,
                    )
                {
                    matching_pids.push(spid);
                }
            }
            (wait_app.is_some(), matching_pids)
        });

        if !wait_still_registered && siblings.is_empty() {
            return;
        }
        if !signalled && !siblings.is_empty() {
            for spid in siblings {
                // SAFETY: terminating a stale sibling process owned by this user at the swapped bundle path.
                unsafe { libc::kill(spid, libc::SIGTERM) };
            }
            signalled = true;
        }
        let elapsed = now().saturating_duration_since(start);
        if elapsed >= ASN_DRAIN_TIMEOUT {
            return;
        }
        let rem = ASN_DRAIN_TIMEOUT.saturating_sub(elapsed);
        let step = rem.as_secs_f64().min(ASN_DRAIN_POLL.as_secs_f64());
        // SAFETY: advances the run loop in default mode for up to 2 ms so `NSWorkspace`
        // refreshes its `runningApplications` snapshot.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}

/// Refreshes Launch Services registration for `dest` via `LSRegisterURL(url, 1)`.
pub fn ls_register_bundle(dest: &Path) -> i32 {
    tx_mac::ls_register_url(dest)
}

/// Verifies an `NSWorkspace`-launched replacement process survives `window` (or exits cleanly
/// with status `0`) via `kqueue(EVFILT_PROC, NOTE_EXIT | NOTE_EXITSTATUS)`.
pub fn verify_pid_survives(pid: i32, window: Duration) -> Result<(), String> {
    if pid <= 0 {
        return Err(format!("invalid replacement pid {pid}"));
    }
    let start = now();
    // SAFETY: `kqueue(2)` returns a new file descriptor or -1.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        while now().saturating_duration_since(start) < window {
            if pid_gone(pid as u32) {
                return Err(format!("pid {pid} exited before survival check completed"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        return if pid_gone(pid as u32) {
            Err(format!("pid {pid} exited before survival check completed"))
        } else {
            Ok(())
        };
    }

    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT | libc::NOTE_EXITSTATUS,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is an open kqueue fd and `&change` points to one initialized `kevent`.
    let reg = unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if reg < 0 {
        let err = io::Error::last_os_error();
        // SAFETY: `kq` is an open file descriptor owned by this function.
        unsafe { libc::close(kq) };
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Err(format!("pid {pid} exited immediately after launch"));
        }
        return Err(format!("could not monitor replacement pid {pid}: {err}"));
    }

    let outcome = loop {
        let elapsed = now().saturating_duration_since(start);
        if elapsed >= window {
            break if pid_gone(pid as u32) {
                Err(format!("pid {pid} exited without status during startup"))
            } else {
                Ok(())
            };
        }
        let rem = window.saturating_sub(elapsed);
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` is valid as an out-parameter for `kevent(2)`.
        let mut out: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is valid; `out` and `ts` are valid pointers for one event with timeout.
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &ts) };
        if n > 0 {
            if (out.fflags & libc::NOTE_EXITSTATUS) != 0 {
                let status = out.data as libc::c_int;
                if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                    break Ok(());
                }
                if libc::WIFSIGNALED(status) {
                    break Err(format!(
                        "pid {pid} crashed during startup (signal {})",
                        libc::WTERMSIG(status)
                    ));
                }
                if libc::WIFEXITED(status) {
                    break Err(format!(
                        "pid {pid} exited during startup (exit code {})",
                        libc::WEXITSTATUS(status)
                    ));
                }
                break Err(format!(
                    "pid {pid} exited abnormally during startup (status {status})"
                ));
            }
            break Err(format!(
                "pid {pid} exited during startup with unknown status"
            ));
        }
        if n == 0 {
            continue;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break Err(format!(
            "kqueue survival wait failed: {}",
            io::Error::last_os_error()
        ));
    };

    // SAFETY: `kq` is an open file descriptor closed once here.
    unsafe { libc::close(kq) };
    outcome
}

fn pid_gone(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

struct WakeRunLoop(*mut c_void);
// SAFETY: `CFRunLoopRef` is reference-counted and `CFRunLoopWakeUp`/`CFRelease` are thread-safe.
unsafe impl Send for WakeRunLoop {}
// SAFETY: `CFRunLoopWakeUp` is documented thread-safe by Apple.
unsafe impl Sync for WakeRunLoop {}

impl WakeRunLoop {
    fn current() -> Self {
        // SAFETY: `CFRunLoopGetCurrent` returns the thread's non-null run loop; `CFRetain`
        // balances `CFRelease` in `Drop`.
        let rl = unsafe {
            let cur = CFRunLoopGetCurrent();
            CFRetain(cur.cast_const());
            cur
        };
        Self(rl)
    }

    fn wake(&self) {
        // SAFETY: `self.0` is a retained live `CFRunLoopRef`.
        unsafe { CFRunLoopWakeUp(self.0) };
    }
}

impl Drop for WakeRunLoop {
    fn drop(&mut self) {
        // SAFETY: balances the `CFRetain` in `WakeRunLoop::current`.
        unsafe { CFRelease(self.0.cast_const()) };
    }
}

enum OpenError {
    WrongBundle { pid: i32, actual_path: PathBuf },
    Failed(String),
}

impl OpenError {
    fn into_message(self) -> String {
        match self {
            Self::WrongBundle { pid, actual_path } => format!(
                "Launch Services activated wrong bundle at {} (pid {pid})",
                actual_path.display()
            ),
            Self::Failed(msg) => msg,
        }
    }
}

/// Opens `dest` via `NSWorkspace.openApplicationAtURL`, verifying the launched bundle URL matches
/// `dest` (retrying with `createsNewApplicationInstance=YES` if Launch Services activated a
/// different bundle) and retrying across transient Launch Services re-indexing delays.
pub fn open_bundle_retrying(
    dest: &Path,
    args: &[OsString],
    activate: bool,
    wait_pid: u32,
    log: &dyn Fn(&str),
) -> Result<i32, String> {
    let mut create_new = false;
    let attempt = |create_new: &mut bool| -> Result<i32, OpenError> {
        match open_bundle_once(dest, args, activate, *create_new, wait_pid) {
            Ok(pid) => Ok(pid),
            Err(OpenError::WrongBundle { pid, actual_path }) if !*create_new => {
                log(&format!(
                    "NSWorkspace activated wrong bundle {} (pid {pid}) instead of {}; retrying with createsNewApplicationInstance=YES",
                    actual_path.display(),
                    dest.display(),
                ));
                *create_new = true;
                open_bundle_once(dest, args, activate, true, wait_pid)
            }
            Err(e) => Err(e),
        }
    };

    let mut last_err = match attempt(&mut create_new) {
        Ok(pid) => return Ok(pid),
        Err(e) => e,
    };
    for delay_ms in OPEN_RETRY_DELAYS_MS {
        std::thread::sleep(Duration::from_millis(delay_ms));
        ls_register_bundle(dest);
        match attempt(&mut create_new) {
            Ok(pid) => return Ok(pid),
            Err(e) => last_err = e,
        }
    }
    Err(last_err.into_message())
}

fn open_bundle_once(
    dest: &Path,
    args: &[OsString],
    activate: bool,
    create_new: bool,
    wait_pid: u32,
) -> Result<i32, OpenError> {
    let path_str = dest
        .to_str()
        .ok_or_else(|| OpenError::Failed("bundle path is not valid UTF-8".to_owned()))?;
    let expected_target = normalize_bundle_path(dest);
    let self_pid = std::process::id() as i32;
    let (tx, rx) = mpsc::sync_channel::<Result<i32, OpenError>>(1);
    let reply = Arc::new(Mutex::new(Some(tx)));
    let wake_rl = Arc::new(WakeRunLoop::current());

    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), true);
        let workspace = NSWorkspace::sharedWorkspace();
        let config = NSWorkspaceOpenConfiguration::configuration();
        // SAFETY: standard macOS 10.15+ `NSWorkspaceOpenConfiguration` property setters.
        unsafe {
            let _: () =
                msg_send![&*config, setCreatesNewApplicationInstance: Bool::new(create_new)];
            let _: () = msg_send![&*config, setActivates: Bool::new(activate)];
        }
        if !args.is_empty() {
            let ns_args: Vec<Retained<NSString>> = args
                .iter()
                .map(|a| NSString::from_str(&a.to_string_lossy()))
                .collect();
            let array = NSArray::from_retained_slice(&ns_args);
            // SAFETY: `setArguments:` copies the `NSArray<NSString *>`.
            unsafe {
                let _: () = msg_send![&*config, setArguments: &*array];
            }
        }
        let done_reply = reply.clone();
        let done_rl = wake_rl.clone();
        let done =
            block2::RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
                let outcome = autoreleasepool(|_| {
                    // SAFETY: AppKit passes null or a live `NSError` pointer for this callback.
                    if let Some(err) = unsafe { error.as_ref() } {
                        Err(OpenError::Failed(err.localizedDescription().to_string()))
                    // SAFETY: AppKit passes null or a live `NSRunningApplication` pointer for this callback.
                    } else if let Some(running) = unsafe { app.as_ref() } {
                        // SAFETY: `processIdentifier` is a plain `pid_t` getter on a live object.
                        let pid: i32 = unsafe { msg_send![running, processIdentifier] };
                        if pid <= 0 {
                            Err(OpenError::Failed(
                                "Launch Services returned an application with no valid PID"
                                    .to_owned(),
                            ))
                        } else if pid == self_pid || (wait_pid != 0 && pid == wait_pid as i32) {
                            Err(OpenError::Failed(format!(
                                "Launch Services returned stale/self PID {pid}"
                            )))
                        } else {
                            // SAFETY: `bundleURL` returns nil or a live `NSURL`.
                            let url: Option<Retained<NSURL>> =
                                unsafe { msg_send![running, bundleURL] };
                            let actual_path = url.and_then(|u| {
                                // SAFETY: `path` returns nil or a live `NSString`.
                                let path: Option<Retained<NSString>> =
                                    unsafe { msg_send![&*u, path] };
                                path.map(|p| normalize_bundle_path(Path::new(&p.to_string())))
                            });
                            match actual_path {
                                Some(actual_path) if actual_path == expected_target => Ok(pid),
                                Some(actual_path) => {
                                    Err(OpenError::WrongBundle { pid, actual_path })
                                }
                                None => Err(OpenError::Failed(format!(
                                    "Launch Services returned pid {pid} with no bundle URL"
                                ))),
                            }
                        }
                    } else {
                        Err(OpenError::Failed(
                            "Launch Services returned neither an application nor an error"
                                .to_owned(),
                        ))
                    }
                });
                if let Ok(mut slot) = done_reply.lock()
                    && let Some(sender) = slot.take()
                {
                    sender.send(outcome).ok();
                }
                done_rl.wake();
            });
        // SAFETY: `openApplicationAtURL:configuration:completionHandler:` copies `done` and invokes
        // it once Launch Services completes or fails the launch.
        unsafe {
            let _: () = msg_send![
                &*workspace,
                openApplicationAtURL: &*url,
                configuration: &*config,
                completionHandler: &*done
            ];
        }
    });

    let start = now();
    loop {
        match rx.try_recv() {
            Ok(outcome) => return outcome,
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(OpenError::Failed(
                    "Launch Services callback dropped without result".to_owned(),
                ));
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let elapsed = now().saturating_duration_since(start);
        if elapsed >= OPEN_TIMEOUT {
            return Err(OpenError::Failed(
                "timed out waiting for NSWorkspace openApplicationAtURL".to_owned(),
            ));
        }
        let rem = OPEN_TIMEOUT.saturating_sub(elapsed);
        let step = rem.as_secs_f64().min(0.05);
        // SAFETY: runs the current thread's run loop in default mode for up to 50 ms so callbacks
        // dispatched to XPC queues or the main run loop complete promptly.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1) };
    }
}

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
fn is_swept_gui_pid(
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
