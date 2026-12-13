//! Pure URL-scheme repair guards and case-insensitive Windows path comparison.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::path::Path;

/// Inputs captured before deciding whether a launch may rewrite its URL scheme registration.
#[derive(Clone, Copy, Debug)]
pub struct SchemeWrite<'a> {
    /// Expected executable filename inside `root` (e.g. `"my-app.exe"`).
    pub expected_exe: &'a str,
    /// Running executable's filename.
    pub exe_name: Option<&'a OsStr>,
    /// `RUNE_DIRS_ROOT` when running in an isolated scratch profile.
    pub dirs_root: Option<&'a OsStr>,
    /// Registered `InstallLocation` from the uninstall entry.
    pub entry_root: Option<&'a Path>,
    /// Running executable's directory.
    pub root: &'a Path,
    /// Whether `<root>\<expected_exe>` exists on disk.
    pub exe_present: bool,
    /// Currently registered `shell\open\command`, when `URL Protocol` is present.
    pub command: Option<&'a str>,
}

/// Returns `true` only for the registered install running under its own executable name outside
/// a scratch `RUNE_DIRS_ROOT` run when the scheme is missing or points elsewhere.
pub fn may_write_scheme(w: &SchemeWrite<'_>) -> bool {
    w.exe_name
        .is_some_and(|n| n.eq_ignore_ascii_case(w.expected_exe))
        && w.dirs_root.is_none()
        && w.entry_root.is_some_and(|r| same_path(r, w.root))
        && w.exe_present
        && w.command
            .is_none_or(|c| !command_is_current(c, &w.root.join(w.expected_exe)))
}

/// Returns `true` when `command` is `"<exe>" "%1"` (case-insensitive path comparison).
pub fn command_is_current(command: &str, exe: &Path) -> bool {
    let Some((program, args)) = command
        .strip_prefix('"')
        .and_then(|rest| rest.split_once('"'))
    else {
        return false;
    };
    same_path(Path::new(program), exe) && args == " \"%1\""
}

/// Case-insensitive Windows path comparison ignoring trailing backslashes.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
    let (a, b) = (a.trim_end_matches('\\'), b.trim_end_matches('\\'));
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}
