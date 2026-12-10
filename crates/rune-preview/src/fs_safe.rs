#![forbid(unsafe_code)]

//! Safe, symlink-rejecting, TOCTOU-bounded filesystem helpers with a running bundle byte budget.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Tracks remaining readable bytes across an entire preview bundle load/verify pass so
/// callers cannot allocate `MAX_ASSETS * MAX_SINGLE_ASSET_BYTES` before hitting the bundle cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteBudget {
    limit: u64,
    remaining: u64,
}

impl ByteBudget {
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            remaining: limit,
        }
    }

    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    pub fn consume(&mut self, bytes: u64) -> Result<(), String> {
        self.remaining = self.remaining.checked_sub(bytes).ok_or_else(|| {
            format!(
                "total bundle read exceeded byte budget of {} bytes",
                self.limit
            )
        })?;
        Ok(())
    }
}

/// Returns `true` for symbolic links (and NTFS reparse points / directory junctions on Windows).
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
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

/// Verifies `path` exists as a real non-symlink directory.
pub fn check_no_symlink_dir(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat directory {}: {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(format!(
            "{} must be a real directory (symlinks and junctions are rejected)",
            path.display()
        ));
    }
    Ok(())
}

/// Verifies every directory segment inside `root/<rel>` (plus `root` itself) is a real
/// non-symlink directory, and that the leaf path (if present) is a regular non-symlink file.
pub fn check_no_symlink_within(root: &Path, rel_posix: &str) -> Result<PathBuf, String> {
    check_no_symlink_dir(root)?;
    let segments: Vec<&str> = rel_posix.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err("relative path must not be empty".to_owned());
    }
    let mut cur = root.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cur.push(seg);
        let is_leaf = idx + 1 == segments.len();
        let meta = fs::symlink_metadata(&cur)
            .map_err(|e| format!("failed to stat {}: {e}", cur.display()))?;
        if is_symlink_or_reparse(&meta) {
            return Err(format!(
                "{} must not be a symlink or junction",
                cur.display()
            ));
        }
        if is_leaf {
            if !meta.file_type().is_file() {
                return Err(format!("{} must be a regular file", cur.display()));
            }
        } else if !meta.file_type().is_dir() {
            return Err(format!("{} must be a directory", cur.display()));
        }
    }
    Ok(cur)
}

