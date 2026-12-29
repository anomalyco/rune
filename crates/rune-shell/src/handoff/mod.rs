//! Process update-handoff lifecycle, launch hygiene, stage-warming, and cold-start image-page
//! prefetching.
//!
//! Call [`Handoff::new`] (or [`init`]) as the very first statement in `main()` while the process
//! is still single-threaded. [`Handoff::init`] executes the launch invariants in strict order:
//!
//! 1. **macOS `--stage-warm`** (`argv[1] == "--stage-warm"`): prints the optional banner, arms a
//!    3 s `_exit(0)` watchdog, checks for a default Metal device, precompiles `Bgra8Unorm` Metal
//!    pipelines via [`crate::prewarm_gpu_with`], and exits `0`.
//! 2. **Linux stage-warm** (`RUNE_STAGE_WARM=1` or `OPENCODE_STAGE_WARM=1` on `--version` when
//!    [`Handoff::stage_warm_banner`] is set): prints and flushes the banner, ignores `SIGPIPE`,
//!    redirects fd `1` to `/dev/null` via checked `dup3(..., O_CLOEXEC)`, arms a fail-closed 3 s
//!    `_exit(0)` watchdog, prewarms system fonts and (when a DRM render node exists and
//!    `RUNE_CPU_FIRST != only`) headless GPU pipelines via `warm_gpu_with`, and exits `0`.
//! 3. **Linux AppImage install exit**: [`exit_after_appimage_install_if_asked`] exits `0` cleanly
//!    when `APPIMAGE_EXIT_AFTER_INSTALL` is `"1"` or `"true"`.
//! 4. **Windows startup hygiene**: [`shed_pca_compat_layers`] strips Windows Program Compatibility
//!    Assistant shims (`DetectorsAppHealth`, `Installer`) from `__COMPAT_LAYER` and
//!    [`leave_install_folder`] moves the working directory out of the install folder to
//!    `%USERPROFILE%` so updates can rename it cleanly.
//! 5. **Readiness pipe entry**: [`Handoff::init`] calls safe, non-scrubbing
//!    [`enter_if_not_yet_with_legacy`]; [`Handoff::init_scrubbing`] (and [`enter_main`]) also
//!    scrubs `RUNE_READY_DIR`, `RUNE_UPDATE_*`, and any configured legacy prefix while
//!    single-threaded at startup, writes `'M'`, and (on Linux) parks on the `'G'` handover gate.
//! 6. **macOS foreground QoS promotion**: [`crate::promote_launch_qos`].
//! 7. **Image-page prefetch**: starts [`ask_image_pages`] when a cache directory was provided.
//!
//! Apps with pre-handoff CLI flags (`--warm-gpu`, `--dirs-root=`, `--apply-update`,
//! `--uninstall`, `--version`, etc.) can call these individual phase helpers directly in their
//! own startup sequence instead of [`Handoff::init`].

#[doc(hidden)] pub mod stage_warm;

use std::path::Path;

pub use rune_core::handoff::{
    READY_DIR_ENV, RELAUNCH_DROPS, ReadyReceipt, enter_if_not_yet, enter_if_not_yet_with_legacy,
    enter_main, is_inside_install_dir, ready_dir_cached, resolve_ready_dir,
    strip_pca_compat_layers, without_relaunch_drops,
};
pub use rune_core::handover::{
    MAX_HANDOVER_STATE_BYTES, is_incoming as is_handover_incoming,
    is_window_on_inactive_space as is_handover_window_on_inactive_space,
    take_incoming_state as take_handover_state,
};

/// Builder for single-threaded startup handoff initialization at the top of `main()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Handoff<'a> {
    #[doc(hidden)] pub cache_dir: Option<&'a Path>,
    #[doc(hidden)] pub legacy_env_prefix: Option<&'a str>,
    #[doc(hidden)] pub stage_warm_banner: Option<&'a str>,
}

impl<'a> Handoff<'a> {
    /// Creates a new startup handoff builder with no cache directory, legacy env prefix, or
    /// stage-warm banner configured.
    pub const fn new() -> Self {
        Self {
            cache_dir: None,
            legacy_env_prefix: None,
            stage_warm_banner: None,
        }
    }

    /// Sets the cache directory where `<cache_dir>/launch-pages.bin` (`RLP2`) is read and saved.
    pub const fn cache_dir(mut self, dir: &'a Path) -> Self {
        self.cache_dir = Some(dir);
        self
    }

    /// Sets an optional cache directory for `<cache_dir>/launch-pages.bin` (`RLP2`).
    pub const fn cache_dir_opt(mut self, dir: Option<&'a Path>) -> Self {
        self.cache_dir = dir;
        self
    }

