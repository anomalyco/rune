//! Manifest rewriting for `rune pins sync`.

use std::path::Path;

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value};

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
    let rune_deps = rewrite_git_deps(&mut doc, rev, peer);
    if is_workspace_root {
        rewrite_patch_table(&mut doc, required_patches, rev)?;
    }
    let rewritten = doc.to_string();
    Ok(ManifestRewrite {
        changed: rewritten != text,
        text: rewritten,
        rune_deps,
    })
}

/// Rewrites git entries in every dependency table and every `[patch.<source>]` table, and
/// returns how many Rune entries it found outside `[patch.crates-io]` (whose Rune entries the
/// root reconciles against the required list).
fn rewrite_git_deps(doc: &mut DocumentMut, rev: &str, peer: Option<&PeerRewrite>) -> usize {
    let root = doc.as_table_mut();
    let mut found = 0;
    for table_name in DEP_TABLES {
        if let Some(table) = root.get_mut(table_name).and_then(Item::as_table_like_mut) {
            found += rewrite_dep_table(table, rev, peer);
        }
    }
    if let Some(workspace) = root.get_mut("workspace").and_then(Item::as_table_like_mut)
        && let Some(table) = workspace
            .get_mut("dependencies")
            .and_then(Item::as_table_like_mut)
    {
        found += rewrite_dep_table(table, rev, peer);
    }
    if let Some(targets) = root.get_mut("target").and_then(Item::as_table_like_mut) {
        for (_, target_item) in targets.iter_mut() {
            let Some(target_table) = target_item.as_table_like_mut() else {
                continue;
            };
            for table_name in DEP_TABLES {
                if let Some(table) = target_table
                    .get_mut(table_name)
                    .and_then(Item::as_table_like_mut)
                {
                    found += rewrite_dep_table(table, rev, peer);
                }
            }
        }
    }
    if let Some(patches) = root.get_mut("patch").and_then(Item::as_table_like_mut) {
        for (source, item) in patches.iter_mut() {
            let Some(table) = item.as_table_like_mut() else {
                continue;
            };
            let moved = rewrite_dep_table(table, rev, peer);
            if source.get() != "crates-io" {
                found += moved;
            }
        }
    }
    found
}

fn rewrite_dep_table(table: &mut dyn TableLike, rev: &str, peer: Option<&PeerRewrite>) -> usize {
    let mut rune = 0;
    for (_, item) in table.iter_mut() {
        let Some(spec) = item.as_table_like_mut() else {
            continue;
        };
        let Some(git) = spec.get("git").and_then(Item::as_str).map(str::to_string) else {
            continue;
        };
        if git_rev::is_upstream_rune_url(&git) {
            set_git_rev(spec, Some(DEFAULT_REPO_URL), rev);
            rune += 1;
        } else if let Some(peer) = peer
            && git_rev::same_repo_url(&git, &peer.url)
        {
            set_git_rev(spec, None, &peer.rev);
        }
    }
    rune
}

/// Points a git entry at `rev`. Rune entries also get the canonical `https` URL, so every
/// Rune line agrees on one source (an `ssh://` or `git@` spelling becomes `https://`).
fn set_git_rev(spec: &mut dyn TableLike, canonical_git: Option<&str>, rev: &str) {
    if let Some(git) = canonical_git {
        spec.insert("git", Item::Value(Value::from(git)));
    }
    spec.insert("rev", Item::Value(Value::from(rev)));
    spec.remove("branch");
    spec.remove("tag");
}

fn rewrite_patch_table(
    doc: &mut DocumentMut,
    required_patches: &[String],
    rev: &str,
) -> Result<(), CliError> {
    let root = doc.as_table_mut();
    if required_patches.is_empty() {
        if let Some(table) = root
            .get_mut("patch")
            .and_then(Item::as_table_like_mut)
            .and_then(|patch| patch.get_mut("crates-io"))
            .and_then(Item::as_table_like_mut)
        {
            remove_stale_rune_patches(table, required_patches);
        }
        return Ok(());
    }

    let patch_item = root
        .entry("patch")
        .or_insert_with(|| Item::Table(implicit_table()));
    let patch = patch_item
        .as_table_like_mut()
        .ok_or_else(|| CliError::new("[patch] must be a table"))?;
    let crates_io_item = patch
        .entry("crates-io")
        .or_insert_with(|| Item::Table(implicit_table()));
    let crates_io = crates_io_item
        .as_table_like_mut()
        .ok_or_else(|| CliError::new("[patch.crates-io] must be a table"))?;

    for name in required_patches {
        if crates_io
            .get(name)
            .and_then(Item::as_table_like)
            .is_some_and(|spec| spec.get("path").is_some())
        {
            return Err(error_fmt(format_args!(
                "[patch.crates-io].{name} points at a local path; Rune requires its own fork at this rev"
            )));
        }
    }
    remove_stale_rune_patches(crates_io, required_patches);
    for name in required_patches {
        upsert_rune_patch(crates_io, name, rev);
    }
    Ok(())
}

fn remove_stale_rune_patches(table: &mut dyn TableLike, required_patches: &[String]) {
    let stale: Vec<String> = table
        .iter()
        .filter_map(|(key, item)| {
            let spec = item.as_table_like()?;
            let git = spec.get("git").and_then(Item::as_str)?;
            let is_rune = git_rev::is_upstream_rune_url(git);
            let kept = required_patches.iter().any(|required| required == key);
            (is_rune && !kept).then(|| key.to_string())
        })
        .collect();
    for key in stale {
        table.remove(&key);
    }
}

fn upsert_rune_patch(table: &mut dyn TableLike, name: &str, rev: &str) {
    match table.get_mut(name) {
        None => {
            table.insert(name, Item::Value(Value::InlineTable(patch_inline(rev))));
        }
        Some(item) => {
            let is_rune_git = item
                .as_table_like()
                .and_then(|spec| spec.get("git"))
                .and_then(Item::as_str)
                .is_some_and(git_rev::is_upstream_rune_url);
            if is_rune_git {
                if let Some(spec) = item.as_table_like_mut() {
                    set_git_rev(spec, Some(DEFAULT_REPO_URL), rev);
                    spec.remove("version");
                }
            } else {
                *item = Item::Value(Value::InlineTable(patch_inline(rev)));
            }
        }
    }
}

fn patch_inline(rev: &str) -> InlineTable {
    let mut table = InlineTable::new();
    table.insert("git", Value::from(DEFAULT_REPO_URL));
    table.insert("rev", Value::from(rev));
    table
}

fn implicit_table() -> Table {
    let mut table = Table::new();
    table.set_implicit(true);
    table
}
