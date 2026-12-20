//! Atomic filesystem write helpers shared across persistence, update handoff, and dev tooling.
//!
//! Writes go to a freshly created sibling temporary file (`OpenOptions::create_new(true)`,
//! uniquely named per process and sequence counter so existing files and symlinks are never
//! followed or overwritten) and replace the destination via rename, removing the temporary file
//! only after it was created by this call. On Windows, renames retry briefly on transient
//! `PermissionDenied` and `ERROR_SHARING_VIOLATION` errors caused by concurrent readers or
//! antivirus filter callbacks.

use std::io;
use std::path::Path;

/// Atomically writes `bytes` to `path` via a sibling temporary file, flushing data to disk
/// (`File::sync_all`) before renaming into place. Creates missing parent directories.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, true, |file| io::Write::write_all(file, bytes))
}

/// Atomically writes `bytes` to `path` via a sibling temporary file, flushing userspace buffers
/// without an explicit `fsync` before renaming into place. Suitable for ephemeral dev snapshots
/// and launch receipts where cross-process atomicity matters more than power-loss durability.
pub fn write_atomic_nosync(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, false, |file| io::Write::write_all(file, bytes))
}

/// Atomically creates `path` by streaming into a sibling temporary file via `write_fn` and
/// renaming it into place. Creates missing parent directories. When `sync` is `true`, calls
/// `File::sync_all` before renaming; otherwise flushes the file handle.
#[inline]
pub fn write_atomic_with(
    path: &Path,
    sync: bool,
    write_fn: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = (path, sync, write_fn);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic filesystem writes are unsupported on browser wasm32",
        ))
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let mut write_fn = Some(write_fn);
        let mut run = |file: &mut std::fs::File| write_fn.take().map(|f| f(file));
        write_atomic_with_inner(path, sync, &mut run)
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn create_unique_temp(path: &Path) -> io::Result<(std::path::PathBuf, std::fs::File)> {
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MAX_ATTEMPTS: usize = 64;
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

    #[cfg(not(target_os = "wasi"))]
    let pid = std::process::id();
    #[cfg(target_os = "wasi")]
    let pid = 0u32;

    for _ in 0..MAX_ATTEMPTS {
        let mut tmp = path.as_os_str().to_owned();
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        // Formats straight into the `OsString`, with no temporary `String`.
        write!(tmp, ".{pid}.{seq}.tmp").ok();
        let tmp = PathBuf::from(tmp);
        // `create_new(true)` uses `O_CREAT | O_EXCL` on Unix and `CREATE_NEW` on Windows: it
        // never follows an existing symlink and never clobbers a colliding file.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique sibling temp file",
    ))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline(never)]
fn write_atomic_with_inner(
    path: &Path,
    sync: bool,
    write_fn: &mut dyn FnMut(&mut std::fs::File) -> Option<io::Result<()>>,
) -> io::Result<()> {
    use std::io::Write as _;

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // Only remove `tmp` after `create_unique_temp` created it exclusively so a failing open
    // never unlinks a pre-existing file or symlink.
    let (tmp, mut file) = create_unique_temp(path)?;
    let result = (|| {
        write_fn(&mut file).expect("write_atomic_with_inner invokes write_fn once")?;
        if sync {
            file.sync_all()?;
        } else {
            file.flush()?;
        }
        drop(file);
        rename_replace(&tmp, path)
    })();
    if result.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    result
}

/// Renames `from` over `to`, retrying briefly on Windows when a concurrent reader or delete-pending
/// target causes transient `PermissionDenied` or `ERROR_SHARING_VIOLATION` failures.
pub fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = (from, to);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "filesystem renames are unsupported on browser wasm32",
        ))
    }
    #[cfg(windows)]
    {
        use rune_win32::Win32::Foundation::ERROR_SHARING_VIOLATION;
        // On Windows, renaming over an existing file fails transiently with ERROR_ACCESS_DENIED
        // while a concurrent rename's replaced target is delete-pending or another reader holds the
        // file, and with ERROR_SHARING_VIOLATION when another handle lacks delete sharing. Retry a
        // bounded number of times (7 attempts, <= 31 ms sleep) on those two errors only.
        const DELAYS_MS: [u64; 6] = [0, 1, 2, 4, 8, 16];
        for delay in DELAYS_MS {
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(err)
                    if err.kind() == io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) =>
                {
                    if delay == 0 {
                        std::thread::yield_now();
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                    }
                }
                Err(err) => return Err(err),
            }
        }
        std::fs::rename(from, to)
    }
    #[cfg(all(
        not(windows),
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    {
        std::fs::rename(from, to)
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "fs_tests.rs"]
mod tests;