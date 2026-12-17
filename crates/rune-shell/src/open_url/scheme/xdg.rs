//! Pure Freedesktop XDG Base Directory path resolution, `.desktop` entry parsing/rewriting,
//! and `mimeapps.list` INI parsing/rewriting shared by the Linux URL scheme backend and tests.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::login_item::linux::{
    desktop_filename, escape_desktop_string, format_exec_arg, legacy_desktop_filename,
    preferred_exe_from_env, unescape_desktop_string,
};
use crate::login_item::validate_app_id;

use super::UrlSchemeError;

/// Resolved XDG Base Directory paths for URL scheme discovery and registration.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct XdgPaths {
    pub config_home: PathBuf,
    pub config_dirs: Vec<PathBuf>,
    pub data_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    pub desktop_envs: Vec<String>,
    pub path_env: Option<OsString>,
}

impl XdgPaths {
    /// Resolves XDG directories per the XDG Base Directory specification. Returns `None` when
    /// neither absolute XDG home paths nor an absolute `$HOME` are configured.
    #[doc(hidden)] pub fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let abs = |key: &str| {
            var(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let home = abs("HOME");
        let config_home =
            abs("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")))?;
        let data_home = abs("XDG_DATA_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")))?;
        let config_dirs = parse_dir_list(var("XDG_CONFIG_DIRS"), &["/etc/xdg"]);
        let data_dirs = parse_dir_list(var("XDG_DATA_DIRS"), &["/usr/local/share", "/usr/share"]);
        let desktop_envs = var("XDG_CURRENT_DESKTOP")
            .and_then(|v| v.into_string().ok())
            .map(|raw| {
                raw.split(':')
                    .map(|p| p.trim().to_ascii_lowercase())
                    .filter(|p| {
                        !p.is_empty()
                            && p.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let path_env = var("PATH").filter(|v| !v.is_empty());
        Some(Self { config_home, config_dirs, data_home, data_dirs, desktop_envs, path_env })
    }

    #[doc(hidden)] pub fn user_applications_dir(&self) -> PathBuf {
        self.data_home.join("applications")
    }

    /// All `mimeapps.list` paths in Freedesktop priority order: `(path, user_owned)`.
    #[doc(hidden)] pub fn mimeapps_search_paths(&self) -> Vec<(PathBuf, bool)> {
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
    #[doc(hidden)] pub fn applications_dirs(&self) -> Vec<(PathBuf, bool)> {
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
        if !parsed.is_empty() {
            return parsed;
        }
    }
    defaults.iter().map(PathBuf::from).collect()
}

/// Resolved identity of the running Linux app for `.desktop` matching and generation.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct AppIdentity {
    pub explicit_app_id: Option<String>,
    pub app_id: String,
    pub display_name: String,
    pub exe_path: Option<PathBuf>,
    pub explicit_desktop_ids: Vec<String>,
    pub candidate_desktop_ids: Vec<String>,
}

impl AppIdentity {
    #[doc(hidden)] pub fn from_parts(
        explicit_app_id: Option<&str>,
        exe_path: Option<PathBuf>,
    ) -> Result<Self, UrlSchemeError> {
        let exe_stem = exe_path
            .as_ref()
            .and_then(|p| p.file_stem()?.to_str())
            .and_then(|s| validate_app_id(s).ok())
            .map(str::to_owned);
        let explicit = match explicit_app_id {
            Some(id) => Some(
                validate_app_id(id)
                    .map_err(|e| UrlSchemeError::Failed(format!("invalid app id: {e}")))?
                    .to_owned(),
            ),
            None => None,
        };
        let app_id = explicit
            .clone()
            .or_else(|| exe_stem.clone())
            .ok_or_else(|| {
                UrlSchemeError::Failed("could not determine app id; call rune::set_app_id".into())
            })?;
        let mut explicit_desktop_ids = Vec::new();
        if let Some(id) = &explicit {
            explicit_desktop_ids.push(desktop_filename(id));
            if let Some(legacy) = legacy_desktop_filename(id)
                && !explicit_desktop_ids.iter().any(|c| c == legacy)
            {
                explicit_desktop_ids.push(legacy.to_owned());
            }
        }
        let mut candidate_desktop_ids = explicit_desktop_ids.clone();
        let primary = desktop_filename(&app_id);
        if !candidate_desktop_ids.iter().any(|c| c == &primary) {
            candidate_desktop_ids.push(primary);
        }
        if let Some(stem) = exe_stem {
            let stem_desktop = desktop_filename(&stem);
            if !candidate_desktop_ids.iter().any(|c| c == &stem_desktop) {
                candidate_desktop_ids.push(stem_desktop);
            }
        }
        let display_name = app_id.clone();
        Ok(Self {
            explicit_app_id: explicit,
            app_id,
            display_name,
            exe_path,
            explicit_desktop_ids,
            candidate_desktop_ids,
        })
    }

    #[doc(hidden)] pub fn resolve_with_env(
        explicit_app_id: Option<&str>,
        var: impl Fn(&str) -> Option<OsString>,
        current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
    ) -> Result<Self, UrlSchemeError> {
        Self::from_parts(explicit_app_id, preferred_exe_from_env(var, current_exe).ok())
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn resolve_live() -> Result<Self, UrlSchemeError> {
        Self::resolve_with_env(
            crate::app::app_id(),
            |k| std::env::var_os(k),
            std::env::current_exe,
        )
    }
}

