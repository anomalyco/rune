//! Opt-in native crash capture for POSIX signals, macOS Objective-C exceptions, and Windows
//! unhandled exceptions, beside [`App::on_panic`](super::App::on_panic).
//!
//! Nothing is installed or allocated unless an app calls [`App::on_crash`](super::App::on_crash)
//! or [`App::capture_crashes`](super::App::capture_crashes).
//!
//! - **macOS:** `SIGSEGV`, `SIGBUS`, `SIGILL`, `SIGFPE`, `SIGABRT`, and `SIGTRAP` on a dedicated
//!   `sigaltstack`, plus a chained `NSSetUncaughtExceptionHandler` whose `name` and `reason` are
//!   coalesced with the following `SIGABRT` into a single report (`reason` stays in its own field
//!   so callers can drop it before uploading).
//! - **Linux:** the same six POSIX signals on a `sigaltstack`, with ELF `NT_GNU_BUILD_ID` module
//!   identifiers.
//! - **Windows:** `SetUnhandledExceptionFilter` with `SetThreadStackGuarantee` for stack
//!   overflows and PE CodeView `RSDS` (or `TimeDateStamp` + `SizeOfImage`) build IDs. Windows
//!   `__fastfail` (`STATUS_STACK_BUFFER_OVERRUN` / `0xC000_0409`) terminates the process directly
//!   in the kernel and bypasses all in-process handlers.
//! - **Other targets (`wasm32`, iOS, Android, other Unix):** clean no-op stubs.
//!
//! Reports are stored one file per launch under `AppDirs::state()/crashes` (honoring
//! `RUNE_DIRS_ROOT`) keyed by [`App::app_id`](super::App::app_id) or
//! [`set_app_id`](super::set_app_id), or in the explicit directory passed to
//! [`App::capture_crashes`](super::App::capture_crashes). There is no executable-name fallback so
//! two apps never read each other's reports.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::el::Tx;
use crate::frame::stage::FrameStage;

use super::App;

mod format;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod modules_unix;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "unix.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
#[path = "stub.rs"]
mod platform;

#[cfg(test)]
mod pending_tests;
#[cfg(test)]
mod tests;

/// Maximum number of queued crash reports retained across launches and returned per
/// [`take_crash_reports`] / [`take_crash_reports_in`] or [`pending_crash_reports`] /
/// [`pending_crash_reports_in`] call.
pub const MAX_CRASH_REPORTS: usize = 5;

#[cfg(not(target_arch = "wasm32"))]
const REPORT_EXT: &str = "report";
#[cfg(not(target_arch = "wasm32"))]
const REPORT_PREFIX: &str = "crash-";
const NO_BACKEND: u8 = u8::MAX;

static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
static REFRESHED_FOR_GPU: AtomicBool = AtomicBool::new(false);
static ACTIVE_BACKEND: AtomicU8 = AtomicU8::new(NO_BACKEND);

/// `App::on_crash`'s callback, run on the UI thread after the first frame for each queued report.
#[doc(hidden)]
pub type OnCrash<S> = Box<dyn Fn(&mut S, &CrashReport, &mut Tx) + 'static>;

/// What kind of native fault produced a [`CrashReport`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CrashKind {
    /// A fatal POSIX signal number (macOS and Linux), such as `SIGSEGV` or `SIGABRT`.
    Signal(i32),
    /// A Windows structured exception code, such as `0xC000_0005` or `0xC000_00FD`.
    Exception(u32),
    /// An uncaught Objective-C `NSException` on macOS when the process exited before `SIGABRT`
    /// overwrote the report. When `SIGABRT` follows normally, the coalesced report has
    /// `CrashKind::Signal(SIGABRT)` with [`CrashReport::exception_name`] and
    /// [`CrashReport::exception_reason`] populated.
    ObjCException,
}

