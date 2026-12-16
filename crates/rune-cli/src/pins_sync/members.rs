//! Workspace member discovery for `rune pins sync`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rune_json::Node;
use rune_toml::{DocumentMut, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::glob;
use crate::json::parse_doc_slice;

/// Folders a wildcard member never descends into.
const SKIPPED_DIRS: &[&str] = &["target", ".git", "node_modules"];

/// Lists the manifests of every workspace member.
///
/// Asks `cargo metadata --no-deps --offline` first: it is Cargo's own answer, so glob members,
/// `exclude`, and path dependencies that join the workspace without being listed all come out
/// right, and it reads no dependency and touches no network. When Cargo is missing or refuses
/// the manifest, falls back to expanding `[workspace] members` by hand.
pub(super) fn member_manifests(
    cargo: &OsStr,
    root: &Path,
    ws_manifest: &Path,
    ws_doc: &DocumentMut,
) -> Result<Vec<PathBuf>, CliError> {
    match cargo_metadata_members(cargo, ws_manifest) {
        Ok(manifests) => Ok(manifests),
        Err(reason) => {
            eprintln!("rune pins sync: note: {reason}; reading members from [workspace] instead");
            fallback_member_manifests(root, ws_doc)
        }
    }
}

fn cargo_metadata_members(cargo: &OsStr, ws_manifest: &Path) -> Result<Vec<PathBuf>, String> {
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(ws_manifest)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| metadata_err("could not run cargo metadata", &err))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .find(|line| line.starts_with("error"))
            .or_else(|| stderr.lines().rfind(|line| !line.trim().is_empty()))
            .unwrap_or("no output")
            .trim();
        return Err(format!("cargo metadata failed ({reason})"));
    }
    parse_metadata_members(&output.stdout)
}

/// `<what>: <err>`, built off the `cargo metadata` success path.
#[cold]
#[inline(never)]
fn metadata_err(what: &str, err: &dyn fmt::Display) -> String {
    format!("{what}: {err}")
}

/// Picks the workspace members' manifest paths out of `cargo metadata` JSON.
pub(super) fn parse_metadata_members(stdout: &[u8]) -> Result<Vec<PathBuf>, String> {
    let doc = parse_doc_slice(stdout)
        .map_err(|err| metadata_err("cargo metadata printed invalid JSON", &err))?;
    let value = doc.root();
    let members: BTreeSet<&str> = value
        .get("workspace_members")
        .and_then(Node::iter_array)
        .ok_or_else(|| "cargo metadata printed no workspace_members".to_string())?
        .filter_map(Node::as_str)
        .collect();
    let packages = value
        .get("packages")
        .and_then(Node::iter_array)
        .ok_or_else(|| "cargo metadata printed no packages".to_string())?;
    let mut manifests = Vec::with_capacity(members.len());
    for package in packages {
        let id = package.get("id").and_then(Node::as_str);
        let manifest = package.get("manifest_path").and_then(Node::as_str);
        if let (Some(id), Some(manifest)) = (id, manifest)
            && members.contains(id)
        {
            manifests.push(PathBuf::from(manifest));
        }
    }
    Ok(manifests)
}

/// Expands `[workspace] members` by hand with Cargo's `exclude` rule: a folder is excluded when
/// an `exclude` entry is a path prefix of it and no `members` entry is (so `exclude = ["vendor"]`
/// drops what `vendor/*` expands to, but a literal `vendor/kept` member stays). Path
/// dependencies that join the workspace unlisted are not found this way.
pub(super) fn fallback_member_manifests(
    root: &Path,
    doc: &DocumentMut,
) -> Result<Vec<PathBuf>, CliError> {
    let Some(workspace) = doc.get_key("workspace").filter(|v| v.is_table()) else {
        return Ok(Vec::new());
    };
    let members = string_array(workspace.get("members"), "workspace.members")?;
    let excludes: Vec<String> = string_array(workspace.get("exclude"), "workspace.exclude")?
        .iter()
        .map(|exclude| glob::normalize_rel(exclude))
        .filter(|exclude| !exclude.is_empty())
        .collect();

    let member_paths: Vec<String> = members
        .iter()
        .map(|member| glob::normalize_rel(member))
        .collect();

    let mut manifests = Vec::with_capacity(members.len());
    for pattern in &members {
        for dir in expand_member_dirs(root, pattern)? {
            let relative =
                glob::normalize_rel(&dir.strip_prefix(root).unwrap_or(&dir).to_string_lossy());
            let excluded = excludes.iter().any(|exclude| under(&relative, exclude));
            let explicit = member_paths.iter().any(|member| under(&relative, member));
            if excluded && !explicit {
                continue;
            }
            let manifest = dir.join("Cargo.toml");
            if manifest.is_file() && !manifests.contains(&manifest) {
                manifests.push(manifest);
            }
        }
    }
    Ok(manifests)
}

