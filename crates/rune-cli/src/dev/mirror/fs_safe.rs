#![forbid(unsafe_code)]

//! Symlink-rejecting, traversal-checked filesystem helpers for `dev::mirror`.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::args::error_fmt;

#[cfg(unix)]
static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
const MAX_TEMP_ATTEMPTS: usize = 64;

#[cfg(windows)]
pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Returns `true` for symbolic links (and NTFS reparse points / directory junctions on Windows).
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cold]
#[inline(never)]
fn invalid_rel_path_err(posix_rel: &str, reason: &str) -> CliError {
    error_fmt(format_args!(
        "invalid relative mirror path {posix_rel:?}: {reason}"
    ))
}

#[cold]
#[inline(never)]
fn symlink_refused_err(path: &Path) -> CliError {
    error_fmt(format_args!(
        "refusing to follow symlink or reparse point {}",
        path.display()
    ))
}

#[cold]
#[inline(never)]
fn non_dir_err(path: &Path) -> CliError {
    error_fmt(format_args!(
        "{} must be a real directory (symlinks and non-directories are rejected)",
        path.display()
    ))
}

#[cold]
#[inline(never)]
fn non_file_err(path: &Path) -> CliError {
    error_fmt(format_args!(
        "{} must be a regular file (symlinks and directories are rejected)",
        path.display()
    ))
}

/// Validates a relative POSIX path and returns its normalized path segments.
///
/// Rejects empty strings, leading/trailing/empty slashes, `.` and `..`, backslashes, NUL bytes,
/// Windows drive/UNC prefixes, and any component other than `Component::Normal(_)`.
pub(crate) fn validate_posix_rel_segments(posix_rel: &str) -> Result<Vec<&str>, CliError> {
    if posix_rel.is_empty() {
        return Err(invalid_rel_path_err(posix_rel, "path must not be empty"));
    }
    if posix_rel.contains('\0') {
        return Err(invalid_rel_path_err(posix_rel, "contains NUL byte"));
    }
    if posix_rel.contains('\\') {
        return Err(invalid_rel_path_err(posix_rel, "contains backslash"));
    }
    if posix_rel.starts_with('/') || posix_rel.ends_with('/') {
        return Err(invalid_rel_path_err(
            posix_rel,
            "must be relative without leading or trailing slash",
        ));
    }

    let mut segments = Vec::new();
    for seg in posix_rel.split('/') {
        if seg.is_empty() {
            return Err(invalid_rel_path_err(posix_rel, "contains empty segment"));
        }
        if seg == "." || seg == ".." {
            return Err(invalid_rel_path_err(
                posix_rel,
                "contains forbidden traversal segment",
            ));
        }
        if has_windows_drive_prefix(seg) {
            return Err(invalid_rel_path_err(
                posix_rel,
                "contains Windows drive prefix",
            ));
        }
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(os)), None) if os == OsStr::new(seg) => {
                segments.push(seg);
            }
            _ => {
                return Err(invalid_rel_path_err(
                    posix_rel,
                    "contains non-normal path component",
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(invalid_rel_path_err(posix_rel, "path must not be empty"));
    }
    Ok(segments)
}

/// Joins a validated relative POSIX path onto `base`, rejecting traversal, backslashes, NUL bytes,
/// drive/root prefixes, and any component other than `Component::Normal(_)`.
pub(crate) fn checked_join_posix(base: &Path, posix_rel: &str) -> Result<PathBuf, CliError> {
    let segments = validate_posix_rel_segments(posix_rel)?;
    let mut path = base.to_path_buf();
    for seg in segments {
        path.push(seg);
    }
    Ok(path)
}

/// Verifies `dir` exists as a real non-symlink directory.
pub(crate) fn check_no_symlink_dir(dir: &Path) -> Result<(), CliError> {
    let meta = fs::symlink_metadata(dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to inspect directory {}: {err}",
            dir.display()
        ))
    })?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(non_dir_err(dir));
    }
    Ok(())
}

/// Ensures `dir` exists as a real non-symlink directory, creating it (mode `0o700` on Unix) if
/// absent and rejecting any existing symlink, reparse point, or non-directory at `dir`.
pub(crate) fn ensure_real_dir(dir: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(non_dir_err(dir));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir).map_err(|create_err| {
                error_fmt(format_args!(
                    "failed to create mirror {}: {create_err}",
                    dir.display()
                ))
            })?;
            check_no_symlink_dir(dir)
        }
        Err(err) => Err(error_fmt(format_args!(
            "failed to inspect mirror {}: {err}",
            dir.display()
        ))),
    }
}

