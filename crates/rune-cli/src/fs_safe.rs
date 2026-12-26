#![forbid(unsafe_code)]

//! Symlink-safe, depth-bounded filesystem walkers and private temporary directory helpers shared
//! across `rune-cli` subcommands.

use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder};
use std::hash::BuildHasher;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::args::error_fmt;

pub(crate) use rune_preview::fs_safe::is_symlink_or_reparse;

/// Maximum directory nesting depth walked by iterative `rune-cli` directory traversals.
pub(crate) const MAX_WALK_DEPTH: usize = 64;

const MAX_TEMP_DIR_ATTEMPTS: u32 = 32;
static PRIVATE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns `true` when `path` exists as a real non-symlink directory, using `std`'s
/// `FileType::is_symlink()` rule so Windows OneDrive/dedup reparse points are not misclassified.
pub(crate) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
}

/// Returns `true` when `entry` is a real non-symlink directory, using `std`'s
/// `FileType::is_symlink()` rule so Windows OneDrive/dedup reparse points are not misclassified.
pub(crate) fn entry_is_real_dir(entry: &fs::DirEntry) -> bool {
    entry
        .file_type()
        .is_ok_and(|ft| !ft.is_symlink() && ft.is_dir())
}

/// Returns symlink-free metadata for `path`, rejecting symlinks (via `std`'s
/// `FileType::is_symlink()`, which covers symlinks and junctions on Windows without rejecting
/// OneDrive Files-On-Demand placeholders or dedup files) and unsupported special files.
pub(crate) fn non_symlink_metadata(path: &Path) -> Result<fs::Metadata, CliError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| error_fmt(format_args!("failed to stat {}: {err}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(error_fmt(format_args!(
            "refusing symlink at {}",
            path.display()
        )));
    }
    if !meta.is_file() && !meta.is_dir() {
        return Err(error_fmt(format_args!(
            "refusing unsupported special file at {} (expected regular file or directory)",
            path.display()
        )));
    }
    Ok(meta)
}

/// Stricter bundle-staging variant of [`non_symlink_metadata`] that also rejects any Windows
/// reparse point (`FILE_ATTRIBUTE_REPARSE_POINT`, `0x0400`), preserving `bundle/archive.rs`'s
/// existing staging contract.
pub(crate) fn non_reparse_metadata(path: &Path) -> Result<fs::Metadata, CliError> {
    let meta = non_symlink_metadata(path)?;
    if is_symlink_or_reparse(&meta) {
        return Err(error_fmt(format_args!(
            "refusing reparse point at {}",
            path.display()
        )));
    }
    Ok(meta)
}

/// Walks a regular file or directory tree iteratively up to [`MAX_WALK_DEPTH`] levels.
///
/// Resolves `root` once via [`fs::metadata`] (so caller-supplied symlinked roots work), then
/// rejects any in-tree symlink or special file via [`non_symlink_metadata`].
///
/// Visits entries in deterministic lexical order per directory and invokes `on_file` for each
/// regular file until `on_file` returns `Ok(ControlFlow::Break(()))`.
pub(crate) fn walk_regular_files<F>(root: &Path, mut on_file: F) -> Result<(), CliError>
where
    F: FnMut(PathBuf, &fs::Metadata) -> Result<ControlFlow<()>, CliError>,
{
    let root_meta = fs::metadata(root)
        .map_err(|err| error_fmt(format_args!("failed to stat {}: {err}", root.display())))?;
    if root_meta.is_file() {
        return match on_file(root.to_path_buf(), &root_meta)? {
            ControlFlow::Continue(()) | ControlFlow::Break(()) => Ok(()),
        };
    }
    if !root_meta.is_dir() {
        return Err(error_fmt(format_args!(
            "refusing unsupported special file at {} (expected regular file or directory)",
            root.display()
        )));
    }
    walk_dir_worklist(root, non_symlink_metadata, &mut on_file)
}

