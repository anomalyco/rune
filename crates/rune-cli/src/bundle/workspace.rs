//! Virtual Cargo workspace member discovery and `-p <package>` resolution for `rune bundle`.

use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item};

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::config::{expect_string_array, load_rune_toml_bundle};
use crate::config::{find_workspace_root, parse_toml};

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

    if let Some(pkg_name) = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("name"))
        .and_then(Item::as_str)
    {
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
            if ws_doc.get("workspace").is_some()
                && let Some((_, path)) = collect_workspace_members(&ws_root, &ws_doc)?
                    .into_iter()
                    .find(|(name, _)| name == requested)
            {
                return Ok(Some(path));
            }
        }
        return Ok(Some(manifest_path.to_path_buf()));
    }

    if doc.get("workspace").is_none() {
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
    let Some(ws) = ws_doc.get("workspace").and_then(Item::as_table_like) else {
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
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(doc) = text.parse::<DocumentMut>()
            && let Some(name) = doc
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
    dirs.sort();
    dirs.dedup();
    dirs
}