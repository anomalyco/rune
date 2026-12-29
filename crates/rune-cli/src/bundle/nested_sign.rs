//! Inside-out macOS nested code signing (with per-path entitlements and optional preservation of
//! existing nested signatures) and Windows PE signing exclusion matching for `rune bundle`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use rune_toml::Value;

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::CommandSpec;
use crate::bundle::config::{
    expect_bool, expect_string, expect_string_array, invalid_field, resolve_relative,
};
use crate::bundle::macos::MacSignMode;

/// Maximum directory recursion depth when scanning `Contents/` for nested macOS code objects.
const MAX_NESTED_WALK_DEPTH: usize = 32;

/// Unmerged TOML overlay for nested signing options in `[bundle]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileNestedSignConfig {
    pub nested_entitlements: BTreeMap<String, PathBuf>,
    pub preserve_nested_signatures: Option<bool>,
    pub sign_exclude: Option<Vec<String>>,
}

/// Resolved nested signing options for one `rune bundle` execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NestedSignConfig {
    /// macOS: map of bundle-relative path (for example `Contents/Frameworks/Helper.app`) to its
    /// entitlements plist.
    pub nested_entitlements: BTreeMap<String, PathBuf>,
    /// macOS: when `true`, leave nested code objects' existing signatures untouched unless they
    /// have an explicit entry in [`Self::nested_entitlements`].
    pub preserve_nested_signatures: bool,
    /// Windows: bundle-relative paths or directory prefixes (`dir/`, `dir/*`, `dir/**`) of
    /// third-party nested `.exe` / `.dll` files to skip during Stage 1 signing.
    pub sign_exclude: Vec<String>,
}

impl FileNestedSignConfig {
    pub(crate) fn parse(table: &Value, path: &Path, base_dir: &Path) -> Result<Self, CliError> {
        let mut out = Self::default();
        if let Some(item) = table.get("nested_entitlements") {
            let sub = item.as_table().ok_or_else(|| {
                invalid_field(
                    path,
                    "nested_entitlements",
                    "must be a table of \"REL/PATH\" = \"ENTITLEMENTS.plist\"",
                )
            })?;
            for (k, v) in sub {
                let norm = normalize_rel_path(k);
                if norm.is_empty() {
                    return Err(invalid_field(
                        path,
                        "nested_entitlements",
                        "keys must be non-empty bundle-relative paths",
                    ));
                }
                let raw = expect_string(v, &format!("nested_entitlements.{k}"), path)?;
                out.nested_entitlements
                    .insert(norm, resolve_relative(base_dir, Path::new(&raw)));
            }
        }
        out.preserve_nested_signatures = table
            .get("preserve_nested_signatures")
            .map(|v| expect_bool(v, "preserve_nested_signatures", path))
            .transpose()?;
        out.sign_exclude = table
            .get("sign_exclude")
            .map(|v| expect_string_array(v, "sign_exclude", path))
            .transpose()?;
        Ok(out)
    }

    pub(crate) fn apply_overlay(&mut self, other: Self) {
        for (k, v) in other.nested_entitlements {
            self.nested_entitlements.insert(k, v);
        }
        if other.preserve_nested_signatures.is_some() {
            self.preserve_nested_signatures = other.preserve_nested_signatures;
        }
        if other.sign_exclude.is_some() {
            self.sign_exclude = other.sign_exclude;
        }
    }

    pub(crate) fn resolve(self) -> NestedSignConfig {
        NestedSignConfig {
            nested_entitlements: self.nested_entitlements,
            preserve_nested_signatures: self.preserve_nested_signatures.unwrap_or(false),
            sign_exclude: self.sign_exclude.unwrap_or_default(),
        }
    }
}

/// Normalizes a bundle-relative path to forward slashes without leading `./`/`/` or trailing `/`.
pub fn normalize_rel_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_matches('/').to_string()
}

/// Returns `true` when `rel` (a bundle-relative path) matches any entry in `excludes`
/// (ASCII case-insensitive; supports exact paths, `dir/`, `dir/*`, and `dir/**`).
pub fn is_excluded_rel_path(rel: &str, excludes: &[String]) -> bool {
    if excludes.is_empty() {
        return false;
    }
    let rel_lower = normalize_rel_path(rel).to_ascii_lowercase();
    for raw in excludes {
        let trimmed = raw.trim().replace('\\', "/");
        let trimmed = trimmed.strip_prefix("./").unwrap_or(&trimmed).trim_start_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        if let Some(prefix) = trimmed.strip_suffix("/**") {
            let p = prefix.trim_end_matches('/').to_ascii_lowercase();
            if !p.is_empty()
                && rel_lower.strip_prefix(&p).is_some_and(|rest| rest.starts_with('/'))
            {
                return true;
            }
        } else if let Some(prefix) = trimmed.strip_suffix("/*") {
            let p = prefix.trim_end_matches('/').to_ascii_lowercase();
            if !p.is_empty()
                && rel_lower
                    .strip_prefix(&p)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .is_some_and(|rest| !rest.contains('/'))
            {
                return true;
            }
        } else if trimmed.ends_with('/') {
            let p = trimmed.trim_end_matches('/').to_ascii_lowercase();
            if !p.is_empty()
                && rel_lower.strip_prefix(&p).is_some_and(|rest| rest.starts_with('/'))
            {
                return true;
            }
        } else if rel_lower == trimmed.to_ascii_lowercase() {
            return true;
        }
    }
    false
}

/// Builds a single non-`--deep` `codesign` command for `target` with optional `entitlements`.
/// Explicit identities always pass `--options runtime --timestamp`.
pub fn build_codesign_target_command(
    target: &Path,
    mode: &MacSignMode,
    entitlements: Option<&Path>,
) -> CommandSpec {
    build_codesign_target_command_with_id(target, mode, entitlements, None)
}