impl CrashKind {
    /// Human-readable symbol name for common signals and Windows exception codes, when known.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::Signal(sig) => match sig {
                4 => Some("SIGILL"),
                5 => Some("SIGTRAP"),
                6 => Some("SIGABRT"),
                7 | 10 => Some("SIGBUS"),
                8 => Some("SIGFPE"),
                11 => Some("SIGSEGV"),
                _ => None,
            },
            Self::Exception(code) => match code {
                0xC000_0005 => Some("EXCEPTION_ACCESS_VIOLATION"),
                0xC000_0006 => Some("EXCEPTION_IN_PAGE_ERROR"),
                0xC000_001D => Some("EXCEPTION_ILLEGAL_INSTRUCTION"),
                0xC000_008C => Some("EXCEPTION_ARRAY_BOUNDS_EXCEEDED"),
                0xC000_0094 => Some("EXCEPTION_INT_DIVIDE_BY_ZERO"),
                0xC000_00FD => Some("EXCEPTION_STACK_OVERFLOW"),
                0x8000_0003 => Some("EXCEPTION_BREAKPOINT"),
                _ => None,
            },
            Self::ObjCException => Some("NSException"),
        }
    }
}

impl fmt::Display for CrashKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Signal(sig) => match self.name() {
                Some(name) => write!(f, "{name} ({sig})"),
                None => write!(f, "signal {sig}"),
            },
            Self::Exception(code) => match self.name() {
                Some(name) => write!(f, "{name} (0x{code:08x})"),
                None => write!(f, "exception 0x{code:08x}"),
            },
            Self::ObjCException => f.write_str("NSException"),
        }
    }
}

/// One unsymbolicated frame from the crashing thread's stack.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CrashFrame {
    /// Basename of the loaded binary image containing this address, or empty if unresolved.
    pub module: String,
    /// Platform build identifier for symbolication (Mach-O `LC_UUID`, ELF `NT_GNU_BUILD_ID`, or
    /// Windows PE CodeView `RSDS` GUID+age / `code_id`), when present.
    pub build_id: Option<String>,
    /// Byte offset from the module's load base, or the raw instruction address when
    /// [`Self::module`] is empty.
    pub offset: u64,
}

/// A compact, unsymbolicated native crash report captured on a previous launch.
///
/// Full memory dumps, symbolication, and upload are intentionally out of scope. On macOS,
/// [`Self::exception_reason`] is kept separate from [`Self::exception_name`] because it can
/// contain app data; clear it (for example `report.exception_reason = None`) before uploading if
/// your privacy policy requires it.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashReport {
    /// Signal, Windows exception code, or standalone Objective-C exception.
    pub kind: CrashKind,
    /// Faulting address reported by the OS, when available.
    pub fault_address: Option<u64>,
    /// Crashing thread stack frames, innermost first (up to 64).
    pub frames: Vec<CrashFrame>,
    /// Rune crate version that recorded the report.
    pub rune_version: String,
    /// Target OS name (matching `std::env::consts::OS`).
    pub os: String,
    /// Target CPU architecture (matching `std::env::consts::ARCH`).
    pub arch: String,
    /// Active GPU backend identifier (`"metal"`, `"dx12"`, `"vulkan"`, `"gl"`, `"webgpu"`, or
    /// `"noop"`), if a surface-drawing GPU device had been created before the crash.
    pub backend: Option<String>,
    /// Active [`FrameStage`] at the time of the crash, if inside a tracked stage.
    pub frame_stage: Option<FrameStage>,
    /// macOS Objective-C `NSException` name, when captured.
    pub exception_name: Option<String>,
    /// macOS Objective-C `NSException` reason, kept in its own field so callers can drop it
    /// before upload.
    pub exception_reason: Option<String>,
}

