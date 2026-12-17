//! Linux transactional bundle swap backend (`BundleTx`) and `$RUNE_READY_DIR` verification.
//!
//! Supports both directory bundles (unpacked installs) and regular-file bundles (AppImages):
//! - Directory swap: `renameat2(RENAME_EXCHANGE)` -> 3-step same-parent `renameat` fallback.
//! - Regular-file swap: `renameat2(RENAME_EXCHANGE)` -> `linkat`+`renameat` -> copy-backup+`renameat`
//!   (zero missing-executable window across ext4, btrfs, xfs, tmpfs, and FAT/exFAT).
//! - Initial install (missing live target): atomic `renameat` with reversible rollback.

#![forbid(unsafe_code)]

use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::model::UpdateError;

use super::{SwapHandle, sys};

/// Custom [`crate::fault::FaultSite::Custom`] key forcing `renameat2(RENAME_EXCHANGE)` to report
/// `ENOSYS` so fallback strategies execute deterministically.
pub const FAULT_SWAP_EXCHANGE: &str = "swap_exchange";
/// Custom [`crate::fault::FaultSite::Custom`] key forcing step 2 of 3-step `dir_three_step_renameat`
/// (placing the staged directory into `live_path`) to fail so rollback restores the backup.
pub const FAULT_SWAP_THREE_STEP_PLACE_NEW: &str = "swap_three_step_place_new";
/// Custom [`crate::fault::FaultSite::Custom`] key forcing `linkat` backup to fail so the
/// copy-backup-before-rename zero-missing-window fallback executes.
pub const FAULT_SWAP_HARDLINK_BACKUP: &str = "swap_hardlink_backup";
/// Custom [`crate::fault::FaultSite::Custom`] key forcing `rollback` to fail (also honors
/// [`crate::fault::FaultSite::RollbackFail`]).
pub const FAULT_ROLLBACK_RENAME: &str = "rollback_rename";

#[cfg(any(test, feature = "test-hooks"))]
fn check_custom_fault(name: &str) -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    match check_site(&FaultSite::Custom(name.to_owned())) {
        Some(FaultAction::Fail(msg)) => Some(msg),
        Some(FaultAction::Crash(code)) => std::process::exit(code),
        Some(FaultAction::HangMs(ms)) => {
            std::thread::sleep(Duration::from_millis(ms));
            None
        }
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_custom_fault(_name: &str) -> Option<String> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_rollback_fault() -> Option<String> {
    use crate::fault::{FaultAction, FaultSite, check_site};
    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::RollbackFail) {
        return Some(msg);
    }
    check_custom_fault(FAULT_ROLLBACK_RENAME)
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_rollback_fault() -> Option<String> {
    None
}

fn open_dir_nofollow(path: &Path) -> Result<OwnedFd, UpdateError> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    sys::open(path, flags, 0)
        .map_err(|e| UpdateError::io(format!("opening directory {}: {e}", path.display())))
}

fn sync_dir_fd(fd: &OwnedFd) {
    sys::fsync(fd.as_fd()).ok();
}

fn split_parent_and_cname(path: &Path, label: &str) -> Result<(PathBuf, CString), UpdateError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| UpdateError::io(format!("{label} {} has no parent", path.display())))?;
    let name = path
        .file_name()
        .ok_or_else(|| UpdateError::io(format!("{label} {} has no file name", path.display())))?;
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(UpdateError::io(format!(
            "{label} {} has invalid entry name",
            path.display()
        )));
    }
    let cname = CString::new(bytes)
        .map_err(|_| UpdateError::io(format!("{label} name contains NUL byte")))?;
    Ok((parent.to_path_buf(), cname))
}

fn entry_cname(name: &OsStr, label: &str) -> Result<CString, UpdateError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(UpdateError::io(format!(
            "{label} is not a single entry name"
        )));
    }
    CString::new(bytes).map_err(|_| UpdateError::io(format!("{label} contains NUL byte")))
}

