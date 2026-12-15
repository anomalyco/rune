//! Linux URL scheme backend: Freedesktop Desktop Entry discovery/generation and XDG MIME
//! association management (`xdg-mime` with atomic `0o600` `$XDG_CONFIG_HOME/mimeapps.list`
//! fallback), always executed off the UI thread.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::login_item::linux::{
    desktop_filename, escape_desktop_string, format_exec_arg, legacy_desktop_filename,
    preferred_exe_from_env, unescape_desktop_string,
};
use crate::login_item::validate_app_id;

use super::token::{RestorePayload, UrlSchemeRestoreToken};
use super::{UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus};

#[cfg(target_os = "linux")]
use super::Reply;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maximum size read from any `.desktop` or `mimeapps.list` file (512 KiB).
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Resolved XDG Base Directory paths for URL scheme discovery and registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XdgPaths {
    pub config_home: PathBuf,
    pub config_dirs: Vec<PathBuf>,
    pub data_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    pub desktop_envs: Vec<String>,
}

impl XdgPaths {
    /// Resolves XDG directories per the XDG Base Directory specification. Returns `None` when
    /// neither absolute XDG home paths nor an absolute `$HOME` are configured.
    pub(super) fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let abs = |key: &str| var(key).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = abs("HOME");
        let config_home = abs("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")))?;
        let data_home = abs("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local").join("share")))?;
        let config_dirs = parse_dir_list(var("XDG_CONFIG_DIRS"), &["/etc/xdg"]);
        let data_dirs = parse_dir_list(var("XDG_DATA_DIRS"), &["/usr/local/share", "/usr/share"]);
        let desktop_envs = var("XDG_CURRENT_DESKTOP")
            .and_then(|v| v.into_string().ok())
            .map(|raw| {
                raw.split(':')
                    .map(|p| p.trim().to_ascii_lowercase())
                    .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self { config_home, config_dirs, data_home, data_dirs, desktop_envs })
    }

    pub(super) fn user_applications_dir(&self) -> PathBuf {
        self.data_home.join("applications")
    }

    /// All `mimeapps.list` paths in Freedesktop priority order: `(path, user_owned)`.
    pub(super) fn mimeapps_search_paths(&self) -> Vec<(PathBuf, bool)> {
        let mut bases = Vec::with_capacity(2 + self.config_dirs.len() + self.data_dirs.len());
        bases.push((self.config_home.clone(), true));
        bases.extend(self.config_dirs.iter().cloned().map(|d| (d, false)));
        bases.push((self.user_applications_dir(), true));
        bases.extend(self.data_dirs.iter().map(|d| (d.join("applications"), false)));
        let mut out = Vec::with_capacity(bases.len() * (1 + self.desktop_envs.len()));
        for (base, user_owned) in bases {
            for de in &self.desktop_envs {
                out.push((base.join(format!("{de}-mimeapps.list")), user_owned));
            }
            out.push((base.join("mimeapps.list"), user_owned));
        }
        out
    }

    /// All `applications/` directories in priority order: `(dir, user_owned)`.
    pub(super) fn applications_dirs(&self) -> Vec<(PathBuf, bool)> {
        let mut dirs = Vec::with_capacity(1 + self.data_dirs.len());
        dirs.push((self.user_applications_dir(), true));
        dirs.extend(self.data_dirs.iter().map(|d| (d.join("applications"), false)));
        dirs
    }
}

fn parse_dir_list(raw: Option<OsString>, defaults: &[&str]) -> Vec<PathBuf> {
    if let Some(val) = raw.filter(|v| !v.is_empty()) {
        let parsed: Vec<PathBuf> = std::env::split_paths(&val)
            .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
            .collect();
        if !parsed.is_empty() { return parsed; }
    }
    defaults.iter().map(PathBuf::from).collect()
}

/// Resolved identity of the running Linux app for `.desktop` matching and generation.
#[derive(Clone, Debug)]
pub(super) struct AppIdentity {
    pub app_id: String,
    pub display_name: String,
    pub exe_path: Option<PathBuf>,
    pub candidate_desktop_ids: Vec<String>,
}