#[derive(Clone, Copy)]
enum MissingDirPolicy {
    /// Create missing real subdirectories; reject non-directory collisions.
    Create,
    /// Stop and return `Ok(None)` if an intermediate directory is missing or is a non-symlink file.
    StopIfAbsent,
    /// Reject missing or non-directory segments with an error.
    RequireExisting,
}

/// Walks `dirs` inside `mirror_dir`, verifying `mirror_dir` and every traversed segment are real
/// non-symlink directories, handling missing or non-directory segments according to `policy`.
fn walk_mirror_dirs(
    mirror_dir: &Path,
    dirs: &[&str],
    policy: MissingDirPolicy,
) -> Result<Option<PathBuf>, CliError> {
    check_no_symlink_dir(mirror_dir)?;

    let mut cur = mirror_dir.to_path_buf();
    for seg in dirs {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(symlink_refused_err(&cur));
                }
                if !meta.file_type().is_dir() {
                    return match policy {
                        MissingDirPolicy::StopIfAbsent => Ok(None),
                        MissingDirPolicy::Create | MissingDirPolicy::RequireExisting => {
                            Err(non_dir_err(&cur))
                        }
                    };
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => match policy {
                MissingDirPolicy::StopIfAbsent => return Ok(None),
                MissingDirPolicy::RequireExisting => {
                    return Err(error_fmt(format_args!(
                        "failed to inspect {}: {err}",
                        cur.display()
                    )));
                }
                MissingDirPolicy::Create => match fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {
                        check_no_symlink_dir(&cur)?;
                    }
                    Err(create_err) => {
                        return Err(error_fmt(format_args!(
                            "failed to create {}: {create_err}",
                            cur.display()
                        )));
                    }
                },
            },
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "failed to inspect {}: {err}",
                    cur.display()
                )));
            }
        }
    }
    Ok(Some(cur))
}

fn split_validated_leaf<'a>(
    segments: &'a [&'a str],
    posix_rel: &str,
) -> Result<(&'a [&'a str], &'a str), CliError> {
    let (leaf, parents) = segments
        .split_last()
        .ok_or_else(|| invalid_rel_path_err(posix_rel, "path must not be empty"))?;
    Ok((parents, *leaf))
}

/// Validates `posix_rel` inside `mirror_dir`, creates missing real subdirectories along its parent
/// path while rejecting any symlink/reparse point or non-directory, and refuses a symlink or
/// directory at the leaf path.
pub(crate) fn prepare_mirror_write_path(
    mirror_dir: &Path,
    posix_rel: &str,
) -> Result<PathBuf, CliError> {
    let segments = validate_posix_rel_segments(posix_rel)?;
    let (parents, leaf) = split_validated_leaf(&segments, posix_rel)?;
    let mut cur = walk_mirror_dirs(mirror_dir, parents, MissingDirPolicy::Create)?
        .ok_or_else(|| non_dir_err(mirror_dir))?;
    cur.push(leaf);
    match fs::symlink_metadata(&cur) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(symlink_refused_err(&cur));
            }
            if !meta.file_type().is_file() {
                return Err(non_file_err(&cur));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(error_fmt(format_args!(
                "failed to inspect {}: {err}",
                cur.display()
            )));
        }
    }
    Ok(cur)
}

/// Validates `posix_rel` inside `mirror_dir` and removes the leaf file best-effort only if
/// `mirror_dir`, every intermediate parent directory, and the leaf itself are real non-symlink
/// entries. Path validation and symlink/reparse refusals remain hard errors; transient unlink
/// failures (such as a Windows sharing violation or read-only parent) are ignored.
pub(crate) fn remove_mirror_file_no_symlink(
    mirror_dir: &Path,
    posix_rel: &str,
) -> Result<(), CliError> {
    remove_mirror_file_no_symlink_with(mirror_dir, posix_rel, |p| fs::remove_file(p))
}

pub(crate) fn remove_mirror_file_no_symlink_with(
    mirror_dir: &Path,
    posix_rel: &str,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), CliError> {
    let Some(cur) = resolve_mirror_existing_file_no_symlink(mirror_dir, posix_rel)? else {
        return Ok(());
    };
    remove(&cur).ok();
    Ok(())
}

