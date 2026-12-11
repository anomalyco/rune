//! Revision, peer, and shallow-fetch resolution for `rune pins sync`.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{manifest_at, read_text, short_rev};
use crate::args::{SyncArgs, error_fmt};
use crate::config::{canonical_or_self, parse_toml};
use crate::git_rev;
use crate::pins::{collect_dep_entries, required_patches_from_manifest};
use crate::{CliError, DEFAULT_REPO_URL};

pub(super) struct TargetRevision {
    pub(super) rev: String,
    pub(super) peer_dir: Option<PathBuf>,
}

pub(super) fn resolve_target(
    opts: &SyncArgs,
    cwd: &Path,
    rune_manifest: Option<&Path>,
) -> Result<TargetRevision, CliError> {
    if let Some(peer) = &opts.from_peer {
        let manifest = resolve_peer_manifest(peer, cwd)?;
        let rev = peer_rune_rev(&manifest)?;
        let peer_dir = manifest.parent().map(Path::to_path_buf);
        return Ok(TargetRevision { rev, peer_dir });
    }
    let rev = if let Some(rev) = &opts.rev {
        rev.clone()
    } else if let Some(rune_manifest) = rune_manifest {
        checkout_rev(rune_manifest.parent().unwrap_or(Path::new(".")))?
    } else {
        git_rev::resolve_remote_dev_rev(DEFAULT_REPO_URL).ok_or_else(|| {
            CliError::new(
                "could not resolve anomalyco/rune dev via git ls-remote; pass --rev or --rune-manifest",
            )
        })?
    };
    let peer_dir = None;
    Ok(TargetRevision { rev, peer_dir })
}

/// The rev a local Rune checkout stands for: its `HEAD` when that is on upstream `dev`,
/// otherwise the newest upstream commit beneath it, so unpushed work is never pinned.
fn checkout_rev(dir: &Path) -> Result<String, CliError> {
    let head = git_rev::git_head_rev(dir).ok_or_else(|| {
        error_fmt(format_args!(
            "could not read HEAD from {}; pass --rev",
            dir.display()
        ))
    })?;
    match git_rev::upstream_dev_rev(dir).rev {
        Some(upstream) if upstream.eq_ignore_ascii_case(&head) => Ok(head),
        Some(upstream) => {
            eprintln!(
                "rune pins sync: HEAD {} of {} is not on anomalyco/rune dev; pinning its upstream \
                 base {} (pass --rev to choose another)",
                short_rev(&head),
                dir.display(),
                short_rev(&upstream)
            );
            Ok(upstream)
        }
        None => {
            eprintln!(
                "rune pins sync: {} has no anomalyco/rune remote, so HEAD {} may not be pushed; \
                 pinning it as is",
                dir.display(),
                short_rev(&head)
            );
            Ok(head)
        }
    }
}

/// Reads Rune's required patches from a local Rune checkout's manifest as committed at `rev`.
///
/// When `rev` is the checkout's `HEAD`, or the folder is not a git checkout, the file on disk is
/// read. Otherwise `git show <rev>:./Cargo.toml` reads it at `rev`, offline, so the patch list
/// always belongs to the commit being pinned rather than to whatever is checked out.
pub(super) fn required_patches_at(manifest: &Path, rev: &str) -> Result<Vec<String>, CliError> {
    let dir = manifest.parent().unwrap_or(Path::new("."));
    let text = match git_rev::git_head_rev(dir) {
        Some(head) if !head.eq_ignore_ascii_case(rev) => {
            let file = manifest
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Cargo.toml");
            run_git(dir, &["show", &format!("{rev}:./{file}")]).map_err(|err| {
                error_fmt(format_args!(
                    "cannot read {file} at {rev} in {}: {}; run `git fetch` there or pass \
                     --rune-manifest for a checkout that has it",
                    dir.display(),
                    err.message
                ))
            })?
        }
        _ => read_text(manifest)?,
    };
    required_patches_from_manifest(&text)
        .map_err(|err| error_fmt(format_args!("{}: {err}", manifest.display())))
}

/// Reads the single Rune rev pinned by a peer workspace's manifest (dependencies and patches).
pub fn peer_rune_rev(peer_manifest: &Path) -> Result<String, CliError> {
    let text = read_text(peer_manifest)?;
    let doc = parse_toml(&text, peer_manifest)?;
    let mut revs: Vec<String> = collect_dep_entries(&doc)
        .into_iter()
        .filter(|entry| {
            entry
                .git_url
                .as_deref()
                .is_some_and(git_rev::is_upstream_rune_url)
        })
        .filter_map(|entry| entry.rev)
        .map(|rev| rev.to_ascii_lowercase())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if revs.len() == 1 {
        return Ok(revs.swap_remove(0));
    }
    Err(peer_rev_error(peer_manifest, &revs))
}

