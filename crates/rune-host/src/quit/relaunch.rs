//! Starting the app again after it quits (`Tx::relaunch`, `AppHandle::relaunch`), as Electron's
//! `app.relaunch()` does. Once the event loop has ended for a relaunch (`crate::quit`), this
//! process starts its own executable again with its arguments and working folder, and the new
//! process waits for this one to exit before it goes on ([`wait_for_previous`], from
//! [`single_instance`](crate::single_instance) and the event loop's start), so it finds the
//! app's single-instance claim, files and windows free, as Electron's relauncher waits for the
//! old process. macOS starts an app bundle again through a detached post-exit helper that waits
//! for this process to exit and retire its Launch Services ASN before calling `/usr/bin/open`
//! without `-n`, so Launch Services reuses the Dock tile cleanly instead of duplicating it.

/// The variable that tells a relaunched process the pid it waits for.
#[doc(hidden)] pub const AFTER: &str = "RUNE_RELAUNCH_AFTER";
/// The variable that tells a launch handed on by a quitting process (`spawn_with`) that process's
/// pid: it claims the instance once that one lets go of it, not once it has exited.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub const HANDED: &str = "RUNE_INSTANCE_HANDED";
/// The longest a relaunched process waits for the previous one.
const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The same from the single-instance claim (Windows, [`wait_for_previous_release`]): one that
/// hasn't let go by then is hung, and the claim passes it over; one still quitting answers the
/// claim, which waits for it.
#[cfg(target_os = "windows")]
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Starts this app again, to go on once this process has exited. Errors are logged: the app
/// is quitting either way.
#[doc(hidden)] pub fn spawn() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = start(crate::app::without_relaunch_drops(std::env::args_os().skip(1).collect()), None, AFTER, None) {
        eprintln!("rune: couldn't start the app again: {e}");
    }
}

/// Starts this app with another launch's arguments and optional working directory: a launch that
/// reached this process while it quits (`single_instance`). The new process claims the instance as
/// soon as this one lets go of it (`release_instance`), and starts meanwhile. The launch's
/// activation token (Linux) goes to it as `XDG_ACTIVATION_TOKEN`, so its first window takes the
/// focus the launch asked for.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn spawn_with(args: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>, token: Option<String>) {
    if let Err(e) = start(args, cwd, HANDED, token.as_deref()) {
        eprintln!("rune: couldn't start the app for a launch that came while it quit: {e}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_launch_pid(var: &str) -> Option<u32> {
    std::env::var_os(var)
        .and_then(|v| v.to_str().and_then(|v| v.parse::<u32>().ok()))
        .filter(|pid| *pid != std::process::id())
}

#[cfg(not(target_arch = "wasm32"))]
fn relaunched_after_pid() -> Option<u32> {
    static AFTER_PID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *AFTER_PID.get_or_init(|| parse_launch_pid(AFTER))
}

/// The quitting process that handed this launch on (`spawn_with`), once.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn handed_from() -> Option<u32> {
    static HANDED_PID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *HANDED_PID.get_or_init(|| parse_launch_pid(HANDED))
}

#[doc(hidden)] pub const fn allows_relaunch(reason: Option<super::QuitReason>) -> bool {
    !matches!(reason, Some(super::QuitReason::SessionEnd))
}

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn strip_macos_psn_args(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    args.into_iter()
        .filter(|arg| !arg.as_encoded_bytes().starts_with(b"-psn_"))
        .collect()
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub const MACOS_BUNDLE_RELAUNCH_SCRIPT: &str = r#"
pid="$1"
bundle="$2"
wait_env="$3"
shift 3
i=0
while kill -0 "$pid" 2>/dev/null; do
    if [ "$i" -ge 1500 ]; then
        exit 1
    fi
    sleep 0.02
    i=$((i + 1))
done
if [ -x /usr/bin/lsappinfo ]; then
    j=0
    while [ "$j" -lt 100 ]; do
        case "$(/usr/bin/lsappinfo find "pid=$pid" 2>/dev/null)" in
            *ASN:*)
                sleep 0.02
                j=$((j + 1))
                ;;
            *)
                break
                ;;
        esac
    done
fi
if kill -0 "$pid" 2>/dev/null; then
    exit 1
