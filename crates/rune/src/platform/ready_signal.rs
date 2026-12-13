//! Unified process readiness signaling: update-handoff `'R'` pipe completion, optional
//! `$RUNE_READY_DIR/<bundle_id>.<pid>` atomic JSON receipts, and the `image_pages::first_frame`
//! snapshot gate.
//!
//! Readiness can be reached from four distinct sources ([`ReadySource`]):
//! - [`ReadySource::Presented`]: a visible GPU or CPU-first Frame 1 reached the display; fires
//!   `'R'`, writes the receipt if `RUNE_READY_DIR` is set, and releases `image_pages::first_frame`.
//! - [`ReadySource::WindowlessTurn`]: the event loop settled Turn 1 with zero visible windows
//!   (tray/windowless apps); fires `'R'` and writes the receipt without firing
//!   `image_pages::first_frame`.
//! - [`ReadySource::SkippedOrMinimized`]: `Host::run_on_ready` returned (including skipped or
//!   minimized `READY_FALLBACK` windows); fires `'R'` and writes the receipt without firing
//!   `image_pages::first_frame`.
//! - [`ReadySource::Headless`]: a process-level headless tooling run completed; fires `'R'` and
//!   writes the receipt without firing `image_pages::first_frame`.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use rune_core::handoff::{READY_DIR_ENV, ReadyReceipt};

/// How this process reached launch readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadySource {
    /// Genuine Frame-1 pixel presentation (GPU or CPU-first visible window).
    Presented,
    /// Event loop completed Turn 1 with zero visible windows (tray/windowless app).
    WindowlessTurn,
    /// `Host::run_on_ready` returned (including skipped/minimized fallback windows).
    SkippedOrMinimized,
    /// Process-level headless tooling run completed.
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    Headless,
}

impl ReadySource {
    /// Only genuine Frame-1 presentation should trigger the `image_pages` working-set snapshot so
    /// tray/windowless, minimized, or headless runs never overwrite `launch-pages.bin`.
    #[inline]
    pub(crate) const fn captures_image_pages(self) -> bool {
        matches!(self, Self::Presented)
    }
}

static RUN: OnceLock<Instant> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static WRITTEN: Mutex<Written> = Mutex::new(Written::NotYet);

/// Explicit state of this process's readiness receipt.
#[derive(Debug, PartialEq)]
enum Written {
    /// Readiness has not yet been reached.
    NotYet,
    /// Ready, with no receipt file (no `RUNE_READY_DIR`, write failed, or already removed).
    NoFile,
    /// Ready, with receipt file written at this path.
    At(PathBuf),
}

/// Records the event loop start instant as a fallback when OS process age is unavailable.
pub(crate) fn run_starts() {
    RUN.get_or_init(crate::time::now);
}

/// Fast-path check for whether this process has already signalled launch readiness.
#[inline]
pub(crate) fn is_ready() -> bool {
    READY.load(Ordering::Relaxed)
}

/// Legacy compatibility entry point called by `Host::run_on_ready` (`stepping.rs`).
pub(crate) fn ready() {
    note_ready(ReadySource::SkippedOrMinimized);
}

/// Marks this process ready from `source` (idempotent; fast-paths on a single relaxed atomic load
/// after the first readiness event).
pub(crate) fn note_ready(source: ReadySource) {
    if READY.load(Ordering::Relaxed) {
        return;
    }
    note_ready_in(source, rune_core::env::var_os(READY_DIR_ENV).as_deref());
}

fn note_ready_in(source: ReadySource, dir: Option<&OsStr>) {
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if *written != Written::NotYet {
        return;
    }
    READY.store(true, Ordering::Release);
    rune_core::handoff::signal_ready();
    if source.captures_image_pages() {
        crate::platform::image_pages::first_frame();
    }
    let Some(dir) = dir.filter(|dir| !dir.is_empty()) else {
        *written = Written::NoFile;
        return;
    };
    let ready_ms = crate::tooling::perf_warn::launch::process_age()
        .or_else(|| RUN.get().map(Instant::elapsed))
        .map_or(0, |age| age.as_millis() as u64);
    let receipt = ReadyReceipt::new(
        std::process::id(),
        bundle_id(),
        ready_ms,
        env!("CARGO_PKG_VERSION"),
    );
    *written = match receipt.write_in(Some(dir)) {
        Some(Ok(path)) => {
            on_exit();
            Written::At(path)
        }
        Some(Err(error)) => {
            #[cfg(debug_assertions)]
            eprintln!("rune: couldn't write the {READY_DIR_ENV} readiness file: {error}");
            let _ = error;
            Written::NoFile
        }
        None => Written::NoFile,
    };
}

/// Removes the readiness receipt file if this process wrote one. Runs as the event loop returns
/// and at process exit.
pub(crate) fn clear() {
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
fn bundle_id() -> String {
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
#[allow(unsafe_code)]
fn main_bundle_id() -> Option<String> {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::NSString;
    // SAFETY: `NSBundle.mainBundle` and `bundleIdentifier` are thread-safe reads.
    unsafe {
        let bundle: Option<Retained<AnyObject>> = msg_send![class!(NSBundle), mainBundle];
        let id: Option<Retained<NSString>> = msg_send![&*bundle?, bundleIdentifier];
        id.map(|id| id.to_string()).filter(|id| !id.is_empty())
    }
}

/// Removes the receipt file when the process exits via `exit`, as AppKit's Quit does.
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
}

#[cfg(test)]
#[path = "ready_signal_tests.rs"]
mod tests;
