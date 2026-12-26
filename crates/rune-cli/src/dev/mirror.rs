//! Private compiler mirror management for guarded hot-patch builds.

mod bins;
mod fs_safe;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use rune_toml::{DocumentMut, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::config::{canonical_or_self, find_workspace_root, parse_toml};
use crate::glob;
use crate::watch::{
    ArcSnapshot, FileCache, FileWatcher, IDLE_LIVENESS_INTERVAL, SETTLE_WINDOW, Snapshot,
    SnapshotDiff, WatchEvent, diff_arc_snapshots, scan_incremental_paths, scan_sources_arc,
    walk_files,
};

pub(super) use bins::{resolve_package_crate_key_map, touch_bin_entries_map};
pub use bins::{resolve_bin_entry_keys, resolve_package_crate_key, touch_bin_entries};
pub(crate) use fs_safe::{
    checked_join_posix, prepare_mirror_write_path, resolve_mirror_dir_no_symlink,
};
use fs_safe::{
    ensure_real_dir, private_temp_cache_root, read_regular_file_no_symlink,
    remove_mirror_file_no_symlink, resolve_mirror_existing_file_no_symlink,
    validate_posix_rel_segments,
};

#[derive(Debug, Default)]
pub(super) enum PendingScan {
    #[default]
    None,
    Paths(Vec<PathBuf>),
    Full,
}

impl PendingScan {
    /// Waits for the next watcher batch, or settles and merges follow-up events while retrying a
    /// mid-save scan. Returns `None` on idle timeout so callers can re-check child liveness,
    /// `Some(Some(paths))` for an incremental scan, or `Some(None)` for a full layout rescan.
    pub(super) fn wait(&mut self, watcher: &FileWatcher) -> Option<Option<Vec<PathBuf>>> {
        match std::mem::take(self) {
            Self::None => match watcher.wait_for_events(IDLE_LIVENESS_INTERVAL) {
                WatchEvent::Timeout => None,
                WatchEvent::Paths(paths) => Some(Some(paths)),
                WatchEvent::FullRescan => Some(None),
            },
            Self::Paths(mut paths) => match watcher.wait_for_events(SETTLE_WINDOW) {
                WatchEvent::Timeout => Some(Some(paths)),
                WatchEvent::Paths(more) => {
                    for p in more {
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                    Some(Some(paths))
                }
                WatchEvent::FullRescan => Some(None),
            },
            Self::Full => {
                drop(watcher.wait_for_events(SETTLE_WINDOW));
                Some(None)
            }
        }
    }

    pub(super) fn retry(&mut self, scan_paths: Option<Vec<PathBuf>>) {
        *self = match scan_paths {
            Some(paths) => Self::Paths(paths),
            None => Self::Full,
        };
    }
}

/// Applies watcher-reported `paths` incrementally to `snapshot` via [`scan_incremental_paths`],
/// falling back to a full [`scan_sources_arc`] walk on `None` (`FullRescan`), directory events,
/// or non-directory paths (missing, replaced by a regular file, or replaced by a symlink) whose
/// prefix matches tracked keys in `snapshot`.
///
/// Mirrors `dev::cdylib::scan_cdylib_changes`, and also triggers a full scan when a tracked
/// directory is replaced in place by a non-directory.
pub(super) fn scan_layout_changes(
    layout: &ProjectLayout,
    cache: &mut FileCache,
    snapshot: &mut ArcSnapshot,
    paths: Option<&[PathBuf]>,
) -> io::Result<SnapshotDiff> {
    if let Some(changed_paths) = paths {
        let mut candidates: Vec<(String, PathBuf)> = Vec::with_capacity(changed_paths.len());
        let mut needs_full = false;
        for path in changed_paths {
            let is_real_dir = fs::symlink_metadata(path)
                .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir());
            if is_real_dir {
                needs_full = true;
                break;
            }
            let Some(key) = layout.key_for_path(path) else {
                continue;
            };
            let dir_prefix = [key.as_str(), "/"].concat();
            let has_tracked_descendant =
                snapshot.keys().any(|k| k.starts_with(dir_prefix.as_str()));
            if has_tracked_descendant {
                needs_full = true;
                break;
            }
            candidates.push((key, path.clone()));
        }
        if !needs_full {
            if candidates.is_empty() {
                return Ok(SnapshotDiff {
                    added: Vec::new(),
                    removed: Vec::new(),
                    modified: Vec::new(),
                });
            }
            return scan_incremental_paths(cache, snapshot, &candidates);
        }
    }

