//! Opt-in per-version Windows installation layout for live update handover
//! (`RestartStyle::Handover`) and swap-free restarts.
//!
//! ```text
//! <root>\
//!   App.exe            stable root launcher (shortcuts, pins, Run key, URL schemes)
//!   current            UTF-8 file naming the active folder inside `versions\`
//!   versions\
//!     1.4.0\           running version (App.exe, *.dll, sidecars)
//!     1.5.0\           replacement version (placed and launched beside 1.4.0)
//! ```
//!
//! Flat installs (`<root>\App.exe` with no `versions\<slot>\` parent and `current` pointer) are
//! never matched by [`VersionedLayout::detect`] and keep their existing behavior unchanged.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_win32::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
};

use super::{SEQ, bundle, parse_pid_prefix, plain};

/// Subdirectory under `<root>` holding per-version application bundles.
pub const VERSIONS_DIR: &str = "versions";

/// Pointer file under `<root>` naming the active version folder inside [`VERSIONS_DIR`].
pub const CURRENT_FILE: &str = "current";

/// `MOVEFILE_WRITE_THROUGH` (0x8): flush the atomic `current` pointer rename before returning.
const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
const MAX_SLOT_LEN: usize = 128;
const MAX_CURRENT_BYTES: u64 = 256;
const CURRENT_TMP_PREFIX: &str = ".current.tmp-";
const RETIRE_PREFIX: &str = ".retire-";
const PENDING_PREFIX: &str = ".pending-";
const RENAME_TRIES: usize = 8;

/// Resolved paths for an active opt-in versioned Windows installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionedLayout {
    root: PathBuf,
    versions_dir: PathBuf,
    running_version_dir: PathBuf,
    running_slot: String,
    exe_name: String,
}

impl VersionedLayout {
    /// Detects a versioned layout when `exe` is `<root>\versions\<slot>\<exe_name>` and both
    /// `<root>\<exe_name>` (the stable launcher) and a valid `<root>\current` pointer exist as
    /// regular, non-reparse files.
    ///
    /// Performs zero filesystem calls when `exe`'s grandparent is not named `versions`.
    pub fn detect(exe: &Path) -> Option<Self> {
        let exe_name = exe.file_name()?.to_str()?.to_owned();
        if exe_name.is_empty() {
            return None;
        }
        let running_version_dir = exe.parent()?.to_path_buf();
        let running_slot = running_version_dir.file_name()?.to_str()?.to_owned();
        let versions_dir = running_version_dir.parent()?.to_path_buf();
        if !versions_dir
            .file_name()?
            .to_str()?
            .eq_ignore_ascii_case(VERSIONS_DIR)
        {
            return None;
        }
        if !is_valid_version_slot(&running_slot) {
            return None;
        }
        let root = versions_dir.parent()?.to_path_buf();
        if !is_plain_dir(&versions_dir) || !is_plain_dir(&running_version_dir) {
            return None;
        }
        if !is_plain_file(&root.join(&exe_name)) {
            return None;
        }
        read_current(&root).ok()?;
        Some(Self {
            root,
            versions_dir,
            running_version_dir,
            running_slot,
            exe_name,
        })
    }

    /// Stable installation root (`<root>`), containing the launcher, `current`, and `versions\`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>\versions`.
    pub fn versions_dir(&self) -> &Path {
        &self.versions_dir
    }

    /// `<root>\versions\<running_slot>` for the currently executing process.
    pub fn running_version_dir(&self) -> &Path {
        &self.running_version_dir
    }

    /// Folder name of the currently executing version inside `versions\`.
    pub fn running_slot(&self) -> &str {
        &self.running_slot
    }

    /// Executable filename shared by the root launcher and each version folder.
    pub fn exe_name(&self) -> &str {
        &self.exe_name
    }

    /// Stable root launcher path (`<root>\<exe_name>`).
    pub fn launcher_exe(&self) -> PathBuf {
        self.root.join(&self.exe_name)
    }

    /// Reads the currently active version slot from `<root>\current`.
    pub fn current_slot(&self) -> Option<String> {
        read_current(&self.root).ok()
    }

