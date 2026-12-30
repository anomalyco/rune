//! Virtual Cargo workspace member discovery and `-p <package>` resolution for `rune bundle`.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rune_json::Node;
use rune_toml::{DocumentMut, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::config::{env_path, expect_string_array, load_rune_toml_bundle, resolve_relative};
use crate::cargo_program;
use crate::config::{find_workspace_root, parse_toml, strip_windows_verbatim};
use crate::json::parse_doc_slice;

/// Resolves the target member crate's `Cargo.toml` when `manifest_path` points to a virtual
/// workspace (`[workspace]` without `[package]`) or when `-p <package>` targets a sibling member.
pub(crate) fn resolve_workspace_member_manifest(
    manifest_path: &Path,
    cli_package: Option<&str>,
    allow_standalone: bool,
) -> Result<Option<PathBuf>, CliError> {
    let text = fs::read_to_string(manifest_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read {}: {err}",
            manifest_path.display()
        ))
    })?;
    let doc = parse_toml(&text, manifest_path)?;
    let manifest_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?;

    if let Some(pkg_name) = doc.get(&["package", "name"]).and_then(Value::as_str) {
        let Some(requested) = cli_package.filter(|p| *p != pkg_name) else {
            return Ok(Some(manifest_path.to_path_buf()));
        };
        let ws_root = find_workspace_root(manifest_dir)?;
        let ws_manifest = ws_root.join("Cargo.toml");
        if ws_manifest.is_file() {
            let ws_text = fs::read_to_string(&ws_manifest).map_err(|err| {
                error_fmt(format_args!(
                    "failed to read {}: {err}",
                    ws_manifest.display()
                ))
            })?;
            let ws_doc = parse_toml(&ws_text, &ws_manifest)?;
            if ws_doc.get_key("workspace").is_some()
                && let Some((_, path)) = collect_workspace_members(&ws_root, &ws_doc)?
                    .into_iter()
                    .find(|(name, _)| name == requested)
            {
                return Ok(Some(path));
            }
        }
        return Ok(Some(manifest_path.to_path_buf()));
    }

    if doc.get_key("workspace").is_none() {
        return Ok(Some(manifest_path.to_path_buf()));
    }

    let requested = match cli_package {
        Some(p) => Some(p.to_string()),
        None => load_rune_toml_bundle(manifest_dir, manifest_dir)?.and_then(|c| c.package),
    };
    let members = collect_workspace_members(manifest_dir, &doc)?;
    if let Some(target_pkg) = requested {
        if let Some((_, path)) = members.iter().find(|(name, _)| name == &target_pkg) {
            return Ok(Some(path.clone()));
        }
        let avail = format_available_members(&members);
        return Err(error_fmt(format_args!(
            "package `{target_pkg}` not found in workspace {} (available members: {avail})",
            manifest_path.display()
        )));
    }
    if members.len() == 1 {
        return Ok(Some(members[0].1.clone()));
    }
    if allow_standalone {
        return Ok(None);
    }
    let avail = format_available_members(&members);
    Err(error_fmt(format_args!(
        "{} is a virtual workspace with no [package] table; pass `-p <package>` or `--manifest-path <crate>/Cargo.toml` (available members: {avail})",
        manifest_path.display()
    )))
}

fn format_available_members(members: &[(String, PathBuf)]) -> String {
    if members.is_empty() {
        "none".to_string()
    } else {
        members
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn collect_workspace_members(
    ws_root: &Path,
    ws_doc: &DocumentMut,
) -> Result<Vec<(String, PathBuf)>, CliError> {
    let Some(ws) = ws_doc.get_key("workspace").filter(|v| v.is_table()) else {
        return Ok(Vec::new());
    };
    let ws_manifest = ws_root.join("Cargo.toml");
    let member_patterns = match ws.get("members") {
        Some(item) => expect_string_array(item, "workspace.members", &ws_manifest)?,
        None => Vec::new(),
    };
    let exclude_patterns = match ws.get("exclude") {
        Some(item) => expect_string_array(item, "workspace.exclude", &ws_manifest)?,
        None => Vec::new(),
    };

    let mut manifests = Vec::new();
    for pattern in &member_patterns {
        for dir in expand_ws_member_dirs(ws_root, pattern) {
            let rel = dir
                .strip_prefix(ws_root)
                .unwrap_or(&dir)
                .to_string_lossy()
                .replace('\\', "/");
            let excluded = exclude_patterns.iter().any(|ex| {
                let norm = ex.replace('\\', "/").trim_matches('/').to_string();
                !norm.is_empty() && (rel == norm || rel.starts_with(&format!("{norm}/")))
            });
            let explicit = member_patterns.iter().any(|m| {
                let norm = m.replace('\\', "/").trim_matches('/').to_string();
                !norm.contains(['*', '?', '[']) && rel == norm
            });
            if excluded && !explicit {
                continue;
            }
            let manifest = dir.join("Cargo.toml");
            if manifest.is_file() && !manifests.contains(&manifest) {
                manifests.push(manifest);
            }
        }
    }

    let mut out = Vec::new();
    for path in manifests {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let doc = parse_toml(&text, &path)?;
        if let Some(name) = doc.get(&["package", "name"]).and_then(Value::as_str) {
            out.push((name.to_string(), path));
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| (&a.0, &a.1) < (&b.0, &b.1));
    Ok(out)
}

fn expand_ws_member_dirs(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    for part in pattern
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        let mut next = Vec::new();
        for dir in dirs {
            if part.contains(['*', '?', '[']) {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if matches!(name_str.as_ref(), "target" | ".git" | "node_modules") {
                        continue;
                    }
                    if entry.file_type().is_ok_and(|ft| ft.is_dir())
                        && crate::glob::matches(&name_str, part)
                    {
                        next.push(entry.path());
                    }
                }
            } else {
                let child = dir.join(part);
                if child.is_dir() {
                    next.push(child);
                }
            }
        }
        dirs = next;
    }
    rune_core::sort::small_sort_unstable_by(&mut dirs, |a, b| a < b);
    dirs.dedup();
    dirs
}

/// Computes the default `rune bundle` output directory (`<target-dir>/bundle`).
///
/// When `resolve_cargo_config` is `false` (used by `resolve_bundle_config_with_env` so callers
/// with an injected environment stay isolated from the host's Cargo configuration), an omitted
/// `--target-dir` resolves directly to `workspace_root.join("target")`.
pub(crate) fn default_bundle_out_dir(
    explicit_target_dir: Option<&Path>,
    manifest_path: Option<&Path>,
    workspace_root: &Path,
    cwd: &Path,
    resolve_cargo_config: bool,
) -> PathBuf {
    let target_root = if resolve_cargo_config {
        resolve_cargo_target_dir(explicit_target_dir, manifest_path, workspace_root, Some(cwd))
    } else {
        explicit_target_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace_root.join("target"))
    };
    target_root.join("bundle")
}

