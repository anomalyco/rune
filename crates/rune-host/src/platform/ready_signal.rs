//! Unified process readiness signaling: update-handoff `'R'` pipe completion, optional
//! `$RUNE_READY_DIR/<bundle_id>.<pid>` atomic JSON receipts, and the `image_pages::first_frame`
//! snapshot gate.
//!
//! Readiness can be reached from five distinct sources ([`ReadySource`]):
//! - [`ReadySource::Presented`]: a visible GPU or CPU-first Frame 1 reached the display; fires
//!   `'R'`, writes the receipt if `RUNE_READY_DIR` is set, and releases `image_pages::first_frame`.
//! - [`ReadySource::WindowlessTurn`]: the event loop settled Turn 1 with zero visible windows
//!   (tray/windowless apps); fires `'R'` and writes the receipt without firing
//!   `image_pages::first_frame`.
//! - [`ReadySource::SkippedOrMinimized`]: `Host::run_on_ready` returned (including skipped or
//!   minimized `READY_FALLBACK` windows); fires `'R'` and writes the receipt without firing
//!   `image_pages::first_frame`.
//! - [`ReadySource::Forwarded`]: `single_instance` forwarded launch arguments to an already-running
//!   primary instance and is about to exit `0`; fires `'R'` and leaves the receipt on disk across
//!   exit so an update supervisor polling `$RUNE_READY_DIR` does not falsely roll back.
//! - [`ReadySource::Headless`]: a process-level headless tooling run completed; fires `'R'` and
//!   writes the receipt without firing `image_pages::first_frame`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use rune_core::handoff::ReadyReceipt;

/// How this process reached launch readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReadySource {
    /// Genuine Frame-1 pixel presentation (GPU or CPU-first visible window).
    Presented,
    /// Event loop completed Turn 1 with zero visible windows (tray/windowless app).
    WindowlessTurn,
    /// `Host::run_on_ready` returned (including skipped/minimized fallback windows).
    SkippedOrMinimized,
    /// `single_instance` forwarded to an already-running primary instance and is exiting `0`.
    Forwarded,
    /// Process-level headless tooling run completed.
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    Headless,
}

impl ReadySource {
    /// Only genuine Frame-1 presentation should trigger the `image_pages` working-set snapshot so
    /// tray/windowless, minimized, forwarded, or headless runs never overwrite `launch-pages.bin`.
    #[inline]
    #[doc(hidden)] pub const fn captures_image_pages(self) -> bool {
        matches!(self, Self::Presented)
    }

    /// Whether process exit should unlink the readiness receipt.
    ///
    /// `Forwarded` returns immediately from `single_instance` so the process exits within
    /// microseconds; keeping the receipt lets a polling update supervisor observe it after exit.
    /// Supervisors should use a unique per-launch `RUNE_READY_DIR` (or remove verified receipts)
    /// so kept receipts never collide across OS PID reuse.
    #[inline]
    #[doc(hidden)] pub const fn clears_on_exit(self) -> bool {
        !matches!(self, Self::Forwarded)
    }

    #[inline]
    #[doc(hidden)] pub const fn as_str(self) -> &'static str {
        match self {
            Self::Presented => "presented",
            Self::WindowlessTurn => "windowless_turn",
            Self::SkippedOrMinimized => "skipped_or_minimized",
            Self::Forwarded => "forwarded",
            Self::Headless => "headless",
        }
    }
}

static RUN: OnceLock<Instant> = OnceLock::new();
#[doc(hidden)] pub static READY: AtomicBool = AtomicBool::new(false);
static WRITTEN: Mutex<Written> = Mutex::new(Written::NotYet);

/// Explicit state of this process's readiness receipt.
#[derive(Debug, PartialEq)]
enum Written {
    /// Readiness has not yet been reached.
    NotYet,
    /// Ready, with no receipt file (no `RUNE_READY_DIR`, write failed, or already removed).
    NoFile,
    /// Ready, with receipt file written at this path and cleaned up at exit.
    At(PathBuf),
    /// Ready, with receipt file intentionally kept across immediate exit (single-instance forward).
    Kept,
}

/// Records the event loop start instant as a fallback when OS process age is unavailable.
#[doc(hidden)] pub fn run_starts() {
    RUN.get_or_init(crate::time::now);
}

/// Fast-path check for whether this process has already signalled launch readiness.
#[inline]
#[doc(hidden)] pub fn is_ready() -> bool {
    READY.load(Ordering::Relaxed)
}

