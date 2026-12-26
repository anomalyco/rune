//! Private `%TEMP%` staging and reparse-safe sweep helpers for Windows `--uninstall`.
//!
//! Kept OS-agnostic (with Windows `FILE_ATTRIBUTE_REPARSE_POINT` / `FILE_FLAG_OPEN_REPARSE_POINT`
//! hardening enabled under `#[cfg(windows)]`) so unit tests run directly on Linux/macOS CI as well
//! as Windows.

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::BuildHasher as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const UNINSTALL_TEMP_PREFIX: &str = "rune-uninstall-";
const MAX_TEMP_DIR_ATTEMPTS: u32 = 32;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

static HELPER_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Validates that `name` is a single plain Windows filename with no path separators, drive
/// prefixes, traversal components, control characters, or trailing dots/spaces.
pub(crate) fn validate_plain_filename(label: &str, name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(['.', ' '])
        || name.bytes().any(|b| {
            b < 0x20
                || matches!(
                    b,
                    b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
                )
        })
    {
        return Err(format!("invalid {label} filename {name:?}"));
    }
    Ok(())
}

/// Staged paths for the detached `--uninstall-cleanup` helper inside its private `%TEMP%` subdir.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StagedUninstallHelper {
    pub(crate) dir: PathBuf,
    pub(crate) exe: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) companion_dll: Option<PathBuf>,
}

/// RAII cleanup guard removing a newly staged helper directory if copy or spawn fails before
/// [`TempHelperDirGuard::disarm`] is called.
#[derive(Debug)]
pub(crate) struct TempHelperDirGuard(Option<PathBuf>);

impl TempHelperDirGuard {
    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempHelperDirGuard {
    fn drop(&mut self) {
        if let Some(ref dir) = self.0 {
            remove_temp_helper_dir(dir);
        }
    }
}

/// Parsed temp-directory entry created by current or legacy Windows self-uninstall runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TempUninstallerEntry {
    /// Current private directory layout: `rune-uninstall-<pid>-<hex>`.
    Dir { pid: u32 },
    /// Legacy flat file layout: `rune-uninstall-<pid>.{exe,dll}`.
    LegacyFile { pid: u32 },
}

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn random_hex_suffix(pid: u32, attempt: u32) -> String {
    let seq = HELPER_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let hi = RandomState::new().hash_one((pid, seq, attempt, 0u8));
    let lo = RandomState::new().hash_one((pid, seq, attempt, 1u8));
    format!("{hi:016x}{lo:016x}")
}

fn create_private_helper_dir(temp_dir: &Path, pid: u32) -> Result<PathBuf, String> {
    for attempt in 0..MAX_TEMP_DIR_ATTEMPTS {
        let suffix = random_hex_suffix(pid, attempt);
        let dir = temp_dir.join(format!("{UNINSTALL_TEMP_PREFIX}{pid}-{suffix}"));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "creating private uninstall temp dir {}: {e}",
                    dir.display()
                ));
            }
        }
    }
    Err(format!(
        "could not allocate unique uninstall temp directory after {MAX_TEMP_DIR_ATTEMPTS} tries"
    ))
}

fn copy_regular_file_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    let mut src_opts = OpenOptions::new();
    src_opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        src_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    {
        let pre_meta = fs::symlink_metadata(src)?;
        if is_reparse_or_symlink(&pre_meta) || !pre_meta.is_file() {
            return Err(io::Error::other(
                "source is not a regular file or is a symlink",
            ));
        }
    }
    let mut src_file = src_opts.open(src)?;
    let src_meta = src_file.metadata()?;
    if is_reparse_or_symlink(&src_meta) || !src_meta.is_file() {
        return Err(io::Error::other(
            "source is not a regular file or is a reparse point",
        ));
    }

    let mut dst_opts = OpenOptions::new();
    dst_opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        dst_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        dst_opts.mode(0o700);
    }
    let mut dst_file = dst_opts.open(dst)?;
    io::copy(&mut src_file, &mut dst_file)?;
    io::Write::flush(&mut dst_file)?;
    Ok(())
}