/// Like [`build_codesign_target_command`], optionally passing `--identifier <id>` (used for
/// standalone nested helpers such as `[bundle.privileged_updater]`).
pub fn build_codesign_target_command_with_id(
    target: &Path,
    mode: &MacSignMode,
    entitlements: Option<&Path>,
    identifier: Option<&str>,
) -> CommandSpec {
    let mut args = vec!["--force".to_string()];
    match mode {
        MacSignMode::AdHoc => {
            if let Some(id) = identifier {
                args.push("--identifier".to_string());
                args.push(id.to_string());
            }
            args.push("--sign".to_string());
            args.push("-".to_string());
        }
        MacSignMode::Identity { identity, .. } => {
            args.push("--options".to_string());
            args.push("runtime".to_string());
            args.push("--timestamp".to_string());
            if let Some(id) = identifier {
                args.push("--identifier".to_string());
                args.push(id.to_string());
            }
            args.push("--sign".to_string());
            args.push(identity.clone());
            if let Some(ent) = entitlements {
                args.push("--entitlements".to_string());
                args.push(ent.to_string_lossy().into_owned());
            }
        }
    }
    args.push(target.to_string_lossy().into_owned());
    CommandSpec::new("codesign", args)
}

fn is_nested_bundle_dir(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ["app", "appex", "xpc", "framework", "bundle", "plugin"]
        .iter()
        .any(|cand| ext.eq_ignore_ascii_case(cand))
}

fn is_macho_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("class"))
    {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    matches!(
        u32::from_be_bytes(magic),
        0xFEED_FACE
            | 0xCEFA_EDFE
            | 0xFEED_FACF
            | 0xCFFA_EDFE
            | 0xCAFE_BABE
            | 0xBEBA_FECA
            | 0xCAFE_BABF
            | 0xBFBA_FECA
    )
}

fn is_signable_nested_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dylib") || e.eq_ignore_ascii_case("so"))
    {
        return true;
    }
    is_macho_file(path)
}

/// Plans deterministic inside-out `codesign` commands for `app_dir` without `--deep`.
///
/// Nested bundles (`.app`, `.appex`, `.xpc`, `.framework`, `.bundle`, `.plugin`), dynamic
/// libraries (`.dylib`, `.so`), and Mach-O executables inside `Contents/` are signed deepest-first
/// (skipping symlinks such as `Versions/Current` and skipping the outer `Contents/MacOS/<main_bin>`
/// which is signed with `app_dir`). Each nested target receives its configured entry from
/// `cfg.nested_entitlements` (if any); when `cfg.preserve_nested_signatures` is `true`, nested
/// targets without an explicit `nested_entitlements` entry are left untouched. The outer `app_dir`
/// is always signed last with `mode`'s entitlements.
pub fn plan_macos_codesign_commands(
    app_dir: &Path,
    main_bin: &str,
    mode: &MacSignMode,
    cfg: &NestedSignConfig,
) -> Result<Vec<CommandSpec>, CliError> {
    plan_macos_codesign_commands_with_identifiers(app_dir, main_bin, mode, cfg, &BTreeMap::new())
}

/// Like [`plan_macos_codesign_commands`], also attaching explicit `--identifier` values keyed by
/// normalized bundle-relative path (while still honoring `cfg.preserve_nested_signatures`).
pub fn plan_macos_codesign_commands_with_identifiers(
    app_dir: &Path,
    main_bin: &str,
    mode: &MacSignMode,
    cfg: &NestedSignConfig,
    identifiers: &BTreeMap<String, String>,
) -> Result<Vec<CommandSpec>, CliError> {
    let contents = app_dir.join("Contents");
    let main_rel = format!("Contents/MacOS/{main_bin}");
    let mut targets: Vec<(usize, String, PathBuf)> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = Vec::new();
    if fs::symlink_metadata(&contents).is_ok_and(|m| m.is_dir()) {
        stack.push((contents, 1));
    }

    while let Some((dir, depth)) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|err| {
            error_fmt(format_args!("failed to read {}: {err}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to read entry in {}: {err}", dir.display()))
            })?;
            let file_type = entry.file_type().map_err(|err| {
                error_fmt(format_args!("failed to stat {}: {err}", entry.path().display()))
            })?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            let Ok(rel_path) = path.strip_prefix(app_dir) else {
                continue;
            };
            let rel = normalize_rel_path(&rel_path.to_string_lossy());
            let next_depth = depth + 1;
            if file_type.is_dir() {
                if is_nested_bundle_dir(&path) {
                    targets.push((next_depth, rel, path.clone()));
                }
                if next_depth <= MAX_NESTED_WALK_DEPTH {
                    stack.push((path, next_depth));
                }
            } else if file_type.is_file()
                && rel != main_rel
                && (is_signable_nested_file(&path) || identifiers.contains_key(&rel))
            {
                targets.push((next_depth, rel, path));
            }
        }
    }

    targets.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut commands = Vec::with_capacity(targets.len() + 1);
    for (_, rel, path) in targets {
        let ent = cfg.nested_entitlements.get(&rel).map(PathBuf::as_path);
        if cfg.preserve_nested_signatures && ent.is_none() {
            continue;
        }
        let id = identifiers.get(&rel).map(String::as_str);
        commands.push(build_codesign_target_command_with_id(&path, mode, ent, id));
    }

    let outer_ent = match mode {
        MacSignMode::Identity { entitlements, .. } => entitlements.as_deref(),
        MacSignMode::AdHoc => None,
    };
    commands.push(build_codesign_target_command(app_dir, mode, outer_ent));
    Ok(commands)
}
