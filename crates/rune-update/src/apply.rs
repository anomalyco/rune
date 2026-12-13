//! Frozen `v1`-compatible `--apply-update` CLI argument builders, forward-compatible parsers
//! (skipping unknown `--flag` / `--key val` tokens before `--` per `R-02`), and process entrypoint
//! dispatch for out-of-process update helpers.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;

/// Frozen `v1`-compatible Windows `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsApplyArgs {
    pub wait: u32,
    pub root: PathBuf,
    pub staged: PathBuf,
    pub exe: String,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub cwd: PathBuf,
    pub relaunch: bool,
    pub rest: Vec<OsString>,
}

/// Frozen `v1`-compatible macOS `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacosApplyArgs {
    pub wait: u32,
    pub dest: PathBuf,
    pub staged: PathBuf,
    pub ready_dir: PathBuf,
    pub exe_rel: PathBuf,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub relaunch: bool,
    pub no_activate: bool,
    pub rest: Vec<OsString>,
}

/// Frozen `v1`-compatible Linux `--apply-update` helper arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinuxApplyArgs {
    pub wait: u32,
    pub dest: PathBuf,
    pub ready_dir: PathBuf,
    pub staged_name: String,
    pub parent_dev: u64,
    pub parent_ino: u64,
    pub staged_dev: u64,
    pub staged_ino: u64,
    pub staged_size: u64,
    pub staged_ctime: i64,
    pub version: String,
    pub sha256: String,
    pub updates: PathBuf,
    pub cwd: PathBuf,
    pub ctrl_fd: i32,
    pub relaunch: bool,
    pub extract_and_run: bool,
    pub unpacked: bool,
    pub bin_name: String,
    pub rest: Vec<OsString>,
}

/// Emits the exact frozen `v1` Windows `--apply-update` argv sequence (`argv[1] == "--apply-update"`,
/// `--staged <dir>` adjacent before `--`).
pub fn build_windows_apply_argv(a: &WindowsApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--root"),
        a.root.clone().into_os_string(),
        OsString::from("--staged"),
        a.staged.clone().into_os_string(),
        OsString::from("--exe"),
        OsString::from(&a.exe),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
        OsString::from("--cwd"),
        a.cwd.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses Windows `--apply-update` argv (starting with `--apply-update`), accepting 100% of `v1`
/// flags and skipping unknown `--flag` / `--key val` tokens before `--`.
pub fn parse_windows_apply_argv(argv: &[OsString]) -> Option<WindowsApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = WindowsApplyArgs::default();
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--root" => a.root = PathBuf::from(it.next()?),
            "--staged" => a.staged = PathBuf::from(it.next()?),
            "--exe" => a.exe = it.next()?.to_str()?.to_owned(),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--cwd" => a.cwd = PathBuf::from(it.next()?),
            "--relaunch" => a.relaunch = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    (!a.root.as_os_str().is_empty() && !a.staged.as_os_str().is_empty() && !a.exe.is_empty())
        .then_some(a)
}

