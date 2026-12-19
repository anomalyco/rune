//! Non-transacted `Mode::Plain` and `Mode::InPlace` directory swap, crash recovery
//! (`repair_interrupted`), and unified `publish` / `publish_ext` / `retire` dispatch (KTM TxF
//! with plain and in-place fallbacks).

#![forbid(unsafe_code)]

use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::crypto::{DigestProvider, ShaDigestProvider};
use crate::handoff::windows::{PublishFailure, RepairAction, repair_plan};
use crate::store::UpdateStore;
pub use crate::tx::windows::{
    EVACUATION_COMPLETE_MARKER, FAULT_SWAP_THREE_STEP_PLACE_NEW, FAULT_WIN_INPLACE_MID_POPULATE,
    PublishError, STAGE_DRAINING_MARKER, is_dir_hold_error, merge_into_dir, os_has_txf_driver,
    publish_inplace, publish_plain_with_status as publish_plain, retire_dir_retrying, unlink_node,
};

use super::txf::{self, Mode, TransactedError, TransactedPhase};
use super::{SEQ, beside, bundle, receipt};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Publishes `stage` into `root` (moving `root` aside to `previous`), preferring KTM TxF when
/// available on this OS and falling back to [`publish_plain`] on explicit `tx_not_supported`
/// errors.
pub fn publish(
    root: &Path,
    stage: &Path,
    previous: &Path,
) -> Result<Mode, (io::Error, PublishFailure)> {
    if !os_has_txf_driver() {
        return publish_plain(root, stage, previous).map(|()| Mode::Plain);
    }
    match txf::publish_transacted(root, stage, previous) {
        Ok(mode) => Ok(mode),
        Err(TransactedError::Unsupported(_)) => {
            publish_plain(root, stage, previous).map(|()| Mode::Plain)
        }
        Err(TransactedError::Failed { err, .. }) => Err((err, PublishFailure::Unchanged)),
    }
}

/// Extended publish dispatch supporting per-operation KTM TxF latching (`try_txf`) and optional
/// `Mode::InPlace` fallback (`allow_inplace`) when `MoveOldAside` is blocked with a directory-hold
/// error while `root` remains intact (`PublishFailure::Unchanged`).
///
/// Never falls back to `Mode::InPlace` on KTM `Begin`, `PlaceNew`, or `Commit` failures, or after
/// `root` has already moved aside during plain swap.
pub fn publish_ext(
    root: &Path,
    stage: &Path,
    previous: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    try_txf: &mut bool,
    allow_inplace: bool,
) -> Result<Mode, (PublishError, PublishFailure)> {
    if *try_txf {
        match txf::publish_transacted(root, stage, previous) {
            Ok(mode) => return Ok(mode),
            Err(TransactedError::Unsupported(_)) => {
                *try_txf = false;
            }
            Err(TransactedError::Failed { phase, err }) => {
                if allow_inplace
                    && phase == TransactedPhase::MoveOldAside
                    && root.exists()
                    && is_dir_hold_error(&err)
                {
                    return publish_inplace(root, stage, previous, exe_name, companion_dll)
                        .map(|()| Mode::InPlace);
                }
                let diag_phase = match phase {
                    TransactedPhase::Begin | TransactedPhase::MoveOldAside => "move",
                    TransactedPhase::PlaceNew => "place",
                    TransactedPhase::Commit => "commit",
                };
                return Err((
                    PublishError::new(diag_phase, root, err),
                    PublishFailure::Unchanged,
                ));
            }
        }
    }

    match publish_plain(root, stage, previous) {
        Ok(()) => Ok(Mode::Plain),
        Err((e, status)) => {
            if allow_inplace
                && status == PublishFailure::Unchanged
                && root.exists()
                && is_dir_hold_error(&e)
            {
                return publish_inplace(root, stage, previous, exe_name, companion_dll)
                    .map(|()| Mode::InPlace);
            }
            let phase = if status == PublishFailure::Unchanged {
                "move"
            } else {
                "place"
            };
            Err((PublishError::new(phase, root, e), status))
        }
    }
}

/// Retires `old` via KTM TxF (when available) with plain handle-bound fallback.
pub fn retire(old: &Path, guard_exe: Option<&str>) -> io::Result<Mode> {
    if !os_has_txf_driver() {
        return unlink_node(None, old, guard_exe).map(|()| Mode::Plain);
    }
    match txf::retire_transacted(old, guard_exe) {
        Ok(mode) => Ok(mode),
        Err(TransactedError::Unsupported(_)) => {
            unlink_node(None, old, guard_exe).map(|()| Mode::Plain)
        }
        Err(TransactedError::Failed { err, .. }) => Err(err),
    }
}