    /// Resolves `<root>\versions\<current>` if `<root>\current` is valid and names a plain dir.
    pub fn current_dir(&self) -> Option<PathBuf> {
        let slot = self.current_slot()?;
        let dir = self.versions_dir.join(slot);
        is_plain_dir(&dir).then_some(dir)
    }

    /// Resolves `<root>\versions\<current>\<exe_name>` when present as a plain regular file.
    pub fn current_exe(&self) -> Option<PathBuf> {
        let exe = self.current_dir()?.join(&self.exe_name);
        is_plain_file(&exe).then_some(exe)
    }
}

/// Returns `true` when `name` is a safe single Windows directory component suitable for
/// `<root>\versions\<name>` (no separators, traversal, leading dot, trailing dot/space, control
/// characters, or reserved DOS device names).
pub fn is_valid_version_slot(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_SLOT_LEN {
        return false;
    }
    if name.starts_with('.') || name.ends_with('.') || name.ends_with(' ') || name.contains("..") {
        return false;
    }
    if name.bytes().any(|b| {
        b < 0x20 || matches!(b, b'/' | b'\\' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*')
    }) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name);
    !is_reserved_dos_name(stem)
}

fn is_reserved_dos_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn is_plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_reparse(&m))
}

fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_reparse(&m))
}

/// Reads and validates the active version slot from `<root>\current`.
pub fn read_current(root: &Path) -> Result<String, String> {
    let path = root.join(CURRENT_FILE);
    let meta = fs::symlink_metadata(&path)
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_CURRENT_BYTES {
        return Err(format!("{} exceeds {MAX_CURRENT_BYTES} bytes", path.display()));
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let slot = raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if !is_valid_version_slot(slot) {
        return Err(format!("{} contains an invalid version slot", path.display()));
    }
    Ok(slot.to_owned())
}

/// Atomically replaces `<root>\current` with `slot` using a flushed sibling temp file and
/// `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`.
pub fn write_current_atomic(root: &Path, slot: &str) -> Result<(), String> {
    if !is_valid_version_slot(slot) {
        return Err(format!("invalid version slot name: {slot:?}"));
    }
    let dst = root.join(CURRENT_FILE);
    if let Ok(meta) = fs::symlink_metadata(&dst)
        && (!meta.is_file() || is_reparse(&meta))
    {
        return Err(format!("{} is not a regular file", dst.display()));
    }
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = root.join(format!("{CURRENT_TMP_PREFIX}{pid}-{seq}"));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("could not create {}: {e}", tmp.display()))?;
        let write_res = file
            .write_all(slot.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all());
        if let Err(e) = write_res {
            drop(file);
            fs::remove_file(&tmp).ok();
            return Err(format!("could not write {}: {e}", tmp.display()));
        }
    }
    let res = retry_rename(|| move_file_replace(&tmp, &dst));
    if let Err(e) = res {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not update {}: {e}", dst.display()));
    }
    Ok(())
}

