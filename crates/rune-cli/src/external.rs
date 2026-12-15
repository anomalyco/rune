//! Discovery and execution of external `rune-<name>` subcommands on `PATH`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use toml_edit::DocumentMut;

use crate::args::error_fmt;
use crate::{CliError, config, dx, git_rev, pins};

const BIN_PREFIX: &str = "rune-";
pub const MAX_RECURSION_DEPTH: u8 = 16;
pub const RECURSION_ENV: &str = "RUNE_EXTERNAL_DEPTH";
#[cfg(any(windows, test))]
const DEFAULT_PATHEXT: &str = ".EXE;.COM;.BAT;.CMD";

/// Built-in `rune` command names that external binaries may never shadow.
pub const BUILTIN_COMMANDS: &[&str] = &[
    "new", "dev", "check", "pins", "doctor", "preview", "capture", "replay", "inspect", "android",
    "bundle", "split", "help", "version",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalArgs {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCommand {
    pub name: String,
    pub program: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceContext {
    pub workspace_root: PathBuf,
    pub pinned_rev: Option<String>,
}

pub fn is_builtin_command(name: &str) -> bool {
    BUILTIN_COMMANDS.iter().any(|b| b.eq_ignore_ascii_case(name))
}

/// Returns `true` if `name` matches `[A-Za-z0-9][A-Za-z0-9_-]*`.
pub fn is_valid_external_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Explicit `PATH` dirs (skipping empty segments), `$CARGO_HOME/bin`, and `~/.cargo/bin`.
pub fn search_dirs() -> Vec<PathBuf> {
    let (path_var, cargo_home, home) = (env::var_os("PATH"), env::var_os("CARGO_HOME"), dx::home_dir());
    search_dirs_from(path_var.as_deref(), cargo_home.as_deref(), home.as_deref())
}

pub(crate) fn search_dirs_from(
    path_var: Option<&OsStr>,
    cargo_home: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) { dirs.push(dir); }
    };
    if let Some(raw) = path_var { for dir in env::split_paths(raw) { push(dir); } }
    if let Some(cargo_home) = cargo_home.filter(|v| !v.is_empty()) {
        push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) {
        push(home.join(".cargo").join("bin"));
    }
    dirs
}

/// Searches `dirs` in order for an executable `rune-<name>` binary, never shadowing built-ins.
pub fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if !is_valid_external_name(name) || is_builtin_command(name) { return None; }
    let exts = platform_exts();
    for dir in dirs.iter().filter(|d| !d.as_os_str().is_empty()) {
        for ext in &exts {
            let candidate = dir.join(format!("{BIN_PREFIX}{name}{ext}"));
            if is_executable_file(&candidate) { return Some(candidate); }
        }
    }
    None
}

/// Discovers executable `rune-<name>` commands in `dirs`, sorted by name and skipping built-ins.
pub fn list_in_dirs(dirs: &[PathBuf]) -> Vec<ExternalCommand> {
    let exts = platform_exts();
    let mut best: BTreeMap<String, (usize, usize, String, PathBuf)> = BTreeMap::new();
    for (dir_idx, dir) in dirs.iter().enumerate().filter(|(_, d)| !d.as_os_str().is_empty()) {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let Ok(file_name) = entry.file_name().into_string() else { continue };
            let Some((rank, name)) = parse_bin_entry(&file_name, &exts) else { continue };
            if !is_valid_external_name(name) || is_builtin_command(name) { continue; }
            let key = if cfg!(windows) { name.to_ascii_lowercase() } else { name.to_string() };
            if best.get(&key).is_some_and(|(d, r, _, _)| (dir_idx, rank) >= (*d, *r)) { continue; }
            let path = entry.path();
            if is_executable_file(&path) { best.insert(key, (dir_idx, rank, name.to_string(), path)); }
        }
    }
    best.into_values().map(|(_, _, name, program)| ExternalCommand { name, program }).collect()
}

/// Executes a resolved external `rune-<name>` binary with trailing args and Rune context env vars.
pub fn run(args: &ExternalArgs) -> Result<(), CliError> {
    let next_depth = check_recursion_depth(&args.name, env::var_os(RECURSION_ENV).as_deref())?;
    let mut cmd = Command::new(&args.program);
    cmd.args(&args.args)
        .env_remove("RUNE_CLI_REV").env_remove("RUNE_WORKSPACE_ROOT").env_remove("RUNE_PINNED_REV")
        .env("RUNE_CLI_VERSION", env!("CARGO_PKG_VERSION"))
        .env(RECURSION_ENV, next_depth.to_string());
    if let Ok(exe) = env::current_exe() { cmd.env("RUNE_CLI", exe); }
    if let Some(rev) = cli_rev() { cmd.env("RUNE_CLI_REV", rev); }
    if let Ok(cwd) = env::current_dir() && let Some(ws) = discover_workspace_context(&cwd) {
        cmd.env("RUNE_WORKSPACE_ROOT", &ws.workspace_root);
        if let Some(rev) = ws.pinned_rev { cmd.env("RUNE_PINNED_REV", rev); }
    }
    let status = cmd.status().map_err(|err| {
        error_fmt(format_args!("failed to execute `{}`: {err}", args.program.display()))
    })?;
    status_to_result(status)
}

