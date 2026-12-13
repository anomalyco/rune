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
//!    [`Handoff::stage_warm_banner`] is set): prints and flushes the banner, scrubs stage-warm env
//!    vars and ignores `SIGPIPE`, redirects fd `1` to `/dev/null` via checked `dup3(..., O_CLOEXEC)`,
//!    arms a fail-closed 3 s `_exit(0)` watchdog, prewarms system fonts and (when a DRM render node
//!    exists and `RUNE_CPU_FIRST != only`) headless GPU pipelines via `warm_gpu_with`, and exits `0`.
//! 3. **Windows startup hygiene**: strips Windows Program Compatibility Assistant shims
//!    (`DetectorsAppHealth`, `Installer`) from `__COMPAT_LAYER` and moves the working directory
//!    out of the install folder to `%USERPROFILE%` so updates can rename it cleanly.
//! 4. **Readiness pipe entry**: [`rune_core::handoff::enter_main`] reads and scrubs
//!    `RUNE_UPDATE_*` (and any configured legacy prefix), writes `'M'`, and (on Linux) parks on
//!    the `'G'` handover gate.
//! 5. **macOS foreground QoS promotion**: [`crate::promote_launch_qos`].
//! 6. **Image-page prefetch**: starts [`ask_image_pages`] when a cache directory was provided.

mod stage_warm;
#[cfg(test)]
mod tests;

use std::path::Path;

pub use rune_core::handoff::{
    READY_DIR_ENV, RELAUNCH_DROPS, ReadyReceipt, is_inside_install_dir, strip_pca_compat_layers,
    without_relaunch_drops,
};

/// Builder for single-threaded startup handoff initialization at the top of `main()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Handoff<'a> {
    cache_dir: Option<&'a Path>,
    legacy_env_prefix: Option<&'a str>,
    stage_warm_banner: Option<&'a str>,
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

    /// Executes the single-threaded handoff startup sequence in strict invariant order.
    pub fn init(self) {
        #[cfg(target_os = "macos")]
        stage_warm::run_macos_if_asked(self.stage_warm_banner);

        #[cfg(target_os = "linux")]
        stage_warm::run_linux_if_asked(self.stage_warm_banner);

        #[cfg(target_os = "windows")]
        {
            shed_pca_compat_layers();
            leave_install_folder();
        }

        rune_core::handoff::enter_main(self.legacy_env_prefix);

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

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn shed_pca_compat_layers() {
    let Some(raw) = rune_core::env::var_os("__COMPAT_LAYER") else {
        return;
    };
    let layers = raw.to_string_lossy();
    let Some(kept) = strip_pca_compat_layers(&layers) else {
        return;
    };
    crate::marks::note("compat.layer", "inherited");
    // SAFETY: called once from `Handoff::init` while single-threaded at the top of `main`.
    unsafe {
        if kept.is_empty() {
            std::env::remove_var("__COMPAT_LAYER");
        } else {
            std::env::set_var("__COMPAT_LAYER", kept);
        }
    }
}

#[cfg(target_os = "windows")]
fn leave_install_folder() {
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

#[cfg(target_os = "macos")]
mod macos_asn {
    use std::ffi::c_void;
    use std::time::Duration;

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::{class, msg_send};
    use objc2_app_kit::NSRunningApplication;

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
    pub(super) fn drain_prev_pid_asn() {
        let prev_pid = rune_core::handoff::take_prev_pid();
        if prev_pid == 0 || prev_pid == std::process::id() {
            return;
        }
        let deadline = crate::time::now() + PREV_PID_DRAIN_TIMEOUT;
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
        crate::marks::mark("update.prev_asn_drained");
    }
}
