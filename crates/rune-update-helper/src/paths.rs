//! Startup destination derivation, strict no-symlink / root-ownership validation, `0700`
//! same-volume staging directories, `/tmp`-free parent-directory locking, clocks, and CSPRNG.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::fs::File;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use rune_update::privileged::plist_read::read_plist_string;
use rune_update::privileged::tx_files::{flock_exclusive_nonblocking, open_dir_nofollow};
use rune_update::privileged::{HelperError, validate_bundle_program};

use crate::state::FileId;

/// macOS `wheel` group ID.
pub const GID_WHEEL: u32 = 0;
/// macOS `admin` group ID.
pub const GID_ADMIN: u32 = 80;

/// Ownership policy enforced on `dest`, its ancestors, `state_dir`, and `staging_root`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerPolicy {
    /// Production policy: every directory from `/` to `dest` must be owned by `root` (`uid == 0`),
    /// not world-writable, and group-writable only by `wheel` (`0`) or `admin` (`80`).
    RootOnly,
    /// Test-only sandbox policy (cannot be constructed in production builds): enforces no symlinks
    /// from `/` to `dest`, and requires `dest` and `dest.parent()` to be owned by `uid` and not
    /// world-writable or group-writable.
    #[cfg(any(test, feature = "test-hooks"))]
    TestUid(u32),
}

impl OwnerPolicy {
    pub const fn expected_uid(self) -> u32 {
        match self {
            Self::RootOnly => 0,
            #[cfg(any(test, feature = "test-hooks"))]
            Self::TestUid(uid) => uid,
        }
    }

    pub const fn should_chown_root(self) -> bool {
        matches!(self, Self::RootOnly)
    }
}

/// Validated, pinned destination `.app` bundle recorded at helper startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedDest {
    pub app: PathBuf,
    pub app_name: String,
    pub parent: PathBuf,
    pub parent_id: FileId,
    pub exe_rel: PathBuf,
    pub exe_id: FileId,
}

/// Derives `<dest>.app` strictly from the helper's own executable path and compiled-in
/// `bundle_program` (never from any XPC client input).
pub fn derive_dest_from_exe(exe_path: &Path, bundle_program: &str) -> Result<PathBuf, HelperError> {
    let prog = validate_bundle_program(bundle_program).map_err(HelperError::invalid_request)?;
    if !exe_path.is_absolute() {
        return Err(HelperError::unauthorized(
            "helper executable path is not absolute",
        ));
    }
    let exe_comps: Vec<Component<'_>> = exe_path.components().collect();
    let prog_comps: Vec<Component<'_>> = Path::new(prog).components().collect();
    if exe_comps.len() <= prog_comps.len() + 1 {
        return Err(HelperError::unauthorized(
            "helper executable is not nested inside an .app bundle",
        ));
    }
    let split = exe_comps.len() - prog_comps.len();
    if exe_comps[split..] != prog_comps[..] {
        return Err(HelperError::unauthorized(format!(
            "helper executable path does not end with expected BundleProgram '{prog}'"
        )));
    }
    let mut dest = PathBuf::new();
    for comp in &exe_comps[..split] {
        match comp {
            Component::RootDir => dest.push("/"),
            Component::Normal(seg) => dest.push(seg),
            _ => {
                return Err(HelperError::unauthorized(
                    "helper executable path contains non-canonical components",
                ));
            }
        }
    }
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| HelperError::unauthorized("destination .app name is not valid UTF-8"))?;
    if !name.ends_with(".app") || name.len() <= 4 || name.starts_with('.') {
        return Err(HelperError::unauthorized(
            "helper is not located inside a valid .app bundle",
        ));
    }
    Ok(dest)
}

