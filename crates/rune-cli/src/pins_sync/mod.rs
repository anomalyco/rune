//! `rune pins sync`: keeps a downstream workspace on one `anomalyco/rune` commit.
//!
//! Rewrites every workspace member's Rune git dependency (and Rune git entries in any `[patch.*]`
//! table), upserts Rune's required `[patch.crates-io]` entries (removing stale Rune patches and
//! leaving app-owned patches alone), writes `.rune-pin.json` beside the workspace `Cargo.toml`,
//! and refreshes `Cargo.lock`.
//!
//! The target revision comes from exactly one of:
//! 1. `--from-peer` (another workspace or its `Cargo.toml`, whose Rune rev is copied),
//! 2. `--rev`,
//! 3. the `--rune-manifest` checkout: its `HEAD`, or the newest upstream `dev` commit beneath
//!    it when `HEAD` holds unpushed work,
//! 4. `refs/heads/dev` from `anomalyco/rune` via `git ls-remote`.
//!
//! Required patches come from `--rune-manifest` at the target rev when given (`git show` reads
//! the committed manifest when the rev is not the checkout's `HEAD`); otherwise the Rune root
//! `Cargo.toml` at the target rev is fetched with a shallow, blob-filtered git fetch.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::args::SyncArgs;
use crate::config::{canonical_or_self, find_manifest, find_workspace_root, parse_toml};
use crate::git_rev;
use crate::pins::{RUNE_PIN_FILE, RunePin, is_full_git_sha, required_patches_from_manifest};
use crate::{CliError, DEFAULT_REPO_URL, cargo_program};

mod git;
mod manifest;
mod members;
#[cfg(test)]
mod tests;

pub use git::{fetch_manifest_at, peer_rune_rev};
pub use manifest::{ManifestRewrite, rewrite_manifest};

/// A workspace manifest whose text changes during a sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestUpdate {
    pub path: PathBuf,
    pub text: String,
}

/// Another git repository whose rev the app also pins (the `--from-peer` repository).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRewrite {
    pub url: String,
    pub rev: String,
}

/// Everything `rune pins sync` will write, computed without touching the filesystem for writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    pub workspace_root: PathBuf,
    pub rev: String,
    pub required_patches: Vec<String>,
    pub manifests: Vec<ManifestUpdate>,
    pub pin_path: PathBuf,
    pub pin_text: String,
    pub peer: Option<PeerRewrite>,
}

impl SyncPlan {
    /// Whether `.rune-pin.json` on disk differs from the one this plan writes.
    pub fn pin_changes(&self) -> bool {
        fs::read_to_string(&self.pin_path).ok().as_deref() != Some(self.pin_text.as_str())
    }
}

/// Runs `rune pins sync`.
pub fn run(opts: &SyncArgs) -> Result<(), CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::new(format!("cannot read current directory: {err}")))?;
    let cargo = cargo_program();
    let plan = plan_sync_with_cargo(opts, &cwd, &cargo)?;
    apply_plan_with_cargo(&plan, opts.dry_run, opts.no_lock, &cargo)
}

/// Computes the sync plan by reading manifests, pins, and (when required) the network.
pub fn plan_sync(opts: &SyncArgs, cwd: &Path) -> Result<SyncPlan, CliError> {
    plan_sync_with_cargo(opts, cwd, &cargo_program())
}

/// [`plan_sync`] with an explicit cargo binary, used to list workspace members.
pub fn plan_sync_with_cargo(
    opts: &SyncArgs,
    cwd: &Path,
    cargo: &OsStr,
) -> Result<SyncPlan, CliError> {
    let manifest_path = find_manifest(opts.manifest_path.as_deref(), cwd)?;
    let crate_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?;
    let workspace_root = find_workspace_root(crate_dir)?;
    let ws_manifest = canonical_or_self(&workspace_root.join("Cargo.toml"))?;

    let rune_manifest = opts
        .rune_manifest
        .as_deref()
        .map(|path| resolve_rune_manifest(path, cwd))
        .transpose()?;

    let target = git::resolve_target(opts, cwd, rune_manifest.as_deref())?;
    let rev = normalize_rev(&target.rev)?;

    let required = match &rune_manifest {
        Some(path) => git::required_patches_at(path, &rev)?,
        None => {
            let text = fetch_manifest_at(DEFAULT_REPO_URL, &rev)?;
            required_patches_from_manifest(&text).map_err(CliError::new)?
        }
    };
    let required = sorted_patches(&required);

    let peer = match (&target.peer_dir, &opts.peer_rev) {
        (Some(dir), Some(peer_rev)) => {
            let url = git::peer_origin_url(dir)?;
            if git_rev::is_upstream_rune_url(&url) {
                return Err(CliError::usage(
                    "--peer-rev points at anomalyco/rune itself; the Rune pin already covers it",
                ));
            }
            Some(PeerRewrite {
                url,
                rev: normalize_rev(peer_rev)?,
            })
        }
        _ => None,
    };

    let ws_text = read_text(&ws_manifest)?;
    let ws_doc = parse_toml(&ws_text, &ws_manifest)?;

    let mut paths = vec![ws_manifest.clone()];
    paths.extend(members::member_manifests(
        cargo,
        &workspace_root,
        &ws_manifest,
        &ws_doc,
    )?);

    let mut seen = BTreeSet::new();
    let mut manifests = Vec::new();
    let mut rune_deps = 0;
    for path in paths {
        let path = canonical_or_self(&path)?;
        if !seen.insert(path.clone()) {
            continue;
        }
        let text = read_text(&path)?;
        let is_root = path == ws_manifest;
        let rewrite = rewrite_manifest(&text, &rev, &required, is_root, peer.as_ref(), &path)?;
        rune_deps += rewrite.rune_deps;
        if rewrite.changed {
            manifests.push(ManifestUpdate {
                path,
                text: rewrite.text,
            });
        }
    }
    if rune_deps == 0 {
        return Err(CliError::new(format!(
            "no {DEFAULT_REPO_URL} git dependency found in {} or its workspace members; \
             `rune pins sync` moves only git pins on anomalyco/rune (pin a mirror or path \
             dependency by hand)",
            ws_manifest.display()
        )));
    }

    let pin_text = RunePin::new(&rev, &required).render();
    let pin_path = ws_manifest
        .parent()
        .map(|parent| parent.join(RUNE_PIN_FILE))
        .unwrap_or_else(|| workspace_root.join(RUNE_PIN_FILE));
    Ok(SyncPlan {
        workspace_root,
        rev,
        required_patches: required,
        manifests,
        pin_path,
        pin_text,
        peer,
    })
}