#[allow(unsafe_code)]
fn move_file_replace(src: &Path, dst: &Path) -> io::Result<()> {
    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain([0]).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `src_w` and `dst_w` are valid NUL-terminated UTF-16 paths on the same volume.
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn retry_rename(op: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut backoff_ms = 15u64;
    crate::tx::windows::retry_transient(
        RENAME_TRIES,
        crate::tx::windows::is_transient_restore_err,
        op,
        |_| {
            std::thread::sleep(Duration::from_millis(backoff_ms));
            backoff_ms = (backoff_ms * 2).min(150);
        },
    )
}

/// Resolves `<root>\versions\<current>\<exe_name>` for a stable root launcher at `launcher_exe`.
pub fn resolve_current_exe(launcher_exe: &Path) -> Result<PathBuf, String> {
    let exe_name = launcher_exe
        .file_name()
        .ok_or_else(|| format!("launcher path has no filename: {}", launcher_exe.display()))?;
    let root = launcher_exe
        .parent()
        .ok_or_else(|| format!("launcher path has no parent: {}", launcher_exe.display()))?;
    let slot = read_current(root)?;
    let versions_dir = root.join(VERSIONS_DIR);
    if !is_plain_dir(&versions_dir) {
        return Err(format!("{} is not a regular directory", versions_dir.display()));
    }
    let ver_dir = versions_dir.join(&slot);
    if !is_plain_dir(&ver_dir) {
        return Err(format!("active version directory {} is missing", ver_dir.display()));
    }
    let target = ver_dir.join(exe_name);
    if !is_plain_file(&target) {
        return Err(format!("active version executable {} is missing", target.display()));
    }
    Ok(target)
}

/// Helper for an app-provided thin root launcher (`<root>\App.exe`): if `launcher_exe` sits at the
/// root of a versioned install (not already inside `versions\<slot>\`), spawns the active version
/// named by `<root>\current` with `args` and returns `Ok(Some(child))`. Returns `Ok(None)` for
/// flat installs or when already executing from inside `versions\<slot>\`.
pub fn forward_to_current_if_launcher(
    launcher_exe: &Path,
    args: &[OsString],
) -> Result<Option<Child>, String> {
    if VersionedLayout::detect(launcher_exe).is_some() {
        return Ok(None);
    }
    let Some(root) = launcher_exe.parent() else {
        return Ok(None);
    };
    if fs::symlink_metadata(root.join(CURRENT_FILE)).is_err() {
        return Ok(None);
    }
    let target = resolve_current_exe(launcher_exe)?;
    let versions_dir = root.join(VERSIONS_DIR);
    let mut cmd = Command::new(&target);
    cmd.args(args);
    if let Ok(cwd) = std::env::current_dir()
        && rune_core::handoff::is_inside_install_dir(&cwd, &versions_dir)
    {
        cmd.current_dir(root);
    }
    cmd.spawn()
        .map(Some)
        .map_err(|e| format!("could not launch {}: {e}", target.display()))
}

/// Returns the stable root launcher path when `exe` is inside a versioned layout, or `exe` itself
/// otherwise.
pub fn stable_launcher_exe(exe: &Path) -> PathBuf {
    VersionedLayout::detect(exe).map_or_else(|| exe.to_path_buf(), |l| l.launcher_exe())
}

/// Returns a working directory guaranteed to sit outside `<root>\versions\` so a spawned
/// replacement never pins an outgoing version folder.
pub(super) fn safe_spawn_cwd(layout: &VersionedLayout) -> PathBuf {
    if let Ok(cwd) = std::env::current_dir()
        && cwd.is_dir()
        && !rune_core::handoff::is_inside_install_dir(&cwd, layout.versions_dir())
    {
        return cwd;
    }
    layout.root().to_path_buf()
}

/// Chooses a non-colliding folder name inside `<root>\versions\` for `(version, sha256)`.
pub(super) fn choose_target_slot(
    layout: &VersionedLayout,
    version: &str,
    sha256: &str,
) -> Result<String, String> {
    if !is_valid_version_slot(version) {
        return Err(format!("update version {version:?} is not a valid folder name"));
    }
    let current = layout.current_slot();
    let collides = |cand: &str| {
        cand.eq_ignore_ascii_case(layout.running_slot())
            || current
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(cand))
    };
    if !collides(version) {
        return Ok(version.to_owned());
    }
    let short_sha: String = sha256
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    if !short_sha.is_empty() {
        let cand = format!("{version}-{short_sha}");
        if is_valid_version_slot(&cand) && !collides(&cand) {
            return Ok(cand);
        }
    }
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let cand = format!("{version}-{pid}-{seq}");
    if is_valid_version_slot(&cand) && !collides(&cand) {
        Ok(cand)
    } else {
        Err(format!("could not allocate a unique version slot for {version:?}"))
    }
}