pub(crate) fn check_recursion_depth(name: &str, raw: Option<&OsStr>) -> Result<u8, CliError> {
    let depth = match raw.and_then(OsStr::to_str).map(str::trim).filter(|s| !s.is_empty()) {
        None => 0u8,
        Some(t) => match t.parse::<u64>() {
            Ok(n) if n >= u64::from(MAX_RECURSION_DEPTH) => MAX_RECURSION_DEPTH,
            Ok(n) => n as u8,
            Err(_) if t.bytes().all(|b| b.is_ascii_digit()) => MAX_RECURSION_DEPTH,
            Err(_) => 0,
        },
    };
    if depth >= MAX_RECURSION_DEPTH {
        return Err(error_fmt(format_args!(
            "external command recursion limit ({MAX_RECURSION_DEPTH}) exceeded while running `rune {name}`"
        )));
    }
    Ok(depth + 1)
}

pub(crate) fn cli_rev() -> Option<&'static str> {
    if !crate::BUILD_REV.is_empty() { Some(crate::BUILD_REV) }
    else if !crate::DEFAULT_REV.is_empty() { Some(crate::DEFAULT_REV) }
    else { None }
}

/// Best-effort offline lookup of enclosing Rune workspace root and pinned upstream Rune rev.
pub(crate) fn discover_workspace_context(start_dir: &Path) -> Option<WorkspaceContext> {
    let manifest = config::find_manifest(None, start_dir).ok()?;
    let workspace_root = config::find_workspace_root(manifest.parent()?).ok()?;
    match pins::read_rune_pin(&workspace_root.join(pins::RUNE_PIN_FILE)) {
        Ok(Some(pin)) => return Some(WorkspaceContext { workspace_root, pinned_rev: Some(pin.rev) }),
        Ok(None) => {}
        Err(_) => return None,
    }
    let parse = |p: &Path| Some(pins::collect_dep_entries(&fs::read_to_string(p).ok()?.parse::<DocumentMut>().ok()?));
    let ws_manifest = workspace_root.join("Cargo.toml");
    let mut entries = parse(&manifest)?;
    if ws_manifest != manifest { entries.extend(parse(&ws_manifest)?); }
    let is_rune = entries.iter().any(|e| {
        e.crate_name == "rune" || e.crate_name.starts_with("rune-")
            || e.git_url.as_deref().is_some_and(git_rev::is_upstream_rune_url)
    });
    if !is_rune { return None; }
    let mut revs = BTreeSet::new();
    for entry in &entries {
        if !entry.git_url.as_deref().is_some_and(git_rev::is_upstream_rune_url) { continue; }
        let Some(rev) = entry.rev.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Some(WorkspaceContext { workspace_root, pinned_rev: None });
        };
        revs.insert(rev.to_ascii_lowercase());
    }
    let pinned_rev = if revs.len() == 1 { revs.into_iter().next() } else { None };
    Some(WorkspaceContext { workspace_root, pinned_rev })
}

fn status_to_result(status: ExitStatus) -> Result<(), CliError> {
    if status.success() { return Ok(()); }
    if let Some(code) = status.code() { return Err(CliError::with_code("", code)); }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() { return Err(CliError::with_code("", 128 + sig)); }
    }
    Err(CliError::with_code("", 1))
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    }
    #[cfg(not(unix))]
    { fs::metadata(path).is_ok_and(|m| m.is_file()) }
}

fn platform_exts() -> Vec<String> {
    #[cfg(windows)]
    { pathext_extensions(env::var_os("PATHEXT").and_then(|v| v.into_string().ok()).as_deref()) }
    #[cfg(not(windows))]
    { vec![String::new()] }
}

fn parse_bin_entry<'a>(file_name: &'a str, exts: &[String]) -> Option<(usize, &'a str)> {
    #[cfg(windows)]
    {
        let head = file_name.get(..BIN_PREFIX.len())?;
        if !head.eq_ignore_ascii_case(BIN_PREFIX) { return None; }
        let rest = &file_name[BIN_PREFIX.len()..];
        let dot = rest.rfind('.')?;
        Some((exts.iter().position(|e| e.eq_ignore_ascii_case(&rest[dot..]))?, &rest[..dot]))
    }
    #[cfg(not(windows))]
    { let _ = exts; file_name.strip_prefix(BIN_PREFIX).map(|name| (0, name)) }
}

#[cfg(any(windows, test))]
pub(crate) fn pathext_extensions(raw: Option<&str>) -> Vec<String> {
    let mut exts = vec![".exe".to_string()];
    let source = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_PATHEXT);
    for part in source.split(';').map(str::trim).filter(|p| p.len() > 1 && p.starts_with('.')) {
        let lower = part.to_ascii_lowercase();
        if !exts.contains(&lower) { exts.push(lower); }
    }
    exts
}
