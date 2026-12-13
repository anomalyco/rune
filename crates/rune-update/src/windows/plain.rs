//! Non-transacted `Mode::Plain` directory swap, crash recovery (`repair_interrupted`), and
//! unified `publish` / `retire` dispatch (KTM TxF with plain fallback).

#![forbid(unsafe_code)]

use std::io;
use std::path::{Path, PathBuf};

use crate::handoff::windows::{PublishFailure, RepairAction, repair_plan};
use crate::store::UpdateStore;
pub use crate::tx::windows::{
    FAULT_SWAP_THREE_STEP_PLACE_NEW, publish_plain_with_status as publish_plain,
    retire_dir_retrying, unlink_node,
};

use super::txf::{self, Mode, TransactedError};
use super::{bundle, receipt};

/// Publishes `stage` into `root` (moving `root` aside to `previous`), preferring KTM TxF and
/// falling back to [`publish_plain`] on explicit `tx_not_supported` errors.
pub fn publish(
    root: &Path,
    stage: &Path,
    previous: &Path,
) -> Result<Mode, (io::Error, PublishFailure)> {
    match txf::publish_transacted(root, stage, previous) {
        Ok(mode) => Ok(mode),
        Err(TransactedError::Unsupported(_)) => {
            publish_plain(root, stage, previous).map(|()| Mode::Plain)
        }
        Err(TransactedError::Failed(e)) => Err((e, PublishFailure::Unchanged)),
    }
}

/// Retires `old` via KTM TxF with plain handle-bound fallback.
pub fn retire(old: &Path, guard_exe: Option<&str>) -> io::Result<Mode> {
    match txf::retire_transacted(old, guard_exe) {
        Ok(mode) => Ok(mode),
        Err(TransactedError::Unsupported(_)) => {
            unlink_node(None, old, guard_exe).map(|()| Mode::Plain)
        }
        Err(TransactedError::Failed(e)) => Err(e),
    }
}

/// Retires `old`, treating `NotFound` as success and briefly retrying transient sharing holds.
pub fn retire_retrying(old: &Path, guard_exe: Option<&str>) -> io::Result<Mode> {
    retire_dir_retrying(old, guard_exe)
}

/// Recovers an interrupted `Mode::Plain` swap (where a helper crashed between `MoveOldAside` and
/// `PlaceNew`, leaving `root` absent and a dead `.{name}.old-<pid>` sibling beside it).
///
/// Uses [`repair_plan`] to decide whether to promote a verified staged bundle or restore `.old-*`.
/// Must run before any `.old-*` cleanup can execute.
pub fn repair_interrupted(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
) -> bool {
    let root_exists = root.exists();
    if root_exists {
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
        bundle::matches_id_for_version(
            &staged_dir,
            exe_name,
            companion_dll,
            &st.bundle,
            &st.version,
        )
        .then_some((staged_dir, st.version))
    });

    match repair_plan(root_exists, verified_stage.is_some(), dead_old.is_some()) {
        RepairAction::NothingNeeded | RepairAction::Unrecoverable => false,
        RepairAction::PromoteVerifiedStage => {
            if let Some((staged_dir, version)) = verified_stage
                && std::fs::rename(&staged_dir, root).is_ok()
            {
                super::log(&format!(
                    "updater: completed interrupted swap of {version} into {}",
                    root.display()
                ));
                return true;
            }
            if let Some(old) = dead_old
                && std::fs::rename(&old, root).is_ok()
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
                && std::fs::rename(&old, root).is_ok()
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
        super::SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|_| format!("{} is not writable.", parent.display()))?;
    std::fs::remove_file(&probe).ok();
    Ok(())
}