fn try_exchange(
    a_dir: &OwnedFd,
    a_name: &CStr,
    b_dir: &OwnedFd,
    b_name: &CStr,
) -> io::Result<()> {
    if check_custom_fault(FAULT_SWAP_EXCHANGE).is_some() {
        return Err(io::Error::from_raw_os_error(libc::ENOSYS));
    }
    sys::renameat_exchange(a_dir.as_fd(), a_name, b_dir.as_fd(), b_name)
}

fn copy_regular_backup(
    dir_fd: &OwnedFd,
    src_name: &CStr,
    bak_name: &CStr,
    mode: u32,
) -> Result<(), UpdateError> {
    sys::unlinkat(dir_fd.as_fd(), bak_name).ok();
    let src_fd = sys::openat(
        dir_fd.as_fd(),
        src_name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        0,
    )
    .map_err(|e| UpdateError::io(format!("opening live file for backup: {e}")))?;
    let mut src = File::from(src_fd);

    let dst_fd = sys::openat(
        dir_fd.as_fd(),
        bak_name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0o600,
    )
    .map_err(|e| UpdateError::io(format!("creating backup file: {e}")))?;
    let mut dst = File::from(dst_fd);

    let res = (|| -> io::Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
        }
        let safe_mode = (mode & 0o755) | 0o700;
        dst.set_permissions(fs::Permissions::from_mode(safe_mode))?;
        dst.sync_data()
    })();
    drop(dst);
    if let Err(err) = res {
        sys::unlinkat(dir_fd.as_fd(), bak_name).ok();
        return Err(UpdateError::io(format!(
            "copying live backup failed: {err}"
        )));
    }
    Ok(())
}