    /// Sets a legacy update-handoff environment prefix (for example `"OPENCODE_UPDATE"`) read as
    /// a fallback behind `RUNE_UPDATE_*` and scrubbed alongside it.
    pub const fn legacy_env_prefix(mut self, prefix: &'a str) -> Self {
        self.legacy_env_prefix = Some(prefix);
        self
    }

    /// Sets the single-line version banner printed by macOS `--stage-warm` and Linux
    /// `RUNE_STAGE_WARM=1 --version` (or `OPENCODE_STAGE_WARM=1 --version`).
    pub const fn stage_warm_banner(mut self, banner: &'a str) -> Self {
        self.stage_warm_banner = Some(banner);
        self
    }

    /// Executes the handoff startup sequence in strict invariant order without scrubbing
    /// `RUNE_READY_DIR` / `RUNE_UPDATE_*` from the POSIX process environment.
    ///
    /// Safe to call even if libraries have already spawned threads; desktop hosts running while
    /// strictly single-threaded at the top of `main()` that want startup env scrubbing should call
    /// [`Handoff::init_scrubbing`].
    pub fn init(self) {
        self.run_pre_enter();
        enter_if_not_yet_with_legacy(self.legacy_env_prefix);
        self.run_post_enter();
    }

    /// Executes the handoff startup sequence in strict invariant order and scrubs
    /// `RUNE_READY_DIR`, `RUNE_UPDATE_*`, and any configured legacy prefix via [`enter_main`] so
    /// spawned child PTYs, terminals, and sidecars never inherit them.
    ///
    /// # Safety
    ///
    /// Must be called while the process is still single-threaded at startup (before spawning any
    /// threads) so `std::env::remove_var` cannot race with concurrent environment accesses.
    #[allow(unsafe_code)]
    pub unsafe fn init_scrubbing(self) {
        self.run_pre_enter();
        // SAFETY: caller upheld the single-threaded startup precondition of `init_scrubbing`.
        unsafe {
            enter_main(self.legacy_env_prefix);
        }
        self.run_post_enter();
    }

    #[doc(hidden)] pub fn run_pre_enter(&self) {
        stage_warm_macos_if_asked(self.stage_warm_banner);
        if let Some(banner) = self.stage_warm_banner {
            stage_warm_linux_on_version_if_asked(banner);
        }
        exit_after_appimage_install_if_asked();
        shed_pca_compat_layers();
        leave_install_folder();
    }

    #[doc(hidden)] pub fn run_post_enter(&self) {
        #[cfg(target_os = "macos")]
        crate::promote_launch_qos();

        if let Some(dir) = self.cache_dir {
            ask_image_pages(Some(dir));
        }
    }
}

/// Runs default startup handoff initialization (`Handoff::new().init()`).
pub fn init() {
    Handoff::new().init();
}

/// Starts the background cold-start image-page prefetcher (`RLP2`), reading and updating
/// `<cache_dir>/launch-pages.bin` when `cache_dir` is `Some`.
pub fn ask_image_pages(cache_dir: Option<&Path>) {
    crate::platform::image_pages::ask(cache_dir);
}

/// Windows update-helper standby prefetcher: brings the current executable/DLL's `.text`/`.rdata`
/// into the OS standby list on a background thread (zero RSS cost). No-op elsewhere.
pub fn warm_image_pages() {
    crate::platform::image_pages::warm();
}

/// Whether the update supervisor already prewarmed this binary in the OS page cache.
pub fn is_update_warmed() -> bool {
    rune_core::handoff::is_update_warmed()
}

/// Signals readiness (`'R'`) on the update-handoff pipe and closes the descriptor. Idempotent.
pub fn signal_ready() {
    rune_core::handoff::signal_ready();
}

/// macOS: waits briefly (up to 250 ms in 2 ms `CFRunLoopRunInMode` steps) for Launch Services to
/// retire the previous PID's ASN before AppKit registers this process, preventing duplicate
/// "Keep in Dock" tiles on direct relaunches. No-op when no previous PID was provided or on
/// non-macOS targets.
pub fn drain_prev_pid_asn() {
    #[cfg(target_os = "macos")]
    macos_asn::drain_prev_pid_asn();
}

/// macOS: intercepts `--stage-warm` (`argv[1] == "--stage-warm"`) before `NSApplication` /
/// WindowServer initialization, prints `banner` when `Some`, arms a 3 s `_exit(0)` watchdog,
/// precompiles `Bgra8Unorm` Metal pipelines, and exits `0`. No-op on non-macOS targets or when
/// `--stage-warm` was not passed.
pub fn stage_warm_macos_if_asked(banner: Option<&str>) {
    #[cfg(target_os = "macos")]
    stage_warm::run_macos_if_asked(banner);
    #[cfg(not(target_os = "macos"))]
    let _ = banner;
}