/// Allocates an exclusive, randomly named private subdirectory under `temp_dir`, copies `src_exe`
/// into it with `create_new(true)` preserving its validated plain filename, and copies optional
/// `companion_dll` from `src_root` preserving its validated original filename.
///
/// The returned [`TempHelperDirGuard`] removes the private directory automatically on drop unless
/// the caller calls [`TempHelperDirGuard::disarm`] after spawning the helper process.
pub(crate) fn stage_uninstall_helper(
    temp_dir: &Path,
    pid: u32,
    src_exe: &Path,
    fallback_exe_name: &str,
    src_root: &Path,
    companion_dll: Option<&str>,
) -> Result<(StagedUninstallHelper, TempHelperDirGuard), String> {
    let exe_name = src_exe
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| validate_plain_filename("exe", n).is_ok())
        .unwrap_or(fallback_exe_name);
    validate_plain_filename("exe", exe_name)?;
    if let Some(dll_name) = companion_dll {
        validate_plain_filename("companion_dll", dll_name)?;
        if exe_name.eq_ignore_ascii_case(dll_name) {
            return Err(format!(
                "companion_dll {dll_name:?} collides with executable filename {exe_name:?}"
            ));
        }
    }

    let dir = create_private_helper_dir(temp_dir, pid)?;
    let guard = TempHelperDirGuard(Some(dir.clone()));

    let helper_exe = dir.join(exe_name);
    copy_regular_file_exclusive(src_exe, &helper_exe)
        .map_err(|e| format!("copying uninstaller to {}: {e}", helper_exe.display()))?;

    let staged_dll = match companion_dll {
        Some(dll_name) => {
            let src_dll = src_root.join(dll_name);
            match fs::symlink_metadata(&src_dll) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => {
                    return Err(format!(
                        "inspecting companion library {}: {e}",
                        src_dll.display()
                    ));
                }
                Ok(meta) if is_reparse_or_symlink(&meta) || !meta.is_file() => {
                    return Err(format!(
                        "refusing non-regular or reparse companion library {}",
                        src_dll.display()
                    ));
                }
                Ok(_) => {
                    let helper_dll = dir.join(dll_name);
                    copy_regular_file_exclusive(&src_dll, &helper_dll).map_err(|e| {
                        format!(
                            "copying companion library to {}: {e}",
                            helper_dll.display()
                        )
                    })?;
                    Some(helper_dll)
                }
            }
        }
        None => None,
    };

    Ok((
        StagedUninstallHelper {
            dir,
            exe: helper_exe,
            companion_dll: staged_dll,
        },
        guard,
    ))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    s.is_char_boundary(len)
        .then(|| s[..len].eq_ignore_ascii_case(prefix).then_some(&s[len..]))
        .flatten()
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    s.is_char_boundary(start)
        .then(|| {
            s[start..]
                .eq_ignore_ascii_case(suffix)
                .then_some(&s[..start])
        })
        .flatten()
}

/// Parses an entry name directly under `%TEMP%` created by `--uninstall`.
pub(crate) fn parse_temp_uninstaller_entry(name: &str) -> Option<TempUninstallerEntry> {
    let rest = strip_prefix_ci(name, UNINSTALL_TEMP_PREFIX)?;
    if let Some(pid_str) = strip_suffix_ci(rest, ".exe").or_else(|| strip_suffix_ci(rest, ".dll")) {
        let pid = pid_str.parse::<u32>().ok().filter(|&p| p != 0)?;
        return Some(TempUninstallerEntry::LegacyFile { pid });
    }
    let (pid_str, suffix) = rest.split_once('-')?;
    let pid = pid_str.parse::<u32>().ok().filter(|&p| p != 0)?;
    if (16..=64).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(TempUninstallerEntry::Dir { pid });
    }
    None
}

/// Non-recursively removes a private uninstall helper directory only when both the directory and
/// every child inside it are plain non-reparse entries (zero symlinks, junctions, or subdirs).
pub(crate) fn remove_temp_helper_dir(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut exes = Vec::new();
    let mut others = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let path = entry.path();
        let Ok(m) = fs::symlink_metadata(&path) else {
            return false;
        };
        if is_reparse_or_symlink(&m) || !m.is_file() {
            return false;
        }
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if is_exe {
            exes.push(path);
        } else {
            others.push(path);
        }
    }
    // Remove `.exe` images first so a live concurrent helper fails deletion immediately before any
    // companion DLL is unlinked.
    for path in exes.into_iter().chain(others) {
        if fs::remove_file(&path).is_err() {
            return false;
        }
    }
    fs::remove_dir(dir).is_ok()
}

fn paths_match(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        super::scheme::same_path(a, b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Sweeps dead `%TEMP%\rune-uninstall-<pid>-<hex>` helper directories and legacy flat
/// `%TEMP%\rune-uninstall-<pid>.{exe,dll}` files without following symlinks or reparse points.
pub(crate) fn sweep_dead_temp_uninstallers_in(
    temp_dir: &Path,
    self_pid: u32,
    skip_paths: &[&Path],
    process_gone: &dyn Fn(u32) -> bool,
    entry_idle: &dyn Fn(&Path, bool) -> bool,
) {
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(kind) = parse_temp_uninstaller_entry(&name) else {
            continue;
        };
        let path = entry.path();
        if skip_paths.iter().any(|skip| paths_match(&path, skip)) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        match kind {
            TempUninstallerEntry::Dir { pid } => {
                if meta.is_dir()
                    && pid != self_pid
                    && process_gone(pid)
                    && entry_idle(&path, true)
                {
                    remove_temp_helper_dir(&path);
                }
            }
            TempUninstallerEntry::LegacyFile { pid } => {
                if meta.is_file()
                    && pid != self_pid
                    && process_gone(pid)
                    && entry_idle(&path, false)
                {
                    fs::remove_file(&path).ok();
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "uninstall_temp_tests.rs"]
mod tests;