/// Atomically swaps `staged_path` into `live_path` on Linux.
pub fn swap(live_path: &Path, staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    let (live_parent, live_cname) = split_parent_and_cname(live_path, "live_path")?;
    let (staged_parent, staged_cname) = split_parent_and_cname(staged_path, "staged_path")?;

    let live_dir = open_dir_nofollow(&live_parent)?;
    let staged_dir = open_dir_nofollow(&staged_parent)?;

    let staged_st = sys::fstatat_nofollow(staged_dir.as_fd(), &staged_cname)
        .map_err(|e| UpdateError::io(format!("stat staged {}: {e}", staged_path.display())))?;
    let staged_is_dir = sys::is_dir(staged_st.st_mode);
    let staged_is_reg = sys::is_regular(staged_st.st_mode);
    if !staged_is_dir && !staged_is_reg {
        return Err(UpdateError::verification(format!(
            "staged bundle {} is neither a directory nor a regular file",
            staged_path.display()
        )));
    }

    let live_st = match sys::fstatat_nofollow(live_dir.as_fd(), &live_cname) {
        Ok(st) => Some(st),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => None,
        Err(e) => {
            return Err(UpdateError::io(format!(
                "stat live {}: {e}",
                live_path.display()
            )));
        }
    };

    // Initial install when `live_path` does not exist yet.
    let Some(live_st) = live_st else {
        sys::renameat(
            staged_dir.as_fd(),
            &staged_cname,
            live_dir.as_fd(),
            &live_cname,
        )
        .map_err(|e| {
            UpdateError::handoff(format!("initial rename into {}: {e}", live_path.display()))
        })?;
        sync_dir_fd(&live_dir);
        sync_dir_fd(&staged_dir);
        return Ok(SwapHandle {
            live_path: live_path.to_path_buf(),
            staged_path: staged_path.to_path_buf(),
            backup_path: staged_path.to_path_buf(),
            strategy: "initial_rename",
        });
    };

    if (live_st.st_dev, live_st.st_ino) == (staged_st.st_dev, staged_st.st_ino) {
        return Err(UpdateError::verification(format!(
            "live_path {} and staged_path {} share the same inode ({}:{})",
            live_path.display(),
            staged_path.display(),
            live_st.st_dev,
            live_st.st_ino
        )));
    }

    if sys::is_dir(live_st.st_mode) != staged_is_dir
        || sys::is_regular(live_st.st_mode) != staged_is_reg
    {
        return Err(UpdateError::verification(format!(
            "bundle type mismatch between {} and {}",
            live_path.display(),
            staged_path.display()
        )));
    }

    let live_name_lossy = live_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bundle".to_owned());

    if staged_is_dir {
        match try_exchange(&staged_dir, &staged_cname, &live_dir, &live_cname) {
            Ok(()) => {
                sync_dir_fd(&live_dir);
                sync_dir_fd(&staged_dir);
                return Ok(SwapHandle {
                    live_path: live_path.to_path_buf(),
                    staged_path: staged_path.to_path_buf(),
                    backup_path: staged_path.to_path_buf(),
                    strategy: "dir_rename_exchange",
                });
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
                ) => {}
            Err(e) => {
                return Err(UpdateError::handoff(format!(
                    "dir RENAME_EXCHANGE failed: {e}"
                )));
            }
        }

        // 3-step fallback: move live -> backup, move staged -> live (restore backup on error).
        let bak_name_str = format!(".{live_name_lossy}.tx-rollback-{}.bak", std::process::id());
        let bak_cname = entry_cname(OsStr::new(&bak_name_str), "backup dir name")?;
        let backup_path = live_parent.join(&bak_name_str);
        if fs::symlink_metadata(&backup_path).is_ok() {
            return Err(UpdateError::handoff(format!(
                "rollback backup path {} already exists",
                backup_path.display()
            )));
        }
        sys::renameat(live_dir.as_fd(), &live_cname, live_dir.as_fd(), &bak_cname).map_err(
            |e| UpdateError::handoff(format!("moving live directory aside failed: {e}")),
        )?;
        let place_res = if let Some(msg) = check_custom_fault(FAULT_SWAP_THREE_STEP_PLACE_NEW) {
            Err(io::Error::other(msg))
        } else {
            sys::renameat(
                staged_dir.as_fd(),
                &staged_cname,
                live_dir.as_fd(),
                &live_cname,
            )
        };
        if let Err(err) = place_res {
            return match sys::renameat(
                live_dir.as_fd(),
                &bak_cname,
                live_dir.as_fd(),
                &live_cname,
            ) {
                Ok(()) => {
                    sync_dir_fd(&live_dir);
                    Err(UpdateError::handoff(format!(
                        "placing staged directory failed (restored previous): {err}"
                    )))
                }
                Err(rb_err) => Err(UpdateError::handoff(format!(
                    "placing staged directory failed ({err}); restore also failed ({rb_err})"
                ))),
            };
        }
        sync_dir_fd(&live_dir);
        sync_dir_fd(&staged_dir);
        return Ok(SwapHandle {
            live_path: live_path.to_path_buf(),
            staged_path: staged_path.to_path_buf(),
            backup_path,
            strategy: "dir_three_step_renameat",
        });
    }

    // Regular-file swap: 1) RENAME_EXCHANGE -> 2) linkat + renameat -> 3) copy-backup + renameat.
    match try_exchange(&staged_dir, &staged_cname, &live_dir, &live_cname) {
        Ok(()) => {
            sync_dir_fd(&live_dir);
            sync_dir_fd(&staged_dir);
            return Ok(SwapHandle {
                live_path: live_path.to_path_buf(),
                staged_path: staged_path.to_path_buf(),
                backup_path: staged_path.to_path_buf(),
                strategy: "rename_exchange",
            });
        }
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) => {}
        Err(e) => {
            return Err(UpdateError::handoff(format!(
                "file RENAME_EXCHANGE failed: {e}"
            )));
        }
    }

    let bak_name_str = format!(".{live_name_lossy}.tx-rollback-{}.bak", std::process::id());
    let bak_cname = entry_cname(OsStr::new(&bak_name_str), "backup file name")?;

    // 2) O(1) hardlink backup + atomic renameat (zero missing-executable window).
    let link_ok = if check_custom_fault(FAULT_SWAP_HARDLINK_BACKUP).is_some() {
        false
    } else {
        sys::unlinkat(staged_dir.as_fd(), &bak_cname).ok();
        sys::linkat(
            live_dir.as_fd(),
            &live_cname,
            staged_dir.as_fd(),
            &bak_cname,
        )
        .is_ok()
    };
    if link_ok {
        match sys::renameat(
            staged_dir.as_fd(),
            &staged_cname,
            live_dir.as_fd(),
            &live_cname,
        ) {
            Ok(()) => {
                sync_dir_fd(&live_dir);
                sync_dir_fd(&staged_dir);
                return Ok(SwapHandle {
                    live_path: live_path.to_path_buf(),
                    staged_path: staged_path.to_path_buf(),
                    backup_path: staged_parent.join(&bak_name_str),
                    strategy: "linkat_renameat",
                });
            }
            Err(e) => {
                sys::unlinkat(staged_dir.as_fd(), &bak_cname).ok();
                return Err(UpdateError::handoff(format!("linkat_renameat failed: {e}")));
            }
        }
    }

    // 3) Copy-backup-before-rename fallback (FAT/exFAT without RENAME_EXCHANGE or linkat).
    copy_regular_backup(&live_dir, &live_cname, &bak_cname, live_st.st_mode)?;
    if let Err(e) = sys::renameat(
        staged_dir.as_fd(),
        &staged_cname,
        live_dir.as_fd(),
        &live_cname,
    ) {
        sys::unlinkat(live_dir.as_fd(), &bak_cname).ok();
        return Err(UpdateError::handoff(format!(
            "copy_backup_renameat failed: {e}"
        )));
    }
    sync_dir_fd(&live_dir);
    sync_dir_fd(&staged_dir);
    Ok(SwapHandle {
        live_path: live_path.to_path_buf(),
        staged_path: staged_path.to_path_buf(),
        backup_path: live_parent.join(&bak_name_str),
        strategy: "copy_backup_renameat",
    })
}