/// Validates a desktop file ID so it cannot traverse directories or inject INI lines.
#[doc(hidden)] pub fn is_valid_desktop_id(id: &str) -> bool {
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
#[doc(hidden)] pub struct DesktopInfo {
    pub name: Option<String>,
    pub exec_exe: Option<String>,
    pub mime_types: Vec<String>,
    pub hidden: bool,
    pub rune_app_id: Option<String>,
    pub rune_managed: bool,
}

impl DesktopInfo {
    #[doc(hidden)] pub fn handles_mime(&self, mime: &str) -> bool {
        self.mime_types.iter().any(|m| m.eq_ignore_ascii_case(mime))
    }
}

/// Extracts the first executable argument from a Desktop Entry `Exec=` value.
#[doc(hidden)] pub fn extract_exec_exe(raw_exec: &str) -> Option<String> {
    let unescaped = unescape_desktop_string(raw_exec);
    let s = unescaped.trim_start();
    let token = if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some(esc @ ('"' | '`' | '$' | '\\')) => out.push(esc),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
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
#[doc(hidden)] pub fn parse_desktop_file(contents: &str) -> DesktopInfo {
    let mut info = DesktopInfo::default();
    let mut in_entry = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        match (key.trim(), value.trim()) {
            ("Name", v) => {
                let name = unescape_desktop_string(v);
                if !name.trim().is_empty() {
                    info.name = Some(name.into_owned());
                }
            }
            ("Exec", v) => info.exec_exe = extract_exec_exe(v),
            ("MimeType", v) => {
                info.mime_types = v
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            ("Hidden", v) => info.hidden = v.eq_ignore_ascii_case("true"),
            ("X-Rune-AppId", v) => {
                let id = unescape_desktop_string(v);
                if !id.is_empty() {
                    info.rune_app_id = Some(id.into_owned());
                }
            }
            ("X-Rune-Managed", v) => info.rune_managed = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    info
}

/// Formats a new Rune-managed per-user `.desktop` entry for `x-scheme-handler/<scheme>`.
#[doc(hidden)] pub fn format_scheme_desktop_entry(
    app_id: &str,
    display_name: &str,
    exe: &str,
    scheme: &str,
) -> String {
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
            if in_entry && !replaced {
                insert_idx = Some(out.len());
            }
            in_entry = trimmed == "[Desktop Entry]";
            saw_entry |= in_entry;
            out.push(line.to_owned());
            continue;
        }
        if in_entry && let Some((key, val)) = trimmed.split_once('=') && key.trim() == "MimeType" {
            let mut entries: Vec<String> = val
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            edit(&mut entries);
            remaining = entries.len();
            out.push(if entries.is_empty() {
                "MimeType=".to_owned()
            } else {
                format!("MimeType={};", entries.join(";"))
            });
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
    if !result.is_empty() {
        result.push('\n');
    }
    (result, remaining)
}

/// Inserts `mime` into `[Desktop Entry]`'s `MimeType=` list while preserving all other entries.
#[doc(hidden)] pub fn upsert_desktop_mime_type(contents: &str, mime: &str) -> String {
    rewrite_desktop_mime_types(contents, Some(mime), |entries| {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(mime)) {
            entries.push(mime.to_owned());
        }
    })
    .0
}

/// Removes `mime` from `[Desktop Entry]`'s `MimeType=` list, returning `(updated, remaining_count)`.
#[doc(hidden)] pub fn remove_desktop_mime_type(contents: &str, mime: &str) -> (String, usize) {
    rewrite_desktop_mime_types(contents, None, |entries| {
        entries.retain(|e| !e.eq_ignore_ascii_case(mime));
    })
}

/// Parses valid desktop IDs listed for `mime` in `section` of a `mimeapps.list` file.
#[doc(hidden)] pub fn parse_mimeapps_section(contents: &str, section: &str, mime: &str) -> Vec<String> {
    let mut in_section = false;
    let mut ids = Vec::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == section;
            continue;
        }
        if in_section
            && let Some((key, val)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case(mime)
        {
            ids.extend(
                val.split(';')
                    .map(str::trim)
                    .filter(|s| is_valid_desktop_id(s))
                    .map(str::to_owned),
            );
        }
    }
    ids
}