impl AppIdentity {
    pub(super) fn from_parts(explicit_app_id: Option<&str>, exe_path: Option<PathBuf>) -> Result<Self, UrlSchemeError> {
        let exe_stem = exe_path
            .as_ref()
            .and_then(|p| p.file_stem()?.to_str())
            .and_then(|s| validate_app_id(s).ok())
            .map(str::to_owned);
        let app_id = if let Some(id) = explicit_app_id {
            validate_app_id(id).map_err(|e| UrlSchemeError::Failed(format!("invalid app id: {e}")))?.to_owned()
        } else if let Some(stem) = exe_stem.clone() {
            stem
        } else {
            return Err(UrlSchemeError::Failed("could not determine app id; call rune::set_app_id".into()));
        };
        let mut candidates = vec![desktop_filename(&app_id)];
        if let Some(legacy) = legacy_desktop_filename(&app_id)
            && !candidates.iter().any(|c| c == legacy)
        {
            candidates.push(legacy.to_owned());
        }
        if let Some(stem) = exe_stem {
            let stem_desktop = desktop_filename(&stem);
            if !candidates.iter().any(|c| c == &stem_desktop) {
                candidates.push(stem_desktop);
            }
        }
        let display_name = app_id.clone();
        Ok(Self { app_id, display_name, exe_path, candidate_desktop_ids: candidates })
    }

    pub(super) fn resolve_with_env(
        explicit_app_id: Option<&str>,
        var: impl Fn(&str) -> Option<OsString>,
        current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
    ) -> Result<Self, UrlSchemeError> {
        Self::from_parts(explicit_app_id, preferred_exe_from_env(var, current_exe).ok())
    }

    #[cfg(target_os = "linux")]
    fn resolve_live() -> Result<Self, UrlSchemeError> {
        Self::resolve_with_env(crate::tooling::app_id(), |k| std::env::var_os(k), std::env::current_exe)
    }
}

/// Validates a desktop file ID so it cannot traverse directories or inject INI lines.
pub(super) fn is_valid_desktop_id(id: &str) -> bool {
    !id.is_empty()
        && id.ends_with(".desktop")
        && id.len() > ".desktop".len()
        && !id.starts_with('.')
        && !id.contains("..")
        && !id.contains(['/', '\\', ';'])
        && !id.chars().any(|c| c == '\0' || c.is_control() || c.is_whitespace())
}

/// Parsed fields of a `.desktop` file's `[Desktop Entry]` section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DesktopInfo {
    pub name: Option<String>,
    pub exec_exe: Option<String>,
    pub mime_types: Vec<String>,
    pub hidden: bool,
    pub rune_app_id: Option<String>,
    pub rune_managed: bool,
}

impl DesktopInfo {
    pub(super) fn handles_mime(&self, mime: &str) -> bool {
        self.mime_types.iter().any(|m| m.eq_ignore_ascii_case(mime))
    }
}

/// Extracts the first executable argument from a Desktop Entry `Exec=` value.
pub(super) fn extract_exec_exe(raw_exec: &str) -> Option<String> {
    let unescaped = unescape_desktop_string(raw_exec);
    let s = unescaped.trim_start();
    let token = if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some(esc @ ('"' | '`' | '$' | '\\')) => out.push(esc),
                    Some(other) => { out.push('\\'); out.push(other); }
                    None => break,
                },
                '"' => break,
                _ => out.push(ch),
            }
        }
        out
    } else {
        s.split_whitespace().next()?.to_owned()
    };
    (!token.is_empty()).then(|| token.replace("%%", "%"))
}

/// Parses a `.desktop` file's `[Desktop Entry]` group.
pub(super) fn parse_desktop_file(contents: &str) -> DesktopInfo {
    let mut info = DesktopInfo::default();
    let mut in_entry = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry { continue; }
        let Some((key, value)) = line.split_once('=') else { continue };
        match (key.trim(), value.trim()) {
            ("Name", v) => {
                let name = unescape_desktop_string(v);
                if !name.trim().is_empty() { info.name = Some(name.into_owned()); }
            }
            ("Exec", v) => info.exec_exe = extract_exec_exe(v),
            ("MimeType", v) => {
                info.mime_types = v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
            }
            ("Hidden", v) => info.hidden = v.eq_ignore_ascii_case("true"),
            ("X-Rune-AppId", v) => {
                let id = unescape_desktop_string(v);
                if !id.is_empty() { info.rune_app_id = Some(id.into_owned()); }
            }
            ("X-Rune-Managed", v) => info.rune_managed = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    info
}

/// Formats a new Rune-managed per-user `.desktop` entry for `x-scheme-handler/<scheme>`.
pub(super) fn format_scheme_desktop_entry(app_id: &str, display_name: &str, exe: &str, scheme: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nExec={} %u\nTerminal=false\nNoDisplay=true\nMimeType=x-scheme-handler/{};\nX-Rune-AppId={}\nX-Rune-Managed=true\n",
        escape_desktop_string(display_name),
        format_exec_arg(exe),
        scheme,
        escape_desktop_string(app_id),
    )
}

