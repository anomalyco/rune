//! macOS APFS copy-on-write cloning (`fclonefileat(2)`) and extended attribute scrubbing for
//! staged delta updates.
//!
//! Clones an open regular source file descriptor into the staging tree with `CLONE_NOOWNERCOPY`,
//! scrubs inherited extended attributes (such as `com.apple.quarantine`, `com.apple.FinderInfo`,
//! or `com.apple.ResourceFork`), and normalizes POSIX permissions before returning the open
//! read-write destination `File`. Cross-volume or non-APFS filesystems fall back cleanly to
//! `Ok(None)`.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

/// `<sys/clonefile.h>`: do not copy ownership from the source file.
const CLONE_NOOWNERCOPY: u32 = 0x0002;
const MAX_XATTR_RETRIES: usize = 4;

/// Custom fault site name firing at the entry of [`try_clone_regular_file`].
pub const FAULT_MAC_CLONE: &str = "mac_clone";

unsafe extern "C" {
    fn fclonefileat(
        srcfd: libc::c_int,
        dst_dirfd: libc::c_int,
        dst: *const libc::c_char,
        flags: u32,
    ) -> libc::c_int;
}

#[cfg(any(test, feature = "test-hooks"))]
fn check_clone_fault(dst: &Path) -> Option<io::Result<Option<File>>> {
    use crate::fault::{FaultAction, FaultSite, check_site};

    if let Some(FaultAction::Fail(msg)) = check_site(&FaultSite::Custom(FAULT_MAC_CLONE.to_owned()))
    {
        if msg.contains("ENOTSUP") || msg.contains("EXDEV") {
            std::fs::remove_file(dst).ok();
            return Some(Ok(None));
        }
        return Some(Err(io::Error::other(msg)));
    }
    None
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn check_clone_fault(_dst: &Path) -> Option<io::Result<Option<File>>> {
    None
}

/// Attempts an APFS copy-on-write clone of `src` at non-existent `dst`, scrubs extended
/// attributes, and normalizes permissions to `safe_mode`.
///
/// Returns `Ok(None)` when the underlying volume/filesystem does not support cloning or when a
/// non-kernel extended attribute cannot be removed (removing the partial `dst` so the caller can
/// fall back to a clean `create_new` write). Propagates `EEXIST` and hard I/O errors.
pub fn try_clone_regular_file(src: &File, dst: &Path, safe_mode: u32) -> io::Result<Option<File>> {
    if let Some(faulted) = check_clone_fault(dst) {
        return faulted;
    }

    let Ok(dst_cstr) = CString::new(dst.as_os_str().as_bytes()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path contains NUL",
        ));
    };

    // SAFETY: `src.as_raw_fd()` is an open regular file descriptor; `dst_cstr` is a valid
    // NUL-terminated path string; `AT_FDCWD` resolves relative/absolute paths per `fclonefileat(2)`.
    if unsafe {
        fclonefileat(
            src.as_raw_fd(),
            libc::AT_FDCWD,
            dst_cstr.as_ptr(),
            CLONE_NOOWNERCOPY,
        )
    } != 0
    {
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(
                libc::EXDEV
                    | libc::ENOTSUP
                    | libc::EOPNOTSUPP
                    | libc::ENOSYS
                    | libc::EINVAL
                    | libc::EPERM
                    | libc::EACCES
            )
        ) {
            std::fs::remove_file(dst).ok();
            return Ok(None);
        }
        return Err(err);
    }

    // SAFETY: `dst_cstr` is a valid NUL-terminated path string; `O_NOFOLLOW | O_CLOEXEC` refuses
    // symlinks and prevents fd leakage to child processes.
    let fd = unsafe {
        libc::open(
            dst_cstr.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        std::fs::remove_file(dst).ok();
        return Err(err);
    }
    // SAFETY: `fd` was just returned by `libc::open` and is uniquely owned here.
    let file = unsafe { File::from_raw_fd(fd) };

    // SAFETY: zeroed `libc::stat` is valid to pass as an out-parameter to `fstat` for open `fd`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is owned by `file` and remains open for the duration of this call.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        let err = io::Error::last_os_error();
        drop(file);
        std::fs::remove_file(dst).ok();
        return Err(err);
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        drop(file);
        std::fs::remove_file(dst).ok();
        return Ok(None);
    }

    if scrub_xattrs(fd).is_err() {
        drop(file);
        std::fs::remove_file(dst).ok();
        return Ok(None);
    }

    // SAFETY: `fd` is an open regular file owned by `file`.
    if unsafe { libc::fchmod(fd, safe_mode as libc::mode_t) } != 0 {
        let err = io::Error::last_os_error();
        drop(file);
        std::fs::remove_file(dst).ok();
        return Err(err);
    }

    Ok(Some(file))
}

