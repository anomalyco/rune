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
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or_else(|| budget_total_err_cold(self.limit))?;
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn budget_total_err_cold(limit: u64) -> String {
    format!("total bundle read exceeded byte budget of {limit} bytes")
}

/// `failed to {verb} {path}: {err}` for rare I/O failures, outlined off the happy path.
#[cold]
#[inline(never)]
fn io_err_cold(verb: &str, path: &Path, err: &io::Error) -> String {
    format!("failed to {verb} {}: {err}", path.display())
}

#[cold]
#[inline(never)]
fn open_write_err_cold(path: &Path, err: &io::Error) -> String {
    format!("failed to open {} for writing: {err}", path.display())
}

#[cold]
#[inline(never)]
fn not_real_dir_err_cold(path: &Path) -> String {
    format!(
        "{} must be a real directory (symlinks and junctions are rejected)",
        path.display()
    )
}

#[cold]
#[inline(never)]
fn not_regular_file_err_cold(path: &Path) -> String {
    format!(
        "{} must be a regular file (symlinks are rejected)",
        path.display()
    )
}

#[cold]
#[inline(never)]
fn refuse_overwrite_err_cold(path: &Path) -> String {
    format!(
        "refusing to overwrite symlink or non-file {}",
        path.display()
    )
}

#[cold]
#[inline(never)]
fn not_utf8_err_cold(path: &Path, err: &std::string::FromUtf8Error) -> String {
    format!("{} is not valid UTF-8: {err}", path.display())
}

#[cold]
#[inline(never)]
fn budget_left_err_cold(path: &Path, rem: u64, limit: u64) -> String {
    format!(
        "{} exceeds remaining bundle byte budget ({rem} of {limit} bytes left)",
        path.display()
    )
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
    let meta =
        fs::symlink_metadata(path).map_err(|e| io_err_cold("stat directory", path, &e))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(not_real_dir_err_cold(path));
    }
    Ok(())
}

