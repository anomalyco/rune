//! Manifest rewriting for `rune pins sync`.

use std::path::Path;

use rune_toml::{DocumentMut, TomlError, Value};

use super::PeerRewrite;
use crate::args::error_fmt;
use crate::config::parse_toml;
use crate::git_rev;
use crate::pins::DEP_TABLES;
use crate::{CliError, DEFAULT_REPO_URL};

/// One manifest after a sync's rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestRewrite {
    pub text: String,
    pub changed: bool,
    /// Rune git entries found outside `[patch.crates-io]`, whether or not they changed.
    pub rune_deps: usize,
}

struct GitRevEdit {
    path: Vec<String>,
    canonical_git: Option<&'static str>,
    rev: String,
}

/// Moves every Rune git entry in `text` to `rev` (and the peer's entries to its rev). At the
/// workspace root, also reconciles `[patch.crates-io]` with `required_patches`.
pub fn rewrite_manifest(
    text: &str,
    rev: &str,
    required_patches: &[String],
    is_workspace_root: bool,
    peer: Option<&PeerRewrite>,
    path: &Path,
) -> Result<ManifestRewrite, CliError> {
    let mut doc = parse_toml(text, path)?;
    let rune_deps = rewrite_git_deps(&mut doc, rev, peer, path)?;
    if is_workspace_root {
        rewrite_patch_table(&mut doc, required_patches, rev, path)?;
    }
    let rewritten = doc.into_string();
    Ok(ManifestRewrite {
        changed: rewritten != text,
        text: rewritten,
        rune_deps,
    })
}

/// Rewrites git entries in every dependency table and every `[patch.<source>]` table, and
/// returns how many Rune entries it found outside `[patch.crates-io]` (whose Rune entries the
/// root reconciles against the required list).
fn rewrite_git_deps(
    doc: &mut DocumentMut,
    rev: &str,
    peer: Option<&PeerRewrite>,
    path: &Path,
) -> Result<usize, CliError> {
    let mut edits = Vec::new();
    let mut found = 0;
    for &table_name in DEP_TABLES {
        if let Some(table) = doc.get_key(table_name).and_then(Value::as_table) {
            found += collect_dep_table_edits(&[table_name], table, rev, peer, &mut edits);
        }
    }
    if let Some(table) = doc
        .get(&["workspace", "dependencies"])
        .and_then(Value::as_table)
    {
        found += collect_dep_table_edits(
            &["workspace", "dependencies"],
            table,
            rev,
            peer,
            &mut edits,
        );
    }
    if let Some(targets) = doc.get_key("target").and_then(Value::as_table) {
        for (cfg, target_item) in targets {
            if !target_item.is_table() {
                continue;
            }
            for &table_name in DEP_TABLES {
                if let Some(table) = target_item.get(table_name).and_then(Value::as_table) {
                    found += collect_dep_table_edits(
                        &["target", cfg.as_str(), table_name],
                        table,
                        rev,
                        peer,
                        &mut edits,
                    );
                }
            }
        }
    }
    if let Some(patches) = doc.get_key("patch").and_then(Value::as_table) {
        for (source, item) in patches {
            let Some(table) = item.as_table() else {
                continue;
            };
            let moved = collect_dep_table_edits(
                &["patch", source.as_str()],
                table,
                rev,
                peer,
                &mut edits,
            );
            if source != "crates-io" {
                found += moved;
            }
        }
    }
    for edit in &edits {
        let refs: Vec<&str> = edit.path.iter().map(String::as_str).collect();
        set_git_rev(doc, &refs, edit.canonical_git, &edit.rev, path)?;
    }
    Ok(found)
}

fn collect_dep_table_edits(
    prefix: &[&str],
    table: &[(String, Value)],
    rev: &str,
    peer: Option<&PeerRewrite>,
    edits: &mut Vec<GitRevEdit>,
) -> usize {
    let mut rune = 0;
    for (key, item) in table {
        let Some(git) = item.get("git").and_then(Value::as_str) else {
            continue;
        };
        let entry_path = || {
            let mut full = Vec::with_capacity(prefix.len() + 1);
            full.extend(prefix.iter().map(|s| (*s).to_string()));
            full.push(key.clone());
            full
        };
        if git_rev::is_upstream_rune_url(git) {
            edits.push(GitRevEdit {
                path: entry_path(),
                canonical_git: Some(DEFAULT_REPO_URL),
                rev: rev.to_string(),
            });
            rune += 1;
        } else if let Some(peer) = peer
            && git_rev::same_repo_url(git, &peer.url)
        {
            edits.push(GitRevEdit {
                path: entry_path(),
                canonical_git: None,
                rev: peer.rev.clone(),
            });
        }
    }
    rune
}