fn rewrite_desktop_mime_types(
    contents: &str,
    insert_if_missing: Option<&str>,
    mut edit: impl FnMut(&mut Vec<String>),
) -> (String, usize) {
    let mut out = Vec::new();
    let (mut in_entry, mut saw_entry, mut replaced) = (false, false, false);
    let mut insert_idx = None;
    let mut remaining = 0usize;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_entry && !replaced { insert_idx = Some(out.len()); }
            in_entry = trimmed == "[Desktop Entry]";
            saw_entry |= in_entry;
            out.push(line.to_owned());
            continue;
        }
        if in_entry && let Some((key, val)) = trimmed.split_once('=') && key.trim() == "MimeType" {
            let mut entries: Vec<String> = val.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
            edit(&mut entries);
            remaining = entries.len();
            out.push(if entries.is_empty() { "MimeType=".to_owned() } else { format!("MimeType={};", entries.join(";")) });
            replaced = true;
            continue;
        }
        out.push(line.to_owned());
    }
    if !replaced && let Some(mime) = insert_if_missing {
        let mime_line = format!("MimeType={mime};");
        remaining = 1;
        if let Some(idx) = insert_idx {
            out.insert(idx, mime_line);
        } else if saw_entry {
            out.push(mime_line);
        } else {
            out.push("[Desktop Entry]".to_owned());
            out.push(mime_line);
        }
    }
    let mut result = out.join("\n");
    if !result.is_empty() { result.push('\n'); }
    (result, remaining)
}

/// Inserts `mime` into `[Desktop Entry]`'s `MimeType=` list while preserving all other entries.
pub(super) fn upsert_desktop_mime_type(contents: &str, mime: &str) -> String {
    rewrite_desktop_mime_types(contents, Some(mime), |entries| {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(mime)) {
            entries.push(mime.to_owned());
        }
    }).0
}

/// Removes `mime` from `[Desktop Entry]`'s `MimeType=` list, returning `(updated, remaining_count)`.
pub(super) fn remove_desktop_mime_type(contents: &str, mime: &str) -> (String, usize) {
    rewrite_desktop_mime_types(contents, None, |entries| {
        entries.retain(|e| !e.eq_ignore_ascii_case(mime));
    })
}

/// Parses valid desktop IDs listed for `mime` in `section` of a `mimeapps.list` file.
pub(super) fn parse_mimeapps_section(contents: &str, section: &str, mime: &str) -> Vec<String> {
    let mut in_section = false;
    let mut ids = Vec::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == section;
            continue;
        }
        if in_section && let Some((key, val)) = line.split_once('=') && key.trim().eq_ignore_ascii_case(mime) {
            ids.extend(val.split(';').map(str::trim).filter(|s| is_valid_desktop_id(s)).map(str::to_owned));
        }
    }
    ids
}