/// Verifies every directory segment inside `root/<rel>` (plus `root` itself) is a real
/// non-symlink directory, and that the leaf path (if present) is a regular non-symlink file.
pub fn check_no_symlink_within(root: &Path, rel_posix: &str) -> Result<PathBuf, String> {
    check_no_symlink_dir(root)?;
    let mut segments = rel_posix.split('/').filter(|s| !s.is_empty()).peekable();
    if segments.peek().is_none() {
        return Err("relative path must not be empty".to_owned());
    }
    let mut cur = root.to_path_buf();
    while let Some(seg) = segments.next() {
        cur.push(seg);
        let is_leaf = segments.peek().is_none();
        let meta = fs::symlink_metadata(&cur).map_err(|e| io_err_cold("stat", &cur, &e))?;
        if is_symlink_or_reparse(&meta) {
            return Err(invalid(format_args!(
                "{} must not be a symlink or junction",
                cur.display()
            )));
        }
        if is_leaf {
            if !meta.file_type().is_file() {
                return Err(invalid(format_args!("{} must be a regular file", cur.display())));
            }
        } else if !meta.file_type().is_dir() {
            return Err(invalid(format_args!("{} must be a directory", cur.display())));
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
                return Err(not_real_dir_err_cold(root));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root).map_err(|e| io_err_cold("create", root, &e))?;
            check_no_symlink_dir(root)?;
        }
        Err(err) => {
            return Err(io_err_cold("stat", root, &err));
        }
    }

    let mut cur = root.to_path_buf();
    for seg in rel_dir_posix.split('/').filter(|s| !s.is_empty()) {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(invalid(format_args!(
                        "refusing to traverse non-directory or symlink {}",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::create_dir(&cur) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {
                    check_no_symlink_dir(&cur)?;
                }
                Err(create_err) => {
                    return Err(io_err_cold("create", &cur, &create_err));
                }
            },
            Err(err) => {
                return Err(io_err_cold("stat", &cur, &err));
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
        return Err(invalid(format_args!(
            "{} size {} bytes exceeds limit {limit}",
            path.display(),
            meta.len()
        )));
    }
    let prealloc = usize::try_from(meta.len().min(1024 * 1024)).unwrap_or(0);
    let mut buf = Vec::with_capacity(prealloc);
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| io_err_cold("read", path, &e))?;
    let actual = u64::try_from(buf.len()).unwrap_or(u64::MAX);
    if actual > limit {
        return Err(invalid(format_args!(
            "{} exceeded read limit of {limit} bytes",
            path.display()
        )));
    }
    Ok(buf)
}

/// Reads a regular non-symlink file with `O_NOFOLLOW` and `Read::take(limit + 1)` so a racing
/// writer growing the file after `metadata()` cannot cause unbounded allocation.
pub fn read_file_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = open_read_no_follow(path).map_err(|e| {
        if is_symlink_open_error(&e) || is_non_regular_open_error(&e) {
            return not_regular_file_err_cold(path);
        }
        #[cfg(windows)]
        if e.kind() == io::ErrorKind::PermissionDenied
            && fs::symlink_metadata(path)
                .ok()
                .is_some_and(|m| is_symlink_or_reparse(&m) || !m.file_type().is_file())
        {
            return not_regular_file_err_cold(path);
        }
        io_err_cold("open", path, &e)
    })?;
    let meta = file
        .metadata()
        .map_err(|e| io_err_cold("stat open", path, &e))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(not_regular_file_err_cold(path));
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
            budget_left_err_cold(path, rem, budget.limit())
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
            return Err(io_err_cold("open", path, &e));
        }
        Err(e) => return Err(io_err_cold("open", path, &e)),
    };
    let meta = file
        .metadata()
        .map_err(|e| io_err_cold("stat open", path, &e))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Ok(None);
    }
    let rem = budget.remaining();
    let cap = single_limit.min(rem);
    let bytes = read_open_file_with_meta(path, file, &meta, cap).map_err(|err| {
        if rem < single_limit && err.contains("limit") {
            budget_left_err_cold(path, rem, budget.limit())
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
    String::from_utf8(bytes).map_err(|e| not_utf8_err_cold(path, &e))
}

/// Reads a UTF-8 regular non-symlink file capped by both `single_limit` and `budget`.
pub fn read_string_with_budget(
    path: &Path,
    single_limit: u64,
    budget: &mut ByteBudget,
) -> Result<String, String> {
    let bytes = read_file_with_budget(path, single_limit, budget)?;
    String::from_utf8(bytes).map_err(|e| not_utf8_err_cold(path, &e))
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
        .map_err(|e| not_utf8_err_cold(path, &e))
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
        #[cfg(windows)]
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            if fs::symlink_metadata(path)
                .ok()
                .is_some_and(|m| is_symlink_or_reparse(&m) || !m.file_type().is_file())
            {
                return Err(refuse_overwrite_err_cold(path));
            }
            return Err(open_write_err_cold(path, &err));
        }
        Err(err) => return Err(open_write_err_cold(path, &err)),
    };
    file.write_all(bytes)
        .map_err(|e| io_err_cold("write", path, &e))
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
            refuse_overwrite_err_cold(path)
        } else {
            open_write_err_cold(path, &e)
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|e| io_err_cold("stat", path, &e))?;
    if !meta.file_type().is_file() {
        return Err(refuse_overwrite_err_cold(path));
    }
    file.set_len(0)
        .map_err(|e| io_err_cold("truncate", path, &e))?;
    Ok(file)
}

#[cfg(windows)]
fn open_existing_regular_for_write(path: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;

    let mut opts = OpenOptions::new();
    opts.write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_WRITE | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = opts.open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::IsADirectory
            || (e.kind() == io::ErrorKind::PermissionDenied
                && fs::symlink_metadata(path)
                    .ok()
                    .is_some_and(|m| is_symlink_or_reparse(&m) || !m.file_type().is_file()))
        {
            refuse_overwrite_err_cold(path)
        } else {
            open_write_err_cold(path, &e)
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|e| io_err_cold("stat", path, &e))?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(refuse_overwrite_err_cold(path));
    }
    file.set_len(0)
        .map_err(|e| io_err_cold("truncate", path, &e))?;
    Ok(file)
}

#[cfg(all(not(unix), not(windows)))]
fn open_existing_regular_for_write(path: &Path) -> Result<File, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
                return Err(refuse_overwrite_err_cold(path));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(io_err_cold("stat", path, &err)),
    }
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| open_write_err_cold(path, &e))
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
