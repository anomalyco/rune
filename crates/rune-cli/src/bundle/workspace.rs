//! Virtual Cargo workspace member discovery, `-p <package>` resolution, and Cargo target-directory
//! detection for `rune bundle`.

use std::fs;
use std::path::{Path, PathBuf};

use rune_toml::{DocumentMut, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::BundleArgs;
use crate::bundle::config::{
    env_path, expect_string_array, load_rune_toml_bundle, resolve_relative,
};
use crate::cargo_program;
use crate::config::{
    find_manifest, find_workspace_root, load_crate_meta, parse_toml, query_cargo_target_directory,
    strip_windows_verbatim,
};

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

/// Discovers the bundle target manifest, crate dir, workspace root, package name, and version.
pub(crate) fn load_project_context(
    args: &BundleArgs,
    cwd: &Path,
) -> Result<(Option<PathBuf>, PathBuf, PathBuf, Option<String>, Option<String>), CliError> {
    let manifest_opt = match find_manifest(args.manifest_path.as_deref(), cwd) {
        Ok(path) => Some(path),
        Err(_) if args.manifest_path.is_none() && args.bin_path.is_some() => None,
        Err(err) => return Err(err),
    };
    let Some(initial_manifest) = manifest_opt else {
        return Ok((None, cwd.to_path_buf(), cwd.to_path_buf(), None, None));
    };

    let allow_standalone = args.bin_path.is_some() && args.manifest_path.is_none();
    let Some(member_manifest) = resolve_workspace_member_manifest(
        &initial_manifest,
        args.package.as_deref(),
        allow_standalone,
    )?
    else {
        let dir = initial_manifest.parent().unwrap_or(cwd).to_path_buf();
        return Ok((None, dir.clone(), dir, None, None));
    };

    let meta = load_crate_meta(&member_manifest)?;
    Ok((
        Some(meta.manifest_path),
        meta.crate_dir,
        meta.workspace_root,
        Some(meta.package_name),
        meta.package_version,
    ))
}

/// Resolves `CARGO_TARGET_DIR` (or `CARGO_BUILD_TARGET_DIR`) relative to `cwd`.
pub(crate) fn env_cargo_target_dir(cwd: &Path) -> Option<PathBuf> {
    env_path("CARGO_TARGET_DIR")
        .or_else(|| env_path("CARGO_BUILD_TARGET_DIR"))
        .map(|p| strip_windows_verbatim(resolve_relative(cwd, &p)))
}

/// Resolves Cargo's effective target directory for `manifest_path` from `cwd`, falling back to
/// `CARGO_TARGET_DIR` / `CARGO_BUILD_TARGET_DIR` if `cargo metadata` cannot run.
pub(crate) fn detect_cargo_target_dir(manifest_path: Option<&Path>, cwd: &Path) -> Option<PathBuf> {
    let manifest = manifest_path?;
    if let Ok(dir) = query_cargo_target_directory(&cargo_program(), manifest, cwd) {
        return Some(dir);
    }
    env_cargo_target_dir(cwd)
}

/// Resolves `target_dir` and `out_dir` once during bundle configuration.
///
/// Precedence for `target_dir`:
/// - explicit `--target-dir` (does not invoke `resolve_cargo_target`),
/// - Cargo's resolved `target_directory` when it differs from `<workspace_root>/target`,
/// - `None` when Cargo uses `<workspace_root>/target` (or when both `--bin-path` and an explicit
///   `out_dir` are supplied so Cargo's target directory is unused).
pub(crate) fn resolve_target_and_out_dir(
    args: &BundleArgs,
    config_out_dir: Option<PathBuf>,
    manifest_path: Option<&Path>,
    cwd: &Path,
    workspace_root: &Path,
    resolve_cargo_target: impl FnOnce(Option<&Path>, &Path) -> Option<PathBuf>,
) -> (Option<PathBuf>, PathBuf) {
    let explicit_out_dir = args
        .out_dir
        .as_deref()
        .map(|p| resolve_relative(cwd, p))
        .or(config_out_dir);
    let default_target = workspace_root.join("target");
    let target_dir = match args.target_dir.as_deref() {
        Some(p) => Some(resolve_relative(cwd, p)),
        None if args.bin_path.is_some() && explicit_out_dir.is_some() => None,
        None => resolve_cargo_target(manifest_path, cwd).filter(|dir| dir != &default_target),
    };
    let out_dir = explicit_out_dir.unwrap_or_else(|| {
        target_dir
            .clone()
            .unwrap_or(default_target)
            .join("bundle")
    });
    (target_dir, out_dir)
}
