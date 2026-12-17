//! Bounded background stage-warming entrypoints for macOS (`--stage-warm`) and Linux
//! (`RUNE_STAGE_WARM=1` / `OPENCODE_STAGE_WARM=1` on `--version`).

#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[allow(unused_imports)] use std::ffi::OsStr;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::io::Write;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Duration;

/// Hard upper bound for stage-warm execution before `libc::_exit(0)` terminates the process so
/// stalled GPU/font driver IPC never hangs background update staging.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const STAGE_WARM_WATCHDOG: Duration = Duration::from_secs(3);

/// Soft deadline inside Linux stage-warm for headless GPU pipeline warming before exiting.
#[cfg(target_os = "linux")]
const LINUX_GPU_WARM_BUDGET: Duration = Duration::from_millis(2500);

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_stage_warm_macos(arg1: Option<&str>) -> bool {
    arg1 == Some("--stage-warm")
}

#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_stage_warm_linux(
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

#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_warm_linux_gpu(has_render_node: bool, cpu_first: Option<&OsStr>) -> bool {
    has_render_node && cpu_first != Some(OsStr::new("only"))
}

#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_exit_after_appimage_install(env_val: Option<&OsStr>) -> bool {
    env_val.is_some_and(|v| v == "1" || v == "true")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(unsafe_code)]
fn exit_immediate(code: libc::c_int) -> ! {
    // SAFETY: terminates immediately without running `atexit` handlers when the watchdog fires or
    // after headless Vulkan/Mesa warm-up.
    unsafe { libc::_exit(code) }
}

/// Arms a detached daemon thread that calls `libc::_exit(0)` after `timeout`. Returns `false` if
/// thread creation fails so callers can fail closed rather than running unbounded warming.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[must_use]
#[doc(hidden)] pub fn spawn_exit_watchdog(timeout: Duration) -> bool {
    std::thread::Builder::new()
        .name("stage-warm-watchdog".into())
        .spawn(move || {
            std::thread::sleep(timeout);
            exit_immediate(0);
        })
        .is_ok()
}

/// macOS: intercepts `--stage-warm` before `NSApplication` / WindowServer initialization.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn run_macos_if_asked(banner: Option<&str>) {
    let arg1 = std::env::args().nth(1);
    run_macos_with_arg(arg1.as_deref(), banner);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn run_macos_with_arg(arg1: Option<&str>, banner: Option<&str>) {
    if !should_stage_warm_macos(arg1) {
        return;
    }
    if let Some(banner) = banner {
        let mut out = std::io::stdout();
        writeln!(out, "{banner}").ok();
        out.flush().ok();
    }
    if !spawn_exit_watchdog(STAGE_WARM_WATCHDOG) {
        std::process::exit(0);
    }
    if rune_objc::metal::create_system_default_device().is_none() {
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
/// banner was supplied, prints and flushes the banner, ignores `SIGPIPE`, redirects fd `1` to
/// `/dev/null` via checked `dup3(..., O_CLOEXEC)`, arms a
/// fail-closed 3 s `_exit(0)` watchdog, warms system fonts and headless GPU caches when a DRM
/// render node is available, and exits `0`.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn run_linux_if_asked(banner: Option<&str>) {
    let arg1 = std::env::args().nth(1);
    run_linux_with_arg(arg1.as_deref(), banner);
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn run_linux_with_arg(arg1: Option<&str>, banner: Option<&str>) {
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
    prepare_linux_stage_warm_env();
    if !redirect_fd_to_devnull(1) || !spawn_exit_watchdog(STAGE_WARM_WATCHDOG) {
        std::process::exit(0);
    }

    let deadline = crate::time::now() + LINUX_GPU_WARM_BUDGET;
    crate::warm_gpu_cache().ok();

    let cpu_first = rune_core::env::var_os("RUNE_CPU_FIRST");
    let gpu_rx = if should_warm_linux_gpu(has_drm_render_node(), cpu_first.as_deref()) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        crate::warm_gpu_with(rune_gpu::Features::empty(), move |_dev| {
            tx.send(()).ok();
        });
        Some(rx)
    } else {
        None
    };

    crate::text::prewarm_system_fonts();
    let _ = crate::text::installed_families();

    if let Some(rx) = gpu_rx {
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if !remaining.is_zero() {
            rx.recv_timeout(remaining).ok();
        }
        // Avoid Vulkan/Mesa driver `atexit` teardown hangs after headless warm-up.
        exit_immediate(0);
    }
    std::process::exit(0);
}

/// Checks for a Linux DRM render node (`/dev/dri/renderD*`) without connecting to Wayland or X11.
#[cfg(target_os = "linux")]
fn has_drm_render_node() -> bool {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("renderD"))
            && entry
                .metadata()
                .is_ok_and(|m| std::os::unix::fs::FileTypeExt::is_char_device(&m.file_type()))
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn prepare_linux_stage_warm_env() {
    // SAFETY: ignores `SIGPIPE` before flushing/warm-up so a closed stdout/stderr pipe never
    // terminates the short-lived stage-warm process. Does not mutate the process environment.
    unsafe {
        let _ = libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn redirect_fd_to_devnull(target_fd: libc::c_int) -> bool {
    // SAFETY: replaces `target_fd` (fd 1 after banner flush) with `/dev/null` via
    // `dup3(..., O_CLOEXEC)` so fontconfig or Vulkan/Mesa logs never corrupt the version output.
    unsafe {
        let devnull = loop {
            let fd = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break fd;
        };
        if devnull < 0 {
            return false;
        }
        if devnull == target_fd {
            return loop {
                let rc = libc::fcntl(target_fd, libc::F_SETFD, libc::FD_CLOEXEC);
                if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break rc >= 0;
            };
        }
        let rc = loop {
            let r = libc::dup3(devnull, target_fd, libc::O_CLOEXEC);
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        // Never retry `close` on `EINTR` on Linux (the descriptor is already closed).
        let _ = libc::close(devnull);
        rc >= 0
    }
}