    let current_sources = layout.source_entries();
    let current = scan_sources_arc(cache, &current_sources)?;
    let diff = diff_arc_snapshots(snapshot, &current);
    if !diff.is_empty() {
        *snapshot = current;
    }
    Ok(diff)
}

const WORKSPACE_TOP_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rune.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    ".cargo/config",
];

/// Describes the app crate, its transitive local path dependencies, and their workspace roots.
#[derive(Debug, Clone)]
pub struct ProjectLayout {
    pub base: PathBuf,
    pub crate_key: String,
    pub package_dirs: Vec<String>,
    pub top_files: Vec<String>,
}

impl ProjectLayout {
    /// Collects all `(mirror_key, host_path)` pairs tracked for this project layout.
    pub fn source_entries(&self) -> Vec<(String, PathBuf)> {
        let mut map: BTreeMap<String, PathBuf> = BTreeMap::new();
        for top in &self.top_files {
            if let Ok(host) = checked_join_posix(&self.base, top)
                && host.is_file()
            {
                map.insert(["external/", top.as_str()].concat(), host);
            }
        }
        for pkg in &self.package_dirs {
            let pkg_root = if pkg.is_empty() {
                self.base.clone()
            } else {
                let Ok(root) = checked_join_posix(&self.base, pkg) else {
                    continue;
                };
                root
            };
            for rel in walk_files(&pkg_root) {
                let Ok(host) = checked_join_posix(&pkg_root, &rel) else {
                    continue;
                };
                let key = if pkg.is_empty() {
                    ["external/", rel.as_str()].concat()
                } else {
                    ["external/", pkg.as_str(), "/", rel.as_str()].concat()
                };
                map.insert(key, host);
            }
        }
        map.into_iter().collect()
    }

    /// Returns `(recursive_dirs, non_recursive_dirs)` covering every source file in this layout
    /// for OS event-driven file watching without registering recursive watches on project roots
    /// (preventing `target/`, `.git/`, `node_modules/`, and `__pycache__/` from flooding OS watch
    /// buffers or exhausting `max_user_watches`).
    pub(crate) fn watch_roots(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut recursive = Vec::new();
        let mut non_recursive = Vec::with_capacity(self.package_dirs.len() + 1);

        for pkg in &self.package_dirs {
            let dir = if pkg.is_empty() {
                self.base.clone()
            } else {
                let Ok(dir) = checked_join_posix(&self.base, pkg) else {
                    continue;
                };
                dir
            };
            if !non_recursive.contains(&dir) {
                non_recursive.push(dir.clone());
            }
            crate::watch::collect_watchable_child_dirs(&dir, &mut recursive);
        }

        for top in &self.top_files {
            let Ok(host) = checked_join_posix(&self.base, top) else {
                continue;
            };
            if let Some(parent) = host.parent()
                && parent.is_dir()
                && !non_recursive.iter().any(|d| d.as_path() == parent)
                && !recursive.iter().any(|r| parent.starts_with(r))
            {
                non_recursive.push(parent.to_path_buf());
            }
        }

        (recursive, non_recursive)
    }