/// Linux: intercepts `--version` (`argv[1] == "--version"`) when `RUNE_STAGE_WARM=1` or
/// `OPENCODE_STAGE_WARM=1` is set, prints and flushes `banner`, redirects fd `1` to `/dev/null`,
/// arms a 3 s `_exit(0)` watchdog, prewarms system fonts and headless GPU pipelines, and exits
/// `0`. No-op on non-Linux targets or when not requested.
pub fn stage_warm_linux_on_version_if_asked(banner: &str) {
    #[cfg(target_os = "linux")]
    stage_warm::run_linux_if_asked(Some(banner));
    #[cfg(not(target_os = "linux"))]
    let _ = banner;
}

/// Linux: exits cleanly with status `0` when `APPIMAGE_EXIT_AFTER_INSTALL` is `"1"` or `"true"`
/// in the environment (used after AppImage installation before entering the app). No-op on
/// non-Linux targets or when unset.
pub fn exit_after_appimage_install_if_asked() {
    #[cfg(target_os = "linux")]
    if stage_warm::should_exit_after_appimage_install(
        rune_core::env::var_os("APPIMAGE_EXIT_AFTER_INSTALL").as_deref(),
    ) {
        std::process::exit(0);
    }
}

/// Windows: strips Windows Program Compatibility Assistant layers (`DetectorsAppHealth` and
/// `Installer`) from `__COMPAT_LAYER` while preserving user-configured layers. Must be called
/// while single-threaded at process startup. No-op on non-Windows targets.
#[allow(unsafe_code)]
pub fn shed_pca_compat_layers() {
    #[cfg(target_os = "windows")]
    {
        let Some(raw) = rune_core::env::var_os("__COMPAT_LAYER") else {
            return;
        };
        let layers = raw.to_string_lossy();
        let Some(kept) = strip_pca_compat_layers(&layers) else {
            return;
        };
        crate::marks::note("compat.layer", "inherited");
        // SAFETY: Windows-only; Win32 `SetEnvironmentVariableW`/`GetEnvironmentVariableW`
        // synchronize access through the OS PEB environment lock (no POSIX `environ` mutation).
        unsafe {
            if kept.is_empty() {
                std::env::remove_var("__COMPAT_LAYER");
            } else {
                std::env::set_var("__COMPAT_LAYER", kept);
            }
        }
    }
}

/// Windows: moves the working directory out of the executable's install folder to `%USERPROFILE%`
/// so self-updates can rename the install directory cleanly. No-op on non-Windows targets.
pub fn leave_install_folder() {
    #[cfg(target_os = "windows")]
    {
        let (Ok(cwd), Ok(exe)) = (std::env::current_dir(), std::env::current_exe()) else {
            return;
        };
        let Some(root) = exe.parent() else {
            return;
        };
        if !is_inside_install_dir(&cwd, root) {
            return;
        }
        if let Some(home) = rune_core::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .filter(|home| home.is_dir() && !is_inside_install_dir(home, root))
        {
            std::env::set_current_dir(home).ok();
        }
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos_asn {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use rune_objc::app_kit::NSRunningApplication;
    use rune_objc::autoreleasepool;

    const PREV_PID_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
    const ASN_DRAIN_POLL: Duration = Duration::from_millis(2);

    #[allow(unsafe_code)]
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(
            mode: *const c_void,
            seconds: f64,
            return_after_source_handled: u8,
        ) -> i32;
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn drain_prev_pid_asn() {
        static RELAUNCH_ASN_DRAINED: AtomicBool = AtomicBool::new(false);

        if rune_core::handover::is_incoming() {
            // During a live handover the outgoing process intentionally stays alive until Frame 1.
            let _ = rune_core::handoff::take_prev_pid();
            return;
        }
        let update_prev_pid = rune_core::handoff::take_prev_pid();
        let (prev_pid, from_update) = if update_prev_pid != 0 {
            (update_prev_pid, true)
        } else if !RELAUNCH_ASN_DRAINED.swap(true, Ordering::AcqRel) {
            (crate::relaunch::relaunched_after().unwrap_or(0), false)
        } else {
            (0, false)
        };
        if prev_pid == 0 || prev_pid == std::process::id() {
            return;
        }
        let deadline = crate::time::now() + PREV_PID_DRAIN_TIMEOUT;
        loop {
            let still_registered = autoreleasepool(|| {
                NSRunningApplication::with_process_identifier(prev_pid as i32).is_some()
            });
            if !still_registered {
                break;
            }
            let rem = deadline.saturating_duration_since(crate::time::now());
            if rem.is_zero() {
                break;
            }
            let step = rem.as_secs_f64().min(ASN_DRAIN_POLL.as_secs_f64());
            // SAFETY: advances the main run loop in default mode for up to 2 ms so Launch
            // Services notifications can retire `prev_pid`'s ASN entry.
            unsafe {
                let _ = CFRunLoopRunInMode(kCFRunLoopDefaultMode, step, 1);
            }
        }
        if from_update {
            crate::marks::mark("update.prev_asn_drained");
        }
    }
}