/// Checks directory ownership and mode bits under `OwnerPolicy::RootOnly`.
pub fn check_root_dir_mode(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<(), HelperError> {
    if uid != 0 {
        return Err(HelperError::unauthorized(format!(
            "{} is owned by uid {uid}, expected root (0)",
            path.display()
        )));
    }
    if (mode & 0o002) != 0 {
        return Err(HelperError::unauthorized(format!(
            "{} is world-writable",
            path.display()
        )));
    }
    if (mode & 0o020) != 0 && gid != GID_WHEEL && gid != GID_ADMIN {
        return Err(HelperError::unauthorized(format!(
            "{} is group-writable by non-admin gid {gid}",
            path.display()
        )));
    }
    Ok(())
}

/// Validates `dest` and every ancestor from `/` for zero symlinks, no `AppTranslocation`,
/// writable mount (`!MNT_RDONLY`), ownership/mode policy, and same-volume parent/bundle.
pub fn validate_dest_security(
    dest: &Path,
    policy: OwnerPolicy,
) -> Result<ValidatedDest, HelperError> {
    if !dest.is_absolute() {
        return Err(HelperError::unauthorized("destination path must be absolute"));
    }
    if dest
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(HelperError::unauthorized(
            "refusing to update a translocated .app bundle",
        ));
    }
    let app_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.ends_with(".app") && n.len() > 4 && !n.starts_with('.'))
        .ok_or_else(|| HelperError::unauthorized("invalid destination .app bundle name"))?
        .to_owned();
    let parent = dest
        .parent()
        .ok_or_else(|| HelperError::unauthorized("destination .app has no parent directory"))?
        .to_path_buf();

    let mut cur = PathBuf::new();
    for comp in dest.components() {
        match comp {
            Component::RootDir => cur.push("/"),
            Component::Normal(seg) => cur.push(seg),
            _ => {
                return Err(HelperError::unauthorized(
                    "destination path contains non-canonical components",
                ));
            }
        }
        let meta = std::fs::symlink_metadata(&cur)
            .map_err(|e| HelperError::io(format!("lstat {}: {e}", cur.display())))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(HelperError::unauthorized(format!(
                "symlink or non-directory component in destination path: {}",
                cur.display()
            )));
        }
        match policy {
            OwnerPolicy::RootOnly => {
                check_root_dir_mode(&cur, meta.uid(), meta.gid(), meta.mode())?;
            }
            #[cfg(any(test, feature = "test-hooks"))]
            OwnerPolicy::TestUid(uid) => {
                if cur == parent || cur == dest {
                    if meta.uid() != uid || (meta.mode() & 0o022) != 0 {
                        return Err(HelperError::unauthorized(format!(
                            "test sandbox dir {} has unsafe owner/mode",
                            cur.display()
                        )));
                    }
                }
            }
        }
    }

    ensure_writable_mount(&parent)?;
    ensure_writable_mount(dest)?;

    let (_parent_file, (p_dev, p_ino)) = open_dir_nofollow(&parent)
        .map_err(|e| HelperError::io(format!("open destination parent: {e}")))?;
    let dest_meta = std::fs::symlink_metadata(dest)
        .map_err(|e| HelperError::io(format!("lstat destination: {e}")))?;
    if dest_meta.dev() != p_dev {
        return Err(HelperError::unauthorized(
            "destination .app is on a different volume than its parent directory",
        ));
    }
    let (exe_rel, exe_id) = resolve_bundle_exe(dest)?;
    Ok(ValidatedDest {
        app: dest.to_path_buf(),
        app_name,
        parent,
        parent_id: FileId {
            dev: p_dev,
            ino: p_ino,
        },
        exe_rel,
        exe_id,
    })
}