/// Moves a verified, same-volume `staged_dir` into `<root>\versions\<slot>` without touching
/// `<root>\current` or the running version folder.
pub(super) fn place_staged_version(
    layout: &VersionedLayout,
    staged_dir: &Path,
    version: &str,
    sha256: &str,
) -> Result<(String, PathBuf), String> {
    if !is_plain_dir(layout.versions_dir()) {
        return Err(format!(
            "versions directory {} is not a regular directory",
            layout.versions_dir().display()
        ));
    }
    let mut slot = choose_target_slot(layout, version, sha256)?;
    let mut dest = layout.versions_dir().join(&slot);
    if fs::symlink_metadata(&dest).is_ok()
        && retire_version_dir(&dest, layout.versions_dir(), layout.exe_name()).is_err()
    {
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let alt = format!("{slot}-{pid}-{seq}");
        if !is_valid_version_slot(&alt) {
            return Err(format!("existing version folder {} is in use", dest.display()));
        }
        slot = alt;
        dest = layout.versions_dir().join(&slot);
    }
    retry_rename(|| fs::rename(staged_dir, &dest)).map_err(|e| {
        format!(
            "could not place staged update into {}: {e}",
            dest.display()
        )
    })?;
    Ok((slot, dest))
}

/// Atomically moves `dir` aside to `.retire-<pid>-<seq>` before deleting it. On Windows, renaming
/// a directory fails without deleting any file inside when a process still holds a mapped binary
/// or open handle inside it, preventing half-deleted running version folders.
pub(super) fn retire_version_dir(
    dir: &Path,
    versions_dir: &Path,
    exe_name: &str,
) -> Result<(), String> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not inspect {}: {e}", dir.display())),
    };
    if !meta.is_dir() || is_reparse(&meta) {
        return Err(format!("refusing to retire non-directory or reparse point {}", dir.display()));
    }
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let aside = versions_dir.join(format!("{RETIRE_PREFIX}{pid}-{seq}"));
    fs::rename(dir, &aside)
        .map_err(|e| format!("version folder {} is still in use: {e}", dir.display()))?;
    plain::retire_retrying(&aside, Some(exe_name))
        .map(|_| ())
        .map_err(|e| format!("could not remove retired version folder {}: {e}", aside.display()))
}

/// Removes inactive version folders under `<root>\versions\` plus dead-PID crash leftovers
/// (`.retire-<pid>-*`, `.pending-<pid>-*`, and `<root>\.current.tmp-<pid>-*`).
///
/// Always keeps the active `current` slot, `layout.running_slot()`, and `keep_extra`. Fails closed
/// (keeps all version folders) if `<root>\current` cannot be read. Folders still held open by a
/// running process are skipped cleanly for a later sweep.
pub fn sweep_old_versions(layout: &VersionedLayout, keep_extra: Option<&str>) -> usize {
    let self_pid = std::process::id();
    let mut removed = 0usize;

    if let Ok(entries) = fs::read_dir(layout.root()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(pid) = name.strip_prefix(CURRENT_TMP_PREFIX).and_then(parse_pid_prefix)
                && pid != self_pid
                && bundle::process_gone(pid)
                && is_plain_file(&entry.path())
                && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
    }

    let Ok(current) = read_current(layout.root()) else {
        return removed;
    };
    if !is_plain_dir(layout.versions_dir()) {
        return removed;
    }
    let Ok(entries) = fs::read_dir(layout.versions_dir()) else {
        return removed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if let Some(pid) = name
            .strip_prefix(RETIRE_PREFIX)
            .or_else(|| name.strip_prefix(PENDING_PREFIX))
            .and_then(parse_pid_prefix)
        {
            if pid != self_pid
                && bundle::process_gone(pid)
                && is_plain_dir(&path)
                && plain::retire_retrying(&path, Some(layout.exe_name())).is_ok()
            {
                removed += 1;
            }
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        if name.eq_ignore_ascii_case(&current)
            || name.eq_ignore_ascii_case(layout.running_slot())
            || keep_extra.is_some_and(|k| name.eq_ignore_ascii_case(k))
        {
            continue;
        }
        if retire_version_dir(&path, layout.versions_dir(), layout.exe_name()).is_ok() {
            removed += 1;
        }
    }
    removed
}
