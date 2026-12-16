//! Journaled `SwapMode::InPlace` child-entry swap for Windows install directories pinned by
//! external directory handles (Explorer, Defender, search indexer, shells).
//!
//! Preserves the flat `<root>\<exe>` layout without ever creating hardlinks into `root`
//! (hardlinks share the FCB so an executing image stays `SEC_IMAGE`-mapped):
//! - Step 0: fail-closed reparse-point scan over `root` and `staged`, prepare empty `old_dir`,
//!   and carry `root\install.json` into `staged\install.json` when absent.
//! - Step 1 (`evacuate_dir`): move `exe_name` FIRST, `companion_dll` second, then remaining
//!   entries into `old_dir`, recursing into pinned subdirectories (leaving empty shells in place).
//! - Step 2 (`populate_dir`): move (or stream-copy -> temp sibling -> `sync_data` ->
//!   `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`) staged entries into `root`, placing
//!   `companion_dll` second-to-last and `exe_name` STRICTLY LAST, then best-effort remove the
//!   drained `staged` directory.
//! - Step 3: LIFO rollback unwinds `populate` journal (restoring `staged` intact) and then
//!   unwinds `evacuate` journal (restoring `root` with `exe_name` strictly last).

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_win32::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ENVVAR_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_OPERATION_ABORTED,
    ERROR_SHARING_VIOLATION,
};
use rune_win32::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
};

use crate::handoff::windows::PublishFailure;

use super::{RESTORE_TRIES, check, is_transient_restore_err, retry_transient, wide};

/// `FaultSite::Custom` key injecting a failure or hard crash mid-`populate_dir` before placing the
/// final executable (`exe_name`).
pub const FAULT_WIN_INPLACE_MID_POPULATE: &str = "win_inplace_mid_populate";
/// Marker file written inside `old_dir` immediately after Phase 1 (`evacuate_dir`) completes and
/// removed before rollback begins mutating `old_dir`, allowing crash recovery to distinguish a
/// complete Phase-2 backup from a partial Phase-1 evacuation or interrupted rollback.
pub const EVACUATION_COMPLETE_MARKER: &str = ".rune-evacuation-complete";
/// Marker file written inside `staged` right before Phase 2 (`populate_dir`) moves the first entry
/// out of `staged`, and removed strictly after LIFO rollback restores every entry, allowing crash
/// recovery and ready-sweep to detect partially drained stages even when `<exe>` still exists.
pub const STAGE_DRAINING_MARKER: &str = ".rune-stage-draining";

static INPLACE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Structured Windows publish error preserving phase, failing path, and underlying `io::Error`.
#[derive(Debug)]
pub struct PublishError {
    pub phase: &'static str,
    pub path: PathBuf,
    pub io: io::Error,
}

impl PublishError {
    pub fn new(phase: &'static str, path: impl Into<PathBuf>, io: io::Error) -> Self {
        Self {
            phase,
            path: path.into(),
            io,
        }
    }
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} '{}' failed: {}",
            self.phase,
            self.path.display(),
            self.io
        )
    }
}

impl std::error::Error for PublishError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.io)
    }
}

/// Returns `true` for Win32 error codes indicating an external handle or filter pinned a directory
/// rename (`ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`,
/// `ERROR_ENVVAR_NOT_FOUND`, `ERROR_OPERATION_ABORTED`).
pub fn is_dir_hold_error(err: &io::Error) -> bool {
    let Some(code) = err.raw_os_error().and_then(|c| u32::try_from(c).ok()) else {
        return false;
    };
    matches!(
        code,
        ERROR_ACCESS_DENIED
            | ERROR_SHARING_VIOLATION
            | ERROR_LOCK_VIOLATION
            | ERROR_ENVVAR_NOT_FOUND
            | ERROR_OPERATION_ABORTED
    )
}

#[derive(Debug)]
enum EvacEntry {
    Moved { from: PathBuf, to: PathBuf },
    CreatedShell { dst: PathBuf },
}

#[derive(Debug)]
enum JournalEntry {
    MovedFile { src: PathBuf, dst: PathBuf },
    MovedDir { src: PathBuf, dst: PathBuf },
    CopiedFile { dst: PathBuf },
    CreatedDir { dst: PathBuf },
}