/// Removes displaced backup artifacts after a verified swap.
pub fn commit(handle: &SwapHandle) -> Result<(), UpdateError> {
    if handle.strategy == "initial_rename" {
        return Ok(());
    }
    use std::os::unix::fs::MetadataExt as _;
    let live_id = fs::symlink_metadata(&handle.live_path)
        .ok()
        .map(|m| (m.dev(), m.ino()));
    match fs::symlink_metadata(&handle.backup_path) {
        Ok(meta) if live_id == Some((meta.dev(), meta.ino())) => {
            return Err(UpdateError::verification(format!(
                "refusing to delete backup {} sharing inode with live {}",
                handle.backup_path.display(),
                handle.live_path.display()
            )));
        }
        Ok(meta) if meta.file_type().is_dir() => {
            fs::remove_dir_all(&handle.backup_path).map_err(|e| {
                UpdateError::io(format!(
                    "removing committed backup dir {}: {e}",
                    handle.backup_path.display()
                ))
            })?;
        }
        Ok(_) => {
            fs::remove_file(&handle.backup_path).map_err(|e| {
                UpdateError::io(format!(
                    "removing committed backup file {}: {e}",
                    handle.backup_path.display()
                ))
            })?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(UpdateError::io(format!(
                "inspecting backup {}: {e}",
                handle.backup_path.display()
            )));
        }
    }
    if let Some(parent) = handle.backup_path.parent()
        && let Ok(dir) = open_dir_nofollow(parent)
    {
        sync_dir_fd(&dir);
    }
    Ok(())
}