/// Sets `mime=desktop_id` under `[Default Applications]` in `mimeapps.list`, preserving comments,
/// blank lines, and unrelated sections/keys. Also unblocks `desktop_id` from `[Removed Associations]`.
pub(super) fn set_mimeapps_default(contents: &str, mime: &str, desktop_id: &str) -> String {
    let mut out = Vec::new();
    let mut section: Option<String> = None;
    let (mut saw_defaults, mut replaced) = (false, false);
    let mut insert_idx = None;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if section.as_deref() == Some("[Default Applications]") && !replaced { insert_idx = Some(out.len()); }
            section = Some(trimmed.to_owned());
            saw_defaults |= trimmed == "[Default Applications]";
            out.push(line.to_owned());
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') && key.trim().eq_ignore_ascii_case(mime) {
            match section.as_deref() {
                Some("[Default Applications]") => {
                    if !replaced { out.push(format!("{mime}={desktop_id}")); replaced = true; }
                    continue;
                }
                Some("[Removed Associations]") => {
                    let kept: Vec<&str> = val.split(';').map(str::trim).filter(|s| !s.is_empty() && *s != desktop_id).collect();
                    if !kept.is_empty() { out.push(format!("{mime}={};", kept.join(";"))); }
                    continue;
                }
                _ => {}
            }
        }
        out.push(line.to_owned());
    }
    if !replaced {
        let entry = format!("{mime}={desktop_id}");
        if let Some(idx) = insert_idx {
            out.insert(idx, entry);
        } else if saw_defaults {
            out.push(entry);
        } else {
            if !out.is_empty() && !out.last().is_some_and(String::is_empty) { out.push(String::new()); }
            out.push("[Default Applications]".to_owned());
            out.push(entry);
        }
    }
    let mut result = out.join("\n");
    result.push('\n');
    result
}

/// Removes `mime=...` from `[Default Applications]` in `mimeapps.list`, preserving everything else.
pub(super) fn remove_mimeapps_default(contents: &str, mime: &str) -> String {
    let mut out = Vec::new();
    let mut in_defaults = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_defaults = trimmed == "[Default Applications]";
            out.push(line.to_owned());
            continue;
        }
        if in_defaults && let Some((key, _)) = trimmed.split_once('=') && key.trim().eq_ignore_ascii_case(mime) {
            continue;
        }
        out.push(line.to_owned());
    }
    let mut result = out.join("\n");
    if !result.is_empty() { result.push('\n'); }
    result
}

/// Reads a regular UTF-8 file up to [`MAX_FILE_BYTES`]. Refuses symlinks (`O_NOFOLLOW` on Unix)
/// when `user_owned` is true; allows packaged/Nix symlinks to regular files in system dirs.
pub(super) fn read_file_safe(path: &Path, user_owned: bool) -> std::io::Result<String> {
    let mut file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let f = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
                Ok(f) => f,
                Err(e) if !user_owned && e.raw_os_error() == Some(libc::ELOOP) => {
                    let resolved = std::fs::canonicalize(path)?;
                    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(resolved)?
                }
                Err(e) => return Err(e),
            };
            if !f.metadata()?.is_file() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
            }
            f
        }
        #[cfg(not(unix))]
        {
            let meta = if user_owned { std::fs::symlink_metadata(path)? } else { std::fs::metadata(path)? };
            if (user_owned && meta.file_type().is_symlink()) || !meta.is_file() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
            }
            File::open(path)?
        }
    };
    let mut buf = Vec::new();
    file.by_ref().take(MAX_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "file exceeds size limit"));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn open_dir_lock(dir: &Path, file_name: &str) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(dir.join(format!(".{file_name}.lock")))?;
    file.lock()?;
    Ok(file)
}

/// Atomically writes `dir/file_name` via a `0o600` `O_NOFOLLOW` temp file + rename under an
/// advisory lock, refusing to overwrite a symlink target.
pub(super) fn write_atomic_0600(dir: &Path, file_name: &str, contents: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(file_name);
    let _lock = open_dir_lock(dir, file_name)?;
    if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "refusing to overwrite symlink"));
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let write_res = opts.open(&tmp).and_then(|mut f| {
        f.write_all(contents.as_bytes())?;
        f.sync_all().ok();
        Ok(())
    });
    if let Err(e) = write_res.and_then(|()| std::fs::rename(&tmp, &target)) {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(())
}

fn find_desktop_file(xdg: &XdgPaths, desktop_id: &str) -> Option<(PathBuf, DesktopInfo, bool)> {
    if !is_valid_desktop_id(desktop_id) { return None; }
    for (dir, user_owned) in xdg.applications_dirs() {
        let path = dir.join(desktop_id);
        let Ok(contents) = read_file_safe(&path, user_owned) else { continue };
        let info = parse_desktop_file(&contents);
        return (!info.hidden).then_some((path, info, user_owned));
    }
    None
}

