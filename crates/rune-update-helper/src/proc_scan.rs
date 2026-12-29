//! Pure-BSD process inspection (`proc_listpids`, `proc_pidpath`, `proc_pidinfo(PROC_PIDTBSDINFO)`)
//! with zero `AppKit` / `NSWorkspace` usage.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rune_update::privileged::HelperError;

use crate::state::FileId;

const PROC_ALL_PIDS: u32 = 1;

/// Process-table seam used by [`crate::service::HelperService`] for multi-user `Busy` checks,
/// orphaned post-swap recovery, and `commit_pending` caller-inode verification.
pub trait ProcessInspector: Send + Sync {
    /// Returns the executable `(st_dev, st_ino)` for `pid`, if inspectable.
    fn pid_exe_id(&self, pid: i32) -> Option<FileId>;
    /// Returns `true` if any live process (other than `exclude_pid`) is executing `target`.
    fn is_exe_id_running(&self, target: FileId, exclude_pid: i32) -> bool;
    /// Returns `Ok(true)` if any live process (other than `exclude_pid`) has an executable inside
    /// `dest` owned by a UID other than `caller_euid`. Fails closed if `proc_listpids` fails.
    fn has_other_uid_in_bundle(
        &self,
        dest: &Path,
        caller_euid: u32,
        exclude_pid: i32,
    ) -> Result<bool, HelperError>;
}

/// Live macOS `libproc` process inspector.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveProcessInspector;

/// Returns the current process's executable path via `proc_pidpath(getpid())`.
pub fn self_exe_path() -> Result<PathBuf, HelperError> {
    // SAFETY: `getpid()` always succeeds and takes no arguments.
    let pid = unsafe { libc::getpid() };
    pid_path(pid).ok_or_else(|| HelperError::io("proc_pidpath(getpid()) failed"))
}

fn pid_path(pid: libc::pid_t) -> Option<PathBuf> {
    if pid <= 0 {
        return None;
    }
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for `PROC_PIDPATHINFO_MAXSIZE` bytes.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let raw = &buf[..(len as usize).min(buf.len())];
    let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(trimmed)))
}

fn list_all_pids() -> Result<Vec<libc::pid_t>, HelperError> {
    // SAFETY: null buffer queries the required byte capacity.
    let needed = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Err(HelperError::io("proc_listpids capacity query failed"));
    }
    let cap = (needed as usize / size_of::<libc::pid_t>()).saturating_add(128);
    let mut pids = vec![0 as libc::pid_t; cap];
    let buf_bytes = libc::c_int::try_from(pids.len() * size_of::<libc::pid_t>())
        .map_err(|_| HelperError::io("proc_listpids buffer overflow"))?;
    // SAFETY: `pids` is writable for `buf_bytes` bytes.
    let filled =
        unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), buf_bytes) };
    if filled <= 0 {
        return Err(HelperError::io("proc_listpids failed"));
    }
    let count = (filled as usize / size_of::<libc::pid_t>()).min(pids.len());
    pids.truncate(count);
    Ok(pids)
}

fn pid_uid(pid: libc::pid_t) -> Option<u32> {
    // SAFETY: `libc::proc_bsdinfo` is a plain C struct; zero-initialization is a valid out-buffer.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let expected = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is writable for `expected` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            expected,
        )
    };
    if got < expected {
        return None;
    }
    Some(info.pbi_uid)
}

fn path_file_id(path: &Path) -> Option<FileId> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileId {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

impl ProcessInspector for LiveProcessInspector {
    fn pid_exe_id(&self, pid: i32) -> Option<FileId> {
        let path = pid_path(pid)?;
        path_file_id(&path)
    }

    fn is_exe_id_running(&self, target: FileId, exclude_pid: i32) -> bool {
        let Ok(pids) = list_all_pids() else {
            // Fail safe: if we cannot scan processes, avoid assuming the new app is dead while
            // still respecting the bounded swap_commit_timeout deadline.
            return true;
        };
        for pid in pids {
            if pid <= 0 || pid == exclude_pid {
                continue;
            }
            if let Some(id) = self.pid_exe_id(pid)
                && id == target
            {
                return true;
            }
        }
        false
    }

    fn has_other_uid_in_bundle(
        &self,
        dest: &Path,
        caller_euid: u32,
        exclude_pid: i32,
    ) -> Result<bool, HelperError> {
        let pids = list_all_pids()?;
        for pid in pids {
            if pid <= 0 || pid == exclude_pid {
                continue;
            }
            let Some(path) = pid_path(pid) else {
                continue;
            };
            if !path.starts_with(dest) {
                continue;
            }
            match pid_uid(pid) {
                Some(uid) if uid != caller_euid => return Ok(true),
                Some(_) => {}
                // If a process inside `dest` exited between `proc_pidpath` and `proc_pidinfo`,
                // check `kill(pid, 0)`; if it still exists and we cannot read its UID, fail closed.
                None => {
                    // SAFETY: `kill(pid, 0)` probes existence without delivering a signal.
                    let alive = unsafe { libc::kill(pid, 0) } == 0
                        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
                    if alive {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}
