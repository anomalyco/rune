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
fn wait(pid: u32) {
    let deadline = crate::time::now() + WAIT;
    while alive(pid) && crate::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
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