/// Retires `old`, treating `NotFound` as success and briefly retrying transient sharing holds.
pub fn retire_retrying(old: &Path, guard_exe: Option<&str>) -> io::Result<Mode> {
    retire_dir_retrying(old, guard_exe)
}

fn stage_has_draining_marker(dir: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(dir.join(STAGE_DRAINING_MARKER)),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    )
}

fn retire_interrupted_stage(
    root: &Path,
    restored_old: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
    digest: &dyn DigestProvider,
) {
    let store_rel = store.and_then(receipt::staged);
    let (dir, is_broken) = if let Some(ref st) = store_rel {
        let path = st.staged_path(root);
        let intact = !stage_has_draining_marker(&path)
            && path.join(exe_name).is_file()
            && bundle::matches_id_for_version_with(
                &path,
                exe_name,
                companion_dll,
                &st.bundle,
                &st.version,
                digest,
            );
        (path, !intact)
    } else {
        #[cfg(feature = "win-install")]
        {
            let Some(path) = crate::win_install::read_stage_receipt(root)
                .and_then(|disk| root.parent().map(|p| p.join(disk.dir)))
            else {
                return;
            };
            let needs_dll = companion_dll.is_some_and(|d| root.join(d).is_file());
            let dll_ok = !needs_dll || companion_dll.is_none_or(|d| path.join(d).is_file());
            let intact = !stage_has_draining_marker(&path) && path.join(exe_name).is_file() && dll_ok;
            (path, !intact)
        }
        #[cfg(not(feature = "win-install"))]
        {
            return;
        }
    };
    if !is_broken || dir == restored_old || dir == root {
        return;
    }
    if let Some(stage_name) = dir.file_name().and_then(|n| n.to_str()) {
        if let Some(store) = store {
            receipt::clear_stage_if_dir(root, store, stage_name);
        } else {
            #[cfg(feature = "win-install")]
            crate::win_install::clear_stage_receipt(root, Some(stage_name));
        }
    }
    retire_retrying(&dir, Some(exe_name)).ok();
}

fn place_bundle_into_root(
    src: &Path,
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> bool {
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::rename(src, root).is_ok(),
        Ok(meta)
            if meta.is_dir()
                && !meta.file_type().is_symlink()
                && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 =>
        {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let scrap = beside(root, &format!("repair-{}-{seq}", std::process::id()));
            match publish_inplace(root, src, &scrap, Some(exe_name), companion_dll) {
                Ok(()) => {
                    retire_retrying(&scrap, None).ok();
                    root.join(exe_name).is_file()
                }
                Err(_) => {
                    std::fs::remove_dir(&scrap).ok();
                    false
                }
            }
        }
        _ => false,
    }
}

/// Recovers an interrupted `Mode::Plain` or `Mode::InPlace` swap (where a helper crashed between
/// `MoveOldAside` and `PlaceNew`, or mid-`populate_dir` before placing `exe_name`, leaving
/// `root\<exe_name>` absent while a dead `.{name}.old-<pid>` sibling or verified stage remains).
///
/// Uses [`repair_plan`] to decide whether to promote a verified staged bundle or restore `.old-*`.
/// Must run before any `.old-*` cleanup can execute.
pub fn repair_interrupted(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
) -> bool {
    repair_interrupted_with(root, exe_name, companion_dll, store, &ShaDigestProvider)
}