fi
k=0
while [ "$k" -lt 10 ]; do
    if [ "$#" -gt 0 ]; then
        /usr/bin/open --env "$wait_env" "$bundle" --args "$@" && exit 0
    else
        /usr/bin/open --env "$wait_env" "$bundle" && exit 0
    fi
    sleep 0.1
    k=$((k + 1))
done
exit 1
"#;

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn build_macos_bundle_relaunch_command(
    pid: u32,
    bundle: &std::path::Path,
    wait_var: &str,
    args: Vec<std::ffi::OsString>,
) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let clean_args = strip_macos_psn_args(args);
    let wait_env = format!("{wait_var}={pid}");
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(MACOS_BUNDLE_RELAUNCH_SCRIPT)
        .arg("rune-relaunch")
        .arg(pid.to_string())
        .arg(bundle)
        .arg(wait_env)
        .args(clean_args)
        .current_dir("/")
        .env_remove(AFTER)
        .env_remove(HANDED)
        .env_remove("RUNE_INSPECT_SOCKET")
        .env_remove("RUNE_INSPECT_BACKGROUND")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    cmd
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn spawn_macos_bundle_relaunch(
    pid: u32,
    bundle: &std::path::Path,
    wait_var: &str,
    args: Vec<std::ffi::OsString>,
) -> std::io::Result<()> {
    let cmd = build_macos_bundle_relaunch_command(pid, bundle, wait_var, args);
    #[cfg(any(test, feature = "test-hooks"))]
    let Err(mut cmd) = record_test_launch(cmd) else { return Ok(()); };
    #[cfg(not(any(test, feature = "test-hooks")))]
    let mut cmd = cmd;
    cmd.spawn().map(drop)
}

/// Resolves the executable path used when relaunching on Linux.
///
/// Inside an AppImage, `std::env::current_exe()` points into the temporary mount (such as
/// `/tmp/.mount_AppXXXXXX/usr/bin/app`) that unmounts when the current process exits. Prefer a
/// POSIX-absolute, non-directory, NUL-free `$APPIMAGE` path over `current_exe` without searching
/// `$PATH`, resolving relative to `cwd`, or requiring UTF-8.
#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resolve_linux_relaunch_exe(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    current_exe: impl FnOnce() -> std::io::Result<std::path::PathBuf>,
) -> std::io::Result<std::path::PathBuf> {
    if let Some(appimage) = var("APPIMAGE") {
        let bytes = appimage.as_encoded_bytes();
        if bytes.starts_with(b"/") && !bytes.ends_with(b"/") && !bytes.contains(&0) {
            return Ok(std::path::PathBuf::from(appimage));
        }
    }
    current_exe()
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    static TEST_LAUNCH_ATTEMPTS: std::cell::RefCell<Option<Vec<std::process::Command>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-hooks"))]
fn record_test_launch(cmd: std::process::Command) -> Result<(), std::process::Command> {
    TEST_LAUNCH_ATTEMPTS.with_borrow_mut(|slot| match slot {
        Some(cmds) => {
            cmds.push(cmd);
            Ok(())
        }
        None => Err(cmd),
    })
}

/// Records every configured relaunch command on the current thread during `f` without spawning.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn with_launch_commands_probe<T>(
    f: impl FnOnce() -> T,
) -> (T, Vec<std::process::Command>) {
    struct Restore(Option<Vec<std::process::Command>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LAUNCH_ATTEMPTS.with_borrow_mut(|slot| {
                *slot = self.0.take();
            });
        }
    }
    let _restore = Restore(TEST_LAUNCH_ATTEMPTS.replace(Some(Vec::new())));
    let result = f();
    let cmds = TEST_LAUNCH_ATTEMPTS.take().unwrap_or_default();
    (result, cmds)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn with_launch_attempt_probe<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let (result, cmds) = with_launch_commands_probe(f);
    (result, cmds.len())
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn start(args: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>, wait_var: &str, token: Option<&str>) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    if !allows_relaunch(super::quit_reason()) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    let exe = resolve_linux_relaunch_exe(rune_core::env::var_os, std::env::current_exe)?;
    #[cfg(not(target_os = "linux"))]
    let exe = std::env::current_exe()?;
    let pid_num = std::process::id();
    #[cfg(target_os = "macos")]
    if let Some(bundle) = crate::platform::macos::launch_policy::bundle_of(&exe) {
        return spawn_macos_bundle_relaunch(pid_num, &bundle, wait_var, args);
    }
    let pid = pid_num.to_string();
    let mut cmd = Command::new(&exe);
    // Only this launch's wait goes to the new process, not one this process was started with,
    // and never carry live inspector automation environment overrides across a relaunch.
    cmd.args(&args)
        .env_remove(AFTER)
        .env_remove("RUNE_INSPECT_SOCKET")
        .env_remove("RUNE_INSPECT_BACKGROUND");
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    cmd.env_remove(HANDED);
    cmd.env(wait_var, &pid).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(token) = token { cmd.env("XDG_ACTIVATION_TOKEN", token).env_remove("DESKTOP_STARTUP_ID"); }
    if let Some(dir) = cwd.or_else(|| std::env::current_dir().ok()) { cmd.current_dir(dir); }
    #[cfg(any(test, feature = "test-hooks"))]
    let Err(mut cmd) = record_test_launch(cmd) else { return Ok(()); };
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // Out of any job this process runs in, so the new one outlives it; a job that refuses
        // the breakaway still starts it inside.
        let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        if cmd.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn().is_ok() { return Ok(()); }
        cmd.creation_flags(flags);
    }
    cmd.spawn().map(drop)
}