/// Best-effort removal of `com.apple.quarantine` on `path` without following symlinks.
pub fn removexattr_quarantine(path: &Path) {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: `c_path` and the static C string literal are valid NUL-terminated strings;
    // `removexattr` ignores missing attributes (`ENOATTR`) and never follows symlinks.
    unsafe {
        libc::removexattr(
            c_path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            libc::XATTR_NOFOLLOW,
        );
    }
}

fn scrub_xattrs(fd: libc::c_int) -> io::Result<()> {
    let mut stack = [0u8; 256];
    let mut heap = Vec::<u8>::new();
    let mut attempts = 0usize;
    let names: &[u8] = loop {
        let (ptr, len) = if heap.is_empty() {
            (stack.as_mut_ptr().cast::<libc::c_char>(), stack.len())
        } else {
            (heap.as_mut_ptr().cast::<libc::c_char>(), heap.len())
        };
        // SAFETY: `fd` is a valid open file descriptor; `ptr` points to a writable buffer of `len` bytes.
        let rc = unsafe { libc::flistxattr(fd, ptr, len, 0) };
        if rc >= 0 {
            let n = rc as usize;
            break if heap.is_empty() {
                &stack[..n]
            } else {
                &heap[..n]
            };
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ERANGE) || attempts >= MAX_XATTR_RETRIES {
            return Err(err);
        }
        attempts += 1;
        // SAFETY: `fd` is a valid open file descriptor; NULL buffer queries the required byte size.
        let needed = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0, 0) };
        if needed < 0 {
            return Err(io::Error::last_os_error());
        }
        if needed == 0 {
            return Ok(());
        }
        heap.resize((needed as usize).max(heap.len().saturating_mul(2)), 0);
    };

    for raw in names.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Ok(cname) = CString::new(raw) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid xattr name",
            ));
        };
        // SAFETY: `fd` is a valid open file descriptor and `cname` is a NUL-terminated C string.
        if unsafe { libc::fremovexattr(fd, cname.as_ptr(), 0) } != 0 {
            let err = io::Error::last_os_error();
            let kernel_managed = raw == b"com.apple.provenance" || raw == b"com.apple.macl";
            if kernel_managed
                && matches!(
                    err.raw_os_error(),
                    Some(libc::EPERM | libc::EACCES | libc::ENOATTR)
                )
            {
                continue;
            }
            return Err(err);
        }
    }
    Ok(())
}

/// Checks whether the current process's effective credentials can write to `path` via
/// `faccessat(AT_FDCWD, path, W_OK, AT_EACCESS)` without modifying `path` or spawning a child.
pub(super) fn check_writable_access(path: &Path) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: `c_path` is a valid NUL-terminated POSIX path for the duration of `faccessat(2)`.
    if unsafe { libc::faccessat(libc::AT_FDCWD, c_path.as_ptr(), libc::W_OK, libc::AT_EACCESS) }
        == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns `true` when `path` resides on a filesystem mounted read-only (`MNT_RDONLY`).
pub(super) fn is_read_only_mount(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `libc::statfs` is a plain C struct; zero-initialization produces a valid out-buffer.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `st` is writable for `size_of::<libc::statfs>()`.
    if unsafe { libc::statfs(c_path.as_ptr(), &raw mut st) } != 0 {
        return false;
    }
    (st.f_flags & (libc::MNT_RDONLY as u32)) != 0
}