/// Emits the exact frozen `v1` macOS `--apply-update` argv sequence.
pub fn build_macos_apply_argv(a: &MacosApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--dest"),
        a.dest.clone().into_os_string(),
        OsString::from("--staged"),
        a.staged.clone().into_os_string(),
        OsString::from("--ready-dir"),
        a.ready_dir.clone().into_os_string(),
        OsString::from("--exe-rel"),
        a.exe_rel.clone().into_os_string(),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
    }
    if a.no_activate {
        out.push(OsString::from("--no-activate"));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses macOS `--apply-update` argv, accepting all `v1` flags and skipping unknown flags before `--`.
pub fn parse_macos_apply_argv(argv: &[OsString]) -> Option<MacosApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = MacosApplyArgs::default();
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = PathBuf::from(it.next()?),
            "--staged" => a.staged = PathBuf::from(it.next()?),
            "--ready-dir" => a.ready_dir = PathBuf::from(it.next()?),
            "--exe-rel" => a.exe_rel = PathBuf::from(it.next()?),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--relaunch" => a.relaunch = true,
            "--no-activate" => a.no_activate = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.staged.as_os_str().is_empty()
        && !a.exe_rel.as_os_str().is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

/// Emits the exact frozen `v1` Linux `--apply-update` argv sequence.
pub fn build_linux_apply_argv(a: &LinuxApplyArgs) -> Vec<OsString> {
    let mut out = vec![
        OsString::from("--apply-update"),
        OsString::from("--wait"),
        OsString::from(a.wait.to_string()),
        OsString::from("--dest"),
        a.dest.clone().into_os_string(),
        OsString::from("--ready-dir"),
        a.ready_dir.clone().into_os_string(),
        OsString::from("--staged-name"),
        OsString::from(&a.staged_name),
        OsString::from("--parent-dev"),
        OsString::from(a.parent_dev.to_string()),
        OsString::from("--parent-ino"),
        OsString::from(a.parent_ino.to_string()),
        OsString::from("--staged-dev"),
        OsString::from(a.staged_dev.to_string()),
        OsString::from("--staged-ino"),
        OsString::from(a.staged_ino.to_string()),
        OsString::from("--staged-size"),
        OsString::from(a.staged_size.to_string()),
        OsString::from("--staged-ctime"),
        OsString::from(a.staged_ctime.to_string()),
        OsString::from("--version"),
        OsString::from(&a.version),
        OsString::from("--sha256"),
        OsString::from(&a.sha256),
        OsString::from("--updates"),
        a.updates.clone().into_os_string(),
        OsString::from("--cwd"),
        a.cwd.clone().into_os_string(),
    ];
    if a.relaunch {
        out.push(OsString::from("--relaunch"));
        out.push(OsString::from("--ctrl-fd"));
        out.push(OsString::from(a.ctrl_fd.to_string()));
    }
    if a.extract_and_run {
        out.push(OsString::from("--extract-and-run"));
    }
    if a.unpacked {
        out.push(OsString::from("--unpacked"));
    }
    if !a.bin_name.is_empty() {
        out.push(OsString::from("--bin-name"));
        out.push(OsString::from(&a.bin_name));
    }
    out.push(OsString::from("--"));
    out.extend(a.rest.iter().cloned());
    out
}

/// Parses Linux `--apply-update` argv, accepting all `v1` flags and skipping unknown flags before `--`.
pub fn parse_linux_apply_argv(argv: &[OsString]) -> Option<LinuxApplyArgs> {
    let mut it = argv.iter().peekable();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = LinuxApplyArgs {
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    };
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = PathBuf::from(it.next()?),
            "--ready-dir" => a.ready_dir = PathBuf::from(it.next()?),
            "--staged-name" => a.staged_name = it.next()?.to_str()?.to_owned(),
            "--parent-dev" => a.parent_dev = it.next()?.to_str()?.parse().ok()?,
            "--parent-ino" => a.parent_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-dev" => a.staged_dev = it.next()?.to_str()?.parse().ok()?,
            "--staged-ino" => a.staged_ino = it.next()?.to_str()?.parse().ok()?,
            "--staged-size" => a.staged_size = it.next()?.to_str()?.parse().ok()?,
            "--staged-ctime" => a.staged_ctime = it.next()?.to_str()?.parse().ok()?,
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = PathBuf::from(it.next()?),
            "--cwd" => a.cwd = PathBuf::from(it.next()?),
            "--ctrl-fd" => a.ctrl_fd = it.next()?.to_str()?.parse().ok()?,
            "--relaunch" => a.relaunch = true,
            "--extract-and-run" => a.extract_and_run = true,
            "--unpacked" => a.unpacked = true,
            "--bin-name" => a.bin_name = it.next()?.to_str()?.to_owned(),
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            other if other.starts_with("--") => skip_unknown_val(&mut it),
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.ready_dir.as_os_str().is_empty()
        && !a.staged_name.is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

fn skip_unknown_val<'a>(it: &mut std::iter::Peekable<std::slice::Iter<'a, OsString>>) {
    if let Some(next) = it.peek()
        && let Some(s) = next.to_str()
        && !s.starts_with("--")
    {
        let _ = it.next();
    }
}

/// Intercepts `--apply-update` (and Linux `--install-linux`/`--uninstall-linux`) early in `main`
/// before GUI/storage initialization.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    #[cfg(target_os = "linux")]
    crate::linux::run_if_asked(data_dir);
    #[cfg(target_os = "macos")]
    crate::macos::run_if_asked(data_dir);
    #[cfg(windows)]
    crate::windows::run_if_asked(data_dir);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let _ = data_dir;
}
