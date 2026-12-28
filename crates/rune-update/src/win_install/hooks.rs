//! Host lifecycle hooks for Windows per-user install and uninstall operations.
//!
//! Kept OS-agnostic so callback types are usable from cross-platform configuration code and
//! panic/error/timeout/marker isolation runs directly in unit tests on Linux, macOS, and Windows.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Default time limit for [`BeforeRemoveFn`] callbacks before uninstall logs a timeout and
/// continues removing the application.
pub const DEFAULT_BEFORE_REMOVE_TIMEOUT: Duration = Duration::from_secs(15);

/// Attempt marker written inside the verified install root before invoking [`BeforeRemoveFn`].
///
/// Deleted together with the install root when removal succeeds. If a previous uninstall attempt
/// aborted (for example a panic under `panic = "abort"`), hung holding a file inside `root` past
/// the timeout, or failed during directory removal after the callback already ran, a subsequent
/// retry sees this marker, skips the callback, and proceeds with unregistration and file removal
/// so a broken cleanup hook can never make an app impossible to remove.
#[cfg(any(all(windows, feature = "win-install"), test))]
pub(crate) const BEFORE_REMOVE_MARKER: &str = ".rune-uninstall-before-remove.attempted";

/// Context passed to a host [`BeforeRemoveFn`] callback during a verified Windows uninstall.
///
/// The callback runs **once** per uninstall, after ownership verification and after running app
/// processes under `root` have exited, and **before** Rune unregisters shortcuts/registry entries
/// or deletes files.
///
/// When `--uninstall` was launched from inside `root` (including from Apps & features), this
/// callback runs inside the detached helper copy staged in `%TEMP%`, with no app window open and
/// no copy of the application running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UninstallContext<'a> {
    /// Verified canonical install root about to be removed.
    pub root: &'a Path,
    /// `true` when `--purge` was passed ("remove the app and user data"); `false` when removing
    /// only the app installation.
    pub purge: bool,
    /// `true` when `--quiet` was passed (for example via `QuietUninstallString` or CLI `--quiet`).
    pub quiet: bool,
}

/// Optional host callback invoked once during a verified Windows uninstall to clean up
/// app-specific files or registry entries (such as browser native-messaging hosts, cache folders,
/// or helper temp files) before Rune unregisters and removes the install root.
///
/// When `--uninstall` is triggered from an executable inside `root` (such as from Apps &
/// features), this callback runs inside the detached helper copy in `%TEMP%`, once, with no
/// window and no app running.
///
/// Returning `Err`, an unwinding panic, or exceeding the configured timeout is logged and the
/// uninstall continues. Before invoking the callback, Rune writes an attempt marker inside `root`
/// (removed with `root` when uninstall finishes):
/// - **Retries and `panic = "abort"`:** Only unwinding panics can be caught in-process via
///   `std::panic::catch_unwind`. If the host is compiled with `panic = "abort"` (such as Cargo's
///   `release-lean` profile), a panic inside the callback aborts that attempt, and the next
///   uninstall retry sees the marker, skips the callback, and finishes removing the app. The
///   marker also ensures the callback is not re-run if directory removal fails transiently after
///   the callback already ran or after a timed-out callback held files open inside `root`. Hosts
///   built with `panic = "abort"` should still keep their callback panic-free so uninstall
///   completes on the first try.
/// - **Timeouts:** When the timeout expires, the worker thread is detached and continues running
///   while Rune unregisters entries and removes `root` (until the uninstaller exits), so hosts
///   must not assume `root` still exists or hold open file handles inside `root` past the time
///   limit.
pub type BeforeRemoveFn = Arc<dyn Fn(&UninstallContext<'_>) -> Result<(), String> + Send + Sync>;

/// Extensible host hooks for Windows install/uninstall CLI entrypoints.
///
/// Construct via [`InstallHooks::default`] / [`InstallHooks::new`] and builder methods.
#[non_exhaustive]
#[derive(Clone)]
pub struct InstallHooks {
    /// Optional host callback invoked once during a verified Windows uninstall, after ownership
    /// checks and closing running instances, and before Rune removes anything.
    ///
    /// See [`BeforeRemoveFn`] for detached `%TEMP%` execution, attempt-marker retry semantics
    /// (including `panic = "abort"`), and timeout detachment.
    pub before_remove: Option<BeforeRemoveFn>,
    /// Time limit for [`Self::before_remove`] before logging a timeout and continuing uninstall.
    /// Defaults to [`DEFAULT_BEFORE_REMOVE_TIMEOUT`] (15 s).
    ///
    /// After a timeout, the callback keeps running on a detached worker thread while Rune proceeds
    /// with unregistration and `remove_dir`; callbacks must not assume `root` still exists or keep
    /// files open inside it past this limit.
    pub before_remove_timeout: Duration,
}

impl Default for InstallHooks {
    fn default() -> Self {
        Self {
            before_remove: None,
            before_remove_timeout: DEFAULT_BEFORE_REMOVE_TIMEOUT,
        }
    }
}

impl fmt::Debug for InstallHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallHooks")
            .field(
                "before_remove",
                &self.before_remove.as_ref().map(|_| "<fn>"),
            )
            .field("before_remove_timeout", &self.before_remove_timeout)
            .finish()
    }
}

impl InstallHooks {
    /// Creates empty [`InstallHooks`] using [`DEFAULT_BEFORE_REMOVE_TIMEOUT`] (15 s).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the [`BeforeRemoveFn`] callback invoked once during a verified Windows uninstall,
    /// after running instances under `root` have closed and before anything is removed.
    pub fn with_before_remove(mut self, callback: BeforeRemoveFn) -> Self {
        self.before_remove = Some(callback);
        self
    }