    /// Maps a host filesystem path to its normalized mirror key (`external/...`) if it falls
    /// within this layout's tracked package directories or top-level workspace files.
    pub(crate) fn key_for_path(&self, path: &Path) -> Option<String> {
        let rel = self.relative_posix(path)?;
        if rel.is_empty() {
            return None;
        }
        if self.top_files.iter().any(|top| top == &rel) {
            return Some(["external/", rel.as_str()].concat());
        }
        for pkg in &self.package_dirs {
            let inside_rel = if pkg.is_empty() {
                Some(rel.as_str())
            } else {
                rel.strip_prefix(pkg.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if let Some(sub) = inside_rel {
                if sub
                    .split('/')
                    .any(|seg| crate::watch::is_skip_dir_name(std::ffi::OsStr::new(seg)))
                {
                    return None;
                }
                return Some(["external/", rel.as_str()].concat());
            }
        }
        if WORKSPACE_TOP_FILES.iter().any(|name| *name == rel) {
            return Some(["external/", rel.as_str()].concat());
        }
        None
    }

    fn relative_posix(&self, path: &Path) -> Option<String> {
        let stripped = crate::config::strip_windows_verbatim(path.to_path_buf());
        if let Ok(rel) = stripped.strip_prefix(&self.base) {
            return Some(glob::normalize_rel(&rel.to_string_lossy()));
        }
        // On symlinked temp roots or workspaces, notify may report a
        // non-canonical path while `self.base` is canonicalized. Canonicalize the path (or its
        // parent when the file was just deleted) as a fallback.
        let is_symlink =
            fs::symlink_metadata(&stripped).is_ok_and(|meta| meta.file_type().is_symlink());
        if !is_symlink && let Ok(canon) = fs::canonicalize(&stripped) {
            let canon = crate::config::strip_windows_verbatim(canon);
            if let Ok(rel) = canon.strip_prefix(&self.base) {
                return Some(glob::normalize_rel(&rel.to_string_lossy()));
            }
        } else if let (Some(parent), Some(file_name)) = (stripped.parent(), stripped.file_name())
            && let Ok(canon_parent) = fs::canonicalize(parent)
        {
            let canon_parent = crate::config::strip_windows_verbatim(canon_parent);
            if let Ok(rel_parent) = canon_parent.strip_prefix(&self.base) {
                let joined = rel_parent.join(file_name);
                return Some(glob::normalize_rel(&joined.to_string_lossy()));
            }
        }
        None
    }
}

/// Discovers the app crate, every transitive local path dependency, and their workspace roots.
pub fn discover_layout(manifest_path: &Path) -> Result<ProjectLayout, CliError> {
    let manifest_path = canonical_or_self(manifest_path)?;
    let crate_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?
        .to_path_buf();

    let mut packages: Vec<PathBuf> = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<PathBuf> = vec![crate_dir.clone()];

    while let Some(pkg) = pending.pop() {
        let pkg = canonical_or_self(&pkg)?;
        if packages.contains(&pkg) {
            continue;
        }
        let pkg_manifest = pkg.join("Cargo.toml");
        let text = match fs::read_to_string(&pkg_manifest) {
            Ok(text) => text,
            Err(err) if is_missing_or_dir(&err, &pkg_manifest) => {
                return Err(error_fmt(format_args!(
                    "path dependency {} has no Cargo.toml",
                    pkg.display()
                )));
            }
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "failed to read {}: {err}",
                    pkg_manifest.display()
                )));
            }
        };
        packages.push(pkg.clone());

        let doc = parse_toml(&text, &pkg_manifest)?;
        for dep in path_dependencies(&doc, &pkg) {
            if !packages.contains(&dep) {
                pending.push(dep);
            }
        }

        let ws_root = find_workspace_root(&pkg)?;
        if !roots.contains(&ws_root) {
            roots.push(ws_root.clone());
            let ws_manifest = ws_root.join("Cargo.toml");
            if let Ok(ws_text) = fs::read_to_string(&ws_manifest)
                && let Ok(ws_doc) = parse_toml(&ws_text, &ws_manifest)
            {
                for dep in path_dependencies(&ws_doc, &ws_root) {
                    if !packages.contains(&dep) {
                        pending.push(dep);
                    }
                }
            }
        }
    }

    let base = common_ancestor(packages.iter().chain(&roots)).ok_or_else(|| {
        CliError::new(
            "could not compute a common ancestor directory for the app and its local path dependencies (they may live on different Windows drives)",
        )
    })?;

    let rel_posix = |p: &Path| -> String {
        p.strip_prefix(&base)
            .map(|r| glob::normalize_rel(&r.to_string_lossy()))
            .unwrap_or_default()
    };

    let crate_rel = rel_posix(&crate_dir);
    let crate_key = if crate_rel.is_empty() {
        "external".to_string()
    } else {
        format!("external/{crate_rel}")
    };

    let mut pkg_set = BTreeSet::new();
    for p in &packages {
        pkg_set.insert(rel_posix(p));
    }
    let package_dirs: Vec<String> = pkg_set.into_iter().collect();

    let mut top_set = BTreeSet::new();
    for r in &roots {
        for name in WORKSPACE_TOP_FILES {
            if let Ok(candidate) = checked_join_posix(r, name)
                && candidate.is_file()
            {
                top_set.insert(rel_posix(&candidate));
            }
        }
    }
    let top_files: Vec<String> = top_set.into_iter().collect();

    Ok(ProjectLayout {
        base,
        crate_key,
        package_dirs,
        top_files,
    })
}