/// Resolves the effective Cargo target directory for `rune bundle`.
///
/// Precedence:
/// 1. Explicit `--target-dir` (`explicit`).
/// 2. `cargo metadata --no-deps --offline --format-version 1` (`target_directory`), which honors
///    `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, `.cargo/config.toml` / `.cargo/config`
///    `[build] target-dir` across `cwd` ancestors and `$CARGO_HOME`, relative paths, and workspace
///    roots.
/// 3. Fallback when `cargo metadata` cannot run (no manifest, missing `cargo`, or non-zero exit):
///    `CARGO_TARGET_DIR`, then `CARGO_BUILD_TARGET_DIR`, then `workspace_root.join("target")`.
pub(crate) fn resolve_cargo_target_dir(
    explicit: Option<&Path>,
    manifest_path: Option<&Path>,
    workspace_root: &Path,
    cwd: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    let cargo = cargo_program();
    resolve_cargo_target_dir_with(&cargo, manifest_path, workspace_root, cwd, &[], &[])
}

/// Testable core of [`resolve_cargo_target_dir`] accepting an explicit `cargo` binary and
/// per-invocation environment overrides (`env_remove` applied before `env_set`) so parallel tests
/// never mutate process-wide environment variables.
pub(crate) fn resolve_cargo_target_dir_with(
    cargo: &OsStr,
    manifest_path: Option<&Path>,
    workspace_root: &Path,
    cwd: Option<&Path>,
    env_remove: &[&str],
    env_set: &[(&str, &OsStr)],
) -> PathBuf {
    if let Some(manifest) = manifest_path
        && let Some(dir) = query_cargo_target_dir(cargo, manifest, cwd, env_remove, env_set)
    {
        return dir;
    }
    let lookup = |key: &str| -> Option<PathBuf> {
        if let Some((_, val)) = env_set.iter().rev().find(|(k, _)| *k == key) {
            return (!val.is_empty()).then(|| PathBuf::from(val));
        }
        if env_remove.contains(&key) {
            return None;
        }
        env_path(key)
    };
    if let Some(dir) = lookup("CARGO_TARGET_DIR").or_else(|| lookup("CARGO_BUILD_TARGET_DIR")) {
        let base = cwd.unwrap_or(workspace_root);
        return strip_windows_verbatim(resolve_relative(base, &dir));
    }
    workspace_root.join("target")
}

fn query_cargo_target_dir(
    cargo: &OsStr,
    manifest_path: &Path,
    cwd: Option<&Path>,
    env_remove: &[&str],
    env_set: &[(&str, &OsStr)],
) -> Option<PathBuf> {
    let mut cmd = Command::new(cargo);
    cmd.args([
        "metadata",
        "--no-deps",
        "--offline",
        "--format-version",
        "1",
        "--manifest-path",
    ])
    .arg(manifest_path)
    .stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for key in env_remove {
        cmd.env_remove(key);
    }
    for (key, val) in env_set {
        cmd.env(key, val);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_cargo_target_dir(&output.stdout)
}

/// Extracts `target_directory` from `cargo metadata --format-version 1` JSON output.
pub(crate) fn parse_cargo_target_dir(stdout: &[u8]) -> Option<PathBuf> {
    let doc = parse_doc_slice(stdout).ok()?;
    let raw = doc.root().get("target_directory").and_then(Node::as_str)?;
    if raw.is_empty() {
        return None;
    }
    Some(strip_windows_verbatim(PathBuf::from(raw)))
}