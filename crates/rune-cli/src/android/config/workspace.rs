//! Workspace member discovery for `rune android` manifests.

use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::Item;

use crate::CliError;
use crate::args::error_fmt;
use crate::config::parse_toml;

use super::{expect_string_array, load_rune_toml_android};

/// Resolves the member crate `Cargo.toml` when `manifest_path` is a virtual workspace manifest
/// (no `[package]` table) or when `-p <package>` targets another member of the same workspace.
pub(super) fn resolve_target_manifest(
    manifest_path: &Path,
    cli_package: Option<&str>,
) -> Result<PathBuf, CliError> {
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

    if let Some(pkg_name) = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("name"))
        .and_then(Item::as_str)
    {
        let Some(requested) = cli_package else {
            return Ok(manifest_path.to_path_buf());
        };
        if requested == pkg_name {
            return Ok(manifest_path.to_path_buf());
        }
        let ws_root = crate::config::find_workspace_root(manifest_dir)?;
        let ws_manifest = ws_root.join("Cargo.toml");
        if ws_manifest.is_file() {
            let ws_text = fs::read_to_string(&ws_manifest).map_err(|err| {
                error_fmt(format_args!(
                    "failed to read {}: {err}",
                    ws_manifest.display()
                ))
            })?;
            let ws_doc = parse_toml(&ws_text, &ws_manifest)?;
            if ws_doc.get("workspace").is_some() {
                if let Some(found) = find_workspace_member_by_name(&ws_root, &ws_doc, requested)? {
                    return Ok(found);
                }
            }
        }
        return Ok(manifest_path.to_path_buf());
    }

    if doc.get("workspace").is_none() {
        return Ok(manifest_path.to_path_buf());
    }

    // Virtual workspace: allow `-p <package>` or `[android].package` in workspace `rune.toml`.
    let requested = match cli_package {
        Some(p) => Some(p.to_string()),
        None => load_rune_toml_android(manifest_dir, manifest_dir)?.and_then(|cfg| cfg.package),
    };

    let members = collect_workspace_member_packages(manifest_dir, &doc)?;
    if let Some(target_pkg) = requested {
        if let Some((_, path)) = members.iter().find(|(name, _)| name == &target_pkg) {
            return Ok(path.clone());
        }
        let available: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
        return Err(error_fmt(format_args!(
            "package `{target_pkg}` not found in workspace {} (available members: {})",
            manifest_path.display(),
            if available.is_empty() {
                "none".to_string()
            } else {
                available.join(", ")
            }
        )));
    }

    if members.len() == 1 {
        return Ok(members[0].1.clone());
    }

    let available: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
    Err(error_fmt(format_args!(
        "{} is a virtual workspace with no [package] table; pass `-p <package>` or `--manifest-path <crate>/Cargo.toml` (available members: {})",
        manifest_path.display(),
        if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        }
    )))
}

fn find_workspace_member_by_name(
    ws_root: &Path,
    ws_doc: &toml_edit::DocumentMut,
    target_pkg: &str,
) -> Result<Option<PathBuf>, CliError> {
    let members = collect_workspace_member_packages(ws_root, ws_doc)?;
    Ok(members
        .into_iter()
        .find(|(name, _)| name == target_pkg)
        .map(|(_, path)| path))
}

fn collect_workspace_member_packages(
    ws_root: &Path,
    ws_doc: &toml_edit::DocumentMut,
) -> Result<Vec<(String, PathBuf)>, CliError> {
    let Some(ws) = ws_doc.get("workspace").and_then(Item::as_table_like) else {
        return Ok(Vec::new());
    };
    let member_patterns = match ws.get("members") {
        Some(item) => expect_string_array(item, "workspace.members", &ws_root.join("Cargo.toml"))?,
        None => Vec::new(),
    };
    let exclude_patterns = match ws.get("exclude") {
        Some(item) => expect_string_array(item, "workspace.exclude", &ws_root.join("Cargo.toml"))?,
        None => Vec::new(),
    };

    let mut manifest_paths = Vec::new();
    for pattern in &member_patterns {
        for dir in expand_ws_member_dirs(ws_root, pattern)? {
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
            if manifest.is_file() && !manifest_paths.contains(&manifest) {
                manifest_paths.push(manifest);
            }
        }
    }

    let mut out = Vec::new();
    for path in manifest_paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
            continue;
        };
        if let Some(name) = doc
            .get("package")
            .and_then(Item::as_table_like)
            .and_then(|p| p.get("name"))
            .and_then(Item::as_str)
        {
            out.push((name.to_string(), path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn expand_ws_member_dirs(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, CliError> {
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
    dirs.sort();
    dirs.dedup();
    Ok(dirs)
}