/// Returns the user cache directory used for hot-patch mirrors and default build artifacts.
pub fn cache_root() -> Result<PathBuf, CliError> {
    let xdg = env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty());
    #[cfg(windows)]
    let local_app_data = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty());
    #[cfg(not(windows))]
    let local_app_data: Option<OsString> = None;
    cache_root_from(xdg, local_app_data, crate::dx::home_dir(), &env::temp_dir())
}

fn cache_root_from(
    xdg: Option<OsString>,
    local_app_data: Option<OsString>,
    home: Option<PathBuf>,
    temp_base: &Path,
) -> Result<PathBuf, CliError> {
    if let Some(xdg) = xdg.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("rune-dev"));
    }
    #[cfg(windows)]
    if let Some(local_app_data) = local_app_data.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(local_app_data).join("rune-dev"));
    }
    #[cfg(not(windows))]
    let _ = local_app_data;
    if let Some(home) = home {
        return Ok(home.join(".cache").join("rune-dev"));
    }
    private_temp_cache_root(temp_base)
}

/// Computes a stable short hash directory name for `manifest_path`.
pub fn mirror_dir_for(manifest_path: &Path) -> Result<PathBuf, CliError> {
    let hash = rune_core::blake3::hash(manifest_path.to_string_lossy().as_bytes());
    let short = &hash.to_hex()[..12];
    Ok(cache_root()?.join(format!("mirror-{short}")))
}

/// Default Cargo target directory for hot-patch builds of `manifest_path`: the project
/// workspace's own `target/` directory (matching `cargo run` and keeping multi-GB build caches
/// out of the user's profile cache while `--profile rune-hot` stays separate from `debug`).
pub fn default_target_dir_for(manifest_path: &Path) -> PathBuf {
    let crate_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let root = find_workspace_root(crate_dir).unwrap_or_else(|_| crate_dir.to_path_buf());
    root.join("target")
}

/// If a hot-patch build generated `Cargo.lock` inside `mirror_dir` and the real workspace does
/// not have one yet (and the mirror did not prune a multi-member workspace manifest), copies it
/// back so future cold starts do not re-resolve the full dependency graph.
pub fn sync_generated_lockfile(
    mirror_dir: &Path,
    layout: &ProjectLayout,
    workspace_root: &Path,
    snapshot: &Snapshot,
) -> Result<bool, CliError> {
    sync_generated_lockfile_map(mirror_dir, layout, workspace_root, snapshot)
}

pub(super) fn sync_generated_lockfile_map<V: AsRef<[u8]>>(
    mirror_dir: &Path,
    layout: &ProjectLayout,
    workspace_root: &Path,
    snapshot: &BTreeMap<String, V>,
) -> Result<bool, CliError> {
    let host_lock = workspace_root.join("Cargo.lock");
    if fs::symlink_metadata(&host_lock).is_ok() {
        return Ok(false);
    }
    if compute_workspace_overrides(&layout.crate_key, snapshot)
        .is_ok_and(|overrides| !overrides.is_empty())
    {
        return Ok(false);
    }
    let ws_rel = workspace_root
        .strip_prefix(&layout.base)
        .map(|r| glob::normalize_rel(&r.to_string_lossy()))
        .unwrap_or_default();
    let mirror_lock_key = if ws_rel.is_empty() {
        "external/Cargo.lock".to_string()
    } else {
        format!("external/{ws_rel}/Cargo.lock")
    };
    let Some(mirror_lock) = resolve_mirror_existing_file_no_symlink(mirror_dir, &mirror_lock_key)?
    else {
        return Ok(false);
    };
    let Some(bytes) = read_regular_file_no_symlink(&mirror_lock)? else {
        return Ok(false);
    };
    atomic_write(&host_lock, &bytes)?;
    Ok(true)
}