    /// Overrides the timeout for [`Self::before_remove`] (defaults to
    /// [`DEFAULT_BEFORE_REMOVE_TIMEOUT`], 15 s).
    pub fn with_before_remove_timeout(mut self, timeout: Duration) -> Self {
        self.before_remove_timeout = timeout;
        self
    }
}

#[cfg(any(all(windows, feature = "win-install"), test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BeforeRemoveOutcome {
    Skipped,
    SkippedPreviousAttempt,
    Completed,
    Failed(String),
    Panicked(String),
    TimedOut,
    SpawnFailed(String),
}

#[cfg(any(all(windows, feature = "win-install"), test))]
enum MarkerClaim {
    Claimed,
    AlreadyAttempted,
    Unavailable,
}

#[cfg(any(all(windows, feature = "win-install"), test))]
fn claim_attempt_marker(marker_path: &Path) -> MarkerClaim {
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write as _};

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    match opts.open(marker_path) {
        Ok(mut file) => {
            file.write_all(b"before_remove attempted\n").ok();
            file.sync_data().ok();
            MarkerClaim::Claimed
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => MarkerClaim::AlreadyAttempted,
        Err(e) => {
            if fs::symlink_metadata(marker_path).is_ok() {
                MarkerClaim::AlreadyAttempted
            } else {
                eprintln!(
                    "uninstall before_remove marker write failed at {}: {e}; running callback anyway",
                    marker_path.display()
                );
                MarkerClaim::Unavailable
            }
        }
    }
}

#[cfg(any(all(windows, feature = "win-install"), test))]
fn format_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Runs `callback` on a dedicated worker thread with an attempt marker, unwind capture, and a hard
/// `timeout`.
///
/// Before invoking `callback`, atomically creates `marker_path` and flushes it to disk. If
/// `marker_path` already exists (for example after an aborted `panic = "abort"` attempt, a
/// timed-out callback that held files open inside `root`, or a retried `remove_dir`), logs and
/// returns [`BeforeRemoveOutcome::SkippedPreviousAttempt`] without re-running `callback` so the
/// uninstall proceeds cleanly.
///
/// Any returned `Err`, unwinding panic, thread spawn error, or timeout is logged to stderr and
/// reported via [`BeforeRemoveOutcome`] without stopping the uninstall. On completion (normal,
/// error, or caught panic), the worker thread is joined before returning so any handles opened by
/// the callback are closed before file removal begins. On timeout, the hung worker thread is
/// detached so uninstall proceeds immediately.
#[cfg(any(all(windows, feature = "win-install"), test))]
pub(crate) fn run_before_remove(
    callback: Option<&BeforeRemoveFn>,
    root: &Path,
    marker_path: &Path,
    purge: bool,
    quiet: bool,
    timeout: Duration,
) -> BeforeRemoveOutcome {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let Some(cb) = callback.cloned() else {
        return BeforeRemoveOutcome::Skipped;
    };

    if matches!(
        claim_attempt_marker(marker_path),
        MarkerClaim::AlreadyAttempted
    ) {
        eprintln!(
            "uninstall before_remove marker already present at {}; skipping callback after earlier attempt and continuing uninstall",
            marker_path.display()
        );
        return BeforeRemoveOutcome::SkippedPreviousAttempt;
    }

    let root_owned = root.to_path_buf();
    let (tx, rx) = mpsc::sync_channel::<BeforeRemoveOutcome>(1);
    let spawned = std::thread::Builder::new()
        .name("rune-uninstall-before-remove".to_owned())
        .spawn(move || {
            let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let ctx = UninstallContext {
                    root: &root_owned,
                    purge,
                    quiet,
                };
                cb(&ctx)
            })) {
                Ok(Ok(())) => BeforeRemoveOutcome::Completed,
                Ok(Err(msg)) => BeforeRemoveOutcome::Failed(msg),
                Err(payload) => {
                    BeforeRemoveOutcome::Panicked(format_panic_payload(payload.as_ref()))
                }
            };
            drop(cb);
            tx.send(outcome).ok();
        });

    let handle = match spawned {
        Ok(h) => h,
        Err(e) => {
            let msg = e.to_string();
            eprintln!("uninstall before_remove thread spawn failed: {msg}; continuing uninstall");
            return BeforeRemoveOutcome::SpawnFailed(msg);
        }
    };

    match rx.recv_timeout(timeout) {
        Ok(outcome) => {
            handle.join().ok();
            match &outcome {
                BeforeRemoveOutcome::Failed(msg) => {
                    eprintln!(
                        "uninstall before_remove callback failed: {msg}; continuing uninstall"
                    );
                }
                BeforeRemoveOutcome::Panicked(msg) => {
                    eprintln!(
                        "uninstall before_remove callback panicked: {msg}; continuing uninstall"
                    );
                }
                BeforeRemoveOutcome::Completed
                | BeforeRemoveOutcome::Skipped
                | BeforeRemoveOutcome::SkippedPreviousAttempt
                | BeforeRemoveOutcome::TimedOut
                | BeforeRemoveOutcome::SpawnFailed(_) => {}
            }
            outcome
        }
        Err(RecvTimeoutError::Timeout) => {
            eprintln!(
                "uninstall before_remove callback timed out after {} ms; continuing uninstall",
                timeout.as_millis()
            );
            BeforeRemoveOutcome::TimedOut
        }
        Err(RecvTimeoutError::Disconnected) => {
            handle.join().ok();
            let msg = "callback worker exited unexpectedly".to_owned();
            eprintln!("uninstall before_remove callback failed: {msg}; continuing uninstall");
            BeforeRemoveOutcome::Failed(msg)
        }
    }
}

#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
