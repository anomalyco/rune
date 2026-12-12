//! Starting the app again after it quits (`Tx::relaunch`, `AppHandle::relaunch`), as Electron's
//! `app.relaunch()` does. Once the event loop has ended for a relaunch (`crate::quit`), this
//! process starts its own executable again with its arguments and working folder, and the new
//! process waits for this one to exit before it goes on ([`wait_for_previous`], from
//! [`single_instance`](crate::single_instance) and the event loop's start), so it finds the
//! app's single-instance claim, files and windows free, as Electron's relauncher waits for the
//! old process. macOS starts an app bundle again through Launch Services (`open -n`), as the
//! Finder does, so it comes forward as a launch does.

/// The variable that tells a relaunched process the pid it waits for.
const AFTER: &str = "RUNE_RELAUNCH_AFTER";
/// The variable that tells a launch handed on by a quitting process (`spawn_with`) that process's
/// pid: it claims the instance once that one lets go of it, not once it has exited.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
const HANDED: &str = "RUNE_INSTANCE_HANDED";
/// The longest a relaunched process waits for the previous one.
const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The same from the single-instance claim (Windows, [`wait_for_previous_release`]): one that
/// hasn't let go by then is hung, and the claim passes it over; one still quitting answers the
/// claim, which waits for it.
#[cfg(target_os = "windows")]
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Starts this app again, to go on once this process has exited. Errors are logged: the app
/// is quitting either way.
pub(crate) fn spawn() {
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = start(crate::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect()), None, AFTER, None) {
        eprintln!("rune: couldn't start the app again: {e}");
    }
}

/// Starts this app with another launch's arguments and optional working directory: a launch that
/// reached this process while it quits (`single_instance`). The new process claims the instance as
/// soon as this one lets go of it (`release_instance`), and starts meanwhile. The launch's
/// activation token (Linux) goes to it as `XDG_ACTIVATION_TOKEN`, so its first window takes the
/// focus the launch asked for.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(crate) fn spawn_with(args: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>, token: Option<String>) {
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
pub(crate) fn handed_from() -> Option<u32> {
    static HANDED_PID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *HANDED_PID.get_or_init(|| parse_launch_pid(HANDED))
}

#[cfg(not(target_arch = "wasm32"))]
fn start(args: Vec<std::ffi::OsString>, cwd: Option<std::path::PathBuf>, wait_var: &str, token: Option<&str>) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let pid = std::process::id().to_string();
    #[cfg(target_os = "macos")]
    if let Some(bundle) = crate::platform::macos::launch_policy::bundle_of(&exe) {
        let status = Command::new("/usr/bin/open").arg("-n").arg(&bundle).arg("--env").arg(format!("{wait_var}={pid}")).arg("--args").args(&args).status()?;
        return if status.success() { Ok(()) } else { Err(std::io::Error::other(format!("open -n exited with {status}"))) };
    }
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
pub(crate) fn bundled() -> bool {
    static BUNDLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BUNDLED.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .is_some_and(|exe| crate::platform::macos::launch_policy::bundle_of(&exe).is_some())
    })
}

/// A relaunched process waits here, once, for the process that started it to exit, for at most
/// ten seconds. Any other launch goes straight on.
pub(crate) fn wait_for_previous() {
    wait_once(false);
}

/// The process this one was relaunched after (`Tx::relaunch`), if it isn't this one.
#[cfg(target_os = "windows")]
pub(crate) fn relaunched_after() -> Option<u32> {
    relaunched_after_pid()
}