/// Rewrites `[workspace].members` and `[workspace].default-members` in `ws_toml` so only staged
/// package directories (relative to the workspace root) are listed.
pub fn prune_workspace_manifest(ws_toml: &str, staged_dirs: &[String]) -> Result<String, CliError> {
    let mut doc = ws_toml
        .parse::<DocumentMut>()
        .map_err(|err| error_fmt(format_args!("invalid workspace Cargo.toml: {err}")))?;

    let Some(ws) = doc.get_key("workspace").filter(|v| v.is_table()) else {
        return Ok(ws_toml.to_string());
    };

    let excluded: BTreeSet<String> = ws
        .get("exclude")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(glob::normalize_rel)
                .collect()
        })
        .unwrap_or_default();

    let mut updates: Vec<(&str, Value)> = Vec::new();
    for key in ["default-members", "members"] {
        let Some(patterns) = ws.get(key).and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(glob::normalize_rel)
                .collect::<Vec<_>>()
        }) else {
            continue;
        };

        let mut kept: Vec<String> = staged_dirs
            .iter()
            .filter(|d| !excluded.contains(*d) && patterns.iter().any(|pat| glob::matches(d, pat)))
            .cloned()
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut kept, |a, b| a < b);
        kept.dedup();

        updates.push((key, Value::Array(kept.into_iter().map(Value::String).collect())));
    }

    for (key, value) in updates {
        doc.set(&["workspace", key], value)
            .map_err(|err| error_fmt(format_args!("invalid workspace Cargo.toml: {err}")))?;
    }

    Ok(doc.to_string())
}

/// Synchronizes `snapshot` into `mirror_dir`, pruning removed files from previous runs while
/// preserving build metadata and rewriting any staged workspace manifest's member list.
pub fn sync_mirror(
    mirror_dir: &Path,
    crate_key: &str,
    snapshot: &Snapshot,
) -> Result<(), CliError> {
    sync_mirror_map(mirror_dir, crate_key, snapshot)
}

pub(super) fn sync_mirror_map<V: AsRef<[u8]>>(
    mirror_dir: &Path,
    crate_key: &str,
    snapshot: &BTreeMap<String, V>,
) -> Result<(), CliError> {
    ensure_real_dir(mirror_dir)?;

    for key in snapshot.keys() {
        validate_posix_rel_segments(key)?;
    }

    let inputs_manifest = mirror_dir.join(".inputs.json");
    if let Some(old_bytes) = read_regular_file_no_symlink(&inputs_manifest)?
        && let Ok(old_text) = std::str::from_utf8(&old_bytes)
        && let Ok(doc) = rune_json::parse(old_text)
        && let Some(arr) = doc.root().iter_array()
        && let Some(old_keys) = arr
            .map(rune_json::Node::as_str)
            .collect::<Option<Vec<&str>>>()
    {
        for old_key in &old_keys {
            validate_posix_rel_segments(old_key)?;
        }
        for old_key in old_keys {
            if !snapshot.contains_key(old_key) {
                remove_mirror_file_no_symlink(mirror_dir, old_key)?;
            }
        }
    }

    let overrides = compute_workspace_overrides(crate_key, snapshot)?;
    for (key, data) in snapshot {
        let bytes = overrides.get(key).map_or(data.as_ref(), Vec::as_slice);
        let dest = prepare_mirror_write_path(mirror_dir, key)?;
        let unchanged = read_regular_file_no_symlink(&dest)?
            .is_some_and(|existing| existing.as_slice() == bytes);
        if !unchanged {
            atomic_write(&dest, bytes)?;
        }
    }

    let mut json = Vec::new();
    let mut writer = rune_json::JsonWriter::compact(&mut json);
    let ser_err = |err: rune_json::JsonError| {
        error_fmt(format_args!("failed to serialize mirror index: {err}"))
    };
    writer.begin_array().map_err(ser_err)?;
    for key in snapshot.keys() {
        writer.str(key).map_err(ser_err)?;
    }
    writer.end_array().map_err(ser_err)?;
    writer.finish().map_err(ser_err)?;
    atomic_write(&inputs_manifest, &json)?;
    Ok(())
}