enum PopulateAbort {
    Rollback(PublishError),
    #[cfg(any(test, feature = "test-hooks"))]
    HardCrash(PublishError),
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn verify_no_reparse_tree(dir: &Path) -> Result<(), PublishError> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| PublishError::new("preflight", dir, e))?;
    if is_reparse(&meta) {
        return Err(PublishError::new(
            "preflight",
            dir,
            io::Error::other("not following an update reparse point"),
        ));
    }
    if !meta.is_dir() {
        return Err(PublishError::new(
            "preflight",
            dir,
            io::Error::other("expected a regular directory"),
        ));
    }
    let iter = fs::read_dir(dir).map_err(|e| PublishError::new("preflight", dir, e))?;
    for entry in iter {
        let entry = entry.map_err(|e| PublishError::new("preflight", dir, e))?;
        let path = entry.path();
        let em = fs::symlink_metadata(&path)
            .map_err(|e| PublishError::new("preflight", &path, e))?;
        if is_reparse(&em) {
            return Err(PublishError::new(
                "preflight",
                &path,
                io::Error::other("not following an update reparse point"),
            ));
        }
        if em.is_dir() {
            verify_no_reparse_tree(&path)?;
        }
    }
    Ok(())
}

fn collect_ordered_entries(
    dir: &Path,
    phase: &'static str,
    first: Option<&str>,
    second: Option<&str>,
    second_last: Option<&str>,
    last: Option<&str>,
    skip_evac_marker: bool,
) -> Result<Vec<(OsString, PathBuf, bool)>, PublishError> {
    let mut head1 = Vec::new();
    let mut head2 = Vec::new();
    let mut middle = Vec::new();
    let mut tail2 = Vec::new();
    let mut tail1 = Vec::new();

    let iter = fs::read_dir(dir).map_err(|e| PublishError::new(phase, dir, e))?;
    for entry in iter {
        let entry = entry.map_err(|e| PublishError::new(phase, dir, e))?;
        let name = entry.file_name();
        if skip_evac_marker {
            let ns = name.to_string_lossy();
            if ns.eq_ignore_ascii_case(EVACUATION_COMPLETE_MARKER)
                || ns.eq_ignore_ascii_case(STAGE_DRAINING_MARKER)
            {
                continue;
            }
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| PublishError::new(phase, &path, e))?;
        if is_reparse(&meta) {
            return Err(PublishError::new(
                phase,
                &path,
                io::Error::other("not following an update reparse point"),
            ));
        }
        let bucket = {
            let name_str = name.to_string_lossy();
            if first.is_some_and(|n| name_str.eq_ignore_ascii_case(n)) {
                0u8
            } else if second.is_some_and(|n| name_str.eq_ignore_ascii_case(n)) {
                1u8
            } else if last.is_some_and(|n| name_str.eq_ignore_ascii_case(n)) {
                4u8
            } else if second_last.is_some_and(|n| name_str.eq_ignore_ascii_case(n)) {
                3u8
            } else {
                2u8
            }
        };
        let item = (name, path, meta.is_dir());
        match bucket {
            0 => head1.push(item),
            1 => head2.push(item),
            3 => tail2.push(item),
            4 => tail1.push(item),
            _ => middle.push(item),
        }
    }
    middle.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(
        head1.len() + head2.len() + middle.len() + tail2.len() + tail1.len(),
    );
    out.extend(head1);
    out.extend(head2);
    out.extend(middle);
    out.extend(tail2);
    out.extend(tail1);
    Ok(out)
}

fn evacuate_dir(
    src_dir: &Path,
    dst_dir: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    evac: &mut Vec<EvacEntry>,
) -> Result<(), PublishError> {
    let entries = collect_ordered_entries(
        src_dir,
        "evacuate",
        exe_name,
        companion_dll,
        None,
        None,
        false,
    )?;
    for (name, src_path, is_dir) in entries {
        let dst_path = dst_dir.join(&name);
        match fs::rename(&src_path, &dst_path) {
            Ok(()) => evac.push(EvacEntry::Moved {
                from: src_path,
                to: dst_path,
            }),
            Err(e) if is_dir && is_dir_hold_error(&e) => {
                fs::create_dir(&dst_path)
                    .map_err(|ce| PublishError::new("evacuate", &dst_path, ce))?;
                evac.push(EvacEntry::CreatedShell {
                    dst: dst_path.clone(),
                });
                evacuate_dir(&src_path, &dst_path, None, None, evac)?;
            }
            Err(e) => return Err(PublishError::new("evacuate", &src_path, e)),
        }
    }
    Ok(())
}

