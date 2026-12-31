//! Non-destructive reading and explicit acknowledgement of queued crash reports.

use std::io;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use super::{CrashReport, resolve_dir};
#[cfg(not(target_arch = "wasm32"))]
use super::{MAX_CRASH_REPORTS, REPORT_EXT, REPORT_PREFIX, format, list_report_files};

#[cfg(not(target_arch = "wasm32"))]
const MAX_REPORT_ID_LEN: usize = 128;

/// A queued [`CrashReport`] that stays on disk until explicitly acknowledged.
///
/// Returned by [`peek_crash_reports`] and [`peek_crash_reports_in`]. Dropping a
/// `PendingCrashReport` without calling [`Self::acknowledge`] (or [`acknowledge_crash_report`] /
/// [`acknowledge_crash_report_in`]) leaves the backing file in place so a later launch can retry
/// it.
///
/// Unlike [`take_crash_reports`](super::take_crash_reports) and
/// [`App::on_crash`](crate::App::on_crash), peeking does not remove a valid report before your
/// code handles it. Call [`Self::acknowledge`] once you have durably saved or processed the
/// report, and avoid work that can deterministically crash on the same report without
/// acknowledging or quarantining it first.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCrashReport {
    /// The parsed crash report.
    pub report: CrashReport,
    #[cfg(not(target_arch = "wasm32"))]
    dir: PathBuf,
    id: String,
}

impl PendingCrashReport {
    /// Opaque identifier for this queued report within its crash directory.
    ///
    /// Pass this to [`acknowledge_crash_report`] or [`acknowledge_crash_report_in`] to remove the
    /// backing file after moving [`Self::report`] out or dropping this handle.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Removes this report's backing file from its crash directory.
    ///
    /// Returns `Ok(true)` if the file was removed, or `Ok(false)` if it was already removed (or
    /// on `wasm32`). Returns `Err` if removing an existing report file fails, leaving callers
    /// able to retry.
    pub fn acknowledge(&self) -> io::Result<bool> {
        #[cfg(target_arch = "wasm32")]
        {
            Ok(false)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            acknowledge_crash_report_inner(&self.dir, &self.id)
        }
    }
}

/// Reads up to [`MAX_CRASH_REPORTS`](super::MAX_CRASH_REPORTS) pending crash reports (oldest
/// first) from the default directory for [`crate::set_app_id`] (`AppDirs::state()/crashes`,
/// honoring `RUNE_DIRS_ROOT`) without deleting valid reports.
///
/// Acknowledge each report with [`PendingCrashReport::acknowledge`] or
/// [`acknowledge_crash_report`] after saving it so any report left unacknowledged after a failed
/// write or early exit is returned again on the next launch. Malformed or oversized regular
/// `.report` files are discarded without panicking so they cannot occupy queue slots forever.
/// Returns an empty `Vec` if no app ID has been set, no reports are queued, or on `wasm32`.
#[must_use]
pub fn peek_crash_reports() -> Vec<PendingCrashReport> {
    let Some(dir) = resolve_dir(None, crate::app::app_id()) else {
        return Vec::new();
    };
    peek_crash_reports_in(dir)
}

/// Reads up to [`MAX_CRASH_REPORTS`](super::MAX_CRASH_REPORTS) pending crash reports (oldest
/// first) from `dir` without deleting valid reports.
///
/// Acknowledge each report with [`PendingCrashReport::acknowledge`] or
/// [`acknowledge_crash_report_in`] after saving it so remaining reports stay queued if a write
/// fails or the process exits mid-import. Malformed or oversized regular `.report` files are
/// discarded without panicking; files that cannot be read due to an I/O error, symlinks, and
/// non-regular entries are skipped without being deleted. Returns an empty `Vec` on `wasm32` or
/// when `dir` does not exist.
///
/// ```no_run
/// # fn save_copy(_r: &rune::CrashReport) -> std::io::Result<()> { Ok(()) }
/// # fn import(crash_dir: &std::path::Path) -> std::io::Result<()> {
/// for pending in rune::peek_crash_reports_in(crash_dir) {
///     save_copy(&pending.report)?;
///     pending.acknowledge()?;
/// }
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn peek_crash_reports_in(dir: impl AsRef<Path>) -> Vec<PendingCrashReport> {
    peek_crash_reports_inner(dir.as_ref())
}