/// Legacy compatibility entry point called by `Host::run_on_ready` (`stepping.rs`).
#[doc(hidden)] pub fn ready() {
    note_ready(ReadySource::SkippedOrMinimized);
}

/// Marks this process ready from `source` (idempotent; fast-paths on relaxed atomic loads after
/// the first readiness and first-frame events).
#[doc(hidden)] pub fn note_ready(source: ReadySource) {
    if source.captures_image_pages() {
        crate::platform::image_pages::first_frame();
    }
    if READY.load(Ordering::Relaxed) {
        return;
    }
    // During a live handover the outgoing window must remain visible until a real first frame is
    // presented, so do not let windowless/fallback readiness signal `'R'` early.
    if rune_core::handover::is_incoming()
        && matches!(source, ReadySource::WindowlessTurn | ReadySource::SkippedOrMinimized)
    {
        return;
    }
    let dir = rune_core::handoff::resolve_ready_dir();
    note_ready_in(source, dir.as_deref().map(Path::as_os_str));
}

#[doc(hidden)] pub fn note_ready_in(source: ReadySource, dir: Option<&OsStr>) {
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if *written != Written::NotYet {
        return;
    }
    READY.store(true, Ordering::Release);
    rune_core::handoff::signal_ready();
    #[cfg(target_os = "macos")]
    if matches!(source, ReadySource::Presented) {
        crate::platform::macos::handover::on_first_frame_presented();
    }
    #[cfg(target_os = "windows")]
    if matches!(source, ReadySource::Presented) {
        crate::platform::win32::handover::on_first_frame_presented();
    }
    let Some(dir) = dir.filter(|dir| !dir.is_empty()) else {
        *written = Written::NoFile;
        return;
    };
    let ready_ms = crate::platform::process_age::process_age()
        .or_else(|| RUN.get().map(Instant::elapsed))
        .map_or(0, |age| age.as_millis() as u64);
    let receipt = ReadyReceipt::new(
        std::process::id(),
        bundle_id(),
        ready_ms,
        env!("CARGO_PKG_VERSION"),
    );
    *written = match receipt.write_in_with_source(Some(dir), Some(source.as_str())) {
        Some(Ok(path)) => {
            if source.clears_on_exit() {
                on_exit();
                Written::At(path)
            } else {
                Written::Kept
            }
        }
        Some(Err(error)) => {
            #[cfg(debug_assertions)]
            eprintln!(
                "rune: couldn't write the {} readiness file: {error}",
                rune_core::handoff::READY_DIR_ENV,
            );
            let _ = error;
            Written::NoFile
        }
        None => Written::NoFile,
    };
}

/// Removes the readiness receipt file if this process wrote one. Runs as the event loop returns
/// and at process exit.
#[doc(hidden)] pub fn clear() {
    let path = {
        // At exit, another thread may hold the lock; leaving the file then matches a kill.
        let Ok(mut written) = WRITTEN.try_lock() else {
            return;
        };
        match std::mem::replace(&mut *written, Written::NoFile) {
            Written::At(path) => Some(path),
            other => {
                *written = other;
                None
            }
        }
    };
    if let Some(path) = path {
        std::fs::remove_file(path).ok();
    }
}

/// The main bundle's identifier on macOS, else the executable's filename.
#[doc(hidden)] pub fn bundle_id() -> String {
    #[cfg(target_os = "macos")]
    if let Some(id) = main_bundle_id() {
        return id;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "rune-app".into())
}

#[cfg(target_os = "macos")]
fn main_bundle_id() -> Option<String> {
    use rune_objc::autoreleasepool;
    use rune_objc::foundation::NSBundle;
    autoreleasepool(|| {
        NSBundle::main_bundle()
            .bundle_identifier()
            .map(|id| id.to_string_utf8())
            .filter(|id| !id.is_empty())
    })
}

/// Removes the receipt file when the process exits via `exit`, as AppKit's Quit or Windows CRT
/// process teardown does.
#[allow(unsafe_code)]
fn on_exit() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        extern "C" fn at_exit() {
            clear();
        }
        // SAFETY: registers a plain `extern "C"` function with no captured state.
        unsafe {
            libc::atexit(at_exit);
        }
    }
    #[cfg(target_os = "windows")]
    {
        unsafe extern "C" {
            fn atexit(func: extern "C" fn()) -> std::ffi::c_int;
        }
        extern "C" fn at_exit() {
            clear();
        }
        // SAFETY: registers a plain `extern "C"` function with no captured state with the C
        // runtime's exit-handler table.
        unsafe {
            let _ = atexit(at_exit);
        }
    }
}