/// Fails closed if `path` resides on a read-only mount (`MNT_RDONLY`) or `statfs` fails.
pub fn ensure_writable_mount(path: &Path) -> Result<(), HelperError> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| HelperError::invalid_request("path contains NUL"))?;
    // SAFETY: `libc::statfs` is a plain C struct; zero-initialization is a valid out-buffer.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `st` is writable for `size_of::<libc::statfs>()`.
    if unsafe { libc::statfs(c_path.as_ptr(), &raw mut st) } != 0 {
        return Err(HelperError::io(format!(
            "statfs {} failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        )));
    }
    if (st.f_flags & (libc::MNT_RDONLY as u32)) != 0 {
        return Err(HelperError::unauthorized(format!(
            "{} is on a read-only volume",
            path.display()
        )));
    }
    Ok(())
}

/// Reads `CFBundleExecutable` via pure-Rust plist parsing and returns its validated relative path
/// (`Contents/MacOS/<exe>`) and `(st_dev, st_ino)` (rejecting symlinks, non-regular files, and
/// hardlinks).
pub fn resolve_bundle_exe(app: &Path) -> Result<(PathBuf, FileId), HelperError> {
    let contents = app.join("Contents");
    let plist = contents.join("Info.plist");
    let plist_meta = std::fs::symlink_metadata(&plist)
        .map_err(|e| HelperError::verification(format!("lstat Info.plist: {e}")))?;
    if !plist_meta.file_type().is_file() || plist_meta.nlink() != 1 {
        return Err(HelperError::verification(
            "Contents/Info.plist must be a regular non-hardlinked file",
        ));
    }
    let exe_name = read_plist_string(&plist, "CFBundleExecutable")
        .map_err(HelperError::verification)?;
    if exe_name.is_empty()
        || exe_name == "."
        || exe_name == ".."
        || exe_name.contains('/')
        || exe_name.contains('\\')
        || exe_name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(HelperError::verification(
            "Info.plist CFBundleExecutable is not a safe single filename",
        ));
    }
    let exe_rel = PathBuf::from("Contents").join("MacOS").join(&exe_name);
    let macos_meta = std::fs::symlink_metadata(contents.join("MacOS"))
        .map_err(|e| HelperError::verification(format!("lstat Contents/MacOS: {e}")))?;
    if macos_meta.file_type().is_symlink() || !macos_meta.is_dir() {
        return Err(HelperError::verification(
            "Contents/MacOS must be a real directory",
        ));
    }
    let exe_id = regular_file_id_nofollow(&app.join(&exe_rel))?;
    Ok((exe_rel, exe_id))
}

/// Returns `(st_dev, st_ino)` of `path`, rejecting symlinks, non-regular files, and hardlinks.
pub fn regular_file_id_nofollow(path: &Path) -> Result<FileId, HelperError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| HelperError::io(format!("lstat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() || meta.nlink() != 1 {
        return Err(HelperError::verification(format!(
            "{} must be a regular non-symlink, non-hardlinked file",
            path.display()
        )));
    }
    Ok(FileId {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// Creates (if absent) and verifies a `0700` directory owned by `expected_uid` with `O_NOFOLLOW`,
/// optionally verifying `st_dev == expected_dev`.
pub fn ensure_private_dir(
    path: &Path,
    expected_uid: u32,
    expected_dev: Option<u64>,
) -> Result<(File, FileId), HelperError> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| HelperError::invalid_request("directory path contains NUL"))?;
    // SAFETY: `c_path` is NUL-terminated; `mkdir` creates with mode `0o700` and never follows
    // an existing symlink (returns `EEXIST`).
    if unsafe { libc::mkdir(c_path.as_ptr(), 0o700) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(HelperError::io(format!(
                "mkdir {}: {err}",
                path.display()
            )));
        }
    }
    let (file, (dev, ino)) = open_dir_nofollow(path)
        .map_err(|e| HelperError::verification(format!("open private dir {}: {e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| HelperError::io(format!("fstat {}: {e}", path.display())))?;
    if meta.uid() != expected_uid || (meta.mode() & 0o077) != 0 {
        return Err(HelperError::verification(format!(
            "private dir {} has unsafe owner/mode (uid={}, mode={:o})",
            path.display(),
            meta.uid(),
            meta.mode() & 0o7777
        )));
    }
    if let Some(want_dev) = expected_dev
        && dev != want_dev
    {
        return Err(HelperError::verification(format!(
            "private dir {} is on wrong volume (dev {dev} != {want_dev})",
            path.display()
        )));
    }
    Ok((file, FileId { dev, ino }))
}

/// Creates a brand-new `0700` per-transaction staging directory `<staging_root>/tx-<hex32>` on
/// `expected_dev`, failing closed if it already exists.
pub fn create_fresh_stage_dir(
    staging_root: &Path,
    expected_uid: u32,
    expected_dev: u64,
) -> Result<PathBuf, HelperError> {
    let nonce = random_bytes_16()?;
    let mut hex = String::with_capacity(32);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in nonce {
        hex.push(HEX[(b >> 4) as usize] as char);
        hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    let dir = staging_root.join(format!("tx-{hex}"));
    let c_dir = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| HelperError::invalid_request("stage dir path contains NUL"))?;
    // SAFETY: `c_dir` is NUL-terminated; `mkdir` fails with `EEXIST` if anything already exists.
    if unsafe { libc::mkdir(c_dir.as_ptr(), 0o700) } != 0 {
        return Err(HelperError::io(format!(
            "create fresh stage dir {}: {}",
            dir.display(),
            std::io::Error::last_os_error()
        )));
    }
    if let Err(err) = ensure_private_dir(&dir, expected_uid, Some(expected_dev)) {
        std::fs::remove_dir(&dir).ok();
        return Err(err);
    }
    Ok(dir)
}

/// Verifies `child` lies strictly inside `staging_root` with zero symlink components and that
/// `staging_root` is still a `0700` directory owned by `expected_uid` on `expected_dev`.
pub fn verify_inside_staging(
    staging_root: &Path,
    child: &Path,
    expected_uid: u32,
    expected_dev: u64,
) -> Result<(), HelperError> {
    let _ = ensure_private_dir(staging_root, expected_uid, Some(expected_dev))?;
    let rel = child.strip_prefix(staging_root).map_err(|_| {
        HelperError::verification("path escapes root-owned staging directory")
    })?;
    if rel.as_os_str().is_empty() {
        return Err(HelperError::verification(
            "path must be a strict child of staging directory",
        ));
    }
    let mut cur = staging_root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(HelperError::verification(
                "non-normal component inside staging path",
            ));
        };
        cur.push(seg);
        let meta = std::fs::symlink_metadata(&cur)
            .map_err(|e| HelperError::verification(format!("lstat {}: {e}", cur.display())))?;
        if meta.file_type().is_symlink() || !meta.is_dir() || meta.dev() != expected_dev {
            return Err(HelperError::verification(format!(
                "staging component {} is a symlink, non-directory, or cross-volume",
                cur.display()
            )));
        }
    }
    Ok(())
}

/// Exclusive non-blocking `flock(2)` held directly on `dest.parent()` (no `/tmp` lock file).
/// Mutually exclusive with unprivileged `tx::macos::DestDirLock`'s `LOCK_SH` on `dest.parent()`.
#[derive(Debug)]
pub struct DestParentLock {
    _file: File,
}

impl DestParentLock {
    pub fn acquire(
        parent: &Path,
        expected_id: FileId,
        policy: OwnerPolicy,
    ) -> Result<Self, HelperError> {
        let (file, (dev, ino)) = open_dir_nofollow(parent)
            .map_err(|e| HelperError::io(format!("open dest parent for lock: {e}")))?;
        if (FileId { dev, ino }) != expected_id {
            return Err(HelperError::verification(
                "destination parent directory inode changed since startup",
            ));
        }
        let meta = file
            .metadata()
            .map_err(|e| HelperError::io(format!("fstat dest parent: {e}")))?;
        if matches!(policy, OwnerPolicy::RootOnly) {
            check_root_dir_mode(parent, meta.uid(), meta.gid(), meta.mode())?;
        }
        if let Err(err) = flock_exclusive_nonblocking(&file) {
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Err(HelperError::busy(
                    "another installer currently holds the destination directory lock",
                ));
            }
            return Err(HelperError::io(format!("flock dest parent failed: {err}")));
        }
        Ok(Self { _file: file })
    }
}

/// Monotonic clock in nanoseconds via `clock_gettime(CLOCK_MONOTONIC)`.
pub fn monotonic_now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec.max(0) as u64)
    } else {
        0
    }
}

/// Unix epoch seconds via `clock_gettime(CLOCK_REALTIME)`.
pub fn realtime_now_secs() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut ts) } == 0 && ts.tv_sec >= 0 {
        ts.tv_sec as u64
    } else {
        0
    }
}

/// Generates 16 cryptographically random bytes via `getentropy(2)`.
pub fn random_bytes_16() -> Result<[u8; 16], HelperError> {
    let mut buf = [0u8; 16];
    // SAFETY: `buf` is writable for 16 bytes (well under `getentropy`'s 256-byte limit).
    if unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return Err(HelperError::internal(format!(
            "getentropy failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(buf)
}
