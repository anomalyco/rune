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
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::{Errno, retry_on_intr};

use crate::model::UpdateError;

use super::SwapHandle;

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
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    retry_on_intr(|| rustix::fs::open(path, flags, Mode::empty())).map_err(|e| {
        UpdateError::io(format!(
            "opening directory {}: {}",
            path.display(),
            io::Error::from(e)
        ))
    })
}

fn sync_dir_fd(fd: &OwnedFd) {
    retry_on_intr(|| rustix::fs::fsync(fd)).ok();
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
) -> Result<(), Errno> {
    if check_custom_fault(FAULT_SWAP_EXCHANGE).is_some() {
        return Err(Errno::NOSYS);
    }
    rustix::fs::renameat_with(a_dir, a_name, b_dir, b_name, RenameFlags::EXCHANGE)
}

fn copy_regular_backup(
    dir_fd: &OwnedFd,
    src_name: &CStr,
    bak_name: &CStr,
    mode: u32,
) -> Result<(), UpdateError> {
    rustix::fs::unlinkat(dir_fd, bak_name, AtFlags::empty()).ok();
    let src_fd = retry_on_intr(|| {
        rustix::fs::openat(
            dir_fd,
            src_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(|e| {
        UpdateError::io(format!(
            "opening live file for backup: {}",
            io::Error::from(e)
        ))
    })?;
    let mut src = File::from(src_fd);

    let dst_fd = retry_on_intr(|| {
        rustix::fs::openat(
            dir_fd,
            bak_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
    })
    .map_err(|e| UpdateError::io(format!("creating backup file: {}", io::Error::from(e))))?;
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
        rustix::fs::unlinkat(dir_fd, bak_name, AtFlags::empty()).ok();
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

    let staged_st = rustix::fs::statat(&staged_dir, &staged_cname, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| {
            UpdateError::io(format!(
                "stat staged {}: {}",
                staged_path.display(),
                io::Error::from(e)
            ))
        })?;
    let staged_ft = FileType::from_raw_mode(staged_st.st_mode);
    if staged_ft != FileType::Directory && staged_ft != FileType::RegularFile {
        return Err(UpdateError::verification(format!(
            "staged bundle {} is neither a directory nor a regular file",
            staged_path.display()
        )));
    }

    let live_st = match rustix::fs::statat(&live_dir, &live_cname, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => Some(st),
        Err(Errno::NOENT) => None,
        Err(e) => {
            return Err(UpdateError::io(format!(
                "stat live {}: {}",
                live_path.display(),
                io::Error::from(e)
            )));
        }
    };

    // Initial install when `live_path` does not exist yet.
    let Some(live_st) = live_st else {
        rustix::fs::renameat(&staged_dir, &staged_cname, &live_dir, &live_cname).map_err(|e| {
            UpdateError::handoff(format!(
                "initial rename into {}: {}",
                live_path.display(),
                io::Error::from(e)
            ))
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

    let live_ft = FileType::from_raw_mode(live_st.st_mode);
    if live_ft != staged_ft {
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

    if staged_ft == FileType::Directory {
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
            Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => {}
            Err(e) => {
                return Err(UpdateError::handoff(format!(
                    "dir RENAME_EXCHANGE failed: {}",
                    io::Error::from(e)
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
        rustix::fs::renameat(&live_dir, &live_cname, &live_dir, &bak_cname).map_err(|e| {
            UpdateError::handoff(format!(
                "moving live directory aside failed: {}",
                io::Error::from(e)
            ))
        })?;
        let place_res = if let Some(msg) = check_custom_fault(FAULT_SWAP_THREE_STEP_PLACE_NEW) {
            Err(io::Error::other(msg))
        } else {
            rustix::fs::renameat(&staged_dir, &staged_cname, &live_dir, &live_cname)
                .map_err(io::Error::from)
        };
        if let Err(err) = place_res {
            return match rustix::fs::renameat(&live_dir, &bak_cname, &live_dir, &live_cname) {
                Ok(()) => {
                    sync_dir_fd(&live_dir);
                    Err(UpdateError::handoff(format!(
                        "placing staged directory failed (restored previous): {err}"
                    )))
                }
                Err(rb_err) => Err(UpdateError::handoff(format!(
                    "placing staged directory failed ({err}); restore also failed ({})",
                    io::Error::from(rb_err)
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
        Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => {}
        Err(e) => {
            return Err(UpdateError::handoff(format!(
                "file RENAME_EXCHANGE failed: {}",
                io::Error::from(e)
            )));
        }
    }

    let bak_name_str = format!(".{live_name_lossy}.tx-rollback-{}.bak", std::process::id());
    let bak_cname = entry_cname(OsStr::new(&bak_name_str), "backup file name")?;

    // 2) O(1) hardlink backup + atomic renameat (zero missing-executable window).
    let link_ok = if check_custom_fault(FAULT_SWAP_HARDLINK_BACKUP).is_some() {
        false
    } else {
        rustix::fs::unlinkat(&staged_dir, &bak_cname, AtFlags::empty()).ok();
        rustix::fs::linkat(
            &live_dir,
            &live_cname,
            &staged_dir,
            &bak_cname,
            AtFlags::empty(),
        )
        .is_ok()
    };
    if link_ok {
        match rustix::fs::renameat(&staged_dir, &staged_cname, &live_dir, &live_cname) {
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
                rustix::fs::unlinkat(&staged_dir, &bak_cname, AtFlags::empty()).ok();
                return Err(UpdateError::handoff(format!(
                    "linkat_renameat failed: {}",
                    io::Error::from(e)
                )));
            }
        }
    }

    // 3) Copy-backup-before-rename fallback (FAT/exFAT without RENAME_EXCHANGE or linkat).
    copy_regular_backup(&live_dir, &live_cname, &bak_cname, live_st.st_mode)?;
    if let Err(e) = rustix::fs::renameat(&staged_dir, &staged_cname, &live_dir, &live_cname) {
        rustix::fs::unlinkat(&live_dir, &bak_cname, AtFlags::empty()).ok();
        return Err(UpdateError::handoff(format!(
            "copy_backup_renameat failed: {}",
            io::Error::from(e)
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
            rustix::fs::renameat_with(
                &bak_dir,
                &bak_cname,
                &live_dir,
                &live_cname,
                RenameFlags::EXCHANGE,
            )
            .map_err(|e| {
                UpdateError::handoff(format!(
                    "rollback RENAME_EXCHANGE failed: {}",
                    io::Error::from(e)
                ))
            })?;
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
            rustix::fs::renameat(&live_dir, &live_cname, &staged_dir, &staged_cname).map_err(
                |e| {
                    UpdateError::handoff(format!(
                        "rollback moving failed live dir aside failed: {}",
                        io::Error::from(e)
                    ))
                },
            )?;
            rustix::fs::renameat(&bak_dir, &bak_cname, &live_dir, &live_cname).map_err(|e| {
                UpdateError::handoff(format!(
                    "rollback restoring backup dir failed: {}",
                    io::Error::from(e)
                ))
            })?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&staged_dir);
        }
        "linkat_renameat" | "copy_backup_renameat" => {
            let (bak_parent, bak_cname) =
                split_parent_and_cname(&handle.backup_path, "backup_path")?;
            let bak_dir = open_dir_nofollow(&bak_parent)?;
            rustix::fs::renameat(&bak_dir, &bak_cname, &live_dir, &live_cname).map_err(|e| {
                UpdateError::handoff(format!(
                    "rollback rename failed ({}): {}",
                    handle.strategy,
                    io::Error::from(e)
                ))
            })?;
            sync_dir_fd(&live_dir);
            sync_dir_fd(&bak_dir);
        }
        "initial_rename" => {
            let (staged_parent, staged_cname) =
                split_parent_and_cname(&handle.staged_path, "staged_path")?;
            let staged_dir = open_dir_nofollow(&staged_parent)?;
            rustix::fs::renameat(&live_dir, &live_cname, &staged_dir, &staged_cname).map_err(
                |e| {
                    UpdateError::handoff(format!(
                        "rollback initial rename failed: {}",
                        io::Error::from(e)
                    ))
                },
            )?;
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
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim())
            && val.get("pid").and_then(|v| v.as_u64()) == Some(u64::from(pid))
            && val.get("bundle_id").and_then(|v| v.as_str()) == Some(bundle_id)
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