/// Points a git entry at `rev`. Rune entries also get the canonical `https` URL, so every
/// Rune line agrees on one source (an `ssh://` or `git@` spelling becomes `https://`).
fn set_git_rev(
    doc: &mut DocumentMut,
    entry_path: &[&str],
    canonical_git: Option<&str>,
    rev: &str,
    path: &Path,
) -> Result<(), CliError> {
    let mut field = Vec::with_capacity(entry_path.len() + 1);
    field.extend_from_slice(entry_path);
    field.push("");
    let last = field.len() - 1;
    if let Some(git) = canonical_git {
        field[last] = "git";
        doc.set(&field, Value::from(git))
            .map_err(|err| edit_err(path, err))?;
    }
    field[last] = "rev";
    doc.set(&field, Value::from(rev))
        .map_err(|err| edit_err(path, err))?;
    field[last] = "branch";
    doc.remove(&field).map_err(|err| edit_err(path, err))?;
    field[last] = "tag";
    doc.remove(&field).map_err(|err| edit_err(path, err))?;
    Ok(())
}

fn rewrite_patch_table(
    doc: &mut DocumentMut,
    required_patches: &[String],
    rev: &str,
    path: &Path,
) -> Result<(), CliError> {
    if required_patches.is_empty() {
        remove_stale_rune_patches(doc, required_patches, path)?;
        return Ok(());
    }

    if let Some(patch) = doc.get_key("patch")
        && !patch.is_table()
    {
        return Err(CliError::new("[patch] must be a table"));
    }
    if let Some(crates_io) = doc.get(&["patch", "crates-io"])
        && !crates_io.is_table()
    {
        return Err(CliError::new("[patch.crates-io] must be a table"));
    }

    if let Some(crates_io) = doc.get(&["patch", "crates-io"]) {
        for name in required_patches {
            if crates_io
                .get(name)
                .is_some_and(|spec| spec.get("path").is_some())
            {
                return Err(error_fmt(format_args!(
                    "[patch.crates-io].{name} points at a local path; Rune requires its own fork at this rev"
                )));
            }
        }
    }
    remove_stale_rune_patches(doc, required_patches, path)?;
    for name in required_patches {
        upsert_rune_patch(doc, name, rev, path)?;
    }
    Ok(())
}

fn remove_stale_rune_patches(
    doc: &mut DocumentMut,
    required_patches: &[String],
    path: &Path,
) -> Result<(), CliError> {
    let Some(table) = doc.get(&["patch", "crates-io"]).and_then(Value::as_table) else {
        return Ok(());
    };
    let stale: Vec<String> = table
        .iter()
        .filter_map(|(key, item)| {
            let git = item.get("git").and_then(Value::as_str)?;
            let is_rune = git_rev::is_upstream_rune_url(git);
            let kept = required_patches.iter().any(|required| required == key);
            (is_rune && !kept).then(|| key.clone())
        })
        .collect();
    for key in stale {
        doc.remove(&["patch", "crates-io", &key])
            .map_err(|err| edit_err(path, err))?;
    }
    Ok(())
}

fn upsert_rune_patch(
    doc: &mut DocumentMut,
    name: &str,
    rev: &str,
    path: &Path,
) -> Result<(), CliError> {
    let entry_path = ["patch", "crates-io", name];
    let is_rune_git = doc
        .get(&entry_path)
        .and_then(|spec| spec.get("git"))
        .and_then(Value::as_str)
        .is_some_and(git_rev::is_upstream_rune_url);
    if is_rune_git {
        set_git_rev(doc, &entry_path, Some(DEFAULT_REPO_URL), rev, path)?;
        doc.remove(&["patch", "crates-io", name, "version"])
            .map_err(|err| edit_err(path, err))?;
    } else {
        doc.set_inline(&entry_path, patch_value(rev))
            .map_err(|err| edit_err(path, err))?;
    }
    Ok(())
}

fn patch_value(rev: &str) -> Value {
    Value::Table(vec![
        ("git".to_string(), Value::from(DEFAULT_REPO_URL)),
        ("rev".to_string(), Value::from(rev)),
    ])
}

#[cold]
#[inline(never)]
fn edit_err(path: &Path, err: TomlError) -> CliError {
    error_fmt(format_args!("failed to update {}: {err}", path.display()))
}