/// Creates missing subdirectories along `rel_dir_posix` inside `root`, rejecting any existing
/// symlink or non-directory component at every step.
pub fn ensure_dir_no_symlink(root: &Path, rel_dir_posix: &str) -> Result<PathBuf, String> {
    match fs::symlink_metadata(root) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(format!(
                    "{} must be a real directory (symlinks and junctions are rejected)",
                    root.display()
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root)
                .map_err(|e| format!("failed to create {}: {e}", root.display()))?;
            check_no_symlink_dir(root)?;
        }
        Err(err) => {
            return Err(format!("failed to stat {}: {err}", root.display()));
        }
    }

    let mut cur = root.to_path_buf();
    for seg in rel_dir_posix.split('/').filter(|s| !s.is_empty()) {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(format!(
                        "refusing to traverse non-directory or symlink {}",
                        cur.display()
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::create_dir(&cur) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {
                    check_no_symlink_dir(&cur)?;
                }
                Err(create_err) => {
                    return Err(format!("failed to create {}: {create_err}", cur.display()));
                }
            },
            Err(err) => {
                return Err(format!("failed to stat {}: {err}", cur.display()));
            }
        }
    }
    Ok(cur)
}

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Opens `path` read-only without following symlinks (`O_NOFOLLOW | O_NONBLOCK` on Unix,
/// `FILE_FLAG_OPEN_REPARSE_POINT` on Windows).
pub fn open_read_no_follow(path: &Path) -> io::Result<File> {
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

fn is_symlink_open_error(err: &io::Error) -> bool {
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

fn is_non_regular_open_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(err.raw_os_error(), Some(libc::ENXIO | libc::EOPNOTSUPP))
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

fn read_open_file_with_meta(
    path: &Path,
    file: File,
    meta: &fs::Metadata,
    limit: u64,
) -> Result<Vec<u8>, String> {
    if meta.len() > limit {
        return Err(format!(
            "{} size {} bytes exceeds limit {limit}",
            path.display(),
            meta.len()
        ));
    }
    let prealloc = usize::try_from(meta.len().min(1024 * 1024)).unwrap_or(0);
    let mut buf = Vec::with_capacity(prealloc);
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let actual = u64::try_from(buf.len()).unwrap_or(u64::MAX);
    if actual > limit {
        return Err(format!(
            "{} exceeded read limit of {limit} bytes",
            path.display()
        ));
    }
    Ok(buf)
}

/// Reads a regular non-symlink file with `O_NOFOLLOW` and `Read::take(limit + 1)` so a racing
/// writer growing the file after `metadata()` cannot cause unbounded allocation.
pub fn read_file_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = open_read_no_follow(path).map_err(|e| {
        if is_symlink_open_error(&e) || is_non_regular_open_error(&e) {
            return format!(
                "{} must be a regular file (symlinks are rejected)",
                path.display()
            );
        }
        #[cfg(windows)]
        if e.kind() == io::ErrorKind::PermissionDenied
            && fs::symlink_metadata(path)
                .ok()
                .is_some_and(|m| is_symlink_or_reparse(&m) || !m.file_type().is_file())
        {
            return format!(
                "{} must be a regular file (symlinks are rejected)",
                path.display()
            );
        }
        format!("failed to open {}: {e}", path.display())
    })?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat open {}: {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(format!(
            "{} must be a regular file (symlinks are rejected)",
            path.display()
        ));
    }
    read_open_file_with_meta(path, file, &meta, limit)
}

/// Reads a regular non-symlink file capped by both `single_limit` and the remaining `budget`.
pub fn read_file_with_budget(
    path: &Path,
    single_limit: u64,
    budget: &mut ByteBudget,
) -> Result<Vec<u8>, String> {
    let rem = budget.remaining();
    let cap = single_limit.min(rem);
    let bytes = read_file_bounded(path, cap).map_err(|err| {
        if rem < single_limit && err.contains("limit") {
            format!(
                "{} exceeds remaining bundle byte budget ({rem} of {} bytes left)",
                path.display(),
                budget.limit()
            )
        } else {
            err
        }
    })?;
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    budget.consume(len)?;
    Ok(bytes)
}

/// Attempts to read `path` as a regular non-symlink file capped by `single_limit` and `budget`.
///
/// Returns `Ok(None)` in a single open syscall when `path` is absent or is a symlink, reparse
/// point, or non-regular file (such as a directory).
pub fn try_read_file_with_budget(
    path: &Path,
    single_limit: u64,
    budget: &mut ByteBudget,
) -> Result<Option<Vec<u8>>, String> {
    let file = match open_read_no_follow(path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                || is_symlink_open_error(&e)
                || is_non_regular_open_error(&e) =>
        {
            return Ok(None);
        }
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if fs::symlink_metadata(path)
                .ok()
                .is_some_and(|m| is_symlink_or_reparse(&m) || !m.file_type().is_file())
            {
                return Ok(None);
            }
            return Err(format!("failed to open {}: {e}", path.display()));
        }
        Err(e) => return Err(format!("failed to open {}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat open {}: {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Ok(None);
    }
    let rem = budget.remaining();
    let cap = single_limit.min(rem);
    let bytes = read_open_file_with_meta(path, file, &meta, cap).map_err(|err| {
        if rem < single_limit && err.contains("limit") {
            format!(
                "{} exceeds remaining bundle byte budget ({rem} of {} bytes left)",
                path.display(),
                budget.limit()
            )
        } else {
            err
        }
    })?;
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    budget.consume(len)?;
    Ok(Some(bytes))
}

/// Reads a UTF-8 regular non-symlink file capped at `limit` bytes.
pub fn read_string_bounded(path: &Path, limit: u64) -> Result<String, String> {
    let bytes = read_file_bounded(path, limit)?;
    String::from_utf8(bytes).map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

/// Reads a UTF-8 regular non-symlink file capped by both `single_limit` and `budget`.
pub fn read_string_with_budget(
    path: &Path,
    single_limit: u64,
    budget: &mut ByteBudget,
) -> Result<String, String> {
    let bytes = read_file_with_budget(path, single_limit, budget)?;
    String::from_utf8(bytes).map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

/// Attempts to read `path` as a UTF-8 regular non-symlink file capped by `single_limit` and
/// `budget`, returning `Ok(None)` when absent or not a regular non-symlink file.
pub fn try_read_string_with_budget(
    path: &Path,
    single_limit: u64,
    budget: &mut ByteBudget,
) -> Result<Option<String>, String> {
    let Some(bytes) = try_read_file_with_budget(path, single_limit, budget)? else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

/// Writes `bytes` to `path`, refusing to overwrite an existing symlink, junction, or non-file.
pub fn write_file_no_symlink(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut create_opts = OpenOptions::new();
    create_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        create_opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        create_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = match create_opts.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            open_existing_regular_for_write(path)?
        }
        Err(err) => {
            return Err(format!(
                "failed to open {} for writing: {err}",
                path.display()
            ));
        }
    };
    file.write_all(bytes)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

#[cfg(unix)]
fn open_existing_regular_for_write(path: &Path) -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = OpenOptions::new();
    opts.write(true).create(true);
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = opts.open(path).map_err(|e| {
        if is_symlink_open_error(&e)
            || is_non_regular_open_error(&e)
            || e.kind() == io::ErrorKind::IsADirectory
        {
            format!(
                "refusing to overwrite symlink or non-file {}",
                path.display()
            )
        } else {
            format!("failed to open {} for writing: {e}", path.display())
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "refusing to overwrite symlink or non-file {}",
            path.display()
        ));
    }
    file.set_len(0)
        .map_err(|e| format!("failed to truncate {}: {e}", path.display()))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_existing_regular_for_write(path: &Path) -> Result<File, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
                return Err(format!(
                    "refusing to overwrite symlink or non-file {}",
                    path.display()
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("failed to stat {}: {err}", path.display()));
        }
    }
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("failed to open {} for writing: {e}", path.display()))
}