impl CrashReport {
    /// Formats a concise, human-readable multi-line summary for logs or diagnostics.
    ///
    /// Includes [`Self::exception_name`] when present and omits [`Self::exception_reason`] so
    /// callers do not accidentally log potentially sensitive app data; append
    /// `exception_reason` explicitly if desired.
    #[must_use]
    pub fn details(&self) -> String {
        let mut out = String::new();
        writeln!(
            out,
            "crash: {} (rune {}, {}/{})",
            self.kind, self.rune_version, self.os, self.arch
        )
        .ok();
        if let Some(name) = &self.exception_name {
            writeln!(out, "exception: {name}").ok();
        }
        if let Some(addr) = self.fault_address {
            writeln!(out, "fault: 0x{addr:x}").ok();
        }
        if let Some(backend) = &self.backend {
            writeln!(out, "backend: {backend}").ok();
        }
        if let Some(stage) = self.frame_stage {
            writeln!(out, "stage: {}", stage.breadcrumb_name()).ok();
        }
        for (idx, frame) in self.frames.iter().enumerate() {
            let module = if frame.module.is_empty() {
                "<unknown>"
            } else {
                frame.module.as_str()
            };
            match &frame.build_id {
                Some(id) => {
                    writeln!(out, "  #{idx:<2} {module} + 0x{:x} ({id})", frame.offset).ok();
                }
                None => {
                    writeln!(out, "  #{idx:<2} {module} + 0x{:x}", frame.offset).ok();
                }
            }
        }
        out
    }
}

/// A pending native crash report read from disk without deleting its backing file yet.
///
/// Returned by [`pending_crash_reports`] and [`pending_crash_reports_in`]. Inspect the parsed
/// [`CrashReport`] via [`Self::report`] (or [`Self::report_mut`]), persist or process it, and
/// then call [`Self::acknowledge`] to delete the underlying report file. Dropping this handle
/// without calling [`Self::acknowledge`] leaves the file on disk so a later launch can retry.
///
/// Intentionally not `Clone` so each pending report file has a single owner responsible for
/// acknowledging it.
#[derive(Debug)]
pub struct PendingCrashReport {
    report: CrashReport,
    #[cfg(not(target_arch = "wasm32"))]
    path: PathBuf,
}

impl PendingCrashReport {
    /// Borrows the parsed [`CrashReport`].
    #[must_use]
    pub fn report(&self) -> &CrashReport {
        &self.report
    }

    /// Mutably borrows the parsed [`CrashReport`], for example to clear
    /// [`CrashReport::exception_reason`] before saving a sanitized copy.
    #[must_use]
    pub fn report_mut(&mut self) -> &mut CrashReport {
        &mut self.report
    }

    /// Deletes the underlying crash report file on disk, marking this report as processed.
    ///
    /// Returns `Ok(())` if the file was removed or was already absent (`ErrorKind::NotFound`),
    /// and returns an I/O error if deletion failed for another reason. Always returns `Ok(())` on
    /// `wasm32`.
    pub fn acknowledge(self) -> std::io::Result<()> {
        #[cfg(target_arch = "wasm32")]
        {
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        }
    }
}

impl AsRef<CrashReport> for PendingCrashReport {
    fn as_ref(&self) -> &CrashReport {
        &self.report
    }
}

struct CrashConfigInner<S> {
    dir: Option<PathBuf>,
    on_crash: Option<OnCrash<S>>,
}

/// Cold, boxed per-`App` crash capture configuration (8 bytes when disabled).
#[doc(hidden)]
pub struct CrashConfig<S>(Option<Box<CrashConfigInner<S>>>);

impl<S> Default for CrashConfig<S> {
    fn default() -> Self {
        Self(None)
    }
}