/// Whether this process runs from an app bundle (`<name>.app/Contents/MacOS`), so Launch Services
/// keeps it the app's only one and hands it its links.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn bundled() -> bool {
    static BUNDLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BUNDLED.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .is_some_and(|exe| crate::platform::macos::launch_policy::bundle_of(&exe).is_some())
    })
}

/// A relaunched process waits here, once, for the process that started it to exit, for at most
/// ten seconds. Any other launch goes straight on.
#[doc(hidden)] pub fn wait_for_previous() {
    wait_once(false);
}

/// The process this one was relaunched after (`Tx::relaunch`), if it isn't this one.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[doc(hidden)] pub fn relaunched_after() -> Option<u32> {
    relaunched_after_pid()
}

/// [`wait_for_previous`] from the single-instance claim (Windows): the previous process lets go
/// of the claim (`release_instance`) once it holds nothing this one needs (its files closed), so
/// that, or its exit, is what's waited for, and for at most [`CLAIM_WAIT`]. Its teardown after
/// that (threads, the GPU, a diagnostics queue) costs this launch nothing.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn wait_for_previous_release() {
    wait_once(true);
}

fn wait_once(_claim: bool) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let Some(pid) = relaunched_after_pid() else { return };
            #[cfg(target_os = "windows")]
            wait(pid, _claim);
            #[cfg(not(target_os = "windows"))]
            wait(pid);
        });
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn wait(pid: u32, claim: bool) {
    use rune_win32::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use rune_win32::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    let until = crate::time::now() + if claim { CLAIM_WAIT } else { WAIT };
    // SAFETY: a plain handle request; a process that already exited answers null. The handle is
    // closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() { return; }
        loop {
            let left = until.saturating_duration_since(crate::time::now());
            // From the claim, looks for the release every 2 ms; else one wait for the exit.
            let slice = if claim { left.min(std::time::Duration::from_millis(2)) } else { left };
            if WaitForSingleObject(handle, slice.as_millis() as u32) != WAIT_TIMEOUT
                || (claim && crate::window::shell_hooks::instance_released(pid))
                || crate::time::now() >= until
            {
                break;
            }
        }
        CloseHandle(handle);
    }
}

/// Whether process `pid` still holds what it holds: its process object isn't signalled yet. A
/// process that was terminated has its exit code at once, but it is signalled only after the
/// kernel has closed its handles (its instance pipe, its file locks), which can take a while: a
/// process in between is still here, and is [`ending`].
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn alive(pid: u32) -> bool {
    process(pid).is_some_and(|(signalled, _)| !signalled)
}

/// Whether process `pid` has an exit code but hasn't closed its handles yet: a launch that finds
/// its pipe waits for the name to come free rather than taking another.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn ending(pid: u32) -> bool {
    process(pid).is_some_and(|(signalled, running)| !signalled && !running)
}