/// Removes a previously peeked crash report identified by `id` from the default directory for
/// [`crate::set_app_id`] (`AppDirs::state()/crashes`, honoring `RUNE_DIRS_ROOT`).
///
/// Returns `Ok(true)` if the report file was removed, or `Ok(false)` if no app ID has been set,
/// `id` is not a valid queued report identifier, the file was already removed, or on `wasm32`.
/// Returns `Err` if removing an existing report file fails.
pub fn acknowledge_crash_report(id: &str) -> io::Result<bool> {
    let Some(dir) = resolve_dir(None, crate::app::app_id()) else {
        return Ok(false);
    };
    acknowledge_crash_report_in(dir, id)
}

/// Removes a previously peeked crash report identified by `id` from `dir`.
///
/// `id` must match a single queued report identifier returned by [`PendingCrashReport::id`];
/// path separators, traversal segments, non-report filenames, symlinks, and non-regular entries
/// are rejected without modifying the filesystem and return `Ok(false)`. Returns `Ok(true)` if
/// the report file was removed, `Ok(false)` if it was already removed (or on `wasm32`), and
/// `Err` if removing an existing report file fails.
pub fn acknowledge_crash_report_in(dir: impl AsRef<Path>, id: &str) -> io::Result<bool> {
    acknowledge_crash_report_inner(dir.as_ref(), id)
}

#[cfg(target_arch = "wasm32")]
fn peek_crash_reports_inner(_dir: &Path) -> Vec<PendingCrashReport> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn peek_crash_reports_inner(dir: &Path) -> Vec<PendingCrashReport> {
    let entries = list_report_files(dir);
    let mut reports = Vec::new();
    for path in entries {
        if reports.len() >= MAX_CRASH_REPORTS {
            break;
        }
        let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_valid_report_id(id) {
            continue;
        }
        match read_regular_report(&path) {
            ReadOutcome::Bytes(bytes) => {
                if let Some(report) = format::parse_report(&bytes) {
                    reports.push(PendingCrashReport {
                        report,
                        dir: dir.to_path_buf(),
                        id: id.to_owned(),
                    });
                } else {
                    drop(std::fs::remove_file(&path));
                }
            }
            ReadOutcome::Oversized => {
                drop(std::fs::remove_file(&path));
            }
            ReadOutcome::Skip => {}
        }
    }
    reports
}

#[cfg(target_arch = "wasm32")]
fn acknowledge_crash_report_inner(_dir: &Path, _id: &str) -> io::Result<bool> {
    Ok(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn acknowledge_crash_report_inner(dir: &Path, id: &str) -> io::Result<bool> {
    if !is_valid_report_id(id) {
        return Ok(false);
    }
    let path = dir.join(id);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if !is_regular_non_reparse(&meta) {
        return Ok(false);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum ReadOutcome {
    Bytes(Vec<u8>),
    Oversized,
    Skip,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_regular_report(path: &Path) -> ReadOutcome {
    use std::io::Read as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let Ok(file) = opts.open(path) else {
        return ReadOutcome::Skip;
    };
    let Ok(meta) = file.metadata() else {
        return ReadOutcome::Skip;
    };
    if !is_regular_non_reparse(&meta) {
        return ReadOutcome::Skip;
    }
    if meta.len() > format::MAX_REPORT_FILE_BYTES {
        return ReadOutcome::Oversized;
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    if file
        .take(format::MAX_REPORT_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
    {
        return ReadOutcome::Skip;
    }
    if buf.len() as u64 > format::MAX_REPORT_FILE_BYTES {
        return ReadOutcome::Oversized;
    }
    ReadOutcome::Bytes(buf)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_regular_non_reparse(meta: &std::fs::Metadata) -> bool {
    if !meta.file_type().is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_valid_report_id(id: &str) -> bool {
    if id.len() > MAX_REPORT_ID_LEN {
        return false;
    }
    let Some(rest) = id.strip_prefix(REPORT_PREFIX) else {
        return false;
    };
    let Some(stem) = rest
        .strip_suffix(REPORT_EXT)
        .and_then(|s| s.strip_suffix('.'))
    else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