fn desktop_is_current_app(desktop_id: &str, info: Option<&DesktopInfo>, identity: &AppIdentity) -> bool {
    if identity.candidate_desktop_ids.iter().any(|c| c == desktop_id) { return true; }
    let Some(info) = info else { return false };
    if info.rune_app_id.as_deref() == Some(identity.app_id.as_str()) { return true; }
    if let (Some(exec_exe), Some(cur_exe)) = (&info.exec_exe, &identity.exe_path) {
        let p = Path::new(exec_exe);
        if p.is_absolute()
            && (p == cur_exe
                || matches!((std::fs::canonicalize(p), std::fs::canonicalize(cur_exe)), (Ok(a), Ok(b)) if a == b))
        {
            return true;
        }
    }
    false
}

/// Resolves the active handler desktop ID for `mime` across XDG `mimeapps.list` files and
/// installed `.desktop` entries.
pub(super) fn resolve_default_desktop_id(xdg: &XdgPaths, mime: &str, use_xdg_mime_fallback: bool) -> Option<String> {
    let mut removed = HashSet::new();
    let mut added = Vec::new();
    for (path, user_owned) in xdg.mimeapps_search_paths() {
        let Ok(contents) = read_file_safe(&path, user_owned) else { continue };
        for id in parse_mimeapps_section(&contents, "[Default Applications]", mime) {
            if find_desktop_file(xdg, &id).is_some() { return Some(id); }
        }
        for id in parse_mimeapps_section(&contents, "[Added Associations]", mime) {
            if !removed.contains(&id) { added.push(id); }
        }
        removed.extend(parse_mimeapps_section(&contents, "[Removed Associations]", mime));
    }
    if let Some(id) = added.into_iter().find(|id| !removed.contains(id) && find_desktop_file(xdg, id).is_some()) {
        return Some(id);
    }
    let mut seen = HashSet::new();
    for (dir, user_owned) in xdg.applications_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| is_valid_desktop_id(n))
            .collect();
        names.sort();
        for name in names {
            if !seen.insert(name.clone()) || removed.contains(&name) { continue; }
            let Ok(contents) = read_file_safe(&dir.join(&name), user_owned) else { continue };
            let info = parse_desktop_file(&contents);
            if !info.hidden && info.handles_mime(mime) { return Some(name); }
        }
    }
    #[cfg(target_os = "linux")]
    if use_xdg_mime_fallback
        && let Ok(out) = std::process::Command::new("xdg-mime")
            .args(["query", "default", mime])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        let id = raw.trim();
        if is_valid_desktop_id(id) { return Some(id.to_owned()); }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = use_xdg_mime_fallback;
    None
}

/// Queries Linux URL scheme status against an explicit XDG environment and app identity.
pub(super) fn status_in_xdg(
    xdg: Option<&XdgPaths>,
    identity: Option<&AppIdentity>,
    scheme: &str,
    use_xdg_mime_fallback: bool,
) -> UrlSchemeStatus {
    let Some(xdg) = xdg else { return UrlSchemeStatus { handler: None, can_claim: false }; };
    let can_claim = identity.is_some();
    let mime = format!("x-scheme-handler/{scheme}");
    let Some(desktop_id) = resolve_default_desktop_id(xdg, &mime, use_xdg_mime_fallback) else {
        return UrlSchemeStatus { handler: None, can_claim };
    };
    let found = find_desktop_file(xdg, &desktop_id);
    let is_current_app = identity.is_some_and(|id| desktop_is_current_app(&desktop_id, found.as_ref().map(|(_, i, _)| i), id));
    let (name, path) = match found {
        Some((desktop_path, info, _)) => {
            let resolved = info.exec_exe.as_deref().map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(desktop_path);
            let name = info.name.or_else(|| desktop_id.strip_suffix(".desktop").map(str::to_owned));
            (name, Some(resolved))
        }
        None => (desktop_id.strip_suffix(".desktop").map(str::to_owned), None),
    };
    UrlSchemeStatus {
        handler: Some(UrlSchemeHandler { name, path, id: Some(desktop_id), is_current_app }),
        can_claim,
    }
}