/// Formats a `[Default Applications]` entry for `mime`: single ID omits a trailing semicolon
/// (`mime=id`) while multi-ID fallback lists use Freedesktop `;`-separated form (`mime=id1;id2;`).
fn format_mimeapps_defaults_entry(mime: &str, desktop_ids: &[&str]) -> String {
    if desktop_ids.len() == 1 {
        format!("{mime}={}", desktop_ids[0])
    } else {
        format!("{mime}={};", desktop_ids.join(";"))
    }
}

/// Sets `mime` under `[Default Applications]` in `mimeapps.list` to `desktop_ids` (removing it if
/// empty), preserving comments, blank lines, and unrelated sections/keys. Also unblocks every ID
/// in `desktop_ids` from `[Removed Associations]`.
#[doc(hidden)] pub fn set_mimeapps_defaults(contents: &str, mime: &str, desktop_ids: &[&str]) -> String {
    if desktop_ids.is_empty() {
        return remove_mimeapps_default(contents, mime);
    }
    let entry = format_mimeapps_defaults_entry(mime, desktop_ids);
    let mut out = Vec::new();
    let mut section: Option<String> = None;
    let (mut saw_defaults, mut replaced) = (false, false);
    let mut insert_idx = None;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if section.as_deref() == Some("[Default Applications]") && !replaced {
                insert_idx = Some(out.len());
            }
            section = Some(trimmed.to_owned());
            saw_defaults |= trimmed == "[Default Applications]";
            out.push(line.to_owned());
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') && key.trim().eq_ignore_ascii_case(mime) {
            match section.as_deref() {
                Some("[Default Applications]") => {
                    if !replaced {
                        out.push(entry.clone());
                        replaced = true;
                    }
                    continue;
                }
                Some("[Removed Associations]") => {
                    let kept: Vec<&str> = val
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !desktop_ids.contains(s))
                        .collect();
                    if !kept.is_empty() {
                        out.push(format!("{mime}={};", kept.join(";")));
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(line.to_owned());
    }
    if !replaced {
        if let Some(idx) = insert_idx {
            out.insert(idx, entry);
        } else if saw_defaults {
            out.push(entry);
        } else {
            if !out.is_empty() && !out.last().is_some_and(String::is_empty) {
                out.push(String::new());
            }
            out.push("[Default Applications]".to_owned());
            out.push(entry);
        }
    }
    let mut result = out.join("\n");
    result.push('\n');
    result
}

/// Sets `mime=desktop_id` under `[Default Applications]` in `mimeapps.list`, preserving comments,
/// blank lines, and unrelated sections/keys. Also unblocks `desktop_id` from `[Removed Associations]`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn set_mimeapps_default(contents: &str, mime: &str, desktop_id: &str) -> String {
    set_mimeapps_defaults(contents, mime, &[desktop_id])
}

/// Removes every ID in `desktop_ids` from `mime` under `[Removed Associations]` in `mimeapps.list`.
/// Returns `Some(updated)` only when at least one blocked entry was removed.
#[doc(hidden)] pub fn unblock_removed_associations(
    contents: &str,
    mime: &str,
    desktop_ids: &[&str],
) -> Option<String> {
    if desktop_ids.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let mut in_removed = false;
    let mut changed = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_removed = trimmed == "[Removed Associations]";
            out.push(line.to_owned());
            continue;
        }
        if in_removed
            && let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case(mime)
        {
            let parts: Vec<&str> = val.split(';').map(str::trim).filter(|s| !s.is_empty()).collect();
            if parts.iter().any(|s| desktop_ids.contains(s)) {
                changed = true;
                let kept: Vec<&str> =
                    parts.into_iter().filter(|s| !desktop_ids.contains(s)).collect();
                if !kept.is_empty() {
                    out.push(format!("{mime}={};", kept.join(";")));
                }
                continue;
            }
        }
        out.push(line.to_owned());
    }
    if !changed {
        return None;
    }
    let mut result = out.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    Some(result)
}

/// Removes `mime=...` from `[Default Applications]` in `mimeapps.list`, preserving everything else.
#[doc(hidden)] pub fn remove_mimeapps_default(contents: &str, mime: &str) -> String {
    let mut out = Vec::new();
    let mut in_defaults = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_defaults = trimmed == "[Default Applications]";
            out.push(line.to_owned());
            continue;
        }
        if in_defaults
            && let Some((key, _)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case(mime)
        {
            continue;
        }
        out.push(line.to_owned());
    }
    let mut result = out.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}