/// Walks a directory tree iteratively up to [`MAX_WALK_DEPTH`] levels.
///
/// Resolves `root` once via [`fs::metadata`] (requiring a directory), then rejects any in-tree
/// symlink or special file at every depth via [`non_symlink_metadata`].
pub(crate) fn walk_dir_regular_files<F>(root: &Path, mut on_file: F) -> Result<(), CliError>
where
    F: FnMut(PathBuf, &fs::Metadata) -> Result<ControlFlow<()>, CliError>,
{
    let root_meta = fs::metadata(root)
        .map_err(|err| error_fmt(format_args!("failed to stat {}: {err}", root.display())))?;
    if !root_meta.is_dir() {
        return Err(error_fmt(format_args!(
            "expected directory at {}",
            root.display()
        )));
    }
    walk_dir_worklist(root, non_symlink_metadata, &mut on_file)
}

/// Bundle-staging variant of [`walk_dir_regular_files`] that validates every descendant with
/// [`non_reparse_metadata`] (preserving `bundle/archive.rs`'s `0x0400` reparse-point check).
pub(crate) fn walk_dir_non_reparse_files<F>(root: &Path, mut on_file: F) -> Result<(), CliError>
where
    F: FnMut(PathBuf, &fs::Metadata) -> Result<ControlFlow<()>, CliError>,
{
    let root_meta = fs::metadata(root)
        .map_err(|err| error_fmt(format_args!("failed to stat {}: {err}", root.display())))?;
    if !root_meta.is_dir() {
        return Err(error_fmt(format_args!(
            "expected directory at {}",
            root.display()
        )));
    }
    walk_dir_worklist(root, non_reparse_metadata, &mut on_file)
}

fn walk_dir_worklist<F>(
    root: &Path,
    check_meta: fn(&Path) -> Result<fs::Metadata, CliError>,
    on_file: &mut F,
) -> Result<(), CliError>
where
    F: FnMut(PathBuf, &fs::Metadata) -> Result<ControlFlow<()>, CliError>,
{
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let mut children = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|err| {
            error_fmt(format_args!(
                "failed to read directory {}: {err}",
                dir.display()
            ))
        })? {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to enumerate {}: {err}", dir.display()))
            })?;
            children.push(entry.path());
        }
        rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);

        let mut subdirs = Vec::new();
        for child in children {
            let meta = check_meta(&child)?;
            if meta.is_dir() {
                if depth >= MAX_WALK_DEPTH {
                    return Err(error_fmt(format_args!(
                        "directory nesting exceeds maximum depth {MAX_WALK_DEPTH} at {}",
                        child.display()
                    )));
                }
                subdirs.push(child);
            } else if on_file(child, &meta)?.is_break() {
                return Ok(());
            }
        }
        // Push subdirs in reverse so the LIFO worklist visits them in ascending lexical order.
        for subdir in subdirs.into_iter().rev() {
            stack.push((subdir, depth + 1));
        }
    }
    Ok(())
}

/// Creates an unpredictable private temporary directory atomically (`DirBuilder::create`, mode
/// `0o700` on Unix) under `std::env::temp_dir()`.
pub(crate) fn create_private_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for attempt in 0..MAX_TEMP_DIR_ATTEMPTS {
        let seq = PRIVATE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut hasher = rune_core::blake3::Hasher::new();
        hasher.update(prefix.as_bytes());
        hasher.update(&pid.to_le_bytes());
        hasher.update(&seq.to_le_bytes());
        hasher.update(&attempt.to_le_bytes());
        hasher.update(&RandomState::new().hash_one(seq).to_le_bytes());
        hasher.update(&RandomState::new().hash_one(attempt).to_le_bytes());
        let hex = hasher.finalize().to_hex();
        let suffix = &hex.as_str()[..16];
        let dir = base.join(format!("{prefix}-{pid}-{suffix}"));

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("could not create unique {prefix} temporary directory"),
    ))
}

/// Owned private temporary directory created with mode `0o700` on Unix and removed on [`Drop`].
pub(crate) struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    pub(crate) fn new(prefix: &str) -> io::Result<Self> {
        create_private_temp_dir(prefix).map(Self)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}