/// Ensures a `.desktop` file declaring `x-scheme-handler/<scheme>` exists for this app and returns
/// its desktop ID, reusing packaged/Nix installs without shadowing them.
pub(super) fn ensure_desktop_entry_for_scheme(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
) -> Result<String, UrlSchemeError> {
    let mime = format!("x-scheme-handler/{scheme}");
    for (dir, user_owned) in xdg.applications_dirs() {
        for cand in &identity.candidate_desktop_ids {
            let Ok(contents) = read_file_safe(&dir.join(cand), user_owned) else { continue };
            let info = parse_desktop_file(&contents);
            if !info.hidden && info.handles_mime(&mime) { return Ok(cand.clone()); }
        }
    }
    let user_apps = xdg.user_applications_dir();
    for cand in &identity.candidate_desktop_ids {
        if let Ok(contents) = read_file_safe(&user_apps.join(cand), true) {
            let updated = upsert_desktop_mime_type(&contents, &mime);
            write_atomic_0600(&user_apps, cand, &updated)
                .map_err(|e| UrlSchemeError::Failed(format!("update desktop entry: {e}")))?;
            return Ok(cand.clone());
        }
    }
    let exe_str = identity
        .exe_path
        .as_ref()
        .ok_or_else(|| UrlSchemeError::Failed("could not determine current executable path".into()))?
        .to_str()
        .ok_or_else(|| UrlSchemeError::Failed("current executable path is not valid UTF-8".into()))?;
    let desktop_id = desktop_filename(&identity.app_id);
    let contents = format_scheme_desktop_entry(&identity.app_id, &identity.display_name, exe_str, scheme);
    write_atomic_0600(&user_apps, &desktop_id, &contents)
        .map_err(|e| UrlSchemeError::Failed(format!("write desktop entry: {e}")))?;
    Ok(desktop_id)
}

#[derive(Clone, Copy)]
pub(super) enum SetDefaultStrategy {
    #[cfg(target_os = "linux")]
    XdgMimeWithFallback,
    #[allow(dead_code)]
    MimeappsOnly,
}

impl SetDefaultStrategy {
    fn uses_xdg_mime(self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::XdgMimeWithFallback => true,
            Self::MimeappsOnly => false,
        }
    }
}

fn write_mimeapps_default(config_home: &Path, mime: &str, desktop_id: &str) -> Result<(), UrlSchemeError> {
    let existing = match read_file_safe(&config_home.join("mimeapps.list"), true) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(UrlSchemeError::Failed(format!("read mimeapps.list: {e}"))),
    };
    let updated = set_mimeapps_default(&existing, mime, desktop_id);
    write_atomic_0600(config_home, "mimeapps.list", &updated)
        .map_err(|e| UrlSchemeError::Failed(format!("write mimeapps.list: {e}")))
}

fn apply_default_handler(xdg: &XdgPaths, mime: &str, desktop_id: &str, strategy: SetDefaultStrategy) -> Result<(), UrlSchemeError> {
    match strategy {
        #[cfg(target_os = "linux")]
        SetDefaultStrategy::XdgMimeWithFallback => {
            let ok = std::process::Command::new("xdg-mime")
                .args(["default", desktop_id, mime])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok { Ok(()) } else { write_mimeapps_default(&xdg.config_home, mime, desktop_id) }
        }
        SetDefaultStrategy::MimeappsOnly => write_mimeapps_default(&xdg.config_home, mime, desktop_id),
    }
}

/// Snapshots the prior per-user default handler and claims `scheme` for `identity`.
pub(super) fn claim_in_xdg(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
    strategy: SetDefaultStrategy,
) -> Result<UrlSchemeRestoreToken, UrlSchemeError> {
    let mime = format!("x-scheme-handler/{scheme}");
    let previous_desktop_id = read_file_safe(&xdg.config_home.join("mimeapps.list"), true)
        .ok()
        .and_then(|c| parse_mimeapps_section(&c, "[Default Applications]", &mime).into_iter().next());
    let desktop_id = ensure_desktop_entry_for_scheme(xdg, identity, scheme)?;
    apply_default_handler(xdg, &mime, &desktop_id, strategy)?;
    Ok(UrlSchemeRestoreToken::encode(scheme, &RestorePayload::Linux { previous_desktop_id }))
}