/// [`wait_for_previous`] from the single-instance claim (Windows): the previous process lets go
/// of the claim (`release_instance`) once it holds nothing this one needs (its files closed), so
/// that, or its exit, is what's waited for, and for at most [`CLAIM_WAIT`]. Its teardown after
/// that (threads, the GPU, a diagnostics queue) costs this launch nothing.
#[cfg(target_os = "windows")]
pub(crate) fn wait_for_previous_release() {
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
fn wait(pid: u32, claim: bool) {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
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
                || (claim && crate::open_url::instance::released(pid))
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
pub(crate) fn alive(pid: u32) -> bool {
    process(pid).is_some_and(|(signalled, _)| !signalled)
}

/// Whether process `pid` has an exit code but hasn't closed its handles yet: a launch that finds
/// its pipe waits for the name to come free rather than taking another.
#[cfg(target_os = "windows")]
pub(crate) fn ending(pid: u32) -> bool {
    process(pid).is_some_and(|(signalled, running)| !signalled && !running)
}

/// `pid`'s process object: whether it is signalled, and whether its exit code is still
/// `STILL_ACTIVE`. None when it is gone (or can't be opened).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn process(pid: u32) -> Option<(bool, bool)> {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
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

#[cfg(all(not(target_os = "windows"), not(target_os = "macos"), not(target_arch = "wasm32")))]
fn wait(pid: u32) {
    wait_poll(pid, crate::time::now() + WAIT);
}

#[cfg(target_os = "macos")]
fn wait(pid: u32) {
    wait_for_relaunch_parent(pid, WAIT);
}

/// Waits up to `timeout` for process `pid` to exit using macOS `kqueue` (`EVFILT_PROC` /
/// `NOTE_EXIT`), falling back to [`wait_poll`] if `kqueue` setup or waiting fails.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn wait_for_relaunch_parent(pid: u32, timeout: std::time::Duration) {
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
pub(crate) fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(target_os = "linux")]
pub(crate) fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(any(unix, target_os = "windows")))]
fn alive(_pid: u32) -> bool {
    false
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::wait_for_relaunch_parent;
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn kqueue_wait_wakes_promptly_on_child_exit() {
        // Launch `/bin/cat -u` (unbuffered) and complete a 1-byte roundtrip so fork/exec and
        // dyld startup finish before the timed 10 ms exit window begins.
        let mut child = Command::new("/bin/cat")
            .arg("-u")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /bin/cat -u");
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        stdin.write_all(b"r").expect("write readiness byte");
        stdin.flush().expect("flush readiness byte");
        let mut byte = [0u8; 1];
        stdout.read_exact(&mut byte).expect("read readiness byte");
        assert_eq!(byte, *b"r");

        let (exit_tx, exit_rx) = mpsc::channel();
        let started = crate::time::now();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let closed_at = crate::time::now();
            drop(stdin);
            exit_tx.send(closed_at).expect("send child close timestamp");
        });

        wait_for_relaunch_parent(pid, Duration::from_millis(500));
        let woke_at = crate::time::now();

        closer.join().expect("closer thread");
        let closed_at = exit_rx.recv().expect("receive child close timestamp");
        let status = child.wait().expect("reap /bin/cat -u");
        assert!(status.success(), "/bin/cat -u should exit cleanly on EOF: {status}");

        let total = woke_at.saturating_duration_since(started);
        let wake_latency = woke_at.saturating_duration_since(closed_at);
        assert!(
            total >= Duration::from_millis(8),
            "wait_for_relaunch_parent returned before the 10 ms child exited: {total:?}",
        );
        assert!(
            wake_latency < Duration::from_millis(100),
            "kqueue EVFILT_PROC should wake promptly after child exit (well ahead of 500 ms deadline), got wake_latency={wake_latency:?}, total={total:?}",
        );
    }

    #[test]
    fn kqueue_wait_returns_immediately_for_exited_process_and_respects_timeout() {
        let mut exited = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/true");
        let exited_pid = exited.id();
        let exited_status = exited.wait().expect("reap /usr/bin/true");
        assert!(exited_status.success(), "/usr/bin/true should succeed: {exited_status}");

        let t0 = crate::time::now();
        wait_for_relaunch_parent(exited_pid, Duration::from_millis(500));
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "already-exited process should return immediately, got {:?}",
            t0.elapsed(),
        );

        let mut live = Command::new("/bin/cat")
            .arg("-u")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn live /bin/cat -u");
        let live_pid = live.id();
        let stdin = live.stdin.take();
        let t1 = crate::time::now();
        wait_for_relaunch_parent(live_pid, Duration::from_millis(20));
        let waited = t1.elapsed();
        drop(stdin);
        let live_status = live.wait().expect("reap live /bin/cat -u");
        assert!(live_status.success(), "live /bin/cat -u should exit cleanly on EOF: {live_status}");
        assert!(
            waited >= Duration::from_millis(15) && waited < Duration::from_millis(250),
            "bounded timeout should return near 20 ms, got {waited:?}",
        );
    }
}