/// Resolves an existing regular file at `mirror_dir / posix_rel`, refusing any invalid path or
/// symlinked parent/leaf component. Returns `Ok(None)` when absent or when a non-symlink directory
/// occupies the leaf.
pub(crate) fn resolve_mirror_existing_file_no_symlink(
    mirror_dir: &Path,
    posix_rel: &str,
) -> Result<Option<PathBuf>, CliError> {
    let segments = validate_posix_rel_segments(posix_rel)?;
    let (parents, leaf) = split_validated_leaf(&segments, posix_rel)?;
    let Some(mut cur) = walk_mirror_dirs(mirror_dir, parents, MissingDirPolicy::StopIfAbsent)?
    else {
        return Ok(None);
    };
    cur.push(leaf);
    match fs::symlink_metadata(&cur) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(symlink_refused_err(&cur));
            }
            if !meta.file_type().is_file() {
                return Ok(None);
            }
            Ok(Some(cur))
        }
        Err(err) => Err(error_fmt(format_args!(
            "failed to inspect {}: {err}",
            cur.display()
        ))),
    }
}

/// Resolves a real non-symlink directory at `mirror_dir / posix_rel`, rejecting traversal and any
/// symlinked segment along the path.
pub(crate) fn resolve_mirror_dir_no_symlink(
    mirror_dir: &Path,
    posix_rel: &str,
) -> Result<PathBuf, CliError> {
    let segments = validate_posix_rel_segments(posix_rel)?;
    walk_mirror_dirs(mirror_dir, &segments, MissingDirPolicy::RequireExisting)?
        .ok_or_else(|| non_dir_err(mirror_dir))
}

/// Opens `path` read-only without following symlinks (`O_NOFOLLOW | O_NONBLOCK` on Unix,
/// `FILE_FLAG_OPEN_REPARSE_POINT` on Windows).
pub(crate) fn open_read_no_follow(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

pub(crate) fn is_symlink_open_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        let code = err.raw_os_error();
        if code == Some(libc::ELOOP) {
            return true;
        }
        #[cfg(target_os = "freebsd")]
        if code == Some(libc::EMLINK) {
            return true;
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

/// Reads `path` as a regular non-symlink file, returning `Ok(None)` if absent and `Err` if `path`
/// is a symlink, reparse point, or non-regular file.
pub(crate) fn read_regular_file_no_symlink(path: &Path) -> Result<Option<Vec<u8>>, CliError> {
    let mut file = match open_read_no_follow(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) if is_symlink_open_error(&err) => return Err(symlink_refused_err(path)),
        Err(err) => {
            #[cfg(windows)]
            if err.kind() == io::ErrorKind::PermissionDenied
                && fs::symlink_metadata(path)
                    .ok()
                    .is_some_and(|m| is_symlink_or_reparse(&m))
            {
                return Err(symlink_refused_err(path));
            }
            return Err(error_fmt(format_args!(
                "failed to open {}: {err}",
                path.display()
            )));
        }
    };
    let meta = file.metadata().map_err(|err| {
        error_fmt(format_args!(
            "failed to inspect {}: {err}",
            path.display()
        ))
    })?;
    if is_symlink_or_reparse(&meta) {
        return Err(symlink_refused_err(path));
    }
    if !meta.file_type().is_file() {
        return Err(non_file_err(path));
    }
    let prealloc = usize::try_from(meta.len().min(1024 * 1024)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(prealloc);
    file.read_to_end(&mut bytes).map_err(|err| {
        error_fmt(format_args!("failed to read {}: {err}", path.display()))
    })?;
    Ok(Some(bytes))
}

#[cfg(unix)]
fn temp_suffix_hex(pid: u32, seq: u64, attempt: usize) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;

    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&pid.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&attempt.to_le_bytes());
    hasher.update(&RandomState::new().hash_one(seq).to_le_bytes());
    hasher.update(&RandomState::new().hash_one(attempt).to_le_bytes());
    hasher.finalize().to_hex().as_str()[..16].to_owned()
}