/// Restores the prior default handler or unregisters this app's per-user registration, checking
/// `is_current_app` first so another app's registration is never overwritten.
pub(super) fn restore_in_xdg(
    xdg: &XdgPaths,
    identity: &AppIdentity,
    scheme: &str,
    previous: Option<&UrlSchemeRestoreToken>,
    strategy: SetDefaultStrategy,
) -> Result<UrlSchemeRestore, UrlSchemeError> {
    let previous_desktop_id = match previous {
        Some(tok) => match tok.decode_for_scheme(scheme)? {
            RestorePayload::Linux { previous_desktop_id } => previous_desktop_id,
            _ => return Err(UrlSchemeError::Failed("restore token is for a different platform".into())),
        },
        None => None,
    };
    let current_id = match status_in_xdg(Some(xdg), Some(identity), scheme, strategy.uses_xdg_mime()).handler {
        Some(h) if h.is_current_app => h.id,
        _ => return Ok(UrlSchemeRestore::NotCurrentDefault),
    };
    let mime = format!("x-scheme-handler/{scheme}");
    if let Some(prev_id) = previous_desktop_id {
        if !is_valid_desktop_id(&prev_id) { return Err(UrlSchemeError::Invalid); }
        apply_default_handler(xdg, &mime, &prev_id, strategy)?;
        return Ok(UrlSchemeRestore::Restored);
    }
    match read_file_safe(&xdg.config_home.join("mimeapps.list"), true) {
        Ok(contents) => {
            let updated = remove_mimeapps_default(&contents, &mime);
            write_atomic_0600(&xdg.config_home, "mimeapps.list", &updated)
                .map_err(|e| UrlSchemeError::Failed(format!("update mimeapps.list: {e}")))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(UrlSchemeError::Failed(format!("read mimeapps.list: {e}"))),
    }
    if let Some(id) = current_id.filter(|id| is_valid_desktop_id(id)) {
        let user_apps = xdg.user_applications_dir();
        let path = user_apps.join(&id);
        if let Ok(contents) = read_file_safe(&path, true) {
            let info = parse_desktop_file(&contents);
            if info.rune_managed && info.handles_mime(&mime) {
                let (updated, remaining) = remove_desktop_mime_type(&contents, &mime);
                if remaining == 0 {
                    if let Ok(_lock) = open_dir_lock(&user_apps, &id) { std::fs::remove_file(&path).ok(); }
                } else {
                    write_atomic_0600(&user_apps, &id, &updated).ok();
                }
            }
        }
    }
    Ok(UrlSchemeRestore::Restored)
}

#[cfg(target_os = "linux")]
fn resolve_live_xdg() -> Result<XdgPaths, UrlSchemeError> {
    XdgPaths::from_env(|k| std::env::var_os(k))
        .ok_or_else(|| UrlSchemeError::Unsupported("no XDG or HOME directory configured".into()))
}

#[cfg(target_os = "linux")]
fn spawn_op<T: Send + 'static>(
    reply: Reply<T>,
    work: impl FnOnce() -> Result<T, UrlSchemeError> + Send + 'static,
) {
    let answer = reply.clone();
    if let Err(e) = rune_core::task::spawn("rune url scheme", move || answer.send(work())) {
        reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
    }
}

#[cfg(target_os = "linux")]
pub(super) fn register(scheme: String, reply: Reply<()>) {
    spawn_op(reply, move || {
        claim_in_xdg(&resolve_live_xdg()?, &AppIdentity::resolve_live()?, &scheme, SetDefaultStrategy::XdgMimeWithFallback)?;
        Ok(())
    });
}

#[cfg(target_os = "linux")]
pub(super) fn status(scheme: String, reply: Reply<UrlSchemeStatus>) {
    spawn_op(reply, move || {
        let xdg = XdgPaths::from_env(|k| std::env::var_os(k));
        let identity = AppIdentity::resolve_live().ok();
        Ok(status_in_xdg(xdg.as_ref(), identity.as_ref(), &scheme, true))
    });
}

#[cfg(target_os = "linux")]
pub(super) fn claim(scheme: String, reply: Reply<UrlSchemeRestoreToken>) {
    spawn_op(reply, move || {
        claim_in_xdg(&resolve_live_xdg()?, &AppIdentity::resolve_live()?, &scheme, SetDefaultStrategy::XdgMimeWithFallback)
    });
}

#[cfg(target_os = "linux")]
pub(super) fn restore(scheme: String, previous: Option<UrlSchemeRestoreToken>, reply: Reply<UrlSchemeRestore>) {
    spawn_op(reply, move || {
        restore_in_xdg(&resolve_live_xdg()?, &AppIdentity::resolve_live()?, &scheme, previous.as_ref(), SetDefaultStrategy::XdgMimeWithFallback)
    });
}