/// Atomically reverses an uncommitted swap back to the displaced previous bundle.
pub fn rollback(handle: &SwapHandle) -> Result<(), UpdateError> {
    if let Some(msg) = check_rollback_fault() {
        return Err(UpdateError::handoff(format!(
            "rollback ({}) fault injected: {msg}",
            handle.strategy
        )));
    }
    let (live_parent, live_cname) = split_parent_and_cname(&handle.live_path, "live_path")?;
    let live_dir = open_dir_nofollow(&live_parent)?;

    match handle.strategy {
        "dir_rename_exchange" | "rename_exchange" => {
            let (bak_parent, bak_cname) =
                split_parent_and_cname(&handle.backup_path, "backup_path")?;
            let bak_dir = open_dir_nofollow(&bak_parent)?;
            sys::renameat_exchange(
                bak_dir.as_fd(),
                &bak_cname,
                live_dir.as_fd(),
                &live_cname,
            )
            .map_err(|e| UpdateError::handoff(format!("rollback RENAME_EXCHANGE failed: {e}")))?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&bak_dir);
        }
        "dir_three_step_renameat" => {
            let (staged_parent, staged_cname) =
                split_parent_and_cname(&handle.staged_path, "staged_path")?;
            let (bak_parent, bak_cname) =
                split_parent_and_cname(&handle.backup_path, "backup_path")?;
            let staged_dir = open_dir_nofollow(&staged_parent)?;
            let bak_dir = open_dir_nofollow(&bak_parent)?;
            sys::renameat(
                live_dir.as_fd(),
                &live_cname,
                staged_dir.as_fd(),
                &staged_cname,
            )
            .map_err(|e| {
                UpdateError::handoff(format!(
                    "rollback moving failed live dir aside failed: {e}"
                ))
            })?;
            sys::renameat(
                bak_dir.as_fd(),
                &bak_cname,
                live_dir.as_fd(),
                &live_cname,
            )
            .map_err(|e| {
                UpdateError::handoff(format!("rollback restoring backup dir failed: {e}"))
            })?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&staged_dir);
        }
        "linkat_renameat" | "copy_backup_renameat" => {
            let (bak_parent, bak_cname) =
                split_parent_and_cname(&handle.backup_path, "backup_path")?;
            let bak_dir = open_dir_nofollow(&bak_parent)?;
            sys::renameat(
                bak_dir.as_fd(),
                &bak_cname,
                live_dir.as_fd(),
                &live_cname,
            )
            .map_err(|e| {
                UpdateError::handoff(format!("rollback rename failed ({}): {e}", handle.strategy))
            })?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&bak_dir);
        }
        "initial_rename" => {
            let (staged_parent, staged_cname) =
                split_parent_and_cname(&handle.staged_path, "staged_path")?;
            let staged_dir = open_dir_nofollow(&staged_parent)?;
            sys::renameat(
                live_dir.as_fd(),
                &live_cname,
                staged_dir.as_fd(),
                &staged_cname,
            )
            .map_err(|e| UpdateError::handoff(format!("rollback initial rename failed: {e}")))?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&staged_dir);
        }
        other => {
            return Err(UpdateError::handoff(format!(
                "unknown Linux swap strategy '{other}'"
            )));
        }
    }
    Ok(())
}

/// Polls `$RUNE_READY_DIR/<bundle_id>.<pid>` until a valid JSON readiness receipt matching `pid`
/// and `bundle_id` appears, returning its raw JSON payload or timing out after `timeout`.
pub fn verify_ready_receipt(
    ready_dir: &Path,
    bundle_id: &str,
    pid: u32,
    timeout: Duration,
) -> Result<String, UpdateError> {
    let safe_id = bundle_id.replace(['/', '\\'], "_");
    let receipt_path = ready_dir.join(format!("{safe_id}.{pid}"));
    let max_ms = timeout.as_millis().min(u64::MAX as u128) as u64;
    let mut waited_ms: u64 = 0;

    loop {
        if let Ok(text) = fs::read_to_string(&receipt_path)
            && let Ok(doc) = rune_json::parse(text.trim())
            && doc.root().get("pid").and_then(rune_json::Node::as_u64) == Some(u64::from(pid))
            && doc.root().get("bundle_id").and_then(rune_json::Node::as_str) == Some(bundle_id)
        {
            return Ok(text.trim().to_owned());
        }
        if waited_ms >= max_ms {
            return Err(UpdateError::verification(format!(
                "timed out waiting for readiness receipt {}",
                receipt_path.display()
            )));
        }
        let step = (max_ms - waited_ms).min(10);
        std::thread::sleep(Duration::from_millis(step));
        waited_ms = waited_ms.saturating_add(step);
    }
}
