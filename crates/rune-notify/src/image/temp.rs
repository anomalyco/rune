//! Private, unpredictable per-process temporary directory and bounded attachment materialization.

use std::collections::VecDeque;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::{BuildHasher as _, RandomState};
#[cfg(unix)]
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{NotificationImage, read_validated_bytes};

/// Maximum number of private temporary attachment files retained on disk per process before the
/// oldest file is pruned.
const MAX_TEMP_FILES: usize = 64;

/// Maximum attempts to create a fresh temporary directory with an unpredictable suffix.
const MAX_DIR_ATTEMPTS: u64 = 16;

struct CachedDir {
    path: PathBuf,
    #[cfg(unix)]
    id: (u32, u64, u64),
}

fn random_suffix(attempt: u64) -> u128 {
    static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);
    #[cfg(unix)]
    {
        let mut buf = [0u8; 16];
        if let Ok(mut file) = fs::File::open("/dev/urandom")
            && file.read_exact(&mut buf).is_ok()
        {
            return u128::from_ne_bytes(buf);
        }
    }
    let pid = std::process::id();
    let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let hi = RandomState::new().hash_one((0u8, pid, seq, attempt));
    let lo = RandomState::new().hash_one((1u8, pid, seq, attempt));
    (u128::from(hi) << 64) | u128::from(lo)
}

/// Verifies via `symlink_metadata` that `path` is a real (non-symlink) directory with exact mode
/// `0o700` and, when reusing a cached directory, matches the `(uid, dev, ino)` recorded when this
/// process created it.
#[cfg(unix)]
pub(crate) fn verify_private_dir(
    path: &Path,
    expected: Option<(u32, u64, u64)>,
) -> Option<(u32, u64, u64)> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        return None;
    }
    let id = (meta.uid(), meta.dev(), meta.ino());
    if let Some(exp) = expected
        && id != exp
    {
        return None;
    }
    Some(id)
}

#[cfg(not(unix))]
pub(crate) fn verify_private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn create_cached_dir_in(base: &Path) -> Option<CachedDir> {
    let pid = std::process::id();
    for attempt in 0..MAX_DIR_ATTEMPTS {
        let suffix = random_suffix(attempt);
        let dir = base.join(format!("rune-notify-img-{pid}-{suffix:032x}"));
        // Non-recursive `DirBuilder::create` calls `mkdir` directly, so it fails atomically with
        // `AlreadyExists` on any pre-existing directory, file, or symlink (never following it).
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    let Some(id) = verify_private_dir(&dir, None) else {
                        fs::remove_dir(&dir).ok();
                        return None;
                    };
                    return Some(CachedDir { path: dir, id });
                }
                #[cfg(not(unix))]
                {
                    if !verify_private_dir(&dir) {
                        fs::remove_dir(&dir).ok();
                        return None;
                    }
                    return Some(CachedDir { path: dir });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
pub(crate) fn create_private_temp_dir_in(base: &Path) -> Option<PathBuf> {
    create_cached_dir_in(base).map(|c| c.path)
}

fn private_temp_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Mutex<Option<CachedDir>>> = OnceLock::new();
    let slot = DIR.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.as_ref() {
        #[cfg(unix)]
        let valid = verify_private_dir(&cached.path, Some(cached.id)).is_some();
        #[cfg(not(unix))]
        let valid = verify_private_dir(&cached.path);
        if valid {
            return Some(cached.path.clone());
        }
        *guard = None;
    }
    let created = create_cached_dir_in(&std::env::temp_dir())?;
    let path = created.path.clone();
    *guard = Some(created);
    Some(path)
}

fn track_temp_file(path: PathBuf) {
    static TRACKED: OnceLock<Mutex<VecDeque<PathBuf>>> = OnceLock::new();
    let ring = TRACKED.get_or_init(|| Mutex::new(VecDeque::new()));
    let evicted = {
        let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_back(path);
        let mut old = Vec::new();
        while guard.len() > MAX_TEMP_FILES {
            if let Some(p) = guard.pop_front() {
                old.push(p);
            }
        }
        old
    };
    for old in evicted {
        fs::remove_file(old).ok();
    }
}

/// Materializes any validated [`NotificationImage`] into a fresh private temporary file with a
/// validated raster image extension, enforcing [`super::MAX_IMAGE_BYTES`] and bounded temp-file
/// pruning.
///
/// Always copies local [`NotificationImage::Path`] inputs so OS APIs that move attachment files
/// (such as Apple's `UNNotificationAttachment`) never mutate the caller's original file.
pub(crate) fn materialize_temp_file(img: &NotificationImage) -> Option<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let (fmt, bytes) = read_validated_bytes(img)?;
    let dir = private_temp_dir()?;
    for _ in 0..4 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("img-{seq}.{}", fmt.extension()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                if file.write_all(&bytes).is_ok() && file.flush().is_ok() {
                    track_temp_file(path.clone());
                    return Some(path);
                }
                drop(file);
                fs::remove_file(&path).ok();
                return None;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}