/// The error for a peer manifest that pins no Rune rev, or more than one.
#[cold]
#[inline(never)]
fn peer_rev_error(peer_manifest: &Path, revs: &[String]) -> CliError {
    if revs.is_empty() {
        return error_fmt(format_args!(
            "{} has no anomalyco/rune git dependency with a `rev`; pin the peer first",
            peer_manifest.display()
        ));
    }
    error_fmt(format_args!(
        "{} pins more than one Rune rev ({}); make the peer agree first",
        peer_manifest.display(),
        revs.join(", ")
    ))
}

/// Fetches `Cargo.toml` at `rev` from `url` without downloading the rest of the tree.
///
/// A depth-1 fetch with `--filter=blob:none` brings the commit and its trees but no file
/// contents; `git show` then fetches only the one blob it reads. Marking `origin` as a promisor
/// remote up front lets gits that do not do so on their own fetch that blob lazily. A server
/// without partial-clone support ignores the filter, and a fetch that fails with it is retried
/// without it.
pub fn fetch_manifest_at(url: &str, rev: &str) -> Result<String, CliError> {
    let scratch = FetchScratch::new()?;
    let dir = scratch.path.as_path();
    run_git(dir, &["init", "-q"])?;
    run_git(dir, &["remote", "add", "origin", url])?;
    run_git(dir, &["config", "remote.origin.promisor", "true"])?;
    run_git(
        dir,
        &["config", "remote.origin.partialclonefilter", "blob:none"],
    )?;
    let filtered = run_git(
        dir,
        &[
            "fetch",
            "--depth",
            "1",
            "--filter=blob:none",
            "--no-tags",
            "origin",
            rev,
        ],
    );
    if filtered.is_err() {
        run_git(dir, &["config", "--unset", "remote.origin.promisor"]).ok();
        run_git(dir, &["fetch", "--depth", "1", "--no-tags", "origin", rev])?;
    }
    let text = run_git(dir, &["show", "FETCH_HEAD:Cargo.toml"])?;
    if text.trim().is_empty() {
        return Err(error_fmt(format_args!(
            "fetched an empty Cargo.toml at {rev} from {url}"
        )));
    }
    Ok(text)
}

/// Resolves `--from-peer` (a folder or a `Cargo.toml`) to a canonical manifest path.
fn resolve_peer_manifest(path: &Path, cwd: &Path) -> Result<PathBuf, CliError> {
    let manifest = manifest_at(path, cwd);
    if !manifest.is_file() {
        return Err(error_fmt(format_args!(
            "peer manifest not found: {}",
            manifest.display()
        )));
    }
    canonical_or_self(&manifest)
}

/// The `origin` URL of the git checkout holding `dir`.
pub(super) fn peer_origin_url(dir: &Path) -> Result<String, CliError> {
    let output = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| error_fmt(format_args!("failed to run git in {}: {err}", dir.display())))?;
    if !output.status.success() {
        return Err(error_fmt(format_args!(
            "could not read the peer repository's `origin` in {}; --peer-rev needs a git checkout",
            dir.display()
        )));
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if url.is_empty() {
        return Err(error_fmt(format_args!(
            "peer repository {} has no `origin` URL",
            dir.display()
        )));
    }
    Ok(url)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, CliError> {
    let output = Command::new("git")
        .args(["-c", "http.lowSpeedLimit=1000"])
        .args(["-c", "http.lowSpeedTime=10"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|err| error_fmt(format_args!("failed to run git: {err}")))?;
    if !output.status.success() {
        return Err(git_failure(args, &output.stderr));
    }
    Ok(utf8_or_lossy(output.stdout))
}

#[cold]
#[inline(never)]
fn git_failure(args: &[&str], stderr: &[u8]) -> CliError {
    let stderr = String::from_utf8_lossy(stderr);
    let mut tail: Vec<_> = stderr.lines().rev().take(3).collect();
    tail.reverse();
    error_fmt(format_args!("git {} failed: {}", args.join(" "), tail.join("\n")))
}

/// Takes `bytes` as a `String` without a copy when they are valid UTF-8 (git's usual output),
/// replacing invalid sequences only when there are some.
fn utf8_or_lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

/// A fresh temporary folder for one fetch, removed on drop.
struct FetchScratch {
    path: PathBuf,
}

impl FetchScratch {
    fn new() -> Result<Self, CliError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        loop {
            let path = base.join(format!(
                "rune-pin-fetch-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            // `create_dir` (not `create_dir_all`) fails on a leftover folder from an earlier
            // process with the same id, so each fetch starts empty.
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(error_fmt(format_args!(
                        "failed to create {}: {err}",
                        path.display()
                    )));
                }
            }
        }
    }
}

impl Drop for FetchScratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}