#[allow(unsafe_code)]
fn move_file_replace(src: &Path, dst: &Path) -> io::Result<()> {
    let src_w = wide(src);
    let dst_w = wide(dst);
    // SAFETY: NUL-terminated UTF-16 paths; replaces destination atomically on the same volume.
    check(unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) })
}

fn stream_copy_replace(src: &Path, dst: &Path) -> io::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::other("destination has no parent directory"))?;
    let leaf = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let seq = INPLACE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{leaf}.inplace-tmp-{}-{seq}",
        std::process::id()
    ));

    let write_res = (|| -> io::Result<()> {
        let mut reader = File::open(src)?;
        let mut writer = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        io::copy(&mut reader, &mut writer)?;
        writer.sync_data()
    })();
    if let Err(e) = write_res {
        fs::remove_file(&tmp).ok();
        return Err(e);
    }
    if let Err(e) = move_file_replace(&tmp, dst) {
        fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(())
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_mid_populate_fault(dst: &Path) -> Option<PopulateAbort> {
    let site = crate::fault::FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned());
    let act = crate::fault::check_site(&site)?;
    match act {
        crate::fault::FaultAction::Crash(code) => Some(PopulateAbort::HardCrash(PublishError::new(
            "populate",
            dst,
            io::Error::other(format!("injected crash ({code}) during in-place populate")),
        ))),
        crate::fault::FaultAction::Fail(msg) => Some(PopulateAbort::Rollback(PublishError::new(
            "populate",
            dst,
            io::Error::other(msg),
        ))),
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_mid_populate_fault(_dst: &Path) -> Option<PopulateAbort> {
    None
}

fn populate_dir(
    src_dir: &Path,
    dst_dir: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    is_root_level: bool,
    journal: &mut Vec<JournalEntry>,
) -> Result<(), PopulateAbort> {
    let entries = collect_ordered_entries(
        src_dir,
        "populate",
        None,
        None,
        companion_dll,
        exe_name,
        is_root_level,
    )
    .map_err(PopulateAbort::Rollback)?;
    let total = entries.len();
    for (idx, (name, src_path, is_dir)) in entries.into_iter().enumerate() {
        let dst_path = dst_dir.join(&name);
        let is_final_commit = is_root_level
            && (exe_name.is_some_and(|e| name.to_string_lossy().eq_ignore_ascii_case(e))
                || (exe_name.is_none() && idx + 1 == total));
        if is_final_commit
            && let Some(abort) = check_mid_populate_fault(&dst_path)
        {
            return Err(abort);
        }
        if is_dir {
            match fs::symlink_metadata(&dst_path) {
                Ok(meta) => {
                    if is_reparse(&meta) || !meta.is_dir() {
                        return Err(PopulateAbort::Rollback(PublishError::new(
                            "populate",
                            &dst_path,
                            io::Error::other("destination is not a regular directory"),
                        )));
                    }
                    populate_dir(&src_path, &dst_path, None, None, false, journal)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    match fs::rename(&src_path, &dst_path) {
                        Ok(()) => journal.push(JournalEntry::MovedDir {
                            src: src_path,
                            dst: dst_path,
                        }),
                        Err(_) => {
                            fs::create_dir(&dst_path).map_err(|ce| {
                                PopulateAbort::Rollback(PublishError::new("populate", &dst_path, ce))
                            })?;
                            journal.push(JournalEntry::CreatedDir {
                                dst: dst_path.clone(),
                            });
                            populate_dir(&src_path, &dst_path, None, None, false, journal)?;
                        }
                    }
                }
                Err(e) => {
                    return Err(PopulateAbort::Rollback(PublishError::new(
                        "populate", &dst_path, e,
                    )));
                }
            }
        } else {
            // NEVER hardlink `staged\<exe>` into `root\<exe>` (hardlinks share the FCB and keep
            // mapped executables `SEC_IMAGE`-locked). Prefer metadata rename, falling back to
            // stream-copy -> temp sibling -> `sync_data` -> `MoveFileExW(REPLACE_EXISTING)`.
            match fs::rename(&src_path, &dst_path) {
                Ok(()) => journal.push(JournalEntry::MovedFile {
                    src: src_path,
                    dst: dst_path,
                }),
                Err(rename_err) => {
                    if rename_err.kind() == io::ErrorKind::NotFound {
                        return Err(PopulateAbort::Rollback(PublishError::new(
                            "populate", &src_path, rename_err,
                        )));
                    }
                    stream_copy_replace(&src_path, &dst_path).map_err(|copy_err| {
                        PopulateAbort::Rollback(PublishError::new("populate", &dst_path, copy_err))
                    })?;
                    journal.push(JournalEntry::CopiedFile { dst: dst_path });
                }
            }
        }
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn unwind_populate(journal: Vec<JournalEntry>) -> Result<(), String> {
    let mut first_err: Option<String> = None;
    for entry in journal.into_iter().rev() {
        let res = match entry {
            JournalEntry::MovedFile { src, dst } | JournalEntry::MovedDir { src, dst } => {
                if let Some(parent) = src.parent() {
                    fs::create_dir_all(parent).ok();
                }
                retry_transient(
                    RESTORE_TRIES,
                    is_transient_restore_err,
                    || fs::rename(&dst, &src),
                    std::thread::sleep,
                )
            }
            JournalEntry::CopiedFile { dst } => retry_transient(
                RESTORE_TRIES,
                is_transient_restore_err,
                || remove_file_if_exists(&dst),
                std::thread::sleep,
            ),
            JournalEntry::CreatedDir { dst } => match fs::remove_dir(&dst) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            },
        };
        if let Err(e) = res
            && first_err.is_none()
        {
            first_err = Some(e.to_string());
        }
    }
    match first_err {
        None => Ok(()),
        Some(msg) => Err(msg),
    }
}

fn is_root_exe_entry(path: &Path, root: &Path, exe_name: Option<&str>) -> bool {
    let Some(exe) = exe_name else {
        return false;
    };
    path.parent() == Some(root)
        && path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(exe))
}

fn restore_evac_entry(to: &Path, from: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(crate::fault::FaultAction::Fail(msg)) =
        crate::fault::check_site(&crate::fault::FaultSite::RollbackFail)
    {
        return Err(io::Error::other(msg));
    }
    retry_transient(
        RESTORE_TRIES,
        is_transient_restore_err,
        || fs::rename(to, from),
        std::thread::sleep,
    )
}

fn unwind_evac(
    evac: Vec<EvacEntry>,
    root: &Path,
    old_dir: &Path,
    exe_name: Option<&str>,
    prior_rb_err: bool,
) -> Result<(), String> {
    let mut first_err: Option<String> = None;
    // Because `evacuate_dir` moved `exe_name` FIRST and `companion_dll` second, LIFO reverse order
    // restores all regular entries first, `companion_dll` second-to-last, and `exe_name` LAST.
    // If ANY earlier rollback step failed (either `unwind_populate` or an earlier evacuated
    // sibling), abort before restoring `exe_name` so `root\<exe_name>` stays absent and subsequent
    // startup repair sees `!root_intact` instead of treating a half-restored root as healthy.
    for entry in evac.into_iter().rev() {
        let res = match entry {
            EvacEntry::Moved { from, to } => {
                if (prior_rb_err || first_err.is_some()) && is_root_exe_entry(&from, root, exe_name)
                {
                    break;
                }
                restore_evac_entry(&to, &from)
            }
            EvacEntry::CreatedShell { dst } => match fs::remove_dir(&dst) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            },
        };
        if let Err(e) = res
            && first_err.is_none()
        {
            first_err = Some(e.to_string());
        }
    }
    if !prior_rb_err && first_err.is_none() {
        fs::remove_dir(old_dir).ok();
    }
    match first_err {
        None => Ok(()),
        Some(msg) => Err(msg),
    }
}

/// Merges remaining `staged` entries into an existing partial `root` directory without discarding
/// files already moved into `root`, placing `companion_dll` second-to-last and `exe_name` last.
///
/// Used by interrupted-swap recovery strictly when no intact `.old-*` backup is available.
pub fn merge_into_dir(
    staged: &Path,
    root: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
) -> Result<(), PublishError> {
    verify_no_reparse_tree(root)?;
    verify_no_reparse_tree(staged)?;
    let mut journal = Vec::new();
    match populate_dir(staged, root, exe_name, companion_dll, true, &mut journal) {
        Ok(()) => {
            fs::remove_dir_all(staged).ok();
            Ok(())
        }
        #[cfg(any(test, feature = "test-hooks"))]
        Err(PopulateAbort::HardCrash(err)) => Err(err),
        Err(PopulateAbort::Rollback(err)) => {
            let _ = unwind_populate(journal);
            Err(err)
        }
    }
}

fn prepare_empty_old_dir(old_dir: &Path) -> Result<(), PublishError> {
    match fs::symlink_metadata(old_dir) {
        Ok(meta) => {
            if is_reparse(&meta) || !meta.is_dir() {
                return Err(PublishError::new(
                    "preflight",
                    old_dir,
                    io::Error::other("backup path exists and is not an empty directory"),
                ));
            }
            fs::remove_dir(old_dir).map_err(|e| PublishError::new("preflight", old_dir, e))?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(PublishError::new("preflight", old_dir, e)),
    }
    fs::create_dir(old_dir).map_err(|e| PublishError::new("preflight", old_dir, e))
}

fn carry_install_receipt(root: &Path, staged: &Path) -> Result<bool, PublishError> {
    let src = root.join("install.json");
    let dst = staged.join("install.json");
    let Ok(src_meta) = fs::symlink_metadata(&src) else {
        return Ok(false);
    };
    if is_reparse(&src_meta) || !src_meta.is_file() {
        return Ok(false);
    }
    match fs::symlink_metadata(&dst) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::copy(&src, &dst).map_err(|ce| PublishError::new("preflight", &dst, ce))?;
            Ok(true)
        }
        Err(e) => Err(PublishError::new("preflight", &dst, e)),
    }
}