pub(super) fn repair_interrupted_with(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
    digest: &dyn DigestProvider,
) -> bool {
    let root_intact = root.join(exe_name).is_file();
    if root_intact {
        return false;
    }
    let Some(parent) = root.parent() else {
        return false;
    };
    let name = dir_name(root);
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    let old_prefix = format!(".{name}.old-");
    let mut dead_old: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if let Some(pid) =
            strip_prefix_ci(&entry_name, &old_prefix).and_then(|p| p.parse::<u32>().ok())
            && bundle::process_gone(pid)
        {
            let path = entry.path();
            if path.join(exe_name).is_file() {
                dead_old = Some(path);
                break;
            }
        }
    }

    let verified_stage = store.and_then(receipt::staged).and_then(|st| {
        let staged_dir = st.staged_path(root);
        if stage_has_draining_marker(&staged_dir) {
            return None;
        }
        bundle::matches_id_for_version_with(
            &staged_dir,
            exe_name,
            companion_dll,
            &st.bundle,
            &st.version,
            digest,
        )
        .then_some((staged_dir, st.version))
    });

    // When `root` still exists as a directory without `exe_name`, an `InPlace` swap was
    // interrupted mid-flight:
    // - If `dead_old` contains `EVACUATION_COMPLETE_MARKER` (Phase 2 crash), `dead_old` is a 100%
    //   complete backup of v1 while `root` holds only partial v2 leftovers -> clean partial v2
    //   entries and restore `dead_old` (`exe_name` last), then clear/retire any broken stage.
    // - If `dead_old` lacks `EVACUATION_COMPLETE_MARKER` (Phase 1 evacuation or rollback crash),
    //   untouched v1 siblings still sit in `root` -> non-destructively merge `dead_old` back into
    //   `root` (`exe_name` last) preserving every non-colliding v1 file already in `root`.
    // - Only if no intact `dead_old` exists, merge remaining `verified_stage` entries into `root`.
    if root.is_dir() {
        if let Some(old) = dead_old {
            let evac_complete = match std::fs::symlink_metadata(old.join(EVACUATION_COMPLETE_MARKER))
            {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(_) => return false,
            };
            let restored = if evac_complete {
                place_bundle_into_root(&old, root, exe_name, companion_dll)
            } else {
                merge_into_dir(&old, root, Some(exe_name), companion_dll).is_ok()
                    && root.join(exe_name).is_file()
            };
            if restored {
                std::fs::remove_file(root.join(EVACUATION_COMPLETE_MARKER)).ok();
                if evac_complete {
                    retire_interrupted_stage(root, &old, exe_name, companion_dll, store, digest);
                }
                super::log(&format!(
                    "updater: restored {} from {}",
                    root.display(),
                    old.display()
                ));
                return true;
            }
        }
        if let Some((staged_dir, version)) = verified_stage
            && merge_into_dir(&staged_dir, root, Some(exe_name), companion_dll).is_ok()
            && root.join(exe_name).is_file()
        {
            super::log(&format!(
                "updater: completed interrupted in-place swap of {version} into {}",
                root.display()
            ));
            return true;
        }
        return false;
    }

    match repair_plan(root_intact, verified_stage.is_some(), dead_old.is_some()) {
        RepairAction::NothingNeeded | RepairAction::Unrecoverable => false,
        RepairAction::PromoteVerifiedStage => {
            if let Some((staged_dir, version)) = verified_stage
                && place_bundle_into_root(&staged_dir, root, exe_name, companion_dll)
            {
                super::log(&format!(
                    "updater: completed interrupted swap of {version} into {}",
                    root.display()
                ));
                return true;
            }
            if let Some(old) = dead_old
                && place_bundle_into_root(&old, root, exe_name, companion_dll)
            {
                super::log(&format!(
                    "updater: restored {} from {}",
                    root.display(),
                    old.display()
                ));
                return true;
            }
            false
        }
        RepairAction::RestorePrevious => {
            if let Some(old) = dead_old
                && place_bundle_into_root(&old, root, exe_name, companion_dll)
            {
                super::log(&format!(
                    "updater: restored {} from {}",
                    root.display(),
                    old.display()
                ));
                return true;
            }
            false
        }
    }
}

pub(super) fn open_external_system(clean: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let rundll32 = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("rundll32.exe");
    match std::process::Command::new(rundll32)
        .arg("url.dll,FileProtocolHandler")
        .arg(clean)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Could not open the download ({s})")),
        Err(e) => Err(format!("Could not open the download: {e}")),
    }
}

pub(crate) fn dir_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    s.is_char_boundary(len)
        .then(|| s[..len].eq_ignore_ascii_case(prefix).then_some(&s[len..]))
        .flatten()
}

pub(crate) fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    s.is_char_boundary(start)
        .then(|| {
            s[start..]
                .eq_ignore_ascii_case(suffix)
                .then_some(&s[..start])
        })
        .flatten()
}

pub(super) fn check_replaceable(root: &Path) -> Result<(), String> {
    let parent = root
        .parent()
        .ok_or_else(|| "The install folder has no parent folder.".to_owned())?;
    let probe = parent.join(format!(
        ".rune-update-write-probe-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|_| format!("{} is not writable.", parent.display()))?;
    std::fs::remove_file(&probe).ok();
    Ok(())
}