//! Bounded background stage-warming entrypoints for macOS (`--stage-warm`) and Linux
//! (`RUNE_STAGE_WARM=1` / `OPENCODE_STAGE_WARM=1` on `--version`).

#[cfg(any(target_os = "linux", test))]
use std::ffi::OsStr;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::io::Write;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Duration;

/// Hard upper bound for stage-warm execution before `libc::_exit(0)` terminates the process so
/// stalled GPU/font driver IPC never hangs background update staging.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const STAGE_WARM_WATCHDOG: Duration = Duration::from_secs(3);

#[cfg(any(target_os = "macos", test))]
pub(super) fn should_stage_warm_macos(arg1: Option<&str>) -> bool {
    arg1 == Some("--stage-warm")
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn should_stage_warm_linux(
    arg1: Option<&str>,
    banner: Option<&str>,
    rune_stage_warm: Option<&OsStr>,
    opencode_stage_warm: Option<&OsStr>,
) -> bool {
    banner.is_some()
        && arg1 == Some("--version")
        && (rune_stage_warm.is_some_and(|v| v == "1")
            || opencode_stage_warm.is_some_and(|v| v == "1"))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn exit_immediate(code: libc::c_int) -> ! {
    // SAFETY: terminates immediately without running `atexit` handlers when the watchdog fires.
    unsafe { libc::_exit(code) }
}

/// Arms a detached daemon thread that calls `libc::_exit(0)` after `timeout`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn spawn_exit_watchdog(timeout: Duration) {
    std::thread::Builder::new()
        .name("stage-warm-watchdog".into())
        .spawn(move || {
            std::thread::sleep(timeout);
            exit_immediate(0);
        })
        .ok();
}

/// macOS: intercepts `--stage-warm` before `NSApplication` / WindowServer initialization.
#[cfg(target_os = "macos")]
pub(super) fn run_macos_if_asked(banner: Option<&str>) {
    let arg1 = std::env::args().nth(1);
    run_macos_with_arg(arg1.as_deref(), banner);
}

#[cfg(target_os = "macos")]
pub(super) fn run_macos_with_arg(arg1: Option<&str>, banner: Option<&str>) {
    if !should_stage_warm_macos(arg1) {
        return;
    }
    if let Some(banner) = banner {
        let mut out = std::io::stdout();
        writeln!(out, "{banner}").ok();
        out.flush().ok();
    }
    spawn_exit_watchdog(STAGE_WARM_WATCHDOG);
    if objc2_metal::MTLCreateSystemDefaultDevice().is_none() {
        std::process::exit(0);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    crate::prewarm_gpu_with(move |_gpu| {
        tx.send(()).ok();
    });
    match rx.recv_timeout(STAGE_WARM_WATCHDOG) {
        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::process::exit(0),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => exit_immediate(0),
    }
}

/// Linux: intercepts `--version` when `RUNE_STAGE_WARM=1` or `OPENCODE_STAGE_WARM=1` and a
/// banner was supplied, prints the banner, silences fd 1, prewarms system fonts + GPU cache
/// under a 3 s `_exit(0)` watchdog, and exits `0`.
#[cfg(target_os = "linux")]
pub(super) fn run_linux_if_asked(banner: Option<&str>) {
    let arg1 = std::env::args().nth(1);
    run_linux_with_arg(arg1.as_deref(), banner);
}

#[cfg(target_os = "linux")]
pub(super) fn run_linux_with_arg(arg1: Option<&str>, banner: Option<&str>) {
    let rune_env = rune_core::env::var_os("RUNE_STAGE_WARM");
    let opencode_env = rune_core::env::var_os("OPENCODE_STAGE_WARM");
    if !should_stage_warm_linux(arg1, banner, rune_env.as_deref(), opencode_env.as_deref()) {
        return;
    }
    let Some(banner) = banner else { return };
    {
        let mut out = std::io::stdout();
        writeln!(out, "{banner}").ok();
        out.flush().ok();
    }
    redirect_stdout_to_devnull();
    spawn_exit_watchdog(STAGE_WARM_WATCHDOG);
    crate::text::prewarm_system_fonts();
    let _ = crate::text::installed_families();
    crate::warm_gpu_cache().ok();
    std::process::exit(0);
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn redirect_stdout_to_devnull() {
    // SAFETY: replaces fd 1 with `/dev/null` after the version banner is flushed so fontconfig
    // or Vulkan/Mesa driver logs never corrupt the version output read by an updater.
    unsafe {
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if devnull >= 0 {
            let _ = libc::dup2(devnull, 1);
            if devnull > 1 {
                let _ = libc::close(devnull);
            }
        }
    }
}