/// Validates ownership and `0o700` permissions for a private per-UID temp cache directory.
#[cfg(any(unix, test))]
pub(crate) const fn validate_private_dir_metadata(
    is_symlink: bool,
    is_dir: bool,
    uid: u32,
    expected_uid: u32,
    mode: u32,
) -> Result<(), &'static str> {
    if is_symlink || !is_dir {
        return Err("is not a real directory");
    }
    if uid != expected_uid {
        return Err("is owned by a different user");
    }
    if (mode & 0o777) != 0o700 {
        return Err("must have 0700 permissions");
    }
    Ok(())
}

/// Determines the process's effective UID without `unsafe` by creating a short-lived `0o600`
/// `create_new` probe file under `temp_base` and reading `MetadataExt::uid()` from the open fd.
#[cfg(unix)]
fn probe_effective_uid(temp_base: &Path) -> Result<u32, CliError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let pid = std::process::id();
    for attempt in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let suffix = temp_suffix_hex(pid, seq, attempt);
        let probe = temp_base.join(format!(".rune-dev-uid-{pid}-{suffix}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&probe)
        {
            Ok(file) => {
                let uid = file.metadata().map(|m| m.uid());
                drop(file);
                fs::remove_file(&probe).ok();
                return uid.map_err(|err| {
                    error_fmt(format_args!(
                        "failed to inspect temp UID probe {}: {err}",
                        probe.display()
                    ))
                });
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "failed to create temp UID probe in {}: {err}",
                    temp_base.display()
                )));
            }
        }
    }
    Err(error_fmt(format_args!(
        "failed to allocate temp UID probe in {} after {MAX_TEMP_ATTEMPTS} attempts",
        temp_base.display()
    )))
}

#[cfg(unix)]
fn verify_private_owned_dir(path: &Path, expected_uid: u32) -> Result<(), CliError> {
    use std::os::unix::fs::MetadataExt;

    let meta = fs::symlink_metadata(path).map_err(|err| {
        error_fmt(format_args!(
            "failed to inspect {}: {err}",
            path.display()
        ))
    })?;
    validate_private_dir_metadata(
        meta.file_type().is_symlink(),
        meta.file_type().is_dir(),
        meta.uid(),
        expected_uid,
        meta.mode(),
    )
    .map_err(|reason| error_fmt(format_args!("{} {reason}", path.display())))
}

#[cfg(unix)]
fn ensure_private_owned_dir(path: &Path, expected_uid: u32) -> Result<(), CliError> {
    use std::os::unix::fs::DirBuilderExt;

    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => {
            return Err(error_fmt(format_args!(
                "failed to create {}: {err}",
                path.display()
            )));
        }
    }
    verify_private_owned_dir(path, expected_uid)
}

#[cfg(unix)]
pub(crate) fn private_temp_cache_root_with_attempts(
    temp_base: &Path,
    fallback_attempts: usize,
) -> Result<PathBuf, CliError> {
    use std::os::unix::fs::DirBuilderExt;

    let uid = probe_effective_uid(temp_base)?;
    let primary = temp_base.join(format!("rune-dev-{uid}"));
    let primary_err = match ensure_private_owned_dir(&primary, uid) {
        Ok(()) => return Ok(primary),
        Err(err) => err,
    };

    let pid = std::process::id();
    for attempt in 0..fallback_attempts {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let suffix = temp_suffix_hex(pid, seq, attempt);
        let candidate = temp_base.join(format!("rune-dev-{uid}-{pid}-{suffix}"));
        match DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => {
                if verify_private_owned_dir(&candidate, uid).is_ok() {
                    return Ok(candidate);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "refusing compromised cache dir {} ({}); fallback creation failed: {err}",
                    primary.display(),
                    primary_err.message
                )));
            }
        }
    }
    Err(error_fmt(format_args!(
        "refusing compromised cache dir {} ({}); could not allocate private fallback directory in {}",
        primary.display(),
        primary_err.message,
        temp_base.display()
    )))
}

/// Returns a verified per-UID `0o700` cache directory under `temp_base` on Unix (refusing with an
/// error if neither `rune-dev-<uid>` nor a fresh unique `0o700` fallback can be verified), or
/// `temp_base/rune-dev` on non-Unix platforms.
pub(crate) fn private_temp_cache_root(temp_base: &Path) -> Result<PathBuf, CliError> {
    #[cfg(unix)]
    {
        private_temp_cache_root_with_attempts(temp_base, MAX_TEMP_ATTEMPTS)
    }
    #[cfg(not(unix))]
    {
        Ok(temp_base.join("rune-dev"))
    }
}