/// Journaled child-entry swap preserving flat `<root>\<exe>` layout when `root` (and/or nested
/// subdirectories such as `root\i18n`) is pinned by an external Win32 directory handle.
pub fn publish_inplace(
    root: &Path,
    staged: &Path,
    old_dir: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
) -> Result<(), (PublishError, PublishFailure)> {
    // Step 0: fail-closed reparse verification, empty `old_dir`, and `install.json` carry.
    verify_no_reparse_tree(root).map_err(|e| (e, PublishFailure::Unchanged))?;
    verify_no_reparse_tree(staged).map_err(|e| (e, PublishFailure::Unchanged))?;
    prepare_empty_old_dir(old_dir).map_err(|e| (e, PublishFailure::Unchanged))?;
    let copied_receipt = match carry_install_receipt(root, staged) {
        Ok(copied) => copied,
        Err(e) => {
            fs::remove_dir(old_dir).ok();
            return Err((e, PublishFailure::Unchanged));
        }
    };

    // Step 1: evacuate `root` into `old_dir` (`exe_name` first).
    let mut evac = Vec::new();
    if let Err(err) = evacuate_dir(root, old_dir, exe_name, companion_dll, &mut evac) {
        let nothing_moved = evac.is_empty();
        if copied_receipt {
            fs::remove_file(staged.join("install.json")).ok();
        }
        return match unwind_evac(evac, root, old_dir, exe_name, false) {
            Ok(()) => {
                let status = if nothing_moved {
                    PublishFailure::Unchanged
                } else {
                    PublishFailure::Restored
                };
                Err((err, status))
            }
            Err(rb) => Err((
                append_rollback_detail(err, &rb, old_dir),
                PublishFailure::Unrestored,
            )),
        };
    }

    // Mark Phase 1 (`evacuate_dir`) complete inside `old_dir` BEFORE Phase 2 (`populate_dir`)
    // begins, so crash recovery knows `old_dir` holds a 100% complete backup of the prior bundle.
    let evac_marker = old_dir.join(EVACUATION_COMPLETE_MARKER);
    if let Err(e) = File::create(&evac_marker) {
        let err = PublishError::new("evacuate", &evac_marker, e);
        if copied_receipt {
            fs::remove_file(staged.join("install.json")).ok();
        }
        return match unwind_evac(evac, root, old_dir, exe_name, false) {
            Ok(()) => Err((err, PublishFailure::Restored)),
            Err(rb) => Err((
                append_rollback_detail(err, &rb, old_dir),
                PublishFailure::Unrestored,
            )),
        };
    }

    // Strictly remove any `EVACUATION_COMPLETE_MARKER` inside `staged` (Phase-2 restore from
    // `.old-*`) AFTER Step 1 cleaned `root` and BEFORE Step 2 moves the first file out of `staged`.
    // On a double crash mid-restore, the missing marker guarantees non-destructive merge recovery.
    let staged_marker = staged.join(EVACUATION_COMPLETE_MARKER);
    if let Err(e) = remove_marker_strict(&staged_marker) {
        return Err(abort_after_evac_marker(
            PublishError::new("populate", &staged_marker, e),
            evac,
            root,
            old_dir,
            staged,
            copied_receipt,
            &evac_marker,
            exe_name,
        ));
    }

    // Mark `staged` as draining right BEFORE Phase 2 moves the first entry out of `staged`.
    let stage_draining = staged.join(STAGE_DRAINING_MARKER);
    if let Err(e) = File::create(&stage_draining) {
        return Err(abort_after_evac_marker(
            PublishError::new("populate", &stage_draining, e),
            evac,
            root,
            old_dir,
            staged,
            copied_receipt,
            &evac_marker,
            exe_name,
        ));
    }

    // Step 2: populate `root` from `staged` (`companion_dll` second-to-last, `exe_name` LAST).
    let mut journal = Vec::new();
    match populate_dir(staged, root, exe_name, companion_dll, true, &mut journal) {
        Ok(()) => {
            // Best-effort cleanup of the now-drained `staged` directory tree.
            fs::remove_dir_all(staged).ok();
            Ok(())
        }
        #[cfg(any(test, feature = "test-hooks"))]
        Err(PopulateAbort::HardCrash(err)) => Err((err, PublishFailure::Unrestored)),
        Err(PopulateAbort::Rollback(err)) => {
            let mut pop_rb = unwind_populate(journal);
            if pop_rb.is_ok() {
                if copied_receipt {
                    fs::remove_file(staged.join("install.json")).ok();
                }
                if let Err(e) = remove_marker_strict(&stage_draining) {
                    pop_rb = Err(e.to_string());
                }
            }
            // Strictly clear `evac_marker` before mutating `old_dir`: if removal fails, abort
            // WITHOUT draining `old_dir` so `.old-*` is never mutated while the marker persists.
            if let Err(me) = remove_marker_strict(&evac_marker) {
                let detail = match pop_rb {
                    Ok(()) => format!("clearing evacuation marker failed: {me}"),
                    Err(pr) => format!("{pr}; clearing evacuation marker failed: {me}"),
                };
                return Err((
                    append_rollback_detail(err, &detail, old_dir),
                    PublishFailure::Unrestored,
                ));
            }
            let evac_rb = unwind_evac(evac, root, old_dir, exe_name, pop_rb.is_err());
            match (pop_rb, evac_rb) {
                (Ok(()), Ok(())) => Err((err, PublishFailure::Restored)),
                (Err(a), Err(b)) => Err((
                    append_rollback_detail(err, &format!("{a}; {b}"), old_dir),
                    PublishFailure::Unrestored,
                )),
                (Err(rb), Ok(())) | (Ok(()), Err(rb)) => Err((
                    append_rollback_detail(err, &rb, old_dir),
                    PublishFailure::Unrestored,
                )),
            }
        }
    }
}

fn remove_marker_strict(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn abort_after_evac_marker(
    err: PublishError,
    evac: Vec<EvacEntry>,
    root: &Path,
    old_dir: &Path,
    staged: &Path,
    copied_receipt: bool,
    evac_marker: &Path,
    exe_name: Option<&str>,
) -> (PublishError, PublishFailure) {
    if copied_receipt {
        fs::remove_file(staged.join("install.json")).ok();
    }
    if let Err(me) = remove_marker_strict(evac_marker) {
        return (
            append_rollback_detail(err, &format!("clearing evacuation marker failed: {me}"), old_dir),
            PublishFailure::Unrestored,
        );
    }
    match unwind_evac(evac, root, old_dir, exe_name, false) {
        Ok(()) => (err, PublishFailure::Restored),
        Err(rb) => (
            append_rollback_detail(err, &rb, old_dir),
            PublishFailure::Unrestored,
        ),
    }
}

fn append_rollback_detail(err: PublishError, rb: &str, old_dir: &Path) -> PublishError {
    let msg = format!(
        "{}; rollback also failed ({rb}); previous bundle remains at {}",
        err.io,
        old_dir.display()
    );
    PublishError::new(err.phase, err.path, io::Error::new(err.io.kind(), msg))
}