/// Whether `relative` is `prefix` or beneath it, comparing whole path segments as Cargo's
/// `Path::starts_with` does (a glob string such as `apps/*` is never a prefix of a real folder).
fn under(relative: &str, prefix: &str) -> bool {
    !prefix.is_empty()
        && (relative == prefix
            || relative
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn has_wildcard(part: &str) -> bool {
    part.contains(['*', '?', '['])
}

fn string_array(item: Option<&Value>, what: &str) -> Result<Vec<String>, CliError> {
    let Some(item) = item else {
        return Ok(Vec::new());
    };
    let array = item
        .as_array()
        .ok_or_else(|| error_fmt(format_args!("{what} must be an array of strings")))?;
    let mut values = Vec::with_capacity(array.len());
    for value in array {
        let text = value
            .as_str()
            .ok_or_else(|| error_fmt(format_args!("{what} must contain only strings")))?;
        values.push(text.to_string());
    }
    Ok(values)
}

fn expand_member_dirs(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, CliError> {
    let mut dirs = vec![root.to_path_buf()];
    for part in pattern
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
    {
        let mut next = Vec::with_capacity(dirs.len());
        for dir in dirs {
            if part == "**" {
                next.push(dir.clone());
                push_descendants(&dir, &mut next)?;
            } else if has_wildcard(part) {
                push_matching_child_dirs(&dir, part, &mut next)?;
            } else {
                let path = dir.join(part);
                if path.is_dir() {
                    next.push(path);
                }
            }
        }
        dirs = next;
    }
    rune_core::sort::small_sort_unstable_by(&mut dirs, |a, b| a < b);
    dirs.dedup();
    Ok(dirs)
}

fn push_descendants(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CliError> {
    for child in child_dirs(dir)? {
        out.push(child.clone());
        push_descendants(&child, out)?;
    }
    Ok(())
}

/// Builds the "failed to read" error for `dir` off the happy path.
#[cold]
#[inline(never)]
fn read_dir_failed(dir: &Path, err: std::io::Error) -> CliError {
    CliError::new(format!("failed to read {}: {err}", dir.display()))
}

fn push_matching_child_dirs(
    dir: &Path,
    pattern: &str,
    out: &mut Vec<PathBuf>,
) -> Result<(), CliError> {
    let read_error = |err: std::io::Error| read_dir_failed(dir, err);
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let name = entry.file_name();
        if SKIPPED_DIRS
            .iter()
            .any(|skipped| name.as_os_str() == OsStr::new(skipped))
            || !glob::matches(&name.to_string_lossy(), pattern)
        {
            continue;
        }
        // `file_type` does not follow symlinks, so a link cycle cannot loop `**` forever.
        if entry.file_type().map_err(read_error)?.is_dir() {
            out.push(entry.path());
        }
    }
    Ok(())
}

fn child_dirs(dir: &Path) -> Result<Vec<PathBuf>, CliError> {
    let read_error = |err: std::io::Error| read_dir_failed(dir, err);
    let mut children = Vec::new();
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let name = entry.file_name();
        if SKIPPED_DIRS
            .iter()
            .any(|skipped| name.as_os_str() == OsStr::new(skipped))
        {
            continue;
        }
        // `file_type` does not follow symlinks, so a link cycle cannot loop `**` forever.
        if entry.file_type().map_err(read_error)?.is_dir() {
            children.push(entry.path());
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);
    Ok(children)
}