/// `pid`'s process object: whether it is signalled, and whether its exit code is still
/// `STILL_ACTIVE`. None when it is gone (or can't be opened).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn process(pid: u32) -> Option<(bool, bool)> {
    use rune_win32::Win32::Foundation::{CloseHandle, STILL_ACTIVE, WAIT_TIMEOUT};
    use rune_win32::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: a plain handle request; a process that already exited answers null. The handle is
    // closed once; the exit code is written into `code`.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let signalled = WaitForSingleObject(handle, 0) != WAIT_TIMEOUT;
        let mut code = 0;
        let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        Some((signalled, running))
    }
}

#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
fn wait_poll(pid: u32, deadline: std::time::Instant) {
    while alive(pid) && crate::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(all(
    not(target_os = "windows"),
    not(target_os = "macos"),
    not(target_os = "linux"),
    not(target_arch = "wasm32"),
))]
#[doc(hidden)] pub fn wait(pid: u32) {
    wait_poll(pid, crate::time::now() + WAIT);
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn wait(pid: u32) {
    wait_for_relaunch_parent(pid, WAIT);
}

/// Waits up to `timeout` for process `pid` to exit using Linux `pidfd_open` and `poll(POLLIN)`,
/// returning immediately on `ESRCH` and falling back to [`wait_poll`] if `pidfd_open` or `poll`
/// fails (for example `ENOSYS`, `EPERM`, `EINVAL`, `EMFILE`, or `ENFILE`).
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn wait_for_relaunch_parent(pid: u32, timeout: std::time::Duration) {
    struct PidFd(libc::c_int);
    impl Drop for PidFd {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid pidfd owned exclusively by `PidFd`.
            unsafe {
                libc::close(self.0);
            }
        }
    }

    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid_t <= 0 || timeout.is_zero() {
        return;
    }
    let deadline = crate::time::now() + timeout;

    // SAFETY: `SYS_pidfd_open(pid_t, 0)` takes no pointers and returns a new close-on-exec fd
    // (Linux >= 5.3) or `-1` with errno set.
    let raw_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid_t, 0 as libc::c_uint) };
    if raw_fd < 0 {
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return;
        }
        wait_poll(pid, deadline);
        return;
    }
    let pidfd = PidFd(raw_fd as libc::c_int);
    let mut pfd = libc::pollfd {
        fd: pidfd.0,
        events: libc::POLLIN,
        revents: 0,
    };
    let needs_fallback = loop {
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            break false;
        }
        let timeout_ms = remaining
            .as_nanos()
            .div_ceil(1_000_000)
            .min(libc::c_int::MAX as u128) as libc::c_int;
        pfd.revents = 0;
        // SAFETY: `pfd` is a valid single-element `pollfd` referencing the open `pidfd.0`.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
        if rc > 0 {
            break (pfd.revents & libc::POLLNVAL) != 0
                || (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) == 0;
        }
        if rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break true;
    };
    drop(pidfd);
    if needs_fallback {
        wait_poll(pid, deadline);
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn wait(pid: u32) {
    wait_for_relaunch_parent(pid, WAIT);
}

/// Waits up to `timeout` for process `pid` to exit using macOS `kqueue` (`EVFILT_PROC` /
/// `NOTE_EXIT`), falling back to [`wait_poll`] if `kqueue` setup or waiting fails.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn wait_for_relaunch_parent(pid: u32, timeout: std::time::Duration) {
    struct KqFd(libc::c_int);
    impl Drop for KqFd {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid kqueue file descriptor owned exclusively by `KqFd`.
            unsafe {
                libc::close(self.0);
            }
        }
    }

    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid_t <= 0 || !alive(pid) {
        return;
    }
    let deadline = crate::time::now() + timeout;

    // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1 on error.
    let raw_kq = unsafe { libc::kqueue() };
    if raw_kq < 0 {
        wait_poll(pid, deadline);
        return;
    }
    let kq = KqFd(raw_kq);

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
    loop {
        // SAFETY: `kq.0` is open; `change` and `receipt` are valid single-element pointers.
        let n = unsafe { libc::kevent(kq.0, &change, 1, &mut receipt, 1, std::ptr::null()) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                if !alive(pid) || crate::time::now() >= deadline {
                    return;
                }
                continue;
            }
            wait_poll(pid, deadline);
            return;
        }
        if n == 0 {
            wait_poll(pid, deadline);
            return;
        }
        if (receipt.flags & libc::EV_ERROR) != 0 {
            if receipt.data == 0 {
                break;
            }
            if receipt.data == libc::ESRCH as libc::intptr_t {
                return;
            }
            wait_poll(pid, deadline);
            return;
        }
        if receipt.filter == libc::EVFILT_PROC && (receipt.fflags & libc::NOTE_EXIT) != 0 {
            return;
        }
        break;
    }

    // Post-register race check in case `pid` exited right around filter registration.
    if !alive(pid) {
        return;
    }

    // SAFETY: `libc::kevent` is a plain C struct; zero-initialization is valid.
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    loop {
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            return;
        }
        let ts = libc::timespec {
            tv_sec: remaining.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
            tv_nsec: remaining.subsec_nanos() as libc::c_long,
        };
        // SAFETY: `kq.0` is open; `event` and `ts` are valid pointers for this call.
        let n = unsafe { libc::kevent(kq.0, std::ptr::null(), 0, &mut event, 1, &ts) };
        if n >= 0 {
            return;
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            if !alive(pid) {
                return;
            }
            continue;
        }
        wait_poll(pid, deadline);
        return;
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(any(unix, target_os = "windows")))]
fn alive(_pid: u32) -> bool {
    false
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
    use std::time::Duration;

    use super::wait_for_relaunch_parent;

    struct ChildGuard(Option<Child>);

    impl ChildGuard {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        fn id(&self) -> u32 {
            self.0.as_ref().expect("child still owned").id()
        }

        fn take_stdin(&mut self) -> ChildStdin {
            self.0.as_mut().expect("child still owned").stdin.take().expect("piped stdin")
        }

        fn wait(mut self) -> std::io::Result<ExitStatus> {
            self.0.take().expect("child still owned").wait()
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                child.kill().ok();
                child.wait().ok();
            }
        }
    }

    #[test]
    fn pidfd_wait_handles_invalid_exited_timeout_and_live_exit() {
        let t_invalid = crate::time::now();
        wait_for_relaunch_parent(0, Duration::from_secs(2));
        wait_for_relaunch_parent(u32::MAX, Duration::from_secs(2));
        wait_for_relaunch_parent(std::process::id(), Duration::ZERO);
        assert!(
            crate::time::now().saturating_duration_since(t_invalid) < Duration::from_millis(200),
            "invalid PIDs and zero timeout should return immediately",
        );

        let exited = ChildGuard::new(
            Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exiting child"),
        );
        let exited_pid = exited.id();
        let exited_status = exited.wait().expect("reap exiting child");
        assert!(exited_status.success(), "exiting child should succeed: {exited_status}");

        let t_exited = crate::time::now();
        wait_for_relaunch_parent(exited_pid, Duration::from_secs(2));
        assert!(
            crate::time::now().saturating_duration_since(t_exited) < Duration::from_millis(200),
            "already-exited PID should return immediately",
        );

        let mut live = ChildGuard::new(
            Command::new("/bin/sh")
                .args(["-c", "read _ || true"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn live child"),
        );
        let live_pid = live.id();
        let stdin = live.take_stdin();

        let t_timeout = crate::time::now();
        wait_for_relaunch_parent(live_pid, Duration::from_millis(20));
        let waited = crate::time::now().saturating_duration_since(t_timeout);

        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            // Capture strictly before dropping stdin so `woke >= closed` holds even if
            // `pidfd_open` wakes the waiter during `drop(stdin)`.
            let closed = crate::time::now();
            drop(stdin);
            // Reap immediately so the `/proc/{pid}` fallback never stalls on a zombie.
            let status = live.wait().expect("reap live child");
            (closed, status)
        });
        wait_for_relaunch_parent(live_pid, Duration::from_secs(2));
        let woke = crate::time::now();
        let (closed, live_status) = closer.join().expect("join closer thread");
        assert!(live_status.success(), "live child should exit cleanly on EOF: {live_status}");
        assert!(
            waited >= Duration::from_millis(15) && waited < Duration::from_millis(500),
            "bounded timeout should return near 20 ms, got {waited:?}",
        );
        assert!(
            woke >= closed,
            "wait returned before child stdin closed (woke={woke:?}, closed={closed:?})",
        );
        let wake_latency = woke.duration_since(closed);
        assert!(
            wake_latency < Duration::from_millis(500),
            "pidfd wait should wake promptly after child exit, got {wake_latency:?}",
        );
    }
}