/// Writes a plan. With `dry_run`, reports the same changes without touching any file.
pub fn apply_plan_with_cargo(
    plan: &SyncPlan,
    dry_run: bool,
    no_lock: bool,
    cargo: &OsStr,
) -> Result<(), CliError> {
    let pin_changes = plan.pin_changes();
    if dry_run {
        for manifest in &plan.manifests {
            println!(
                "would update {}",
                display_relative(&plan.workspace_root, &manifest.path)
            );
        }
        if pin_changes {
            println!("would write {RUNE_PIN_FILE}");
        }
        if !no_lock {
            println!("would refresh Cargo.lock");
        }
        println!(
            "rune pins sync: would pin Rune {} ({} patch(es))",
            short_rev(&plan.rev),
            plan.required_patches.len()
        );
        return Ok(());
    }

    for manifest in &plan.manifests {
        fs::write(&manifest.path, &manifest.text).map_err(|err| {
            CliError::new(format!(
                "failed to write {}: {err}",
                manifest.path.display()
            ))
        })?;
        println!(
            "  updated {}",
            display_relative(&plan.workspace_root, &manifest.path)
        );
    }

    if pin_changes {
        fs::write(&plan.pin_path, &plan.pin_text).map_err(|err| {
            CliError::new(format!(
                "failed to write {}: {err}",
                plan.pin_path.display()
            ))
        })?;
        println!("  updated {RUNE_PIN_FILE}");
    }

    if !no_lock {
        refresh_lockfile(cargo, &plan.workspace_root)?;
    }

    println!(
        "rune pins sync: Rune {} ({} patch(es))",
        short_rev(&plan.rev),
        plan.required_patches.len()
    );
    if let Some(peer) = &plan.peer {
        println!("  peer rev {} for {}", short_rev(&peer.rev), peer.url);
    }
    Ok(())
}

/// Brings `Cargo.lock` in line with the rewritten manifests, generating it when missing.
///
/// `cargo metadata` resolves the workspace and writes the lockfile like any build: Cargo
/// re-resolves only the git sources whose `rev` changed and keeps every other locked version.
/// Unlike `cargo update -p rune`, it cannot fail as ambiguous when the lock holds two copies of
/// Rune or two versions of a patched crate, the state a sync usually repairs.
pub fn refresh_lockfile(cargo: &OsStr, workspace_root: &Path) -> Result<(), CliError> {
    let manifest = workspace_root.join("Cargo.toml");
    let verb = if workspace_root.join("Cargo.lock").is_file() {
        "refreshing"
    } else {
        "generating"
    };
    println!("  {verb} Cargo.lock");
    let status = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(&manifest)
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|err| CliError::new(format!("failed to invoke cargo metadata: {err}")))?;
    if !status.success() {
        let code = status.code().unwrap_or(1);
        return Err(CliError::with_code(
            format!(
                "cargo metadata failed (status {code}) while {verb} Cargo.lock; fix the error \
                 above and rerun `rune pins sync`"
            ),
            code,
        ));
    }
    Ok(())
}

fn resolve_rune_manifest(path: &Path, cwd: &Path) -> Result<PathBuf, CliError> {
    let manifest = manifest_at(path, cwd);
    if !manifest.is_file() {
        return Err(CliError::new(format!(
            "Rune manifest not found: {}",
            manifest.display()
        )));
    }
    canonical_or_self(&manifest)
}

/// Resolves a folder or `Cargo.toml` argument against `cwd` to a manifest path.
fn manifest_at(path: &Path, cwd: &Path) -> PathBuf {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    if resolved.is_dir() {
        resolved.join("Cargo.toml")
    } else {
        resolved
    }
}

fn normalize_rev(rev: &str) -> Result<String, CliError> {
    let rev = rev.trim();
    if !is_full_git_sha(rev) {
        return Err(CliError::usage(format!(
            "target rev '{rev}' must be a full 40-character commit SHA"
        )));
    }
    Ok(rev.to_ascii_lowercase())
}

fn sorted_patches(patches: &[String]) -> Vec<String> {
    let mut sorted = patches.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

fn read_text(path: &Path) -> Result<String, CliError> {
    fs::read_to_string(path)
        .map_err(|err| CliError::new(format!("failed to read {}: {err}", path.display())))
}

fn display_relative<'a>(root: &Path, path: &'a Path) -> Cow<'a, str> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    match rel.to_string_lossy() {
        Cow::Borrowed(s) if !s.contains('\\') => Cow::Borrowed(s),
        lossy => Cow::Owned(lossy.replace('\\', "/")),
    }
}

fn short_rev(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}