impl<S> CrashConfig<S> {
    fn get_or_insert(&mut self) -> &mut CrashConfigInner<S> {
        self.0.get_or_insert_with(|| {
            Box::new(CrashConfigInner {
                dir: None,
                on_crash: None,
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn is_enabled(&self) -> bool {
        self.0.is_some()
    }
}

impl<S: 'static> App<S> {
    /// Opts into native crash capture and overrides the directory where reports are stored.
    ///
    /// Use this when you want to capture crashes into a custom folder (including without
    /// registering [`Self::on_crash`], for example when draining reports before `App::run` with
    /// [`take_crash_reports_in`]). When omitted, [`Self::on_crash`] stores reports under
    /// `AppDirs::state()/crashes` (honoring `RUNE_DIRS_ROOT`) keyed by [`Self::app_id`] or
    /// [`crate::set_app_id`], with no executable-name fallback.
    ///
    /// Handlers install at [`Self::run`] / [`Self::try_run`] entry ahead of window and GPU device
    /// creation, chain any previously installed handler, and allocate nothing while crashing.
    /// No-op on `wasm32`, iOS, Android, and other unsupported targets.
    ///
    /// On Windows, `__fastfail` (`STATUS_STACK_BUFFER_OVERRUN` / `0xC000_0409`) terminates the
    /// process in the kernel and cannot be captured in-process.
    pub fn capture_crashes(mut self, dir: impl Into<PathBuf>) -> Self {
        self.crash.get_or_insert().dir = Some(dir.into());
        self
    }

    /// Opts into native crash capture and registers a callback to receive queued reports from
    /// previous launches, beside [`Self::on_panic`].
    ///
    /// Handlers install at [`Self::run`] / [`Self::try_run`] entry ahead of window and GPU device
    /// creation. Requires either [`Self::capture_crashes`] or an app ID set via [`Self::app_id`]
    /// or [`crate::set_app_id`]; otherwise no handler is installed so two apps never share a
    /// report directory.
    ///
    /// After the first frame (or immediately for windowless apps), queued reports are read and
    /// deleted **off the UI thread** in oldest-first order (up to [`MAX_CRASH_REPORTS`]) before
    /// `f` runs on the UI thread, so a crash inside `f` cannot loop. To inspect reports even when
    /// an app crashes repeatedly before its first frame, call [`take_crash_reports`] or
    /// [`take_crash_reports_in`] before `App::run`.
    ///
    /// Covers `SIGSEGV`, `SIGBUS`, `SIGILL`, `SIGFPE`, `SIGABRT`, and `SIGTRAP` on macOS and
    /// Linux (plus chained `NSSetUncaughtExceptionHandler` on macOS, coalesced with the following
    /// `SIGABRT`), and `SetUnhandledExceptionFilter` + `SetThreadStackGuarantee` on Windows
    /// (`__fastfail` is an OS in-process limit). No-op on `wasm32`, iOS, Android, and other
    /// unsupported targets.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// rune::set_app_id("com.example.editor");
    /// App::new(AppSpec::new("Editor", (800.0, 600.0), Vec::new, |_, _| el()))
    ///     .on_crash(|seen, report, _tx| {
    ///         seen.push(report.details());
    ///     })
    ///     .run();
    /// ```
    pub fn on_crash(mut self, f: impl Fn(&mut S, &CrashReport, &mut Tx) + 'static) -> Self {
        self.crash.get_or_insert().on_crash = Some(Box::new(f));
        self
    }

    /// Installs native crash handlers (if opted in) and wires post-first-frame delivery of any
    /// queued reports from prior launches.
    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    pub(super) fn prepare_crash_capture(&mut self) {
        let Some(cfg) = self.crash.0.take() else {
            return;
        };
        let app_id = self.app_id.as_deref().or_else(|| super::app_id());
        let Some(dir) = resolve_dir(cfg.dir.as_deref(), app_id) else {
            return;
        };
        let _installed = install_in(&dir);
        if let Some(hook) = cfg.on_crash {
            let handle = self.handle();
            if self.open {
                let mut prev_ready = self.on_ready.take();
                let mut pending = Some((dir, hook, handle));
                self.on_ready = Some(Box::new(move |win| {
                    if let Some(prev) = prev_ready.as_mut() {
                        prev(win);
                    }
                    if let Some((dir, hook, handle)) = pending.take() {
                        schedule_delivery(dir, hook, handle);
                    }
                }));
            } else {
                schedule_delivery(dir, hook, handle);
            }
        }
    }
}

/// Reads and removes up to [`MAX_CRASH_REPORTS`] pending crash reports (oldest first) from the
/// default directory for [`crate::set_app_id`] (`AppDirs::state()/crashes`, honoring
/// `RUNE_DIRS_ROOT`).
///
/// Call this before [`App::run`] to recover reports when an app crashes before its first frame.
/// Returns an empty `Vec` if no app ID has been set, no reports are queued, or on `wasm32`.
/// Each file is deleted before this function returns so a crash while processing a report cannot
/// loop. To keep each report on disk until you finish persisting it, use
/// [`pending_crash_reports`] instead.
#[must_use]
pub fn take_crash_reports() -> Vec<CrashReport> {
    let Some(dir) = resolve_dir(None, super::app_id()) else {
        return Vec::new();
    };
    take_crash_reports_in(dir)
}

/// Reads and removes up to [`MAX_CRASH_REPORTS`] pending crash reports (oldest first) from `dir`.
///
/// Each report file is deleted before this function returns (including malformed or oversized
/// `.report` files, which are discarded without panicking). Returns an empty `Vec` on `wasm32`
/// or when `dir` does not exist. To delete each report only after saving or processing it, use
/// [`pending_crash_reports_in`] instead.
#[must_use]
pub fn take_crash_reports_in(dir: impl AsRef<Path>) -> Vec<CrashReport> {
    take_crash_reports_inner(dir.as_ref())
}

/// Reads up to [`MAX_CRASH_REPORTS`] pending crash reports (oldest first) from the default
/// directory for [`crate::set_app_id`] (`AppDirs::state()/crashes`, honoring `RUNE_DIRS_ROOT`)
/// without deleting the valid report files yet.
///
/// Call [`PendingCrashReport::acknowledge`] on each returned item after saving or processing it
/// so any unacknowledged reports remain on disk for the next launch if a write fails or the app
/// exits early. Malformed or oversized `.report` files are discarded without panicking. Returns an
/// empty `Vec` if no app ID has been set, no reports are queued, or on `wasm32`.
///
/// Use [`take_crash_reports`] or [`App::on_crash`] when you want Rune to remove each file before
/// handling it so a crash while processing a report cannot loop.
#[must_use]
pub fn pending_crash_reports() -> Vec<PendingCrashReport> {
    let Some(dir) = resolve_dir(None, super::app_id()) else {
        return Vec::new();
    };
    pending_crash_reports_in(dir)
}

/// Reads up to [`MAX_CRASH_REPORTS`] pending crash reports (oldest first) from `dir` without
/// deleting the valid report files yet.
///
/// Call [`PendingCrashReport::acknowledge`] on each returned item after saving or processing it
/// so any unacknowledged reports remain on disk for a later retry. Malformed or oversized
/// `.report` files are discarded without panicking, while unrelated files and files that cannot be
/// read due to a transient I/O error are left untouched. Returns an empty `Vec` on `wasm32` or
/// when `dir` does not exist.
///
/// ```no_run
/// # fn save_sanitized_copy(_: &std::path::Path, _: &rune::CrashReport) -> std::io::Result<()> { Ok(()) }
/// # fn import(crash_dir: &std::path::Path, review_dir: &std::path::Path) -> std::io::Result<()> {
/// for pending in rune::pending_crash_reports_in(crash_dir) {
///     save_sanitized_copy(review_dir, pending.report())?;
///     pending.acknowledge()?;
/// }
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn pending_crash_reports_in(dir: impl AsRef<Path>) -> Vec<PendingCrashReport> {
    pending_crash_reports_inner(dir.as_ref())
}

#[cfg(target_arch = "wasm32")]
fn take_crash_reports_inner(_dir: &Path) -> Vec<CrashReport> {
    Vec::new()
}

#[cfg(target_arch = "wasm32")]
fn pending_crash_reports_inner(_dir: &Path) -> Vec<PendingCrashReport> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn take_crash_reports_inner(dir: &Path) -> Vec<CrashReport> {
    let entries = list_report_files(dir);
    let mut reports = Vec::new();
    for path in entries {
        if reports.len() >= MAX_CRASH_REPORTS {
            break;
        }
        let meta_ok = std::fs::metadata(&path)
            .is_ok_and(|m| m.is_file() && m.len() <= format::MAX_REPORT_FILE_BYTES);
        let bytes = if meta_ok {
            std::fs::read(&path).ok()
        } else {
            None
        };
        // Delete before parsing/returning so a crash while handling a report can never loop.
        drop(std::fs::remove_file(&path));
        if let Some(bytes) = bytes
            && let Some(report) = format::parse_report(&bytes)
        {
            reports.push(report);
        }
    }
    reports
}

#[cfg(not(target_arch = "wasm32"))]
enum ReadReport {
    Valid(CrashReport),
    Discard,
    Skip,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_report_file(path: &Path) -> ReadReport {
    use std::io::Read as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut opts, 0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT

    let Ok(file) = opts.open(path) else {
        return ReadReport::Skip;
    };
    let Ok(meta) = file.metadata() else {
        return ReadReport::Skip;
    };
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x0400 != 0 {
        return ReadReport::Skip;
    }
    if !meta.file_type().is_file() {
        return ReadReport::Skip;
    }
    if meta.len() > format::MAX_REPORT_FILE_BYTES {
        return ReadReport::Discard;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    let limit = format::MAX_REPORT_FILE_BYTES + 1;
    if file.take(limit).read_to_end(&mut bytes).is_err() {
        return ReadReport::Skip;
    }
    if bytes.len() as u64 > format::MAX_REPORT_FILE_BYTES {
        return ReadReport::Discard;
    }
    match format::parse_report(&bytes) {
        Some(report) => ReadReport::Valid(report),
        None => ReadReport::Discard,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pending_crash_reports_inner(dir: &Path) -> Vec<PendingCrashReport> {
    let entries = list_report_files(dir);
    let mut reports = Vec::new();
    for path in entries {
        if reports.len() >= MAX_CRASH_REPORTS {
            break;
        }
        match read_report_file(&path) {
            ReadReport::Valid(report) => reports.push(PendingCrashReport { report, path }),
            ReadReport::Discard => drop(std::fs::remove_file(&path)),
            ReadReport::Skip => {}
        }
    }
    reports
}

/// Resolves raw instruction addresses (innermost first) into [`CrashFrame`]s using a fresh
/// snapshot of currently loaded modules (including libraries loaded after launch).
///
/// Must only be called on a normal thread while no target thread is suspended (never inside a
/// signal or exception handler), because enumerating loaded modules may allocate or acquire the
/// OS loader lock.
#[cfg(any(
    all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
    all(target_os = "windows", target_arch = "x86_64"),
))]
pub(crate) fn resolve_frames(pcs: &[usize]) -> Vec<CrashFrame> {
    if pcs.is_empty() {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    let entries = modules_unix::snapshot_modules();
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    let entries = platform::snapshot_modules();
    let snapshot = format::ModuleSnapshot::from_vec(entries);
    pcs.iter()
        .enumerate()
        .filter(|&(_, &pc)| pc != 0)
        .map(|(idx, &pc)| {
            // Return addresses after frame 0 point just past the call instruction; step back one
            // byte so calls at the end of a function (or `noreturn` calls) resolve to the caller.
            let lookup = if idx == 0 { pc } else { pc.saturating_sub(1) };
            if let Some(entry) = snapshot.find(lookup) {
                let module = String::from_utf8_lossy(entry.name_bytes()).into_owned();
                let id = entry.build_id_bytes();
                let build_id =
                    (!id.is_empty()).then(|| String::from_utf8_lossy(id).into_owned());
                CrashFrame {
                    module,
                    build_id,
                    offset: lookup.saturating_sub(entry.base) as u64,
                }
            } else {
                CrashFrame {
                    module: String::new(),
                    build_id: None,
                    offset: lookup as u64,
                }
            }
        })
        .collect()
}

/// Records the active surface-drawing GPU backend for crash reports and refreshes the module
/// snapshot once so lazily loaded GPU driver libraries carry module names and build IDs.
pub(crate) fn record_backend(backend: rune_core::adapter_info::Backend) {
    ACTIVE_BACKEND.store(backend as u8, Ordering::Relaxed);
    if CAPTURE_ACTIVE.load(Ordering::Acquire)
        && !REFRESHED_FOR_GPU.swap(true, Ordering::AcqRel)
    {
        platform::refresh_modules();
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn current_backend() -> Option<&'static str> {
    let raw = ACTIVE_BACKEND.load(Ordering::Relaxed);
    if raw == NO_BACKEND {
        return None;
    }
    for backend in rune_core::adapter_info::Backend::ALL {
        if backend as u8 == raw {
            return Some(backend.to_str());
        }
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn current_frame_stage() -> Option<FrameStage> {
    rune_present::timing::stage::current_stage_breadcrumb()
}

fn resolve_dir(explicit: Option<&Path>, app_id: Option<&str>) -> Option<PathBuf> {
    resolve_dir_with(explicit, app_id, rune_core::dirs::AppDirs::new)
}

fn resolve_dir_with(
    explicit: Option<&Path>,
    app_id: Option<&str>,
    dirs_for: impl FnOnce(&str) -> Option<rune_core::dirs::AppDirs>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if dir.as_os_str().is_empty() {
            return None;
        }
        return Some(dir.to_path_buf());
    }
    let id = app_id.map(str::trim).filter(|s| !s.is_empty())?;
    Some(dirs_for(id)?.state().join("crashes"))
}

#[cfg(not(target_arch = "wasm32"))]
fn list_report_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let is_ext = p.extension().and_then(|e| e.to_str()) == Some(REPORT_EXT);
            let is_prefixed = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(REPORT_PREFIX));
            is_ext && is_prefixed
        })
        .collect();
    // Filenames begin with zero-padded epoch nanoseconds, so lexicographical order is oldest-first.
    files.sort();
    files
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn prune_dir(dir: &Path, keep: usize) {
    let files = list_report_files(dir);
    if files.len() <= keep {
        return;
    }
    for old in &files[..files.len() - keep] {
        drop(std::fs::remove_file(old));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn make_report_path(dir: &Path) -> PathBuf {
    let nanos = rune_core::time::system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let pid = std::process::id();
    dir.join(format!("{REPORT_PREFIX}{nanos:020}-{pid}.{REPORT_EXT}"))
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(crate) fn install_in(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    prune_dir(dir, MAX_CRASH_REPORTS);
    let report_path = make_report_path(dir);
    if !platform::install(&report_path) {
        return false;
    }
    rune_present::timing::stage::enable_stage_breadcrumb();
    CAPTURE_ACTIVE.store(true, Ordering::Release);
    true
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
mod delivery {
    use std::any::Any;
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{OnCrash, take_crash_reports_in};
    use crate::app::AppHandle;

    static NEXT_HOOK_ID: AtomicU64 = AtomicU64::new(1);

    rune_core::tls::thread_local! {
        static PENDING_HOOKS: RefCell<Vec<(u64, Box<dyn Any>)>> = const { RefCell::new(Vec::new()) };
    }

    fn insert_hook<S: 'static>(hook: OnCrash<S>) -> u64 {
        let id = NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed);
        PENDING_HOOKS.with_borrow_mut(|slots| slots.push((id, Box::new(hook))));
        id
    }

    fn take_hook<S: 'static>(id: u64) -> Option<OnCrash<S>> {
        let boxed = PENDING_HOOKS.with_borrow_mut(|slots| {
            let pos = slots.iter().position(|(k, _)| *k == id)?;
            Some(slots.swap_remove(pos).1)
        })?;
        boxed.downcast::<OnCrash<S>>().ok().map(|b| *b)
    }

    /// Reads and deletes queued reports on a short-lived background thread, then delivers them
    /// back to the UI thread via `AppHandle::update_if` so `OnCrash<S>` does not need `Send`.
    pub(super) fn schedule_delivery<S: 'static>(
        dir: PathBuf,
        hook: OnCrash<S>,
        handle: AppHandle<S>,
    ) {
        let id = insert_hook(hook);
        let spawned = std::thread::Builder::new()
            .name("rune-crash-read".into())
            .spawn(move || {
                let reports = take_crash_reports_in(&dir);
                handle.update_if(move |state, tx| {
                    let Some(hook) = take_hook::<S>(id) else {
                        return false;
                    };
                    if reports.is_empty() {
                        return false;
                    }
                    for report in &reports {
                        hook(state, report, tx);
                    }
                    true
                });
            });
        if spawned.is_err() {
            drop(take_hook::<S>(id));
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
use delivery::schedule_delivery;

#[cfg(any(target_os = "macos", test))]
mod dynamic_table;