fn is_missing_or_dir(err: &io::Error, path: &Path) -> bool {
    err.kind() == io::ErrorKind::NotFound
        || err.kind() == io::ErrorKind::IsADirectory
        || (cfg!(windows) && err.kind() == io::ErrorKind::PermissionDenied && path.is_dir())
}

/// Atomically writes `bytes` to `dest` via a unique `create_new` sibling temporary file.
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), CliError> {
    rune_core::fs::write_atomic_nosync(dest, bytes).map_err(|err| {
        error_fmt(format_args!(
            "failed to atomically write {}: {err}",
            dest.display()
        ))
    })
}

fn compute_workspace_overrides<V: AsRef<[u8]>>(
    crate_key: &str,
    snapshot: &BTreeMap<String, V>,
) -> Result<BTreeMap<String, Vec<u8>>, CliError> {
    let mut overrides = BTreeMap::new();
    let Some(ws_key) = find_staged_workspace_key(crate_key, snapshot) else {
        return Ok(overrides);
    };
    let ws_prefix = ws_key.strip_suffix("/Cargo.toml").unwrap_or("");
    let mut staged = Vec::new();
    for (k, bytes) in snapshot {
        if k == &ws_key || !k.ends_with("/Cargo.toml") {
            continue;
        }
        // Two borrowed strips match `"{ws_prefix}/"` without formatting a key per entry.
        let Some(rest) = k.strip_prefix(ws_prefix).and_then(|r| r.strip_prefix('/')) else {
            continue;
        };
        let Some(pkg_rel) = rest.strip_suffix("/Cargo.toml") else {
            continue;
        };
        if let Ok(text) = std::str::from_utf8(bytes.as_ref())
            && let Ok(doc) = rune_toml::parse(text)
            && doc.get("package").is_some()
        {
            staged.push(glob::normalize_rel(pkg_rel));
        }
    }
    if let Some(ws_bytes) = snapshot.get(&ws_key)
        && let Ok(ws_text) = std::str::from_utf8(ws_bytes.as_ref())
    {
        let pruned = prune_workspace_manifest(ws_text, &staged)?;
        overrides.insert(ws_key, pruned.into_bytes());
    }
    Ok(overrides)
}

fn find_staged_workspace_key<V: AsRef<[u8]>>(
    crate_key: &str,
    snapshot: &BTreeMap<String, V>,
) -> Option<String> {
    let mut cur = crate_key;
    loop {
        let key = [cur, "/Cargo.toml"].concat();
        if let Some(bytes) = snapshot.get(&key)
            && let Ok(text) = std::str::from_utf8(bytes.as_ref())
            && let Ok(doc) = rune_toml::parse(text)
            && doc.get("workspace").is_some()
        {
            return Some(key);
        }
        cur = cur.rsplit_once('/')?.0;
    }
}

fn path_dependencies(doc: &DocumentMut, dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    collect_paths_from_table(doc.as_value(), dir, false, &mut found);
    found
}

fn collect_paths_from_table(
    tbl: &Value,
    dir: &Path,
    inside: bool,
    out: &mut Vec<PathBuf>,
) {
    if inside
        && let Some(p) = tbl.get("path").and_then(Value::as_str)
        && let Ok(canon) = canonical_or_self(&dir.join(p))
    {
        out.push(canon);
    }
    let Some(entries) = tbl.as_table() else {
        return;
    };
    for (key, item) in entries {
        let child_inside = inside
            || key.ends_with("dependencies")
            || key == "patch"
            || key == "replace";
        if item.is_table() {
            collect_paths_from_table(item, dir, child_inside, out);
        }
    }
}

fn common_ancestor<'a>(mut paths: impl Iterator<Item = &'a PathBuf>) -> Option<PathBuf> {
    let first = paths.next()?;
    let mut common: Vec<Component<'_>> = first.components().collect();
    for path in paths {
        let matched = common.iter().copied().zip(path.components()).take_while(|(a, b)| a == b).count();
        common.truncate(matched);
        if common.is_empty() {
            return None;
        }
    }
    let mut result = PathBuf::new();
    for comp in common {
        result.push(comp.as_os_str());
    }
    Some(result)
}
