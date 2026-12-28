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

use std::ffi::{OsString, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_core::time::now;
use rune_objc::app_kit::{
    NSApplication, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use rune_objc::foundation::{NSArray, NSError, NSThread, NSURL};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, msg_send};

use crate::tx::macos as tx_mac;

use super::siblings::is_swept_gui_pid;
pub use super::siblings::terminate_stale_siblings;

const ASN_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const PREV_PID_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const ASN_DRAIN_POLL: Duration = Duration::from_millis(2);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_RETRY_DELAYS_MS: [u64; 4] = [40, 80, 120, 150];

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

const YIELD_ACTIVATION_TIMEOUT: Duration = Duration::from_millis(100);

#[link(name = "AppKit", kind = "framework")]
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    static NSApp: *mut AnyObject;
}

#[link(name = "System", kind = "dylib")]
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(
        queue: *const u8,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// Whether the running app currently holds OS focus (thread-safe via `NSRunningApplication`).
pub fn current_app_is_active() -> bool {
    autoreleasepool(|| NSRunningApplication::current_application().is_active())
}

/// Yields macOS 14+ cooperative activation to `bundle_id` before an active relaunch exits.
///
/// Safe to call from any thread: runs inline on the main thread, or dispatches onto the main queue
/// with a bounded wait so a blocked or headless main thread never deadlocks. Does nothing when
/// `bundle_id` is empty, `NSApp` has not been initialized, the app is not active, or the OS
/// predates macOS 14.
pub fn yield_activation_to_bundle(bundle_id: &str) {
    if bundle_id.is_empty() {
        return;
    }
    if NSThread::is_main_thread() {
        // SAFETY: Verified main-thread execution above.
        unsafe { yield_activation_on_main(bundle_id) };
        return;
    }

    struct YieldCtx {
        bundle_id: String,
        done: mpsc::SyncSender<()>,
    }

    extern "C" fn run_yield(raw: *mut c_void) {
        // SAFETY: `raw` is the uniquely owned `Box<YieldCtx>` handed to `dispatch_async_f` below,
        // delivered on the main queue (main thread).
        let ctx = unsafe { Box::from_raw(raw.cast::<YieldCtx>()) };
        // SAFETY: `dispatch_async_f` on `_dispatch_main_q` executes on the macOS main thread.
        unsafe { yield_activation_on_main(&ctx.bundle_id) };
        ctx.done.send(()).ok();
    }

    let (tx, rx) = mpsc::sync_channel(1);
    let ctx = Box::into_raw(Box::new(YieldCtx {
        bundle_id: bundle_id.to_owned(),
        done: tx,
    }));
    // SAFETY: `_dispatch_main_q` is libdispatch's process-wide main queue; `run_yield` takes
    // exclusive ownership of `ctx` and never unwinds across the C ABI.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ctx.cast::<c_void>(), run_yield) };
    rx.recv_timeout(YIELD_ACTIVATION_TIMEOUT).ok();
}

/// # Safety
///
/// Must be called on the macOS main thread.
unsafe fn yield_activation_on_main(bundle_id: &str) {
    // SAFETY: Caller guarantees main-thread execution; reading `NSApp` checks whether AppKit has
    // already initialized `NSApplication` without instantiating it in headless CLI tools or tests.
    let raw: *mut AnyObject = unsafe { (&raw const NSApp).read() };
    if raw.is_null() {
        return;
    }
    autoreleasepool(|| {
        // SAFETY: Caller guarantees main-thread execution and `NSApp` is already initialized.
        let app = unsafe { NSApplication::shared_application() };
        if app.is_active() {
            let _ = app.yield_activation_to_bundle_identifier(&NSString::from_str(bundle_id));
        }
    });
}

/// Waits briefly for Launch Services to retire `prev_pid`'s ASN before AppKit registers the
/// replacement process, preserving pinned "Keep in Dock" tiles without duplicate Dock icons.
pub fn drain_prev_pid_asn(prev_pid: u32) {
    if prev_pid == 0 || prev_pid == std::process::id() {
        return;
    }
    let start = now();
    loop {
        let still_registered = autoreleasepool(|| {
            NSRunningApplication::with_process_identifier(prev_pid as i32).is_some()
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
        let (wait_still_registered, siblings) = autoreleasepool(|| {
            let wait_app = if wait_pid != 0 {
                NSRunningApplication::with_process_identifier(wait_pid as i32)
            } else {
                None
            };
            let workspace = NSWorkspace::shared_workspace();
            // SAFETY: `runningApplications` returns an autoreleased `NSArray<NSRunningApplication>`.
            let apps_raw: *mut NSArray = unsafe { msg_send![&workspace, runningApplications] };
            // SAFETY: `apps_raw` is null or a live `NSArray` returned by `NSWorkspace`.
            let apps = unsafe { Retained::retain_raw(apps_raw) };
            let mut matching_pids = Vec::new();
            if let Some(apps) = apps {
                for idx in 0..apps.count() {
                    let Some(raw_app) = apps.object_at_index(idx) else {
                        continue;
                    };
                    // SAFETY: `NSWorkspace.runningApplications` contains only `NSRunningApplication` items.
                    let app: Retained<NSRunningApplication> = unsafe { raw_app.cast() };
                    let spid = app.process_identifier();
                    if spid <= 0 || spid == self_pid || spid == wait_pid as i32 {
                        continue;
                    }
                    let Some(url) = app.bundle_url() else {
                        continue;
                    };
                    let Some(path) = url.path() else { continue };
                    if normalize_bundle_path(Path::new(&path.to_string_utf8())) == target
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

    autoreleasepool(|| -> Result<(), OpenError> {
        let url = NSURL::file_url_with_path_is_directory(&NSString::from_str(path_str), true)
            .ok_or_else(|| OpenError::Failed("bundle path is not a valid file URL".to_owned()))?;
        let workspace = NSWorkspace::shared_workspace();
        let config = NSWorkspaceOpenConfiguration::configuration();
        config.set_creates_new_application_instance(create_new);
        config.set_activates(activate);
        if !args.is_empty() {
            let ns_args: Vec<NSString> = args
                .iter()
                .map(|a| NSString::from_str(&a.to_string_lossy()))
                .collect();
            let ptrs: Vec<*const AnyObject> = ns_args.iter().map(NSString::as_objc_ptr).collect();
            // SAFETY: `ns_args` owns every `NSString` across this call, so each pointer is valid and non-null.
            let array = unsafe { NSArray::from_ptrs(&ptrs) };
            // SAFETY: `setArguments:` copies the `NSArray<NSString *>`.
            unsafe {
                let _: () = msg_send![&config, setArguments: array.as_ptr()];
            }
        }
        let done_reply = reply.clone();
        let done_rl = wake_rl.clone();
        let done = RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
            let outcome = autoreleasepool(|| {
                // SAFETY: AppKit passes null or a live `NSError` pointer for this callback.
                if let Some(err) = unsafe { error.as_ref() } {
                    Err(OpenError::Failed(
                        err.localized_description().to_string_utf8(),
                    ))
                // SAFETY: AppKit passes null or a live `NSRunningApplication` pointer for this callback.
                } else if let Some(running) = unsafe { app.as_ref() } {
                    let pid = running.process_identifier();
                    if pid <= 0 {
                        Err(OpenError::Failed(
                            "Launch Services returned an application with no valid PID".to_owned(),
                        ))
                    } else if pid == self_pid || (wait_pid != 0 && pid == wait_pid as i32) {
                        Err(OpenError::Failed(format!(
                            "Launch Services returned stale/self PID {pid}"
                        )))
                    } else {
                        let actual_path = running.bundle_url().and_then(|u| {
                            u.path()
                                .map(|p| normalize_bundle_path(Path::new(&p.to_string_utf8())))
                        });
                        match actual_path {
                            Some(actual_path) if actual_path == expected_target => Ok(pid),
                            Some(actual_path) => Err(OpenError::WrongBundle { pid, actual_path }),
                            None => Err(OpenError::Failed(format!(
                                "Launch Services returned pid {pid} with no bundle URL"
                            ))),
                        }
                    }
                } else {
                    Err(OpenError::Failed(
                        "Launch Services returned neither an application nor an error".to_owned(),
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
        // it once Launch Services completes or fails the launch; `done` captures only `'static`,
        // thread-safe state.
        unsafe {
            workspace.open_application_at_url(&url, &config, Some(&*done));
        }
        Ok(())
    })?;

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

#[cfg(test)]
mod tests {
    use super::yield_activation_to_bundle;

    #[test]
    fn yield_activation_is_bounded_noop_without_nsapp() {
        yield_activation_to_bundle("");
        let handle = std::thread::spawn(|| {
            yield_activation_to_bundle("dev.rune.test.relaunch");
        });
        assert!(handle.join().is_ok());
    }
}
